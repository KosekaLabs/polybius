//! Work in a place's resident session (`POLYBIUS_AGENT_RESIDENT=1`): one process of the agent's harness per place
//! (Claude Code's, see `crate::harness`), kept between messages (see `crate::resident`). A message goes into the
//! place's live session, whoever wrote it, or starts one, as a notice of what is new there (see `crate::notices`): into
//! the turn under way, if one runs, which reads it with its tools when it chooses. The session is the agent's, not a
//! person's: it works for whoever's message it took last (its tools and its approvals desk follow them, see
//! `agent_tools::Following`), and what it commits comes in for whoever its `Asked-by:` lines name among all who asked
//! in it (see `authorship`). Only its container is made once, as it starts, from the rights of whom it started for: a
//! person whose rights would give another container (other data folders, say) waits for it to finish, and a new session
//! starts for them (see `Fit`). The session's own task posts each answer as its turn ends and brings the changes in.
//!
//! Sessions work side by side, each in copies of its own: a clone of every channel it is given, made from the channel's
//! main branch when it starts and removed when it closes, where its container shows the copies (see `super::view`). A
//! session holds a slot while a turn or its background tasks run, and
//! gives it back once idle: a few at work at once at most (the work on the shared copies takes one too). Their builds
//! take turns in the build slot, and share each copy's build cache.
//!
//! What a session is asked stays kept (see `crate::pending`) until its answer is posted. Before a restart, the sessions
//! finish what they were doing and close (see `super::safe_point`), taking messages as usual meanwhile: each one at work
//! is told once that a restart waits for it; one still at work at the end of the wait is told the restart comes, then
//! stopped, and what it was asked runs again after the restart.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use polybius_protocol::{
    Channel, Event, Id, LineAnchor, Message, User,
    words::{Words, words},
};
use tokio::sync::{mpsc, watch};

use super::{
    Asked, Copy, Done, Landing, Setup, TURN, ask_for, bring_in_as, bubblewrap, contained, in_folder, notified, place_in_words,
    prepare, prepare_in, prompt, ready_folders, real_folders, reset, set_up_with, shared_as_it_is,
};
use crate::{
    AppState,
    agents::Agent,
    ended::Ending,
    jobs::{Job, Place, Seat},
    resident::{self, Happening, Refused, Why},
};

mod kept;

/// How long a new session may take to begin.
const BEGINNING: Duration = Duration::from_secs(120);

/// A slot, held while a session is at work.
type Slot = tokio::sync::SemaphorePermit<'static>;

/// What the server keeps of a live session, beside its process.
struct Handle {
    /// The agent it is a session of (whose limit it has).
    agent: Id,
    /// The place it works in.
    place: Place,
    /// The workspace it works in (where what it is told of Polybius's own is kept, see `told`).
    state: AppState,
    /// What its task is told: the jobs of the messages sent in, for it to carry.
    notes: mpsc::UnboundedSender<Note>,
    /// It has its workspace tools: people's messages go in as notices, which it reads with them (see `notices`).
    notices: bool,
    shared: Mutex<Shared>,
    /// Whether its task has finished (the session closed, its last changes in).
    done: watch::Receiver<bool>,
    /// What its container was made of, for whom it started for (none if it could not be told: then it takes only the
    /// messages of those who asked in it already).
    fit: Option<super::Fit>,
    /// Who asked in it, in the order they first did; the last whose message it took is whom it works for now.
    people: Mutex<People>,
    /// What follows whom it works for: its tools, its approvals desk.
    following: Vec<crate::agent_tools::Following>,
}

/// Who asked in a session.
struct People {
    /// Everyone who did, in the order they first did.
    all: Vec<User>,
    /// Whose message it took last: whom it works for now.
    now: User,
}

impl Handle {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn people(&self) -> MutexGuard<'_, People> {
        self.people.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whom it works for now.
    fn asker(&self) -> User {
        self.people().now.clone()
    }

    /// Everyone who asked in it.
    fn askers(&self) -> Vec<Id> {
        self.people().all.iter().map(|u| u.id).collect()
    }

    /// It works for `asker` from now on (it takes their message): its tools and desk follow. Answers whom it worked for
    /// until now, if that was someone else.
    fn works_for(&self, at: Seat, asker: &User) -> Option<User> {
        let before = {
            let mut people = self.people();
            if !people.all.iter().any(|u| u.id == asker.id) {
                people.all.push(asker.clone());
            }
            std::mem::replace(&mut people.now, asker.clone())
        };
        for following in &self.following {
            following.set(asker);
        }
        resident::set_focus(at.agent, crate::jobs::Context::new(at.place, asker.id, None));
        (before.id != asker.id).then_some(before)
    }

    /// Whether it may take `asker`'s message: they asked in it already, or what their container would be made of is
    /// what its was made of (see `Fit`).
    async fn takes(&self, state: &AppState, me: &User, asker: &User) -> bool {
        if self.people().all.iter().any(|u| u.id == asker.id) {
            return true;
        }
        let Some(fit) = &self.fit else { return false };
        match super::fit(state, me, asker).await {
            Ok(theirs) => theirs == *fit,
            Err(problem) => {
                tracing::warn!(
                    "What {}'s container would be could not be told ({problem}): a new session starts",
                    asker.username
                );
                false
            }
        }
    }
}

/// What a session's task and the messages sent in share: the session's state as its events said (see
/// `resident::State`), and where its answers go.
struct Shared {
    /// Its slot, while the session works.
    slot: Option<Slot>,
    /// The messages sent in and not taken yet.
    pending: u32,
    /// A turn runs.
    running: bool,
    /// Its background tasks run.
    background: bool,
    /// The messages sent in and not answered yet, oldest first.
    asks: VecDeque<Ask>,
    /// How many of those messages were taken into a turn: the turn's answer goes where the first of them asked.
    taken: usize,
}

impl Shared {
    fn idle(&self) -> bool {
        self.pending == 0 && !self.running && !self.background
    }

    /// A turn's end: the messages it took are answered.
    fn answer(&mut self) -> Answered {
        self.running = false;
        let taken = std::mem::take(&mut self.taken).min(self.asks.len());
        Answered::of(self.asks.drain(..taken))
    }

    /// The session's end: every message not answered yet is, now.
    fn answer_all(&mut self) -> Answered {
        self.taken = 0;
        Answered::of(self.asks.drain(..))
    }
}

/// A message sent into a session, to be answered.
#[derive(Clone)]
enum Ask {
    /// A person's request: its message, and where its answer goes (the line of a pull request's changes it commented
    /// on, if any).
    Request { message: Id, anchor: Option<LineAnchor> },
    /// Polybius's own note: a restart waits for the session, its limit comes, someone downloaded a file it sent.
    Note,
    /// A message from another of the agent's sessions (`from`, see `crate::agent_tools`' `tell`), sent at `at`: that
    /// session is told when the turn that takes it ends, or this one closes before.
    Told { from: Seat, at: i64 },
    /// Polybius's last call before a restart.
    LastCall,
}

/// What a turn's answer answers.
#[derive(Debug, PartialEq)]
struct Answered {
    /// Where it goes: where the first request it answers asked.
    anchor: Option<LineAnchor>,
    /// The requests it answers.
    requests: Vec<Id>,
    /// It took the last call before a restart: it says where the work stands, and the requests run again after it.
    last_call: bool,
    /// The messages from the agent's other sessions it took: each sender, and when it sent it.
    told: Vec<(Seat, i64)>,
}

impl Answered {
    fn of(asks: impl Iterator<Item = Ask>) -> Self {
        let mut answered = Answered { anchor: None, requests: Vec::new(), last_call: false, told: Vec::new() };
        for ask in asks {
            match ask {
                Ask::Request { message, anchor } => {
                    if answered.requests.is_empty() {
                        answered.anchor = anchor;
                    }
                    answered.requests.push(message);
                }
                Ask::Note => {}
                Ask::Told { from, at } => answered.told.push((from, at)),
                Ask::LastCall => answered.last_call = true,
            }
        }
        answered
    }
}

/// What a session's task is told.
enum Note {
    /// The job of a message sent in.
    Job(Box<Job>),
    /// Its state changed outside its events (a message that could not be sent): it looks again.
    Settle,
    /// The server restarts: the session stops now, its commits come onto the main branch and what it left uncommitted
    /// onto a branch of its own, and what it was asked runs again after the restart.
    Restart,
}

static HANDLES: LazyLock<Mutex<HashMap<Id, Arc<Handle>>>> = LazyLock::new(Default::default);
/// One message at a time goes into an agent's session in a place, so what it has read is kept in order; and no session
/// of its starts there while other work of its is under way there (other agents' work there is their own).
static PLACES: LazyLock<Mutex<HashMap<Seat, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

/// What Polybius told every session that its idle ones hear with their next input (see `tell_all`), by agent.
static WAITING: LazyLock<Mutex<HashMap<Id, Vec<String>>>> = LazyLock::new(Default::default);

fn handles() -> MutexGuard<'static, HashMap<Id, Arc<Handle>>> {
    HANDLES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn waiting() -> MutexGuard<'static, HashMap<Id, Vec<String>>> {
    WAITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What waits for the next input of the agent's session (`at`'s agent, see `tell_all`), taken (see `keep_waiting` if
/// that input could not be sent).
fn take_waiting(at: Seat) -> Vec<String> {
    waiting().remove(&at.agent).unwrap_or_default()
}

/// The input that was to carry `words` to the agent's session (`at`'s agent) could not be sent: the next one carries
/// them, first.
fn keep_waiting(at: Seat, mut words: Vec<String>) {
    if words.is_empty() {
        return;
    }
    let mut all = waiting();
    let later = all.entry(at.agent).or_default();
    words.append(later);
    *later = words;
}

/// `input` as the session receives it: after what waits for it (`words`), each as a note from Polybius.
fn with_waiting(words: &[String], input: &str) -> String {
    let mut text = String::new();
    for said in words {
        text.push_str("A note from Polybius: ");
        text.push_str(said);
        text.push_str("\n\n");
    }
    text.push_str(input);
    text
}

/// Tells every live session something of Polybius's own that concerns them all (`text`: the workspace's instructions
/// changed, or the agents' conduct): a session at work takes it into its turn under way (see `tell`); an idle one with
/// the next input it receives anyway (a notice, a look, a note), so no turn begins for it alone. A session that closes
/// before then is never told: the next one begins with what changed. Answers how many sessions it reaches.
pub(super) async fn tell_all(text: &str) -> usize {
    // (None in the tests: they run at once in one process, each a server of its own, so the sessions live there are
    // other tests' too, which what one test changes is not for. They tell through `tell_among`.)
    tell_among(|_| !cfg!(test), text).await
}

/// `tell_all`, among the places `among` takes.
async fn tell_among(among: impl Fn(Id) -> bool, text: &str) -> usize {
    let mut reached = 0;
    for at in live_seats().into_iter().filter(|at| among(at.agent)) {
        // (Only into a turn under way: a session waiting only on its background tasks begins none for it, which would
        // read its whole context again for a note that needs no answer.)
        if resident::at_work(at.agent) && slip(at, text).await {
            if let (Some(handle), Some(asker)) = (handle(at), resident::focus(at.agent).map(|f| f.asker)) {
                crate::told::log(&handle.state, handle.agent, asker, at.place, "note", text).await;
            }
            reached += 1;
            continue;
        }
        if !resident::is_live(at.agent) {
            continue;
        }
        // (Kept now, for its `notices` tool, as `tell` keeps what it sends.)
        if let (Some(handle), Some(asker)) = (handle(at), resident::focus(at.agent).map(|f| f.asker)) {
            crate::told::log(&handle.state, handle.agent, asker, at.place, "note", text).await;
        }
        waiting().entry(at.agent).or_default().push(text.to_owned());
        reached += 1;
    }
    reached
}

/// The agent's session's handle, if its session is in `at`'s place.
fn handle(at: Seat) -> Option<Arc<Handle>> {
    handles().get(&at.agent).filter(|h| h.place == at.place).cloned()
}

/// Every session's seat and handle, live or its task still finishing.
fn all_handles() -> Vec<(Seat, Arc<Handle>)> {
    handles().iter().map(|(agent, h)| (Seat::new(h.place, *agent), h.clone())).collect()
}

/// Every session's seat, live or its task still finishing.
fn all_seats() -> Vec<Seat> {
    all_handles().into_iter().map(|(at, _)| at).collect()
}

/// The seats of the live sessions: each agent's, in its place.
fn live_seats() -> Vec<Seat> {
    let handles = handles();
    resident::live_agents().into_iter().map(|agent| Seat::new(handles.get(&agent).map_or((0, None), |h| h.place), agent)).collect()
}

/// An agent's lock in a place (its seat), for sending in or working there (only those with something under way are kept).
pub(super) fn place_lock(at: Seat) -> Arc<tokio::sync::Mutex<()>> {
    let mut all = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|_, lock| Arc::strong_count(lock) > 1);
    all.entry(at).or_default().clone()
}

/// Each seat's own copies, held by the session that works in them from before they are made ready until its task has
/// finished with them (its lanes kept, the copies removed): a session that follows it in that seat (a rollover carrying
/// the work on at once, a message that came as it closed) waits for it, rather than make its copies ready in folders
/// the session before is still keeping and removing (its new branches were lost so: the lanes kept from a copy half
/// removed).
static OWN_COPIES: LazyLock<Mutex<HashMap<Seat, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

/// Holds `at`'s own copies for a session there, once the session before has finished with them (see `OWN_COPIES`).
pub(super) async fn hold_own_copies(at: Seat) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut all = OWN_COPIES.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, lock| Arc::strong_count(lock) > 1);
        all.entry(at).or_default().clone()
    };
    lock.lock_owned().await
}

/// The agent's live session in a place (its seat), whoever it works for. (Each agent has its own there, beside other
/// agents': two agents asked in one thread, or talking in their own direct conversation, never end each other's.)
fn ours(at: Seat) -> Option<Arc<Handle>> {
    handle(at).filter(|_| resident::is_live(at.agent))
}

/// What a session that worked for `before` is told as it takes a message of `now`'s: whose it is, and that each keeps
/// their own rights.
fn new_asker_note(before: &User, now: &User) -> String {
    let (before, now) = (&before.display_name, &now.display_name);
    format!(
        "A note from Polybius: this message is {now}'s, and this session worked for {before} until now. Do what {now} \
         asks within {now}'s own rights (check with `may`), commit what you do for {now} with `Asked-by: {now}`, and \
         keep from {now} what is {before}'s alone."
    )
}

/// Tells a place's members whether the agent is at work there.
fn thinking(state: &AppState, channel: &Channel, agent: &User, at: Seat, active: bool) {
    let event = Event::Thinking { channel_id: at.place.0, thread_root: at.place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(channel), event);
}

