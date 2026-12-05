//! The model in a process of its own, on the processor: the only place voice messages are transcribed.
//!
//! - **Resident**: while transcription is on, a process of its own (`polybius redux-worker`) loads the model (its
//!   ternary weights kept packed, about 120 MB, the rest as 32-bit numbers) and keeps it; each voice message is a line
//!   sent to it, its transcript a line back. One at a time, on two of the processor's cores, at its normal priority:
//!   a voice message comes first, ahead of the builds, tests and trainings that share the processor (all of them at
//!   the lowest), and the model stays loaded whatever they do, held in RAM (`lock_in_ram`: its weights locked, else
//!   read every `KEEP_WARM` while nothing is asked), never swapped out. What it holds in memory is said in the
//!   settings.
//! - **A failure** (the model would not load, or the worker ended) is said in the settings, and the model is loaded
//!   again after `AFTER_FAILURE`; a voice message that cannot be transcribed arrives without a transcript, and its
//!   sender can write one.
//! - **Work given up stops**: when what waits for a transcript goes away while the worker is at it (an agent's call cut
//!   or cancelled, its session ended), the worker is ended at once, so the processor is free and nothing is left
//!   queued behind it, and the model is loaded again straight away for what comes next. A voice message's own
//!   transcription is never given up: it runs in the background until it ends.

use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use polybius_protocol::Standing;
use serde::{Deserialize, Serialize};

use super::{Engine, Heard, Word, boost::Boost};
use crate::AppState;

/// How long a voice message may take.
const LONGEST: Duration = Duration::from_secs(15 * 60);
/// How long the worker may take to load the model.
const LOADING: Duration = Duration::from_secs(3 * 60);
/// How often the worker is looked after: the switch, the process.
const LOOK: Duration = Duration::from_secs(2);
/// How long after a failure the model is loaded again.
const AFTER_FAILURE: Duration = Duration::from_secs(60);
/// How long a voice message waits for the worker (loading) before it arrives without a transcript.
const WAIT: Duration = Duration::from_secs(30 * 60);

/// The worker, while the model is loaded. Its lock is the one voice message at a time (and is held while it loads).
static RESIDENT: tokio::sync::Mutex<Option<Resident>> = tokio::sync::Mutex::const_new(None);
/// Wakes the look after the worker before its time (`LOOK`): a worker ended because its work was given up, to be
/// loaded again at once.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Tells what waits for the model that a worker was just loaded.
static LOADED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Where the worker stands now, seen without waiting for a voice message to end.
#[derive(Default)]
struct Now {
    /// The model loaded: the MiB of memory its process holds, and the process.
    held: Option<(u64, u32)>,
    /// It is loading.
    loading: bool,
    /// The last failure, until the model is loaded again.
    failed: Option<String>,
}

static NOW: Mutex<Now> = Mutex::new(Now { held: None, loading: false, failed: None });

fn now() -> std::sync::MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the worker stands now (transcription being on, the model downloaded).
pub fn standing() -> Standing {
    let now = now();
    match (&now.held, now.loading, &now.failed) {
        // (As it holds it now: the work of a voice message takes some more, for a while.)
        (Some((held, pid)), _, _) => Standing::Ready { held: held_by(*pid).unwrap_or(*held) },
        (None, _, Some(problem)) if !now.loading => Standing::Failed { problem: problem.clone() },
        // (Loading, or between two looks.)
        _ => Standing::Loading,
    }
}

/// The MiB of memory the process `pid` holds (its resident set), if it runs.
fn held_by(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb: u64 = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb / 1024)
}

/// The worker: the model loaded, waiting for voice messages.
struct Resident {
    /// (Ended with it: `kill_on_drop`.)
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    /// The socket the recordings the server opened are handed over by (`pass`), its other end the worker's.
    files: std::os::fd::OwnedFd,
    /// The number of the last recording handed over (see `Ask::passed`).
    passed: u64,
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

/// What the worker is asked: the recording at `audio` (or `file`), from `from` seconds to `to` (its end if none), with
/// the hints.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ask {
    /// Where the recording is; or, with `file`, what it is called (said in the server's log, never opened).
    pub audio: String,
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: Option<f64>,
    /// The admins' hints, weighed in as it is decoded (see `boost`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    /// The recording as the server opened it, handed to the worker over its socket (see `pass`): what the worker reads,
    /// whatever is at its path by then, with no need to reach this process's files.
    #[serde(skip)]
    pub file: Option<std::sync::Arc<std::fs::File>>,
    /// The worker receives the recording over its socket, sent before this line (`file`) with this number, which it
    /// checks: the file it reads is the one this line asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<u64>,
    /// Whether to decode it from its start, never seeking in it: it is known not to be sought in (see
    /// `super::decode_opened`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_start: bool,
}

/// What the worker answers: first that the model is loaded (`ready`), then what each recording says (its words with
/// their times, and the stretch heard, from the recording's start), or what went wrong.
#[derive(Default, Serialize, Deserialize)]
struct Answer {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    heard: Heard,
    /// How long decoding the recording took, in seconds (all before the part too, when it was decoded from its start).
    #[serde(default, skip_serializing_if = "is_zero")]
    decoding: f64,
    /// How the part was reached (see `super::decode_opened`).
    #[serde(default, skip_serializing_if = "Reached::is_near")]
    reached: Reached,
    /// What it says of the part before its answer, on a line of its own (see `Progress`): this line is not the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<Progress>,
    #[serde(default)]
    problem: Option<String>,
}

fn is_zero(seconds: &f64) -> bool {
    *seconds == 0.0
}

/// What the worker heard of a part (see `Held::ask`), and how: how long it took from asking to its answer (never the
/// wait for it before), how much of that was decoding the recording, and how the part was reached.
#[derive(Debug, Default)]
pub struct Part {
    pub heard: Heard,
    pub took: Duration,
    pub decoding: Duration,
    pub reached: Reached,
}

/// What the worker says of a part before it answers, so that who asked learns it even if the part is given up before
/// the answer: how it is reaching a part far into the recording as it goes (`decoding` none: under way): seeking, before
/// the seek; sought, as soon as the seek returned; fallen back to decoding from the start, as soon as it did. Then, once
/// decoded (near the recording's start too), how long decoding took, in seconds (all before the part too, when it fell
/// back). Nothing said yet: the worker has not begun the part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub reached: Reached,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoding: Option<f64>,
}

