//! Voice messages transcribed while they are recorded, so the transcript comes seconds after the last word rather than
//! a whole recording's time after it: the browser sends each second of a recording as it comes (`PUT
//! /api/voice/live/{key}/{seq}`), the server keeps them end to end (a recording cut short, which decodes as far as it
//! goes), and once 14 seconds are there past what is transcribed, transcribes the next 8 to 12, cut at the quietest
//! half second there (between two words, not in one), in the language heard in the first part: so the transcript
//! follows the voice a quarter of a minute behind at most, and what is left to transcribe once it is sent is short,
//! however long the voice message (2026-11-22). What is heard so far is told to whoever asks
//! (`GET /api/voice/live/{key}`: the transcript as it grows, for the voice message's transcript while it is recorded). When the voice message
//! is sent (`?live=` with its upload), only what is left after the last cut is transcribed, and the parts are joined.
//!
//! Only while the model is on the graphics card now (`card`): a part is not kept waiting for it, while the whole
//! voice message, once sent, is. A part that fails, a piece missing, or anything else amiss: the voice message is
//! transcribed whole.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::Id;

use super::{Heard, card::Ask};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// What is transcribed as soon as there is that much past what is: enough for a part and the search for a cut.
const AHEAD: f64 = 14.0;
/// Where a part may end, after its start: the quietest half second between these.
const CUT_FROM: f64 = 8.0;
const CUT_TO: f64 = 12.0;
/// The stretch whose loudness is weighed, looking for a cut.
const QUIET: f64 = 0.5;
/// Looked at every so many pieces (seconds), not at each: each look decodes the recording so far.
const EVERY: u32 = 4;
/// The most a piece may be (a second of sound is a few kilobytes).
pub const MOST_PIECE: usize = 1024 * 1024;
/// The most a live recording may be on the disk.
const MOST: u64 = 200 * 1024 * 1024;
/// Pieces come in order, mostly: those come early wait for those before, up to this many.
const MOST_EARLY: usize = 30;
/// A live recording nothing came for in this long is let go of (its voice message was kept for later, or lost).
const IDLE: Duration = Duration::from_secs(30 * 60);
/// How long a voice message sent waits for the part under way.
const WAIT_FOR_PART: Duration = Duration::from_secs(5 * 60);

/// A recording under way.
struct Live {
    owner: Id,
    file: PathBuf,
    size: u64,
    /// The piece expected next, and those come before it.
    next: u32,
    early: BTreeMap<u32, Bytes>,
    /// Up to where it is transcribed (seconds), what was heard so far, and in what language.
    done: f64,
    texts: Vec<String>,
    language: Option<String>,
    /// A part being transcribed.
    working: bool,
    /// Something went amiss: transcribed whole once sent.
    broken: bool,
    touched: Instant,
}

static LIVE: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Mutex::default);

fn live() -> std::sync::MutexGuard<'static, HashMap<String, Live>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A key a browser may choose for its recording: letters, digits, `-` and `_`, 40 at most. Kept apart by owner.
fn valid(key: &str) -> bool {
    !key.is_empty() && key.len() <= 40 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn slot(owner: Id, key: &str) -> String {
    format!("{owner}-{key}")
}

/// Where live recordings are kept on the disk.
fn folder(state: &AppState) -> PathBuf {
    state.layout.files().join("live")
}

/// Clears what an earlier run left, and lets go of the recordings nothing came for in a while.
pub fn start(state: &AppState) {
    let dir = folder(state);
    let _ = std::fs::remove_dir_all(&dir);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let gone: Vec<PathBuf> = {
                let mut live = live();
                let old: Vec<String> =
                    live.iter().filter(|(_, l)| l.touched.elapsed() > IDLE && !l.working).map(|(k, _)| k.clone()).collect();
                old.into_iter().filter_map(|k| live.remove(&k)).map(|l| l.file).collect()
            };
            for file in gone {
                let _ = tokio::fs::remove_file(file).await;
            }
        }
    });
}

