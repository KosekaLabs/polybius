//! Voice messages transcribed on the server's graphics card, when this Polybius was built with CUDA (the `cuda`
//! feature, NVIDIA's cards; others to come), many times faster than on the processor, so the larger models come back
//! in seconds. Nothing to set up: by default (`auto`) the model lives on a card when one has room for it, and voice
//! messages go on the processor otherwise. Only the server's command line changes that (`polybius transcription device
//! auto|card|processor`, and `polybius transcription busy-file PATH|none`), not the settings.
//!
//! A card is shared, first of all with what trains on it, so the model stays there only while it leaves the others
//! room, and makes way at once when they need it:
//!
//! - **The model is resident**: a process of its own (`polybius whisper-worker`) loads it onto the card as the server
//!   starts (or as soon as there is room), in 16-bit numbers (half the memory of the processor's 32), and keeps it
//!   there; each voice message is a line sent to it, its transcript a line back, in seconds. One at a time.
//! - **The card with the most memory free**, of all the server's.
//! - **A guard** looks at the card every `GUARD_HELD`: when its free memory falls under `RELEASE` (something else
//!   needs it), the worker is ended at once, its memory with it, and the processor takes over; it loads again once
//!   the model and `MARGIN` fit again. Ended too when the busy file comes, the model chosen changes, or the device.
//! - **Not while the busy file is there**: a path on the server named with the command line (a training's marker while
//!   it times itself, say), there and naming no process that ended (a line `pid <n>`).
//! - **Not without room** (`auto`): the model's weights and its work need to be free on the card, and `MARGIN` more
//!   beside them for the others. `card` tries it all the same.
//! - **The processor takes over** whenever the card is not to be used, or fails, and the admins see why.
//!
//! Each kernel candle runs is compiled for the card by its driver the first time (`CUDA_CACHE_*`): it keeps them.

