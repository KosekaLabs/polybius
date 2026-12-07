//! The agent's pieces of work as they go. Each place where it is asked (a channel's thread, a direct conversation, or a
//! thread in one) has its own session of the agent's harness (Claude Code's, see `harness`), which every request there
//! carries on, told of what is new there since it last read it (a notice, see `notices`): so a long piece of work goes
//! on over many messages, from any device, as it would in the harness itself. While it works, its members see what it
//! is doing now ("Running cargo test") and for how long, as the harness's events tell it (see `step`), and everyone
//! whether it thinks or uses a tool; only the admin may stop it: all of an agent's work at once, in every place (in the
//! settings, Agents), or the work in one place. What a stop cuts short is answered as stopped, and never runs again
//! after a restart.

use std::{
    collections::HashSet,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentJob, AgentWork, Channel, Event, Id, MessageAt, StopAgent, StoppedWork, ToolUse};
use tokio::sync::watch;

use crate::{
    AppState,
    auth::CurrentUser,
    db::RowIds,
    error::{ApiError, ApiResult},
    harness::{OwnTools, ToolKind},
};

/// Where the agent is asked: the conversation, and the thread in it (none for a direct conversation's own flow).
pub use polybius_protocol::Place;

/// The place of a session whose place is not known (a live process its seat has not been given back yet): no channel is
/// named by it, as no identifier Polybius makes is written so (each is random, or made from a number).
pub const NOWHERE: Place = (Id::constant("nowhere00000"), None);

/// An agent's seat in a place: each agent has its own session there (live, kept, or a piece of work under way), beside
/// other agents' (two agents asked in one thread, or talking in their own direct conversation, each keep theirs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Seat {
    pub place: Place,
    pub agent: Id,
}

impl Seat {
    pub fn new(place: Place, agent: Id) -> Self {
        Self { place, agent }
    }
}

/// What one request to an agent is about: where it was asked, by whom (whose rights its work has), and its message
/// (none for Polybius's own words: a scheduled wake-up, a job's end). An agent's one session works on many requests,
/// each with its own context; its tools and its commits follow the context of the request concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Context {
    pub place: Place,
    pub asker: Id,
    pub request: Option<Id>,
}

impl Context {
    pub fn new(place: Place, asker: Id, request: Option<Id>) -> Self {
        Self { place, asker, request }
    }
}

/// What the agent is told of its sessions, besides its instructions.
pub const CONTINUING: &str = "You have one session, which goes on whichever place you are asked in (a channel's thread, \
     a direct conversation): each new request comes as a notice of what is new in its place since you last read it, which \
     you read with `read`, your own answers included as they were posted (when someone stopped your work, it failed, or it \
     was cut short, Polybius says so in a notice of its own, never in your name, as it says where your changes went); \
     without your workspace tools, it brings what was said since instead. Carry on from where you left off. Your harness \
     compacts your context as it fills, and your session goes on: after each compaction, Polybius gives you back the \
     requests still open for you. `session` shows how full it is.";

/// The longest step shown, in characters.
const STEP_LENGTH: usize = 120;

/// A place's session, as kept: its harness's id for it, the newest message it has read (none yet), and when it read
/// them.
pub struct Session {
    pub id: String,
    pub seen: Option<MessageAt>,
    pub seen_at: i64,
}

/// The session the agent `agent` keeps for a place, if any (each agent has its own there).
pub async fn session(db: &crate::db::Db, place: Place, agent: Id) -> Option<Session> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT session_id, seen, seen_upto, seen_at FROM agent_sessions
             WHERE channel_id = ?1 AND thread_root = ?2 AND agent_id = ?3",
            (place.0, crate::db::key_of(place.1), agent),
        )
        .await
        .ok()?;
    let row = rows.next().await.ok()??;
    let seen = row.id_if_any(1).ok()?.map(|id| row.get(2).map(|at| MessageAt { id, at })).transpose().ok()?;
    Some(Session { id: row.get(0).ok()?, seen, seen_at: row.get(3).ok()? })
}

/// Keeps the agent `agent`'s session in a place, read up to the message `seen` (none yet) at the time `seen_at`. What
/// the same session has read never goes back: a message sent in earlier may be kept after a later one.
pub async fn keep(db: &crate::db::Db, place: Place, agent: Id, id: &str, seen: Option<MessageAt>, seen_at: i64) {
    let (seen, seen_at) = match session(db, place, agent).await {
        Some(kept) if kept.id == id && kept.seen.map(|k| k.at) > seen.map(|s| s.at) => (kept.seen, kept.seen_at),
        _ => (seen, seen_at),
    };
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_sessions
                 (channel_id, thread_root, agent_id, session_id, seen, seen_upto, seen_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (
                place.0,
                crate::db::key_of(place.1),
                agent,
                id,
                crate::db::key_of(seen.map(|s| s.id)),
                seen.map_or(0, |s| s.at),
                seen_at,
                crate::db::now(),
            ),
        )
        .await;
    if let Err(e) = kept {
        tracing::error!("Could not keep the agent's session in channel {}: {e}", place.0);
    }
}

/// The agent `agent`'s one session, as its harness knows it (its id): the same whichever place it is asked in, until
/// a head starts it anew or switches its harness (see `forget_agent_session`).
pub async fn agent_session(db: &crate::db::Db, agent: Id) -> Option<String> {
    agent_session_entry(db, agent).await.map(|(id, _)| id)
}