/// Where what the worker says of a part before its answer is kept, the latest said (see `Held::ask`): read by who
/// asked, even once the part was given up.
pub type Told = std::sync::Arc<Mutex<Option<Progress>>>;

/// How a part of a recording was reached (see `super::decode_opened`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reached {
    /// Decoded from the recording's start, the part being near it (within `super::SEEK_PAST`): no seek tried.
    #[default]
    Near,
    /// Sought: the recording can be sought in, there at least.
    Sought,
    /// Being sought: the seek has not returned yet (only said before the answer: see `Progress`).
    Seeking,
    /// Decoded from the recording's start, the seek having failed: it cannot be sought in, there at least.
    FellBack,
}

impl Reached {
    fn is_near(&self) -> bool {
        *self == Reached::Near
    }
}

/// Starts looking after the worker: the model is loaded, and stays so while it may.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            follow(&state).await;
            next_look().await;
        }
    });
}

/// Waits for the next look after the worker: `LOOK`, or sooner when a worker was ended for work given up (`WAKE`).
async fn next_look() {
    tokio::select! {
        () = tokio::time::sleep(LOOK) => {}
        () = WAKE.notified() => {}
    }
}

/// When the model was last let go of after a failure (it is not loaded again before `AFTER_FAILURE`).
static FAILED_AT: Mutex<Option<tokio::time::Instant>> = Mutex::new(None);

/// One look after the worker: it ends if transcription is off, and starts otherwise (the model's files downloaded
/// first).
pub async fn follow(state: &AppState) {
    let wanted = !super::by_command() && super::switched_on(state).await;
    if !wanted {
        release("transcription is off");
        now().failed = None;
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
    // (Each file is checked as it is loaded: one that is not the model's, as its revision has it, is removed and fetched
    // again.)
    if !super::intact(&models).await {
        drop(resident);
        super::download_soon(models);
        return;
    }
    load_into(&mut resident, &super::folder(&models)).await;
}

/// Loads the model in `dir` into a worker of its own, kept in `resident` (its lock held).
async fn load_into(resident: &mut Option<Resident>, dir: &Path) {
    now().loading = true;
    let loaded = spawn(dir).await;
    now().loading = false;
    match loaded {
        Ok(loaded) => {
            let pid = loaded.child.id().unwrap_or_default();
            let held = held_by(pid).unwrap_or_default();
            tracing::info!("The speech-to-text model is loaded, holding {held} MiB of memory");
            *resident = Some(loaded);
            let mut now = now();
            now.held = Some((held, pid));
            now.failed = None;
        }
        Err(problem) => {
            tracing::warn!("The speech-to-text model could not be loaded: {problem}");
            failed(format!("it could not be loaded: {problem}"));
        }
    }
    LOADED.notify_waiters();
}

/// Whether `AFTER_FAILURE` has passed since the last failure (of a load, or a download), if there was one.
fn may_try_again() -> bool {
    FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner).is_none_or(|at| at.elapsed() >= AFTER_FAILURE)
}

/// Records that the download failed: it is tried again after `AFTER_FAILURE`.
pub fn download_failed() {
    *FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokio::time::Instant::now());
}

/// Records a failure: the model is not loaded, and is loaded again after `AFTER_FAILURE`.
fn failed(problem: String) {
    let mut now = now();
    now.held = None;
    now.failed = Some(problem);
    *FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokio::time::Instant::now());
}

