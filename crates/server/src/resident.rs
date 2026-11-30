//! Resident agent sessions: one process of an agent's harness per seat (the agent in a place: a direct conversation, a
//! thread; other agents keep their own there), kept alive between messages. Messages go in on its input, its events come
//! out on its output, both through the harness's protocol (see `harness`), so what follows holds whatever the harness. A
//! session works for whoever's message it took last (see `works_for`), and closes when idle, when stuck, at its limit,
//! when retired (once idle), or when stopped.
//!
//! Its limit is the admin's setting for the agent (see `session_limit`), none at all if the admin chose so. It is never
//! cut off abruptly: twenty minutes before its limit, a session at work is told once (`Happening::Nearing`, which the
//! caller says to it) to round things up, and it takes no more messages from then on (they go to a new session once it
//! has closed); at its limit, if it is still at work, it is told to finish (`Happening::Reached`), and has ten minutes
//! more before it is closed. One with nothing to do then closes at once. A session is taken as stuck only when a turn
//! has said nothing for half an hour while nothing of it is seen at work: no tool use of its own under way, no subagent
//! (as `subagents` counts them), no background task.
//!
//! What a harness does, as Claude Code was seen to: every turn begins (`HarnessEvent::Began`) and ends with a result,
//! one turn at a time. A message sent between turns begins one; a message sent while a turn runs is taken into it, and
//! gets no turn of its own. It says when it takes each message (`Taken`). When one of its background tasks ends, the
//! news goes into the turn under way, or begins a turn after it, or one by itself if none runs. So a session is at work
//! while a message waits to be taken, while a turn runs, and while a background task runs; nothing is counted from the
//! notifications or the steps, which also come from its subagents.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use polybius_protocol::{Id, ToolUse};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Notify, mpsc, watch},
};

use crate::{
    harness::{HarnessEvent, OwnTools, Protocol},
    jobs::{Seat, step},
};

/// How long a session lives and waits.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long it may sit with nothing to do before it closes.
    pub idle: Duration,
    /// How long a turn may say nothing, while nothing of it is seen at work, before the session is taken as stuck, and
    /// closes.
    pub silent: Duration,
    /// How long it may live, from its spawn: none for no limit (the admin's setting, see `session_limit`).
    pub limit: Option<Duration>,
    /// How long before its limit it is told to round things up (if it is at work), and takes no more messages (they go
    /// to a new session).
    pub last_call: Duration,
    /// How long it has once its limit has come, told to finish, before it is closed (at once if it has nothing to do).
    pub overtime: Duration,
    /// How long a closing session has to answer and exit on its own before it is killed.
    pub grace: Duration,
    /// How long a message may take to be written to it.
    pub write: Duration,
    /// How often it checks whether it should close.
    pub tick: Duration,
    /// How long after its last request to its model a session waiting between turns on its background work (tasks,
    /// subagents) is pinged, to keep its context warm in its model's cache (see `warm_due`).
    pub warm_after: Duration,
    /// How long after its last real turn it is kept warm at most: past that, its cache is let go.
    pub warm_for: Duration,
}

/// The limits every session has (its `limit` is the admin's setting for the agent, these 3 hours until set).
pub const LIMITS: Limits = Limits {
    idle: Duration::from_secs(15 * 60),
    silent: Duration::from_secs(30 * 60),
    limit: Some(Duration::from_secs(3 * 60 * 60)),
    last_call: Duration::from_secs(20 * 60),
    overtime: Duration::from_secs(10 * 60),
    grace: Duration::from_secs(30),
    write: Duration::from_secs(30),
    tick: Duration::from_secs(30),
    // (Claude Code keeps its context in its model's cache for an hour after each request: pinged five minutes before,
    // it is read from the cache, at about a tenth of its price, rather than written into it again, at about twice.)
    warm_after: Duration::from_secs(55 * 60),
    warm_for: Duration::from_secs(4 * 60 * 60),
};

impl Limits {
    /// The limits of a session of the harness `kind`, with the admin's `limit` for its agent: every session's
    /// (`LIMITS`), but no ping to keep its context warm for Polybius's own harness, those pings being tuned to Claude
    /// Code's cache (kept an hour after each request, read again at a tenth of its price), which a provider's API need
    /// not have, nor price that way.
    pub fn of(kind: crate::harness::Kind, limit: Option<Duration>) -> Limits {
        let warm_for = match kind {
            crate::harness::Kind::ClaudeCode => LIMITS.warm_for,
            crate::harness::Kind::Polybius => Duration::ZERO,
        };
        Limits { limit, warm_for, ..LIMITS }
    }
}

/// What a session's event means to us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Happening {
    /// A turn began (its `init`), for a message or by itself. The first one means its session began.
    Turn,
    /// A message sent in was taken, into a turn of its own or the one under way.
    Taken,
    /// A tool use, in words ("Reading crates/server/src/work.rs"): its own, or a subagent's.
    Step(String),
    /// A turn's end: its answer, and whether it failed.
    Result { text: String, is_error: bool },
    /// Its background tasks changed: whether any are still running.
    Background { running: bool },
    /// A request of its own (not a subagent's) reported its context: how many tokens it held (see `rollover`).
    Context { tokens: u64 },
    /// A turn's end said the window its model works in, in tokens (see `rollover`).
    Window { tokens: u64 },
    /// Its harness compacted its context (see `HarnessEvent::Compacted`): by itself or asked (`trigger`), from about
    /// `before_tokens` tokens. (As it begins, it shows as a step, `jobs::COMPACTING`.)
    Compacted { trigger: String, before_tokens: u64 },
    /// Its harness's compaction failed, for the reason it gave (see `HarnessEvent::CompactingEnded`).
    CompactFailed { why: String },
    /// Its harness said something went wrong that ends nothing (see `HarnessEvent::Fault`).
    Fault { why: String },
    /// A request to the model, its own or a subagent's, and what it took (see `usage`).
    Spent(crate::harness::Spent),
    /// Its limit is near and it is at work: it is to be told to round things up, its limit coming at `ends_at` (a time,
    /// in milliseconds). Once at most.
    Nearing { ends_at: i64 },
    /// Its limit has come and it is still at work: it is to be told to finish now, before it is closed (`overtime`).
    Reached,
    /// The session closed: why, if it was closed (none: it exited on its own).
    Closed { why: Option<Why> },
    /// It waits between turns on its background work, and its context is about to leave its model's cache: it is to be
    /// pinged (`warm`), unless something else goes in first (see `warm_due`).
    Warm,
    /// Anything else.
    Other,
}

/// A session's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// The messages sent in and not taken yet.
    pub pending: u32,
    /// A turn runs: from its `init` to its `result`.
    pub running: bool,
    /// Background tasks are running.
    pub background: bool,
    /// Its session began.
    pub began: bool,
    /// The last time something happened.
    pub last: Instant,
    /// When it was spawned.
    pub spawned: Instant,
    /// It was found near its limit, at work (`Happening::Nearing`).
    pub warned: bool,
    /// It was found at work at its limit (`Happening::Reached`): it has its overtime to finish.
    pub finishing: bool,
    /// The last time it asked its model something (as far as its events say: a request measured, a turn's start or end).
    pub requested: Instant,
    /// The last time a turn of its own began that was not a ping to keep it warm (or it was spawned).
    pub active: Instant,
    /// Where a ping to keep it warm stands (see `warm`).
    pub warm: Warm,
}

/// Where a ping to keep a session's context warm stands (see `warm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warm {
    /// None is under way.
    No,
    /// One is due, and asked for (`Happening::Warm`).
    Due,
    /// One was written to it.
    Sent,
    /// It was taken, into a turn of its own: the turn is the ping's alone until something else goes in or it uses a
    /// tool.
    Taken,
}

impl State {
    pub fn new(now: Instant) -> Self {
        State {
            pending: 0,
            running: false,
            background: false,
            began: false,
            last: now,
            spawned: now,
            warned: false,
            finishing: false,
            requested: now,
            active: now,
            warm: Warm::No,
        }
    }

    /// Whether a turn under way, or a message waiting for one, is only a ping to keep it warm (not shown as at work).
    pub fn warming(&self) -> bool {
        matches!(self.warm, Warm::Sent | Warm::Taken)
    }

    /// Whether it has nothing to do: no message waiting, no turn running, no background task.
    pub fn idle(&self) -> bool {
        self.pending == 0 && !self.running && !self.background
    }
}

/// Why a session closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It had nothing to do for a while.
    Idle,
    /// A turn said nothing for too long, while nothing of it was seen at work.
    Silent,
    /// It reached its limit: with nothing to do, or at the end of its overtime.
    Limit,
    /// It was asked to end once idle, and is.
    Retired,
    /// It was stopped, and killed.
    Stopped,
    /// It rolled over (its context nearly full, see `rollover`): once its turn ended, with its overtime at most for its
    /// background tasks.
    Rolled,
    /// The server let it go for a restart, its keeper holding it on (see `keeper`): it did not close, and the server
    /// back from the restart takes it again.
    Released,
}

/// Why a message was not sent into a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// No session is live there.
    Gone,
    /// It is ending (closing, retiring, or near its limit): the message goes to a new one.
    Ending,
    /// No turn runs, and what was to go into one would begin one.
    NoTurn,
    /// The message could not be written to it.
    Failed(String),
    /// A ping to keep it warm is no longer due: a turn runs or a message waits.
    Busy,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Gone => f.write_str("no session is live there"),
            Refused::Ending => f.write_str("the session is ending"),
            Refused::NoTurn => f.write_str("no turn is under way"),
            Refused::Failed(problem) => write!(f, "the message could not be written: {problem}"),
            Refused::Busy => f.write_str("it is busy"),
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

/// Where a session's input goes: its process's own input, or its keeper (see `keeper`).
enum Input {
    Pipe(ChildStdin),
    Kept(crate::keeper::Input),
}

impl Input {
    async fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Input::Pipe(pipe) => {
                pipe.write_all(bytes).await?;
                pipe.flush().await
            }
            Input::Kept(keeper) => keeper.write(bytes).await,
        }
    }

    /// Asks the session to end: its input closes (a pipe's, as it is dropped).
    async fn close(self) {
        if let Input::Kept(keeper) = self {
            let _ = keeper.close().await;
        }
    }
}

/// Where a session's output comes from, and how its process is ended: its own (the server's child), or through its
/// keeper (see `keeper`).
enum Output {
    Pipe { child: Box<Child>, lines: Lines<BufReader<ChildStdout>> },
    Kept { link: crate::keeper::Link, input: crate::keeper::Input, ended: bool },
}

impl Output {
    /// Its next line, with its keeper's number for it (none from a pipe): none once it has ended. A keeper saying how
    /// the session's process ended keeps the end of its error output for the session.
    async fn next(&mut self, session: &Session) -> Option<(Option<u64>, String)> {
        match self {
            Output::Pipe { lines, .. } => lines.next_line().await.ok().flatten().map(|line| (None, line)),
            Output::Kept { link, ended, .. } => loop {
                if *ended {
                    return None;
                }
                match link.next().await {
                    Ok(Some(crate::keeper::From::Out(seq, line))) => return Some((Some(seq), line)),
                    Ok(Some(crate::keeper::From::Exit(_, stderr))) => {
                        *session.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = stderr.into_bytes();
                        *ended = true;
                    }
                    Ok(None) | Err(_) => {
                        *ended = true;
                    }
                }
            },
        }
    }

    /// The line numbered `seq` is taken (its keeper lets it go).
    async fn took(&self, seq: Option<u64>) {
        if let (Output::Kept { input, .. }, Some(seq)) = (self, seq) {
            let _ = input.ack(seq).await;
        }
    }

    /// Lets its process go on as it is, never killed for it (it is drained, see `drain`): its own child waited for in the
    /// background, or its keeper left to hold it.
    fn let_go(self) {
        match self {
            Output::Pipe { mut child, .. } => {
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
            }
            Output::Kept { .. } => {}
        }
    }

    /// Kills its process.
    fn kill(&mut self) {
        match self {
            Output::Pipe { child, .. } => {
                let _ = child.start_kill();
            }
            Output::Kept { input, .. } => {
                let input = input.clone();
                tokio::spawn(async move { input.kill().await });
            }
        }
    }