/// The agent `agent`'s kept session id and the harness that opened it (none for sessions kept before the harness was
/// recorded).
pub async fn agent_session_entry(db: &crate::db::Db, agent: Id) -> Option<(String, Option<crate::harness::Kind>)> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT session_id, harness FROM agent_session WHERE agent_id = ?1", [agent]).await.ok()?;
    let row = rows.next().await.ok()??;
    let id: String = row.get(0).ok()?;
    let harness = row.get::<Option<String>>(1).ok().flatten().and_then(|s| crate::harness::Kind::of(&s));
    Some((id, harness))
}

/// Keeps `id` as the agent `agent`'s one session, owned by `harness` (if known).
pub async fn keep_agent_session(db: &crate::db::Db, agent: Id, id: &str, harness: Option<crate::harness::Kind>) {
    let now = crate::db::now();
    let kind = harness.map(crate::harness::Kind::id);
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT INTO agent_session (agent_id, session_id, harness, started_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT (agent_id) DO UPDATE SET
                 started_at = CASE WHEN session_id = excluded.session_id THEN started_at ELSE excluded.started_at END,
                 session_id = excluded.session_id,
                 harness = excluded.harness,
                 updated_at = excluded.updated_at",
            (agent, id, kind, now),
        )
        .await;
    if let Err(e) = kept {
        tracing::error!("Could not keep agent {agent}'s session: {e}");
    }
}

/// Forgets the agent `agent`'s session: its next input starts a new one (a head asked for it, see
/// `context::new_session`).
pub async fn forget_agent_session(db: &crate::db::Db, agent: Id) {
    let conn = db.conn().await;
    if let Err(e) = conn.execute("DELETE FROM agent_session WHERE agent_id = ?1", [agent]).await {
        tracing::error!("Could not forget agent {agent}'s session: {e}");
    }
}

/// How many pieces of work in a row failed for each agent (begun, then failed on their own: not stopped).
static FAILED: LazyLock<Mutex<std::collections::HashMap<Id, u32>>> = LazyLock::new(Default::default);

/// Notes how a piece of work of the agent `agent` (in `place`) ended. Three failures in a row (a session a broken run
/// left unusable, say) and the heads are told, in the error log: the session is kept, for only a head starts it anew
/// (Settings → Agents), never Polybius by itself.
pub fn ended(place: Place, agent: Id, failed: bool) {
    let again = {
        let mut counts = FAILED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !failed {
            counts.remove(&agent);
            return;
        }
        let count = counts.entry(agent).or_insert(0);
        *count += 1;
        let again = *count >= 3;
        if again {
            counts.remove(&agent);
        }
        again
    };
    if again {
        tracing::error!(
            "Agent {agent}'s session failed three times in a row (lately in channel {}): it is kept as it is; a head may \
             start it anew",
            place.0
        );
    }
}

/// A new session's id (a random UUID, as Claude Code takes it).
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // (Never on a working system; the time still makes the id unique enough for one workspace.)
        bytes[..16].copy_from_slice(&u128::try_from(crate::db::now()).unwrap_or(0).to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = crate::ids::hex(&bytes);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// A piece of work under way, as the server keeps it: what its members see, who they are, the agent's own tool uses
/// under way in it, and how to stop it (the name of who stopped it, once someone has).
struct Running {
    id: u64,
    /// The workspace it is in (as `Here::id` names it).
    workspace: Id,
    job: AgentJob,
    audience: Vec<Id>,
    tools: OwnTools,
    stop: watch::Sender<Option<String>>,
    /// It was stopped as its agent was taken out of its channel (see `stop_agent_in`): it ends quietly.
    left: bool,
    /// Whether whoever asked was told it waits for a place (see `Job::queued`).
    queue: QueueSaid,
}

/// Whether a piece of work waiting for a place says so (see `Job::queued`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueSaid {
    /// Not yet.
    Not,
    /// Once it has waited `SAY_QUEUED_AFTER`, if it still does: this wait (each its own number, so that a wait's timer
    /// never speaks for a later one).
    Soon(u64),
    /// Said (or said already for the same wait, by another of its agent's requests in the same place): once is enough.
    Said,
}

/// How long a person's request waits for a place before it says so: a place freed at once needs no word.
#[cfg(not(test))]
const SAY_QUEUED_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(test)]
const SAY_QUEUED_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

/// The number of the latest wait for a place (see `QueueSaid::Soon`).
static WAITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Every piece of work under way, waiting ones included.
static RUNNING: LazyLock<Mutex<Vec<Running>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

fn running() -> std::sync::MutexGuard<'static, Vec<Running>> {
    RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A piece of work under way, held by whoever carries it out; it is no longer under way once dropped.
pub struct Job {
    id: u64,
    place: Place,
    /// The agent at work.
    agent: Id,
    state: AppState,
    stop: watch::Receiver<Option<String>>,
}

impl Job {
    /// Says that the agent `agent` begins working in `place` of `channel`, for `asker`.
    pub fn begin(state: &AppState, channel: &Channel, place: Place, agent: Id, asker: Id) -> Self {
        Self::begin_for(state, channel.members.clone(), place, agent, asker)
    }

    /// The same, for something Polybius tells the agent alone (someone came back online, see `wake`): the place's members
    /// are not shown it. It is under way all the same: its agent's status says it is at work (never where), and it is
    /// stopped as any other, from the settings.
    pub fn unseen(state: &AppState, place: Place, agent: Id, asker: Id) -> Self {
        Self::begin_for(state, Vec::new(), place, agent, asker)
    }

