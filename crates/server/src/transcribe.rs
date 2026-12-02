//! Voice messages transcribed on the server itself, so no recording leaves it: Parakeet Redux (Parakeet TDT 0.6B v3
//! with its weights made ternary, open weights under CC BY 4.0), run by Polybius's own code on the processor
//! (`redux`, its products of eight-bit numbers by ternary weights in `kernel`). It hears about twenty-five European
//! languages, the one spoken found by itself, and needs no graphics card.
//!
//! - **One switch** (the Server view's Settings → Transcription, the admins; or `polybius transcription on|off`). On, the
//!   rest is automatic: the model's files (`config.json`, `ternary.json`, `tokenizer.json`, `model.safetensors`) are
//!   downloaded once from its page on Hugging Face into the installation's `models/parakeet-redux/` (each checked
//!   against its size and SHA-256, pinned with the revision, as it comes and as it is loaded), and a process of
//!   its own loads it and keeps it (`worker`). Off, that process ends, and voice messages arrive without a transcript;
//!   their senders can write one.
//! - **A recording** is decoded (WebM or Ogg with Opus: a computer's or an Android phone's; MP4 with AAC: an iPhone's;
//!   WAV), made mono at 16 kHz, its loudness levelled (`level`), cut where the model hears no speech into pieces of
//!   25 seconds at most, and each piece transcribed, word by word with their times.
//! - **Timed blocks** (`blocks`): a transcript is written as its speech and its pauses with their times, a line each,
//!   for voice messages, files and the agents' `transcribe` alike, the quiet before the first word and after the last
//!   included; a recording heard as one block, with no pause, is written as its text alone.
//! - **Agents' files:** an agent transcribes any audio or video file it is given or keeps (`agent_tools::voice`), a part
//!   of a few minutes at a time (`heard_of_part`: only that part decoded into memory), and Polybius keeps nothing
//!   of it.
//! - **The admins' hints** (`hints`): words or phrases to expect, weighed as each transcript is decoded (`boost`); and
//!   their **corrections** (`corrections`), applied to each transcript once made.
//! - **A command of the server's** (`POLYBIUS_TRANSCRIBE`, see `voice`) takes over when it is set.

use std::{
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::{Json, extract::State};
use polybius_protocol::{Correction, Standing, Transcription, access::Act, words::words};

mod blocks;
mod boost;
mod corrections;
mod hints;
mod kernel;
mod level;
pub mod live;
mod redux;
mod worker;
pub use blocks::{clock, plain};
pub use redux::{Said as Heard, Word};
pub use worker::{Part, Progress, Reached, Told, WORKER, worker};
#[cfg(test)]
pub(crate) use worker::{pass, receive, socket_pair};
#[cfg(test)]
pub(crate) use worker::tests::StandIn;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{set_setting, setting},
    error::{ApiError, ApiResult},
};

/// The model, as its folder is named.
const NAME: &str = "parakeet-redux";
/// The model, as it is said.
pub const MODEL: &str = "Parakeet Redux";
/// Where its files are downloaded from (the revision checked against Polybius's own code, never a newer one unread).
const SOURCE: &str = "https://huggingface.co/moondream/parakeet-redux/resolve/2bf128600aac4b16946f7ed8372e56117fe5e23b/";
/// Its files, as its page names them, each with its size in bytes and its SHA-256, as that revision has them: a file
/// that is not exactly that (cut short, or another) is never taken, and is fetched again.
const FILES: [(&str, u64, &str); 4] = [
    ("config.json", 12_988, "503c653b2e3bb788adbcb04f5abdee532d958686564081baeed133ff10143f6e"),
    ("ternary.json", 57_970, "1221c6d3ce901ffe09c089da758a8db8b76189f80cff41c5afc244fc61e2051d"),
    ("tokenizer.json", 1_159_960, "bd321b096832a3f270bd3b2a88823957920f1a5c5ada71114a26ea729d0cbe91"),
    ("model.safetensors", 177_774_490, "78ec25733ee0d0c1586d1346fc86db9d0c2e436e3a8ab1d32a82d1bb8f848d21"),
];
/// How large its files are together, in bytes (to say while they download).
const SIZE: u64 = FILES[0].1 + FILES[1].1 + FILES[2].1 + FILES[3].1;
/// The installation's setting that keeps the switch (`on` or `off`).
const SETTING: &str = "transcription";
/// The engine: the model loaded.
use redux::Redux as Engine;

/// A download's state: the one under way (bytes so far, of how many), and the last one's problem.
type Download = (Option<(u64, u64)>, Option<String>);

/// The download under way, and the last one's problem.
static DOWNLOAD: Mutex<Download> = Mutex::new((None, None));

fn download() -> std::sync::MutexGuard<'static, Download> {
    DOWNLOAD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One download at a time.
static DOWNLOADING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(tokio::sync::Mutex::default);

/// Whether a command of the server's transcribes instead (`voice`).
pub fn by_command() -> bool {
    std::env::var("POLYBIUS_TRANSCRIBE").is_ok_and(|c| !c.trim().is_empty())
}

/// Starts what transcription keeps running: the model's process, and the live recordings' care. The files of the
/// models used before (Whisper's) are removed.
pub fn start(state: &AppState) {
    tidy(&state.layout.models());
    worker::start(state);
    live::start(state);
}

/// Removes the folders of the models no longer used (`whisper-…/`) from `models`.
fn tidy(models: &Path) {
    let Ok(entries) = std::fs::read_dir(models) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("whisper-") && entry.path().is_dir() {
            match std::fs::remove_dir_all(entry.path()) {
                Ok(()) => tracing::info!("Removed the speech-to-text model {name}, no longer used"),
                Err(e) => tracing::warn!("Could not remove {}: {e}", entry.path().display()),
            }
        }
    }
}

/// Whether the switch is on (on unless an admin turned it off).
pub async fn switched_on(state: &AppState) -> bool {
    setting(&state.accounts, SETTING).await.ok().flatten().is_none_or(|kept| kept == "on")
}

/// Whether voice messages are transcribed at all: by a command, or by the model, switched on.
pub async fn on(state: &AppState) -> bool {
    by_command() || switched_on(state).await
}

/// The folder of the model's files.
fn folder(models: &Path) -> PathBuf {
    models.join(NAME)
}

/// The model's tokens' pieces, from its tokenizer, when it is on the disk.
fn pieces(models: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(folder(models).join("tokenizer.json")).ok()?;
    redux::vocabulary(&serde_json::from_str(&text).ok()?).ok()
}

/// Whether the model's files are all on the disk, each of its size (whether each is the right one, `intact` says).
fn downloaded(models: &Path) -> bool {
    FILES.iter().all(|(name, size, _)| std::fs::metadata(folder(models).join(name)).is_ok_and(|m| m.is_file() && m.len() == *size))
}

/// The files found intact (their path, size and time of change), so a file is read through again only once it changed.
static INTACT: LazyLock<Mutex<Vec<(PathBuf, u64, std::time::SystemTime)>>> = LazyLock::new(Mutex::default);

/// Whether the file at `path` is the model's `name` file as the revision has it: its size and its SHA-256 (read through
/// once, then remembered while it stays as it was).
fn intact_file(path: &Path, size: u64, sha256: &str) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let Ok(changed) = meta.modified() else { return false };
    if !meta.is_file() || meta.len() != size {
        return false;
    }
    let known = (path.to_path_buf(), size, changed);
    if INTACT.lock().unwrap_or_else(PoisonError::into_inner).contains(&known) {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(n) => sha2::Digest::update(&mut hasher, &buffer[..n]),
            Err(_) => return false,
        }
    }
    let found = hex(&sha2::Digest::finalize(hasher));
    let right = found == sha256;
    if right {
        INTACT.lock().unwrap_or_else(PoisonError::into_inner).push(known);
    }
    right
}

