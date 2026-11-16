//! Telling the agents when someone comes back online, so an agent asked to do something "when they are back" (pass a
//! message on, ask them something) does it then. A person is back when their first page opens while none was open
//! (`presence::Back`): being idle and active again is not coming back, only being offline is; and only after `AWAY` or
//! more with no page open, so a reload, a restart or a network that drops for a moment is not being away.
//!
//! Each agent with it on is then told (the settings, Agents: `agent_wake_{agent}`, on until turned off), whether or not
//! a session of its runs: in its direct conversation with them, with their rights (so it may write to them there, and
//! reads only what they may read), as Polybius tells it something for it alone. Nothing of it shows in that
//! conversation: the notice is no message, and the work is not shown there (`jobs::Job::unseen`); the agent's status says
//! it is at work, never where. The agent may answer nothing: an answer that is only the word quiet, or none, posts
//! nothing, and Polybius says nothing of the work unless it changed something (where the changes went). What it writes
//! there with its tools, or answers otherwise, is posted as its own words, as usual. It runs as a scheduled look does
//! (one run, going on from that conversation's session); what they ask of the agent there meanwhile goes first: the run
//! gives way (stopped, as from the settings), so their message never waits on it, and the session goes on with it.
//!
//! No storms: an agent is told of a person at most once an hour (`agent_wake_told_{agent}_{person}`), and never while
//! that person has work of the agent's under way. Since when each person has had no page open is kept across restarts
//! (`people_offline_since`, stored by `presence`): a restart is not being away, but being away across one counts in
//! full.

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentJob, AgentWake, Channel, Id, Message, User, WAKE_AWAY_MINUTES, access::Act};

use crate::{
    AppState,
    access::Access,
    db::Db,
    ended::Ending,
    error::{ApiError, ApiResult},
    jobs::Job,
    presence::Back,
    work::Done,
};

/// How long a person must have had no page open for their coming back to be told (ten minutes): shorter, and a page
/// reloaded, a phone that drops its connection for a moment or a restart of the server would count as being away.
pub const AWAY: i64 = WAKE_AWAY_MINUTES * 60 * 1000;
/// An agent is told of each person once in this time at most (an hour).
pub const ONCE_IN: i64 = 60 * 60 * 1000;

/// How often the work of telling the agent looks whether something else was asked of it in that conversation.
const GIVE_WAY_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// What the agent's instructions say of it, when it is on for the agent.
const TOLD: &str = "\n\nWhen someone comes back online after a while away, Polybius tells you so in your direct \
     conversation with them, for you alone (they see nothing of it): do then what you meant to do for them, if anything; \
     otherwise answer only the word quiet, and nothing is posted.";

/// The setting that keeps since when each person with no page open has had none.
const OFFLINE: &str = "people_offline_since";

fn key(agent: Id) -> String {
    format!("agent_wake_{agent}")
}

fn told_key(agent: Id, person: Id) -> String {
    format!("agent_wake_told_{agent}_{person}")
}

/// Whether it is on, as the setting keeps it: on unless turned off (`0`).
fn read(kept: Option<&str>) -> bool {
    kept.is_none_or(|kept| kept.trim() != "0")
}

/// Whether `agent` is told when someone comes back online.
pub async fn on(state: &AppState, agent: Id) -> bool {
    read(crate::db::setting(&state.db, &key(agent)).await.ok().flatten().as_deref())
}

/// What the agent's instructions say of it: a line when it is on for `agent`; nothing when it is off, so the agent never
/// counts on being told.
pub async fn instructions(state: &AppState, agent: Id) -> &'static str {
    if on(state, agent).await { TOLD } else { "" }
}

/// Since when each person with no page open has had none, as stored (`presence` keeps it, and stores it as it changes).
pub async fn offline_stored(db: &Db) -> Vec<(Id, i64)> {
    let kept = crate::db::setting(db, OFFLINE).await.ok().flatten();
    kept.and_then(|json| {
        serde_json::from_str(&json)
            .inspect_err(|e| tracing::warn!("Since when people have been offline cannot be read ({e}): it starts anew"))
            .ok()
    })
    .unwrap_or_default()
}