    /// Waits for its process to end, `within` at most, then kills it.
    async fn wait(&mut self, session: &Session, within: Duration) {
        match self {
            Output::Pipe { child, .. } => {
                if tokio::time::timeout(within, child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            }
            Output::Kept { .. } => {
                let ended = async { while self.next(session).await.is_some() {} };
                if tokio::time::timeout(within, ended).await.is_err() {
                    self.kill();
                }
            }
        }
    }
}

struct Session {
    seat: Seat,
    /// Whom it works for now: whose message it took last (see `works_for`).
    asker: std::sync::atomic::AtomicI64,
    /// Its limits (its `limit` changes with the admin's setting, see `set_limit`).
    limits: Mutex<Limits>,
    stdin: tokio::sync::Mutex<Option<Input>>,
    state: Mutex<State>,
    /// It is asked to end once idle, taking no more messages meanwhile.
    retiring: AtomicBool,
    /// It renews itself once idle (taken back from another version, see `renew_when_idle`): it closes then, as a
    /// retiring one does, but takes messages until then.
    renewing: AtomicBool,
    /// It is asked to roll over: to end once its turn ends, its background tasks having its overtime at most.
    rolling: AtomicBool,
    /// When it was first found rolling with no turn under way: its overtime runs from then.
    wrapped: Mutex<Option<Instant>>,
    /// A message waits for it to close, to start a fresh session (see `awaited`): ending, it shows at work, and rolling
    /// over it closes as soon as its turn ends, its background tasks ending with it.
    awaited: AtomicBool,
    stop: Notify,
    /// The server lets it go, its keeper holding it on (see `release`).
    release: Notify,
    /// Its keeper holds it, apart from the server (see `keeper`).
    kept: bool,
    /// Its keeper's process, when its socket said.
    keeper: Option<u32>,
    /// Its reader looks again at whether it should close.
    check: Notify,
    phase: watch::Sender<Phase>,
    /// The end of what it wrote on its error output.
    stderr: Mutex<Vec<u8>>,
    /// Its own tool uses under way in the turn that runs.
    tools: Mutex<OwnTools>,
    /// Its harness's protocol: what goes in on its input, what its output means.
    protocol: Mutex<Box<dyn Protocol>>,
    /// Its harness runs under the supervisor that drains it (see `drain`): where a drain's folders go, as its container
    /// shows them and on the server (see `supervised`).
    drains_to: Mutex<Option<(PathBuf, PathBuf)>>,
    /// Where its happenings go (for what it is told apart from its output: `relayed`).
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    /// Its background tasks as its harness last listed them, and the commands of Polybius's own tools its harness left
    /// running through the workspace tools' relay (see `relayed`): both count.
    listed: Mutex<Vec<crate::harness::BackgroundTask>>,
    relayed: Mutex<Vec<crate::harness::BackgroundTask>>,
}

impl Session {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn protocol(&self) -> std::sync::MutexGuard<'_, Box<dyn Protocol>> {
        self.protocol.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn limits(&self) -> Limits {
        *self.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tools(&self) -> std::sync::MutexGuard<'_, OwnTools> {
        self.tools.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Its harness's events with the commands its relay left running counted in (see `relayed`).
    fn with_relayed(&self, said: Vec<HarnessEvent>) -> Vec<HarnessEvent> {
        let relayed = self.relayed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let mut listed = self.listed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        counted_in(said, &relayed, &mut listed)
    }

    /// Whether something of it is seen at work beside its turn's words: a tool use of its own under way, or a subagent.
    fn working(&self) -> bool {
        self.tools().count() > 0 || crate::subagents::at_work_in(self.seat) > 0
    }

    /// Whether it closes once idle: it retires, or renews itself.
    fn ends_when_idle(&self) -> bool {
        self.retiring.load(Ordering::SeqCst) || self.renewing.load(Ordering::SeqCst)
    }

    /// Whether it should close now, and why.
    fn closing(&self, state: &State, now: Instant) -> Option<Why> {
        match closing(state, now, &self.limits(), self.working()) {
            None | Some(Why::Idle) if self.rolling.load(Ordering::SeqCst) => self.rolled(state, now),
            None if self.ends_when_idle() && state.idle() => Some(Why::Retired),
            why => why,
        }
    }

    /// Whether a session asked to roll over closes now: once its turn has ended, at once if it has nothing else to do,
    /// else once its overtime is over (its background tasks end with it then).
    fn rolled(&self, state: &State, now: Instant) -> Option<Why> {
        // (Its background commands go on through the rollover, drained, once no subagent of its runs: it need not
        // wait for them.)
        if !state.running && state.pending == 0 && self.drains() && crate::subagents::at_work_in(self.seat) == 0 {
            return Some(Why::Rolled);
        }
        let mut wrapped = self.wrapped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        rolled(state, &mut wrapped, now, self.limits().overtime, self.awaited.load(Ordering::SeqCst))
    }

    /// Where it would be drained (see `drain`), with the background commands it has running: none if it is not
    /// supervised, or has none.
    fn drain_of(&self) -> Option<((PathBuf, PathBuf), Vec<crate::harness::BackgroundTask>)> {
        let to = self.drains_to.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()?;
        let commands: Vec<crate::harness::BackgroundTask> = crate::subagents::tasks_in(self.seat)
            .into_iter()
            .map(|(task, _)| task)
            .filter(|t| t.kind == "local_bash")
            .collect();
        (!commands.is_empty()).then_some((to, commands))
    }

    /// Whether, closing now, it would be drained.
    fn drains(&self) -> bool {
        self.drain_of().is_some()
    }

    /// Whether a ping to keep its context warm is due now (see `warm_due`): marked as asked for if so. Never while it
    /// ends (rolling over, retiring or renewing itself) or before its session began.
    fn warm_now(&self, now: Instant) -> bool {
        if self.rolling.load(Ordering::SeqCst) || self.ends_when_idle() || *self.phase.borrow() != Phase::Began {
            return false;
        }
        let limits = self.limits();
        let mut state = self.state();
        if !warm_due(&state, now, &limits) {
            return false;
        }
        state.warm = Warm::Due;
        true
    }

    /// What its limit asks now, if anything: marked as done, to be said once.
    fn limit_due(&self, now: Instant) -> Option<Happening> {
        let limits = self.limits();
        let mut state = self.state();
        match due(&state, now, &limits)? {
            Due::Nearing(left) => {
                state.warned = true;
                let left = i64::try_from(left.as_millis()).unwrap_or(i64::MAX);
                Some(Happening::Nearing { ends_at: crate::db::now().saturating_add(left) })
            }
            Due::Reached => {
                state.warned = true;
                state.finishing = true;
                Some(Happening::Reached)
            }
        }
    }
}

static LIVE: LazyLock<Mutex<HashMap<Seat, Arc<Session>>>> = LazyLock::new(Default::default);

fn live() -> std::sync::MutexGuard<'static, HashMap<Seat, Arc<Session>>> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn find(seat: Seat) -> Option<Arc<Session>> {
    live().get(&seat).cloned()
}

/// Whether resident sessions are switched on (`POLYBIUS_AGENT_RESIDENT=1`); otherwise each message starts a process.
pub fn enabled() -> bool {
    std::env::var("POLYBIUS_AGENT_RESIDENT").is_ok_and(|v| v.trim() == "1")
}

/// Whether a place has a live session.
pub fn is_live(seat: Seat) -> bool {
    live().contains_key(&seat)
}

/// The seats with a live session.
pub fn live_seats() -> Vec<Seat> {
    live().keys().copied().collect()
}

/// Whether a place's live session is at work, as the last line it read says.
pub fn at_work(seat: Seat) -> bool {
    find(seat).is_some_and(|session| !session.state().idle())
}

/// Whether a place's live session has background tasks running (a subagent, a command), as the last line it read says.
pub fn in_background(seat: Seat) -> bool {
    find(seat).is_some_and(|session| session.state().background)
}

/// How long a place's live session has lived, its limit (none for no limit), and whether it is in its last minutes
/// (told to round things up, or to finish).
pub fn life(seat: Seat) -> Option<(Duration, Option<Duration>, bool)> {
    let session = find(seat)?;
    let state = *session.state();
    Some((Instant::now().saturating_duration_since(state.spawned), session.limits().limit, state.warned))
}

/// Whether a place's live session is held by its keeper, apart from the server (see `keeper`).
pub fn is_kept(seat: Seat) -> bool {
    find(seat).is_some_and(|session| session.kept)
}

/// The processes of the keepers holding the live sessions (see `keeper::sweep`).
pub fn keepers() -> std::collections::HashSet<u32> {
    live().values().filter_map(|session| session.keeper).collect()
}

/// A place's session closes once it has nothing to do, as a retired one does, without waiting for it (one taken back
/// after an update renews itself so: see `work::session::adopt`); until then it takes messages, so one whose background
/// tasks run for hours keeps answering meanwhile. Answers whether one was live there.
pub fn renew_when_idle(seat: Seat) -> bool {
    let Some(session) = find(seat) else { return false };
    session.renewing.store(true, Ordering::SeqCst);
    session.check.notify_one();
    true
}

/// Lets a place's kept session go, for a restart: it does not close, its keeper holding it on, and its happenings end
/// with `Happening::Closed { why: Some(Why::Released) }`. Waits until it has let it go. Answers whether one was kept
/// there.
pub async fn release(seat: Seat) -> bool {
    let Some(session) = find(seat).filter(|s| s.kept) else { return false };
    let mut phase = session.phase.subscribe();
    session.release.notify_one();
    let _ = phase.wait_for(|p| *p == Phase::Closed).await;
    true
}

/// What a session's state is, to keep for the server back from a restart (see `adopt`): its state, how long it has
/// lived, and its limit.
pub fn kept_state(seat: Seat) -> Option<(State, Duration, Option<Duration>)> {
    let session = find(seat)?;
    let state = *session.state();
    Some((state, Instant::now().saturating_duration_since(state.spawned), session.limits().limit))
}

/// Takes back a session its keeper held through a restart (on `socket`), in the state it was kept in (`state`, and how
/// long it had lived, `age`): its keeper says again what the server before had not taken.
#[allow(clippy::too_many_arguments)]
pub async fn adopt(
    seat: Seat,
    asker: Id,
    protocol: Box<dyn Protocol>,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    limits: Limits,
    socket: &std::path::Path,
    mut state: State,
    age: Duration,
) -> std::io::Result<()> {
    let now = Instant::now();
    state.spawned = now.checked_sub(age).unwrap_or(now);
    state.last = now;
    attach(seat, asker, protocol, events, limits, socket, state, true).await
}

/// A session's background commands that went on through its rollover (see `drain`): where their outputs and marks go
/// (as its container showed it, and on the server), and what each was.
#[derive(Debug, Clone)]
pub struct Drained {
    pub shown: PathBuf,
    pub host: PathBuf,
    pub commands: Vec<crate::harness::BackgroundTask>,
    /// The keeper that holds it on, if one does.
    pub keeper: Option<u32>,
}

/// The sessions drained as they rolled over, by seat, until their next session takes them (see `take_drained`).
static DRAINED: LazyLock<Mutex<HashMap<Seat, Drained>>> = LazyLock::new(Default::default);

/// A place's session runs under the supervisor that drains it (see `drain`): its drains' folders go in `shown` (as its
/// container shows it), which is `host` on the server.
pub fn supervised(seat: Seat, shown: PathBuf, host: PathBuf) {
    if let Some(session) = find(seat) {
        *session.drains_to.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((shown, host));
    }
}

/// Where a place's live session would be drained to, if it is supervised (see `supervised`).
pub fn drains_to(seat: Seat) -> Option<(PathBuf, PathBuf)> {
    find(seat).and_then(|session| session.drains_to.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
}

/// What a place's last session left running as it was drained, if it was (taken: once).
pub fn take_drained(seat: Seat) -> Option<Drained> {
    DRAINED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&seat)
}

/// How long a drained session's commands may go on, at most.
pub const DRAIN_HOURS: f64 = 24.0;

/// Whom a place's live session works for now.
pub fn asker(seat: Seat) -> Option<Id> {
    find(seat).map(|session| session.asker.load(Ordering::SeqCst))
}

/// A place's live session works for `asker` from now on (it took their message). Answers whether one is live there.
pub fn works_for(seat: Seat, asker: Id) -> bool {
    find(seat).inspect(|session| session.asker.store(asker, Ordering::SeqCst)).is_some()
}

/// What each live session is doing, read only: its place, whether a turn runs or a message waits for one, while a tool
/// use of its own is under way in the turn the kind of the latest begun, and how many subagents run (as `subagents`
/// counts them for its limit: never its background commands).
pub fn activity() -> Vec<(Seat, bool, Option<ToolUse>, usize)> {
    let sessions: Vec<(Seat, Arc<Session>)> = live().iter().map(|(seat, s)| (*seat, s.clone())).collect();
    sessions
        .into_iter()
        .map(|(seat, session)| {
            let state = *session.state();
            // (Rolling over, from its call to its close: said so, rather than its latest tool use.)
            let tool = if session.rolling.load(Ordering::SeqCst) {
                Some(ToolUse::Rolling)
            } else if state.running {
                session.tools().latest()
            } else {
                None
            };
            // (A ping to keep it warm is not work: the agent does not show at work for it. A message waiting for it to
            // close, to start a fresh one, is.)
            let awaited = session.awaited.load(Ordering::SeqCst);
            let turn = ((state.running || state.pending > 0) && !state.warming()) || awaited;
            (seat, turn, tool, crate::subagents::at_work_in(seat))
        })
        .collect()
}

/// Changes the limit of a place's live session (the admin changed the setting): it applies at once. One found at work
/// near its new limit is told so as usual (again, if it was told before); one already past it has its twenty minutes
/// to round things up from now, rather than being cut off. Returns whether a session was live there.
pub fn set_limit(seat: Seat, limit: Option<Duration>) -> bool {
    let Some(session) = find(seat) else { return false };
    {
        let mut limits = session.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = session.state();
        let age = Instant::now().saturating_duration_since(state.spawned);
        limits.limit = limit.map(|limit| limit.max(age.saturating_add(limits.last_call)));
        state.warned = false;
        state.finishing = false;
    }
    session.check.notify_one();
    true
}

/// Spawns a session for a place, working for `asker`, from a command the caller built (sandboxed, the harness's own
/// for a resident session, see `harness::Harness::launch`), its input and output through the harness's `protocol`,
/// with its limits (`LIMITS`, with the agent's own `limit`). Its happenings go to `events`. A seat has one session at
/// most (each agent its own in a place).
pub fn spawn(
    seat: Seat,
    asker: Id,
    mut command: Command,
    protocol: Box<dyn Protocol>,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    limits: Limits,
) -> std::io::Result<()> {
    if is_live(seat) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a session is already live here"));
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return Err(std::io::Error::other("the session's input or output is missing"));
    };
    let session =
        new_session(seat, asker, limits, protocol, Input::Pipe(stdin), State::new(Instant::now()), events.clone());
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
    live().insert(seat, session.clone());
    let output = Output::Pipe { child: Box::new(child), lines: BufReader::new(stdout).lines() };
    tokio::spawn(run(seat, output, session, events));
    Ok(())
}

