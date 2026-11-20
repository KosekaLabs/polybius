//! The agent's scheduled wake-ups: every so often it starts on its own, tied to no channel, and does what is due by its
//! memory and the workspace's instructions (`agents::wake_up`). A head turns them on in the settings, for each agent,
//! and sets how often; they have the rights of the head who turned them on, and happen in a thread of the agent's direct
//! conversation with that head, which only the two of them see. The agent says something only through its tools;
//! nothing else is posted, but where its changes went.
//!
//! They are kept in the settings (`agent_wake_{agent}`). At the first start with none kept, they come from the per-channel
//! looks of the releases before (`agent_looks_{agent}`: on if any channel was looked in on, as often as the most frequent),
//! else from `POLYBIUS_AGENT_WAKE` (minutes, or `on` for every hour), else from the older `POLYBIUS_AGENT_SCHEDULE`
//! (entries `CHANNEL:MINUTES`: on if any, as often as the most frequent), and from then on the settings rule. A change
//! applies at once. When each wake-up starts is kept too, so the rhythm goes on across restarts and changes: the next one
//! comes one interval after the last one started, or soon when that is past.

use polybius_protocol::words::words;
use std::{
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentWakeUps, DEFAULT_WAKE_MINUTES, Id, MAX_WAKE_MINUTES, MIN_WAKE_MINUTES, User};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult},
};

/// How long an overdue wake-up waits after a start or a change, so a server that keeps restarting doesn't wake the agent
/// each time.
const WAKE_GRACE: Duration = Duration::from_secs(60);

/// An agent's wake-ups, as the settings keep them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Plan {
    on: bool,
    minutes: i64,
    /// The head who turned them on.
    #[serde(default)]
    by: Option<Id>,
}

impl Default for Plan {
    fn default() -> Self {
        Self { on: false, minutes: DEFAULT_WAKE_MINUTES, by: None }
    }
}

/// The per-channel looks of the releases before, as the settings kept them (`agent_looks_{agent}`).
#[derive(Debug, Deserialize)]
struct OldPlan {
    on: bool,
    looks: Vec<OldLook>,
}

#[derive(Debug, Deserialize)]
struct OldLook {
    channel: Id,
    minutes: i64,
}

/// How often a bare entry of the older `POLYBIUS_AGENT_SCHEDULE` looked in on its channel (every 30 minutes).
const SCHEDULE_MINUTES: i64 = 30;

fn sensible(minutes: i64) -> bool {
    (MIN_WAKE_MINUTES..=MAX_WAKE_MINUTES).contains(&minutes)
}

impl Plan {
    /// The wake-ups the per-channel looks of before become: on if any channel was looked in on, as often as the most
    /// frequent of them.
    fn from_looks(old: &OldPlan) -> Self {
        let minutes = old.looks.iter().map(|l| l.minutes).filter(|m| sensible(*m)).min();
        Self { on: old.on && minutes.is_some(), minutes: minutes.unwrap_or(DEFAULT_WAKE_MINUTES), by: None }
    }

    /// The wake-ups the environment sets: `POLYBIUS_AGENT_WAKE` (`wake`: minutes, `on` for the usual interval, `off`),
    /// else `POLYBIUS_AGENT_SCHEDULE` (`schedule`: entries `CHANNEL:MINUTES`, or `CHANNEL` for every 30 minutes,
    /// separated by commas; the channels no longer matter), on if it names any, as often as the most frequent. None
    /// when neither says anything usable.
    fn from_env(wake: Option<&str>, schedule: Option<&str>) -> Option<Self> {
        if let Some(wake) = wake.map(str::trim) {
            match wake.to_ascii_lowercase().as_str() {
                "" | "on" | "yes" | "true" => return Some(Self { on: true, ..Self::default() }),
                "off" | "no" | "false" | "0" => return Some(Self::default()),
                number => match number.parse::<i64>() {
                    Ok(minutes) if sensible(minutes) => return Some(Self { on: true, minutes, by: None }),
                    _ => tracing::warn!("POLYBIUS_AGENT_WAKE needs from 5 minutes to a week (10080), or on or off"),
                },
            }
        }
        let schedule = schedule?;
        let minutes = schedule
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .filter_map(|entry| match entry.split_once(':') {
                Some((_, minutes)) => minutes.trim().parse::<i64>().ok().filter(|m| sensible(*m)),
                None => Some(SCHEDULE_MINUTES),
            })
            .min()?;
        Some(Self { on: true, minutes, by: None })
    }
}