    fn begin_for(state: &AppState, audience: Vec<Id>, place: Place, agent: Id, asker: Id) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (stop, stopped) = watch::channel(None);
        let job = AgentJob {
            id,
            channel_id: place.0,
            thread_root: place.1,
            user_id: agent,
            asker_id: asker,
            started_at: crate::db::now(),
            step: String::new(),
            waiting: false,
            queued: false,
        };
        state.live.send(Some(audience.clone()), Event::AgentJob(job.clone()));
        running().push(Running {
            id,
            workspace: state.workspace.id,
            job,
            audience,
            tools: OwnTools::default(),
            stop,
            left: false,
            queue: QueueSaid::Not,
        });
        Self { id, place, agent, state: state.clone(), stop: stopped }
    }

    /// Where the work is.
    pub fn place(&self) -> Place {
        self.place
    }

    /// Its agent's seat in its place.
    pub fn seat(&self) -> Seat {
        Seat::new(self.place, self.agent)
    }

    /// Changes what its members see of it, and tells them if that changed.
    fn update(&self, change: impl FnOnce(&mut AgentJob)) {
        let told = {
            let mut list = running();
            let Some(entry) = list.iter_mut().find(|r| r.id == self.id) else { return };
            let before = entry.job.clone();
            change(&mut entry.job);
            (entry.job != before).then(|| (entry.audience.clone(), entry.job.clone()))
        };
        if let Some((audience, job)) = told {
            self.state.live.send(Some(audience), Event::AgentJob(job));
        }
    }

    /// What it is doing now, in words.
    pub fn step(&self, step: &str) {
        let step = shortened(step);
        self.update(|job| job.step = step);
    }

    /// It waits for another piece of work to finish first.
    pub fn waiting(&self) {
        self.update(|job| job.waiting = true);
    }

    /// It waits for a place among the agents at work (as many are at work as the server's settings allow): its agent
    /// shows waiting for a place; and, for a person's request (`tell`) still waiting `SAY_QUEUED_AFTER` later, whoever
    /// asked is told why in the place (Polybius's notice, notifying nobody), once, however many of the agent's requests
    /// there wait with it. A wait over before then says nothing, and leaves it to the next one.
    pub fn queued(&self, tell: bool) {
        self.update(|job| {
            job.waiting = true;
            job.queued = true;
        });
        let wait = WAITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let first = tell && {
            let mut list = running();
            list.iter_mut()
                .find(|r| r.id == self.id && r.queue == QueueSaid::Not)
                .map(|r| r.queue = QueueSaid::Soon(wait))
                .is_some()
        };
        if first {
            let (state, place, agent, id) = (self.state.clone(), self.place, self.agent, self.id);
            tokio::spawn(async move {
                tokio::time::sleep(SAY_QUEUED_AFTER).await;
                // (Still waiting, and not said yet for this wait by another of the agent's requests in the same place.)
                let say = {
                    let mut list = running();
                    let said = list.iter().any(|r| {
                        r.id != id && r.queue == QueueSaid::Said && r.job.queued && r.job.user_id == agent
                            && (r.job.channel_id, r.job.thread_root) == place
                    });
                    list.iter_mut().find(|r| r.id == id && r.job.queued && r.queue == QueueSaid::Soon(wait)).is_some_and(|r| {
                        r.queue = QueueSaid::Said;
                        !said
                    })
                };
                if say {
                    say_queued(&state, place, agent).await;
                }
            });
        }
    }

    /// It starts, after waiting if it had to: then its clock starts now.
    pub fn started(&self) {
        self.update(|job| {
            if job.waiting {
                job.waiting = false;
                job.queued = false;
                job.started_at = crate::db::now();
            }
        });
        // (A wait over before it was said: the next one says it, if it lasts.)
        if let Some(r) = running().iter_mut().find(|r| r.id == self.id && matches!(r.queue, QueueSaid::Soon(_))) {
            r.queue = QueueSaid::Not;
        }
    }

    /// What it was doing last.
    pub fn last_step(&self) -> String {
        running().iter().find(|r| r.id == self.id).map(|r| r.job.step.clone()).unwrap_or_default()
    }

    /// Whether it was stopped as its agent was taken out of its channel (see `stop_agent_in`): it ends quietly, nothing
    /// said in the channel, and its agent's session and its work elsewhere go on.
    pub fn left(&self) -> bool {
        running().iter().any(|r| r.id == self.id && r.left)
    }

    /// Waits until someone stops it; answers who.
    pub async fn stopped(&self) -> String {
        let mut stop = self.stop.clone();
        let who = stop.wait_for(Option::is_some).await.ok().and_then(|who| who.clone());
        match who {
            Some(who) => who,
            // (Never: the sender lives as long as the job.)
            None => std::future::pending().await,
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let audience = {
            let mut list = running();
            let audience = list.iter().find(|r| r.id == self.id).map(|r| r.audience.clone());
            list.retain(|r| r.id != self.id);
            audience
        };
        if let Some(audience) = audience {
            self.state.live.send(Some(audience), Event::AgentJobEnded { id: self.id });
        }
    }
}

/// Every piece of work under way, waiting ones included, as their members see them.
pub fn snapshot() -> Vec<AgentJob> {
    running().iter().map(|r| r.job.clone()).collect()
}

