//! The model on the server's graphics card, when this Polybius was built with CUDA (the `cuda` feature, NVIDIA's
//! cards; others to come): the only place voice messages are transcribed, many times faster than a processor would.
//!
//! - **Resident**: while transcription is on, a process of its own (`polybius whisper-worker`) loads the model onto
//!   the card with the most memory free (as the server starts, or as it is turned on), in 16-bit numbers, and keeps it
//!   there; each voice message is a line sent to it, its transcript a line back, in seconds. One at a time.
//! - **A fixed share of the card**: as it loads, the worker works through the most a voice message can ask of the card
//!   (a whole window, the longest text), and its memory pool keeps all it took then, giving nothing back and never
//!   asking for more (`keep_what_it_takes`). What it holds is said in the settings: the model's weights, the card's
//!   context, and that work.
//! - **Not while the busy file is there**: a path on the server named with the command line (a training's marker while
//!   it times itself, say), there and naming no process that ended (a line `pid <n>`). The model leaves the card while
//!   it is, and comes back after; voice messages wait for it (`WAIT` at most).
//! - **A failure** (the card would not load it, or the worker ended) is said in the settings, and the model is loaded
//!   again after `AFTER_FAILURE`; a voice message that cannot be transcribed arrives without a transcript, and its
//!   sender can write one.
//!
//! Each kernel candle runs is compiled for the card by its driver the first time (`CUDA_CACHE_*`): it keeps them.

use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use candle_core::Device;
use polybius_protocol::Standing;
use serde::{Deserialize, Serialize};

use super::{Engine, Heard};
use crate::{
    AppState,
    db::{set_setting, setting},
};

/// Whether this Polybius was built to run on a graphics card.
pub const BUILT: bool = cfg!(feature = "cuda");
/// The installation's setting naming the busy file.
const BUSY_FILE: &str = "transcription_card_busy_file";
/// How long a voice message may take on the card.
const LONGEST: Duration = Duration::from_secs(5 * 60);
/// How long the worker may take to load the model onto the card, and have the driver compile candle's kernels for it
/// the first time.
const LOADING: Duration = Duration::from_secs(10 * 60);
/// How often the card is looked after: the switch, the busy file, the worker.
const LOOK: Duration = Duration::from_secs(2);
/// How long after a failure the model is loaded again.
const AFTER_FAILURE: Duration = Duration::from_secs(60);
/// How long a voice message waits for the model to be on the card (loading, or kept off by the busy file) before it
/// arrives without a transcript.
const WAIT: Duration = Duration::from_secs(30 * 60);

/// The worker, while the model is on the card. Its lock is the one voice message at a time (and is held while it loads).
static RESIDENT: tokio::sync::Mutex<Option<Resident>> = tokio::sync::Mutex::const_new(None);

/// What the card holds now, seen without waiting for a voice message to end.
#[derive(Default)]
struct Now {
    /// The model on a card: its number, the MiB it holds, the worker's process.
    held: Option<(u32, u64, u32)>,
    /// The card it is loading onto.
    loading: Option<u32>,
    /// No card answered, the last time one was looked for.
    no_card: bool,
    /// The last failure, until the model is on the card again.
    failed: Option<String>,
}

static NOW: Mutex<Now> = Mutex::new(Now { held: None, loading: None, no_card: false, failed: None });

fn now() -> std::sync::MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The busy file the command line named (empty for none).
pub async fn busy_file(state: &AppState) -> String {
    setting(&state.accounts, BUSY_FILE).await.ok().flatten().unwrap_or_default()
}

/// `polybius transcription busy-file PATH|none`.
pub async fn set_busy_file(state: &AppState, path: &str) -> Result<String, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    if path == "none" {
        set_setting(&state.accounts, BUSY_FILE, None).await.map_err(said)?;
        return Ok("No busy file: the model stays on the graphics card.".into());
    }
    if !path.starts_with('/') {
        return Err(format!("{path} is not a full path (it starts with /)."));
    }
    set_setting(&state.accounts, BUSY_FILE, Some(path)).await.map_err(said)?;
    Ok(format!("While {path} is there, the model stays off the graphics card, and voice messages wait for it."))
}

/// Where the model on the card stands now (transcription being on, the model downloaded).
pub async fn standing(state: &AppState) -> Standing {
    if busy(&busy_file(state).await) {
        return Standing::Busy;
    }
    let now = now();
    match (&now.held, now.loading, &now.failed) {
        (Some((card, held, _)), _, _) => Standing::Ready { card: *card, held: *held },
        (None, Some(card), _) => Standing::Loading { card },
        (None, None, Some(problem)) => Standing::Failed { problem: problem.clone() },
        _ if now.no_card => Standing::NoCard,
        // (Between two looks.)
        _ => Standing::Loading { card: 0 },
    }
}

