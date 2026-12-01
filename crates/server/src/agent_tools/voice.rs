//! `transcribe`: speech written down by the server's model, for an agent, in the language spoken (the model finds it
//! itself), saying which model heard it.
//!
//! - **A voice message's recordings**, heard again (one transcribed before by another model, or cut short), so that the
//!   agent reads what was said rather than ask its sender to say it again. What the message keeps is not changed: its
//!   sender corrects their own transcript.
//! - **Any audio or video file** (MP3, M4A, MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC…): a message's attachment, or a
//!   file in the agent's own folders, an hour at most at a time (`from`, `to` for the rest), in parts of a few minutes
//!   (each ending at a whole sentence), so that voice messages are heard between two. Polybius keeps nothing of it:
//!   the text is the agent's, to write wherever its work needs it.
//!
//! Both come as timed blocks (`transcribe::blocks`): speech and pauses with their times, a line each, the quiet at
//! the start and end of what was heard included.
//!
//! **Within the call's time** (`listen`): a call answers before the longest a workspace tool's call may take
//! (`LONGEST_CALL`), with what it heard and where to go on from (`from`), however long the file and however loaded the
//! server: it asks the model for a part only while the part is likely to end in time, at the speed the model heard at
//! so far (`first_speed` before any part), and gives up one still under way at the last moment (`GIVEN_UP`). What
//! comes before counts too: the file's length, measured from its sound once (`length_of`), and kept for the calls going
//! on with it. Going on from there joins the parts as within a call: at the end of a sentence, no word lost or
//! repeated. A call given up (cut, cancelled, its session ended) stops its work at once, the measuring too: see `serve`
//! and `transcribe::worker`.

use std::{
    future::Future,
    os::unix::fs::MetadataExt,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use polybius_protocol::AttachmentKind;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Caller, LONGEST_CALL, id_in, lookups};
use crate::{
    AppState,
    transcribe::{Heard, Word},
};

/// The most of a file transcribed in one call, in seconds.
const AT_ONCE: f64 = 60.0 * 60.0;
/// The longest part asked of the model at once, in seconds.
const PART: f64 = 5.0 * 60.0;
/// The shortest part worth asking, in seconds: when no longer one fits in the call's time, it answers what it heard and
/// where to go on from (but for a call's first part, asked however little time seems left: see `listen`).
const SHORTEST: f64 = 20.0;
/// How long a call plans to hear for: a part is asked only while it is likely to end by then, so that the answer comes
/// before the longest a workspace tool's call may take (`LONGEST_CALL`; Claude Code is told to wait a minute more).
const PLANNED: Duration = LONGEST_CALL.saturating_sub(Duration::from_secs(30));
/// When a part still under way is given up (its work stopped, nothing of it kept), or the file's measuring left to
/// go on for the next call: the answer comes then at the latest.
const GIVEN_UP: Duration = LONGEST_CALL.saturating_sub(Duration::from_secs(15));
/// The share of the time left that a part is planned to take, at the speed measured (the rest for what may slow it: a
/// voice message heard before it, other work on the server).
const PLANNED_SHARE: f64 = 0.85;
/// How fast the model is taken to hear before a call has measured it, in seconds of sound a second: real time, about
/// the slowest measured on the server loaded with other work (or slower, if the last call measured slower).
const FIRST_SPEED: f64 = 1.0;
/// The slowest the model is taken to hear before a call has measured it, however slow the last call measured: one slow
/// moment of the server never shrinks the next calls' first parts to nothing.
const SLOWEST_FIRST: f64 = 0.3;
/// The least time left before `GIVEN_UP` for a call's first part to be asked however little time seems left (see
/// `listen`): with less, even the shortest part could not be heard by then (the file measured first, say, or the model
/// busy with a voice message).
const GUARANTEED_LEFT: Duration = Duration::from_secs(30);
/// How much speech the model must have heard in a call, in seconds, for its speed on speech to be planned with (see
/// `listen`): before, the first speed.
const MEASURED_SPEECH: f64 = 10.0;
/// The speed the last call measured, as an `f64`'s bits (0: none yet): of the model's own hearing of speech alone (see
/// `listen`).
static LAST_SPEED: AtomicU64 = AtomicU64::new(0);
/// The largest file it transcribes.
const LARGEST: usize = 2 * 1024 * 1024 * 1024;
/// How many recordings' lengths are kept (see `length_of`).
const LENGTHS_KEPT: usize = 32;
/// The lengths of the recordings measured last, by what each file is (see `Identity`), the latest last.
static LENGTHS: Mutex<Vec<(Identity, Length)>> = Mutex::new(Vec::new());

/// `transcribe`: a message's voice recordings, or an audio or video file (a message's, or of the agent's own folders),
/// transcribed by the server's model.
pub(super) async fn transcribe(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    // (The call's time runs from now: see `listen`.)
    let started = Instant::now();
    let path = arguments["path"].as_str().map(str::trim).filter(|p| !p.is_empty());
    let file = arguments["file"].as_str().map(str::trim).filter(|f| !f.is_empty());
    let id = id_in(arguments, "message")?;
    let (from, to) = (seconds_in(arguments, "from")?.unwrap_or(0.0), seconds_in(arguments, "to")?);
    if to.is_some_and(|to| to <= from) {
        return Err("`to` comes after `from`.".into());
    }
    match (id, path) {
        (Some(_), Some(_)) => {
            Err("Give either a message (`message`, and `file`) or a file of yours (`path`), not both.".into())
        }
        (None, None) => {
            Err("Give the message's id, as `message` (and `file` for one of its files), or a file of yours, as `path`.".into())
        }
        (Some(id), None) => {
            let (message, _, said) = lookups::message_for(state, caller, id).await?;
            match file {
                None => voices(state, id, &message, &said, started).await,
                Some(name) => {
                    let Some(attachment) = message.attachments.iter().find(|a| a.name == name) else {
                        let names: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
                        return Err(if names.is_empty() {
                            format!("Message {id} holds no file.")
                        } else {
                            format!("Message {id} holds no file called {name}: it holds {}.", names.join(", "))
                        });
                    };
                    usable(state).await?;
                    let recording = Recording::kept(state, attachment.id, &attachment.name)?;
                    let mut answer = heard_in(state, &recording, from, to, started).await?;
                    answer["message"] = json!(id);
                    answer["in"] = json!(said);
                    answer["file"] = json!(attachment.name);
                    Ok(answer)
                }
            }
        }
        (None, Some(given)) => {
            usable(state).await?;
            let folders = caller.folders.clone();
            let owned = given.to_owned();
            let (file, _) = tokio::task::spawn_blocking(move || folders.open_to_read(&owned, LARGEST))
                .await
                .map_err(|e| format!("The file could not be read ({e})."))??;
            let mut answer = heard_in(state, &Recording::opened(file, given), from, to, started).await?;
            answer["path"] = json!(given);
            Ok(answer)
        }
    }
}

/// A recording to hear, open: the very file the model's worker reads, handed over to it (see `transcribe::heard_of_part`):
/// a voice message's or a message's file where Polybius keeps it, or, for one of the agent's folders, the file Polybius
/// opened (never through a link: see `drafting::Folders::open_to_read`), which no file put in its place later changes.
struct Recording {
    file: Arc<std::fs::File>,
    /// What it is called, in the server's log.
    name: String,
}

impl Recording {
    /// A message's file (or voice recording), as Polybius keeps it, called `name`.
    fn kept(state: &AppState, attachment: polybius_protocol::Id, name: &str) -> Result<Recording, String> {
        let path = crate::files::file_path(&state.layout.files(), attachment);
        let file = std::fs::File::open(&path).map_err(|e| format!("The file could not be read ({e})."))?;
        Ok(Recording { file: Arc::new(file), name: name.to_owned() })
    }