/// Ends the worker at once, if one runs (even in the middle of a voice message, which then waits for it to come back),
/// and says why.
fn release(why: &str) {
    if let Some((_, pid)) = now().held.take() {
        tracing::info!("The speech-to-text model is let go of: {why}");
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

/// When a voice message that starts waiting for the model now stops waiting for it (`WAIT` from now).
pub fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + WAIT
}

/// Transcribes what `ask` names, waiting for the model (behind what it hears now, and for it to load if it is not
/// loaded), while transcription stays on, until `until` at most: a deadline passed still takes the model if it is free.
/// A worker that fails on it is loaded again, and asked again, within that time. Dropped while the worker is at it
/// (what waits for it went away), the worker is ended at once and loaded again (see `Asking`).
pub async fn transcribe(state: &AppState, ask: &Ask, until: tokio::time::Instant) -> Result<Heard, String> {
    loop {
        if let Ok(heard) = hold(state, until, false).await?.ask(ask, &Told::default()).await {
            return heard.map(|part| part.heard);
        }
    }
}

/// The worker, held (its lock, the model loaded: see `hold`) for one recording (`Held::ask`); let go of unasked when
/// dropped first (what held it found there was no time left to hear anything).
pub struct Held(Asking);

/// Waits for the worker (behind what it hears now, and for it to load if it is not loaded), while transcription stays
/// on, until `until` at most (a deadline passed still takes it if it is free), and holds it. If `failure_said`, a
/// model that failed (to load, or as it heard) is said at once, rather than waited for until it is loaded again (an
/// agent's call says it; a voice message waits).
pub async fn hold(state: &AppState, until: tokio::time::Instant, failure_said: bool) -> Result<Held, String> {
    const LATE: &str = "the model was not ready in time: busy, or not loaded";
    loop {
        // (Told of the next load from now on, so none is missed between the look and the wait.)
        let loaded = LOADED.notified();
        {
            let Ok(resident) = tokio::time::timeout_at(until, RESIDENT.lock()).await else { return Err(LATE.into()) };
            #[cfg(test)]
            if !tests::serves(state) {
                // (Another test's stand-in is loaded: to this workspace, the model is not, and a test waiting for it
                // fails rather than hangs.)
                drop(resident);
                tokio::time::sleep_until(until.min(tokio::time::Instant::now() + tests::OTHERS_WAIT)).await;
                return Err(LATE.into());
            }
            if resident.is_some() {
                return Ok(Held(Asking { resident: Some(resident), settled: true }));
            }
        }
        if !super::on(state).await {
            return Err("transcription is off".into());
        }
        if failure_said && let Standing::Failed { problem } = super::standing(state).await {
            return Err(format!("the model is not loaded: {problem}"));
        }
        let now = tokio::time::Instant::now();
        if now >= until {
            return Err(LATE.into());
        }
        tokio::select! {
            () = tokio::time::sleep_until(until.min(now + Duration::from_secs(1))) => {}
            () = loaded => {}
        }
    }
}

impl Held {
    /// Asks the worker held for what `ask` names: what it heard, with how long it took (from asking to its answer,
    /// never the wait for it before: a voice message heard first, the model loading), or the problem it had with the
    /// recording; or, as the outer error, what went wrong with the worker itself (it is ended, and loaded again).
    /// Dropped while the worker is at it, the worker is ended at once (see `Asking`); what it said of the part before
    /// its answer is in `told` all the same (see `Progress`).
    pub async fn ask(mut self, ask: &Ask, told: &Told) -> Result<Result<Part, String>, String> {
        self.0.settled = false;
        let Some(worker) = self.0.worker() else {
            self.0.settled = true;
            return Err("it is not loaded".into());
        };
        let hearing = tokio::time::Instant::now();
        let answered = ask_worker(worker, ask, told).await;
        self.0.settled = true;
        match answered {
            Ok(Ok(part)) => Ok(Ok(Part { took: hearing.elapsed(), ..part })),
            // (The worker is well: the recording was not.)
            Ok(Err(problem)) => Ok(Err(problem)),
            Err(problem) => {
                end(self.0.take());
                // (Unless the switch ended it, which said why.)
                if now().held.is_some() {
                    tracing::warn!("Transcription failed: {problem}");
                    failed(format!("it failed: {problem}"));
                }
                Err(format!("it failed: {problem}"))
            }
        }
    }
}

/// The worker's lock, held while it is asked for a transcript: let go of before its answer came (the future that asked
/// dropped: an agent's call cut or cancelled, its session ended), the worker is still at work no one waits for, and
/// would answer it to the next who asks. It is ended at once (the processor is free), its lock let go of, and the
/// model loaded again straight away (`WAKE`).
struct Asking {
    resident: Option<tokio::sync::MutexGuard<'static, Option<Resident>>>,
    /// The worker answered (or failed): nothing to stop.
    settled: bool,
}

impl Asking {
    fn worker(&mut self) -> Option<&mut Resident> {
        self.resident.as_mut().and_then(|r| r.as_mut())
    }

    fn take(&mut self) -> Option<Resident> {
        self.resident.as_mut().and_then(|r| r.take())
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let Some(mut worker) = self.take() else { return };
        tracing::info!("A transcription was given up while the model was at it: its worker is ended, and loaded again");
        // (At once, without waiting: the signal is sent here, the process reaped in the background.)
        let _ = worker.child.start_kill();
        now().held = None;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = worker.child.wait().await;
            });
        }
        // (The lock let go of before the look is woken, so it finds the worker gone and loads it again.)
        self.resident = None;
        WAKE.notify_one();
    }
}

/// The subcommand a worker runs as (`polybius redux-worker <folder>`).
pub const WORKER: &str = "redux-worker";