/// `PUT /api/voice/live/{key}/{seq}`: a second of a recording under way (the `seq`th, from 0).
pub async fn piece(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((key, seq)): Path<(String, u32)>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    if !valid(&key) {
        return Err(ApiError::BadRequest("No such recording.".into()));
    }
    if body.len() > MOST_PIECE {
        return Err(ApiError::BadRequest("A piece of a recording is a second of it.".into()));
    }
    // (Nothing to do when voice messages are not transcribed here, or by a command.)
    if super::by_command() || !super::on(&state).await {
        return Ok(StatusCode::NO_CONTENT);
    }
    let dir = folder(&state);
    let slot = slot(me.id, &key);
    // The pieces now in order, to append, and where.
    let (file, ready, look) = {
        let mut live = live();
        let entry = live.entry(slot.clone()).or_insert_with(|| Live {
            owner: me.id,
            file: dir.join(format!("{slot}.part")),
            size: 0,
            next: 0,
            early: BTreeMap::new(),
            done: 0.0,
            texts: Vec::new(),
            language: None,
            working: false,
            broken: false,
            touched: Instant::now(),
        });
        entry.touched = Instant::now();
        if entry.broken || seq < entry.next {
            return Ok(StatusCode::NO_CONTENT);
        }
        entry.early.insert(seq, body);
        let mut ready = Vec::new();
        while let Some(bytes) = entry.early.remove(&entry.next) {
            entry.size += bytes.len() as u64;
            ready.push(bytes);
            entry.next += 1;
        }
        if entry.early.len() > MOST_EARLY || entry.size > MOST {
            entry.broken = true;
            entry.early.clear();
            return Ok(StatusCode::NO_CONTENT);
        }
        let look = !ready.is_empty() && entry.next.is_multiple_of(EVERY) && !entry.working;
        (entry.file.clone(), ready, look)
    };
    if !ready.is_empty() {
        use tokio::io::AsyncWriteExt;
        let written = async {
            tokio::fs::create_dir_all(&dir).await?;
            let mut out = tokio::fs::OpenOptions::new().create(true).append(true).open(&file).await?;
            for bytes in &ready {
                out.write_all(bytes).await?;
            }
            out.flush().await
        }
        .await;
        if let Err(e) = written {
            tracing::warn!("Could not keep a piece of a live recording: {e}");
            if let Some(entry) = live().get_mut(&slot) {
                entry.broken = true;
            }
            return Ok(StatusCode::NO_CONTENT);
        }
    }
    if look {
        tokio::spawn(advance(state, slot));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// A copy at `to` of the recording `key` of `owner` as it came live, second by second, if anything came: for a voice
/// message whose own file reached the server empty or unreadable. Answers its size.
pub async fn copy_of(owner: Id, key: &str, to: &std::path::Path) -> Option<u64> {
    if !valid(key) {
        return None;
    }
    let file = live().get(&slot(owner, key)).filter(|l| l.size > 0).map(|l| l.file.clone())?;
    tokio::fs::copy(&file, to).await.ok().filter(|size| *size > 0)
}

/// `DELETE /api/voice/live/{key}`: the recording was thrown away.
pub async fn discard(CurrentUser(me): CurrentUser, Path(key): Path<String>) -> ApiResult<StatusCode> {
    let gone = if valid(&key) { live().remove(&slot(me.id, &key)) } else { None };
    if let Some(gone) = gone {
        let _ = tokio::fs::remove_file(gone.file).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/voice/live/{key}`: what is heard so far of a recording under way (`{"text": …}`, empty before its first
/// part is transcribed, or for a recording unknown here).
pub async fn heard(CurrentUser(me): CurrentUser, Path(key): Path<String>) -> axum::Json<serde_json::Value> {
    let text = if valid(&key) { live().get(&slot(me.id, &key)).map(|l| l.texts.join(" ")) } else { None };
    axum::Json(serde_json::json!({ "text": text.unwrap_or_default() }))
}

/// Transcribes the next parts of the recording in `slot`, while there is enough past what is.
async fn advance(state: AppState, slot: String) {
    loop {
        let (file, done, language) = {
            let mut live = live();
            let Some(entry) = live.get_mut(&slot) else {
                return;
            };
            if entry.working || entry.broken {
                return;
            }
            entry.working = true;
            (entry.file.clone(), entry.done, entry.language.clone())
        };
        let outcome = next_part(&state, &file, done, language).await;
        let mut live = live();
        let Some(entry) = live.get_mut(&slot) else {
            return;
        };
        entry.working = false;
        match outcome {
            // (More may be there already.)
            Ok(Some((cut, heard))) => {
                entry.done = cut;
                if !heard.text.is_empty() {
                    entry.texts.push(heard.text);
                }
                entry.language = entry.language.take().or(heard.language);
            }
            Ok(None) => return,
            Err(problem) => {
                tracing::info!("A voice message is transcribed whole once sent, rather than as it is recorded: {problem}");
                entry.broken = true;
                return;
            }
        }
    }
}

/// The next part of the recording at `file` after `done` seconds, transcribed (where it ends, what was heard), if
/// there is enough of it yet; none if not, or if the model is not on a graphics card now.
async fn next_part(
    state: &AppState,
    file: &std::path::Path,
    done: f64,
    language: Option<String>,
) -> Result<Option<(f64, Heard)>, String> {
    let path = file.to_owned();
    let cut = tokio::task::spawn_blocking(move || -> Result<Option<f64>, String> {
        let source = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        // (The recording so far ends where its last piece does, maybe in the middle of a block: decoded up to there.)
        let (samples, rate) = super::decode_from(Box::new(source), 0.0, None)?;
        Ok(cut_after(&samples, rate, done))
    })
    .await
    .map_err(|e| e.to_string())?;
    // (Not decodable yet, a recording's first seconds, is no fault.)
    let Ok(Some(cut)) = cut else { return Ok(None) };
    let ask = Ask { audio: file.to_string_lossy().into_owned(), from: done, to: Some(cut), language, ..Ask::default() };
    match super::part(state, ask, true).await? {
        Some(heard) => Ok(Some((cut, heard))),
        None => Ok(None),
    }
}

/// Where the next part ends, if there is enough after `done` seconds of `samples` (mono, `rate` Hz): the start of the
/// quietest half second from `CUT_FROM` to `CUT_TO` after it.
fn cut_after(samples: &[f32], rate: u32, done: f64) -> Option<f64> {
    let rate = f64::from(rate);
    #[allow(clippy::cast_precision_loss)]
    let length = samples.len() as f64 / rate;
    if length - done < AHEAD {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |seconds: f64| ((seconds * rate) as usize).min(samples.len());
    let window = at(QUIET).max(1);
    let step = (window / 5).max(1);
    let (from, to) = (at(done + CUT_FROM), at(done + CUT_TO));
    let mut best = (f64::INFINITY, from);
    let mut start = from;
    while start + window <= to {
        let energy: f64 = samples[start..start + window].iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
        if energy < best.0 {
            best = (energy, start);
        }
        start += step;
    }
    // (Cut in the middle of the quiet, not at its start.)
    #[allow(clippy::cast_precision_loss)]
    Some((best.1 + window / 2) as f64 / rate)
}

/// The transcript of voice message `path`, sent from the live recording `key` of `owner`: the parts heard while it
/// was recorded, and what is left after them. None if there is no such recording, or it went amiss (it is transcribed
/// whole then).
pub async fn finish(state: &AppState, owner: Id, key: &str, path: &std::path::Path) -> Option<Result<String, String>> {
    if !valid(key) {
        return None;
    }
    let slot = slot(owner, key);
    let waited = Instant::now();
    let entry = loop {
        {
            let mut live = live();
            match live.get(&slot) {
                None => return None,
                Some(entry) if entry.owner != owner => return None,
                Some(entry) if !entry.working || waited.elapsed() > WAIT_FOR_PART => {
                    break live.remove(&slot)?;
                }
                Some(_) => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let _ = tokio::fs::remove_file(&entry.file).await;
    if entry.broken || entry.working || (entry.texts.is_empty() && entry.done == 0.0) {
        return None;
    }
    let ask = Ask {
        audio: path.to_string_lossy().into_owned(),
        from: entry.done,
        to: None,
        language: entry.language,
        ..Ask::default()
    };
    Some(joined(entry.texts, super::part(state, ask, false).await))
}

/// The transcript of a voice message recorded live: the parts heard while it was recorded (`texts`), then what was
/// heard in the rest after them. A rest with no speech in it (a silence at the end: none heard) leaves the parts as they
/// are; only a rest that failed fails it all (and the voice message is transcribed whole).
fn joined(mut texts: Vec<String>, rest: Result<Option<super::Heard>, String>) -> Result<String, String> {
    if let Some(rest) = rest?.filter(|rest| !rest.text.is_empty()) {
        texts.push(rest.text);
    }
    Ok(texts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A regression (2026-11-25): a voice message that reached the server empty was refused, and the message box let
    // it go; what had come live is it.
    #[tokio::test]
    async fn what_came_live_stands_for_a_voice_message_come_empty() {
        let dir = std::env::temp_dir().join(format!("polybius-live-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rec.part");
        std::fs::write(&file, b"OggS and the rest").unwrap();
        let fresh = |file: PathBuf, size: u64| Live {
            owner: 7,
            file,
            size,
            next: 3,
            early: BTreeMap::new(),
            done: 0.0,
            texts: Vec::new(),
            language: None,
            working: false,
            broken: false,
            touched: Instant::now(),
        };
        live().insert(slot(7, "rec-copy"), fresh(file.clone(), 17));
        live().insert(slot(7, "rec-none"), fresh(dir.join("none.part"), 0));
        let to = dir.join("copy");
        assert_eq!(copy_of(7, "rec-copy", &to).await, Some(17));
        assert_eq!(std::fs::read(&to).unwrap(), b"OggS and the rest");
        assert_eq!(copy_of(8, "rec-copy", &dir.join("theirs")).await, None, "another's recording");
        assert_eq!(copy_of(7, "rec-none", &dir.join("none")).await, None, "nothing came");
        assert_eq!(copy_of(7, "../x", &dir.join("odd")).await, None);
        live().remove(&slot(7, "rec-copy"));
        live().remove(&slot(7, "rec-none"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A regression (2026-11-22): a silence after the last part, heard as nothing, threw away the whole transcript.
    #[test]
    fn a_silent_rest_keeps_the_parts_heard_live() {
        let parts = || vec!["First part.".to_owned(), "Second part.".to_owned()];
        let heard = |text: &str| Ok(Some(crate::transcribe::Heard { text: text.into(), language: None }));
        assert_eq!(joined(parts(), Ok(None)).unwrap(), "First part. Second part.");
        assert_eq!(joined(parts(), heard("")).unwrap(), "First part. Second part.");
        assert_eq!(joined(parts(), heard("The end.")).unwrap(), "First part. Second part. The end.");
        assert_eq!(joined(Vec::new(), heard("All of it.")).unwrap(), "All of it.");
        assert!(joined(parts(), Err("the card failed".into())).is_err());
    }

    #[test]
    fn a_part_ends_in_the_quiet() {
        let rate = 16_000;
        // 40 seconds of a tone, silent from 10 to 10.6 s.
        #[allow(clippy::cast_precision_loss)]
        let samples: Vec<f32> = (0..40 * rate)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                if (10.0..10.6).contains(&t) { 0.0 } else { (t * 440.0 * std::f64::consts::TAU).sin() as f32 * 0.3 }
            })
            .collect();
        let cut = cut_after(&samples, rate, 0.0).unwrap();
        assert!((10.0..10.6).contains(&cut), "{cut}");
        assert_eq!(cut_after(&samples, rate, 30.0), None, "not enough after 30 s yet");
        assert_eq!(cut_after(&samples[..13 * rate as usize], rate, 0.0), None);
    }

    #[test]
    fn only_plain_keys() {
        assert!(valid("1732224000123"));
        assert!(valid("a-b_c"));
        assert!(!valid(""));
        assert!(!valid("../x"));
        assert!(!valid(&"a".repeat(41)));
    }
}
