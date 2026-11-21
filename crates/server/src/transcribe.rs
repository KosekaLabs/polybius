//! Voice messages transcribed on the server itself, so no recording leaves it: Whisper (OpenAI's speech-to-text model,
//! open weights under the MIT licence), run in Rust (candle, through `whisper`) on the processor, on two threads, one
//! recording at a time.
//!
//! - **The model** is an admin's choice (Settings → Transcription): off, tiny, base (the default), small, medium or
//!   large v3 turbo, each the multilingual one (large v3's hears 128 mel bands, the others 80). Its files (`config.json`, `tokenizer.json`, `model.safetensors`) are downloaded once from its
//!   page on Hugging Face into the installation's `models/whisper-<size>/` (at once when it is chosen, else when a
//!   voice message first needs it), and the model is kept in memory once loaded, for the next recording, until
//!   none has come for a quarter of an hour (`IDLE`).
//! - **A recording** is decoded (WebM or Ogg with Opus: a computer's or an Android phone's; MP4 with AAC: an iPhone's;
//!   WAV), made mono at 16 kHz, cut into 30-second windows, and each window is transcribed greedily in the language
//!   Whisper hears in it; a window it hears no speech in gives nothing.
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
use polybius_protocol::{SpeechModel, Transcription, access::Act};

mod card;
pub mod live;
pub use card::{command, worker};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{set_setting, setting},
    error::ApiResult,
};

/// Where each model's files are downloaded from (`{size}` replaced).
const SOURCE: &str = "https://huggingface.co/openai/whisper-{size}/resolve/main/";
/// The files of a model, as its page names them.
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];
/// The installation's setting that keeps the model chosen.
const SETTING: &str = "transcription_model";
/// The model's threads: two of the server's processor, which stays shared.
const THREADS: usize = 2;
/// The most tokens a 30-second window gives (Whisper's text context is 448: half for the text, as its own code does).
const MOST_TOKENS: usize = 224;
/// Past this likelihood of no speech in a window, it gives nothing (Whisper's own threshold).
const NO_SPEECH: f64 = m::NO_SPEECH_THRESHOLD;

/// How long a model stays in memory with no recording to transcribe: the larger ones hold gigabytes of the server's
/// shared memory, so an idle one is let go of, and loaded again with the next voice message.
const IDLE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Each recording transcribed counts here: a model is let go of only if none came during its `IDLE`.
static USES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What the admins see of it besides the model chosen: the model in memory, a download under way, the last problem.
#[derive(Default)]
struct Status {
    loaded: Option<SpeechModel>,
    downloading: Option<(SpeechModel, u64, u64)>,
    problem: Option<String>,
}

static STATUS: LazyLock<Mutex<Status>> = LazyLock::new(Mutex::default);

fn status() -> std::sync::MutexGuard<'static, Status> {
    STATUS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The model in memory, once loaded: one recording at a time goes through it.
static ENGINE: LazyLock<Mutex<Option<Engine>>> = LazyLock::new(Mutex::default);

/// One download at a time.
static DOWNLOADING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(tokio::sync::Mutex::default);

/// The model's own threads.
static POOL: LazyLock<Option<rayon::ThreadPool>> =
    LazyLock::new(|| rayon::ThreadPoolBuilder::new().num_threads(THREADS).thread_name(|i| format!("whisper-{i}")).build().ok());

/// Whether a command of the server's transcribes instead (`voice`).
pub fn by_command() -> bool {
    std::env::var("POLYBIUS_TRANSCRIBE").is_ok_and(|c| !c.trim().is_empty())
}

/// Starts what transcription keeps running: the guard of the model on a graphics card, and the live recordings' care.
pub fn start(state: &AppState) {
    card::start(state);
    live::start(state);
}

/// The model the admins chose (base when none did).
pub async fn chosen(state: &AppState) -> SpeechModel {
    let kept = setting(&state.accounts, SETTING).await.ok().flatten();
    kept.as_deref().and_then(SpeechModel::from_name).unwrap_or_default()
}

