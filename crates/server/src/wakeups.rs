//! The agent's scheduled wake-ups: every so often it starts on its own, tied to no channel, and does what is due by its
//! memory and the workspace's instructions (`agents::wake_up`). A head turns them on in the settings, for each agent,
//! and sets how often; they have the rights of the head who turned them on, and happen in a thread of the agent's direct
//! conversation with that head, which only the two of them see. The agent says something only through its tools;
//! nothing else is posted, but where its changes went.
//!
//! They are kept in the settings (`agent_wake_{agent}`), off until a head turns them on (a new agent's too). At the
//! first start with none kept, the first agent's come from `POLYBIUS_AGENT_WAKE` (minutes, or `on` for every hour), and
//! from then on the settings rule. A change applies at once. When each wake-up starts is kept too, so the rhythm goes on
//! across restarts and changes: the next one comes one interval after the last one started, or soon when that is past.
//! A restart wakes no one for itself: an agent is woken after it only where its work was cut short, or where it started
//! the update (see `after_restart`); the wake-ups' thread, and the notice that opens it, are made only by a scheduled
//! wake-up (see `agents::wake_up`).

use polybius_protocol::words::words;
use std::{
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentWakeUps, DEFAULT_WAKE_MINUTES, Id, Kind, MAX_WAKE_MINUTES, MIN_WAKE_MINUTES, Named, User};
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

fn sensible(minutes: i64) -> bool {
    (MIN_WAKE_MINUTES..=MAX_WAKE_MINUTES).contains(&minutes)
}

impl Plan {
    /// The wake-ups the environment sets: `POLYBIUS_AGENT_WAKE` (`wake`: minutes, `on` for the usual interval, `off`).
    /// None when it says nothing usable.
    fn from_env(wake: Option<&str>) -> Option<Self> {
        match wake?.trim().to_ascii_lowercase().as_str() {
            "" | "on" | "yes" | "true" => Some(Self { on: true, ..Self::default() }),
            "off" | "no" | "false" | "0" => Some(Self::default()),
            number => match number.parse::<i64>() {
                Ok(minutes) if sensible(minutes) => Some(Self { on: true, minutes, by: None }),
                _ => {
                    tracing::warn!("POLYBIUS_AGENT_WAKE needs from 5 minutes to a week (10080), or on or off");
                    None
                }
            },
        }
    }
}

fn key(agent: Id) -> String {
    format!("agent_wake_{agent}")
}

/// The setting that keeps when the agent's last wake-up started.
fn last_key(agent: Id) -> String {
    format!("agent_wake_last_{agent}")
}

/// The setting that keeps where the agent started an update of Polybius (`channel thread asker`, the thread `0` outside
/// threads): once Polybius is back,
/// it is woken there to carry on (see `updated_from`, `after_restart`).
fn updated_from_key(agent: Id) -> String {
    format!("agent_updated_from_{agent}")
}

/// The agent started an update of Polybius in `place`, for `asker`: once Polybius is back from it, the agent is woken
/// there, whether or not the restart cut its work short, to see that it is live and carry on with what it left for
/// after it (an agent that ends its turn to let the update restart Polybius never waits for someone to write).
pub async fn updated_from(state: &AppState, agent: Id, place: crate::jobs::Place, asker: Id) {
    let thread = place.1.map_or_else(|| "0".to_owned(), |thread| thread.to_string());
    let kept = format!("{} {thread} {asker}", place.0);
    if let Err(problem) = crate::db::set_setting(&state.db, &updated_from_key(agent), Some(&kept)).await {
        tracing::error!("Could not note where agent {agent} started its update: {problem:?}");
    }
}

/// Where the agent started the update Polybius is back from, taken (so it is woken there once): its place and asker.
async fn take_updated_from(state: &AppState, agent: Id) -> Option<(crate::jobs::Place, Id)> {
    let key = updated_from_key(agent);
    let kept = crate::db::setting(&state.db, &key).await.ok().flatten()?;
    let _ = crate::db::set_setting(&state.db, &key, None).await;
    let mut parts = kept.split(' ');
    let (channel, thread, asker) = (parts.next()?, parts.next()?, parts.next()?);
    // (Its channel and its asker by their identifiers, or, kept by a version before identifiers as it restarted, by
    // their numbers.)
    let channel = Named::parse(channel)?.id(Kind::Channel);
    let asker = Named::parse(asker)?.id(Kind::User);
    let thread = match thread {
        "0" => None,
        // (Its first message's identifier, or, kept before identifiers, its number.)
        named => Some(Named::parse(named)?.id(Kind::Message)),
    };
    Some(((channel, thread), asker))
}