    /// A file Polybius opened (one of the agent's folders), at `path` in them.
    fn opened(file: std::fs::File, path: &str) -> Recording {
        Recording { file: Arc::new(file), name: path.to_owned() }
    }
}

/// What a file is, to know its length again: its device, its inode, its size, and when it and its inode last changed
/// (seconds and nanoseconds each).
type Identity = (u64, u64, u64, i64, i64, i64, i64);

/// What a recording's measuring found (see `length_of`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Length {
    /// How long it lasts, in seconds, by its sound.
    seconds: f64,
    /// Whether it can be sought in: one that cannot is decoded from its start for each part (see `transcribe::decode`).
    seekable: bool,
}

/// A measuring under way, on a thread of its own (see `length_of`): the calls waiting for it, and what it found once
/// it ends.
struct Measuring {
    stop: AtomicBool,
    waiting: Mutex<Waiting>,
    found: tokio::sync::watch::Sender<Option<Result<Length, String>>>,
}

/// Who waits for a measuring: how many calls, and whether one left it to go on to its end, for the next call (its time
/// ran out first). The last call given up stops it, unless one left it to go on.
#[derive(Default)]
struct Waiting {
    calls: usize,
    kept_on: bool,
}

/// The measurings under way, by what each file is (see `Identity`): a later call for the same file waits for the one
/// under way rather than measures it again.
static MEASURING: Mutex<Vec<(Identity, Arc<Measuring>)>> = Mutex::new(Vec::new());

fn measuring() -> std::sync::MutexGuard<'static, Vec<(Identity, Arc<Measuring>)>> {
    MEASURING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The length of `recording`, measured from its sound (`transcribe::measure_file`, with whether it can be sought in:
/// `transcribe::seekable`) or kept from a call before (`LENGTHS`), within the call's time from `started`: none when that
/// ran out first, the measuring left to go on to its end meanwhile (at the lowest priority), for the next call, which
/// waits for it, within its own time, rather than measure again. A call given up stops it at once, unless another
/// waits for it or one left it to go on.
async fn length_of(recording: &Recording, started: Instant) -> Result<Option<Length>, String> {
    length_by(recording, started, measured).await
}

/// The same, measured by `measure` (a stand-in, in a test).
async fn length_by(
    recording: &Recording,
    started: Instant,
    measure: impl FnOnce(std::fs::File, &AtomicBool) -> Result<Length, String> + Send + 'static,
) -> Result<Option<Length>, String> {
    let unread = |e: &dyn std::fmt::Display| format!("The file could not be read ({e}).");
    let meta = recording.file.metadata().map_err(|e| unread(&e))?;
    let identity = (meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec());
    let (under_way, mut found) = {
        // (The lengths looked at with the measurings held: one ending is either still here, or its length kept.)
        let mut measurings = measuring();
        if let Some((_, length)) = lengths().iter().find(|(kept, _)| *kept == identity) {
            return Ok(Some(*length));
        }
        let joined = measurings.iter().find(|(kept, _)| *kept == identity).map(|(_, m)| m.clone()).filter(|m| {
            let mut waiting = m.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            // (One stopping, its last call given up, is not waited for: measured again.)
            let going = !m.stop.load(Ordering::Relaxed);
            waiting.calls += usize::from(going);
            going
        });
        let under_way = match joined {
            Some(under_way) => under_way,
            None => {
                let file = recording.file.try_clone().map_err(|e| unread(&e))?;
                let under_way = Arc::new(Measuring {
                    stop: AtomicBool::new(false),
                    waiting: Mutex::new(Waiting { calls: 1, kept_on: false }),
                    found: tokio::sync::watch::Sender::new(None),
                });
                let thread = under_way.clone();
                std::thread::Builder::new()
                    .name("measuring".into())
                    .spawn(move || {
                        // SAFETY: a plain call on this thread itself (its own id), which takes no pointer: the thread
                        // is this measuring's alone, and ends with it.
                        #[allow(clippy::cast_sign_loss)]
                        unsafe {
                            libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 19);
                        }
                        let found = measure(file, &thread.stop);
                        if let Ok(length) = &found {
                            let mut lengths = lengths();
                            lengths.retain(|(kept, _)| *kept != identity);
                            lengths.push((identity, *length));
                            let over = lengths.len().saturating_sub(LENGTHS_KEPT);
                            lengths.drain(..over);
                        }
                        measuring().retain(|(_, m)| !Arc::ptr_eq(m, &thread));
                        thread.found.send_replace(Some(found));
                    })
                    .map_err(|e| unread(&e))?;
                measurings.retain(|(kept, _)| *kept != identity);
                measurings.push((identity, under_way.clone()));
                under_way
            }
        };
        let found = under_way.found.subscribe();
        (Waits { measuring: under_way, kept_on: false }, found)
    };
    let mut waits = under_way;
    match tokio::time::timeout_at(started + GIVEN_UP, found.wait_for(Option::is_some)).await {
        Ok(Ok(found)) => match found.clone() {
            Some(Ok(length)) => Ok(Some(length)),
            Some(Err(problem)) => Err(format!("{problem}: it holds no sound Polybius reads (audio, or a video's sound).")),
            None => Err(unread(&"it was not measured")),
        },
        Ok(Err(_)) => Err(unread(&"it was not measured")),
        Err(_) => {
            // (Left to measure to its end, for the next call.)
            waits.kept_on = true;
            Ok(None)
        }
    }
}

/// A recording's length and whether it can be sought in, measured from its open `file` (stopped as soon as `stop` is
/// set).
#[allow(clippy::cast_precision_loss)]
fn measured(file: std::fs::File, stop: &AtomicBool) -> Result<Length, String> {
    use std::io::{Seek, SeekFrom};
    let unread = |e: std::io::Error| format!("Could not read the recording: {e}");
    let mut again = file.try_clone().map_err(unread)?;
    again.seek(SeekFrom::Start(0)).map_err(unread)?;
    let seconds = crate::transcribe::measure_file(again, stop)? as f64 / 1000.0;
    let mut again = file;
    again.seek(SeekFrom::Start(0)).map_err(unread)?;
    Ok(Length { seconds, seekable: crate::transcribe::seekable(again, seconds) })
}

fn lengths() -> std::sync::MutexGuard<'static, Vec<(Identity, Length)>> {
    LENGTHS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call waiting for a measuring: dropped, it waits no more; and, if it was the last and none left the measuring to go
/// on (`kept_on`: this one did, its time run out), the measuring stops.
struct Waits {
    measuring: Arc<Measuring>,
    kept_on: bool,
}

