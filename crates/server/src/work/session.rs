//! Work in an agent's resident session, the only way it works: one session for each agent, whichever place it
//! is asked in, its conversation kept by its harness and its process kept between messages (see `crate::resident`):
//! the process closes when idle, at a restart or when stopped, and the next input starts a new one that resumes the same
//! conversation. A message goes into the agent's live session, whoever wrote it and wherever, or starts its process, as
//! a notice of what is new in its place (see `crate::notices`): into the turn under way, if one runs, which reads it
//! with its tools when it chooses. Every request carries its own place and asker (`Ask::Request`); the session works on
//! the one it took last (its focus: its tools follow it, see `agent_tools::Following`), and what it commits comes in for
//! whom its `Asked-by:` lines name among those whose requests were open in it since its copies last all came in, for a
//! day at most (see `Handle::askers` and `authorship`). Its container is the agent's own: a copy and the data folder of
//! each channel it is a member of, made anew once it is next idle when that changes (see `work::membership_changed`).
//! The session's own task posts each answer in each place as its turn ends, and brings the changes in.
//!
//! Its copies are its own clones of those channels, made from each one's main branch when its process starts and
//! removed when it closes (their lanes kept for the next, see `lanes`), where its container shows them (see
//! `super::view`). A session holds a place among the agents at work while a turn or its background tasks run, and gives
//! it back once idle (see `places`: as many at once as the admin lets, every one unless a limit is set). Their builds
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
    Channel, Event, Id, LineAnchor, Message, MessageAt, User,
    words::{Words, words},
};
use tokio::sync::{mpsc, watch};

use super::{
    Copy, Done, Landing, Setup, ask_for, bring_in_as, bubblewrap, contained, in_folder, notified, place_in_words,
    prepare_in, prompt, ready_folders, real_folders, reset, set_up_with,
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

/// A place among the agents at work (see `places`), held while a session is at work: a slot in this file, where a
/// place is where work is asked.
type Slot = crate::places::Place;

/// What the server keeps of a live session, beside its process.
struct Handle {
    /// The agent it is the session of (whose limit it has).
    agent: Id,
    /// The place its process began in: its own copies and its folder of sockets are named after it, until it closes.
    place: Place,
    /// The workspace it works in (where what it is told of Polybius's own is kept, see `told`).
    state: AppState,
    /// What its task is told: the jobs of the messages sent in, for it to carry.
    notes: mpsc::UnboundedSender<Note>,
    /// It has its workspace tools: people's messages go in as notices, which it reads with them (see `notices`).
    notices: bool,
    shared: Mutex<Shared>,
    /// Held while a message is queued and written in (see `send_asked`), so the queue keeps the order of the writes.
    sending: tokio::sync::Mutex<()>,
    /// Whether its task has finished (the session closed, its last changes in).
    done: watch::Receiver<bool>,
    /// Who asked it lately, and the request it works on now.
    people: Mutex<People>,
    /// What follows the request it works on: its tools.
    following: Vec<crate::agent_tools::Following>,
    /// What its tools' calls share: what runs its jobs among it (see `jail_of`).
    calls: Vec<std::sync::Arc<crate::agent_tools::Calls>>,
}

/// What a session works on now.
struct People {
    /// Whose request it works on now (its focus).
    now: User,
    /// Where that request was asked, and its conversation.
    place: Place,
    channel: Channel,
}

/// A session's place held while something is under way for it (`Handle::hold`).
struct Held<'a>(&'a Handle);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut shared = self.0.shared();
        shared.pending = shared.pending.saturating_sub(1);
        drop(shared);
        let _ = self.0.notes.send(Note::Settle);
    }
}

impl Handle {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One more thing under way for the session (`pending`) while what it gives back is held, so it keeps its place
    /// among the agents at work meanwhile; none if it holds no place. Let go, the session settles.
    fn hold(&self) -> Option<Held<'_>> {
        let mut shared = self.shared();
        shared.slot.as_ref()?;
        shared.pending += 1;
        Some(Held(self))
    }

    fn people(&self) -> MutexGuard<'_, People> {
        self.people.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whose request it works on now.
    fn asker(&self) -> User {
        self.people().now.clone()
    }

    /// Where the request it works on now was asked, and its conversation.
    fn focus(&self) -> (Place, Channel) {
        let people = self.people();
        (people.place, people.channel.clone())
    }

    /// Those its commits may be for (`Copy::askers`): the people whose requests were open in it during the turns since
    /// all its copies held last came in (see `Shared::asked`), whoever has one open now included. Someone whose request
    /// was answered before that is not among them, even if the agent follows it up later.
    fn askers(&self) -> Vec<Id> {
        self.asked().into_iter().map(|(id, _)| id).collect()
    }

    /// `askers`, each with when their request was last open in it (whoever has one open now: now).
    fn asked(&self) -> Vec<(Id, i64)> {
        let shared = self.shared();
        let now = crate::db::now();
        let mut all: Vec<(Id, i64)> = shared.asked.iter().copied().filter(|(_, at)| now - at < ASKED_FOR).collect();
        for id in shared.asks.iter().filter_map(Ask::for_whom) {
            stamp(&mut all, id, now);
        }
        all
    }

    /// The agent is known to work in the channel `channel_id` again (added back after it was taken out, see
    /// `Shared::left`): what it is given there is said there again. Only from its task, in order with `Task::leave`
    /// (others ask it to look, see `look_back_in`).
    fn back_in(&self, channel_id: Id) {
        if self.shared().left.remove(&channel_id) {
            tracing::info!("Agent {} works in channel {channel_id} again: its session answers there again", self.agent);
        }
    }

    /// Whether the agent was taken out of the channel `channel_id` while its session lived, and is not known to be back.
    fn has_left(&self, channel_id: Id) -> bool {
        self.shared().left.contains(&channel_id)
    }

    /// Something was given to it in the channel `channel_id` it was taken out of (see `Shared::left`), its membership
    /// read as it was: its task looks whether it works there again (see `Task::back_in`), in order with what takes it
    /// out (`Task::leave`), so a membership read just before it was taken out never brings it back.
    fn look_back_in(&self, channel_id: Id) {
        if self.has_left(channel_id) {
            let _ = self.notes.send(Note::BackIn { channel: channel_id });
        }
    }

    /// It works on `asker`'s request (`request`, none for Polybius's own words) in `at`'s place (in `channel`) from now
    /// on: its tools follow.
    fn works_for(&self, at: Seat, channel: &Channel, asker: &User, request: Option<Id>) {
        {
            let mut people = self.people();
            people.now = asker.clone();
            people.place = at.place;
            people.channel = channel.clone();
        }
        for following in &self.following {
            following.set(asker, at.place);
        }
        resident::set_focus(at.agent, crate::jobs::Context::new(at.place, asker.id, request));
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
    /// Whose requests (and follow-ups of their work, and wake-ups: their heads) were open in it since all its copies
    /// held last came in (see `brought_in`), each once, in the order they asked, with when theirs was last written in
    /// (milliseconds): those its commits may be for (see `Handle::askers`), for a day at most (`ASKED_FOR`).
    asked: Vec<(Id, i64)>,
    /// How many of those messages were taken into a turn: the turn's answer goes where they asked.
    taken: usize,
    /// The places whose requests someone stopped while the session worked on others (see `Task::stop_in`): what it
    /// answers there is posted no more.
    dropped: std::collections::HashSet<Place>,
    /// The channels the agent was taken out of while it lived (see `Task::leave`), until it is known to work there again
    /// (see `Handle::back_in`): nothing of its is said or shown there any more, whatever it was given there, works on
    /// there, or is told of there (see `Shared::out`, `Shared::placed`).
    left: std::collections::HashSet<Id>,
    /// If the harness emitted an error `Result` before emitting `init` (`began == false`), its text is held here so
    /// `start_with` reports that one error rather than posting a duplicate notice beside `"its session did not begin"`.
    failed_before_begin: Option<String>,
}

/// How long someone whose request was open in a session still counts among those its commits may be for, if its
/// copies never all came in meanwhile (see `Shared::asked`): a day, in milliseconds.
const ASKED_FOR: i64 = 24 * 60 * 60 * 1000;

/// Says that `id`'s request was open in it at `at` (see `Shared::asked`): stamped anew, or added after the others.
fn stamp(asked: &mut Vec<(Id, i64)>, id: Id, at: i64) {
    match asked.iter_mut().find(|(whom, _)| *whom == id) {
        Some(entry) => entry.1 = at,
        None => asked.push((id, at)),
    }
}

/// Whether nothing of a session's goes to `place` any more: someone stopped what was asked there (`dropped`), or the
/// agent was taken out of its channel (`left`, see `Shared::left`).
fn out_of(dropped: &std::collections::HashSet<Place>, left: &std::collections::HashSet<Id>, place: &Place) -> bool {
    dropped.contains(place) || left.contains(&place.0)
}

/// Adds `id` to `list`, once.
fn add_once<T: PartialEq>(list: &mut Vec<T>, id: T) {
    if !list.contains(&id) {
        list.push(id);
    }
}

impl Shared {
    /// Whose requests `asks` are (see `asked`), each once.
    fn asked_in<'a>(asks: impl IntoIterator<Item = &'a Ask>) -> Vec<Id> {
        let mut asked = Vec::new();
        for id in asks.into_iter().filter_map(Ask::for_whom) {
            add_once(&mut asked, id);
        }
        asked
    }

    /// All its copies held came in (their commits and what was left uncommitted): its next commits are made in turns
    /// from now on, for those whose requests are open now and those who ask next.
    fn brought_in(&mut self) {
        let now = crate::db::now();
        self.asked = Self::asked_in(&self.asks).into_iter().map(|id| (id, now)).collect();
    }

    fn idle(&self) -> bool {
        self.pending == 0 && !self.running && !self.background
    }

    /// A turn's end: the messages it took are answered.
    fn answer(&mut self) -> Answered {
        self.running = false;
        let taken = std::mem::take(&mut self.taken).min(self.asks.len());
        let answered = Answered::of(self.asks.drain(..taken));
        self.undrop();
        answered
    }

    /// The session's end: every message not answered yet is, now.
    fn answer_all(&mut self) -> Answered {
        self.taken = 0;
        let answered = Answered::of(self.asks.drain(..));
        self.undrop();
        answered
    }

    /// Whether nothing of its goes to `place` any more (see `out_of`).
    fn out(&self, place: &Place) -> bool {
        out_of(&self.dropped, &self.left, place)
    }

    /// `ask` as it is queued (see `Handle::send_asked`): Polybius's word for a channel the agent was taken out of (a
    /// note, a job's end, a wake-up) is a plain note there instead, as one kept through a restart is (see
    /// `taken_back_asks`): it lends no one's rights, and what the turn that takes it says goes nowhere, neither in that
    /// channel (see `Shared::out`) nor anywhere else, where others would read what was meant for it. (A request is left
    /// as it is: none is accepted from a channel the agent is not in, and one asked there before is set apart already,
    /// see `Task::leave`.)
    fn placed(&self, ask: Ask) -> Ask {
        match &ask {
            Ask::Request { .. } | Ask::LastCall => ask,
            Ask::Note { place } | Ask::FollowUp { place, .. } | Ask::WakeUp { place, .. } if self.left.contains(&place.0) => {
                Ask::Note { place: *place }
            }
            _ => ask,
        }
    }

    /// The places stopped whose requests are all answered are no longer set apart.
    fn undrop(&mut self) {
        let asks = &self.asks;
        self.dropped.retain(|place| asks.iter().any(|ask| ask.place() == Some(*place)));
    }
}

/// A message sent into a session, to be answered.
#[derive(Clone)]
enum Ask {
    /// A person's request: its message, where its answer goes (its place, and the line of a pull request's changes it
    /// commented on, if any), and whose it is.
    Request { message: Id, anchor: Option<LineAnchor>, place: Place, asker: Id },
    /// Polybius's own note, for a place (a restart waits for the session, its limit comes, someone downloaded a file it
    /// sent): what the turn that takes it says goes there.
    Note { place: Place },
    /// Polybius's word carrying on someone's work (`asker`'s) in a place: a job or a watch of theirs ended, a memory of
    /// theirs is due, work of theirs cut short goes on, an update they asked for went live; following up their request
    /// of the message `request`, when it is known (a job or a watch set for it). A note as well, but the turn that takes
    /// it works for them, so what it commits may be for them (see `Shared::asked`); while it is open, what follows a
    /// request up (`log`, `ticket`, the memory, `job`, `watch`) acts for them there, and nothing else does (see
    /// `agent_tools::for_request`).
    FollowUp { place: Place, asker: Id, request: Option<Id> },
    /// A scheduled wake-up, for the head who set it (`head`), in its place: a note of Polybius's as well, whose turn
    /// acts with that head's rights while it is open (see `waking_for`).
    WakeUp { place: Place, head: Id },
    /// Polybius's last call before a restart.
    LastCall,
}

/// The kind of Polybius's words (as `told` keeps them) a scheduled wake-up is (see `agents::wake_up`).
pub(crate) const WAKE_UP: &str = "wake-up";

/// What Polybius's words of the kind `kind`, for `asker` in `at`'s place, are in `at`'s agent's session: a scheduled
/// wake-up for the head who set it, or else (a job's end, a memory due, work carried on…) a follow-up of `asker`'s work
/// (of their request of the message `request`, if any), or a plain note when that work is the agent's own.
fn told_ask(kind: &str, at: Seat, asker: Id, request: Option<Id>) -> Ask {
    let place = at.place;
    match kind {
        WAKE_UP => Ask::WakeUp { place, head: asker },
        _ if asker == at.agent => Ask::Note { place },
        _ => Ask::FollowUp { place, asker, request },
    }
}

impl Ask {
    fn place(&self) -> Option<Place> {
        match self {
            Ask::Request { place, .. } | Ask::Note { place } | Ask::FollowUp { place, .. } | Ask::WakeUp { place, .. } => {
                Some(*place)
            }
            Ask::LastCall => None,
        }
    }

    fn asker(&self) -> Option<Id> {
        match self {
            Ask::Request { asker, .. } => Some(*asker),
            _ => None,
        }
    }

    /// Whom what it asks is for: a request's asker, the person whose work a follow-up carries on, or the head who set a
    /// wake-up.
    fn for_whom(&self) -> Option<Id> {
        match self {
            Ask::Request { asker, .. } | Ask::FollowUp { asker, .. } | Ask::WakeUp { head: asker, .. } => Some(*asker),
            Ask::Note { .. } | Ask::LastCall => None,
        }
    }
}

/// What a turn's answer answers, in each place it took something from.
#[derive(Debug, PartialEq)]
struct Answered {
    /// Each place, in the order they were asked in.
    places: Vec<Here>,
    /// It took the last call before a restart: it says where the work stands, and the requests run again after it.
    last_call: bool,
    /// Whose requests it answers, each once.
    askers: Vec<Id>,
}

/// What a turn's answer answers in one place.
#[derive(Debug, PartialEq)]
struct Here {
    place: Place,
    /// Where it goes there: where the first request it answers there asked.
    anchor: Option<LineAnchor>,
    /// The requests it answers there.
    requests: Vec<Id>,
}

impl Answered {
    fn of(asks: impl Iterator<Item = Ask>) -> Self {
        let mut answered = Answered { places: Vec::new(), last_call: false, askers: Vec::new() };
        for ask in asks {
            if let Some(asker) = ask.asker()
                && !answered.askers.contains(&asker)
            {
                answered.askers.push(asker);
            }
            let (place, request) = match ask {
                Ask::Request { message, anchor, place, .. } => (place, Some((message, anchor))),
                Ask::Note { place } | Ask::FollowUp { place, .. } | Ask::WakeUp { place, .. } => (place, None),
                Ask::LastCall => {
                    answered.last_call = true;
                    continue;
                }
            };
            let at = match answered.places.iter().position(|here| here.place == place) {
                Some(at) => at,
                None => {
                    answered.places.push(Here { place, anchor: None, requests: Vec::new() });
                    answered.places.len() - 1
                }
            };
            if let Some((message, anchor)) = request {
                let here = &mut answered.places[at];
                if here.requests.is_empty() {
                    here.anchor = anchor;
                }
                here.requests.push(message);
            }
        }
        answered
    }

}

/// What a session's task is told.
enum Note {
    /// The job of a message sent in, and its place's conversation.
    Job(Box<(Job, Channel)>),
    /// Its state changed outside its events (a message that could not be sent): it looks again.
    Settle,
    /// Something was given to it in a channel it was taken out of: it looks whether it works there again (see
    /// `Task::back_in`).
    BackIn { channel: Id },
    /// The server restarts: the session stops now, its commits come onto the main branch and what it left uncommitted
    /// onto a branch of its own, and what it was asked runs again after the restart.
    Restart,
    /// A channel is no longer the agent's (archived or deleted): the session lets go of its copy of it, bringing in
    /// first what it holds when asked (`bring`: the channel stays, archived), and says so on `done` (see `let_go`).
    LetGo { channel: Id, bring: bool, done: tokio::sync::oneshot::Sender<()> },
    /// The agent was taken out of a channel: what its containers show of it is taken away at once, in order with what
    /// brings it back (`BackIn`, `LetGo`), and it says so on `done` (see `Task::withdraw`).
    Withdraw { channel: Box<Channel>, done: tokio::sync::oneshot::Sender<()> },
}

pub(crate) use queued::Queued;

/// Writing into an agent's session only as what is written is queued: a `Queued` is made here alone, by `send_asked` as
/// it queues what it writes (and for the self-test's stand-ins, which no task follows, and the tests).
mod queued {
    use super::{ASKED_FOR, Ask, Handle, Id, Refused, handles, stamp};

    /// Leave to write into an agent's session (`resident::send`, `tell`, `slip`, `warm`, `compact`): made only as what is
    /// written is queued among what the session is to answer, in the same step (see `Handle::send_asked`), so nothing
    /// goes in that its task does not know it answers.
    pub(crate) struct Queued(());

    impl Queued {
        /// For a session no task follows, so that nothing is queued for it: one of the self-test's stand-ins (see
        /// `selftest`), or in the tests one spawned bare (`Queued::bare`). None for any other agent's, nor while a task
        /// follows it.
        pub(crate) fn stand_in(agent: Id) -> Option<Self> {
            (unfollowed(agent) && !handles().contains_key(&agent)).then_some(Self(()))
        }

        /// For the tests, which write into sessions they spawned themselves.
        #[cfg(test)]
        pub(crate) fn for_tests() -> Self {
            Self(())
        }

        /// Marks `agent`'s session as one a test spawned with no task to follow it, like the self-test's stand-ins (see
        /// `stand_in`), until the guard returned is dropped: what Polybius tells it goes in, queued nowhere.
        #[cfg(test)]
        pub(crate) fn bare(agent: Id) -> Bare {
            bare_ones().insert(agent);
            Bare(agent)
        }
    }

    /// Whether no task is to follow `agent`'s session: one of the self-test's stand-ins.
    #[cfg(not(test))]
    fn unfollowed(agent: Id) -> bool {
        crate::selftest::stands_in(agent)
    }

    /// Whether no task is to follow `agent`'s session: one of the self-test's stand-ins, or one a test spawned bare.
    #[cfg(test)]
    fn unfollowed(agent: Id) -> bool {
        crate::selftest::stands_in(agent) || bare_ones().contains(&agent)
    }

    /// The agents whose sessions the tests spawned bare (see `Queued::bare`).
    #[cfg(test)]
    fn bare_ones() -> std::sync::MutexGuard<'static, std::collections::HashSet<Id>> {
        static BARE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<Id>>> =
            std::sync::LazyLock::new(Default::default);
        BARE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A session a test spawned bare, until dropped (see `Queued::bare`).
    #[cfg(test)]
    pub(crate) struct Bare(Id);

    #[cfg(test)]
    impl Drop for Bare {
        fn drop(&mut self) {
            bare_ones().remove(&self.0);
        }
    }

    impl Handle {
        /// Queues `ask` among the messages it is to answer and writes its input in (`write`, given the leave to), as
        /// one step, under its sending lock: no other message is queued or written in between, so the queue is always
        /// in the order the session takes its inputs, which is how each turn's answer finds what it answers (by
        /// position, see `Shared::answer`). If the write fails, the ask leaves the queue again (the last one: nothing
        /// else was queued meanwhile), the message not given: cut off midway too (`Refused::Cut`), since a line never
        /// finished is never read, and the session is ended for it. Every message the session answers goes in this
        /// way, and only this way (no other code can make a `Queued`); what to write is made ready before (`write`
        /// only writes).
        pub(super) async fn send_asked<W>(&self, ask: Ask, write: impl FnOnce(Queued) -> W) -> Result<(), Refused>
        where
            W: Future<Output = Result<(), Refused>>,
        {
            let _sending = self.sending.lock().await;
            let (whom, before) = {
                let mut shared = self.shared();
                // (Never for a channel the agent was taken out of: see `Shared::placed`.)
                let ask = shared.placed(ask);
                let whom = ask.for_whom();
                let now = crate::db::now();
                shared.asked.retain(|(_, at)| now - at < ASKED_FOR);
                let before = whom.and_then(|id| shared.asked.iter().find(|(p, _)| *p == id).map(|(_, at)| *at));
                if let Some(id) = whom {
                    stamp(&mut shared.asked, id, now);
                }
                shared.asks.push_back(ask);
                (whom, before)
            };
            let written = write(Queued(())).await;
            if let Err(refused) = &written {
                if let Refused::Cut(problem) = refused {
                    tracing::warn!("Agent {}'s session stopped reading a message ({problem}): it is ended", self.agent);
                }
                let mut shared = self.shared();
                shared.asks.pop_back();
                match (whom, before) {
                    (Some(id), Some(at)) => stamp(&mut shared.asked, id, at),
                    (Some(id), None) => shared.asked.retain(|(p, _)| *p != id),
                    (None, _) => {}
                }
            }
            written
        }
    }
}

static HANDLES: LazyLock<Mutex<HashMap<Id, Arc<Handle>>>> = LazyLock::new(Default::default);
/// One message at a time goes into an agent's session, whichever place it comes from, so what it has read is kept in
/// order; and no process of its session starts while other work of its is under way (other agents' work is their own).
static PLACES: LazyLock<Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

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

/// `tell_all`, for the sessions of the workspace `workspace`'s agents alone (see `workspace_of`; none in the tests, as
/// `tell_all`): what changed in one workspace (its instructions) is not for the others'.
pub(super) async fn tell_workspace(workspace: Id, text: &str) -> usize {
    tell_among(|at| workspace_of(at) == Some(workspace) && !cfg!(test), text).await
}

/// `tell_all`, for the agent `agent`'s session alone (none in the tests, as `tell_all`).
pub(super) async fn tell_one(agent: Id, text: &str) -> usize {
    tell_among(|at| at.agent == agent && !cfg!(test), text).await
}

/// The workspace a session works in: its handle's (an agent belongs to one workspace). None for a session without
/// one (its task already gone).
fn workspace_of(at: Seat) -> Option<Id> {
    handle(at).map(|handle| handle.state.workspace.id)
}

/// `tell_all`, among the sessions `among` takes, by their seats.
async fn tell_among(among: impl Fn(Seat) -> bool, text: &str) -> usize {
    let mut reached = 0;
    for at in live_seats().into_iter().filter(|at| among(*at)) {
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

/// The head whose scheduled wake-up the agent's session has open (sent in, its turn not ended yet), and where it was
/// set: that turn acts with their rights (see `agent_tools::for_request`). None when no wake-up is open: a turn begun
/// for a job's end, say, or after the wake-up's turn ended, has no one's rights but those of a request still open; nor
/// does one set where its work was stopped, or in a channel it was taken out of.
pub(crate) fn waking_for(agent: Id) -> Option<(Id, Place)> {
    let handle = handles().get(&agent).cloned()?;
    let shared = handle.shared();
    // (Never where someone stopped its work, nor in a channel the agent was taken out of: see `Shared::out`.)
    shared.asks.iter().find_map(|ask| match ask {
        Ask::WakeUp { place, head } if !shared.out(place) => Some((*head, *place)),
        _ => None,
    })
}

/// Something the agent's session was given and has not answered yet, that its tools may act for (see `open_for`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenAsk {
    /// The request's message (for a follow-up, the request it follows up, if known).
    pub message: Option<Id>,
    pub place: Place,
    pub asker: Id,
    /// A follow-up of the asker's work (a job's end, say), not a request of theirs.
    pub follow_up: bool,
}

/// What the agent's session was given and has not answered yet, oldest first, that its tools may act for (see
/// `agent_tools::for_request`): the requests, and the follow-ups of someone's work, outside the places where someone
/// stopped them and the channels the agent was taken out of. None while no session of its is live: a request accepted but not given to it yet lends nothing.
pub(crate) fn open_for(agent: Id) -> Vec<OpenAsk> {
    let Some(handle) = handles().get(&agent).cloned() else { return Vec::new() };
    let shared = handle.shared();
    let open = |place: &Place| !shared.out(place);
    shared
        .asks
        .iter()
        .filter_map(|ask| match ask {
            Ask::Request { message, place, asker, .. } if open(place) => {
                Some(OpenAsk { message: Some(*message), place: *place, asker: *asker, follow_up: false })
            }
            Ask::FollowUp { place, asker, request } if open(place) => {
                Some(OpenAsk { message: *request, place: *place, asker: *asker, follow_up: true })
            }
            _ => None,
        })
        .collect()
}

/// The agent's session's handle (`at`'s agent's: its one session, whichever place `at` is).
fn handle(at: Seat) -> Option<Arc<Handle>> {
    handles().get(&at.agent).cloned()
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
    resident::live_agents().into_iter().map(|agent| Seat::new(handles.get(&agent).map_or(crate::jobs::NOWHERE, |h| h.place), agent)).collect()
}

/// An agent's lock (`at`'s agent's), for sending into its session or working, whichever place (only those with
/// something under way are kept).
pub(super) fn place_lock(at: Seat) -> Arc<tokio::sync::Mutex<()>> {
    let mut all = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|_, lock| Arc::strong_count(lock) > 1);
    all.entry(at.agent).or_default().clone()
}

/// Each agent's session's own copies, held by its process that works in them from before they are made ready until
/// its task has finished with them (its lanes kept, the copies removed): the agent's next process (a message that came
/// as it closed) waits for it, rather than make its copies ready while the one before is still keeping and removing
/// its own (their new branches were lost so: the lanes kept from a copy half removed).
static OWN_COPIES: LazyLock<Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

/// Holds the agent's (`at`'s) own copies for its session, once its process before has finished with them (see
/// `OWN_COPIES`).
pub(super) async fn hold_own_copies(at: Seat) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut all = OWN_COPIES.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, lock| Arc::strong_count(lock) > 1);
        all.entry(at.agent).or_default().clone()
    };
    lock.lock_owned().await
}

