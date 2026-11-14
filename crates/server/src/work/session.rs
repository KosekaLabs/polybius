//! Work in a place's resident session (`POLYBIUS_AGENT_RESIDENT=1`): one Claude Code process per place, kept between
//! messages (see `crate::resident`). A message goes into the place's session if one is live there for the same person,
//! or starts one (a session has the rights of whom it works for). The session's own task posts each answer as its turn
//! ends and brings the changes in. A session holds the turn (other work waits) while a turn or its background tasks
//! run, and gives it back once it is idle.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use polybius_protocol::{Channel, Event, Id, LineAnchor, Message, User};
use tokio::sync::{mpsc, watch};

use super::{
    Copy, Done, Landing, Setup, TURN, bring_in_as, bubblewrap, claude_program, contained, place_in_words, prompt, real_folders,
    set_up,
};
use crate::{
    AppState,
    agents::{Agent, Backend, answer_body, post_answer},
    jobs::{Job, Place},
    resident::{self, Happening, Why},
};

/// How long a new session may take to begin.
const BEGINNING: Duration = Duration::from_secs(120);

/// The turn: one piece of work at a time, in the whole workspace.
type Turn = tokio::sync::MutexGuard<'static, ()>;

/// What the server keeps of a live session, beside its process.
struct Handle {
    /// What its task is told: the jobs of the messages sent in, for it to carry.
    notes: mpsc::UnboundedSender<Note>,
    shared: Mutex<Shared>,
    /// Whether its task has finished (the session closed, its last changes in).
    done: watch::Receiver<bool>,
}

impl Handle {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a session's task and the messages sent in share.
struct Shared {
    /// The turn, while the session works.
    turn: Option<Turn>,
    /// The turns asked for (or begun by itself) and not answered yet.
    turns: u32,
    /// Its background tasks run.
    background: bool,
    /// Where the next answer goes: the line of a pull request's changes the last message commented on, if any.
    anchor: Option<LineAnchor>,
}

impl Shared {
    fn idle(&self) -> bool {
        self.turns == 0 && !self.background
    }
}

/// What a session's task is told.
enum Note {
    /// The job of a message sent in.
    Job(Box<Job>),
    /// Its state changed outside its events (a message that could not be sent): it looks again.
    Settle,
}

static HANDLES: LazyLock<Mutex<HashMap<Place, Arc<Handle>>>> = LazyLock::new(Default::default);
/// One message at a time goes into a place's session, so what it has read is kept in order.
static SENDING: LazyLock<Mutex<HashMap<Place, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

fn handles() -> MutexGuard<'static, HashMap<Place, Arc<Handle>>> {
    HANDLES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn handle(at: Place) -> Option<Arc<Handle>> {
    handles().get(&at).cloned()
}

/// A place's lock for sending in (only places with a message under way are kept).
fn sending(at: Place) -> Arc<tokio::sync::Mutex<()>> {
    let mut all = SENDING.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|_, lock| Arc::strong_count(lock) > 1);
    all.entry(at).or_default().clone()
}

/// A place's live session, if it works for `asker`.
fn theirs(at: Place, asker: Id) -> Option<Arc<Handle>> {
    if resident::asker(at) == Some(asker) { handle(at) } else { None }
}

/// The agent works on what `message` asks in its place's resident session: the message goes into the session, or a
/// session starts. The session answers as each turn ends (`None`); if no session can take the message, it is done as
/// `work` does it.
pub async fn resident_work(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: Job,
) -> Result<Option<Done>, String> {
    match send_in(state, agent, me, channel, message, &job).await {
        Ok(None) => {
            // Its job goes to the session's task, which carries it until the session is idle.
            if let Some(handle) = handle(job.place()) {
                let _ = handle.notes.send(Note::Job(Box::new(job)));
            }
            Ok(None)
        }
        Ok(Some(done)) => Ok(Some(done)),
        Err(problem) => {
            tracing::warn!(
                "The agent's session in channel {} could not take message {} ({problem}): it works as before",
                channel.id,
                message.id
            );
            super::work(state, agent, me, channel, message, &job, None).await.map(Some)
        }
    }
}

