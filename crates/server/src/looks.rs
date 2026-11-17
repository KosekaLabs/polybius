//! The agent's scheduled looks: it looks in on channels on its own every so often, each in a thread of its own there
//! that goes on from one time to the next (one continuing session), with the rights of the workspace's admin, who set
//! it up (`agents::look_in`). The admin sets them in the settings, for each agent: whether it looks at all, and how
//! often at each channel. They are kept in the settings (`agent_looks_{agent}`); at the first start with none kept,
//! `POLYBIUS_AGENT_SCHEDULE` (entries `CHANNEL:MINUTES`, or `CHANNEL` for every 30 minutes, separated by commas) gives
//! them their first value, and is ignored from then on. A change applies at once. When each look starts is kept in the settings too, so the rhythm
//! goes on across restarts and changes: the next look comes one interval after the last one started, or soon when that
//! is past.

use polybius_protocol::words::words;
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    AgentLooks, Channel, DEFAULT_LOOK_MINUTES, Id, MAX_LOOK_MINUTES, MIN_LOOK_MINUTES, ScheduledLook, User,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult},
};

/// The most channels one agent looks in on.
const MAX_LOOKS: usize = 100;
/// How long an overdue scheduled look waits after a start or a change, so a server that keeps restarting doesn't look
/// each time.
const LOOK_GRACE: Duration = Duration::from_secs(60);

/// An agent's looks, as the settings keep them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Plan {
    on: bool,
    looks: Vec<Look>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Look {
    channel: Id,
    minutes: i64,
}

impl Plan {
    /// How often the agent looks in on `channel`, in minutes, if it does.
    fn every(&self, channel: Id) -> Option<i64> {
        self.looks.iter().find(|l| self.on && l.channel == channel).map(|l| l.minutes)
    }

    /// The looks `POLYBIUS_AGENT_SCHEDULE` sets (`spec`), at the channels of those names that exist (every
    /// `DEFAULT_LOOK_MINUTES` where an entry gives no minutes); on if it names any.
    fn from_env(spec: &str, channels: &[Channel]) -> Self {
        let mut looks: Vec<Look> = Vec::new();
        let default = DEFAULT_LOOK_MINUTES.to_string();
        for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, minutes) = entry.split_once(':').unwrap_or((entry, default.as_str()));
            let Some(minutes) =
                minutes.trim().parse::<i64>().ok().filter(|m| (MIN_LOOK_MINUTES..=MAX_LOOK_MINUTES).contains(m))
            else {
                tracing::warn!("The agent's schedule entry {entry} needs from 5 minutes to a week");
                continue;
            };
            let name = name.trim().trim_start_matches('#');
            let Some(channel) = channels.iter().find(|c| c.name == name) else {
                tracing::warn!("The agent's schedule names #{name}, which is not a channel");
                continue;
            };
            if !looks.iter().any(|l| l.channel == channel.id) {
                looks.push(Look { channel: channel.id, minutes });
            }
        }
        Self { on: !looks.is_empty(), looks }
    }
}

fn key(agent: Id) -> String {
    format!("agent_looks_{agent}")
}

/// The setting that keeps when the scheduled look at a channel last started.
fn last_key(channel: Id) -> String {
    format!("agent_schedule_look_{channel}")
}

async fn stored(state: &AppState, agent: Id) -> ApiResult<Option<Plan>> {
    let kept = crate::db::setting(&state.db, &key(agent)).await?;
    Ok(kept.map(|json| {
        serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("The scheduled looks kept for agent {agent} cannot be read ({e}): none run");
            Plan::default()
        })
    }))
}

async fn store(state: &AppState, agent: Id, plan: &Plan) -> ApiResult<()> {
    let json = serde_json::to_string(plan).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &key(agent), Some(&json)).await
}

/// When the scheduled look at `channel` last started, if one did.
async fn last_look(state: &AppState, channel: Id) -> Option<i64> {
    crate::db::setting(&state.db, &last_key(channel)).await.ok().flatten().and_then(|at| at.parse().ok())
}

/// The account of the agent that works in this workspace (the one configured), if there is one.
async fn working_agent(state: &AppState) -> Option<User> {
    let config = crate::agents::configured_in(&state.db).await?;
    let found = crate::auth::user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str()).await;
    found.ok().flatten().map(|(user, _)| user)
}