/// The setting that keeps where the agent's wake-ups happen: its direct conversation and the thread there
/// (`CHANNEL ROOT`).
pub(crate) fn place_key(agent: Id) -> String {
    format!("agent_wake_place_{agent}")
}

/// Where the agent's wake-ups' thread is, as kept (`place_key`): its conversation and its first message, if one was made
/// (kept by its identifier, or, before identifiers, by its number).
pub(crate) async fn thread_kept(state: &AppState, agent: Id) -> ApiResult<Option<(Id, Id)>> {
    Ok(crate::db::setting(&state.db, &place_key(agent)).await?.and_then(|place| {
        let (channel_id, root) = place.split_once(' ')?;
        Some((Named::parse(channel_id)?.id(Kind::Channel), Named::parse(root)?.id(Kind::Message)))
    }))
}

/// What the wake-ups' thread is told of a change a head (`head`) made, from `before` to `now`: turned off, turned on
/// again, or a new interval while on. None when it says nothing new of their rhythm (the same, or still off).
fn change_words(before: &Plan, now: &Plan, head: &str) -> Option<polybius_protocol::words::Words> {
    match (before.on, now.on) {
        (true, false) => Some(words("Wake-ups turned off by {head}.").with("head", head)),
        (false, true) => Some(words("Wake-ups turned on by {head}: {every}.").with("head", head).with("every", every_words(now.minutes))),
        (true, true) if before.minutes != now.minutes => {
            Some(words("Wake-ups now {every}, set by {head}.").with("head", head).with("every", every_words(now.minutes)))
        }
        _ => None,
    }
}

