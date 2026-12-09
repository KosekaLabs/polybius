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
        Arc, Condvar, Mutex, PoisonError,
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
    transcribe::{Heard, Progress, Reached, Word},
};

/// The most of a file transcribed in one call, in seconds.
const AT_ONCE: f64 = 60.0 * 60.0;
/// The longest part asked of the model at once, in seconds.
const PART: f64 = 5.0 * 60.0;
/// The shortest part worth asking, in seconds: when no longer one fits in the call's time, it answers what it heard and
/// where to go on from (but for a call's first part, asked however little time seems left: see `listen`).
const SHORTEST: f64 = 20.0;
/// The shortest a call's first part is ever asked, in seconds: it is `SHORTEST`, or shorter when the model's speed and
/// the reaching it needs would not let that be heard by `GIVEN_UP` (see `planned_length`), or when a call given up
/// there as it heard a part halves it (see `listen`); when a first part this short was given up as it was heard in a
/// call that had nearly all its time, the server is too busy for now (`Busy::Heard`).
const SHORTEST_GUARANTEED: f64 = 5.0;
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
/// How many files are measured at once at most (see `length_of`): the others wait for their turn, so that calls for
/// many files never take all the server's processors.
const MEASURINGS_AT_ONCE: usize = 2;
/// Up to this length, in seconds, a file is measured at once, without waiting for a turn: a short recording, measured
/// in a moment, never waits behind long files. Its length as Polybius measured it when it was sent (a message's file or
/// voice recording), or as its container declares it (see `takes_a_turn`); either may be wrong, so a measuring begun
/// at once that counts more sound than this waits for a turn there, before it goes on (see `length_by`).
const UNCAPPED_UP_TO: f64 = 10.0 * 60.0;
/// Below this size, in bytes, a file whose container declares no length is measured at once all the same: a few
/// minutes of compressed sound at most (a voice note sent as a file, say).
const UNCAPPED_BELOW: u64 = 2 * 1024 * 1024;
/// How much sooner than `GIVEN_UP` a call of its own must be able to hear a recording's first part for it to be
/// taken as one a call can hear (see `listen`): what holding the model and handing it the part take besides.
const UNREACHABLE_MARGIN: Duration = Duration::from_secs(5);
/// The measurings' turns (see `Turns`).
static TURNS: Turns = Turns::new(MEASURINGS_AT_ONCE);
/// How long a file's place in the turns' queue is kept for the next call, once every call waiting for its measuring
/// gave up while it waited its turn (see `turn_for`).
const PLACE_KEPT: Duration = Duration::from_secs(10 * 60);
/// The places in the turns' queue kept so (see `PLACE_KEPT`), by what each file is: its ticket, and when it was kept.
static PLACES: Mutex<Vec<(Identity, u64, std::time::Instant)>> = Mutex::new(Vec::new());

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
                    let recording = Recording::kept(state, attachment)?;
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
    /// Whether it is known to be short: a message's, whose length Polybius measured when it was sent, `UNCAPPED_UP_TO`
    /// at most; measured at once (see `takes_a_turn`).
    short: bool,
}

impl Recording {
    /// A message's file (or voice recording), as Polybius keeps it.
    fn kept(state: &AppState, attachment: &polybius_protocol::Attachment) -> Result<Recording, String> {
        let path = crate::files::file_path(&state.layout.files(), attachment.id);
        let file = std::fs::File::open(&path).map_err(|e| format!("The file could not be read ({e})."))?;
        #[allow(clippy::cast_precision_loss)]
        let short = attachment.duration_ms.is_some_and(|ms| ms as f64 <= UNCAPPED_UP_TO * 1000.0);
        Ok(Recording { file: Arc::new(file), name: attachment.name.clone(), short })
    }

    /// A file Polybius opened (one of the agent's folders), at `path` in them.
    fn opened(file: std::fs::File, path: &str) -> Recording {
        Recording { file: Arc::new(file), name: path.to_owned(), short: false }
    }
}

/// What a file is, to know its length again: its device, its inode, its size, and when it and its inode last changed
/// (seconds and nanoseconds each).
type Identity = (u64, u64, u64, i64, i64, i64, i64);

/// What a recording's measuring found (see `length_of`), and what calls found of it since (see `found_length`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Length {
    /// How long it lasts, in seconds, by its sound.
    seconds: f64,
    /// Whether it can be sought in: one that cannot is decoded from its start for each part (see `transcribe::decode`).
    seekable: bool,
    /// How fast its sound was decoded as it was measured, in seconds of it a second: what reaching a part costs when it
    /// cannot be sought in (see `listen`).
    decoded: f64,
    /// Whether a seek in it failed, as it was measured or as a part was reached: only then is it said not to be sought
    /// in (one decoded from its start because a seek never ended may be, for all that is known).
    seek_failed: bool,
    /// The fastest its sound was ever decoded, in seconds of it a second, as it was measured or as the worker timed a
    /// part decoded from its start: what the verdict that no call can hear a part far into it is judged by (see
    /// `listen`).
    fastest: f64,
    /// The latest part given up as it was heard, which a call starting where it started plans its first part by (see
    /// `listen`): none once anything past it was heard.
    given_up: Option<GivenUp>,
}

/// A measuring under way, on a thread of its own (see `length_of`): the calls waiting for it, and what it found once
/// it ends.
struct Measuring {
    stop: AtomicBool,
    /// Whether it is under way: not waiting for a turn (see `turn_for`). One waiting for one, before it began or once
    /// it counted more than a short one holds, is never left to go on for the next call.
    started: AtomicBool,
    waiting: Mutex<Waiting>,
    found: tokio::sync::watch::Sender<Option<Result<Length, String>>>,
}

/// Who waits for a measuring: how many calls, and whether one left it to go on to its end, for the next call (its time
/// ran out first, the measuring begun). The last call given up stops it, unless one left it to go on.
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
/// waits for it or one left it to go on. `MEASURINGS_AT_ONCE` long files are measured at once at most (see
/// `takes_a_turn`), the others waiting their turn, first come first served (see `Turns`): one whose call's time runs
/// out while it waits stops waiting (`Stopped::WaitingTurn`), never left to go on, unless another call waits for it,
/// and keeps its place for the next call (see `turn_for`). One measured at once that counts more than `UNCAPPED_UP_TO`
/// of sound waits for a turn there before it goes on. The call's time run out, the answer is why (`Stopped::Measuring`,
/// or `Stopped::WaitingTurn`) rather than a length.
async fn length_of(recording: &Recording, started: Instant) -> Result<Result<Length, Stopped>, String> {
    length_by(recording, started, measured).await
}

/// The same, measured by `measure` (a stand-in, in a test).
async fn length_by(
    recording: &Recording,
    started: Instant,
    measure: impl FnOnce(std::fs::File, &AtomicBool, &mut dyn FnMut(f64)) -> Result<Length, String> + Send + 'static,
) -> Result<Result<Length, Stopped>, String> {
    let unread = |e: &dyn std::fmt::Display| format!("The file could not be read ({e}).");
    let identity = identity(recording).map_err(|e| unread(&e))?;
    let short = recording.short;
    let (under_way, mut found) = {
        // (The lengths looked at with the measurings held: one ending is either still here, or its length kept.)
        let mut measurings = measuring();
        if let Some((_, length)) = lengths().iter().find(|(kept, _)| *kept == identity) {
            return Ok(Ok(*length));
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
                    started: AtomicBool::new(false),
                    waiting: Mutex::new(Waiting { calls: 1, kept_on: false }),
                    found: tokio::sync::watch::Sender::new(None),
                });
                let thread = under_way.clone();
                std::thread::Builder::new()
                    .name("measuring".into())
                    .spawn(move || {
                        // (However it ends, a panic of the decoder's too, it is no longer under way, and says so.)
                        let mut ending = Ending { measuring: thread, found: None };
                        // (A short one is measured in a moment: never behind long ones.)
                        let capped = !short && takes_a_turn(&file, identity.2);
                        let mut turn = if capped {
                            let Some(turn) = turn_for(&TURNS, identity, &ending.measuring) else {
                                ending.found = Some(Err("given up".into()));
                                return;
                            };
                            Some(turn)
                        } else {
                            ending.measuring.started.store(true, Ordering::Relaxed);
                            None
                        };
                        // SAFETY: a plain call on this thread itself (its own id), which takes no pointer: the thread
                        // is this measuring's alone, and ends with it.
                        #[allow(clippy::cast_sign_loss)]
                        unsafe {
                            libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 19);
                        }
                        // (One taken for short that turns out long waits for a turn once it counts more than a short
                        // one holds. Given up meanwhile, `stop` is set: the count stops there.)
                        let measuring = &ending.measuring;
                        let mut asked = capped;
                        let found = measure(file, &measuring.stop, &mut |counted| {
                            if !asked && counted > UNCAPPED_UP_TO {
                                asked = true;
                                turn = turn_for(&TURNS, identity, measuring);
                            }
                        });
                        drop(turn);
                        if let Ok(length) = &found {
                            let mut lengths = lengths();
                            lengths.retain(|(kept, _)| *kept != identity);
                            lengths.push((identity, *length));
                            let over = lengths.len().saturating_sub(LENGTHS_KEPT);
                            lengths.drain(..over);
                        }
                        ending.found = Some(found);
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
            Some(Ok(length)) => Ok(Ok(length)),
            Some(Err(problem)) => Err(format!("{problem}: it holds no sound Polybius reads (audio, or a video's sound).")),
            None => Err(unread(&"it was not measured")),
        },
        Ok(Err(_)) => Err(unread(&"it was not measured")),
        Err(_) => {
            // (Left to measure to its end, for the next call, once begun; one still waiting its turn stops waiting,
            // unless another call waits for it.)
            let begun = waits.measuring.started.load(Ordering::Relaxed);
            waits.kept_on = begun;
            Ok(Err(if begun { Stopped::Measuring } else { Stopped::WaitingTurn }))
        }
    }
}

/// What `recording`'s file is, to know its length again (see `Identity`).
fn identity(recording: &Recording) -> std::io::Result<Identity> {
    let meta = recording.file.metadata()?;
    Ok((meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()))
}

/// Whether a recording's open `file`, of `size` bytes, not known to be short (see `Recording::short`), is a long one,
/// measured in its turn (see `MEASURINGS_AT_ONCE`): longer than `UNCAPPED_UP_TO` by what its container declares, or,
/// declaring nothing, of `UNCAPPED_BELOW` bytes or more.
fn takes_a_turn(file: &std::fs::File, size: u64) -> bool {
    use std::io::{Seek, SeekFrom};
    let declared = file.try_clone().ok().and_then(|mut file| {
        file.seek(SeekFrom::Start(0)).ok()?;
        crate::transcribe::declared(file)
    });
    match declared {
        Some(seconds) => seconds > UNCAPPED_UP_TO,
        None => size >= UNCAPPED_BELOW,
    }
}

/// Keeps `length` as `recording`'s, in place of what was kept (what its parts found as they were heard: see
/// `listened_in`).
fn keep_length(recording: &Recording, length: Length) {
    let Ok(identity) = identity(recording) else { return };
    let mut lengths = lengths();
    if let Some((_, kept)) = lengths.iter_mut().find(|(kept, _)| *kept == identity) {
        *kept = length;
    }
}

/// A recording's length, whether it can be sought in, and how fast it was decoded, measured from its open `file`
/// (stopped as soon as `stop` is set), the seconds of sound counted so far told to `counted` as it goes.
#[allow(clippy::cast_precision_loss)]
fn measured(file: std::fs::File, stop: &AtomicBool, counted: &mut dyn FnMut(f64)) -> Result<Length, String> {
    use std::io::{Seek, SeekFrom};
    let unread = |e: std::io::Error| format!("Could not read the recording: {e}");
    let mut again = file.try_clone().map_err(unread)?;
    again.seek(SeekFrom::Start(0)).map_err(unread)?;
    // (Its decoding timed without what `counted` held it up for: a turn waited for, say.)
    let decoding = std::time::Instant::now();
    let mut held_up = Duration::ZERO;
    let seconds = crate::transcribe::measure_file(again, stop, &mut |seconds| {
        let told = std::time::Instant::now();
        counted(seconds);
        held_up += told.elapsed();
    })? as f64
        / 1000.0;
    let decoded = seconds / decoding.elapsed().saturating_sub(held_up).as_secs_f64().max(1e-3);
    let mut again = file;
    again.seek(SeekFrom::Start(0)).map_err(unread)?;
    let seekable = crate::transcribe::seekable(again, seconds, stop);
    if stop.load(Ordering::Relaxed) {
        return Err("given up".into());
    }
    Ok(Length { seconds, seekable, decoded, seek_failed: !seekable, fastest: decoded, given_up: None })
}

/// A measuring's end, whatever ends it (a panic too): no longer under way, and what it `found` said to the calls
/// waiting for it (that it failed, if nothing was found).
struct Ending {
    measuring: Arc<Measuring>,
    found: Option<Result<Length, String>>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        measuring().retain(|(_, m)| !Arc::ptr_eq(m, &self.measuring));
        let found = self.found.take().unwrap_or_else(|| Err("Could not decode the recording: the decoder failed".into()));
        self.measuring.found.send_replace(Some(found));
    }
}

/// Turns to do something, `at_once` at most at a time, first come first served: each waiter has a ticket, numbered
/// as it was taken, and the smallest waiting goes first. A waiter that gives up leaves the queue; back with the same
/// ticket, it has its place again, before all who came after it.
struct Turns {
    at_once: usize,
    queue: Mutex<Queue>,
    /// Woken when a turn is freed, a waiter leaves, or one is given up (see `wake`).
    changed: Condvar,
}

/// Who waits for a turn (their tickets), how many have one, and the next ticket's number.
struct Queue {
    waiting: std::collections::BTreeSet<u64>,
    running: usize,
    next: u64,
}

