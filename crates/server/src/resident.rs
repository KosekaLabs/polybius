//! Resident agent sessions: one Claude Code process per place (a direct conversation, a thread), kept alive between
//! messages. Messages go in on its input as JSON lines, its events come out on its output, one `result` per turn. When a
//! background task of its own ends, it begins a turn by itself. A session works for one person (with their rights), and
//! closes when idle, when stuck, at its hard limit, when retired (once idle), or when stopped.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use polybius_protocol::Id;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Notify, mpsc, watch},
};

use crate::jobs::{Place, step};

/// How long a session lives and waits.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long it may sit with nothing to do before it closes.
    pub idle: Duration,
    /// How long a turn may say nothing before the session is taken as stuck, and closes.
    pub silent: Duration,
    /// How long it may live at most, from its spawn.
    pub limit: Duration,
    /// How long before its limit it takes no more messages (they go to a new session), so a turn can end in time.
    pub last_call: Duration,
    /// How long a closing session has to answer and exit on its own before it is killed.
    pub grace: Duration,
    /// How long a message may take to be written to it.
    pub write: Duration,
    /// How often it checks whether it should close.
    pub tick: Duration,
}

/// The limits every session has.
pub const LIMITS: Limits = Limits {
    idle: Duration::from_secs(15 * 60),
    silent: Duration::from_secs(30 * 60),
    limit: Duration::from_secs(3 * 60 * 60),
    last_call: Duration::from_secs(20 * 60),
    grace: Duration::from_secs(30),
    write: Duration::from_secs(30),
    tick: Duration::from_secs(30),
};

/// What a session's event means to us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Happening {
    /// Its session began: Claude Code loaded (or made) it.
    Began,
    /// A tool use, in words ("Reading crates/server/src/work.rs").
    Step(String),
    /// A turn's end: its answer, and whether it failed.
    Result { text: String, is_error: bool },
    /// A background task ended and the session begins a turn by itself.
    Woke,
    /// Its background tasks changed: whether any are still running.
    Background { running: bool },
    /// The session closed: why, if it was closed (none: it exited on its own).
    Closed { why: Option<Why> },
    /// Anything else.
    Other,
}

/// A session's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// The turns asked for (or begun by itself) and not answered yet.
    pub turns: u32,
    /// Background tasks are running.
    pub background: bool,
    /// Its session began.
    pub began: bool,
    /// The last time something happened.
    pub last: Instant,
    /// When it was spawned.
    pub spawned: Instant,
}

impl State {
    fn new(now: Instant) -> Self {
        State { turns: 0, background: false, began: false, last: now, spawned: now }
    }

    /// Whether it has nothing to do: no turn running, no background task.
    pub fn idle(&self) -> bool {
        self.turns == 0 && !self.background
    }
}

/// Why a session closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It had nothing to do for a while.
    Idle,
    /// A turn said nothing for too long.
    Silent,
    /// It reached its hard limit.
    Limit,
    /// It was asked to end once idle, and is.
    Retired,
    /// It was stopped, and killed.
    Stopped,
}

/// Why a message was not sent into a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// No session is live there.
    Gone,
    /// It is ending (closing, retiring, or near its limit): the message goes to a new one.
    Ending,
    /// The message could not be written to it.
    Failed(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Gone => f.write_str("no session is live there"),
            Refused::Ending => f.write_str("the session is ending"),
            Refused::Failed(problem) => write!(f, "the message could not be written: {problem}"),
        }
    }
}

/// Where a session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Began,
    Closed,
}

struct Session {
    asker: Id,
    limits: Limits,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    state: Mutex<State>,
    /// It is asked to end once idle.
    retiring: AtomicBool,
    stop: Notify,
    /// Its reader looks again at whether it should close.
    check: Notify,
    phase: watch::Sender<Phase>,
    /// The end of what it wrote on its error output.
    stderr: Mutex<Vec<u8>>,
}

impl Session {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether it should close now, and why.
    fn closing(&self, state: &State, now: Instant) -> Option<Why> {
        match closing(state, now, &self.limits) {
            None if self.retiring.load(Ordering::SeqCst) && state.idle() => Some(Why::Retired),
            why => why,
        }
    }
}

static LIVE: LazyLock<Mutex<HashMap<Place, Arc<Session>>>> = LazyLock::new(Default::default);