/// Bytes in lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether every file of the model is intact (see `intact_file`), as it is loaded: one that is not is removed, to be
/// fetched again.
async fn intact(models: &Path) -> bool {
    let dir = folder(models);
    tokio::task::spawn_blocking(move || {
        let mut all = true;
        for (name, size, sha256) in FILES {
            let path = dir.join(name);
            if !intact_file(&path, size, sha256) {
                all = false;
                if path.exists() {
                    tracing::warn!("The speech-to-text model's file {name} is not the one expected: it is fetched again");
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        all
    })
    .await
    .unwrap_or(false)
}

/// Downloads the model's files that are not on the disk yet, or not intact (each to a `.part` first, checked against
/// its size and SHA-256, then renamed). Answers its folder.
async fn ensure(models: &Path) -> Result<PathBuf, String> {
    let dir = folder(models);
    let _one = DOWNLOADING.lock().await;
    if intact(models).await {
        return Ok(dir);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let client = reqwest::Client::new();
    let mut so_far = 0_u64;
    *download() = (Some((0, SIZE)), None);
    let result = async {
        for (name, size, sha256) in FILES {
            let path = dir.join(name);
            // (`intact` removed any file that is not the one expected.)
            if path.is_file() {
                so_far += size;
                continue;
            }
            let url = format!("{SOURCE}{name}");
            let mut response = client.get(&url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
            let part = dir.join(format!("{name}.part"));
            let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
            let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
            let mut got = 0_u64;
            while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
                tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| e.to_string())?;
                sha2::Digest::update(&mut hasher, &chunk);
                got += chunk.len() as u64;
                so_far += chunk.len() as u64;
                download().0 = Some((so_far, SIZE.max(so_far)));
            }
            tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
            drop(file);
            let found = hex(&sha2::Digest::finalize(hasher));
            if got != size || found != sha256 {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(format!(
                    "{name} came as {got} bytes with SHA-256 {found}, where {size} bytes with SHA-256 {sha256} were expected"
                ));
            }
            tokio::fs::rename(&part, &path).await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    }
    .await;
    download().0 = None;
    match result {
        Ok(()) => {
            tracing::info!("The speech-to-text model {NAME} is downloaded");
            Ok(dir)
        }
        Err(e) => {
            let problem = format!("the model could not be downloaded: {e}");
            tracing::warn!("{problem}");
            download().1 = Some(problem.clone());
            worker::download_failed();
            Err(problem)
        }
    }
}

/// Downloads the model in the background, unless a download is under way.
fn download_soon(models: PathBuf) {
    if DOWNLOADING.try_lock().is_err() {
        return;
    }
    tokio::spawn(async move {
        let _ = ensure(&models).await;
    });
}

/// What the recording at `path` says, by the model (waiting for it, if it is busy, loading or kept off by the busy
/// file, until `until`: see `deadline`): no word when it hears no speech.
pub async fn transcript(state: &AppState, path: &Path, until: tokio::time::Instant) -> Result<Heard, String> {
    let ask = worker::Ask { audio: path.to_string_lossy().into_owned(), ..worker::Ask::default() };
    part(state, ask, until).await
}

/// When a recording that starts waiting for the model now stops waiting for it: a voice message's whole time, its
/// transcription live and whole together.
pub fn deadline() -> tokio::time::Instant {
    worker::deadline()
}

/// What a recording says, as a voice message keeps it: its blocks of speech and pauses with their times, a line each,
/// the quiet at its start and end included, or its text alone when it is one block (see `blocks`).
pub fn written(heard: &Heard) -> String {
    blocks::written(&blocks::blocks(&heard.words, heard.from, heard.to), 0.0)
}

/// Fewer words than this a minute of speech is far too few: people say well over a hundred.
const FEWEST_A_MINUTE: f64 = 40.0;
/// Less speech than this, in seconds, is too little to tell.
const ENOUGH_SPEECH: f64 = 20.0;

/// A warning, when what was heard is far too short for how long the model's voice detector heard speech in it (fewer
/// than `FEWEST_A_MINUTE` words a minute of it, over `ENOUGH_SPEECH` seconds at least): much of what was said was
/// likely missed.
#[allow(clippy::cast_precision_loss)]
pub fn too_short(heard: &Heard) -> Option<String> {
    if heard.speech < ENOUGH_SPEECH {
        return None;
    }
    let words = heard.words.len();
    let a_minute = words as f64 / (heard.speech / 60.0);
    (a_minute < FEWEST_A_MINUTE).then(|| {
        format!(
            "Far too short for its length: {words} words for {} of speech ({a_minute:.0} a minute, where people say over \
             a hundred). Much of what was said may be missing.",
            clock(heard.speech)
        )
    })
}

/// What a stretch of a recording says, as blocks with their times, a line each, the quiet at its edges included, even
/// one alone (an agent's `transcribe` of a file).
pub fn lines(heard: &Heard) -> String {
    blocks::lines(&blocks::blocks(&heard.words, heard.from, heard.to), 0.0)
}

/// Where to cut what was heard of a part of a file, from `from` seconds to `until`, so the next part starts at a whole
/// sentence (see `blocks::cut`), looked for in its last minute, or its second half if it is shorter than two (a short
/// part goes on that far at least): how many words to keep, and where the next part starts.
pub fn cut_at_sentence(words: &[Word], from: f64, until: f64) -> (usize, f64) {
    blocks::cut(words, until, ((until - from) / 2.0).min(60.0))
}

/// The model held for an agent's `transcribe` of a file, a part at a time (so that voice messages are heard between
/// two), waiting for it until `until` at most: a model that failed is said at once (see `worker::hold`).
pub async fn hold(state: &AppState, until: tokio::time::Instant) -> Result<worker::Held, String> {
    if !on(state).await {
        return Err("transcription is off".into());
    }
    worker::hold(state, until, true).await
}

/// The admins' hints and corrections, as an agent's file is heard with them: read once, before any of it is heard.
pub async fn hints_and_corrections(state: &AppState) -> (Vec<String>, Vec<Correction>) {
    (hints::kept(state).await, corrections::kept(state).await)
}

/// The admins' `corrections`, applied to `words` (what a call heard, joined: a correction may span two parts).
pub fn correct(corrections: &[Correction], words: &mut Vec<Word>) {
    corrections::apply(corrections, words);
}

/// The part of the open recording (or video) `file`, called `name`, from `from` seconds to `to` (its end if none), heard
/// by the model `held` with the admins' `hints` (the worker reads the very file, handed over to it: see
/// `worker::pass`), without the corrections (see `correct`): with how long the model took (see `worker::Held::ask`).
/// Decoded from the recording's start, never sought in, if `from_start` (it is known not to be). What the worker says
/// of the part before its answer is kept in `told`, as it comes (see `Progress`).
#[allow(clippy::too_many_arguments)]
pub async fn heard_of_part(
    held: worker::Held,
    file: &std::sync::Arc<std::fs::File>,
    name: &str,
    from: f64,
    to: Option<f64>,
    hints: &[String],
    from_start: bool,
    told: worker::Told,
) -> Result<Part, String> {
    let ask = worker::Ask {
        audio: name.to_owned(),
        from,
        to,
        hints: hints.to_vec(),
        file: Some(file.clone()),
        passed: None,
        from_start,
    };
    held.ask(&ask, &told).await.and_then(|heard| heard)
}

/// The transcript of what `ask` names (a part of a recording), by the model, waiting for it until `until`, with the
/// admins' corrections.
async fn part(state: &AppState, ask: worker::Ask, until: tokio::time::Instant) -> Result<Heard, String> {
    let mut heard = heard_part(state, ask, until).await?;
    corrections::apply(&corrections::kept(state).await, &mut heard.words);
    Ok(heard)
}

/// The same, as the model heard it (the admins' hints weighed in), without the corrections (a live recording's part:
/// see `live::finish`).
async fn heard_part(state: &AppState, mut ask: worker::Ask, until: tokio::time::Instant) -> Result<Heard, String> {
    if !on(state).await {
        return Err("transcription is off".into());
    }
    ask.hints = hints::kept(state).await;
    worker::transcribe(state, &ask, until).await
}

/// A transcript in plain text (what the server's command printed), with the admins' corrections (see `corrections`).
pub async fn corrected_text(state: &AppState, text: &str) -> String {
    corrections::apply_to_text(&corrections::kept(state).await, text)
}

/// Where transcription stands now.
async fn standing(state: &AppState) -> Standing {
    if by_command() {
        return Standing::Command;
    }
    if !switched_on(state).await {
        return Standing::Off;
    }
    if let Some((done, total)) = download().0 {
        return Standing::Downloading { done, total };
    }
    if !downloaded(&state.layout.models())
        && let Some(problem) = download().1.clone()
    {
        return Standing::Failed { problem };
    }
    worker::standing(state).await
}

/// What the admins see.
async fn overview(state: &AppState) -> Transcription {
    Transcription {
        on: switched_on(state).await,
        stands: standing(state).await,
        busy_file: worker::busy_file(state).await,
        corrections: corrections::kept(state).await,
        hints: hints::kept(state).await,
    }
}

/// `GET /api/transcription`: how voice messages are transcribed (the admins).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    Ok(Json(overview(&state).await))
}

/// `PUT /api/transcription`: an admin turns transcription on or off. On, the model is downloaded and loaded at once, in
/// the background; off, it is let go of.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<Transcription>,
) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    switch(&state, form.on).await?;
    tracing::info!("{} turned transcription {}", me.username, if form.on { "on" } else { "off" });
    let text = format!("Turned transcription {}.", if form.on { "on" } else { "off" });
    crate::logbook::write_workspace(&state, crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &me.display_name, text))
        .await;
    Ok(Json(overview(&state).await))
}

/// `PUT /api/transcription/corrections`: an admin sets the corrections applied to every transcript (all of them: those
/// left out go).
pub async fn edit_corrections(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(given): Json<Vec<Correction>>,
) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    let given: Vec<Correction> =
        given.into_iter().map(|c| Correction { wrong: c.wrong.trim().to_owned(), right: c.right.trim().to_owned() }).collect();
    polybius_protocol::check_corrections(&given).map_err(|problem| ApiError::BadRequest(problem.into()))?;
    corrections::keep(&state, &given).await?;
    tracing::info!("{} set {} transcription corrections", me.username, given.len());
    let text = format!("Set the transcription's corrections ({}).", given.len());
    crate::logbook::write_workspace(&state, crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &me.display_name, text))
        .await;
    Ok(Json(overview(&state).await))
}