fn key(agent: Id) -> String {
    format!("agent_wake_{agent}")
}

/// The setting that keeps when the agent's last wake-up started.
fn last_key(agent: Id) -> String {
    format!("agent_wake_last_{agent}")
}

/// The setting that keeps where the agent's wake-ups happen: its direct conversation and the thread there
/// (`CHANNEL ROOT`).
pub(crate) fn place_key(agent: Id) -> String {
    format!("agent_wake_place_{agent}")
}

async fn stored(state: &AppState, agent: Id) -> ApiResult<Option<Plan>> {
    let kept = crate::db::setting(&state.db, &key(agent)).await?;
    Ok(kept.map(|json| {
        serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("The wake-ups kept for agent {agent} cannot be read ({e}): none come");
            Plan::default()
        })
    }))
}

async fn store(state: &AppState, agent: Id, plan: &Plan) -> ApiResult<()> {
    let json = serde_json::to_string(plan).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &key(agent), Some(&json)).await
}

/// When the agent's last wake-up started, if one did.
async fn last_wake(state: &AppState, agent: Id) -> Option<i64> {
    crate::db::setting(&state.db, &last_key(agent)).await.ok().flatten().and_then(|at| at.parse().ok())
}

/// Whether the agent `agent` works in this workspace: an agent can answer here, and it is one of the workspace's (not
/// removed).
async fn works(state: &AppState, agent: Id) -> bool {
    crate::agents::configured_in(&state.db).await.is_some() && crate::agents::agent_by_id(state, agent).await.is_ok()
}

/// Gives the agent's wake-ups their first value when none is kept yet: from the per-channel looks of before (whose
/// settings go, the latest look's time kept as the last wake-up's), else from the environment (the workspace's first
/// agent only: the environment is the configuration's, for the agent it sets up), else off. From then on the settings
/// rule.
async fn seed(state: &AppState, agent: Id) -> ApiResult<Plan> {
    if let Some(plan) = stored(state, agent).await? {
        return Ok(plan);
    }
    let old_key = format!("agent_looks_{agent}");
    let old = crate::db::setting(&state.db, &old_key).await?.and_then(|json| serde_json::from_str::<OldPlan>(&json).ok());
    let plan = if let Some(old) = old {
        let plan = Plan::from_looks(&old);
        let mut latest = None;
        for look in &old.looks {
            let look_key = format!("agent_schedule_look_{}", look.channel);
            let at = crate::db::setting(&state.db, &look_key).await?.and_then(|at| at.parse::<i64>().ok());
            latest = latest.max(at);
            crate::db::set_setting(&state.db, &look_key, None).await?;
        }
        if let Some(at) = latest {
            crate::db::set_setting(&state.db, &last_key(agent), Some(&at.to_string())).await?;
        }
        crate::db::set_setting(&state.db, &old_key, None).await?;
        tracing::info!("The agent's looks at channels become wake-ups: on {}, every {} minutes", plan.on, plan.minutes);
        plan
    } else {
        let first = crate::agents::is_first(&state.db, agent).await;
        let wake = std::env::var("POLYBIUS_AGENT_WAKE").ok().filter(|_| first);
        let schedule = std::env::var("POLYBIUS_AGENT_SCHEDULE").ok().filter(|_| first);
        match Plan::from_env(wake.as_deref(), schedule.as_deref()) {
            Some(plan) => {
                tracing::info!("The agent's wake-ups start from the environment; the settings set them from now on");
                plan
            }
            None => Plan::default(),
        }
    };
    store(state, agent, &plan).await?;
    Ok(plan)
}

/// An agent a head (`by`) just added: its wake-ups on from the start, every hour (`DEFAULT_WAKE_MINUTES`), with that
/// head's rights, unless some are kept for it already.
pub async fn on_for_new_agent(state: &AppState, agent: Id, by: Id) {
    let kept = match stored(state, agent).await {
        Ok(kept) => kept,
        Err(e) => {
            tracing::warn!("The new agent's wake-ups could not be read: {e}");
            return;
        }
    };
    if kept.is_none() {
        let plan = Plan { on: true, minutes: DEFAULT_WAKE_MINUTES, by: Some(by) };
        if let Err(e) = store(state, agent, &plan).await {
            tracing::warn!("The new agent's wake-ups could not be turned on: {e}");
        }
    }
}