use std::{
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use candle_core::Device;
use polybius_protocol::{CardHeld, CardMode, CardUse, SpeechModel};
use serde::{Deserialize, Serialize};

use super::{Engine, Heard};
use crate::{
    AppState,
    db::{set_setting, setting},
};

/// Whether this Polybius was built to run on a graphics card.
pub const BUILT: bool = cfg!(feature = "cuda");
/// The installation's setting choosing where voice messages are transcribed (`auto`, the default, `card` or
/// `processor`), set with the command line.
const MODE: &str = "transcription_device";
/// The installation's setting naming the busy file.
const BUSY_FILE: &str = "transcription_card_busy_file";
/// What stays free on the card beside the model, for what else runs there, as it loads, in MiB.
const MARGIN: u64 = 1200;
/// Under this much free on its card, in MiB, the model makes way at once: something else needs the card's memory (a
/// quarter of it while a voice message goes through, whose own work takes some for a few seconds).
const RELEASE: u64 = 400;
/// What the model needs beside its weights (the card's context, cuBLAS's workspace, a window's work), in MiB: large v3
/// turbo was seen taking 4,252 MiB in all on an RTX 5060 Ti with its weights in 32-bit numbers (3,086 of them).
const WORKING: u64 = 1300;
/// How long a voice message may take on the card before the processor takes over.
const LONGEST: Duration = Duration::from_secs(5 * 60);
/// How long the worker may take to load the model onto the card, and have the driver compile candle's kernels for it
/// the first time.
const LOADING: Duration = Duration::from_secs(10 * 60);
/// How often the guard looks at the card while the model is on it.
const GUARD_HELD: Duration = Duration::from_secs(2);
/// How often it looks for room for it, while it is not.
const GUARD_WAITING: Duration = Duration::from_secs(10);
/// How long after a worker failed to load before another is tried.
const AFTER_FAILURE: Duration = Duration::from_secs(5 * 60);

/// The worker, while the model is on a card. Its lock is the one voice message at a time.
static RESIDENT: LazyLock<tokio::sync::Mutex<Option<Resident>>> = LazyLock::new(tokio::sync::Mutex::default);
/// What is on a card, and the worker's process, seen without waiting for a voice message to end (the guard ends the
/// process at once).
static HELD: Mutex<Option<(CardHeld, u32)>> = Mutex::new(None);
/// Why the model last left a card, or could not go on one.
static LET_GO: Mutex<Option<String>> = Mutex::new(None);
/// Where the last voice message was transcribed.
static LAST: Mutex<Option<CardUse>> = Mutex::new(None);

fn held() -> Option<(CardHeld, u32)> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// What is on a card now, if anything.
pub fn on_card() -> Option<CardHeld> {
    held().map(|(held, _)| held)
}

/// Why the model last left a card, or could not go on one.
pub fn let_go_why() -> Option<String> {
    LET_GO.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn set_let_go(why: Option<String>) {
    *LET_GO.lock().unwrap_or_else(PoisonError::into_inner) = why;
}

/// Where the last voice message was transcribed, if one was since the server started.
pub fn last() -> Option<CardUse> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn remember(used: CardUse) {
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(used);
}

/// What the command line chose: where voice messages go, and the busy file (empty for none).
pub async fn chosen(state: &AppState) -> (CardMode, String) {
    let mode = setting(&state.accounts, MODE).await.ok().flatten().and_then(|m| CardMode::from_name(&m)).unwrap_or_default();
    let busy = setting(&state.accounts, BUSY_FILE).await.ok().flatten().unwrap_or_default();
    (mode, busy)
}

/// `polybius transcription …`: says where voice messages are transcribed, or changes it.
pub async fn command(state: &AppState, words: &[&str]) -> Result<String, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    match words {
        [] => {
            let (mode, busy) = chosen(state).await;
            let built = if BUILT { "built for NVIDIA's cards (CUDA)" } else { "built without CUDA: the processor only" };
            let cards = match cards().await {
                Some(cards) if !cards.is_empty() => cards
                    .iter()
                    .map(|(index, free)| format!("card {index}: {free} MiB free"))
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => "no card answered".into(),
            };
            let busy = if busy.is_empty() { "none".to_owned() } else { busy };
            Ok(format!(
                "Device: {} ({built}).\nCards: {cards}.\nBusy file: {busy}.\nChange them with `polybius transcription \
                 device auto|card|processor` and `polybius transcription busy-file PATH|none`.",
                mode.name()
            ))
        }
        ["device", name] => {
            let mode = CardMode::from_name(name).ok_or(format!("{name} is not a device: auto, card or processor."))?;
            set_setting(&state.accounts, MODE, Some(mode.name())).await.map_err(said)?;
            Ok(match mode {
                CardMode::Auto => "Voice messages go on a graphics card when one has room for them, else on the processor.",
                CardMode::Card => "Voice messages go on a graphics card (the processor only if the card fails).",
                CardMode::Processor => "Voice messages go on the processor.",
            }
            .into())
        }
        ["busy-file", "none"] => {
            set_setting(&state.accounts, BUSY_FILE, None).await.map_err(said)?;
            Ok("No busy file: voice messages go on a card whenever the device allows.".into())
        }
        ["busy-file", path] => {
            if !path.starts_with('/') {
                return Err(format!("{path} is not a full path (it starts with /)."));
            }
            set_setting(&state.accounts, BUSY_FILE, Some(path)).await.map_err(said)?;
            Ok(format!("While {path} is there, voice messages stay off the graphics cards."))
        }
        _ => Err("Usage: polybius transcription [device auto|card|processor | busy-file PATH|none]".into()),
    }
}

/// What a model needs free on the card, in MiB: its weights as 16-bit numbers, and its work.
pub fn need(model: SpeechModel) -> u64 {
    let parameters: u64 = match model {
        SpeechModel::Off => 0,
        SpeechModel::Tiny => 39,
        SpeechModel::Base => 74,
        SpeechModel::Small => 244,
        SpeechModel::Medium => 769,
        SpeechModel::Turbo => 809,
    };
    parameters * 1_000_000 * 2 / (1024 * 1024) + WORKING
}

/// Whether the busy file says the card is busy: there, and not naming a process that ended.
fn busy(file: &str) -> bool {
    if file.trim().is_empty() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(file.trim()) else {
        // (There but unreadable counts as there.)
        return Path::new(file.trim()).exists();
    };
    let pid = text.lines().find_map(|l| l.strip_prefix("pid ")).and_then(|p| p.trim().parse::<u32>().ok());
    pid.is_none_or(|pid| Path::new(&format!("/proc/{pid}")).exists())
}

/// Each card's number and free memory, in MiB, as its driver says (`nvidia-smi`); none without a card.
async fn cards() -> Option<Vec<(u32, u64)>> {
    let mut command = tokio::process::Command::new("nvidia-smi");
    command.args(["--query-gpu=index,memory.free", "--format=csv,noheader,nounits"]).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), command.output()).await.ok()?.ok()?;
    out.status.success().then(|| parse_cards(&String::from_utf8_lossy(&out.stdout)))
}