/// `PUT /api/transcription/hints`: an admin sets the hints weighed as every transcript is decoded (all of them: those
/// left out go).
pub async fn edit_hints(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(given): Json<Vec<String>>,
) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    let given: Vec<String> = given.iter().map(|h| hints::cleaned(h)).collect();
    polybius_protocol::check_hints(&given).map_err(|problem| ApiError::BadRequest(problem.into()))?;
    // (Against the model's own pieces, once it is on the disk: a hint it cannot write would never be weighed.)
    let models = state.layout.models();
    if let Ok(Some(vocabulary)) = tokio::task::spawn_blocking(move || pieces(&models)).await
        && let Some(hint) = boost::unspellable(&given, &vocabulary)
    {
        return Err(ApiError::BadRequest(words("“{hint}” holds a character the model never writes.").with("hint", hint)));
    }
    hints::keep(&state, &given).await?;
    tracing::info!("{} set {} transcription hints", me.username, given.len());
    let text = format!("Set the transcription's hints ({}).", given.len());
    crate::logbook::write_workspace(&state, crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &me.display_name, text))
        .await;
    Ok(Json(overview(&state).await))
}

/// Turns transcription on or off, and has the worker follow at once.
async fn switch(state: &AppState, on: bool) -> ApiResult<()> {
    set_setting(&state.accounts, SETTING, Some(if on { "on" } else { "off" })).await?;
    download().1 = None;
    let state = state.clone();
    tokio::spawn(async move { worker::follow(&state).await });
    Ok(())
}

/// `polybius transcription …`: says how voice messages are transcribed, or changes it.
pub async fn command(state: &AppState, words: &[&str]) -> Result<String, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    match words {
        [] => {
            let switch = if switched_on(state).await { "on" } else { "off" };
            let busy = worker::busy_file(state).await;
            let busy = if busy.is_empty() { "none".to_owned() } else { busy };
            Ok(format!(
                "Transcription: {switch} ({MODEL}, on the processor).\nNow: {}\nBusy file: {busy}.\nChange them with \
                 `polybius transcription on|off` and `polybius transcription busy-file PATH|none`.",
                in_words(&standing(state).await),
            ))
        }
        [word @ ("on" | "off")] => {
            switch(state, *word == "on").await.map_err(said)?;
            Ok(if *word == "on" {
                "Transcription is on: the model is downloaded if need be, and loaded."
            } else {
                "Transcription is off: the model is let go of, and voice messages arrive without a transcript."
            }
            .into())
        }
        ["busy-file", path] => worker::set_busy_file(state, path).await,
        _ => Err("Usage: polybius transcription [on|off | busy-file PATH|none]".into()),
    }
}

/// Where transcription stands, in words (for the command line).
fn in_words(standing: &Standing) -> String {
    match standing {
        Standing::Off => "off: voice messages arrive without a transcript.".into(),
        Standing::Command => "a command of the server's transcribes voice messages (POLYBIUS_TRANSCRIBE).".into(),
        Standing::Downloading { done, total } => {
            format!("downloading the model, {} of {} MB.", done / 1_000_000, total / 1_000_000)
        }
        Standing::Loading => "loading the model.".into(),
        Standing::Ready { held } => format!("ready, holding {held} MiB of memory."),
        Standing::Busy => "the busy file is there: the model is not loaded, and voice messages wait.".into(),
        Standing::Failed { problem } => format!("{problem} (tried again shortly)."),
    }
}

// ---- The audio -----------------------------------------------------------------------------------------------------

/// Past this moment of a recording, in seconds, a part is reached by seeking in it (by the container's index, or its
/// frames' headers), not by decoding all that comes before it: a part late in an hour of sound costs what the part does.
pub(crate) const SEEK_PAST: f64 = 10.0;
/// What is decoded on each side of a part, in seconds, so the filter has what it weighs at its edges (cut off once
/// resampled).
const PART_MARGIN: f64 = 0.05;

/// Whether a part from `from` seconds is far into a recording, as `decode_opened` takes it: sought to (or decoded from
/// the recording's start, as one that cannot be sought in), never decoded as near its start.
pub(crate) fn far_into(from: f64) -> bool {
    (from - PART_MARGIN).max(0.0) > SEEK_PAST
}
/// How long before a part a seek lands, in seconds, so the decoder has settled when the part begins (an MP3's bit
/// reservoir, Opus's pre-roll): decoded, not kept.
const SETTLE: f64 = 1.0;

/// The part of a recording from `from` seconds to `to` (its end if none), decoded, mono at the model's 16 kHz. (Only that
/// part is kept and resampled: a part of a long recording, or of an hour of video, costs the memory the part does, not
/// the whole; and a part far into it is sought, not decoded from the start, where the recording allows it.) With
/// how the part was reached (see `decode_opened`).
fn decode(path: &Path, from: f64, to: Option<f64>) -> Result<(Vec<f32>, Reached), String> {
    let open = || {
        let file = std::fs::File::open(path).map_err(|e| format!("Could not open the recording: {e}"))?;
        Ok(Box::new(file) as Box<dyn symphonia::core::io::MediaSource>)
    };
    decode_opened(open, from, to, false, &mut |_| ())
}

/// The same, of a recording open (handed to the worker: see `worker::pass`), read from its start each time, never
/// sought in if `from_start` (it is known not to be); `tell` told how a part far into it is being reached as it goes
/// (see `decode_opened`).
fn decode_file(
    file: &std::fs::File,
    from: f64,
    to: Option<f64>,
    from_start: bool,
    tell: &mut dyn FnMut(Reached),
) -> Result<(Vec<f32>, Reached), String> {
    use std::io::{Seek, SeekFrom};
    let open = || {
        let mut file = file.try_clone().map_err(|e| format!("Could not read the recording: {e}"))?;
        file.seek(SeekFrom::Start(0)).map_err(|e| format!("Could not read the recording: {e}"))?;
        Ok(Box::new(file) as Box<dyn symphonia::core::io::MediaSource>)
    };
    decode_opened(open, from, to, from_start, tell)
}

/// The same, of the recording `open` opens, at its start (once, or twice when the seek fails); with how the part was
/// reached: near the start, decoded from it; sought; or decoded from the start, the seek having failed (the recording
/// cannot be sought in, there at least) or never tried (`from_start`: it is known not to be). Of a part far into it,
/// `tell` is told as it goes: `Reached::Seeking` before the seek, `Reached::Sought` as soon as the seek returns (before
/// the part is decoded), and `Reached::FellBack` before it is decoded from its start.
fn decode_opened(
    open: impl Fn() -> Result<Box<dyn symphonia::core::io::MediaSource>, String>,
    from: f64,
    to: Option<f64>,
    from_start: bool,
    tell: &mut dyn FnMut(Reached),
) -> Result<(Vec<f32>, Reached), String> {
    let start = (from - PART_MARGIN).max(0.0);
    let end = to.map(|to| to + PART_MARGIN);
    let from_its_start = |tell: &mut dyn FnMut(Reached)| {
        tell(Reached::FellBack);
        Ok::<_, String>((decode_part(open()?, start, end, false, &mut || ()), Reached::FellBack))
    };
    let (decoded, reached) = if !far_into(from) {
        (decode_part(open()?, start, end, false, &mut || ()), Reached::Near)
    } else if from_start {
        from_its_start(tell)?
    } else {
        tell(Reached::Seeking);
        let sought = decode_part(open()?, start, end, true, &mut || tell(Reached::Sought));
        match sought {
            // (One that cannot be sought in, or not to before the part, or that fails once sought in: decoded from its
            // start, as any short one is.)
            Err(_) => from_its_start(tell)?,
            decoded => (decoded, Reached::Sought),
        }
    };
    let (wider, rate) = decoded.map_err(|e| format!("Could not decode the recording: {e}"))?;
    let target = redux::RATE as u32;
    let before = from.max(0.0) - start;
    let resampled = resample(&wider, rate, target);
    let length = to.map(|to| (to - from).max(0.0));
    Ok((between(&resampled, target, before, length.map(|length| before + length)).to_vec(), reached))
}

/// The part of `audio` (mono, at `rate` Hz) from `from` seconds to `to` (its end if none).
fn between(audio: &[f32], rate: u32, from: f64, to: Option<f64>) -> &[f32] {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |seconds: f64| ((seconds.max(0.0) * f64::from(rate)) as usize).min(audio.len());
    let start = at(from);
    let end = to.map_or(audio.len(), at).max(start);
    &audio[start..end]
}

/// Decodes the part of any recording Symphonia reads (Opus too) from `from` seconds to `to` (its end if none), its
/// channels mixed down, from the recording's start: only that part is kept, and decoding stops past it. Answers the
/// samples and their rate.
fn decode_from(
    source: Box<dyn symphonia::core::io::MediaSource>,
    from: f64,
    to: Option<f64>,
) -> Result<(Vec<f32>, u32), String> {
    decode_part(source, from, to, false, &mut || ()).map_err(|e| e.to_string())
}