/// Sends a message into its place's session: straight in while the session works for the same person, otherwise with
/// the turn, into the session or a new one. An answer only if it was stopped before it began.
async fn send_in(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: &Job,
) -> Result<Option<Done>, String> {
    let asker =
        crate::auth::user_by_id(&state.db, message.author_id).await.map_err(|e| e.to_string())?.ok_or("the asker left")?;
    let at = job.place();
    let lock = sending(at);
    let _sending = lock.lock().await;
    let mut turn = None;
    if let Some(handle) = theirs(at, asker.id)
        && deliver(state, channel, message, &asker, at, &handle, &mut turn).await.is_ok()
    {
        return Ok(None);
    }
    // It waits for the turn (and can be stopped while it waits).
    match take_turn(job).await {
        Ok(taken) => turn = Some(taken),
        Err(who) => {
            return Ok(Some(Done { answer: format!("{who} stopped this before I began."), changes: Vec::new() }));
        }
    }
    job.started();
    if let Some(handle) = theirs(at, asker.id) {
        match deliver(state, channel, message, &asker, at, &handle, &mut turn).await {
            Ok(()) => return Ok(None),
            Err(problem) => {
                tracing::warn!("The agent's session in channel {} could not take a message ({problem})", at.0);
            }
        }
    }
    // Another person's session, or one that failed, closes first.
    close(at).await;
    start(state, agent, me, channel, message, &asker, job, &mut turn).await.map(|()| None)
}

/// Waits for the turn; answers who stopped the job, if someone did meanwhile.
async fn take_turn(job: &Job) -> Result<Turn, String> {
    if let Ok(turn) = TURN.try_lock() {
        return Ok(turn);
    }
    job.waiting();
    tokio::select! {
        turn = TURN.lock() => Ok(turn),
        who = job.stopped() => Err(who),
    }
}

/// Sends a message into a live session. Without the turn, only into a session that holds it; with it, the turn becomes
/// the session's (and comes back if the message could not be sent).
async fn deliver(
    state: &AppState,
    channel: &Channel,
    message: &Message,
    asker: &User,
    at: Place,
    handle: &Handle,
    turn: &mut Option<Turn>,
) -> Result<(), String> {
    let gave = {
        let mut shared = handle.shared();
        let gave = shared.turn.is_none();
        if gave {
            let Some(taken) = turn.take() else { return Err("the session is idle, so the message waits for the turn".into()) };
            shared.turn = Some(taken);
        }
        // (Counted before it is sent, so a quick answer finds it counted.)
        shared.turns += 1;
        shared.anchor = message.anchor.clone();
        gave
    };
    let sent = async {
        let session = crate::jobs::session(&state.db, at).await.ok_or("the place's session is not kept")?;
        let (prompt, seen, seen_at) = read_in(state, channel, message, asker, at, Some(&session)).await?;
        resident::send(at, &prompt).await.map_err(|e| e.to_string())?;
        crate::jobs::keep(&state.db, at, &session.id, seen, seen_at).await;
        Ok::<(), String>(())
    }
    .await;
    if sent.is_err() {
        let mut shared = handle.shared();
        shared.turns = shared.turns.saturating_sub(1);
        if gave {
            *turn = shared.turn.take();
        }
        drop(shared);
        let _ = handle.notes.send(Note::Settle);
    }
    sent
}

/// What a message brings its session: what was said since it last read the place (the files attached given in its
/// inbox), and what to do. Answers it with the newest message read, and when it was read.
async fn read_in(
    state: &AppState,
    channel: &Channel,
    message: &Message,
    asker: &User,
    at: Place,
    session: Option<&crate::jobs::Session>,
) -> Result<(String, Id, i64), String> {
    // (The message asked about is always read, even if a request before it read it already.)
    let since = session.map(|s| s.seen.min(message.id - 1));
    let mut inbox = crate::inbox::Inbox::of_place(&state.data, at);
    // The time it reads them: a message edited after it is read again next time.
    let seen_at = crate::db::now();
    let (conversation, seen) = crate::agents::transcript_since(state, channel, message, since, Some(&mut inbox)).await?;
    // What it read before and was edited since comes first.
    let edited = match (session, since) {
        (Some(session), Some(since)) => crate::agents::edited_since(state, channel, message, since, session.seen_at).await?,
        _ => String::new(),
    };
    inbox.fill(state).await?;
    let ask = format!("Do what the last message, {}'s, asks, then answer it.", asker.display_name);
    Ok((prompt(&place_in_words(channel), session.is_some(), &edited, &conversation, &ask), seen, seen_at))
}