fn live() -> std::sync::MutexGuard<'static, HashMap<Place, Arc<Session>>> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn find(place: Place) -> Option<Arc<Session>> {
    live().get(&place).cloned()
}

/// Whether resident sessions are switched on (`POLYBIUS_AGENT_RESIDENT=1`); otherwise each message starts a process.
pub fn enabled() -> bool {
    std::env::var("POLYBIUS_AGENT_RESIDENT").is_ok_and(|v| v.trim() == "1")
}

/// Whether a place has a live session.
pub fn is_live(place: Place) -> bool {
    live().contains_key(&place)
}

/// Whom a place's live session works for.
pub fn asker(place: Place) -> Option<Id> {
    find(place).map(|session| session.asker)
}

/// Spawns a session for a place, working for `asker`, from a command the caller built (sandboxed, with the
/// stream-json flags). Its happenings go to `events`. A place has one session at most.
pub fn spawn(
    place: Place,
    asker: Id,
    command: Command,
    data: PathBuf,
    events: mpsc::UnboundedSender<(Place, Happening)>,
) -> std::io::Result<()> {
    spawn_with(place, asker, command, data, events, LIMITS)
}

/// `spawn`, with limits of its own.
pub fn spawn_with(
    place: Place,
    asker: Id,
    mut command: Command,
    data: PathBuf,
    events: mpsc::UnboundedSender<(Place, Happening)>,
    limits: Limits,
) -> std::io::Result<()> {
    if is_live(place) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a session is already live here"));
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return Err(std::io::Error::other("the session's input or output is missing"));
    };
    let session = Arc::new(Session {
        asker,
        limits,
        stdin: tokio::sync::Mutex::new(Some(stdin)),
        state: Mutex::new(State::new(Instant::now())),
        retiring: AtomicBool::new(false),
        stop: Notify::new(),
        check: Notify::new(),
        phase: watch::Sender::new(Phase::Starting),
        stderr: Mutex::new(Vec::new()),
    });
    // What it says on its error output is read alongside (so it never waits on a full pipe), its end kept.
    if let Some(mut stream) = child.stderr.take() {
        let session = session.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stream.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let mut kept = session.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                kept.extend_from_slice(&buffer[..n]);
                if kept.len() > 16 * 1024 {
                    let excess = kept.len() - 8 * 1024;
                    kept.drain(..excess);
                }
            }
        });
    }
    live().insert(place, session.clone());
    tokio::spawn(run(place, child, stdout, session, data, events));
    Ok(())
}

/// Sends a message to a place's session, as one user message line. A session about to close (idle too long, stuck,
/// retiring, or near its limit) takes none: the message goes to a new session.
pub async fn send(place: Place, text: &str) -> Result<(), Refused> {
    let Some(session) = find(place) else { return Err(Refused::Gone) };
    let limits = session.limits;
    let mut line = user_line(text);
    line.push('\n');
    // (A write that hangs, its session no longer reading, is cut off in time, so neither waits for long.)
    let Ok(mut stdin) = tokio::time::timeout(limits.write, session.stdin.lock()).await else {
        return Err(Refused::Failed("another message is still being written".into()));
    };
    let Some(pipe) = stdin.as_mut() else { return Err(Refused::Ending) };
    // Looked at under the input's lock, which a closing session takes first: a message is either taken, and
    // answered, or refused.
    {
        let mut state = session.state();
        let now = Instant::now();
        let last_call = now.saturating_duration_since(state.spawned) >= limits.limit.saturating_sub(limits.last_call);
        if last_call || session.closing(&state, now).is_some() || session.retiring.load(Ordering::SeqCst) {
            return Err(Refused::Ending);
        }
        // (Counted before it is written, so a quick answer finds it counted.)
        state.turns += 1;
        state.last = now;
    }
    let written = tokio::time::timeout(limits.write, async {
        pipe.write_all(line.as_bytes()).await?;
        pipe.flush().await
    })
    .await;
    let problem = match written {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "it took too long".to_owned(),
    };
    let mut state = session.state();
    state.turns = state.turns.saturating_sub(1);
    Err(Refused::Failed(problem))
}