/// The same, sought (`seek`, past `SEEK_PAST`) rather than decoded from the start: `Walked::Unseekable` when the
/// recording cannot be sought in to before the part. `sought` is told as soon as the seek returns.
fn decode_part(
    source: Box<dyn symphonia::core::io::MediaSource>,
    from: f64,
    to: Option<f64>,
    seek: bool,
    sought: &mut dyn FnMut(),
) -> Result<(Vec<f32>, u32), Walked> {
    let mut mono = Vec::new();
    let seek = (seek && from > SEEK_PAST).then_some(Seek { to: from - SETTLE, by: from });
    let rate = walk(source, seek, &AtomicBool::new(false), sought, |frames: &[f32], channels, rate, mut at| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = |seconds: f64| (seconds.max(0.0) * f64::from(rate)) as u64;
        let (first, last) = (index(from), to.map(index));
        for frame in frames.chunks(channels) {
            if at >= first && last.is_none_or(|last| at < last) {
                mono.push(frame.iter().sum::<f32>() / channels as f32);
            }
            at += 1;
        }
        last.is_none_or(|last| at < last)
    })?;
    Ok((mono, rate))
}

/// How long the recording at `path` truly lasts, in milliseconds: its sound decoded and counted, whatever its file
/// says of itself (a recording made in pieces, as a browser's recorder makes it, may say a wrong length, or none).
pub fn measure(path: &Path) -> Result<i64, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Could not open the recording: {e}"))?;
    measure_from(Box::new(file), &AtomicBool::new(false), &mut |_| ())
        .map_err(|e| format!("Could not decode the recording: {e}"))
}

/// The same, of an open file, stopped (an error) as soon as `stop` is set: what asked for it went away. `counted` is
/// told the seconds counted so far as it goes (it may hold the measuring up: see `agent_tools::voice`).
pub fn measure_file(file: std::fs::File, stop: &AtomicBool, counted: &mut dyn FnMut(f64)) -> Result<i64, String> {
    measure_from(Box::new(file), stop, counted).map_err(|e| format!("Could not decode the recording: {e}"))
}

/// How long an open recording says it lasts, in seconds, by what its container declares (its header, its index): read
/// in a moment, never decoded, and taken at its word (a recording made in pieces may declare none, or a wrong one: its
/// true length is `measure_file`'s). None when it declares nothing, or cannot be read.
pub fn declared(file: std::fs::File) -> Option<f64> {
    use symphonia::core::{
        formats::{FormatOptions, TrackType, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
    };
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let format = symphonia::default::get_probe()
        .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let by_duration = track.time_base.zip(track.duration).and_then(|(base, length)| base.calc_duration(length));
    #[allow(clippy::cast_precision_loss)]
    let seconds = match by_duration {
        Some(time) => time.as_secs_f64(),
        None => {
            let rate = track.codec_params.as_ref()?.audio()?.sample_rate?;
            track.num_frames? as f64 / f64::from(rate)
        }
    };
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

/// Whether an open recording of `seconds` can be sought in (to its middle) and decoded there, so that a part far into
/// it is reached without decoding all that comes before it (see `decode`): one that cannot is decoded from its start
/// for each part. Not, if `stop` is set meanwhile.
pub fn seekable(file: std::fs::File, seconds: f64, stop: &AtomicBool) -> bool {
    if seconds <= 2.0 * SEEK_PAST {
        return true;
    }
    let middle = Seek { to: seconds / 2.0, by: seconds / 2.0 + SETTLE };
    walk(Box::new(file), Some(middle), stop, &mut || (), |_: &[f32], _, _, _| false).is_ok()
}

fn measure_from(
    source: Box<dyn symphonia::core::io::MediaSource>,
    stop: &AtomicBool,
    counted: &mut dyn FnMut(f64),
) -> Result<i64, Walked> {
    let mut count: u64 = 0;
    let rate = walk(source, None, stop, &mut || (), |frames: &[f32], channels, rate, _| {
        count += (frames.len() / channels) as u64;
        #[allow(clippy::cast_precision_loss)]
        counted(count as f64 / f64::from(rate.max(1)));
        !stop.load(Ordering::Relaxed)
    })?;
    if stop.load(Ordering::Relaxed) {
        return Err(Walked::Failed("given up".into()));
    }
    Ok(i64::try_from(count * 1000 / u64::from(rate)).unwrap_or(i64::MAX))
}

/// Why a recording was not decoded.
#[derive(Debug)]
enum Walked {
    /// It cannot be sought in, or the seek did not land at or before where it was asked to.
    Unseekable,
    /// It cannot be read (what went wrong).
    Failed(String),
}

impl std::fmt::Display for Walked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Walked::Unseekable => f.write_str("it cannot be sought in"),
            Walked::Failed(problem) => f.write_str(problem),
        }
    }
}

impl From<&str> for Walked {
    fn from(problem: &str) -> Self {
        Walked::Failed(problem.to_owned())
    }
}

/// Where a walk through a recording starts, sought: as near `to` seconds as the recording allows, and at `by` at the
/// latest (what comes from there on is wanted).
#[derive(Clone, Copy)]
struct Seek {
    to: f64,
    by: f64,
}

/// Decodes a recording (the sound of a video too), from its start, or sought (see `Seek`), handing each decoded stretch
/// to `each` (its samples interleaved, its channels' count, its rate, and its first frame's place in the recording,
/// counted at that rate from its first packet, as a walk from the start counts them and its length is measured), until
/// it answers false, or `stop` is set (an error, then); `sought` told as soon as a seek returns. Answers the sample
/// rate.
fn walk(
    source: Box<dyn symphonia::core::io::MediaSource>,
    seek: Option<Seek>,
    stop: &AtomicBool,
    sought: &mut dyn FnMut(),
    mut each: impl FnMut(&[f32], usize, u32, u64) -> bool,
) -> Result<u32, Walked> {
    use symphonia::core::{
        codecs::{audio::AudioDecoderOptions, registry::CodecRegistry},
        common::Tier,
        errors::Error,
        formats::{FormatOptions, SeekMode, SeekTo, TrackType, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
        units::Time,
    };
    let failed = |e: &dyn std::fmt::Display| Walked::Failed(e.to_string());
    let stream = MediaSourceStream::new(source, Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| failed(&e))?;
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
    let track = format.default_track(TrackType::Audio).ok_or("it has no sound")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("it has no sound")?.clone();
    let (id, time_base) = (track.id, track.time_base);
    let mut decoder = codecs.make_audio_decoder(&params, &AudioDecoderOptions::default()).map_err(|e| failed(&e))?;
    // (Where the recording's first packet lies: the samples after a seek are placed from there, as a walk from the
    // start places them, whatever the container says its start is.)
    let mut origin = None;
    if let Some(seek) = seek {
        while origin.is_none() {
            if stop.load(Ordering::Relaxed) {
                return Err(Walked::Failed("given up".into()));
            }
            match format.next_packet() {
                Ok(Some(packet)) if packet.track_id == id => origin = Some(packet.pts),
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return Err(Walked::Unseekable),
            }
        }
        let time = Time::try_from_secs_f64(seek.to.max(0.0)).ok_or(Walked::Unseekable)?;
        format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(id) }).map_err(|_| Walked::Unseekable)?;
        sought();
        decoder.reset();
    }
    let mut frame = Vec::<f32>::new();
    let mut rate = params.sample_rate.unwrap_or(0);
    // (The place of the next frame handed on; after a seek, counted from where the first packet decoded lies.)
    let mut at: u64 = 0;
    let mut placed = seek.is_none();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Walked::Failed("given up".into()));
        }
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // (A recording cut short ends where it is cut.)
            Ok(None) | Err(Error::IoError(_)) => break,
            Err(e) => return Err(failed(&e)),
        };
        if packet.track_id != id {
            continue;
        }
        let there = match (placed, seek, origin) {
            (false, Some(seek), Some(origin)) => {
                let base = time_base.ok_or(Walked::Unseekable)?;
                let seconds = |ts| base.calc_time_saturating(ts).as_secs_f64();
                let there = seconds(packet.pts) - seconds(origin);
                // (Landed past where what is wanted starts: it would be missing.)
                if there > seek.by + 0.001 {
                    return Err(Walked::Unseekable);
                }
                Some(there.max(0.0))
            }
            _ => None,
        };
        match decoder.decode(&packet) {
            Ok(buffer) => {
                rate = buffer.spec().rate();
                if let Some(there) = there {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let first = (there * f64::from(rate)).round() as u64;
                    (at, placed) = (first, true);
                }
                let channels = buffer.spec().channels().count().max(1);
                frame.resize(buffer.samples_interleaved(), 0.0);
                buffer.copy_to_slice_interleaved(&mut frame);
                let going_on = each(&frame, channels, rate, at);
                at += (frame.len() / channels) as u64;
                if !going_on {
                    break;
                }
            }
            Err(Error::DecodeError(_)) => {}
            Err(e) => return Err(failed(&e)),
        }
    }
    if rate == 0 {
        return Err("it has no sample rate".into());
    }
    Ok(rate)
}