/// Gives the agent's looks their first value, from `POLYBIUS_AGENT_SCHEDULE`, when none is kept yet (none at all, and
/// off, when it is not set): from then on the settings rule.
async fn seed(state: &AppState, agent: Id) -> ApiResult<Plan> {
    if let Some(plan) = stored(state, agent).await? {
        return Ok(plan);
    }
    let plan = match std::env::var("POLYBIUS_AGENT_SCHEDULE") {
        Ok(spec) => Plan::from_env(&spec, &crate::chat::all_channels(&state.db).await?),
        Err(_) => Plan::default(),
    };
    store(state, agent, &plan).await?;
    tracing::info!("The agent's scheduled looks start from POLYBIUS_AGENT_SCHEDULE; the settings set them from now on");
    Ok(plan)
}

/// The looks the working agent is to make, as they change: sent by the settings to the tasks that make them.
/// Each workspace's (by its number: each has its own agent).
static PLANS: LazyLock<Mutex<std::collections::HashMap<Id, watch::Sender<Plan>>>> = LazyLock::new(Default::default);

/// Starts the working agent's scheduled looks, one task per channel, and follows the settings as they change.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let Some(agent) = working_agent(&state).await else { return };
        let plan = match seed(&state, agent.id).await {
            Ok(plan) => plan,
            Err(e) => {
                tracing::warn!("The agent's scheduled looks could not be read: {e}");
                return;
            }
        };
        let (tx, mut rx) = watch::channel(plan);
        {
            let mut plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
            if plans.contains_key(&state.workspace.id) {
                return;
            }
            plans.insert(state.workspace.id, tx);
        }
        // The channels a task looks in on (each has one, which ends once its channel is no longer looked at).
        let running: Arc<Mutex<HashSet<Id>>> = Arc::default();
        loop {
            let plan = rx.borrow_and_update().clone();
            if plan.on {
                let mut held = running.lock().unwrap_or_else(PoisonError::into_inner);
                for look in &plan.looks {
                    if held.insert(look.channel) {
                        tracing::info!("The agent looks in on channel {} every {} minutes", look.channel, look.minutes);
                        tokio::spawn(keep_looking(state.clone(), look.channel, rx.clone(), running.clone()));
                    }
                }
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    });
}

/// Looks in on `channel` at its interval, for as long as it is looked at. A look under way always finishes; a change
/// meanwhile applies from the next.
async fn keep_looking(state: AppState, channel: Id, mut plan: watch::Receiver<Plan>, running: Arc<Mutex<HashSet<Id>>>) {
    let mut last = last_look(&state, channel).await;
    loop {
        let minutes = {
            let mut held = running.lock().unwrap_or_else(PoisonError::into_inner);
            match plan.borrow_and_update().every(channel) {
                Some(minutes) => minutes,
                None => {
                    held.remove(&channel);
                    return;
                }
            }
        };
        let period = Duration::from_secs(u64::try_from(minutes).unwrap_or(1).max(1) * 60);
        tokio::select! {
            () = tokio::time::sleep(until_next_look(last, now(), period)) => {}
            changed = plan.changed() => {
                if changed.is_err() {
                    running.lock().unwrap_or_else(PoisonError::into_inner).remove(&channel);
                    return;
                }
                continue;
            }
        }
        // (Kept before the look, so a restart during it doesn't start it again at once.)
        let started = now();
        last = Some(started);
        if let Err(problem) = crate::db::set_setting(&state.db, &last_key(channel), Some(&started.to_string())).await {
            tracing::warn!("The agent could not note its look at channel {channel}: {problem}");
        }
        if let Err(problem) = crate::agents::look_in(&state, channel, minutes).await {
            tracing::warn!("The agent's scheduled look at channel {channel} failed: {problem}");
        }
    }
}