/// `nvidia-smi`'s lines (`0, 5787`), read.
fn parse_cards(text: &str) -> Vec<(u32, u64)> {
    text.lines()
        .filter_map(|line| {
            let (index, free) = line.split_once(',')?;
            Some((index.trim().parse().ok()?, free.trim().parse().ok()?))
        })
        .collect()
}

/// The card `model` goes on now (its number), or why it goes on the processor.
async fn which(state: &AppState, model: SpeechModel) -> Result<u32, CardUse> {
    let (mode, busy_file) = chosen(state).await;
    if !BUILT || mode == CardMode::Processor {
        return Err(CardUse::Off);
    }
    if busy(&busy_file) {
        return Err(CardUse::Busy);
    }
    let Some((index, free)) = cards().await.unwrap_or_default().into_iter().max_by_key(|(_, free)| *free) else {
        return Err(CardUse::NoCard);
    };
    let need = need(model) + MARGIN;
    if mode == CardMode::Auto && free < need {
        return Err(CardUse::Memory { free, need });
    }
    Ok(index)
}

/// The worker: the model on a card, waiting for voice messages.
struct Resident {
    held: CardHeld,
    /// (Ended with it: `kill_on_drop`.)
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

/// What the worker is asked: the recording at `audio`, from `from` seconds to `to` (its end if none), in `language`
/// (as Whisper names it) if given, else the one it hears.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ask {
    pub audio: String,
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: Option<f64>,
    #[serde(default)]
    pub language: Option<String>,
}

/// What the worker answers: first that the model is loaded (`ready`), then each transcript, or what went wrong.
#[derive(Default, Serialize, Deserialize)]
struct Answer {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    text: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    problem: Option<String>,
}

/// Starts the guard, which puts the model on a card and keeps it there while it may stay (built with CUDA only).
pub fn start(state: &AppState) {
    if !BUILT {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let mut wait_until = None::<tokio::time::Instant>;
        loop {
            guard(&state, &mut wait_until).await;
            tokio::time::sleep(if held().is_some() { GUARD_HELD } else { GUARD_WAITING }).await;
        }
    });
}