/// Says a change of the agent's wake-ups (see `change_words`) in their thread, if one was made, so it never states a
/// stale rhythm (the notice that opens it says the interval it was made with): a notice of Polybius's there.
async fn say_change(state: &AppState, agent: &User, head: &User, before: &Plan, now: &Plan) {
    let Some(said) = change_words(before, now, &head.display_name) else { return };
    let Ok(Some((channel, root))) = thread_kept(state, agent.id).await else { return };
    if !matches!(crate::chat::message_by_id(&state.db, root).await, Ok(Some(m)) if m.channel_id == channel) {
        return;
    }
    if let Err(e) = crate::chat::post_notice(state, channel, agent, Some(root), &said.into()).await {
        tracing::warn!("The change of {}'s wake-ups could not be said in their thread: {e}", agent.username);
    }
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

/// Gives the agent's wake-ups their first value when none is kept yet: from the environment (the workspace's first
/// agent only: the environment is the configuration's, for the agent it sets up), else off. From then on the settings
/// rule.
async fn seed(state: &AppState, agent: Id) -> ApiResult<Plan> {
    if let Some(plan) = stored(state, agent).await? {
        return Ok(plan);
    }
    let first = crate::agents::is_first(&state.db, agent).await;
    let wake = std::env::var("POLYBIUS_AGENT_WAKE").ok().filter(|_| first);
    let plan = match Plan::from_env(wake.as_deref()) {
        Some(plan) => {
            tracing::info!("The agent's wake-ups start from the environment; the settings set them from now on");
            plan
        }
        None => Plan::default(),
    };
    store(state, agent, &plan).await?;
    Ok(plan)
}

/// The wake-ups each agent is to have, as they change: sent by the settings to the task that wakes it. By workspace (by
/// its number) and agent.
static PLANS: LazyLock<Mutex<Plans>> = LazyLock::new(Default::default);

/// Each agent's plan, by workspace and agent.
type Plans = std::collections::HashMap<(Id, Id), watch::Sender<Plan>>;

/// Starts the wake-ups of every agent of the workspace, as the server starts (see `start_agent`): once the server
/// serves, each carries on what the restart cut short, if anything (see `after_restart`).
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
/// to every agent woken to carry on after it.
pub fn serving(said: String) {
    STARTED.send_replace(Some(said));
}

/// What the agent does once the server it restarted with serves (`serving`): it carries on in each place where the
/// restart cut its work short (unless a request kept there runs again by itself), and where it started the update and
/// ended its turn for it, as `update` asks. With nothing of its cut short, it is not woken at all: its wake-ups, if on,
/// go on at their rhythm, the next one an interval after the last. Answers the places it carries on in.
async fn after_restart(state: &AppState, agent: &User) -> Vec<crate::jobs::Place> {
    let mut serving = STARTED.subscribe();
    let said = match tokio::time::timeout(SERVING_WAIT, serving.wait_for(Option::is_some)).await {
        Ok(Ok(said)) => said.clone().unwrap_or_default(),
        _ => return Vec::new(),
    };
    // (The session its keeper still holds, if the server did not take it back, ends first: its work is carried on anew.
    // One taken back was before the server served.)
    let own = crate::agents::state_for(state, agent.id).await;
    // (Its own alone: the folder of the sessions' sockets is the installation's, every workspace's agents in it.)
    let left = crate::keeper::end_left(&own.layout.request_sockets(), &std::collections::HashSet::from([agent.id])).await;
    if left > 0 {
        tracing::info!("{}'s session its keeper held was not taken back, and ended ({left})", agent.username);
    }
    if !works(state, agent.id).await {
        return Vec::new();
    }
    carry_on_after(state, agent, &said).await
}

/// Where the agent carries on after the restart `said` (see `after_restart`): each place where the restart cut its
/// work short and no request kept there runs again by itself, and where it started the update. Nowhere else, and never
/// in its wake-ups' thread. Answers those places.
async fn carry_on_after(state: &AppState, agent: &User, said: &str) -> Vec<crate::jobs::Place> {
    let at = crate::db::utc(now());
    let at = at.get(11..16).unwrap_or(&at).to_owned();
    let pending = crate::pending::all(&state.db).await;
    let mut carried = Vec::new();
    let mut updated_from = take_updated_from(state, agent.id).await;
    // (Where a session of its was taken back after the restart, its work goes on.)
    let kept_on = |_place| crate::resident::is_live(agent.id) && crate::resident::is_kept(agent.id);
    for cut in crate::under_way::take(&state.db, agent.id, kept_on).await {
        // (Where it started the update, the work cut short is carried on: told once.)
        if updated_from.is_some_and(|(place, _)| place == cut.place) {
            updated_from = None;
        }
        // (A request kept there runs again by itself, and carries the work on.)
        if pending.iter().any(|p| p.place == cut.place && p.agent == agent.id) {
            continue;
        }
        carried.push(cut.place);
        let words = carry_on_words(&at, said, &cut);
        let (state, agent) = (state.clone(), agent.clone());
        let what = "to carry on after the restart";
        tokio::spawn(async move { carry_on(&state, &agent, cut.asker, cut.place, &words, what).await });
    }
    // Where it started the update and ended its turn for it: woken there, to see it live and carry on.
    if let Some((place, asker)) = updated_from {
        carried.push(place);
        let words = updated_words(&at, said);
        let (state, agent) = (state.clone(), agent.clone());
        let what = "to carry on after its update";
        tokio::spawn(async move { carry_on(&state, &agent, asker, place, &words, what).await });
    }
    carried
}

/// What the agent is told where it started the update Polybius is back from (`at`: when; `said`: what the restart was).
fn updated_words(at: &str, said: &str) -> String {
    format!(
        "Polybius is back at {at} UTC from the update you started here ({said}). See that it is live (`version`), say so \
         here, and carry on at once with whatever of your work here is left, where your memory and this conversation \
         say it stood: everything asked here, and everything you said you would do after the update. \
         Answer only the word quiet only if nothing at all is left."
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
/// harness stopped while it was at work, nothing asking it to), or that Polybius ended as it stopped reading its input
/// (`cut`): told when, whether it had sent a message there in its last turn (`answered`: it may be done), what came of
/// what it did, and the subagents that stopped with it.
pub(crate) fn carry_on_ended(
    state: &AppState,
    agent: &User,
    asker: Id,
    place: crate::jobs::Place,
    answered: bool,
    cut: bool,
    subagents: &[crate::under_way::Subagent],
) {
    let at = crate::db::utc(now());
    let at = at.get(11..16).unwrap_or(&at);
    let after = if answered { ", after you had sent a message here" } else { "" };
    let why = if cut {
        format!(
            "Polybius ended your session here at {at} UTC while you were at work{after}: it had stopped reading what \
             Polybius sent it, and what was being sent then was not given (it comes to you again)."
        )
    } else {
        format!("Your session here ended on its own at {at} UTC while you were at work{after}: nothing asked it to stop.")
    };
    let mut words = format!(
        "{why} What you had committed came in, and what you left uncommitted is on a branch of its own (`unmerged`)."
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
    // (Never in a channel archived since, or one it was taken out of: nothing of it runs there again. While that cannot
    // be told, it waits for the session's next input.)
    match crate::work::membership(&own, agent.id, place.0).await {
        crate::work::Membership::Member => {}
        crate::work::Membership::Out => {
            tracing::info!("{} no longer works in channel {}: it does not carry on there", agent.username, place.0);
            return;
        }
        crate::work::Membership::Unknown => return crate::work::note_for(&own, place, agent.id, asker.id, words).await,
    }
    let Ok(Some(channel)) = crate::chat::channel_by_id(&own.db, place.0).await else { return };
    let words = |_: bool| words.to_owned();
    crate::told::deliver_as_work(&own, &config, agent, &asker, &channel, place.1, &words, SERVING_WAIT, what).await;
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
            after_restart(&state, &agent).await;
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
    say_change(&state, &agent, &me, &before, &plan).await;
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
    use crate::ids::{c, m, u};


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
    fn the_environment_gives_the_first_wake_ups() {
        let on = |minutes| Some(Plan { on: true, minutes, by: None });
        assert_eq!(Plan::from_env(Some("45")), on(45));
        assert_eq!(Plan::from_env(Some("on")), on(DEFAULT_WAKE_MINUTES));
        assert_eq!(Plan::from_env(Some("")), on(DEFAULT_WAKE_MINUTES));
        assert_eq!(Plan::from_env(Some("off")), Some(Plan::default()));
        // A senseless value sets nothing.
        assert_eq!(Plan::from_env(Some("2")), None);
        assert_eq!(Plan::from_env(None), None);
    }

    #[test]
    fn whoever_turns_them_on_lends_them_their_rights() {
        let form = |on, minutes| AgentWakeUps { on, minutes, ..AgentWakeUps::default() };
        let off = Plan::default();
        // Turned on by Ada (2): hers.
        let ada = check(&form(true, 60), &off, u(2)).unwrap();
        assert_eq!(ada, Plan { on: true, minutes: 60, by: Some(u(2)) });
        // Bo (3) changes only how often: still Ada's.
        assert_eq!(check(&form(true, 15), &ada, u(3)).unwrap().by, Some(u(2)));
        // Turned off, then on by Bo: his.
        let off_again = check(&form(false, 15), &ada, u(3)).unwrap();
        assert_eq!(check(&form(true, 15), &off_again, u(3)).unwrap().by, Some(u(3)));
        // Every 5 minutes to a week.
        assert!(check(&form(true, 4), &off, u(2)).is_err());
        assert!(check(&form(true, MAX_WAKE_MINUTES + 1), &off, u(2)).is_err());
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
    async fn an_agent_that_started_an_update_is_woken_where_it_did_once_polybius_is_back() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-updated").await;
        let (ada, claude) = (&users[0], &users[3]);
        assert_eq!(take_updated_from(&state, claude.id).await, None);
        updated_from(&state, claude.id, (c(5), Some(m(9))), ada.id).await;
        assert_eq!(take_updated_from(&state, claude.id).await, Some(((c(5), Some(m(9))), ada.id)));
        assert_eq!(take_updated_from(&state, claude.id).await, None, "woken there once");
        updated_from(&state, claude.id, (c(5), None), ada.id).await;
        assert_eq!(take_updated_from(&state, claude.id).await, Some(((c(5), None), ada.id)));
        // (As the version before identifiers kept it, restarting into this one: its channel and thread by number.)
        let key = updated_from_key(claude.id);
        crate::db::set_setting(&state.db, &key, Some(&format!("5 9 {}", ada.id))).await.unwrap();
        assert_eq!(take_updated_from(&state, claude.id).await, Some(((c(5), Some(m(9))), ada.id)));
        // (And its asker by number, as a version before people had identifiers kept them.)
        crate::db::set_setting(&state.db, &key, Some("5 0 1")).await.unwrap();
        assert_eq!(take_updated_from(&state, claude.id).await, Some(((c(5), None), crate::ids::u(1))));
        let words = updated_words("10:11", "updated to dev · abc1234 by Ada");
        assert!(words.starts_with("Polybius is back at 10:11 UTC from the update you started here"), "{words}");
        assert!(words.contains("carry on at once"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_new_agent_has_its_wake_ups_off() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wakeups-new").await;
        let ada = &users[0];
        let aria = crate::agents::another(&state, ada, "aria").await;
        let Json(shown) = view(State(state.clone()), CurrentUser(ada.clone()), Path(aria.id)).await.unwrap();
        assert!(!shown.on, "off until a head turns them on");
        assert_eq!(seed(&state, aria.id).await.unwrap(), Plan::default());
        assert_eq!(next(&state, aria.id).await, None, "no wake-up is due");
        stop_agent(&state, aria.id);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_restart_with_nothing_cut_short_wakes_no_one() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-restart").await;
        let (ada, claude) = (&users[0], &users[3]);
        // With its wake-ups on, every hour, the last an hour and a half ago.
        store(&state, claude.id, &Plan { on: true, minutes: 60, by: Some(ada.id) }).await.unwrap();
        let last = now() - 90 * 60_000;
        crate::db::set_setting(&state.db, &last_key(claude.id), Some(&last.to_string())).await.unwrap();
        assert_eq!(carry_on_after(&state, claude, "updated to dev · abc1234 by Ada").await, Vec::new(), "carried on nowhere");
        // Not woken: no wake-ups thread made, no wake-up counted; its rhythm goes on as kept.
        assert_eq!(crate::db::setting(&state.db, &place_key(claude.id)).await.unwrap(), None);
        assert_eq!(last_wake(&state, claude.id).await, Some(last));
        // (Its next one is overdue: it comes after the grace, as the rhythm kept says.)
        assert_eq!(until_next_wake(last_wake(&state, claude.id).await, now(), period(60)), WAKE_GRACE);
        // Where its work was cut short, or where it started the update, it carries on: there only.
        crate::under_way::begin(&state.db, claude.id, (c(5), None), ada.id).await;
        updated_from(&state, claude.id, (c(5), Some(m(9))), ada.id).await;
        let carried = carry_on_after(&state, claude, "updated to dev · abc1234 by Ada").await;
        assert_eq!(carried, [(c(5), None), (c(5), Some(m(9)))]);
        assert_eq!(crate::db::setting(&state.db, &place_key(claude.id)).await.unwrap(), None);
        // What it is told where a restart did cut its work short.
        let cut = crate::under_way::UnderWay {
            place: (c(5), None),
            asker: ada.id,
            since: 1_700_000_000_000,
            subagents: vec![crate::under_way::Subagent { description: "Run the tests".into(), background: true }],
        };
        let words = carry_on_words("10:11", "updated to dev · abc1234 by Ada", &cut);
        assert!(words.starts_with("Polybius restarted at 10:11 UTC (updated to dev · abc1234 by Ada)"), "{words}");
        assert!(words.contains("under way since 22:13 UTC") && words.contains("\"Run the tests\" (in the background)"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_wake_ups_thread_opens_saying_their_real_interval() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-thread").await;
        let (ada, claude) = (&users[0], &users[3]);
        let (channel, root) = crate::agents::wake_thread(&state, claude, ada, 30).await.unwrap();
        let opening = crate::chat::message_by_id(&state.db, root).await.unwrap().unwrap();
        assert_eq!(opening.channel_id, channel.id);
        assert!(opening.body.contains("wakes up here every 30 minutes"), "{}", opening.body);
        // Made once: the next wake-up goes on in it.
        assert_eq!(crate::agents::wake_thread(&state, claude, ada, 90).await.unwrap().1, root);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_wake_ups_thread_is_told_when_a_head_changes_them() {
        let (state, data, users) = crate::deploy::tests::people("wakeups-change").await;
        let (ada, claude) = (&users[0], &users[3]);
        let set = |on: bool, minutes: i64| {
            let form = AgentWakeUps { on, minutes, ..AgentWakeUps::default() };
            let state = state.clone();
            async move { edit(State(state), CurrentUser(ada.clone()), Path(claude.id), Json(form)).await.unwrap().0 }
        };
        // Before the thread is made, a change is said nowhere.
        set(true, 30).await;
        let (channel, root) = crate::agents::wake_thread(&state, claude, ada, 30).await.unwrap();
        let said = || async {
            let messages = crate::chat::messages_in(&state.db, channel.id, Some(root), None).await.unwrap();
            messages.into_iter().filter(|m| m.id != root).map(|m| (m.by_polybius, m.body)).collect::<Vec<_>>()
        };
        assert!(said().await.is_empty());
        // A new interval, then the same again (nothing new), then off, then on again: each change once, by Polybius.
        set(true, 60).await;
        set(true, 60).await;
        set(false, 60).await;
        set(true, 90).await;
        let notices = said().await;
        assert!(notices.iter().all(|(by_polybius, _)| *by_polybius), "{notices:?}");
        let bodies: Vec<&str> = notices.iter().map(|(_, body)| body.as_str()).collect();
        assert_eq!(
            bodies,
            ["Wake-ups now every hour, set by Ada.", "Wake-ups turned off by Ada.", "Wake-ups turned on by Ada: every 90 minutes."]
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