/// Resamples from `from` Hz to `to` Hz, with a windowed sinc that cuts what the lower rate cannot hold. The sinc's
/// weights depend only on where an output sample falls between two input ones, which repeats every `to / gcd` samples:
/// they are worked out once for each such place, not for each sample (a long recording is millions of them).
fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() || from == 0 {
        return input.to_vec();
    }
    let ratio = f64::from(to) / f64::from(from);
    let half = 16.0 / (ratio.min(1.0) * 0.95);
    let n = (input.len() as f64 * ratio).floor() as usize;
    let common = gcd(from, to);
    let (phases, step) = (u64::from(to / common), u64::from(from / common));
    // (Rates that share almost nothing would need a table for nearly each sample: those are worked out one by one.)
    if phases > 4096 {
        return (0..n).map(|i| resampled(input, i as f64 / ratio, ratio, half)).collect();
    }
    // For each place between two input samples (its phase): the first input sample weighed, after the one before the
    // output's centre, and the weights, summing to one.
    let tables: Vec<(i64, Vec<f64>)> = (0..phases)
        .map(|phase| {
            let offset = phase as f64 / phases as f64;
            let lo = (offset - half).ceil() as i64;
            let hi = (offset + half).floor() as i64;
            let weights: Vec<f64> = (lo..=hi).map(|k| weight(k as f64 - offset, ratio, half)).collect();
            let total: f64 = weights.iter().sum();
            (lo, weights.into_iter().map(|w| if total == 0.0 { 0.0 } else { w / total }).collect())
        })
        .collect();
    (0..n)
        .map(|i| {
            let at = i as u64 * step;
            let (base, phase) = ((at / phases) as i64, (at % phases) as usize);
            let (lo, weights) = &tables[phase];
            let first = base + lo;
            let last = first + weights.len() as i64 - 1;
            // (Near either end, some of its weights fall outside: it is weighed with those inside alone.)
            if first < 0 || last >= input.len() as i64 {
                return resampled(input, i as f64 / ratio, ratio, half);
            }
            let first = first as usize;
            let sum: f64 = input[first..first + weights.len()].iter().zip(weights).map(|(s, w)| f64::from(*s) * w).sum();
            sum as f32
        })
        .collect()
}

/// One output sample, centred `center` input samples in, weighed from the input samples within `half` of it.
fn resampled(input: &[f32], center: f64, ratio: f64, half: f64) -> f32 {
    let lo = (center - half).ceil().max(0.0) as usize;
    let hi = ((center + half).floor() as usize).min(input.len() - 1);
    let (mut sum, mut weights) = (0.0, 0.0);
    for (j, sample) in input.iter().enumerate().take(hi + 1).skip(lo) {
        let w = weight(j as f64 - center, ratio, half);
        sum += f64::from(*sample) * w;
        weights += w;
    }
    if weights == 0.0 { 0.0 } else { (sum / weights) as f32 }
}