/// The wake-ups each agent is to have, as they change: sent by the settings to the task that wakes it. By workspace (by
/// its number) and agent.
static PLANS: LazyLock<Mutex<Plans>> = LazyLock::new(Default::default);

/// Each agent's plan, by workspace and agent.
type Plans = std::collections::HashMap<(Id, Id), watch::Sender<Plan>>;

/// Starts the wake-ups of every agent of the workspace, as the server starts (see `start_agent`): each is woken once
/// the server serves, whatever its wake-ups (see `after_restart`).
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        if crate::agents::configured_in(&state.db).await.is_none() {
            return;
        }
        for agent in crate::agents::all(&state).await {
            start_agent_with(&state, &agent, true);
        }
    });
}

/// What the agents are told of the server's start, once it serves (`serving`): none until then.
static STARTED: LazyLock<watch::Sender<Option<String>>> = LazyLock::new(|| watch::channel(None).0);

/// How long an agent's first wake-up after a start waits for the server to serve: past that, there is none.
const SERVING_WAIT: Duration = Duration::from_secs(10 * 60);

/// The server serves (see `deploy::started`): `said`, what the restart was (`updated to dev · abc1234 by Ada`), goes
/// to every agent as it is woken.
pub fn serving(said: String) {
    STARTED.send_replace(Some(said));
}

/// The agent's first wake-up after the server started, once it serves (`serving`), whatever its wake-ups: it carries on
/// in each place where the restart cut its work short (unless a request kept there runs again by itself), and is woken
/// in its wake-ups' thread when nothing of its was cut short, in a fresh session there (from its memory and that
/// thread's handoff, so it costs little): an agent that ended its turn to let an update restart Polybius, as `update`
/// asks, carries its work on. Answers whether it was woken there (the rhythm of its wake-ups goes on from then).
async fn after_restart(state: &AppState, agent: &User, plan: &Plan) -> bool {
    let mut serving = STARTED.subscribe();
    let said = match tokio::time::timeout(SERVING_WAIT, serving.wait_for(Option::is_some)).await {
        Ok(Ok(said)) => said.clone().unwrap_or_default(),
        _ => return false,
    };
    // (Sessions its keepers still hold, which the server did not take back, end first: their work is carried on anew.
    // Those taken back were before the server served.)
    let own = crate::agents::state_for(state, agent.id).await;
    let left = crate::keeper::end_left(&own.layout.request_sockets()).await;
    if left > 0 {
        tracing::info!("{left} of {}'s sessions its keepers held were not taken back, and ended", agent.username);
    }
    if !works(state, agent.id).await {
        return false;
    }
    let at = crate::db::utc(now());
    let at = at.get(11..16).unwrap_or(&at).to_owned();
    let pending = crate::pending::all(&state.db).await;
    let mut carried = false;
    // (Where a session of its was taken back after the restart, its work goes on.)
    let kept_on = |place| {
        let seat = crate::jobs::Seat::new(place, agent.id);
        crate::resident::is_live(seat) && crate::resident::is_kept(seat)
    };
    for cut in crate::under_way::take(&state.db, agent.id, kept_on).await {
        carried = true;
        // (A request kept there runs again by itself, and carries the work on.)
        if pending.iter().any(|p| p.place == cut.place && (p.agent == agent.id || p.agent == 0)) {
            continue;
        }
        let words = carry_on_words(&at, &said, &cut);
        let (state, agent) = (state.clone(), agent.clone());
        let what = "to carry on after the restart";
        tokio::spawn(async move { carry_on(&state, &agent, cut.asker, cut.place, &words, what).await });
    }
    if carried {
        return false;
    }
    let words = restart_words(&at, &said);
    if let Err(problem) = crate::db::set_setting(&state.db, &last_key(agent.id), Some(&now().to_string())).await {
        tracing::warn!("The agent could not note its wake-up: {problem}");
    }
    if let Err(problem) = crate::agents::wake_up_saying(state, agent, plan.by, &words).await {
        tracing::warn!("{} could not be woken after the restart: {problem}", agent.username);
    }
    true
}

/// What an agent is told as it is woken in its wake-ups' thread after a restart that cut nothing of its short (`at`:
/// when Polybius was back; `said`: what the restart was).
fn restart_words(at: &str, said: &str) -> String {
    format!(
        "No one has written: Polybius restarted at {at} UTC ({said}), and wakes every agent after a restart. Nothing of \
         yours was cut short. Carry on with what is under way, by your memory and the workspace's {instructions} \
         (`sessions` shows what runs now, `unmerged` what waits): if you started this update, see that it is live, say \
         so to whoever should know, and go on with your work. Say something only with your workspace tools; if \
         nothing needs anyone, send nothing and answer only the word quiet.",
        instructions = crate::work::INSTRUCTIONS
    )
}