/// Stores since when each person with no page open has had none.
pub async fn keep_offline(db: &Db, offline: &[(Id, i64)]) {
    let Ok(json) = serde_json::to_string(offline) else { return };
    if let Err(e) = crate::db::set_setting(db, OFFLINE, Some(&json)).await {
        tracing::warn!("Could not store since when people have been offline: {e}");
    }
}

/// Whether coming back as `back` is worth telling an agent last told of that person at `told`: after `AWAY` or more
/// with no page open, and `ONCE_IN` or more after the last time.
fn worth_telling(back: &Back, told: Option<i64>) -> bool {
    back.at.saturating_sub(back.offline_since) >= AWAY && told.is_none_or(|told| back.at.saturating_sub(told) >= ONCE_IN)
}

/// Whether other work is under way in `place` than the agent being told someone came back (`ours`): something they
/// asked of it there since.
fn asked_meanwhile(jobs: &[AgentJob], place: crate::jobs::Place, ours: u64) -> bool {
    jobs.iter().any(|job| job.id != ours && (job.channel_id, job.thread_root) == place)
}

/// Whether `person` has work of `agent`'s under way (`jobs`), anywhere: then it is busy with them already.
fn busy(jobs: &[AgentJob], agent: Id, person: Id) -> bool {
    jobs.iter().any(|job| job.user_id == agent && job.asker_id == person)
}

/// Whether `agent` is to be told that someone came back as `back`: it is on for it, they were away long enough, it was
/// not told of them in the last hour, and none of its work for them is under way (`jobs`).
async fn due(state: &AppState, agent: Id, back: &Back, jobs: &[AgentJob]) -> bool {
    if busy(jobs, agent, back.user) || !on(state, agent).await {
        return false;
    }
    let told = crate::db::setting(&state.db, &told_key(agent, back.user)).await.ok().flatten();
    worth_telling(back, told.and_then(|at| at.parse().ok()))
}

/// Notes that `agent` was told of `person` at `at` (before it works on it, so no second one starts meanwhile).
async fn note_told(state: &AppState, agent: Id, person: Id, at: i64) {
    if let Err(e) = crate::db::set_setting(&state.db, &told_key(agent, person), Some(&at.to_string())).await {
        tracing::warn!("Could not note that agent {agent} was told user {person} came back: {e}");
    }
}

/// What the agent is told: who came back, when, and since when they were offline, in Polybius's words; that it is for
/// it alone; and what to answer when there is nothing for them.
fn words(person: &User, back: &Back) -> String {
    format!(
        "{name} came back online at {at}, after being offline since {since}. Polybius tells you so here, in your direct \
         conversation with {name}, for you alone: they see nothing of it. If you meant to do something for them when they \
         came back (pass a message on, ask them something: see your memory), do it now, here. Your final answer is posted \
         here, for them, unless it is only the word quiet: when there is nothing for them, answer only quiet.",
        name = person.display_name,
        at = crate::notices::clock(back.at),
        since = crate::notices::clock(back.offline_since),
    )
}

/// Tells the agents of those who came back (from `presence::tell`), each in the background.
pub fn back(state: &AppState, back: &[Back]) {
    for back in back.iter().filter(|b| worth_telling(b, None)).copied() {
        let state = state.clone();
        tokio::spawn(async move { tell_agents(&state, back).await });
    }
}

/// Tells the agent working in the workspace (the one configured: one for now) that someone came back as `back`, if it
/// is due, and if it can work (Claude Code, contained, signed in).
async fn tell_agents(state: &AppState, back: Back) {
    let Ok(Some(person)) = crate::auth::user_by_id(&state.db, back.user).await else { return };
    if person.is_agent {
        return;
    }
    let Some(config) = crate::agents::configured_in(&state.db).await else { return };
    let found = crate::auth::user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str()).await;
    let Ok(Some((agent, _))) = found else { return };
    if !due(state, agent.id, &back, &crate::jobs::snapshot()).await {
        return;
    }
    if let Some(problem) = crate::work::unable(state, &config).await {
        tracing::info!("{} is not told that {} came back online: {problem}", agent.username, person.username);
        return;
    }
    note_told(state, agent.id, person.id, back.at).await;
    tracing::info!("{} is told that {} came back online", agent.username, person.username);
    let told = tell(state, &agent, &person, &back, async |direct, message, job, words| {
        crate::work::work(state, &config, &agent, direct, message, job, crate::work::Asked::Told(words)).await
    })
    .await;
    if let Err(problem) = told {
        tracing::warn!("{} could not be told that {} came back online: {problem}", agent.username, person.username);
    }
}