/// Every piece of work under way in the workspace `workspace` (as `Here::id` names it), waiting ones included.
pub fn snapshot_in(workspace: Id) -> Vec<AgentJob> {
    running().iter().filter(|r| r.workspace == workspace).map(|r| r.job.clone()).collect()
}

/// Whether a piece of work is under way at `seat` (waiting its turn or not).
pub fn at_work_at(seat: Seat) -> bool {
    running().iter().any(|r| Seat::new((r.job.channel_id, r.job.thread_root), r.job.user_id) == seat)
}

/// The seats where a piece of work under way in the workspace `workspace`, not waiting its turn, has a tool use of the
/// agent's own under way, each with the kind of the latest begun.
pub fn using_tools_in(workspace: Id) -> Vec<(Seat, ToolUse)> {
    let list = running();
    let using = list.iter().filter(|r| r.workspace == workspace && !r.job.waiting);
    using.filter_map(|r| Some((Seat::new((r.job.channel_id, r.job.thread_root), r.job.user_id), r.tools.latest()?))).collect()
}

/// Whether a piece of work is in the workspace `state`.
fn in_workspace(state: &AppState, entry: &Running) -> bool {
    entry.workspace == state.workspace.id
}

/// `GET /api/agent/jobs`: the pieces of work under way in the conversations one is in, in this workspace.
pub async fn list(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> Json<Vec<AgentJob>> {
    Json(running().iter().filter(|r| r.audience.contains(&me.id) && in_workspace(&state, r)).map(|r| r.job.clone()).collect())
}

/// `POST /api/agent/stop`: stops the work under way in a place of this workspace (only a head may). What it did so far
/// comes in onto a branch of its own, and its answer says who stopped it.
pub async fn stop(State(state): State<AppState>, CurrentUser(me): CurrentUser, Json(form): Json<StopAgent>) -> ApiResult<()> {
    crate::access::require_role(&me, polybius_protocol::access::Act::StopAgentWork)?;
    let list = running();
    let here: Vec<&Running> = list
        .iter()
        .filter(|r| in_workspace(&state, r))
        .filter(|r| (r.job.channel_id, r.job.thread_root) == (form.channel_id, form.thread_root))
        .filter(|r| form.id.is_none_or(|id| r.id == id))
        .collect();
    if here.is_empty() {
        return Err(ApiError::NotFound("Nothing is under way there.".into()));
    }
    for entry in here {
        stop_as(entry, &me.display_name);
    }
    tracing::info!("{} stopped the agent's work in channel {}", me.username, form.channel_id);
    Ok(())
}

/// Tells a piece of work that `who` stops it; answers whether that is news (no one had stopped it yet).
fn stop_as(entry: &Running, who: &str) -> bool {
    entry.stop.send_if_modified(|by| {
        if by.is_some() {
            return false;
        }
        *by = Some(who.to_owned());
        true
    })
}

/// In how many places each agent has work under way, by its id: work nobody has stopped yet (waiting ones included),
/// and where all its work is being stopped. The agents with none are left out.
fn work_of_agents(list: &[Running]) -> Vec<AgentWork> {
    let mut agents: std::collections::HashMap<Id, (HashSet<Place>, HashSet<Place>)> = Default::default();
    for entry in list {
        let place = (entry.job.channel_id, entry.job.thread_root);
        let (under_way, stopping) = agents.entry(entry.job.user_id).or_default();
        if entry.stop.borrow().is_none() {
            under_way.insert(place);
        } else {
            stopping.insert(place);
        }
    }
    let count = |places: usize| u32::try_from(places).unwrap_or(u32::MAX);
    let mut all: Vec<AgentWork> = agents
        .into_iter()
        .map(|(user_id, (under_way, stopping))| AgentWork {
            user_id,
            places: count(under_way.len()),
            stopping: count(stopping.difference(&under_way).count()),
        })
        .collect();
    all.sort_by(|a, b| crate::ids::fixed_order(&a.user_id, &b.user_id));
    all
}

/// Stops all of `agent`'s work under way, in every place, as `who`: its turns, waiting ones included, and the subagents
/// and background tasks they run with them. Answers in how many places it stopped something (work already being
/// stopped is left to end).
fn stop_agent_work(list: &[Running], agent: Id, who: &str) -> u32 {
    let mut places = HashSet::new();
    for entry in list.iter().filter(|r| r.job.user_id == agent) {
        if stop_as(entry, who) {
            places.insert((entry.job.channel_id, entry.job.thread_root));
        }
    }
    u32::try_from(places.len()).unwrap_or(u32::MAX)
}

/// `GET /api/agents/work`: in how many places each of this workspace's agents has work under way (a head only, who stops
/// it from the settings).
pub async fn work(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<AgentWork>>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::StopAgentWork)?;
    let agents: HashSet<Id> = crate::auth::all_users(&state.db).await?.iter().filter(|u| u.is_agent).map(|u| u.id).collect();
    Ok(Json(work_of_agents(&running()).into_iter().filter(|w| agents.contains(&w.user_id)).collect()))
}

/// `POST /api/agents/{id}/stop`: stops all of an agent's work under way, in every place (only a head may). Each
/// piece's answer says who stopped it, what it did so far comes in onto a branch of its own, and what it was asked
/// never runs again after a restart, as with any stop.
pub async fn stop_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<StoppedWork>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::StopAgentWork)?;
    let agent = crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))?;
    let places = stop_agent_work(&running(), agent.id, &me.display_name);
    crate::agent_jobs::stop_all(agent.id, &me.display_name);
    tracing::info!("{} stopped the work of {} in {places} places", me.username, agent.username);
    Ok(Json(StoppedWork { places }))
}