/// One look of the guard's: lets the model go if it may not stay, or puts it on a card if it may go there now.
async fn guard(state: &AppState, wait_until: &mut Option<tokio::time::Instant>) {
    let model = super::chosen(state).await;
    let (mode, busy_file) = chosen(state).await;
    let wanted = model != SpeechModel::Off
        && !super::by_command()
        && mode != CardMode::Processor
        && super::downloaded(&state.layout.models(), model);
    let now = held();
    if !wanted {
        if now.is_some() {
            release("the server no longer transcribes on the graphics card, or another model was chosen".into());
        }
        return;
    }
    if now.as_ref().is_some_and(|(h, _)| h.model != model) {
        release(format!("the model {} was chosen", model.name()));
        return;
    }
    if busy(&busy_file) {
        if now.is_some() {
            release("the busy file came".into());
        } else {
            set_let_go(Some("the busy file is there".into()));
        }
        return;
    }
    let Some(cards) = cards().await else { return };
    if let Some((h, _)) = now {
        let free = cards.iter().find(|(index, _)| *index == h.card).map(|(_, free)| *free);
        // (While it transcribes, its own work takes some of the card's memory for a few seconds, and gives it back:
        // only far less free then ends it.)
        let working = RESIDENT.try_lock().is_err();
        let least = if working { RELEASE / 4 } else { RELEASE };
        match free {
            Some(free) if free < least => release(format!("card {} had only {free} MiB free", h.card)),
            None => release(format!("card {} no longer answers", h.card)),
            Some(_) => {
                // (A worker that ended on its own is let go of, to load again.)
                if let Ok(mut resident) = RESIDENT.try_lock()
                    && let Some(r) = resident.as_mut()
                    && r.child.try_wait().ok().flatten().is_some()
                {
                    *resident = None;
                    forget_held();
                    set_let_go(Some("its process ended".into()));
                }
            }
        }
        return;
    }
    if wait_until.is_some_and(|until| tokio::time::Instant::now() < until) {
        return;
    }
    let Some((card, free)) = cards.into_iter().max_by_key(|(_, free)| *free) else {
        return;
    };
    let need = need(model) + MARGIN;
    if mode == CardMode::Auto && free < need {
        set_let_go(Some(format!("card {card} has {free} MiB free, {need} needed")));
        return;
    }
    // (Not while a voice message loads it itself.)
    let Ok(mut resident) = RESIDENT.try_lock() else {
        return;
    };
    if resident.is_some() {
        return;
    }
    let dir = super::folder(&state.layout.models(), model);
    match spawn(card, model, &dir).await {
        Ok(loaded) => {
            tracing::info!("The speech-to-text model {} is on graphics card {card}", model.name());
            *resident = Some(loaded);
            set_let_go(None);
            *wait_until = None;
        }
        Err(problem) => {
            tracing::warn!("The speech-to-text model {} could not go on graphics card {card}: {problem}", model.name());
            set_let_go(Some(format!("it could not load on card {card}: {problem}")));
            *wait_until = Some(tokio::time::Instant::now() + AFTER_FAILURE);
        }
    }
}

