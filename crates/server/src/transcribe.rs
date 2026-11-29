//! Voice messages transcribed on the server itself, so no recording leaves it: Whisper large v3 turbo (OpenAI's
//! speech-to-text model, open weights under the MIT licence), run in Rust (candle, through `whisper`) on the server's
//! graphics card, in 16-bit numbers. One model, in one place: no smaller one, and never the processor.
//!
//! - **One switch** (the Server view's Settings → Transcription, the admins; or `polybius transcription on|off`). On, the rest is
//!   automatic: the model's files (`config.json`, `tokenizer.json`, `model.safetensors`) are downloaded once from its
//!   page on Hugging Face into the installation's `models/whisper-large-v3-turbo/`, and it is loaded onto the card
//!   with the most memory free, where it stays (`card`). Off, it leaves the card, and voice messages arrive without a
//!   transcript; their senders can write one. When the card fails, they arrive without one too.
//! - **A recording** is decoded (WebM or Ogg with Opus: a computer's or an Android phone's; MP4 with AAC: an iPhone's;
//!   WAV), made mono at 16 kHz, cut into 30-second windows, and each window is transcribed greedily in the language
//!   Whisper hears in it; a window it hears no speech in gives nothing.
//! - **Agents' files:** an agent transcribes any audio or video file it is given or keeps (`agent_tools::voice`), a part
//!   of a few minutes at a time (`transcript_of_part`: only that part decoded into memory), and Polybius keeps nothing
//!   of it.
//! - **A command of the server's** (`POLYBIUS_TRANSCRIBE`, see `voice`) takes over when it is set.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

use axum::{Json, extract::State};
use candle_core::{D, DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{self as m, Config};
use polybius_protocol::{Standing, Transcription, access::Act};

mod card;
pub mod live;
pub use card::worker;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{set_setting, setting},
    error::ApiResult,
};

/// The model, as its files are named.
const NAME: &str = "large-v3-turbo";
/// The model, as it is said.
pub const MODEL: &str = "Whisper large-v3-turbo";
/// Where its files are downloaded from.
const SOURCE: &str = "https://huggingface.co/openai/whisper-large-v3-turbo/resolve/main/";
/// Its files, as its page names them.
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];
/// About how large its files are, in bytes (to say while they download).
const SIZE: u64 = 1_618_000_000;
/// The installation's setting that keeps the switch (`on` or `off`).
const SETTING: &str = "transcription";
/// The most tokens a 30-second window gives (Whisper's text context is 448: half for the text, as its own code does).
const MOST_TOKENS: usize = 224;
/// The most tokens of a prompt (the rest of the context, less the prompt's own token and the four that start a window).
const MOST_PROMPT: usize = 448 - MOST_TOKENS - 5;
/// The token before a prompt.
const PREVIOUS: &str = "<|startofprev|>";
/// Past this likelihood of no speech in a window, it gives nothing (Whisper's own threshold).
const NO_SPEECH: f64 = m::NO_SPEECH_THRESHOLD;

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

/// Starts what transcription keeps running: the model on the card, and the live recordings' care. The other models'
/// files, from when there were several, are removed.
pub fn start(state: &AppState) {
    tidy(&state.layout.models());
    card::start(state);
    live::start(state);
}