/// What the agent is told where a restart cut its work short (`at`: when Polybius was back; `said`: what the restart
/// was): what came of it, and the subagents it ran, which stopped with it.
fn carry_on_words(at: &str, said: &str, cut: &crate::under_way::UnderWay) -> String {
    let since = crate::db::utc(cut.since);
    let since = since.get(11..16).unwrap_or(&since);
    let mut words = format!(
        "Polybius restarted at {at} UTC ({said}), and the restart cut short your work here, under way since {since} UTC: \
         what you had committed came in, what you left uncommitted is on a branch of its own (`unmerged`)."
    );
    words.push_str(&stopped_subagents(&cut.subagents));
    words.push_str(" Carry on with what was under way here, where your memory and this conversation say it stood.");
    words
}

/// Carries on, in a new session, the agent's work in `place` for `asker` that its session there ended on its own (its
/// harness stopped while it was at work, nothing asking it to): told when, whether it had sent a message there in its
/// last turn (`answered`: it may be done), what came of what it did, and the subagents that stopped with it.
pub(crate) fn carry_on_ended(
    state: &AppState,
    agent: &User,
    asker: Id,
    place: crate::jobs::Place,
    answered: bool,
    subagents: &[crate::under_way::Subagent],
) {
    let at = crate::db::utc(now());
    let at = at.get(11..16).unwrap_or(&at);
    let mut words = format!(
        "Your session here ended on its own at {at} UTC while you were at work{}: nothing asked it to stop. What you had \
         committed came in, and what you left uncommitted is on a branch of its own (`unmerged`).",
        if answered { ", after you had sent a message here" } else { "" }
    );
    words.push_str(&stopped_subagents(subagents));
    words.push_str(
        " If your work here was done, answer only the word quiet; else carry on with it, where your memory and this \
         conversation say it stood.",
    );
    let (state, agent) = (state.clone(), agent.clone());
    tokio::spawn(async move { carry_on(&state, &agent, asker, place, &words, "to carry on after its session ended").await });
}

/// What the agent is told of its subagents that stopped with its session (nothing if none).
fn stopped_subagents(subagents: &[crate::under_way::Subagent]) -> String {
    if subagents.is_empty() {
        return String::new();
    }
    let listed: Vec<String> = subagents
        .iter()
        .map(|s| format!("\"{}\"{}", s.description, if s.background { " (in the background)" } else { "" }))
        .collect();
    format!(
        " These subagents of yours were running here and stopped with it: {}. Their transcripts are in your session; \
         start again what is still needed.",
        listed.join(", ")
    )
}

/// Carries on the agent's work in `place` (for `asker`) that something cut short, told `words` (`what`: what it is
/// told, for the log).
async fn carry_on(state: &AppState, agent: &User, asker: Id, place: crate::jobs::Place, words: &str, what: &str) {
    let Some((own, config)) = crate::told::as_agent(state, agent, what).await else { return };
    let Ok(Some(asker)) = crate::auth::user_by_id(&own.db, asker).await else { return };
    let Ok(Some(channel)) = crate::chat::channel_by_id(&own.db, place.0).await else { return };
    let words = |_: bool| words.to_owned();
    crate::told::deliver_as_work(&own, &config, agent, &asker, &channel, place.1, now(), &words, SERVING_WAIT, what).await;
}

/// Stops the agent `agent`'s wake-ups (it is being removed): a wake-up under way finishes.
pub fn stop_agent(state: &AppState, agent: Id) {
    let removed = PLANS.lock().unwrap_or_else(PoisonError::into_inner).remove(&(state.workspace.id, agent));
    if let Some(tx) = removed {
        tx.send_replace(Plan::default());
    }
}

/// Starts the agent `agent`'s wake-ups, and follows the settings as they change (once: started again, it does
/// nothing). A wake-up under way always finishes; a change meanwhile applies from the next.
pub fn start_agent(state: &AppState, agent: &User) {
    start_agent_with(state, agent, false);
}