/// The agent's live session (`at`'s agent's), whichever place it is asked in. (Each agent has its own, beside other
/// agents': two agents asked in one thread, or talking in their own direct conversation, never end each other's.)
fn ours(at: Seat) -> Option<Arc<Handle>> {
    handle(at).filter(|_| resident::is_live(at.agent))
}

/// Tells a place's members whether the agent is at work there.
fn thinking(state: &AppState, channel: &Channel, agent: &User, at: Seat, active: bool) {
    let event = Event::Thinking { channel_id: at.place.0, thread_root: at.place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(channel), event);
}

/// The agent works on what `message` asks in its one session: the message goes into the session, or its process
/// starts. The session answers as each turn ends (`None`); an answer only if it was stopped before it began; an error if
/// the session could not take the message. `again`: a restart cut its work on it short.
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
                    let _ = handle.notes.send(Note::Job(Box::new((job, channel.clone()))));
                }
                // (The session is gone already, its answer posted.)
                None => thinking(state, channel, me, job.seat(), false),
            }
            Ok(None)
        }
        Ok(Some(done)) => Ok(Some(done)),
        Err(problem) => {
            tracing::warn!("{}'s session could not take message {} ({problem})", me.username, message.id);
            Err(problem)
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
    // (Taken out of the channel meanwhile, nothing is said there: its session drops it, see `Task::leave`.)
    let stopped = |who: String| match job.left() {
        true => Ok(None),
        false => Ok(Some(Done::ended(crate::ended::stopped_before_it_began(&who, &me.display_name), Vec::new()))),
    };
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
    let mut slot = None;
    loop {
        let sending = lock.lock().await;
        // (The agent's one session takes every place's messages.)
        if let Some(handle) = ours(at) {
            match deliver(state, me, asker, channel, message, again, at, &handle, &mut slot).await {
                Ok(()) => return Ok(Sent::In),
                Err(Undelivered::Paused) => return Ok(Sent::Paused),
                Err(Undelivered::Refused(problem)) => {
                    let there = at.place.0;
                    tracing::info!("The agent's session in channel {there} took no message ({problem}): a new one starts");
                    // (Someone waits: it shows at work meanwhile, and the session ends with its turn.)
                    resident::awaited(at.agent);
                }
                // (Idle, it takes a message only with a place: one comes, and the message is sent again.)
                Err(Undelivered::Idle) => {
                    drop(sending);
                    match take_slot(job, true).await {
                        Ok(taken) => slot = taken,
                        Err(who) => return Ok(Sent::Stopped(who)),
                    }
                    job.started();
                    continue;
                }
            }
        }
        // The agent's session, if one is live, ends first, once it has finished what it was doing: one near its limit,
        // one retiring, or one whose input failed. The next process goes on with the same conversation.
        tokio::select! {
            () = retire(at) => {}
            who = job.stopped() => return Ok(Sent::Stopped(who)),
        }
        // A place first, waited for without holding the agent's other requests back (they wait for one in their turn,
        // and say so); then all is looked at again, as a session may have started meanwhile.
        if slot.is_none() {
            drop(sending);
            match take_slot(job, true).await {
                Ok(taken) => slot = taken,
                Err(who) => return Ok(Sent::Stopped(who)),
            }
            job.started();
            continue;
        }
        return start(state, agent, me, channel, message, asker, again, job, &mut slot).await;
    }
}

/// Each agent's word that its session holds a place now (`placed`): its requests waiting for one look again, as a
/// message goes into a session at work without a place of its own (only those someone waits on are kept).
static PLACED: LazyLock<Mutex<HashMap<Id, Arc<tokio::sync::Notify>>>> = LazyLock::new(Default::default);

/// Says that the agent's session holds a place now (see `PLACED`).
fn placed(agent: Id) {
    if let Some(word) = PLACED.lock().unwrap_or_else(PoisonError::into_inner).get(&agent) {
        word.notify_waiters();
    }
}

/// Waits for a place among the agents at work, for a message to the agent's session or a session to start: the place,
/// or none once the agent's live session holds one already (a request before this one brought it: the message goes into
/// its turn, with nothing more to wait for). Answers who stopped the job, if someone did meanwhile. While it waits, the
/// job shows waiting for a place, and for a person's request (`tell`), whoever asked is told why (`Job::queued`).
async fn take_slot(job: &Job, tell: bool) -> Result<Option<Slot>, String> {
    if let Some(slot) = crate::places::try_take() {
        return Ok(Some(slot));
    }
    let at = job.seat();
    let word = PLACED.lock().unwrap_or_else(PoisonError::into_inner).entry(at.agent).or_default().clone();
    let result = 'look: {
        // (Listening before looking, so that a place the session takes between the two is not missed.)
        let woken = word.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if ours(at).is_some_and(|handle| handle.shared().slot.is_some()) {
            break 'look Ok(None);
        }
        job.queued(tell);
        tokio::select! {
            slot = crate::places::take() => Ok(Some(slot)),
            () = woken => Ok(None),
            who = job.stopped() => Err(who),
        }
    };
    drop(word);
    PLACED.lock().unwrap_or_else(PoisonError::into_inner).retain(|_, word| Arc::strong_count(word) > 1);
    result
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
    if resident::ending(at.agent) {
        return Err(Undelivered::Refused("it is ending".into()));
    }
    let gave = {
        let mut shared = handle.shared();
        let gave = shared.slot.is_none();
        if gave {
            let Some(taken) = slot.take() else { return Err(Undelivered::Idle) };
            shared.slot = Some(taken);
            placed(at.agent);
        }
        // (Counted before it is sent, so a quick answer finds it counted; queued as it is written in, see `send_asked`.)
        shared.pending += 1;
        gave
    };
    // (Taken out of the channel while its session lived, and added back since: its answers go there again.)
    handle.look_back_in(at.place.0);
    let sent = async {
        let session = crate::jobs::agent_session(&state.db, me.id).await.ok_or("the agent's session is not kept")?;
        // (What it read in this place before, and when.)
        let marks = crate::jobs::session(&state.db, at.place, me.id).await;
        // (Its tools follow the request before it reads it: what it does then is for that person, in that place.)
        handle.works_for(at, channel, asker, Some(message.id));
        let (prompt, seen, seen_at) =
            read_in(state, me, asker, channel, message, again, at, marks.as_ref(), handle.notices).await?;
        let request =
            Ask::Request { message: message.id, anchor: message.anchor.clone(), place: at.place, asker: asker.id };
        handle.send_asked(request, |queued| send_noted(queued, at, &prompt, true)).await.map_err(|refused| match refused {
            Refused::Ending => "it is ending".to_owned(),
            refused => refused.to_string(),
        })?;
        crate::jobs::keep(&state.db, at.place, me.id, &session, seen, seen_at).await;
        Ok::<(), String>(())
    }
    .await;
    if let Err(problem) = sent {
        let mut shared = handle.shared();
        shared.pending = shared.pending.saturating_sub(1);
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
) -> Result<(String, Option<MessageAt>, i64), String> {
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
        return Ok((notified(&notice, &ask), Some(message.at()), seen_at));
    }
    // (The message asked about is always read, even if a request before it read it already. Nothing read yet: from
    // the first.)
    let since = session.map(|s| s.seen.map_or(0, |seen| seen.at).min(message.created_at - 1));
    let shown = super::view::home(&state.layout, &me.username).join("inbox");
    let mut inbox = crate::inbox::Inbox::of_agent(&state.layout, &shown);
    let (conversation, seen) = crate::agents::transcript_since(state, me.id, channel, message, since, Some(&mut inbox)).await?;
    // What it read before and was edited since comes first.
    let edited = match (session, since) {
        (Some(session), Some(since)) => crate::agents::edited_since(state, channel, message, since, session.seen_at).await?,
        _ => String::new(),
    };
    inbox.fill(state).await?;
    Ok((prompt(&place_in_words(channel), session.is_some(), &edited, &conversation, &ask), Some(seen), seen_at))
}

/// What a session is given of Polybius's own words (`words`: a scheduled wake-up, say): the words, then its subagents'
/// limit and what still runs in the background there (see `bash_gate::still_running`). (`@` written as in a notice,
/// which its tools take as well.)
async fn told_input(state: &AppState, me: &User, seat: Seat, words: &str) -> String {
    let running = crate::bash_gate::still_running(seat.agent).map(|r| format!("\n\n{r}")).unwrap_or_default();
    format!("{words}\n\n{}{running}", crate::subagents::told(state, me.id).await).replace('@', "\u{FF20}")
}