impl Turns {
    const fn new(at_once: usize) -> Turns {
        Turns {
            at_once,
            queue: Mutex::new(Queue { waiting: std::collections::BTreeSet::new(), running: 0, next: 0 }),
            changed: Condvar::new(),
        }
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new ticket: after all taken before it.
    fn ticket(&self) -> u64 {
        let mut queue = self.queue();
        queue.next += 1;
        queue.next
    }

    /// Waits with `ticket` for a turn, as long as `stop` is not set (none, then: it leaves the queue). Whoever sets
    /// `stop` calls `wake`.
    fn wait(&self, ticket: u64, stop: &AtomicBool) -> Option<Turn<'_>> {
        let mut queue = self.queue();
        queue.waiting.insert(ticket);
        loop {
            if stop.load(Ordering::Relaxed) {
                queue.waiting.remove(&ticket);
                drop(queue);
                self.changed.notify_all();
                return None;
            }
            if queue.running < self.at_once && queue.waiting.first() == Some(&ticket) {
                queue.waiting.remove(&ticket);
                queue.running += 1;
                // (Turns freed together: the next waiter, woken before this one took its turn and asleep again since,
                // has one too.)
                if queue.running < self.at_once && !queue.waiting.is_empty() {
                    drop(queue);
                    self.changed.notify_all();
                }
                return Some(Turn(self));
            }
            queue = self.changed.wait(queue).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Wakes the waiters, to see whether they were given up (see `wait`).
    fn wake(&self) {
        // (Held a moment: a waiter is either before its look at `stop`, or waiting, never between.)
        drop(self.queue());
        self.changed.notify_all();
    }
}

/// A turn (see `Turns`): freed when dropped.
struct Turn<'t>(&'t Turns);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut queue = self.0.queue();
        queue.running = queue.running.saturating_sub(1);
        drop(queue);
        self.0.changed.notify_all();
    }
}

/// A turn of `turns` for `measuring`, of the file that is `identity`, as long as it is not stopped: with the place kept
/// for that file, if a call before gave up while it waited (see `PLACE_KEPT`), else at the queue's end. Given up while
/// waiting, it keeps its place for the next call, unless another measuring of the file is under way by then. Not under
/// way while it waits (`Measuring::started`).
fn turn_for<'t>(turns: &'t Turns, identity: Identity, measuring: &Arc<Measuring>) -> Option<Turn<'t>> {
    measuring.started.store(false, Ordering::Relaxed);
    let kept = {
        let mut places = places();
        places.retain(|(_, _, when)| when.elapsed() < PLACE_KEPT);
        let kept = places.iter().position(|(kept, _, _)| *kept == identity);
        kept.map(|at| places.remove(at).1)
    };
    let ticket = kept.unwrap_or_else(|| turns.ticket());
    let turn = turns.wait(ticket, &measuring.stop);
    if turn.is_some() {
        measuring.started.store(true, Ordering::Relaxed);
        places().retain(|(kept, _, _)| *kept != identity);
    } else {
        // (Looked at with the measurings held: one of the same file begun since takes no place kept after it.)
        let measurings = self::measuring();
        if !measurings.iter().any(|(kept, other)| *kept == identity && !Arc::ptr_eq(other, measuring)) {
            let mut places = places();
            places.push((identity, ticket, std::time::Instant::now()));
            let over = places.len().saturating_sub(LENGTHS_KEPT);
            places.drain(..over);
        }
    }
    turn
}

fn places() -> std::sync::MutexGuard<'static, Vec<(Identity, u64, std::time::Instant)>> {
    PLACES.lock().unwrap_or_else(PoisonError::into_inner)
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
            // (One waiting its turn sees it at once.)
            TURNS.wake();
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
    let listened = each_heard(&voices, |voice, first| async move {
        match Recording::kept(state, voice) {
            Ok(recording) => listened_in(state, &recording, 0.0, None, started, first).await,
            Err(problem) => Err(problem),
        }
    })
    .await;
    let heard: Vec<Value> = voices
        .iter()
        .zip(listened)
        .map(|(voice, listened)| {
            let length = voice.duration_ms.map(|ms| ms as f64 / 1000.0);
            voice_entry(&voice.name, length, voice.transcript.as_deref().unwrap_or_default(), listened)
        })
        .collect();
    Ok(json!({
        "message": id,
        "in": said,
        "model": crate::transcribe::MODEL,
        "voice": heard,
        "note": "`kept` is the transcript the message shows, `heard` this one. The message is not changed: its sender \
            corrects their own transcript.",
    }))
}

/// Hears each of `voices` in turn (`listen`: the voice, and whether its first part is asked however little time seems
/// left), until the call's time runs out on one (as it was measured, or heard, a part given up included): none for
/// those after. A voice that fails (its file missing, the model failing on it) is that voice's entry's problem, and the
/// next is heard all the same. Each voice until one was heard (in part at least) has its first part asked however
/// little time seems left: one that failed with nothing heard leaves that to the next one.
async fn each_heard<'v, V, F>(
    voices: &'v [V],
    mut listen: impl FnMut(&'v V, bool) -> F,
) -> Vec<Option<Result<(Option<Length>, Listened), String>>>
where
    F: Future<Output = Result<(Option<Length>, Listened), String>>,
{
    let mut heard = Vec::new();
    // (Whether a voice message was heard, in part at least, in this call; and whether its time ran out.)
    let (mut any, mut out_of_time) = (false, false);
    for voice in voices {
        let listened = if out_of_time { None } else { Some(listen(voice, !any).await) };
        if let Some(Ok((_, listened))) = &listened {
            any |= listened.reached > 0.0;
            // (The model failing on one is not the call's time running out: the next is heard all the same.)
            out_of_time = matches!(listened.stopped, Some(Stopped::Time | Stopped::Measuring | Stopped::WaitingTurn));
        }
        heard.push(listened);
    }
    heard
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
        Some(Ok((total, Listened { words, speech, reached, stopped, unreachable, busy, .. }))) => {
            // (Heard from its start to where it got: its quiet at either end shown as pauses.)
            let heard = Heard { words, speech, from: 0.0, to: reached };
            entry["heard"] = json!(crate::transcribe::written(&heard));
            if let Some(warning) = crate::transcribe::too_short(&heard) {
                entry["warning"] = json!(warning);
            }
            if let Some(stopped) = &stopped {
                let verdict = Verdict { unreachable, busy };
                entry["next"] = json!(next(stopped, total, 0.0, reached, !heard.words.is_empty(), verdict, &again));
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
    let Listened { words, speech, reached, stopped, unreachable, busy, .. } = listened;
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
        let verdict = Verdict { unreachable, busy };
        answer["next"] = json!(next(stopped, length, from, reached, !heard.words.is_empty(), verdict, &again));
    } else if let Some(total) = length.map(|length| length.seconds)
        && reached < to.unwrap_or(total).min(total)
    {
        answer["next"] = json!(beyond_the_hour(reached, &again));
    }
    answer
}

/// What a call found of hearing past where it stopped, its first part given up (see `Listened`): that no call can, as
/// the recording is (`unreachable`), or that the server is too busy to, for now (`busy`).
#[derive(Clone, Copy, Debug, Default)]
struct Verdict {
    unreachable: bool,
    busy: Option<Busy>,
}

/// What an answer says when it stopped (`stopped`) before the end of what was asked from `from` seconds, of a recording
/// of `length`: see `more_follows`, and `unseekable`. When its first part was given up where no call could hear it, or
/// where the server is too busy for now for another try at once to hear it (`verdict`: see `listen`), it says so, rather
/// than invite another try at once.
fn next(stopped: &Stopped, length: Option<Length>, from: f64, reached: f64, heard: bool, verdict: Verdict, again: &str) -> String {
    let given_up_at_once = reached <= from && *stopped == Stopped::Time;
    if let Some(busy) = verdict.busy
        && given_up_at_once
    {
        let at = moment(reached);
        let why = match busy {
            Busy::Heard => {
                let reaching = match length {
                    Some(length) if !length.seekable => {
                        format!(" ({}: each part far into it is decoded from its start first)", from_its_start(Some(length)))
                    }
                    _ => String::new(),
                };
                format!("even {SHORTEST_GUARANTEED} seconds there{reaching} could not be heard in a call's time")
            }
            Busy::Reaching => format!(
                "{}, and decoding it from its start to there now takes longer than a call, though it was decoded fast \
                 enough for that before",
                from_its_start(length)
            ),
            Busy::NoShorter => format!(
                "{}, and decoding it from its start did not get there in nearly a whole call, so the next call could \
                 ask no shorter a part there",
                from_its_start(length)
            ),
            Busy::NotBegun => "the model did not even begin that part in a call's time".to_owned(),
        };
        return format!(
            "Nothing heard: the server is too busy right now to hear past {at}: {why}, so asking again at once would do \
             the same. This is the server's load, not the file: ask again later with `from` \"{at}\"{again}."
        );
    }
    if verdict.unreachable && given_up_at_once {
        let at = moment(reached);
        let why = from_its_start(length);
        return format!(
            "{}{}: each part far into it is decoded from its start, and reaching {at} so, with a part to hear, takes \
             longer than a call on this server, even at the fastest it was ever decoded. It cannot be heard past {at} \
             as it is: converted (to MP3, say), it is heard as fast anywhere in it.",
            why[..1].to_uppercase(),
            &why[1..]
        );
    }
    more_follows(stopped, from, reached, heard, again) + &unseekable(length, stopped)
}

/// Why each part far into a recording of `length` that is not sought in is decoded from its start: a seek in it failed
/// (it cannot be sought in), or only never ended in a call's time (see `Length::seek_failed`).
fn from_its_start(length: Option<Length>) -> &'static str {
    if length.is_some_and(|length| length.seek_failed) {
        "this file cannot be sought in"
    } else {
        "seeking in this file did not end within a call's time"
    }
}

/// What an answer adds when the call's time ran out on a recording of `length` that is not sought in: why its parts
/// take longer far into it.
fn unseekable(length: Option<Length>, stopped: &Stopped) -> String {
    match (length, stopped) {
        (Some(length @ Length { seekable: false, .. }), Stopped::Time) => {
            let why = from_its_start(Some(length));
            format!(
                " {}{}: each part far into it is decoded from its start, so a part far into a long file takes longer to \
                 reach, and may not fit in a call. Converted (to MP3, say), it is heard as fast anywhere in it.",
                why[..1].to_uppercase(),
                &why[1..]
            )
        }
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
    let mut length = match length_of(recording, started).await? {
        Ok(length) => length,
        Err(stopped) => return Ok((None, Listened { reached: from, stopped: Some(stopped), ..Listened::default() })),
    };
    let total = length.seconds;
    // (A recording with no sound at all is heard as empty from its start.)
    if from > 0.0 && from >= total {
        return Err(format!("It lasts {}: `from` is past its end.", self::length(Some(total))));
    }
    let wanted = to.unwrap_or(total).min(total);
    // (Read once, before any of it is heard: never in a part's time, which may run out.)
    let (hints, corrections) = crate::transcribe::hints_and_corrections(state).await;
    let (file, name, hints) = (&recording.file, recording.name.as_str(), hints.as_slice());
    let hold = || crate::transcribe::hold(state, crate::transcribe::deadline());
    let hear = move |held, at, until, from_start, told| {
        crate::transcribe::heard_of_part(held, file, name, at, Some(until), hints, from_start, told)
    };
    let end = wanted.min(from + AT_ONCE);
    let mut listened = listen(from, end, wanted, started, first_speed(), length, first, hold, hear).await;
    // (Corrected once, joined: a correction may span two parts.)
    crate::transcribe::correct(&corrections, &mut listened.words);
    remember_speed(&listened);
    // (What the parts found of seeking in it, whatever its measuring found, a part given up included: the latest part
    // far into it sought, it can be sought in; decoded from its start, it is planned as one that cannot be, decoded as
    // fast as the worker said. With the fastest it was decoded, and where a part was given up as it was heard. Kept so,
    // for the next call.)
    let found = found_length(length, &listened);
    if found != length {
        length = found;
        keep_length(recording, length);
    }
    match &listened.stopped {
        Some(Stopped::Failed(problem)) if listened.reached <= from => Err(problem.clone()),
        _ => Ok((Some(length), listened)),
    }
}

/// A recording's `length` as a call found it (`listened`: see `listen`): as its parts found seeking in it (`as_found`),
/// decoded as fast at least as the fastest the worker timed, and given up where the call gave up a part as it was
/// heard (what was kept of an earlier one holding, when nothing was learnt of the model, until a call hears past it).
fn found_length(length: Length, listened: &Listened) -> Length {
    let mut found = as_found(length, listened.seeking);
    found.fastest = found.fastest.max(listened.fastest.unwrap_or(0.0));
    found.given_up = match listened.given_up {
        Some(given_up) if given_up.slower.is_some() => Some(given_up),
        _ => length.given_up.filter(|kept| listened.reached <= kept.at + 1e-6),
    };
    found
}

/// A recording's `length` as its parts found it (`seeking`: see `listen`), whatever its measuring found: sought, it can
/// be sought in; decoded from its start, it is planned as one that cannot be, decoded as fast as the worker timed it,
/// and said not to be sought in if a seek in it failed.
fn as_found(length: Length, seeking: Option<Seeking>) -> Length {
    match seeking {
        Some(Seeking::Sought) => Length { seekable: true, seek_failed: false, ..length },
        Some(Seeking::FromStart { decoded, failed }) => {
            Length { seekable: false, decoded, seek_failed: length.seek_failed || failed, ..length }
        }
        None => length,
    }
}

/// How fast the model is taken to hear before a call has measured it (see `first_speed_after`).
fn first_speed() -> f64 {
    first_speed_after(f64::from_bits(LAST_SPEED.load(Ordering::Relaxed)))
}

/// How fast the model is taken to hear before a call has measured it, after the `last` call measured that (0: none
/// did yet): `FIRST_SPEED`, or slower as the last call measured, never slower than `SLOWEST_FIRST`.
fn first_speed_after(last: f64) -> f64 {
    if last > 0.0 { last.clamp(SLOWEST_FIRST, FIRST_SPEED) } else { FIRST_SPEED }
}

/// Keeps how fast the model heard in a call, for the next one's first part (see `first_speed`): what it measured of
/// parts heard to their end, or slower, as fast at most as a part given up as it was heard could have been heard (see
/// `GivenUp::slower`).
fn remember_speed(listened: &Listened) {
    if let Some(speed) = listened.speed {
        LAST_SPEED.store(speed.to_bits(), Ordering::Relaxed);
    }
    if let Some(slower) = listened.given_up.and_then(|given_up| given_up.slower) {
        let last = f64::from_bits(LAST_SPEED.load(Ordering::Relaxed));
        LAST_SPEED.store(slowed(last, slower).to_bits(), Ordering::Relaxed);
    }
}

/// The speed to keep for the next call (see `LAST_SPEED`) after the `last` one kept (0: none yet), as fast as `slower`
/// at most: never slower than `SLOWEST_FIRST`, as `first_speed_after` takes it.
fn slowed(last: f64, slower: f64) -> f64 {
    first_speed_after(last).min(slower).max(SLOWEST_FIRST)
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
    /// The part given up, its time run out before the model answered, if one was.
    given_up: Option<GivenUp>,
    /// Whether its first part was given up where even a call of its own could not hear it in time: too far into a
    /// recording that cannot be sought in (see `listen`).
    unreachable: bool,
    /// Why its first part, given up, would not be heard by another try at once, if it would not (see `listen`).
    busy: Option<Busy>,
    /// What its parts far into the recording found of seeking in it, the latest that said (see `listen`).
    seeking: Option<Seeking>,
    /// The fastest the worker timed it decoding the recording from its start, in seconds of it a second, if it did.
    fastest: Option<f64>,
}

/// Why the server is too busy, for now, to hear past where a call's first part was given up (see `listen`): asking
/// again at once would only do the same.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Busy {
    /// Given up as it was heard: as short as a first part gets there (`SHORTEST_GUARANTEED`, or the rest of the
    /// stretch) though it had nearly all the call's time, or at a speed that would not hear even that in a call's time
    /// once it is reached.
    Heard,
    /// Given up as it was still reached, decoding the recording from its start slower than a call allows, though it was
    /// decoded fast enough for that before.
    Reaching,
    /// Given up as it was still reached, decoding the recording from its start, though it had nearly all the call's
    /// time: the next call, planned with what reaching was found to cost, would ask no shorter a part there.
    NoShorter,
    /// Not begun by the worker, though it had nearly all the call's time.
    NotBegun,
}