/// Tells `agent` that `person` came back as `back`: in its direct conversation with them (opened if need be), for
/// them, with `run` doing the work, given that conversation, what asks (theirs, as far as whom it works for goes: it
/// reads nothing of it), the work (unseen) and the words. Posts its answer there unless it is quiet; Polybius's own
/// word only where its changes went, if it changed something.
async fn tell<R>(state: &AppState, agent: &User, person: &User, back: &Back, run: R) -> Result<(), String>
where
    R: AsyncFnOnce(&Channel, &Message, &Job, &str) -> Result<Done, String>,
{
    let said = |e: ApiError| e.to_string();
    let direct = match crate::chat::direct_of(&state.db, agent.id, person.id).await.map_err(said)? {
        Some(direct) => direct,
        None => {
            let _gate = state.writes.lock().await;
            crate::chat::direct_between(state, agent.id, person.id).await.map_err(said)?.0
        }
    };
    let asks = Message {
        id: 0,
        channel_id: direct.id,
        author_id: person.id,
        thread_root: None,
        body: String::new(),
        created_at: back.at,
        edited_at: None,
        reply_count: 0,
        attachments: Vec::new(),
        push: None,
        pull: None,
        anchor: None,
        permission: None,
        by_polybius: false,
    };
    let place = (direct.id, None);
    let job = Job::unseen(state, place, agent.id, person.id);
    let told = words(person, back);
    let done = {
        let mut run = std::pin::pin!(run(&direct, &asks, &job, &told));
        // (What they ask of the agent there meanwhile goes first: this gives way, so it never waits on it. It is stopped
        // as from the settings, and its session goes on with their message.)
        loop {
            tokio::select! {
                done = &mut run => break done,
                () = tokio::time::sleep(GIVE_WAY_EVERY) => {
                    if asked_meanwhile(&crate::jobs::snapshot(), place, job.id()) {
                        job.stop("Polybius");
                    }
                }
            }
        }
    };
    drop(job);
    let done = done?;
    // (A run a restart cut short does not run again, and says nothing unless it left changes.)
    let answer = if crate::agents::quiet(&done.answer) || done.resumes { String::new() } else { done.answer };
    let notice = match (done.changes.is_empty(), done.resumes) {
        (true, _) => None,
        (false, true) => Some(format!("A restart of Polybius cut {}'s work short.", agent.display_name)),
        (false, false) => done.notice,
    };
    let ending = Ending::of(answer, done.sent_here, notice, &done.changes);
    crate::ended::post(state, &direct, agent, None, None, ending).await;
    Ok(())
}