/// The windowed sinc's weight `x` input samples from an output sample's centre.
fn weight(x: f64, ratio: f64, half: f64) -> f64 {
    let pi = std::f64::consts::PI;
    let cutoff = ratio.min(1.0) * 0.95;
    let sinc = if x == 0.0 { 1.0 } else { (pi * x * cutoff).sin() / (pi * x * cutoff) };
    sinc * (0.5 + 0.5 * (pi * x / half).cos())
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_far_too_short_for_its_speech_is_told() {
        let heard = |words: usize, speech: f64| Heard {
            words: (0..words).map(|i| Word { from: i as f64, to: i as f64 + 0.5, text: "word".into() }).collect(),
            speech,
            from: 0.0,
            to: words as f64,
        };
        // 10 words for a minute of speech: far too few.
        let warning = too_short(&heard(10, 60.0)).unwrap();
        assert!(warning.contains("10 words for 1:00 of speech (10 a minute"), "{warning}");
        // The same with a long quiet after them: told still, and the quiet is a pause of its own.
        let quiet = Heard { to: 90.0, ..heard(10, 60.0) };
        assert_eq!(too_short(&quiet), Some(warning));
        assert!(written(&quiet).ends_with("\n[0:09–1:30] …"), "{}", written(&quiet));
        // As many as people say, or too little speech to tell: nothing.
        assert_eq!(too_short(&heard(120, 60.0)), None);
        assert_eq!(too_short(&heard(2, 15.0)), None);
    }

    #[tokio::test]
    async fn only_the_admins_keep_the_corrections() {
        let (state, data, users) = crate::deploy::tests::people("transcription-corrections").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        let correction = |wrong: &str, right: &str| Correction { wrong: wrong.into(), right: right.into() };
        let wanted = vec![correction(" Polybus ", "Polybius"), correction("bo cy", "Bocy")];
        for who in [member, agent] {
            let set = edit_corrections(State(state.clone()), CurrentUser(who.clone()), Json(wanted.clone())).await;
            assert!(matches!(set, Err(ApiError::Forbidden(_))));
        }
        assert!(corrections::kept(&state).await.is_empty());
        // Checked: a wrong spelling twice (whatever its case and spaces), a side with no word.
        for bad in [vec![correction("Bo  Cy", "x"), correction("bo cy", "y")], vec![correction("Bo", "...")]] {
            let set = edit_corrections(State(state.clone()), CurrentUser(admin.clone()), Json(bad)).await;
            assert!(matches!(set, Err(ApiError::BadRequest(_))));
        }
        // Kept trimmed, and shown to the admins; all of them replaced at each change, none taking the setting away.
        let set = edit_corrections(State(state.clone()), CurrentUser(admin.clone()), Json(wanted)).await.unwrap().0;
        let kept = vec![correction("Polybus", "Polybius"), correction("bo cy", "Bocy")];
        assert_eq!(set.corrections, kept);
        assert_eq!(view(State(state.clone()), CurrentUser(admin.clone())).await.unwrap().0.corrections, kept);
        let mut heard = vec![Word { from: 0.0, to: 0.4, text: "polybus!".into() }];
        corrections::apply(&corrections::kept(&state).await, &mut heard);
        assert_eq!(heard[0].text, "Polybius!");
        let cleared = edit_corrections(State(state.clone()), CurrentUser(admin.clone()), Json(vec![])).await.unwrap().0;
        assert!(cleared.corrections.is_empty());
        assert!(corrections::kept(&state).await.is_empty());
        assert_eq!(setting(&state.accounts, corrections::SETTING).await.unwrap(), None);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn only_the_admins_keep_the_hints_and_each_transcript_is_asked_with_them() {
        let (state, data, users) = crate::deploy::tests::people("transcription-hints").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        let wanted: Vec<String> = vec![" Polybius ".into(), "100\u{a0} 000".into()];
        for who in [member, agent] {
            let set = edit_hints(State(state.clone()), CurrentUser(who.clone()), Json(wanted.clone())).await;
            assert!(matches!(set, Err(ApiError::Forbidden(_))));
        }
        assert!(hints::kept(&state).await.is_empty());
        // Checked: a hint twice (whatever its case and spaces), one with no word, one too long.
        for bad in [vec!["Bo  Cy".to_owned(), "bo cy".into()], vec!["...".into()], vec!["x".repeat(101)]] {
            let set = edit_hints(State(state.clone()), CurrentUser(admin.clone()), Json(bad)).await;
            assert!(matches!(set, Err(ApiError::BadRequest(_))));
        }
        // Once the model is on the disk, checked against its pieces too: a character none of them has is refused.
        let tokenizer = folder(&state.layout.models()).join("tokenizer.json");
        std::fs::create_dir_all(tokenizer.parent().unwrap()).unwrap();
        let pieces: Vec<&str> = vec!["<unk>", "▁", "▁poly", "bius", "1", "0", "▁l", "'", "homme", "▁caf", "e\u{301}"];
        let vocab: serde_json::Map<_, _> = pieces.iter().enumerate().map(|(id, p)| ((*p).to_owned(), id.into())).collect();
        std::fs::write(&tokenizer, serde_json::json!({ "model": { "vocab": vocab } }).to_string()).unwrap();
        let set = edit_hints(State(state.clone()), CurrentUser(admin.clone()), Json(vec!["Polybius".into(), "Zoë".into()])).await;
        assert!(matches!(set, Err(ApiError::BadRequest(said)) if said.english() == "“Zoë” holds a character the model never writes."));
        // Kept with their spaces made plain, their accents composed and their apostrophes the model's, shown to the
        // admins; all replaced at each change, none taking the setting away.
        let set = edit_hints(State(state.clone()), CurrentUser(admin.clone()), Json(vec!["L’homme".into(), "Cafe\u{301}".into()])).await;
        assert_eq!(set.unwrap().0.hints, ["L'homme".to_owned(), "Caf\u{e9}".into()]);
        let set = edit_hints(State(state.clone()), CurrentUser(admin.clone()), Json(wanted)).await.unwrap().0;
        let kept = vec!["Polybius".to_owned(), "100 000".into()];
        assert_eq!(set.hints, kept);
        assert_eq!(view(State(state.clone()), CurrentUser(admin.clone())).await.unwrap().0.hints, kept);
        // What the worker is asked carries them (and nothing when there are none: an ask as before).
        let ask = worker::Ask { audio: "a.wav".into(), hints: hints::kept(&state).await, ..worker::Ask::default() };
        assert_eq!(serde_json::to_value(&ask).unwrap()["hints"], serde_json::json!(["Polybius", "100 000"]));
        let cleared = edit_hints(State(state.clone()), CurrentUser(admin.clone()), Json(vec![])).await.unwrap().0;
        assert!(cleared.hints.is_empty());
        assert_eq!(setting(&state.accounts, hints::SETTING).await.unwrap(), None);
        let plain = worker::Ask { audio: "a.wav".into(), hints: hints::kept(&state).await, ..worker::Ask::default() };
        assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"audio":"a.wav","from":0.0,"to":null}"#);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn resampling_by_tables_weighs_each_sample_as_one_by_one() {
        // (Noise, at the rates recordings come in: each output sample as the sinc worked out for it alone gives it.)
        let mut seed = 7_u64;
        let noise: Vec<f32> = (0..20_000)
            .map(|_| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (seed >> 40) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        for from in [48_000, 44_100, 22_050, 8_000] {
            let out = resample(&noise, from, 16_000);
            let ratio = 16_000.0 / f64::from(from);
            let half = 16.0 / (ratio.min(1.0) * 0.95);
            for (i, sample) in out.iter().enumerate().step_by(37) {
                let alone = resampled(&noise, i as f64 / ratio, ratio, half);
                assert!((sample - alone).abs() < 1e-5, "{from} Hz, sample {i}: {sample} against {alone}");
            }
        }
    }

    #[test]
    fn only_the_part_asked_is_decoded_and_resampled() {
        let dir = std::env::temp_dir().join(format!("polybius-part-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Three seconds at 48 kHz: silence, a 1 kHz tone, silence.
        let samples: Vec<i16> = (0..144_000)
            .map(|i| {
                if (48_000..96_000).contains(&i) {
                    ((2.0 * std::f32::consts::PI * i as f32 / 48.0).sin() * 8000.0) as i16
                } else {
                    0
                }
            })
            .collect();
        let mut wav = Vec::new();
        let bytes = (samples.len() * 2) as u32;
        for chunk in [
            &b"RIFF"[..],
            &(36 + bytes).to_le_bytes(),
            b"WAVEfmt ",
            &16_u32.to_le_bytes(),
            &1_u16.to_le_bytes(),
            &1_u16.to_le_bytes(),
            &48_000_u32.to_le_bytes(),
            &96_000_u32.to_le_bytes(),
            &2_u16.to_le_bytes(),
            &16_u16.to_le_bytes(),
            b"data",
            &bytes.to_le_bytes(),
        ] {
            wav.extend_from_slice(chunk);
        }
        wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let path = dir.join("part.wav");
        std::fs::write(&path, wav).unwrap();
        let (whole, _) = decode(&path, 0.0, None).unwrap();
        assert_eq!(whole.len(), 48_000);
        let (part, _) = decode(&path, 1.0, Some(2.0)).unwrap();
        assert_eq!(part.len(), 16_000);
        // (The same samples as the whole one's, but at its edges.)
        for i in (100..15_900).step_by(50) {
            assert!((part[i] - whole[16_000 + i]).abs() < 1e-3, "{i}: {} against {}", part[i], whole[16_000 + i]);
        }
        // (To its end: half a second, give or take the resampler's last sample.)
        assert!((7_999..=8_001).contains(&decode(&path, 2.5, None).unwrap().0.len()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_recording_is_brought_to_16_khz() {
        // A second of a 1 kHz tone at 48 kHz: a third as many samples, the same tone (as many zero crossings).
        let tone: Vec<f32> = (0..48_000).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin()).collect();
        let out = resample(&tone, 48_000, 16_000);
        assert_eq!(out.len(), 16_000);
        let crossings = out.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
        assert!((1990..=2010).contains(&crossings), "{crossings}");
        // What the lower rate cannot hold is cut: a 7.9 kHz tone at 48 kHz all but vanishes.
        let high: Vec<f32> = (0..48_000).map(|i| (2.0 * std::f32::consts::PI * 7_900.0 * i as f32 / 48_000.0).sin()).collect();
        let out = resample(&high, 48_000, 16_000);
        let loudness = out[100..15_900].iter().map(|v| v.abs()).fold(0_f32, f32::max);
        assert!(loudness < 0.25, "{loudness}");
        assert_eq!(resample(&tone[..10], 16_000, 16_000), tone[..10]);
    }

    /// A WAV of 16-bit samples, as a recorder makes it.
    fn wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data = (samples.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16_u32.to_le_bytes());
        out.extend_from_slice(&1_u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16_u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn a_recording_is_decoded_and_its_channels_mixed() {
        // Stereo, left loud and right silent: mono at half.
        let samples: Vec<i16> = (0..4_000).flat_map(|_| [16_384, 0]).collect();
        let (mono, rate) = decode_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples))), 0.0, None).unwrap();
        assert_eq!((mono.len(), rate), (4_000, 8_000));
        assert!(mono.iter().all(|v| (v - 0.25).abs() < 1e-3), "{}", mono[0]);
        assert!(decode_from(Box::new(std::io::Cursor::new(b"not a recording".to_vec())), 0.0, None).is_err());
        // A part alone: only its samples are kept.
        let (part, _) = decode_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples))), 0.125, Some(0.25)).unwrap();
        assert_eq!(part.len(), 1_000);
    }

    #[test]
    fn a_recording_is_measured_by_its_sound() {
        // 1.5 s at 8 kHz, stereo: 1500 ms, whatever the channels.
        let samples: Vec<i16> = (0..12_000).flat_map(|_| [100, -100]).collect();
        let going_on = AtomicBool::new(false);
        let mut counted = 0.0;
        let measured = measure_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples))), &going_on, &mut |s| counted = s);
        assert_eq!(measured.unwrap(), 1_500);
        // (Told what it counted as it went, to the end.)
        assert!((counted - 1.5).abs() < 1e-9, "{counted}");
        let unread = measure_from(Box::new(std::io::Cursor::new(b"not a recording".to_vec())), &going_on, &mut |_| ());
        assert!(unread.is_err());
        // What asked for it went away: it stops, and says so rather than a length.
        let stopped = measure_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples))), &AtomicBool::new(true), &mut |_| ());
        assert!(stopped.unwrap_err().to_string().contains("given up"));
    }

    #[test]
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn a_part_far_into_a_recording_is_sought_and_the_same_as_decoded_from_its_start() {
        // Thirty seconds at 16 kHz, mono, a tone rising all along: each moment its own.
        let samples: Vec<i16> =
            (0..480_000).map(|i| ((i as f32 * (0.01 + i as f32 / 4.8e7)).sin() * 8000.0) as i16).collect();
        let recording = || Box::new(std::io::Cursor::new(wav(16_000, 1, &samples)));
        let (sought, rate) = decode_part(recording(), 20.0, Some(21.5), true, &mut || ()).unwrap();
        let (whole, _) = decode_part(recording(), 20.0, Some(21.5), false, &mut || ()).unwrap();
        assert_eq!((sought.len(), rate), (24_000, 16_000));
        assert_eq!(sought, whole);
        // (It was sought: decoding began a moment before the part, not at the start.)
        let mut began = None;
        walk(recording(), Some(Seek { to: 19.0, by: 20.0 }), &AtomicBool::new(false), &mut || (), |_, _, _, at| {
            began.get_or_insert(at);
            false
        })
        .unwrap();
        assert!(began.is_some_and(|at| at > 15 * 16_000 && at <= 19 * 16_000), "{began:?}");
        // Near the start, nothing is sought.
        assert_eq!(decode_part(recording(), 5.0, Some(6.0), true, &mut || ()).unwrap().0.len(), 16_000);
    }

    #[test]
    fn a_part_far_into_a_recording_that_cannot_be_sought_in_is_decoded_from_its_start_and_said_so() {
        use symphonia::core::io::MediaSource;
        /// A recording read from a source whose length is unknown (as a pipe's is): an Ogg cannot be sought in there.
        struct Unsized(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Unsized {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                std::io::Read::read(&mut self.0, buf)
            }
        }
        impl std::io::Seek for Unsized {
            fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
                std::io::Seek::seek(&mut self.0, to)
            }
        }
        impl MediaSource for Unsized {
            fn is_seekable(&self) -> bool {
                true
            }
            fn byte_len(&self) -> Option<u64> {
                None
            }
        }
        // Thirty seconds of Opus in Ogg, from a file, and from a source of unknown length.
        let bytes = ogg_opus(1500);
        let file = || Ok(Box::new(std::io::Cursor::new(bytes.clone())) as Box<dyn MediaSource>);
        let unsized_ = || Ok(Box::new(Unsized(std::io::Cursor::new(bytes.clone()))) as Box<dyn MediaSource>);
        // (Told it seeks before the seek, and that it sought as soon as the seek returned.)
        let mut told = Vec::new();
        let (sought, reached) = decode_opened(file, 20.0, Some(21.0), false, &mut |r| told.push(r)).unwrap();
        assert_eq!((sought.len(), reached, told), (16_000, Reached::Sought, vec![Reached::Seeking, Reached::Sought]));
        // (Told it falls back before it decodes from the start.)
        let mut told = Vec::new();
        let (decoded, reached) = decode_opened(unsized_, 20.0, Some(21.0), false, &mut |r| told.push(r)).unwrap();
        assert_eq!((decoded.len(), reached), (16_000, Reached::FellBack));
        assert!(told.first() == Some(&Reached::Seeking) && told.last() == Some(&Reached::FellBack), "{told:?}");
        // The same sound either way, within what the decoder started again a moment before may change.
        let energy = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>();
        let sound = energy(&decoded, &vec![0.0; decoded.len()]);
        assert!(sound > 0.0 && energy(&sought, &decoded) < sound * 1e-3, "{} against {sound}", energy(&sought, &decoded));
        // Near the start, nothing is sought, in either.
        let mut told = Vec::new();
        assert_eq!(decode_opened(file, 5.0, Some(6.0), false, &mut |r| told.push(r)).unwrap().1, Reached::Near);
        assert_eq!(decode_opened(unsized_, 5.0, Some(6.0), true, &mut |r| told.push(r)).unwrap().1, Reached::Near);
        assert_eq!(told, []);
        // Known not to be sought in, far into it: decoded from its start, never sought, and told so first.
        let (from_start, reached) = decode_opened(file, 20.0, Some(21.0), true, &mut |r| told.push(r)).unwrap();
        assert_eq!((from_start.len(), reached, told), (16_000, Reached::FellBack, vec![Reached::FellBack]));
    }

    #[test]
    fn a_part_far_into_a_compressed_recording_is_sought_and_placed_as_decoded_from_its_start() {
        // Thirty seconds of MP3, each frame its own (see `mp3`).
        let bytes = mp3(30 * 48_000 / 1152 + 1);
        let recording = || Box::new(std::io::Cursor::new(bytes.clone()));
        let (sought, rate) = decode_part(recording(), 20.0, Some(22.0), true, &mut || ()).unwrap();
        let (whole, _) = decode_part(recording(), 20.0, Some(22.0), false, &mut || ()).unwrap();
        assert_eq!((sought.len(), whole.len(), rate), (96_000, 96_000, 48_000));
        // The same sound at the same place, within what the decoder started again a moment before may change.
        let energy = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>();
        let silence = vec![0.0; whole.len()];
        let sound = energy(&whole, &silence);
        assert!(sound > 0.0);
        assert!(energy(&sought, &whole) < sound * 1e-4, "{} against {sound}", energy(&sought, &whole));
        // (A frame off would be far from it.)
        assert!(energy(&sought[1152..], &whole[..whole.len() - 1152]) > sound * 0.1);
        // It was sought: decoding began a moment before the part, not at the start.
        let mut began = None;
        walk(recording(), Some(Seek { to: 19.0, by: 20.0 }), &AtomicBool::new(false), &mut || (), |_, _, _, at| {
            began.get_or_insert(at);
            false
        })
        .unwrap();
        assert!(began.is_some_and(|at| at > 15 * 48_000 && at <= 20 * 48_000), "{began:?}");
        // And it is said to be seekable.
        let dir = std::env::temp_dir().join(format!("polybius-seekable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("talk.mp3"), &bytes).unwrap();
        assert!(seekable(std::fs::File::open(dir.join("talk.mp3")).unwrap(), 30.0, &AtomicBool::new(false)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An MP3 (MPEG-1 Layer III, 48 kHz, mono, 32 kbit/s, 96 bytes a frame) of `frames` frames (see `mp3_by`).
    fn mp3(frames: usize) -> Vec<u8> {
        mp3_by(frames, |_| 1, false)
    }

    /// An MP3 (MPEG-1 Layer III, 48 kHz, mono) of `frames` frames of 1152 samples, made here, each frame `k` at the bit
    /// rate `rate(k)` says (its index: 1, 32 kbit/s, to 14, 320 kbit/s), as an encoder's variable bit rate makes them;
    /// and, if `reservoir`, each frame's main data after the first begun in the frame before it (its bit reservoir: a
    /// frame landed on by a seek cannot be decoded alone). Each granule holds a single spectral line at 1 (Huffman's
    /// count1 table B), its place and its loudness changing from frame to frame, so that each moment is its own.
    fn mp3_by(frames: usize, rate: impl Fn(usize) -> u32, reservoir: bool) -> Vec<u8> {
        #[derive(Default)]
        struct Bits(Vec<u8>, usize);
        impl Bits {
            fn put(&mut self, value: u32, count: usize) {
                for i in (0..count).rev() {
                    if self.1.is_multiple_of(8) {
                        self.0.push(0);
                    }
                    if value >> i & 1 == 1 {
                        *self.0.last_mut().unwrap() |= 0x80 >> (self.1 % 8);
                    }
                    self.1 += 1;
                }
            }
        }
        const KBITS: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
        // (Each frame's main data room, after its header and side information (21 bytes), and where it starts in all
        // of them laid end to end, where a frame's main data may begin before its own.)
        let rooms: Vec<usize> = (0..frames).map(|k| 3 * KBITS[rate(k) as usize] - 21).collect();
        let starts: Vec<usize> = rooms.iter().scan(0, |at, room| Some(std::mem::replace(at, *at + room))).collect();
        let mut main = vec![0_u8; rooms.iter().sum()];
        let mut sides = Vec::new();
        for (k, start) in starts.iter().enumerate() {
            let back = if reservoir && k > 0 { 8 } else { 0 };
            let mut side = Bits::default();
            side.put(0xFFFB_04C0 | (rate(k) << 12), 32);
            // (The side information: where the main data begins, no private bits, no scale factors shared.)
            side.put(u32::try_from(back).unwrap(), 9);
            side.put(0, 5 + 4);
            let quad = u32::try_from(k % 8).unwrap();
            let gain = 150 + u32::try_from(k / 21).unwrap();
            let length = 4 * (quad + 1) + 1;
            let mut data = Bits::default();
            for _ in 0..2 {
                // (Its main data's length, no big values, the gain, no scale factors, a long block, count1 table B.)
                side.put(length, 12);
                side.put(0, 9);
                side.put(gain, 8);
                side.put(0, 4 + 1 + 15 + 4 + 3 + 1 + 1);
                side.put(1, 1);
                // (Quads of nothing, then one whose first line is 1, positive.)
                for _ in 0..quad {
                    data.put(15, 4);
                }
                data.put(15 - 8, 4);
                data.put(0, 1);
            }
            let at = start - back;
            main[at..at + data.0.len()].copy_from_slice(&data.0);
            sides.push(side.0);
        }
        let mut out = Vec::new();
        for (k, side) in sides.into_iter().enumerate() {
            out.extend(side);
            out.extend(&main[starts[k]..starts[k] + rooms[k]]);
        }
        out
    }

    /// An Ogg Opus recording (mono, with the usual 312 samples of pre-skip) of `packets` packets of 20 ms, made here:
    /// each a CELT frame of bytes drawn at random (any bytes are a frame its decoder reads), so that each moment is its
    /// own; half a second a page.
    fn ogg_opus(packets: usize) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.extend([1, 1]);
        head.extend(312_u16.to_le_bytes());
        head.extend(48_000_u32.to_le_bytes());
        head.extend([0, 0, 0]);
        let mut tags = b"OpusTags".to_vec();
        tags.extend(4_u32.to_le_bytes());
        tags.extend(b"test");
        tags.extend(0_u32.to_le_bytes());
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut byte = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed.to_le_bytes()[3]
        };
        // (Configuration 31, CELT alone at 48 kHz, 20 ms; mono; one frame.)
        let audio: Vec<Vec<u8>> = (0..packets).map(|_| std::iter::once(0xF8).chain((0..80).map(|_| byte())).collect()).collect();
        let mut pages = vec![(vec![head], 0), (vec![tags], 0)];
        for (i, page) in audio.chunks(25).enumerate() {
            pages.push((page.to_vec(), u64::try_from((i * 25 + page.len()) * 960).unwrap()));
        }
        ogg(&pages)
    }

    /// An Ogg stream of `pages`, each its packets and its granule position.
    fn ogg(pages: &[(Vec<Vec<u8>>, u64)]) -> Vec<u8> {
        let crc = |data: &[u8]| {
            let mut crc = 0_u32;
            for byte in data {
                crc ^= u32::from(*byte) << 24;
                for _ in 0..8 {
                    crc = if crc & 0x8000_0000 == 0 { crc << 1 } else { crc << 1 ^ 0x04C1_1DB7 };
                }
            }
            crc
        };
        let mut out = Vec::new();
        for (i, (packets, granule)) in pages.iter().enumerate() {
            let mut lacing = Vec::new();
            for packet in packets {
                lacing.extend(std::iter::repeat_n(255_u8, packet.len() / 255));
                lacing.push(u8::try_from(packet.len() % 255).unwrap());
            }
            let kind = match i {
                0 => 2,
                _ if i + 1 == pages.len() => 4,
                _ => 0,
            };
            let mut page = b"OggS".to_vec();
            page.extend([0, kind]);
            page.extend(granule.to_le_bytes());
            page.extend(1_u32.to_le_bytes());
            page.extend(u32::try_from(i).unwrap().to_le_bytes());
            page.extend([0; 4]);
            page.push(u8::try_from(lacing.len()).unwrap());
            page.extend(lacing);
            page.extend(packets.concat());
            let sum = crc(&page);
            page[22..26].copy_from_slice(&sum.to_le_bytes());
            out.extend(page);
        }
        out
    }

    /// Whether the part of `bytes` (a recording at `rate` Hz, of frames of `frame` samples) from 20 to 22 seconds was
    /// sought in (else it cannot be, and is decoded from its start): sought, it is the same as decoded from its start,
    /// within what the decoder started again a moment before may change, and far from it a frame off.
    fn sought_as_decoded(bytes: &[u8], rate: u32, frame: usize) -> bool {
        let recording = || Box::new(std::io::Cursor::new(bytes.to_vec()));
        let (whole, _) = decode_part(recording(), 20.0, Some(22.0), false, &mut || ()).unwrap();
        assert_eq!(whole.len(), 2 * rate as usize);
        let sought = match decode_part(recording(), 20.0, Some(22.0), true, &mut || ()) {
            Ok((sought, _)) => sought,
            Err(Walked::Unseekable) => return false,
            Err(e) => panic!("{e}"),
        };
        assert_eq!(sought.len(), whole.len());
        let energy = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum::<f32>();
        let sound = energy(&whole, &vec![0.0; whole.len()]);
        assert!(sound > 0.0);
        assert!(energy(&sought, &whole) < sound * 1e-4, "{} against {sound}", energy(&sought, &whole));
        let off = energy(&sought[frame..], &whole[..whole.len() - frame]);
        assert!(off > sound * 0.1, "{off} against {sound}");
        true
    }

    #[test]
    fn a_part_far_into_an_mp3_of_variable_bit_rate_with_a_bit_reservoir_is_sought_or_decoded_as_from_its_start() {
        // Thirty seconds of MP3, its frames of five bit rates in turn, each frame's main data begun in the one before.
        let bytes = mp3_by(30 * 48_000 / 1152 + 1, |k| 1 + u32::try_from(k * 7 % 5).unwrap(), true);
        assert!(sought_as_decoded(&bytes, 48_000, 1152));
    }

    #[test]
    fn a_part_far_into_an_ogg_opus_recording_is_sought_or_decoded_as_from_its_start() {
        // Thirty seconds of Opus in Ogg.
        assert!(sought_as_decoded(&ogg_opus(1500), 48_000, 960));
    }

    #[test]
    fn the_model_is_kept_in_its_folder_and_the_others_removed() {
        let models = std::env::temp_dir().join(format!("polybius-models-{}", std::process::id()));
        assert_eq!(folder(&models), models.join("parakeet-redux"));
        assert!(!downloaded(&models));
        // A file cut short, or of the right size but another, is not the model's: never taken, and removed at load.
        let dir = folder(&models);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size, _) in FILES.iter().take(3) {
            std::fs::write(dir.join(name), vec![b' '; usize::try_from(*size).unwrap()]).unwrap();
        }
        std::fs::write(dir.join(FILES[3].0), b"cut short").unwrap();
        assert!(!downloaded(&models));
        let (name, size, sha256) = FILES[0];
        assert!(!intact_file(&dir.join(name), size, sha256));
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert!(!rt.block_on(intact(&models)));
        assert!(FILES.iter().all(|(name, _, _)| !dir.join(name).exists()), "each file found wrong is removed");
        // One that is what it should be is taken (the sum of a known file stands in for it here).
        let known = dir.join("known");
        std::fs::write(&known, b"abc").unwrap();
        assert!(intact_file(&known, 3, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!intact_file(&known, 4, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(SIZE, 179_005_408);
        std::fs::remove_dir_all(&dir).unwrap();
        for name in ["whisper-base", "whisper-large-v3-turbo", "parakeet-redux", "browser"] {
            std::fs::create_dir_all(models.join(name)).unwrap();
        }
        tidy(&models);
        let mut left: Vec<String> =
            std::fs::read_dir(&models).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["browser", "parakeet-redux"]);
        std::fs::remove_dir_all(&models).unwrap();
    }

    /// A recording transcribed for real, when the model's files are at hand (`POLYBIUS_REDUX_TEST`: the folder of its
    /// files, with a recording `sample.wav` of known words beside it, `sample.txt`).
    #[test]
    #[ignore = "needs the model's files"]
    fn a_recording_is_transcribed() {
        let dir = PathBuf::from(std::env::var("POLYBIUS_REDUX_TEST").expect("POLYBIUS_REDUX_TEST"));
        let engine = Engine::load(&dir).unwrap();
        let (mut audio, _) = decode(&dir.join("sample.wav"), 0.0, None).unwrap();
        level::level(&mut audio);
        let heard = engine.transcribe(&audio, &boost::Boost::default()).unwrap();
        let text = heard.text();
        // Each word in its place: in order, within the recording, none longer than a few seconds.
        let length = audio.len() as f64 / 16_000.0;
        assert!(heard.words.windows(2).all(|w| w[0].from <= w[1].from), "{:?}", heard.words);
        assert!(heard.words.iter().all(|w| w.from >= 0.0 && w.to <= length + 0.2 && w.to - w.from < 5.0), "{:?}", heard.words);
        let expected = std::fs::read_to_string(dir.join("sample.txt")).unwrap();
        // (Word for word; models differ in their commas.)
        let words = |text: &str| -> Vec<String> {
            text.split_whitespace()
                .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase())
                .filter(|w| !w.is_empty())
                .collect()
        };
        assert_eq!(words(&text), words(&expected), "{text}");
    }

    /// A long recording transcribed for real as the agents' `transcribe` hears a file, in parts of five minutes each
    /// ending at a whole sentence, when one is at hand (`POLYBIUS_REDUX_LONG`: a folder with the recording, `long.*`,
    /// and `expected.txt`: a stretch, `FROM TO` in seconds, on its first line, then what its blocks must hold, a line
    /// each; and the hints to weigh, a line each, in `hints.txt` if there are any), with the model's files
    /// (`POLYBIUS_REDUX_TEST`).
    #[test]
    #[ignore = "needs the model's files and a long recording"]
    #[allow(clippy::cast_precision_loss)]
    fn a_long_recording_holds_what_was_said() {
        let model = PathBuf::from(std::env::var("POLYBIUS_REDUX_TEST").expect("POLYBIUS_REDUX_TEST"));
        let dir = PathBuf::from(std::env::var("POLYBIUS_REDUX_LONG").expect("POLYBIUS_REDUX_LONG"));
        let recording = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.file_stem().is_some_and(|s| s == "long"))
            .expect("long.*");
        let expected = std::fs::read_to_string(dir.join("expected.txt")).unwrap();
        let mut lines = expected.lines();
        let stretch: Vec<f64> = lines.next().unwrap().split_whitespace().map(|n| n.parse().unwrap()).collect();
        let engine = Engine::load(&model).unwrap();
        let hints = std::fs::read_to_string(dir.join("hints.txt")).map(|t| polybius_protocol::parse_hints(&t).unwrap());
        let boost = engine.boost(&hints.unwrap_or_default());
        let total = measure(&recording).unwrap() as f64 / 1000.0;
        let (part, started) = (5.0 * 60.0, std::time::Instant::now());
        let (mut at, mut words) = (0.0, Vec::new());
        // (Up to the part that holds the stretch's end: those after it change nothing in it.)
        while at < total && at < stretch[1] {
            let until = (at + part).min(total);
            let (mut audio, _) = decode(&recording, at, Some(until)).unwrap();
            level::level(&mut audio);
            let mut heard = engine.transcribe(&audio, &boost).unwrap();
            for word in &mut heard.words {
                word.from += at;
                word.to += at;
            }
            let (kept, next) =
                if until < total { cut_at_sentence(&heard.words, at, until) } else { (heard.words.len(), until) };
            heard.words.truncate(kept);
            words.append(&mut heard.words);
            at = if next > at { next } else { until };
        }
        eprintln!("{at:.0} s heard in {:.0} s", started.elapsed().as_secs_f64());
        // The blocks that overlap the stretch, as the transcript writes them.
        let said = lines_of(&Heard { words, speech: 0.0, from: 0.0, to: at }, stretch[0], stretch[1]);
        eprintln!("{said}");
        for wanted in lines.map(str::trim).filter(|l| !l.is_empty()) {
            assert!(said.contains(wanted), "{wanted:?} is not in {said:?}");
        }
    }

    /// The transcript's lines (`lines`) whose blocks overlap `from` to `to`, for a person to read.
    fn lines_of(heard: &Heard, from: f64, to: f64) -> String {
        lines(heard)
            .lines()
            .filter(|line| {
                let times = line.trim_start_matches('[').split(']').next().unwrap_or_default();
                let seconds = |t: &str| t.split(':').fold(0.0, |all, n| all * 60.0 + n.parse::<f64>().unwrap_or(0.0));
                times.split_once('–').is_some_and(|(a, b)| seconds(b) > from && seconds(a) < to)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