/// A part given up (see `listen`): where it started, how long it was, and, given up as it was heard (reached), a bound
/// on how fast the model heard it, in seconds of sound a second, to plan with: it heard less than the part in the time
/// it had once reached. That time counts handing the part over and levelling it too, so the bound is a conservative
/// one, not an exact measure: the model may be slower still, or a little faster than it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GivenUp {
    at: f64,
    length: f64,
    slower: Option<f64>,
}

/// What a part far into a recording found of seeking in it (see `listen`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seeking {
    /// It was sought: the recording can be sought in.
    Sought,
    /// It was decoded from the recording's start: the recording is planned as one that cannot be sought in, decoded at
    /// `decoded`, in seconds of it a second, as the worker timed it, or at most as fast as a part given up while it was
    /// still reached allows (or, a seek that never ended, as the measuring decoded). `failed`: whether a seek tried
    /// failed first (else none was tried, the recording known not to be sought in, or the seek never ended).
    FromStart { decoded: f64, failed: bool },
}

/// Why a stretch was not heard to its end.
#[derive(Debug, PartialEq)]
enum Stopped {
    /// The call's time ran out.
    Time,
    /// The call's time ran out while the file was measured (which goes on, for the next call).
    Measuring,
    /// The call's time ran out while the file waited its turn to be measured (see `MEASURINGS_AT_ONCE`).
    WaitingTurn,
    /// The model failed (what it said).
    Failed(String),
}

