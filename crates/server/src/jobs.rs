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
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentJob, AgentWork, Channel, Event, Id, StopAgent, StoppedWork, ToolUse};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    harness::{HarnessEvent, OwnTools, Protocol, ToolKind},
    layout::Layout,
};

/// Where the agent is asked: the conversation, and the thread in it (none for a direct conversation's own flow).
pub type Place = (Id, Option<Id>);

/// An agent's seat in a place: each agent has its own session there (live, kept, or a piece of work under way), beside
/// other agents' (two agents asked in one thread, or talking in their own direct conversation, each keep theirs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Seat {
    pub place: Place,
    pub agent: Id,
}

impl Seat {
    pub fn new(place: Place, agent: Id) -> Self {
        Self { place, agent }
    }

    /// The conversation it is in.
    pub fn channel(&self) -> Id {
        self.place.0
    }
}

/// What the agent is told of its sessions, besides its instructions.
pub const CONTINUING: &str = "Each place where you are asked (a channel's thread, a direct conversation) is one session \
     of yours that goes on: each new request there comes as a notice of what is new since you last read the place, which \
     you read with `read`, your own answers included as they were posted (when someone stopped your work, it failed, or it \
     was cut short, Polybius says so in a notice of its own, never in your name, as it says where your changes went); \
     without your workspace tools, it brings what was said since instead. Carry on from where you left off. Polybius \
     manages your context, not Claude Code: when it nears full you are told to save what matters and write a handoff, \
     then to call `rollover` (it rolls over by itself just before full); `session` shows how full it is.";

/// The longest step shown, in characters.
const STEP_LENGTH: usize = 120;

/// A place's session, as kept: its harness's id for it, the newest message it has read, and when it read them.
pub struct Session {
    pub id: String,
    pub seen: Id,
    pub seen_at: i64,
}

/// The session the agent `agent` keeps for a place, if any (each agent has its own there).
pub async fn session(db: &crate::db::Db, place: Place, agent: Id) -> Option<Session> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT session_id, seen, seen_at FROM agent_sessions WHERE channel_id = ?1 AND thread_root = ?2 AND agent_id = ?3",
            (place.0, place.1.unwrap_or(0), agent),
        )
        .await
        .ok()?;
    let row = rows.next().await.ok()??;
    Some(Session { id: row.get(0).ok()?, seen: row.get(1).ok()?, seen_at: row.get(2).ok()? })
}

/// Keeps the agent `agent`'s session in a place, read up to the message `seen` at the time `seen_at`. What the same
/// session has read never goes back: a message sent in earlier may be kept after a later one.
pub async fn keep(db: &crate::db::Db, place: Place, agent: Id, id: &str, seen: Id, seen_at: i64) {
    let (seen, seen_at) = match session(db, place, agent).await {
        Some(kept) if kept.id == id && kept.seen > seen => (kept.seen, kept.seen_at),
        _ => (seen, seen_at),
    };
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_sessions (channel_id, thread_root, agent_id, session_id, seen, seen_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (place.0, place.1.unwrap_or(0), agent, id, seen, seen_at, crate::db::now()),
        )
        .await;
    if let Err(e) = kept {
        tracing::error!("Could not keep the agent's session in channel {}: {e}", place.0);
    }
}

/// How many pieces of work in a row failed in each place, for each agent (begun, then failed on their own: not
/// stopped).
static FAILED: LazyLock<Mutex<std::collections::HashMap<(Place, Id), u32>>> = LazyLock::new(Default::default);

/// Notes how a piece of work in `place` ended. Three failures in a row there (a session too long to go on, say, or one
/// a broken run left unusable) and the place's session is forgotten: the next piece of work starts a fresh one, with
/// the whole conversation, rather than failing again and again.
pub async fn ended(db: &crate::db::Db, place: Place, agent: Id, failed: bool) {
    let again = {
        let mut counts = FAILED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !failed {
            counts.remove(&(place, agent));
            return;
        }
        let count = counts.entry((place, agent)).or_insert(0);
        *count += 1;
        let again = *count >= 3;
        if again {
            counts.remove(&(place, agent));
        }
        again
    };
    if again {
        tracing::warn!("The agent's session in channel {} failed three times in a row: the next starts anew", place.0);
        forget(db, place, agent).await;
    }
}