/// Whether voice messages are transcribed at all (by a command, or by the model chosen).
pub async fn on(state: &AppState) -> bool {
    by_command() || chosen(state).await != SpeechModel::Off
}

/// The folder of a model's files.
fn folder(models: &Path, model: SpeechModel) -> PathBuf {
    models.join(format!("whisper-{}", model.name()))
}

/// Whether a model's files are all on the disk.
fn downloaded(models: &Path, model: SpeechModel) -> bool {
    model != SpeechModel::Off && FILES.iter().all(|f| folder(models, model).join(f).is_file())
}

/// Downloads a model's files if they are not on the disk yet (each to a `.part` first, then renamed). Answers its folder.
async fn ensure(models: &Path, model: SpeechModel) -> Result<PathBuf, String> {
    let dir = folder(models, model);
    if downloaded(models, model) {
        return Ok(dir);
    }
    let _one = DOWNLOADING.lock().await;
    if downloaded(models, model) {
        return Ok(dir);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let client = reqwest::Client::new();
    let total = model.size();
    let mut so_far = 0_u64;
    status().downloading = Some((model, 0, total));
    let result = async {
        for name in FILES {
            let path = dir.join(name);
            if path.is_file() {
                so_far += tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
                continue;
            }
            let url = format!("{}{name}", SOURCE.replace("{size}", model.name()));
            let mut response = client.get(&url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
            let part = dir.join(format!("{name}.part"));
            let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
            while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
                tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| e.to_string())?;
                so_far += chunk.len() as u64;
                status().downloading = Some((model, so_far, total.max(so_far)));
            }
            tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
            drop(file);
            tokio::fs::rename(&part, &path).await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    }
    .await;
    status().downloading = None;
    match result {
        Ok(()) => {
            tracing::info!("The speech-to-text model {} is downloaded", model.name());
            Ok(dir)
        }
        Err(e) => {
            let problem = format!("The model {} could not be downloaded: {e}", model.name());
            tracing::warn!("{problem}");
            status().problem = Some(problem.clone());
            Err(problem)
        }
    }
}

/// The transcript of the recording at `path`, by the model the admins chose (downloaded and loaded as needed). Empty
/// when it hears no speech.
pub async fn transcript(state: &AppState, path: &Path) -> Result<String, String> {
    transcript_in(state, path, None).await.map(|heard| heard.text)
}

/// A recording's transcript, and the language it was heard in (`fr`), when the model said.
#[derive(Debug)]
pub struct Heard {
    pub text: String,
    pub language: Option<String>,
}

/// `transcript`, in the language `language` (`fr`, as Whisper names it) if given, rather than the one the model takes
/// it to be: one taken for another is translated, or cut short, rather than written down.
pub async fn transcript_in(state: &AppState, path: &Path, language: Option<&str>) -> Result<Heard, String> {
    let ask =
        card::Ask { audio: path.to_string_lossy().into_owned(), language: language.map(str::to_owned), ..card::Ask::default() };
    part(state, ask, false).await.and_then(|heard| heard.ok_or_else(|| "not on the graphics card".into()))
}

/// The transcript of what `ask` names (a part of a recording), on the graphics card if the model is there, else (unless
/// `card_only`: none then) on the processor.
async fn part(state: &AppState, ask: card::Ask, card_only: bool) -> Result<Option<Heard>, String> {
    let model = chosen(state).await;
    if model == SpeechModel::Off {
        return Err("transcription is off".into());
    }
    let dir = ensure(&state.layout.models(), model).await?;
    // (On the graphics card when it may go there, else on the processor.)
    if let Some(heard) = card::transcribe(state, model, &dir, &ask, !card_only).await {
        return Ok(Some(heard));
    }
    if card_only {
        return Ok(None);
    }
    let card::Ask { audio: path, from, to, language } = ask;
    let done = tokio::task::spawn_blocking(move || {
        let audio = decode(Path::new(&path))?;
        let audio = between(&audio, from, to);
        let mut engine = ENGINE.lock().unwrap_or_else(PoisonError::into_inner);
        if engine.as_ref().is_none_or(|e| e.model != model) {
            *engine = None;
            status().loaded = None;
            *engine = Some(
                Engine::load(model, &dir, Device::Cpu)
                    .map_err(|e| format!("The model {} could not be loaded: {e}", model.name()))?,
            );
            status().loaded = Some(model);
        }
        let engine = engine.as_mut().ok_or("no model")?;
        let forced = match language.as_deref() {
            Some(code) => Some(engine.language(code)?),
            None => None,
        };
        let mut run = || engine.transcribe(audio, forced).map_err(|e| e.to_string());
        match POOL.as_ref() {
            Some(pool) => pool.install(run),
            None => run(),
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Err(problem) = &done {
        status().problem = Some(problem.clone());
    }
    let this = USES.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    tokio::spawn(async move {
        tokio::time::sleep(IDLE).await;
        if USES.load(std::sync::atomic::Ordering::SeqCst) == this {
            let_go();
        }
    });
    done.map(Some)
}

/// Lets go of the model in memory, unless a recording is going through it (it stays: its own idle time comes after).
fn let_go() {
    if let Ok(mut engine) = ENGINE.try_lock()
        && engine.take().is_some()
    {
        status().loaded = None;
    }
}

/// What the admins see: the model chosen, those downloaded, the one in memory, a download, the last problem.
async fn overview(state: &AppState) -> Transcription {
    let (models, model) = (state.layout.models(), chosen(state).await);
    let (mode, busy_file) = card::chosen(state).await;
    let card = polybius_protocol::TranscriptionCard {
        built: card::BUILT,
        mode,
        busy_file,
        last: card::last(),
        on_card: card::on_card(),
        let_go: card::let_go_why(),
    };
    let status = status();
    Transcription {
        model,
        downloaded: SpeechModel::ALL.into_iter().filter(|m| downloaded(&models, *m)).collect(),
        loaded: status.loaded,
        downloading: status.downloading,
        problem: status.problem.clone(),
        command: by_command(),
        card: Some(card),
    }
}

/// `GET /api/transcription`: how voice messages are transcribed (the admins).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    Ok(Json(overview(&state).await))
}

/// `PUT /api/transcription`: an admin chooses the model (or off). The one chosen is downloaded at once, in the
/// background; one in memory that is no longer chosen is let go.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<Transcription>,
) -> ApiResult<Json<Transcription>> {
    crate::access::require_of(&state.db, &me, Act::SetTranscription).await?;
    set_setting(&state.accounts, SETTING, Some(form.model.name())).await?;
    tracing::info!("{} chose the speech-to-text model {}", me.username, form.model.name());
    status().problem = None;
    let_go_unless(form.model);
    if form.model != SpeechModel::Off {
        let models = state.layout.models();
        tokio::spawn(async move {
            let _ = ensure(&models, form.model).await;
        });
    }
    Ok(Json(overview(&state).await))
}

/// Lets the model in memory go unless it is `model` (unless it is at work: the next recording loads the right one).
fn let_go_unless(model: SpeechModel) {
    if let Ok(mut engine) = ENGINE.try_lock()
        && engine.as_ref().is_some_and(|e| e.model != model)
    {
        *engine = None;
        status().loaded = None;
    }
}

// ---- The audio -----------------------------------------------------------------------------------------------------

/// A recording decoded, mono at Whisper's 16 kHz.
fn decode(path: &Path) -> Result<Vec<f32>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Could not open the recording: {e}"))?;
    let (samples, rate) = decode_from(Box::new(file)).map_err(|e| format!("Could not decode the recording: {e}"))?;
    Ok(resample(&samples, rate, m::SAMPLE_RATE as u32))
}

/// The part of `audio` (mono, 16 kHz) from `from` seconds to `to` (its end if none).
fn between(audio: &[f32], from: f64, to: Option<f64>) -> &[f32] {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |seconds: f64| ((seconds.max(0.0) * f64::from(m::SAMPLE_RATE as u32)) as usize).min(audio.len());
    let start = at(from);
    let end = to.map_or(audio.len(), at).max(start);
    &audio[start..end]
}

/// Decodes any recording Symphonia reads (Opus too), its channels mixed down. Answers the samples and their rate.
fn decode_from(source: Box<dyn symphonia::core::io::MediaSource>) -> Result<(Vec<f32>, u32), String> {
    let mut mono = Vec::new();
    let rate = walk(source, |frames: &[f32], channels| {
        mono.extend(frames.chunks(channels).map(|c| c.iter().sum::<f32>() / channels as f32));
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
    let rate = walk(source, |frames: &[f32], channels| count += (frames.len() / channels) as u64)?;
    Ok(i64::try_from(count * 1000 / u64::from(rate)).unwrap_or(i64::MAX))
}

/// Decodes a recording, handing each decoded stretch to `each` (its samples interleaved, and its channels' count).
/// Answers the sample rate.
fn walk(source: Box<dyn symphonia::core::io::MediaSource>, mut each: impl FnMut(&[f32], usize)) -> Result<u32, String> {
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
                each(&frame, channels);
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

/// Resamples from `from` Hz to `to` Hz, with a windowed sinc that cuts what the lower rate cannot hold.
fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() || from == 0 {
        return input.to_vec();
    }
    let ratio = f64::from(to) / f64::from(from);
    let cutoff = ratio.min(1.0) * 0.95;
    let half = 16.0 / cutoff;
    let n = (input.len() as f64 * ratio).floor() as usize;
    let pi = std::f64::consts::PI;
    (0..n)
        .map(|i| {
            let center = i as f64 / ratio;
            let lo = (center - half).ceil().max(0.0) as usize;
            let hi = ((center + half).floor() as usize).min(input.len() - 1);
            let (mut sum, mut weights) = (0.0, 0.0);
            for (j, sample) in input.iter().enumerate().take(hi + 1).skip(lo) {
                let x = j as f64 - center;
                let sinc = if x == 0.0 { 1.0 } else { (pi * x * cutoff).sin() / (pi * x * cutoff) };
                let weight = sinc * (0.5 + 0.5 * (pi * x / half).cos());
                sum += f64::from(*sample) * weight;
                weights += weight;
            }
            if weights == 0.0 { 0.0 } else { (sum / weights) as f32 }
        })
        .collect()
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
}

impl Tokens {
    fn parse(json: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        // GPT-2's map of bytes to printable characters, read backwards.
        let mut byte_of = HashMap::new();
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
            }
        }
        let vocab = value["model"]["vocab"].as_object().ok_or("the tokenizer has no vocabulary")?;
        let mut bytes = HashMap::with_capacity(vocab.len());
        for (token, id) in vocab {
            let Some(id) = id.as_u64().and_then(|i| u32::try_from(i).ok()) else { continue };
            bytes.insert(id, token.chars().filter_map(|c| byte_of.get(&c).copied()).collect());
        }
        let mut special = HashMap::new();
        for token in value["added_tokens"].as_array().ok_or("the tokenizer has no special tokens")? {
            if let (Some(name), Some(id)) =
                (token["content"].as_str(), token["id"].as_u64().and_then(|i| u32::try_from(i).ok()))
            {
                special.insert(name.to_owned(), id);
            }
        }
        Ok(Self { bytes, special })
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
}

// ---- The model -----------------------------------------------------------------------------------------------------

/// A model loaded, with what it needs to transcribe.
struct Engine {
    model: SpeechModel,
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
    end: u32,
    no_speech: Option<u32>,
    languages: Vec<u32>,
}

impl Engine {
    fn load(model: SpeechModel, dir: &Path, device: Device) -> Result<Self, String> {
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
            model,
            device,
            dtype,
            languages: tokens.languages(start, transcribe),
            no_speech: m::NO_SPEECH_TOKENS.iter().find_map(|name| tokens.id(name).ok()),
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

    /// The text of a recording (mono, 16 kHz), window by window, in `forced` if given (a language's token), and the
    /// language its first window was heard in.
    fn transcribe(&mut self, audio: &[f32], forced: Option<u32>) -> candle_core::Result<Heard> {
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
            let (words, said_in) = self.window(&window, forced)?;
            if !words.is_empty() {
                text.push(words);
                language = language.or(said_in);
            }
            seek += m::N_FRAMES;
        }
        Ok(Heard { text: text.join(" "), language: language.and_then(|id| self.tokens.code(id)) })
    }

    /// The text of one 30-second window's mel spectrogram, or nothing if it holds no speech, in `forced` if given (a
    /// language's token), else the language the model hears there, with that language.
    fn window(&mut self, mel: &Tensor, forced: Option<u32>) -> candle_core::Result<(String, Option<u32>)> {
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
        // (Each next token is worked out from what the decoder kept of those before: the start, already given.)
        let mut sequence = vec![self.start, language, self.transcribe, self.no_timestamps];
        let prompt = sequence.len();
        let mut logits = self.decoder.next(&sequence[1..], &features)?;
        for _ in 0..MOST_TOKENS {
            let next = crate::whisper::likeliest(&logits.broadcast_add(&self.suppress)?)?;
            if next == self.end {
                break;
            }
            sequence.push(next);
            // (A model caught in a loop says the same few tokens over and over: it stops there.)
            if looping(&sequence[prompt..]) {
                break;
            }
            logits = self.decoder.next(&[next], &features)?;
        }
        Ok((self.tokens.text(&sequence[prompt..]).trim().to_owned(), Some(language)))
    }
}

/// Whether the last tokens repeat a short run of them, four times over (a model's loop).
fn looping(tokens: &[u32]) -> bool {
    (1..=8).any(|run| {
        tokens.len() >= run * 4 && {
            let tail = &tokens[tokens.len() - run * 4..];
            tail.chunks(run).all(|c| c == &tail[..run])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (mono, rate) = decode_from(Box::new(std::io::Cursor::new(wav(8_000, 2, &samples)))).unwrap();
        assert_eq!((mono.len(), rate), (4_000, 8_000));
        assert!(mono.iter().all(|v| (v - 0.25).abs() < 1e-3), "{}", mono[0]);
        assert!(decode_from(Box::new(std::io::Cursor::new(b"not a recording".to_vec()))).is_err());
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
        assert!(looping(&[5, 1, 2, 1, 2, 1, 2, 1, 2]));
        assert!(looping(&[7, 7, 7, 7]));
        assert!(!looping(&[1, 2, 3, 1, 2, 3, 1, 2, 3]));
        assert!(!looping(&[1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn the_models_are_named_and_kept_by_name() {
        for model in SpeechModel::ALL {
            assert_eq!(SpeechModel::from_name(model.name()), Some(model));
        }
        assert_eq!(SpeechModel::default(), SpeechModel::Base);
        let models = Path::new("/nowhere/models");
        assert_eq!(folder(models, SpeechModel::Small), Path::new("/nowhere/models/whisper-small"));
        assert!(!downloaded(models, SpeechModel::Base));
        assert!(!downloaded(models, SpeechModel::Off));
    }

    /// A recording transcribed for real, when a model's files are at hand (`POLYBIUS_WHISPER_TEST`: the folder of a
    /// model's files, any size, with a recording `sample.wav` of known words beside it, `sample.txt`).
    #[test]
    #[ignore = "needs a model's files"]
    fn a_recording_is_transcribed() {
        let dir = PathBuf::from(std::env::var("POLYBIUS_WHISPER_TEST").expect("POLYBIUS_WHISPER_TEST"));
        let mut engine = Engine::load(SpeechModel::Base, &dir, Device::Cpu).unwrap();
        let audio = decode(&dir.join("sample.wav")).unwrap();
        let heard = engine.transcribe(&audio, None).unwrap();
        let text = heard.text;
        // Said in the language it was heard in, the same as when that language is given.
        let language = heard.language.expect("a language");
        let forced = engine.transcribe(&audio, Some(engine.language(&language).unwrap())).unwrap();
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