/// Hears the stretch from `from` seconds to `end` a part at a time within the call's time from `started`, of what was
/// asked up to `wanted` (`end` may stop before it: the hour a call hears at most): for each part, the model is held
/// (`hold`), then asked (`hear`: from, to, whether to decode it from the recording's start, never seeking, as one that
/// cannot be sought in; what it heard, and how long it took once asked). Each part ending before
/// `wanted` ends after its last whole sentence, and the next starts there, in this call or the next.
///
/// A part is planned once the model is held (the wait for it, behind a voice message say, counts), to be likely to end
/// by `PLANNED`: as long as `PART` at most and `SHORTEST` at least (or what is left of the stretch), at the speed the
/// model heard speech at so far in the call (`first`, before it heard `MEASURED_SPEECH` of it), as if all the part
/// were speech (quiet is heard far faster, and a quiet start says nothing of the speech after it), after reaching it:
/// a cost a second of the recording up to its end, by the recording's `length` (nothing for one sought in; for one
/// that cannot be, the decoding of all before it and of the part itself, at the speed it was measured at: see
/// `planned_length`). Each part far into it says how it was
/// reached (`hear` is given where the worker tells it, as it goes: see `transcribe::Progress`), and the next ones are
/// planned so (`Listened::seeking`): sought, with nothing to reach; decoded from its start, the seek having failed,
/// with the reaching the worker timed. When none fits, the model is let go of unasked. The first part is asked however
/// little time seems left if `guaranteed` (a call's first: one that never asks never measures), while
/// `GUARANTEED_LEFT` is left at least: `SHORTEST`, or as little as the speed and the reaching let be heard by
/// `GIVEN_UP`, `SHORTEST_GUARANTEED` at least.
///
/// One still under way at `GIVEN_UP` is given up (dropped, which stops its work), nothing of its words kept, but what
/// the worker said of it (see `transcribe::Progress`: how it is reaching a part far into the recording, as it goes;
/// how long decoding took, once decoded; nothing said, it had not begun the part), so that the next call does not plan
/// the same part again. Given up as it was still reached, decoding from the recording's start, reaching costs more
/// than it ran: the least reaching can cost is raised to that (`Listened::seeking`, kept with the recording's length),
/// and never lowered by a give-up. Given up as its seek, far into one held seekable, had not returned (no part of the
/// call sought), though it had nearly all the call's time (`GUARANTEED_LEFT` short of it at most), it is planned from
/// then on as one that cannot be sought in, at the speed it was measured decoding, with no verdict, and never said not
/// to be sought in (only a seek that failed says that): the next call's part, decoded from the start at once, says
/// what reaching costs. A seek still under way in a call begun later teaches nothing, nor does a part given up before
/// the worker began it. Given up as it was heard (sought, near the start, or as the worker timed its decoding from the
/// start), the model hears slower than the part in the time it heard it (`GivenUp::slower`): the next call plans at
/// that speed at most (see `remember_speed`), and, starting where the part did, its first part as that bound hears in
/// `PLANNED_SHARE` of its room, no longer than half the part given up, `SHORTEST_GUARANTEED` at least (kept with the
/// recording's length: see `planned_length`).
///
/// A first part given up far into a recording not sought in is `Listened::unreachable`, however late this call began,
/// when no call could hear it: when reaching the end of the shortest first part (`SHORTEST_GUARANTEED`, within the
/// stretch) at the fastest the recording was ever decoded (`Length::fastest`), then hearing that part at `FIRST_SPEED`
/// (whatever this call's speed: only the reaching condemns a file), would end past `GIVEN_UP`, less
/// `UNREACHABLE_MARGIN`. A first part given up otherwise is `Listened::busy` (see `Busy`) when another try at once
/// would not hear it either: given up as it was heard, already `SHORTEST_GUARANTEED` long (or the rest of the stretch,
/// shorter) though it had nearly all the call's time, or at a speed that would not hear even that much once it is
/// reached; given up as it was still reached, where reaching it at the speed decoding went now would take longer than
/// a call (the recording having been decoded fast enough before), or, with nearly all the call's time, where the next
/// call's first part, planned with the reaching now found, would be no shorter (`Busy::NoShorter`); or not begun by the worker though it
/// had nearly all the call's time. Otherwise the answer invites another call, which plans that first part differently
/// whenever it was given up with nearly all the call's time (halved, shorter, or decoded from the start once its seek
/// hung), and is asked again as it was only when this call began too late to hear it.
#[allow(clippy::too_many_arguments)]
async fn listen<W, HF, H, AF, A>(
    from: f64,
    end: f64,
    wanted: f64,
    started: Instant,
    first: f64,
    length: Length,
    guaranteed: bool,
    mut hold: H,
    mut hear: A,
) -> Listened
where
    H: FnMut() -> HF,
    HF: Future<Output = Result<W, String>>,
    A: FnMut(W, f64, f64, bool, crate::transcribe::Told) -> AF,
    AF: Future<Output = Result<crate::transcribe::Part, String>>,
{
    let mut listened = Listened { reached: from, ..Listened::default() };
    // (Reaching a part of one that cannot be sought in decodes all before it, at the speed it was measured at: what a
    // part falling back costs, too, until the worker times it.)
    let decoding_reach = 1.0 / length.decoded.max(1e-3);
    let mut reach = if length.seekable { 0.0 } else { decoding_reach };
    // (A call given up where this one starts, as it heard a part: how fast the model heard it at most, and the part's
    // length. The first part is planned by that.)
    let before = length.given_up.filter(|given_up| (given_up.at - from).abs() < 0.01);
    let before = before.and_then(|given_up| given_up.slower.map(|slower| (slower, given_up.length)));
    // (The parts asked, the seconds of speech heard in them, and the seconds the model took to hear them.)
    let (mut parts, mut spoken, mut took) = (0_u32, 0.0, 0.0);
    while listened.reached < end {
        let at = listened.reached;
        // (Where a part from `at` would end, planned with the time left now; none if no part fits.)
        let plan = |elapsed: Duration| {
            let speed = if spoken >= MEASURED_SPEECH && took > 0.0 { spoken / took } else { first };
            let before = before.filter(|_| parts == 0);
            let (length, least) = planned_length(speed, elapsed, at, reach, guaranteed && parts == 0, before);
            let until = (at + length).min(end);
            (elapsed < GIVEN_UP && until > at && (until >= end || until - at >= least - 1e-6)).then_some(until)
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
        let told = crate::transcribe::Told::default();
        let asked = Instant::now();
        // (One known not to be sought in is decoded from its start at once: no seek tried and failed first.)
        let from_start = reach > 0.0;
        let part = match tokio::time::timeout_at(started + GIVEN_UP, hear(held, at, until, from_start, told.clone())).await {
            Ok(Ok(part)) => part,
            Ok(Err(problem)) => {
                listened.stopped = Some(Stopped::Failed(problem));
                break;
            }
            Err(_) => {
                let spent = asked.elapsed().as_secs_f64();
                let told = *told.lock().unwrap_or_else(PoisonError::into_inner);
                let far = crate::transcribe::far_into(at);
                // (As fast as the model can have heard the part at most: it heard less than all of it in the time it
                // had once reached, which counts the handing over and levelling too: a bound to be safe with.)
                let slower = |hearing: f64| (hearing > 0.0).then(|| (until - at) / hearing);
                let mut given_up = GivenUp { at, length: until - at, slower: None };
                // (Whether the worker had begun nothing at all that it says: see below.)
                let mut nothing_begun = false;
                // (Whether the part had nearly all the call's time: what failed to happen in it says something of the
                // recording or of the server, not of how late the call began.)
                let whole_call = spent >= GIVEN_UP.saturating_sub(GUARANTEED_LEFT).as_secs_f64();
                match told {
                    // (Sought: the seek returned. Heard since, or decoding the part after the seek, which takes a
                    // moment.)
                    Some(Progress { reached: Reached::Sought, decoding }) => {
                        reach = 0.0;
                        listened.seeking = Some(Seeking::Sought);
                        given_up.slower = slower(spent - decoding.unwrap_or(0.0));
                    }
                    Some(Progress { reached: Reached::FellBack, decoding: Some(decoding) })
                        if decoding > 0.0 && until > 0.0 =>
                    {
                        reach = decoding / until;
                        listened.fastest = Some(listened.fastest.unwrap_or(0.0).max(until / decoding));
                        let failed = !from_start;
                        listened.seeking = Some(Seeking::FromStart { decoded: until / decoding, failed });
                        given_up.slower = slower(spent - decoding);
                    }
                    Some(Progress { reached: Reached::Near, decoding }) => {
                        given_up.slower = slower(spent - decoding.unwrap_or(0.0));
                    }
                    // (Decoded from its start, with no time said yet: still reached. Reaching costs more than that:
                    // decoding all to the part's end took longer than the part ran.)
                    Some(Progress { reached: Reached::FellBack, .. }) if far && until > 0.0 => {
                        reach = reach.max(decoding_reach).max(spent / until);
                        listened.seeking = Some(Seeking::FromStart { decoded: 1.0 / reach, failed: !from_start });
                    }
                    // (Its seek never returned, in one held seekable, where no part of this call was sought, though
                    // it had nearly all the call's time: a seek that hangs, there at least. No verdict on that, and no
                    // claim that it cannot be sought in: from now on it is planned as one decoded from its start, at
                    // the speed it was measured decoding, which happens once; the next call's part, decoded from the
                    // start at once, says what reaching costs. A seek merely slow, in a call begun late, says
                    // nothing.)
                    Some(Progress { reached: Reached::Seeking, .. })
                        if far && !from_start && whole_call && listened.seeking != Some(Seeking::Sought) =>
                    {
                        listened.seeking = Some(Seeking::FromStart { decoded: length.decoded, failed: false });
                    }
                    // (Nothing said: the worker had not begun the part (it says at once that it seeks, or decodes
                    // from the start). Nothing learnt of the recording: the server's load.)
                    None => nothing_begun = true,
                    _ => {}
                }
                listened.stopped = Some(Stopped::Time);
                listened.given_up = Some(given_up);
                // (Its first part, which even the shortest guaranteed part of a call of its own could not hear in time:
                // no call can. Judged by the recording alone, never by how late this call began, nor by how fast the
                // model or the server went lately: decoding to that part's end at the fastest the recording was ever
                // decoded, then hearing it at real time.)
                let guaranteed_end = (at + SHORTEST_GUARANTEED).min(end);
                let fresh = |reach: f64| guaranteed_end * reach + (guaranteed_end - at) / FIRST_SPEED;
                let limit = GIVEN_UP.saturating_sub(UNREACHABLE_MARGIN).as_secs_f64();
                let fastest = length.fastest.max(length.decoded).max(listened.fastest.unwrap_or(0.0));
                let reaching = parts == 1 && far && reach > 0.0;
                listened.unreachable = reaching && fresh(1.0 / fastest.max(1e-3)) > limit;
                // (Otherwise, when another try at once would not hear it either: the server's load, never the
                // recording's. Given up as it was heard, as short as a first part gets (the next call would plan it
                // no shorter) though it had nearly all the call, or at a speed that would not hear even that once it
                // is reached; given up as it was reached, where decoding now goes too slowly for any call, or,
                // though it had nearly all the call, where the next call would plan it no shorter with what reaching
                // was found to cost; not begun though it had nearly all the call. Any other first part given up
                // with nearly all the call's time is planned differently by the next: halved, shorter, or reached
                // from the start once its seek hung. One given up in a call begun late is asked again: a call of
                // its own has the time this one lacked.)
                let room = GIVEN_UP.saturating_sub(UNREACHABLE_MARGIN).as_secs_f64() - at * reach;
                // (The next call planned as if it began at once, at this call's first speed: one held later plans a
                // shorter part still.)
                let no_shorter = || {
                    let (next, _) = planned_length(first, Duration::ZERO, at, reach, true, before);
                    (at + next).min(end) >= until - 1e-6
                };
                listened.busy = if parts != 1 || listened.unreachable {
                    None
                } else if nothing_begun {
                    whole_call.then_some(Busy::NotBegun)
                } else if let Some(slower) = given_up.slower {
                    let shortest = until - at <= SHORTEST_GUARANTEED + 1e-6;
                    let too_slow = part_heard_in(slower, reach, room) < SHORTEST_GUARANTEED;
                    ((shortest && whole_call) || too_slow).then_some(Busy::Heard)
                } else if !reaching {
                    None
                } else if fresh(reach) > limit {
                    Some(Busy::Reaching)
                } else {
                    (whole_call && no_shorter()).then_some(Busy::NoShorter)
                };
                break;
            }
        };
        let crate::transcribe::Part { mut heard, took: hearing, decoding, reached } = part;
        // (How long reaching this part took, a second of the recording before it, as the worker timed it: decoded from
        // the start to the part's end, the seek having failed; nothing, sought or near the start. The next parts are
        // planned as the latest part far into it was reached.)
        let part_reach = match reached {
            Reached::FellBack if decoding > Duration::ZERO && until > 0.0 => decoding.as_secs_f64() / until,
            _ => 0.0,
        };
        match reached {
            Reached::FellBack if part_reach > 0.0 => {
                reach = part_reach;
                listened.fastest = Some(listened.fastest.unwrap_or(0.0).max(1.0 / part_reach));
                listened.seeking = Some(Seeking::FromStart { decoded: 1.0 / part_reach, failed: !from_start });
            }
            Reached::Sought => {
                reach = 0.0;
                listened.seeking = Some(Seeking::Sought);
            }
            _ => {}
        }
        spoken += heard.speech.clamp(0.0, until - at);
        // (The model's own time: without this part's decoding from the recording's start, which is the file's, as it
        // was planned (near the start of one not sought in too).)
        let from_its_start = if from_start || part_reach > 0.0 { decoding.as_secs_f64() } else { 0.0 };
        took += (hearing.as_secs_f64() - from_its_start).max(0.0);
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

/// How long a part from `at` is planned at `speed` (seconds of sound a second), with `elapsed` of the call's time gone
/// and `reach` seconds of decoding a second of the recording up to the part's end (see `listen`: nothing for one sought
/// in), and how long it must be at least to be asked: heard, with all decoded up to its end, within `PLANNED`, but a
/// call's first (`guaranteed`) asked however little time seems left while `GUARANTEED_LEFT` is: as much as `speed`
/// hears in `PLANNED_SHARE` of the room left before `GIVEN_UP` once the part is reached, `SHORTEST` at most and
/// `SHORTEST_GUARANTEED` at least. Where a call gave up a part there as it heard it (`given_up`: how fast the model
/// heard it at most, and the part's length), it is no longer than that speed hears in `PLANNED_SHARE` of the room,
/// nor than half that part: a call's first part `SHORTEST_GUARANTEED` at least all the same.
fn planned_length(
    speed: f64,
    elapsed: Duration,
    at: f64,
    reach: f64,
    guaranteed: bool,
    given_up: Option<(f64, f64)>,
) -> (f64, f64) {
    let reaching = at * reach;
    let left = PLANNED.saturating_sub(elapsed).as_secs_f64();
    let before_given_up = GIVEN_UP.saturating_sub(elapsed);
    let room = before_given_up.as_secs_f64() - reaching;
    let most = given_up.map_or(PART, |(slower, length)| {
        part_heard_in(slower, reach, room * PLANNED_SHARE).min(length / 2.0).min(PART)
    });
    let length = most.min(part_heard_in(speed, reach, left * PLANNED_SHARE - reaching));
    if guaranteed && before_given_up >= GUARANTEED_LEFT {
        let least = part_heard_in(speed, reach, room * PLANNED_SHARE).clamp(SHORTEST_GUARANTEED, SHORTEST);
        let least = least.min(most).max(SHORTEST_GUARANTEED);
        (length.max(least), least)
    } else {
        (length, SHORTEST)
    }
}

/// How many seconds of a part the model hears at `speed` in `seconds`, with `reach` seconds of decoding a second of the
/// part too (one decoded from the recording's start decodes all of it before it is heard; nothing, sought in).
fn part_heard_in(speed: f64, reach: f64, seconds: f64) -> f64 {
    speed * seconds / (1.0 + speed * reach)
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
        Stopped::WaitingTurn => format!(
            "More follows: this call's time ran out while the file waited its turn to be measured (other long files \
             are measured first). {rest}."
        ),
        Stopped::Failed(problem) => format!("More follows: the model failed at {at} ({problem}). {rest}."),
    }
}

/// A moment in the arguments, as seconds (`90`) or as a clock reads it (`1:30`, `1:02:30`).
fn seconds_in(arguments: &Value, key: &str) -> Result<Option<f64>, String> {
    let bad = || format!("`{key}` is a moment in the file: seconds (`90`), or `m:ss` (`1:30`), or `h:mm:ss`.");
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_f64().filter(|s| s.is_finite() && *s >= 0.0).map(Some).ok_or_else(bad),
        Value::String(text) => {
            let parts: Vec<&str> = text.trim().split(':').collect();
            if parts.len() > 3 {
                return Err(bad());
            }
            let last = parts.len() - 1;
            let mut seconds = 0.0;
            for (i, part) in parts.into_iter().enumerate() {
                let part = part.trim();
                // (Digits, and a fraction in the last part alone: `1:30.5`, never `1.5:30`.)
                let (whole, fraction) = part.split_once('.').unwrap_or((part, "0"));
                let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                if !digits(whole) || !digits(fraction) || (i < last && part.contains('.')) {
                    return Err(bad());
                }
                let n: f64 = part.parse().map_err(|_| bad())?;
                // (Minutes and seconds after the first part are below 60, as a clock reads them.)
                if !n.is_finite() || (i > 0 && n >= 60.0) {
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
        assert!(again(json!({ "message": 99 })).await.unwrap_err().contains(&format!("no message {}", crate::ids::m(99))));
        // Never where the agent may not look (a conversation between two others).
        assert!(again(json!({ "message": 3 })).await.is_err());
        assert!(again(json!({ "message": 1 })).await.unwrap_err().contains("holds no voice message"));
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
                 VALUES (?1, ?2, ?3, 'voice.webm', 'audio/webm', 10, 'voice', 8000, 'for voice transcription.', 0)",
                (crate::ids::new(), crate::ids::m(1), crate::ids::u(2)),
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
    type Hearing = std::pin::Pin<Box<dyn Future<Output = Result<crate::transcribe::Part, String>>>>;
    /// The stand-in for the model: how it is held, how it hears, and how many parts it was asked.
    type StandIn = (
        Box<dyn FnMut() -> Holding>,
        Box<dyn FnMut((), f64, f64, bool, crate::transcribe::Told) -> Hearing>,
        std::rc::Rc<std::cell::Cell<usize>>,
    );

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
        parts_by(held, move |part, from, until| {
            let (took, heard) = hears(part, from, until);
            crate::transcribe::Part { heard, took, ..crate::transcribe::Part::default() }
        })
    }

    /// The same, of which `hears` says all the worker would (how long decoding took, whether it decoded the
    /// recording from its start), told of as the worker tells it (see `told_by`).
    fn parts_by(held: Duration, hears: impl Fn(usize, f64, f64) -> crate::transcribe::Part + 'static) -> StandIn {
        told_by(held, move |part, from, until| {
            let part = hears(part, from, until);
            let told = crate::transcribe::Progress { reached: part.reached, decoding: Some(part.decoding.as_secs_f64()) };
            (part, Some(told))
        })
    }

    /// The same, which also tells what `hears` says it tells of each part (see `transcribe::Progress`), when the worker
    /// would: of a part far into the recording, at once, how it is reached (seeking, then sought as the seek returns at
    /// once, or falling back to decoding from the start; only seeking, said of a seek that hangs: `Reached::Seeking`);
    /// how long decoding took, once that time passed. Nothing said at all: the worker never begins the part.
    fn told_by(
        held: Duration,
        hears: impl Fn(usize, f64, f64) -> (crate::transcribe::Part, Option<crate::transcribe::Progress>) + 'static,
    ) -> StandIn {
        let parts = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = parts.clone();
        let hold = move || Box::pin(async move { tokio::time::sleep(held).await; Ok(()) }) as Holding;
        let hear = move |(), from: f64, until: f64, from_start: bool, told: crate::transcribe::Told| {
            let (part, progress) = hears(counted.get(), from, until);
            counted.set(counted.get() + 1);
            let reaching = [Reached::Seeking, Reached::Sought, Reached::FellBack];
            if let Some(progress) = progress.filter(|p| crate::transcribe::far_into(from) && reaching.contains(&p.reached)) {
                let reached = if from_start { Reached::FellBack } else { progress.reached };
                *told.lock().unwrap() = Some(crate::transcribe::Progress { reached, decoding: None });
            }
            let progress = progress.filter(|p| p.reached != Reached::Seeking);
            Box::pin(async move {
                let decoded = progress.and_then(|p| p.decoding).map_or(Duration::ZERO, Duration::from_secs_f64);
                tokio::time::sleep(decoded.min(part.took)).await;
                if progress.is_some_and(|p| p.decoding.is_some()) {
                    *told.lock().unwrap() = progress;
                }
                tokio::time::sleep(part.took.saturating_sub(decoded)).await;
                Ok(part)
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
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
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
        let heard = listen(60.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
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
        let heard = listen(30.0, 3600.0, 3600.0, late, FIRST_SPEED, sought(), true, hold, hear).await;
        assert_eq!(heard.stopped, Some(Stopped::Time));
        assert!(parts.get() >= 1 && heard.reached > 30.0 + SHORTEST / 2.0, "{} parts, to {}", parts.get(), heard.reached);
        assert!(late.elapsed() < GIVEN_UP, "{:?}", late.elapsed());
        // ...or given up when it is not: nothing kept, and where to go on from is where it was asked from.
        let (hold, hear, parts) = model(&[0.5]);
        let started = Instant::now() - (GIVEN_UP - GUARANTEED_LEFT);
        let heard = listen(30.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get(), heard.reached, heard.speed), (Some(Stopped::Time), 1, 30.0, None));
        assert!(started.elapsed() < GIVEN_UP + Duration::from_secs(1));
        let said = more_follows(&Stopped::Time, 30.0, 30.0, false, "");
        assert!(said.contains("before the model could hear any of it") && said.contains("`from` \"0:30\""), "{said}");
        // Too little time left for even the shortest part to be heard (the file measured all along, say): none asked.
        let (hold, hear, parts) = model(&[4.0]);
        let heard = listen(0.0, 3600.0, 3600.0, Instant::now() - PLANNED, FIRST_SPEED, sought(), true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get()), (Some(Stopped::Time), 0));
        // Not a call's first part (a second voice message of a message, after the first): none asked.
        let (hold, hear, parts) = model(&[4.0]);
        let heard = listen(0.0, 3600.0, 3600.0, Instant::now() - PLANNED, FIRST_SPEED, sought(), false, hold, hear).await;
        assert_eq!((heard.stopped, parts.get()), (Some(Stopped::Time), 0));

        // A short stretch is heard to its end in one part, its last word kept even with no sentence ending there.
        let (hold, hear, parts) = model(&[1.0]);
        let heard = listen(0.0, 40.0, 40.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert_eq!((heard.stopped, parts.get(), heard.reached), (None, 1, 40.0));
        assert_eq!(texts(&heard.words), texts(&talk(0.0, 40.0)));

        // At the hour a call hears at most (here before the end asked), it stops at a sentence too, to go on from.
        let (hold, hear, _) = model(&[4.0]);
        let heard = listen(0.0, 100.0, 200.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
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
            let mut heard = listen(from, total, total, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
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
            let heard = listen(0.0, 3600.0, 3600.0, started, first_speed(), sought(), true, hold, hear).await;
            assert_eq!((&heard.stopped, heard.reached, heard.speed, parts.get()), (&Some(Stopped::Time), 0.0, None, 0));
            assert!(started.elapsed() < GIVEN_UP + Duration::from_secs(1), "{:?}", started.elapsed());
            remember_speed(&heard);
            assert!(first_speed() >= SLOWEST_FIRST, "{}", first_speed());
        }
        // The model free again: the next call hears, even planned as slow as a call may be, and late.
        let started = Instant::now() - Duration::from_secs(60);
        let (hold, hear, parts) = held_model(&[1.0], Duration::from_secs(2));
        let heard = listen(0.0, 3600.0, 3600.0, started, SLOWEST_FIRST, sought(), true, hold, hear).await;
        assert!(parts.get() >= 1 && heard.reached > SHORTEST / 2.0, "{} parts, to {}", parts.get(), heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        // (Its speed is of the model's own work, not of the wait for it.)
        assert!((heard.speed.unwrap() - 1.0).abs() < 0.01, "{:?}", heard.speed);
        remember_speed(&Listened { speed: Some(FIRST_SPEED), ..Listened::default() });
    }

    #[test]
    fn a_first_part_is_planned_at_the_last_speed_measured_within_bounds() {
        // None measured yet: real time.
        assert_eq!(first_speed_after(0.0), FIRST_SPEED);
        // Measured slower: as slow, but never slower than the slowest a first part may plan for.
        assert_eq!(first_speed_after(0.5), 0.5);
        assert_eq!(first_speed_after(0.01), SLOWEST_FIRST);
        // Measured faster: a first part is still planned at real time (the server may be loaded now).
        assert_eq!(first_speed_after(5.0), FIRST_SPEED);
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_is_planned_once_the_model_is_held() {
        // The model busy for a minute before each part (a voice message heard first): the part is planned with the
        // time left once it is held, and heard to its end, never given up.
        let started = Instant::now();
        let (hold, hear, parts) = held_model(&[1.0], Duration::from_secs(60));
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
        assert_eq!((&heard.stopped, parts.get()), (&Some(Stopped::Time), 1));
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
        assert!(heard.reached > 60.0, "{}", heard.reached);
        assert_eq!(texts(&heard.words), texts(&talk(0.0, heard.reached)));
        // Held only when too little is left for any part: let go of unasked, even a call's first.
        let started = Instant::now();
        let (hold, hear, parts) = held_model(&[1.0], PLANNED);
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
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
        let heard = listen(0.0, 3600.0, 3600.0, started, FIRST_SPEED, sought(), true, hold, hear).await;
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
        Listened { words: talk(from, reached), speech: reached - from, reached, stopped, speed: Some(2.0), ..Listened::default() }
    }

    /// The length of a recording of `seconds`, which can be sought in.
    fn len(seconds: f64) -> Length {
        Length { seconds, seekable: true, decoded: 100.0, ..Length::default() }
    }

    /// An hour's recording, which can be sought in.
    fn sought() -> Length {
        len(3600.0)
    }

    /// An hour's recording which cannot be sought in, decoded at 20 seconds of sound a second.
    fn unsought() -> Length {
        Length { seconds: 3600.0, seekable: false, decoded: 20.0, seek_failed: true, ..Length::default() }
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
        let stuck = Length { seconds: 3600.0, seekable: false, decoded: 20.0, seek_failed: true, ..Length::default() };
        let answer = file_answer(Some(stuck), 1800.0, None, listened(1800.0, 1800.0, Some(Stopped::Time)));
        assert!(next(&answer).contains("cannot be sought in"), "{}", next(&answer));
        let answer = file_answer(Some(len(3600.0)), 1800.0, None, listened(1800.0, 1800.0, Some(Stopped::Time)));
        assert!(!next(&answer).contains("cannot be sought in"), "{}", next(&answer));
        // One whose first part was given up where no call could plan it: no call goes further in it as it is, and none
        // is invited.
        let unreachable = Listened { given_up: Some(GivenUp { at: 1800.0, length: 20.0, slower: None }), unreachable: true, ..listened(1800.0, 1800.0, Some(Stopped::Time)) };
        let said = next(&file_answer(Some(stuck), 1800.0, None, unreachable));
        assert!(said.contains("cannot be heard past 30:00") && said.contains("converted"), "{said}");
        assert!(!said.contains("Ask again") && !said.contains("`from`"), "{said}");
        // Given up only for this call's time (it began late), where a call of its own could plan it: asked again.
        let late = Listened { given_up: Some(GivenUp { at: 1800.0, length: 20.0, slower: None }), ..listened(1800.0, 1800.0, Some(Stopped::Time)) };
        let said = next(&file_answer(Some(stuck), 1800.0, None, late));
        assert!(said.contains("Ask again with `from` \"30:00\"") && said.contains("cannot be sought in"), "{said}");
        assert!(!said.contains("cannot be heard past"), "{said}");
        // The call's time run out while the file waited its turn to be measured.
        let waiting = Listened { reached: 30.0, stopped: Some(Stopped::WaitingTurn), ..Listened::default() };
        let said = next(&file_answer(None, 30.0, None, waiting));
        assert!(said.contains("waited its turn") && said.contains("`from` \"0:30\""), "{said}");
        // Sought in, a part given up is the call's time only: asked again, it goes on.
        let given_up = Listened { given_up: Some(GivenUp { at: 1800.0, length: 20.0, slower: None }), ..listened(1800.0, 1800.0, Some(Stopped::Time)) };
        assert!(next(&file_answer(Some(len(3600.0)), 1800.0, None, given_up)).contains("Ask again"));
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
        let (ours, theirs) = crate::transcribe::socket_pair().unwrap();
        crate::transcribe::pass(&ours, &recording.file, 7).unwrap();
        let (mut handed, number) = crate::transcribe::receive(&theirs).unwrap();
        assert_eq!(number, 7);
        let mut read = Vec::new();
        std::io::Read::read_to_end(&mut handed, &mut read).unwrap();
        assert!(read == wav(2.0), "{:?}", String::from_utf8_lossy(&read[..read.len().min(40)]));
        // Its length, measured from its sound, and kept for the next call.
        let length = length_of(&recording, Instant::now()).await.unwrap().unwrap();
        assert!((length.seconds - 2.0).abs() < 0.05 && length.seekable, "{length:?}");
        let meta = recording.file.metadata().unwrap();
        let identity = (meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec());
        assert!(lengths().iter().any(|(kept, l)| *kept == identity && *l == length));
        // Its parts found decoded from its start: kept as one that cannot be sought in, for the next call.
        let found = Length { seekable: false, decoded: 20.0, ..length };
        keep_length(&recording, found);
        assert_eq!(length_of(&recording, Instant::now()).await.unwrap(), Ok(found));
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
            move |_: std::fs::File, stop: &AtomicBool, _: &mut dyn FnMut(f64)| {
                measured.fetch_add(1, Ordering::Relaxed);
                for _ in 0..150 {
                    if stop.load(Ordering::Relaxed) {
                        stopped.store(true, Ordering::Relaxed);
                        return Err("given up".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(Length { seconds: 42.0, seekable: true, decoded: 100.0, ..Length::default() })
            }
        };
        // A call whose time runs out first: no length, the measuring left to go on.
        let recording = opened("long.wav");
        let late = Instant::now() - GIVEN_UP + Duration::from_millis(100);
        let first = length_by(&recording, late, slow(measured.clone(), stopped.clone())).await.unwrap();
        assert_eq!(first, Err(Stopped::Measuring));
        // The next call for the same file waits for it (never measured twice), and the length is kept for the next.
        let next = length_by(&recording, Instant::now(), slow(measured.clone(), stopped.clone())).await.unwrap();
        assert_eq!(next.as_ref().map(|l| l.seconds), Ok(42.0));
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
        // (Told by its whole identity, as lengths are kept: another test's file, gone since, may have had its inode.)
        let identity = identity(&recording).unwrap();
        assert!(!lengths().iter().any(|(kept, _)| *kept == identity));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn each_voice_is_heard_in_turn_a_failure_its_own_and_the_call_s_time_for_all_after() {
        let failed = || Some(Stopped::Failed("it broke".into()));
        let outcome = |voice: usize| match voice {
            // Its file missing; the model failing on it; heard whole; the call's time running out in it.
            0 => Err("The file could not be read (missing).".to_owned()),
            1 => Ok((Some(len(10.0)), Listened { stopped: failed(), ..Listened::default() })),
            2 => Ok((Some(len(10.0)), listened(0.0, 10.0, None))),
            3 => Ok((Some(len(600.0)), listened(0.0, 100.0, Some(Stopped::Time)))),
            _ => Ok((Some(len(10.0)), listened(0.0, 10.0, None))),
        };
        let mut asked = Vec::new();
        let heard = each_heard(&[0, 1, 2, 3, 4], |voice: &usize, guaranteed| {
            asked.push((*voice, guaranteed));
            std::future::ready(outcome(*voice))
        })
        .await;
        // A failure is its voice's own: the next is heard all the same. The first part is asked however little time
        // seems left only until a voice was heard; none after the call's time ran out.
        assert_eq!(asked, [(0, true), (1, true), (2, true), (3, false)]);
        assert!(matches!(&heard[0], Some(Err(problem)) if problem.contains("missing")));
        assert!(matches!(&heard[1], Some(Ok((_, l))) if l.stopped == failed()));
        assert!(matches!(&heard[2], Some(Ok((_, l))) if l.stopped.is_none() && l.reached == 10.0));
        assert!(matches!(&heard[3], Some(Ok((_, l))) if l.stopped == Some(Stopped::Time)));
        assert!(heard[4].is_none());
        // The call's time running out as the first one is measured: none after it is heard.
        let mut asked = Vec::new();
        let measuring = each_heard(&[0, 1], |voice: &usize, _| {
            asked.push(*voice);
            std::future::ready(Ok((None, Listened { stopped: Some(Stopped::Measuring), ..Listened::default() })))
        })
        .await;
        assert_eq!((asked, measuring[1].is_none()), (vec![0], true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_far_into_a_file_that_cannot_be_sought_in_is_planned_with_its_reaching() {
        // Decoded at 20 seconds of sound a second, heard at real time: reaching 30:00 takes 90 seconds of the call. The
        // worker says so of each part far into it.
        let reach = 1.0 / 20.0;
        let model = || {
            told_by(Duration::ZERO, move |_, from: f64, until: f64| {
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs_f64(until * reach + (until - from)),
                    decoding: Duration::from_secs_f64(until * reach),
                    reached: Reached::FellBack,
                };
                (part, Some(crate::transcribe::Progress { reached: Reached::FellBack, decoding: Some(until * reach) }))
            })
        };
        // Its part planned with what is left once it is reached: heard to its end, within the call.
        let started = Instant::now();
        let (hold, hear, parts) = model();
        let heard = listen(1800.0, 3600.0, 3600.0, started, FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(heard.given_up.is_none() && heard.reached > 1800.0 + SHORTEST, "{heard:?}");
        assert_eq!((parts.get(), &heard.stopped), (1, &Some(Stopped::Time)));
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
        // (Its speed is the model's own, without the reaching.)
        assert!((heard.speed.unwrap() - 1.0).abs() < 0.01, "{:?}", heard.speed);
        // Planned as if it could be sought in, the same part would overrun the call, and be given up.
        let (hold, hear, _) = model();
        let blind = listen(1800.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(blind.given_up.is_some() && !blind.unreachable && blind.reached == 1800.0, "{blind:?}");
        // Too far into it to be reached in a call at all: the first part is asked all the same, given up, and no call
        // could hear it.
        let (hold, hear, parts) = model();
        let far = listen(3500.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(far.given_up.is_some() && far.unreachable && far.reached == 3500.0 && parts.get() == 1, "{far:?}");
        // Asked late in a call (a voice message heard first, say), the guaranteed part is given up too; but a call of
        // its own could plan it, so the answer invites one.
        let (hold, hear, parts) = model();
        let late = Instant::now() - GIVEN_UP + GUARANTEED_LEFT + Duration::from_secs(5);
        let heard = listen(1800.0, 3600.0, 3600.0, late, FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && parts.get() == 1, "{heard:?}");
        let stuck = Length { seconds: 3600.0, seekable: false, decoded: 20.0, seek_failed: true, ..Length::default() };
        let said = file_answer(Some(stuck), 1800.0, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"30:00\"") && !said.contains("cannot be heard past"), "{said}");
        // So far into it that a call's planned share is gone in reaching it (at 41:40, 125 seconds), yet near enough
        // for a call's guaranteed part to be heard by its end: a call of its own hears it ...
        let (hold, hear, parts) = model();
        let started = Instant::now();
        let heard = listen(2500.0, 3600.0, 3600.0, started, FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(heard.given_up.is_none() && heard.reached > 2500.0 && parts.get() == 1, "{heard:?}");
        assert!(started.elapsed() < GIVEN_UP, "{:?}", started.elapsed());
        // ... so one that began late, its guaranteed part given up, never blames the file: it invites another call.
        let (hold, hear, parts) = model();
        let late = Instant::now() - Duration::from_secs(40);
        let heard = listen(2500.0, 3600.0, 3600.0, late, FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && parts.get() == 1, "{heard:?}");
        let said = file_answer(Some(stuck), 2500.0, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"41:40\"") && !said.contains("cannot be heard past"), "{said}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_the_worker_decoded_from_the_start_is_planned_as_it_timed_it() {
        // Measured as if it could be sought in, but each part far into it decoded from its start, at 20 seconds of
        // sound a second (as the worker times it), then heard at real time.
        let model = || {
            parts_by(Duration::ZERO, move |_, from: f64, until: f64| {
                let far = crate::transcribe::far_into(from);
                crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs_f64(until / 20.0 + (until - from)),
                    decoding: Duration::from_secs_f64(until / 20.0),
                    reached: if far { Reached::FellBack } else { Reached::Near },
                }
            })
        };
        let (hold, hear, _) = model();
        let heard = listen(200.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        // The decoding speed the worker timed, kept for the next call; the model's own speed without the reaching.
        assert!(matches!(heard.seeking, Some(Seeking::FromStart { decoded: d, failed: true }) if (d - 20.0).abs() < 0.01), "{heard:?}");
        assert!(heard.speed.is_some_and(|s| s > 0.9 && s < 1.0 + 1e-9), "{heard:?}");
        // Near the start, nothing to reach: nothing said of it.
        let (hold, hear, _) = model();
        let near = listen(0.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(near.seeking.is_none(), "{near:?}");
        // Near the start of one known not to be sought in, decoded from its start all the same: its decoding planned
        // with it, and left out of the model's speed.
        let (hold, hear, parts) = model();
        let near = listen(0.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(parts.get() >= 1 && near.seeking.is_none(), "{near:?}");
        assert!(near.speed.is_some_and(|s| (s - 1.0).abs() < 1e-6), "{near:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_sought_after_one_decoded_from_the_start_makes_the_file_one_that_can_be_sought_in_again() {
        // Its first part far into it decoded from its start (the seek failed there, at 100 seconds of sound a second),
        // the next ones sought; heard at twice real time.
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (hold, hear, parts) = parts_by(Duration::ZERO, {
            let asked = asked.clone();
            move |part, from: f64, until: f64| {
                asked.borrow_mut().push((from, until));
                let fell_back = part == 0;
                let decoding = if fell_back { until / 100.0 } else { 0.1 };
                crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs_f64(decoding + (until - from) / 2.0),
                    decoding: Duration::from_secs_f64(decoding),
                    reached: if fell_back { Reached::FellBack } else { Reached::Sought },
                }
            }
        });
        let heard = listen(2000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(parts.get() == 3 && heard.given_up.is_none(), "{heard:?}");
        // The latest part said it: the file is planned and kept as one that can be sought in.
        assert_eq!(heard.seeking, Some(Seeking::Sought), "{heard:?}");
        // The part after the sought one planned with nothing to reach: with what the first part's reaching (about 22
        // seconds there, at twice real time) would have left, it would not have been asked at all.
        let (from, until) = asked.borrow()[2];
        assert!(until - from > 40.0, "{:?}", asked.borrow());
        // (The model's own speed, each part's reaching left out as that part said.)
        assert!(heard.speed.is_some_and(|s| s > 1.8 && s < 2.0 + 1e-9), "{heard:?}");
        let measured = Length { seconds: 3600.0, seekable: true, decoded: 100.0, ..Length::default() };
        let fell_back = as_found(measured, Some(Seeking::FromStart { decoded: 20.0, failed: true }));
        assert_eq!(fell_back, Length { seekable: false, decoded: 20.0, seek_failed: true, ..measured });
        assert_eq!(as_found(fell_back, Some(Seeking::Sought)), Length { decoded: 20.0, ..measured });
        assert_eq!(as_found(fell_back, None), fell_back);
        // (Decoded from its start with no seek failed, it is never said not to be sought in; once said, it stays so
        // until a part is sought.)
        let switched = as_found(measured, Some(Seeking::FromStart { decoded: 20.0, failed: false }));
        assert!(!switched.seekable && !switched.seek_failed, "{switched:?}");
        assert!(as_found(fell_back, Some(Seeking::FromStart { decoded: 10.0, failed: false })).seek_failed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_given_up_as_it_was_heard_slows_the_next_call_until_it_is_heard() {
        // Reached at once (decoded from its start at 100 seconds of sound a second, 30 seconds to 50:00; or sought), but
        // heard at 0.55 times real time on a loaded server: each call given up there plans the next one slower, until
        // one hears it, never the file blamed.
        let at = 3000.0;
        let calls = async |mut length: Length, reached: Reached| {
            let mut last = 0.0;
            for call in 1..=5 {
                let (hold, hear, _) = told_by(Duration::ZERO, move |_, from: f64, until: f64| {
                    let decoding = if reached == Reached::FellBack { until / 100.0 } else { 0.1 };
                    let part = crate::transcribe::Part {
                        heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                        took: Duration::from_secs_f64(decoding + (until - from) / 0.55),
                        decoding: Duration::from_secs_f64(decoding),
                        reached,
                    };
                    (part, Some(crate::transcribe::Progress { reached, decoding: Some(decoding) }))
                });
                let first = first_speed_after(last);
                let heard = listen(at, 3600.0, 3600.0, Instant::now(), first, length, true, hold, hear).await;
                assert!(!heard.unreachable && heard.busy.is_none(), "{heard:?}");
                let Some(given_up) = heard.given_up else {
                    assert!(heard.reached > at + SHORTEST, "{heard:?}");
                    return call;
                };
                let slower = given_up.slower.expect("how fast it can have heard");
                assert!(slower < first && slower > 0.55, "{slower} after {first}");
                last = slowed(last, slower);
                length = found_length(length, &heard);
                assert_eq!(length.given_up, Some(given_up));
            }
            panic!("never heard");
        };
        let fell_back = Length { seconds: 3600.0, seekable: false, decoded: 100.0, ..Length::default() };
        assert_eq!(calls(fell_back, Reached::FellBack).await, 2);
        assert!(calls(sought(), Reached::Sought).await <= 4);
        // (Kept no slower than the slowest first speed, nor faster than what it kept.)
        assert_eq!(slowed(0.0, 0.1), SLOWEST_FIRST);
        assert_eq!(slowed(0.5, 0.8), 0.5);
        assert_eq!(slowed(0.0, 0.8), 0.8);
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_given_up_as_it_was_still_reached_raises_the_least_reaching_costs() {
        // Measured as one that cannot be sought in, decoded at 100 seconds of sound a second; but at 33:20 the worker
        // falls back to decoding from the start (it says so at once), and never ends: reaching costs more than the
        // part ran, a fall-back the next call plans for.
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let model = |asked: std::rc::Rc<std::cell::RefCell<Vec<bool>>>| {
            let (hold, mut hear, parts) = told_by(Duration::ZERO, |_, from: f64, until: f64| {
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs(1000),
                    ..crate::transcribe::Part::default()
                };
                (part, Some(Progress { reached: Reached::FellBack, decoding: None }))
            });
            let hear = move |held, from, until, from_start, told| {
                asked.borrow_mut().push(from_start);
                hear(held, from, until, from_start, told)
            };
            (hold, hear, parts)
        };
        let measured = Length { seconds: 3600.0, seekable: false, decoded: 100.0, seek_failed: true, fastest: 100.0, given_up: None };
        // Begun late (a voice message heard first, say): it ran 65 seconds, so reaching costs that at least.
        let (hold, hear, _) = model(asked.clone());
        let late = Instant::now() - Duration::from_secs(100);
        let heard = listen(2000.0, 3600.0, 3600.0, late, FIRST_SPEED, measured, true, hold, hear).await;
        assert!(heard.given_up.is_some_and(|g| g.slower.is_none()) && !heard.unreachable && heard.busy.is_none(), "{heard:?}");
        let Some(Seeking::FromStart { decoded, failed: false }) = heard.seeking else { panic!("{heard:?}") };
        assert!(decoded < 100.0 && decoded > 20.0, "{decoded}");
        let kept = found_length(measured, &heard);
        // A call of its own, planned with that: given up as it is still reached after 165 seconds. Measured decoding
        // fast enough for a call to reach it, it is the server's load, not the file: busy, for now.
        let (hold, hear, _) = model(asked.clone());
        let heard = listen(2000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, kept, true, hold, hear).await;
        assert!(!heard.unreachable && heard.busy == Some(Busy::Reaching), "{heard:?}");
        let said = next(&Stopped::Time, Some(found_length(kept, &heard)), 2000.0, 2000.0, false, Verdict { busy: heard.busy, unreachable: false }, "");
        assert!(said.contains("too busy right now to hear past 33:20") && said.contains("cannot be sought in"), "{said}");
        // Never decoded faster than now: no call can hear it.
        let slow = Length { fastest: 0.0, ..found_length(kept, &heard) };
        let (hold, hear, _) = model(asked.clone());
        let heard = listen(2000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, slow, true, hold, hear).await;
        assert!(heard.unreachable && heard.busy.is_none(), "{heard:?}");
        // (Decoded from its start at once, each time: no seek tried in one known not to be sought in.)
        assert_eq!(*asked.borrow(), vec![true, true, true]);
        // Its least reaching cost only ever raised by a part given up as it was reached.
        let Some(Seeking::FromStart { decoded: slower, .. }) = heard.seeking else { panic!("{heard:?}") };
        assert!(slower < decoded, "{slower} against {decoded}");
        // Asked for its last ten seconds, held after 25 seconds of the call: still reached 140 seconds on. A call can
        // still reach there at the cost found (about 145 seconds), but the next would ask the same ten seconds, no
        // shorter: busy, for now, and said as such.
        let (hold, hear, _) = told_by(Duration::from_secs(25), |_, from: f64, until: f64| {
            let part = crate::transcribe::Part {
                heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                took: Duration::from_secs(1000),
                ..crate::transcribe::Part::default()
            };
            (part, Some(Progress { reached: Reached::FellBack, decoding: None }))
        });
        let heard = listen(2000.0, 2010.0, 2010.0, Instant::now(), FIRST_SPEED, measured, true, hold, hear).await;
        assert!(!heard.unreachable && heard.busy == Some(Busy::NoShorter), "{heard:?}");
        let kept = found_length(measured, &heard);
        let said = next(&Stopped::Time, Some(kept), 2000.0, 2000.0, false, Verdict { busy: heard.busy, unreachable: false }, "");
        assert!(said.contains("too busy right now to hear past 33:20") && said.contains("no shorter a part"), "{said}");
        assert!(!said.contains("takes longer than a call"), "{said}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_seek_that_never_returns_plans_the_file_as_decoded_from_its_start_once_and_the_next_call_judges() {
        // Measured as one that can be sought in (decoded at 100 seconds of sound a second), but the worker's seek at
        // 50:00 never returns before the call's time runs out: it said it was seeking, and nothing since.
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        // (Decoded from the start at `speed` seconds of sound a second, then heard at real time; never, at none. What the
        // worker says, as it would (see `told_by`): `reached`, and what it timed.)
        let model = |asked: std::rc::Rc<std::cell::RefCell<Vec<bool>>>, speed: Option<f64>, reached: Reached| {
            let (hold, mut hear, parts) = told_by(Duration::ZERO, move |_, from: f64, until: f64| {
                let decoding = speed.map_or(1000.0, |speed| until / speed);
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs_f64(decoding + (until - from)),
                    decoding: Duration::from_secs_f64(decoding),
                    reached: Reached::FellBack,
                };
                (part, Some(Progress { reached, decoding: speed.map(|_| decoding) }))
            });
            let hear = move |held, from, until, from_start, told| {
                asked.borrow_mut().push(from_start);
                hear(held, from, until, from_start, told)
            };
            (hold, hear, parts)
        };
        let (hold, hear, _) = model(asked.clone(), None, Reached::Seeking);
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        // No verdict on it: planned from now on as decoded from its start, at the speed it was measured decoding, and
        // never said not to be sought in (no seek failed).
        assert!(heard.given_up.is_some() && !heard.unreachable && heard.busy.is_none(), "{heard:?}");
        assert_eq!(heard.seeking, Some(Seeking::FromStart { decoded: 100.0, failed: false }));
        let kept = found_length(sought(), &heard);
        assert_eq!(kept, Length { seekable: false, ..sought() });
        let said = file_answer(Some(kept), 3000.0, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"50:00\"") && said.contains("did not end"), "{said}");
        assert!(!said.contains("cannot be sought in"), "{said}");
        // The next call decodes it from its start at once, and judges by what that costs: heard, at that speed ...
        let (hold, hear, _) = model(asked.clone(), Some(100.0), Reached::FellBack);
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, kept, true, hold, hear).await;
        assert!(heard.given_up.is_none() && heard.reached > 3000.0 + SHORTEST, "{heard:?}");
        // ... or given up as it is still reached after a whole call. Measured decoding fast enough for a call, it is the
        // server's load: busy, for now, and still never said not to be sought in.
        let (hold, hear, _) = model(asked.clone(), None, Reached::FellBack);
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, kept, true, hold, hear).await;
        assert!(!heard.unreachable && heard.busy == Some(Busy::Reaching), "{heard:?}");
        let kept = found_length(kept, &heard);
        assert!(!kept.seek_failed, "{kept:?}");
        let said = next(&Stopped::Time, Some(kept), 3000.0, 3000.0, false, Verdict { busy: heard.busy, unreachable: false }, "");
        assert!(said.contains("too busy right now") && said.contains("did not end") && !said.contains("cannot be sought in"), "{said}");
        // (The switch is once: only the part planned as one that could be sought in tried a seek.)
        assert_eq!(*asked.borrow(), vec![false, true, true]);
        // Asked late in its call (a voice message heard first, say), a seek still under way when its part is given up
        // may only be slow: nothing learnt, the file neither switched nor blamed, only asked again.
        let (hold, hear, _) = model(asked.clone(), None, Reached::Seeking);
        let late = Instant::now() - Duration::from_secs(60);
        let heard = listen(3000.0, 3600.0, 3600.0, late, FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && heard.busy.is_none() && heard.seeking.is_none(), "{heard:?}");
        assert_eq!(found_length(sought(), &heard), sought());
        let said = file_answer(Some(sought()), 3000.0, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"50:00\"") && !said.contains("did not end"), "{said}");
        // A seek that never returns after a part of the same call was sought: the server's load, never a switch.
        let (hold, hear, parts) = told_by(Duration::ZERO, |part, from: f64, until: f64| {
            let sought = part == 0;
            let part = crate::transcribe::Part {
                heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                took: if sought { Duration::from_secs(1) } else { Duration::from_secs(1000) },
                reached: Reached::Sought,
                ..crate::transcribe::Part::default()
            };
            let reached = if sought { Reached::Sought } else { Reached::Seeking };
            (part, Some(Progress { reached, decoding: Some(0.0) }))
        });
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(parts.get() == 2 && heard.reached > 3000.0 && heard.given_up.is_some(), "{heard:?}");
        assert_eq!(heard.seeking, Some(Seeking::Sought));
        assert!(found_length(sought(), &heard).seekable);
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_the_worker_never_began_neither_switches_nor_condemns_the_file() {
        // Measured as one that can be sought in; the worker says nothing at all of the part at 50:00 (busy with
        // another, it never began it).
        let model = || {
            told_by(Duration::ZERO, |_, from: f64, until: f64| {
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs(1000),
                    ..crate::transcribe::Part::default()
                };
                (part, None)
            })
        };
        // Not begun in all the call's time: the server is too busy for now, the file never blamed nor switched.
        let (hold, hear, _) = model();
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && heard.seeking.is_none(), "{heard:?}");
        assert_eq!(heard.busy, Some(Busy::NotBegun));
        assert_eq!(found_length(sought(), &heard), sought());
        let said = next(&Stopped::Time, Some(sought()), 3000.0, 3000.0, false, Verdict { busy: heard.busy, unreachable: false }, "");
        assert!(said.contains("too busy right now") && said.contains("did not even begin"), "{said}");
        // Asked late in its call (a voice message heard first, say), not begun in what was left: only asked again.
        let (hold, hear, _) = model();
        let late = Instant::now() - Duration::from_secs(60);
        let heard = listen(3000.0, 3600.0, 3600.0, late, FIRST_SPEED, sought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && heard.busy.is_none() && heard.seeking.is_none(), "{heard:?}");
        let said = file_answer(Some(sought()), 3000.0, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"50:00\"") && !said.contains("too busy"), "{said}");
        // So too in one known not to be sought in: nothing said is never the reaching's fault.
        let (hold, hear, _) = model();
        let heard = listen(3000.0, 3600.0, 3600.0, late, FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(!heard.unreachable && heard.busy.is_none() && heard.seeking.is_none(), "{heard:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_too_slow_hears_half_the_first_part_each_call_until_it_is_heard_or_the_server_is_busy() {
        // Sought at 50:00 (the seek returns at once), the model held after `held` seconds of each call, then heard at
        // `speed` times real time. Each call goes on where the last stopped, with what it kept of the file, until it is
        // heard, the server is said to be busy, or `most` calls were made: the parts asked, and the last call.
        let at = 3000.0;
        let calls = async |speed: f64, held: f64, most: usize| {
            let (mut length, mut last) = (sought(), 0.0);
            let mut lengths: Vec<f64> = Vec::new();
            loop {
                let (hold, hear, _) = told_by(Duration::from_secs_f64(held), move |_, from: f64, until: f64| {
                    let part = crate::transcribe::Part {
                        heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                        took: Duration::from_secs_f64(0.1 + (until - from) / speed),
                        decoding: Duration::from_secs_f64(0.1),
                        reached: Reached::Sought,
                    };
                    (part, Some(Progress { reached: Reached::Sought, decoding: Some(0.1) }))
                });
                let asked = std::rc::Rc::new(std::cell::Cell::new(0.0));
                let part = asked.clone();
                let mut hear = hear;
                let hear = move |held, from: f64, until: f64, from_start, told| {
                    part.set(until - from);
                    hear(held, from, until, from_start, told)
                };
                let heard = listen(at, 3600.0, 3600.0, Instant::now(), first_speed_after(last), length, true, hold, hear).await;
                lengths.push(asked.get());
                assert!(!heard.unreachable, "{heard:?}");
                let Some(given_up) = heard.given_up else {
                    assert!(heard.reached > at && heard.busy.is_none(), "{heard:?}");
                    return (lengths, heard, length);
                };
                assert_eq!(heard.reached, at);
                if heard.busy.is_some() || lengths.len() == most {
                    return (lengths, heard, length);
                }
                last = slowed(last, given_up.slower.expect("given up as it was heard"));
                length = found_length(length, &heard);
            }
        };
        let asked_as = |lengths: &[f64], expected: &[f64]| {
            lengths.len() == expected.len() && lengths.iter().zip(expected).all(|(l, e)| (l - e).abs() < 0.01)
        };
        // Calls of their own (held at once). At 0.2 times real time, the first part (127.5 seconds) is given up, then
        // half of it; a quarter of it is heard.
        let (lengths, heard, _) = calls(0.2, 0.0, 8).await;
        assert!(heard.given_up.is_none() && asked_as(&lengths, &[127.5, 63.75, 31.875]), "{lengths:?}");
        // At 0.02 times, halved each call down to 5 seconds, and not even those heard in a whole call: the server is too
        // busy, it says, and no more.
        let (lengths, heard, _) = calls(0.02, 0.0, 8).await;
        let halved = [127.5, 63.75, 31.875, 15.9375, 7.96875, SHORTEST_GUARANTEED];
        assert!(heard.busy == Some(Busy::Heard) && asked_as(&lengths, &halved), "{lengths:?} {heard:?}");
        let said = next(&Stopped::Time, Some(sought()), at, at, false, Verdict { busy: heard.busy, unreachable: false }, "");
        assert!(said.contains("too busy right now to hear past 50:00") && said.contains("even 5 seconds"), "{said}");
        assert!(!said.contains("heard up to") && said.contains("ask again later"), "{said}");
        // Calls held only after 134.9 seconds (a voice message heard first, say: about 30 seconds left before the part
        // is given up). At 0.2 times, 20 seconds there are given up, then 10; 5 are heard in the 30 seconds left.
        let (lengths, heard, _) = calls(0.2, 134.9, 3).await;
        assert!(heard.given_up.is_none() && asked_as(&lengths, &[SHORTEST, 10.0, SHORTEST_GUARANTEED]), "{lengths:?}");
        // At 0.15 times, not even 5; but each call had only its last 30 seconds, and a call of its own would hear them:
        // never said busy, only asked again.
        let (lengths, heard, length) = calls(0.15, 134.9, 3).await;
        assert!(asked_as(&lengths, &[SHORTEST, 10.0, SHORTEST_GUARANTEED]), "{lengths:?}");
        assert!(heard.given_up.is_some() && heard.busy.is_none() && !heard.unreachable, "{heard:?}");
        let said = file_answer(Some(length), at, None, heard)["next"].as_str().unwrap_or_default().to_owned();
        assert!(said.contains("Ask again with `from` \"50:00\"") && !said.contains("too busy"), "{said}");
        // (The bound is where the part was given up, of that file: elsewhere, the first part is planned as ever.)
        let given_up = GivenUp { at, length: SHORTEST, slower: Some(0.5) };
        let (whole, _) = planned_length(1.0, Duration::ZERO, 0.0, 0.0, true, None);
        let (half, least) = planned_length(1.0, Duration::ZERO, 0.0, 0.0, true, Some((0.5, SHORTEST)));
        assert!(whole > SHORTEST && half == 10.0 && least == 10.0, "{whole} {half} {least}");
        let (floor, _) = planned_length(1.0, Duration::ZERO, 0.0, 0.0, true, Some((0.001, SHORTEST)));
        assert_eq!(floor, SHORTEST_GUARANTEED);
        let kept = Length { given_up: Some(given_up), ..sought() };
        let heard_past = Listened { reached: at + 5.0, ..Listened::default() };
        assert_eq!(found_length(kept, &heard_past).given_up, None);
        let nothing_learnt = Listened { reached: at, given_up: Some(GivenUp { slower: None, ..given_up }), ..Listened::default() };
        assert_eq!(found_length(kept, &nothing_learnt).given_up, Some(given_up));
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_decoded_slowly_from_its_start_ends_heard_busy_or_unreachable_within_a_few_calls() {
        // A WebM without cues, from 1:00: no seek lands, so each part is decoded from the recording's start, at
        // `decoding` seconds of sound a second, then heard at `speed` times real time. Calls of their own, each going on
        // with what the last kept of the file, end heard, busy or unreachable within a few calls, never asked again for
        // ever: the call that ended it, and how.
        let at = 60.0;
        let calls = async |measured: Length, decoding: f64, speed: f64| {
            let (mut length, mut last) = (measured, 0.0);
            let mut asked = Vec::new();
            for call in 1..=8 {
                let part = std::rc::Rc::new(std::cell::Cell::new(0.0));
                let (hold, mut hear, _) = told_by(Duration::ZERO, move |_, from: f64, until: f64| {
                    let decoded = until / decoding;
                    let part = crate::transcribe::Part {
                        heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                        took: Duration::from_secs_f64(decoded + (until - from) / speed),
                        decoding: Duration::from_secs_f64(decoded),
                        reached: Reached::FellBack,
                    };
                    (part, Some(Progress { reached: Reached::FellBack, decoding: Some(decoded) }))
                });
                let seen = part.clone();
                let hear = move |held, from: f64, until: f64, from_start, told| {
                    seen.set(until - from);
                    hear(held, from, until, from_start, told)
                };
                let heard = listen(at, 3600.0, 3600.0, Instant::now(), first_speed_after(last), length, true, hold, hear).await;
                asked.push(part.get());
                let Some(given_up) = heard.given_up else {
                    assert!(heard.reached > at, "{heard:?}");
                    return (call, "heard");
                };
                if heard.unreachable {
                    return (call, "unreachable");
                }
                if heard.busy.is_some() {
                    return (call, "busy");
                }
                if let Some(slower) = given_up.slower {
                    last = slowed(last, slower);
                }
                length = found_length(length, &heard);
            }
            panic!("still asked again after 8 calls ({decoding} decoded, {speed} heard): {asked:?}");
        };
        // Measured as it decodes; or measured as one that can be sought in, decoded fast (its start, say).
        let slow = Length { seconds: 3600.0, seekable: false, decoded: 0.48, seek_failed: true, fastest: 0.48, given_up: None };
        let fast = Length { seconds: 3600.0, seekable: true, decoded: 100.0, ..Length::default() };
        // At 0.48 seconds a second, reaching 1:00 takes 125 seconds: the part's own decoding counted, a call hears
        // its first part there at real time, at once once its decoding is known, else once it is learnt.
        assert_eq!(calls(slow, 0.48, 1.0).await, (1, "heard"));
        let (call, end) = calls(fast, 0.48, 1.0).await;
        assert!(end == "heard" && call <= 4, "{call} {end}");
        // However slow the decoding and the model, each ends within a few calls.
        for measured in [slow, fast] {
            for decoding in [0.48, 0.45, 0.42, 0.4, 0.3] {
                for speed in [1.0, 0.5, 0.2, 0.1] {
                    let (call, end) = calls(measured, decoding, speed).await;
                    assert!(call <= 8, "{call} {end}");
                }
            }
        }
        // Decoded at 0.3 seconds a second, reaching 1:00 takes 200 seconds: never heard. Measured at 0.48 before, the
        // server's load is to blame, for now (busy); measured fast, it ends busy or unreachable, never condemned on a
        // bound of what reaching costs that a call before it found.
        assert_eq!(calls(slow, 0.3, 1.0).await.1, "busy");
        assert_ne!(calls(fast, 0.3, 1.0).await.1, "heard");
    }

    #[tokio::test(start_paused = true)]
    async fn the_verdict_counts_only_what_is_asked_of_the_stretch() {
        // Decoded from its start at about 19 seconds of sound a second (156 seconds to 50:00), still reached when a
        // call begun late gives up.
        let measured = Length { seconds: 3600.0, seekable: false, decoded: 1.0 / 0.052, ..Length::default() };
        let model = || {
            told_by(Duration::ZERO, |_, from: f64, until: f64| {
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs(1000),
                    ..crate::transcribe::Part::default()
                };
                (part, Some(Progress { reached: Reached::FellBack, decoding: None }))
            })
        };
        let late = || Instant::now() - Duration::from_secs(100);
        // Reaching the end of the shortest first part, then hearing it, takes longer than a call: none can hear there.
        let (hold, hear, _) = model();
        let heard = listen(3000.0, 3600.0, 3600.0, late(), FIRST_SPEED, measured, true, hold, hear).await;
        assert!(heard.unreachable, "{heard:?}");
        // But a stretch asked to end two seconds after: reaching and hearing those two seconds fits in a call.
        let (hold, hear, _) = model();
        let heard = listen(3000.0, 3002.0, 3002.0, late(), FIRST_SPEED, measured, true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable, "{heard:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_worker_told_of_a_part_given_up_is_kept() {
        // Measured as one that can be sought in, but the seek fails at the part: the worker says it fell back at once,
        // then decodes on, past the call's time.
        let fell_back = |decoding: Option<f64>, reached: Reached| {
            told_by(Duration::ZERO, move |_, from: f64, until: f64| {
                let part = crate::transcribe::Part {
                    heard: Heard { words: talk(from, until), speech: until - from, from, to: until },
                    took: Duration::from_secs(1000),
                    ..crate::transcribe::Part::default()
                };
                (part, Some(Progress { reached, decoding }))
            })
        };
        let measured = Length { seconds: 3600.0, seekable: true, decoded: 20.0, fastest: 20.0, ..Length::default() };
        // Still decoding when given up at 50:00, 165 seconds after it was asked: reaching the part costs at least that,
        // and the file is kept as one that cannot be sought in (its seek failed).
        let (hold, hear, _) = fell_back(None, Reached::FellBack);
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, measured, true, hold, hear).await;
        let Some(Seeking::FromStart { decoded, failed: true }) = heard.seeking else { panic!("{heard:?}") };
        assert!(decoded < 20.0 && decoded > 1.0, "{decoded}");
        let kept = found_length(measured, &heard);
        assert!(!kept.seekable && kept.seek_failed && kept.fastest == 20.0, "{kept:?}");
        // Its measuring decoded it fast enough for a call to reach 50:00 (150 seconds): the server's load for now, not
        // the file ...
        assert!(heard.given_up.is_some_and(|g| g.slower.is_none()) && !heard.unreachable, "{heard:?}");
        assert_eq!(heard.busy, Some(Busy::Reaching));
        // ... but never decoded as fast as that, no call could hear it.
        let slow = Length { decoded: 10.0, fastest: 10.0, ..measured };
        let (hold, hear, _) = fell_back(None, Reached::FellBack);
        let heard = listen(3000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, slow, true, hold, hear).await;
        assert!(heard.unreachable && heard.busy.is_none(), "{heard:?}");
        // Decoded, as the worker timed it (60 seconds), then given up as it was heard: the reaching it timed, which a
        // call of its own can afford.
        let (hold, hear, _) = fell_back(Some(60.0), Reached::FellBack);
        let heard = listen(1000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, measured, true, hold, hear).await;
        let until = 1000.0 + PLANNED.as_secs_f64() * PLANNED_SHARE;
        assert!(heard.given_up.is_some() && !heard.unreachable, "{heard:?}");
        assert!(matches!(heard.seeking, Some(Seeking::FromStart { decoded: d, failed: true }) if (d - until / 60.0).abs() < 0.01), "{heard:?}");
        // (Heard for the rest of its time: the model is slower than the part in that time.)
        let slower = heard.given_up.and_then(|g| g.slower).unwrap();
        assert!((slower - (until - 1000.0) / (GIVEN_UP.as_secs_f64() - 60.0)).abs() < 0.01, "{slower}");
        // Sought, then given up: it can be sought in, whatever was kept, and the model is to blame, never the file.
        let (hold, hear, _) = fell_back(Some(0.1), Reached::Sought);
        let heard = listen(1000.0, 3600.0, 3600.0, Instant::now(), FIRST_SPEED, unsought(), true, hold, hear).await;
        assert!(heard.given_up.is_some() && !heard.unreachable && heard.seeking == Some(Seeking::Sought), "{heard:?}");
    }

    #[test]
    fn turns_go_first_come_first_served_and_a_waiter_back_keeps_its_place() {
        let turns: &'static Turns = Box::leak(Box::new(Turns::new(1)));
        let waiting = || turns.queue().waiting.len();
        let first = turns.wait(turns.ticket(), &AtomicBool::new(false)).unwrap();
        // One gives up waiting before the others come; back after them with its ticket, it goes first all the same.
        let early = turns.ticket();
        assert!(turns.wait(early, &AtomicBool::new(true)).is_none());
        assert_eq!(waiting(), 0);
        let (two, three) = (turns.ticket(), turns.ticket());
        let order = Arc::new(Mutex::new(Vec::new()));
        let waiter = |ticket: u64| {
            let order = order.clone();
            std::thread::spawn(move || {
                let _turn = turns.wait(ticket, &AtomicBool::new(false)).unwrap();
                order.lock().unwrap().push(ticket);
                std::thread::sleep(Duration::from_millis(10));
            })
        };
        // (Come in the reverse of their tickets' order, each in the queue before the next comes.)
        let mut threads = Vec::new();
        for (k, ticket) in [three, two, early].into_iter().enumerate() {
            threads.push(waiter(ticket));
            while waiting() <= k {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        drop(first);
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![early, two, three]);
        assert_eq!(turns.queue().running, 0);
    }

    /// A measuring of no file, under way, or stopped (`stop`).
    fn a_measuring(stop: bool) -> Arc<Measuring> {
        Arc::new(Measuring {
            stop: AtomicBool::new(stop),
            started: AtomicBool::new(false),
            waiting: Mutex::new(Waiting::default()),
            found: tokio::sync::watch::Sender::new(None),
        })
    }

    #[test]
    fn a_file_given_up_while_it_waited_its_turn_keeps_its_place_for_the_next_call() {
        let turns = Turns::new(1);
        let identity = (u64::MAX, 7, 0, 0, 0, 0, 0);
        let kept = || places().iter().find(|(kept, _, _)| *kept == identity).map(|(_, ticket, _)| *ticket);
        assert!(turn_for(&turns, identity, &a_measuring(true)).is_none());
        let place = kept().expect("its place kept");
        // The next call has the same place again (before all who came since), and keeps it if given up again.
        assert!(turn_for(&turns, identity, &a_measuring(true)).is_none());
        assert_eq!(kept(), Some(place));
        // Its turn had, its place is no longer kept, and it is under way.
        let under_way = a_measuring(false);
        drop(turn_for(&turns, identity, &under_way).expect("its turn"));
        assert_eq!(kept(), None);
        assert!(under_way.started.load(Ordering::Relaxed));
        // Given up as another measuring of the same file is under way: no place kept after it.
        let other = (u64::MAX, 8, 0, 0, 0, 0, 0);
        measuring().push((other, a_measuring(false)));
        assert!(turn_for(&turns, other, &a_measuring(true)).is_none());
        measuring().retain(|(kept, _)| *kept != other);
        assert!(!places().iter().any(|(kept, _, _)| *kept == other));
    }

    #[test]
    fn turns_freed_together_are_all_taken() {
        let turns: &'static Turns = Box::leak(Box::new(Turns::new(2)));
        let waiting = || turns.queue().waiting.len();
        for _ in 0..20 {
            let taken = || turns.wait(turns.ticket(), &AtomicBool::new(false)).unwrap();
            let (one, two) = (taken(), taken());
            let (sent, got) = std::sync::mpsc::channel();
            let both = Arc::new(std::sync::Barrier::new(2));
            let waiter = |ticket: u64| {
                let (sent, both) = (sent.clone(), both.clone());
                std::thread::spawn(move || {
                    let turn = turns.wait(ticket, &AtomicBool::new(false)).unwrap();
                    sent.send(()).unwrap();
                    // (Held until both have one.)
                    both.wait();
                    drop(turn);
                })
            };
            // The later ticket waits first, so it is the first woken: not first in the queue, it sleeps again, and only
            // the one that takes its turn before it can wake it.
            let (early, later) = (turns.ticket(), turns.ticket());
            let mut waiters = vec![waiter(later)];
            while waiting() < 1 {
                std::thread::yield_now();
            }
            waiters.push(waiter(early));
            while waiting() < 2 {
                std::thread::yield_now();
            }
            // Both turns freed at once, the waiters woken once.
            std::mem::forget((one, two));
            turns.queue().running = 0;
            turns.changed.notify_all();
            for _ in 0..2 {
                got.recv_timeout(Duration::from_secs(5)).expect("a turn free, and a waiter asleep");
            }
            for waiter in waiters {
                waiter.join().unwrap();
            }
        }
    }

    #[tokio::test]
    async fn what_a_file_s_parts_found_of_seeking_in_it_is_kept_for_the_next_call() {
        let (state, data, _) = workspace("transcribe-found").await;
        let dir = std::env::temp_dir().join(format!("polybius-found-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("talk.wav");
        std::fs::write(&path, wav(30.0)).unwrap();
        let recording = Recording::opened(std::fs::File::open(&path).unwrap(), "talk.wav");
        let found = || lengths().iter().find(|(kept, _)| *kept == identity(&recording).unwrap()).map(|(_, l)| *l);
        // The worker says it decoded the part from the start, in two seconds: kept as one that cannot be sought in,
        // decoded as fast as that.
        let fell_back = r#"{"words":[],"speech":0.0},"reached":"fell_back","decoding":2.0"#;
        let stand_in = crate::transcribe::StandIn::run(&state, fell_back, 0, "*nothing*").await;
        let (length, _) = listened_in(&state, &recording, 15.0, None, Instant::now(), true).await.unwrap();
        let length = length.unwrap();
        assert_eq!(found(), Some(length));
        assert!(!length.seekable && (length.decoded - 15.0).abs() < 0.01, "{length:?}");
        drop(stand_in);
        // Then sought: it can be sought in again.
        let sought = r#"{"words":[],"speech":0.0},"reached":"sought""#;
        let _stand_in = crate::transcribe::StandIn::run(&state, sought, 0, "*nothing*").await;
        let (length, _) = listened_in(&state, &recording, 15.0, None, Instant::now(), true).await.unwrap();
        assert!(length.unwrap().seekable && found().unwrap().seekable, "{length:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_recording_with_no_sound_is_heard_as_empty() {
        let (state, data, users) = workspace("transcribe-empty").await;
        let id = {
            let conn = state.db.conn().await;
            let id = crate::ids::new();
            conn.execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (?1, ?2, ?3, 'empty.wav', 'audio/wav', 44, 'file', 0)",
                (id, crate::ids::m(1), crate::ids::u(2)),
            )
            .await
            .unwrap();
            id
        };
        std::fs::write(crate::files::file_path(&state.layout.files(), id), wav(0.0)).unwrap();
        let _stand_in = crate::transcribe::StandIn::run(&state, r#"{"words":[],"speech":0.0}"#, 0, "*nothing*").await;
        let (bo, calls) = (caller(&users, 1), Calls::default());
        let asked = |from: f64| json!({ "message": 1, "file": "empty.wav", "from": from });
        let answer = call(&state, &bo, &calls, "transcribe", &asked(0.0)).await.unwrap().to_string();
        assert!(answer.contains("0:00") && !answer.contains("past its end") && !answer.contains("next"), "{answer}");
        // Past its start, there is nothing to go on from.
        let past = call(&state, &bo, &calls, "transcribe", &asked(5.0)).await.unwrap_err();
        assert!(past.contains("past its end"), "{past}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_measuring_that_panics_leaves_the_file_to_be_measured_again() {
        let dir = std::env::temp_dir().join(format!("polybius-measuring-panic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.wav"), b"broken").unwrap();
        let recording = Recording::opened(std::fs::File::open(dir.join("broken.wav")).unwrap(), "broken.wav");
        // The decoder panics on it: the call is told it failed, at once, never left waiting.
        let panics = |_: std::fs::File, _: &AtomicBool, _: &mut dyn FnMut(f64)| -> Result<Length, String> { panic!("the decoder broke") };
        let failed = tokio::time::timeout(Duration::from_secs(10), length_by(&recording, Instant::now(), panics)).await;
        let problem = failed.expect("answered at once").unwrap_err();
        assert!(problem.contains("the decoder failed"), "{problem}");
        // It is no longer under way: the next call measures it again, and its turn was freed.
        let meta = recording.file.metadata().unwrap();
        assert!(!measuring().iter().any(|(kept, _)| kept.1 == meta.ino() && kept.0 == meta.dev()));
        let length = Length { seconds: 3.0, seekable: true, decoded: 100.0, ..Length::default() };
        let again = length_by(&recording, Instant::now(), move |_: std::fs::File, _: &AtomicBool, _: &mut dyn FnMut(f64)| Ok(length)).await;
        assert_eq!(again.unwrap(), Ok(length));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn long_files_are_measured_a_few_at_a_time_and_one_waiting_its_turn_can_be_given_up() {
        let dir = std::env::temp_dir().join(format!("polybius-measuring-turns-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // (A long file: as large as one that waits its turn, its room left empty.)
        let opened = |name: &str, size: u64| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_len(size).unwrap();
            Recording::opened(std::fs::File::open(dir.join(name)).unwrap(), name)
        };
        let under_way = |recording: &Recording| {
            let meta = recording.file.metadata().unwrap();
            measuring().iter().any(|(kept, _)| kept.1 == meta.ino() && kept.0 == meta.dev())
        };
        // Measurings held until told to go on, counted while they run.
        let (going, running, most) =
            (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let held = || {
            let (going, running, most) = (going.clone(), running.clone(), most.clone());
            move |_: std::fs::File, _: &AtomicBool, _: &mut dyn FnMut(f64)| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                while !going.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(Length { seconds: 1.0, seekable: true, decoded: 100.0, ..Length::default() })
            }
        };
        // A measuring that only says it ran.
        let noted = |ran: &Arc<AtomicBool>| {
            let ran = ran.clone();
            move |_: std::fs::File, _: &AtomicBool, _: &mut dyn FnMut(f64)| {
                ran.store(true, Ordering::SeqCst);
                Ok(Length { seconds: 1.0, seekable: true, decoded: 100.0, ..Length::default() })
            }
        };
        let calls: Vec<_> = (0..=MEASURINGS_AT_ONCE)
            .map(|i| {
                let (recording, measure) = (opened(&format!("turn{i}.wav"), UNCAPPED_BELOW), held());
                tokio::spawn(async move { length_by(&recording, Instant::now(), measure).await })
            })
            .collect();
        for _ in 0..500 {
            if running.load(Ordering::SeqCst) == MEASURINGS_AT_ONCE {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(running.load(Ordering::SeqCst), MEASURINGS_AT_ONCE);
        // Every turn taken, one more waits its turn: given up (dropped), never measured at all, and no longer under way.
        let (ran, given_up) = (Arc::new(AtomicBool::new(false)), Arc::new(opened("given-up.wav", UNCAPPED_BELOW)));
        let waiting = tokio::spawn({
            let (given_up, measure) = (given_up.clone(), noted(&ran));
            async move { length_by(&given_up, Instant::now(), measure).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        waiting.abort();
        let mut gone = false;
        for _ in 0..200 {
            gone = !under_way(&given_up);
            if gone {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone, "a measuring given up while it waited its turn is still under way");
        // One whose call's time runs out while it waits its turn: said so, and it stops waiting (never left to go on,
        // as a measuring begun is).
        let (late_ran, late) = (Arc::new(AtomicBool::new(false)), opened("late.wav", UNCAPPED_BELOW));
        let at_its_end = Instant::now() - GIVEN_UP + Duration::from_millis(200);
        assert_eq!(length_by(&late, at_its_end, noted(&late_ran)).await.unwrap(), Err(Stopped::WaitingTurn));
        for _ in 0..200 {
            if !under_way(&late) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!under_way(&late), "a measuring whose call's time ran out as it waited its turn still waits");
        // A small file that declares no length, and a voice message however large, wait for no turn: measured at once.
        let (small_ran, small) = (Arc::new(AtomicBool::new(false)), opened("small.webm", 4096));
        let measured = tokio::time::timeout(Duration::from_secs(10), length_by(&small, Instant::now(), noted(&small_ran)));
        assert_eq!(measured.await.expect("measured at once").unwrap().map(|l| l.seconds), Ok(1.0));
        let voice_ran = Arc::new(AtomicBool::new(false));
        let voice = Recording { short: true, ..opened("voice.webm", UNCAPPED_BELOW) };
        let measured = tokio::time::timeout(Duration::from_secs(10), length_by(&voice, Instant::now(), noted(&voice_ran)));
        assert_eq!(measured.await.expect("measured at once").unwrap().map(|l| l.seconds), Ok(1.0));
        // One taken for short that counts more than a short one holds waits for a turn there, before it goes on.
        let (long_ran, long) = (Arc::new(AtomicBool::new(false)), Recording { short: true, ..opened("long.webm", 4096) });
        let counting = tokio::spawn({
            let ran = long_ran.clone();
            let measure = move |_: std::fs::File, _: &AtomicBool, counted: &mut dyn FnMut(f64)| {
                counted(UNCAPPED_UP_TO / 2.0);
                counted(UNCAPPED_UP_TO + 1.0);
                ran.store(true, Ordering::SeqCst);
                Ok(Length { seconds: 1.0, seekable: true, decoded: 100.0, ..Length::default() })
            };
            async move { length_by(&long, Instant::now(), measure).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!long_ran.load(Ordering::SeqCst) && !counting.is_finished(), "it counted on without a turn");
        // As many at once as allowed, never more; the one past them measured once a turn was freed.
        assert_eq!(running.load(Ordering::SeqCst), MEASURINGS_AT_ONCE);
        going.store(true, Ordering::SeqCst);
        assert_eq!(counting.await.unwrap().unwrap().map(|l| l.seconds), Ok(1.0));
        assert!(long_ran.load(Ordering::SeqCst));
        for call in calls {
            assert_eq!(call.await.unwrap().unwrap().map(|l| l.seconds), Ok(1.0));
        }
        assert_eq!(most.load(Ordering::SeqCst), MEASURINGS_AT_ONCE);
        assert!(!ran.load(Ordering::SeqCst), "the measuring given up while it waited its turn ran");
        assert!(!late_ran.load(Ordering::SeqCst), "the measuring whose call's time ran out as it waited its turn ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_call_given_up_stops_its_transcription_at_once() {
        let (state, data, users) = workspace("transcribe-given-up").await;
        // A file of two seconds of sound, as a message's (Bo's to see), which the model hears slowly.
        let id = {
            let conn = state.db.conn().await;
            let id = crate::ids::new();
            conn.execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (?1, ?2, ?3, 'talk.wav', 'audio/wav', 10, 'file', 0)",
                (id, crate::ids::m(1), crate::ids::u(2)),
            )
            .await
            .unwrap();
            id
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
            let id = crate::ids::new();
            conn.execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (?1, ?2, ?3, 'talk.wav', 'audio/wav', 10, 'file', 0)",
                (id, crate::ids::m(1), crate::ids::u(2)),
            )
            .await
            .unwrap();
            id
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
    fn a_file_takes_a_turn_to_be_measured_by_the_length_it_declares_or_else_by_its_size() {
        let dir = std::env::temp_dir().join(format!("polybius-takes-a-turn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8], size: u64| {
            std::fs::write(dir.join(name), bytes).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(dir.join(name)).unwrap();
            file.set_len(size.max(bytes.len() as u64)).unwrap();
            let file = std::fs::File::open(dir.join(name)).unwrap();
            let size = file.metadata().unwrap().len();
            (file, size)
        };
        // Two minutes of sound, past the size alone would allow, declared as such: short, measured at once.
        let short = wav(120.0);
        assert!(short.len() as u64 > UNCAPPED_BELOW);
        let (opened, size) = file("short.wav", &short, 0);
        assert!(!takes_a_turn(&opened, size));
        // Three hours declared (its sound left empty): long, whatever its size.
        let mut long = wav(0.0);
        let data: u32 = 3 * 3600 * 32_000;
        long[4..8].copy_from_slice(&(36 + data).to_le_bytes());
        long[40..44].copy_from_slice(&data.to_le_bytes());
        let (opened, size) = file("long.wav", &long, 44 + u64::from(data));
        assert!(takes_a_turn(&opened, size));
        // Declaring nothing (as a recording made in pieces may): by its size, a few minutes of compressed sound at most.
        let (opened, size) = file("small.webm", b"no length here", 4096);
        assert!(!takes_a_turn(&opened, size));
        let (opened, size) = file("large.webm", b"no length here", UNCAPPED_BELOW);
        assert!(takes_a_turn(&opened, size));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moments_are_read_as_seconds_or_as_a_clock() {
        let read = |value: Value| seconds_in(&json!({ "at": value }), "at");
        assert_eq!(read(json!(90)).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:30")).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:02:30")).unwrap(), Some(3750.0));
        assert_eq!(read(Value::Null).unwrap(), None);
        assert!(read(json!("soon")).is_err() && read(json!(-1)).is_err() && read(json!(true)).is_err());
        // Never a moment no clock reads: not a number, endless, or minutes and seconds of 60 or more.
        for bad in ["nan", "inf", "-inf", "1e400", "1:nan", "1:60", "1:75:00", "0:0:60", "1:2:3:4", "1.5:30", "1:2.5:00", "+5", ".5", "5."] {
            assert!(read(json!(bad)).is_err(), "{bad}");
        }
        assert_eq!(read(json!("90")).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:59.5")).unwrap(), Some(119.5));
        assert_eq!(read(json!("1:00:30.25")).unwrap(), Some(3630.25));
        assert_eq!(length(Some(8.4)), "0:08");
        assert_eq!(length(Some(3750.0)), "1:02:30");
    }
}