/// Stops all of `agent`'s work under way, in every place, as `who` (it is being removed). Answers in how many places it
/// stopped something.
pub fn stop_all_of(agent: Id, who: &str) -> u32 {
    crate::agent_jobs::stop_all(agent, who);
    stop_agent_work(&running(), agent, who)
}

/// Whether `agent` has work under way anywhere.
pub fn agent_at_work(agent: Id) -> bool {
    running().iter().any(|r| r.job.user_id == agent)
}

/// Stops every piece of work under way in a channel's places, as `who` (the channel is being archived or deleted).
/// What each did so far comes in onto a branch of its own, as with any stop.
pub fn stop_in(channel_id: Id, who: &str) {
    for entry in running().iter().filter(|r| r.job.channel_id == channel_id) {
        stop_as(entry, who);
    }
}

/// Whether a piece of work is under way in one of a channel's places.
pub fn under_way_in(channel_id: Id) -> bool {
    running().iter().any(|r| r.job.channel_id == channel_id)
}

/// Stops the agent `agent`'s pieces of work under way in a channel's places, as `who` took it out of the channel: each
/// ends quietly (see `Job::left`), and its session and its work elsewhere go on. What it did there comes in as its
/// session lets go of its copy (see `work::agent_left_channel`).
pub fn stop_agent_in(agent: Id, channel_id: Id, who: &str) {
    for entry in running().iter_mut().filter(|r| r.job.channel_id == channel_id && r.job.user_id == agent) {
        entry.left = true;
        stop_as(entry, who);
    }
}

/// Whether the agent `agent` has a piece of work under way in one of a channel's places.
pub fn agent_under_way_in(agent: Id, channel_id: Id) -> bool {
    running().iter().any(|r| r.job.channel_id == channel_id && r.job.user_id == agent)
}

/// A step, on one line and no longer than `STEP_LENGTH`.
fn shortened(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.chars().count() <= STEP_LENGTH {
        return line.to_owned();
    }
    let kept: String = line.chars().take(STEP_LENGTH - 1).collect();
    format!("{}…", kept.trim_end())
}

/// A path as people read it: from the agent's working folder (`polybius/crates/…`), see `work::view::short_path`.
fn short_path(path: &str) -> String {
    crate::work::view::short_path(path)
}

/// A command as people read it: its first line, without the folder it starts in or its `nice`, its paths from the
/// agent's working folder (see `work::view::short_command`).
fn short_command(command: &str) -> String {
    let mut text = command.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    loop {
        if let Some(rest) = text.strip_prefix("cd ").and_then(|r| r.split_once("&&").map(|(_, rest)| rest.trim_start())) {
            text = rest;
        } else if let Some(rest) = text.strip_prefix("nice ") {
            let rest = rest.trim_start();
            let rest =
                rest.strip_prefix("-n").map_or(rest, |r| r.trim_start().trim_start_matches(|c: char| c.is_ascii_digit()));
            text = rest.trim_start();
        } else {
            break;
        }
    }
    crate::work::view::short_command(text)
}

/// The step, in words, of a harness compacting its agent's context (see `HarnessEvent::Compacting`).
pub const COMPACTING: &str = "Compacting its context";

/// What a tool use is, in words, whatever harness made it: "Reading crates/server/src/work.rs", "Running cargo test".
pub fn step(kind: &ToolKind) -> String {
    let or = |given: &str, otherwise: &str| if given.is_empty() { otherwise.to_owned() } else { given.to_owned() };
    let path = |path: &str| or(&short_path(path), "a file");
    match kind {
        ToolKind::Read { path: file } => format!("Reading {}", path(file)),
        ToolKind::Edit { path: file } => format!("Editing {}", path(file)),
        ToolKind::Write { path: file } => format!("Writing {}", path(file)),
        ToolKind::Shell { command } => format!("Running {}", or(&short_command(command), "a command")),
        ToolKind::Search { pattern } => format!("Searching for {}", or(pattern, "something")),
        ToolKind::Find { pattern } => format!("Looking for {}", or(pattern, "files")),
        ToolKind::Fetch { url } => format!("Reading {}", or(url, "a page")),
        ToolKind::WebSearch { query } => format!("Searching the web for {}", or(query, "something")),
        ToolKind::Subagent { description } => format!("Handing work to a subagent: {}", or(description, "a part of it")),
        ToolKind::Plan { doing } => doing.clone().unwrap_or_else(|| "Planning the work".to_owned()),
        ToolKind::Watch => "Watching a command".to_owned(),
        ToolKind::StopCommand => "Stopping a command".to_owned(),
        ToolKind::Skill { name } => format!("Using the skill {}", or(name, "it has")),
        ToolKind::ToolSearch => "Looking up its tools".to_owned(),
        // (By the name people know from Claude Code, whatever harness names it.)
        ToolKind::Mcp { server, tool } => format!("Using mcp__{server}__{tool}"),
        ToolKind::Other { name } if name.is_empty() => "Working".to_owned(),
        ToolKind::Other { name } => format!("Using {name}"),
    }
}

