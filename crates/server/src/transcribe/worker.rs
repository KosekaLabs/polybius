//! The model in a process of its own, on the processor: the only place voice messages are transcribed.
//!
//! - **Resident**: while transcription is on, a process of its own (`polybius redux-worker`) loads the model (its
//!   ternary weights kept packed, about 120 MB, the rest as 32-bit numbers) and keeps it; each voice message is a line
//!   sent to it, its transcript a line back. One at a time, on two of the processor's cores, at the lowest priority:
//!   the server's other work comes first. What it holds in memory is said in the settings.
//! - **Not while the busy file is there**: a path on the server named with the command line (a training's marker while
//!   it times itself, say), there and naming no process that ended (a line `pid <n>`). The worker ends while it is,
//!   leaving the processor to what times itself, and starts again after; voice messages wait for it (`WAIT` at most).
//! - **A failure** (the model would not load, or the worker ended) is said in the settings, and the model is loaded
//!   again after `AFTER_FAILURE`; a voice message that cannot be transcribed arrives without a transcript, and its
//!   sender can write one.

use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use polybius_protocol::Standing;
use serde::{Deserialize, Serialize};

use super::{Engine, Heard, Word, boost::Boost};
use crate::{
    AppState,
    db::{set_setting, setting},
};

/// The installation's setting naming the busy file (its name kept from when the model ran on a graphics card).
const BUSY_FILE: &str = "transcription_card_busy_file";
/// How long a voice message may take.
const LONGEST: Duration = Duration::from_secs(15 * 60);
/// How long the worker may take to load the model.
const LOADING: Duration = Duration::from_secs(3 * 60);
/// How often the worker is looked after: the switch, the busy file, the process.
const LOOK: Duration = Duration::from_secs(2);
/// How long after a failure the model is loaded again.
const AFTER_FAILURE: Duration = Duration::from_secs(60);
/// How long a voice message waits for the worker (loading, or kept off by the busy file) before it arrives without a
/// transcript.
const WAIT: Duration = Duration::from_secs(30 * 60);

/// The worker, while the model is loaded. Its lock is the one voice message at a time (and is held while it loads).
static RESIDENT: tokio::sync::Mutex<Option<Resident>> = tokio::sync::Mutex::const_new(None);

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

/// The busy file the command line named (empty for none).
pub async fn busy_file(state: &AppState) -> String {
    setting(&state.accounts, BUSY_FILE).await.ok().flatten().unwrap_or_default()
}

/// `polybius transcription busy-file PATH|none`.
pub async fn set_busy_file(state: &AppState, path: &str) -> Result<String, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    if path == "none" {
        set_setting(&state.accounts, BUSY_FILE, None).await.map_err(said)?;
        return Ok("No busy file: the model stays loaded.".into());
    }
    if !path.starts_with('/') {
        return Err(format!("{path} is not a full path (it starts with /)."));
    }
    set_setting(&state.accounts, BUSY_FILE, Some(path)).await.map_err(said)?;
    Ok(format!("While {path} is there, the model is not loaded, and voice messages wait for it."))
}

/// Where the worker stands now (transcription being on, the model downloaded).
pub async fn standing(state: &AppState) -> Standing {
    if busy(&busy_file(state).await) {
        return Standing::Busy;
    }
    let now = now();
    match (&now.held, now.loading, &now.failed) {
        // (As it holds it now: the work of a voice message takes some more, for a while.)
        (Some((held, pid)), _, _) => Standing::Ready { held: held_by(*pid).unwrap_or(*held) },
        (None, _, Some(problem)) if !now.loading => Standing::Failed { problem: problem.clone() },
        // (Loading, or between two looks.)
        _ => Standing::Loading,
    }
}

/// Whether the busy file says the machine is busy: there, and not naming a process that ended.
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

/// What the worker is asked: the recording at `audio`, from `from` seconds to `to` (its end if none), with the hints.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ask {
    pub audio: String,
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: Option<f64>,
    /// The admins' hints, weighed in as it is decoded (see `boost`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

/// What the worker answers: first that the model is loaded (`ready`), then what each recording says (its words with
/// their times, and the stretch heard, from the recording's start), or what went wrong.
#[derive(Default, Serialize, Deserialize)]
struct Answer {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    heard: Heard,
    #[serde(default)]
    problem: Option<String>,
}