/// Stops a place's session now (its process is killed). Returns whether one was live.
pub fn stop(place: Place) -> bool {
    match find(place) {
        Some(session) => {
            // (The permit is kept if the session is not waiting right now.)
            session.stop.notify_one();
            true
        }
        None => false,
    }
}

/// Stops a place's session, and waits until it has closed.
pub async fn close(place: Place) {
    let Some(session) = find(place) else { return };
    session.stop.notify_one();
    let mut phase = session.phase.subscribe();
    let _ = phase.wait_for(|p| *p == Phase::Closed).await;
}

/// Asks a place's session to end once it is idle (its turns answered, its background tasks done), taking no more
/// messages meanwhile, and waits until it has closed.
pub async fn retire(place: Place) {
    let Some(session) = find(place) else { return };
    session.retiring.store(true, Ordering::SeqCst);
    session.check.notify_one();
    let mut phase = session.phase.subscribe();
    let _ = phase.wait_for(|p| *p == Phase::Closed).await;
}

/// Waits until a place's session begins; false if it closed first (or there is none).
pub async fn began(place: Place) -> bool {
    let Some(session) = find(place) else { return false };
    let mut phase = session.phase.subscribe();
    matches!(phase.wait_for(|p| *p != Phase::Starting).await.map(|p| *p), Ok(Phase::Began))
}

/// A user message, as the line Claude Code reads on its input (without the line's end).
fn user_line(text: &str) -> String {
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
}

/// What a happening changes in a session's state. A step means a turn runs; a turn it begins by itself is one more,
/// even beside another.
pub fn apply(state: &mut State, happening: &Happening, now: Instant) {
    state.last = now;
    match happening {
        Happening::Began => state.began = true,
        Happening::Step(_) => state.turns = state.turns.max(1),
        Happening::Woke => state.turns += 1,
        Happening::Result { .. } => state.turns = state.turns.saturating_sub(1),
        Happening::Background { running } => state.background = *running,
        Happening::Closed { .. } | Happening::Other => {}
    }
}

/// Whether a session should close now, and why.
pub fn closing(state: &State, now: Instant, limits: &Limits) -> Option<Why> {
    if now.saturating_duration_since(state.spawned) >= limits.limit {
        return Some(Why::Limit);
    }
    if state.background {
        return None;
    }
    let quiet = now.saturating_duration_since(state.last);
    if state.idle() && quiet >= limits.idle {
        return Some(Why::Idle);
    }
    // (A turn says something often; one silent this long has ended without a result, or is stuck.)
    if state.turns > 0 && quiet >= limits.silent {
        return Some(Why::Silent);
    }
    None
}

/// What an event line means. An assistant event may hold several tool uses, so one line may give several steps.
pub fn parse(line: &str, data: &Path) -> Vec<Happening> {
    // (Anything that is not an event, a warning say, is not part of the stream.)
    let Ok(event) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    match event["type"].as_str() {
        Some("assistant") => {
            let blocks = event["message"]["content"].as_array().cloned().unwrap_or_default();
            blocks
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| Happening::Step(step(b["name"].as_str().unwrap_or_default(), &b["input"], data)))
                .collect()
        }
        Some("result") => {
            let is_error = event["is_error"].as_bool().unwrap_or(false);
            // (A failed turn may say why in its errors rather than its result.)
            let errors: Vec<&str> =
                event["errors"].as_array().map(|e| e.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let text = event["result"].as_str().map(str::to_owned).unwrap_or_else(|| errors.join("; "));
            vec![Happening::Result { text: text.trim().to_owned(), is_error }]
        }
        Some("system") => match event["subtype"].as_str() {
            Some("init") => vec![Happening::Began],
            Some("task_notification") => vec![Happening::Woke],
            Some("background_tasks_changed") => vec![Happening::Background { running: any_running(&event) }],
            _ => vec![Happening::Other],
        },
        _ => vec![Happening::Other],
    }
}

/// Whether a `background_tasks_changed` event says any task is still running: it lists the tasks that run, and an
/// empty list means none.
fn any_running(event: &Value) -> bool {
    event["tasks"].as_array().is_some_and(|tasks| !tasks.is_empty())
}