/// The cards and their free memory, in words (for the command line).
pub async fn cards_in_words() -> String {
    match cards().await {
        Some(cards) if !cards.is_empty() => {
            cards.iter().map(|(index, free)| format!("card {index}: {free} MiB free")).collect::<Vec<_>>().join(", ")
        }
        _ if !BUILT => "none used (built without CUDA)".into(),
        _ => "no card answered".into(),
    }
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
    let text = smi(&["--query-gpu=index,memory.free"]).await?;
    Some(parse_pairs(&text))
}

/// What `nvidia-smi` answers to `query`, as CSV without its header or units.
async fn smi(query: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("nvidia-smi");
    command.args(query).arg("--format=csv,noheader,nounits").kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), command.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `nvidia-smi`'s lines of two numbers (`0, 5787`), read.
fn parse_pairs(text: &str) -> Vec<(u32, u64)> {
    text.lines()
        .filter_map(|line| {
            let (index, free) = line.split_once(',')?;
            Some((index.trim().parse().ok()?, free.trim().parse().ok()?))
        })
        .collect()
}

/// The worker: the model on a card, waiting for voice messages.
struct Resident {
    /// (Ended with it: `kill_on_drop`.)
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

/// Ends a worker let go of, if any, and reaps its process (a `Child` merely dropped is killed but may stay a zombie of
/// the server's until it ends).
fn end(worker: Option<Resident>) {
    if let Some(mut worker) = worker {
        tokio::spawn(async move {
            let _ = worker.child.kill().await;
        });
    }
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
    /// The names it may hear, to write them as they are spelt (see `super::names`).
    #[serde(default)]
    pub prompt: String,
}

/// What the worker answers: first that the model is loaded (`ready`, with the MiB its memory pool holds), then each
/// transcript, or what went wrong.
#[derive(Default, Serialize, Deserialize)]
struct Answer {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    pool: u64,
    #[serde(default)]
    text: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    problem: Option<String>,
}

/// Starts looking after the card: the model goes on it, and stays there while it may (built with CUDA only).
pub fn start(state: &AppState) {
    if !BUILT {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            follow(&state).await;
            tokio::time::sleep(LOOK).await;
        }
    });
}

/// When the model was last let go of after a failure (it is not loaded again before `AFTER_FAILURE`).
static FAILED_AT: Mutex<Option<tokio::time::Instant>> = Mutex::new(None);

/// One look after the card: the model leaves it if transcription is off or the busy file is there, and goes on it
/// otherwise (its files downloaded first).
pub async fn follow(state: &AppState) {
    if !BUILT {
        return;
    }
    let wanted = !super::by_command() && super::switched_on(state).await;
    if !wanted {
        release("transcription is off");
        now().failed = None;
        return;
    }
    if busy(&busy_file(state).await) {
        release("the busy file came");
        return;
    }
    let models = state.layout.models();
    if !super::downloaded(&models) {
        if may_try_again() {
            super::download_soon(models);
        }
        return;
    }
    // (A worker that ended on its own is let go of, to load again.)
    if let Ok(mut resident) = RESIDENT.try_lock()
        && let Some(r) = resident.as_mut()
        && r.child.try_wait().ok().flatten().is_some()
    {
        end(resident.take());
        failed("its process ended".into());
    }
    if now().held.is_some() {
        return;
    }
    if !may_try_again() {
        return;
    }
    // (Not while a voice message holds it, or another look loads it.)
    let Ok(mut resident) = RESIDENT.try_lock() else { return };
    if resident.is_some() {
        return;
    }
    let Some((card, _)) = cards().await.unwrap_or_default().into_iter().max_by_key(|(_, free)| *free) else {
        now().no_card = true;
        return;
    };
    {
        let mut now = now();
        now.no_card = false;
        now.loading = Some(card);
    }
    let loaded = spawn(card, &super::folder(&models)).await;
    now().loading = None;
    match loaded {
        Ok((loaded, pool)) => {
            let pid = loaded.child.id().unwrap_or_default();
            let held = held_by(pid).await.unwrap_or(pool);
            tracing::info!("The speech-to-text model is on graphics card {card}, holding {held} MiB of it");
            *resident = Some(loaded);
            let mut now = now();
            now.held = Some((card, held, pid));
            now.failed = None;
        }
        Err(problem) => {
            tracing::warn!("The speech-to-text model could not go on graphics card {card}: {problem}");
            failed(format!("it could not load on graphics card {card}: {problem}"));
        }
    }
}