/// `start_agent`, as the server starts (`at_start`: the agent is woken first, once the server serves).
fn start_agent_with(state: &AppState, agent: &User, at_start: bool) {
    let (state, agent) = (state.clone(), agent.clone());
    tokio::spawn(async move {
        let plan = match seed(&state, agent.id).await {
            Ok(plan) => plan,
            Err(e) => {
                tracing::warn!("The agent's wake-ups could not be read: {e}");
                return;
            }
        };
        let (tx, mut rx) = watch::channel(plan);
        {
            let mut plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
            if plans.contains_key(&(state.workspace.id, agent.id)) {
                return;
            }
            plans.insert((state.workspace.id, agent.id), tx);
        }
        if at_start {
            let plan = rx.borrow().clone();
            after_restart(&state, &agent, &plan).await;
        }
        loop {
            let plan = rx.borrow_and_update().clone();
            if !plan.on {
                if rx.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let last = last_wake(&state, agent.id).await;
            tokio::select! {
                () = tokio::time::sleep(until_next_wake(last, now(), period(plan.minutes))) => {}
                changed = rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    continue;
                }
            }
            // (Kept before the wake-up, so a restart during it doesn't start it again at once.)
            let started = now();
            if let Err(problem) = crate::db::set_setting(&state.db, &last_key(agent.id), Some(&started.to_string())).await {
                tracing::warn!("The agent could not note its wake-up: {problem}");
            }
            // (As the agent is now: renamed meanwhile, say; a removed agent's wake-ups end.)
            let Ok(now_agent) = crate::agents::agent_by_id(&state, agent.id).await else { return };
            if let Err(problem) = crate::agents::wake_up(&state, &now_agent, plan.minutes, plan.by).await {
                tracing::warn!("{}'s scheduled wake-up failed: {problem}", now_agent.username);
            }
        }
    });
}

fn period(minutes: i64) -> Duration {
    Duration::from_secs(u64::try_from(minutes).unwrap_or(1).max(1) * 60)
}

/// How long to wait, at `now`, for the next wake-up, when the last one started at `last` (both in milliseconds since
/// the Unix epoch) and they come every `period`. With none yet, one full period; when it is overdue, the grace; never
/// more than one period, even when the clock has gone back.
fn until_next_wake(last: Option<i64>, now: i64, period: Duration) -> Duration {
    let Some(last) = last else { return period };
    let period_ms = i64::try_from(period.as_millis()).unwrap_or(i64::MAX);
    match u64::try_from(last.saturating_add(period_ms).saturating_sub(now)) {
        Ok(left) if left > 0 => Duration::from_millis(left).min(period),
        _ => WAKE_GRACE,
    }
}

/// When the agent `agent` next wakes up (milliseconds since the Unix epoch) and every how many minutes, while its
/// wake-ups are on and it works here.
pub async fn next(state: &AppState, agent: Id) -> Option<(i64, i64)> {
    let plan = stored(state, agent).await.ok().flatten()?;
    if !plan.on || !works(state, agent).await {
        return None;
    }
    let now = now();
    let wait = until_next_wake(last_wake(state, agent).await, now, period(plan.minutes));
    Some((now.saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX)), plan.minutes))
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    // (Not one a head removed.)
    crate::agents::agent_by_id(state, id).await
}

/// An agent's wake-ups as the settings show them.
async fn shown(state: &AppState, agent: Id) -> ApiResult<AgentWakeUps> {
    let plan = stored(state, agent).await?.unwrap_or_default();
    let works = works(state, agent).await;
    Ok(AgentWakeUps {
        on: plan.on,
        minutes: plan.minutes,
        last: last_wake(state, agent).await,
        next: next(state, agent).await.map(|(at, _)| at),
        by: plan.by,
        works,
    })
}

/// `GET /api/agents/{id}/wake-ups`: an agent's scheduled wake-ups (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentWakeUps>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(shown(&state, agent.id).await?))
}

/// The wake-ups a head sets, `before` them: every 5 minutes to a week, with the rights of whoever turns them on (kept
/// while they stay on, whoever changes how often).
fn check(form: &AgentWakeUps, before: &Plan, me: Id) -> ApiResult<Plan> {
    if !sensible(form.minutes) {
        return Err(ApiError::BadRequest("A wake-up comes every 5 minutes at least, and every week at most.".into()));
    }
    let by = if form.on && (!before.on || before.by.is_none()) { Some(me) } else { before.by };
    Ok(Plan { on: form.on, minutes: form.minutes, by })
}