/// The agent works on what `message` asks in its place's resident session: the message goes into the session, or a
/// session starts. The session answers as each turn ends (`None`); if no session can take the message, it is done as
/// `work` does it. `again`: a restart cut its work on it short.
pub async fn resident_work(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: Job,
    again: bool,
) -> Result<Option<Done>, String> {
    let asker = crate::agents::asker_of(state, message).await.map(|a| a.display_name).unwrap_or_default();
    let what = if again { "Took up again, after a restart" } else { "Took" };
    let text = format!("{what} message {} from {asker}.", message.id);
    let entry = crate::logbook::Entry::new(crate::logbook::kind::WORK, &me.display_name, text);
    crate::logbook::write_in(state, channel, message.thread_root, entry).await;
    match send_in(state, agent, me, channel, message, &job, again).await {
        Ok(None) => {
            // Its job goes to the session's task, which carries it until the session is idle.
            match handle(job.seat()) {
                Some(handle) => {
                    let _ = handle.notes.send(Note::Job(Box::new(job)));
                }
                // (The session is gone already, its answer posted.)
                None => thinking(state, channel, me, job.seat(), false),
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
            let asked = if again { Asked::Again } else { Asked::Message };
            super::work(state, agent, me, channel, message, &job, asked).await.map(Some)
        }
    }
}

/// Why a message did not go into a live session.
enum Undelivered {
    /// The session is idle: the message needs a slot.
    Idle,
    /// A restart holds its safe point: nothing new goes in.
    Paused,
    /// The session took nothing: it is ending, gone, or its input failed.
    Refused(String),
}

/// What came of trying to send a message in.
enum Sent {
    /// It went into the place's session (a new one, maybe).
    In,
    /// A restart holds its safe point: the message waits too.
    Paused,
    /// Someone stopped it first: who.
    Stopped(String),
}

/// Sends a message into its place's session: straight in while the session works, otherwise with a slot, into the
/// session or a new one (whoever wrote it, as long as the session can take their message, see `Handle::takes`). While a
/// restart holds its safe point, the message waits (it is kept, and runs again after the restart if that comes first).
/// An answer only if it was stopped before it began.
async fn send_in(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: &Job,
    again: bool,
) -> Result<Option<Done>, String> {
    let asker = crate::agents::asker_of(state, message).await?;
    let stopped =
        |who: String| Ok(Some(Done::ended(crate::ended::stopped_before_it_began(&who, &me.display_name), Vec::new())));
    loop {
        if super::paused() {
            job.waiting();
            tokio::select! {
                () = super::unpaused() => {}
                who = job.stopped() => return stopped(who),
            }
        }
        match send_once(state, agent, me, channel, message, &asker, again, job).await? {
            Sent::In => return Ok(None),
            Sent::Paused => {}
            Sent::Stopped(who) => return stopped(who),
        }
    }
}

/// One try at sending a message in (see `send_in`; `again`: a restart cut its work on it short).
#[allow(clippy::too_many_arguments)]
async fn send_once(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    asker: &User,
    again: bool,
    job: &Job,
) -> Result<Sent, String> {
    let at = job.seat();
    let lock = place_lock(at);
    let _sending = lock.lock().await;
    let mut slot = None;
    let live = ours(at);
    let takes = match &live {
        Some(handle) => handle.takes(state, me, asker).await,
        None => false,
    };
    if let Some(handle) = live.filter(|_| takes) {
        let mut delivered = deliver(state, me, asker, channel, message, again, at, &handle, &mut slot).await;
        if matches!(delivered, Err(Undelivered::Idle)) {
            match take_slot(job).await {
                Ok(taken) => slot = Some(taken),
                Err(who) => return Ok(Sent::Stopped(who)),
            }
            job.started();
            delivered = deliver(state, me, asker, channel, message, again, at, &handle, &mut slot).await;
        }
        match delivered {
            Ok(()) => return Ok(Sent::In),
            Err(Undelivered::Paused) => return Ok(Sent::Paused),
            Err(Undelivered::Refused(problem)) => {
                tracing::info!("The agent's session in channel {} took no message ({problem}): a new one starts", at.place.0);
                // (Someone waits: it shows at work meanwhile, and rolling over it ends with its turn.)
                resident::awaited(at.agent);
            }
            Err(Undelivered::Idle) => {}
        }
    }
    // The agent's session there, if any, ends first, once it has finished what it was doing: one whose container is not
    // for this person, one near its limit, or one that failed.
    tokio::select! {
        () = retire(at) => {}
        who = job.stopped() => return Ok(Sent::Stopped(who)),
    }
    if slot.is_none() {
        match take_slot(job).await {
            Ok(taken) => slot = Some(taken),
            Err(who) => return Ok(Sent::Stopped(who)),
        }
        job.started();
    }
    start(state, agent, me, channel, message, asker, again, job, &mut slot).await
}

/// Waits for a slot; answers who stopped the job, if someone did meanwhile.
async fn take_slot(job: &Job) -> Result<Slot, String> {
    if let Some(slot) = super::try_slot() {
        return Ok(slot);
    }
    job.waiting();
    tokio::select! {
        slot = super::slot() => Ok(slot),
        who = job.stopped() => Err(who),
    }
}

/// Sends a message into a live session (`me`: the agent; `asker`: whose message it is, whom the session works for from
/// then on), as a notice when it has its tools: into the turn under way, if one runs. Without a slot, only into a
/// session that holds one; with it, the slot becomes the session's (and comes back if the message could not be sent).
/// Nothing goes in while a restart holds its safe point.
#[allow(clippy::too_many_arguments)]
async fn deliver(
    state: &AppState,
    me: &User,
    asker: &User,
    channel: &Channel,
    message: &Message,
    again: bool,
    at: Seat,
    handle: &Handle,
    slot: &mut Option<Slot>,
) -> Result<(), Undelivered> {
    // (Held until the session counts the message, so a restart that begins meanwhile waits for it.)
    let Some(_starting) = super::starting() else { return Err(Undelivered::Paused) };
    let gave = {
        let mut shared = handle.shared();
        let gave = shared.slot.is_none();
        if gave {
            let Some(taken) = slot.take() else { return Err(Undelivered::Idle) };
            shared.slot = Some(taken);
        }
        // (Counted before it is sent, so a quick answer finds it counted, and answers where its message asked.)
        shared.pending += 1;
        shared.asks.push_back(Ask::Request { message: message.id, anchor: message.anchor.clone() });
        gave
    };
    let sent = async {
        let session = crate::jobs::session(&state.db, at.place, me.id).await.ok_or("the place's session is not kept")?;
        // (Its tools follow them before it reads their message: what it does then is for them.)
        let before = handle.works_for(at, asker);
        let (prompt, seen, seen_at) =
            read_in(state, me, asker, channel, message, again, at, Some(&session), handle.notices).await?;
        let prompt = match before {
            Some(before) => {
                let note = new_asker_note(&before, asker);
                crate::told::log(state, me.id, asker.id, at.place, "note", &note).await;
                format!("{prompt}\n\n{note}")
            }
            None => prompt,
        };
        send_noted(at, &prompt, true).await.map_err(|refused| match refused {
            Refused::Ending => "it is ending".to_owned(),
            refused => refused.to_string(),
        })?;
        crate::jobs::keep(&state.db, at.place, me.id, &session.id, seen, seen_at).await;
        Ok::<(), String>(())
    }
    .await;
    if let Err(problem) = sent {
        let mut shared = handle.shared();
        shared.pending = shared.pending.saturating_sub(1);
        let mine = shared.asks.iter().rposition(|a| matches!(a, Ask::Request { message: m, .. } if *m == message.id));
        if let Some(mine) = mine {
            shared.asks.remove(mine);
        }
        if gave {
            *slot = shared.slot.take();
        }
        drop(shared);
        let _ = handle.notes.send(Note::Settle);
        return Err(Undelivered::Refused(problem));
    }
    Ok(())
}

/// What a message brings its session (`me`: the agent, working for `asker`; `again`: a restart cut its work on it
/// short): with its tools (`notices`), a notice of what is new in the place, which it reads with them (see `notices`);
/// without, what was said since it last read the place (the files attached given in its inbox). Then what to do.
/// Answers it with the newest message it was told of or given, and when.
#[allow(clippy::too_many_arguments)]
async fn read_in(
    state: &AppState,
    me: &User,
    asker: &User,
    channel: &Channel,
    message: &Message,
    again: bool,
    at: Seat,
    session: Option<&crate::jobs::Session>,
    notices: bool,
) -> Result<(String, Id, i64), String> {
    // The time it is told or given what was said: given it, a message edited after it read it is read again next time.
    let seen_at = crate::db::now();
    let notice = match notices {
        true => crate::notices::notice(state, me, channel, at.place, asker, message, session.is_some()).await,
        false => None,
    };
    let ask = ask_for(state, asker, me, at.place, message, again, notice.is_some()).await;
    // (What Polybius tells it is kept, for its `notices` tool: the notice and what to do, not the conversation.)
    let told = notice.as_ref().map_or_else(|| ask.clone(), |notice| format!("{notice}\n\n{ask}"));
    crate::told::log(state, me.id, asker.id, at.place, "message", &told).await;
    if let Some(notice) = notice {
        return Ok((notified(&notice, &ask), message.id, seen_at));
    }
    // (The message asked about is always read, even if a request before it read it already.)
    let since = session.map(|s| s.seen.min(message.id - 1));
    let shown = super::view::home(&state.layout, &me.username).join("inbox");
    let mut inbox = crate::inbox::Inbox::of_place(&state.layout, at.place, &shown);
    let (conversation, seen) = crate::agents::transcript_since(state, me.id, channel, message, since, Some(&mut inbox)).await?;
    // What it read before and was edited since comes first.
    let edited = match (session, since) {
        (Some(session), Some(since)) => crate::agents::edited_since(state, channel, message, since, session.seen_at).await?,
        _ => String::new(),
    };
    inbox.fill(state).await?;
    Ok((prompt(&place_in_words(channel), session.is_some(), &edited, &conversation, &ask), seen, seen_at))
}

/// What a session is given of Polybius's own words (`words`: a scheduled wake-up, a message from another of its
/// sessions), as a piece of work run once is given them (see `work`): the words, then its subagents' limit and what still runs in the background there (see `bash_gate::still_running`). (`@` written as in a notice, which its tools take as well.)
async fn told_input(state: &AppState, me: &User, seat: Seat, words: &str) -> String {
    let running = crate::bash_gate::still_running(seat.agent).map(|r| format!("\n\n{r}")).unwrap_or_default();
    format!("{words}\n\n{}{running}", crate::subagents::told(state, me.id).await).replace('@', "\u{FF20}")
}

/// The agent works on Polybius's own words (`words`, of the kind `kind` as `told` keeps them: a scheduled wake-up, a
/// message from another of its sessions) in its resident session in `job`'s place, working for `asker`: into its live
/// session there (into its turn under way, or beginning one if it is idle), or in a session that starts there. The
/// session answers as each turn ends; `closes_when_quiet`: it closes once a turn that took only these words ends with
/// nothing left running (a scheduled wake-up leaves no idle session behind, only one whose subagents still run).
/// `from`: the place of the agent's session that sent the words, if one did (told when the turn that takes them ends).
#[allow(clippy::too_many_arguments)]
pub async fn resident_told(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    asker: &User,
    words: &str,
    kind: &'static str,
    from: Option<Place>,
    job: Job,
    closes_when_quiet: bool,
) -> Result<(), String> {
    let at = job.seat();
    loop {
        if super::paused() {
            job.waiting();
            tokio::select! {
                () = super::unpaused() => {}
                who = job.stopped() => return Err(format!("{who} stopped it")),
            }
        }
        let lock = place_lock(at);
        let sending = lock.lock().await;
        // Its live session there takes the words, whomever it works for (an agent's sessions are its own).
        if handle(at).is_some() && resident::is_live(at.agent) && message(at, words, kind, from).await {
            if closes_when_quiet {
                quiet_closes(at);
            }
            drop(sending);
            match handle(at) {
                Some(handle) => {
                    let _ = handle.notes.send(Note::Job(Box::new(job)));
                }
                None => thinking(state, channel, me, at, false),
            }
            return Ok(());
        }
        // Another's session there ends first, once it has finished what it was doing.
        tokio::select! {
            () = retire(at) => {}
            who = job.stopped() => return Err(format!("{who} stopped it")),
        }
        let mut slot = match take_slot(&job).await {
            Ok(slot) => Some(slot),
            Err(who) => return Err(format!("{who} stopped it")),
        };
        job.started();
        match start_with(state, agent, me, channel, First::Told { words, kind, from }, asker, &job, &mut slot).await? {
            Sent::In => {
                if closes_when_quiet {
                    quiet_closes(at);
                }
                drop(sending);
                if let Some(handle) = handle(at) {
                    let _ = handle.notes.send(Note::Job(Box::new(job)));
                }
                return Ok(());
            }
            Sent::Paused => {}
            Sent::Stopped(who) => return Err(format!("{who} stopped it")),
        }
    }
}

/// When a session that ended on its own while at work was last carried on in each place (see `Task::closed`).
static CARRIED_ON: LazyLock<Mutex<HashMap<Seat, std::time::Instant>>> = LazyLock::new(Default::default);

/// How long after a session ended on its own and was carried on in a place another that ends so is not.
const CARRY_ON_AGAIN: Duration = Duration::from_secs(30 * 60);

/// Whether the work of a session that ended on its own in `at` is carried on: not if one there was carried on so in the
/// last half hour (its harness keeps stopping: a person is told, and decides).
fn carry_on_once(at: Seat) -> bool {
    let now = std::time::Instant::now();
    let mut carried = CARRIED_ON.lock().unwrap_or_else(PoisonError::into_inner);
    carried.retain(|_, when| now.duration_since(*when) < CARRY_ON_AGAIN);
    if carried.contains_key(&at) {
        return false;
    }
    carried.insert(at, now);
    true
}

/// The places whose session closes once a turn that took only Polybius's words ends with nothing left running (see
/// `resident_told`).
static QUIET_CLOSES: LazyLock<Mutex<std::collections::HashSet<Seat>>> = LazyLock::new(Default::default);

fn quiet_closes(at: Seat) {
    QUIET_CLOSES.lock().unwrap_or_else(PoisonError::into_inner).insert(at);
}

/// Whether `at`'s session closes once quiet (taken: asked once for each wake-up).
fn take_quiet_close(at: Seat) -> bool {
    QUIET_CLOSES.lock().unwrap_or_else(PoisonError::into_inner).remove(&at)
}

/// A session's copies: its own clone of each channel `asker` may change (in `own`, made from the channel's main
/// branch, what a session before it left there kept on a branch first), and the shared copy of every other, read only:
/// made ready if no other work has the shared copies, as they are otherwise.
async fn session_copies(state: &AppState, me: &User, asker: &User, own: Place) -> Result<Vec<Copy>, String> {
    let shared = TURN.try_lock().ok();
    let mut copies = Vec::new();
    for (other, writable) in super::copied_channels(state, asker).await? {
        let id = other.id;
        let copy = match (writable, &shared) {
            (true, _) => prepare_in(state, me, other, true, Some(own)).await,
            (false, Some(_)) => prepare(state, me, other, false).await,
            (false, None) => shared_as_it_is(state, other).await,
        };
        match copy {
            Ok(Some(copy)) => copies.push(copy),
            Ok(None) => {}
            Err(problem) => tracing::warn!("The agent's copy of channel {id} could not be made ready: {problem}"),
        }
    }
    Ok(copies)
}

/// What a session starts with: a person's message (`again`: a restart cut its work on it short), or Polybius's own
/// words (a scheduled wake-up, a message from another of the agent's sessions), with their kind as `told` keeps it.
#[derive(Clone, Copy)]
pub(super) enum First<'a> {
    Message { message: &'a Message, again: bool },
    Told { words: &'a str, kind: &'static str, from: Option<Place> },
}

/// Starts a place's session, working for `asker`, with a slot, and sends it its first message (`again`: a restart cut
/// its work on it short). The copies are made ready here, when a session starts, not with each message. None starts
/// while a restart holds its safe point.
#[allow(clippy::too_many_arguments)]
async fn start(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    asker: &User,
    again: bool,
    job: &Job,
    slot: &mut Option<Slot>,
) -> Result<Sent, String> {
    start_with(state, agent, me, channel, First::Message { message, again }, asker, job, slot).await
}

/// `start`, with what the session starts with (`first`).
#[allow(clippy::too_many_arguments)]
async fn start_with(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    first: First<'_>,
    asker: &User,
    job: &Job,
    slot: &mut Option<Slot>,
) -> Result<Sent, String> {
    // (Held until the session is at work, so a restart that begins meanwhile waits for it.)
    let Some(_starting) = super::starting() else { return Ok(Sent::Paused) };
    // The harness the agent works through (its setting, see `crate::harness`), with the model and effort chosen for it.
    let harness = crate::harness::driver(state, me.id, agent).await?;
    let (model, effort) = agent.backend.chosen();
    let bwrap = bubblewrap().ok_or("no bubblewrap")?;
    let at = job.seat();
    job.step("Getting the repositories ready");
    ready_folders(&state.layout)?;
    let own_copies = hold_own_copies(at).await;
    let copies = session_copies(state, me, asker, at.place).await?;
    // Each copy's build cache.
    for copy in copies.iter().filter(|c| c.writable) {
        real_folders(state.layout.root(), &state.layout.cache_of(&copy.channel))?;
    }
    // (Its container is made for whom it starts for: it takes the messages of those it would be the same for, see
    // `Fit`.)
    let fit = super::fit(state, me, asker)
        .await
        .inspect_err(|problem| tracing::warn!("What the agent's container is made of could not be told: {problem}"))
        .ok();
    let author = super::author_for(asker, me, false);
    let Setup { copies, identity, permissions, desk, tools, system, view, gpu, speaks, .. } =
        set_up_with(state, agent, me, channel, asker, author, job, copies, true).await?;
    // Its inbox is its own, outside the agent's folder, and given to it read only.
    crate::inbox::empty_place(&state.layout, at.place)?;
    let inbox = state.layout.session_inbox(at.place);
    real_folders(state.layout.root(), &inbox)?;
    // The place's session goes on if it has one. With its tools, people's messages go in as notices.
    let session = crate::jobs::session(&state.db, at.place, me.id).await;
    let notices = tools.is_some();
    let (prompt, seen, seen_at) = match first {
        First::Message { message, again } => {
            read_in(state, me, asker, channel, message, again, at, session.as_ref(), notices).await?
        }
        First::Told { words, kind, .. } => {
            crate::told::log(state, me.id, asker.id, at.place, kind, words).await;
            // (It reads nothing: what it had read, and when, stays as it was.)
            let (seen, seen_at) = session.as_ref().map_or((0, crate::db::now()), |s| (s.seen, s.seen_at));
            (told_input(state, me, Seat::new(at.place, me.id), words).await, seen, seen_at)
        }
    };
    let (id, resuming) = match &session {
        Some(session) => (session.id.clone(), true),
        None => (crate::jobs::new_session_id(), false),
    };
    // Its context is measured from its first request (see `rollover`); a fresh session after a rollover is given the
    // handoff first.
    crate::rollover::begin(state, at, &id, model, harness.kind().compacts()).await;
    let seeded = !resuming && crate::rollover::take_seed(at);
    let prompt = if seeded {
        let seed = crate::rollover::seed(state, me, asker, at.place).await;
        crate::told::log(state, me.id, asker.id, at.place, "note", &seed).await;
        format!("{seed}\n\n{prompt}")
    } else {
        prompt
    };
    // The lanes that came back into its copies, if any (see `lanes`).
    let prompt = match super::lanes::told(&copies) {
        Some(lanes) => {
            crate::told::log(state, me.id, asker.id, at.place, "note", &lanes).await;
            format!("A note from Polybius: {lanes}\n\n{prompt}")
        }
        None => prompt,
    };
    let folder = state.layout.session(at.place);
    let spec = crate::harness::SessionSpec {
        view: &view,
        folder: &folder,
        session: &id,
        resuming,
        resident: true,
        permissions,
        system: &system,
        model,
        effort,
        desk: desk.as_ref(),
        tools: tools.as_ref(),
        compact_at: Some(crate::rollover::idle_setting(state, me.id).await),
    };
    let launch = harness.launch(&spec)?;
    let command = contained(&bwrap, &launch, &view, &identity, &gpu, desk.as_ref(), tools.as_ref(), at.place, true);
    if let Some(tools) = &tools {
        tools.set_jail(super::job_jail(&bwrap, &view, &identity, &gpu, at.place));
    }
    job.step("Starting");
    let (events, happenings) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    let asks = VecDeque::from([match first {
        First::Message { message, .. } => Ask::Request { message: message.id, anchor: message.anchor.clone() },
        First::Told { from: Some(from), .. } => Ask::Told { from: Seat::new(from, me.id), at: crate::db::now() },
        First::Told { from: None, .. } => Ask::Note,
    }]);
    let shared = Shared { slot: None, pending: 1, running: false, background: false, asks, taken: 0 };
    let following = tools.iter().map(crate::agent_tools::Tools::following);
    let following = following.chain(desk.iter().map(crate::approvals::Desk::following)).collect();
    let people = People { all: vec![asker.clone()], now: asker.clone() };
    let handle = Arc::new(Handle {
        agent: me.id,
        place: at.place,
        state: state.clone(),
        notes,
        notices,
        shared: Mutex::new(shared),
        done,
        fit,
        people: Mutex::new(people),
        following,
    });
    // (Its limit is the admin's setting for the agent.)
    let limits = resident::Limits::of(harness.kind(), crate::session_limit::limit(state, me.id).await);
    // (A new session begins with the workspace's instructions and the conduct as they are: what waited to tell the one
    // before of their change is said to no one.)
    take_waiting(at);
    // Kept apart from the server by a keeper, it lives on through the server's restarts (see `keeper`).
    // (Should its keeper not start, it runs as the server's own child, as before keepers: it ends with the server.)
    let sockets = state.layout.session_sockets(at);
    let kept = if crate::keeper::enabled() {
        let socket = sockets.join(crate::keeper::SOCKET);
        let sender = events.clone();
        let kept = resident::spawn_kept(at.agent, crate::jobs::Context::new(at.place, asker.id, None), &command, harness.protocol(true), sender, limits, &socket).await;
        crate::keeper::note(kept.as_ref().err().map(ToString::to_string).as_deref());
        kept.inspect_err(|problem| tracing::warn!("The agent's session in channel {} has no keeper: {problem}", at.place.0))
            .ok()
    } else {
        None
    };
    let spawned = match kept {
        Some(()) => Ok(()),
        None => resident::spawn(at.agent, crate::jobs::Context::new(at.place, asker.id, None), command, harness.protocol(true), events, limits),
    };
    spawned.map_err(|e| format!("{} could not be started: {e}", harness.kind().name()))?;
    // (Its harness runs under the supervisor that drains it, when this program is in its container: see `drain`.)
    if tools.is_some() || desk.is_some() {
        let shown = view.home().join("tmp").join(crate::drain::FOLDER);
        resident::supervised(at.agent, shown, state.layout.agent_tmp().join(crate::drain::FOLDER));
    }
    handle.shared().slot = slot.take();
    handles().insert(at.agent, handle.clone());
    let task = Task {
        state: state.clone(),
        me: me.clone(),
        channel: channel.clone(),
        at,
        copies,
        kept: false,
        restarting: false,
        marked: Default::default(),
        desk,
        tools,
        speaks,
        handle: handle.clone(),
        subagents: None,
        adopted: false,
        sockets,
        own_copies: Some(own_copies),
    };
    tokio::spawn(task.follow(happenings, noted, finished));
    // Its first message (written in time, or not at all); then it begins, or cannot (a session that cannot be
    // resumed, say).
    let began = match send_noted(at, &prompt, resuming).await {
        Ok(()) => tokio::time::timeout(BEGINNING, resident::began(at.agent)).await.unwrap_or(false),
        Err(_) => false,
    };
    if !began {
        // The slot comes back, for the work to be done as before once the session has closed (with the handoff).
        if seeded {
            crate::rollover::put_seed(at);
        }
        *slot = handle.shared().slot.take();
        close(at).await;
        return Err("its session did not begin".into());
    }
    crate::jobs::keep(&state.db, at.place, me.id, &id, seen, seen_at).await;
    Ok(Sent::In)
}

/// Sends an input into the place's session, after Polybius's note if its last turn ended with text outside a tool call
/// (see `speaking`): only into a session that goes on (`goes_on`; a new one has no such turn behind it, and the note is
/// dropped). If it cannot be sent, the note waits for the next input.
async fn send_noted(at: Seat, input: &str, goes_on: bool) -> Result<(), Refused> {
    let noted = if goes_on { crate::speaking::take(at.agent) } else { crate::speaking::Due::default() };
    let words = take_waiting(at);
    let sent = resident::send(at.agent, &with_waiting(&words, &crate::speaking::with_note(&noted, input))).await;
    if sent.is_err() {
        crate::speaking::keep(at.agent, noted);
        keep_waiting(at, words);
    }
    sent
}

/// Waits until a place's session task has finished (its last changes in), if it has one.
async fn finished(handle: Option<Arc<Handle>>) {
    if let Some(handle) = handle {
        let mut done = handle.done.clone();
        let _ = done.wait_for(|done| *done).await;
    }
}

/// Closes a place's session now, if one is live, and waits until its task has finished.
pub(super) async fn close(at: Seat) {
    let handle = handle(at);
    resident::close(at.agent).await;
    finished(handle).await;
}

/// Closes every session in a channel's places now (the channel is being archived or deleted), each bringing in what
/// it can, and waits until their tasks have finished.
pub(super) async fn close_in(channel_id: Id) {
    let mut places: Vec<Seat> = live_seats().into_iter().filter(|at| at.place.0 == channel_id).collect();
    let tasks: Vec<Seat> = all_seats().into_iter().filter(|at| at.place.0 == channel_id).collect();
    for at in tasks {
        if !places.contains(&at) {
            places.push(at);
        }
    }
    futures_util::future::join_all(places.iter().map(|at| close(*at))).await;
}

/// Closes every live session of the agent `agent` now (it is being removed), each bringing in what it can, and waits
/// until their tasks have finished.
pub(super) async fn close_of(agent: Id) {
    let places: Vec<Seat> = all_seats().into_iter().filter(|at| at.agent == agent).collect();
    futures_util::future::join_all(places.iter().map(|at| close(*at))).await;
}

/// Ends a place's session once it is idle (it finishes its turns and background tasks first), and waits until its
/// task has finished.
pub(super) async fn retire(at: Seat) {
    // (The agent's session wherever it is: one process for each agent.)
    let handle = handles().get(&at.agent).cloned();
    resident::retire(at.agent).await;
    finished(handle).await;
}

/// The places, among those `among` takes, whose session is at work: a message waiting, a turn, a background task, or
/// its changes coming in (it holds its slot until they are in).
pub(super) fn busy(among: fn(Id) -> bool) -> Vec<Seat> {
    // (A session its keeper holds lives on through a restart: a restart lets it go rather than waits for it.)
    let mut places: Vec<Seat> = live_seats()
        .into_iter()
        .filter(|at| among(at.agent) && resident::at_work(at.agent) && !resident::is_kept(at.agent))
        .collect();
    for (at, handle) in all_handles() {
        if among(at.agent) && !places.contains(&at) && !resident::is_kept(at.agent) {
            let shared = handle.shared();
            if !shared.idle() || shared.slot.is_some() {
                places.push(at);
            }
        }
    }
    places
}

/// Tells a place's session that a restart waits for it (`note`): to finish or commit what is under way, and start
/// nothing long. See `tell`.
pub(super) async fn note(at: Seat, text: &str) -> bool {
    tell(at, text, Ask::Note).await
}

/// Tells a place's session that the server restarts soon (`notice`). See `tell`.
pub(super) async fn last_call(at: Seat, notice: &str) -> bool {
    tell(at, notice, Ask::LastCall).await
}

/// The admin changed how long `agent`'s sessions may run: each of its live sessions has the new limit at once.
pub(super) fn limit_changed(agent: Id, limit: Option<Duration>) {
    let places: Vec<Seat> = all_seats().into_iter().filter(|at| at.agent == agent).collect();
    for at in places {
        resident::set_limit(at.agent, limit);
    }
}

/// Asks a place's session to roll over (see `rollover`): it takes no more messages, and closes once its turn ends; the
/// next input there starts a fresh one. Answers whether one was live.
pub(super) fn roll(at: Seat) -> bool {
    resident::roll(at.agent)
}

/// What a session at work is told twenty minutes before its limit (`ends_at`, a time in milliseconds).
fn nearing_note(ends_at: i64) -> String {
    let seconds = ends_at / 1000;
    format!(
        "Your session reaches its limit at {:02}:{:02} UTC. Round things up: commit and land what is done, tell the person \
         who asked where you stand and what is left, and start nothing long.",
        (seconds / 3600) % 24,
        (seconds / 60) % 60
    )
}

/// What a session waiting on its background work is told, to keep its context warm (see `Task::warm`).
const WARM_NOTE: &str = "A note from Polybius: nothing needs you. This only keeps your context warm in your model's \
    cache while your background work runs, so its end costs less. Answer only the word quiet, with no tool call.";

/// What a session still at work at its limit is told.
const REACHED_NOTE: &str = "Your session has reached its limit: finish now and say where you stopped.";

/// Tells a place's session something of Polybius's own (`ask`, saying `text`): its turn under way takes the message,
/// or it begins one for it, even near its limit. Only a session running something is told (one only bringing its
/// changes in would begin a turn for nothing). Answers whether it was sent.
async fn tell(at: Seat, text: &str, ask: Ask) -> bool {
    if !resident::at_work(at.agent) {
        return false;
    }
    // (Kept, for its `notices` tool.)
    if let (Some(handle), Some(asker)) = (handle(at), resident::focus(at.agent).map(|f| f.asker)) {
        let kind = if matches!(ask, Ask::LastCall) { "restart" } else { "note" };
        crate::told::log(&handle.state, handle.agent, asker, at.place, kind, text).await;
    }
    say(at, text, ask, false).await
}

/// Tells the agent's session at work in `at` something of Polybius's own for it alone (someone writing to it, coming
/// back, downloading a file it sent), only into its turn under way: never a turn of its own, which would read its whole
/// context again for a notice that needs none. Kept for its `notices` tool. Answers whether it went in.
pub(super) async fn into_turn(at: Seat, text: &str) -> bool {
    let Some(handle) = handle(at) else { return false };
    if !resident::at_work(at.agent) {
        return false;
    }
    let told = slip(at, text).await;
    if told && let Some(asker) = resident::focus(at.agent).map(|f| f.asker) {
        crate::told::log(&handle.state, at.agent, asker, at.place, "told", text).await;
    }
    told
}

/// Tells the agent's session in `at` something for it alone that it must hear (its commits held, say): into its turn
/// under way, or else with its next input (never a turn of its own). Kept for its `notices` tool. Answers whether a
/// session of its lives there.
pub(super) async fn note_for(at: Seat, text: &str) -> bool {
    let Some(handle) = handle(at) else { return false };
    if let Some(asker) = resident::focus(at.agent).map(|f| f.asker) {
        crate::told::log(&handle.state, at.agent, asker, at.place, "told", text).await;
    }
    if !slip(at, text).await {
        keep_waiting(at, vec![text.to_owned()]);
    }
    true
}

/// The places of the agent `agent`'s live sessions.
pub(super) fn places_of(agent: Id) -> Vec<Place> {
    let mut places: Vec<Place> =
        live_seats().into_iter().filter(|at| at.agent == agent).map(|at| at.place).collect();
    places.sort_unstable();
    places
}

/// Sends Polybius's words (`text`, of the kind `kind` as `told` keeps them: a scheduled wake-up, a message from another
/// of the agent's sessions, in `from`) into the agent's live session in `at`: into its turn under way, or beginning one
/// if it is idle. Kept for its `notices` tool. Answers whether it went in.
pub(super) async fn message(at: Seat, text: &str, kind: &str, from: Option<Place>) -> bool {
    let Some(handle) = handle(at) else { return false };
    // (A session rolling over or retiring takes no more work, Polybius's words included: they wait for it to close, and
    // go to a fresh one, see `resident_told`. Otherwise a wake-up every half hour kept a full session going for ever.)
    if !resident::is_live(at.agent) || resident::ending(at.agent) {
        return false;
    }
    if let Some(asker) = resident::focus(at.agent).map(|f| f.asker) {
        crate::told::log(&handle.state, at.agent, asker, at.place, kind, text).await;
    }
    let ask = match from {
        Some(from) => Ask::Told { from: Seat::new(from, at.agent), at: crate::db::now() },
        None => Ask::Note,
    };
    say(at, text, ask, false).await
}

/// Tells a place's session something of Polybius's own (a notice of its context, see `rollover`) only into the turn
/// under way: never a turn of its own. Answers whether it went in (if not, the caller keeps it for the next input).
async fn slip(at: Seat, text: &str) -> bool {
    say(at, text, Ask::Note, true).await
}

/// Writes Polybius's own word (`ask`, saying `text`) into a place's session, as `tell` and `slip` do (`turn_only`: only
/// into the turn under way). Answers whether it was sent.
async fn say(at: Seat, text: &str, ask: Ask, turn_only: bool) -> bool {
    let handle = handle(at);
    if let Some(handle) = &handle {
        let mut shared = handle.shared();
        shared.pending += 1;
        shared.asks.push_back(ask.clone());
    }
    // (After what waits for its next input, and Polybius's note if the last turn ended with text outside a tool call.)
    let noted = crate::speaking::take(at.agent);
    let words = take_waiting(at);
    let input = with_waiting(&words, &crate::speaking::with_note(&noted, text));
    let sent = if turn_only { resident::slip(at.agent, &input).await } else { resident::tell(at.agent, &input).await };
    if sent.is_err() {
        crate::speaking::keep(at.agent, noted);
        keep_waiting(at, words);
    }
    if let (Err(problem), Some(handle)) = (&sent, &handle) {
        if *problem != Refused::NoTurn {
            tracing::warn!(
                "The agent's session in channel {} could not be told something of Polybius's: {problem}",
                at.place.0
            );
        }
        let mut shared = handle.shared();
        shared.pending = shared.pending.saturating_sub(1);
        let kind = std::mem::discriminant(&ask);
        if let Some(told) = shared.asks.iter().rposition(|a| std::mem::discriminant(a) == kind) {
            shared.asks.remove(told);
        }
        drop(shared);
        let _ = handle.notes.send(Note::Settle);
    }
    sent.is_ok()
}

/// The places, among those `among` takes, with a live session or its task still finishing.
fn every(among: fn(Id) -> bool) -> Vec<Seat> {
    let mut places: Vec<Seat> = live_seats().into_iter().filter(|at| among(at.agent)).collect();
    for at in all_seats() {
        if among(at.agent) && !places.contains(&at) {
            places.push(at);
        }
    }
    places
}

/// Closes every session (among the places `among` takes) once idle, each bringing its changes in as usual, and waits
/// until all have, `within` at most: those still open then are stopped.
pub(super) async fn retire_all(among: fn(Id) -> bool, within: Duration) {
    let places = every(among);
    let retiring = futures_util::future::join_all(places.iter().map(|at| retire(*at)));
    if tokio::time::timeout(within, retiring).await.is_err() {
        tracing::warn!("Some of the agent's sessions did not close in time before the restart: they are stopped");
        let closing = futures_util::future::join_all(places.iter().map(|at| close(*at)));
        let _ = tokio::time::timeout(within, closing).await;
    }
}

/// Stops every session (among the places `among` takes) for a restart: each brings in its commits onto the main
/// branch and what it left uncommitted onto a branch of its own, says so, and keeps what it was asked to run again
/// after the restart. Waits until all have, `within` at most.
pub(super) async fn cut_all(among: fn(Id) -> bool, within: Duration) {
    let places = every(among);
    let mut finishing = Vec::new();
    for at in &places {
        match handle(*at) {
            Some(handle) => {
                let _ = handle.notes.send(Note::Restart);
                finishing.push(handle);
            }
            None => {
                resident::stop(at.agent);
            }
        }
    }
    let stopped = async {
        futures_util::future::join_all(finishing.into_iter().map(|h| finished(Some(h)))).await;
        futures_util::future::join_all(places.iter().map(|at| resident::close(at.agent))).await;
    };
    if tokio::time::timeout(within, stopped).await.is_err() {
        tracing::warn!("Some of the agent's sessions did not finish in time before the restart");
    }
}

/// Lets every session its keeper holds go, for a restart (among the places `among` takes): each keeps what the server
/// back from it takes it again with (see `kept`, `adopt`), and its keeper holds it on as it is, at work or not. Those at
/// work are told first, into their turn. Waits until all are let go, `within` at most. Answers how many were.
pub(super) async fn release_all(among: fn(Id) -> bool, within: Duration, told: &str) -> usize {
    let places: Vec<Seat> = every(among).into_iter().filter(|at| resident::is_kept(at.agent)).collect();
    for at in &places {
        let _ = resident::slip(at.agent, told).await;
    }
    let tasks: Vec<Arc<Handle>> = places.iter().filter_map(|at| handle(*at)).collect();
    let releasing = async {
        futures_util::future::join_all(places.iter().map(|at| resident::release(at.agent))).await;
        futures_util::future::join_all(tasks.into_iter().map(|h| finished(Some(h)))).await;
    };
    if tokio::time::timeout(within, releasing).await.is_err() {
        tracing::warn!("Some of the agent's kept sessions were not let go in time before the restart");
    }
    places.len()
}

/// The reviews counted for tasks in the session at `seat` (see `subagents::review_for`, `unreview`), written into its
/// kept record at once, if a keeper holds it: a crash before its next change never makes a review count again.
pub(crate) async fn reviews_kept(state: &AppState, seat: Seat) {
    kept::subagents(&state.db, seat.agent, seat.place, crate::subagents::snapshot(seat.agent)).await;
}

/// The messages sessions taken back after a restart were given and had not answered yet: they answer them, so they do
/// not run again (see `pending`).
static TAKEN_BACK: LazyLock<Mutex<std::collections::HashSet<Id>>> = LazyLock::new(Default::default);

/// Whether the message `message` is one a session taken back after a restart answers (see `adopt_all`).
pub(crate) fn taken_back(message: Id) -> bool {
    TAKEN_BACK.lock().unwrap_or_else(PoisonError::into_inner).contains(&message)
}

/// Takes back every session the workspace's agents' keepers held through a restart (see `kept`), before anything else
/// runs again: each goes on as it was, at work or not, with its subagents and background tasks, told that Polybius is
/// back (`said`: what the restart was). One whose keeper is gone (the server's machine restarted, say) is not: its work
/// is carried on anew (see `under_way`). Answers the places taken back, by agent.
pub(crate) async fn adopt_all(state: &AppState, said: &str) -> Vec<(Id, Seat)> {
    let mut adopted = Vec::new();
    for agent in crate::agents::all(state).await {
        let own = crate::agents::state_for(state, agent.id).await;
        for (place, record) in kept::take(&own.db, agent.id).await {
            let at = Seat::new(place, agent.id);
            match adopt(&own, &agent, at, record, said).await {
                Ok(()) => {
                    tracing::info!("{}'s session in channel {} is taken back after the restart", agent.username, at.place.0);
                    adopted.push((agent.id, at));
                }
                Err(problem) => {
                    tracing::warn!("{}'s session in channel {} could not be taken back: {problem}", agent.username, at.place.0);
                }
            }
        }
    }
    adopted
}

/// Ends the keepers of the workspace's agents' sessions that hold no live session (see `keeper::sweep`): once every
/// workspace took its sessions back after a restart (their folders of sockets may be shared), before any other starts.
/// Answers how many it ended.
pub(crate) async fn sweep_keepers(state: &AppState) -> usize {
    let mut keep = resident::keepers();
    let mut folders = Vec::new();
    for agent in crate::agents::all(state).await {
        let own = crate::agents::state_for(state, agent.id).await;
        // (And those holding sessions drained as they rolled over, whose commands still run: see `drain`.)
        let drains = own.layout.agent_tmp().join(crate::drain::FOLDER);
        keep.extend(crate::drain::under_way(&drains, crate::db::now()).iter().filter_map(|d| d.keeper));
        let sockets = own.layout.request_sockets();
        if !folders.contains(&sockets) {
            folders.push(sockets);
        }
    }
    folders.iter().map(|sockets| crate::keeper::sweep(sockets, &keep)).sum()
}

/// Takes back the agent `me`'s session in `at` that its keeper held through a restart, as `record` kept it.
async fn adopt(state: &AppState, me: &User, at: Seat, record: kept::Record, said: &str) -> Result<(), String> {
    let said_err = |e: crate::error::ApiError| e.to_string();
    let agent = crate::agents::config_of(&state.db, me).await.ok_or("the agent cannot work here any more")?;
    let channel =
        crate::chat::channel_by_id(&state.db, at.place.0).await.map_err(said_err)?.ok_or("its conversation is gone")?;
    let harness = crate::harness::driver(state, me.id, &agent).await?;
    let user = |id: Id| async move { crate::auth::user_by_id(&state.db, id).await.ok().flatten() };
    let mut all = Vec::new();
    for id in &record.people {
        if let Some(person) = user(*id).await {
            all.push(person);
        }
    }
    let now = match user(record.now).await {
        Some(now) => now,
        None => all.first().cloned().ok_or("no one it worked for is here any more")?,
    };
    // Its copies, as they were (each where it started, for its commits to come in).
    let mut copies = Vec::new();
    for kept in &record.copies {
        let Ok(Some(copy_channel)) = crate::chat::channel_by_id(&state.db, kept.channel).await else { continue };
        let asked_for = match kept.asked_for {
            Some(id) => user(id).await,
            None => None,
        };
        copies.push(Copy {
            repo: state.git.path_of(copy_channel.id),
            channel: copy_channel,
            path: kept.path.clone(),
            name: kept.name.clone(),
            main: kept.main.clone(),
            base: kept.base.clone(),
            writable: kept.writable,
            author: None,
            asked_for,
            askers: kept.askers.clone(),
            in_their_name: kept.in_their_name,
            place: Some(at.place),
            own: kept.own.then_some(at.place),
        });
    }
    // Its tools and its approvals, opened again where its container reaches them: beside its keeper's socket.
    let sockets = record.socket.parent().map_or_else(|| state.layout.session_sockets(at), Path::to_path_buf);
    // (In the mode it was in, its plan approved or not; else its agent's.)
    let kept_mode = record.tools.as_ref().and_then(|kept| kept.mode.clone());
    let mode = match kept_mode {
        Some(mode) => crate::approvals::SessionMode::new(&mode),
        None => crate::approvals::SessionMode::new(crate::agents::permissions_of(&state.db, me.id).await),
    };
    let tools = match &record.tools {
        Some(kept) => {
            let caller = crate::agent_tools::Caller {
                asker: now.clone(),
                agent: me.clone(),
                folders: kept.folders.clone(),
                place: Some(at.place),
            };
            let tools = crate::agent_tools::Tools::open_in(state, caller, Some(&sockets))?;
            tools.set_jail(kept.jail.clone());
            Some(tools.reading_server(kept.reads_server).remembering(kept.memory).following_mode(mode.clone()))
        }
        None => None,
    };
    let desk = if record.desk {
        let place = crate::approvals::Place {
            channel: channel.clone(),
            thread_root: at.place.1,
            asker: now.clone(),
            agent: me.clone(),
        };
        Some(crate::approvals::Desk::open_in(state, place, Some(&sockets), mode)?)
    } else {
        None
    };
    let first = all.first().cloned().unwrap_or_else(|| now.clone());
    let fit = super::fit(state, me, &first).await.ok();
    let (events, happenings) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    let asks: VecDeque<Ask> = record
        .asks
        .iter()
        .map(|ask| match ask {
            kept::KeptAsk::Request { message, anchor } => Ask::Request { message: *message, anchor: anchor.clone() },
            kept::KeptAsk::Note => Ask::Note,
            kept::KeptAsk::LastCall => Ask::LastCall,
        })
        .collect();
    {
        let mut taken_back = TAKEN_BACK.lock().unwrap_or_else(PoisonError::into_inner);
        for ask in &asks {
            if let Ask::Request { message, .. } = ask {
                taken_back.insert(*message);
            }
        }
    }
    let shared = Shared {
        slot: None,
        pending: record.task_pending,
        running: record.task_running,
        background: record.task_background,
        asks,
        taken: record.taken,
    };
    let following = tools.iter().map(crate::agent_tools::Tools::following);
    let following = following.chain(desk.iter().map(crate::approvals::Desk::following)).collect();
    let handle = Arc::new(Handle {
        agent: me.id,
        place: at.place,
        state: state.clone(),
        notes,
        notices: record.notices,
        shared: Mutex::new(shared),
        done,
        fit,
        people: Mutex::new(People { all, now: now.clone() }),
        following,
    });
    let limits = resident::Limits::of(harness.kind(), crate::session_limit::limit(state, me.id).await);
    let mut kept_state = resident::State::new(std::time::Instant::now());
    kept_state.pending = record.pending;
    kept_state.running = record.running;
    kept_state.background = record.background;
    kept_state.began = record.began;
    kept_state.warned = record.warned;
    kept_state.finishing = record.finishing;
    let age = Duration::from_millis(record.age_ms);
    resident::adopt(at.agent, crate::jobs::Context::new(at.place, now.id, None), harness.protocol(true), events, limits, &record.socket, kept_state, age)
        .await
        .map_err(|e| format!("its keeper could not be reached: {e}"))?;
    crate::subagents::restore(at.agent, &record.subagents);
    if let Some((shown, host)) = record.supervised.clone() {
        resident::supervised(at.agent, shown, host);
    }
    // Its context is measured anew from its next request (see `rollover`).
    if let Some(session) = crate::jobs::session(&state.db, at.place, me.id).await {
        crate::rollover::begin(state, at, &session.id, agent.backend.chosen().0, harness.kind().compacts()).await;
    }
    // It was to roll over: it still does, once its turn ends (what the agent asked of `rollover` survives the restart).
    if let Some(go_on) = record.rolling {
        crate::rollover::ask(at, go_on);
        resident::roll(at.agent);
        tracing::info!("{}'s session in channel {} still rolls over after the restart", me.username, at.place.0);
    }
    handles().insert(at.agent, handle.clone());
    let task = Task {
        state: state.clone(),
        me: me.clone(),
        channel,
        at,
        copies,
        kept: false,
        restarting: false,
        marked: Default::default(),
        desk,
        tools,
        speaks: record.speaks,
        handle,
        subagents: record.under_way.then(|| crate::under_way::running_in(at.agent)),
        adopted: true,
        sockets,
        // (Taken back before any other session there starts: none holds them.)
        own_copies: Some(hold_own_copies(at).await),
    };
    tokio::spawn(task.follow(happenings, noted, finished));
    // A session another version kept renews itself once it has nothing to do: what it reaches of the update (its
    // container, its instructions) comes in then, its conversation going on.
    if record.version.as_deref() != crate::deploy::COMMIT {
        resident::renew_when_idle(at.agent);
    }
    // It is told, into its turn under way, or with its next input.
    let told = format!(
        "A note from Polybius: Polybius restarted ({said}), and your session lived on through it: your subagents and \
         background tasks still run. A tool call you made during the restart failed: make it again if it still matters."
    );
    note_for(at, &told).await;
    Ok(())
}

/// A session's own task, and what it keeps to answer and bring the changes in. (Whom it works for is its handle's, see
/// `Handle::asker`.)
struct Task {
    state: AppState,
    me: User,
    channel: Channel,
    at: Seat,
    copies: Vec<Copy>,
    /// Something could not come in: its copies are kept, for the next session there to keep it on a branch.
    kept: bool,
    /// The server restarts: it was stopped for that, and what it was asked runs again after the restart.
    restarting: bool,
    /// The copies whose commits went onto a branch of their own while it was at work, to go back to the main branch
    /// once it is idle.
    marked: std::collections::HashSet<Id>,
    desk: Option<crate::approvals::Desk>,
    /// Its workspace tools, open while it lives.
    tools: Option<crate::agent_tools::Tools>,
    /// It speaks only through its tools: its final text is never posted (see `speaking`).
    speaks: bool,
    handle: Arc<Handle>,
    /// The subagents its work runs, as last kept (see `under_way`), while it is kept under way.
    subagents: Option<Vec<crate::under_way::Subagent>>,
    /// It was taken back after a restart (see `adopt`): its session began long before.
    adopted: bool,
    /// Its folder of sockets (see `Layout::session_sockets`): where its keeper listens, if one holds it.
    sockets: PathBuf,
    /// Its own copies, held until it has finished with them (see `OWN_COPIES`): let go as it ends.
    own_copies: Option<tokio::sync::OwnedMutexGuard<()>>,
}

/// What wakes a session's task.
enum Wake {
    Slot(Slot),
    Noted(Note),
    Stopped(String),
    Happened(Option<Happening>),
}

/// If a session's task ends without finishing (it panicked), its slot goes back, its session is stopped, and its
/// handle goes.
struct Cleanup {
    at: Seat,
    handle: Arc<Handle>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let mine = {
            let mut handles = handles();
            let mine = handles.get(&self.at.agent).is_some_and(|h| Arc::ptr_eq(h, &self.handle));
            if mine {
                handles.remove(&self.at.agent);
            }
            mine
        };
        if mine {
            self.handle.shared().slot = None;
            resident::stop(self.at.agent);
        }
    }
}