fn forget_held() {
    *HELD.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Ends the worker at once (even in the middle of a voice message, which the processor then takes), and says why.
fn release(why: String) {
    if let Some((held, pid)) = HELD.lock().unwrap_or_else(PoisonError::into_inner).take() {
        tracing::info!("The speech-to-text model leaves graphics card {}: {why}", held.card);
        if let Ok(pid) = i32::try_from(pid) {
            // SAFETY: a plain signal to the worker's own process, which this server started and has not reaped yet
            // (its `Child` is still held, so its number cannot have gone to another process).
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    set_let_go(Some(why));
    if let Ok(mut resident) = RESIDENT.try_lock() {
        *resident = None;
    }
}

/// Transcribes what `ask` names on a card, if it may go there now (and `load`, loading the model there if it is not
/// yet); none if it may not, or failed (the processor takes over: the admins see why).
pub async fn transcribe(state: &AppState, model: SpeechModel, dir: &Path, ask: &Ask, load: bool) -> Option<Heard> {
    let mut resident = RESIDENT.lock().await;
    let (mode, busy_file) = chosen(state).await;
    if !BUILT || mode == CardMode::Processor || busy(&busy_file) || resident.as_ref().is_some_and(|r| r.held.model != model) {
        *resident = None;
        forget_held();
    }
    if resident.as_ref().is_some_and(|r| held().is_none_or(|(h, _)| h != r.held)) {
        // (The guard ended it.)
        *resident = None;
    }
    if resident.is_none() && !load {
        return None;
    }
    if resident.is_none() {
        let card = match which(state, model).await {
            Ok(card) => card,
            Err(why) => {
                remember(why);
                return None;
            }
        };
        match spawn(card, model, dir).await {
            Ok(loaded) => *resident = Some(loaded),
            Err(problem) => {
                tracing::warn!("Transcription on graphics card {card} failed, the processor takes over: {problem}");
                remember(CardUse::Failed { problem });
                return None;
            }
        }
    }
    let worker = resident.as_mut()?;
    match ask_worker(worker, ask).await {
        Ok(heard) => {
            remember(CardUse::Card);
            Some(heard)
        }
        Err(problem) => {
            let card = worker.held.card;
            *resident = None;
            // (Ended by the guard: it said why.)
            if held().is_some() {
                forget_held();
                tracing::warn!("Transcription on graphics card {card} failed, the processor takes over: {problem}");
                set_let_go(Some(format!("it failed: {problem}")));
            }
            remember(CardUse::Failed { problem });
            None
        }
    }
}

/// Starts a worker on `card`, and waits for the model to be loaded there.
async fn spawn(card: u32, model: SpeechModel, dir: &Path) -> Result<Resident, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(exe);
    command
        .arg("whisper-worker")
        .arg(card.to_string())
        .arg(model.name())
        .arg(dir)
        // (The driver keeps the kernels it compiled for the card: room for all of candle's.)
        .env("CUDA_CACHE_MAXSIZE", "4294967296")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let input = child.stdin.take().ok_or("no input")?;
    let mut output = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(child.stdout.take().ok_or("no output")?));
    let mut errors = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(child.stderr.take().ok_or("no output")?));
    let first = tokio::time::timeout(LOADING, output.next_line())
        .await
        .map_err(|_| format!("not loaded after {} minutes", LOADING.as_secs() / 60))?
        .map_err(|e| e.to_string())?;
    let ready = first.as_deref().and_then(|l| serde_json::from_str::<Answer>(l).ok());
    match ready {
        Some(Answer { ready: true, .. }) => {}
        Some(Answer { problem: Some(problem), .. }) => return Err(problem),
        _ => {
            // (What it said as it stopped.)
            let mut last = String::new();
            while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_secs(2), errors.next_line()).await {
                if !line.trim().is_empty() {
                    last = line;
                }
            }
            return Err(if last.is_empty() { "it stopped".into() } else { last.trim().chars().take(300).collect() });
        }
    }
    // (What it says from now on goes to the server's log.)
    tokio::spawn(async move {
        while let Ok(Some(line)) = errors.next_line().await {
            tracing::warn!("whisper-worker: {line}");
        }
    });
    let held = CardHeld { card, model };
    let pid = child.id().unwrap_or_default();
    *HELD.lock().unwrap_or_else(PoisonError::into_inner) = Some((held.clone(), pid));
    Ok(Resident { held, child, input, output })
}

/// Asks the worker, and reads its answer.
async fn ask_worker(worker: &mut Resident, ask: &Ask) -> Result<Heard, String> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_string(ask).map_err(|e| e.to_string())?;
    line.push('\n');
    worker.input.write_all(line.as_bytes()).await.map_err(|e| format!("it stopped ({e})"))?;
    worker.input.flush().await.map_err(|e| format!("it stopped ({e})"))?;
    let answer = tokio::time::timeout(LONGEST, worker.output.next_line())
        .await
        .map_err(|_| format!("no answer after {} minutes", LONGEST.as_secs() / 60))?
        .map_err(|e| e.to_string())?
        .ok_or("it stopped")?;
    let answer: Answer = serde_json::from_str(&answer).map_err(|e| format!("its answer: {e}"))?;
    match answer.problem {
        Some(problem) => Err(problem),
        None => Ok(Heard { text: answer.text, language: answer.language }),
    }
}