/// `PUT /api/agents/{id}/wake-ups`: a head sets whether an agent wakes up on its own, and how often. It applies at once.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<AgentWakeUps>,
) -> ApiResult<Json<AgentWakeUps>> {
    let agent = agent_for(&state, &me, id).await?;
    let before = stored(&state, agent.id).await?.unwrap_or_default();
    let plan = check(&form, &before, me.id)?;
    store(&state, agent.id, &plan).await?;
    let tx = PLANS.lock().unwrap_or_else(PoisonError::into_inner).get(&(state.workspace.id, agent.id)).cloned();
    match tx {
        Some(tx) => {
            tx.send_replace(plan);
        }
        // (An agent whose wake-ups never started, made since the start, say.)
        None if works(&state, agent.id).await => start_agent(&state, &agent),
        None => {}
    }
    Ok(Json(shown(&state, agent.id).await?))
}

/// How often, for each reader's language: "every hour", "every 2 hours", "every 30 minutes".
pub fn every_words(minutes: i64) -> polybius_protocol::words::Words {
    use polybius_protocol::words::counted;
    match minutes {
        m if m > 0 && m % 60 == 0 => counted(m / 60, "every hour", "every {n} hours"),
        m => counted(m, "every minute", "every {n} minutes"),
    }
}

/// An interval in words, as the agent is told it: `every hour`, `every 2 hours`, `every 90 minutes`.
pub fn every(minutes: i64) -> String {
    match minutes {
        60 => "every hour".to_owned(),
        m if m % 60 == 0 => format!("every {} hours", m / 60),
        m => format!("every {m} minutes"),
    }
}