/// How long to wait, at `now`, for the next scheduled look, when the last one started at `last` (both in milliseconds
/// since the Unix epoch) and they come every `period`. With no look yet, one full period; when it is overdue, the grace;
/// never more than one period, even when the clock has gone back.
fn until_next_look(last: Option<i64>, now: i64, period: Duration) -> Duration {
    let Some(last) = last else { return period };
    let period_ms = i64::try_from(period.as_millis()).unwrap_or(i64::MAX);
    match u64::try_from(last.saturating_add(period_ms).saturating_sub(now)) {
        Ok(left) if left > 0 => Duration::from_millis(left).min(period),
        _ => LOOK_GRACE,
    }
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// An agent's looks as the settings show them: only at channels that are still there (not archived).
async fn shown(state: &AppState, agent: Id) -> ApiResult<AgentLooks> {
    let plan = stored(state, agent).await?.unwrap_or_default();
    let channels = crate::chat::all_channels(&state.db).await?;
    let mut looks = Vec::new();
    for look in plan.looks.iter().filter(|l| channels.iter().any(|c| c.id == l.channel)) {
        looks.push(ScheduledLook {
            channel_id: look.channel,
            minutes: look.minutes,
            last: last_look(state, look.channel).await,
        });
    }
    let works = working_agent(state).await.is_some_and(|u| u.id == agent);
    Ok(AgentLooks { on: plan.on, looks, works })
}

/// `GET /api/agents/{id}/looks`: an agent's scheduled looks (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentLooks>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(shown(&state, agent.id).await?))
}

/// What is wrong with looks the admin sets, if anything: each at a channel that is there (not archived), once, every
/// 5 minutes to a week.
fn check(form: &AgentLooks, channels: &[Channel]) -> ApiResult<Plan> {
    if form.looks.len() > MAX_LOOKS {
        return Err(ApiError::BadRequest(words("An agent looks in on {max} channels at most.").with("max", MAX_LOOKS)));
    }
    let mut looks: Vec<Look> = Vec::new();
    for look in &form.looks {
        if !channels.iter().any(|c| c.id == look.channel_id) {
            return Err(ApiError::BadRequest("An agent looks in only on a channel that is there.".into()));
        }
        if !(MIN_LOOK_MINUTES..=MAX_LOOK_MINUTES).contains(&look.minutes) {
            return Err(ApiError::BadRequest("A look comes every 5 minutes at least, and every week at most.".into()));
        }
        if looks.iter().any(|l| l.channel == look.channel_id) {
            return Err(ApiError::BadRequest("Each channel is looked in on at one interval.".into()));
        }
        looks.push(Look { channel: look.channel_id, minutes: look.minutes });
    }
    Ok(Plan { on: form.on, looks })
}