/// A session's state and ways in, as `spawn` and `spawn_kept` make it.
fn new_session(
    seat: Seat,
    asker: Id,
    limits: Limits,
    protocol: Box<dyn Protocol>,
    input: Input,
    state: State,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
) -> Arc<Session> {
    let kept = matches!(input, Input::Kept(_));
    let keeper = match &input {
        Input::Kept(input) => input.pid(),
        Input::Pipe(_) => None,
    };
    Arc::new(Session {
        seat,
        asker: std::sync::atomic::AtomicI64::new(asker),
        limits: Mutex::new(limits),
        stdin: tokio::sync::Mutex::new(Some(input)),
        state: Mutex::new(state),
        retiring: AtomicBool::new(false),
        renewing: AtomicBool::new(false),
        rolling: AtomicBool::new(false),
        wrapped: Mutex::new(None),
        awaited: AtomicBool::new(false),
        stop: Notify::new(),
        release: Notify::new(),
        kept,
        keeper,
        check: Notify::new(),
        phase: watch::Sender::new(Phase::Starting),
        stderr: Mutex::new(Vec::new()),
        tools: Mutex::new(OwnTools::default()),
        protocol: Mutex::new(protocol),
        drains_to: Mutex::new(None),
        events,
        listed: Mutex::new(Vec::new()),
        relayed: Mutex::new(Vec::new()),
    })
}

/// Spawns a session as `spawn` does, but kept apart from the server by a keeper listening on `socket` (see `keeper`):
/// it lives on through the server's restarts.
pub async fn spawn_kept(
    seat: Seat,
    asker: Id,
    command: &Command,
    protocol: Box<dyn Protocol>,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    limits: Limits,
    socket: &std::path::Path,
) -> std::io::Result<()> {
    if is_live(seat) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a session is already live here"));
    }
    crate::keeper::launch(command, socket).await.map_err(std::io::Error::other)?;
    attach(seat, asker, protocol, events, limits, socket, State::new(Instant::now()), false).await
}

/// Takes a session its keeper holds (on `socket`), as `spawn_kept` leaves it or as a restart found it (`adopted`: its
/// state as it was kept, `state`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn attach(
    seat: Seat,
    asker: Id,
    protocol: Box<dyn Protocol>,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    limits: Limits,
    socket: &std::path::Path,
    state: State,
    adopted: bool,
) -> std::io::Result<()> {
    let (link, version) = crate::keeper::Link::connect(socket).await?;
    if version != crate::keeper::VERSION {
        return Err(std::io::Error::other(format!("its keeper speaks version {version} of the protocol")));
    }
    let input = link.input();
    let session = new_session(seat, asker, limits, protocol, Input::Kept(input.clone()), state, events.clone());
    if adopted {
        session.phase.send_replace(Phase::Began);
    }
    {
        let mut live = live();
        if live.contains_key(&seat) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a session is already live here"));
        }
        live.insert(seat, session.clone());
    }
    let output = Output::Kept { link, input, ended: false };
    tokio::spawn(run(seat, output, session, events));
    Ok(())
}

/// Spawns a session as `spawn` does, with Claude Code's protocol (for the tests, which run a stand-in for it).
#[cfg(test)]
pub fn spawn_with(
    seat: Seat,
    asker: Id,
    command: Command,
    events: mpsc::UnboundedSender<(Seat, Happening)>,
    limits: Limits,
) -> std::io::Result<()> {
    use crate::harness::Harness;
    let protocol = crate::harness::claude_code::ClaudeCode::at(std::path::Path::new("claude")).protocol(true);
    spawn(seat, asker, command, protocol, events, limits)
}

/// Sends a message to a place's session, as its harness reads one. A session about to close (idle too long, stuck,
/// retiring, rolling over, or near its limit) takes none: the message goes to a new session.
pub async fn send(seat: Seat, text: &str) -> Result<(), Refused> {
    write(seat, text, false, false).await
}

/// Tells a place's session something of Polybius's own (that a restart waits, that its limit nears), as a message.
/// Unlike a message, it goes in even near the session's limit, or while it retires: only a session closing takes none.
pub async fn tell(seat: Seat, text: &str) -> Result<(), Refused> {
    write(seat, text, true, false).await
}

/// Tells a place's session something of Polybius's own as `tell` does, but only into the turn under way: refused
/// (`Refused::NoTurn`) if none runs, so it never begins one.
pub async fn slip(seat: Seat, text: &str) -> Result<(), Refused> {
    write(seat, text, true, true).await
}

/// Pings a place's session to keep its context warm in its model's cache (`text`, Polybius's own word, asking for
/// nothing), as `Happening::Warm` asked: only if it is still due, no turn running and no message waiting (else
/// `Refused::Busy`). Its turn does not show the agent at work.
pub async fn warm(seat: Seat, text: &str) -> Result<(), Refused> {
    let refused = write_as(seat, text, Kind::Warm).await;
    if refused.is_err() {
        cool(seat);
    }
    refused
}

/// Asks a place's session to compact its context now, with its harness's command for it (`command`, written as it is,
/// unstamped: see `context::idle_compaction`): only while no turn runs and no message waits (else `Refused::Busy`), and
/// never into a session ending.
pub async fn compact(seat: Seat, command: &str) -> Result<(), Refused> {
    write_as(seat, command, Kind::Command).await
}

/// A ping to keep a place's session warm, asked for (`Happening::Warm`), is not sent: it is due again at the next look.
pub fn cool(seat: Seat) {
    if let Some(session) = find(seat) {
        let mut state = session.state();
        if state.warm == Warm::Due {
            state.warm = Warm::No;
        }
    }
}

/// Whether a place's session is ending (rolling over, or retiring): it takes no more work, and closes once it has
/// finished what it was doing.
pub fn ending(seat: Seat) -> bool {
    find(seat).is_some_and(|session| session.rolling.load(Ordering::SeqCst) || session.retiring.load(Ordering::SeqCst))
}

/// A message waits for a place's ending session to close (it took none, see `ending`), to start a fresh one: the
/// session shows at work meanwhile, and one rolling over closes as soon as its turn ends (see `rolled`).
pub fn awaited(seat: Seat) {
    if let Some(session) = find(seat) {
        session.awaited.store(true, Ordering::SeqCst);
        session.check.notify_one();
    }
}

/// Asks a place's session to roll over (see `rollover`): it takes no more messages, and closes once its turn ends (its
/// background tasks have its overtime, unless a message waits for it to close). Returns whether one was live.
pub fn roll(seat: Seat) -> bool {
    let Some(session) = find(seat) else { return false };
    session.rolling.store(true, Ordering::SeqCst);
    session.check.notify_one();
    true
}

/// Writes one message to a place's session, as its harness reads it: a message (refused near its limit, while it
/// retires, or while it rolls over), or Polybius's own word (`ours`), only into a turn under way (`turn_only`) or not.
async fn write(seat: Seat, text: &str, ours: bool, turn_only: bool) -> Result<(), Refused> {
    let kind = match (ours, turn_only) {
        (false, _) => Kind::Message,
        (true, false) => Kind::Ours,
        (true, true) => Kind::IntoTurn,
    };
    write_as(seat, text, kind).await
}

/// What is written into a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A message: refused near its limit, while it retires, or while it rolls over.
    Message,
    /// Polybius's own word, which goes in even then.
    Ours,
    /// Polybius's own word, only into a turn under way.
    IntoTurn,
    /// A ping to keep it warm, only while it is still due (see `warm`).
    Warm,
    /// A command to its harness, written as it is, only while nothing runs or waits (see `compact`).
    Command,
}

/// Writes one message to a place's session, as its harness reads it, of its kind (see `Kind`).
async fn write_as(seat: Seat, text: &str, kind: Kind) -> Result<(), Refused> {
    let ours = !matches!(kind, Kind::Message | Kind::Command);
    let turn_only = kind == Kind::IntoTurn;
    let Some(session) = find(seat) else { return Err(Refused::Gone) };
    let limits = session.limits();
    // (Stamped with the server's time, as everything put into an agent's context; a command is not, or it would not be
    // read as one.)
    let stamped = if kind == Kind::Command { text.to_owned() } else { crate::whereabouts::as_written(text) };
    let line = session.protocol().input(&stamped);
    // (A write that hangs, its session no longer reading, is cut off in time, so neither waits for long.)
    let Ok(mut stdin) = tokio::time::timeout(limits.write, session.stdin.lock()).await else {
        return Err(Refused::Failed("another message is still being written".into()));
    };
    let Some(pipe) = stdin.as_mut() else { return Err(Refused::Ending) };
    // Looked at under the input's lock, which a closing session takes first: a message is either taken, and
    // answered, or refused.
    {
        let now = Instant::now();
        let now_state = *session.state();
        let closing = session.closing(&now_state, now).is_some();
        let mut state = session.state();
        let last_call = limits
            .limit
            .is_some_and(|limit| now.saturating_duration_since(state.spawned) >= limit.saturating_sub(limits.last_call));
        let ending = session.retiring.load(Ordering::SeqCst) || session.rolling.load(Ordering::SeqCst);
        if closing || (!ours && (last_call || ending)) {
            return Err(Refused::Ending);
        }
        if turn_only && !state.running {
            return Err(Refused::NoTurn);
        }
        if kind == Kind::Warm && (state.running || state.pending > 0 || state.warm != Warm::Due) {
            return Err(Refused::Busy);
        }
        if kind == Kind::Command && (state.running || state.pending > 0) {
            return Err(Refused::Busy);
        }
        // (Counted before it is written, so a quick answer finds it counted. Anything else that goes in makes the turn
        // more than a ping.)
        state.pending += 1;
        state.last = now;
        state.warm = if kind == Kind::Warm { Warm::Sent } else { Warm::No };
    }
    let written = tokio::time::timeout(limits.write, pipe.send(&line)).await;
    let problem = match written {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "it took too long".to_owned(),
    };
    let mut state = session.state();
    state.pending = state.pending.saturating_sub(1);
    if kind == Kind::Warm {
        state.warm = Warm::No;
    }
    Err(Refused::Failed(problem))
}

