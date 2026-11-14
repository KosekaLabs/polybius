//! Resident agent sessions: one Claude Code process per place (a direct conversation, a thread), kept alive between
//! messages. Messages go in on its input as JSON lines, its events come out on its output, one `result` per turn. When a
//! background task of its own ends, it begins a turn by itself. A session closes when idle, at a hard limit, or when
//! stopped.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Notify, mpsc},
};

use crate::jobs::{Place, step};

/// How long a session may sit with nothing to do before it closes.
pub const IDLE: Duration = Duration::from_secs(15 * 60);
/// How long a session may live at most, from its spawn.
pub const LIMIT: Duration = Duration::from_secs(3 * 60 * 60);
/// How long a closing session has to exit on its own before it is killed.
const GRACE: Duration = Duration::from_secs(30);
/// How often a session checks whether it should close.
const TICK: Duration = Duration::from_secs(30);

/// What a session's event means to us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Happening {
    /// A tool use, in words ("Reading crates/server/src/work.rs").
    Step(String),
    /// A turn's end: its answer, and whether it failed.
    Result { text: String, is_error: bool },
    /// A background task ended and the session begins a turn by itself.
    Woke,
    /// Its background tasks changed: whether any are still running.
    Background { running: bool },
    /// The session closed (it exited, or was closed).
    Closed,
    /// Anything else.
    Other,
}

/// A session's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// A turn is running.
    pub turn: bool,
    /// Background tasks are running.
    pub background: bool,
    /// The last time something happened.
    pub last: Instant,
    /// When it was spawned.
    pub spawned: Instant,
}

/// Why a session closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Idle,
    Limit,
    Stopped,
}

struct Session {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    state: Mutex<State>,
    stop: Notify,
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
    std::env::var("POLYBIUS_AGENT_RESIDENT").is_ok_and(|v| v == "1")
}

/// Whether a place has a live session.
pub fn is_live(place: Place) -> bool {
    live().contains_key(&place)
}

/// A live session's state.
pub fn state(place: Place) -> Option<State> {
    find(place).map(|session| *session.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Spawns a session for a place from a command the caller built (sandboxed, with the stream-json flags). Its
/// happenings go to `events`. A place has one session at most.
pub fn spawn(
    place: Place,
    mut command: Command,
    data: PathBuf,
    events: mpsc::UnboundedSender<(Place, Happening)>,
) -> std::io::Result<()> {
    if is_live(place) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a session is already live here"));
    }
    // (Its error output is not kept yet.)
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return Err(std::io::Error::other("the session's input or output is missing"));
    };
    let now = Instant::now();
    let session = Arc::new(Session {
        stdin: tokio::sync::Mutex::new(Some(stdin)),
        state: Mutex::new(State { turn: false, background: false, last: now, spawned: now }),
        stop: Notify::new(),
    });
    live().insert(place, session.clone());
    tokio::spawn(run(place, child, stdout, session, data, events));
    Ok(())
}

/// Sends a message to a place's session, as one user message line.
pub async fn send(place: Place, text: &str) -> std::io::Result<()> {
    let Some(session) = find(place) else {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no session is live here"));
    };
    let mut line = user_line(text);
    line.push('\n');
    let mut stdin = session.stdin.lock().await;
    let Some(stdin) = stdin.as_mut() else {
        return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the session is closing"));
    };
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    let mut state = session.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    state.turn = true;
    state.last = Instant::now();
    Ok(())
}

/// Stops a place's session. Returns whether one was live.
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

/// A user message, as the line Claude Code reads on its input (without the line's end).
fn user_line(text: &str) -> String {
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
}

/// Whether a session should close now, and why.
pub fn closing(state: &State, now: Instant) -> Option<Why> {
    if now.saturating_duration_since(state.spawned) >= LIMIT {
        return Some(Why::Limit);
    }
    if !state.turn && !state.background && now.saturating_duration_since(state.last) >= IDLE {
        return Some(Why::Idle);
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
        Some("result") => vec![Happening::Result {
            text: event["result"].as_str().unwrap_or_default().to_owned(),
            is_error: event["is_error"].as_bool().unwrap_or(false),
        }],
        Some("system") => match event["subtype"].as_str() {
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

/// Reads a session's events until it exits or closes, keeps its state, and closes it when due.
async fn run(
    place: Place,
    mut child: Child,
    stdout: ChildStdout,
    session: Arc<Session>,
    data: PathBuf,
    events: mpsc::UnboundedSender<(Place, Happening)>,
) {
    let mut lines = BufReader::new(stdout).lines();
    let mut tick = tokio::time::interval(TICK);
    let why = loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break None };
                for happening in parse(&line, &data) {
                    {
                        let mut state = session.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.last = Instant::now();
                        match &happening {
                            Happening::Step(_) | Happening::Woke => state.turn = true,
                            Happening::Result { .. } => state.turn = false,
                            Happening::Background { running } => state.background = *running,
                            _ => {}
                        }
                    }
                    if !matches!(happening, Happening::Other) {
                        let _ = events.send((place, happening));
                    }
                }
            }
            _ = tick.tick() => {
                let state = *session.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(why) = closing(&state, Instant::now()) {
                    break Some(why);
                }
            }
            () = session.stop.notified() => break Some(Why::Stopped),
        }
    };
    // Closing its input asks it to end; it has a while to do so, then is killed.
    session.stdin.lock().await.take();
    if why.is_some() {
        tracing::info!("closing the agent session of {place:?} ({why:?})");
    }
    if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    {
        let mut live = live();
        if live.get(&place).is_some_and(|s| Arc::ptr_eq(s, &session)) {
            live.remove(&place);
        }
    }
    let _ = events.send((place, Happening::Closed));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> PathBuf {
        PathBuf::from("/srv/polybius")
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
        assert_eq!(parse(r#"{"type":"system","subtype":"init"}"#, &data()), vec![Happening::Other]);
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
    fn when_sessions_close() {
        let start = Instant::now();
        let quiet = State { turn: false, background: false, last: start, spawned: start };
        assert_eq!(closing(&quiet, start + Duration::from_secs(60)), None);
        assert_eq!(closing(&quiet, start + IDLE), Some(Why::Idle));
        let busy = State { turn: true, ..quiet };
        assert_eq!(closing(&busy, start + IDLE), None);
        let waiting = State { background: true, ..quiet };
        assert_eq!(closing(&waiting, start + IDLE), None);
        assert_eq!(closing(&busy, start + LIMIT), Some(Why::Limit));
        let recent = State { last: start + LIMIT - Duration::from_secs(1), ..quiet };
        assert_eq!(closing(&recent, start + LIMIT), Some(Why::Limit));
    }
}