/// Starts a worker, and waits for the model to be loaded.
async fn spawn(dir: &Path) -> Result<Resident, String> {
    use std::os::fd::AsRawFd;
    let mut command = worker_command(dir)?;
    // (The socket the recordings are handed over by: its end the worker's, as its descriptor `WORKER_FILES` across its
    // start; ours never waits, so a worker that stopped reading it never holds the server up.)
    let (files, theirs) = socket_pair().map_err(|e| e.to_string())?;
    // (Never one of the worker's input and outputs, which are put in place before it is moved to `WORKER_FILES`.)
    let theirs = past_stdio(theirs).map_err(|e| e.to_string())?;
    // SAFETY: a plain `fcntl` on a descriptor this process owns (`files`), which takes no pointer.
    if unsafe { libc::fcntl(files.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let fd = theirs.as_raw_fd();
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env(FILES, WORKER_FILES.to_string())
        .kill_on_drop(true);
    // SAFETY: run in the child between its fork and its start (its input and outputs already in place), it only puts
    // the socket's end at `WORKER_FILES`, open across the start, by `dup2` (or `fcntl`, when it is there already: `dup2`
    // onto itself would leave it to close), both safe to call there.
    unsafe {
        command.pre_exec(move || {
            let kept = if fd == WORKER_FILES {
                libc::fcntl(fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, WORKER_FILES)
            };
            if kept == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    drop(theirs);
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
    };
    // (What it says from now on goes to the server's log.)
    tokio::spawn(async move {
        while let Ok(Some(line)) = errors.next_line().await {
            tracing::warn!("redux-worker: {line}");
        }
    });
    Ok(Resident { child, input, output, files, passed: 0 })
}

/// The command a worker runs: this very program, as `redux-worker`, on the model's folder (in a test, its stand-in,
/// when one is set: see `tests::StandIn`).
fn worker_command(dir: &Path) -> Result<tokio::process::Command, String> {
    #[cfg(test)]
    if let Some(script) = tests::STAND_IN.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        let mut command = tokio::process::Command::new("sh");
        command.arg("-c").arg(script);
        return Ok(command);
    }
    let mut command = tokio::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.arg(WORKER).arg(dir);
    Ok(command)
}

/// Asks the worker, and reads its answer: the transcript, or the problem it had with the recording; or what went wrong
/// with the worker itself (it stopped, or did not answer).
async fn ask_worker(worker: &mut Resident, ask: &Ask, told: &Told) -> Result<Result<Part, String>, String> {
    use tokio::io::AsyncWriteExt;
    // (The recording first, numbered, then the line that says it was sent, with its number.)
    let passed = match &ask.file {
        Some(file) => {
            worker.passed += 1;
            pass(&worker.files, file, worker.passed).map_err(|e| format!("it stopped ({e})"))?;
            Some(worker.passed)
        }
        None => None,
    };
    let mut line = serde_json::to_string(&Ask { passed, ..ask.clone() }).map_err(|e| e.to_string())?;
    line.push('\n');
    worker.input.write_all(line.as_bytes()).await.map_err(|e| format!("it stopped ({e})"))?;
    worker.input.flush().await.map_err(|e| format!("it stopped ({e})"))?;
    // (What it says of the part before its answer kept in `told`, as it comes; then its answer.)
    let deadline = tokio::time::Instant::now() + LONGEST;
    loop {
        let line = tokio::time::timeout_at(deadline, worker.output.next_line())
            .await
            .map_err(|_| format!("no answer after {} minutes", LONGEST.as_secs() / 60))?
            .map_err(|e| e.to_string())?
            .ok_or("it stopped")?;
        match progress_of(&line) {
            Some(progress) => *told.lock().unwrap_or_else(PoisonError::into_inner) = Some(progress),
            None => return part_of(&line),
        }
    }
}

/// What the worker's `line` says of a part before its answer, if that is what it says.
fn progress_of(line: &str) -> Option<Progress> {
    serde_json::from_str::<Answer>(line).ok()?.progress
}

/// What the worker's answer `line` says of a part (its time from asking left to the caller to set): what it heard and
/// how, or the problem it had with the recording; or that the line is no answer.
fn part_of(line: &str) -> Result<Result<Part, String>, String> {
    let answer: Answer = serde_json::from_str(line).map_err(|e| format!("its answer: {e}"))?;
    Ok(match answer.problem {
        Some(problem) => Err(problem),
        None => Ok(Part {
            heard: answer.heard,
            took: Duration::ZERO,
            decoding: Duration::try_from_secs_f64(answer.decoding).unwrap_or_default(),
            reached: answer.reached,
        }),
    })
}

/// `polybius redux-worker <folder>`: loads the model in `folder`, at the server's own priority, holds it in memory
/// (`lock_in_ram`), says it is ready (`{"ready":true}`), then transcribes what each line of its input asks (`Ask`, JSON),
/// answering each on a line of its output, until its input ends.
pub fn worker(args: &[String]) -> mabe::Result<()> {
    use std::io::{BufRead, Write};
    use std::sync::mpsc::RecvTimeoutError;
    let say = |answer: &Answer| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(answer).unwrap_or_default());
        let _ = out.flush();
    };
    let loaded = (|| {
        let [dir] = args else {
            return Err("Usage: polybius redux-worker FOLDER".to_owned());
        };
        let engine = Engine::load(Path::new(dir)).map_err(|e| e.to_string())?;
        // (So the first voice message does not wait for what a first run sets up.)
        engine.transcribe(&vec![0.0; 16_000], &Boost::default()).map_err(|e| e.to_string())?;
        Ok(engine)
    })();
    let (engine, locked) = match loaded {
        Ok(engine) => {
            let locked = lock_in_ram(&engine);
            say(&Answer { ready: true, ..Answer::default() });
            if let Err(e) = &locked {
                eprintln!(
                    "The speech-to-text model could not be locked in memory ({e}; the service may lock too little, its \
                     LimitMEMLOCK): its weights are read every {} s instead while nothing is asked, so that they stay in RAM",
                    KEEP_WARM.as_secs()
                );
            }
            (engine, locked.is_ok())
        }
        Err(problem) => {
            say(&Answer { problem: Some(problem.clone()), ..Answer::default() });
            mabe::bail!("{problem}")
        }
    };
    // (The hints made ready once, until they change.)
    let mut hints: (Vec<String>, Boost) = (Vec::new(), Boost::default());
    // (The socket the server hands recordings over by, named by the server as it started this process.)
    let files = std::env::var(FILES).ok().and_then(|fd| fd.parse::<std::os::fd::RawFd>().ok()).map(|fd| {
        use std::os::fd::FromRawFd;
        // SAFETY: the descriptor the server put there for this process alone, as it started it; nothing else here
        // owns it.
        unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }
    });
    // (Its input read apart, so that a while with nothing asked keeps the model in use when it is not locked.)
    let (lines, asked) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        // (Locked, it waits for the next line; not locked, it reads its weights again after each `KEEP_WARM` with
        // nothing asked, so that none of them is swapped out.)
        let next = if locked { asked.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { asked.recv_timeout(KEEP_WARM) };
        let line = match next {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                engine.touch();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let answer = match serde_json::from_str::<Ask>(&line).map_err(|e| e.to_string()).and_then(|ask| {
            if ask.hints != hints.0 {
                hints = (ask.hints.clone(), engine.boost(&ask.hints));
            }
            let file = match (ask.passed, &files) {
                (None, _) => None,
                (Some(number), Some(files)) => Some(received(files, number)?),
                (Some(_), None) => return Err("The recording did not come (no socket).".into()),
            };
            heard(&engine, &ask, file.as_ref(), &hints.1, &mut |progress| {
                say(&Answer { progress: Some(progress), ..Answer::default() });
            })
        }) {
                Ok((heard, decoding, reached)) => Answer { heard, decoding, reached, ..Answer::default() },
                Err(problem) => Answer { problem: Some(problem), ..Answer::default() },
            };
        say(&answer);
    }
    Ok(())
}

/// How long the worker waits with nothing asked before it reads its weights again (`Redux::touch`), when it could not
/// lock them in memory (`lock_in_ram`).
const KEEP_WARM: Duration = Duration::from_secs(60);

/// Holds the model's weights in RAM: locked (`Redux::lock`), so that the system never swaps them out however long no
/// voice message comes (it did, within half an hour, with gigabytes free); its weights alone, buffer by buffer, never
/// the rest of the process (what a recording takes is freed as it goes). The service lets every process lock a little
/// (`LimitMEMLOCK`'s first figure, a system's default) and raise that to its second, bounded: the worker does, alone,
/// and every process Polybius starts for others (the agents' sessions and jobs, their browser, the terminals) is held
/// to the little (`lock_little`). Where it may not lock that much, nothing is locked, and the worker reads its weights
/// again while idle instead (`KEEP_WARM`). Answers how many bytes it locked.
fn lock_in_ram(engine: &Engine) -> std::io::Result<usize> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `getrlimit` and `setrlimit` read and write the one `rlimit` given, on this process alone.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) == 0 && limit.rlim_cur < limit.rlim_max {
            limit.rlim_cur = limit.rlim_max;
            libc::setrlimit(libc::RLIMIT_MEMLOCK, &limit);
        }
    }
    engine.lock()
}