/// Removes the folders of the models no longer used (`whisper-base/`…) from `models`.
fn tidy(models: &Path) {
    let Ok(entries) = std::fs::read_dir(models) else { return };
    let ours = format!("whisper-{NAME}");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("whisper-") && name != ours && entry.path().is_dir() {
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

/// Whether voice messages are transcribed at all: by a command, or by the model, switched on in a Polybius built to
/// run it.
pub async fn on(state: &AppState) -> bool {
    by_command() || (card::BUILT && switched_on(state).await)
}

/// The folder of the model's files.
fn folder(models: &Path) -> PathBuf {
    models.join(format!("whisper-{NAME}"))
}

/// Whether the model's files are all on the disk.
fn downloaded(models: &Path) -> bool {
    FILES.iter().all(|f| folder(models).join(f).is_file())
}

/// Downloads the model's files if they are not on the disk yet (each to a `.part` first, then renamed). Answers its
/// folder.
async fn ensure(models: &Path) -> Result<PathBuf, String> {
    let dir = folder(models);
    if downloaded(models) {
        return Ok(dir);
    }
    let _one = DOWNLOADING.lock().await;
    if downloaded(models) {
        return Ok(dir);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let client = reqwest::Client::new();
    let mut so_far = 0_u64;
    *download() = (Some((0, SIZE)), None);
    let result = async {
        for name in FILES {
            let path = dir.join(name);
            if path.is_file() {
                so_far += tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
                continue;
            }
            let url = format!("{SOURCE}{name}");
            let mut response = client.get(&url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
            let part = dir.join(format!("{name}.part"));
            let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
            while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
                tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| e.to_string())?;
                so_far += chunk.len() as u64;
                download().0 = Some((so_far, SIZE.max(so_far)));
            }
            tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
            drop(file);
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
            card::download_failed();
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

/// The transcript of the recording at `path`, by the model on the card (waiting for it there, if it is loading or the
/// busy file keeps it off). Empty when it hears no speech.
pub async fn transcript(state: &AppState, path: &Path) -> Result<String, String> {
    transcript_in(state, path, None).await.map(|heard| heard.text)
}

/// A recording's transcript, and the language it was heard in (`fr`), when the model said.
#[derive(Debug)]
pub struct Heard {
    pub text: String,
    pub language: Option<String>,
}

/// The transcript of the part of the recording (or video) at `path` from `from` seconds to `to` (its end if none), in
/// `language` if given, by the model on the card (waiting for it there): for an agent's `transcribe` of a file, a part
/// at a time, so that voice messages are heard between two.
pub async fn transcript_of_part(
    state: &AppState,
    path: &Path,
    from: f64,
    to: Option<f64>,
    language: Option<&str>,
) -> Result<Heard, String> {
    let ask = card::Ask {
        audio: path.to_string_lossy().into_owned(),
        from,
        to,
        language: language.map(str::to_owned),
        ..card::Ask::default()
    };
    part(state, ask, true).await.and_then(|heard| heard.ok_or_else(|| "the model is not on the graphics card".into()))
}

/// `transcript`, in the language `language` (`fr`, as Whisper names it) if given, rather than the one the model takes
/// it to be: one taken for another is translated, or cut short, rather than written down.
pub async fn transcript_in(state: &AppState, path: &Path, language: Option<&str>) -> Result<Heard, String> {
    let ask =
        card::Ask { audio: path.to_string_lossy().into_owned(), language: language.map(str::to_owned), ..card::Ask::default() };
    part(state, ask, true).await.and_then(|heard| heard.ok_or_else(|| "the model is not on the graphics card".into()))
}

/// The transcript of what `ask` names (a part of a recording), by the model on the card: if it is not there now, none,
/// unless `wait`, which waits for it (`card::WAIT` at most).
async fn part(state: &AppState, mut ask: card::Ask, wait: bool) -> Result<Option<Heard>, String> {
    if !on(state).await {
        return Err("transcription is off".into());
    }
    ask.prompt = names(state).await;
    card::transcribe(state, &ask, wait).await
}

/// The names a voice message may say, as they are spelt, read anew for each transcription (it costs next to nothing,
/// so a channel made or a person who joined a moment ago is heard right): the workspace's name, its people's and
/// agents' names and handles, its channels' names (archived ones left out). Whisper is told them before it listens.
pub async fn names(state: &AppState) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_owned());
        }
    };
    if let Ok(space) = crate::space::space(&state.db).await {
        add(&space.name);
    }
    let mut users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    users.retain(|u| !u.removed);
    // (People first, then agents: what is cut, if anything, is the end.)
    users.sort_by_key(|u| u.is_agent);
    for user in &users {
        add(&user.display_name);
        add(&user.username);
    }
    for channel in crate::chat::all_channels(&state.db).await.unwrap_or_default() {
        if channel.kind == polybius_protocol::ChannelKind::Channel && channel.archived_at.is_none() {
            add(&channel.display_name);
            add(&channel.name);
        }
    }
    if names.is_empty() { String::new() } else { format!("{}.", names.join(", ")) }
}

/// Where transcription stands now.
async fn standing(state: &AppState) -> Standing {
    if by_command() {
        return Standing::Command;
    }
    if !switched_on(state).await {
        return Standing::Off;
    }
    if !card::BUILT {
        return Standing::NotBuilt;
    }
    if let Some((done, total)) = download().0 {
        return Standing::Downloading { done, total };
    }
    if !downloaded(&state.layout.models())
        && let Some(problem) = download().1.clone()
    {
        return Standing::Failed { problem };
    }
    card::standing(state).await
}

/// What the admins see.
async fn overview(state: &AppState) -> Transcription {
    Transcription { on: switched_on(state).await, stands: standing(state).await, busy_file: card::busy_file(state).await }
}

/// `GET /api/transcription`: how voice messages are transcribed (the admins).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    Ok(Json(overview(&state).await))
}

/// `PUT /api/transcription`: an admin turns transcription on or off. On, the model is downloaded and put on the card
/// at once, in the background; off, it leaves the card.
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

/// Turns transcription on or off, and has the card follow at once.
async fn switch(state: &AppState, on: bool) -> ApiResult<()> {
    set_setting(&state.accounts, SETTING, Some(if on { "on" } else { "off" })).await?;
    download().1 = None;
    let state = state.clone();
    tokio::spawn(async move { card::follow(&state).await });
    Ok(())
}

/// `polybius transcription …`: says how voice messages are transcribed, or changes it.
pub async fn command(state: &AppState, words: &[&str]) -> Result<String, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    match words {
        [] => {
            let switch = if switched_on(state).await { "on" } else { "off" };
            let busy = card::busy_file(state).await;
            let busy = if busy.is_empty() { "none".to_owned() } else { busy };
            Ok(format!(
                "Transcription: {switch} (Whisper {NAME}, on a graphics card).\nNow: {}\nCards: {}.\nBusy file: {busy}.\nChange \
                 them with `polybius transcription on|off` and `polybius transcription busy-file PATH|none`.",
                in_words(&standing(state).await),
                card::cards_in_words().await,
            ))
        }
        [word @ ("on" | "off")] => {
            switch(state, *word == "on").await.map_err(said)?;
            Ok(if *word == "on" {
                "Transcription is on: the model is downloaded if need be, and loaded onto the graphics card with the most \
                 memory free."
            } else {
                "Transcription is off: the model leaves the graphics card, and voice messages arrive without a transcript."
            }
            .into())
        }
        ["busy-file", path] => card::set_busy_file(state, path).await,
        _ => Err("Usage: polybius transcription [on|off | busy-file PATH|none]".into()),
    }
}