impl Task {
    /// Follows a session until it closes: its steps go to the place's job, each answer is posted with the changes
    /// brought in, and a slot is held while it works.
    async fn follow(
        mut self,
        mut happenings: mpsc::UnboundedReceiver<(Id, Happening)>,
        mut notes: mpsc::UnboundedReceiver<Note>,
        finished: watch::Sender<bool>,
    ) {
        let _cleanup = Cleanup { at: self.at, handle: self.handle.clone() };
        let mut job: Option<Job> = None;
        let mut began = self.adopted;
        // Let go for a restart (see `release_all`).
        let mut released = false;
        // (Kept from its start, for a server back from a crash to take it again.)
        self.keep_record().await;
        // Who stopped it, and its last step then.
        let mut stopped: Option<(String, String)> = None;
        loop {
            let stopping = async {
                match (&job, &stopped) {
                    (Some(job), None) => job.stopped().await,
                    _ => std::future::pending().await,
                }
            };
            let wants_slot = self.wants_slot();
            let wake = tokio::select! {
                slot = super::slot(), if wants_slot => Wake::Slot(slot),
                Some(note) = notes.recv() => Wake::Noted(note),
                who = stopping => Wake::Stopped(who),
                happening = happenings.recv() => Wake::Happened(happening.map(|(_, h)| h)),
            };
            // (What is kept for a restart changes with its turns, the messages taken and its background tasks.)
            let keeps = matches!(
                wake,
                Wake::Noted(Note::Job(_))
                    | Wake::Happened(Some(
                        Happening::Turn | Happening::Taken | Happening::Result { .. } | Happening::Background { .. }
                    ))
            );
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
                Wake::Noted(Note::Restart) => {
                    self.restarting = true;
                    resident::stop(self.at.agent);
                }
                Wake::Slot(slot) => {
                    let mut shared = self.handle.shared();
                    if shared.slot.is_none() && !shared.idle() {
                        shared.slot = Some(slot);
                        drop(shared);
                        if let Some(job) = &job {
                            job.started();
                        }
                    }
                }
                Wake::Stopped(who) => {
                    let last = job.as_ref().map(Job::last_step).unwrap_or_default();
                    stopped = Some((who, last));
                    resident::stop(self.at.agent);
                }
                Wake::Happened(Some(Happening::Turn)) => {
                    began = true;
                    self.handle.shared().running = true;
                    self.busy(&mut job);
                }
                Wake::Happened(Some(Happening::Taken)) => {
                    let mut shared = self.handle.shared();
                    shared.pending = shared.pending.saturating_sub(1);
                    shared.taken = (shared.taken + 1).min(shared.asks.len());
                }
                // (A subagent's steps come while its task runs, after the turn that started it.)
                Wake::Happened(Some(Happening::Step(step))) => self.busy(&mut job).step(&step),
                Wake::Happened(Some(Happening::Background { running })) => {
                    // (A task left running keeps the session at work: it holds its slot.)
                    self.handle.shared().background = running;
                    if running {
                        self.busy(&mut job);
                    }
                }
                Wake::Happened(Some(Happening::Result { text, is_error })) => {
                    self.answered(job.as_ref(), text, is_error, stopped.is_some()).await;
                }
                // Let go for a restart, its keeper holding it on: kept for the server back from it (see `adopt`).
                Wake::Happened(Some(Happening::Closed { why: Some(Why::Released) })) => {
                    self.keep_record().await;
                    released = true;
                    break;
                }
                Wake::Happened(Some(Happening::Closed { why })) => {
                    // Drained as it rolled over: what it left running goes on, and its next session is told of it.
                    if let Some(drained) = resident::take_drained(self.at.agent) {
                        self.drained(drained).await;
                    }
                    if began {
                        self.closed(why, stopped.take()).await;
                    }
                    kept::forget(&self.state.db, self.me.id, self.at.place).await;
                    break;
                }
                // Near its limit, or at it, a session at work is told so (Polybius's own word, as a restart's).
                Wake::Happened(Some(Happening::Nearing { ends_at })) => {
                    tell(self.at, &nearing_note(ends_at), Ask::Note).await;
                }
                Wake::Happened(Some(Happening::Reached)) => {
                    tell(self.at, REACHED_NOTE, Ask::Note).await;
                }
                // Its context, measured: the notice, or the safety net, once each (see `rollover`).
                Wake::Happened(Some(Happening::Context { tokens })) => self.measured(tokens).await,
                Wake::Happened(Some(Happening::Window { tokens })) => crate::rollover::reported(self.at, tokens),
                // Its harness compacted its context (its step said so meanwhile): the server's log keeps it, and what
                // the session was told of its size starts anew (see `rollover::compacted`).
                Wake::Happened(Some(Happening::Compacted { trigger, before_tokens })) => {
                    crate::rollover::compacted(self.at);
                    tracing::info!(
                        "{}'s session in channel {} compacted its context ({trigger}, about {before_tokens} tokens before)",
                        self.me.username,
                        self.at.place.0
                    );
                }
                // Its compaction failed: it goes on as it was (its harness tries again), the server's log keeps why.
                Wake::Happened(Some(Happening::CompactFailed { why })) => {
                    tracing::warn!(
                        "{}'s session in channel {} could not compact its context: {why}",
                        self.me.username,
                        self.at.place.0
                    );
                }
                Wake::Happened(Some(Happening::Fault { why })) => {
                    tracing::error!("{}'s session in channel {}: {why}", self.me.username, self.at.place.0);
                }
                Wake::Happened(Some(Happening::Spent(spent))) => {
                    crate::usage::spent(&self.state.db, self.me.id, self.at.place, &spent).await;
                }
                // Waiting on its background work, its context is about to leave its model's cache: a ping keeps it.
                Wake::Happened(Some(Happening::Warm)) => self.warm().await,
                Wake::Happened(Some(Happening::Other)) => {}
                // (Gone without saying it closed: its copies are kept, for the next session there to keep what they hold.)
                Wake::Happened(None) => {
                    self.kept = true;
                    break;
                }
            }
            self.keep_under_way(job.is_some()).await;
            self.settle(&mut job).await;
            if keeps {
                self.keep_record().await;
            }
        }
        // Let go for a restart: nothing of it ends (its keeper holds it on, its copies and work stay as they are).
        if released {
            self.handle.shared().slot = None;
            if job.take().is_some() {
                self.thinking(false);
            }
            {
                let mut handles = handles();
                if handles.get(&self.at.agent).is_some_and(|h| Arc::ptr_eq(h, &self.handle)) {
                    handles.remove(&self.at.agent);
                }
            }
            finished.send_replace(true);
            return;
        }
        // The session is gone: its slot goes back, its job ends, its desk closes and its inbox is emptied. (What it
        // was asked and did not answer stays kept: a session that never began leaves it to the work done instead.)
        {
            let mut shared = self.handle.shared();
            shared.slot = None;
            shared.pending = 0;
            shared.running = false;
            shared.background = false;
            shared.asks.clear();
            shared.taken = 0;
        }
        if job.take().is_some() {
            self.thinking(false);
        }
        if let Some(desk) = self.desk.take() {
            desk.close();
        }
        self.empty_inbox();
        // Its lanes in its own copies are kept for its next session (see `lanes`), then its own copies go, once all they
        // held came in (removed inside a container: a link in them is never followed).
        if !self.kept {
            for copy in self.copies.iter().filter(|c| c.own.is_some()) {
                super::lanes::keep(&self.state, &self.me, copy).await;
            }
        }
        // (Not while a job it started still runs: its container shows them, and removing them would pull its folder
        // from under it. The next session here takes them up as they are, and the last to close removes them.)
        let drains = self.state.layout.agent_tmp().join(crate::drain::FOLDER);
        let drained = crate::drain::under_way(&drains, crate::db::now())
            .iter()
            .any(|d| (d.channel, d.thread) == (self.at.place.0, self.at.place.1));
        let job_runs = crate::agent_jobs::runs_from(self.at.agent, self.at.place) || drained;
        if job_runs && !self.kept {
            tracing::info!("The agent's own copies in channel {} stay: a job of its still runs there", self.at.place.0);
        }
        for own in self.state.layout.session_own_copies(self.at.place).into_iter().filter(|_| !self.kept && !job_runs) {
            let shown = own.to_string_lossy().into_owned();
            let program = super::system_program("find");
            let find = [program.as_str(), &shown, "-mindepth", "1", "-delete"];
            let removed = match in_folder(&self.state, &own, None, &find, &[]).await {
                Ok(_) => std::fs::remove_dir(&own).map_err(|e| e.to_string()),
                Err(problem) => Err(problem),
            };
            if let Err(problem) = removed {
                tracing::warn!("The agent's own copies in channel {} could not be removed: {problem}", self.at.place.0);
            }
        }
        // Done with its copies: a session following it there may make its own ready now.
        drop(self.own_copies.take());
        {
            let mut handles = handles();
            if handles.get(&self.at.agent).is_some_and(|h| Arc::ptr_eq(h, &self.handle)) {
                handles.remove(&self.at.agent);
            }
        }
        finished.send_replace(true);
    }

    /// The job that shows the session at work, begun if none does (a turn it began by itself), with a slot held if one
    /// is free: a turn never runs without one, so the session waits for one in its loop otherwise.
    fn busy<'a>(&self, job: &'a mut Option<Job>) -> &'a Job {
        let waiting = {
            let mut shared = self.handle.shared();
            if shared.slot.is_none() {
                shared.slot = super::try_slot();
            }
            shared.slot.is_none()
        };
        let job = job.get_or_insert_with(|| {
            self.thinking(true);
            Job::begin(&self.state, &self.channel, self.at.place, self.me.id, self.handle.asker().id)
        });
        if waiting {
            job.waiting();
        }
        job
    }

    /// What is kept of it for a server back from a restart to take it again (see `kept`): none unless its keeper holds
    /// it.
    fn record(&self) -> Option<kept::Record> {
        if !resident::is_kept(self.at.agent) {
            return None;
        }
        let (state, age, _) = resident::kept_state(self.at.agent)?;
        let (asks, taken, task) = {
            let shared = self.handle.shared();
            let asks = shared
                .asks
                .iter()
                .map(|ask| match ask {
                    Ask::Request { message, anchor } => kept::KeptAsk::Request { message: *message, anchor: anchor.clone() },
                    // (A message from another session is kept as a note: after a restart, its sender is not told.)
                    Ask::Note | Ask::Told { .. } => kept::KeptAsk::Note,
                    Ask::LastCall => kept::KeptAsk::LastCall,
                })
                .collect();
            (asks, shared.taken, (shared.pending, shared.running, shared.background))
        };
        let (people, now) = {
            let people = self.handle.people();
            (people.all.iter().map(|u| u.id).collect(), people.now.id)
        };
        let copies = self
            .copies
            .iter()
            .map(|c| kept::KeptCopy {
                channel: c.channel.id,
                path: c.path.clone(),
                name: c.name.clone(),
                main: c.main.clone(),
                base: c.base.clone(),
                writable: c.writable,
                asked_for: c.asked_for.as_ref().map(|u| u.id),
                askers: c.askers.clone(),
                in_their_name: c.in_their_name,
                own: c.own.is_some(),
            })
            .collect();
        Some(kept::Record {
            version: crate::deploy::COMMIT.map(str::to_owned),
            socket: self.sockets.join(crate::keeper::SOCKET),
            people,
            now,
            asks,
            taken,
            task_pending: task.0,
            task_running: task.1,
            task_background: task.2,
            pending: state.pending,
            running: state.running,
            background: state.background,
            began: state.began,
            warned: state.warned,
            finishing: state.finishing,
            age_ms: u64::try_from(age.as_millis()).unwrap_or(u64::MAX),
            copies,
            speaks: self.speaks,
            notices: self.handle.notices,
            tools: self.tools.as_ref().map(|tools| kept::KeptTools {
                folders: tools.folders().clone(),
                reads_server: tools.reads_server(),
                memory: tools.remembers(),
                jail: tools.jail(),
                mode: tools.mode(),
            }),
            desk: self.desk.is_some(),
            under_way: self.subagents.is_some(),
            subagents: crate::subagents::snapshot(self.at.agent),
            rolling: crate::rollover::rolling(self.at).map(|rolling| match rolling {
                crate::rollover::Rolling::Asked { go_on } => go_on,
                crate::rollover::Rolling::Forced | crate::rollover::Rolling::Idle => false,
            }),
            supervised: resident::drains_to(self.at.agent),
        })
    }

    /// The session was drained as it rolled over (see `drain`): its commands left running go on, noted in their folder
    /// (so the server back from a restart keeps their keeper), each watched for its end, which tells the place's session
    /// then; and its next session is told of them first.
    async fn drained(&self, drained: resident::Drained) {
        let asker = self.handle.asker();
        let hours = resident::DRAIN_HOURS;
        let ends_at = crate::db::now() + (hours * 3_600_000.0) as i64;
        let noted = crate::drain::Noted {
            channel: self.at.place.0,
            thread: self.at.place.1,
            keeper: drained.keeper,
            ends_at,
            commands: drained.commands.iter().map(|c| (c.id.clone(), c.description.clone())).collect(),
            since: crate::db::now(),
        };
        crate::drain::note(&drained.host, &noted);
        let root = self.state.layout.agent_home();
        let mut listed = Vec::new();
        for command in &drained.commands {
            let output = drained.shown.join(format!("{}.output", command.id));
            let mark = format!("{}.ended", command.id);
            let what = if command.description.trim().is_empty() { command.id.clone() } else { command.description.clone() };
            let note = format!(
                "the background command “{what}” your session before its rollover left running went on through it, and has \
                 now ended. How it ended (its exit code) is in {}, its whole output in {}.",
                drained.shown.join(&mark).display(),
                output.display()
            );
            let set = crate::agent_jobs::watch_for(
                &self.state,
                self.me.id,
                self.at.place,
                asker.id,
                drained.shown.join(&mark),
                drained.host.join(&mark),
                root.clone(),
                note,
                hours,
            );
            if let Err(problem) = set.await {
                tracing::warn!("The end of a drained command in channel {} will not be told: {problem}", self.at.place.0);
            }
            listed.push(format!("- “{what}”: its output will be in {}", output.display()));
        }
        tracing::info!("{}'s session in channel {} drained {} command(s)", self.me.username, self.at.place.0, listed.len());
        crate::rollover::carried(
            self.at,
            format!(
                "Your session before this one rolled over while background commands it started still ran. They were not \
                 stopped: they go on, and you are told as each ends (a watch for each, which `watches` lists). Don't start \
                 them again (a head can stop one in your settings, at the end of your profile: What runs).\n{}",
                listed.join("\n")
            ),
        );
    }

    /// Keeps what a server back from a restart needs to take it again, if its keeper holds it (see `kept`).
    async fn keep_record(&self) {
        if let Some(record) = self.record() {
            kept::keep(&self.state.db, self.me.id, self.at.place, &record).await;
        }
    }

    /// Keeps its work under way while it is at work (`at_work`), with the subagents it runs as they change (see
    /// `under_way`): whatever stops the server, it is carried on, told what was cut off. (It ends in `settle`.)
    async fn keep_under_way(&mut self, at_work: bool) {
        if !at_work {
            return;
        }
        if self.subagents.is_none() {
            crate::under_way::begin(&self.state.db, self.me.id, self.at.place, self.handle.asker().id).await;
            self.subagents = Some(Vec::new());
        }
        let now = crate::under_way::running_in(self.at.agent);
        if self.subagents.as_ref() != Some(&now) {
            crate::under_way::subagents(&self.state.db, self.me.id, self.at.place, &now).await;
            self.subagents = Some(now);
        }
    }

    /// Whether the session is at work without a slot, and waits for one.
    fn wants_slot(&self) -> bool {
        let shared = self.handle.shared();
        shared.slot.is_none() && !shared.idle()
    }

    /// Its context was measured at `tokens`: the notice goes into the turn under way (or before the next input, if none
    /// runs: never a turn of its own); at the safety net, the turn is told so, and the session rolls over once it ends.
    async fn measured(&self, tokens: u64) {
        let (words, urgent) = match crate::rollover::measured(self.at, tokens) {
            crate::rollover::Due::Nothing => return,
            crate::rollover::Due::Notice(words) => (words, false),
            crate::rollover::Due::Urgent(words) => (words, true),
        };
        crate::told::log(&self.state, self.me.id, self.handle.asker().id, self.at.place, "note", &words).await;
        if !slip(self.at, &words).await {
            keep_waiting(self.at, vec![words]);
        }
        if urgent {
            tracing::info!(
                "The agent's session in channel {} reached its context's safety net: it rolls over",
                self.at.place.0
            );
            roll(self.at);
        }
    }

    /// A turn's end: the changes come in, then Polybius says what went wrong, if anything, and where its changes went
    /// (see `ended`), where the first message it took asked (where it is, for a turn it began by itself). The agent
    /// speaks through its tools: its final text is posted to no one, and if it wrote some, its next input says so (see
    /// `speaking`); nothing is sent for it now. (Without its tools, its final text is its answer, posted there unless it
    /// sent it itself.)
    async fn answered(&mut self, job: Option<&Job>, text: String, is_error: bool, stopped: bool) {
        let (pending, background, answered) = {
            let mut shared = self.handle.shared();
            let answered = shared.answer();
            (shared.pending, shared.background, answered)
        };
        // The sessions whose messages this turn took are told it ended.
        let idle = pending == 0 && !background && crate::subagents::running_of(self.at.agent).is_empty();
        self.told_back(&answered.told, crate::agent_tools::Told::Ended { idle });
        if let Some(job) = job {
            job.step("Bringing the changes in");
        }
        // What was left uncommitted comes in only when nothing is at work: a turn still asked for, or a background
        // task, may still be writing it. Until then only the commits come in. Nor while a message is being sent in
        // (its turn would begin on what is brought in, or put back): the place is held meanwhile, if it is free.
        // (Nor if the session's next turn has begun already: its lines are read before they come here.)
        let lock = place_lock(self.at);
        let held = if pending == 0 && !background { lock.try_lock().ok() } else { None };
        let leftovers = held.is_some() && self.handle.shared().idle() && !resident::at_work(self.at.agent);
        let landing = if is_error { Landing::Branch("stopped") } else { Landing::Main };
        let changes = self.bring_in(landing, leftovers).await;
        drop(held);
        self.offer().await;
        // An update it asked for once its turn ended starts now, from what just came in (see `updates::after_turn`);
        // if it cannot, the session is woken to hear why.
        if crate::updates::after_turn_pending(self.at) {
            let (state, at) = (self.state.clone(), self.at);
            tokio::spawn(async move { crate::updates::start_after_turn(&state, at, is_error || stopped).await });
        }
        // A turn that failed for want of room (its harness said so, or it failed with its context near full) would fail
        // again in this session, Claude Code's compaction being off: it rolls over, and the next input starts a fresh
        // one. When its harness said so, what the turn was asked runs again there at once, given the handoff (once for
        // each request; not when a restart comes, after which it runs again anyway): no failure is said for it.
        let overflowed = is_error && !stopped && crate::rollover::overflowed(&text);
        let full = overflowed || (is_error && !stopped && crate::rollover::near_full(self.at));
        let again = overflowed && !self.restarting && crate::rollover::retry(&answered.requests);
        crate::jobs::ended(&self.state.db, self.at.place, self.me.id, is_error && !stopped && !again).await;
        if full {
            tracing::warn!("The agent's session in channel {} failed for want of room: it rolls over", self.at.place.0);
            if !crate::rollover::force(self.at) {
                // (Not measured: what is kept of it goes here, so the next input starts a fresh one all the same.)
                crate::jobs::forget(&self.state.db, self.at.place, self.me.id).await;
            }
            roll(self.at);
        }
        if again {
            self.run_again(&answered.requests);
        }
        // Its context past `rollover::idle_at`, a turn that leaves nothing running ends the session: the next message
        // here starts a fresh one, from the memory and the handoff (each turn of a long one reads it all again).
        if idle && !is_error && !stopped && !full && crate::rollover::idle(self.at) {
            tracing::info!("The agent's session in channel {} is idle past its context's mark: it rolls over", self.at.place.0);
            roll(self.at);
        }
        // (Its own answer, sent through its draft, is not posted again; a failure is said, by Polybius.)
        let sent_here = self.rested() && !is_error;
        let (answer, notice) = if again {
            (String::new(), None)
        } else if is_error {
            let said = if text.is_empty() { "unknown".to_owned() } else { text };
            let problem = words("Claude Code answered with an error: {said}").with("said", said);
            (String::new(), Some(crate::ended::failed_for(&self.me.display_name, problem, !changes.is_empty())))
        } else if self.speaks {
            if !stopped {
                crate::speaking::turn_ended(self.at.agent, &text);
                self.tell_of_draft_left();
            }
            (String::new(), None)
        } else {
            (text, None)
        };
        // (A turn that answers no one's request, only a note of Polybius's or begun by itself, and says only quiet,
        // posts nothing.)
        let quiet = answered.requests.is_empty() && !answered.last_call && crate::agents::quiet(&answer);
        // (A scheduled wake-up's turn that took no one's message and ended with nothing left running closes its session
        // now, rather than leave it idle: the next wake-up goes on from it. One that left subagents or background tasks
        // running keeps it, so they live on.)
        let nothing_left = answered.requests.is_empty() && !is_error && pending == 0 && !background;
        if take_quiet_close(self.at) && nothing_left {
            tracing::info!("The agent's wake-up in channel {} ended with nothing running: its session closes", self.at.place.0);
            tokio::spawn(resident::retire(self.at.agent));
        }
        let answer = if quiet { String::new() } else { answer };
        self.post(answered.anchor.clone(), Ending::of(answer, sent_here, notice, &changes)).await;
        // (What runs again stays kept until it is answered.)
        if !again {
            self.forget(&answered, answered.last_call).await;
        }
        if (pending > 0 || background)
            && let Some(job) = job
        {
            job.step(if pending > 0 { "Working on the next message" } else { "Waiting for its background tasks" });
        }
    }

    /// The session's end, after it began: what it left comes in, and Polybius says why it ended if it was at work (see
    /// `ended`). Stopped for a restart, its commits come onto the main branch and what it left uncommitted onto a branch
    /// of its own, and what it was asked runs again after the restart.
    async fn closed(&mut self, why: Option<Why>, stopped: Option<(String, String)>) {
        // (Whether it sent a message here in its last turn, and the subagents it ran, as it ended.)
        let sent_here = self.rested();
        let subagents = crate::under_way::running_in(self.at.agent);
        // Rolled over (or asked to, whatever closed it): the next input here starts a fresh session, with the handoff.
        let rolled = match (crate::rollover::rolling(self.at), why) {
            (Some(_), _) | (None, Some(Why::Rolled)) => crate::rollover::rolled(&self.state, self.at).await,
            (None, _) => None,
        };
        let (working, answered) = {
            let mut shared = self.handle.shared();
            (!shared.idle(), shared.answer_all())
        };
        let restarting = self.restarting && stopped.is_none();
        // The sessions whose messages it had not answered are told it closed (not for a restart: it lives on, or carries
        // on after it).
        if !restarting {
            self.told_back(&answered.told, crate::agent_tools::Told::Closed);
        }
        // Ended on its own while at work (its harness stopped, nothing asking it to): its work is carried on in a new
        // session, as after a restart; once in a while at most, so a harness that keeps stopping is not started again
        // and again.
        let ended = working && stopped.is_none() && !restarting && why.is_none() && rolled.is_none();
        let carries_on = ended && carry_on_once(self.at);
        let name = self.me.display_name.as_str();
        let answer = match (&stopped, working) {
            (Some((who, step)), _) => Some(crate::ended::stopped(who, name, step)),
            (None, true) if restarting => Some(crate::ended::cut_short(name)),
            // (Rolled over with no one's request left unanswered, only Polybius's notes or its own background tasks
            // coming in: the next session goes on from its handoff, and nothing was cut off.)
            (None, true) if rolled.is_some() && answered.requests.is_empty() => None,
            (None, true) if carries_on => Some(crate::ended::session_ended_carries_on(name)),
            (None, true) if ended && sent_here => Some(crate::ended::session_ended_after_answering(name)),
            (None, true) => Some(match why {
                Some(Why::Limit) => {
                    let limit = crate::session_limit::limit(&self.state, self.me.id).await;
                    let limit = limit.map(crate::ended::as_adjective);
                    crate::ended::limit_reached(name, limit, crate::ended::as_adjective(resident::LIMITS.overtime))
                }
                Some(Why::Silent) => crate::ended::stuck(name, crate::session_limit::duration_words(resident::LIMITS.silent)),
                _ => crate::ended::session_ended(name),
            }),
            (None, false) => None,
        };
        // Cut short by a restart, it stays under way, and is carried on once the server is back; else its work ended.
        if !(restarting && working) {
            crate::under_way::end(&self.state.db, self.me.id, self.at.place).await;
        }
        let changes = if (restarting || carries_on) && answer.is_some() {
            // What it committed in time comes onto the main branch (its work goes on).
            let mut changes = self.bring_in(Landing::Main, false).await;
            changes.extend(self.bring_in(Landing::Branch("stopped"), true).await);
            changes
        } else {
            // Half-done work never lands on the main branch: it comes in onto a branch of its own.
            let landing = if answer.is_some() { Landing::Branch("stopped") } else { Landing::Main };
            self.bring_in(landing, true).await
        };
        self.offer().await;
        if answer.is_some() && stopped.is_none() && !restarting && !carries_on {
            crate::jobs::ended(&self.state.db, self.at.place, self.me.id, true).await;
        }
        match answer {
            Some(answer) => self.post(answered.anchor.clone(), Ending::notice(answer, &changes)).await,
            None if !changes.is_empty() => {
                let closed = crate::ended::session_closed(&self.me.display_name);
                self.post(None, Ending::notice(closed, &changes)).await;
            }
            None => {}
        }
        self.forget(&answered, restarting).await;
        if carries_on {
            tracing::warn!(
                "{}'s session in channel {} ended on its own while at work: it carries on",
                self.me.username,
                self.at.place.0
            );
            let asker = self.handle.asker().id;
            crate::wakeups::carry_on_ended(&self.state, &self.me, asker, self.at.place, sent_here, &subagents);
        }
        // Work in progress, as the agent said: a fresh session carries it on at once (not after a stop, nor a restart).
        if rolled == Some(crate::rollover::Rolling::Asked { go_on: true }) && stopped.is_none() && !self.restarting {
            let (state, me, asker, channel) = (self.state.clone(), self.me.clone(), self.handle.asker(), self.channel.clone());
            tokio::spawn(crate::rollover::carry_on(state, me, asker, channel, self.at.place));
        }
    }

    /// Tells each of the agent's sessions whose message this one took (`told`: each sender, and when it sent it) what
    /// became of it (`how`), in the background.
    fn told_back(&self, told: &[(Seat, i64)], how: crate::agent_tools::Told) {
        for &(from, sent) in told {
            let (state, here, asker) = (self.state.clone(), self.at, self.handle.asker().id);
            tokio::spawn(async move { crate::agent_tools::told_back(&state, here, from, asker, sent, how).await });
        }
    }

    /// Runs again the requests `messages` (kept still), in order, once the session has rolled over: each goes into the
    /// place's next session, a fresh one, as a person's message does (see `crate::agents::carry_anew`).
    fn run_again(&self, messages: &[Id]) {
        let pending: Vec<crate::pending::Pending> = messages
            .iter()
            .map(|&message| crate::pending::Pending {
                message,
                place: self.at.place,
                asker: self.handle.asker().id,
                agent: self.me.id,
                at: crate::db::now(),
            })
            .collect();
        tracing::info!("{} request(s) to the agent in channel {} run again in a fresh session", pending.len(), self.at.place.0);
        let state = self.state.clone();
        tokio::spawn(async move {
            for pending in pending {
                crate::agents::carry_anew(state.clone(), pending).await;
            }
        });
    }

    /// Forgets the requests an answer posted answers; or, when the server restarts (`again`), keeps them to run again
    /// after it, and sets them aside in case it does not.
    async fn forget(&self, answered: &Answered, again: bool) {
        if answered.requests.is_empty() {
            return;
        }
        if again {
            crate::pending::set_aside(&answered.requests);
        } else {
            crate::pending::answered(&self.state.db, self.me.id, &answered.requests).await;
        }
    }

    /// Once the session is idle (no message waiting, no turn, no background task), its slot goes back to other work,
    /// its job ends, and its inbox is emptied. Not while the lines it wrote since, read already, say it is at work: a
    /// background task's end comes just before the turn it begins for it, and that turn comes here next.
    async fn settle(&mut self, job: &mut Option<Job>) {
        let at_work = resident::at_work(self.at.agent);
        let left = {
            let mut shared = self.handle.shared();
            let idle = shared.idle() && !at_work;
            if idle {
                shared.slot = None;
            }
            // (Every message was taken into a turn that ended: none is left but by mistake, and it counts as answered.)
            idle.then(|| shared.answer_all())
        };
        let Some(left) = left else { return };
        self.forget(&left, false).await;
        if job.take().is_some() {
            self.thinking(false);
        }
        if self.subagents.take().is_some() {
            crate::under_way::end(&self.state.db, self.me.id, self.at.place).await;
        }
        self.empty_inbox();
    }

    /// Empties the session's inbox, unless a message is being sent in (its files are going there).
    fn empty_inbox(&self) {
        let lock = place_lock(self.at);
        if let Ok(_sending) = lock.try_lock()
            && let Err(problem) = crate::inbox::empty_place(&self.state.layout, self.at.place)
        {
            tracing::warn!("{problem}");
        }
    }

    /// Brings the changes in from every copy it may change: what was left uncommitted too (`leftovers`), or only the
    /// commits. What came onto the main branch is where the next changes start from. What went onto a branch of its
    /// own never reaches the main branch through a later turn: the copy goes back to the main branch, and its next
    /// changes are told from where they started.
    async fn bring_in(&mut self, landing: Landing, leftovers: bool) -> Vec<Words> {
        let mut changes = Vec::new();
        // (Its commits are for any of those who asked in it, as their `Asked-by:` lines say; what it left uncommitted,
        // for whom it works for now.)
        let (asker, askers) = (self.handle.asker(), self.handle.askers());
        for copy in self.copies.iter_mut().filter(|c| c.writable) {
            copy.askers.clone_from(&askers);
            // A copy whose commits went onto a branch of their own goes back to the main branch only when nothing is at
            // work (that would wipe what is being written); until then, nothing more of it comes in, and then what was
            // done on top of them comes in onto a branch too.
            let marked = self.marked.contains(&copy.channel.id);
            if marked && !leftovers {
                continue;
            }
            let landing = if marked { Landing::Branch("stopped") } else { landing };
            match bring_in_as(&self.state, copy, &self.me, Some(&asker), landing, leftovers).await {
                Ok(brought) if (brought.branched || marked) && !leftovers => {
                    self.marked.insert(copy.channel.id);
                    changes.extend(brought.said);
                }
                Ok(brought) => {
                    // (What it left uncommitted, committed for it: its next input says so.)
                    if brought.swept {
                        crate::speaking::swept(self.at.agent, &copy.channel.name);
                    }
                    if brought.branched || marked {
                        self.marked.remove(&copy.channel.id);
                        let repo = self.state.git.path_of(copy.channel.id);
                        let full = format!("refs/heads/{}", copy.main);
                        let main = self.state.git.refs(&repo).await.ok().and_then(|refs| refs.get(&full).cloned());
                        let back = match main {
                            Some((_, main)) => reset(&self.state, copy, &repo, &main).await,
                            None => Err("the main branch is gone".into()),
                        };
                        if let Err(problem) = back {
                            tracing::error!("The agent's copy of channel {} could not go back: {problem}", copy.channel.id);
                        }
                    } else if let Some(tip) = brought.tip {
                        copy.base = tip;
                    }
                    changes.extend(brought.said);
                    // Its design branches too, from work that went well (see `designs`).
                    if matches!(landing, Landing::Main) {
                        changes.extend(super::designs::bring_in(&self.state, copy, &self.me, Some(&asker)).await);
                    }
                }
                Err(problem) => {
                    tracing::error!("The agent's work in channel {} could not come in: {problem}", copy.channel.id);
                    self.kept = true;
                    changes.push(super::not_in_yet(&self.me, &copy.channel, &problem));
                }
            }
        }
        changes
    }

    /// A turn that ended with a draft of the agent's unsent in its place: the session is told so, once for each draft as
    /// it stands (see `speaking`), woken for it if it is idle, else with its next input. The draft is never sent for it.
    fn tell_of_draft_left(&self) {
        let at = self.at;
        let key = (at.agent, at.place.0, at.place.1);
        let draft = self.state.live.drafts(|d| {
            d.body(key).map(|body| {
                let files = d.attachment_ids(key).unwrap_or_default();
                format!("{body}\u{0}{files:?}")
            })
        });
        if !crate::speaking::draft_to_tell(at, draft) {
            return;
        }
        tokio::spawn(async move {
            // (Once this turn's end has settled.)
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if !message(at, crate::speaking::DRAFT_LEFT, "note", None).await {
                crate::speaking::draft_left(at.agent);
            }
        });
    }

    /// A new version of the workspace's instructions it proposed goes to the admin.
    async fn offer(&self) {
        crate::instructions::offer(&self.state, &self.channel, self.at.place.1, &self.handle.asker(), &self.me).await;
    }

    /// Posts how a turn or the session ended in the place: the agent's answer as the agent, then Polybius's notice.
    async fn post(&self, anchor: Option<LineAnchor>, ending: Ending) {
        crate::ended::post(&self.state, &self.channel, &self.me, self.at.place.1, anchor, ending).await;
    }

    /// Pings the session to keep its context warm in its model's cache, while it waits between turns on its background
    /// work (see `resident::warm_due`): a turn of its own that asks for nothing and that it answers `quiet`, posting
    /// nothing, kept in no one's notices, and not showing the agent at work. Not while a message is being sent in (the
    /// place is held): that turn keeps it warm instead.
    async fn warm(&self) {
        let lock = place_lock(self.at);
        let Ok(_held) = lock.try_lock() else {
            resident::cool(self.at.agent);
            return;
        };
        {
            let mut shared = self.handle.shared();
            shared.pending += 1;
            shared.asks.push_back(Ask::Note);
        }
        match resident::warm(self.at.agent, WARM_NOTE).await {
            Ok(()) => tracing::info!("The agent's session in channel {} is pinged to keep its context warm", self.at.place.0),
            Err(problem) => {
                if problem != Refused::Busy {
                    tracing::warn!("The agent's session in channel {} could not be kept warm: {problem}", self.at.place.0);
                }
                let mut shared = self.handle.shared();
                shared.pending = shared.pending.saturating_sub(1);
                if matches!(shared.asks.back(), Some(Ask::Note)) {
                    shared.asks.pop_back();
                }
            }
        }
    }

    /// Tells the place's members whether the agent is at work there.
    fn thinking(&self, active: bool) {
        thinking(&self.state, &self.channel, &self.me, self.at, active);
    }

    /// A turn ended: the agent types nowhere (its drafts stay). Answers whether it sent a message in its place during
    /// the turn (its answer, then).
    fn rested(&self) -> bool {
        let Some(tools) = &self.tools else { return false };
        tools.rested();
        tools.wrote_in(self.at.place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(message: Id, anchor: Option<LineAnchor>) -> Ask {
        Ask::Request { message, anchor }
    }

    #[test]
    fn answers_say_what_they_answer() {
        let line = LineAnchor {
            pull_id: 1,
            path: "README.md".into(),
            side: polybius_protocol::Side::New,
            line: 3,
            commit: "a".repeat(40),
            excerpt: Vec::new(),
        };
        let from = Seat::new((4, None), 9);
        let told = Ask::Told { from, at: 5 };
        let asks =
            [request(1, None), Ask::Note, told, request(2, Some(line.clone())), Ask::LastCall, request(3, Some(line.clone()))];
        let mut shared = Shared { slot: None, pending: 0, running: true, background: false, asks: asks.into(), taken: 4 };
        // A turn that took two messages (and the note that a restart waits, and a message from another session, which
        // is told it ended) answers both, where the first asked.
        assert_eq!(shared.answer(), Answered { anchor: None, requests: vec![1, 2], last_call: false, told: vec![(from, 5)] });
        assert!(!shared.running);
        // One that took the last call before a restart says so: what it answers runs again after the restart.
        shared.taken = 5;
        assert_eq!(
            shared.answer(),
            Answered { anchor: Some(line.clone()), requests: vec![3], last_call: true, told: Vec::new() }
        );
        assert!(shared.asks.is_empty());
        // At the session's end, every message left is answered at once.
        shared.asks = [request(4, None), request(5, None)].into();
        shared.taken = 1;
        assert_eq!(shared.answer_all(), Answered { anchor: None, requests: vec![4, 5], last_call: false, told: Vec::new() });
        assert_eq!(shared.taken, 0);
    }

    #[test]
    fn a_session_is_told_when_its_limit_comes() {
        // 2026-11-15 21:40:00 UTC.
        let ends_at = 1_794_778_800_000;
        assert_eq!(
            nearing_note(ends_at),
            "Your session reaches its limit at 21:40 UTC. Round things up: commit and land what is done, tell the person \
             who asked where you stand and what is left, and start nothing long."
        );
        assert_eq!(REACHED_NOTE, "Your session has reached its limit: finish now and say where you stopped.");
    }

    #[test]
    fn what_waits_comes_before_the_next_input_in_order() {
        let at = Seat::new((93_201, None), 93_201_007);
        assert_eq!(with_waiting(&[], "Ada wrote to you."), "Ada wrote to you.");
        waiting().entry(at.agent).or_default().push("Two.".into());
        // An input that could not carry what it took leaves it for the next one, before what came since.
        keep_waiting(at, vec!["One.".into()]);
        let words = take_waiting(at);
        assert_eq!(words, ["One.", "Two."]);
        assert!(take_waiting(at).is_empty(), "taken once");
        assert_eq!(
            with_waiting(&words, "Ada wrote to you."),
            "A note from Polybius: One.\n\nA note from Polybius: Two.\n\nAda wrote to you."
        );
    }

    #[tokio::test]
    async fn every_session_is_told_at_once_when_at_work_and_else_with_its_next_input() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let place = Seat::new((93_202, Some(4)), 93_202_047);
        let ours = move |agent: Id| agent == place.agent;
        let input = folder("tell-all").join("input.jsonl");
        let said = || -> Vec<String> {
            let lines = std::fs::read_to_string(&input).unwrap_or_default();
            let content = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap()["message"]["content"].clone();
            lines.lines().map(|line| content(line).as_str().unwrap().to_owned()).collect()
        };
        let changed = crate::instructions::changed("Ada", false);
        // An idle session: nothing goes in now, and no turn begins for it.
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = resident::Limits { idle: Duration::from_secs(20), ..QUICK };
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, 7, None), fake_claude("tell-all"), sender, limits).unwrap();
        resident::send(place.agent, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(tell_among(ours, &changed).await, 1);
        let quiet_for = tokio::time::Instant::now() + Duration::from_millis(300);
        while let Ok(Some((_, happening))) = tokio::time::timeout_at(quiet_for, events.recv()).await {
            assert!(!matches!(happening, Happening::Turn | Happening::Taken), "{happening:?}");
        }
        assert_eq!(said(), ["hello"]);
        // Its next input carries it, first, once.
        send_noted(place, "Ada wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[1], format!("A note from Polybius: {changed}\n\nAda wrote to you."));
        send_noted(place, "Bo wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[2], "Bo wrote to you.");
        // Only its background task running, no turn: no turn begins for it either, and its next input carries it.
        send_noted(place, "hold", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        while !resident::in_background(place.agent) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(tell_among(ours, &changed).await, 1);
        let quiet_for = tokio::time::Instant::now() + Duration::from_millis(300);
        while let Ok(Some((_, happening))) = tokio::time::timeout_at(quiet_for, events.recv()).await {
            assert!(!matches!(happening, Happening::Turn | Happening::Taken), "{happening:?}");
        }
        assert_eq!(said().len(), 4);
        send_noted(place, "Cy wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[4], format!("A note from Polybius: {changed}\n\nCy wrote to you."));
        // (That message ended the held task, whose news begins a turn by itself.)
        while !matches!(next(&mut events).await, Happening::Result { text, .. } if text == "It finished.") {}
        // A session at work takes it into its turn under way, at once.
        send_noted(place, "slow", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Turn) {}
        assert_eq!(tell_among(ours, "The rules changed.").await, 1);
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[5..], ["slow".to_owned(), "The rules changed.".to_owned()]);
        assert!(take_waiting(place).is_empty());
        // A session that closed hears nothing, and a new one begins with nothing waiting.
        resident::close(place.agent).await;
        assert_eq!(tell_among(ours, &changed).await, 0);
        assert!(take_waiting(place).is_empty());
        let _ = std::fs::remove_dir_all(folder("tell-all"));
    }

    /// The handle of a session of `agent` started for `asker`, at work, its container made of `fit`, with what follows
    /// whom it works for (`following`).
    fn handle_for(
        state: &AppState,
        place: Place,
        agent: &User,
        asker: &User,
        fit: Option<super::super::Fit>,
        following: Vec<crate::agent_tools::Following>,
    ) -> Arc<Handle> {
        let (notes, _) = mpsc::unbounded_channel();
        let (_, done) = watch::channel(false);
        let shared = Shared { slot: None, pending: 0, running: true, background: false, asks: VecDeque::new(), taken: 0 };
        let people = Mutex::new(People { all: vec![asker.clone()], now: asker.clone() });
        Arc::new(Handle {
            agent: agent.id,
            place,
            state: state.clone(),
            notes,
            notices: true,
            shared: Mutex::new(shared),
            done,
            fit,
            people,
            following,
        })
    }

    /// The task of a session of `agent` for `asker` in `at`, with no copies, as `start` makes it.
    fn task_for(state: &AppState, agent: &User, asker: &User, channel: &Channel, at: Seat, speaks: bool) -> Task {
        let handle = handle_for(state, at.place, agent, asker, None, Vec::new());
        Task {
            state: state.clone(),
            me: agent.clone(),
            channel: channel.clone(),
            at,
            copies: Vec::new(),
            kept: false,
            restarting: false,
            marked: Default::default(),
            desk: None,
            tools: None,
            speaks,
            handle,
            subagents: None,
            adopted: false,
            sockets: PathBuf::new(),
            own_copies: None,
        }
    }

    #[tokio::test]
    async fn a_session_following_another_in_its_seat_waits_until_it_has_finished_with_its_copies() {
        // (As at a rollover that carries the work on at once: the fresh session started while the one before still kept
        // its lanes and removed its copies, and the lanes kept from a copy half removed lost the newest branches.)
        let at = Seat::new((9481, None), 7);
        let before = hold_own_copies(at).await;
        let next = tokio::spawn(hold_own_copies(at));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!next.is_finished(), "the next session waits while the one before holds its copies");
        // Another seat (another agent there, or the same agent elsewhere) never waits for it.
        let other = Seat::new((9481, None), 8);
        tokio::time::timeout(Duration::from_secs(1), hold_own_copies(other)).await.expect("another seat never waits");
        drop(before);
        let held = tokio::time::timeout(Duration::from_secs(1), next).await.expect("once it has finished, the next goes on");
        drop(held.unwrap());
    }

    #[tokio::test]
    async fn a_turns_free_text_is_posted_to_no_one_and_starts_nothing() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-free-text").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = Seat::new((direct.id, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let posted = async || crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap();
        // A live session there, its turn just ended with words written outside a tool call.
        let (sender, mut events) = mpsc::unbounded_channel();
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("free-text"), sender, QUICK).unwrap();
        resident::send(place.agent, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        let mut task = task_for(&state, agent, ada, &direct, place, true);
        task.answered(None, "Done: here is the logo.".into(), false, false).await;
        // Posted to no one, and nobody is told it did not answer.
        assert!(posted().await.is_empty());
        // Nothing is sent into the session for it: no turn begins.
        let quiet_for = tokio::time::Instant::now() + Duration::from_millis(400);
        while let Ok(Some((_, happening))) = tokio::time::timeout_at(quiet_for, events.recv()).await {
            assert!(!matches!(happening, Happening::Turn | Happening::Taken), "{happening:?}");
        }
        assert!(!resident::at_work(place.agent));
        // The next input carries the note, and only that one.
        let due = crate::speaking::take(place.agent);
        assert!(due.any());
        crate::speaking::keep(place.agent, due);
        if resident::is_live(place.agent) {
            send_noted(place, "Ada wrote to you.", true).await.unwrap();
            assert!(!crate::speaking::take(place.agent).any(), "told once");
        }
        resident::close(place.agent).await;
        let _ = std::fs::remove_dir_all(folder("free-text"));
        // An input that cannot go in (no session any more) leaves the note for the next one.
        crate::speaking::turn_ended(place.agent, "Again words.");
        assert!(send_noted(place, "Bo wrote to you.", true).await.is_err());
        assert!(crate::speaking::take(place.agent).any());
        // A turn that ends quiet, or with nothing, leaves no note; one that failed is said by Polybius, and leaves none.
        task.answered(None, "quiet".into(), false, false).await;
        task.answered(None, String::new(), false, false).await;
        assert!(!crate::speaking::take(place.agent).any());
        task.answered(None, "it broke".into(), true, false).await;
        assert!(!crate::speaking::take(place.agent).any());
        // (Said as the place's error bar, never as a message: see `faults`.)
        assert!(posted().await.is_empty());
        let fault = crate::faults::showing_at(&state, place.place).expect("its error bar");
        assert!(fault.text.contains("could not do it just now"), "{fault:?}");
        // Without its tools, its final text is its answer, posted as its own.
        let mut without = task_for(&state, agent, ada, &direct, place, false);
        without.answered(None, "Here it is.".into(), false, false).await;
        let last = posted().await.pop().unwrap();
        assert_eq!((last.author_id, last.by_polybius, last.body.as_str()), (agent.id, false, "Here it is."));
        assert!(!crate::speaking::take(place.agent).any());
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_ping_to_keep_a_session_warm_asks_for_nothing_and_says_nothing() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-warm").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = Seat::new((direct.id, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let limits = resident::Limits {
            idle: Duration::from_secs(20),
            warm_after: Duration::from_millis(200),
            warm_for: Duration::from_secs(60),
            ..QUICK
        };
        let (sender, mut events) = mpsc::unbounded_channel();
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("warm-task"), sender, limits).unwrap();
        resident::send(place.agent, "hold").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        let task = task_for(&state, agent, ada, &direct, place, true);
        {
            let mut shared = task.handle.shared();
            (shared.running, shared.background) = (false, true);
        }
        let pings =
            || std::fs::read_to_string(folder("warm-task").join("input.jsonl")).unwrap().matches("context warm").count();
        // While a message is being sent in (the place held), none goes in: due again at the next look.
        while next(&mut events).await != Happening::Warm {}
        let lock = place_lock(place);
        let held = lock.lock().await;
        task.warm().await;
        assert_eq!(resident::tests::state(place.agent).unwrap().warm, resident::Warm::No);
        drop(held);
        // Then it goes in, kept as Polybius's own note, and its quiet answer posts nothing and leaves no note.
        while next(&mut events).await != Happening::Warm {}
        task.warm().await;
        {
            let shared = task.handle.shared();
            assert_eq!(shared.pending, 1);
            assert!(matches!(shared.asks.back(), Some(Ask::Note)));
        }
        loop {
            match next(&mut events).await {
                Happening::Result { text, .. } => {
                    assert_eq!(text, "quiet");
                    break;
                }
                Happening::Turn | Happening::Taken => assert!(!presence_turn(place), "not shown at work"),
                happening => panic!("{happening:?}"),
            }
        }
        assert_eq!(pings(), 1);
        let mut task = task;
        task.handle.shared().taken = 1;
        task.answered(None, "quiet".into(), false, false).await;
        assert!(crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap().is_empty());
        assert!(!crate::speaking::take(place.agent).any());
        assert!(crate::told::logged(&state, agent.id, None, None, 50).await.is_empty(), "in no one's notices");
        assert!(task.handle.shared().asks.is_empty());
        resident::close(place.agent).await;
        let _ = std::fs::remove_dir_all(folder("warm-task"));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Whether the session in `at` shows a turn under way (as `presence` reads it).
    fn presence_turn(at: Seat) -> bool {
        resident::activity().into_iter().any(|(agent, turn, ..)| agent == at.agent && turn)
    }

    #[tokio::test]
    async fn a_session_that_ends_on_its_own_at_work_is_carried_on_once_in_a_while() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-ended").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = Seat::new((direct.id, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let posted = async || crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap();
        let fault = || crate::faults::showing_at(&state, place.place).map(|f| f.text).unwrap_or_default();
        // At work, it ends on its own (nothing asked it to stop): it carries on in a new session (started from the
        // agent's own work, which needs it able to work: not here). In a direct conversation that is not said.
        task_for(&state, agent, ada, &direct, place, true).closed(None, None).await;
        assert!(posted().await.is_empty());
        // Again within the half hour: its harness keeps stopping, so it is not carried on again, and that it ended
        // shows as the place's error bar.
        task_for(&state, agent, ada, &direct, place, true).closed(None, None).await;
        assert!(fault().contains("Claude's session ended before it could answer"), "{}", fault());
        // Closed for a reason of Polybius's (stuck, here): never carried on.
        CARRIED_ON.lock().unwrap().clear();
        task_for(&state, agent, ada, &direct, place, true).closed(Some(Why::Silent), None).await;
        assert!(fault().contains("taken as stuck"), "{}", fault());
        assert!(posted().await.is_empty(), "never a message");
        assert!(carry_on_once(place), "nothing was carried on there meanwhile");
        CARRIED_ON.lock().unwrap().clear();
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_context_notice_never_starts_a_turn_and_the_safety_net_rolls_over() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-context").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        // (A place of its own: the sessions of the tests running beside it are in the same process.)
        let place = Seat::new((9420, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        let patient = resident::Limits { idle: Duration::from_secs(20), ..QUICK };
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("context"), sender, patient).unwrap();
        crate::rollover::begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        let task = task_for(&state, agent, ada, &direct, place, true);
        // Its notice, measured while no turn runs: nothing goes in, no turn begins; the next input carries it.
        task.measured(880_000).await;
        let quiet_for = tokio::time::Instant::now() + Duration::from_millis(400);
        while let Ok(Some((_, happening))) = tokio::time::timeout_at(quiet_for, events.recv()).await {
            assert!(!matches!(happening, Happening::Turn | Happening::Taken), "{happening:?}");
        }
        assert!(!resident::at_work(place.agent));
        let kept = take_waiting(place);
        assert!(kept.len() == 1 && kept[0].starts_with("Your context holds about 880,000 of 1,000,000 tokens."), "{kept:?}");
        keep_waiting(place, kept);
        send_noted(place, "fill", true).await.unwrap();
        assert!(take_waiting(place).is_empty(), "carried once");
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert!(matches!(next(&mut events).await, Happening::Context { .. }));
        assert!(matches!(next(&mut events).await, Happening::Spent(_)));
        // Kept for its `notices` tool.
        let told = crate::told::logged(&state, agent.id, None, None, 10).await;
        assert!(told.iter().any(|t| t.kind == "note" && t.words.starts_with("Your context holds")), "{told:?}");
        // The safety net, in a turn: the turn is told at once, and the session rolls over once it ends.
        task.measured(990_000).await;
        assert_eq!(next(&mut events).await, Happening::Taken, "told in the turn under way");
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Forced));
        assert!(send_noted(place, "Bo wrote to you.", true).await.is_err(), "it takes no more messages");
        let closed = loop {
            if let Happening::Closed { why } = next(&mut events).await {
                break why;
            }
        };
        assert_eq!(closed, Some(Why::Rolled));
        let _ = std::fs::remove_dir_all(folder("context"));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_turn_that_found_no_room_rolls_over_and_its_request_runs_again_once() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-overflow").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let posted = async || crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap();
        // (A place of its own: the sessions of the tests running beside it are in the same process.)
        let place = Seat::new((9431, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        // A session resumed after a restart: kept, but not measured yet (none of its requests has succeeded).
        crate::jobs::keep(&state.db, place.place, agent.id, "s1", 0, 0).await;
        crate::rollover::begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("overflow"), sender, QUICK).unwrap();
        resident::send(place.agent, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        let task = task_for(&state, agent, ada, &direct, place, true);
        let asked = |task: &Task, message: Id| {
            let mut shared = task.handle.shared();
            shared.asks.push_back(Ask::Request { message, anchor: None });
            shared.taken = 1;
        };
        crate::pending::accept(&state.db, 4001, place.place, ada.id, agent.id).await;
        asked(&task, 4001);
        // Its first turn finds no room: no failure is said, the request stays kept (it runs again in a fresh
        // session), and the session rolls over.
        let mut task = task;
        task.answered(None, "Prompt is too long".into(), true, false).await;
        assert!(posted().await.is_empty(), "{:?}", posted().await);
        assert!(crate::pending::all(&state.db).await.iter().any(|p| p.message == 4001));
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Forced));
        let closed = loop {
            if let Happening::Closed { why } = next(&mut events).await {
                break why;
            }
        };
        assert_eq!(closed, Some(Why::Rolled));
        // Once closed, what was kept of it goes: the next input there starts a fresh session.
        task.handle.shared().running = false;
        task.closed(closed, None).await;
        assert!(crate::jobs::session(&state.db, place.place, agent.id).await.is_none());
        assert!(crate::rollover::take_seed(place));
        // The same request finding no room again, in the fresh session, is said: it does not run again and again.
        crate::rollover::begin(&state, place, "s2", Some("claude-opus-5-5"), false).await;
        asked(&task, 4001);
        task.answered(None, "Prompt is too long".into(), true, false).await;
        let fault = crate::faults::showing_at(&state, (direct.id, place.place.1)).expect("its error bar");
        assert!(posted().await.is_empty() && fault.text.contains("could not do it just now"), "{fault:?}");
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Forced), "it rolls over all the same");
        // A turn that failed otherwise with its context near full rolls over too (and is said, as any failure).
        crate::rollover::begin(&state, place, "s3", Some("claude-opus-5-5"), false).await;
        let _ = crate::rollover::measured(place, 900_000);
        task.answered(None, "it broke".into(), true, false).await;
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Forced));
        // One that failed otherwise, with room left, does not.
        crate::rollover::begin(&state, place, "s4", Some("claude-opus-5-5"), false).await;
        let _ = crate::rollover::measured(place, 100_000);
        task.answered(None, "it broke".into(), true, false).await;
        assert_eq!(crate::rollover::rolling(place), None);
        resident::close(place.agent).await;
        let _ = std::fs::remove_dir_all(folder("overflow"));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_session_past_its_mark_rolls_over_once_a_turn_leaves_nothing_running() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-idle-roll").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = Seat::new((direct.id, Some(9471)), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        crate::rollover::begin(&state, place, "s1", None, false).await;
        assert!(matches!(crate::rollover::measured(place, 250_000), crate::rollover::Due::Notice(_)));
        let mut task = task_for(&state, agent, ada, &direct, place, true);
        // A turn that leaves a background task running: it goes on as it is.
        {
            let mut shared = task.handle.shared();
            (shared.running, shared.background) = (false, true);
        }
        task.answered(None, "quiet".into(), false, false).await;
        assert_eq!(crate::rollover::rolling(place), None);
        // Then one that leaves nothing running: it rolls over.
        task.handle.shared().background = false;
        task.answered(None, "quiet".into(), false, false).await;
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Idle));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_rollover_ends_the_session_and_the_next_starts_with_the_core_and_the_handoff() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-rollover").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = Seat::new((direct.id, Some(9461)), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        crate::jobs::keep(&state.db, place.place, agent.id, "s1", 0, 0).await;
        crate::rollover::begin(&state, place, "s1", None, false).await;
        // The agent calls `rollover` with its handoff (no session stays here: it rolls over once its work ends).
        let caller = crate::agent_tools::Caller { place: Some(place.place), ..crate::agent_tools::tests::caller(&users, 0) };
        let earlier = crate::memory::tools::call(
            &state,
            &caller,
            false,
            "remember",
            &serde_json::json!({ "kind": "episode", "key": "handoff", "text": "The logo is started." }),
        )
        .await
        .unwrap();
        let handoff = "The logo is half done: the SVG is in hq/brand, the PNG export is next.";
        let answer = crate::rollover::tool(&state, &caller, &serde_json::json!({ "handoff": handoff })).await.unwrap();
        assert_eq!(answer["then"], "a fresh session starts with the next input here");
        // A second handoff in the same place replaces the first (the one kept per place and audience).
        assert_eq!(answer["handoff"]["id"], earlier["id"], "{answer}");
        assert_eq!(crate::rollover::rolling(place), Some(crate::rollover::Rolling::Asked { go_on: false }));
        // An episode may carry only the handoff key, kept as this place's.
        let other = crate::memory::tools::call(
            &state,
            &caller,
            false,
            "remember",
            &serde_json::json!({ "kind": "episode", "key": "release", "text": "x" }),
        )
        .await;
        assert!(other.unwrap_err().contains("but a handoff"));
        // The session ends: its kept session is forgotten, so the next one there is fresh.
        let mut task = task_for(&state, agent, ada, &direct, place, true);
        task.handle.shared().running = false;
        task.closed(Some(Why::Rolled), None).await;
        assert!(crate::jobs::session(&state.db, place.place, agent.id).await.is_none());
        assert_eq!(crate::rollover::rolling(place), None);
        // The fresh session gets the core (written for it, with the handoff among what happened lately) and, first,
        // the handoff whole.
        assert!(crate::rollover::take_seed(place));
        let seed = crate::rollover::seed(&state, agent, ada, place.place).await;
        assert!(seed.starts_with("A note from Polybius: your session here rolled over"), "{seed}");
        assert!(seed.contains("Your memory's core is in your instructions") && seed.ends_with(handoff), "{seed}");
        let memory = crate::memory::session::for_session(&state, agent, ada, &direct, place.place).await.unwrap();
        let core = std::fs::read_to_string(&memory.core).unwrap();
        assert!(core.starts_with("# Your memory") && core.contains("The logo is half done"), "{core}");
        // No handoff kept for another place: the seed says so.
        let elsewhere = (direct.id, Some(99));
        assert!(crate::rollover::seed(&state, agent, ada, elsewhere).await.contains("left no handoff"));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_message_goes_into_a_running_turn_as_a_notice() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-notice").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let say = |body: &str| polybius_protocol::NewMessage {
            body: body.into(),
            thread_root: None,
            attachments: Vec::new(),
            anchor: None,
        };
        crate::chat::post_anchored(&state, direct.id, ada, say("First, the logo."), None).await.unwrap();
        let (second, _) = crate::chat::post_anchored(&state, direct.id, ada, say("Then the font."), None).await.unwrap();
        let at = (direct.id, None);
        let session = crate::jobs::Session { id: "s".into(), seen: 0, seen_at: 0 };
        // What goes in: a notice of both messages, not what they say, and what to do; the agent has read nothing yet.
        let (sent, seen, _) =
            read_in(&state, agent, ada, &direct, &second, false, Seat::new(at, agent.id), Some(&session), true).await.unwrap();
        assert!(sent.starts_with("Ada wrote to you in your direct conversation (2 new messages, the last at "), "{sent}");
        assert!(sent.contains("{\"from\": \"\u{FF20}ada\", \"new\": true}"), "{sent}");
        assert!(sent.contains(&format!("Do what Ada asks in message {}, then answer it.", second.id)), "{sent}");
        assert!(!sent.contains("logo") && !sent.contains("font"), "{sent}");
        assert_eq!(seen, second.id);
        assert!(crate::reads::last_read(&state.db, agent.id, direct.id, None).await.unwrap().is_none());
        // Sent while a turn runs, it is taken into that turn, which answers once for all.
        let place = Seat::new((9441, None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("notice"), sender, QUICK).unwrap();
        resident::send(place.agent, "slow down").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Step(_)) {}
        resident::send(place.agent, &sent).await.unwrap();
        let mut answers = Vec::new();
        while answers.is_empty() {
            match next(&mut events).await {
                Happening::Result { text, .. } => answers.push(text),
                Happening::Closed { why } => panic!("it closed ({why:?})"),
                _ => {}
            }
        }
        assert_eq!(answers, ["Slept."]);
        resident::close(place.agent).await;
        let _ = std::fs::remove_dir_all(folder("notice"));
        // Without its tools, it is given what was said instead, and has read it then.
        let (given, ..) =
            read_in(&state, agent, ada, &direct, &second, false, Seat::new(at, agent.id), None, false).await.unwrap();
        assert!(given.contains("First, the logo.") && given.contains("Then the font."), "{given}");
        assert!(given.contains("Do what the last message, Ada's, asks"), "{given}");
        assert_eq!(
            crate::reads::last_read(&state.db, agent.id, direct.id, None).await.unwrap().map(|(m, _)| m),
            Some(second.id)
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_session_takes_the_messages_of_whoever_its_container_fits_and_follows_them() {
        let (state, root, _) = crate::agent_tools::tests::workspace("session-people").await;
        // Dee is in Bo's channels; Cy in others; Ada is a head.
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('dee', 'Dee', 'member', 0, 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 SELECT c.id, u.id, 0 FROM users u, channels c WHERE u.username = 'dee' AND c.id IN (1, 3, 4);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let by = |name: &str| users.iter().find(|u| u.username == name).unwrap().clone();
        let (ada, bo, cy, dee, agent) = (by("ada"), by("bo"), by("cy"), by("dee"), by("claude"));
        // What their containers are made of, the heads keeping the agent to the channels of the person asking (as a
        // new workspace does): Bo's and Dee's alike, Ada's (every channel) and Cy's (other channels) not.
        assert!(crate::space::agent_reads_own(&state.db).await);
        let fit = |who: User| {
            let (state, agent) = (state.clone(), agent.clone());
            async move { super::super::fit(&state, &agent, &who).await.unwrap() }
        };
        assert_eq!(fit(bo.clone()).await, fit(dee.clone()).await);
        assert_ne!(fit(bo.clone()).await, fit(ada.clone()).await);
        assert_ne!(fit(bo.clone()).await, fit(cy.clone()).await);
        // A session started for Bo, in a thread of #team, with its tools.
        let at = (3, Some(1));
        let caller = crate::agent_tools::Caller {
            asker: bo.clone(),
            agent: agent.clone(),
            folders: crate::agent_tools::Folders::default(),
            place: Some(at),
        };
        let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
        let handle = handle_for(&state, at, &agent, &bo, Some(fit(bo.clone()).await), vec![tools.following()]);
        // It takes Bo's messages and Dee's; Ada's and Cy's start a session of their own.
        assert!(handle.takes(&state, &agent, &bo).await);
        assert!(handle.takes(&state, &agent, &dee).await);
        assert!(!handle.takes(&state, &agent, &ada).await);
        assert!(!handle.takes(&state, &agent, &cy).await);
        // Taking Dee's message, it works for Dee: its tools follow, and it is told so, once.
        assert_eq!(handle.works_for(Seat::new(at, agent.id), &dee).map(|u| u.id), Some(bo.id));
        assert_eq!(handle.asker().id, dee.id);
        assert_eq!(handle.askers(), [bo.id, dee.id]);
        assert_eq!(tools.following().now().id, dee.id);
        assert!(handle.works_for(Seat::new(at, agent.id), &dee).is_none());
        let note = new_asker_note(&bo, &dee);
        assert!(note.contains("this message is Dee's, and this session worked for Bo until now"), "{note}");
        assert!(note.contains("`Asked-by: Dee`") && note.contains("keep from Dee what is Bo's alone"), "{note}");
        // What it posts through its tools now is recorded as asked by Dee.
        let call = |request: serde_json::Value| {
            let socket = tools.socket().to_path_buf();
            async move {
                let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
                tokio::io::AsyncWriteExt::write_all(&mut stream, format!("{request}\n").as_bytes()).await.unwrap();
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(stream), &mut line).await.unwrap();
                serde_json::from_str::<serde_json::Value>(&line).unwrap()
            }
        };
        let answer = call(serde_json::json!({ "tool": "post", "arguments": { "to": "#team", "text": "On it." } })).await;
        assert_eq!(answer["ok"], true, "{answer}");
        let posted: serde_json::Value = serde_json::from_str(answer["text"].as_str().unwrap()).unwrap();
        let message = posted_message(&state, posted["id"].as_i64().unwrap()).await;
        assert_eq!(crate::agents::asker_of(&state, &message).await.unwrap().id, dee.id);
        // Back to Bo: whom it works for changes again, and everyone who asked stays.
        assert_eq!(handle.works_for(Seat::new(at, agent.id), &bo).map(|u| u.id), Some(dee.id));
        assert_eq!(handle.askers(), [bo.id, dee.id]);
        assert_eq!(tools.following().now().id, bo.id);
        // A session whose container could not be told takes only the messages of those who asked in it.
        let unknown = handle_for(&state, at, &agent, &bo, None, Vec::new());
        assert!(unknown.takes(&state, &agent, &bo).await);
        assert!(!unknown.takes(&state, &agent, &dee).await);
        // With every channel open to the agent, its container is the same whoever asks (the rest follows its own
        // rights): everyone's message goes into the session.
        crate::db::set_setting(&state.db, crate::space::AGENT_READS_OWN, Some("0")).await.unwrap();
        for who in [&ada, &cy] {
            assert_eq!(fit(who.clone()).await, fit(bo.clone()).await);
            assert!(handle_for(&state, at, &agent, &bo, Some(fit(bo.clone()).await), Vec::new()).takes(&state, &agent, who).await);
        }
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A message as it is kept.
    async fn posted_message(state: &AppState, id: Id) -> Message {
        crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap()
    }
}