/// Says in `place` that its agent waits for a place among the agents at work, and why: as many are at work as the
/// server's settings allow (Server → Settings, "Agents at work at once"), and it starts when a place frees up and its
/// turn comes (first come, first served). A
/// notice nobody is notified of: whoever asked is there, waiting.
async fn say_queued(state: &AppState, place: Place, agent: Id) {
    let Ok(Some(agent)) = crate::auth::user_by_id(&state.db, agent).await else { return };
    let said = polybius_protocol::words::words(
        "{agent} waits for a place: as many agents are at work as the server's settings let work at once. It starts \
         when a place frees up and its turn comes.",
    )
    .with("agent", &agent.display_name);
    if let Err(e) = crate::chat::post_quiet_notice(state, place.0, &agent, place.1, &said.into()).await {
        tracing::warn!("Could not say that {} waits for a place: {e}", agent.username);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{m, u};
    use serde_json::{Value, json};

    /// A tool use of Claude Code's, in words (its steps are read through its driver, see `harness::claude_code`).
    fn step(tool: &str, input: &Value) -> String {
        super::step(&crate::harness::claude_code::tool(tool, input))
    }

    /// How many of the agent's own tool uses an event of Claude Code's begins and ends, as its driver reads it.
    fn own_tool_calls(event: &Value) -> (usize, usize) {
        crate::harness::claude_code::tests::own_tools(&crate::harness::claude_code::events(event))
    }

    #[test]
    fn steps_in_words() {
        let read = step("Read", &json!({ "file_path": "/workspace/polybius/crates/server/src/work.rs" }));
        assert_eq!(read, "Reading polybius/crates/server/src/work.rs");
        let run = step("Bash", &json!({ "command": "nice -n 19 cargo test --manifest-path /workspace/polybius/Cargo.toml" }));
        assert_eq!(run, "Running cargo test --manifest-path polybius/Cargo.toml");
        let run = step("Bash", &json!({ "command": "cd /workspace/polybius && nice -n 19 cargo test -q" }));
        assert_eq!(run, "Running cargo test -q");
        assert_eq!(step("Bash", &json!({ "command": "git status\ngit log" })), "Running git status");
        assert_eq!(step("Grep", &json!({ "pattern": "TURN" })), "Searching for TURN");
        assert_eq!(step("Edit", &json!({})), "Editing a file");
        let todos = json!({ "todos": [{ "status": "completed", "activeForm": "Reading" }, { "status": "in_progress", "activeForm": "Running the tests" }] });
        assert_eq!(step("TodoWrite", &todos), "Running the tests");
        assert_eq!(step("mcp__x__y", &json!({})), "Using mcp__x__y");
        assert_eq!(shortened(&"a".repeat(300)).chars().count(), STEP_LENGTH);
    }

    #[test]
    fn tool_kinds_in_words() {
        let words = |kind: ToolKind| super::step(&kind);
        let path = || "/workspace/polybius/Cargo.toml".to_owned();
        assert_eq!(words(ToolKind::Read { path: path() }), "Reading polybius/Cargo.toml");
        assert_eq!(words(ToolKind::Edit { path: path() }), "Editing polybius/Cargo.toml");
        assert_eq!(words(ToolKind::Write { path: String::new() }), "Writing a file");
        assert_eq!(words(ToolKind::Shell { command: "nice -n 19 cargo test".into() }), "Running cargo test");
        assert_eq!(words(ToolKind::Shell { command: String::new() }), "Running a command");
        assert_eq!(words(ToolKind::Search { pattern: "TURN".into() }), "Searching for TURN");
        assert_eq!(words(ToolKind::Find { pattern: String::new() }), "Looking for files");
        assert_eq!(words(ToolKind::Fetch { url: "https://example.com".into() }), "Reading https://example.com");
        assert_eq!(words(ToolKind::WebSearch { query: String::new() }), "Searching the web for something");
        assert_eq!(words(ToolKind::Subagent { description: String::new() }), "Handing work to a subagent: a part of it");
        assert_eq!(words(ToolKind::Plan { doing: Some("Running the tests".into()) }), "Running the tests");
        assert_eq!(words(ToolKind::Plan { doing: None }), "Planning the work");
        assert_eq!(words(ToolKind::Watch), "Watching a command");
        assert_eq!(words(ToolKind::StopCommand), "Stopping a command");
        assert_eq!(words(ToolKind::Skill { name: "release".into() }), "Using the skill release");
        assert_eq!(words(ToolKind::ToolSearch), "Looking up its tools");
        // An MCP server's tool reads the same whatever harness names it.
        let read = ToolKind::Mcp { server: "polybius-workspace".into(), tool: "read".into() };
        assert_eq!(words(read), "Using mcp__polybius-workspace__read");
        assert_eq!(words(ToolKind::Other { name: "LSP".into() }), "Using LSP");
        assert_eq!(words(ToolKind::Other { name: String::new() }), "Working");
    }

    #[test]
    fn own_tool_uses_are_counted() {
        let uses = json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": [
            { "type": "text", "text": "Let me look." },
            { "type": "tool_use", "id": "t1", "name": "Read", "input": {} },
            { "type": "tool_use", "id": "t2", "name": "Bash", "input": {} },
        ] } });
        assert_eq!(own_tool_calls(&uses), (2, 0));
        let result = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1" }] } });
        assert_eq!(own_tool_calls(&result), (0, 1));
        // A subagent's tool uses are its own, not the agent's.
        let subagent = json!({ "type": "assistant", "parent_tool_use_id": "t9", "message": { "content": [
            { "type": "tool_use", "id": "s1", "name": "Read", "input": {} },
        ] } });
        assert_eq!(own_tool_calls(&subagent), (0, 0));
        // A message sent in (its text, not tool results), and anything else, count for nothing.
        assert_eq!(own_tool_calls(&json!({ "type": "user", "message": { "content": "Hello" } })), (0, 0));
        assert_eq!(own_tool_calls(&json!({ "type": "system", "subtype": "init" })), (0, 0));
    }

    #[tokio::test]
    async fn waiting_for_a_place_is_said_once_and_only_for_a_persons_request() {
        let (state, data, _) = crate::agent_tools::tests::workspace("jobs-queued").await;
        let (agent, asker, general) = (u(4), u(1), crate::ids::c(1));
        let said = || async {
            let conn = state.db.conn().await;
            let mut rows = conn
                .query("SELECT COUNT(*) FROM messages WHERE channel_id = ?1 AND body LIKE '%waits for a place%'", [general])
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        let shown = |job: &Job| running().iter().find(|r| r.id == job.id).map(|r| (r.job.queued, r.job.waiting)).unwrap();
        let past = || tokio::time::sleep(SAY_QUEUED_AFTER + std::time::Duration::from_millis(300));
        // (What is said takes its timer and a write after it: on a loaded machine, looked for until it is there, five
        // seconds at most.)
        let said_once = || async {
            for _ in 0..50 {
                if said().await >= 1 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            said().await
        };
        // Polybius's own word (a wake-up): it shows waiting for a place, and nothing is said in the place; nor for a
        // person's request whose wait is over before it would be said.
        let told = Job::unseen(&state, (general, None), agent, asker);
        told.queued(false);
        assert_eq!(shown(&told), (true, true));
        let asked = Job::unseen(&state, (general, None), agent, asker);
        asked.queued(true);
        asked.started();
        past().await;
        assert_eq!(said().await, 0, "nothing said for Polybius's word, nor for a short wait");
        told.started();
        assert_eq!(shown(&told), (false, false), "started, it waits no more");
        // The same request waiting again, longer: said now (the short wait's timer spoke for nothing), once, however
        // often it waits again.
        asked.queued(true);
        asked.queued(true);
        past().await;
        assert_eq!(said_once().await, 1);
        asked.started();
        asked.queued(true);
        past().await;
        assert_eq!(said().await, 1, "once is enough");
        drop((told, asked));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_a_head_stops_the_work() {
        let user = |id: Id, head: bool| -> polybius_protocol::User {
            let role = if head { "head" } else { "member" };
            serde_json::from_value(
                json!({ "id": id, "username": format!("u{id}"), "display_name": format!("U{id}"), "role": role }),
            )
            .unwrap()
        };
        // Work asked for by a member, in a place of its own.
        let (channel_id, asker, admin) = (crate::ids::c(987_001), u(41), u(42));
        let (sender, stopped) = watch::channel(None);
        let job = AgentJob {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            channel_id,
            thread_root: None,
            user_id: u(40),
            asker_id: asker,
            started_at: 0,
            step: String::new(),
            waiting: false,
            queued: false,
        };
        let id = job.id;
        let (state, data, _) = crate::deploy::tests::people("jobs-stop").await;
        // (Another workspace's work.)
        let (elsewhere, _) = watch::channel(None);
        let mut other = job.clone();
        other.id = NEXT.fetch_add(1, Ordering::Relaxed);
        other.channel_id = crate::ids::c(9005);
        let other_id = other.id;
        running().push(Running {
            id,
            workspace: state.workspace.id,
            job,
            audience: vec![asker, admin],
            tools: OwnTools::default(),
            stop: sender,
            left: false,
            queue: QueueSaid::Not,
        });
        running().push(Running {
            id: other_id,
            workspace: crate::ids::w(2),
            job: other,
            audience: vec![asker, admin],
            tools: OwnTools::default(),
            stop: elsewhere,
            left: false,
            queue: QueueSaid::Not,
        });
        let form = || Json(StopAgent { channel_id, thread_root: None, id: None });
        // Not even the one who asked for it.
        let denied = stop(State(state.clone()), CurrentUser(user(asker, false)), form()).await;
        assert!(matches!(denied, Err(ApiError::Forbidden(_))));
        assert_eq!(*stopped.borrow(), None);
        // Only the workspace's own work is listed, and stopped, there.
        let listed = list(State(state.clone()), CurrentUser(user(asker, false))).await.0;
        assert!(listed.iter().any(|j| j.id == id) && listed.iter().all(|j| j.id != other_id));
        let there = Json(StopAgent { channel_id: crate::ids::c(9005), thread_root: None, id: None });
        let refused = stop(State(state.clone()), CurrentUser(user(admin, true)), there).await;
        assert!(matches!(refused, Err(ApiError::NotFound(_))));
        stop(State(state.clone()), CurrentUser(user(admin, true)), form()).await.unwrap();
        assert_eq!(stopped.borrow().as_deref(), Some(format!("U{admin}").as_str()));
        running().retain(|r| r.id != id && r.id != other_id);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_stops_all_of_an_agents_work() {
        // (A list of its own: other tests use the server's.)
        let piece = |agent: Id, channel_id: Id, thread_root: Option<i64>, waiting: bool| {
            let thread_root = thread_root.map(crate::ids::m);
            let (stop, stopped) = watch::channel(None);
            let job = AgentJob {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                channel_id,
                thread_root,
                user_id: agent,
                asker_id: u(41),
                started_at: 0,
                step: String::new(),
                waiting,
                queued: false,
            };
            let audience = vec![u(41)];
            let tools = OwnTools::default();
            (Running { id: job.id, workspace: u(1), job, audience, tools, stop, left: false, queue: QueueSaid::Not }, stopped)
        };
        // Agent 40 at work in two places (one with a second piece waiting its turn there), agent 50 in one.
        let (a, a_stopped) = piece(u(40), crate::ids::c(7), None, false);
        let (b, b_stopped) = piece(u(40), crate::ids::c(8), Some(80), false);
        let (c, c_stopped) = piece(u(40), crate::ids::c(8), Some(80), true);
        let (d, d_stopped) = piece(u(50), crate::ids::c(7), Some(70), false);
        let list = vec![a, b, c, d];
        let shown = |agent: Id| work_of_agents(&list).into_iter().find(|w| w.user_id == agent);
        assert_eq!(shown(u(40)), Some(AgentWork { user_id: u(40), places: 2, stopping: 0 }));
        assert_eq!(stop_agent_work(&list, u(40), "Ada"), 2);
        for stopped in [&a_stopped, &b_stopped, &c_stopped] {
            assert_eq!(stopped.borrow().as_deref(), Some("Ada"));
        }
        // The other agent's work goes on.
        assert_eq!(*d_stopped.borrow(), None);
        assert_eq!(shown(u(40)), Some(AgentWork { user_id: u(40), places: 0, stopping: 2 }));
        assert_eq!(shown(u(50)), Some(AgentWork { user_id: u(50), places: 1, stopping: 0 }));
        // Work being stopped already is not stopped again: nothing new to stop.
        assert_eq!(stop_agent_work(&list, u(40), "Bo"), 0);
        assert_eq!(a_stopped.borrow().as_deref(), Some("Ada"));
        // Only a head sees where the agents' work stands.
        let member: polybius_protocol::User =
            serde_json::from_value(json!({ "id": u(41), "username": "u41", "display_name": "U41", "role": "member" })).unwrap();
        let (state, data, _) = crate::deploy::tests::people("jobs-work").await;
        assert!(matches!(work(State(state.clone()), CurrentUser(member)).await, Err(ApiError::Forbidden(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn session_ids_are_uuids() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert_ne!(id, new_session_id());
    }

    #[tokio::test]
    async fn what_a_session_read_never_goes_back() {
        let folder = std::env::temp_dir().join(format!("polybius-keep-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = crate::db::Db::open(&folder.join("workspace.db").to_string_lossy()).await.unwrap();
        // (What a session read: the message numbered `n` before identifiers, posted at the moment `n`.)
        let seen = |n| Some(MessageAt { id: m(n), at: n });
        let place = (crate::ids::c(3), Some(m(4)));
        assert_eq!(session(&db, place, u(7)).await.map(|s| s.id), None);
        keep(&db, place, u(7), "one", None, 50).await;
        assert_eq!(session(&db, place, u(7)).await.map(|s| (s.seen, s.seen_at)), Some((None, 50)));
        keep(&db, place, u(7), "one", seen(10), 100).await;
        keep(&db, place, u(7), "one", seen(8), 90).await;
        let kept = session(&db, place, u(7)).await.unwrap();
        assert_eq!((kept.seen, kept.seen_at), (seen(10), 100));
        keep(&db, place, u(7), "one", seen(12), 120).await;
        assert_eq!(session(&db, place, u(7)).await.unwrap().seen, seen(12));
        // A new session has read only what it was given.
        keep(&db, place, u(7), "two", seen(9), 130).await;
        let kept = session(&db, place, u(7)).await.unwrap();
        assert_eq!((kept.id.as_str(), kept.seen), ("two", seen(9)));
        // Another agent's marks in the same place are its own, and so are the agent's in another.
        keep(&db, place, u(8), "other", seen(3), 140).await;
        assert_eq!(session(&db, place, u(7)).await.unwrap().id, "two");
        assert_eq!(session(&db, place, u(8)).await.unwrap().seen, seen(3));
        keep(&db, (crate::ids::c(3), None), u(7), "two", seen(2), 150).await;
        assert_eq!(session(&db, (crate::ids::c(3), None), u(7)).await.unwrap().seen, seen(2));
        assert_eq!(session(&db, place, u(7)).await.unwrap().seen, seen(9));
        // Each agent's one session, kept until a head starts it anew.
        assert_eq!(agent_session(&db, u(7)).await, None);
        keep_agent_session(&db, u(7), "s-7", None).await;
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT started_at FROM agent_session WHERE agent_id = ?1", [u(7)]).await.unwrap();
        let started_before: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);
        drop(conn);
        // Backfilling the harness for the same session_id preserves started_at.
        keep_agent_session(&db, u(7), "s-7", Some(crate::harness::Kind::ClaudeCode)).await;
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT started_at FROM agent_session WHERE agent_id = ?1", [u(7)]).await.unwrap();
        let started_after: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);
        drop(conn);
        assert_eq!(started_before, started_after);
        keep_agent_session(&db, u(8), "s-8", Some(crate::harness::Kind::Antigravity)).await;
        assert_eq!(agent_session(&db, u(7)).await.as_deref(), Some("s-7"));
        assert_eq!(agent_session_entry(&db, u(8)).await, Some(("s-8".into(), Some(crate::harness::Kind::Antigravity))));
        forget_agent_session(&db, u(7)).await;
        assert_eq!((agent_session(&db, u(7)).await, agent_session(&db, u(8)).await.as_deref()), (None, Some("s-8")));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