/// The MiB of the card the process `pid` holds, as its driver says.
async fn held_by(pid: u32) -> Option<u64> {
    let text = smi(&["--query-compute-apps=pid,used_memory"]).await?;
    parse_pairs(&text).into_iter().find(|(p, _)| *p == pid).map(|(_, used)| used)
}

/// Whether `AFTER_FAILURE` has passed since the last failure (of a load, or a download), if there was one.
fn may_try_again() -> bool {
    FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner).is_none_or(|at| at.elapsed() >= AFTER_FAILURE)
}

/// Records that the download failed: it is tried again after `AFTER_FAILURE`.
pub fn download_failed() {
    *FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokio::time::Instant::now());
}

/// Records a failure: the model is off the card, and loaded again after `AFTER_FAILURE`.
fn failed(problem: String) {
    let mut now = now();
    now.held = None;
    now.failed = Some(problem);
    *FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokio::time::Instant::now());
}

/// Ends the worker at once, if one runs (even in the middle of a voice message, which then waits for it to come back),
/// and says why.
fn release(why: &str) {
    if let Some((card, _, pid)) = now().held.take() {
        tracing::info!("The speech-to-text model leaves graphics card {card}: {why}");
        if let Ok(pid) = i32::try_from(pid) {
            // SAFETY: a plain signal to the worker's own process, which this server started and has not reaped yet
            // (its `Child` is still held, so its number cannot have gone to another process).
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    if let Ok(mut resident) = RESIDENT.try_lock() {
        end(resident.take());
    }
}

/// Transcribes what `ask` names on the card. If the model is not there now: none, unless `wait`, which waits for it
/// (`WAIT` at most, while transcription stays on).
pub async fn transcribe(state: &AppState, ask: &Ask, wait: bool) -> Result<Option<Heard>, String> {
    if !BUILT {
        return Err("this Polybius was built without CUDA".into());
    }
    let waited = tokio::time::Instant::now();
    loop {
        {
            let mut resident = if wait {
                RESIDENT.lock().await
            } else {
                match RESIDENT.try_lock() {
                    Ok(resident) => resident,
                    Err(_) => return Ok(None),
                }
            };
            if let Some(worker) = resident.as_mut() {
                match ask_worker(worker, ask).await {
                    Ok(Ok(heard)) => return Ok(Some(heard)),
                    // (The worker is well: the recording was not.)
                    Ok(Err(problem)) => return Err(problem),
                    Err(problem) => {
                        end(resident.take());
                        // (Unless the busy file or the switch ended it, which said why.)
                        if now().held.is_some() {
                            tracing::warn!("Transcription on the graphics card failed: {problem}");
                            failed(format!("it failed: {problem}"));
                        }
                    }
                }
            }
        }
        if !wait {
            return Ok(None);
        }
        if !super::on(state).await {
            return Err("transcription is off".into());
        }
        if waited.elapsed() > WAIT {
            return Err(format!("the model was not on the graphics card after {} minutes", WAIT.as_secs() / 60));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Starts a worker on `card`, and waits for the model to be loaded there. Answers it, with the MiB its memory pool
/// holds.
async fn spawn(card: u32, dir: &Path) -> Result<(Resident, u64), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(exe);
    command
        .arg("whisper-worker")
        .arg(card.to_string())
        .arg(dir)
        // (The driver keeps the kernels it compiled for the card: room for all of candle's.)
        .env("CUDA_CACHE_MAXSIZE", "4294967296")
        // (cuBLAS's workspace: two of 4 MiB, rather than its larger default on the newest cards.)
        .env("CUBLAS_WORKSPACE_CONFIG", ":4096:2")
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
    let pool = match ready {
        Some(Answer { ready: true, pool, .. }) => pool,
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
    };
    // (What it says from now on goes to the server's log.)
    tokio::spawn(async move {
        while let Ok(Some(line)) = errors.next_line().await {
            tracing::warn!("whisper-worker: {line}");
        }
    });
    Ok((Resident { child, input, output }, pool))
}

/// Asks the worker, and reads its answer: the transcript, or the problem it had with the recording; or what went wrong
/// with the worker itself (it stopped, or did not answer).
async fn ask_worker(worker: &mut Resident, ask: &Ask) -> Result<Result<Heard, String>, String> {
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
    Ok(match answer.problem {
        Some(problem) => Err(problem),
        None => Ok(Heard { text: answer.text, language: answer.language }),
    })
}

/// `polybius whisper-worker <card> <folder>`: loads the model in `folder` onto the card numbered `card` (in 16-bit
/// numbers), takes all its work will need there (`keep_what_it_takes`), says it is ready (`{"ready":true,"pool":…}`),
/// then transcribes what each line of its input asks (`Ask`, JSON), answering each on a line of its output, until its
/// input ends.
pub fn worker(args: &[String]) -> mabe::Result<()> {
    use std::io::{BufRead, Write};
    let say = |answer: &Answer| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(answer).unwrap_or_default());
        let _ = out.flush();
    };
    let loaded = (|| {
        let [card, dir] = args else {
            return Err("Usage: polybius whisper-worker CARD FOLDER".to_owned());
        };
        let card: usize = card.parse().map_err(|_| format!("no card {card}"))?;
        let device = Device::new_cuda(card).map_err(|e| format!("the card: {e}"))?;
        let mut engine = Engine::load(Path::new(dir), device)?;
        keep_what_it_takes(card)?;
        // (So the kernels are compiled for the card, and all the memory its work needs taken, before the first voice
        // message.)
        engine.warm_up().map_err(|e| e.to_string())?;
        Ok((engine, pool_size(card)))
    })();
    let mut engine = match loaded {
        Ok((engine, pool)) => {
            say(&Answer { ready: true, pool, ..Answer::default() });
            engine
        }
        Err(problem) => {
            say(&Answer { problem: Some(problem.clone()), ..Answer::default() });
            mabe::bail!("{problem}")
        }
    };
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

/// Has the card's memory pool (where candle takes each tensor's memory, and gives it back) keep all it takes rather
/// than give it back to the card at each pause: after the warm-up, the worker holds what its work needs at most, and
/// never asks the card for more, nor lets go of it for a moment another program could take.
#[cfg(feature = "cuda")]
fn keep_what_it_takes(card: usize) -> Result<(), String> {
    use candle_core::cuda_backend::cudarc::driver::{result, sys};
    let device = result::device::get(i32::try_from(card).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let mut keep = u64::MAX;
    // SAFETY: the device's own pool, for a device of this process's context (`Device::new_cuda` made it), and a `u64`
    // for this attribute, as CUDA's documentation says.
    unsafe {
        let pool = result::device::get_mem_pool(device).map_err(|e| e.to_string())?;
        result::mem_pool::set_attribute(
            pool,
            sys::CUmemPool_attribute::CU_MEMPOOL_ATTR_RELEASE_THRESHOLD,
            (&raw mut keep).cast(),
        )
        .map_err(|e| format!("its memory pool: {e}"))
    }
}

#[cfg(not(feature = "cuda"))]
fn keep_what_it_takes(_card: usize) -> Result<(), String> {
    Err("this Polybius was built without CUDA".into())
}

/// What the card's memory pool holds now, in MiB (none known: 0).
#[cfg(feature = "cuda")]
fn pool_size(card: usize) -> u64 {
    use candle_core::cuda_backend::cudarc::driver::{result, sys};
    let Ok(device) = result::device::get(i32::try_from(card).unwrap_or_default()) else { return 0 };
    let mut reserved = 0_u64;
    // SAFETY: as in `keep_what_it_takes`.
    let read = unsafe {
        result::device::get_mem_pool(device).and_then(|pool| {
            result::mem_pool::get_attribute(
                pool,
                sys::CUmemPool_attribute::CU_MEMPOOL_ATTR_RESERVED_MEM_CURRENT,
                (&raw mut reserved).cast(),
            )
        })
    };
    if read.is_ok() { reserved / (1024 * 1024) } else { 0 }
}

#[cfg(not(feature = "cuda"))]
fn pool_size(_card: usize) -> u64 {
    0
}

/// What `ask` names, transcribed by `engine`.
fn heard(engine: &mut Engine, ask: &Ask) -> Result<Heard, String> {
    let audio = super::decode(Path::new(&ask.audio), ask.from, ask.to)?;
    let forced = ask.language.as_deref().map(|code| engine.language(code)).transpose()?;
    engine.transcribe(&audio, forced, &ask.prompt).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_card_is_read() {
        assert_eq!(parse_pairs("0, 5787\n1, 23000\n"), vec![(0, 5787), (1, 23000)]);
        assert_eq!(parse_pairs("No devices were found\n"), vec![]);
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
        let audio = super::super::decode(&dir.join("sample.wav"), 0.0, None).unwrap();
        let on_card = Engine::load(dir, device).unwrap().transcribe(&audio, None, "").unwrap();
        let on_cpu = Engine::load(dir, Device::Cpu).unwrap().transcribe(&audio, None, "").unwrap();
        assert_eq!(on_card.text, on_cpu.text);
    }
}