/// The notice that opens the thread of the agent's wake-ups, in its conversation with the head they are for.
pub fn opening_words(agent: &str, head: &str, minutes: i64) -> polybius_protocol::words::Words {
    words(
        "{agent} wakes up here {every}, on its own, with {head}'s rights: it does what is due, and writes only when something needs a person.",
    )
    .with("agent", agent)
    .with("head", head)
    .with("every", every_words(minutes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_ups_keep_their_rhythm() {
        let period = Duration::from_secs(30 * 60);
        let minute = 60_000;
        let now = 1_000 * minute;
        // Never woken: one full period, as on a first start.
        assert_eq!(until_next_wake(None, now, period), period);
        // Woken 10 minutes ago: the 20 minutes left.
        assert_eq!(until_next_wake(Some(now - 10 * minute), now, period), Duration::from_secs(20 * 60));
        // Just woken: one full period.
        assert_eq!(until_next_wake(Some(now), now, period), period);
        // Due right now, or overdue after a restart: the grace, however long ago.
        assert_eq!(until_next_wake(Some(now - 30 * minute), now, period), WAKE_GRACE);
        assert_eq!(until_next_wake(Some(now - 45 * minute), now, period), WAKE_GRACE);
        assert_eq!(until_next_wake(Some(0), now, period), WAKE_GRACE);
        // The clock went back 10 minutes since the last one: still one period at most.
        assert_eq!(until_next_wake(Some(now + 10 * minute), now, period), period);
        assert_eq!(until_next_wake(Some(i64::MAX), now, period), period);
        // The interval changed from 30 minutes to an hour, 10 minutes after a wake-up: 50 minutes left; to 5 minutes,
        // overdue: soon.
        assert_eq!(until_next_wake(Some(now - 10 * minute), now, period * 2), Duration::from_secs(50 * 60));
        assert_eq!(until_next_wake(Some(now - 10 * minute), now, Duration::from_secs(5 * 60)), WAKE_GRACE);
    }

    #[test]
    fn the_looks_at_channels_become_one_wake_up() {
        let old = |on, looks: &[(Id, i64)]| OldPlan {
            on,
            looks: looks.iter().map(|&(channel, minutes)| OldLook { channel, minutes }).collect(),
        };
        // On if any channel was looked in on, as often as the most frequent.
        assert_eq!(Plan::from_looks(&old(true, &[(3, 60), (4, 15), (5, 120)])), Plan { on: true, minutes: 15, by: None });
        // Off stays off, the interval kept.
        assert_eq!(Plan::from_looks(&old(false, &[(3, 60)])), Plan { on: false, minutes: 60, by: None });
        // On with no channel: off.
        assert_eq!(Plan::from_looks(&old(true, &[])), Plan::default());
        // A senseless interval is not taken.
        assert_eq!(Plan::from_looks(&old(true, &[(3, 2), (4, 45)])).minutes, 45);
    }

    #[test]
    fn the_environment_gives_the_first_wake_ups() {
        let on = |minutes| Some(Plan { on: true, minutes, by: None });
        assert_eq!(Plan::from_env(Some("45"), None), on(45));
        assert_eq!(Plan::from_env(Some("on"), None), on(DEFAULT_WAKE_MINUTES));
        assert_eq!(Plan::from_env(Some(""), None), on(DEFAULT_WAKE_MINUTES));
        assert_eq!(Plan::from_env(Some("off"), Some("design:15")), Some(Plan::default()));
        // The older per-channel variable: as often as its most frequent entry, the channels aside.
        assert_eq!(Plan::from_env(None, Some("design:60, #engine:120, bad:2, engine")), on(30));
        assert_eq!(Plan::from_env(None, Some("design:60, #engine:120")), on(60));
        // A senseless value falls back to the older variable, then to nothing.
        assert_eq!(Plan::from_env(Some("2"), Some("design:90")), on(90));
        assert_eq!(Plan::from_env(Some("2"), None), None);
        assert_eq!(Plan::from_env(None, Some("x:1")), None);
        assert_eq!(Plan::from_env(None, None), None);
    }

    #[test]
    fn whoever_turns_them_on_lends_them_their_rights() {
        let form = |on, minutes| AgentWakeUps { on, minutes, ..AgentWakeUps::default() };
        let off = Plan::default();
        // Turned on by Ada (2): hers.
        let ada = check(&form(true, 60), &off, 2).unwrap();
        assert_eq!(ada, Plan { on: true, minutes: 60, by: Some(2) });
        // Bo (3) changes only how often: still Ada's.
        assert_eq!(check(&form(true, 15), &ada, 3).unwrap().by, Some(2));
        // Turned off, then on by Bo: his.
        let off_again = check(&form(false, 15), &ada, 3).unwrap();
        assert_eq!(check(&form(true, 15), &off_again, 3).unwrap().by, Some(3));
        // Every 5 minutes to a week.
        assert!(check(&form(true, 4), &off, 2).is_err());
        assert!(check(&form(true, MAX_WAKE_MINUTES + 1), &off, 2).is_err());
    }

    #[test]
    fn intervals_in_words() {
        assert_eq!(every(30), "every 30 minutes");
        assert_eq!(every(60), "every hour");
        assert_eq!(every(120), "every 2 hours");
        assert_eq!(every(90), "every 90 minutes");
    }

    #[tokio::test]
    async fn only_a_head_sets_an_agent_s_wake_ups() {
        let (state, data, users) = crate::deploy::tests::people("wakeups").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let me = |u: &User| CurrentUser(u.clone());
        let form = AgentWakeUps { on: true, minutes: 60, ..AgentWakeUps::default() };
        let refused = edit(State(state.clone()), me(bo), Path(claude.id), Json(form.clone())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(matches!(view(State(state.clone()), me(bo), Path(claude.id)).await, Err(ApiError::Forbidden(_))));
        // Not an agent.
        let wrong = edit(State(state.clone()), me(ada), Path(bo.id), Json(form.clone())).await;
        assert!(matches!(wrong, Err(ApiError::NotFound(_))));
        // None kept yet: off.
        let Json(shown) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        assert!(!shown.on && shown.minutes == DEFAULT_WAKE_MINUTES);
        let Json(shown) = edit(State(state.clone()), me(ada), Path(claude.id), Json(form)).await.unwrap();
        assert!(shown.on);
        assert_eq!((shown.minutes, shown.by), (60, Some(ada.id)));
        // Once kept, nothing else is read again.
        assert_eq!(seed(&state, claude.id).await.unwrap(), Plan { on: true, minutes: 60, by: Some(ada.id) });
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn each_agent_has_its_own_wake_ups() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wakeups-each").await;
        let (ada, claude) = (&users[0], &users[3]);
        let aria = crate::agents::another(&state, ada, "aria").await;
        let me = || CurrentUser(ada.clone());
        // Turned on for one agent, the other's stay as they were.
        let form = AgentWakeUps { on: true, minutes: 30, ..AgentWakeUps::default() };
        let _ = edit(State(state.clone()), me(), Path(aria.id), Json(form)).await.unwrap();
        let Json(hers) = view(State(state.clone()), me(), Path(aria.id)).await.unwrap();
        let Json(mine) = view(State(state.clone()), me(), Path(claude.id)).await.unwrap();
        assert_eq!((hers.on, hers.minutes, hers.by), (true, 30, Some(ada.id)));
        assert!(!mine.on);
        // Each its own last wake-up, and the environment seeds only the first agent's (the configuration's).
        crate::db::set_setting(&state.db, &last_key(aria.id), Some("1000")).await.unwrap();
        assert_eq!((last_wake(&state, aria.id).await, last_wake(&state, claude.id).await), (Some(1000), None));
        // Each its own task, by workspace and agent: stopping one leaves the other's.
        let (tx_aria, _rx_aria) = watch::channel(Plan { on: true, minutes: 30, by: Some(ada.id) });
        let (tx_claude, _rx_claude) = watch::channel(Plan::default());
        {
            let mut plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
            plans.insert((state.workspace.id, aria.id), tx_aria);
            plans.insert((state.workspace.id, claude.id), tx_claude);
        }
        stop_agent(&state, aria.id);
        {
            let plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(!plans.contains_key(&(state.workspace.id, aria.id)));
            assert!(plans.contains_key(&(state.workspace.id, claude.id)));
        }
        assert!(!_rx_aria.borrow().on, "a removed agent's wake-ups end");
        PLANS.lock().unwrap_or_else(PoisonError::into_inner).remove(&(state.workspace.id, claude.id));
        // A removed agent's wake-ups are no one's to set.
        crate::agents::remove(&state, ada, &aria, false).await.unwrap();
        let gone = view(State(state.clone()), me(), Path(aria.id)).await;
        assert!(matches!(gone, Err(ApiError::NotFound(_))), "{gone:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_looks_kept_before_are_taken_over_once() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-old").await;
        let claude = &users[3];
        let set = |key: String, value: &str| {
            let state = state.clone();
            let value = value.to_owned();
            async move { crate::db::set_setting(&state.db, &key, Some(&value)).await.unwrap() }
        };
        set(
            format!("agent_looks_{}", claude.id),
            r#"{"on":true,"looks":[{"channel":7,"minutes":60},{"channel":8,"minutes":20}]}"#,
        )
        .await;
        set("agent_schedule_look_7".into(), "1000").await;
        set("agent_schedule_look_8".into(), "5000").await;
        assert_eq!(seed(&state, claude.id).await.unwrap(), Plan { on: true, minutes: 20, by: None });
        // The latest look is the last wake-up; the old settings are gone.
        assert_eq!(last_wake(&state, claude.id).await, Some(5000));
        for key in [format!("agent_looks_{}", claude.id), "agent_schedule_look_7".into(), "agent_schedule_look_8".into()] {
            assert_eq!(crate::db::setting(&state.db, &key).await.unwrap(), None);
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_new_agent_wakes_up_every_hour_and_is_told_what_a_restart_cut_short() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-new").await;
        let (ada, claude) = (&users[0], &users[3]);
        // Added by a head: on from the start, every hour, with that head's rights; a plan kept already stays.
        on_for_new_agent(&state, claude.id, ada.id).await;
        let plan = Plan { on: true, minutes: 60, by: Some(ada.id) };
        assert_eq!(stored(&state, claude.id).await.unwrap(), Some(plan.clone()));
        store(&state, claude.id, &Plan { on: false, minutes: 90, by: None }).await.unwrap();
        on_for_new_agent(&state, claude.id, ada.id).await;
        assert_eq!(stored(&state, claude.id).await.unwrap(), Some(Plan { on: false, minutes: 90, by: None }));
        // What it is told where a restart cut its work short.
        let cut = crate::under_way::UnderWay {
            place: (5, None),
            asker: ada.id,
            since: 1_700_000_000_000,
            subagents: vec![crate::under_way::Subagent { description: "Run the tests".into(), background: true }],
        };
        let words = carry_on_words("10:11", "updated to dev · abc1234 by Ada", &cut);
        assert!(words.starts_with("Polybius restarted at 10:11 UTC (updated to dev · abc1234 by Ada)"), "{words}");
        assert!(words.contains("under way since 22:13 UTC") && words.contains("\"Run the tests\" (in the background)"));
        // With nothing cut short, it is woken all the same, to carry on (the one who updated, to see it live).
        let words = restart_words("10:11", "updated to dev · abc1234 by Ada");
        assert!(words.starts_with("No one has written: Polybius restarted at 10:11 UTC (updated to dev · abc1234 by Ada)"));
        assert!(words.contains("wakes every agent") && words.contains("if you started this update, see that it is live"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