/// Stops a place's session now (its process is killed). Returns whether one was live.
pub fn stop(seat: Seat) -> bool {
    match find(seat) {
        Some(session) => {
            // (The permit is kept if the session is not waiting right now.)
            session.stop.notify_one();
            true
        }
        None => false,
    }
}

/// Stops a place's session, and waits until it has closed.
pub async fn close(seat: Seat) {
    let Some(session) = find(seat) else { return };
    session.stop.notify_one();
    let mut phase = session.phase.subscribe();
    let _ = phase.wait_for(|p| *p == Phase::Closed).await;
}

/// Asks a place's session to end once it is idle (its turns answered, its background tasks done), taking no more
/// messages meanwhile, and waits until it has closed.
pub async fn retire(seat: Seat) {
    let Some(session) = find(seat) else { return };
    session.retiring.store(true, Ordering::SeqCst);
    session.check.notify_one();
    let mut phase = session.phase.subscribe();
    let _ = phase.wait_for(|p| *p == Phase::Closed).await;
}

/// Waits until a place's session begins; false if it closed first (or there is none).
pub async fn began(seat: Seat) -> bool {
    let Some(session) = find(seat) else { return false };
    let mut phase = session.phase.subscribe();
    matches!(phase.wait_for(|p| *p != Phase::Starting).await.map(|p| *p), Ok(Phase::Began))
}

/// What a happening changes in a session's state: a turn runs from its `init` to its `result`, and a message waits
/// until it is taken.
pub fn apply(state: &mut State, happening: &Happening, now: Instant) {
    state.last = now;
    match happening {
        Happening::Turn => {
            state.began = true;
            state.running = true;
            state.requested = now;
            if !state.warming() {
                state.active = now;
            }
        }
        Happening::Taken => {
            state.pending = state.pending.saturating_sub(1);
            // (The ping taken, then anything else taken with it: the turn is more than a ping.)
            state.warm = match state.warm {
                Warm::Sent => Warm::Taken,
                Warm::Taken => Warm::No,
                warm => warm,
            };
        }
        Happening::Result { .. } => {
            state.running = false;
            state.requested = now;
            if state.warming() {
                state.warm = Warm::No;
            }
        }
        Happening::Background { running } => state.background = *running,
        Happening::Context { .. } => state.requested = now,
        Happening::Step(_)
        | Happening::Window { .. }
        | Happening::Compacted { .. }
        | Happening::CompactFailed { .. }
        | Happening::Fault { .. }
        | Happening::Spent(_)
        | Happening::Nearing { .. }
        | Happening::Reached
        | Happening::Closed { .. }
        | Happening::Warm
        | Happening::Other => {}
    }
}

/// Whether a session is to be pinged now to keep its context warm in its model's cache: it waits between turns on its
/// background work (tasks or subagents, whose end begins a turn that reads its whole context again), no message waits,
/// its last request was `warm_after` ago, its last real turn less than `warm_for` ago, and it is not near its limit.
/// An idle session never is (it closes, and its cache is let go).
pub fn warm_due(state: &State, now: Instant, limits: &Limits) -> bool {
    if !state.background || state.running || state.pending > 0 || state.warm != Warm::No || state.warned {
        return false;
    }
    if let Some(limit) = limits.limit
        && now.saturating_duration_since(state.spawned) >= limit.saturating_sub(limits.last_call)
    {
        return false;
    }
    now.saturating_duration_since(state.requested) >= limits.warm_after
        && now.saturating_duration_since(state.active) < limits.warm_for
}

/// Whether a session should close now, and why. `working`: something of it is seen at work beside its turn's words (a
/// tool use of its own under way, a subagent), so it is not stuck however long it says nothing.
pub fn closing(state: &State, now: Instant, limits: &Limits, working: bool) -> Option<Why> {
    if let Some(limit) = limits.limit {
        let age = now.saturating_duration_since(state.spawned);
        // At its limit it closes if it has nothing to do, else once its overtime is over.
        if age >= limit.saturating_add(limits.overtime) || (age >= limit && state.idle()) {
            return Some(Why::Limit);
        }
    }
    if state.background {
        return None;
    }
    let quiet = now.saturating_duration_since(state.last);
    if state.idle() && quiet >= limits.idle {
        return Some(Why::Idle);
    }
    // (A turn says something often; one silent this long, with nothing of it at work, has ended without a result, or
    // is stuck.)
    if (state.running || state.pending > 0) && !working && quiet >= limits.silent {
        return Some(Why::Silent);
    }
    None
}

/// Whether a session asked to roll over closes now (see `Session::rolled`): at once if it has nothing to do, else once
/// `overtime` has passed since it was first seen with no turn under way (`wrapped`, set then), or as soon as its turn
/// has ended when a message waits for it to close (`awaited`: someone waits, which outweighs its background tasks). A
/// message counted as waiting does not hold that clock back: one its harness never said it took would otherwise keep a
/// session with background tasks from ever rolling over (it takes no more messages meanwhile, so none should be
/// waiting).
fn rolled(state: &State, wrapped: &mut Option<Instant>, now: Instant, overtime: Duration, awaited: bool) -> Option<Why> {
    if wrapped.is_none() && !state.running {
        *wrapped = Some(now);
    }
    let over = wrapped.is_some_and(|since| now.saturating_duration_since(since) >= overtime);
    (state.idle() || over || (awaited && !state.running)).then_some(Why::Rolled)
}

/// What a session's limit asks of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Its limit is near (this long from now): it is to round things up.
    Nearing(Duration),
    /// Its limit has come: it is to finish now.
    Reached,
}

/// What a session's limit asks of it now, if anything: only of a session at work, and each once (a session with
/// nothing to do at its limit closes instead, see `closing`).
pub fn due(state: &State, now: Instant, limits: &Limits) -> Option<Due> {
    let limit = limits.limit?;
    if state.idle() || state.finishing {
        return None;
    }
    let age = now.saturating_duration_since(state.spawned);
    if age >= limit {
        return Some(Due::Reached);
    }
    if !state.warned && age >= limit.saturating_sub(limits.last_call) {
        return Some(Due::Nearing(limit - age));
    }
    None
}

/// What a harness's events mean to a session: each one at most one happening (a tool use, its own or a subagent's,
/// in words).
pub fn happenings(events: Vec<HarnessEvent>) -> Vec<Happening> {
    events
        .into_iter()
        // (Its background tasks' list is the ledger's: `subagents::took`.)
        .filter(|event| !matches!(event, HarnessEvent::Tasks(_)))
        .map(|event| match event {
            HarnessEvent::Began => Happening::Turn,
            HarnessEvent::Taken => Happening::Taken,
            HarnessEvent::Tool { kind, .. } => Happening::Step(step(&kind)),
            HarnessEvent::Background { running } => Happening::Background { running },
            HarnessEvent::Usage { context } => Happening::Context { tokens: context },
            HarnessEvent::Window { tokens } => Happening::Window { tokens },
            HarnessEvent::Compacting => Happening::Step(crate::jobs::COMPACTING.to_owned()),
            HarnessEvent::Compacted { trigger, before_tokens } => Happening::Compacted { trigger, before_tokens },
            HarnessEvent::CompactingEnded { error: Some(why) } => Happening::CompactFailed { why },
            HarnessEvent::Fault { text } => Happening::Fault { why: text },
            HarnessEvent::Spent(spent) => Happening::Spent(spent),
            HarnessEvent::Result { text, is_error } => Happening::Result { text: text.trim().to_owned(), is_error },
            HarnessEvent::ToolDone { .. }
            | HarnessEvent::CompactingEnded { error: None }
            | HarnessEvent::Subagent(_)
            | HarnessEvent::Tasks(_)
            | HarnessEvent::Other => Happening::Other,
        })
        .collect()
}

/// Takes one line of a session's output: its state follows, and what it means goes to `events`. Any line it writes
/// shows it alive.
fn take(session: &Session, seat: Seat, line: &str, events: &mpsc::UnboundedSender<(Seat, Happening)>) {
    session.state().last = Instant::now();
    let said = session.protocol().read(line);
    let said = session.with_relayed(said);
    take_events(session, seat, said, events);
}

/// The commands of Polybius's own tools that a harness of a subscription left running through the workspace tools'
/// relay, in the session of `seat`, as the relay lists them when they change (see `agent_tools::OwnTools`): counted
/// with the harness's own background tasks, so the session is at work while they run, and a rollover or a retirement
/// waits for them as it waits for the harness's own.
pub fn relayed(seat: Seat, tasks: Vec<crate::harness::BackgroundTask>) {
    let Some(session) = find(seat) else { return };
    *session.relayed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = tasks;
    let listed = session.listed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let said = session.with_relayed(vec![HarnessEvent::Tasks(listed)]);
    take_events(&session, seat, said, &session.events.clone());
}

/// A harness's events (`said`) with the commands its relay left running (`relayed`) counted in: its list of background
/// tasks theirs and the relay's, and running while any of them is. The harness's own last list is kept in `listed`, for
/// when the relay's changes (its events then being that list again).
fn counted_in(
    said: Vec<HarnessEvent>,
    relayed: &[crate::harness::BackgroundTask],
    listed: &mut Vec<crate::harness::BackgroundTask>,
) -> Vec<HarnessEvent> {
    let mut out = Vec::with_capacity(said.len() + 1);
    for event in said {
        match event {
            HarnessEvent::Tasks(tasks) => {
                let running = !tasks.is_empty() || !relayed.is_empty();
                listed.clone_from(&tasks);
                // (Whether any runs goes once, before the list, as the harness says it.)
                out.retain(|e| !matches!(e, HarnessEvent::Background { .. }));
                out.push(HarnessEvent::Background { running });
                out.push(HarnessEvent::Tasks(tasks.into_iter().chain(relayed.iter().cloned()).collect()));
            }
            HarnessEvent::Background { running } => {
                out.push(HarnessEvent::Background { running: running || !relayed.is_empty() });
            }
            other => out.push(other),
        }
    }
    out
}

/// What a session's harness and its relay said, as one session's events.
fn take_events(session: &Session, seat: Seat, said: Vec<HarnessEvent>, events: &mpsc::UnboundedSender<(Seat, Happening)>) {
    for event in &said {
        crate::subagents::took(seat, event);
        session.tools().took(event);
    }
    for happening in happenings(said) {
        // (A turn starts and ends with none of its tool uses under way, whatever was missed.)
        if matches!(happening, Happening::Turn | Happening::Result { .. }) {
            session.tools().clear();
        }
        let (idle, first) = {
            let mut state = session.state();
            let first = happening == Happening::Turn && !state.began;
            apply(&mut state, &happening, Instant::now());
            (state.idle(), first)
        };
        // (A retiring session, or one rolling over, that has nothing left to do closes now.)
        if idle && (session.ends_when_idle() || session.rolling.load(Ordering::SeqCst)) {
            session.check.notify_one();
        }
        if first {
            session.phase.send_replace(Phase::Began);
        }
        if happening != Happening::Other {
            let _ = events.send((seat, happening));
        }
    }
}

/// Whether a session should close now, and why; if not, what its limit asks of it goes to `events`.
fn look(session: &Session, seat: Seat, events: &mpsc::UnboundedSender<(Seat, Happening)>) -> Option<Why> {
    let now = Instant::now();
    let state = *session.state();
    let why = session.closing(&state, now);
    if why.is_none()
        && let Some(happening) = session.limit_due(now)
    {
        let _ = events.send((seat, happening));
    }
    if why.is_none() && session.warm_now(now) {
        let _ = events.send((seat, Happening::Warm));
    }
    why
}