/// The agent works on Polybius's own words (`words`, of the kind `kind` as `told` keeps them: a scheduled wake-up, a
/// job's end) in its resident session in `job`'s place, working for `asker` (following up their request of the message
/// `request`, if any): into its live
/// session there (into its turn under way, or beginning one if it is idle), or in a session that starts there. The
/// session answers as each turn ends; `closes_when_quiet`: it closes once a turn that took only these words ends with
/// nothing left running (a scheduled wake-up leaves no idle session behind, only one whose subagents still run).
#[allow(clippy::too_many_arguments)]
pub async fn resident_told(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    asker: &User,
    request: Option<Id>,
    words: &str,
    kind: &'static str,
    job: Job,
    closes_when_quiet: bool,
) -> Result<(), String> {
    let at = job.seat();
    // (Nothing of the agent's runs in a channel it no longer works in: taken out of it, or archived; nor in one whose
    // records could not be read, which its caller keeps.)
    match membership(state, me.id, channel.id).await {
        Membership::Member => {}
        Membership::Out => return Err(no_longer_in(channel)),
        Membership::Unknown => return Err(not_known_in(channel.id)),
    }
    let mut slot = None;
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
        // Its live session takes the words, whatever it works on (the agent's one session, whichever place): with a
        // place, which it holds already while at work, or which comes first (the words start a turn), given to it as
        // the words are counted, so that it never gives the place back before they are in, and taken back if they
        // could not go in.
        let took = match ours(at) {
            None => false,
            Some(handle) if handle.shared().slot.is_some() => {
                match message_at_work(at, channel, asker, request, words, kind).await {
                    Some(took) => took,
                    // (Gone idle meanwhile, its place given back: looked at again.)
                    None => continue,
                }
            }
            Some(handle) => match slot.take() {
                // (None waited for, for a session that takes nothing more: it closes first, below.)
                None if !takes_words(at).await => false,
                None => {
                    drop(sending);
                    match take_slot(&job, false).await {
                        Ok(taken) => slot = taken,
                        Err(who) => return Err(format!("{who} stopped it")),
                    }
                    job.started();
                    continue;
                }
                Some(taken) => {
                    {
                        let mut shared = handle.shared();
                        shared.slot = Some(taken);
                        shared.pending += 1;
                    }
                    placed(at.agent);
                    let took = message_for(at, channel, asker, request, words, kind).await;
                    {
                        let mut shared = handle.shared();
                        shared.pending = shared.pending.saturating_sub(1);
                        if !took && shared.idle() {
                            slot = shared.slot.take();
                        }
                    }
                    let _ = handle.notes.send(Note::Settle);
                    took
                }
            },
        };
        if took {
            if closes_when_quiet {
                quiet_closes(at);
            }
            drop(sending);
            match handle(at) {
                Some(handle) => {
                    let _ = handle.notes.send(Note::Job(Box::new((job, channel.clone()))));
                }
                None => thinking(state, channel, me, at, false),
            }
            return Ok(());
        }
        // The agent's session, if one is live but takes nothing (it is ending), closes first, once it has finished.
        tokio::select! {
            () = retire(at) => {}
            who = job.stopped() => return Err(format!("{who} stopped it")),
        }
        // A place first, waited for without holding the agent's other requests back; then all is looked at again, as a
        // session may have started meanwhile. (Polybius's own word, a wake-up or something told the agent alone:
        // nothing is said in the place.)
        if slot.is_none() {
            drop(sending);
            match take_slot(&job, false).await {
                Ok(taken) => slot = taken,
                Err(who) => return Err(format!("{who} stopped it")),
            }
            job.started();
            continue;
        }
        match start_with(state, agent, me, channel, First::Told { words, kind, request }, asker, &job, &mut slot).await? {
            Sent::In => {
                if closes_when_quiet {
                    quiet_closes(at);
                }
                drop(sending);
                if let Some(handle) = handle(at) {
                    let _ = handle.notes.send(Note::Job(Box::new((job, channel.clone()))));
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

/// The session's copies: its own clone of each channel the agent is a member of (its access to a channel is its own
/// membership of it), named after the place its process began in (`own`), made from the channel's main branch, what a
/// process before it left there kept on a branch first.
async fn session_copies(state: &AppState, me: &User, own: Place) -> Result<Vec<Copy>, String> {
    let mut copies = Vec::new();
    for (channel, writable) in super::copied_channels(state, me).await? {
        let id = channel.id;
        match prepare_in(state, me, channel, writable, Some(own)).await {
            Ok(Some(copy)) => copies.push(copy),
            Ok(None) => {}
            Err(problem) => tracing::warn!("The agent's copy of channel {id} could not be made ready: {problem}"),
        }
    }
    Ok(copies)
}

/// What a session starts with: a person's message (`again`: a restart cut its work on it short), or Polybius's own
/// words (a scheduled wake-up, a job's end), with their kind as `told` keeps it.
#[derive(Clone, Copy)]
pub(super) enum First<'a> {
    Message { message: &'a Message, again: bool },
    Told { words: &'a str, kind: &'static str, request: Option<Id> },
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
    // (Codex and Antigravity: only what is chosen for them, never the server's Claude model; their own defaults else.)
    let bridged = crate::harness::bridge::tool_of(harness.kind()).is_some();
    let chosen = if bridged { crate::harness::setting::of(&state.db, Some(me.id)).await } else { Default::default() };
    // (Claude Code: as chosen, as far as the agent's account still offers it, see `claude_models`; asked while its
    // copies are made ready, so that a list never had yet holds nothing up.)
    let listing = match &agent.backend {
        crate::agents::Backend::ClaudeCode { bin, .. } if harness.kind() == crate::harness::Kind::ClaudeCode => {
            let (bin, layout, name) = (bin.clone(), state.layout.clone(), me.username.clone());
            Some(tokio::spawn(async move { crate::claude_models::of(&bin, &layout, &name).await }))
        }
        _ => None,
    };
    let bwrap = bubblewrap().ok_or("no bubblewrap")?;
    let at = job.seat();
    job.step("Getting the repositories ready");
    ready_folders(&state.layout)?;
    let own_copies = hold_own_copies(at).await;
    let copies = session_copies(state, me, at.place).await?;
    // Each copy's build cache.
    for copy in copies.iter().filter(|c| c.writable) {
        real_folders(state.layout.root(), &state.layout.cache_of(&copy.channel))?;
    }
    let Setup { copies, identity, tools, system, view, gpu, speaks, .. } =
        set_up_with(state, agent, me, channel, asker, job, copies).await?;
    // Its inbox is the agent's, outside the agent's folder, and given to it read only.
    crate::inbox::empty(&state.layout)?;
    real_folders(state.layout.root(), &state.layout.agent_inbox())?;
    // The agent's one session goes on (a new process, the same conversation), what it read in this place as it was.
    // With its tools, people's messages go in as notices. If the kept session belonged to another harness (e.g. an
    // agent switched from Claude Code to Antigravity), start fresh rather than trying to resume it.
    let folder = state.layout.agent_session();
    let session = match crate::jobs::agent_session_entry(&state.db, me.id).await {
        Some((kept_id, stored)) if session_matches_harness(stored, harness.kind(), &folder, &kept_id) => Some(kept_id),
        Some((kept_id, stored)) => {
            tracing::info!(
                "{}'s kept session {kept_id} belonged to {} (now {}): starting a new session",
                me.username,
                stored.map_or("another harness", crate::harness::Kind::name),
                harness.kind().name(),
            );
            crate::jobs::forget_agent_session(&state.db, me.id).await;
            None
        }
        None => None,
    };
    let marks = crate::jobs::session(&state.db, at.place, me.id).await;
    let notices = tools.is_some();
    let (prompt, seen, seen_at) = match first {
        First::Message { message, again } => {
            read_in(state, me, asker, channel, message, again, at, marks.as_ref(), notices).await?
        }
        First::Told { words, kind, .. } => {
            crate::told::log(state, me.id, asker.id, at.place, kind, words).await;
            // (It reads nothing: what it had read, and when, stays as it was.)
            let (seen, seen_at) = marks.as_ref().map_or((None, crate::db::now()), |s| (s.seen, s.seen_at));
            (told_input(state, me, Seat::new(at.place, me.id), words).await, seen, seen_at)
        }
    };
    let (id, resuming) = match session {
        Some(id) => (id, true),
        None => (crate::jobs::new_session_id(), false),
    };
    // Its context is measured from its first request (see `context`).
    crate::context::began(me.id, &id, harness.kind());
    // A new conversation (the agent's first, or one a head started anew) is seeded once: its memory's core is in its
    // instructions; the requests it has open are said first.
    let prompt = if resuming {
        prompt
    } else {
        let seed = seed(state, me).await;
        crate::told::log(state, me.id, asker.id, at.place, "note", &seed).await;
        format!("{seed}\n\n{prompt}")
    };
    // The lanes that came back into its copies, if any (see `lanes`): kept to be told again should its process not
    // start.
    let mut telling = super::lanes::telling(&copies);
    let prompt = match telling.words() {
        Some(lanes) => format!("A note from Polybius: {lanes}\n\n{prompt}"),
        None => prompt,
    };
    let listed = match listing {
        Some(asked) => asked.await.ok().flatten(),
        None => None,
    };
    let (model, effort) = if bridged {
        (chosen.model.as_deref(), chosen.effort.as_deref())
    } else {
        crate::claude_models::offered(listed.as_deref(), agent.backend.chosen())
    };
    let spec = crate::harness::SessionSpec {
        view: &view,
        folder: &folder,
        session: &id,
        resuming,
        system: &system,
        model,
        effort,
        tools: tools.as_ref(),
        compact_at: Some(crate::context::mark(state, me.id).await),
    };
    let launch = harness.launch(&spec)?;
    // The tools that come with Polybius, as they are now (an update later never changes what this container sees).
    let mut given = crate::tools::for_containers(&state.layout, &state.accounts).await;
    // (With a keyed tool's key given, its requests go through the agent's key broker: see `broker`.)
    if let Some(broker) = crate::broker::for_agent(state, me.id).await {
        given.push(broker);
    }
    let command = super::as_run(contained(&bwrap, &launch, &view, &identity, &gpu, tools.as_ref(), &given, at.place, true))?;
    if let Some(tools) = &tools {
        tools.set_jail(super::job_jail(&bwrap, &view, &identity, &gpu, &given, at.place));
    }
    job.step("Starting");
    let (events, happenings) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    // (Its first message is queued as it is written, as every other: see `Handle::send_asked`.)
    let first_ask = match first {
        First::Message { message, .. } => {
            Ask::Request { message: message.id, anchor: message.anchor.clone(), place: at.place, asker: asker.id }
        }
        First::Told { kind, request, .. } => told_ask(kind, at, asker.id, request),
    };
    let shared = Shared {
        slot: None,
        pending: 1,
        running: false,
        background: false,
        asks: VecDeque::new(),
        asked: Vec::new(),
        taken: 0,
        dropped: Default::default(),
        left: Default::default(),
        failed_before_begin: None,
    };
    let following = tools.iter().map(crate::agent_tools::Tools::following).collect();
    let calls = tools.iter().map(crate::agent_tools::Tools::calls).collect();
    let people = People { now: asker.clone(), place: at.place, channel: channel.clone() };
    let handle = Arc::new(Handle {
        agent: me.id,
        place: at.place,
        state: state.clone(),
        notes,
        notices,
        shared: Mutex::new(shared),
        sending: tokio::sync::Mutex::new(()),
        done,
        people: Mutex::new(people),
        following,
        calls,
    });
    let request = match first {
        First::Message { message, .. } => Some(message.id),
        First::Told { .. } => None,
    };
    handle.works_for(at, channel, asker, request);
    // (Its limit is the admin's setting for the agent.)
    let limits = resident::Limits::of(harness.kind(), crate::session_limit::limit(state, me.id).await);
    // (A new session begins with the workspace's instructions and the conduct as they are: what waited to tell the one
    // before of their change is said to no one.)
    take_waiting(at);
    // Kept apart from the server by a keeper, it lives on through the server's restarts (see `keeper`).
    // (Should its keeper not start, it runs as the server's own child, as before keepers: it ends with the server.)
    let sockets = state.layout.session_sockets(at.agent);
    let focus = crate::jobs::Context::new(at.place, asker.id, request);
    let kept = if crate::keeper::enabled() {
        let socket = sockets.join(crate::keeper::SOCKET);
        let sender = events.clone();
        let kept = resident::spawn_kept(at.agent, focus, &command, harness.protocol(), sender, limits, &socket).await;
        crate::keeper::note(kept.as_ref().err().map(ToString::to_string).as_deref());
        kept.inspect_err(|problem| tracing::warn!("The agent's session in channel {} has no keeper: {problem}", at.place.0))
            .ok()
    } else {
        None
    };
    let spawned = match kept {
        Some(()) => Ok(()),
        None => resident::spawn(at.agent, focus, command, harness.protocol(), events, limits),
    };
    spawned.map_err(|e| format!("{} could not be started: {e}", harness.kind().name()))?;
    // (Logged once given: a process that could not start is told it again, and it is logged then.)
    if let Some(lanes) = telling.words() {
        crate::told::log(state, me.id, asker.id, at.place, "note", &lanes).await;
    }
    telling.given();
    handle.shared().slot = slot.take();
    handles().insert(at.agent, handle.clone());
    placed(at.agent);
    let task = Task {
        state: state.clone(),
        me: me.clone(),
        harness: harness.kind(),
        channel: channel.clone(),
        channels: HashMap::from([(channel.id, channel.clone())]),
        at,
        copies,
        kept: false,
        restarting: false,
        marked: Default::default(),
        tools,
        speaks,
        handle: handle.clone(),
        subagents: None,
        under_way_in: Default::default(),
        adopted: false,
        sockets,
        own_copies: Some(own_copies),
    };
    tokio::spawn(task.follow(happenings, noted, finished));
    // Its first message (written in time, or not at all), queued as it is written: another sent in meanwhile, now its
    // handle is shared, is queued before it only if written before it. Then it begins, or cannot (a session that cannot
    // be resumed, say).
    let began = match handle.send_asked(first_ask, |queued| send_noted(queued, at, &prompt, resuming)).await {
        Ok(()) => tokio::time::timeout(BEGINNING, resident::began(at.agent)).await.unwrap_or(false),
        Err(_) => false,
    };
    if !began {
        // The slot comes back, for the work to be done as before once the session has closed.
        *slot = handle.shared().slot.take();
        close(at).await;
        let why = handle.shared().failed_before_begin.take();
        return Err(match why {
            Some(said) => format!("{} answered with an error: {said}", harness.kind().name()),
            None => "its session did not begin".into(),
        });
    }
    if crate::harness::setting::of(&state.db, Some(me.id)).await.kind() != harness.kind() {
        resident::retire_soon(at.agent);
    } else {
        crate::jobs::keep_agent_session(&state.db, me.id, &id, Some(harness.kind())).await;
    }
    crate::jobs::keep(&state.db, at.place, me.id, &id, seen, seen_at).await;
    Ok(Sent::In)
}

/// Whether a kept `agent_session` entry can be resumed by `current`.
/// - When its harness is recorded (`Some(kind)`), it must match `current`.
/// - When it was kept before Polybius recorded the harness (`None`), check the on-disk session state in `folder` so an
///   agent already switched to another harness starts fresh instead of failing to resume another harness's session.
fn session_matches_harness(
    stored: Option<crate::harness::Kind>,
    current: crate::harness::Kind,
    folder: &Path,
    session_id: &str,
) -> bool {
    use crate::harness::Kind;
    if let Some(kind) = stored {
        return kind == current;
    }
    match current {
        Kind::Codex | Kind::Antigravity => crate::harness::bridge::has_kept_id_for(folder, session_id, current),
        Kind::Polybius => crate::harness::native::has_conversation(folder, session_id),
        Kind::ClaudeCode => {
            !crate::harness::bridge::has_kept_id(folder, session_id)
                && !crate::harness::native::has_conversation(folder, session_id)
        }
    }
}

/// What a new conversation of the agent's session is told first: that it is new, where its memory is, and the requests
/// it has open (each with its message, who asked and where).
async fn seed(state: &AppState, me: &User) -> String {
    let open = crate::pending::of_agent(&state.db, me.id).await;
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let named = |id: Id| users.iter().find(|u| u.id == id).map_or_else(|| format!("user {id}"), |u| format!("@{}", u.username));
    let listed: Vec<String> = open
        .iter()
        .map(|p| {
            let thread = p.place.1.map(|t| format!(", thread {t}")).unwrap_or_default();
            format!("message {} (asked by {} in channel {}{thread})", p.message, named(p.asker), p.place.0)
        })
        .collect();
    let requests = if listed.is_empty() {
        "You have no request open.".to_owned()
    } else {
        format!("The requests open for you: {}.", listed.join(", "))
    };
    format!(
        "A note from Polybius: this is a new session of yours (your first, or a head started it anew). Your memory's \
         core is in your instructions; `recall`, `notices`, `tickets` and `read` bring back the rest. {requests}"
    )
}

/// Sends an input into the place's session, after Polybius's note if its last turn ended with text outside a tool call
/// (see `speaking`): only into a session that goes on (`goes_on`; a new one has no such turn behind it, and the note is
/// dropped). If it cannot be sent, the note waits for the next input.
async fn send_noted(queued: Queued, at: Seat, input: &str, goes_on: bool) -> Result<(), Refused> {
    let noted = if goes_on { crate::speaking::take(at.agent) } else { crate::speaking::Due::default() };
    let words = take_waiting(at);
    let sent = resident::send(queued, at.agent, &with_waiting(&words, &crate::speaking::with_note(&noted, input))).await;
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

/// Has every agent's session let go of its copy of a channel that is no longer anyone's (archived, or being deleted),
/// whichever place its process began in: what it holds there comes in first when the channel stays (`bring`: archived,
/// onto its main branch, and what was left uncommitted onto a branch of its own, as stopped work does), then nothing of
/// it comes in any more, and its container is made anew once it is idle (see `membership_changed`). Nothing else of
/// the session ends: its conversation and its other work go on. Waits until each has let go, or has finished.
pub(super) async fn let_go(channel_id: Id, bring: bool) {
    let sessions: Vec<Arc<Handle>> = handles().values().cloned().collect();
    let_go_in(sessions, channel_id, bring).await;
}

/// Has the agent `agent`'s session let go of its copy of a channel it was taken out of, as `let_go` does, what it holds
/// there coming in first (onto a branch of its own, see `landing_in`: it is no longer a member). Waits until it has.
pub(super) async fn let_go_of(agent: Id, channel_id: Id) {
    let session: Vec<Arc<Handle>> = handles().get(&agent).cloned().into_iter().collect();
    let_go_in(session, channel_id, true).await;
}

/// How long a session's task is given to take a channel away from its containers before the caller takes it away
/// itself (see `withdraw_of`): its task is busy meanwhile (bringing in a copy, say), for minutes at times.
const WITHDRAW_WITHIN: Duration = Duration::from_secs(2);

/// What became of what the agent's containers show of a channel, asked of its session's task (see `withdraw_of`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Withdrawn {
    /// Its task took it away.
    Done,
    /// Its task was busy for `WITHDRAW_WITHIN`: the caller takes it away from them all, and narrows what runs its jobs
    /// (see `narrow_jail_of`); the task, once free, leaves it to the caller (no one waits for it any more). Added back
    /// meanwhile, its container is made anew showing it (see `work::membership_changed`).
    Busy,
    /// No session of its, or one that finished first: the caller takes it away from them all.
    Nobody,
}

/// Has the agent `agent`'s session take what its containers show of `channel`, which it was taken out of, away from
/// them at once, in order with what brings it back (see `Task::withdraw`). Answers whether its task did, within
/// `WITHDRAW_WITHIN` (see `Withdrawn`).
pub(super) async fn withdraw_of(agent: Id, channel: &Channel) -> Withdrawn {
    let Some(handle) = handles().get(&agent).cloned() else { return Withdrawn::Nobody };
    let (done, said) = tokio::sync::oneshot::channel();
    if handle.notes.send(Note::Withdraw { channel: Box::new(channel.clone()), done }).is_err() {
        return Withdrawn::Nobody;
    }
    let mut finished = handle.done.clone();
    let answered = async {
        tokio::select! {
            said = said => if said.is_ok() { Withdrawn::Done } else { Withdrawn::Nobody },
            _ = finished.wait_for(|done| *done) => Withdrawn::Nobody,
        }
    };
    tokio::time::timeout(WITHDRAW_WITHIN, answered).await.unwrap_or(Withdrawn::Busy)
}

/// What runs the agent `agent`'s jobs from its live session (see `agent_jobs::Jail`), as set now: none with no session,
/// or none whose container is made.
pub(super) fn jail_of(agent: Id) -> Option<std::sync::Arc<crate::agent_jobs::Jail>> {
    handles().get(&agent)?.calls.iter().find_map(|calls| calls.jail())
}

/// Has what runs the agent `agent`'s jobs from its live session bind nothing of `folders` from now on (a channel it no
/// longer works in, see `withdraw::of_channel`), from outside its task: so a job or a watch it sets from now on never
/// has them, and one being set meanwhile is taken from them (see `agent_jobs::taken_since`). Done before its
/// containers are looked at (see `work::withdraw_channel`).
pub(super) fn narrow_jail_of(agent: Id, folders: &[PathBuf]) {
    let Some(handle) = handles().get(&agent).cloned() else { return };
    for calls in &handle.calls {
        calls.narrow_jail(folders);
    }
}

/// `let_go`, for the sessions `sessions`.
async fn let_go_in(sessions: Vec<Arc<Handle>>, channel_id: Id, bring: bool) {
    let each = sessions.into_iter().map(|handle| async move {
        let (done, said) = tokio::sync::oneshot::channel();
        if handle.notes.send(Note::LetGo { channel: channel_id, bring, done }).is_err() {
            return;
        }
        // (A task that finishes meanwhile brings in what it holds as it ends: it says nothing on `done`.)
        let mut finished = handle.done.clone();
        tokio::select! {
            _ = said => {}
            _ = finished.wait_for(|done| *done) => {}
        }
    });
    futures_util::future::join_all(each).await;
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
    tell(at, text, Ask::Note { place: at.place }).await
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

/// How long the word that a draft was left unsent waits for a session still starting there (see `told::deliver`).
const DRAFT_LEFT_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// What a session still at work at its limit is told.
const REACHED_NOTE: &str = "Your session has reached its limit: finish now and say where you stopped.";

/// Tells a place's session something of Polybius's own (`ask`, saying `text`): its turn under way takes the message,
/// or it begins one for it, even near its limit. Only a session running something is told (one only bringing its
/// changes in would begin a turn for nothing), and only while it holds its place among the agents at work, counted
/// under the same look (see `message_at_work`): one gone idle meanwhile is not told here (its caller gives the words
/// to `resident_told`, which waits for a place). Answers whether it was sent.
async fn tell(at: Seat, text: &str, ask: Ask) -> bool {
    if !resident::at_work(at.agent) {
        return false;
    }
    let handle = handle(at);
    let _held = match &handle {
        Some(handle) => match handle.hold() {
            Some(held) => Some(held),
            None => return false,
        },
        None => None,
    };
    // (Kept, for its `notices` tool.)
    if let (Some(handle), Some(asker)) = (&handle, resident::focus(at.agent).map(|f| f.asker)) {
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

/// Sends Polybius's words (`text`, of the kind `kind` as `told` keeps them: a scheduled wake-up, a job's end) into the
/// agent's live session in `at`: into its turn under way, or beginning one
/// if it is idle, as `ask` (a note, or a scheduled wake-up). Kept for its `notices` tool. Answers whether it went in.
async fn message(at: Seat, text: &str, kind: &str, ask: Ask) -> bool {
    let Some(handle) = handle(at) else { return false };
    // (A session ending or retiring takes no more work, Polybius's words included: they wait for it to close, and
    // go to a fresh one, see `resident_told`. Otherwise a wake-up every half hour kept a full session going for ever.)
    if !resident::is_live(at.agent) || resident::ending(at.agent) {
        return false;
    }
    if let Some(asker) = resident::focus(at.agent).map(|f| f.asker) {
        crate::told::log(&handle.state, at.agent, asker, at.place, kind, text).await;
    }
    say(at, text, ask, false).await
}

/// `message`, for `asker` in `at`'s place (in `channel`), following up their request of the message `request` if any:
/// the agent's session works on it for them, there, from now on (its tools follow), as for a request of theirs.
pub(super) async fn message_for(at: Seat, channel: &Channel, asker: &User, request: Option<Id>, text: &str, kind: &str) -> bool {
    let Some(handle) = ours(at) else { return false };
    if !takes_words(at).await {
        let (agent, there) = (at.agent, at.place.0);
        tracing::info!("Agent {agent}'s session is not told {kind} in channel {there}: it is ending, or works there no more");
        return false;
    }
    handle.look_back_in(at.place.0);
    handle.works_for(at, channel, asker, None);
    message(at, text, kind, told_ask(kind, at, asker.id, request)).await
}

/// `message_for`, only into a session at work, holding its place: the words are counted under the same look at its
/// place, so that it cannot go idle and give the place back before they are in (they would start a turn past the
/// limit of agents at work). Answers whether they went in, or none when the session holds no place (idle: the words
/// wait for a place, see `resident_told`).
pub(super) async fn message_at_work(
    at: Seat,
    channel: &Channel,
    asker: &User,
    request: Option<Id>,
    text: &str,
    kind: &str,
) -> Option<bool> {
    let handle = ours(at)?;
    let _held = handle.hold()?;
    Some(message_for(at, channel, asker, request, text, kind).await)
}

/// Whether the agent's live session (`at`'s agent's) takes words for `at`'s place: not while it is ending, nor in a
/// channel it no longer works in (taken out of it, or archived).
async fn takes_words(at: Seat) -> bool {
    let Some(handle) = ours(at) else { return false };
    !resident::ending(at.agent) && works_in(&handle.state, at.agent, at.place.0).await
}

/// Tells a place's session something of Polybius's own only into the turn
/// under way: never a turn of its own. Answers whether it went in (if not, the caller keeps it for the next input).
async fn slip(at: Seat, text: &str) -> bool {
    say(at, text, Ask::Note { place: at.place }, true).await
}

/// Writes Polybius's own word (`ask`, saying `text`) into a place's session, as `tell` and `slip` do (`turn_only`: only
/// into the turn under way), queued as it is written. Answers whether it was sent: never into a session whose task is
/// not following it (just started or finishing: nothing would queue what it is told), but the self-test's stand-ins,
/// which none follows (see `Queued::stand_in`).
async fn say(at: Seat, text: &str, ask: Ask, turn_only: bool) -> bool {
    let handle = handle(at);
    if let Some(handle) = &handle {
        handle.shared().pending += 1;
    }
    // (After what waits for its next input, and Polybius's note if the last turn ended with text outside a tool call.)
    let noted = crate::speaking::take(at.agent);
    let words = take_waiting(at);
    let input = with_waiting(&words, &crate::speaking::with_note(&noted, text));
    let write = |queued| async move {
        match turn_only {
            true => resident::slip(queued, at.agent, &input).await,
            false => resident::tell(queued, at.agent, &input).await,
        }
    };
    let sent = match (&handle, Queued::stand_in(at.agent)) {
        (Some(handle), _) => handle.send_asked(ask, write).await,
        (None, Some(queued)) => write(queued).await,
        (None, None) => Err(Refused::Gone),
    };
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
    // (Queued as it is written, as every other: the record each keeps holds it, for the answer it may get.)
    for at in &places {
        slip(*at, told).await;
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
    kept::subagents(&state.db, seat.agent, crate::subagents::snapshot(seat.agent)).await;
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
/// back (`said`: what the restart was). One whose keeper is gone (the server's machine restarted, say), or whose tools
/// changed with the update (see `adopt`), is not: its work is carried on anew (see `under_way`). Answers the places taken
/// back, by agent.
pub(crate) async fn adopt_all(state: &AppState, said: &str) -> Vec<(Id, Seat)> {
    let mut adopted = Vec::new();
    for agent in crate::agents::all(state).await {
        let own = crate::agents::state_for(state, agent.id).await;
        // (Its record stays until the session taken back keeps itself anew: a restart midway takes it back again.)
        let Some(record) = kept::take(&own.db, agent.id).await else { continue };
        let at = Seat::new(record.home, agent.id);
        match adopt(&own, &agent, record, said).await {
            Ok(()) => {
                tracing::info!("{}'s session is taken back after the restart", agent.username);
                adopted.push((agent.id, at));
            }
            Err(problem) => {
                tracing::warn!("{}'s session could not be taken back: {problem}", agent.username);
                kept::forget(&own.db, agent.id).await;
            }
        }
    }
    adopted
}

/// Removes the session's own copies named after `place` (the place its process began in), once all they held came in
/// (removed inside a container: a link in them is never followed).
async fn remove_own_copies(state: &AppState, place: Place) {
    for own in state.layout.session_own_copies(place) {
        let shown = own.to_string_lossy().into_owned();
        let program = super::system_program("find");
        let find = [program.as_str(), &shown, "-mindepth", "1", "-delete"];
        let removed = match in_folder(state, &own, None, &find, &[]).await {
            Ok(_) => std::fs::remove_dir(&own).map_err(|e| e.to_string()),
            Err(problem) => Err(problem),
        };
        if let Err(problem) = removed {
            tracing::warn!("The agent's own copies in channel {} could not be removed: {problem}", place.0);
        }
    }
}

/// Whether an agent works in a channel, as far as Polybius can tell (see `membership`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Membership {
    /// It does: the channel is there, not archived, and the agent is a member of it.
    Member,
    /// It does not: it is not a member (taken out, or never in it), or the channel is archived or gone.
    Out,
    /// The channel could not be looked up (its records could not be read): nothing is known. Nothing of the agent's
    /// runs there on the strength of it (`works_in` says no), and nothing of its work there is dropped for it either:
    /// what was to be given there is kept, and what its copy holds stays in it, until it can be told.
    Unknown,
}

/// Whether the agent `agent` works in the channel `channel_id` (see `Membership`).
pub(crate) async fn membership(state: &AppState, agent: Id, channel_id: Id) -> Membership {
    match crate::chat::channel_by_id(&state.db, channel_id).await {
        Ok(Some(channel)) if channel.archived_at.is_none() && channel.members.contains(&agent) => Membership::Member,
        Ok(_) => Membership::Out,
        Err(e) => {
            tracing::warn!("Channel {channel_id} could not be looked up, so whether agent {agent} works there is unknown: {e}");
            Membership::Unknown
        }
    }
}

/// Whether the agent `agent` is known to work in the channel `channel_id` (see `membership`): what acts there, with
/// whose rights, asks this, so a channel that could not be looked up lends nothing.
pub(crate) async fn works_in(state: &AppState, agent: Id, channel_id: Id) -> bool {
    membership(state, agent, channel_id).await == Membership::Member
}

/// Why nothing of the agent's runs in the channel `channel_id` for now: whether it works there could not be told (see
/// `Membership::Unknown`).
pub(crate) fn not_known_in(channel_id: Id) -> String {
    format!(
        "Polybius could not tell whether you still work in channel {channel_id} (its records could not be read): nothing \
         of yours runs there until it can. What was to be given to you there is kept, and given again."
    )
}

/// Whether the agent `agent` was taken out of the channel `channel_id`, which is still there and not archived (an
/// archived channel keeps no members: that is not being taken out of it).
async fn taken_out_of(state: &AppState, agent: Id, channel_id: Id) -> Option<bool> {
    match crate::chat::channel_by_id(&state.db, channel_id).await {
        Ok(Some(channel)) => Some(channel.archived_at.is_none() && !channel.members.contains(&agent)),
        Ok(None) => Some(false),
        Err(e) => {
            tracing::warn!("Channel {channel_id} could not be looked up, so whether agent {agent} was taken out of it is unknown: {e}");
            None
        }
    }
}

/// Why nothing of the agent's runs in `channel`: it no longer works there (see `works_in`).
pub(crate) fn no_longer_in(channel: &Channel) -> String {
    format!(
        "You no longer work in {} (you are not a member of it, or it is archived): nothing of yours runs there.",
        crate::agent_tools::named_place(channel)
    )
}

/// Where the agent `agent`'s work in `copy` lands, asked to land as `landing`: never onto the main branch of a channel
/// it is no longer a member of (taken out of it while it worked, see `work::agent_left_channel`), but onto a branch of
/// its own (`work::REMOVED`). An archived channel keeps no members: what the agent held there comes in as it lets go
/// (see `let_go`). None when the channel could not be looked up: its work lands nowhere yet, and stays in its copy until
/// it can be told where.
async fn landing_in(state: &AppState, agent: Id, copy: &Copy, landing: Landing) -> Option<Landing> {
    if !matches!(landing, Landing::Main) {
        return Some(landing);
    }
    match taken_out_of(state, agent, copy.channel.id).await? {
        true => Some(Landing::Branch(super::REMOVED)),
        false => Some(landing),
    }
}

/// How long a session waits before looking again whether a channel is still the agent's, when that could not be told
/// (see `Task::let_go`).
const LOOK_AGAIN: Duration = Duration::from_secs(30);

/// Ends the keepers of the workspace's agents' sessions that hold no live session (see `keeper::sweep`): once every
/// workspace took its sessions back after a restart, before any other starts. Their folder of sockets is the
/// installation's, so only those of this workspace's own agents are looked at (an agent belongs to one workspace).
/// Answers how many it ended.
pub(crate) async fn sweep_keepers(state: &AppState) -> usize {
    let keep = resident::keepers();
    let mut folders = Vec::new();
    // (Its agents, those removed too, whose keepers may linger: the workspace's copy keeps only its own parties.)
    let parties = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let agents: std::collections::HashSet<Id> = parties.iter().filter(|u| u.is_agent).map(|u| u.id).collect();
    for agent in crate::agents::all(state).await {
        let own = crate::agents::state_for(state, agent.id).await;
        let sockets = own.layout.request_sockets();
        if !folders.contains(&sockets) {
            folders.push(sockets);
        }
    }
    folders.iter().map(|sockets| crate::keeper::sweep(sockets, &agents, &keep)).sum()
}

/// Why a kept session is not taken back when its tools changed (see `adopt`).
const TOOLS_CHANGED: &str = "its tools changed with the update, which it could not see: it ends, and its conversation goes \
    on in a new session with the tools as they are now";

/// Takes back the agent `me`'s session in `at` that its keeper held through a restart, as `record` kept it; not one
/// whose tools changed since it started (see `TOOLS_CHANGED`).
async fn adopt(state: &AppState, me: &User, record: kept::Record, said: &str) -> Result<(), String> {
    // A session goes on with the tools it was started with (see `agent_tools::fingerprint`): one whose tools this
    // version lists otherwise is not taken back, but ended with its keeper (see `sweep_keepers`), its work carried on in
    // a new session that resumes its conversation, with the tools as they are now (see `wakeups::after_restart`).
    if record.tools.as_ref().is_some_and(|tools| !tools.current()) {
        return Err(TOOLS_CHANGED.into());
    }
    let said_err = |e: crate::error::ApiError| e.to_string();
    let agent = crate::agents::config_of(&state.db, me).await.ok_or("the agent cannot work here any more")?;
    // (The place its process began in, and the place of the request it works on now.)
    let (at, focus) = (Seat::new(record.home, me.id), record.place);
    let channel_of = |id: Id| async move { crate::chat::channel_by_id(&state.db, id).await.map_err(said_err) };
    // (Either may be gone, deleted while it lived: nothing of the session ends because of where it began. Its own
    // copies keep the name of the place its process began in.)
    let (home, focused) = (channel_of(at.place.0).await?, channel_of(focus.0).await?);
    let (channel, focus_channel) = match (home, focused) {
        (Some(home), Some(focused)) => (home, focused),
        (Some(one), None) | (None, Some(one)) => (one.clone(), one),
        (None, None) => {
            let all = crate::chat::all_channels(&state.db).await.map_err(said_err)?;
            let any = all.into_iter().find(|c| c.members.contains(&me.id)).ok_or("it is in no conversation any more")?;
            (any.clone(), any)
        }
    };
    // (The channels it no longer works in, archived or deleted while the server was away, or taken out of: what it was
    // asked there is answered there no more, as when it is stopped there, nothing of it is said there, and where it
    // worked there it works where its process began.)
    let mut left = std::collections::HashSet::new();
    let mut looked = std::collections::HashSet::new();
    let kept_in = record.asks.iter().filter_map(|ask| match ask {
        kept::KeptAsk::Request { place, .. } | kept::KeptAsk::Note { place, .. } => Some(place.0),
        kept::KeptAsk::LastCall => None,
    });
    for channel_id in kept_in.chain([focus.0]) {
        if looked.insert(channel_id) && membership(state, me.id, channel_id).await == Membership::Out {
            left.insert(channel_id);
        }
    }
    let (focus, focus_channel) = match left.contains(&focus.0) && !left.contains(&at.place.0) && channel.id == at.place.0 {
        true => (at.place, channel.clone()),
        false => (focus, focus_channel),
    };
    let configured = crate::harness::setting::of(&state.db, Some(me.id)).await.kind();
    let recorded_harness = record.harness.as_deref().and_then(crate::harness::Kind::of);
    let (running_harness, protocol) = match recorded_harness {
        Some(running) if running != configured => (running, crate::harness::claude_code::stream()),
        _ => {
            let harness = crate::harness::driver(state, me.id, &agent).await?;
            (harness.kind(), harness.protocol())
        }
    };
    let user = |id: Id| async move { crate::auth::user_by_id(&state.db, id).await.ok().flatten() };
    let mut recent = Vec::new();
    for (id, _) in &record.people {
        if let Some(person) = user(*id).await {
            recent.push(person);
        }
    }
    let now = match user(record.now).await {
        Some(now) => now,
        None => recent.first().cloned().ok_or("no one it worked for is here any more")?,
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
    // Its tools, opened again where its container reaches them: beside its keeper's socket.
    let sockets = record.socket.parent().map_or_else(|| state.layout.session_sockets(at.agent), Path::to_path_buf);
    // (What ran its jobs as kept, without any channel taken from it since its record was written: then its containers,
    // which may show it still, lose it at once, and its session's is made anew once it is idle, below.)
    let (jail, taken, known) = match record.tools.as_ref().and_then(|kept| kept.jail.clone()) {
        Some(jail) => {
            let (jail, taken, known) = kept_jail_now(state, me.id, jail).await;
            (Some(jail), taken, known)
        }
        None => (None, Vec::new(), true),
    };
    let tools = match &record.tools {
        Some(kept) => {
            let caller = crate::agent_tools::Caller {
                asker: now.clone(),
                agent: me.clone(),
                folders: kept.folders.clone(),
                place: Some(focus),
                request: None,
            };
            let tools = crate::agent_tools::Tools::open_in(state, caller, Some(&sockets))?;
            tools.set_jail(jail);
            Some(tools.reading_server(kept.reads_server).remembering(kept.memory))
        }
        None => None,
    };
    let (events, happenings) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    let asks = taken_back_asks(&record.asks, |place| left.contains(&place.0));
    // (Its requests, answered by it once it is taken back: see `TAKEN_BACK`.)
    let requests: Vec<Id> = asks
        .iter()
        .filter_map(|ask| match ask {
            Ask::Request { message, .. } => Some(*message),
            _ => None,
        })
        .collect();
    // (Those whose requests were open since its copies last came in, in the last day, as kept, and whoever has one open.)
    let taken_at = crate::db::now();
    let mut asked: Vec<(Id, i64)> = record
        .people
        .iter()
        .copied()
        .filter(|(id, at)| taken_at - at < ASKED_FOR && recent.iter().any(|u| u.id == *id))
        .collect();
    for id in Shared::asked_in(&asks) {
        stamp(&mut asked, id, taken_at);
    }
    // (What it was asked in a channel it no longer works in is answered there no more, as when it is stopped there.)
    let dropped = asks.iter().filter_map(Ask::place).filter(|place| left.contains(&place.0)).collect();
    // (At work as it is taken back, it holds its place at once: work under way, see `places::take_now`.)
    let at_work = record.task_pending > 0 || record.task_running || record.task_background;
    let shared = Shared {
        slot: at_work.then(crate::places::take_now),
        pending: record.task_pending,
        running: record.task_running,
        background: record.task_background,
        asks,
        asked,
        taken: record.taken,
        dropped,
        left,
        failed_before_begin: None,
    };
    let following = tools.iter().map(crate::agent_tools::Tools::following).collect();
    let calls = tools.iter().map(crate::agent_tools::Tools::calls).collect();
    let handle = Arc::new(Handle {
        agent: me.id,
        place: at.place,
        state: state.clone(),
        notes,
        notices: record.notices,
        shared: Mutex::new(shared),
        sending: tokio::sync::Mutex::new(()),
        done,
        people: Mutex::new(People { now: now.clone(), place: focus, channel: focus_channel.clone() }),
        following,
        calls,
    });
    for following in &handle.following {
        following.set(&now, focus);
    }
    let limits = resident::Limits::of(running_harness, crate::session_limit::limit(state, me.id).await);
    let mut kept_state = resident::State::new(std::time::Instant::now());
    kept_state.pending = record.pending;
    kept_state.running = record.running;
    kept_state.background = record.background;
    kept_state.began = record.began;
    kept_state.warned = record.warned;
    kept_state.finishing = record.finishing;
    let age = Duration::from_millis(record.age_ms);
    let context = crate::jobs::Context::new(focus, now.id, None);
    resident::adopt(at.agent, context, protocol, events, limits, &record.socket, kept_state, age)
        .await
        .map_err(|e| format!("its keeper could not be reached: {e}"))?;
    // (Only now: one that could not be taken back answers none of them, and they run again as any others.)
    TAKEN_BACK.lock().unwrap_or_else(PoisonError::into_inner).extend(requests);
    crate::subagents::restore(at.agent, &record.subagents);
    // Its context is measured anew from its next request, what was kept of its compactions going on (see `context`).
    // If its harness changed (or its session was reset), retire this process once idle so the next turn starts anew.
    let session_folder = state.layout.agent_session();
    if running_harness == configured
        && let Some((session, stored)) = crate::jobs::agent_session_entry(&state.db, me.id).await
        && session_matches_harness(stored, running_harness, &session_folder, &session)
    {
        crate::context::began(me.id, &session, running_harness);
    } else {
        resident::retire_soon(at.agent);
    }
    handles().insert(at.agent, handle.clone());
    // (Its copy of a channel archived while the server was away, or of one it was taken out of, is let go at once, as it
    // would have been; one whose channel could not be looked up is looked at again, see `let_go`.)
    for copy in &copies {
        if membership(state, me.id, copy.channel.id).await != Membership::Member {
            let (done, _) = tokio::sync::oneshot::channel();
            let _ = handle.notes.send(Note::LetGo { channel: copy.channel.id, bring: true, done });
        }
    }
    let task = Task {
        state: state.clone(),
        me: me.clone(),
        harness: running_harness,
        channels: HashMap::from([(channel.id, channel.clone()), (focus_channel.id, focus_channel)]),
        channel,
        at,
        copies,
        kept: false,
        restarting: false,
        marked: Default::default(),
        tools,
        speaks: record.speaks,
        handle,
        subagents: record.under_way.then(|| crate::under_way::running_in(at.agent)),
        under_way_in: record.under_way_in.iter().copied().collect(),
        adopted: true,
        sockets,
        // (Taken back before any other session there starts: none holds them.)
        own_copies: Some(hold_own_copies(at).await),
    };
    tokio::spawn(task.follow(happenings, noted, finished));
    // (Its channels not known, a passing error, nothing is pulled out from under its turn: its jobs start without
    // them, and its container is made anew once it is idle.)
    if known {
        take_away_kept(at.agent, &taken).await;
    }
    // A session another version kept renews itself once it has nothing to do: what it reaches of the update (its
    // container, its instructions) comes in then, its conversation going on.
    if record.version.as_deref() != crate::deploy::COMMIT || !taken.is_empty() {
        resident::renew_when_idle(at.agent);
    }
    // It is told, into its turn under way, or with its next input.
    let told = format!(
        "A note from Polybius: Polybius restarted ({said}), and your session lived on through it: your subagents and \
         background tasks still run. A tool call you made during the restart failed: make it again if it still matters."
    );
    note_for(Seat::new(focus, me.id), &told).await;
    Ok(())
}

/// What ran the agent `agent`'s jobs as its kept record says (`jail`), as it is now: without what it binds of a channel
/// it no longer works in (archived, deleted or taken out of since the record was last written, which a narrowing does
/// not do: see `Calls::narrow_jail`), the repositories of the archived channels the admin lets it read staying (see
/// `archive::readable_archived`). Answers it, and what its containers are to lose (see `take_away_kept`): the folder of
/// each channel it no longer reaches at all, and what else was taken out of the jail; and whether its channels were
/// known: when they, or the archived ones it reads, could not be read, it keeps none of those, and its containers are to
/// lose nothing at once (see `adopt`).
async fn kept_jail_now(
    state: &AppState,
    agent: Id,
    jail: crate::agent_jobs::Jail,
) -> (crate::agent_jobs::Jail, Vec<PathBuf>, bool) {
    let named = state.layout.channels();
    let channels = match std::fs::canonicalize(&named) {
        Ok(real) if real != named => vec![named, real],
        _ => vec![named],
    };
    let (mut works, known): (Vec<PathBuf>, bool) = match crate::chat::all_channels(&state.db).await {
        Ok(all) => {
            let of = |channel: &Channel| crate::withdraw::of_channel(&state.layout, channel);
            (all.iter().filter(|channel| channel.members.contains(&agent)).flat_map(of).collect(), true)
        }
        Err(e) => {
            tracing::warn!("Agent {agent}'s channels could not be read: what ran its jobs keeps none of them ({e})");
            (Vec::new(), false)
        }
    };
    let (readable, known) = match crate::archive::readable_archived(state, agent).await {
        Ok(readable) => (readable, known),
        Err(e) => {
            tracing::warn!("The archived channels agent {agent} reads could not be read: what ran its jobs keeps none ({e})");
            (Vec::new(), false)
        }
    };
    for archived in readable {
        let repository = state.git.path_of(archived.id);
        if let Ok(real) = std::fs::canonicalize(&repository)
            && real != repository
        {
            works.push(real);
        }
        works.push(repository);
    }
    let lost = |host: &&PathBuf| crate::withdraw::among(host, &channels) && !crate::withdraw::among(host, &works);
    let gone: Vec<PathBuf> = jail.hosts().filter(lost).cloned().collect();
    // (A channel's whole folder where nothing of it is reached any more, else only what went: an archived channel's
    // repository it reads stays bound.)
    let mut taken: Vec<PathBuf> = Vec::new();
    for host in &gone {
        let folder = channels.iter().find_map(|root| Some(root.join(host.strip_prefix(root).ok()?.components().next()?)));
        let whole = folder.filter(|folder| !works.iter().any(|reached| reached.starts_with(folder)));
        let one = whole.unwrap_or_else(|| host.clone());
        if !taken.contains(&one) {
            taken.push(one);
        }
    }
    if !gone.is_empty() {
        tracing::info!("Agent {agent}'s kept jobs' jail bound channels it no longer works in: taken out ({})", gone.len());
    }
    (jail.without(&gone), taken, known)
}

/// Takes what the agent `agent`'s containers still show of the channels it no longer works in (`folders`, see
/// `kept_jail_now`) away from them as its session is taken back after a restart, as a narrowing does live: a crash
/// between the change and its withdraw, or a withdraw that failed, may have left it there. A container it cannot be
/// taken from goes, never left with it: its session stopped (made anew without it when it is next asked), its jobs
/// stopped (see `agent_jobs::withdraw_from_jobs`).
async fn take_away_kept(agent: Id, folders: &[PathBuf]) {
    if folders.is_empty() {
        return;
    }
    let problem = match resident::container_of(agent) {
        None if !resident::is_live(agent) => None,
        None => Some("its process is not held".to_owned()),
        Some(root) => crate::withdraw::withdraw(root, folders.to_vec()).await.err(),
    };
    if let Some(problem) = problem {
        tracing::error!("Agent {agent}'s session is stopped: a channel taken from it stays in its container ({problem})");
        resident::stop(agent);
    }
    let why = "a channel taken from you could not be taken from the job's container as Polybius restarted";
    crate::agent_jobs::withdraw_from_jobs(agent, folders, why).await;
}

/// What a session kept through a restart was given and had not answered (`kept`), as it is taken back: a scheduled
/// wake-up or a follow-up in a place `out` says the agent no longer works in is a plain note there, lending no one's
/// rights (see `waking_for`, `open_for`); each stays in its place in the queue, which the turns' answers count on.
fn taken_back_asks(kept: &[kept::KeptAsk], out: impl Fn(&Place) -> bool) -> VecDeque<Ask> {
    kept.iter()
        .map(|ask| match ask {
            kept::KeptAsk::Request { message, anchor, place, asker } => {
                Ask::Request { message: *message, anchor: anchor.clone(), place: *place, asker: *asker }
            }
            kept::KeptAsk::Note { place, .. } if out(place) => Ask::Note { place: *place },
            kept::KeptAsk::Note { place, head: Some(head), .. } => Ask::WakeUp { place: *place, head: *head },
            kept::KeptAsk::Note { place, follows: Some(follows), .. } => {
                Ask::FollowUp { place: *place, asker: follows.asker, request: follows.request }
            }
            kept::KeptAsk::Note { place, .. } => Ask::Note { place: *place },
            kept::KeptAsk::LastCall => Ask::LastCall,
        })
        .collect()
}

/// A session's own task, and what it keeps to answer and bring the changes in. (Whom it works for is its handle's, see
/// `Handle::asker`.)
struct Task {
    state: AppState,
    me: User,
    /// The harness this session process runs through (for error notices).
    harness: crate::harness::Kind,
    /// The conversation its process began in (`at`'s).
    channel: Channel,
    /// The conversations of the places it is asked in, as it learnt them.
    channels: HashMap<Id, Channel>,
    /// The agent, and the place its process began in.
    at: Seat,
    copies: Vec<Copy>,
    /// Something could not come in: its copies are kept, for the next session there to keep it on a branch.
    kept: bool,
    /// The server restarts: it was stopped for that, and what it was asked runs again after the restart.
    restarting: bool,
    /// The copies whose commits went onto a branch of their own while it was at work, to go back to the main branch
    /// once it is idle.
    marked: std::collections::HashSet<Id>,
    /// Its workspace tools, open while it lives.
    tools: Option<crate::agent_tools::Tools>,
    /// It speaks only through its tools: its final text is never posted (see `speaking`).
    speaks: bool,
    handle: Arc<Handle>,
    /// The subagents its work runs, as last kept (see `under_way`), while it is kept under way.
    subagents: Option<Vec<crate::under_way::Subagent>>,
    /// The places its work is kept under way in (see `keep_under_way`).
    under_way_in: std::collections::HashSet<Place>,
    /// It was taken back after a restart (see `adopt`): its session began long before.
    adopted: bool,
    /// Its folder of sockets (see `Layout::session_sockets`): where its keeper listens, if one holds it.
    sockets: PathBuf,
    /// Its own copies, held until it has finished with them (see `OWN_COPIES`): let go as it ends.
    own_copies: Option<tokio::sync::OwnedMutexGuard<()>>,
}

/// What wakes a session's task.
enum Wake {
    Noted(Note),
    /// Someone stopped the work in a place: where, and who.
    Stopped(Place, String),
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
        // The pieces of work it shows, one in each place it works on now.
        let mut jobs: HashMap<Place, Job> = HashMap::new();
        let mut began = self.adopted;
        // Let go for a restart (see `release_all`).
        let mut released = false;
        // (Kept from its start, for a server back from a crash to take it again.)
        self.keep_record().await;
        // Who stopped it, and its last step then.
        let mut stopped: Option<(String, String)> = None;
        loop {
            let stopping = async {
                if stopped.is_some() || jobs.is_empty() {
                    return std::future::pending().await;
                }
                let each = jobs.iter().map(|(place, job)| Box::pin(async move { (*place, job.stopped().await) }));
                futures_util::future::select_all(each).await.0
            };
            let wake = tokio::select! {
                Some(note) = notes.recv() => Wake::Noted(note),
                (place, who) = stopping => Wake::Stopped(place, who),
                happening = happenings.recv() => Wake::Happened(happening.map(|(_, h)| h)),
            };
            // (What is kept for a restart changes with its turns, the messages taken and its background tasks.)
            let keeps = matches!(
                wake,
                Wake::Noted(Note::Job(_) | Note::LetGo { .. })
                    | Wake::Happened(Some(
                        Happening::Turn | Happening::Taken | Happening::Result { .. } | Happening::Background { .. }
                    ))
            );
            match wake {
                Wake::Noted(Note::Job(new)) => {
                    // A job shows the session at work in its place already, or its turn is over: the new one ends here.
                    let (new, channel) = *new;
                    let place = new.place();
                    self.channels.insert(channel.id, channel);
                    if new.left() {
                        jobs.entry(place).or_insert(new);
                        self.leave(place.0, &mut jobs).await;
                    } else if !jobs.contains_key(&place) && !self.handle.shared().idle() {
                        jobs.insert(place, new);
                    } else if !jobs.contains_key(&place) {
                        self.thinking_in(place, false);
                    }
                }
                Wake::Noted(Note::Settle) => {}
                Wake::Noted(Note::BackIn { channel }) => self.back_in(channel).await,
                Wake::Noted(Note::LetGo { channel, bring, done }) => {
                    // (Taken out of it, what it was given there is dropped, quietly, whether or not it was at work
                    // there: see `leave`.)
                    if taken_out_of(&self.state, self.me.id, channel).await == Some(true) {
                        self.leave(channel, &mut jobs).await;
                    }
                    self.let_go(channel, bring).await;
                    let _ = done.send(());
                }
                Wake::Noted(Note::Withdraw { channel, done }) => {
                    // (No one waits for it any more: its caller took it away itself, see `Withdrawn::Busy`.)
                    if !done.is_closed() {
                        self.withdraw(&channel).await;
                    }
                    let _ = done.send(());
                }
                Wake::Noted(Note::Restart) => {
                    self.restarting = true;
                    resident::stop(self.at.agent);
                }
                Wake::Stopped(place, who) => {
                    let last = jobs.get(&place).map(Job::last_step).unwrap_or_default();
                    // Taken out of the channel: only what belongs there ends, quietly, never the session.
                    // Else its work elsewhere goes on: only what was asked there is dropped, and the session told so.
                    // With nothing open elsewhere, the session itself stops (its conversation is kept).
                    if jobs.get(&place).is_some_and(Job::left) || self.handle.has_left(place.0) {
                        self.leave(place.0, &mut jobs).await;
                    } else if self.open_elsewhere(place) {
                        jobs.remove(&place);
                        self.stop_in(place, &who, &last).await;
                    } else {
                        stopped = Some((who, last));
                        resident::stop(self.at.agent);
                    }
                }
                Wake::Happened(Some(Happening::Turn)) => {
                    began = true;
                    self.handle.shared().running = true;
                    self.busy(&mut jobs);
                }
                Wake::Happened(Some(Happening::Taken)) => {
                    let mut shared = self.handle.shared();
                    shared.pending = shared.pending.saturating_sub(1);
                    shared.taken = (shared.taken + 1).min(shared.asks.len());
                }
                // (A subagent's steps come while its task runs, after the turn that started it.)
                Wake::Happened(Some(Happening::Step(step))) => {
                    if let Some(job) = self.busy(&mut jobs) {
                        job.step(&step);
                    }
                }
                Wake::Happened(Some(Happening::Background { running })) => {
                    // (A task left running keeps the session at work: it holds its slot.)
                    self.handle.shared().background = running;
                    if running {
                        self.busy(&mut jobs);
                    }
                }
                Wake::Happened(Some(Happening::Result { text, is_error })) => {
                    if began {
                        self.answered(&mut jobs, text, is_error, stopped.is_some()).await;
                    } else if is_error && !text.is_empty() {
                        self.handle.shared().failed_before_begin = Some(text);
                    }
                }
                // Let go for a restart, its keeper holding it on: kept for the server back from it (see `adopt`).
                Wake::Happened(Some(Happening::Closed { why: Some(Why::Released) })) => {
                    self.keep_record().await;
                    released = true;
                    break;
                }
                Wake::Happened(Some(Happening::Closed { why })) => {
                    if began {
                        self.closed(why, stopped.take()).await;
                    }
                    kept::forget(&self.state.db, self.me.id).await;
                    break;
                }
                // Near its limit, or at it, a session at work is told so (Polybius's own word, as a restart's).
                Wake::Happened(Some(Happening::Nearing { ends_at })) => {
                    let (place, _) = self.handle.focus();
                    tell(Seat::new(place, self.me.id), &nearing_note(ends_at), Ask::Note { place }).await;
                }
                Wake::Happened(Some(Happening::Reached)) => {
                    let (place, _) = self.handle.focus();
                    tell(Seat::new(place, self.me.id), REACHED_NOTE, Ask::Note { place }).await;
                }
                // Its context, measured (see `context`).
                Wake::Happened(Some(Happening::Context { tokens })) => crate::context::measured(self.me.id, tokens),
                Wake::Happened(Some(Happening::Window { tokens })) => crate::context::reported(self.me.id, tokens),
                // Its harness compacted its context (its step said so meanwhile): counted, logged where it worked last,
                // and measured anew (see `context::compacted`).
                Wake::Happened(Some(Happening::Compacted { trigger, before_tokens })) => {
                    let (place, _) = self.handle.focus();
                    crate::context::compacted(&self.state, self.me.id, Some(place), &trigger, before_tokens).await;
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
            self.keep_under_way(&jobs).await;
            self.settle(&mut jobs).await;
            if keeps {
                self.keep_record().await;
            }
        }
        // Let go for a restart: nothing of it ends (its keeper holds it on, its copies and work stay as they are).
        if released {
            self.handle.shared().slot = None;
            for (place, _) in jobs.drain() {
                self.thinking_in(place, false);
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
        // The session is gone: its slot goes back, its job ends and its inbox is emptied. (What it
        // was asked and did not answer stays kept: a session that never began leaves it to the work done instead.)
        {
            let mut shared = self.handle.shared();
            shared.slot = None;
            shared.pending = 0;
            shared.running = false;
            shared.background = false;
            shared.asks.clear();
            shared.taken = 0;
            shared.dropped.clear();
        }
        for (place, _) in jobs.drain() {
            self.thinking_in(place, false);
        }
        self.empty_inbox();
        // Its lanes in its own copies are kept for its next session (see `lanes`), then its own copies go, once all they
        // held came in (removed inside a container: a link in them is never followed).
        let mut lanes_kept = true;
        if !self.kept {
            for copy in self.copies.iter().filter(|c| c.own.is_some()) {
                if let Err(problem) = super::lanes::keep(&self.state, &self.me, copy).await {
                    tracing::warn!("The agent's lanes in channel {} could not be kept: {problem}", copy.channel.id);
                    lanes_kept = false;
                }
            }
        }
        // (Not while a job it started still runs: its container shows them, and removing them would pull its folder
        // from under it. The next session here takes them up as they are, and the last to close removes them.)
        let job_runs = crate::agent_jobs::runs_from(self.at.agent, self.at.place);
        if job_runs && !self.kept {
            tracing::info!("The agent's own copies in channel {} stay: a job of its still runs there", self.at.place.0);
        }
        // (Nor when its lanes could not be kept: they stay in its copies, for the next session here to take up.)
        if !lanes_kept {
            tracing::warn!("The agent's own copies in channel {} stay: their lanes could not be kept", self.at.place.0);
        }
        if !self.kept && !job_runs && lanes_kept {
            remove_own_copies(&self.state, self.at.place).await;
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

    /// The job that shows the session at work in the place of the request it works on now, begun if none does there (a
    /// turn it began by itself), its place among the agents at work held: a turn that runs holds one, taken at once for
    /// a turn it began by itself (`places::take_now`: work under way is never kept waiting). None where nothing of it
    /// shows: a place whose work someone stopped, or a channel the agent was taken out of (see `Shared::out`).
    fn busy<'a>(&mut self, jobs: &'a mut HashMap<Place, Job>) -> Option<&'a Job> {
        let (place, channel) = self.handle.focus();
        {
            let mut shared = self.handle.shared();
            if shared.slot.is_none() {
                shared.slot = Some(crate::places::take_now());
                placed(self.at.agent);
            }
            if shared.out(&place) {
                return None;
            }
        }
        self.channels.insert(channel.id, channel.clone());
        let asker = self.asker_in(place);
        let job = jobs.entry(place).or_insert_with(|| {
            thinking(&self.state, &channel, &self.me, Seat::new(place, self.me.id), true);
            Job::begin(&self.state, &channel, place, self.me.id, asker)
        });
        job.started();
        Some(job)
    }

    /// Whose request in `place` it works on: the first one open there, else whoever it works for now.
    fn asker_in(&self, place: Place) -> Id {
        let open = self.handle.shared().asks.iter().find(|ask| ask.place() == Some(place)).and_then(Ask::asker);
        open.unwrap_or_else(|| self.handle.asker().id)
    }

    /// Whether requests of other places than `place` are open in it.
    fn open_elsewhere(&self, place: Place) -> bool {
        let shared = self.handle.shared();
        shared.asks.iter().any(|ask| matches!(ask, Ask::Request { place: there, .. } if *there != place))
    }

    /// Someone (`who`) stopped its work in `place` while it works on requests elsewhere: what was asked there is
    /// dropped (answered as stopped, never run again), and the session is told, into its turn, to leave it and go on
    /// with the rest. (Its process lives on: its other requests are not stopped.)
    async fn stop_in(&mut self, place: Place, who: &str, step: &str) {
        let requests: Vec<Id> = {
            let mut shared = self.handle.shared();
            shared.dropped.insert(place);
            shared
                .asks
                .iter()
                .filter_map(|ask| match ask {
                    Ask::Request { message, place: there, .. } if *there == place => Some(*message),
                    _ => None,
                })
                .collect()
        };
        crate::pending::answered(&self.state.db, self.me.id, &requests).await;
        self.thinking_in(place, false);
        let name = self.me.display_name.clone();
        self.post_in(place, None, Ending::notice(crate::ended::stopped(who, &name, step), &[])).await;
        let named = match self.channel_of(place).await {
            Some(channel) => crate::agent_tools::place_name(&self.state, &channel, self.me.id).await,
            None => None,
        };
        let there = named.unwrap_or_else(|| format!("#{}", place.0));
        let thread = place.1.map(|t| format!(", thread {t}")).unwrap_or_default();
        let note = format!(
            "{who} stopped your work on the request(s) in {there}{thread}: drop that work, and carry on with your other \
             requests."
        );
        tracing::info!("{who} stopped {}'s work in channel {}: its other requests go on", self.me.username, place.0);
        if !slip(Seat::new(place, self.me.id), &note).await {
            keep_waiting(self.at, vec![note]);
        }
    }

    /// The agent was taken out of the channel `channel_id` (see `work::agent_left_channel`, which forgot what it was asked
    /// there): what it was given there is dropped (never answered there), its pieces of work there end quietly, and the
    /// session is told once, into its turn, to leave that work and carry on with the rest. Nothing is posted there, and
    /// the session goes on: its work elsewhere, its background tasks included, is never cut for it.
    async fn leave(&mut self, channel_id: Id, jobs: &mut HashMap<Place, Job>) {
        let mut places: Vec<Place> = jobs.keys().copied().filter(|place| place.0 == channel_id).collect();
        let new = {
            let mut shared = self.handle.shared();
            // (From now on nothing of its is said or shown there, whatever it is told of there: see `Shared::left`.)
            shared.left.insert(channel_id);
            places.extend(shared.asks.iter().filter_map(Ask::place).filter(|place| place.0 == channel_id));
            let mut once = std::collections::HashSet::new();
            places.retain(|place| once.insert(*place));
            let new = places.iter().any(|place| !shared.dropped.contains(place));
            shared.dropped.extend(places.iter().copied());
            new
        };
        for place in &places {
            jobs.remove(place);
            self.thinking_in(*place, false);
        }
        self.refocus(channel_id).await;
        if !new {
            return;
        }
        let there = match self.channel_of((channel_id, None)).await {
            Some(channel) => crate::agent_tools::named_place(&channel),
            None => format!("channel {channel_id}"),
        };
        let note = format!(
            "You were taken out of {there}: what you were asked there is dropped, and nothing of yours is posted there \
             any more. Drop that work, and carry on with the rest (your work elsewhere goes on)."
        );
        tracing::info!("{} was taken out of channel {channel_id}: its work there is dropped, the rest goes on", self.me.username);
        // (Told where its process began, never in the channel it left.)
        if !slip(self.at, &note).await {
            keep_waiting(self.at, vec![note]);
        }
    }

    /// Moves what it works on now out of the channel `channel_id` it was taken out of (see `leave`): to the first request
    /// or follow-up still open elsewhere, for its person, else to the place its process began in, for no one but the
    /// agent itself (whoever asked in the channel it left lends nothing at home: not their rights, nor their name on
    /// what comes in or carries on there); that one out too, it stays, but nothing of it shows or is said there (see
    /// `busy`, `answered`). Its tools follow.
    async fn refocus(&mut self, channel_id: Id) {
        if self.handle.focus().0.0 != channel_id {
            return;
        }
        let (next, home_out) = {
            let shared = self.handle.shared();
            let next = shared.asks.iter().find_map(|ask| match ask {
                Ask::Request { message, place, asker, .. } if !shared.out(place) => Some((*place, Some(*asker), Some(*message))),
                Ask::FollowUp { place, asker, .. } if !shared.out(place) => Some((*place, Some(*asker), None)),
                _ => None,
            });
            (next, shared.out(&self.at.place))
        };
        let (place, asker, request) = match next {
            Some(next) => next,
            None if !home_out => (self.at.place, None, None),
            None => return,
        };
        let Some(channel) = self.channel_of(place).await else { return };
        let asker = match asker {
            Some(id) => crate::auth::user_by_id(&self.state.db, id).await.ok().flatten(),
            None => None,
        };
        let asker = asker.unwrap_or_else(|| self.me.clone());
        self.handle.works_for(Seat::new(place, self.me.id), &channel, &asker, request);
    }

    /// Lets go of its copy of the channel `channel_id`, no longer the agent's (archived or deleted, or the agent taken
    /// out of it; see `let_go`): what it holds there comes in first when asked (`bring`; onto a branch of its own for a
    /// channel it was taken out of, see `landing_in`), then the copy is no longer its, and its container is made anew
    /// once it is idle. Nothing is posted: its requests there were stopped. When whether the channel is still the agent's
    /// cannot be told (see `Membership::Unknown`), it keeps its copy, all it holds with it, and looks again `LOOK_AGAIN`
    /// later.
    async fn let_go(&mut self, channel_id: Id, bring: bool) {
        // (With no copy of it, added back meanwhile all the same: what it is given there is said there again.)
        let Some(index) = self.copies.iter().position(|c| c.channel.id == channel_id) else {
            return self.back_in(channel_id).await;
        };
        match membership(&self.state, self.me.id, channel_id).await {
            // (Added back meanwhile, the agent works there again: its copy stays.)
            Membership::Member => {
                tracing::info!("{} works in channel {channel_id} again: its session keeps its copy", self.me.username);
                self.handle.back_in(channel_id);
                return;
            }
            Membership::Unknown => return self.let_go_later(channel_id, bring),
            Membership::Out => {}
        }
        // (What its containers showed of it was taken away already, see `withdraw`: the jobs it starts from now on never
        // have it either: narrowed in one step, never undoing a narrowing from elsewhere meanwhile.)
        if let Some(tools) = &self.tools {
            tools.calls().narrow_jail(&crate::withdraw::of_channel(&self.state.layout, &self.copies[index].channel));
        }
        let marked = self.marked.contains(&channel_id);
        let commits = if marked { Landing::Branch("stopped") } else { Landing::Main };
        let commits = match bring && self.copies[index].writable {
            true => match landing_in(&self.state, self.me.id, &self.copies[index], commits).await {
                Some(commits) => Some(commits),
                None => return self.let_go_later(channel_id, bring),
            },
            false => None,
        };
        let mut copy = self.copies.remove(index);
        self.marked.remove(&channel_id);
        if let Some(commits) = commits {
            copy.askers = self.handle.askers();
            for (landing, leftovers) in [(commits, false), (Landing::Branch("stopped"), true)] {
                if let Err(problem) = bring_in_as(&self.state, &copy, &self.me, None, landing, leftovers).await {
                    tracing::warn!("{}'s work in channel {channel_id} could not come in as it left it: {problem}", self.me.username);
                }
            }
            if let Err(problem) = super::lanes::keep(&self.state, &self.me, &copy).await {
                tracing::warn!("{}'s lanes in channel {channel_id} could not be kept: {problem}", self.me.username);
            }
        }
        tracing::info!("{}'s session let go of its copy of channel {channel_id}, no longer its", self.me.username);
        resident::renew_when_idle(self.at.agent);
    }

    /// Takes what the agent's containers show of `channel`, which it was taken out of, away from them at once (its
    /// session's and its jobs', see `work::withdraw_channel`), and keeps the jobs it starts from now on from having it,
    /// in order with what brings it back (`back_in`, `let_go`): its membership read just before, added back meanwhile,
    /// nothing is taken. Whether it works there not known (its records could not be read), it is taken all the same:
    /// what is not known to be its is never left in its reach. Known to be in it again while it was taken away (its
    /// membership read again after), its jobs have it again, and its container is made anew showing it once it is
    /// idle.
    async fn withdraw(&self, channel: &Channel) {
        if membership(&self.state, self.me.id, channel.id).await == Membership::Member {
            return;
        }
        let folders = crate::withdraw::of_channel(&self.state.layout, channel);
        let narrowed = self.tools.as_ref().and_then(|tools| tools.calls().narrow_jail(&folders));
        super::withdraw_channel(&self.state, self.me.id, channel, &folders).await;
        if membership(&self.state, self.me.id, channel.id).await == Membership::Member {
            tracing::info!(
                "{} works in channel {} again, added back while it was taken away: its container is made anew once idle",
                self.me.username,
                channel.id
            );
            // (Unless what runs its jobs changed since, another channel taken from it meanwhile: then as it is.)
            if let (Some(tools), Some(narrowed)) = (&self.tools, narrowed) {
                tools.calls().restore_jail(narrowed);
            }
            resident::renew_when_idle(self.at.agent);
        }
    }

    /// Whether the agent works again in the channel `channel_id` it was taken out of (see `Shared::left`), its
    /// membership read now, in order with `leave`: added back, what it is given there is said there again.
    async fn back_in(&self, channel_id: Id) {
        if self.handle.has_left(channel_id) && works_in(&self.state, self.me.id, channel_id).await {
            self.handle.back_in(channel_id);
        }
    }

    /// Has the session look again, `LOOK_AGAIN` from now, whether to let go of its copy of the channel `channel_id` (see
    /// `let_go`); it keeps it meanwhile. (Its task ended by then, its copy came in as it closed: see `bring_in_for`.)
    fn let_go_later(&self, channel_id: Id, bring: bool) {
        tracing::warn!("{} keeps its copy of channel {channel_id} for now, and looks again in {LOOK_AGAIN:?}", self.me.username);
        let notes = self.handle.notes.clone();
        tokio::spawn(async move {
            tokio::time::sleep(LOOK_AGAIN).await;
            let (done, _) = tokio::sync::oneshot::channel();
            let _ = notes.send(Note::LetGo { channel: channel_id, bring, done });
        });
    }

    /// The conversation of `place`, as it knows it or as the database has it.
    async fn channel_of(&mut self, place: Place) -> Option<Channel> {
        if let Some(channel) = self.channels.get(&place.0) {
            return Some(channel.clone());
        }
        let channel = crate::chat::channel_by_id(&self.state.db, place.0).await.ok().flatten()?;
        self.channels.insert(channel.id, channel.clone());
        Some(channel)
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
                    Ask::Request { message, anchor, place, asker } => {
                        kept::KeptAsk::Request { message: *message, anchor: anchor.clone(), place: *place, asker: *asker }
                    }
                    // (A wake-up or a follow-up kept with whom it is for: taken back after a restart, its turn acts
                    // for them as it would have.)
                    Ask::Note { place } => kept::KeptAsk::Note { place: *place, head: None, follows: None },
                    Ask::WakeUp { place, head } => kept::KeptAsk::Note { place: *place, head: Some(*head), follows: None },
                    Ask::FollowUp { place, asker, request } => kept::KeptAsk::Note {
                        place: *place,
                        head: None,
                        follows: Some(kept::KeptFollowUp { asker: *asker, request: *request }),
                    },
                    Ask::LastCall => kept::KeptAsk::LastCall,
                })
                .collect();
            (asks, shared.taken, (shared.pending, shared.running, shared.background))
        };
        // (Each with when their request was last open in it, as it counts them: see `Shared::asked`.)
        let people = self.handle.asked();
        let (now, place) = {
            let people = self.handle.people();
            (people.now.id, people.place)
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
            harness: Some(self.harness.id().to_owned()),
            socket: self.sockets.join(crate::keeper::SOCKET),
            people,
            now,
            place,
            home: self.at.place,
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
                fingerprint: Some(tools.fingerprint()),
            }),
            under_way: !self.under_way_in.is_empty(),
            under_way_in: self.under_way_in.iter().copied().collect(),
            subagents: crate::subagents::snapshot(self.at.agent),
        })
    }

    /// Keeps what a server back from a restart needs to take it again, if its keeper holds it (see `kept`).
    async fn keep_record(&self) {
        if let Some(record) = self.record() {
            kept::keep(&self.state.db, self.me.id, &record).await;
        }
    }

    /// Keeps its work under way in each place it is at work in (`jobs`), with the subagents it runs as they change (see
    /// `under_way`): whatever stops the server, it is carried on there, told what was cut off. (It ends in `settle`.)
    async fn keep_under_way(&mut self, jobs: &HashMap<Place, Job>) {
        if jobs.is_empty() {
            return;
        }
        let now = crate::under_way::running_in(self.at.agent);
        let new: Vec<Place> = jobs.keys().copied().filter(|place| !self.under_way_in.contains(place)).collect();
        for place in new {
            let asker = self.asker_in(place);
            crate::under_way::begin(&self.state.db, self.me.id, place, asker).await;
            crate::under_way::subagents(&self.state.db, self.me.id, place, &now).await;
            self.under_way_in.insert(place);
        }
        if self.subagents.as_ref() != Some(&now) {
            for place in &self.under_way_in {
                crate::under_way::subagents(&self.state.db, self.me.id, *place, &now).await;
            }
            self.subagents = Some(now);
        }
    }

    /// Its work under way ends in every place it was kept in.
    async fn end_under_way(&mut self) {
        for place in std::mem::take(&mut self.under_way_in) {
            crate::under_way::end(&self.state.db, self.me.id, place).await;
        }
        self.subagents = None;
    }

    /// A turn's end: the changes come in, then Polybius says what went wrong, if anything, and where its changes went
    /// (see `ended`), in each place whose requests it took (where it works now, for a turn it began by itself): the
    /// changes where the first of them asked, a failure in each. The agent speaks through its tools: its final text is
    /// posted to no one, and if it wrote some, its next input says so (see `speaking`); nothing is sent for it now.
    /// (Without its tools, its final text is its answer, posted where the first request asked unless it sent it itself.)
    async fn answered(&mut self, jobs: &mut HashMap<Place, Job>, text: String, is_error: bool, stopped: bool) {
        let (pending, background, answered, (dropped, left)) = {
            let mut shared = self.handle.shared();
            let out = (shared.dropped.clone(), shared.left.clone());
            let answered = shared.answer();
            (shared.pending, shared.background, answered, out)
        };
        let (focus, _) = self.handle.focus();
        if let Some(job) = jobs.get(&focus) {
            job.step("Bringing the changes in");
        }
        // What was left uncommitted comes in only when nothing is at work: a turn still asked for, or a background
        // task, may still be writing it. Until then only the commits come in. Nor while a message is being sent in
        // (its turn would begin on what is brought in, or put back): the agent is held meanwhile, if it is free.
        // (Nor if the session's next turn has begun already: its lines are read before they come here.)
        let lock = place_lock(self.at);
        let held = if pending == 0 && !background { lock.try_lock().ok() } else { None };
        let leftovers = held.is_some() && self.handle.shared().idle() && !resident::at_work(self.at.agent);
        let landing = if is_error { Landing::Branch("stopped") } else { Landing::Main };
        let changes = self.bring_in(landing, leftovers, answered.askers.len() > 1).await;
        drop(held);
        // The places it answers in: where its requests asked, else where it works, else where its process began; never
        // where someone stopped them meanwhile, nor in a channel it was taken out of (then nowhere at all).
        let out = |place: &Place| out_of(&dropped, &left, place);
        let all: Vec<Place> = answered.places.iter().map(|here| here.place).collect();
        let (mut places, gone): (Vec<Here>, Vec<Here>) = answered.places.into_iter().partition(|here| !out(&here.place));
        let fallback = [focus, self.at.place].into_iter().find(|place| !out(place));
        // (A turn whose places are all out says nothing, but what came in, where it works or where its process began.)
        let only_changes = places.is_empty() && !all.is_empty();
        if places.is_empty()
            && (!only_changes || !changes.is_empty())
            && let Some(place) = fallback
        {
            places.push(Here { place, anchor: None, requests: Vec::new() });
        }
        let first = places.iter().position(|here| !here.requests.is_empty()).unwrap_or(0);
        let first_place = places.get(first).map(|here| here.place);
        if let Some(place) = first_place {
            self.offer(place).await;
        }
        // An update it asked for once its turn ended starts now, from what just came in (see `updates::after_turn`);
        // if it cannot, the session is woken to hear why.
        for here in &places {
            let at = Seat::new(here.place, self.me.id);
            if crate::updates::after_turn_pending(at) {
                let state = self.state.clone();
                tokio::spawn(async move { crate::updates::start_after_turn(&state, at, is_error || stopped).await });
            }
        }
        // A turn that did not fit its model's window even compacted: the heads see it in the error log (the session goes
        // on, its harness compacting it; what keeps failing is theirs to look at).
        if is_error && !stopped && crate::context::overflowed(&text) {
            tracing::error!(
                "{}'s session could not fit a turn in its model's window, even compacted (in channel {})",
                self.me.username,
                first_place.unwrap_or(focus).0
            );
        }
        crate::jobs::ended(first_place.or(fallback).unwrap_or(self.at.place), self.me.id, is_error && !stopped);
        // (Its own answer, sent through its draft, is not posted again; a failure is said, by Polybius, in each place.)
        let wrote = self.rested();
        let (answer, failure) = if is_error {
            let said = if text.is_empty() { "unknown".to_owned() } else { text };
            (
                String::new(),
                Some(words("{harness} answered with an error: {said}").with("harness", self.harness.name()).with("said", said)),
            )
        } else if self.speaks {
            if !stopped {
                crate::speaking::turn_ended(self.at.agent, &text);
                self.tell_of_draft_left();
            }
            (String::new(), None)
        } else {
            (text, None)
        };
        // (A scheduled wake-up's turn that took no one's message and ended with nothing left running closes its session
        // now, rather than leave it idle: the next wake-up goes on from it. One that left subagents or background tasks
        // running keeps it, so they live on.)
        let requests = places.iter().any(|here| !here.requests.is_empty());
        let nothing_left = !requests && !is_error && pending == 0 && !background;
        // (Each place's asked once: taken for every one, those it says nothing in too.)
        let asked: Vec<Place> = all.into_iter().chain(places.iter().map(|here| here.place)).collect();
        let quiet_close = asked.into_iter().filter(|place| take_quiet_close(Seat::new(*place, self.me.id))).count() > 0;
        if quiet_close && nothing_left {
            tracing::info!("{}'s wake-up ended with nothing running: its session closes", self.me.username);
            tokio::spawn(resident::retire(self.at.agent));
        }
        for (n, here) in places.iter().enumerate() {
            let changes: &[Words] = if n == first { &changes } else { &[] };
            let notice = failure
                .clone()
                .map(|problem| crate::ended::failed_for(&self.me.display_name, problem, !changes.is_empty()));
            // (A turn that answers no one's request there, only a note of Polybius's or begun by itself, and says only
            // quiet, posts nothing; the agent's own answer goes where the first request asked.)
            let answer = if n == first { answer.clone() } else { String::new() };
            let quiet = here.requests.is_empty() && !answered.last_call && crate::agents::quiet(&answer);
            let answer = if quiet { String::new() } else { answer };
            let sent_here = wrote.contains(&here.place) && !is_error;
            let ending = match only_changes {
                true => Ending::of(String::new(), false, None, changes),
                false => Ending::of(answer, sent_here, notice, changes),
            };
            self.post_in(here.place, here.anchor.clone(), ending).await;
        }
        self.forget(&places, answered.last_call).await;
        self.forget_out(&gone, &left).await;
        // Each place answered whose requests are all answered shows the agent at work there no more (where it works now
        // goes on showing it while it works).
        let open: Vec<Place> = self.handle.shared().asks.iter().filter_map(Ask::place).collect();
        for here in &places {
            if here.place != focus && !open.contains(&here.place) && jobs.remove(&here.place).is_some() {
                self.thinking_in(here.place, false);
            }
        }
        if (pending > 0 || background)
            && let Some(job) = jobs.get(&focus)
        {
            job.step(if pending > 0 { "Working on the next message" } else { "Waiting for its background tasks" });
        }
        // Idle past its agent's mark, its harness is asked to compact its context now, while nobody waits on it (see
        // `context::idle_compaction`): each turn would read it all again.
        let idle = pending == 0 && !background && crate::subagents::at_work_of(self.me.id) == 0;
        if idle && !is_error && !stopped {
            self.compact_if_due().await;
        }
    }

    /// Asks the session to compact its context, if its harness is one Polybius asks and its context was measured past
    /// its agent's mark (see `context::idle_compaction`): as a turn of Polybius's own that answers nothing, and only if
    /// nothing is being sent in meanwhile.
    async fn compact_if_due(&self) {
        let mark = crate::context::mark(&self.state, self.me.id).await;
        let lock = place_lock(self.at);
        let Ok(_held) = lock.try_lock() else { return };
        let Some(command) = crate::context::idle_compaction(self.me.id, mark) else { return };
        let (place, _) = self.handle.focus();
        self.handle.shared().pending += 1;
        match self.handle.send_asked(Ask::Note { place }, |queued| resident::compact(queued, self.me.id, &command)).await {
            Ok(()) => tracing::info!("{}'s session is idle past its mark: it is asked to compact", self.me.username),
            Err(problem) => {
                if problem != Refused::Busy {
                    tracing::warn!("{}'s session could not be asked to compact: {problem}", self.me.username);
                }
                crate::context::unasked(self.me.id);
                let mut shared = self.handle.shared();
                shared.pending = shared.pending.saturating_sub(1);
            }
        }
    }

    /// The session's end, after it began: what it left comes in, and Polybius says why it ended in each place it was at
    /// work for (see `ended`). Stopped for a restart, its commits come onto the main branch and what it left uncommitted
    /// onto a branch of its own, and what it was asked runs again after the restart.
    async fn closed(&mut self, why: Option<Why>, stopped: Option<(String, String)>) {
        // (Where it sent a message in its last turn, and the subagents it ran, as it ended.)
        let wrote = self.rested();
        let subagents = crate::under_way::running_in(self.at.agent);
        let (working, answered, (dropped, left)) = {
            // (Once no write is under way: one that failed, or was cut off as the session ended, has left the queue,
            // and is not answered here, see `Handle::send_asked`.)
            let _written = self.handle.sending.lock().await;
            let mut shared = self.handle.shared();
            let out = (shared.dropped.clone(), shared.left.clone());
            (!shared.idle(), shared.answer_all(), out)
        };
        let (focus, _) = self.handle.focus();
        // (Where its requests asked, else where it works, else where its process began: never where someone stopped them,
        // nor in a channel it was taken out of, as in `answered`.)
        let out = |place: &Place| out_of(&dropped, &left, place);
        let fallback = [focus, self.at.place].into_iter().find(|place| !out(place));
        let asked_somewhere = !answered.places.is_empty();
        let (mut places, gone): (Vec<Here>, Vec<Here>) = answered.places.into_iter().partition(|here| !out(&here.place));
        // (Its places all out, it says nothing, but what came in: see below.)
        let only_changes = places.is_empty() && asked_somewhere;
        if places.is_empty()
            && !only_changes
            && let Some(place) = fallback
        {
            places.push(Here { place, anchor: None, requests: Vec::new() });
        }
        let first = places.iter().position(|here| !here.requests.is_empty()).unwrap_or(0);
        let first_place = places.get(first).map(|here| here.place);
        let restarting = self.restarting && stopped.is_none();
        // Ended on its own while at work (its harness stopped, nothing asking it to), or by Polybius as it stopped
        // reading its input (`cut`, see `Refused::Cut`: the message cut off was not given, and goes to the next process
        // as any not given does): its work is carried on in a new process, as after a restart; once in a while at most,
        // so a harness that keeps stopping is not started again and again.
        let cut = matches!(why, Some(Why::Cut));
        let ended = working && stopped.is_none() && !restarting && (why.is_none() || cut);
        let carries_on = ended && carry_on_once(self.at);
        let sent_here = first_place.is_some_and(|place| wrote.contains(&place));
        let name = self.me.display_name.as_str();
        let answer = match (&stopped, working) {
            (Some((who, step)), _) => Some(crate::ended::stopped(who, name, step)),
            (None, true) if restarting => Some(crate::ended::cut_short(name)),
            (None, true) if carries_on && cut => Some(crate::ended::session_cut_carries_on(name)),
            (None, true) if carries_on => Some(crate::ended::session_ended_carries_on(name)),
            (None, true) if cut => Some(crate::ended::session_cut(name)),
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
            self.end_under_way().await;
        }
        let several = answered.askers.len() > 1;
        let changes = if (restarting || carries_on) && answer.is_some() {
            // What it committed in time comes onto the main branch (its work goes on).
            let mut changes = self.bring_in(Landing::Main, false, several).await;
            changes.extend(self.bring_in(Landing::Branch("stopped"), true, several).await);
            changes
        } else {
            // Half-done work never lands on the main branch: it comes in onto a branch of its own.
            let landing = if answer.is_some() { Landing::Branch("stopped") } else { Landing::Main };
            self.bring_in(landing, true, several).await
        };
        if let Some(place) = fallback.filter(|_| only_changes && !changes.is_empty()) {
            self.post_in(place, None, Ending::notice(crate::ended::session_closed(&self.me.display_name), &changes)).await;
        }
        if let Some(place) = first_place {
            self.offer(place).await;
        }
        if answer.is_some() && stopped.is_none() && !restarting && !carries_on {
            crate::jobs::ended(first_place.or(fallback).unwrap_or(self.at.place), self.me.id, true);
        }
        for (n, here) in places.iter().enumerate() {
            let changes: &[Words] = if n == first { &changes } else { &[] };
            match &answer {
                // (Said where it was asked: in each place it had a request open in, or where it worked.)
                Some(answer) if n == first || !here.requests.is_empty() => {
                    self.post_in(here.place, here.anchor.clone(), Ending::notice(answer.clone(), changes)).await;
                }
                None if !changes.is_empty() => {
                    let closed = crate::ended::session_closed(&self.me.display_name);
                    self.post_in(here.place, None, Ending::notice(closed, changes)).await;
                }
                _ => {}
            }
        }
        self.forget(&places, restarting).await;
        self.forget_out(&gone, &left).await;
        // (Carried on where it answered, else where it works or where its process began: never in a channel it left.)
        if carries_on {
            let place = first_place.or(fallback).unwrap_or(self.at.place);
            tracing::warn!("{}'s session ended while at work (in channel {}): it carries on", self.me.username, place.0);
            let asker = self.asker_in(place);
            crate::wakeups::carry_on_ended(&self.state, &self.me, asker, place, sent_here, cut, &subagents);
        }
    }

    /// Forgets the requests an answer posted answers (in `places`); or, when the server restarts (`again`), keeps them to
    /// run again after it, and sets them aside in case it does not.
    async fn forget(&self, places: &[Here], again: bool) {
        let requests: Vec<Id> = places.iter().flat_map(|here| here.requests.iter().copied()).collect();
        if requests.is_empty() {
            return;
        }
        if again {
            crate::pending::set_aside(&requests);
        } else {
            crate::pending::answered(&self.state.db, self.me.id, &requests).await;
        }
    }

    /// Forgets what a turn or the session's end answered in the places nothing of its goes to any more (`gone`, see
    /// `Shared::out`; `left`: the channels it was taken out of): the requests there, never run again (in a channel it
    /// left, with the rest of what was asked of it there; where someone stopped them, as answered), and an update it
    /// asked for there once its turn ended, which no longer starts.
    async fn forget_out(&self, gone: &[Here], left: &std::collections::HashSet<Id>) {
        let mut channels: Vec<Id> = Vec::new();
        let mut stopped: Vec<Id> = Vec::new();
        for here in gone {
            if crate::updates::take_after_turn(Seat::new(here.place, self.me.id)).is_some() {
                tracing::info!("{}'s update asked for in channel {} once its turn ended is dropped", self.me.username, here.place.0);
            }
            match left.contains(&here.place.0) {
                true => add_once(&mut channels, here.place.0),
                false => stopped.extend(here.requests.iter().copied()),
            }
        }
        for channel in channels {
            crate::pending::forget_channel_of(&self.state.db, self.me.id, channel).await;
        }
        if !stopped.is_empty() {
            crate::pending::answered(&self.state.db, self.me.id, &stopped).await;
        }
    }

    /// Once the session is idle (no message waiting, no turn, no background task), its slot goes back to other work,
    /// its jobs end, and its inbox is emptied. Not while the lines it wrote since, read already, say it is at work: a
    /// background task's end comes just before the turn it begins for it, and that turn comes here next.
    async fn settle(&mut self, jobs: &mut HashMap<Place, Job>) {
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
        self.forget(&left.places, false).await;
        for (place, _) in jobs.drain() {
            self.thinking_in(place, false);
        }
        self.end_under_way().await;
        self.empty_inbox();
    }

    /// Empties the session's inbox, unless a message is being sent in (its files are going there).
    fn empty_inbox(&self) {
        let lock = place_lock(self.at);
        if let Ok(_sending) = lock.try_lock()
            && let Err(problem) = crate::inbox::empty(&self.state.layout)
        {
            tracing::warn!("{problem}");
        }
    }

    /// Brings the changes in from every copy it may change: what was left uncommitted too (`leftovers`), or only the
    /// commits. What came onto the main branch is where the next changes start from. What went onto a branch of its
    /// own never reaches the main branch through a later turn: the copy goes back to the main branch, and its next
    /// changes are told from where they started.
    /// What was left uncommitted comes in for the one person whose requests the turn answered (`several`: for more than
    /// one, it is no one's alone, and goes onto a branch of its own, the agent told so: never credited to a guess).
    async fn bring_in(&mut self, landing: Landing, leftovers: bool, several: bool) -> Vec<Words> {
        if leftovers && several {
            let mut changes = self.bring_in_for(landing, false, None).await;
            let aside = self.bring_in_for(Landing::Branch("leftovers"), true, None).await;
            if !aside.is_empty() {
                keep_waiting(
                    self.at,
                    vec![
                        "What you left uncommitted while you worked on several people's requests is on a branch of \
                         its own (`unmerged` names it), for no one's request alone: commit your work yourself, each \
                         with the `Asked-by:` of the person it is for."
                            .to_owned(),
                    ],
                );
            }
            changes.extend(aside);
            return changes;
        }
        let asker = self.handle.asker();
        self.bring_in_for(landing, leftovers, Some(&asker)).await
    }

    /// `bring_in`, what was left uncommitted for `asker` (none: for no one, the agent's own).
    async fn bring_in_for(&mut self, landing: Landing, leftovers: bool, asker: Option<&User>) -> Vec<Words> {
        let mut changes = Vec::new();
        // (Its commits are for any of those whose requests were open in the turns that made them, as their `Asked-by:`
        // lines say: see `Handle::askers`.)
        let askers = self.handle.askers();
        let mut all_in = leftovers;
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
            // (Where it lands cannot be told: it stays in the copy, kept, for the next session there to keep it on a
            // branch, see `kept`.)
            let Some(landing) = landing_in(&self.state, self.me.id, copy, landing).await else {
                tracing::warn!("{}'s work in channel {} stays in its copy for now: where it lands cannot be told", self.me.username, copy.channel.id);
                self.kept = true;
                all_in = false;
                continue;
            };
            match bring_in_as(&self.state, copy, &self.me, asker, landing, leftovers).await {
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
                        changes.extend(super::designs::bring_in(&self.state, copy, &self.me, asker).await);
                    }
                }
                Err(problem) => {
                    tracing::error!("The agent's work in channel {} could not come in: {problem}", copy.channel.id);
                    self.kept = true;
                    all_in = false;
                    changes.push(super::not_in_yet(&self.me, &copy.channel, &problem));
                }
            }
        }
        // (Everything its copies held came in, none left on a branch to go back from: the turns to come make the next.)
        if all_in && self.marked.is_empty() {
            self.handle.shared().brought_in();
        }
        changes
    }

    /// A turn that ended with a draft of the agent's unsent in its place: the session is told so, once for each draft as
    /// it stands (see `speaking`), woken for it if it is idle, else with its next input. The draft is never sent for it.
    fn tell_of_draft_left(&self) {
        let at = Seat::new(self.handle.focus().0, self.me.id);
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
        let (place, channel) = self.handle.focus();
        let asker = self.handle.asker();
        let (state, me) = (self.state.clone(), self.me.clone());
        tokio::spawn(async move {
            // (Once this turn's end has settled.)
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            // As any of Polybius's words: into its turn while it holds its place among the agents at work; idle, it
            // waits for a place, then begins a turn (`told::deliver`), never one past the limit (a draft left unsent is
            // an answer someone waits for: worth a turn of its own). Not told so (the agent's session still starting
            // after the wait, or not reached), it is told with its next input instead.
            let what = "that its draft was left unsent";
            let told = match crate::told::as_agent(&state, &me, what).await {
                Some((own, config)) => {
                    let words = |_: bool| crate::speaking::DRAFT_LEFT.to_owned();
                    // (Sent while it waited for a place: nothing left to tell.)
                    let still = || own.live.drafts(|d| d.body(key).is_some());
                    crate::told::deliver_as_work_while(&own, &config, &me, &asker, &channel, place.1, &words, DRAFT_LEFT_WAIT, what, &still)
                        .await
                }
                None => false,
            };
            if !told {
                crate::speaking::draft_left(at.agent);
            }
        });
    }

    /// A new version of the workspace's instructions it proposed goes to the admin, as asked in `place`.
    async fn offer(&mut self, place: Place) {
        let Some(channel) = self.channel_of(place).await else { return };
        let asker = crate::auth::user_by_id(&self.state.db, self.asker_in(place)).await.ok().flatten();
        let asker = asker.unwrap_or_else(|| self.handle.asker());
        crate::instructions::offer(&self.state, &channel, place.1, &asker, &self.me).await;
    }

    /// Posts how a turn or the session ended in `place`: the agent's answer as the agent, then Polybius's notice.
    async fn post_in(&mut self, place: Place, anchor: Option<LineAnchor>, ending: Ending) {
        let Some(channel) = self.channel_of(place).await else {
            tracing::warn!("{}'s answer in channel {} could not be posted: the conversation is gone", self.me.username, place.0);
            return;
        };
        crate::ended::post(&self.state, &channel, &self.me, place.1, anchor, ending).await;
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
        let (place, _) = self.handle.focus();
        self.handle.shared().pending += 1;
        match self.handle.send_asked(Ask::Note { place }, |queued| resident::warm(queued, self.at.agent, WARM_NOTE)).await {
            Ok(()) => tracing::info!("The agent's session in channel {} is pinged to keep its context warm", self.at.place.0),
            Err(problem) => {
                if problem != Refused::Busy {
                    tracing::warn!("The agent's session in channel {} could not be kept warm: {problem}", self.at.place.0);
                }
                let mut shared = self.handle.shared();
                shared.pending = shared.pending.saturating_sub(1);
            }
        }
    }

    /// Tells `place`'s members whether the agent is at work there.
    fn thinking_in(&self, place: Place, active: bool) {
        let channel = self.channels.get(&place.0).unwrap_or(&self.channel);
        thinking(&self.state, channel, &self.me, Seat::new(place, self.me.id), active);
    }

    /// A turn ended: the agent types nowhere (its drafts stay). Answers the places where it sent a message during the
    /// turn (its answers there).
    fn rested(&self) -> Vec<Place> {
        let Some(tools) = &self.tools else { return Vec::new() };
        tools.rested();
        tools.wrote()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::agent_tools::tests::id_of;
    use crate::ids::{c, m, u};

    /// A live session of `agent`'s, begun in `channel`'s place `place`, given what a test opens in it (sent in, its turn
    /// not ended), until dropped.
    pub(crate) struct OpenAsks(Arc<Handle>);

    impl OpenAsks {
        pub(crate) fn new(state: &AppState, channel: &Channel, place: Place, agent: &User) -> Self {
            let handle = handle_for(state, channel, place, agent, agent, Vec::new());
            handles().insert(agent.id, handle.clone());
            OpenAsks(handle)
        }

        /// Its scheduled wake-up for `head`, in `place`.
        pub(crate) fn wake_up(&self, place: Place, head: Id) {
            self.0.shared().asks.push_back(told_ask(WAKE_UP, Seat::new(place, self.0.agent), head, None));
        }

        /// `asker`'s request of the message `message`, in `place`.
        pub(crate) fn request(&self, message: Id, place: Place, asker: Id) {
            self.0.shared().asks.push_back(Ask::Request { message, anchor: None, place, asker });
        }

        /// A follow-up of `asker`'s work in `place` (of their request of the message `request`, if any).
        pub(crate) fn follow_up(&self, place: Place, asker: Id, request: Option<Id>) {
            self.0.shared().asks.push_back(told_ask("job", Seat::new(place, self.0.agent), asker, request));
        }

        /// The turn that took the request of the message `message` ended: it is answered.
        pub(crate) fn answered(&self, message: Id) {
            self.0.shared().asks.retain(|ask| !matches!(ask, Ask::Request { message: m, .. } if *m == message));
        }

        /// Its turn ends: all it was given is answered.
        pub(crate) fn all_answered(&self) {
            let mut shared = self.0.shared();
            shared.taken = shared.asks.len();
            shared.answer();
        }
    }

    impl Drop for OpenAsks {
        fn drop(&mut self) {
            let mut handles = handles();
            if handles.get(&self.0.agent).is_some_and(|h| Arc::ptr_eq(h, &self.0)) {
                handles.remove(&self.0.agent);
            }
        }
    }

    /// A request of Ada's (1) in #4, or of Bo's (2) in #5's thread 6: its message, the one numbered `n` before
    /// identifiers.
    fn request(n: i64, anchor: Option<LineAnchor>, bo: bool) -> Ask {
        let (place, asker) = if bo { ((c(5), Some(m(6))), u(2)) } else { ((c(4), None), u(1)) };
        Ask::Request { message: m(n), anchor, place, asker }
    }

    /// What an answer answers in `place`: the requests of the messages numbered `requests` before identifiers.
    fn here(place: Place, anchor: Option<LineAnchor>, requests: Vec<i64>) -> Here {
        Here { place, anchor, requests: requests.into_iter().map(m).collect() }
    }

    #[test]
    fn answers_say_what_they_answer_in_each_place() {
        let line = LineAnchor {
            pull_id: u(1),
            path: "README.md".into(),
            side: polybius_protocol::Side::New,
            line: 3,
            commit: "a".repeat(40),
            excerpt: Vec::new(),
        };
        let asks = [
            request(1, None, false),
            Ask::Note { place: (c(7), None) },
            request(2, Some(line.clone()), false),
            request(3, None, true),
            Ask::LastCall,
            request(4, Some(line.clone()), false),
        ];
        let mut shared = Shared {
            slot: None,
            pending: 0,
            running: true,
            background: false,
            asks: asks.into(),
            asked: Vec::new(),
            taken: 4,
            dropped: Default::default(),
            left: Default::default(),
            failed_before_begin: None,
        };
        // A turn that took three messages from two places (and a note of Polybius's for a third) answers each where it
        // asked: Ada's two in #4 where the first asked, Bo's in his thread.
        assert_eq!(
            shared.answer(),
            Answered {
                places: vec![here((c(4), None), None, vec![1, 2]), here((c(7), None), None, vec![]), here((c(5), Some(m(6))), None, vec![3])],
                last_call: false,
                askers: vec![u(1), u(2)],
            }
        );
        assert!(!shared.running);
        // One that took the last call before a restart says so: what it answers runs again after the restart.
        shared.taken = 5;
        assert_eq!(
            shared.answer(),
            Answered { places: vec![here((c(4), None), Some(line.clone()), vec![4])], last_call: true, askers: vec![u(1)] }
        );
        assert!(shared.asks.is_empty());
        // At the session's end, every message left is answered at once; a place stopped meanwhile is set apart only
        // while it has a request left.
        shared.asks = [request(5, None, false), request(6, None, true)].into();
        shared.dropped.insert((c(5), Some(m(6))));
        shared.taken = 1;
        let all = shared.answer_all();
        let requests: Vec<Id> = all.places.iter().flat_map(|here| here.requests.iter().copied()).collect();
        assert_eq!(requests, [m(5), m(6)]);
        assert_eq!(shared.taken, 0);
        assert!(shared.dropped.is_empty());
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
        let at = Seat::new((c(93_201), None), u(93_201_007));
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

    /// A session's workspace is its handle's: one without a handle (its task gone) is in none, whatever its place, so
    /// that what concerns one workspace is told to its sessions alone (see `tell_workspace`).
    #[test]
    fn a_session_without_a_handle_is_in_no_workspace() {
        assert_eq!(workspace_of(Seat::new((c(5), Some(m(6))), u(93_202_902))), None);
        assert_eq!(workspace_of(Seat::new(crate::jobs::NOWHERE, u(93_202_903))), None);
    }

    #[tokio::test]
    async fn every_session_is_told_at_once_when_at_work_and_else_with_its_next_input() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let place = Seat::new((c(93_202), Some(m(4))), u(93_202_047));
        let ours = move |at: Seat| at.agent == place.agent;
        let input = folder("tell-all").join("input.jsonl");
        let said = || -> Vec<String> {
            let lines = std::fs::read_to_string(&input).unwrap_or_default();
            let content = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap()["message"]["content"].clone();
            lines.lines().map(|line| content(line).as_str().unwrap().to_owned()).collect()
        };
        let changed = crate::instructions::changed("Ada", false);
        // (Spawned bare, no task following it: what Polybius tells it goes in, queued nowhere.)
        let _bare = Queued::bare(place.agent);
        // An idle session: nothing goes in now, and no turn begins for it.
        let (sender, mut events) = mpsc::unbounded_channel();
        let limits = resident::Limits { idle: Duration::from_secs(20), ..QUICK };
        let asked = crate::jobs::Context::new(place.place, u(7), None);
        resident::spawn_with(place.agent, asked, fake_claude("tell-all"), sender, limits).unwrap();
        resident::send(Queued::for_tests(), place.agent, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(tell_among(ours, &changed).await, 1);
        let quiet_for = tokio::time::Instant::now() + Duration::from_millis(300);
        while let Ok(Some((_, happening))) = tokio::time::timeout_at(quiet_for, events.recv()).await {
            assert!(!matches!(happening, Happening::Turn | Happening::Taken), "{happening:?}");
        }
        assert_eq!(said(), ["hello"]);
        // Its next input carries it, first, once.
        send_noted(Queued::for_tests(), place, "Ada wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[1], format!("A note from Polybius: {changed}\n\nAda wrote to you."));
        send_noted(Queued::for_tests(), place, "Bo wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[2], "Bo wrote to you.");
        // Only its background task running, no turn: no turn begins for it either, and its next input carries it.
        send_noted(Queued::for_tests(), place, "hold", true).await.unwrap();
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
        send_noted(Queued::for_tests(), place, "Cy wrote to you.", true).await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        assert_eq!(said()[4], format!("A note from Polybius: {changed}\n\nCy wrote to you."));
        // (That message ended the held task, whose news begins a turn by itself.)
        while !matches!(next(&mut events).await, Happening::Result { text, .. } if text == "It finished.") {}
        // A session at work takes it into its turn under way, at once.
        send_noted(Queued::for_tests(), place, "slow", true).await.unwrap();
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

    /// The handle of a session of `agent` started for `asker` in `place` (of `channel`), at work, with what follows
    /// whom it works for (`following`).
    fn handle_for(
        state: &AppState,
        channel: &Channel,
        place: Place,
        agent: &User,
        asker: &User,
        following: Vec<crate::agent_tools::Following>,
    ) -> Arc<Handle> {
        let (notes, _) = mpsc::unbounded_channel();
        let (_, done) = watch::channel(false);
        handle_with(state, channel, place, agent, asker, following, notes, done)
    }

    /// `handle_for`, its task told through `notes`, its end said on `done`.
    #[allow(clippy::too_many_arguments)]
    fn handle_with(
        state: &AppState,
        channel: &Channel,
        place: Place,
        agent: &User,
        asker: &User,
        following: Vec<crate::agent_tools::Following>,
        notes: mpsc::UnboundedSender<Note>,
        done: watch::Receiver<bool>,
    ) -> Arc<Handle> {
        handle_with_calls(state, channel, place, agent, asker, following, Vec::new(), notes, done)
    }

    /// `handle_with`, its tools' calls sharing `calls` (what runs its jobs among it).
    #[allow(clippy::too_many_arguments)]
    fn handle_with_calls(
        state: &AppState,
        channel: &Channel,
        place: Place,
        agent: &User,
        asker: &User,
        following: Vec<crate::agent_tools::Following>,
        calls: Vec<Arc<crate::agent_tools::Calls>>,
        notes: mpsc::UnboundedSender<Note>,
        done: watch::Receiver<bool>,
    ) -> Arc<Handle> {
        let shared = Shared {
            slot: None,
            pending: 0,
            running: true,
            background: false,
            asks: VecDeque::new(),
            asked: Vec::new(),
            taken: 0,
            dropped: Default::default(),
            left: Default::default(),
            failed_before_begin: None,
        };
        let people = Mutex::new(People { now: asker.clone(), place, channel: channel.clone() });
        Arc::new(Handle {
            agent: agent.id,
            place,
            state: state.clone(),
            notes,
            notices: true,
            shared: Mutex::new(shared),
            sending: tokio::sync::Mutex::new(()),
            done,
            people,
            following,
            calls,
        })
    }

    /// The task of a session of `agent` for `asker` in `at`, with no copies, as `start` makes it.
    fn task_for(state: &AppState, agent: &User, asker: &User, channel: &Channel, at: Seat, speaks: bool) -> Task {
        let handle = handle_for(state, channel, at.place, agent, asker, Vec::new());
        Task {
            state: state.clone(),
            me: agent.clone(),
            harness: crate::harness::Kind::ClaudeCode,
            channel: channel.clone(),
            channels: HashMap::from([(channel.id, channel.clone())]),
            at,
            copies: Vec::new(),
            kept: false,
            restarting: false,
            marked: Default::default(),
            tools: None,
            speaks,
            handle,
            subagents: None,
            under_way_in: Default::default(),
            adopted: false,
            sockets: PathBuf::new(),
            own_copies: None,
        }
    }

    /// Taken out of a channel, the agent's containers lose it through its session's task, in order with what brings it
    /// back: its membership read first (still in it, nothing is taken), then the jobs it starts lose it too.
    #[tokio::test]
    async fn taken_out_of_a_channel_its_containers_lose_it_through_its_task() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-withdraw").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let mut task = task_for(&state, agent, ada, &general, Seat::new((general.id, None), agent.id), false);
        let caller =
            crate::agent_tools::Caller { place: Some((general.id, None)), ..crate::agent_tools::tests::caller(&users, 0) };
        let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
        let folders = crate::withdraw::of_channel(&state.layout, &team);
        let data = folders[0].join("data");
        let jail: crate::agent_jobs::Jail = serde_json::from_value(serde_json::json!({
            "program": "sh",
            "args": ["--bind", data, "/workspace/team.data", "--bind", "/srv/home", "/home/claude", "true"],
            "binds": [["/workspace/team.data", data], ["/home/claude", "/srv/home"]],
            "masks": [],
            "home": "/home/claude",
            "hidden": [],
        }))
        .unwrap();
        tools.set_jail(Some(jail.clone()));
        task.tools = Some(tools);
        let jail_now = |task: &Task| task.tools.as_ref().unwrap().jail();
        // Still in it (added back before its task got to it): nothing is taken.
        task.withdraw(&team).await;
        assert!(crate::work::withdrawn::of(&state).is_empty());
        assert_eq!(jail_now(&task), Some(jail.clone()));
        // Out of it: its containers lose it, and the jobs it starts from now on never have it.
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        task.withdraw(&team).await;
        assert_eq!(crate::work::withdrawn::of(&state), [(agent.id, team.id, folders.clone())]);
        assert_eq!(jail_now(&task), Some(jail.without(&folders)));
        assert_ne!(jail.without(&folders), jail, "the channel's binds are gone from it");
        assert!(!resident::renewing(agent.id), "made anew by its caller only (see `membership_changed`)");
        // Whether it is still in it unknown (its channel could not be looked up): taken all the same, never kept on a
        // doubt.
        task.tools.as_ref().unwrap().set_jail(Some(jail.clone()));
        let rename = async |from: &str, to: &str| {
            state.db.conn().await.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ()).await.unwrap();
        };
        rename("channels", "channels_away").await;
        assert_eq!(membership(&state, agent.id, team.id).await, Membership::Unknown);
        task.withdraw(&team).await;
        rename("channels_away", "channels").await;
        assert_eq!(crate::work::withdrawn::of(&state), vec![(agent.id, team.id, folders.clone()); 2]);
        assert_eq!(jail_now(&task), Some(jail.without(&folders)));
        // Added back while it was taken away: what runs its jobs is as it was again, unless narrowed from elsewhere
        // since (another channel taken from it meanwhile), which is never undone.
        let calls = crate::agent_tools::Calls::default();
        calls.set_jail(Some(jail.clone()));
        let narrowed = calls.narrow_jail(&folders).unwrap();
        calls.restore_jail(narrowed);
        assert_eq!(calls.jail().as_deref(), Some(&jail));
        let narrowed = calls.narrow_jail(&folders).unwrap();
        let home = [PathBuf::from("/srv/home")];
        calls.narrow_jail(&home);
        calls.restore_jail(narrowed);
        assert_eq!(calls.jail().as_deref(), Some(&jail.without(&folders).without(&home)));
        // Through its handle: its task takes the note in order, and says so; with no task, the caller does it.
        let (notes, mut noted) = mpsc::unbounded_channel();
        let (_finished, done) = watch::channel(false);
        handles().insert(agent.id, handle_with(&state, &general, (general.id, None), agent, ada, Vec::new(), notes, done));
        let answered = tokio::spawn(async move {
            let Some(Note::Withdraw { channel, done }) = noted.recv().await else { panic!("its task is asked") };
            let _ = done.send(());
            channel.id
        });
        assert_eq!(withdraw_of(agent.id, &team).await, Withdrawn::Done);
        assert_eq!(answered.await.unwrap(), team.id);
        // A task busy elsewhere: its caller takes it away from all its containers at once, what runs its jobs narrowed
        // first, never waiting for the task (which, once free, finds no one waiting).
        let calls = Arc::new(crate::agent_tools::Calls::default());
        calls.set_jail(Some(jail.clone()));
        let (notes, _noted) = mpsc::unbounded_channel();
        let (_finished, done) = watch::channel(false);
        let busy =
            handle_with_calls(&state, &general, (general.id, None), agent, ada, Vec::new(), vec![calls.clone()], notes, done);
        handles().insert(agent.id, busy);
        assert_eq!(withdraw_of(agent.id, &team).await, Withdrawn::Busy);
        let within = Duration::from_millis(200);
        let left = crate::work::agent_left_channel(&state, agent.id, team.id, "Ada", within);
        tokio::time::timeout(WITHDRAW_WITHIN + Duration::from_secs(3), left).await.expect("never waits for its busy task");
        assert_eq!(crate::work::withdrawn::of(&state).last(), Some(&(agent.id, team.id, folders.clone())));
        assert_eq!(crate::work::withdrawn::of(&state).len(), 3, "once, by its caller");
        assert_eq!(calls.jail().as_deref(), Some(&jail.without(&folders)), "the jobs it starts never have it");
        handles().remove(&agent.id);
        assert_eq!(withdraw_of(agent.id, &team).await, Withdrawn::Nobody, "no session: the caller does it");
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A session taken back after a restart: what ran its jobs, as its record kept it, loses each channel taken from it
    /// since the record was written (which a narrowing does not do), and nothing else.
    #[tokio::test]
    async fn a_kept_jail_loses_the_channels_taken_from_the_agent_since_it_was_kept() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-kept-jail").await;
        let agent = &users[3];
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let folder = |channel: &Channel| crate::withdraw::of_channel(&state.layout, channel)[0].clone();
        let (general_folder, team_folder) = (folder(&general), folder(&team));
        let (general_data, team_data) = (general_folder.join("data"), team_folder.join("data"));
        let general_repository = state.git.path_of(general.id);
        assert!(general_repository.starts_with(&general_folder));
        let jail: crate::agent_jobs::Jail = serde_json::from_value(serde_json::json!({
            "program": "sh",
            "args": [
                "--bind", general_data, "/workspace/general.data",
                "--bind", team_data, "/workspace/team.data",
                "--ro-bind", general_repository, "/workspace/general.git",
                "--bind", "/srv/home", "/home/claude",
                "true"
            ],
            "binds": [
                ["/workspace/general.data", general_data],
                ["/workspace/team.data", team_data],
                ["/workspace/general.git", general_repository],
                ["/home/claude", "/srv/home"]
            ],
            "masks": [],
            "home": "/home/claude",
            "hidden": [],
        }))
        .unwrap();
        let kept = async |jail: &crate::agent_jobs::Jail| kept_jail_now(&state, agent.id, jail.clone()).await;
        assert_eq!(kept(&jail).await, (jail.clone(), Vec::new(), true), "still in both: nothing taken");
        let run = async |sql: &str| state.db.conn().await.execute(sql, [agent.id]).await.unwrap();
        // Taken out of #team: its folder goes whole from its containers.
        run(&format!("DELETE FROM members WHERE channel_id = '{}' AND user_id = ?1", c(3))).await;
        let without_team = jail.without(std::slice::from_ref(&team_data));
        assert_eq!(kept(&jail).await, (without_team.clone(), vec![team_folder.clone()], true));
        assert_ne!(without_team, jail);
        // #general archived: gone too, all of it, the agent reading no archived channel.
        run(&format!("UPDATE channels SET archived_at = 1 WHERE id = '{}' AND ?1 > 0", c(1))).await;
        let (now, taken, known) = kept(&jail).await;
        assert!(known);
        assert_eq!(taken, [general_folder.clone(), team_folder.clone()]);
        assert_eq!(now.hosts().collect::<Vec<_>>(), [&PathBuf::from("/srv/home")], "its own folders stay");
        assert_eq!(now, jail.without(&[general_folder.clone(), team_folder.clone()]));
        // The admin lets it read the archived channels: #general's repository stays, its data folder alone goes.
        crate::db::set_setting(&state.db, &format!("agent_archived_{}", agent.id), Some("all")).await.unwrap();
        let (now, taken, known) = kept(&jail).await;
        assert!(known);
        assert_eq!(taken, [general_data.clone(), team_folder.clone()]);
        assert_eq!(now, jail.without(&[general_data, team_data]));
        assert!(now.hosts().any(|host| *host == general_repository), "the repository it reads stays");
        // Its containers lose them at once: none here, no session of its live, nothing stopped. (Told by an identifier
        // no other test's agent has: what is live, sessions and jobs, is known server-wide by the agent's identifier,
        // and the test workspaces give their agents the same ones.)
        let apart = Id::made_from(&format!("apart from {}", agent.id));
        take_away_kept(apart, &taken).await;
        assert!(!resident::is_live(apart), "none started");
        // What it may read of the archived channels not to be read (a passing error): its jobs keep none of them (never
        // told as its reading none), and nothing is said known, so that nothing is pulled out of its containers at once.
        let away = async |from: &str, to: &str| {
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            state.db.conn().await.execute(&sql, ()).await.unwrap();
        };
        away("settings", "settings_away").await;
        assert!(crate::archive::readable_archived(&state, agent.id).await.is_err(), "an error, not none");
        let (now, taken, known) = kept(&jail).await;
        assert!(!known, "what it reads of the archived channels could not be read");
        assert_eq!(now.hosts().collect::<Vec<_>>(), [&PathBuf::from("/srv/home")]);
        assert_eq!(taken, [general_folder.clone(), team_folder.clone()]);
        away("settings_away", "settings").await;
        assert!(kept(&jail).await.2, "known again");
        // Its channels not to be read (a passing error): the same.
        away("members", "members_away").await;
        let (now, taken, known) = kept(&jail).await;
        assert!(!known, "its channels could not be read");
        assert_eq!(now.hosts().collect::<Vec<_>>(), [&PathBuf::from("/srv/home")]);
        assert_eq!(taken, [general_folder, team_folder]);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_channel_no_longer_the_agents_is_let_go_of_wherever_its_session_began() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-let-go").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        // Its session's process began in #general, and runs a background task (at work, not idle).
        let home = (general.id, None);
        let (sender, mut events) = mpsc::unbounded_channel();
        let context = crate::jobs::Context::new(home, ada.id, None);
        resident::spawn_with(agent.id, context, fake_claude("let-go"), sender, QUICK).unwrap();
        resident::send(Queued::for_tests(), agent.id, "hold it in the background").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        // Its task answers what it is told, as its loop does; its jobs run with #general's data folder bound.
        let data = crate::withdraw::of_channel(&state.layout, &general)[0].join("data");
        let jail: crate::agent_jobs::Jail = serde_json::from_value(serde_json::json!({
            "program": "sh",
            "args": ["--bind", data, "/workspace/general.data", "true"],
            "binds": [["/workspace/general.data", data]],
            "masks": [],
            "home": "/home/claude",
            "hidden": [],
        }))
        .unwrap();
        let calls = Arc::new(crate::agent_tools::Calls::default());
        calls.set_jail(Some(jail.clone()));
        let (notes, mut noted) = mpsc::unbounded_channel();
        let (finished, done) = watch::channel(false);
        let handle = handle_with_calls(&state, &general, home, agent, ada, Vec::new(), vec![calls.clone()], notes, done);
        handles().insert(agent.id, handle.clone());
        let told = tokio::spawn(async move {
            let mut told = Vec::new();
            while let Some(note) = noted.recv().await {
                if let Note::LetGo { channel, bring, done } = note {
                    told.push((channel, bring));
                    let _ = done.send(());
                }
            }
            told
        });
        // #general is archived, where its process began: the session lets go of its copy (what it held coming in
        // first), and lives on. Its channels change only once the caller says so (the channel's rows changed), never
        // before.
        let within = Duration::from_secs(5);
        crate::work::leave_channel(&state, general.id, &general.members, false, "Ada", within).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(resident::is_live(agent.id), "archiving where it began never ends the agent's session");
        assert!(!resident::renewing(agent.id), "not made anew before the channel's rows say it is archived");
        // #team is deleted, elsewhere: let go of too, nothing of it brought in.
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        crate::work::leave_channel(&state, c(3), &team.members, true, "Ada", within).await;
        assert!(resident::is_live(agent.id) && !resident::renewing(agent.id));
        // What its containers showed of each was taken away, by each channel's folder: the agent's alone, its people
        // having no container.
        let of = |channel: &Channel| crate::withdraw::of_channel(&state.layout, channel);
        assert_eq!(crate::work::withdrawn::of(&state), [(agent.id, general.id, of(&general)), (agent.id, c(3), of(&team))]);
        assert!(of(&general)[0].ends_with(crate::layout::channel_folder(general.id)));
        // What runs its jobs lost #general's folders before its containers were looked at: none set from now on, from
        // whichever channel, has them (whether its session held a copy of it or not).
        assert_eq!(calls.jail().as_deref(), Some(&jail.without(&of(&general))));
        assert_ne!(jail.without(&of(&general)), jail);
        // Its rows changed, the caller changes its channels: made anew only once it is idle.
        crate::work::membership_changed(&state, agent.id).await;
        assert!(resident::is_live(agent.id) && resident::renewing(agent.id));
        // A session whose task has finished says nothing: no one waits for it.
        finished.send_replace(true);
        handles().remove(&agent.id);
        drop(handle);
        let (other_notes, _kept) = mpsc::unbounded_channel();
        let (_ended, ended) = watch::channel(true);
        handles().insert(agent.id, handle_with(&state, &general, home, agent, ada, Vec::new(), other_notes, ended));
        // (Waited for, it would wait for ever: the bound is only there to fail, generous for a machine under load.)
        tokio::time::timeout(Duration::from_secs(15), let_go(general.id, false)).await.expect("a finished task is not waited for");
        handles().remove(&agent.id);
        assert_eq!(told.await.unwrap(), [(general.id, true), (c(3), false)]);
        // Its channels changed: once idle (its background task done with the next message), it closes, to resume its
        // conversation in a container made anew.
        resident::send(Queued::for_tests(), agent.id, "hello").await.unwrap();
        loop {
            if let Happening::Closed { why } = next(&mut events).await {
                assert_eq!(why, Some(Why::Retired));
                break;
            }
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(folder("let-go"));
    }

    #[tokio::test]
    async fn a_session_lets_go_of_one_channels_copy_and_keeps_the_others() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-let-go-copy").await;
        let (ada, agent) = (&users[0], &users[3]);
        // (Letting go renews the agent's live session: none of another test's meanwhile.)
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let copy_of = |channel: &Channel| Copy {
            channel: channel.clone(),
            repo: state.git.path_of(channel.id),
            path: root.join(channel.name.as_str()),
            name: super::super::view::name(channel),
            main: "dev".into(),
            base: String::new(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: true,
            place: None,
            own: None,
        };
        let mut task = task_for(&state, agent, ada, &general, Seat::new((team.id, None), agent.id), true);
        task.copies = vec![copy_of(&general), copy_of(&team)];
        task.marked.insert(general.id);
        // #general goes (deleted: nothing of it brought in), wherever the process began; #team's copy stays.
        let conn = state.db.conn().await;
        conn.execute_batch(&format!("DELETE FROM members WHERE channel_id = '{}'; DELETE FROM channels WHERE id = '{}';", c(1), c(1))).await.unwrap();
        drop(conn);
        task.let_go(general.id, false).await;
        assert_eq!(task.copies.iter().map(|c| c.channel.id).collect::<Vec<_>>(), [team.id]);
        assert!(task.marked.is_empty());
        // A channel it has no copy of changes nothing.
        task.let_go(c(99), false).await;
        assert_eq!(task.copies.len(), 1);
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn an_agent_taken_out_of_a_channel_lets_go_of_it_and_its_work_there_never_lands_on_main() {
        use axum::extract::{Path, State};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        // (What it was asked, and answered lately, is the agent's: no other test's meanwhile.)
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let copy = Copy {
            channel: team.clone(),
            repo: state.git.path_of(team.id),
            path: root.join("team"),
            name: super::super::view::name(&team),
            main: "dev".into(),
            base: String::new(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: true,
            place: None,
            own: None,
        };
        let lands = |landing: Landing| {
            let (state, copy) = (&state, &copy);
            async move {
                match landing_in(state, agent.id, copy, landing).await {
                    Some(Landing::Main) => "main",
                    Some(Landing::Branch(why)) => why,
                    None => "nowhere yet",
                }
            }
        };
        // A member, its work lands as asked.
        assert!(works_in(&state, agent.id, team.id).await);
        assert_eq!(lands(Landing::Main).await, "main");
        // What was asked of it in #team, and of another agent there (Bo's account standing in for one).
        crate::pending::accept(&state.db, m(1), (team.id, None), bo.id, agent.id).await;
        crate::pending::accept(&state.db, m(2), (team.id, Some(m(1))), bo.id, bo.id).await;
        // Ada takes it out of #team: what was asked of it there is forgotten (the other agent's stays), and from then on
        // nothing of its work there lands on the main branch, but onto a branch of its own.
        let me = crate::auth::CurrentUser(ada.clone());
        crate::chat::remove_member(State(state.clone()), me, Path((polybius_protocol::Named::Id(team.id), agent.id))).await.unwrap();
        let mine = || async { crate::pending::all(&state.db).await.iter().filter(|p| p.agent == agent.id).count() };
        let gone = async {
            while mine().await > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), gone).await.expect("its requests there are forgotten");
        let kept: Vec<Id> = crate::pending::all(&state.db).await.iter().map(|p| p.message).collect();
        assert_eq!(kept, [m(2)]);
        assert!(!works_in(&state, agent.id, team.id).await);
        assert_eq!(lands(Landing::Main).await, crate::work::REMOVED);
        assert_eq!(lands(Landing::Branch("stopped")).await, "stopped");
        assert!(works_in(&state, agent.id, c(1)).await, "its other channels are its still");
        // An archived channel keeps no members: what the agent held there comes in as it lets go.
        state.db.conn().await.execute("UPDATE channels SET archived_at = 1 WHERE id = ?1", [team.id]).await.unwrap();
        assert_eq!(lands(Landing::Main).await, "main");
        assert!(!works_in(&state, agent.id, team.id).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn taken_out_of_a_channel_nothing_of_the_agents_runs_there_again() {
        use crate::resident::tests::{QUICK, fake_claude, folder, next};
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out-work").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let (home, there) = ((general.id, None), (team.id, None));
        // Its session lives, at work in the background, its task answering what it is told.
        let (sender, mut events) = mpsc::unbounded_channel();
        let context = crate::jobs::Context::new(home, ada.id, None);
        resident::spawn_with(agent.id, context, fake_claude("taken-out-work"), sender, QUICK).unwrap();
        resident::send(Queued::for_tests(), agent.id, "hold it in the background").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        let (notes, mut noted) = mpsc::unbounded_channel();
        let (finished, done) = watch::channel(false);
        let handle = handle_with(&state, &general, home, agent, ada, Vec::new(), notes, done);
        handles().insert(agent.id, handle.clone());
        let told = tokio::spawn(async move {
            let mut told = Vec::new();
            while let Some(note) = noted.recv().await {
                if let Note::LetGo { channel, bring, done } = note {
                    told.push((channel, bring));
                    let _ = done.send(());
                }
            }
            told
        });
        // Ada's request in #team, answered: a call may still name it, for what follows an answer.
        crate::pending::accept(&state.db, m(41), there, ada.id, agent.id).await;
        crate::pending::answered(&state.db, agent.id, &[m(41)]).await;
        let lately = async || crate::pending::answered_lately(&state.db, agent.id).await.iter().any(|(p, _)| p.message == m(41));
        assert!(lately().await);
        // Ada takes it out of #team: its session lets go of the channel (what it holds there coming in), and what it
        // was asked there, open or answered lately, is forgotten.
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        crate::work::agent_left_channel(&state, agent.id, team.id, "Ada", Duration::from_secs(5)).await;
        assert!(!lately().await);
        // What its containers showed of #team was taken away (its task finishing without doing it, here: so the caller
        // did), by the channel's folder.
        let folders = crate::withdraw::of_channel(&state.layout, &team);
        assert_eq!(crate::work::withdrawn::of(&state), [(agent.id, team.id, folders)]);
        // Nothing wakes its session there any more: a job's or a watch's end, work carried on, a note given again.
        let at = Seat::new(there, agent.id);
        assert!(!message_for(at, &team, ada, None, "A note from Polybius: your job 1 ended.", "job").await);
        let woken = crate::agent_tools::wake(&state, agent, ada, &team, None, "Your job 1 ended.".into(), "job").await;
        let not = woken.unwrap_err();
        assert!(not.problem.contains("no longer work in #team") && !not.kept, "dropped, never kept: {not}");
        assert!(handle.shared().asks.is_empty(), "nothing went into its session");
        // Nor do its tools act there for anyone: its log, a ticket.
        let caller = crate::agent_tools::Caller { place: Some(home), ..crate::agent_tools::tests::caller(&users, 0) };
        let calls = crate::agent_tools::Calls::default();
        let call = |tool: &'static str, arguments: serde_json::Value| {
            let (state, caller, calls) = (&state, &caller, &calls);
            async move { crate::agent_tools::call(state, caller, calls, tool, &arguments).await }
        };
        let log = call("log", serde_json::json!({ "place": "#team", "text": "Done." })).await;
        assert!(log.unwrap_err().contains("no longer work in #team"));
        let ticket = call("ticket", serde_json::json!({ "action": "add", "list": "#team", "title": "Next" })).await;
        assert!(ticket.unwrap_err().contains("no longer work in #team"));
        // Its other channels are its still.
        assert!(call("log", serde_json::json!({ "place": "#general", "text": "Done." })).await.is_ok());
        finished.send_replace(true);
        handles().remove(&agent.id);
        drop(handle);
        assert_eq!(told.await.unwrap(), [(team.id, true)]);
        resident::close(agent.id).await;
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(folder("taken-out-work"));
    }

    #[tokio::test]
    async fn taken_out_of_a_channel_its_work_there_ends_quietly_and_the_rest_goes_on() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out-quietly").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let (home, there) = ((general.id, None), (team.id, None));
        let mut task = task_for(&state, agent, ada, &general, Seat::new(home, agent.id), true);
        take_waiting(task.at);
        // At work on Ada's requests in #general and in #team, a piece of work in each.
        {
            let mut shared = task.handle.shared();
            shared.asks.push_back(Ask::Request { message: m(61), anchor: None, place: home, asker: ada.id });
            shared.asks.push_back(Ask::Request { message: m(62), anchor: None, place: there, asker: ada.id });
        }
        let mut jobs = HashMap::from([
            (home, crate::jobs::Job::begin(&state, &general, home, agent.id, ada.id)),
            (there, crate::jobs::Job::begin(&state, &team, there, agent.id, ada.id)),
        ]);
        let said_in = |channel: Id| {
            let state = &state;
            async move {
                let conn = state.db.conn().await;
                let mut rows = conn.query("SELECT COUNT(*) FROM messages WHERE channel_id = ?1", [channel]).await.unwrap();
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
            }
        };
        let before = (said_in(general.id).await, said_in(team.id).await);
        // Ada takes it out of #team: its piece of work there is stopped as one that left, the other not.
        crate::jobs::stop_agent_in(agent.id, team.id, "Ada");
        assert!(jobs[&there].left() && !jobs[&home].left());
        assert_eq!(jobs[&there].stopped().await, "Ada");
        // Its session drops what it was given there, its piece of work there ends, and nothing is said anywhere; it is
        // told once, to leave that work and carry on (no session running: kept for its next input).
        task.leave(team.id, &mut jobs).await;
        assert!(!jobs.contains_key(&there) && jobs.contains_key(&home), "its work elsewhere goes on");
        let dropped = task.handle.shared().dropped.clone();
        assert!(dropped.contains(&there) && !dropped.contains(&home));
        assert_eq!((said_in(general.id).await, said_in(team.id).await), before, "nothing said, there or anywhere");
        let told = take_waiting(task.at);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].starts_with("You were taken out of #team:") && told[0].contains("carry on with the rest"), "{}", told[0]);
        assert!(task.open_elsewhere(there), "its request elsewhere stays open");
        // Followed again (its piece of work's end noted after), nothing new: not told twice.
        task.leave(team.id, &mut jobs).await;
        assert!(take_waiting(task.at).is_empty());
        drop(jobs);
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Taken out of a channel, nothing of its session's turns lands there any more: neither the end of what it was given
    /// there (in a thread too), nor what Polybius told it of the channel after (a job set there ending, a note), nor a
    /// turn of its own while it worked there; a failure is said where its process began, never there.
    #[tokio::test]
    async fn taken_out_of_a_channel_nothing_of_its_turns_ends_lands_there() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out-turn-end").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let (home, top, thread) = ((general.id, None), (team.id, None), (team.id, Some(m(7))));
        // Without its tools, its final text is its answer, posted where it answers.
        let mut task = task_for(&state, agent, ada, &general, Seat::new(home, agent.id), false);
        take_waiting(task.at);
        handles().insert(agent.id, task.handle.clone());
        // At work on Ada's request in a thread of #team, where it works now.
        task.handle.works_for(Seat::new(thread, agent.id), &team, ada, Some(m(71)));
        task.handle.shared().asks.push_back(Ask::Request { message: m(71), anchor: None, place: thread, asker: ada.id });
        let mut jobs = HashMap::from([(thread, crate::jobs::Job::begin(&state, &team, thread, agent.id, ada.id))]);
        let said_in = |channel: Id| {
            let state = &state;
            async move {
                let conn = state.db.conn().await;
                let mut rows = conn.query("SELECT COUNT(*) FROM messages WHERE channel_id = ?1", [channel]).await.unwrap();
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
            }
        };
        let before = (said_in(general.id).await, said_in(team.id).await);
        // Ada takes it out of #team: its work there ends, and the channel is one it left.
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        task.leave(team.id, &mut jobs).await;
        assert!(jobs.is_empty() && task.handle.has_left(team.id));
        assert_eq!(take_waiting(task.at).len(), 1, "told once, where its process began");
        // What Polybius tells it of #team from now on (a job set there ending, a wake-up there, a note) is queued as a
        // plain note there: no one's follow-up or wake-up, and what its turn says goes nowhere (not where its process
        // began either, where others would read it). Elsewhere, and a request, as they are.
        {
            let shared = task.handle.shared();
            let of_team = [
                (Ask::Note { place: top }, top),
                (told_ask("job", Seat::new(thread, agent.id), ada.id, Some(m(71))), thread),
                (told_ask(WAKE_UP, Seat::new(top, agent.id), ada.id, None), top),
            ];
            for (ask, there) in of_team {
                assert!(matches!(shared.placed(ask), Ask::Note { place } if place == there));
            }
            let elsewhere = told_ask("job", Seat::new(home, agent.id), ada.id, Some(m(73)));
            assert!(matches!(shared.placed(elsewhere), Ask::FollowUp { request, .. } if request == Some(m(73))));
            let request = Ask::Request { message: m(72), anchor: None, place: home, asker: ada.id };
            assert!(matches!(shared.placed(request), Ask::Request { message, .. } if message == m(72)));
        }
        // Whatever was queued for #team all the same (at its top level, where nothing set it apart) lends nothing, and
        // the turn that took it with the request there says nothing, there or anywhere: it worked only on #team.
        {
            let mut shared = task.handle.shared();
            shared.asks.push_back(Ask::Note { place: top });
            shared.asks.push_back(Ask::FollowUp { place: top, asker: ada.id, request: Some(m(71)) });
            shared.taken = shared.asks.len();
        }
        assert!(open_for(agent.id).is_empty(), "{:?}", open_for(agent.id));
        task.answered(&mut jobs, "Here is the fix for #team.".into(), false, false).await;
        assert!(task.handle.shared().asks.is_empty());
        // A turn of its own that fails while it works in #team: said where its process began, never in #team.
        task.answered(&mut jobs, "it broke".into(), true, false).await;
        assert!(crate::faults::showing_at(&state, thread).is_none() && crate::faults::showing_at(&state, top).is_none());
        assert!(crate::faults::showing_at(&state, home).is_some(), "said where its process began");
        assert!(!jobs.contains_key(&thread) && !jobs.contains_key(&top), "{:?}", jobs.keys());
        // Its session ends with something for #team still queued: nothing said there either.
        {
            let mut shared = task.handle.shared();
            shared.running = false;
            shared.asks.push_back(Ask::Note { place: thread });
        }
        task.closed(None, None).await;
        assert_eq!((said_in(general.id).await, said_in(team.id).await), before, "nothing said, there or anywhere");
        handles().remove(&agent.id);
        drop(jobs);
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Taken out of the channel its process began in, a turn or an end that worked only for that channel says nothing,
    /// neither there nor where it works now; and what was asked of it there is forgotten as its turn ends: the requests
    /// there (never run again), and an update asked for there once its turn ended (which no longer starts).
    #[tokio::test]
    async fn taken_out_of_where_its_process_began_its_ends_say_nothing_and_what_was_asked_there_is_forgotten() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out-home").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let (home, top) = ((general.id, None), (team.id, None));
        let mut task = task_for(&state, agent, ada, &team, Seat::new(top, agent.id), false);
        take_waiting(task.at);
        handles().insert(agent.id, task.handle.clone());
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        let mut jobs = HashMap::new();
        task.leave(team.id, &mut jobs).await;
        take_waiting(task.at);
        // At work in #general now; Ada's request in #team accepted as it was taken out, and an update she asked for
        // there once its turn ended.
        task.handle.works_for(Seat::new(home, agent.id), &general, ada, None);
        crate::pending::accept(&state.db, m(91), top, ada.id, agent.id).await;
        crate::updates::after_turn(Seat::new(top, agent.id), agent.clone(), ada.clone());
        {
            let mut shared = task.handle.shared();
            shared.asks.push_back(Ask::Note { place: top });
            shared.taken = shared.asks.len();
        }
        // A turn that took only what came for #team fails: it worked only on #team, so nothing is shown, there or where
        // it works.
        task.answered(&mut jobs, "it broke".into(), true, false).await;
        assert!(crate::faults::showing_at(&state, top).is_none(), "nothing shown in #team");
        assert!(crate::faults::showing_at(&state, home).is_none(), "nor where it works");
        assert!(!crate::pending::followed_up(&state.db, agent.id, m(91)).await, "its request there forgotten");
        assert!(!crate::updates::after_turn_pending(Seat::new(top, agent.id)), "its update there dropped");
        // Its session ends, stuck at work on something for #team: nothing shown either, there or where it works.
        crate::pending::accept(&state.db, m(92), top, ada.id, agent.id).await;
        crate::updates::after_turn(Seat::new(top, agent.id), agent.clone(), ada.clone());
        {
            let mut shared = task.handle.shared();
            shared.running = true;
            shared.asks.push_back(Ask::Note { place: top });
        }
        task.closed(Some(Why::Silent), None).await;
        assert!(crate::faults::showing_at(&state, top).is_none(), "nothing shown in #team as it ends");
        assert!(crate::faults::showing_at(&state, home).is_none(), "nor where it works");
        assert!(!crate::pending::followed_up(&state.db, agent.id, m(92)).await, "its request there forgotten");
        assert!(!crate::updates::after_turn_pending(Seat::new(top, agent.id)), "its update there dropped");
        handles().remove(&agent.id);
        drop(jobs);
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Taken out of the channel it works in now, its session works elsewhere from then on (where a request is open, else
    /// where its process began), and nothing brings back a piece of work of its there: no job, no one shown at work.
    #[tokio::test]
    async fn taken_out_of_the_channel_it_works_in_no_work_of_its_comes_back_there() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-taken-out-focus").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let (home, top, thread) = ((general.id, None), (team.id, None), (team.id, Some(m(7))));
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        // At work in a thread of #team for Ada, with Bo's request open in #general: it works on Bo's next.
        let mut task = task_for(&state, agent, ada, &general, Seat::new(home, agent.id), true);
        take_waiting(task.at);
        task.handle.works_for(Seat::new(thread, agent.id), &team, ada, Some(m(81)));
        {
            let mut shared = task.handle.shared();
            shared.asks.push_back(Ask::Request { message: m(81), anchor: None, place: thread, asker: ada.id });
            shared.asks.push_back(Ask::Request { message: m(82), anchor: None, place: home, asker: bo.id });
        }
        let mut jobs = HashMap::new();
        assert!(task.busy(&mut jobs).is_some() && jobs.contains_key(&thread));
        task.leave(team.id, &mut jobs).await;
        let (focus, _) = task.handle.focus();
        assert_eq!((focus, task.handle.asker().id), (home, bo.id));
        // Its next step shows it at work there, never in #team.
        assert!(task.busy(&mut jobs).is_some());
        assert!(jobs.contains_key(&home) && !jobs.keys().any(|place| place.0 == team.id), "{:?}", jobs.keys());
        assert!(!crate::jobs::agent_under_way_in(agent.id, team.id));
        drop(jobs);
        // Nothing open elsewhere: where its process began.
        let mut task = task_for(&state, agent, ada, &general, Seat::new(home, agent.id), true);
        take_waiting(task.at);
        task.handle.works_for(Seat::new(thread, agent.id), &team, ada, Some(m(81)));
        task.handle.shared().asks.push_back(Ask::Request { message: m(81), anchor: None, place: thread, asker: ada.id });
        let mut jobs = HashMap::new();
        task.leave(team.id, &mut jobs).await;
        assert_eq!(task.handle.focus().0, home);
        // For no one but itself: Ada, who asked in #team, lends nothing at home (her rights, her name on what comes in
        // or carries on there).
        assert_eq!((task.handle.asker().id, task.asker_in(home)), (agent.id, agent.id));
        // And were it set in #team again all the same, no piece of work begins there.
        task.handle.works_for(Seat::new(top, agent.id), &team, ada, None);
        assert!(task.busy(&mut jobs).is_none() && jobs.is_empty());
        assert!(!crate::jobs::agent_under_way_in(agent.id, team.id));
        // Its process began in #team: it stays, but nothing of it shows there.
        let mut task = task_for(&state, agent, ada, &team, Seat::new(top, agent.id), true);
        take_waiting(task.at);
        task.handle.shared().asks.push_back(Ask::Request { message: m(83), anchor: None, place: top, asker: ada.id });
        let mut jobs = HashMap::new();
        task.leave(team.id, &mut jobs).await;
        take_waiting(task.at);
        assert_eq!(task.handle.focus().0, top);
        assert!(task.busy(&mut jobs).is_none() && jobs.is_empty());
        assert!(!crate::jobs::agent_under_way_in(agent.id, team.id));
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Taken out of a channel and added back, what it is given there is said there again only once its task, in order
    /// with what took it out, reads that it works there: a membership read before it was taken out never brings it back,
    /// and it is back even with no copy of the channel. Whatever ends there while it is out is posted nowhere.
    #[tokio::test]
    async fn taken_out_and_added_back_it_answers_there_again_only_once_its_task_knows() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-back-in").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let channel = |id: Id| {
            let state = &state;
            async move { crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (general, team) = (channel(c(1)).await, channel(c(3)).await);
        let home = (general.id, None);
        let mut task = task_for(&state, agent, ada, &general, Seat::new(home, agent.id), true);
        let (notes, mut noted) = mpsc::unbounded_channel();
        let (_, done) = watch::channel(false);
        task.handle = handle_with(&state, &general, home, agent, ada, Vec::new(), notes, done);
        take_waiting(task.at);
        let member = async |is: bool| {
            let conn = state.db.conn().await;
            let sql = match is {
                true => "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)",
                false => "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2",
            };
            conn.execute(sql, (team.id, agent.id)).await.unwrap();
        };
        let mut jobs = HashMap::new();
        member(false).await;
        task.leave(team.id, &mut jobs).await;
        take_waiting(task.at);
        assert!(task.handle.has_left(team.id));
        // Nothing of its is posted there meanwhile, whatever ends there.
        let said_in_team = async || {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM messages WHERE channel_id = ?1", [team.id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        let before = said_in_team().await;
        let ending = Ending::of("Done in #team.".into(), false, None, &[]);
        crate::ended::post(&state, &team, agent, None, None, ending).await;
        assert_eq!(said_in_team().await, before, "nothing posted where it no longer works");
        // Something given there, its membership read just before it was taken out again: only its task is asked to
        // look, and the task, reading it is out, keeps it out.
        task.handle.look_back_in(team.id);
        assert!(task.handle.has_left(team.id), "only its task brings it back");
        let Ok(Note::BackIn { channel: asked }) = noted.try_recv() else { panic!("its task is asked to look") };
        assert_eq!(asked, team.id);
        task.back_in(team.id).await;
        assert!(task.handle.has_left(team.id), "still out");
        // Added back: its task reads it, and it answers there again.
        member(true).await;
        task.back_in(team.id).await;
        assert!(!task.handle.has_left(team.id));
        // Nothing is asked of a task for a channel it never left.
        task.handle.look_back_in(team.id);
        assert!(noted.try_recv().is_err());
        // Taken out and added back quickly, with no copy of the channel: letting go of it brings it back all the same.
        member(false).await;
        task.leave(team.id, &mut jobs).await;
        take_waiting(task.at);
        member(true).await;
        assert!(task.copies.is_empty() && task.handle.has_left(team.id));
        task.let_go(team.id, true).await;
        assert!(!task.handle.has_left(team.id));
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A scheduled wake-up lends its head's rights only while its work is the agent's: not once someone stopped it, nor in
    /// a channel the agent was taken out of; and one kept through a restart in a channel the agent no longer works in
    /// comes back as a plain note, lending nothing, in its place in the queue.
    #[tokio::test]
    async fn a_wake_up_lends_nothing_where_its_work_is_no_longer_the_agents() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-wake-up-dropped").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let (home, team) = ((general.id, None), (c(3), None));
        let open = OpenAsks::new(&state, &general, home, agent);
        open.wake_up(team, ada.id);
        assert_eq!(waking_for(agent.id), Some((ada.id, team)));
        open.0.shared().dropped.insert(team);
        assert_eq!(waking_for(agent.id), None, "stopped there");
        open.0.shared().dropped.clear();
        open.0.shared().left.insert(team.0);
        assert_eq!(waking_for(agent.id), None, "taken out of #team");
        open.0.back_in(team.0);
        assert_eq!(waking_for(agent.id), Some((ada.id, team)), "back in #team");
        drop(open);
        // Kept through a restart: in #team, which it no longer works in, a wake-up and a follow-up are plain notes there.
        let follows = Some(kept::KeptFollowUp { asker: ada.id, request: Some(m(91)) });
        let kept = [
            kept::KeptAsk::Request { message: m(90), anchor: None, place: team, asker: ada.id },
            kept::KeptAsk::Note { place: team, head: Some(ada.id), follows: None },
            kept::KeptAsk::Note { place: (c(3), Some(m(4))), head: None, follows },
            kept::KeptAsk::Note { place: home, head: Some(ada.id), follows: None },
            kept::KeptAsk::Note { place: home, head: None, follows },
            kept::KeptAsk::LastCall,
        ];
        let asks = taken_back_asks(&kept, |place| place.0 == c(3));
        let shown: Vec<String> = asks
            .iter()
            .map(|ask| match ask {
                Ask::Request { message, .. } => format!("request {message}"),
                Ask::Note { place } => format!("note {place:?}"),
                Ask::WakeUp { place, .. } => format!("wake-up {place:?}"),
                Ask::FollowUp { place, request, .. } => format!("follow-up {place:?} {request:?}"),
                Ask::LastCall => "last call".to_owned(),
            })
            .collect();
        assert_eq!(
            shown,
            [
                format!("request {}", m(90)),
                format!("note ({:?}, None)", c(3)),
                format!("note ({:?}, Some({:?}))", c(3), m(4)),
                format!("wake-up ({:?}, None)", c(1)),
                format!("follow-up ({:?}, None) Some({:?})", c(1), m(91)),
                "last call".to_owned(),
            ]
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// While whether the agent works in a channel cannot be told (its records could not be read), nothing of the agent's
    /// runs there, and nothing of its work there is dropped: what was to be given to it there is kept, to be given again,
    /// its session keeps its copy, and its work there lands nowhere yet. Once it can be told, it goes on as known.
    #[tokio::test]
    async fn while_its_membership_cannot_be_told_nothing_runs_there_and_nothing_is_dropped() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-membership-unknown").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let mut task = task_for(&state, agent, ada, &team, Seat::new((team.id, None), agent.id), true);
        task.copies = vec![Copy {
            channel: team.clone(),
            repo: state.git.path_of(team.id),
            path: root.join("team"),
            name: super::super::view::name(&team),
            main: "dev".into(),
            base: String::new(),
            writable: false,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: true,
            place: None,
            own: None,
        }];
        // (The channels' members could not be read.)
        let unreadable = async |away: bool| {
            let (from, to) = if away { ("members", "members_away") } else { ("members_away", "members") };
            state.db.conn().await.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ()).await.unwrap();
        };
        assert_eq!(membership(&state, agent.id, team.id).await, Membership::Member);
        unreadable(true).await;
        assert_eq!(membership(&state, agent.id, team.id).await, Membership::Unknown);
        assert!(!works_in(&state, agent.id, team.id).await, "it lends nothing");
        assert!(crate::agent_tools::working_in(&state, agent.id, team.id).await.unwrap_err().contains("could not tell"));
        // A job's end for it there is not given now, but kept to be given again.
        let said = "Your job 9 ended.";
        let woken = crate::agent_tools::wake(&state, agent, ada, &team, None, said.into(), "job").await;
        let not = woken.unwrap_err();
        assert!(not.problem.contains("could not tell") && not.kept, "kept, to be given again: {not}");
        // One that cannot be kept either (its notices cannot be written) is said not kept: whoever asked gives it some
        // other way.
        let away = |from: &'static str, to: &'static str| {
            let state = &state;
            async move { state.db.conn().await.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ()).await.unwrap() }
        };
        away("agent_notices", "agent_notices_away").await;
        let woken = crate::agent_tools::wake(&state, agent, ada, &team, None, "Your job 10 ended.".into(), "job").await;
        let not = woken.unwrap_err();
        assert!(not.problem.contains("could not tell") && !not.kept, "not kept: {not}");
        away("agent_notices_away", "agent_notices").await;
        // Its session keeps its copy, and its work there lands nowhere yet.
        task.let_go(team.id, true).await;
        assert_eq!(task.copies.len(), 1, "its copy stays");
        assert!(landing_in(&state, agent.id, &task.copies[0], Landing::Main).await.is_none());
        unreadable(false).await;
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT COUNT(*) FROM agent_notices WHERE agent_id = ?1 AND words = ?2", (agent.id, said))
            .await
            .unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 1, "kept to be given again");
        drop(rows);
        // Known again, and taken out meanwhile: it lets go.
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        assert_eq!(membership(&state, agent.id, team.id).await, Membership::Out);
        task.let_go(team.id, true).await;
        assert!(task.copies.is_empty());
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The agent's real work in a channel it is taken out of, held in its session's own copy: as its session lets go of
    /// the copy, its commit comes in onto a branch of its own, never onto the main branch.
    #[tokio::test]
    async fn taken_out_its_commit_comes_in_onto_a_branch_of_its_own_as_its_session_lets_go() {
        use super::super::tests::{channel_with, landing_workspace};
        let (state, data) = landing_workspace("session-taken-out-lands").await;
        super::super::ready_folders(&state.layout).unwrap();
        let (channel, repo, _, base) = channel_with(&state, "taken-out-lands", &[("a.rs", "fn a() {}\n")]).await;
        let (ada, claude) = (
            crate::auth::user_by_id(&state.db, u(1)).await.unwrap().unwrap(),
            crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap(),
        );
        let _turn = crate::resident::tests::agent_turn(claude.id).await;
        let conn = state.db.conn().await;
        conn.execute("INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)", (channel.id, claude.id))
            .await
            .unwrap();
        drop(conn);
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let place = (channel.id, None);
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        let copy = match super::super::prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            Ok(copy) => copy.unwrap(),
            Err(problem) => {
                assert!(problem.contains("namespace"), "{problem}");
                eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                return;
            }
        };
        let git = async |args: &[&str]| super::super::copy_git(&state, &copy.path, None, args, &[]).await;
        std::fs::write(copy.path.join("b.rs"), "fn b() {}\n").unwrap();
        git(&["add", "b.rs"]).await.unwrap();
        git(&["-c", "user.name=c", "-c", "user.email=c@c", "commit", "--quiet", "-m", "feat: b"]).await.unwrap();
        let tip = git(&["rev-parse", "HEAD"]).await.unwrap();
        let mut task = task_for(&state, &claude, &ada, &channel, Seat::new(place, claude.id), true);
        task.copies = vec![copy];
        // Ada takes it out of the channel: its session lets go of its copy, what it held coming in.
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (channel.id, claude.id)).await.unwrap();
        drop(conn);
        task.let_go(channel.id, true).await;
        assert!(task.copies.is_empty(), "the copy is no longer its");
        let refs = state.git.refs(&repo).await.unwrap();
        assert_eq!(refs.get("refs/heads/dev").map(|(_, c)| c.as_str()), Some(base.as_str()), "never onto the main branch");
        let mut on_its_own = Vec::new();
        for (name, (_, commit)) in refs.iter().filter(|(r, _)| r.starts_with("refs/heads/") && r.as_str() != "refs/heads/dev") {
            if state.git.contains(&repo, tip.trim(), commit).await == Some(true) {
                on_its_own.push(name.clone());
            }
        }
        assert!(!on_its_own.is_empty(), "its commit is on a branch of its own: {refs:?}");
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn added_back_before_its_session_lets_go_the_agent_keeps_its_work_there() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-added-back").await;
        let (ada, agent) = (&users[0], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let mut task = task_for(&state, agent, ada, &team, Seat::new((team.id, None), agent.id), true);
        task.copies = vec![Copy {
            channel: team.clone(),
            repo: state.git.path_of(team.id),
            path: root.join("team"),
            name: super::super::view::name(&team),
            main: "dev".into(),
            base: String::new(),
            writable: false,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: true,
            place: None,
            own: None,
        }];
        // Taken out and added back at once: by the time its removal is followed, it is a member again, and nothing of
        // its work there stops (its requests stay, its copy too).
        crate::pending::accept(&state.db, m(51), (team.id, None), ada.id, agent.id).await;
        crate::work::agent_left_channel(&state, agent.id, team.id, "Ada", Duration::from_secs(5)).await;
        assert_eq!(crate::pending::of_agent(&state.db, agent.id).await.len(), 1);
        task.let_go(team.id, true).await;
        assert_eq!(task.copies.len(), 1, "a member again, its copy stays");
        // Out for good, its session lets go of it.
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (team.id, agent.id)).await.unwrap();
        drop(conn);
        task.let_go(team.id, true).await;
        assert!(task.copies.is_empty());
        drop(task);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_kept_session_whose_keeper_is_gone_is_forgotten_and_nothing_is_said() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-kept-gone").await;
        let (bo, agent) = (&users[1], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        // Its one session, kept by a keeper gone since (the server's machine restarted, say).
        let gone = root.join("gone");
        let record = kept::tests::a_record(&gone.join("one.sock").to_string_lossy(), bo.id, bo.id);
        kept::keep(&state.db, agent.id, &record).await;
        let posted = || async {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM messages WHERE author_id = ?1", [agent.id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        let before = posted().await;
        assert!(adopt_all(&state, "an update").await.is_empty(), "nothing to take back");
        assert!(kept::take(&state.db, agent.id).await.is_none(), "a session that could not be taken back is forgotten");
        assert!(!taken_back(m(12)), "its requests run again as any others");
        assert_eq!(posted().await, before, "nothing said");
        // Again (another restart), nothing is left.
        assert!(adopt_all(&state, "an update").await.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_kept_session_whose_tools_changed_is_not_taken_back_and_its_conversation_goes_on_anew() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-kept-tools").await;
        let (bo, agent) = (&users[1], &users[3]);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        crate::jobs::keep_agent_session(&state.db, agent.id, "its-conversation", Some(crate::harness::Kind::ClaudeCode)).await;
        let socket = root.join("keeper").join("one.sock");
        std::fs::create_dir_all(root.join("keeper")).unwrap();
        let kept_with = |fingerprint: Option<String>| {
            let mut record = kept::tests::a_record(&socket.to_string_lossy(), bo.id, bo.id);
            record.version = crate::deploy::COMMIT.map(str::to_owned);
            record.tools = Some(kept::KeptTools {
                folders: crate::agent_tools::Folders::default(),
                reads_server: false,
                memory: true,
                jail: None,
                fingerprint,
            });
            record
        };
        // Started with tools an update changed since, or kept by a version that did not say which: not taken back.
        for stale in [Some("0".repeat(64)), None] {
            assert_eq!(adopt(&state, agent, kept_with(stale), "an update").await, Err(TOOLS_CHANGED.to_owned()));
        }
        // With the very tools this version lists, it goes further (here, to what a test has not: the agent's harness or
        // its keeper).
        let current = crate::agent_tools::fingerprint(false, crate::agent_tools::Offered::WithMemory);
        let further = adopt(&state, agent, kept_with(Some(current)), "an update").await.unwrap_err();
        assert_ne!(further, TOOLS_CHANGED, "taken back as far as a test goes");
        // Not taken back, its record is forgotten (its keeper ends with the others holding nothing), and its requests
        // run again; its conversation stays, for the session made anew to resume it.
        kept::keep(&state.db, agent.id, &kept_with(None)).await;
        assert!(adopt_all(&state, "an update").await.is_empty());
        assert!(kept::take(&state.db, agent.id).await.is_none());
        assert!(!taken_back(m(12)));
        assert_eq!(crate::jobs::agent_session(&state.db, agent.id).await.as_deref(), Some("its-conversation"));
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_session_following_another_in_its_seat_waits_until_it_has_finished_with_its_copies() {
        // (A session that starts while the one before still keeps its lanes and removes its copies: the lanes kept from
        // a copy half removed lost the newest branches.)
        let at = Seat::new((c(9481), None), u(7));
        let before = hold_own_copies(at).await;
        let next = tokio::spawn(hold_own_copies(at));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!next.is_finished(), "the next session waits while the one before holds its copies");
        // Another seat (another agent there, or the same agent elsewhere) never waits for it.
        let other = Seat::new((c(9481), None), u(8));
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
        resident::send(Queued::for_tests(), place.agent, "hello").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Result { .. }) {}
        let mut task = task_for(&state, agent, ada, &direct, place, true);
        task.answered(&mut HashMap::new(), "Done: here is the logo.".into(), false, false).await;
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
            send_noted(Queued::for_tests(), place, "Ada wrote to you.", true).await.unwrap();
            assert!(!crate::speaking::take(place.agent).any(), "told once");
        }
        resident::close(place.agent).await;
        let _ = std::fs::remove_dir_all(folder("free-text"));
        // An input that cannot go in (no session any more) leaves the note for the next one.
        crate::speaking::turn_ended(place.agent, "Again words.");
        assert!(send_noted(Queued::for_tests(), place, "Bo wrote to you.", true).await.is_err());
        assert!(crate::speaking::take(place.agent).any());
        // A turn that ends quiet, or with nothing, leaves no note; one that failed is said by Polybius, and leaves none.
        task.answered(&mut HashMap::new(), "quiet".into(), false, false).await;
        task.answered(&mut HashMap::new(), String::new(), false, false).await;
        assert!(!crate::speaking::take(place.agent).any());
        task.answered(&mut HashMap::new(), "it broke".into(), true, false).await;
        assert!(!crate::speaking::take(place.agent).any());
        // (Said as the place's error bar, never as a message: see `faults`.)
        assert!(posted().await.is_empty());
        let fault = crate::faults::showing_at(&state, place.place).expect("its error bar");
        assert!(fault.text.contains("could not do it just now"), "{fault:?}");
        // Without its tools, its final text is its answer, posted as its own.
        let mut without = task_for(&state, agent, ada, &direct, place, false);
        without.answered(&mut HashMap::new(), "Here it is.".into(), false, false).await;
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
        resident::send(Queued::for_tests(), place.agent, "hold").await.unwrap();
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
            assert!(matches!(shared.asks.back(), Some(Ask::Note { .. })));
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
        task.answered(&mut HashMap::new(), "quiet".into(), false, false).await;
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
        // At work, it ends on its own (nothing asked it to stop): it carries on, the same conversation in a new process
        // (started from the agent's own work, which needs it able to work: not here). In a direct conversation that is not said.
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
        let session = crate::jobs::Session { id: "s".into(), seen: None, seen_at: 0 };
        // What goes in: a notice of both messages, not what they say, and what to do; the agent has read nothing yet.
        let (sent, seen, _) =
            read_in(&state, agent, ada, &direct, &second, false, Seat::new(at, agent.id), Some(&session), true).await.unwrap();
        assert!(sent.starts_with("Ada wrote to you in your direct conversation (2 new messages, the last at "), "{sent}");
        assert!(sent.contains("{\"from\": \"\u{FF20}ada\", \"new\": true}"), "{sent}");
        assert!(sent.contains(&format!("Do what Ada asks in message {}, then answer it.", second.id)), "{sent}");
        assert!(!sent.contains("logo") && !sent.contains("font"), "{sent}");
        assert_eq!(seen, Some(second.at()));
        assert!(crate::reads::last_read(&state.db, agent.id, direct.id, None).await.unwrap().is_none());
        // Sent while a turn runs, it is taken into that turn, which answers once for all.
        let place = Seat::new((c(9441), None), agent.id);
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        resident::spawn_with(place.agent, crate::jobs::Context::new(place.place, ada.id, None), fake_claude("notice"), sender, QUICK).unwrap();
        resident::send(Queued::for_tests(), place.agent, "slow down").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Step(_)) {}
        resident::send(Queued::for_tests(), place.agent, &sent).await.unwrap();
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
            crate::reads::last_read(&state.db, agent.id, direct.id, None).await.unwrap().map(|(mark, _)| mark),
            Some(second.at())
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn one_session_takes_everyones_requests_and_follows_each_ones_person_and_place() {
        let (state, root, _) = crate::agent_tools::tests::workspace("session-people").await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let by = |name: &str| users.iter().find(|u| u.username == name).unwrap().clone();
        let (bo, cy, agent) = (by("bo"), by("cy"), by("claude"));
        // (Its focus and requests are the agent's: no other test's meanwhile.)
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        // Its session, begun for Bo in a thread of #team, with its tools.
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let (at, elsewhere) = ((c(3), Some(m(1))), (c(3), None));
        let caller = crate::agent_tools::Caller {
            asker: bo.clone(),
            agent: agent.clone(),
            folders: crate::agent_tools::Folders::default(),
            place: Some(at),
            request: None,
        };
        let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
        let handle = handle_for(&state, &team, at, &agent, &bo, vec![tools.following()]);
        handle.works_for(Seat::new(at, agent.id), &team, &bo, Some(m(1)));
        // Taking Cy's request in another place, it works on it: for Cy, there; its tools follow.
        handle.works_for(Seat::new(elsewhere, agent.id), &team, &cy, Some(m(2)));
        assert_eq!((handle.asker().id, handle.focus().0), (cy.id, elsewhere));
        assert_eq!((tools.following().now().id, tools.following().place()), (cy.id, Some(elsewhere)));
        // Its commits may be for whoever had a request open in the turns since its copies last came in: following
        // someone makes no one an asker; Bo's and Cy's requests do, open, then answered, until all its copies held came in.
        assert!(handle.askers().is_empty());
        for (message, asker) in [(m(1), &bo), (m(2), &cy)] {
            let ask = Ask::Request { message, anchor: None, place: at, asker: asker.id };
            handle.send_asked(ask, |_| async { Ok(()) }).await.unwrap();
        }
        assert_eq!(handle.askers(), [bo.id, cy.id]);
        handle.shared().taken = 1;
        let _ = handle.shared().answer();
        assert_eq!(handle.askers(), [bo.id, cy.id], "Bo's, answered in these turns, still counts");
        handle.shared().brought_in();
        assert_eq!(handle.askers(), [cy.id], "once its work came in, only Cy's, still open");
        // One that could not be sent in was never open; a wake-up's head counts as its asker.
        let ask = Ask::Request { message: m(3), anchor: None, place: at, asker: u(1) };
        assert!(handle.send_asked(ask, |_| async { Err(Refused::Gone) }).await.is_err());
        assert_eq!(handle.askers(), [cy.id]);
        handle.send_asked(Ask::WakeUp { place: at, head: u(1) }, |_| async { Ok(()) }).await.unwrap();
        assert_eq!(handle.askers(), [cy.id, u(1)]);
        handle.shared().taken = 2;
        let _ = handle.shared().answer();
        handle.shared().brought_in();
        assert!(handle.askers().is_empty());
        // Polybius's word carrying on someone's work once its copies came in (a job of Bo's ended, say) is for them, as
        // their request was: until its work comes in again. Carrying on the agent's own work, it is for no one.
        let me = Seat::new(at, agent.id);
        assert!(matches!(told_ask("job", me, agent.id, None), Ask::Note { .. }));
        for kind in ["job", "watch", "told", "note"] {
            let told = told_ask(kind, me, bo.id, Some(m(1)));
            assert!(matches!(told, Ask::FollowUp { asker, request, .. } if asker == bo.id && request == Some(m(1))), "{kind}");
        }
        handle.send_asked(told_ask("job", me, bo.id, None), |_| async { Ok(()) }).await.unwrap();
        assert_eq!(handle.askers(), [bo.id]);
        // One cut off midway never went in (a line never finished is never read): it leaves the queue, as one that
        // failed, to be given to the next process.
        let cut = Ask::Request { message: m(4), anchor: None, place: at, asker: cy.id };
        let refused = handle.send_asked(cut, |_| async { Err(Refused::Cut("it took too long".into())) }).await;
        assert_eq!(refused, Err(Refused::Cut("it took too long".into())));
        assert_eq!(handle.askers(), [bo.id]);
        assert_eq!(handle.shared().asks.len(), 1);
        handle.shared().taken = 1;
        let _ = handle.shared().answer();
        assert_eq!(handle.askers(), [bo.id], "answered, it still counts until its work came in");
        handle.shared().brought_in();
        assert!(handle.askers().is_empty());
        // Its copies never all came in since: someone whose request was last open in it more than a day ago no longer
        // counts, someone whose was open since does, and a new request of theirs counts them again.
        let now = crate::db::now();
        handle.shared().asked = vec![(cy.id, now - ASKED_FOR - 1), (bo.id, now - ASKED_FOR + 60_000)];
        assert_eq!(handle.askers(), [bo.id]);
        let ask = Ask::Request { message: m(5), anchor: None, place: at, asker: cy.id };
        handle.send_asked(ask, |_| async { Ok(()) }).await.unwrap();
        assert_eq!(handle.askers(), [bo.id, cy.id]);
        let asked: Vec<Id> = handle.shared().asked.iter().map(|(id, _)| *id).collect();
        assert_eq!(asked, [bo.id, cy.id], "the one past its day went before Cy's new one came");
        handle.shared().taken = 1;
        let _ = handle.shared().answer();
        handle.shared().brought_in();
        // What it posts through its tools while Cy's request is open (given to it) is recorded as asked by Cy.
        crate::pending::accept(&state.db, m(2), elsewhere, cy.id, agent.id).await;
        handle.shared().asks.push_back(Ask::Request { message: m(2), anchor: None, place: elsewhere, asker: cy.id });
        handles().insert(agent.id, handle.clone());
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
        let message = posted_message(&state, id_of(&posted["id"])).await;
        assert_eq!(crate::agents::asker_of(&state, &message).await.unwrap().id, cy.id);
        // Back to Bo's request: it works for Bo again, in his thread.
        handle.works_for(Seat::new(at, agent.id), &team, &bo, Some(m(1)));
        assert_eq!((tools.following().now().id, tools.following().place()), (bo.id, Some(at)));
        handles().remove(&agent.id);
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_messages_it_answers_are_queued_in_the_order_they_are_written_in() {
        let (state, root, _) = crate::agent_tools::tests::workspace("session-order").await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let by = |name: &str| users.iter().find(|u| u.username == name).unwrap().clone();
        let (bo, agent) = (by("bo"), by("claude"));
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let at = (c(3), None);
        let handle = handle_for(&state, &team, at, &agent, &bo, Vec::new());
        // What reaches the session, in order (a request by its message, a note of Polybius's as 0), and what is queued.
        let written = Arc::new(Mutex::new(Vec::<i64>::new()));
        let write = |id: i64| {
            let written = written.clone();
            async move {
                written.lock().unwrap().push(id);
                Ok(())
            }
        };
        // (Requests by the numbers their messages had before identifiers: see `m`.)
        let number = |id: Id| (1..100).find(|n| m(*n) == id).unwrap();
        let queued = |handle: &Handle| -> Vec<i64> {
            let shared = handle.shared();
            shared.asks.iter().map(|ask| if let Ask::Request { message, .. } = ask { number(*message) } else { 0 }).collect()
        };
        let request = |n: i64| Ask::Request { message: m(n), anchor: None, place: at, asker: bo.id };
        let note = Ask::Note { place: at };
        // Until a write holds the session's sending lock.
        let writing = |handle: Arc<Handle>| async move {
            while handle.sending.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        };

        // A person's request is being made ready (its notice read) while a note of Polybius's is being written in: ready
        // midway, the request waits for the note, written first and queued first, so the turn that takes the note answers
        // it, and the request's answer goes to the request.
        let (ready, made_ready) = tokio::sync::oneshot::channel::<()>();
        let (open, gate) = tokio::sync::oneshot::channel::<()>();
        let delivering = tokio::spawn({
            let (handle, ask, write) = (handle.clone(), request(1), write(1));
            async move {
                made_ready.await.unwrap();
                handle.send_asked(ask, |_| write).await
            }
        });
        let noting = tokio::spawn({
            let (handle, ask, written) = (handle.clone(), note.clone(), written.clone());
            async move {
                let write = async move {
                    gate.await.unwrap();
                    written.lock().unwrap().push(0);
                    Ok(())
                };
                handle.send_asked(ask, |_| write).await
            }
        });
        writing(handle.clone()).await;
        ready.send(()).unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(queued(&handle), [0], "the request, ready while the note is written, waits unqueued");
        open.send(()).unwrap();
        assert!(noting.await.unwrap().is_ok() && delivering.await.unwrap().is_ok());
        assert_eq!((queued(&handle), written.lock().unwrap().clone()), (vec![0, 1], vec![0, 1]));

        // A message sent while another is still being written waits for it, and is queued after it.
        let (open, gate) = tokio::sync::oneshot::channel::<()>();
        let slow = tokio::spawn({
            let (handle, ask, written) = (handle.clone(), request(2), written.clone());
            async move {
                let write = async move {
                    gate.await.unwrap();
                    written.lock().unwrap().push(2);
                    Ok(())
                };
                handle.send_asked(ask, |_| write).await
            }
        });
        writing(handle.clone()).await;
        let quick = tokio::spawn({
            let (handle, ask, write) = (handle.clone(), note.clone(), write(0));
            async move { handle.send_asked(ask, |_| write).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(queued(&handle), [0, 1, 2], "the second waits, unqueued");
        open.send(()).unwrap();
        assert!(slow.await.unwrap().is_ok() && quick.await.unwrap().is_ok());
        assert_eq!((queued(&handle), written.lock().unwrap().clone()), (vec![0, 1, 2, 0], vec![0, 1, 2, 0]));

        // One that cannot be written leaves the queue, and the one waiting behind it takes its turn after it.
        let (open, gate) = tokio::sync::oneshot::channel::<()>();
        let failing = tokio::spawn({
            let (handle, ask) = (handle.clone(), request(4));
            async move {
                let write = async move {
                    gate.await.unwrap();
                    Err(Refused::Gone)
                };
                handle.send_asked(ask, |_| write).await
            }
        });
        writing(handle.clone()).await;
        let next = tokio::spawn({
            let (handle, ask, write) = (handle.clone(), request(5), write(5));
            async move { handle.send_asked(ask, |_| write).await }
        });
        tokio::task::yield_now().await;
        open.send(()).unwrap();
        assert!(failing.await.unwrap().is_err() && next.await.unwrap().is_ok());
        assert_eq!((queued(&handle), written.lock().unwrap().clone()), (vec![0, 1, 2, 0, 5], vec![0, 1, 2, 0, 5]));
        drop(handle);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A message as it is kept.
    async fn posted_message(state: &AppState, id: Id) -> Message {
        crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn agent_session_records_its_harness_and_rejects_mismatched_harnesses() {
        use crate::harness::Kind;
        let (state, root, users) = crate::agent_tools::tests::workspace("session-harness-match").await;
        let agent = &users[3];
        let folder = state.layout.agent_session();
        std::fs::create_dir_all(&folder).unwrap();

        // Recording a harness stores and reads it back.
        crate::jobs::keep_agent_session(&state.db, agent.id, "sess-1", Some(Kind::Antigravity)).await;
        assert_eq!(
            crate::jobs::agent_session_entry(&state.db, agent.id).await,
            Some(("sess-1".to_owned(), Some(Kind::Antigravity)))
        );
        assert!(session_matches_harness(Some(Kind::Antigravity), Kind::Antigravity, &folder, "sess-1"));
        assert!(!session_matches_harness(Some(Kind::ClaudeCode), Kind::Antigravity, &folder, "sess-1"));
        assert!(!session_matches_harness(Some(Kind::Codex), Kind::Antigravity, &folder, "sess-1"));
        assert!(!session_matches_harness(Some(Kind::Antigravity), Kind::ClaudeCode, &folder, "sess-1"));

        // Legacy rows (kept before the harness column existed, stored = None):
        // - Switching Claude Code -> Antigravity / Codex has no bridge .id file -> does NOT resume.
        assert!(!session_matches_harness(None, Kind::Antigravity, &folder, "claude-old-id"));
        assert!(!session_matches_harness(None, Kind::Codex, &folder, "claude-old-id"));
        // - Switching Claude Code -> Polybius native has no conversation jsonl -> does NOT resume.
        assert!(!session_matches_harness(None, Kind::Polybius, &folder, "claude-old-id"));
        // - Existing Claude Code session with no bridge/native files still resumes on Claude Code.
        assert!(session_matches_harness(None, Kind::ClaudeCode, &folder, "claude-old-id"));

        // - Existing bridged session (has bridge/<id>.id) resumes on bridge, not on Claude Code or Polybius.
        let bridge_dir = folder.join(crate::harness::bridge::FOLDER);
        std::fs::create_dir_all(&bridge_dir).unwrap();
        std::fs::write(bridge_dir.join("bridge-id.id"), "agy-session-42").unwrap();
        assert!(session_matches_harness(None, Kind::Antigravity, &folder, "bridge-id"));
        assert!(session_matches_harness(None, Kind::Codex, &folder, "bridge-id"));
        assert!(!session_matches_harness(None, Kind::ClaudeCode, &folder, "bridge-id"));
        assert!(!session_matches_harness(None, Kind::Polybius, &folder, "bridge-id"));
        // - When bridge.json records which bridged harness created that session, the other bridged harness rejects it.
        std::fs::write(folder.join("bridge.json"), r#"{"harness":"codex","session":"bridge-id"}"#).unwrap();
        assert!(session_matches_harness(None, Kind::Codex, &folder, "bridge-id"));
        assert!(!session_matches_harness(None, Kind::Antigravity, &folder, "bridge-id"));

        // - Existing Polybius native session (has polybius/conversations/<id>.jsonl) resumes on Polybius, not Claude Code.
        let native_dir = folder.join(crate::harness::native::FOLDER).join("conversations");
        std::fs::create_dir_all(&native_dir).unwrap();
        std::fs::write(native_dir.join("native-id.jsonl"), "{}\n").unwrap();
        assert!(session_matches_harness(None, Kind::Polybius, &folder, "native-id"));
        assert!(!session_matches_harness(None, Kind::ClaudeCode, &folder, "native-id"));
        assert!(!session_matches_harness(None, Kind::Antigravity, &folder, "native-id"));

        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn pre_begin_error_is_deferred_to_start_with_and_posts_no_duplicate_notice() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-pre-begin-error").await;
        let (ada, agent) = (&users[0], &users[3]);
        let general = crate::chat::all_channels(&state.db).await.unwrap().into_iter().next().unwrap();
        let at = Seat::new((general.id, None), agent.id);
        let (events, happenings) = mpsc::unbounded_channel();
        let (notes, noted) = mpsc::unbounded_channel();
        let (finished, done) = watch::channel(false);
        let handle = handle_with_calls(&state, &general, at.place, agent, ada, Vec::new(), Vec::new(), notes, done);
        let task = Task {
            state: state.clone(),
            me: agent.clone(),
            harness: crate::harness::Kind::Antigravity,
            channel: general.clone(),
            channels: HashMap::from([(general.id, general.clone())]),
            at,
            copies: Vec::new(),
            kept: false,
            restarting: false,
            marked: Default::default(),
            tools: None,
            speaks: true,
            handle: handle.clone(),
            subagents: None,
            under_way_in: Default::default(),
            adopted: false,
            sockets: PathBuf::new(),
            own_copies: None,
        };
        let follow = tokio::spawn(task.follow(happenings, noted, finished));
        events.send((agent.id, Happening::Result { text: "auth expired".into(), is_error: true })).unwrap();
        events.send((agent.id, Happening::Closed { why: None })).unwrap();
        drop(events);
        follow.await.unwrap();
        assert_eq!(handle.shared().failed_before_begin.as_deref(), Some("auth expired"));
        // Nothing was posted as a conversation message by Task::follow before begin.
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT COUNT(*) FROM messages WHERE channel_id = ?1", [general.id]).await.unwrap();
        let count: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);
        drop(conn);
        assert_eq!(count, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }
}