/// What a process Polybius starts for others may lock in memory: a system's default (8 MiB), hard limit included.
const LITTLE: libc::rlim_t = 8 << 20;

/// Holds this process, and all it starts, to locking little memory (`LITTLE`, soft and hard: a hard limit lowered is
/// never raised again), whatever the service allows the transcription worker: called at the start of what runs others'
/// work (the session keeper), or between a fork and its start (`hold_to_little`). Only system calls, safe there.
pub(crate) fn lock_little() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `getrlimit` and `setrlimit` read and write the one `rlimit` given, on this process alone.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) == 0 && limit.rlim_max > LITTLE {
            limit.rlim_max = LITTLE;
            limit.rlim_cur = limit.rlim_cur.min(LITTLE);
            libc::setrlimit(libc::RLIMIT_MEMLOCK, &limit);
        }
    }
}

/// `command` started held to locking little memory (`lock_little`).
pub(crate) fn hold_to_little(command: &mut tokio::process::Command) {
    // SAFETY: run between the child's fork and its start, `lock_little` makes only system calls safe there.
    unsafe {
        command.pre_exec(|| {
            lock_little();
            Ok(())
        });
    }
}

/// What `ask` names (`file`, when it was handed over), its loudness levelled (`level`), transcribed by `engine` with
/// its hints made ready (`boost`): its words' times, and the stretch heard, from the recording's start; with how long
/// decoding it took, in seconds, and how the part was reached (see `Answer`). Before it is transcribed, a part far
/// into the recording is told of to `tell` (see `Progress`) as it is reached (before its seek, as soon as the seek
/// returns, as soon as it falls back to decoding from the start), and any part once decoded, near the start too:
/// a part of which nothing was told was not begun.
fn heard(
    engine: &Engine,
    ask: &Ask,
    file: Option<&std::fs::File>,
    boost: &Boost,
    tell: &mut dyn FnMut(Progress),
) -> Result<(Heard, f64, Reached), String> {
    let decoding = std::time::Instant::now();
    let (mut audio, reached) = match file {
        Some(file) => {
            let reaching = &mut |reached| tell(Progress { reached, decoding: None });
            super::decode_file(file, ask.from, ask.to, ask.from_start, reaching)?
        }
        None => super::decode(Path::new(&ask.audio), ask.from, ask.to)?,
    };
    let decoding = decoding.elapsed().as_secs_f64();
    tell(Progress { reached, decoding: Some(decoding) });
    super::level::level(&mut audio);
    let mut heard = engine.transcribe(&audio, boost).map_err(|e| e.to_string())?;
    for Word { from, to, .. } in &mut heard.words {
        *from += ask.from;
        *to += ask.from;
    }
    heard.from += ask.from;
    heard.to += ask.from;
    Ok((heard, decoding, reached))
}

/// The environment variable naming the worker's end of the socket recordings are handed over by (see `pass`).
const FILES: &str = "POLYBIUS_WORKER_FILES";

/// Where the worker's end of that socket is, in the worker: the first descriptor past its input and outputs.
const WORKER_FILES: std::os::fd::RawFd = 3;

/// `fd` itself, or, when it is one of the standard input and outputs' numbers (0 to 2, one of them closed in this
/// process), a copy of it past them (see `at_least`).
fn past_stdio(fd: std::os::fd::OwnedFd) -> std::io::Result<std::os::fd::OwnedFd> {
    at_least(fd, libc::STDERR_FILENO + 1)
}

/// `fd` itself when its number is `least` or more; else a copy of it numbered `least` or more (closed across a
/// program's start, as `fd` was), `fd` closed.
fn at_least(fd: std::os::fd::OwnedFd, least: std::os::fd::RawFd) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    if fd.as_raw_fd() >= least {
        return Ok(fd);
    }
    // SAFETY: a plain `fcntl` on a descriptor this process owns, which takes no pointer; the copy it answers is owned
    // once.
    unsafe {
        let copy = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, least);
        if copy == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(std::os::fd::OwnedFd::from_raw_fd(copy))
    }
}

/// Two connected sockets to hand recordings over by (see `pass`): each handed over as a record of its own
/// (`SOCK_SEQPACKET`), its number and its file together; both closed across a program's start.
pub(crate) fn socket_pair() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::FromRawFd;
    let mut fds = [0; 2];
    // SAFETY: `socketpair` writes two descriptors into `fds`, which outlives the call; each is then owned once.
    unsafe {
        if libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((std::os::fd::OwnedFd::from_raw_fd(fds[0]), std::os::fd::OwnedFd::from_raw_fd(fds[1])))
    }
}

/// Hands `file` over `socket` to the process at its other end (as `SCM_RIGHTS`), numbered `number` (the record's
/// eight bytes, which the line asking for it names: see `Ask::passed`): the very file opened here, which that process
/// reads without opening anything (see `receive`).
pub(crate) fn pass(socket: &std::os::fd::OwnedFd, file: &std::fs::File, number: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    pass_all(socket, &[file.as_raw_fd()], number)
}

/// The same, of the descriptors `fds` together (two at most): one, but in a test.
fn pass_all(socket: &std::os::fd::OwnedFd, fds: &[std::os::fd::RawFd], number: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    assert!(!fds.is_empty() && fds.len() <= 2);
    let mut bytes = number.to_le_bytes();
    let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
    // (Aligned as a control message's header is: room for two descriptors'.)
    let mut control = [0_u64; 4];
    #[allow(clippy::cast_possible_truncation)]
    let size = size_of_val(fds) as u32;
    loop {
        // SAFETY: `msghdr` is plain data, all zeroes a valid empty one; its pointers are set to `iov` and `control`,
        // which outlive the call, and its control message is written within `control` (`CMSG_SPACE` of two
        // descriptors is no more than its 32 bytes), where `CMSG_FIRSTHDR` places it.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size) as _;
            debug_assert!(message.msg_controllen <= size_of_val(&control));
            let header = libc::CMSG_FIRSTHDR(&raw const message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size) as _;
            for (i, fd) in fds.iter().enumerate() {
                std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<libc::c_int>().add(i), *fd);
            }
            libc::sendmsg(socket.as_raw_fd(), &raw const message, libc::MSG_NOSIGNAL)
        };
        if sent >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Receives the next file handed over `socket` (see `pass`), waiting for it, with its number.