/// `polybius whisper-worker <card> <model> <folder>`: loads the model in `folder` onto the card numbered `card` (in
/// 16-bit numbers), says it is ready (`{"ready":true}`), then transcribes what each line of its input asks (`Ask`,
/// JSON), answering each on a line of its output, until its input ends.
pub fn worker(args: &[String]) -> mabe::Result<()> {
    use std::io::{BufRead, Write};
    let say = |answer: &Answer| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(answer).unwrap_or_default());
        let _ = out.flush();
    };
    let loaded = (|| {
        let [card, model, dir] = args else {
            return Err("Usage: polybius whisper-worker CARD MODEL FOLDER".to_owned());
        };
        let card: usize = card.parse().map_err(|_| format!("no card {card}"))?;
        let model = SpeechModel::from_name(model).filter(|m| *m != SpeechModel::Off).ok_or(format!("no model {model}"))?;
        let device = Device::new_cuda(card).map_err(|e| format!("the card: {e}"))?;
        let mut engine = Engine::load(model, Path::new(dir), device)?;
        // (A second of silence, so the kernels are compiled for the card, and its memory taken, before the first
        // voice message.)
        engine.transcribe(&[0.0; 16_000], None).map_err(|e| e.to_string())?;
        Ok(engine)
    })();
    let mut engine = match loaded {
        Ok(engine) => engine,
        Err(problem) => {
            say(&Answer { problem: Some(problem.clone()), ..Answer::default() });
            mabe::bail!("{problem}")
        }
    };
    say(&Answer { ready: true, ..Answer::default() });
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let answer =
            match serde_json::from_str::<Ask>(&line).map_err(|e| e.to_string()).and_then(|ask| heard(&mut engine, &ask)) {
                Ok(heard) => Answer { text: heard.text, language: heard.language, ..Answer::default() },
                Err(problem) => Answer { problem: Some(problem), ..Answer::default() },
            };
        say(&answer);
    }
    Ok(())
}

/// What `ask` names, transcribed by `engine`.
fn heard(engine: &mut Engine, ask: &Ask) -> Result<Heard, String> {
    let audio = super::decode(Path::new(&ask.audio))?;
    let audio = super::between(&audio, ask.from, ask.to);
    let forced = ask.language.as_deref().map(|code| engine.language(code)).transpose()?;
    engine.transcribe(audio, forced).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_card_is_read() {
        assert_eq!(parse_cards("0, 5787\n1, 23000\n"), vec![(0, 5787), (1, 23000)]);
        assert_eq!(parse_cards("No devices were found\n"), vec![]);
    }

    #[test]
    fn what_a_model_needs_on_the_card() {
        assert_eq!(need(SpeechModel::Tiny), 74 + WORKING);
        assert_eq!(need(SpeechModel::Turbo), 1543 + WORKING);
    }

    #[test]
    fn a_busy_file_naming_an_ended_process_is_no_longer_busy() {
        let dir = std::env::temp_dir().join(format!("polybius-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("alone.active");
        let name = file.to_string_lossy().into_owned();
        assert!(!busy(""));
        assert!(!busy(&name), "not there");
        std::fs::write(&file, format!("pid {}\nstarted now\n", std::process::id())).unwrap();
        assert!(busy(&name), "this process runs");
        std::fs::write(&file, "pid 4000000000\n").unwrap();
        assert!(!busy(&name), "no such process");
        std::fs::write(&file, "started now\n").unwrap();
        assert!(busy(&name), "no process named: there is enough");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With a card and a model's files (`POLYBIUS_WHISPER_TEST`: a folder holding a model's files and `sample.wav`,
    /// and `sample.txt` with what it says), the card hears what the processor hears.
    #[test]
    fn the_card_hears_as_the_processor() {
        let Ok(dir) = std::env::var("POLYBIUS_WHISPER_TEST") else { return };
        let dir = Path::new(&dir);
        let Ok(device) = Device::new_cuda(0) else { return };
        let audio = super::super::decode(&dir.join("sample.wav")).unwrap();
        let model = SpeechModel::Tiny;
        let on_card = Engine::load(model, dir, device).unwrap().transcribe(&audio, None).unwrap();
        let on_cpu = Engine::load(model, dir, Device::Cpu).unwrap().transcribe(&audio, None).unwrap();
        assert_eq!(on_card.text, on_cpu.text);
    }
}