/// Starts a place's session, working for `asker`, with the turn, and sends it its first message. The copies are made
/// ready here, when a session starts, not with each message.
#[allow(clippy::too_many_arguments)]
async fn start(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    asker: &User,
    job: &Job,
    turn: &mut Option<Turn>,
) -> Result<(), String> {
    let Backend::ClaudeCode { bin, model, effort } = &agent.backend else { return Err("not Claude Code".into()) };
    let bwrap = bubblewrap().ok_or("no bubblewrap")?;
    let claude = claude_program(bin)?;
    let at = job.place();
    let Setup { copies, identity, permissions, desk, system, mounts, masks, sessions, .. } =
        set_up(state, agent, me, channel, asker, job).await?;
    // Its inbox is its own, outside the agent's folder, and given to it read only.
    crate::inbox::empty_place(&state.data, at)?;
    let inbox = crate::inbox::place_folder(&state.data, at);
    real_folders(&state.data, &inbox)?;
    // The place's session goes on if it has one; a new one reads the whole conversation.
    let session = crate::jobs::session(&state.db, at).await;
    let (prompt, seen, seen_at) = read_in(state, channel, message, asker, at, session.as_ref()).await?;
    let (id, resuming) = match &session {
        Some(session) => (session.id.clone(), true),
        None => (crate::jobs::new_session_id(), false),
    };
    let mut command =
        contained(&bwrap, &claude, &state.data, &copies, &identity, &mounts, &masks, &sessions, desk.as_ref(), Some(&inbox));
    command
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args([if resuming { "--resume" } else { "--session-id" }, &id])
        .args(["--permission-mode", crate::agents::claude_mode(permissions)])
        .args(crate::approvals::arguments(desk.as_ref()))
        .args(["--strict-mcp-config", "--append-system-prompt", &system]);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    if let Some(effort) = effort {
        command.args(["--effort", effort]);
    }
    job.step("Starting");
    let (events, happenings) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    let shared = Shared { turn: None, turns: 1, background: false, anchor: message.anchor.clone() };
    let handle = Arc::new(Handle { notes, shared: Mutex::new(shared), done });
    resident::spawn(at, asker.id, command, state.data.clone(), events).map_err(|e| format!("I could not be started: {e}"))?;
    handle.shared().turn = turn.take();
    handles().insert(at, handle.clone());
    let task = Task {
        state: state.clone(),
        me: me.clone(),
        asker: asker.clone(),
        channel: channel.clone(),
        at,
        copies,
        desk,
        handle: handle.clone(),
    };
    tokio::spawn(task.follow(happenings, noted, finished));
    // Its first message; then it begins, or cannot (a session that cannot be resumed, say).
    let began = match resident::send(at, &prompt).await {
        Ok(()) => tokio::time::timeout(BEGINNING, resident::began(at)).await.unwrap_or(false),
        Err(_) => false,
    };
    if !began {
        // The turn comes back, for the work to be done as before once the session has closed.
        *turn = handle.shared().turn.take();
        close(at).await;
        return Err("its session did not begin".into());
    }
    crate::jobs::keep(&state.db, at, &id, seen, seen_at).await;
    Ok(())
}

/// Closes a place's session, if one is live, and waits until its task has finished (its last changes in).
pub(super) async fn close(at: Place) {
    let handle = handle(at);
    resident::close(at).await;
    if let Some(handle) = handle {
        let mut done = handle.done.clone();
        let _ = done.wait_for(|done| *done).await;
    }
}

/// A session's own task, and what it keeps to answer and bring the changes in.
struct Task {
    state: AppState,
    me: User,
    asker: User,
    channel: Channel,
    at: Place,
    copies: Vec<Copy>,
    desk: Option<crate::approvals::Desk>,
    handle: Arc<Handle>,
}

/// What wakes a session's task.
enum Wake {
    Noted(Note),
    Stopped(String),
    Happened(Option<Happening>),
}