pub(crate) fn receive(socket: &std::os::fd::OwnedFd) -> std::io::Result<(std::fs::File, u64)> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut bytes = [0_u8; 8];
    let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
    let mut control = [0_u64; 4];
    loop {
        // SAFETY: as in `pass`: the message's pointers are to `iov` and `control`, which outlive the call; the control
        // message read is the kernel's, checked to be one descriptor's before its data is read, unaligned, and owned
        // once.
        unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = size_of_val(&control) as _;
            let received = libc::recvmsg(socket.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC);
            if received < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            // (Every descriptor that came is owned, so that any but the one expected is closed.)
            let (mut fds, mut one) = (Vec::new(), true);
            let mut header = libc::CMSG_FIRSTHDR(&raw const message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                    let length = (*header).cmsg_len as usize;
                    let count = length.saturating_sub(libc::CMSG_LEN(0) as usize) / size_of::<libc::c_int>();
                    for i in 0..count {
                        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<libc::c_int>().add(i));
                        fds.push(std::os::fd::OwnedFd::from_raw_fd(fd));
                    }
                    one &= length == libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as usize;
                }
                header = libc::CMSG_NXTHDR(&raw const message, header);
            }
            return match fds.pop() {
                _ if received == 0 => Err(std::io::Error::other("the server is gone")),
                Some(fd) if one
                    && fds.is_empty()
                    && usize::try_from(received) == Ok(bytes.len())
                    && message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0 =>
                {
                    Ok((std::fs::File::from(fd), u64::from_le_bytes(bytes)))
                }
                _ => Err(std::io::Error::other("no file came")),
            };
        }
    }
}