/// Takes one line of a session's output: its state follows, and what it means goes to `events`.
fn take(session: &Session, place: Place, line: &str, data: &Path, events: &mpsc::UnboundedSender<(Place, Happening)>) {
    for happening in parse(line, data) {
        let idle = {
            let mut state = session.state();
            apply(&mut state, &happening, Instant::now());
            state.idle()
        };
        // (A retiring session that has nothing left to do closes now.)
        if idle && session.retiring.load(Ordering::SeqCst) {
            session.check.notify_one();
        }
        if happening == Happening::Began {
            session.phase.send_replace(Phase::Began);
        }
        if happening != Happening::Other {
            let _ = events.send((place, happening));
        }
    }
}

/// Reads a session's events until it exits or closes, keeps its state, and closes it when due.
async fn run(
    place: Place,
    mut child: Child,
    stdout: ChildStdout,
    session: Arc<Session>,
    data: PathBuf,
    events: mpsc::UnboundedSender<(Place, Happening)>,
) {
    let limits = session.limits;
    let mut lines: Lines<BufReader<ChildStdout>> = BufReader::new(stdout).lines();
    let mut tick = tokio::time::interval(limits.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (why, stdin) = loop {
        let due = tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break (None, session.stdin.lock().await.take()) };
                take(&session, place, &line, &data, &events);
                None
            }
            _ = tick.tick() => {
                let state = *session.state();
                session.closing(&state, Instant::now())
            }
            () = session.check.notified() => {
                let state = *session.state();
                session.closing(&state, Instant::now())
            }
            () = session.stop.notified() => Some(Why::Stopped),
        };
        let Some(why) = due else { continue };
        // Stopped, it is killed now, which also ends a write under way. Otherwise its input is taken only between
        // messages: one being written is taken (it made the session busy again), and the session looked at again.
        if why == Why::Stopped {
            let _ = child.start_kill();
            break (Some(why), session.stdin.lock().await.take());
        }
        let Ok(mut stdin) = session.stdin.try_lock() else {
            if matches!(why, Why::Limit | Why::Silent) {
                let _ = child.start_kill();
                break (Some(why), session.stdin.lock().await.take());
            }
            continue;
        };
        // (A message taken just before is looked at too: it made the session busy, and it is not closed now.)
        let state = *session.state();
        if session.closing(&state, Instant::now()) == Some(why) {
            break (Some(why), stdin.take());
        }
    };
    // Closing its input asks it to end. It has a while to answer what it was given and exit, its output still read;
    // then it is killed.
    drop(stdin);
    let draining = async {
        while let Ok(Some(line)) = lines.next_line().await {
            take(&session, place, &line, &data, &events);
        }
    };
    if tokio::time::timeout(limits.grace, draining).await.is_err() {
        let _ = child.start_kill();
    }
    if tokio::time::timeout(limits.grace, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    let began = session.state().began;
    match why {
        Some(why) => tracing::info!("The agent's session in channel {} closed ({why:?})", place.0),
        None => {
            let stderr = String::from_utf8_lossy(&session.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
                .lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("no output")
                .to_owned();
            let when = if began { "" } else { " before its session began" };
            tracing::warn!("The agent's session in channel {} ended on its own{when}: {stderr}", place.0);
        }
    }
    {
        let mut live = live();
        if live.get(&place).is_some_and(|s| Arc::ptr_eq(s, &session)) {
            live.remove(&place);
        }
    }
    session.phase.send_replace(Phase::Closed);
    let _ = events.send((place, Happening::Closed { why }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> PathBuf {
        PathBuf::from("/srv/polybius")
    }

    fn state(place: Place) -> Option<State> {
        find(place).map(|session| *session.state())
    }

    #[test]
    fn events_in_words() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Let me look."},
            {"type":"tool_use","name":"Read","input":{"file_path":"/srv/polybius/agent/work/x/src/a.rs"}},
            {"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#
            .replace('\n', "");
        let got = parse(&line, &data());
        assert_eq!(got.len(), 2);
        assert!(matches!(&got[0], Happening::Step(s) if s.starts_with("Reading")));
        assert!(matches!(&got[1], Happening::Step(_)));

        assert_eq!(
            parse(r#"{"type":"result","subtype":"success","is_error":false,"result":"Done."}"#, &data()),
            vec![Happening::Result { text: "Done.".into(), is_error: false }]
        );
        assert_eq!(
            parse(r#"{"type":"result","is_error":true,"result":"Failed."}"#, &data()),
            vec![Happening::Result { text: "Failed.".into(), is_error: true }]
        );
        assert_eq!(
            parse(r#"{"type":"result","is_error":true,"errors":["one","two"]}"#, &data()),
            vec![Happening::Result { text: "one; two".into(), is_error: true }]
        );
        // (Shapes as Claude Code gives them.)
        let notification = r#"{"type": "system", "subtype": "task_notification", "task_id": "b1", "status": "completed", "summary": "Background command completed (exit code 0)"}"#;
        assert_eq!(parse(notification, &data()), vec![Happening::Woke]);
        let running = r#"{"type": "system", "subtype": "background_tasks_changed", "tasks": [{"task_id": "b1", "run_id": "r1", "task_type": "local_bash", "description": "Sleep 8 seconds"}]}"#;
        assert_eq!(parse(running, &data()), vec![Happening::Background { running: true }]);
        let none = r#"{"type": "system", "subtype": "background_tasks_changed", "tasks": []}"#;
        assert_eq!(parse(none, &data()), vec![Happening::Background { running: false }]);
        let started = r#"{"type": "system", "subtype": "task_started", "task_id": "b1", "is_backgrounded": true}"#;
        assert_eq!(parse(started, &data()), vec![Happening::Other]);
        let updated = r#"{"type": "system", "subtype": "task_updated", "task_id": "b1", "patch": {"status": "completed"}}"#;
        assert_eq!(parse(updated, &data()), vec![Happening::Other]);
        let thinking =
            r#"{"type": "system", "subtype": "thinking_tokens", "estimated_tokens": 50, "estimated_tokens_delta": 50}"#;
        assert_eq!(parse(thinking, &data()), vec![Happening::Other]);
        assert_eq!(parse(r#"{"type":"system","subtype":"init","session_id":"s"}"#, &data()), vec![Happening::Began]);
        assert_eq!(parse("not an event", &data()), Vec::new());
    }

    #[test]
    fn user_lines_are_escaped() {
        let line = user_line("say \"hi\"\nthen go");
        assert!(!line.contains('\n'));
        let back: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(back["type"], "user");
        assert_eq!(back["message"]["content"], "say \"hi\"\nthen go");
    }

    #[test]
    fn turns_are_counted() {
        let now = Instant::now();
        let mut state = State::new(now);
        // A turn it began by itself counts once, however many steps it takes.
        apply(&mut state, &Happening::Woke, now);
        apply(&mut state, &Happening::Step("Running cargo test".into()), now);
        assert_eq!(state.turns, 1);
        apply(&mut state, &Happening::Background { running: true }, now);
        apply(&mut state, &Happening::Result { text: String::new(), is_error: false }, now);
        assert_eq!(state.turns, 0);
        assert!(!state.idle());
        apply(&mut state, &Happening::Background { running: false }, now);
        assert!(state.idle());
        // (A result never counts below none.)
        apply(&mut state, &Happening::Result { text: String::new(), is_error: false }, now);
        assert_eq!(state.turns, 0);
        // A turn it begins by itself while a message's turn runs is one more: the first result leaves it at work.
        state.turns = 1;
        apply(&mut state, &Happening::Woke, now);
        apply(&mut state, &Happening::Result { text: String::new(), is_error: false }, now);
        assert_eq!(state.turns, 1);
        assert!(!state.idle());
    }

    #[test]
    fn when_sessions_close() {
        let start = Instant::now();
        let limits = LIMITS;
        let quiet = State::new(start);
        assert_eq!(closing(&quiet, start + Duration::from_secs(60), &limits), None);
        assert_eq!(closing(&quiet, start + limits.idle, &limits), Some(Why::Idle));
        let busy = State { turns: 1, ..quiet };
        assert_eq!(closing(&busy, start + limits.idle, &limits), None);
        assert_eq!(closing(&busy, start + limits.silent, &limits), Some(Why::Silent));
        let waiting = State { background: true, ..quiet };
        assert_eq!(closing(&waiting, start + limits.silent, &limits), None);
        assert_eq!(closing(&waiting, start + limits.limit, &limits), Some(Why::Limit));
        let recent = State { last: start + limits.limit - Duration::from_secs(1), ..quiet };
        assert_eq!(closing(&recent, start + limits.limit, &limits), Some(Why::Limit));
    }

    /// A stand-in for Claude Code: it answers each message line with a tool use and a result. A message saying
    /// "background" leaves a task running, answers, and when the task ends begins a turn by itself; one saying "exit"
    /// ends it.
    const FAKE_CLAUDE: &str = r#"
first=1
while IFS= read -r line; do
  if [ "$first" = 1 ]; then echo '{"type":"system","subtype":"init","session_id":"s"}'; first=0; fi
  case "$line" in
    *exit*) exit 0 ;;
    *background*)
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"sleep 1","run_in_background":true}}]}}'
      echo '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","run_id":"r1","task_type":"local_bash","description":"Sleep"}]}'
      echo '{"type":"result","subtype":"success","is_error":false,"result":"Started it."}'
      sleep 1
      echo '{"type":"system","subtype":"task_notification","task_id":"b1","status":"completed","summary":"done"}'
      echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
      echo '{"type":"result","subtype":"success","is_error":false,"result":"It finished."}'
      ;;
    *)
      echo 'a warning, not an event'
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/srv/polybius/agent/work/x/a.rs"}}]}}'
      echo '{"type":"result","subtype":"success","is_error":false,"result":"Done."}'
      ;;
  esac
done
"#;

    /// A folder of the test's own.
    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("polybius-resident-{}-{name}", std::process::id()))
    }

    /// The stand-in's command, its script written into the test's folder.
    fn fake_claude(name: &str) -> Command {
        let folder = folder(name);
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("claude.sh");
        std::fs::write(&script, FAKE_CLAUDE).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg(script);
        command
    }

    /// Limits short enough for a test.
    const QUICK: Limits = Limits {
        idle: Duration::from_millis(600),
        silent: Duration::from_secs(20),
        limit: Duration::from_secs(60),
        last_call: Duration::from_secs(1),
        grace: Duration::from_secs(5),
        write: Duration::from_secs(2),
        tick: Duration::from_millis(50),
    };

    async fn next(events: &mut mpsc::UnboundedReceiver<(Place, Happening)>) -> Happening {
        let (_, happening) =
            tokio::time::timeout(Duration::from_secs(10), events.recv()).await.expect("an event in time").expect("an event");
        happening
    }

    #[tokio::test]
    async fn a_session_answers_works_in_the_background_and_closes_when_idle() {
        let place = (9001, Some(1));
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("idle"), data(), sender, QUICK).unwrap();
        assert!(is_live(place));
        assert_eq!(asker(place), Some(7));
        assert!(spawn_with(place, 7, fake_claude("idle"), data(), mpsc::unbounded_channel().0, QUICK).is_err());

        send(place, "hello").await.unwrap();
        assert!(began(place).await);
        assert_eq!(next(&mut events).await, Happening::Began);
        assert!(matches!(next(&mut events).await, Happening::Step(s) if s == "Reading x/a.rs"));
        assert_eq!(next(&mut events).await, Happening::Result { text: "Done.".into(), is_error: false });
        assert!(state(place).unwrap().idle());

        send(place, "go on in the background").await.unwrap();
        assert!(matches!(next(&mut events).await, Happening::Step(_)));
        assert_eq!(next(&mut events).await, Happening::Background { running: true });
        assert_eq!(next(&mut events).await, Happening::Result { text: "Started it.".into(), is_error: false });
        // Answered, but its task still runs: it is not idle, and does not close.
        let waiting = state(place).unwrap();
        assert_eq!((waiting.turns, waiting.background), (0, true));
        assert_eq!(closing(&waiting, waiting.last + QUICK.idle, &QUICK), None);
        assert_eq!(next(&mut events).await, Happening::Woke);
        assert_eq!(next(&mut events).await, Happening::Background { running: false });
        assert_eq!(next(&mut events).await, Happening::Result { text: "It finished.".into(), is_error: false });
        let done = state(place).unwrap();
        assert!(done.idle());
        assert_eq!(closing(&done, done.last + QUICK.idle, &QUICK), Some(Why::Idle));

        // Idle long enough, it closes, and is gone.
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Idle) });
        assert!(!is_live(place));
        assert!(send(place, "anyone?").await.is_err());
        std::fs::remove_dir_all(folder("idle")).unwrap();
    }

    #[tokio::test]
    async fn a_session_stops_or_ends_on_its_own() {
        let place = (9002, None);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("stop"), data(), sender, QUICK).unwrap();
        send(place, "go on in the background").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Began);
        assert!(matches!(next(&mut events).await, Happening::Step(_)));
        // Stopped while its task runs, it is killed at once.
        close(place).await;
        assert!(!is_live(place));
        loop {
            match next(&mut events).await {
                Happening::Closed { why } => {
                    assert_eq!(why, Some(Why::Stopped));
                    break;
                }
                Happening::Woke => panic!("a stopped session went on"),
                _ => {}
            }
        }

        let place = (9002, Some(2));
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("exit"), data(), sender, QUICK).unwrap();
        send(place, "exit").await.unwrap();
        loop {
            if let Happening::Closed { why } = next(&mut events).await {
                assert_eq!(why, None);
                break;
            }
        }
        assert!(!is_live(place));
        std::fs::remove_dir_all(folder("stop")).unwrap();
        std::fs::remove_dir_all(folder("exit")).unwrap();
    }

    #[tokio::test]
    async fn a_session_near_its_limit_takes_no_message() {
        let place = (9003, None);
        let (sender, _events) = mpsc::unbounded_channel();
        let limits = Limits { last_call: QUICK.limit, ..QUICK };
        spawn_with(place, 7, fake_claude("last-call"), data(), sender, limits).unwrap();
        assert_eq!(send(place, "hello").await, Err(Refused::Ending));
        assert_eq!(send((9003, Some(404)), "hello").await, Err(Refused::Gone));
        close(place).await;
        std::fs::remove_dir_all(folder("last-call")).unwrap();
    }

    #[tokio::test]
    async fn a_retiring_session_answers_then_closes() {
        let place = (9004, None);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("retire"), data(), sender, QUICK).unwrap();
        send(place, "go on in the background").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Began);
        let retiring = tokio::spawn(retire(place));
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Retiring, it takes no new message, but finishes what it was doing.
        assert_eq!(send(place, "hello").await, Err(Refused::Ending));
        let mut seen = Vec::new();
        loop {
            match next(&mut events).await {
                Happening::Closed { why } => {
                    assert_eq!(why, Some(Why::Retired));
                    break;
                }
                happening => seen.push(happening),
            }
        }
        assert!(seen.contains(&Happening::Result { text: "It finished.".into(), is_error: false }));
        tokio::time::timeout(Duration::from_secs(2), retiring).await.unwrap().unwrap();
        std::fs::remove_dir_all(folder("retire")).unwrap();
    }

    #[tokio::test]
    async fn a_stuck_write_never_holds_a_stop_back() {
        let place = (9005, None);
        let (sender, mut events) = mpsc::unbounded_channel();
        // It never reads its input, so a long message fills the pipe and its write hangs.
        let mut deaf = Command::new("sleep");
        deaf.arg("30");
        spawn_with(place, 7, deaf, data(), sender, QUICK).unwrap();
        let long = "x".repeat(1 << 20);
        let writing = tokio::spawn(async move { send(place, &long).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        tokio::time::timeout(Duration::from_millis(1500), close(place)).await.expect("a stop in time");
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Stopped) });
        assert!(matches!(writing.await.unwrap(), Err(Refused::Failed(_))));
    }

    #[tokio::test]
    async fn a_closing_session_still_answers_what_it_was_given() {
        let place = (9006, None);
        let (sender, mut events) = mpsc::unbounded_channel();
        // It reaches its limit while its background task runs: its input is closed, and its answer still read.
        let limits = Limits { limit: Duration::from_millis(500), last_call: Duration::ZERO, ..QUICK };
        spawn_with(place, 7, fake_claude("limit"), data(), sender, limits).unwrap();
        send(place, "go on in the background").await.unwrap();
        let mut seen = Vec::new();
        loop {
            match next(&mut events).await {
                Happening::Closed { why } => {
                    assert_eq!(why, Some(Why::Limit));
                    break;
                }
                happening => seen.push(happening),
            }
        }
        assert!(seen.contains(&Happening::Result { text: "It finished.".into(), is_error: false }));
        std::fs::remove_dir_all(folder("limit")).unwrap();
    }
}