/// Starts looking after the worker: the model is loaded, and stays so while it may.
pub fn start(state: &AppState) {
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

/// One look after the worker: it ends if transcription is off or the busy file is there, and starts otherwise (the
/// model's files downloaded first).
pub async fn follow(state: &AppState) {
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
    // (Each file is checked as it is loaded: one that is not the model's, as its revision has it, is removed and fetched
    // again.)
    if !super::intact(&models).await {
        drop(resident);
        super::download_soon(models);
        return;
    }
    now().loading = true;
    let loaded = spawn(&super::folder(&models)).await;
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
pub async fn transcribe(state: &AppState, ask: &Ask, until: tokio::time::Instant) -> Result<Heard, String> {
    const LATE: &str = "the model was not ready in time: busy, or not loaded";
    loop {
        {
            let Ok(mut resident) = tokio::time::timeout_at(until, RESIDENT.lock()).await else { return Err(LATE.into()) };
            if let Some(worker) = resident.as_mut() {
                match ask_worker(worker, ask).await {
                    Ok(Ok(heard)) => return Ok(heard),
                    // (The worker is well: the recording was not.)
                    Ok(Err(problem)) => return Err(problem),
                    Err(problem) => {
                        end(resident.take());
                        // (Unless the busy file or the switch ended it, which said why.)
                        if now().held.is_some() {
                            tracing::warn!("Transcription failed: {problem}");
                            failed(format!("it failed: {problem}"));
                        }
                    }
                }
            }
        }
        if !super::on(state).await {
            return Err("transcription is off".into());
        }
        let now = tokio::time::Instant::now();
        if now >= until {
            return Err(LATE.into());
        }
        tokio::time::sleep_until(until.min(now + Duration::from_secs(1))).await;
    }
}

/// The subcommand a worker runs as (`polybius redux-worker <folder>`).
pub const WORKER: &str = "redux-worker";

/// Starts a worker, and waits for the model to be loaded.
async fn spawn(dir: &Path) -> Result<Resident, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(exe);
    command
        .arg(WORKER)
        .arg(dir)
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
    };
    // (What it says from now on goes to the server's log.)
    tokio::spawn(async move {
        while let Ok(Some(line)) = errors.next_line().await {
            tracing::warn!("redux-worker: {line}");
        }
    });
    Ok(Resident { child, input, output })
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
        None => Ok(answer.heard),
    })
}

/// `polybius redux-worker <folder>`: loads the model in `folder`, at the lowest priority, says it is ready
/// (`{"ready":true}`), then transcribes what each line of its input asks (`Ask`, JSON), answering each on a line of its
/// output, until its input ends.
pub fn worker(args: &[String]) -> mabe::Result<()> {
    use std::io::{BufRead, Write};
    let say = |answer: &Answer| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(answer).unwrap_or_default());
        let _ = out.flush();
    };
    let loaded = (|| {
        let [dir] = args else {
            return Err("Usage: polybius redux-worker FOLDER".to_owned());
        };
        // SAFETY: a plain call on this process itself (`who` 0), which takes no pointer.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
        let engine = Engine::load(Path::new(dir)).map_err(|e| e.to_string())?;
        // (So the first voice message does not wait for what a first run sets up.)
        engine.transcribe(&vec![0.0; 16_000], &Boost::default()).map_err(|e| e.to_string())?;
        Ok(engine)
    })();
    let engine = match loaded {
        Ok(engine) => {
            say(&Answer { ready: true, ..Answer::default() });
            engine
        }
        Err(problem) => {
            say(&Answer { problem: Some(problem.clone()), ..Answer::default() });
            mabe::bail!("{problem}")
        }
    };
    // (The hints made ready once, until they change.)
    let mut hints: (Vec<String>, Boost) = (Vec::new(), Boost::default());
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let answer = match serde_json::from_str::<Ask>(&line).map_err(|e| e.to_string()).and_then(|ask| {
            if ask.hints != hints.0 {
                hints = (ask.hints.clone(), engine.boost(&ask.hints));
            }
            heard(&engine, &ask, &hints.1)
        }) {
                Ok(heard) => Answer { heard, ..Answer::default() },
                Err(problem) => Answer { problem: Some(problem), ..Answer::default() },
            };
        say(&answer);
    }
    Ok(())
}

/// What `ask` names, its loudness levelled (`level`), transcribed by `engine` with its hints made ready (`boost`): its
/// words' times, and the stretch heard, from the recording's start.
fn heard(engine: &Engine, ask: &Ask, boost: &Boost) -> Result<Heard, String> {
    let mut audio = super::decode(Path::new(&ask.audio), ask.from, ask.to)?;
    super::level::level(&mut audio);
    let mut heard = engine.transcribe(&audio, boost).map_err(|e| e.to_string())?;
    for Word { from, to, .. } in &mut heard.words {
        *from += ask.from;
        *to += ask.from;
    }
    heard.from += ask.from;
    heard.to += ask.from;
    Ok(heard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_file_naming_an_ended_process_is_no_longer_busy() {
        let dir = std::env::temp_dir().join(format!("polybius-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("busy.marker");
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