impl Drop for Waits {
    fn drop(&mut self) {
        let mut waiting = self.measuring.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.calls = waiting.calls.saturating_sub(1);
        waiting.kept_on |= self.kept_on;
        if waiting.calls == 0 && !waiting.kept_on {
            self.measuring.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A message's voice recordings, transcribed again, one after another, within the call's time (see `listen`).
#[allow(clippy::cast_precision_loss)]
async fn voices(
    state: &AppState,
    id: polybius_protocol::Id,
    message: &polybius_protocol::Message,
    said: &str,
    started: Instant,
) -> Result<Value, String> {
    let voices: Vec<_> = message.attachments.iter().filter(|a| a.kind == AttachmentKind::Voice).collect();
    if voices.is_empty() {
        let files: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
        return Err(if files.is_empty() {
            format!("Message {id} holds no voice message.")
        } else {
            format!("Message {id} holds no voice message: name one of its files as `file` ({}).", files.join(", "))
        });
    }
    usable(state).await?;
    let mut heard = Vec::new();
    // (Whether a voice message was heard, in part at least, in this call; and whether its time ran out.)
    let (mut any, mut out_of_time) = (false, false);
    for voice in voices {
        let length = voice.duration_ms.map(|ms| ms as f64 / 1000.0);
        let kept = voice.transcript.as_deref().unwrap_or_default();
        let listened = if out_of_time {
            None
        } else {
            // (A voice message's file missing is its entry's problem: the others are heard all the same.)
            Some(match Recording::kept(state, voice.id, &voice.name) {
                Ok(recording) => listened_in(state, &recording, 0.0, None, started, !any).await,
                Err(problem) => Err(problem),
            })
        };
        if let Some(Ok((_, listened))) = &listened {
            any |= listened.reached > 0.0;
            // (The model failing on one is not the call's time running out: the next is heard all the same.)
            out_of_time = matches!(listened.stopped, Some(Stopped::Time | Stopped::Measuring));
        }
        heard.push(voice_entry(&voice.name, length, kept, listened));
    }
    Ok(json!({
        "message": id,
        "in": said,
        "model": crate::transcribe::MODEL,
        "voice": heard,
        "note": "`kept` is the transcript the message shows, `heard` this one. The message is not changed: its sender \
            corrects their own transcript.",
    }))
}

/// What the answer says of a voice message (`name`, of `length` seconds, its transcript `kept`): what was `listened`
/// of it, where to go on from if not all of it; or that it was not heard (none: the call's time ran out before it),
/// or why.
fn voice_entry(
    name: &str,
    length: Option<f64>,
    kept: &str,
    listened: Option<Result<(Option<Length>, Listened), String>>,
) -> Value {
    let mut entry = json!({ "name": name, "length": self::length(length), "kept": kept });
    let again = format!(" and `file` \"{name}\"");
    match listened {
        None => {
            entry["next"] = json!(format!("Not heard: this call's time ran out before it. Ask again with `file` \"{name}\"."));
        }
        Some(Err(problem)) => entry["problem"] = json!(problem),
        Some(Ok((total, Listened { words, speech, reached, stopped, .. }))) => {
            // (Heard from its start to where it got: its quiet at either end shown as pauses.)
            let heard = Heard { words, speech, from: 0.0, to: reached };
            entry["heard"] = json!(crate::transcribe::written(&heard));
            if let Some(warning) = crate::transcribe::too_short(&heard) {
                entry["warning"] = json!(warning);
            }
            if let Some(stopped) = &stopped {
                let next = more_follows(stopped, 0.0, reached, !heard.words.is_empty(), &again);
                entry["next"] = json!(next + &unseekable(total, stopped));
            } else if total.is_some_and(|total| reached < total.seconds) {
                entry["next"] = json!(beyond_the_hour(reached, &again));
            }
        }
    }
    entry
}

/// Whether the server's model may transcribe now: on, and Polybius's own.
async fn usable(state: &AppState) -> Result<(), String> {
    if crate::transcribe::by_command() {
        return Err("This server transcribes by a command of its own: Polybius cannot run it again.".into());
    }
    if !crate::transcribe::on(state).await {
        return Err("Transcription is off on this server (Server → Settings → Transcription).".into());
    }
    Ok(())
}

/// `recording` (audio, or a video's sound) from `from` seconds to `to` (its end if none, an hour at most), transcribed
/// a part at a time within the call's time from `started` (see `listen`): see `file_answer`.
async fn heard_in(
    state: &AppState,
    recording: &Recording,
    from: f64,
    to: Option<f64>,
    started: Instant,
) -> Result<Value, String> {
    let (length, listened) = listened_in(state, recording, from, to, started, true).await?;
    Ok(file_answer(length, from, to, listened))
}

/// The answer for a stretch of a file asked from `from` seconds to `to` (its end if none), of `length` (none if the
/// call's time ran out before it was measured), and what was `listened` of it: its blocks of speech and pauses with
/// their times, the file's length, and where to go on from if there is more.
fn file_answer(length: Option<Length>, from: f64, to: Option<f64>, listened: Listened) -> Value {
    let Listened { words, speech, reached, stopped, .. } = listened;
    // (The stretch heard, from where it was asked to where it got: its quiet at either end shown as pauses.)
    let heard = Heard { words, speech, from, to: reached };
    let mut answer = json!({
        "model": crate::transcribe::MODEL,
        "from": moment(from),
        "to": moment(reached),
        "transcript": crate::transcribe::lines(&heard),
        "note": "Polybius keeps none of this: write it wherever the work needs it. Each line is a block, its times \
            first: what was said, or `…` for a pause (no one spoke for two seconds or more, the stretch's start and \
            end included).",
    });
    if let Some(Length { seconds, .. }) = length {
        answer["length"] = json!(self::length(Some(seconds)));
    }
    if let Some(warning) = crate::transcribe::too_short(&heard) {
        answer["warning"] = json!(warning);
    }
    let again = to.map(|to| format!(" and the same `to` (\"{}\")", moment(to))).unwrap_or_default();
    if let Some(stopped) = &stopped {
        answer["next"] = json!(more_follows(stopped, from, reached, !heard.words.is_empty(), &again) + &unseekable(length, stopped));
    } else if let Some(total) = length.map(|length| length.seconds)
        && reached < to.unwrap_or(total).min(total)
    {
        answer["next"] = json!(beyond_the_hour(reached, &again));
    }
    answer
}

/// What an answer adds when the call's time ran out on a recording of `length` that cannot be sought in: why its parts
/// take longer far into it.
fn unseekable(length: Option<Length>, stopped: &Stopped) -> String {
    match (length, stopped) {
        (Some(Length { seekable: false, .. }), Stopped::Time) => " This file cannot be sought in: each part is decoded \
            from its start, so a part far into a long file takes longer to reach, and may not fit in a call. Converted \
            (to MP3, say), it is heard as fast anywhere in it."
            .into(),
        _ => String::new(),
    }
}

/// What an answer says when it heard all a call hears (an hour) before the end of what was asked: where to go on from
/// (`reached`), and what else to ask with (`again`).
fn beyond_the_hour(reached: f64, again: &str) -> String {
    format!(
        "There is more: a call hears an hour at most. Ask again with `from` \"{}\"{again} for the rest.",
        moment(reached)
    )
}

/// The length of `recording` (none if the call's time ran out before it was measured), and what was heard of it from
/// `from` seconds to `to` (its end if none, an hour at most), within the call's time from `started` (see `listen`; its
/// first part asked however little time seems left if `first`), with the admins' hints and corrections. A failure
/// before anything was heard is the call's; after, the answer says where it got to.
async fn listened_in(
    state: &AppState,
    recording: &Recording,
    from: f64,
    to: Option<f64>,
    started: Instant,
    first: bool,
) -> Result<(Option<Length>, Listened), String> {
    let Some(length) = length_of(recording, started).await? else {
        let stopped = Some(Stopped::Measuring);
        return Ok((None, Listened { reached: from, stopped, ..Listened::default() }));
    };
    let total = length.seconds;
    if from >= total {
        return Err(format!("It lasts {}: `from` is past its end.", self::length(Some(total))));
    }
    let wanted = to.unwrap_or(total).min(total);
    // (Read once, before any of it is heard: never in a part's time, which may run out.)
    let (hints, corrections) = crate::transcribe::hints_and_corrections(state).await;
    let (file, name, hints) = (&recording.file, recording.name.as_str(), hints.as_slice());
    let hold = || crate::transcribe::hold(state, crate::transcribe::deadline());
    let hear = move |held, at, until| crate::transcribe::heard_of_part(held, file, name, at, Some(until), hints);
    let mut listened = listen(from, wanted.min(from + AT_ONCE), wanted, started, first_speed(), first, hold, hear).await;
    // (Corrected once, joined: a correction may span two parts.)
    crate::transcribe::correct(&corrections, &mut listened.words);
    remember_speed(&listened);
    match &listened.stopped {
        Some(Stopped::Failed(problem)) if listened.reached <= from => Err(problem.clone()),
        _ => Ok((Some(length), listened)),
    }
}

/// How fast the model is taken to hear before a call has measured it: `FIRST_SPEED`, or slower as the last call
/// measured, never slower than `SLOWEST_FIRST`.
fn first_speed() -> f64 {
    let last = f64::from_bits(LAST_SPEED.load(Ordering::Relaxed));
    if last > 0.0 { last.clamp(SLOWEST_FIRST, FIRST_SPEED) } else { FIRST_SPEED }
}

/// Keeps how fast the model heard in a call, for the next one's first part (see `first_speed`): only what it measured
/// of parts heard to their end.
fn remember_speed(listened: &Listened) {
    if let Some(speed) = listened.speed {
        LAST_SPEED.store(speed.to_bits(), Ordering::Relaxed);
    }
}

/// What was heard of a stretch of a recording, part by part (see `listen`).
#[derive(Debug, Default)]
struct Listened {
    words: Vec<Word>,
    /// The seconds of speech in what was kept.
    speech: f64,
    /// Where it was heard up to, in seconds: where the next part starts.
    reached: f64,
    /// Why it stopped before the stretch's end, if it did.
    stopped: Option<Stopped>,
    /// How fast the model heard speech, in seconds of it a second of its own work (not the wait for it), once it heard
    /// enough of it (`MEASURED_SPEECH`) in parts heard to their end.
    speed: Option<f64>,
}

/// Why a stretch was not heard to its end.
#[derive(Debug, PartialEq)]
enum Stopped {
    /// The call's time ran out.
    Time,
    /// The call's time ran out while the file was measured (which goes on, for the next call).
    Measuring,
    /// The model failed (what it said).
    Failed(String),
}

/// Hears the stretch from `from` seconds to `end` a part at a time within the call's time from `started`, of what was
/// asked up to `wanted` (`end` may stop before it: the hour a call hears at most): for each part, the model is held
/// (`hold`), then asked (`hear`: from, to; what it heard, and how long it took once asked). Each part ending before
/// `wanted` ends after its last whole sentence, and the next starts there, in this call or the next.
///
/// A part is planned once the model is held (the wait for it, behind a voice message say, counts), to be likely to end
/// by `PLANNED`: as long as `PART` at most and `SHORTEST` at least (or what is left of the stretch), at the speed the
/// model heard speech at so far in the call (`first`, before it heard `MEASURED_SPEECH` of it), as if all the part
/// were speech (quiet is heard far faster, and a quiet start says nothing of the speech after it). When none fits, the
/// model is let go of unasked. The first part is asked however little time seems left if `guaranteed` (a call's
/// first: one that never asks never measures), while `GUARANTEED_LEFT` is left at least. One still under way at
/// `GIVEN_UP` is given up (dropped, which stops its work), nothing of it kept, nor how fast it went.
#[allow(clippy::too_many_arguments)]
async fn listen<W, HF, H, AF, A>(
    from: f64,
    end: f64,
    wanted: f64,
    started: Instant,
    first: f64,
    guaranteed: bool,
    mut hold: H,
    mut hear: A,
) -> Listened
where
    H: FnMut() -> HF,
    HF: Future<Output = Result<W, String>>,
    A: FnMut(W, f64, f64) -> AF,
    AF: Future<Output = Result<(Heard, Duration), String>>,
{
    let mut listened = Listened { reached: from, ..Listened::default() };
    // (The parts asked, the seconds of speech heard in them, and the seconds the model took to hear them.)
    let (mut parts, mut spoken, mut took) = (0_u32, 0.0, 0.0);
    while listened.reached < end {
        let at = listened.reached;
        // (Where a part from `at` would end, planned with the time left now; none if no part fits.)
        let plan = |elapsed: Duration| {
            let speed = if spoken >= MEASURED_SPEECH && took > 0.0 { spoken / took } else { first };
            let left = PLANNED.saturating_sub(elapsed).as_secs_f64();
            let mut length = PART.min(speed * left * PLANNED_SHARE);
            if guaranteed && parts == 0 && GIVEN_UP.saturating_sub(elapsed) >= GUARANTEED_LEFT {
                length = length.max(SHORTEST);
            }
            let until = (at + length).min(end);
            (elapsed < GIVEN_UP && until > at && (until >= end || until - at >= SHORTEST)).then_some(until)
        };
        // (Not waited for at all when none would fit even now.)
        if plan(started.elapsed()).is_none() {
            listened.stopped = Some(Stopped::Time);
            break;
        }
        let held = match tokio::time::timeout_at(started + GIVEN_UP, hold()).await {
            Ok(Ok(held)) => held,
            Ok(Err(problem)) => {
                listened.stopped = Some(Stopped::Failed(problem));
                break;
            }
            Err(_) => {
                listened.stopped = Some(Stopped::Time);
                break;
            }
        };
        let Some(until) = plan(started.elapsed()) else {
            // (Let go of unasked: what it waited for left too little time.)
            drop(held);
            listened.stopped = Some(Stopped::Time);
            break;
        };
        parts += 1;
        let (mut heard, hearing) = match tokio::time::timeout_at(started + GIVEN_UP, hear(held, at, until)).await {
            Ok(Ok(heard)) => heard,
            Ok(Err(problem)) => {
                listened.stopped = Some(Stopped::Failed(problem));
                break;
            }
            Err(_) => {
                listened.stopped = Some(Stopped::Time);
                break;
            }
        };
        spoken += heard.speech.clamp(0.0, until - at);
        took += hearing.as_secs_f64();
        if spoken >= MEASURED_SPEECH && took > 0.0 {
            listened.speed = Some(spoken / took);
        }
        // (A part before the end of what was asked ends after its last whole sentence: what follows is heard again
        // with the next.)
        let (kept, next) = match crate::transcribe::cut_at_sentence(&heard.words, at, until) {
            (kept, next) if until < wanted && next > at => (kept, next),
            _ => (heard.words.len(), until),
        };
        // (The speech of the stretch kept: as much of the part's as it is of the part.)
        listened.speech += heard.speech * ((next - at) / (until - at)).clamp(0.0, 1.0);
        heard.words.truncate(kept);
        listened.words.append(&mut heard.words);
        listened.reached = next;
        if until >= end {
            break;
        }
    }
    listened
}

/// A moment to go on from, as `from` takes it: as a clock reads it, with its hundredths when it falls between two
/// seconds (`2:05.90`), so that a call going on from there starts where the last one stopped.
fn moment(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let hundredths = (seconds.max(0.0) * 100.0).round() as i64;
    #[allow(clippy::cast_precision_loss)]
    let clock = crate::transcribe::clock(hundredths as f64 / 100.0);
    match hundredths % 100 {
        0 => clock,
        part => format!("{clock}.{part:02}"),
    }
}

/// What an answer says when it stopped before the end of what was asked (from `from` seconds): why, where it was
/// heard up to (`reached`), whether it `heard` anything, and how to ask for the rest (`again`: what else to ask with).
fn more_follows(stopped: &Stopped, from: f64, reached: f64, heard: bool, again: &str) -> String {
    let at = moment(reached);
    let rest = format!("Ask again with `from` \"{at}\"{again} for the rest");
    match stopped {
        Stopped::Time if !heard && reached <= from => format!(
            "More follows: this call's time ran out before the model could hear any of it (the file was measured first, \
             the model was busy with other speech, or the server is loaded). {rest}."
        ),
        Stopped::Time => format!(
            "More follows: heard up to {at}, where this call's time ran out. {rest}: it goes on from there, no word \
             lost or repeated."
        ),
        Stopped::Measuring => format!(
            "More follows: this call's time ran out while the file's length was measured (a long file, or a loaded \
             server). The measuring goes on: the next call for this file waits for it rather than measure it again, \
             and starts hearing as soon as it ends (at once, if it ended by then). {rest}."
        ),
        Stopped::Failed(problem) => format!("More follows: the model failed at {at} ({problem}). {rest}."),
    }
}

/// A moment in the arguments, as seconds (`90`) or as a clock reads it (`1:30`, `1:02:30`).
fn seconds_in(arguments: &Value, key: &str) -> Result<Option<f64>, String> {
    let bad = || format!("`{key}` is a moment in the file: seconds (`90`), or `m:ss` (`1:30`), or `h:mm:ss`.");
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_f64().filter(|s| *s >= 0.0).map(Some).ok_or_else(bad),
        Value::String(text) => {
            let mut seconds = 0.0;
            for part in text.trim().split(':') {
                let n: f64 = part.trim().parse().map_err(|_| bad())?;
                if n < 0.0 {
                    return Err(bad());
                }
                seconds = seconds * 60.0 + n;
            }
            Ok(Some(seconds))
        }
        _ => Err(bad()),
    }
}

/// A length or a moment as `read` shows it (`0:08`, `1:02:30`).
fn length(seconds: Option<f64>) -> String {
    crate::transcribe::clock(seconds.unwrap_or(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::{
        Calls, call,
        tests::{caller, workspace},
    };

    #[tokio::test]
    async fn only_a_voice_message_is_transcribed_again() {
        let (state, data, users) = workspace("transcribe-again").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let again = async |arguments: Value| call(&state, &bo, &calls, "transcribe", &arguments).await;
        assert!(again(json!({})).await.unwrap_err().contains("`message`"));
        assert!(again(json!({ "message": 1, "path": "x.mp3" })).await.unwrap_err().contains("not both"));
        assert!(again(json!({ "message": 1, "from": "a:b" })).await.unwrap_err().contains("`from`"));
        assert!(again(json!({ "message": 1, "from": 60, "to": "0:30" })).await.unwrap_err().contains("after `from`"));
        assert!(again(json!({ "message": 1, "file": "talk.mp4" })).await.unwrap_err().contains("holds no file"));
        assert!(again(json!({ "path": "../../etc/passwd" })).await.is_err());
        assert!(again(json!({ "message": 99 })).await.unwrap_err().contains("no message 99"));
        // Never where the agent may not look (a conversation between two others).
        assert!(again(json!({ "message": 3 })).await.is_err());
        assert!(again(json!({ "message": 1 })).await.unwrap_err().contains("holds no voice message"));
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO attachments (message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
                 VALUES (1, 2, 'voice.webm', 'audio/webm', 10, 'voice', 8000, 'for voice transcription.', 0)",
                (),
            )
            .await
            .unwrap();
        // With transcription off, it says so.
        crate::db::set_setting(&state.accounts, "transcription", Some("off")).await.unwrap();
        let off = again(json!({ "message": 1 })).await.unwrap_err();
        assert!(off.contains("Transcription is off"), "{off}");
        let off = again(json!({ "message": 1, "file": "voice.webm" })).await.unwrap_err();
        assert!(off.contains("Transcription is off"), "{off}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A talk as a stand-in for the model hears it: a word a second (`w0` from 0 to 0.8 s, `w1` from 1 to 1.8 s…), a
    /// sentence every seven words (`w6.`, `w13.`…), for `total` seconds.
    fn talk(from: f64, until: f64) -> Vec<Word> {
        (0..)
            .map(f64::from)
            .take_while(|k| *k < until)
            .filter(|k| *k >= from && k + 0.8 <= until)
            .map(|k| Word {
                from: k,
                to: k + 0.8,
                text: if k.rem_euclid(7.0) == 6.0 { format!("w{k}.") } else { format!("w{k}") },
            })
            .collect()
    }

    /// The model held by the stand-in (see `model`).
    type Holding = std::pin::Pin<Box<dyn Future<Output = Result<(), String>>>>;
    /// A part being heard by the stand-in for the model.
    type Hearing = std::pin::Pin<Box<dyn Future<Output = Result<(Heard, Duration), String>>>>;
    /// The stand-in for the model: how it is held, how it hears, and how many parts it was asked.
    type StandIn = (Box<dyn FnMut() -> Holding>, Box<dyn FnMut((), f64, f64) -> Hearing>, std::rc::Rc<std::cell::Cell<usize>>);

    /// The stand-in for the model: it hears each part of `talk` at `speed` seconds of sound a second (`speeds`, a part
    /// after another; the last one for all after), on the test's own clock; and counts the parts.
    fn model(speeds: &[f64]) -> StandIn {
        held_model(speeds, Duration::ZERO)
    }

    /// The same, held for each part only after `held` (a voice message heard before it, say).
    fn held_model(speeds: &[f64], held: Duration) -> StandIn {
        let speeds = speeds.to_vec();
        heard_by(held, move |part, from, until| {
            let speed = speeds[part.min(speeds.len() - 1)];
            (Duration::from_secs_f64((until - from) / speed), Heard { words: talk(from, until), speech: until - from, from, to: until })
        })
    }

    /// A stand-in for the model held after `held`, which takes as long and hears what `hears` says of each part (its
    /// number, from, to).
    fn heard_by(held: Duration, hears: impl Fn(usize, f64, f64) -> (Duration, Heard) + 'static) -> StandIn {
        let parts = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = parts.clone();
        let hold = move || Box::pin(async move { tokio::time::sleep(held).await; Ok(()) }) as Holding;
        let hear = move |(), from: f64, until: f64| {
            let (hearing, heard) = hears(counted.get(), from, until);
            counted.set(counted.get() + 1);
            Box::pin(async move {
                tokio::time::sleep(hearing).await;
                Ok((heard, hearing))
            }) as Hearing
        };
        (Box::new(hold), Box::new(hear), parts)
    }

    fn texts(words: &[Word]) -> Vec<String> {
        words.iter().map(|w| w.text.clone()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_file_answers_in_parts_within_the_call_s_time() {
        // An hour, by a model twice as fast as real time: far more than a call's time.
        let started = Instant::now();
        let (hold, hear, parts) = model(&[2.0]);
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        assert_eq!(heard.stopped, Some(Stopped::Time));
        assert!(started.elapsed() <= PLANNED, "{:?}", started.elapsed());
        // What it heard in that time, in parts (the first planned at real time, the next at the speed measured), each
        // ending at a sentence: every word up to where it stopped, once, and that is where to go on from.
        assert!(parts.get() >= 2, "{} parts", parts.get());
        assert!(heard.reached > 200.0 && heard.reached < 300.0, "{}", heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        let last = heard.words.last().unwrap();
        assert!(last.text.ends_with('.') && heard.reached > last.to && heard.reached < last.from + 1.0, "{last:?}");
        assert!((heard.speed.unwrap() - 2.0).abs() < 0.01, "{:?}", heard.speed);

        // A model that slows down past what was measured (the server loaded at once): the part under way is given up
        // at the last moment, nothing of it kept, and it answers what it heard before.
        let started = Instant::now();
        let (hold, hear, parts) = model(&[2.0, 0.2]);
        let heard = listen(60.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get()), (Some(Stopped::Time), 2));
        assert!(started.elapsed() >= GIVEN_UP && started.elapsed() < GIVEN_UP + Duration::from_secs(1));
        assert_eq!(texts(&heard.words), texts(&talk(60.0, heard.reached)));
        assert!(heard.reached > 60.0 + SHORTEST && heard.reached < 60.0 + 1.0 * PLANNED.as_secs_f64(), "{}", heard.reached);
        // (How fast it went is of the part heard: the one given up says nothing.)
        assert!((heard.speed.unwrap() - 2.0).abs() < 0.01, "{:?}", heard.speed);

        // Little time left (the file measured meanwhile, say): the call's first part is asked all the same, the
        // shortest, and heard if the model is fast enough...
        let late = Instant::now() - (GIVEN_UP - GUARANTEED_LEFT);
        let (hold, hear, parts) = model(&[4.0]);
        let heard = listen(30.0, 3600.0, 3600.0, late, FIRST_SPEED, true, hold, hear).await;
        assert_eq!(heard.stopped, Some(Stopped::Time));
        assert!(parts.get() >= 1 && heard.reached > 30.0 + SHORTEST / 2.0, "{} parts, to {}", parts.get(), heard.reached);
        assert!(late.elapsed() < GIVEN_UP, "{:?}", late.elapsed());
        // ...or given up when it is not: nothing kept, and where to go on from is where it was asked from.
        let (hold, hear, parts) = model(&[0.5]);
        let started = Instant::now() - (GIVEN_UP - GUARANTEED_LEFT);
        let heard = listen(30.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get(), heard.reached, heard.speed), (Some(Stopped::Time), 1, 30.0, None));
        assert!(started.elapsed() < GIVEN_UP + Duration::from_secs(1));
        let said = more_follows(&Stopped::Time, 30.0, 30.0, false, "");
        assert!(said.contains("before the model could hear any of it") && said.contains("`from` \"0:30\""), "{said}");
        // Too little time left for even the shortest part to be heard (the file measured all along, say): none asked.
        let (hold, hear, parts) = model(&[4.0]);
        let heard = listen(0.0, 3600.0, 3600.0, Instant::now() - PLANNED, FIRST_SPEED, true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get()), (Some(Stopped::Time), 0));
        // Not a call's first part (a second voice message of a message, after the first): none asked.
        let (hold, hear, parts) = model(&[4.0]);
        let heard = listen(0.0, 3600.0, 3600.0, Instant::now() - PLANNED, FIRST_SPEED, false, hold, hear).await;
        assert_eq!((heard.stopped, parts.get()), (Some(Stopped::Time), 0));

        // A short stretch is heard to its end in one part, its last word kept even with no sentence ending there.
        let (hold, hear, parts) = model(&[1.0]);
        let heard = listen(0.0, 40.0, 40.0, Instant::now(), FIRST_SPEED, true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get(), heard.reached), (None, 1, 40.0));
        assert_eq!(texts(&heard.words), texts(&talk(0.0, 40.0)));

        // At the hour a call hears at most (here before the end asked), it stops at a sentence too, to go on from.
        let (hold, hear, _) = model(&[4.0]);
        let heard = listen(0.0, 100.0, 200.0, Instant::now(), FIRST_SPEED, true, hold, hear).await;
        assert_eq!(heard.stopped, None);
        assert!(heard.reached > 90.0 && heard.reached < 100.0, "{}", heard.reached);
        assert!(heard.words.last().unwrap().text.ends_with('.'));
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        let moments = (moment(heard.reached), moment(90.0), moment(3725.5));
        assert_eq!(moments, ("1:37.90".into(), "1:30".into(), "1:02:05.50".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn going_on_from_where_a_call_stopped_loses_and_repeats_nothing() {
        // Twenty minutes, at real time: calls one after another, each from where the last said to go on from.
        let (total, mut from, mut calls) = (1200.0, 0.0, 0);
        let mut words = Vec::new();
        loop {
            calls += 1;
            let (hold, hear, _) = model(&[1.0]);
            let mut heard = listen(from, total, total, Instant::now(), FIRST_SPEED, true, hold, hear).await;
            words.append(&mut heard.words);
            match heard.stopped {
                None => break,
                Some(stopped) => {
                    assert_eq!(stopped, Stopped::Time);
                    let said = more_follows(&stopped, from, heard.reached, true, "");
                    assert!(said.contains(&format!("`from` \"{}\"", moment(heard.reached))), "{said}");
                    assert!(heard.reached > from);
                    // (As the agent asks again: `from` as the answer wrote it, to the second.)
                    from = seconds_in(&json!({ "from": moment(heard.reached) }), "from").unwrap().unwrap();
                }
            }
        }
        assert!(calls >= 8, "{calls} calls");
        assert_eq!(texts(&words), texts(&talk(0.0, total)));
    }

    #[tokio::test(start_paused = true)]
    async fn calls_given_up_while_the_model_is_busy_leave_the_next_hearing_all_the_same() {
        // The model busy with something else (a long voice message) past the time of each call: every call is given
        // up before its first part is heard, and none says how fast the model hears (it never worked for them).
        for _ in 0..4 {
            let started = Instant::now();
            let (hold, hear, parts) = held_model(&[2.0], GIVEN_UP * 2);
            let heard = listen(0.0, 3600.0, 3600.0, started, first_speed(), true, hold, hear).await;
            assert_eq!((&heard.stopped, heard.reached, heard.speed, parts.get()), (&Some(Stopped::Time), 0.0, None, 0));
            assert!(started.elapsed() < GIVEN_UP + Duration::from_secs(1), "{:?}", started.elapsed());
            remember_speed(&heard);
            assert!(first_speed() >= SLOWEST_FIRST, "{}", first_speed());
        }
        // The model free again: the next call hears, even planned as slow as a call may be, and late.
        let started = Instant::now() - Duration::from_secs(60);
        let (hold, hear, parts) = held_model(&[1.0], Duration::from_secs(2));
        let heard = listen(0.0, 3600.0, 3600.0, started, SLOWEST_FIRST, true, hold, hear).await;
        assert!(parts.get() >= 1 && heard.reached > SHORTEST / 2.0, "{} parts, to {}", parts.get(), heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        // (Its speed is of the model's own work, not of the wait for it.)
        assert!((heard.speed.unwrap() - 1.0).abs() < 0.01, "{:?}", heard.speed);
        // A speed measured slower than a first part may plan for is planned at the slowest.
        remember_speed(&Listened { speed: Some(0.01), ..Listened::default() });
        assert!((first_speed() - SLOWEST_FIRST).abs() < 1e-9 || first_speed() > SLOWEST_FIRST);
        remember_speed(&Listened { speed: Some(FIRST_SPEED), ..Listened::default() });
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_is_planned_once_the_model_is_held() {
        // The model busy for a minute before each part (a voice message heard first): the part is planned with the
        // time left once it is held, and heard to its end, never given up.
        let started = Instant::now();
        let (hold, hear, parts) = held_model(&[1.0], Duration::from_secs(60));
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        assert_eq!((&heard.stopped, parts.get()), (&Some(Stopped::Time), 1));
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
        assert!(heard.reached > 60.0, "{}", heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        // Held only when too little is left for any part: let go of unasked, even a call's first.
        let started = Instant::now();
        let (hold, hear, parts) = held_model(&[1.0], PLANNED);
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        assert_eq!((&heard.stopped, parts.get(), heard.reached), (&Some(Stopped::Time), 0, 0.0));
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_start_does_not_make_the_dense_speech_after_it_overrun_the_call() {
        // Quiet for 200 seconds, heard at 25 times real time; then a word a second, heard at real time.
        let quiet = 200.0;
        let (hold, hear, parts) = heard_by(Duration::ZERO, move |_, from: f64, until: f64| {
            let speech = (until - from.max(quiet)).max(0.0);
            let hearing = Duration::from_secs_f64((until.min(quiet) - from).max(0.0) / 25.0 + speech);
            (hearing, Heard { words: talk(from.max(quiet), until), speech, from, to: until })
        });
        let started = Instant::now();
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, true, hold, hear).await;
        // Planned as if each part were all speech: none overruns the call (none given up), and the speech is heard.
        assert_eq!(heard.stopped, Some(Stopped::Time));
        assert!(parts.get() >= 3, "{} parts", parts.get());
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
        assert!(heard.reached > quiet + 60.0, "{}", heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(quiet, heard.reached)));
        // (Its speed, of the model's work on speech: no faster than real time, whatever the quiet.)
        assert!(heard.speed.is_some_and(|speed| speed <= 1.0), "{:?}", heard.speed);
    }

    /// What was heard of a talk from `from` seconds to `reached`, stopped or not.
    fn listened(from: f64, reached: f64, stopped: Option<Stopped>) -> Listened {
        Listened { words: talk(from, reached), speech: reached - from, reached, stopped, speed: Some(2.0) }
    }

    /// The length of a recording of `seconds`, which can be sought in.
    fn len(seconds: f64) -> Length {
        Length { seconds, seekable: true }
    }

    #[test]
    fn a_file_s_answer_says_what_was_heard_and_where_to_go_on_from() {
        let next = |answer: &Value| answer["next"].as_str().unwrap_or_default().to_owned();
        // Stopped by the call's time, words heard: `to` is where it got, and `next` says to go on from there.
        let answer = file_answer(Some(len(600.0)), 60.0, None, listened(60.0, 97.9, Some(Stopped::Time)));
        let read = |key: &str| answer[key].as_str().unwrap_or_default().to_owned();
        assert_eq!((read("from"), read("to"), read("length")), ("1:00".into(), "1:37.90".into(), "10:00".into()));
        assert!(read("transcript").contains("w97"), "{}", read("transcript"));
        let said = next(&answer);
        assert!(said.contains("heard up to 1:37.90") && said.contains("`from` \"1:37.90\" for the rest"), "{said}");
        // Asked up to a `to`: the rest is asked with the same `to`.
        let answer = file_answer(Some(len(600.0)), 60.0, Some(300.0), listened(60.0, 97.9, Some(Stopped::Time)));
        let said = next(&answer);
        assert!(said.contains("`from` \"1:37.90\" and the same `to` (\"5:00\") for the rest"), "{said}");
        // All of it heard: nothing more.
        let answer = file_answer(Some(len(600.0)), 60.0, Some(100.0), listened(60.0, 100.0, None));
        assert!(answer.get("next").is_none() && answer["to"] == "1:40", "{answer}");
        // The hour a call hears, before the `to` asked: where to go on from, with the same `to`.
        let answer = file_answer(Some(len(7200.0)), 0.0, Some(5000.0), listened(0.0, 3598.9, None));
        let said = next(&answer);
        assert!(said.contains("an hour at most"), "{said}");
        assert!(said.contains("`from` \"59:58.90\" and the same `to` (\"1:23:20\") for the rest"), "{said}");
        let answer = file_answer(Some(len(7200.0)), 0.0, None, listened(0.0, 3598.9, None));
        assert!(next(&answer).contains("`from` \"59:58.90\" for the rest"), "{}", next(&answer));
        // The model failed after silent parts: where it got to, still.
        let silent = Listened { reached: 120.0, stopped: Some(Stopped::Failed("it broke".into())), ..Listened::default() };
        let answer = file_answer(Some(len(600.0)), 60.0, None, silent);
        let said = next(&answer);
        assert!(said.contains("failed at 2:00 (it broke)") && said.contains("`from` \"2:00\""), "{said}");
        assert_eq!(answer["to"], "2:00");
        // The call's time ran out while the file was measured: no length yet, and the next call goes on.
        let measuring = Listened { reached: 30.0, stopped: Some(Stopped::Measuring), ..Listened::default() };
        let answer = file_answer(None, 30.0, None, measuring);
        assert!(answer.get("length").is_none(), "{answer}");
        let said = next(&answer);
        assert!(said.contains("length was measured") && said.contains("`from` \"0:30\""), "{said}");
        assert!(said.contains("waits for it rather than measure it again"), "{said}");
        // A file that cannot be sought in, its call's time run out: why its parts take longer.
        let stuck = Length { seconds: 3600.0, seekable: false };
        let answer = file_answer(Some(stuck), 1800.0, None, listened(1800.0, 1800.0, Some(Stopped::Time)));
        assert!(next(&answer).contains("cannot be sought in"), "{}", next(&answer));
        let answer = file_answer(Some(len(3600.0)), 1800.0, None, listened(1800.0, 1800.0, Some(Stopped::Time)));
        assert!(!next(&answer).contains("cannot be sought in"), "{}", next(&answer));
    }

    #[test]
    fn a_voice_message_s_entry_says_what_was_heard_and_where_to_go_on_from() {
        let next = |entry: &Value| entry["next"].as_str().unwrap_or_default().to_owned();
        let entry = voice_entry("v.webm", Some(600.0), "kept.", Some(Ok((Some(len(600.0)), listened(0.0, 97.9, Some(Stopped::Time))))));
        assert_eq!((entry["length"].as_str(), entry["kept"].as_str()), (Some("10:00"), Some("kept.")));
        assert!(entry["heard"].as_str().unwrap().contains("w97"), "{entry}");
        let said = next(&entry);
        assert!(said.contains("heard up to 1:37.90") && said.contains("`from` \"1:37.90\" and `file` \"v.webm\""), "{said}");
        // All of it heard.
        let entry = voice_entry("v.webm", Some(40.0), "", Some(Ok((Some(len(40.0)), listened(0.0, 40.0, None)))));
        assert!(entry.get("next").is_none(), "{entry}");
        // Over an hour: where to go on from after the hour a call hears.
        let entry = voice_entry("v.webm", Some(4000.0), "", Some(Ok((Some(len(4000.0)), listened(0.0, 3598.9, None)))));
        let said = next(&entry);
        assert!(said.contains("an hour at most") && said.contains("`from` \"59:58.90\" and `file` \"v.webm\""), "{said}");
        // Not reached in this call's time, or failed.
        let said = next(&voice_entry("v.webm", Some(40.0), "", None));
        assert!(said.contains("Not heard") && said.contains("`file` \"v.webm\""), "{said}");
        let entry = voice_entry("v.webm", Some(40.0), "", Some(Err("it broke".into())));
        assert_eq!(entry["problem"], "it broke");
    }

    #[tokio::test]
    async fn a_file_opened_is_read_by_the_worker_as_opened_and_measured_once() {
        let dir = std::env::temp_dir().join(format!("polybius-recording-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (talk, other) = (dir.join("talk.wav"), dir.join("other.wav"));
        std::fs::write(&talk, wav(2.0)).unwrap();
        std::fs::write(&other, b"not this one").unwrap();
        let recording = Recording::opened(std::fs::File::open(&talk).unwrap(), "talk.wav");
        // A link put in the file's place after it was opened changes nothing of what the worker reads: the very file
        // opened, handed over to it.
        std::fs::remove_file(&talk).unwrap();
        std::os::unix::fs::symlink(&other, &talk).unwrap();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        crate::transcribe::pass(&ours, &recording.file).unwrap();
        let mut read = Vec::new();
        std::io::Read::read_to_end(&mut crate::transcribe::receive(&theirs).unwrap(), &mut read).unwrap();
        assert!(read == wav(2.0), "{:?}", String::from_utf8_lossy(&read[..read.len().min(40)]));
        // Its length, measured from its sound, and kept for the next call.
        let length = length_of(&recording, Instant::now()).await.unwrap().unwrap();
        assert!((length.seconds - 2.0).abs() < 0.05 && length.seekable, "{length:?}");
        let meta = recording.file.metadata().unwrap();
        let identity = (meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec());
        assert!(lengths().iter().any(|(kept, l)| *kept == identity && *l == length));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_measuring_out_of_time_goes_on_for_the_next_call_and_one_given_up_stops() {
        let dir = std::env::temp_dir().join(format!("polybius-measuring-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let opened = |name: &str| {
            std::fs::write(dir.join(name), format!("{name} {:?}", std::time::SystemTime::now())).unwrap();
            Recording::opened(std::fs::File::open(dir.join(name)).unwrap(), name)
        };
        // A measuring that takes a second and a half (stopped as soon as it is told to), counted.
        let measured = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let slow = |measured: Arc<std::sync::atomic::AtomicUsize>, stopped: Arc<AtomicBool>| {
            move |_: std::fs::File, stop: &AtomicBool| {
                measured.fetch_add(1, Ordering::Relaxed);
                for _ in 0..150 {
                    if stop.load(Ordering::Relaxed) {
                        stopped.store(true, Ordering::Relaxed);
                        return Err("given up".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(Length { seconds: 42.0, seekable: true })
            }
        };
        // A call whose time runs out first: no length, the measuring left to go on.
        let recording = opened("long.wav");
        let late = Instant::now() - GIVEN_UP + Duration::from_millis(100);
        let first = length_by(&recording, late, slow(measured.clone(), stopped.clone())).await.unwrap();
        assert_eq!(first, None);
        // The next call for the same file waits for it (never measured twice), and the length is kept for the next.
        let next = length_by(&recording, Instant::now(), slow(measured.clone(), stopped.clone())).await.unwrap();
        assert_eq!(next.map(|l| l.seconds), Some(42.0));
        let kept = length_by(&recording, Instant::now(), slow(measured.clone(), stopped.clone())).await.unwrap();
        assert_eq!((kept, measured.load(Ordering::Relaxed)), (next, 1));
        assert!(!stopped.load(Ordering::Relaxed));
        // A call given up while it measures (its future dropped) stops the measuring at once, keeping nothing.
        let recording = opened("dropped.wav");
        let cut = tokio::time::timeout(
            Duration::from_millis(200),
            length_by(&recording, Instant::now(), slow(measured.clone(), stopped.clone())),
        )
        .await;
        assert!(cut.is_err());
        for _ in 0..100 {
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(stopped.load(Ordering::Relaxed), "the measuring given up still runs");
        let meta = recording.file.metadata().unwrap();
        assert!(!lengths().iter().any(|(kept, _)| kept.1 == meta.ino() && kept.0 == meta.dev()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_call_given_up_stops_its_transcription_at_once() {
        let (state, data, users) = workspace("transcribe-given-up").await;
        // A file of two seconds of sound, as a message's (Bo's to see), which the model hears slowly.
        let id = {
            let conn = state.db.conn().await;
            conn.execute(
                "INSERT INTO attachments (message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (1, 2, 'talk.wav', 'audio/wav', 10, 'file', 0)",
                (),
            )
            .await
            .unwrap();
            conn.last_insert_rowid()
        };
        std::fs::write(crate::files::file_path(&state.layout.files(), id), wav(2.0)).unwrap();
        let _stand_in = crate::transcribe::StandIn::run(&state, r#"{"words":[],"speech":0.0}"#, 30, "*").await;
        let worker = crate::transcribe::StandIn::pid().unwrap();
        let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
        let serving = tokio::spawn({
            let (state, bo) = (state.clone(), caller(&users, 1));
            async move { super::super::serve(&state, &bo, &Calls::default(), server).await }
        });
        let asked = json!({ "tool": "transcribe", "arguments": { "message": 1, "file": "talk.wav" } });
        tokio::io::AsyncWriteExt::write_all(&mut client, format!("{asked}\n").as_bytes()).await.unwrap();
        assert!(crate::transcribe::StandIn::at_work(worker).await, "the model was asked");
        // The caller goes away (Claude Code cancelled the call, or its session ended): the work stops at once.
        drop(client);
        assert!(crate::transcribe::StandIn::ended(worker).await, "the work given up still runs");
        tokio::time::timeout(Duration::from_secs(10), serving).await.expect("the call ended").unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_call_whose_caller_only_shuts_its_writing_is_answered_all_the_same() {
        let (state, data, users) = workspace("transcribe-half-closed").await;
        let id = {
            let conn = state.db.conn().await;
            conn.execute(
                "INSERT INTO attachments (message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (1, 2, 'talk.wav', 'audio/wav', 10, 'file', 0)",
                (),
            )
            .await
            .unwrap();
            conn.last_insert_rowid()
        };
        std::fs::write(crate::files::file_path(&state.layout.files(), id), wav(2.0)).unwrap();
        let heard = r#"{"words":[{"from":0.2,"to":0.8,"text":"Heard."}],"speech":0.6}"#;
        let _stand_in = crate::transcribe::StandIn::run(&state, heard, 30, "*slow*").await;
        let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
        let serving = tokio::spawn({
            let (state, bo) = (state.clone(), caller(&users, 1));
            async move { super::super::serve(&state, &bo, &Calls::default(), server).await }
        });
        let asked = json!({ "tool": "transcribe", "arguments": { "message": 1, "file": "talk.wav" } });
        tokio::io::AsyncWriteExt::write_all(&mut client, format!("{asked}\n").as_bytes()).await.unwrap();
        // The caller shuts its writing (it has said all it asks), and waits for the answer: it is not a call given up.
        tokio::io::AsyncWriteExt::shutdown(&mut client).await.unwrap();
        let mut answer = String::new();
        let read = tokio::io::AsyncReadExt::read_to_string(&mut client, &mut answer);
        tokio::time::timeout(Duration::from_secs(20), read).await.expect("answered").unwrap();
        assert!(answer.contains(r#""ok":true"#) && answer.contains("Heard."), "{answer}");
        tokio::time::timeout(Duration::from_secs(10), serving).await.expect("the call ended").unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A WAV of `seconds` of a quiet tone, at 16 kHz.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn wav(seconds: f64) -> Vec<u8> {
        let samples = (seconds * 16_000.0) as u32;
        let mut wav = Vec::new();
        for part in [&b"RIFF"[..], &(36 + samples * 2).to_le_bytes(), b"WAVEfmt ", &16_u32.to_le_bytes(), &1_u16.to_le_bytes()]
        {
            wav.extend_from_slice(part);
        }
        for part in [&1_u16.to_le_bytes()[..], &16_000_u32.to_le_bytes(), &32_000_u32.to_le_bytes(), &2_u16.to_le_bytes()] {
            wav.extend_from_slice(part);
        }
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples * 2).to_le_bytes());
        wav.extend((0..samples).flat_map(|i| if i % 40 < 20 { 300_i16 } else { -300 }.to_le_bytes()));
        wav
    }

    #[test]
    fn moments_are_read_as_seconds_or_as_a_clock() {
        let read = |value: Value| seconds_in(&json!({ "at": value }), "at");
        assert_eq!(read(json!(90)).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:30")).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:02:30")).unwrap(), Some(3750.0));
        assert_eq!(read(Value::Null).unwrap(), None);
        assert!(read(json!("soon")).is_err() && read(json!(-1)).is_err() && read(json!(true)).is_err());
        assert_eq!(length(Some(8.4)), "0:08");
        assert_eq!(length(Some(3750.0)), "1:02:30");
    }
}