/// Where transcription stands, in words (for the command line).
fn in_words(standing: &Standing) -> String {
    match standing {
        Standing::Off => "off: voice messages arrive without a transcript.".into(),
        Standing::Command => "a command of the server's transcribes voice messages (POLYBIUS_TRANSCRIBE).".into(),
        Standing::NotBuilt => "this Polybius was built without CUDA: it cannot run the model.".into(),
        Standing::Downloading { done, total } => {
            format!("downloading the model, {} of {} MB.", done / 1_000_000, total / 1_000_000)
        }
        Standing::NoCard => "no graphics card answered.".into(),
        Standing::Loading { card } => format!("loading onto graphics card {card}."),
        Standing::Ready { card, held } => format!("ready on graphics card {card}, holding {held} MiB of it."),
        Standing::Busy => "the busy file is there: the model is off the card, and voice messages wait.".into(),
        Standing::Failed { problem } => format!("{problem} (tried again shortly)."),
    }
}

// ---- The audio -----------------------------------------------------------------------------------------------------

/// The part of a recording from `from` seconds to `to` (its end if none), decoded, mono at Whisper's 16 kHz. (Only that
/// part is kept and resampled: a part of a long recording, or of an hour of video, costs the memory the part does, not
/// the whole.)
fn decode(path: &Path, from: f64, to: Option<f64>) -> Result<Vec<f32>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Could not open the recording: {e}"))?;
    // (A little more on each side, so the filter has what it weighs at the part's edges; cut off once resampled.)
    let margin = 0.05;
    let start = (from - margin).max(0.0);
    let (wider, rate) = decode_from(Box::new(file), start, to.map(|to| to + margin))
        .map_err(|e| format!("Could not decode the recording: {e}"))?;
    let target = m::SAMPLE_RATE as u32;
    let before = from.max(0.0) - start;
    let resampled = resample(&wider, rate, target);
    let length = to.map(|to| (to - from).max(0.0));
    Ok(between(&resampled, target, before, length.map(|length| before + length)).to_vec())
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
/// channels mixed down: only that part is kept, and decoding stops past it. Answers the samples and their rate.
fn decode_from(
    source: Box<dyn symphonia::core::io::MediaSource>,
    from: f64,
    to: Option<f64>,
) -> Result<(Vec<f32>, u32), String> {
    let mut mono = Vec::new();
    let mut at: u64 = 0;
    let rate = walk(source, |frames: &[f32], channels, rate| {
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
    measure_from(Box::new(file)).map_err(|e| format!("Could not decode the recording: {e}"))
}

fn measure_from(source: Box<dyn symphonia::core::io::MediaSource>) -> Result<i64, String> {
    let mut count: u64 = 0;
    let rate = walk(source, |frames: &[f32], channels, _| {
        count += (frames.len() / channels) as u64;
        true
    })?;
    Ok(i64::try_from(count * 1000 / u64::from(rate)).unwrap_or(i64::MAX))
}

/// Decodes a recording (the sound of a video too), handing each decoded stretch to `each` (its samples interleaved, its
/// channels' count and its rate), until it answers false. Answers the sample rate.
fn walk(
    source: Box<dyn symphonia::core::io::MediaSource>,
    mut each: impl FnMut(&[f32], usize, u32) -> bool,
) -> Result<u32, String> {
    use symphonia::core::{
        codecs::{audio::AudioDecoderOptions, registry::CodecRegistry},
        common::Tier,
        errors::Error,
        formats::{FormatOptions, TrackType, probe::Hint},
        io::MediaSourceStream,
        meta::MetadataOptions,
    };
    let stream = MediaSourceStream::new(source, Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| e.to_string())?;
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
    let track = format.default_track(TrackType::Audio).ok_or("it has no sound")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("it has no sound")?.clone();
    let id = track.id;
    let mut decoder = codecs.make_audio_decoder(&params, &AudioDecoderOptions::default()).map_err(|e| e.to_string())?;
    let mut frame = Vec::<f32>::new();
    let mut rate = params.sample_rate.unwrap_or(0);
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // (A recording cut short ends where it is cut.)
            Ok(None) | Err(Error::IoError(_)) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => {
                rate = buffer.spec().rate();
                let channels = buffer.spec().channels().count().max(1);
                frame.resize(buffer.samples_interleaved(), 0.0);
                buffer.copy_to_slice_interleaved(&mut frame);
                if !each(&frame, channels, rate) {
                    break;
                }
            }
            Err(Error::DecodeError(_)) => {}
            Err(e) => return Err(e.to_string()),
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

/// The mel filters Whisper was trained with (librosa's, Slaney's scale and norm): `mels` rows of `n_fft / 2 + 1`.
fn mel_filters(mels: usize, n_fft: usize, rate: f64) -> Vec<f32> {
    const F_SP: f64 = 200.0 / 3.0;
    const MIN_LOG_HZ: f64 = 1000.0;
    let min_log_mel = MIN_LOG_HZ / F_SP;
    let log_step = 6.4_f64.ln() / 27.0;
    let to_mel = |hz: f64| {
        if hz >= MIN_LOG_HZ { min_log_mel + (hz / MIN_LOG_HZ).ln() / log_step } else { hz / F_SP }
    };
    let to_hz = |mel: f64| {
        if mel >= min_log_mel { MIN_LOG_HZ * (log_step * (mel - min_log_mel)).exp() } else { F_SP * mel }
    };
    let bins = n_fft / 2 + 1;
    let (lo, hi) = (to_mel(0.0), to_mel(rate / 2.0));
    let points: Vec<f64> = (0..mels + 2).map(|i| to_hz(lo + (hi - lo) * i as f64 / (mels + 1) as f64)).collect();
    let mut filters = vec![0_f32; mels * bins];
    for mel in 0..mels {
        let (left, center, right) = (points[mel], points[mel + 1], points[mel + 2]);
        let norm = 2.0 / (right - left);
        for bin in 0..bins {
            let hz = bin as f64 * rate / n_fft as f64;
            let rising = (hz - left) / (center - left);
            let falling = (right - hz) / (right - center);
            filters[mel * bins + bin] = (rising.min(falling).max(0.0) * norm) as f32;
        }
    }
    filters
}

// ---- The tokens ----------------------------------------------------------------------------------------------------

/// Whisper's tokens, as its `tokenizer.json` gives them: each text token's bytes (GPT-2's byte-level encoding), and the
/// special ones by name.
struct Tokens {
    bytes: HashMap<u32, Vec<u8>>,
    special: HashMap<String, u32>,
    /// Each text token's id by its GPT-2 characters, and each merge's rank (the earlier, the sooner it is made), to
    /// write a text as tokens (`encode`).
    ids: HashMap<String, u32>,
    merges: HashMap<(String, String), usize>,
    /// GPT-2's printable character for each byte.
    char_of: [char; 256],
}

impl Tokens {
    fn parse(json: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        // GPT-2's map of bytes to printable characters, read backwards.
        let mut byte_of = HashMap::new();
        let mut char_of = ['\0'; 256];
        let mut shifted = 0;
        for byte in 0..=255_u32 {
            let printable = (33..=126).contains(&byte) || (161..=172).contains(&byte) || (174..=255).contains(&byte);
            let shown = if printable {
                byte
            } else {
                shifted += 1;
                255 + shifted
            };
            if let Some(c) = char::from_u32(shown) {
                byte_of.insert(c, byte as u8);
                char_of[byte as usize] = c;
            }
        }
        let vocab = value["model"]["vocab"].as_object().ok_or("the tokenizer has no vocabulary")?;
        let mut bytes = HashMap::with_capacity(vocab.len());
        let mut ids = HashMap::with_capacity(vocab.len());
        for (token, id) in vocab {
            let Some(id) = id.as_u64().and_then(|i| u32::try_from(i).ok()) else { continue };
            bytes.insert(id, token.chars().filter_map(|c| byte_of.get(&c).copied()).collect());
            ids.insert(token.clone(), id);
        }
        // (Written `"a b"`, or `["a", "b"]` in newer tokenizers.)
        let mut merges = HashMap::new();
        for (rank, merge) in value["model"]["merges"].as_array().into_iter().flatten().enumerate() {
            let pair = match merge {
                serde_json::Value::String(both) => both.split_once(' ').map(|(a, b)| (a.to_owned(), b.to_owned())),
                serde_json::Value::Array(both) => {
                    match (both.first().and_then(|a| a.as_str()), both.get(1).and_then(|b| b.as_str())) {
                        (Some(a), Some(b)) => Some((a.to_owned(), b.to_owned())),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(pair) = pair {
                merges.entry(pair).or_insert(rank);
            }
        }
        let mut special = HashMap::new();
        for token in value["added_tokens"].as_array().ok_or("the tokenizer has no special tokens")? {
            if let (Some(name), Some(id)) =
                (token["content"].as_str(), token["id"].as_u64().and_then(|i| u32::try_from(i).ok()))
            {
                special.insert(name.to_owned(), id);
            }
        }
        Ok(Self { bytes, special, ids, merges, char_of })
    }

    fn id(&self, name: &str) -> Result<u32, String> {
        self.special.get(name).copied().ok_or_else(|| format!("the tokenizer has no {name}"))
    }

    /// A language's code (`fr`) by its token (`<|fr|>`).
    fn code(&self, id: u32) -> Option<String> {
        let name = self.special.iter().find(|(_, i)| **i == id)?.0;
        Some(name.strip_prefix("<|")?.strip_suffix("|>")?.to_owned())
    }

    /// The languages' tokens (`<|en|>`, `<|fr|>`…), between the start and the task tokens.
    fn languages(&self, start: u32, task: u32) -> Vec<u32> {
        // (Only `<|xx|>` and `<|xxx|>`: `<|translate|>` sits there too.)
        let mut ids: Vec<u32> = self
            .special
            .iter()
            .filter(|(name, id)| **id > start && **id < task && name.len() <= "<|haw|>".len())
            .map(|(_, id)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn text(&self, ids: &[u32]) -> String {
        let bytes: Vec<u8> = ids.iter().filter_map(|id| self.bytes.get(id)).flatten().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// `text` as tokens, as Whisper's own tokenizer writes it: cut into words (each with the space before it), each
    /// word's bytes merged pair by pair, the earliest merge first (GPT-2's byte-level BPE).
    fn encode(&self, text: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for word in words_of(text) {
            let mut parts: Vec<String> = word.bytes().map(|b| self.char_of[b as usize].to_string()).collect();
            loop {
                let best = parts
                    .windows(2)
                    .enumerate()
                    .filter_map(|(at, pair)| self.merges.get(&(pair[0].clone(), pair[1].clone())).map(|rank| (*rank, at)))
                    .min();
                let Some((_, at)) = best else { break };
                let joined = format!("{}{}", parts[at], parts[at + 1]);
                parts.splice(at..at + 2, [joined]);
            }
            out.extend(parts.iter().filter_map(|part| self.ids.get(part)));
        }
        out
    }
}

/// A text cut into words as GPT-2 cuts it before its merges: a run of letters, of digits, or of other signs, each with
/// the one space before it if there is one; and the spaces left between.
fn words_of(text: &str) -> Vec<&str> {
    #[derive(PartialEq)]
    enum Kind {
        Letter,
        Digit,
        Sign,
        Space,
    }
    let kind = |c: char| match c {
        c if c.is_whitespace() => Kind::Space,
        c if c.is_alphabetic() => Kind::Letter,
        c if c.is_numeric() => Kind::Digit,
        _ => Kind::Sign,
    };
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut words = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let begin = chars[at].0;
        let mut next = at;
        // (One space joins the word after it.)
        if chars[at].1 == ' ' && chars.get(at + 1).is_some_and(|(_, c)| kind(*c) != Kind::Space) {
            next += 1;
        }
        let first = kind(chars[next].1);
        next += 1;
        while next < chars.len() && kind(chars[next].1) == first {
            // (A run of spaces leaves its last one to the word after it.)
            if first == Kind::Space && chars[next].1 == ' ' && chars.get(next + 1).is_some_and(|(_, c)| kind(*c) != Kind::Space)
            {
                break;
            }
            next += 1;
        }
        let end = chars.get(next).map_or(text.len(), |(i, _)| *i);
        words.push(&text[begin..end]);
        at = next;
    }
    words
}

// ---- The model -----------------------------------------------------------------------------------------------------

/// A model loaded, with what it needs to transcribe.
struct Engine {
    /// Where it runs: the processor, or a graphics card (`gpu`).
    device: Device,
    /// Its numbers: 32-bit on the processor, 16-bit on a card (half the memory, many times faster there).
    dtype: DType,
    encoder: crate::whisper::Encoder,
    decoder: crate::whisper::Decoder,
    config: Config,
    tokens: Tokens,
    filters: Vec<f32>,
    /// What a token's logit gets: nothing, or minus infinity for the tokens never written (timestamps, the special
    /// ones but the end, those the model's configuration suppresses).
    suppress: Tensor,
    start: u32,
    transcribe: u32,
    no_timestamps: u32,
    /// What comes before a prompt (`<|startofprev|>`): the words a window is told to expect.
    previous: Option<u32>,
    end: u32,
    no_speech: Option<u32>,
    languages: Vec<u32>,
}

impl Engine {
    fn load(dir: &Path, device: Device) -> Result<Self, String> {
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        let config: Config = serde_json::from_slice(&read("config.json")?).map_err(|e| e.to_string())?;
        let tokens = Tokens::parse(&String::from_utf8_lossy(&read("tokenizer.json")?))?;
        // (Mapped rather than read whole: the larger models' files are gigabytes, and the server's memory is shared.)
        // SAFETY: a model's files are only ever written as `.part` files then renamed (`ensure`), never in place, so the
        // file mapped does not change while it is read.
        let dtype = if device.is_cuda() { DType::F16 } else { m::DTYPE };
        let weights = unsafe { VarBuilder::from_mmaped_safetensors(&[dir.join("model.safetensors")], dtype, &device) }
            .map_err(|e| format!("model.safetensors: {e}"))?;
        let encoder = crate::whisper::Encoder::load(weights.pp("model.encoder"), &config).map_err(|e| e.to_string())?;
        let decoder = crate::whisper::Decoder::load(weights.pp("model.decoder"), &config).map_err(|e| e.to_string())?;
        let (start, transcribe) = (tokens.id(m::SOT_TOKEN)?, tokens.id(m::TRANSCRIBE_TOKEN)?);
        let no_timestamps = tokens.id(m::NO_TIMESTAMPS_TOKEN)?;
        let mut suppress = vec![0_f32; config.vocab_size];
        for id in config.suppress_tokens.iter().map(|i| *i as usize).chain(no_timestamps as usize + 1..config.vocab_size) {
            if let Some(logit) = suppress.get_mut(id) {
                *logit = f32::NEG_INFINITY;
            }
        }
        let suppress = Tensor::new(suppress.as_slice(), &device).map_err(|e| e.to_string())?;
        Ok(Self {
            device,
            dtype,
            languages: tokens.languages(start, transcribe),
            no_speech: m::NO_SPEECH_TOKENS.iter().find_map(|name| tokens.id(name).ok()),
            previous: tokens.id(PREVIOUS).ok(),
            end: tokens.id(m::EOT_TOKEN)?,
            suppress,
            filters: mel_filters(config.num_mel_bins, m::N_FFT, m::SAMPLE_RATE as f64),
            encoder,
            decoder,
            config,
            tokens,
            start,
            transcribe,
            no_timestamps,
        })
    }

    /// A language's token, by its code (`fr`).
    fn language(&self, code: &str) -> Result<u32, String> {
        let code = code.trim().to_ascii_lowercase();
        let known = code.len() >= 2 && code.len() <= 3 && code.chars().all(|c| c.is_ascii_lowercase());
        known
            .then(|| self.tokens.id(&format!("<|{code}|>")).ok())
            .flatten()
            .filter(|id| self.languages.contains(id))
            .ok_or_else(|| format!("Whisper knows no language `{code}`: name it as Whisper does (`en`, `fr`, `nl`…)"))
    }

    /// `prompt` as the tokens a window is told to expect, its first `MOST_PROMPT` at most (none if the model has no way
    /// to be told).
    fn prompt(&self, prompt: &str) -> Vec<u32> {
        if self.previous.is_none() || prompt.trim().is_empty() {
            return Vec::new();
        }
        // (A prompt is read as what was said just before: with the space a word has after another.)
        let tokens = self.tokens.encode(&format!(" {}", prompt.trim()));
        tokens.into_iter().take(MOST_PROMPT).collect()
    }

    /// The text of a recording (mono, 16 kHz), window by window, in `forced` if given (a language's token), and the
    /// language its first window was heard in. Each window is told `prompt` first: the names it may hear (see
    /// `names`), so it writes them as they are spelt.
    fn transcribe(&mut self, audio: &[f32], forced: Option<u32>, prompt: &str) -> candle_core::Result<Heard> {
        let prompt = self.prompt(prompt);
        let device = self.device.clone();
        let mels = self.config.num_mel_bins;
        let mel = m::audio::pcm_to_mel(&self.config, audio, &self.filters);
        let frames = mel.len() / mels;
        let mel = Tensor::from_vec(mel, (1, mels, frames), &device)?.to_dtype(self.dtype)?;
        // (Only the recording's own frames: the padding `pcm_to_mel` adds after them is silence.)
        let heard = audio.len().div_ceil(m::HOP_LENGTH).min(frames);
        let mut text = Vec::new();
        let mut language = None;
        let mut seek = 0;
        while seek < heard {
            let len = (frames - seek).min(m::N_FRAMES);
            let window = mel.narrow(2, seek, len)?;
            let window = if len < m::N_FRAMES { window.pad_with_zeros(2, 0, m::N_FRAMES - len)? } else { window };
            let (words, said_in) = self.window(&window, forced, &prompt)?;
            if !words.is_empty() {
                text.push(words);
                language = language.or(said_in);
            }
            seek += m::N_FRAMES;
        }
        Ok(Heard { text: text.join(" "), language: language.and_then(|id| self.tokens.code(id)) })
    }

    /// The text of one 30-second window's mel spectrogram, or nothing if it holds no speech, in `forced` if given (a
    /// language's token), else the language the model hears there, with that language; told `prompt` (tokens) first.
    fn window(&mut self, mel: &Tensor, forced: Option<u32>, prompt: &[u32]) -> candle_core::Result<(String, Option<u32>)> {
        let device = self.device.clone();
        let features = self.encoder.forward(mel)?;
        // The language: the likeliest after the start; and how likely no speech is there.
        self.decoder.start();
        let logits = self.decoder.next(&[self.start], &features)?;
        if let Some(no_speech) = self.no_speech {
            let likely = candle_nn::ops::softmax(&logits, D::Minus1)?.i(no_speech as usize)?.to_scalar::<f32>()?;
            if f64::from(likely) > NO_SPEECH {
                return Ok((String::new(), None));
            }
        }
        let language = match forced {
            Some(language) => language,
            None => {
                let ids = Tensor::new(self.languages.as_slice(), &device)?;
                let best = logits.index_select(&ids, 0)?.argmax(D::Minus1)?.to_scalar::<u32>()?;
                self.languages.get(best as usize).copied().unwrap_or(self.languages[0])
            }
        };
        // (A window told the names it may hear can fall into saying one of them over and over, the rest of what was
        // said lost: it is heard again untold; and if it loops even so, what it repeated is kept once, not four times.)
        let (mut text, mut looped) = self.decode(&features, language, prompt)?;
        if looped.is_some() && !prompt.is_empty() {
            (text, looped) = self.decode(&features, language, &[])?;
        }
        if let Some(run) = looped {
            text.truncate(text.len() - run * (LOOP - 1));
        }
        Ok((self.tokens.text(&text).trim().to_owned(), Some(language)))
    }

    /// The tokens a window's `features` say, in `language`, told `prompt` (tokens) first; and the length of the run
    /// they ended repeating, if the model fell into a loop.
    fn decode(&mut self, features: &Tensor, language: u32, prompt: &[u32]) -> candle_core::Result<(Vec<u32>, Option<usize>)> {
        // (Each next token is worked out from what the decoder kept of those before: everything from the beginning,
        // the prompt first if any.)
        self.decoder.start();
        let mut sequence = match (self.previous, prompt.is_empty()) {
            (Some(previous), false) => {
                [&[previous], prompt, &[self.start, language, self.transcribe, self.no_timestamps]].concat()
            }
            _ => vec![self.start, language, self.transcribe, self.no_timestamps],
        };
        let given = sequence.len();
        let mut logits = self.decoder.next(&sequence, features)?;
        for _ in 0..MOST_TOKENS {
            let next = crate::whisper::likeliest(&logits.broadcast_add(&self.suppress)?)?;
            if next == self.end {
                break;
            }
            sequence.push(next);
            // (A model caught in a loop says the same few tokens over and over: it stops there.)
            if let Some(run) = looping(&sequence[given..]) {
                return Ok((sequence.split_off(given), Some(run)));
            }
            logits = self.decoder.next(&[next], features)?;
        }
        Ok((sequence.split_off(given), None))
    }

    /// Works through the most a window can ask of its device: a whole window heard, the longest prompt, and the longest
    /// text written after them (whatever its tokens), so that all a voice message will ever need of it is taken once, now.
    fn warm_up(&mut self) -> candle_core::Result<()> {
        let mel = Tensor::zeros((1, self.config.num_mel_bins, m::N_FRAMES), self.dtype, &self.device)?;
        let features = self.encoder.forward(&mel)?;
        self.decoder.start();
        let language = self.languages.first().copied().unwrap_or(self.start);
        // (With the longest prompt before it.)
        let mut given = Vec::with_capacity(MOST_PROMPT + 5);
        if let Some(previous) = self.previous {
            given.push(previous);
            given.extend(std::iter::repeat_n(self.end, MOST_PROMPT));
        }
        given.extend([self.start, language, self.transcribe, self.no_timestamps]);
        let mut logits = self.decoder.next(&given, &features)?;
        for _ in 0..MOST_TOKENS {
            crate::whisper::likeliest(&logits.broadcast_add(&self.suppress)?)?;
            logits = self.decoder.next(&[self.end], &features)?;
        }
        Ok(())
    }
}

/// How many times over a run of tokens repeated at the end makes a loop.
const LOOP: usize = 4;

/// The length of the short run of tokens the last ones repeat, `LOOP` times over (a model's loop), if they do.
fn looping(tokens: &[u32]) -> Option<usize> {
    (1..=12).find(|&run| {
        tokens.len() >= run * LOOP && {
            let tail = &tokens[tokens.len() - run * LOOP..];
            tail.chunks(run).all(|c| c == &tail[..run])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_into_words_as_gpt_2_cuts_it() {
        assert_eq!(
            words_of("Atlas Labs, Ada, garden-os 42."),
            ["Atlas", " Labs", ",", " Ada", ",", " garden", "-", "os", " 42", "."]
        );
        assert_eq!(words_of("a  b"), ["a", " ", " b"]);
        assert_eq!(words_of(" Æsir"), [" Æsir"]);
    }

    #[test]
    fn a_text_is_written_as_the_tokenizer_s_tokens() {
        // A tokenizer of its own: bytes `a`, `b`, `Ġ` (a space), merged into `ab`, then `Ġab`.
        let json = r#"{"model": {"vocab": {"a": 0, "b": 1, "Ġ": 2, "ab": 3, "Ġab": 4, ",": 5},
            "merges": ["a b", ["Ġ", "ab"]]}, "added_tokens": [{"content": "<|endoftext|>", "id": 6}]}"#;
        let tokens = Tokens::parse(json).unwrap();
        assert_eq!(tokens.encode("ab, ab"), [3, 5, 4]);
        assert_eq!(tokens.text(&tokens.encode("ab, ab")), "ab, ab");
        // (A merge never made leaves the bytes as they are.)
        assert_eq!(tokens.encode("ba"), [1, 0]);
    }

    #[tokio::test]
    async fn whisper_is_told_the_workspace_s_names_as_they_are_now() {
        let (state, data, _) = crate::agent_tools::tests::workspace("whisper-names").await;
        let names = names(&state).await;
        assert!(names.ends_with('.'), "{names}");
        for name in ["Ada", "Bo", "Cy", "Claude", "general", "design", "team"] {
            assert!(names.contains(name), "{name} in {names}");
        }
        // (Each once, whatever its case: `claude` is Claude's handle.)
        assert_eq!(names.matches("laude").count(), 1, "{names}");
        // A channel made a moment ago is in the next one.
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, display_name, created_by, created_at) VALUES ('channel', 'qualia-os', 'QualiaOS', 1, 0)", ())
            .await
            .unwrap();
        let names = super::names(&state).await;
        assert!(names.contains("QualiaOS") && names.contains("qualia-os"), "{names}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_mel_filters_are_whisper_s_own() {
        let filters = mel_filters(80, m::N_FFT, 16_000.0);
        assert_eq!(filters.len(), 80 * 201);
        // (What Whisper's own `mel_filters.npz` holds, for 80 mels: its sum, and a few of its values.)
        let sum: f64 = filters.iter().map(|v| f64::from(*v)).sum();
        assert!((sum - 1.999_024).abs() < 1e-4, "{sum}");
        for (at, value) in [(1, 0.024_862_595), (40 * 201 + 43, 0.014_735_566), (79 * 201 + 187, 0.000_833_07)] {
            assert!((filters[at] - value).abs() < 1e-7, "{at}: {}", filters[at]);
        }
        assert!(filters[0].abs() < 1e-9);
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
        let whole = decode(&path, 0.0, None).unwrap();
        assert_eq!(whole.len(), 48_000);
        let part = decode(&path, 1.0, Some(2.0)).unwrap();
        assert_eq!(part.len(), 16_000);
        // (The same samples as the whole one's, but at its edges.)
        for i in (100..15_900).step_by(50) {
            assert!((part[i] - whole[16_000 + i]).abs() < 1e-3, "{i}: {} against {}", part[i], whole[16_000 + i]);
        }
        // (To its end: half a second, give or take the resampler's last sample.)
        assert!((7_999..=8_001).contains(&decode(&path, 2.5, None).unwrap().len()));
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
        assert_eq!(measure_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples)))).unwrap(), 1_500);
        assert!(measure_from(Box::new(std::io::Cursor::new(b"not a recording".to_vec()))).is_err());
    }

    #[test]
    fn tokens_read_back_as_text() {
        // GPT-2's bytes: a space is "Ġ", "é" two bytes ("Ã" and "©").
        let json = r#"{"model":{"vocab":{"Hello":0,"Ġworld":1,"Ġcaf":2,"Ã©":3}},
            "added_tokens":[{"id":10,"content":"<|endoftext|>"},{"id":11,"content":"<|startoftranscript|>"},
            {"id":12,"content":"<|en|>"},{"id":13,"content":"<|fr|>"},{"id":14,"content":"<|translate|>"},
            {"id":15,"content":"<|transcribe|>"}]}"#;
        let tokens = Tokens::parse(json).unwrap();
        assert_eq!(tokens.text(&[0, 1]), "Hello world");
        assert_eq!(tokens.text(&[2, 3]), " café");
        assert_eq!(tokens.id("<|endoftext|>").unwrap(), 10);
        // (The task between them, `<|translate|>`, is no language.)
        assert_eq!(tokens.languages(11, 15), [12, 13]);
    }

    #[test]
    fn a_loop_is_caught() {
        assert_eq!(looping(&[5, 1, 2, 1, 2, 1, 2, 1, 2]), Some(2));
        assert_eq!(looping(&[7, 7, 7, 7]), Some(1));
        assert_eq!(looping(&[1, 2, 3, 1, 2, 3, 1, 2, 3]), None);
        assert_eq!(looping(&[1, 2, 3, 4, 5, 6]), None);
    }

    #[test]
    fn the_model_is_kept_in_its_folder_and_the_others_removed() {
        let models = std::env::temp_dir().join(format!("polybius-models-{}", std::process::id()));
        assert_eq!(folder(&models), models.join("whisper-large-v3-turbo"));
        assert!(!downloaded(&models));
        for name in ["whisper-base", "whisper-large-v3-turbo", "whisper-small", "browser"] {
            std::fs::create_dir_all(models.join(name)).unwrap();
        }
        tidy(&models);
        let mut left: Vec<String> =
            std::fs::read_dir(&models).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["browser", "whisper-large-v3-turbo"]);
        std::fs::remove_dir_all(&models).unwrap();
    }

    /// A recording transcribed for real, when a model's files are at hand (`POLYBIUS_WHISPER_TEST`: the folder of a
    /// model's files, any size, with a recording `sample.wav` of known words beside it, `sample.txt`).
    #[test]
    #[ignore = "needs a model's files"]
    fn a_recording_is_transcribed() {
        let dir = PathBuf::from(std::env::var("POLYBIUS_WHISPER_TEST").expect("POLYBIUS_WHISPER_TEST"));
        let mut engine = Engine::load(&dir, Device::Cpu).unwrap();
        let audio = decode(&dir.join("sample.wav"), 0.0, None).unwrap();
        let heard = engine.transcribe(&audio, None, "").unwrap();
        let text = heard.text;
        // Said in the language it was heard in, the same as when that language is given.
        let language = heard.language.expect("a language");
        let forced = engine.transcribe(&audio, Some(engine.language(&language).unwrap()), "").unwrap();
        assert_eq!((forced.text.as_str(), forced.language.as_deref()), (text.as_str(), Some(language.as_str())));
        assert!(engine.language("xx").is_err() && engine.language("<|en|>").is_err() && engine.language("transcribe").is_err());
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
}