/// The file handed over `socket` numbered `number` (see `pass`): any handed over before it, for a line never read,
/// let go of; one numbered past it is not the one asked for.
fn received(socket: &std::os::fd::OwnedFd, number: u64) -> Result<std::fs::File, String> {
    loop {
        match receive(socket) {
            Ok((file, came)) if came == number => return Ok(file),
            Ok((_, came)) if came < number => {}
            Ok(_) => return Err("The recording that came is not the one asked for.".into()),
            Err(e) => return Err(format!("The recording did not come ({e}).")),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The stand-in's script, while a test runs one in the model's place (see `worker_command`).
    pub(super) static STAND_IN: Mutex<Option<String>> = Mutex::new(None);
    /// The workspace (its files' folder) of the test running the stand-in: the only one it serves, so that the
    /// transcriptions of other tests running meanwhile (a voice message sent, say) never take it.
    static SERVED: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

    /// Whether the worker serves the workspace of `state`: always, but while a test's stand-in serves its own.
    pub(super) fn serves(state: &AppState) -> bool {
        SERVED.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_none_or(|served| *served == state.layout.files())
    }
    /// How long a test waits for the model while another test's stand-in holds it, before it fails.
    pub(super) const OTHERS_WAIT: Duration = Duration::from_secs(60);
    #[test]
    fn a_recording_handed_over_is_the_one_its_line_names() {
        use std::os::fd::AsRawFd;
        let dir = std::env::temp_dir().join(format!("polybius-handed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            std::fs::write(dir.join(name), name).unwrap();
            std::fs::File::open(dir.join(name)).unwrap()
        };
        let read = |mut file: std::fs::File| {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut file, &mut text).unwrap();
            text
        };
        let (ours, theirs) = socket_pair().unwrap();
        // One handed over for a line the worker never read (it could not be): let go of, and the next one read.
        pass(&ours, &file("first"), 1).unwrap();
        pass(&ours, &file("second"), 2).unwrap();
        assert_eq!(read(received(&theirs, 2).unwrap()), "second");
        // One numbered past the line's is never taken for its recording.
        pass(&ours, &file("fourth"), 4).unwrap();
        assert!(received(&theirs, 3).unwrap_err().contains("not the one asked for"));
        // Two files at once are not a recording: both let go of, and the next one read.
        let (fifth, sixth) = (file("fifth"), file("sixth"));
        pass_all(&ours, &[fifth.as_raw_fd(), sixth.as_raw_fd()], 5).unwrap();
        assert!(receive(&theirs).unwrap_err().to_string().contains("no file came"));
        pass(&ours, &file("seventh"), 7).unwrap();
        assert_eq!(read(received(&theirs, 7).unwrap()), "seventh");
        // A socket's end past the standard numbers is kept as it is; one below the least number asked is moved to a
        // copy at that number or past it, closed across a program's start, that still holds the socket.
        let (_, end) = socket_pair().unwrap();
        let number = end.as_raw_fd();
        assert_eq!(past_stdio(end).unwrap().as_raw_fd(), number);
        let (here, there) = socket_pair().unwrap();
        let least = there.as_raw_fd() + 64;
        let moved = at_least(there, least).unwrap();
        assert!(moved.as_raw_fd() >= least, "{} < {least}", moved.as_raw_fd());
        // SAFETY: a plain `fcntl` on a descriptor this test owns, which takes no pointer.
        let flags = unsafe { libc::fcntl(moved.as_raw_fd(), libc::F_GETFD) };
        assert!(flags != -1 && flags & libc::FD_CLOEXEC != 0, "{flags}");
        pass(&here, &file("eighth"), 8).unwrap();
        assert_eq!(read(received(&moved, 8).unwrap()), "eighth");
        // The server gone, it says so rather than wait.
        drop(ours);
        assert!(received(&theirs, 5).unwrap_err().contains("did not come"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_worker_s_answer_says_how_its_part_was_reached() {
        // What the worker says of a part decoded from the start of a recording that could not be sought in, read back
        // as the server reads it.
        let heard = Heard { words: Vec::new(), speech: 1.5, from: 60.0, to: 80.0 };
        let line = serde_json::to_string(&Answer { heard, decoding: 2.5, reached: Reached::FellBack, ..Answer::default() })
            .unwrap();
        assert!(line.contains(r#""reached":"fell_back""#) && line.contains(r#""decoding":2.5"#), "{line}");
        let part = part_of(&line).unwrap().unwrap();
        assert_eq!((part.decoding, part.reached, part.heard.to), (Duration::from_millis(2500), Reached::FellBack, 80.0));
        // Sought: said so.
        let line = serde_json::to_string(&Answer { reached: Reached::Sought, ..Answer::default() }).unwrap();
        assert_eq!(part_of(&line).unwrap().unwrap().reached, Reached::Sought);
        // Near the start, or a worker that says nothing of it: near, nothing decoded to count.
        let line = serde_json::to_string(&Answer::default()).unwrap();
        assert!(!line.contains("reached") && !line.contains("decoding"), "{line}");
        let part = part_of(r#"{"heard":{"words":[],"speech":0.0}}"#).unwrap().unwrap();
        assert_eq!((part.decoding, part.reached), (Duration::ZERO, Reached::Near));
        // A problem with the recording is its own; a line that is no answer, the worker's.
        assert_eq!(part_of(r#"{"problem":"it broke"}"#).unwrap().unwrap_err(), "it broke");
        assert!(part_of("not an answer").is_err());
        // What it says of a part before its answer is told apart from the answer.
        let told = Progress { reached: Reached::FellBack, decoding: Some(1.5) };
        let line = serde_json::to_string(&Answer { progress: Some(told), ..Answer::default() }).unwrap();
        assert_eq!(progress_of(&line), Some(told));
        assert_eq!(progress_of(r#"{"progress":{"reached":"fell_back"}}"#), Some(Progress { reached: Reached::FellBack, decoding: None }));
        for reached in [Reached::Seeking, Reached::Sought] {
            let line = serde_json::to_string(&Answer { progress: Some(Progress { reached, decoding: None }), ..Answer::default() });
            assert_eq!(progress_of(&line.unwrap()), Some(Progress { reached, decoding: None }));
        }
        assert_eq!(progress_of(r#"{"progress":{"reached":"seeking"}}"#).map(|told| told.reached), Some(Reached::Seeking));
        assert_eq!(progress_of(r#"{"heard":{"words":[],"speech":0.0},"reached":"sought"}"#), None);
    }

    /// One test at a time runs a stand-in: the worker is the server's one.
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A stand-in for the model's process, run as the worker: a script that says it is ready, then answers each
    /// recording it is asked with `heard` (a `Heard`, as JSON), after `slow` seconds when what it is asked matches
    /// `when` (a shell pattern: `*slow*`, a recording whose path says so; `*`, all); with `run_saying`, it first says
    /// a line of its own at once (what the worker says of a part before its answer: see `Progress`). Loaded again as
    /// `start` would (at once, when its work is given up); ended when dropped. It serves only the workspace of `state`.
    pub(crate) struct StandIn {
        _turn: tokio::sync::MutexGuard<'static, ()>,
        looking: tokio::task::JoinHandle<()>,
    }

    impl StandIn {
        pub(crate) async fn run(state: &AppState, heard: &str, slow: u32, when: &str) -> StandIn {
            StandIn::run_saying(state, None, heard, slow, when).await
        }

        pub(crate) async fn run_saying(state: &AppState, first: Option<&str>, heard: &str, slow: u32, when: &str) -> StandIn {
            let turn = TURN.lock().await;
            *SERVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(state.layout.files());
            let first = first.map(|line| format!("echo '{line}'; ")).unwrap_or_default();
            let script = format!(
                "echo '{{\"ready\":true}}'; while read -r line; do {first}case \"$line\" in {when}) sleep {slow};; esac; \
                 echo '{{\"heard\":{heard}}}'; done"
            );
            *STAND_IN.lock().unwrap_or_else(PoisonError::into_inner) = Some(script);
            let dir = Path::new("/nowhere");
            load_into(&mut *RESIDENT.lock().await, dir).await;
            assert!(StandIn::pid().is_some(), "the stand-in is loaded");
            let looking = tokio::spawn(async move {
                loop {
                    next_look().await;
                    if let Ok(mut resident) = RESIDENT.try_lock()
                        && resident.is_none()
                    {
                        load_into(&mut resident, dir).await;
                    }
                }
            });
            StandIn { _turn: turn, looking }
        }

        /// The stand-in's process, while one is loaded.
        pub(crate) fn pid() -> Option<u32> {
            now().held.map(|(_, pid)| pid)
        }

        /// Whether the process `pid` runs (not ended, nor ended and not yet reaped).
        pub(crate) fn running(pid: u32) -> bool {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.trim_start().chars().next()))
                .is_some_and(|state| !matches!(state, 'Z' | 'X'))
        }

        /// Waits (ten seconds at most, for a loaded machine) for the stand-in `pid` to be at work on something slow
        /// (waiting, as its `sleep`): whether it was. It is only while something holds the worker and asked it.
        pub(crate) async fn at_work(pid: u32) -> bool {
            for _ in 0..200 {
                let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
                if !children.trim().is_empty() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }

        /// Waits (ten seconds at most, for a loaded machine) for the process `pid` to end: whether it did.
        pub(crate) async fn ended(pid: u32) -> bool {
            for _ in 0..200 {
                if !StandIn::running(pid) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            self.looking.abort();
            if let Ok(mut resident) = RESIDENT.try_lock()
                && let Some(mut worker) = resident.take()
            {
                let _ = worker.child.start_kill();
            }
            now().held = None;
            *STAND_IN.lock().unwrap_or_else(PoisonError::into_inner) = None;
            *SERVED.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    const HEARD: &str = r#"{"words":[{"from":0.0,"to":1.0,"text":"Heard."}],"speech":1.0}"#;

    fn ask(audio: &str) -> Ask {
        Ask { audio: audio.into(), ..Ask::default() }
    }

    #[tokio::test]
    async fn work_given_up_stops_at_once_and_the_next_is_heard_straight_away() {
        let (state, data, _) = crate::agent_tools::tests::workspace("worker-given-up").await;
        let _stand_in = StandIn::run(&state, HEARD, 30, "*slow*").await;
        let first = StandIn::pid().unwrap();
        // A call cut while the worker is at it (its future dropped): the worker's process is ended at once.
        let cut = tokio::time::timeout(Duration::from_millis(300), transcribe(&state, &ask("slow.wav"), deadline())).await;
        assert!(cut.is_err(), "cut while at work");
        assert!(StandIn::ended(first).await, "the work given up still runs");
        // The next is heard straight away, by a worker loaded again (never the answer owed to the one given up).
        let asked = tokio::time::Instant::now();
        let heard = transcribe(&state, &ask("next.wav"), deadline()).await.unwrap();
        assert_eq!(heard.text(), "Heard.");
        // (Far sooner than the 30 seconds the work given up would have taken, however loaded the machine.)
        assert!(asked.elapsed() < Duration::from_secs(15), "{:?}", asked.elapsed());
        assert_ne!(StandIn::pid(), Some(first));
        drop(state);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn what_the_worker_says_before_its_answer_is_kept_even_once_its_part_is_given_up() {
        let (state, data, _) = crate::agent_tools::tests::workspace("worker-told").await;
        let fell_back = r#"{"progress":{"reached":"fell_back"}}"#;
        let _stand_in = StandIn::run_saying(&state, Some(fell_back), HEARD, 30, "*slow*").await;
        let first = StandIn::pid().unwrap();
        let said = Some(Progress { reached: Reached::FellBack, decoding: None });
        // Answered: what it said first is kept, and the answer is the line after it.
        let told = Told::default();
        let part = hold(&state, deadline(), true).await.unwrap().ask(&ask("next.wav"), &told).await.unwrap().unwrap();
        assert_eq!((part.heard.text(), *told.lock().unwrap()), ("Heard.".to_owned(), said));
        // Given up while the worker is at it: what it said first is kept all the same.
        let told = Told::default();
        let held = hold(&state, deadline(), true).await.unwrap();
        let cut = tokio::time::timeout(Duration::from_secs(3), held.ask(&ask("slow.wav"), &told)).await;
        assert!(cut.is_err(), "cut while at work");
        assert_eq!(*told.lock().unwrap(), said);
        assert!(StandIn::ended(first).await, "the work given up still runs");
        drop(state);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn a_call_given_up_while_it_waits_leaves_a_voice_message_s_transcription_be() {
        let (state, data, _) = crate::agent_tools::tests::workspace("worker-waiting").await;
        let _stand_in = StandIn::run(&state, HEARD, 8, "*slow*").await;
        let worker = StandIn::pid().unwrap();
        // A voice message's own transcription (in the background, as `voice::transcribe_later` runs it) holds the
        // worker (the stand-in at work says so); an agent's call waiting behind it is given up.
        let voice = tokio::spawn({
            let state = state.clone();
            async move { transcribe(&state, &ask("slow-voice.webm"), deadline()).await }
        });
        assert!(StandIn::at_work(worker).await, "the voice message holds the worker");
        let given_up = ask("slow-file.mp3");
        let cut = tokio::time::timeout(Duration::from_millis(200), transcribe(&state, &given_up, deadline())).await;
        assert!(cut.is_err(), "it waited for the worker");
        // The voice message's goes on to its end, by the same worker.
        assert_eq!(voice.await.unwrap().unwrap().text(), "Heard.");
        assert_eq!(StandIn::pid(), Some(worker));
        assert!(StandIn::running(worker));
        // Nothing of the call given up is left queued: the next is heard at once, not after the eight seconds the
        // given-up file would have taken.
        let asked = tokio::time::Instant::now();
        assert_eq!(transcribe(&state, &ask("next.wav"), deadline()).await.unwrap().text(), "Heard.");
        assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
        drop(state);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn a_model_that_failed_to_load_is_said_to_an_agent_s_call_not_taken_for_a_busy_one() {
        let (state, data, _) = crate::agent_tools::tests::workspace("worker-failed").await;
        // (No stand-in meanwhile: the model is not loaded, and it failed to be.)
        let turn = TURN.lock().await;
        failed("it could not be loaded: out of memory".into());
        // An agent's call is told at once why.
        let asked = tokio::time::Instant::now();
        let problem = hold(&state, deadline(), true).await.err().unwrap_or_default();
        assert!(problem.contains("could not be loaded: out of memory"), "{problem}");
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        // A voice message waits for it to load again, until its deadline.
        let asked = tokio::time::Instant::now();
        let late = hold(&state, asked + Duration::from_millis(300), false).await.err().unwrap_or_default();
        assert!(late.contains("not ready in time") && asked.elapsed() >= Duration::from_millis(300), "{late}");
        now().failed = None;
        *FAILED_AT.lock().unwrap_or_else(PoisonError::into_inner) = None;
        drop(turn);
        drop(state);
        let _ = std::fs::remove_dir_all(data);
    }

    // A voice message recorded live whose rest the model never heard waited its whole time for it: transcribed whole
    // after it, it must not wait as long again (2026-12-01).
    #[tokio::test]
    async fn a_voice_message_waits_for_the_model_until_its_deadline_and_no_longer() {
        let data = std::env::temp_dir().join(format!("polybius-waits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        let ask = Ask::default();
        let within = |started: tokio::time::Instant, from: u64, to: u64| {
            let waited = started.elapsed();
            assert!(waited >= Duration::from_millis(from) && waited < Duration::from_millis(to), "{waited:?}");
        };
        // The model not loaded: it waits for it until its deadline, not past it; none at all past its deadline.
        let started = tokio::time::Instant::now();
        assert!(transcribe(&state, &ask, started + Duration::from_millis(1500)).await.is_err());
        within(started, 1500, 2500);
        let started = tokio::time::Instant::now();
        assert!(transcribe(&state, &ask, started).await.is_err());
        within(started, 0, 500);
        // The model busy with another (its lock held): the same.
        let busy = RESIDENT.lock().await;
        let started = tokio::time::Instant::now();
        assert!(transcribe(&state, &ask, started + Duration::from_millis(300)).await.is_err());
        within(started, 300, 1300);
        let started = tokio::time::Instant::now();
        assert!(transcribe(&state, &ask, started).await.is_err());
        within(started, 0, 500);
        drop(busy);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