impl Task {
    /// Follows a session until it closes: its steps go to the place's job, each answer is posted with the changes
    /// brought in, and the turn is held while it works.
    async fn follow(
        mut self,
        mut happenings: mpsc::UnboundedReceiver<(Place, Happening)>,
        mut notes: mpsc::UnboundedReceiver<Note>,
        finished: watch::Sender<bool>,
    ) {
        let mut job: Option<Job> = None;
        let mut began = false;
        // Who stopped it, and its last step then.
        let mut stopped: Option<(String, String)> = None;
        loop {
            let stopping = async {
                match (&job, &stopped) {
                    (Some(job), None) => job.stopped().await,
                    _ => std::future::pending().await,
                }
            };
            let wake = tokio::select! {
                Some(note) = notes.recv() => Wake::Noted(note),
                who = stopping => Wake::Stopped(who),
                happening = happenings.recv() => Wake::Happened(happening.map(|(_, h)| h)),
            };
            match wake {
                Wake::Noted(Note::Job(new)) => {
                    // A job shows the session at work already, or its turn is over: the new one ends here.
                    if job.is_none() && !self.handle.shared().idle() {
                        job = Some(*new);
                    } else if job.is_none() {
                        self.thinking(false);
                    }
                }
                Wake::Noted(Note::Settle) => {}
                Wake::Stopped(who) => {
                    let last = job.as_ref().map(Job::last_step).unwrap_or_default();
                    stopped = Some((who, last));
                    resident::stop(self.at);
                }
                Wake::Happened(Some(Happening::Began)) => began = true,
                Wake::Happened(Some(Happening::Step(step))) => self.busy(&mut job).step(&step),
                Wake::Happened(Some(Happening::Woke)) => {
                    self.busy(&mut job);
                }
                Wake::Happened(Some(Happening::Background { running })) => self.handle.shared().background = running,
                Wake::Happened(Some(Happening::Result { text, is_error })) => {
                    self.answered(job.as_ref(), text, is_error, stopped.is_some()).await;
                }
                Wake::Happened(Some(Happening::Closed { why })) => {
                    if began {
                        self.closed(why, stopped.take()).await;
                    }
                    break;
                }
                Wake::Happened(Some(Happening::Other)) => {}
                Wake::Happened(None) => break,
            }
            self.settle(&mut job);
        }
        // The session is gone: its turn goes back, its job ends, its desk closes and its inbox is emptied.
        {
            let mut shared = self.handle.shared();
            shared.turn = None;
            shared.turns = 0;
            shared.background = false;
        }
        if job.take().is_some() {
            self.thinking(false);
        }
        if let Some(desk) = self.desk.take() {
            desk.close(&self.state).await;
        }
        self.empty_inbox();
        {
            let mut handles = handles();
            if handles.get(&self.at).is_some_and(|h| Arc::ptr_eq(h, &self.handle)) {
                handles.remove(&self.at);
            }
        }
        finished.send_replace(true);
    }

