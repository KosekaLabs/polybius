//! Voice messages transcribed on the server's graphics card, when this Polybius was built with CUDA (the `cuda`
//! feature, NVIDIA's cards; others to come), many times faster than on the processor, so the larger models come back
//! in seconds. Nothing to set up: by default (`auto`) a voice message goes on a card when one has room for it, and on
//! the processor otherwise. Only the server's command line changes that (`polybius transcription device
//! auto|card|processor`, and `polybius transcription busy-file PATH|none`), not the settings.
//!
//! A card is shared, first of all with what trains on it, so it is taken only for the moment a voice message needs
//! it, and only when that leaves the others room:
//!
//! - **Each voice message has a process of its own** (`polybius whisper-worker`), which loads the model onto the card,
//!   transcribes, and exits: nothing of the card stays held between two voice messages. One at a time.
//! - **The card with the most memory free**, of all the server's.
//! - **Not while the busy file is there**: a path on the server named with the command line (a training's marker while
//!   it times itself, say), there and naming no process that ended (a line `pid <n>`).
//! - **Not without room** (`auto`): the model's weights (as 32-bit numbers, the same results as the processor's) and its
//!   work need to be free on the card, and `MARGIN` more beside them for the others. `card` tries it all the same.
//! - **The processor takes over** whenever the card is not to be used, or fails, and the admins see why.
//!
//! Each kernel candle runs is compiled for the card by its driver the first time (`CUDA_CACHE_*`): it keeps them.

use std::{
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use candle_core::Device;
use polybius_protocol::{CardMode, CardUse, SpeechModel};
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
/// What stays free on the card beside the model, for what else runs there, in MiB.
const MARGIN: u64 = 1200;
/// What the model needs beside its weights (the card's context, cuBLAS's workspace, a window's work), in MiB: large v3
/// turbo was seen taking 4,252 MiB in all on an RTX 5060 Ti (its weights 3,086).
const WORKING: u64 = 1300;
/// How long a voice message may take on the card before the processor takes over.
const LONGEST: Duration = Duration::from_secs(5 * 60);

/// One voice message on the card at a time.
static ONE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(tokio::sync::Mutex::default);
/// Where the last voice message was transcribed.
static LAST: Mutex<Option<CardUse>> = Mutex::new(None);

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

/// What a model needs free on the card, in MiB: its weights as 32-bit numbers, and its work.
pub fn need(model: SpeechModel) -> u64 {
    let parameters: u64 = match model {
        SpeechModel::Off => 0,
        SpeechModel::Tiny => 39,
        SpeechModel::Base => 74,
        SpeechModel::Small => 244,
        SpeechModel::Medium => 769,
        SpeechModel::Turbo => 809,
    };
    parameters * 1_000_000 * 4 / (1024 * 1024) + WORKING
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

/// What the worker answers.
#[derive(Serialize, Deserialize)]
struct Answer {
    text: String,
    language: Option<String>,
}

/// Transcribes the recording at `path` on the card, if it may go there now; none if it may not, or failed (the
/// processor takes over: the admins see why).
pub async fn transcribe(
    state: &AppState,
    model: SpeechModel,
    dir: &Path,
    path: &Path,
    language: Option<&str>,
) -> Option<Heard> {
    let _one = ONE.lock().await;
    let card = match which(state, model).await {
        Ok(card) => card,
        Err(why) => {
            remember(why);
            return None;
        }
    };
    match run(card, model, dir, path, language).await {
        Ok(heard) => {
            remember(CardUse::Card);
            Some(heard)
        }
        Err(problem) => {
            tracing::warn!("Transcription on the graphics card failed, the processor takes over: {problem}");
            remember(CardUse::Failed { problem });
            None
        }
    }
}

/// Runs the worker, and reads its answer.
async fn run(card: u32, model: SpeechModel, dir: &Path, path: &Path, language: Option<&str>) -> Result<Heard, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(exe);
    command
        .arg("whisper-worker")
        .arg(card.to_string())
        .arg(model.name())
        .arg(dir)
        .arg(path)
        .arg(language.unwrap_or_default())
        // (The driver keeps the kernels it compiled for the card: room for all of candle's.)
        .env("CUDA_CACHE_MAXSIZE", "4294967296")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(LONGEST, command.output())
        .await
        .map_err(|_| format!("no answer after {} minutes", LONGEST.as_secs() / 60))?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it stopped").trim();
        return Err(said.chars().take(300).collect());
    }
    let answer: Answer = serde_json::from_slice(&out.stdout).map_err(|e| format!("its answer: {e}"))?;
    Ok(Heard { text: answer.text, language: answer.language })
}

/// `polybius whisper-worker <card> <model> <folder> <recording> [language]`: transcribes one recording on the card
/// numbered `card`, prints its transcript (JSON) and exits.
pub fn worker(args: &[String]) -> mabe::Result<()> {
    match work(args) {
        Ok(answer) => {
            println!("{answer}");
            Ok(())
        }
        Err(problem) => mabe::bail!("{problem}"),
    }
}

fn work(args: &[String]) -> Result<String, String> {
    let [card, model, dir, path, rest @ ..] = args else {
        return Err("Usage: polybius whisper-worker CARD MODEL FOLDER RECORDING [LANGUAGE]".into());
    };
    let card: usize = card.parse().map_err(|_| format!("no card {card}"))?;
    let model = SpeechModel::from_name(model).filter(|m| *m != SpeechModel::Off).ok_or(format!("no model {model}"))?;
    let language = rest.first().map(|l| l.trim()).filter(|l| !l.is_empty());
    let device = Device::new_cuda(card).map_err(|e| format!("the card: {e}"))?;
    let audio = super::decode(Path::new(path))?;
    let mut engine = Engine::load(model, Path::new(dir), device)?;
    let forced = language.map(|code| engine.language(code)).transpose()?;
    let heard = engine.transcribe(&audio, forced).map_err(|e| e.to_string())?;
    serde_json::to_string(&Answer { text: heard.text, language: heard.language }).map_err(|e| e.to_string())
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
        assert_eq!(need(SpeechModel::Tiny), 148 + WORKING);
        assert_eq!(need(SpeechModel::Turbo), 3086 + WORKING);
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