/// Reads a session's events until it exits or closes, keeps its state, and closes it when due.
async fn run(seat: Seat, mut output: Output, session: Arc<Session>, events: mpsc::UnboundedSender<(Seat, Happening)>) {
    let limits = session.limits();
    let mut tick = tokio::time::interval(limits.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (why, stdin) = loop {
        // (What it has written already is read before it looks at whether to close: a background task's end and the
        // turn it begins for it come together, and it is idle only in between.)
        let due = tokio::select! {
            biased;
            () = session.stop.notified() => Some(Why::Stopped),
            () = session.release.notified(), if session.kept => Some(Why::Released),
            line = output.next(&session) => {
                let Some((seq, line)) = line else { break (None, session.stdin.lock().await.take()) };
                take(&session, seat, &line, &events);
                output.took(seq).await;
                None
            }
            () = session.check.notified() => look(&session, seat, &events),
            _ = tick.tick() => look(&session, seat, &events),
        };
        let Some(why) = due else { continue };
        // Let go for a restart: its keeper holds it on, as it is (nothing closed, nothing killed).
        if why == Why::Released {
            {
                let mut live = live();
                if live.get(&seat).is_some_and(|s| Arc::ptr_eq(s, &session)) {
                    live.remove(&seat);
                }
            }
            tracing::info!("The agent's session in channel {} is let go for a restart, its keeper holding it", seat.place.0);
            session.phase.send_replace(Phase::Closed);
            let _ = events.send((seat, Happening::Closed { why: Some(why) }));
            return;
        }
        // Stopped, it is killed now, which also ends a write under way. Otherwise its input is taken only between
        // messages: one being written is taken (it made the session busy again), and the session looked at again.
        if why == Why::Stopped {
            output.kill();
            break (Some(why), session.stdin.lock().await.take());
        }
        let Ok(mut stdin) = session.stdin.try_lock() else {
            if matches!(why, Why::Limit | Why::Silent | Why::Rolled) {
                output.kill();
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
    // Rolled over with commands still running in the background: drained, the harness goes and they go on (see `drain`),
    // its container let go as it is.
    let mut stdin = stdin;
    if why == Some(Why::Rolled)
        && let Some(((shown, host), commands)) = session.drain_of()
        && let Some(input) = stdin.as_mut()
    {
        let name = format!("{}-{}-{}", seat.place.0, seat.place.1.unwrap_or(0), crate::db::now());
        let (shown, host) = (shown.join(&name), host.join(&name));
        let ids: Vec<String> = commands.iter().map(|c| c.id.clone()).collect();
        if input.send(crate::drain::line(&shown, &ids, DRAIN_HOURS).as_bytes()).await.is_ok() {
            tracing::info!(
                "The agent's session in channel {} rolled over with {} command(s) running: drained, they go on",
                seat.place.0,
                commands.len()
            );
            output.let_go();
            DRAINED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(seat, Drained { shown, host, commands, keeper: session.keeper });
            {
                let mut live = live();
                if live.get(&seat).is_some_and(|s| Arc::ptr_eq(s, &session)) {
                    live.remove(&seat);
                }
            }
            crate::subagents::ended(seat);
            session.phase.send_replace(Phase::Closed);
            let _ = events.send((seat, Happening::Closed { why }));
            return;
        }
    }
    // Closing its input asks it to end. It has a while to answer what it was given and exit, its output still read;
    // then it is killed.
    if let Some(stdin) = stdin {
        stdin.close().await;
    }
    let draining = async {
        while let Some((seq, line)) = output.next(&session).await {
            take(&session, seat, &line, &events);
            output.took(seq).await;
        }
    };
    if tokio::time::timeout(limits.grace, draining).await.is_err() {
        output.kill();
    }
    output.wait(&session, limits.grace).await;
    let began = session.state().began;
    match why {
        Some(why) => tracing::info!("The agent's session in channel {} closed ({why:?})", seat.place.0),
        None => {
            let stderr = String::from_utf8_lossy(&session.stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
                .lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("no output")
                .to_owned();
            let when = if began { "" } else { " before its session began" };
            tracing::warn!("The agent's session in channel {} ended on its own{when}: {stderr}", seat.place.0);
        }
    }
    {
        let mut live = live();
        if live.get(&seat).is_some_and(|s| Arc::ptr_eq(s, &session)) {
            live.remove(&seat);
        }
    }
    // (Its subagents ended with it.)
    crate::subagents::ended(seat);
    session.phase.send_replace(Phase::Closed);
    let _ = events.send((seat, Happening::Closed { why }));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::Value;

    /// What a line of Claude Code's means to a session (read through its driver, see `harness::claude_code`).
    fn parse(line: &str) -> Vec<Happening> {
        happenings(crate::harness::claude_code::tests::read(line))
    }

    /// How many of its own tool uses a line of Claude Code's begins and ends (none for a line that holds neither).
    fn tool_calls(line: &str) -> Option<(usize, usize)> {
        let events = crate::harness::claude_code::tests::read(line);
        Some(crate::harness::claude_code::tests::own_tools(&events)).filter(|(began, ended)| began + ended > 0)
    }

    /// A user message, as the line Claude Code reads on its input (without the line's end).
    fn user_line(text: &str) -> String {
        use crate::harness::Harness;
        let code = crate::harness::claude_code::ClaudeCode::at(std::path::Path::new("claude"));
        String::from_utf8(code.protocol(true).input(text)).unwrap().trim_end_matches('\n').to_owned()
    }

    pub(crate) fn state(place: Seat) -> Option<State> {
        find(place).map(|session| *session.state())
    }

    #[test]
    fn the_commands_a_relay_left_running_count_with_the_harnesss_own() {
        use crate::harness::BackgroundTask;
        let task = |id: &str| BackgroundTask { id: id.into(), kind: "local_bash".into(), description: id.into() };
        let mut listed = Vec::new();
        // The harness says none run, but the relay's does: the session is still at work, and lists it.
        let said = vec![HarnessEvent::Background { running: false }, HarnessEvent::Tasks(Vec::new())];
        let out = counted_in(said, &[task("r1")], &mut listed);
        assert_eq!(out, [HarnessEvent::Background { running: true }, HarnessEvent::Tasks(vec![task("r1")])]);
        // The harness's own are kept, and come again when the relay's list changes.
        let said = vec![HarnessEvent::Background { running: true }, HarnessEvent::Tasks(vec![task("b1")])];
        counted_in(said, &[], &mut listed);
        assert_eq!(listed, [task("b1")]);
        let again = counted_in(vec![HarnessEvent::Tasks(listed.clone())], &[task("r2")], &mut listed);
        assert_eq!(again, [HarnessEvent::Background { running: true }, HarnessEvent::Tasks(vec![task("b1"), task("r2")])]);
        // None anywhere: none run.
        let none = counted_in(vec![HarnessEvent::Tasks(Vec::new())], &[], &mut listed);
        assert_eq!(none, [HarnessEvent::Background { running: false }, HarnessEvent::Tasks(Vec::new())]);
        // No ping keeps Polybius's own harness's cache warm.
        let native = Limits::of(crate::harness::Kind::Polybius, None);
        let mut state = State::new(Instant::now());
        state.background = true;
        state.began = true;
        let later = Instant::now() + LIMITS.warm_after + Duration::from_secs(1);
        assert!(!warm_due(&state, later, &native));
        assert!(warm_due(&state, later, &Limits::of(crate::harness::Kind::ClaudeCode, None)));
    }

    #[test]
    fn events_in_words() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Let me look."},
            {"type":"tool_use","name":"Read","input":{"file_path":"/workspace/x/src/a.rs"}},
            {"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#
            .replace('\n', "");
        let got = parse(&line);
        assert_eq!(got.len(), 2);
        assert!(matches!(&got[0], Happening::Step(s) if s.starts_with("Reading")));
        assert!(matches!(&got[1], Happening::Step(_)));

        assert_eq!(
            parse(r#"{"type":"result","subtype":"success","is_error":false,"result":"Done."}"#),
            vec![Happening::Result { text: "Done.".into(), is_error: false }]
        );
        assert_eq!(
            parse(r#"{"type":"result","is_error":true,"result":"Failed."}"#),
            vec![Happening::Result { text: "Failed.".into(), is_error: true }]
        );
        assert_eq!(
            parse(r#"{"type":"result","is_error":true,"errors":["one","two"]}"#),
            vec![Happening::Result { text: "one; two".into(), is_error: true }]
        );
        // (Shapes as Claude Code gives them.)
        let notification = r#"{"type": "system", "subtype": "task_notification", "task_id": "b1", "status": "completed", "summary": "Background command completed (exit code 0)"}"#;
        assert_eq!(parse(notification), vec![Happening::Other]);
        let echo = r#"{"type": "user", "message": {"role": "user", "content": "Say hello."}, "parent_tool_use_id": null, "isReplay": true}"#;
        assert_eq!(parse(echo), vec![Happening::Taken]);
        let news = r#"{"type": "user", "message": {"role": "user", "content": "<task-notification>"}, "parent_tool_use_id": null, "isReplay": true, "origin": {"kind": "task-notification", "producer": "session-task"}}"#;
        assert_eq!(parse(news), vec![Happening::Other]);
        let output = r#"{"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}, "parent_tool_use_id": null}"#;
        assert_eq!(parse(output), vec![Happening::Other]);
        let running = r#"{"type": "system", "subtype": "background_tasks_changed", "tasks": [{"task_id": "b1", "run_id": "r1", "task_type": "local_bash", "description": "Sleep 8 seconds"}]}"#;
        assert_eq!(parse(running), vec![Happening::Background { running: true }]);
        let none = r#"{"type": "system", "subtype": "background_tasks_changed", "tasks": []}"#;
        assert_eq!(parse(none), vec![Happening::Background { running: false }]);
        let started = r#"{"type": "system", "subtype": "task_started", "task_id": "b1", "is_backgrounded": true}"#;
        assert_eq!(parse(started), vec![Happening::Other]);
        let updated = r#"{"type": "system", "subtype": "task_updated", "task_id": "b1", "patch": {"status": "completed"}}"#;
        assert_eq!(parse(updated), vec![Happening::Other]);
        let thinking =
            r#"{"type": "system", "subtype": "thinking_tokens", "estimated_tokens": 50, "estimated_tokens_delta": 50}"#;
        assert_eq!(parse(thinking), vec![Happening::Other]);
        // Its context compacted: a step as it begins, then what it held before.
        let compacting = r#"{"type": "system", "subtype": "status", "status": "compacting", "session_id": "s"}"#;
        assert_eq!(parse(compacting), vec![Happening::Step(crate::jobs::COMPACTING.into())]);
        let compacted = r#"{"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "auto", "pre_tokens": 900000}}"#;
        assert_eq!(parse(compacted), vec![Happening::Compacted { trigger: "auto".into(), before_tokens: 900_000 }]);
        // Its compaction failed: why, for the server's log; ended otherwise, nothing more.
        let failed = r#"{"type": "system", "subtype": "status", "status": null, "compact_error": "the model wrote no summary"}"#;
        assert_eq!(parse(failed), vec![Happening::CompactFailed { why: "the model wrote no summary".into() }]);
        assert_eq!(parse(r#"{"type": "system", "subtype": "status", "status": null}"#), vec![Happening::Other]);
        // Something gone wrong in Polybius's own harness that ends nothing: for the server's log.
        let fault = r#"{"type": "system", "subtype": "harness_error", "error": "lines 3 of its file could not be read"}"#;
        assert_eq!(parse(fault), vec![Happening::Fault { why: "lines 3 of its file could not be read".into() }]);
        assert_eq!(parse(r#"{"type":"system","subtype":"init","session_id":"s"}"#), vec![Happening::Turn]);
        assert_eq!(parse("not an event"), Vec::new());
    }

    #[test]
    fn own_tool_uses_are_counted() {
        // Its own tool uses, and their results; a subagent's are not counted.
        let uses = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a"},{"type":"tool_use","id":"b"}]}}"#;
        assert_eq!(tool_calls(uses), Some((2, 0)));
        let result =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]},"parent_tool_use_id":null}"#;
        assert_eq!(tool_calls(result), Some((0, 1)));
        let theirs = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c"}]},"parent_tool_use_id":"b"}"#;
        assert_eq!(tool_calls(theirs), None);
        assert_eq!(tool_calls(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"tool_use"}]}}"#), None);
    }

    #[test]
    fn user_lines_are_escaped() {
        let line = user_line("say \"hi\"\nthen go");
        assert!(!line.contains('\n'));
        let back: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(back["type"], "user");
        assert_eq!(back["message"]["content"], "say \"hi\"\nthen go");
    }

    /// The state after each of `lines`, read in turn, from a state with `sent` messages sent in.
    fn follow(sent: u32, lines: &[&str]) -> Vec<(u32, bool, bool)> {
        let now = Instant::now();
        let mut state = State { pending: sent, ..State::new(now) };
        let mut seen = Vec::new();
        for line in lines {
            for happening in parse(line) {
                apply(&mut state, &happening, now);
            }
            seen.push((state.pending, state.running, state.background));
        }
        seen
    }

    // Lines as Claude Code wrote them, cut short. (pending, running, background) after each.
    const INIT: &str = r#"{"type":"system","subtype":"init","session_id":"s"}"#;
    const ECHO: &str = r#"{"type":"user","message":{"role":"user","content":"Say hello."},"isReplay":true}"#;
    const DONE: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"hello"}"#;
    const BY_ITSELF: &str =
        r#"{"type":"result","subtype":"success","is_error":false,"result":"it ended","origin":{"kind":"task-notification"}}"#;
    const BASH: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"sleep 6"}}]},"parent_tool_use_id":null}"#;
    const RUNNING: &str =
        r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash"}]}"#;
    const NONE: &str = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#;
    const ENDED: &str = r#"{"type":"system","subtype":"task_notification","task_id":"b1","status":"completed"}"#;

    #[test]
    fn a_turn_runs_from_its_init_to_its_result() {
        // Two messages sent at once: a turn each, one after the other.
        let seen = follow(2, &[INIT, ECHO, DONE, INIT, ECHO, DONE]);
        assert_eq!(
            seen,
            [(2, true, false), (1, true, false), (1, false, false), (1, true, false), (0, true, false), (0, false, false)]
        );

        // A background task left running, which ends while no turn runs: it begins a turn by itself.
        let seen = follow(1, &[INIT, ECHO, BASH, RUNNING, DONE, ENDED, NONE, INIT, BY_ITSELF]);
        assert_eq!(seen[4], (0, false, true));
        assert_eq!(seen[6], (0, false, false));
        assert_eq!(seen[8], (0, false, false));

        // A message sent as the task ends: its turn first, then the one begun by itself (or the other way round).
        let seen = follow(1, &[ENDED, NONE, INIT, ECHO, DONE, INIT, BY_ITSELF]);
        assert_eq!(seen[4], (0, false, false));
        assert_eq!(seen[6], (0, false, false));
        let seen = follow(1, &[ENDED, NONE, INIT, BY_ITSELF, INIT, ECHO, DONE]);
        assert_eq!(seen[3], (1, false, false), "a message not taken yet keeps it at work");
        assert_eq!(seen[6], (0, false, false));
    }

    #[test]
    fn what_comes_during_a_turn_goes_into_it() {
        // Messages sent while a turn runs are taken into it: one result for all of them.
        let seen = follow(1, &[INIT, ECHO, BASH, ECHO, ECHO, DONE]);
        assert_eq!(
            seen,
            [(1, true, false), (0, true, false), (0, true, false), (0, true, false), (0, true, false), (0, false, false)]
        );
        let seen = follow(3, &[INIT, ECHO, BASH, ECHO, ECHO, DONE]);
        assert_eq!(seen[5], (0, false, false));

        // A background task's end in the middle of a turn: its news is taken into it (and echoed, not as a message).
        let news = r#"{"type":"user","message":{"role":"user","content":"<task-notification>"},"isReplay":true,"origin":{"kind":"task-notification"}}"#;
        let seen = follow(1, &[RUNNING, INIT, ECHO, BASH, ENDED, NONE, news, DONE]);
        assert_eq!(seen[7], (0, false, false));
    }

    #[test]
    fn a_subagent_in_the_background_counts_as_its_task_only() {
        // Its steps, and the notifications of its own commands, come while no turn runs.
        let agent =
            r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","task_type":"local_agent"}]}"#;
        let its_step = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls /"}}]},"parent_tool_use_id":"toolu_a1"}"#;
        let its_command =
            r#"{"type":"system","subtype":"task_started","task_id":"b9","owned_by_subagent":true,"is_backgrounded":false}"#;
        let its_command_ended = r#"{"type":"system","subtype":"task_notification","task_id":"b9","status":"completed"}"#;
        let its_end = r#"{"type":"system","subtype":"task_notification","task_id":"a1","status":"completed"}"#;
        let lines = [INIT, ECHO, agent, DONE, its_step, its_command, its_command_ended, its_end, NONE, INIT, BY_ITSELF];
        let seen = follow(1, &lines);
        assert_eq!(seen[6], (0, false, true));
        assert_eq!(seen[10], (0, false, false));
        // Then two messages, each answered: nothing is left.
        let seen = follow(2, &[INIT, ECHO, DONE, INIT, ECHO, DONE]);
        assert_eq!(seen[5], (0, false, false));
    }

    #[test]
    fn a_session_rolling_over_closes_after_its_overtime_even_with_a_message_counted_as_waiting() {
        let start = Instant::now();
        let overtime = LIMITS.overtime;
        let mut wrapped = None;
        // Its turn under way: it waits for it, its overtime not yet begun.
        let turn = State { running: true, background: true, ..State::new(start) };
        assert_eq!(rolled(&turn, &mut wrapped, start, overtime, false), None);
        assert_eq!(wrapped, None);
        // Its turn over, its background tasks running and a message counted as waiting that it never said it took (as
        // Claude's wake-ups' session had): its overtime runs all the same, and it closes at its end.
        let waiting = State { pending: 1, background: true, ..State::new(start) };
        let ended = start + Duration::from_secs(60);
        assert_eq!(rolled(&waiting, &mut wrapped, ended, overtime, false), None);
        assert_eq!(wrapped, Some(ended));
        assert_eq!(rolled(&waiting, &mut wrapped, ended + overtime / 2, overtime, false), None);
        assert_eq!(rolled(&waiting, &mut wrapped, ended + overtime, overtime, false), Some(Why::Rolled));
        // With nothing to do, at once.
        assert_eq!(rolled(&State::new(start), &mut None, start, overtime, false), Some(Why::Rolled));
        // A message waiting for it to close: once its turn ends, at once, its background tasks ending with it.
        let background = State { background: true, ..State::new(start) };
        assert_eq!(rolled(&turn, &mut None, start, overtime, true), None);
        assert_eq!(rolled(&background, &mut None, start, overtime, true), Some(Why::Rolled));
    }

    #[test]
    fn when_sessions_close() {
        let start = Instant::now();
        let limits = LIMITS;
        let limit = limits.limit.unwrap();
        let quiet = State::new(start);
        assert_eq!(closing(&quiet, start + Duration::from_secs(60), &limits, false), None);
        assert_eq!(closing(&quiet, start + limits.idle, &limits, false), Some(Why::Idle));
        let busy = State { running: true, ..quiet };
        assert_eq!(closing(&busy, start + limits.idle, &limits, false), None);
        assert_eq!(closing(&busy, start + limits.silent, &limits, false), Some(Why::Silent));
        // A message never taken is stuck too.
        let unread = State { pending: 1, ..quiet };
        assert_eq!(closing(&unread, start + limits.idle, &limits, false), None);
        assert_eq!(closing(&unread, start + limits.silent, &limits, false), Some(Why::Silent));
        // A session at work, at its limit, has its overtime; one with nothing to do closes then.
        let waiting = State { background: true, ..quiet };
        assert_eq!(closing(&waiting, start + limits.silent, &limits, false), None);
        assert_eq!(closing(&waiting, start + limit, &limits, false), None);
        assert_eq!(closing(&waiting, start + limit + limits.overtime, &limits, false), Some(Why::Limit));
        let recent = State { last: start + limit - Duration::from_secs(1), ..quiet };
        assert_eq!(closing(&recent, start + limit, &limits, false), Some(Why::Limit));
        // With no limit, none of that: it closes when idle, or stuck, as ever.
        let unlimited = Limits { limit: None, ..limits };
        let day = Duration::from_secs(24 * 60 * 60);
        assert_eq!(closing(&waiting, start + 30 * day, &unlimited, false), None);
        let recent = State { last: start + 30 * day, ..quiet };
        assert_eq!(closing(&recent, start + 30 * day, &unlimited, false), None);
        assert_eq!(closing(&recent, start + 30 * day + limits.idle, &unlimited, false), Some(Why::Idle));
    }

    #[test]
    fn a_session_seen_at_work_is_never_taken_as_stuck() {
        let start = Instant::now();
        let limits = Limits { limit: None, ..LIMITS };
        let hours = Duration::from_secs(5 * 60 * 60);
        // A turn silent for hours, its tool use or its subagent still under way: at work, not stuck.
        let busy = State { running: true, ..State::new(start) };
        assert_eq!(closing(&busy, start + hours, &limits, true), None);
        let unread = State { pending: 1, ..busy };
        assert_eq!(closing(&unread, start + hours, &limits, true), None);
        // Nothing of it seen at work, it is stuck.
        assert_eq!(closing(&busy, start + limits.silent, &limits, false), Some(Why::Silent));
        // Its limit still holds.
        let limited = LIMITS;
        let limit = limited.limit.unwrap();
        assert_eq!(closing(&busy, start + limit + limited.overtime, &limited, true), Some(Why::Limit));
    }

    #[test]
    fn a_session_is_told_before_its_limit_and_at_it_once_each() {
        let start = Instant::now();
        let limits = LIMITS;
        let limit = limits.limit.unwrap();
        let busy = State { running: true, ..State::new(start) };
        assert_eq!(due(&busy, start + Duration::from_secs(60), &limits), None);
        // Twenty minutes before its limit, at work: told to round things up, once.
        let near = start + limit - limits.last_call;
        assert_eq!(due(&busy, near, &limits), Some(Due::Nearing(limits.last_call)));
        let warned = State { warned: true, ..busy };
        assert_eq!(due(&warned, near + Duration::from_secs(60), &limits), None);
        // At its limit, still at work: told to finish, once; its overtime runs, then it closes.
        assert_eq!(due(&warned, start + limit, &limits), Some(Due::Reached));
        let finishing = State { finishing: true, ..warned };
        assert_eq!(due(&finishing, start + limit + Duration::from_secs(60), &limits), None);
        assert_eq!(closing(&finishing, start + limit + Duration::from_secs(60), &limits, true), None);
        assert_eq!(closing(&finishing, start + limit + limits.overtime, &limits, true), Some(Why::Limit));
        // At work only in the background, it is told too; found at work only past its limit, it is told to finish.
        let background = State { background: true, ..State::new(start) };
        assert_eq!(due(&background, near, &limits), Some(Due::Nearing(limits.last_call)));
        assert_eq!(due(&background, start + limit, &limits), Some(Due::Reached));
        // With nothing to do, it is told nothing (it closes at its limit); with no limit, never.
        assert_eq!(due(&State::new(start), near, &limits), None);
        assert_eq!(due(&busy, start + limit * 10, &Limits { limit: None, ..limits }), None);
    }

    /// The stand-in for Claude Code (see `selftest::STAND_IN`).
    const FAKE_CLAUDE: &str = crate::selftest::STAND_IN;

    /// A folder of the test's own.
    pub(crate) fn folder(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("polybius-resident-{}-{name}", std::process::id()))
    }

    /// The stand-in's command, its script written into the test's folder.
    pub(crate) fn fake_claude(name: &str) -> Command {
        let folder = folder(name);
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("claude.sh");
        std::fs::write(&script, FAKE_CLAUDE).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg(script);
        command
    }

    /// Limits short enough for a test.
    pub(crate) const QUICK: Limits = Limits {
        idle: Duration::from_millis(600),
        silent: Duration::from_secs(20),
        limit: Some(Duration::from_secs(60)),
        last_call: Duration::from_secs(1),
        overtime: Duration::from_secs(1),
        grace: Duration::from_secs(5),
        write: Duration::from_secs(2),
        tick: Duration::from_millis(50),
        // (Never kept warm, but in the test of it.)
        warm_after: Duration::from_secs(3600),
        warm_for: Duration::ZERO,
    };

    pub(crate) async fn next(events: &mut mpsc::UnboundedReceiver<(Seat, Happening)>) -> Happening {
        let (_, happening) =
            tokio::time::timeout(Duration::from_secs(10), events.recv()).await.expect("an event in time").expect("an event");
        happening
    }

    #[test]
    fn only_a_session_waiting_on_its_background_work_is_kept_warm_and_for_a_while() {
        let start = Instant::now();
        let limits = Limits { limit: None, ..LIMITS };
        let after = limits.warm_after;
        let waiting = State { background: true, ..State::new(start) };
        // Its last request too recent, then old enough.
        assert!(!warm_due(&waiting, start + after - Duration::from_secs(1), &limits));
        assert!(warm_due(&waiting, start + after, &limits));
        // Idle, at work, with a message waiting, or with a ping under way already: never.
        let at = start + after;
        assert!(!warm_due(&State::new(start), at, &limits));
        assert!(!warm_due(&State { running: true, ..waiting }, at, &limits));
        assert!(!warm_due(&State { pending: 1, ..waiting }, at, &limits));
        for warm in [Warm::Due, Warm::Sent, Warm::Taken] {
            assert!(!warm_due(&State { warm, ..waiting }, at, &limits));
        }
        // Pinged an hour ago (its last request), it is again; but not past `warm_for` after its last real turn.
        let pinged = State { requested: start + 3 * after, ..waiting };
        assert!(warm_due(&pinged, start + 4 * after, &limits));
        assert!(!warm_due(&pinged, start + limits.warm_for, &limits));
        // Near its limit, it is let go.
        let limited = Limits { limit: Some(after + limits.last_call), ..limits };
        assert!(!warm_due(&waiting, at, &limited));
        assert!(!warm_due(&State { warned: true, ..waiting }, at, &limits));
    }

    #[test]
    fn a_pings_turn_is_not_work_until_something_else_goes_in() {
        let now = Instant::now();
        let mut state = State { background: true, pending: 1, warm: Warm::Sent, ..State::new(now) };
        let later = now + Duration::from_secs(5);
        apply(&mut state, &Happening::Turn, later);
        assert!(state.warming() && state.active == now && state.requested == later, "{state:?}");
        apply(&mut state, &Happening::Taken, later);
        assert_eq!(state.warm, Warm::Taken);
        apply(&mut state, &Happening::Result { text: "quiet".into(), is_error: false }, later);
        assert_eq!(state.warm, Warm::No);
        // A message taken into the ping's turn makes it work.
        let mut state = State { background: true, pending: 2, warm: Warm::Sent, ..State::new(now) };
        apply(&mut state, &Happening::Turn, later);
        apply(&mut state, &Happening::Taken, later);
        apply(&mut state, &Happening::Taken, later);
        assert!(!state.warming());
    }

    #[tokio::test]
    async fn a_session_waiting_on_its_background_task_is_kept_warm_for_a_while_unseen() {
        let place = Seat::new((9031, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = Limits {
            idle: Duration::from_secs(30),
            warm_after: Duration::from_millis(300),
            warm_for: Duration::from_millis(2500),
            ..QUICK
        };
        spawn_with(place, 7, fake_claude("warm"), sender, limits).unwrap();
        send(place, "hold").await.unwrap();
        while next(&mut events).await != (Happening::Result { text: "Started it.".into(), is_error: false }) {}
        // Its task runs: pinged once its last request is old enough, it answers quiet, never shown at work.
        let mut pings = 0;
        let quiet_since = loop {
            let happening = tokio::time::timeout(Duration::from_secs(2), events.recv()).await;
            let Ok(Some((_, happening))) = happening else { break Instant::now() };
            match happening {
                Happening::Warm => {
                    warm(place, "This only keeps your context warm.").await.unwrap();
                    pings += 1;
                }
                Happening::Turn | Happening::Taken => {
                    let shown = activity().into_iter().find(|(seat, ..)| *seat == place).map(|(_, turn, ..)| turn);
                    assert_eq!(shown, Some(false), "a ping's turn is not shown");
                }
                Happening::Result { text, .. } => assert_eq!(text, "quiet"),
                happening => panic!("{happening:?}"),
            }
        };
        // Pinged a few times, then let go once `warm_for` was over.
        assert!((2..=8).contains(&pings), "{pings}");
        assert!(quiet_since.duration_since(state(place).unwrap().active) >= limits.warm_for);
        let input = std::fs::read_to_string(folder("warm").join("input.jsonl")).unwrap();
        assert_eq!(input.matches("keeps your context warm").count(), pings);
        // Not due, a ping is refused.
        assert_eq!(warm(place, "keeps your context warm").await, Err(Refused::Busy));
        close(place).await;
        std::fs::remove_dir_all(folder("warm")).unwrap();
    }

    #[tokio::test]
    async fn a_session_kept_apart_by_its_keeper_works_as_any_other() {
        let place = Seat::new((9020, Some(1)), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        // Its keeper, in this process: the session's process its child, on a socket in the session's folder.
        let sockets = folder("kept").join("sockets");
        std::fs::create_dir_all(&sockets).unwrap();
        let socket = sockets.join(crate::keeper::SOCKET);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let mut command = fake_claude("kept");
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        let keeper = tokio::spawn(crate::keeper::serve(listener, child));
        use crate::harness::Harness;
        let protocol = crate::harness::claude_code::ClaudeCode::at(std::path::Path::new("claude")).protocol(true);
        attach(place, 7, protocol, sender, QUICK, &socket, State::new(Instant::now()), false).await.unwrap();
        assert!(is_live(place));
        send(place, "hello").await.unwrap();
        assert!(began(place).await);
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert!(matches!(next(&mut events).await, Happening::Step(s) if s == "Reading x/a.rs"));
        assert_eq!(next(&mut events).await, Happening::Result { text: "Done.".into(), is_error: false });
        // Idle, it closes: its input closed through its keeper, which ends once it has said so.
        loop {
            if let Happening::Closed { why } = next(&mut events).await {
                assert_eq!(why, Some(Why::Idle));
                break;
            }
        }
        assert!(!is_live(place));
        tokio::time::timeout(Duration::from_secs(5), keeper).await.expect("the keeper ends").unwrap();
        std::fs::remove_dir_all(folder("kept")).unwrap();
    }

    #[tokio::test]
    async fn a_kept_session_let_go_for_a_restart_is_taken_back_where_it_was() {
        let place = Seat::new((9021, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        let sockets = folder("kept-restart").join("sockets");
        std::fs::create_dir_all(&sockets).unwrap();
        let socket = sockets.join(crate::keeper::SOCKET);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let mut command = fake_claude("kept-restart");
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let keeper = tokio::spawn(crate::keeper::serve(listener, command.spawn().unwrap()));
        use crate::harness::Harness;
        let protocol = || crate::harness::claude_code::ClaudeCode::at(std::path::Path::new("claude")).protocol(true);
        attach(place, 7, protocol(), sender, QUICK, &socket, State::new(Instant::now()), false).await.unwrap();
        assert!(is_kept(place));
        // It starts a task in the background, answers, and is let go while the task runs.
        send(place, "go on in the background").await.unwrap();
        loop {
            if next(&mut events).await == (Happening::Result { text: "Started it.".into(), is_error: false }) {
                break;
            }
        }
        let (kept, age, _) = kept_state(place).unwrap();
        assert!(kept.background && kept.began, "{kept:?}");
        assert!(release(place).await);
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Released) });
        assert!(!is_live(place), "let go");
        // Meanwhile its task ends and it says so to no one: its keeper keeps it.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        adopt(place, 7, protocol(), sender, QUICK, &socket, kept, age).await.unwrap();
        assert!(is_live(place) && is_kept(place));
        assert!(state(place).unwrap().began);
        // What it said while no server was there comes now, and it goes on: idle, it closes.
        let mut seen = Vec::new();
        let why = loop {
            match next(&mut events).await {
                Happening::Closed { why } => break why,
                happening => seen.push(happening),
            }
        };
        assert!(seen.contains(&Happening::Background { running: false }), "{seen:?}");
        assert!(seen.contains(&Happening::Result { text: "It finished.".into(), is_error: false }), "{seen:?}");
        assert_eq!(why, Some(Why::Idle));
        tokio::time::timeout(Duration::from_secs(5), keeper).await.expect("the keeper ends").unwrap();
        std::fs::remove_dir_all(folder("kept-restart")).unwrap();
    }

    #[tokio::test]
    async fn a_session_answers_works_in_the_background_and_closes_when_idle() {
        let place = Seat::new((9001, Some(1)), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("idle"), sender, QUICK).unwrap();
        assert!(is_live(place));
        assert_eq!(asker(place), Some(7));
        assert!(spawn_with(place, 7, fake_claude("idle"), mpsc::unbounded_channel().0, QUICK).is_err());

        send(place, "hello").await.unwrap();
        assert!(began(place).await);
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert!(matches!(next(&mut events).await, Happening::Step(s) if s == "Reading x/a.rs"));
        assert_eq!(next(&mut events).await, Happening::Result { text: "Done.".into(), is_error: false });
        assert!(state(place).unwrap().idle());

        send(place, "go on in the background").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert!(matches!(next(&mut events).await, Happening::Step(_)));
        assert_eq!(next(&mut events).await, Happening::Background { running: true });
        assert_eq!(next(&mut events).await, Happening::Result { text: "Started it.".into(), is_error: false });
        // Answered, but its task still runs: it is not idle, and does not close.
        let waiting = state(place).unwrap();
        assert_eq!((waiting.pending, waiting.running, waiting.background), (0, false, true));
        assert_eq!(closing(&waiting, waiting.last + QUICK.idle, &QUICK, false), None);
        // The task ends while no turn runs: it begins one by itself.
        assert_eq!(next(&mut events).await, Happening::Background { running: false });
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Result { text: "It finished.".into(), is_error: false });
        let done = state(place).unwrap();
        assert!(done.idle());
        assert_eq!(closing(&done, done.last + QUICK.idle, &QUICK, false), Some(Why::Idle));

        // Idle long enough, it closes, and is gone.
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Idle) });
        assert!(!is_live(place));
        assert!(send(place, "anyone?").await.is_err());
        std::fs::remove_dir_all(folder("idle")).unwrap();
    }

    #[tokio::test]
    async fn a_notice_goes_only_into_a_turn_and_a_rollover_closes_once_it_ends() {
        let place = Seat::new((9013, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("roll"), sender, QUICK).unwrap();
        // With no turn under way, what may only go into one is refused: it begins none.
        assert_eq!(slip(place, "A notice.").await, Err(Refused::NoTurn));
        send(place, "fill").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        // Its own request's context: input, cache creation and cache read.
        assert_eq!(next(&mut events).await, Happening::Context { tokens: 873_000 });
        // And what it took, counted (see `usage`).
        assert!(matches!(next(&mut events).await, Happening::Spent(spent) if spent.cache_read == 871_997));
        slip(place, "Your context holds about 873,000 of 1,000,000 tokens.").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Taken, "taken into the turn under way");
        assert_eq!(next(&mut events).await, Happening::Window { tokens: 1_000_000 });
        assert_eq!(next(&mut events).await, Happening::Result { text: "Saved.".into(), is_error: false });
        // Asked to roll over while a background task of its runs: it takes no more messages, and closes once its
        // overtime is over (the task ends with it).
        send(place, "hold").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert!(in_background(place));
        assert!(!ending(place));
        assert!(roll(place));
        assert!(ending(place), "it takes no more work, wake-ups included (see `session::message`)");
        assert_eq!(send(place, "anyone?").await, Err(Refused::Ending));
        assert!(tell(place, "Polybius's own word still goes in.").await.is_ok());
        let closed = loop {
            if let Happening::Closed { why } = next(&mut events).await {
                break why;
            }
        };
        assert_eq!(closed, Some(Why::Rolled));
        assert!(!is_live(place));
        // One with nothing to do closes at once.
        let idle = Seat::new((9014, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(idle, 7, fake_claude("roll"), sender, QUICK).unwrap();
        send(idle, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert!(roll(idle));
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Rolled) });
        assert!(!roll(idle), "no session there any more");
        let _ = std::fs::remove_dir_all(folder("roll"));
    }

    #[tokio::test]
    async fn a_session_stops_or_ends_on_its_own() {
        let place = Seat::new((9002, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("stop"), sender, QUICK).unwrap();
        send(place, "go on in the background").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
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
                Happening::Result { text, .. } if text == "It finished." => panic!("a stopped session went on"),
                _ => {}
            }
        }

        let place = Seat::new((9002, Some(2)), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("exit"), sender, QUICK).unwrap();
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
    async fn two_agents_keep_their_own_sessions_in_one_place() {
        // Two agents in one thread (or in their own direct conversation): each has its own session there.
        let (one, other) = (Seat::new((9015, Some(2)), 7), Seat::new((9015, Some(2)), 8));
        let (sender, mut events) = mpsc::unbounded_channel();
        let patient = Limits { idle: Duration::from_secs(30), ..QUICK };
        spawn_with(one, 1, fake_claude("two-agents"), sender.clone(), patient).unwrap();
        spawn_with(other, 2, fake_claude("two-agents-other"), sender, patient).unwrap();
        assert!(is_live(one) && is_live(other));
        assert_eq!((asker(one), asker(other)), (Some(1), Some(2)));
        assert_eq!(live_seats().iter().filter(|seat| seat.place == one.place).count(), 2);
        // A message goes into the seat it is sent to, and only its events come back.
        send(other, "hello").await.unwrap();
        loop {
            let (seat, happening) =
                tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("an event");
            assert_eq!(seat, other, "{happening:?}");
            if matches!(happening, Happening::Result { .. }) {
                break;
            }
        }
        assert!(state(one).unwrap().idle() && !state(one).unwrap().began);
        // Closing one leaves the other.
        close(other).await;
        assert!(is_live(one) && !is_live(other));
        close(one).await;
        assert!(!is_live(one));
        let _ = std::fs::remove_dir_all(folder("two-agents"));
        let _ = std::fs::remove_dir_all(folder("two-agents-other"));
    }

    #[tokio::test]
    async fn a_session_near_its_limit_takes_no_message() {
        let place = Seat::new((9003, None), 7);
        let (sender, _events) = mpsc::unbounded_channel();
        let limits = Limits { last_call: Duration::from_secs(60), ..QUICK };
        spawn_with(place, 7, fake_claude("last-call"), sender, limits).unwrap();
        assert_eq!(send(place, "hello").await, Err(Refused::Ending));
        assert_eq!(send(Seat::new((9003, Some(404)), 7), "hello").await, Err(Refused::Gone));
        // (Nor another agent's seat in the same place.)
        assert_eq!(send(Seat::new((9003, None), 8), "hello").await, Err(Refused::Gone));
        // Polybius's own word still goes in.
        assert_eq!(tell(place, "Polybius restarts soon.").await, Ok(()));
        close(place).await;
        std::fs::remove_dir_all(folder("last-call")).unwrap();
    }

    #[tokio::test]
    async fn a_retiring_session_answers_then_closes() {
        let place = Seat::new((9004, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("retire"), sender, QUICK).unwrap();
        send(place, "go on in the background").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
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
    async fn a_renewing_session_takes_messages_until_it_is_idle() {
        let place = Seat::new((9016, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("renew"), sender, QUICK).unwrap();
        // Taken back from another version while its background task runs: it renews itself once idle, and meanwhile
        // still takes messages (its background tasks may run for hours).
        send(place, "hold it in the background").await.unwrap();
        loop {
            if let Happening::Result { .. } = next(&mut events).await {
                break;
            }
        }
        assert!(renew_when_idle(place));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(is_live(place));
        assert_eq!(send(place, "hello").await, Ok(()));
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
        assert!(seen.contains(&Happening::Result { text: "Done.".into(), is_error: false }), "{seen:?}");
        assert!(!is_live(place));
        std::fs::remove_dir_all(folder("renew")).unwrap();
    }

    #[tokio::test]
    async fn a_stuck_write_never_holds_a_stop_back() {
        let place = Seat::new((9005, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        // It never reads its input, so a long message fills the pipe and its write hangs.
        let mut deaf = Command::new("sleep");
        deaf.arg("30");
        spawn_with(place, 7, deaf, sender, QUICK).unwrap();
        let long = "x".repeat(1 << 20);
        let writing = tokio::spawn(async move { send(place, &long).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        tokio::time::timeout(Duration::from_millis(1500), close(place)).await.expect("a stop in time");
        assert_eq!(next(&mut events).await, Happening::Closed { why: Some(Why::Stopped) });
        assert!(matches!(writing.await.unwrap(), Err(Refused::Failed(_))));
    }

    #[tokio::test]
    async fn a_closing_session_still_answers_what_it_was_given() {
        let place = Seat::new((9006, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        // It reaches its limit while its background task runs: its input is closed, and its answer still read.
        let limits =
            Limits { limit: Some(Duration::from_millis(500)), last_call: Duration::ZERO, overtime: Duration::ZERO, ..QUICK };
        spawn_with(place, 7, fake_claude("limit"), sender, limits).unwrap();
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
    /// Reads a session's events until its limit asks something of it (or it closes): what, and when.
    async fn limit_news(events: &mut mpsc::UnboundedReceiver<(Seat, Happening)>) -> (Happening, Instant) {
        loop {
            let happening = next(events).await;
            if matches!(happening, Happening::Nearing { .. } | Happening::Reached | Happening::Closed { .. }) {
                return (happening, Instant::now());
            }
        }
    }

    #[tokio::test]
    async fn a_session_at_work_is_told_before_its_limit_and_at_it_then_has_its_overtime() {
        let place = Seat::new((9010, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = Limits {
            idle: Duration::from_secs(5),
            limit: Some(Duration::from_millis(1500)),
            last_call: Duration::from_millis(1000),
            overtime: Duration::from_millis(1500),
            ..QUICK
        };
        let spawned = Instant::now();
        spawn_with(place, 7, fake_claude("overtime"), sender, limits).unwrap();
        // It leaves a task running: at work, and told nothing yet.
        send(place, "hold it").await.unwrap();
        // Near its limit: told to round things up, with when it comes; it takes no more messages.
        let (nearing, at) = limit_news(&mut events).await;
        let Happening::Nearing { ends_at } = nearing else { panic!("{nearing:?}") };
        assert!(at >= spawned + Duration::from_millis(450), "told too early");
        let left = ends_at - crate::db::now();
        assert!((0..=1100).contains(&left), "its limit comes in {left} ms");
        assert_eq!(send(place, "hello").await, Err(Refused::Ending));
        // At its limit, still at work (nobody told it anything): told to finish, once.
        let (reached, reached_at) = limit_news(&mut events).await;
        assert_eq!(reached, Happening::Reached);
        assert!(reached_at >= spawned + Duration::from_millis(1450), "told too early");
        assert!(state(place).unwrap().finishing);
        // Still at work at the end of its overtime: closed then, not before.
        let (closed, closed_at) = limit_news(&mut events).await;
        assert_eq!(closed, Happening::Closed { why: Some(Why::Limit) });
        assert!(closed_at >= reached_at + Duration::from_millis(1300), "closed before its overtime was over");
        assert!(!is_live(place));
        std::fs::remove_dir_all(folder("overtime")).unwrap();
    }

    #[tokio::test]
    async fn a_session_told_to_finish_closes_once_it_has() {
        let place = Seat::new((9011, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = Limits {
            idle: Duration::from_secs(5),
            limit: Some(Duration::from_millis(600)),
            last_call: Duration::from_millis(300),
            overtime: Duration::from_secs(20),
            ..QUICK
        };
        spawn_with(place, 7, fake_claude("finish"), sender, limits).unwrap();
        send(place, "hold it").await.unwrap();
        assert!(matches!(limit_news(&mut events).await.0, Happening::Nearing { .. }));
        let (reached, at) = limit_news(&mut events).await;
        assert_eq!(reached, Happening::Reached);
        // Told (as Polybius tells it), it finishes what it held and answers: with nothing left to do, it closes at
        // once, long before its overtime is over.
        tell(place, "Your session has reached its limit: finish now and say where you stopped.").await.unwrap();
        let mut said = Vec::new();
        let why = loop {
            match next(&mut events).await {
                Happening::Result { text, .. } => said.push(text),
                Happening::Closed { why } => break why,
                _ => {}
            }
        };
        assert_eq!(why, Some(Why::Limit));
        assert!(at.elapsed() < Duration::from_secs(5), "it waited for its overtime");
        assert!(said.contains(&"It finished.".to_owned()), "{said:?}");
        std::fs::remove_dir_all(folder("finish")).unwrap();
    }

    #[tokio::test]
    async fn a_limit_changed_applies_to_the_session_running() {
        let place = Seat::new((9012, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = Limits { idle: Duration::from_secs(5), last_call: Duration::from_millis(800), ..QUICK };
        spawn_with(place, 7, fake_claude("changed"), sender, limits).unwrap();
        send(place, "hold it").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Started it."]);
        // Lowered below its age, it is not cut off: it has its time to round things up, from now.
        assert!(set_limit(place, Some(Duration::from_millis(10))));
        let (nearing, _) = limit_news(&mut events).await;
        let Happening::Nearing { ends_at } = nearing else { panic!("{nearing:?}") };
        let left = ends_at - crate::db::now();
        assert!((500..=900).contains(&left), "its limit comes in {left} ms");
        // Lifted, it runs on: told nothing more, never closed for it, and taking messages again.
        assert!(set_limit(place, None));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(is_live(place));
        assert!(!state(place).unwrap().finishing);
        send(place, "hello").await.unwrap();
        assert_eq!(until_answered(&mut events, 2).await, ["Done.", "It finished."]);
        close(place).await;
        assert!(!set_limit(place, None));
        std::fs::remove_dir_all(folder("changed")).unwrap();
    }

    /// Reads a session's events until it has answered `answers` times; the answers' texts.
    async fn until_answered(events: &mut mpsc::UnboundedReceiver<(Seat, Happening)>, answers: usize) -> Vec<String> {
        let mut said = Vec::new();
        while said.len() < answers {
            match next(events).await {
                Happening::Result { text, .. } => said.push(text),
                Happening::Closed { why } => panic!("it closed ({why:?})"),
                _ => {}
            }
        }
        said
    }

    /// Limits under which a session held at work wrongly is taken as stuck before it would close as idle.
    const WATCHFUL: Limits = Limits { idle: Duration::from_millis(600), silent: Duration::from_millis(1500), ..QUICK };

    /// Waits until the session closes, and says why.
    async fn closed(events: &mut mpsc::UnboundedReceiver<(Seat, Happening)>) -> Option<Why> {
        loop {
            if let Happening::Closed { why } = next(events).await {
                return why;
            }
        }
    }

    #[tokio::test]
    async fn a_subagent_finishing_in_the_background_leaves_nothing_at_work() {
        let place = Seat::new((9007, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("subagent"), sender, WATCHFUL).unwrap();
        send(place, "ask a subagent").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Started it."]);
        // Its steps come while no turn runs: only its task keeps the session at work.
        loop {
            if let Happening::Step(step) = next(&mut events).await {
                assert!(step.starts_with("Running"), "{step}");
                break;
            }
        }
        let working = state(place).unwrap();
        assert_eq!((working.pending, working.running, working.background), (0, false, true));
        // Its report begins a turn; then two short messages, each answered.
        assert_eq!(until_answered(&mut events, 1).await, ["Its report."]);
        assert!(state(place).unwrap().idle());
        send(place, "thanks").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Done."]);
        send(place, "bye").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Done."]);
        assert!(state(place).unwrap().idle());
        assert_eq!(closed(&mut events).await, Some(Why::Idle));
        std::fs::remove_dir_all(folder("subagent")).unwrap();
    }

    #[tokio::test]
    async fn a_message_sent_as_a_background_task_ends() {
        let place = Seat::new((9008, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("race"), sender, WATCHFUL).unwrap();
        send(place, "hold it").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Started it."]);
        // The message's turn, then the one it begins by itself for the task.
        send(place, "hello").await.unwrap();
        assert_eq!(until_answered(&mut events, 2).await, ["Done.", "It finished."]);
        assert!(state(place).unwrap().idle());
        assert_eq!(closed(&mut events).await, Some(Why::Idle));
        std::fs::remove_dir_all(folder("race")).unwrap();
    }

    #[tokio::test]
    async fn a_message_and_news_during_a_turn_go_into_it() {
        let place = Seat::new((9009, None), 7);
        let (sender, mut events) = mpsc::unbounded_channel();
        spawn_with(place, 7, fake_claude("fold"), sender, WATCHFUL).unwrap();
        send(place, "hold it").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Started it."]);
        send(place, "slow down").await.unwrap();
        loop {
            if let Happening::Step(_) = next(&mut events).await {
                break;
            }
        }
        // Sent while the turn runs, the message is taken into it, as is the held task's news: one answer for all.
        send(place, "and this too").await.unwrap();
        assert_eq!(until_answered(&mut events, 1).await, ["Slept."]);
        assert!(state(place).unwrap().idle());
        assert_eq!(closed(&mut events).await, Some(Why::Idle));
        std::fs::remove_dir_all(folder("fold")).unwrap();
    }
}