/// `PUT /api/agents/{id}/looks`: the admin sets whether an agent looks in on its own, and how often at each channel.
/// It applies at once.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<AgentLooks>,
) -> ApiResult<Json<AgentLooks>> {
    let agent = agent_for(&state, &me, id).await?;
    let plan = check(&form, &crate::chat::all_channels(&state.db).await?)?;
    store(&state, agent.id, &plan).await?;
    let tx = PLANS.lock().unwrap_or_else(PoisonError::into_inner).get(&state.workspace.id).cloned();
    if let Some(tx) = tx
        && working_agent(&state).await.is_some_and(|u| u.id == agent.id)
    {
        tx.send_replace(plan);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: Id, name: &str) -> Channel {
        serde_json::from_value(serde_json::json!({ "id": id, "kind": "channel", "name": name, "topic": "", "members": [] }))
            .unwrap()
    }

    #[test]
    fn scheduled_looks_keep_their_rhythm() {
        let period = Duration::from_secs(30 * 60);
        let minute = 60_000;
        let now = 1_000 * minute;
        // Never looked: one full period, as on a first start.
        assert_eq!(until_next_look(None, now, period), period);
        // Looked 10 minutes ago: the 20 minutes left.
        assert_eq!(until_next_look(Some(now - 10 * minute), now, period), Duration::from_secs(20 * 60));
        // Just looked: one full period.
        assert_eq!(until_next_look(Some(now), now, period), period);
        // Due right now, or overdue after a restart: the grace, however long ago.
        assert_eq!(until_next_look(Some(now - 30 * minute), now, period), LOOK_GRACE);
        assert_eq!(until_next_look(Some(now - 45 * minute), now, period), LOOK_GRACE);
        assert_eq!(until_next_look(Some(0), now, period), LOOK_GRACE);
        // The clock went back 10 minutes since the last look: still one period at most.
        assert_eq!(until_next_look(Some(now + 10 * minute), now, period), period);
        assert_eq!(until_next_look(Some(i64::MAX), now, period), period);
        // The interval changed from 30 minutes to an hour, 10 minutes after a look: 50 minutes left; to 5 minutes,
        // overdue: soon.
        assert_eq!(until_next_look(Some(now - 10 * minute), now, period * 2), Duration::from_secs(50 * 60));
        assert_eq!(until_next_look(Some(now - 10 * minute), now, Duration::from_secs(5 * 60)), LOOK_GRACE);
    }

    #[test]
    fn the_environment_gives_the_first_looks() {
        let channels = [channel(3, "design"), channel(4, "engine")];
        let plan = Plan::from_env("design:30, #engine:120, nowhere:30, engine:15, design:2, bad", &channels);
        assert_eq!(plan, Plan { on: true, looks: vec![Look { channel: 3, minutes: 30 }, Look { channel: 4, minutes: 120 }] });
        assert_eq!(plan.every(3), Some(30));
        assert_eq!(plan.every(5), None);
        // A channel alone: every 30 minutes.
        assert_eq!(Plan::from_env("engine", &channels).looks, [Look { channel: 4, minutes: 30 }]);
        // Nothing valid: none, and off.
        assert_eq!(Plan::from_env("nowhere:30", &channels), Plan::default());
        // Off, nothing runs.
        assert_eq!(Plan { on: false, ..plan }.every(3), None);
    }

    #[test]
    fn only_sensible_looks_are_kept() {
        let channels = [channel(3, "design"), channel(4, "engine")];
        let look = |channel_id, minutes| ScheduledLook { channel_id, minutes, last: Some(1) };
        let form = |looks| AgentLooks { on: true, looks, works: true };
        let plan = check(&form(vec![look(3, 60), look(4, 5)]), &channels).unwrap();
        assert_eq!(plan.looks, [Look { channel: 3, minutes: 60 }, Look { channel: 4, minutes: 5 }]);
        assert!(check(&form(vec![look(5, 60)]), &channels).is_err());
        assert!(check(&form(vec![look(3, 4)]), &channels).is_err());
        assert!(check(&form(vec![look(3, MAX_LOOK_MINUTES + 1)]), &channels).is_err());
        assert!(check(&form(vec![look(3, 60), look(3, 30)]), &channels).is_err());
    }

    #[test]
    fn intervals_in_words() {
        assert_eq!(every(30), "every 30 minutes");
        assert_eq!(every(60), "every hour");
        assert_eq!(every(120), "every 2 hours");
        assert_eq!(every(90), "every 90 minutes");
    }

    #[tokio::test]
    async fn only_the_admin_sets_an_agent_s_looks() {
        let (state, data, users) = crate::deploy::tests::people("looks").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'engine', 1, 0)", ())
            .await
            .unwrap();
        let engine = crate::chat::all_channels(&state.db).await.unwrap().into_iter().find(|c| c.name == "engine").unwrap();
        let me = |u: &User| CurrentUser(u.clone());
        let form = AgentLooks {
            on: true,
            looks: vec![ScheduledLook { channel_id: engine.id, minutes: 60, last: None }],
            works: false,
        };
        let refused = edit(State(state.clone()), me(bo), Path(claude.id), Json(form.clone())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(matches!(view(State(state.clone()), me(bo), Path(claude.id)).await, Err(ApiError::Forbidden(_))));
        // Not an agent.
        let wrong = edit(State(state.clone()), me(ada), Path(bo.id), Json(form.clone())).await;
        assert!(matches!(wrong, Err(ApiError::NotFound(_))));
        // None kept yet: off.
        let Json(shown) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        assert!(!shown.on && shown.looks.is_empty());
        let Json(shown) = edit(State(state.clone()), me(ada), Path(claude.id), Json(form)).await.unwrap();
        assert!(shown.on);
        assert_eq!(shown.looks.iter().map(|l| (l.channel_id, l.minutes)).collect::<Vec<_>>(), [(engine.id, 60)]);
        // Once kept, the environment is not read again.
        assert_eq!(seed(&state, claude.id).await.unwrap().looks, [Look { channel: engine.id, minutes: 60 }]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