/// Forgets the agent `agent`'s session in a place: its next piece of work there starts a fresh one (after three
/// failures in a row, or a rollover, see `rollover`).
pub async fn forget(db: &crate::db::Db, place: Place, agent: Id) {
    let conn = db.conn().await;
    let forgotten = conn
        .execute(
            "DELETE FROM agent_sessions WHERE channel_id = ?1 AND thread_root = ?2 AND agent_id = ?3",
            (place.0, place.1.unwrap_or(0), agent),
        )
        .await;
    if let Err(e) = forgotten {
        tracing::error!("Could not forget the agent's session in channel {}: {e}", place.0);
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
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// A piece of work under way, as the server keeps it: what its members see, who they are, the agent's own tool uses
/// under way in it, and how to stop it (the name of who stopped it, once someone has).
struct Running {
    id: u64,
    job: AgentJob,
    audience: Vec<Id>,
    tools: OwnTools,
    stop: watch::Sender<Option<String>>,
}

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
    /// The subagents its work runs, as last kept (see `under_way`).
    subagents: Mutex<Vec<crate::under_way::Subagent>>,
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
        };
        state.live.send(Some(audience.clone()), Event::AgentJob(job.clone()));
        running().push(Running { id, job, audience, tools: OwnTools::default(), stop });
        Self { id, place, agent, subagents: Mutex::default(), state: state.clone(), stop: stopped }
    }

    /// Keeps the subagents its work runs as they change (see `under_way`): what is cut off is said once the server is
    /// back, whatever stopped it.
    pub async fn note_subagents(&self) {
        let now = crate::under_way::running_in(self.seat());
        let changed = {
            let mut kept = self.subagents.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = *kept != now;
            if changed {
                kept.clone_from(&now);
            }
            changed
        };
        if changed {
            crate::under_way::subagents(&self.state.db, self.agent, self.place, &now).await;
        }
    }

    /// Counts what one of its requests to the model took (see `usage`).
    pub async fn spent(&self, spent: &crate::harness::Spent) {
        crate::usage::spent(&self.state.db, self.agent, self.place, spent).await;
    }

    /// Where the work is.
    pub fn place(&self) -> Place {
        self.place
    }

    /// Its agent's seat in its place.
    pub fn seat(&self) -> Seat {
        Seat::new(self.place, self.agent)
    }

    /// Its number, as its members are shown it (`AgentJob::id`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Stops it, as `who`, as stopping it from the settings would.
    pub fn stop(&self, who: &str) {
        if let Some(entry) = running().iter().find(|r| r.id == self.id) {
            stop_as(entry, who);
        }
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

    /// What its harness said of the agent's own tool uses: one began, or ended (its result came back).
    pub fn tools(&self, event: &HarnessEvent) {
        if let Some(entry) = running().iter_mut().find(|r| r.id == self.id) {
            entry.tools.took(event);
        }
    }

    /// It waits for another piece of work to finish first.
    pub fn waiting(&self) {
        self.update(|job| job.waiting = true);
    }

    /// It starts, after waiting if it had to: then its clock starts now.
    pub fn started(&self) {
        self.update(|job| {
            if job.waiting {
                job.waiting = false;
                job.started_at = crate::db::now();
            }
        });
    }

    /// What it was doing last.
    pub fn last_step(&self) -> String {
        running().iter().find(|r| r.id == self.id).map(|r| r.job.step.clone()).unwrap_or_default()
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

/// Whether a piece of work is under way at `seat` (waiting its turn or not).
pub fn at_work_at(seat: Seat) -> bool {
    running().iter().any(|r| Seat::new((r.job.channel_id, r.job.thread_root), r.job.user_id) == seat)
}

/// The seats where a piece of work under way, not waiting its turn, has a tool use of the agent's own under way, each
/// with the kind of the latest begun.
pub fn using_tools() -> Vec<(Seat, ToolUse)> {
    let list = running();
    let using = list.iter().filter(|r| !r.job.waiting);
    using.filter_map(|r| Some((Seat::new((r.job.channel_id, r.job.thread_root), r.job.user_id), r.tools.latest()?))).collect()
}

/// Whether a piece of work is in the workspace `state` (by its conversation's number: see `accounts::ID_SPAN`).
fn in_workspace(state: &AppState, entry: &Running) -> bool {
    crate::accounts::workspace_of_id(entry.job.channel_id) == state.workspace.id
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
    let mut agents: std::collections::BTreeMap<Id, (HashSet<Place>, HashSet<Place>)> = Default::default();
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
    agents
        .into_iter()
        .map(|(user_id, (under_way, stopping))| AgentWork {
            user_id,
            places: count(under_way.len()),
            stopping: count(stopping.difference(&under_way).count()),
        })
        .collect()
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

/// How long a harness told to cancel its turn (see `harness::Protocol::cancel`) has to end before it is killed.
const CANCEL_GRACE: Duration = Duration::from_secs(3);

/// How a harness's run ended.
pub enum Ended {
    /// It finished on its own (well or not).
    Exited,
    /// Someone stopped it: their name.
    Stopped(String),
    /// It took longer than it may.
    TimedOut,
}

/// What a harness's run came to, read from its events.
pub struct Run {
    /// The harness that ran it (its name says what went wrong).
    pub harness: crate::harness::Kind,
    /// Its turn's end, if it got that far: its answer as the harness gave it, and whether it failed.
    pub result: Option<(String, bool)>,
    /// Whether its session began: the harness says so first thing, once it has loaded (or made) the session.
    pub began: bool,
    /// The end of what it wrote on its error output.
    pub stderr: String,
    pub ended: Ended,
}

impl Run {
    /// Whether it ended before its session began: one that could not be resumed (gone, or broken), or a harness that
    /// could not start at all.
    pub fn never_began(&self) -> bool {
        matches!(self.ended, Ended::Exited) && !self.began
    }

    /// Its answer, or what went wrong (`limit`: how long it may take, in words).
    pub fn answer(&self, limit: &str) -> Result<String, String> {
        match (&self.ended, &self.result) {
            (Ended::TimedOut, _) => Err(format!("the work took more than {limit}, so it was stopped")),
            (Ended::Stopped(who), _) => Err(format!("{who} stopped it")),
            (Ended::Exited, Some((text, false))) => Ok(text.trim().to_owned()),
            (Ended::Exited, Some((said, true))) => Err(format!(
                "{} answered with an error: {}",
                self.harness.name(),
                if said.is_empty() { "unknown" } else { said }
            )),
            (Ended::Exited, None) => Err(format!(
                "{} failed: {}",
                self.harness.name(),
                self.stderr.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no output")
            )),
        }
    }

    /// Whether it failed for want of room, as its harness said (see `rollover::overflowed`).
    pub fn overflowed(&self) -> bool {
        matches!((&self.ended, &self.result), (Ended::Exited, Some((said, true))) if crate::rollover::overflowed(said))
    }

    /// Who stopped it, if someone did.
    pub fn stopped_by(&self) -> Option<&str> {
        match &self.ended {
            Ended::Stopped(who) => Some(who),
            _ => None,
        }
    }
}

/// Follows a run of the harness `harness`, its input written and its output read through `protocol` (see `harness`):
/// writes what it is asked (`input`, after what its protocol writes first), reads its events as they come, tells
/// `job`'s members each step it takes, and keeps its result. A harness that speaks over its input too (`duplex`) keeps
/// it open until its turn ends, for what its protocol writes back (the handshake's steps, the answers to its requests,
/// decided through `answers`: refused without them); any other has its input closed once what it is asked is written.
/// It is killed if someone stops `job` (a duplex harness is first told to cancel its turn, and given a moment), or after
/// `timeout` (if any). `layout` says where the agent's container showed the workspace before its view (see
/// `work::view`): the paths shown leave out its working folder, and that.
#[allow(clippy::too_many_arguments)]
pub async fn follow(
    mut child: tokio::process::Child,
    harness: crate::harness::Kind,
    mut protocol: Box<dyn Protocol>,
    input: &str,
    answers: Option<crate::harness::Answers>,
    job: &Job,
    layout: &Layout,
    timeout: Option<Duration>,
) -> Run {
    // What it says on its error output is read alongside (so it never waits on a full pipe), its end kept.
    let stderr = child.stderr.take().map(|mut stream| {
        tokio::spawn(async move {
            let mut kept = Vec::new();
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stream.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                kept.extend_from_slice(&buffer[..n]);
                if kept.len() > 16 * 1024 {
                    kept.drain(..kept.len() - 8 * 1024);
                }
            }
            String::from_utf8_lossy(&kept).into_owned()
        })
    });
    // Its input is written in order by a task of its own, and closed when `write` goes.
    let (write, mut to_write) = mpsc::unbounded_channel::<Vec<u8>>();
    if let Some(mut stdin) = child.stdin.take() {
        tokio::spawn(async move {
            while let Some(bytes) = to_write.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
    }
    let mut first = protocol.opening();
    // (Stamped with the server's time, as everything put into an agent's context.)
    first.extend(protocol.input(&crate::whereabouts::as_written(input)));
    let _ = write.send(first);
    let duplex = protocol.duplex();
    let mut write = duplex.then_some(write);
    let mut result = None;
    let mut began = false;
    // The decisions on its requests, as they come.
    let (decided, mut decisions) = mpsc::unbounded_channel::<(String, bool)>();
    let stdout = child.stdout.take();
    let reading = async {
        let Some(stdout) = stdout else { return };
        let mut lines = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut said = protocol.noted();
        loop {
            for event in said.drain(..) {
                crate::subagents::took(job.seat(), &event);
                if matches!(event, HarnessEvent::Subagent(_) | HarnessEvent::Tool { .. } | HarnessEvent::ToolDone { .. }) {
                    job.note_subagents().await;
                }
                match event {
                    HarnessEvent::Began => began = true,
                    // Each step, its own or a subagent's; its own tool uses are kept until their results come.
                    HarnessEvent::Tool { ref kind, .. } => {
                        job.tools(&event);
                        job.step(&step(kind, layout));
                    }
                    HarnessEvent::ToolDone { .. } => job.tools(&event),
                    // Its context, measured (see `rollover`): a notice waits for its next input (this one has had its
                    // own); the safety net rolls it over once it ends.
                    HarnessEvent::Usage { context } => {
                        if let crate::rollover::Due::Notice(words) = crate::rollover::measured(job.seat(), context) {
                            crate::rollover::queue_note(job.seat(), &words);
                        }
                    }
                    HarnessEvent::Window { tokens } => crate::rollover::reported(job.seat(), tokens),
                    HarnessEvent::Spent(spent) => job.spent(&spent).await,
                    // Its own request: decided meanwhile (refused when nobody decides), and answered.
                    HarnessEvent::Ask(ask) => {
                        let (answers, decided) = (answers.clone(), decided.clone());
                        tokio::spawn(async move {
                            let allowed = match &answers {
                                Some(answers) => answers.decide(&ask).await,
                                None => false,
                            };
                            let _ = decided.send((ask.id, allowed));
                        });
                    }
                    // The result is the last event: what comes after it (a command it left running that holds the
                    // output open, say) is not waited for.
                    HarnessEvent::Result { text, is_error } => {
                        result = Some((text, is_error));
                        return;
                    }
                    // (The rest says nothing more to a run once.)
                    _ => {}
                }
            }
            if protocol.ended() {
                return;
            }
            line.clear();
            tokio::select! {
                read = lines.read_until(b'\n', &mut line) => {
                    match read {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    // (A line that is not text is no event, a warning's say.)
                    let Ok(text) = std::str::from_utf8(&line) else { continue };
                    said = protocol.read(text);
                }
                Some((ask, allowed)) = decisions.recv() => {
                    let answer = protocol.answer(&ask, allowed);
                    if let Some(write) = &write {
                        let _ = write.send(answer);
                    }
                    said = protocol.noted();
                }
            }
            let outgoing = protocol.outgoing();
            if let Some(write) = write.as_ref().filter(|_| !outgoing.is_empty()) {
                let _ = write.send(outgoing);
            }
        }
    };
    let ended = tokio::select! {
        () = reading => Ended::Exited,
        who = job.stopped() => Ended::Stopped(who),
        () = async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
                None => std::future::pending().await,
            }
        } => Ended::TimedOut,
    };
    // (Its subagents end with it.)
    crate::subagents::ended(job.seat());
    // Stopped, a harness that can cancel its turn is told so first, its input closed after, and given a moment to end
    // cleanly (its session kept whole for the next piece of work).
    let cancel = if matches!(ended, Ended::Stopped(_)) { protocol.cancel() } else { Vec::new() };
    let cancelled = !cancel.is_empty() && write.as_ref().is_some_and(|sender| sender.send(cancel).is_ok());
    // Its input closes: a duplex harness ends with it.
    write.take();
    if cancelled {
        let _ = tokio::time::timeout(CANCEL_GRACE, child.wait()).await;
    }
    if !matches!(ended, Ended::Exited) {
        let _ = child.start_kill();
    }
    // Its result came, or its output ended: it exits now (or is made to).
    if tokio::time::timeout(Duration::from_secs(30), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    let stderr = match stderr {
        Some(task) => tokio::time::timeout(Duration::from_secs(5), task).await.ok().and_then(Result::ok).unwrap_or_default(),
        None => String::new(),
    };
    Run { harness, result, began, stderr, ended }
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
fn short_path(path: &str, layout: &Layout) -> String {
    crate::work::view::short_path(path, layout)
}

/// A command as people read it: its first line, without the folder it starts in or its `nice`, its paths from the
/// agent's working folder (see `work::view::short_command`).
fn short_command(command: &str, layout: &Layout) -> String {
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
    crate::work::view::short_command(text, layout)
}

/// What a tool use is, in words, whatever harness made it: "Reading crates/server/src/work.rs", "Running cargo test".
pub fn step(kind: &ToolKind, layout: &Layout) -> String {
    let or = |given: &str, otherwise: &str| if given.is_empty() { otherwise.to_owned() } else { given.to_owned() };
    let path = |path: &str| or(&short_path(path, layout), "a file");
    match kind {
        ToolKind::Read { path: file } => format!("Reading {}", path(file)),
        ToolKind::Edit { path: file } => format!("Editing {}", path(file)),
        ToolKind::Write { path: file } => format!("Writing {}", path(file)),
        ToolKind::Shell { command } => format!("Running {}", or(&short_command(command, layout), "a command")),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A tool use of Claude Code's, in words (its steps are read through its driver, see `harness::claude_code`).
    fn step(tool: &str, input: &Value, layout: &Layout) -> String {
        super::step(&crate::harness::claude_code::tool(tool, input), layout)
    }

    /// How many of the agent's own tool uses an event of Claude Code's begins and ends, as its driver reads it.
    fn own_tool_calls(event: &Value) -> (usize, usize) {
        crate::harness::claude_code::tests::own_tools(&crate::harness::claude_code::events(event))
    }

    /// A run of Claude Code's that ended with `result` (its last event, as it wrote it), as its driver reads it.
    fn run_of(result: Option<Value>, began: bool, ended: Ended) -> Run {
        let result = result.and_then(|event| {
            let mut event = event;
            event["type"] = "result".into();
            crate::harness::claude_code::events(&event).into_iter().find_map(|e| match e {
                HarnessEvent::Result { text, is_error } => Some((text, is_error)),
                _ => None,
            })
        });
        Run { harness: crate::harness::Kind::ClaudeCode, result, began, stderr: String::new(), ended }
    }

    #[test]
    fn steps_in_words() {
        let data = &Layout::legacy("/srv/space");
        let read = step("Read", &json!({ "file_path": "/workspace/polybius/crates/server/src/work.rs" }), data);
        assert_eq!(read, "Reading polybius/crates/server/src/work.rs");
        // (By the path its container showed before, too.)
        let read = step("Read", &json!({ "file_path": "/srv/space/agent/work/polybius/crates/server/src/work.rs" }), data);
        assert_eq!(read, "Reading polybius/crates/server/src/work.rs");
        let run =
            step("Bash", &json!({ "command": "nice -n 19 cargo test --manifest-path /workspace/polybius/Cargo.toml" }), data);
        assert_eq!(run, "Running cargo test --manifest-path polybius/Cargo.toml");
        let run = step("Bash", &json!({ "command": "cd /srv/space/agent/work/polybius && nice -n 19 cargo test -q" }), data);
        assert_eq!(run, "Running cargo test -q");
        assert_eq!(step("Bash", &json!({ "command": "git status\ngit log" }), data), "Running git status");
        assert_eq!(step("Grep", &json!({ "pattern": "TURN" }), data), "Searching for TURN");
        assert_eq!(step("Edit", &json!({}), data), "Editing a file");
        let todos = json!({ "todos": [{ "status": "completed", "activeForm": "Reading" }, { "status": "in_progress", "activeForm": "Running the tests" }] });
        assert_eq!(step("TodoWrite", &todos, data), "Running the tests");
        assert_eq!(step("mcp__x__y", &json!({}), data), "Using mcp__x__y");
        assert_eq!(shortened(&"a".repeat(300)).chars().count(), STEP_LENGTH);
    }

    #[test]
    fn tool_kinds_in_words() {
        let data = &Layout::legacy("/srv/space");
        let words = |kind: ToolKind| super::step(&kind, data);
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
    async fn only_a_head_stops_the_work() {
        let user = |id: Id, head: bool| -> polybius_protocol::User {
            let role = if head { "head" } else { "member" };
            serde_json::from_value(
                json!({ "id": id, "username": format!("u{id}"), "display_name": format!("U{id}"), "role": role }),
            )
            .unwrap()
        };
        // Work asked for by a member, in a place of its own.
        let (channel_id, asker, admin) = (987_001, 41, 42);
        let (sender, stopped) = watch::channel(None);
        let job = AgentJob {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            channel_id,
            thread_root: None,
            user_id: 40,
            asker_id: asker,
            started_at: 0,
            step: String::new(),
            waiting: false,
        };
        let id = job.id;
        // (Another workspace's work, in a place numbered in its own range.)
        let (elsewhere, _) = watch::channel(None);
        let mut other = job.clone();
        other.id = NEXT.fetch_add(1, Ordering::Relaxed);
        other.channel_id = crate::accounts::ID_SPAN + 5;
        let other_id = other.id;
        running().push(Running { id, job, audience: vec![asker, admin], tools: OwnTools::default(), stop: sender });
        running().push(Running {
            id: other_id,
            job: other,
            audience: vec![asker, admin],
            tools: OwnTools::default(),
            stop: elsewhere,
        });
        let (state, data, _) = crate::deploy::tests::people("jobs-stop").await;
        let form = || Json(StopAgent { channel_id, thread_root: None, id: None });
        // Not even the one who asked for it.
        let denied = stop(State(state.clone()), CurrentUser(user(asker, false)), form()).await;
        assert!(matches!(denied, Err(ApiError::Forbidden(_))));
        assert_eq!(*stopped.borrow(), None);
        // Only the workspace's own work is listed, and stopped, there.
        let listed = list(State(state.clone()), CurrentUser(user(asker, false))).await.0;
        assert!(listed.iter().any(|j| j.id == id) && listed.iter().all(|j| j.id != other_id));
        let there = Json(StopAgent { channel_id: crate::accounts::ID_SPAN + 5, thread_root: None, id: None });
        let refused = stop(State(state.clone()), CurrentUser(user(admin, true)), there).await;
        assert!(matches!(refused, Err(ApiError::NotFound(_))));
        stop(State(state.clone()), CurrentUser(user(admin, true)), form()).await.unwrap();
        assert_eq!(stopped.borrow().as_deref(), Some("U42"));
        running().retain(|r| r.id != id && r.id != other_id);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_stops_all_of_an_agents_work() {
        // (A list of its own: other tests use the server's.)
        let piece = |agent: Id, channel_id: Id, thread_root: Option<Id>, waiting: bool| {
            let (stop, stopped) = watch::channel(None);
            let job = AgentJob {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                channel_id,
                thread_root,
                user_id: agent,
                asker_id: 41,
                started_at: 0,
                step: String::new(),
                waiting,
            };
            (Running { id: job.id, job, audience: vec![41], tools: OwnTools::default(), stop }, stopped)
        };
        // Agent 40 at work in two places (one with a second piece waiting its turn there), agent 50 in one.
        let (a, a_stopped) = piece(40, 7, None, false);
        let (b, b_stopped) = piece(40, 8, Some(80), false);
        let (c, c_stopped) = piece(40, 8, Some(80), true);
        let (d, d_stopped) = piece(50, 7, Some(70), false);
        let list = vec![a, b, c, d];
        let shown = |agent: Id| work_of_agents(&list).into_iter().find(|w| w.user_id == agent);
        assert_eq!(shown(40), Some(AgentWork { user_id: 40, places: 2, stopping: 0 }));
        assert_eq!(stop_agent_work(&list, 40, "Ada"), 2);
        for stopped in [&a_stopped, &b_stopped, &c_stopped] {
            assert_eq!(stopped.borrow().as_deref(), Some("Ada"));
        }
        // The other agent's work goes on.
        assert_eq!(*d_stopped.borrow(), None);
        assert_eq!(shown(40), Some(AgentWork { user_id: 40, places: 0, stopping: 2 }));
        assert_eq!(shown(50), Some(AgentWork { user_id: 50, places: 1, stopping: 0 }));
        // Work being stopped already is not stopped again: nothing new to stop.
        assert_eq!(stop_agent_work(&list, 40, "Bo"), 0);
        assert_eq!(a_stopped.borrow().as_deref(), Some("Ada"));
        // Only a head sees where the agents' work stands.
        let member: polybius_protocol::User =
            serde_json::from_value(json!({ "id": 41, "username": "u41", "display_name": "U41", "role": "member" })).unwrap();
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

    #[test]
    fn runs_that_never_began() {
        let run = |result: Option<Value>, began| run_of(result, began, Ended::Exited);
        // A session that is gone: an error, before the session began.
        assert!(
            run(Some(json!({ "type": "result", "is_error": true, "errors": ["No conversation found"] })), false).never_began()
        );
        assert!(run(None, false).never_began());
        // Work that went wrong after it began (the service failing, say) is not done again in a new session.
        assert!(!run(Some(json!({ "is_error": true })), true).never_began());
        assert!(!run(Some(json!({ "is_error": false, "result": "ok" })), true).never_began());
        // Nor is work someone stopped.
        let stopped = run_of(None, false, Ended::Stopped("Ada".into()));
        assert!(!stopped.never_began());
        let gone = run(Some(json!({ "is_error": true, "errors": ["No conversation found"] })), false);
        assert_eq!(gone.answer("3 hours").unwrap_err(), "Claude Code answered with an error: No conversation found");
    }

    #[tokio::test]
    async fn what_a_session_read_never_goes_back() {
        let folder = std::env::temp_dir().join(format!("polybius-keep-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = crate::db::Db::open(&folder.join("polybius.db").to_string_lossy()).await.unwrap();
        let place = (3, Some(4));
        keep(&db, place, 7, "one", 10, 100).await;
        keep(&db, place, 7, "one", 8, 90).await;
        let kept = session(&db, place, 7).await.unwrap();
        assert_eq!((kept.seen, kept.seen_at), (10, 100));
        keep(&db, place, 7, "one", 12, 120).await;
        assert_eq!(session(&db, place, 7).await.unwrap().seen, 12);
        // A new session has read only what it was given.
        keep(&db, place, 7, "two", 9, 130).await;
        let kept = session(&db, place, 7).await.unwrap();
        assert_eq!((kept.id.as_str(), kept.seen), ("two", 9));
        // Another agent's session in the same place is its own, and forgetting one leaves the other.
        keep(&db, place, 8, "other", 3, 140).await;
        assert_eq!(session(&db, place, 7).await.unwrap().id, "two");
        forget(&db, place, 8).await;
        assert!(session(&db, place, 8).await.is_none());
        assert!(session(&db, place, 7).await.is_some());
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