/// The agent `id`, for whoever may change the agents' settings: refused to anyone else, not found if it is not an
/// agent.
async fn agent_for(state: &AppState, access: &Access, id: Id) -> ApiResult<User> {
    access.require(Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/wake`: whether an agent is told when someone comes back online.
pub async fn view(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<AgentWake>> {
    let agent = agent_for(&state, &access, id).await?;
    Ok(Json(AgentWake { on: on(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/wake`: whether an agent is told when someone comes back online, from the next one.
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<AgentWake>,
) -> ApiResult<Json<AgentWake>> {
    let agent = agent_for(&state, &access, id).await?;
    crate::db::set_setting(&state.db, &key(agent.id), (!form.on).then_some("0")).await?;
    let on = on(&state, agent.id).await;
    let turned = if on { "on" } else { "off" };
    tracing::info!("{} turned {turned} telling {} when someone comes back online", access.me.username, agent.username);
    Ok(Json(AgentWake { on }))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Event;

    use super::*;

    const MINUTE: i64 = 60_000;

    fn back(user: Id, offline_since: i64, at: i64) -> Back {
        Back { user, at, offline_since }
    }

    fn job(agent: Id, asker: Id) -> AgentJob {
        AgentJob {
            id: 1,
            channel_id: 9,
            thread_root: None,
            user_id: agent,
            asker_id: asker,
            started_at: 0,
            step: String::new(),
            waiting: false,
        }
    }

    #[test]
    fn only_a_real_return_is_told_once_an_hour() {
        let now = 1_000 * MINUTE;
        // Offline for two hours, never told: told.
        assert!(worth_telling(&back(2, now - 120 * MINUTE, now), None));
        // Offline for ten minutes exactly: told; a reload, a moment without a network, a restart: not.
        assert!(worth_telling(&back(2, now - AWAY, now), None));
        assert!(!worth_telling(&back(2, now - AWAY + 1, now), None));
        assert!(!worth_telling(&back(2, now - 3_000, now), None));
        // Told 59 minutes ago: not again; an hour ago or more: again.
        assert!(!worth_telling(&back(2, now - 120 * MINUTE, now), Some(now - 59 * MINUTE)));
        assert!(worth_telling(&back(2, now - 120 * MINUTE, now), Some(now - ONCE_IN)));
        // Busy with them already (its work for them, wherever it is): not; with someone else, or another agent's: told.
        assert!(busy(&[job(4, 2)], 4, 2));
        assert!(!busy(&[job(4, 3), job(5, 2)], 4, 2));
        // Other work in that conversation (theirs, since): it gives way; its own, or elsewhere: not.
        assert!(asked_meanwhile(&[job(4, 2)], (9, None), 2));
        assert!(!asked_meanwhile(&[job(4, 2)], (9, None), 1));
        assert!(!asked_meanwhile(&[job(4, 2)], (9, Some(3)), 2));
        assert!(read(None) && read(Some("1")) && !read(Some("0")) && !read(Some(" 0 ")));
    }

    #[tokio::test]
    async fn an_agent_is_told_only_when_due() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wake-due").await;
        let (bo, agent) = (&users[1], &users[3]);
        let now = crate::db::now();
        let away = back(bo.id, now - 30 * MINUTE, now);
        // On until turned off.
        assert!(on(&state, agent.id).await);
        assert!(due(&state, agent.id, &away, &[]).await);
        // Not back for long enough; or busy with Bo already.
        assert!(!due(&state, agent.id, &back(bo.id, now - 2 * MINUTE, now), &[]).await);
        assert!(!due(&state, agent.id, &away, &[job(agent.id, bo.id)]).await);
        // Told: not again within the hour, whatever comes; again after it.
        note_told(&state, agent.id, bo.id, now).await;
        assert!(!due(&state, agent.id, &back(bo.id, now + 15 * MINUTE, now + 40 * MINUTE), &[]).await);
        assert!(due(&state, agent.id, &back(bo.id, now + 30 * MINUTE, now + 61 * MINUTE), &[]).await);
        // Turned off: never.
        crate::db::set_setting(&state.db, &key(agent.id), Some("0")).await.unwrap();
        assert!(!on(&state, agent.id).await);
        assert!(!due(&state, agent.id, &back(bo.id, now, now + 3 * ONCE_IN), &[]).await);
        // Since when people have been offline goes through a restart.
        assert!(offline_stored(&state.db).await.is_empty());
        keep_offline(&state.db, &[(bo.id, now - 5), (users[2].id, now - 9)]).await;
        assert_eq!(offline_stored(&state.db).await, [(bo.id, now - 5), (users[2].id, now - 9)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_is_told_in_their_direct_conversation_for_it_alone() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wake-tell").await;
        let (bo, agent) = (&users[1], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, bo.id).await.unwrap();
        let mut bos_page = state.live.connect_as(bo.id);
        let now = crate::db::now();
        let away = back(bo.id, now - 100 * MINUTE, now);
        let posted = async || crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap();
        // Quiet: nothing posted, and nothing shown to Bo of the work.
        let mut given = None;
        tell(&state, agent, bo, &away, async |channel, asks, job, words| {
            let working = crate::jobs::snapshot().into_iter().find(|j| (j.channel_id, j.thread_root) == job.place());
            given = Some((channel.id, job.place(), asks.author_id, working.map(|j| (j.user_id, j.asker_id)), words.to_owned()));
            Ok(Done::new("Quiet.".into(), Vec::new()))
        })
        .await
        .unwrap();
        let (channel, place, asker, working, words) = given.unwrap();
        assert_eq!((channel, place, asker, working), (direct.id, (direct.id, None), bo.id, Some((agent.id, bo.id))));
        let expected = format!(
            "Bo came back online at {}, after being offline since {}. Polybius tells you so here",
            crate::notices::clock(now),
            crate::notices::clock(now - 100 * MINUTE)
        );
        assert!(words.starts_with(&expected), "{words}");
        assert!(words.contains("answer only quiet"), "{words}");
        assert!(posted().await.is_empty());
        let shown = bos_page.drain();
        assert!(
            !shown.iter().any(|e| matches!(e, Event::AgentJob(_) | Event::AgentJobEnded { .. } | Event::Thinking { .. })),
            "{shown:?}"
        );
        // Sent through its tools: posted already, not again; nothing to say but changes: only where they went, by Polybius.
        let sent = async |_: &Channel, _: &Message, _: &Job, _: &str| {
            Ok(Done { sent_here: true, ..Done::new("Asked.".into(), Vec::new()) })
        };
        tell(&state, agent, bo, &away, sent).await.unwrap();
        assert!(posted().await.is_empty());
        let changed = async |_: &Channel, _: &Message, _: &Job, _: &str| {
            Ok(Done::new("quiet".into(), vec!["Claude's changes came into #design.".into()]))
        };
        tell(&state, agent, bo, &away, changed).await.unwrap();
        let got = posted().await;
        assert_eq!(
            got.iter().map(|m| (m.by_polybius, m.body.as_str())).collect::<Vec<_>>(),
            [(true, "Claude's changes came into #design.")]
        );
        // An answer for Bo is posted, as the agent's.
        let answer = async |_: &Channel, _: &Message, _: &Job, _: &str| {
            Ok(Done::new("Welcome back. Ada asks: lunch?".into(), Vec::new()))
        };
        tell(&state, agent, bo, &away, answer).await.unwrap();
        let last = posted().await.pop().unwrap();
        assert_eq!((last.author_id, last.by_polybius, last.body.as_str()), (agent.id, false, "Welcome back. Ada asks: lunch?"));
        // Bo asks the agent there meanwhile: the run gives way at once (stopped), and says nothing.
        let theirs = Job::begin(&state, &direct, (direct.id, None), agent.id, bo.id);
        let waits = async |_: &Channel, _: &Message, job: &Job, _: &str| {
            let who = job.stopped().await;
            Ok(Done::ended(crate::ended::stopped(&who, "Claude", ""), Vec::new()))
        };
        let gave_way = tokio::time::timeout(std::time::Duration::from_secs(5), tell(&state, agent, bo, &away, waits)).await;
        assert!(matches!(gave_way, Ok(Ok(()))));
        drop(theirs);
        // A failure says nothing there either.
        let failed = async |_: &Channel, _: &Message, _: &Job, _: &str| Err("no bubblewrap".to_owned());
        assert!(tell(&state, agent, bo, &away, failed).await.is_err());
        assert_eq!(posted().await.len(), 2);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_a_head_turns_it_off() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wake-setting").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let as_ = async |u: &User| crate::access::tests::as_access(&state, u).await;
        let refused = view(State(state.clone()), as_(bo).await, Path(agent.id)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let refused = edit(State(state.clone()), as_(bo).await, Path(agent.id), Json(AgentWake { on: false })).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let wrong = view(State(state.clone()), as_(ada).await, Path(bo.id)).await;
        assert!(matches!(wrong, Err(ApiError::NotFound(_))));
        assert_eq!(view(State(state.clone()), as_(ada).await, Path(agent.id)).await.unwrap().0, AgentWake { on: true });
        let told = instructions(&state, agent.id).await;
        assert!(told.contains("comes back online") && told.contains("answer only the word quiet"), "{told}");
        let Json(off) =
            edit(State(state.clone()), as_(ada).await, Path(agent.id), Json(AgentWake { on: false })).await.unwrap();
        assert_eq!(off, AgentWake { on: false });
        assert!(!on(&state, agent.id).await);
        assert_eq!(instructions(&state, agent.id).await, "");
        let Json(again) =
            edit(State(state.clone()), as_(ada).await, Path(agent.id), Json(AgentWake { on: true })).await.unwrap();
        assert_eq!(again, AgentWake { on: true });
        assert_eq!(crate::db::setting(&state.db, &key(agent.id)).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