    /// The job that shows the session at work, begun if none does (a turn it began by itself), with the turn held.
    fn busy<'a>(&self, job: &'a mut Option<Job>) -> &'a Job {
        {
            let mut shared = self.handle.shared();
            shared.turns = shared.turns.max(1);
            // (A turn it began by itself while idle takes the turn if no other work has it.)
            if shared.turn.is_none() {
                shared.turn = TURN.try_lock().ok();
            }
        }
        job.get_or_insert_with(|| {
            self.thinking(true);
            Job::begin(&self.state, &self.channel, self.at, self.me.id, self.asker.id)
        })
    }

    /// A turn's end: the changes come in, and its answer is posted.
    async fn answered(&mut self, job: Option<&Job>, text: String, is_error: bool, stopped: bool) {
        let background = {
            let mut shared = self.handle.shared();
            shared.turns = shared.turns.saturating_sub(1);
            shared.background
        };
        if let Some(job) = job {
            job.step("Bringing the changes in");
        }
        // While its background tasks run, only what it committed comes in: it may still be writing the rest.
        let landing = if is_error { Landing::Branch("stopped") } else { Landing::Main };
        let changes = self.bring_in(landing, !background).await;
        crate::jobs::ended(&self.state.db, self.at, is_error && !stopped).await;
        let answer = match (is_error, text.is_empty()) {
            (false, false) => text,
            (false, true) => "Done.".to_owned(),
            (true, _) => {
                let said = if text.is_empty() { "unknown".to_owned() } else { text };
                let problem = format!("Claude Code answered with an error: {said}");
                if changes.is_empty() {
                    format!("I couldn't do it just now ({problem}).")
                } else {
                    format!("I stopped before I could answer ({problem}).")
                }
            }
        };
        self.post(answer_body(answer, &changes)).await;
        if background && let Some(job) = job {
            job.step("Waiting for its background tasks");
        }
    }

    /// The session's end, after it began: what it left comes in, and an answer says why it ended if it was at work.
    async fn closed(&mut self, why: Option<Why>, stopped: Option<(String, String)>) {
        let working = !self.handle.shared().idle();
        let answer = match (&stopped, working) {
            (Some((who, step)), _) => {
                let last = if step.is_empty() { String::new() } else { format!(" Last step: {step}.") };
                Some(format!("{who} stopped me before I finished.{last}"))
            }
            (None, true) => {
                let problem = match why {
                    Some(Why::Limit) => "my session reached its limit of 3 hours",
                    Some(Why::Silent) => "my session said nothing for half an hour",
                    _ => "my session ended",
                };
                Some(format!("I stopped before I could answer ({problem})."))
            }
            (None, false) => None,
        };
        // Half-done work never lands on the main branch: it comes in onto a branch of its own.
        let landing = if answer.is_some() { Landing::Branch("stopped") } else { Landing::Main };
        let changes = self.bring_in(landing, true).await;
        if answer.is_some() && stopped.is_none() {
            crate::jobs::ended(&self.state.db, self.at, true).await;
        }
        match answer {
            Some(answer) => self.post(answer_body(answer, &changes)).await,
            None if !changes.is_empty() => self.post(answer_body("My session closed.".into(), &changes)).await,
            None => {}
        }
    }

    /// Once the session is idle (no turn, no background task), the turn goes back to other work, its job ends, and its
    /// inbox is emptied.
    fn settle(&self, job: &mut Option<Job>) {
        let idle = {
            let mut shared = self.handle.shared();
            let idle = shared.idle();
            if idle {
                shared.turn = None;
            }
            idle
        };
        if !idle {
            return;
        }
        if job.take().is_some() {
            self.thinking(false);
        }
        self.empty_inbox();
    }

    /// Empties the session's inbox, unless a message is being sent in (its files are going there).
    fn empty_inbox(&self) {
        let lock = sending(self.at);
        if let Ok(_sending) = lock.try_lock()
            && let Err(problem) = crate::inbox::empty_place(&self.state.data, self.at)
        {
            tracing::warn!("{problem}");
        }
    }

    /// Brings the changes in from every copy it may change: what was left uncommitted too (`leftovers`), or only the
    /// commits. What came in is where the next changes start from.
    async fn bring_in(&mut self, landing: Landing, leftovers: bool) -> Vec<String> {
        let mut changes = Vec::new();
        for copy in self.copies.iter_mut().filter(|c| c.writable) {
            match bring_in_as(&self.state, copy, &self.me, Some(&self.asker), landing, leftovers).await {
                Ok((said, tip)) => {
                    if let Some(tip) = tip {
                        copy.base = tip;
                    }
                    changes.extend(said);
                }
                Err(problem) => {
                    tracing::error!("The agent's work in channel {} could not come in: {problem}", copy.channel.id);
                    changes.push(format!(
                        "My changes to #{} could not come in yet ({problem}); they are kept for next time.",
                        copy.channel.name
                    ));
                }
            }
        }
        changes
    }

    /// Posts an answer in the place, as the agent.
    async fn post(&self, body: String) {
        let anchor = self.handle.shared().anchor.clone();
        post_answer(&self.state, &self.channel, &self.me, self.at.1, anchor, body).await;
    }

    /// Tells the place's members whether the agent is at work there.
    fn thinking(&self, active: bool) {
        let event = Event::Thinking { channel_id: self.at.0, thread_root: self.at.1, user_id: self.me.id, active };
        self.state.live.send(crate::chat::audience(&self.channel), event);
    }
}
