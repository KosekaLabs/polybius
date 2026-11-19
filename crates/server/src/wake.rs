//! Telling the agents when someone comes back online, so an agent asked to do something "when they are back" (pass a
//! message on, ask them something) does it then. A person is back when their first page opens while none was open
//! (`presence::Back`): being idle and active again is not coming back, only being offline is; and only after `AWAY` or
//! more with no page open, so a reload, a restart or a network that drops for a moment is not being away.
//!
//! The agent working in the workspace is then told, every time, whether or not a session of its runs: in its direct
//! conversation with them, with their rights (so it may write to them there, and reads only what they may read), as
//! Polybius tells it something for it alone (see `told`). It is how Polybius works: no setting turns it off, and no
//! count holds it back. Nothing of it shows in that conversation: the notice is no message, and the work is not shown
//! there (`jobs::Job::unseen`); the agent's status says it is at work, never where. The agent may answer nothing, and
//! Polybius says nothing of the work unless it changed something (where the changes went). What it writes there with
//! its tools is posted as its own words, as usual; nothing else it writes is (see `speaking`). A session of its at work there takes it into its turn; other work under way there goes first (the
//! notice waits for it, ten minutes at most); otherwise it runs as a scheduled wake-up does (one run, going on from that
//! conversation's session), and what they ask of the agent there meanwhile goes first: the run gives way (stopped, as
//! from the settings), so their message never waits on it, and the session goes on with it.
//!
//! Since when each person has had no page open is kept across restarts (`people_offline_since`, stored by
//! `presence`): a restart is not being away, but being away across one counts in full.

use std::time::Duration;

use polybius_protocol::{Channel, Id, Message, User, WAKE_AWAY_MINUTES};

use crate::{AppState, db::Db, error::ApiError, jobs::Job, presence::Back, told::Delivered, work::Done};

/// How long a person must have had no page open for their coming back to be told (five minutes): shorter, and a page
/// reloaded, a phone that drops its connection for a moment or a restart of the server would count as being away.
pub const AWAY: i64 = WAKE_AWAY_MINUTES * 60 * 1000;
/// How long the notice waits for other work under way in that conversation to end.
const WAIT_AT_MOST: Duration = Duration::from_secs(10 * 60);

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone comes back online after a while away, Polybius tells you so, for you alone \
     (they see nothing of it): into a turn of yours under way in your direct conversation with them; or, when you keep \
     something due for them (a fact `about` them with a `due` time, see `remember`: that is how you ask to be told), in \
     a turn of its own there. Do then what you meant to do for them, if anything; otherwise answer only the word quiet, \
     and nothing is posted.";

/// The setting that keeps since when each person with no page open has had none.
const OFFLINE: &str = "people_offline_since";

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

/// Whether coming back as `back` is worth telling: after `AWAY` or more with no page open.
fn worth_telling(back: &Back) -> bool {
    back.at.saturating_sub(back.offline_since) >= AWAY
}

/// What the agent is told: who came back, when, and since when they were offline, in Polybius's words; that it is for
/// it alone; and what to answer when there is nothing for them. `joined`: it comes into a turn under way.
fn words(person: &User, back: &Back, joined: bool) -> String {
    let said = format!(
        "{name} came back online at {at}, after being offline since {since}.",
        name = person.display_name,
        at = crate::notices::clock(back.at),
        since = crate::notices::clock(back.offline_since),
    );
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} If you meant to do something for them when they \
             came back, do it in your direct conversation with them; otherwise carry on with your work. If this is all you \
             have to answer, answer only the word quiet, and nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, in your direct conversation with {name}, for you alone: they see nothing of \
         it. If you meant to do something for them when they came back (pass a message on, ask them something: see your \
         memory), do it now, here, with your tools: nothing you write outside a tool call reaches them. When there is \
         nothing for them, send nothing, and answer only quiet.",
        name = person.display_name,
    )
}

/// Tells the agent of those who came back (from `presence::tell`), each in the background. A newcomer's first
/// connection is told as their joining instead (see `joined`).
pub fn back(state: &AppState, back: &[Back]) {
    for back in back.iter().copied() {
        let state = state.clone();
        tokio::spawn(async move {
            if !crate::joined::first_connection(&state, back.user).await && worth_telling(&back) {
                tell_agent(&state, back).await;
            }
        });
    }
}

/// Tells every agent working in the workspace that someone came back as `back`, each that can work (Claude Code,
/// contained, signed in), each in its direct conversation with them.
async fn tell_agent(state: &AppState, back: Back) {
    let Ok(Some(person)) = crate::auth::user_by_id(&state.db, back.user).await else { return };
    if person.is_agent {
        return;
    }
    let what = format!("that {} came back online", person.username);
    for (own, config, agent) in crate::told::working_agents(state, &what).await {
        let person = person.clone();
        let what = what.clone();
        tokio::spawn(async move { tell_one(&own, &config, &agent, &person, back, &what).await });
    }
}

/// Whether `agent` keeps something due for `person`: a fact about them (`about`) with a time it comes due, active.
/// Only then is it told in a turn of its own that they came back: a turn reads its whole context again, which a
/// notice with nothing to do for them does not deserve.
async fn something_due(state: &AppState, agent: &User, person: &User) -> bool {
    let Ok(memories) = crate::memory::of_agent(&state.db, agent.id).await else { return false };
    memories.iter().any(|m| {
        m.status == polybius_protocol::memory::MemoryStatus::Active && m.subject_id == Some(person.id) && m.due_at.is_some()
    })
}

/// Tells one agent (`state`: the workspace as it works in it) that `person` came back as `back`: into its turn under
/// way in their direct conversation; else, only when it keeps something due for them, in a turn of its own.
async fn tell_one(state: &AppState, config: &crate::agents::Agent, agent: &User, person: &User, back: Back, what: &str) {
    if let Ok(Some(direct)) = crate::chat::direct_of(&state.db, agent.id, person.id).await
        && crate::work::tell_turn((direct.id, None), agent.id, &words(person, &back, true)).await
    {
        tracing::info!("{} is told in its turn {what}", agent.username);
        return;
    }
    if !something_due(state, agent, person).await {
        tracing::info!("{} is not told {what}: it keeps nothing due for them, and no turn of its runs there", agent.username);
        return;
    }
    let run = async |c: &Channel, m: &Message, job: &Job, w: &str| {
        crate::work::work(state, config, agent, c, m, job, crate::work::Asked::Told(w)).await
    };
    match tell(state, agent, person, &back, WAIT_AT_MOST, run).await {
        Ok(Delivered::Joined) => tracing::info!("{} is told in its session {what}", agent.username),
        Ok(Delivered::Ran) => tracing::info!("{} was told {what}", agent.username),
        Ok(Delivered::Skipped) => tracing::info!("{} is not told {what}: other work is under way there", agent.username),
        Err(problem) => tracing::warn!("{} could not be told {what}: {problem}", agent.username),
    }
}

/// Tells `agent` that `person` came back as `back`: in its direct conversation with them (opened if need be), for
/// them, as `told::deliver` does (waiting `wait` at most for other work there), with `run` doing the work.
async fn tell<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    back: &Back,
    wait: Duration,
    run: R,
) -> Result<Delivered, String>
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
    let say = |joined| words(person, back, joined);
    crate::told::deliver(state, agent, person, &direct, None, back.at, &say, wait, run).await
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Event;

    use super::*;

    const MINUTE: i64 = 60_000;

    fn back(user: Id, offline_since: i64, at: i64) -> Back {
        Back { user, at, offline_since }
    }

    fn job(agent: Id, asker: Id) -> polybius_protocol::AgentJob {
        polybius_protocol::AgentJob {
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
    fn every_real_return_is_told() {
        let now = 1_000 * MINUTE;
        // Offline for two hours: told, however often.
        assert!(worth_telling(&back(2, now - 120 * MINUTE, now)));
        // Offline for five minutes exactly: told; a reload, a moment without a network, a restart: not.
        assert!(worth_telling(&back(2, now - AWAY, now)));
        assert!(!worth_telling(&back(2, now - AWAY + 1, now)));
        assert!(!worth_telling(&back(2, now - 3_000, now)));
        assert_eq!(AWAY, 5 * MINUTE);
        // Other work in that conversation (theirs, since): it gives way; its own, or elsewhere: not.
        let asked_meanwhile = crate::told::asked_meanwhile;
        assert!(asked_meanwhile(&[job(4, 2)], (9, None), 2));
        assert!(!asked_meanwhile(&[job(4, 2)], (9, None), 1));
        assert!(!asked_meanwhile(&[job(4, 2)], (9, Some(3)), 2));
        assert!(TOLD.contains("comes back online") && TOLD.contains("answer only the word quiet"));
    }

    #[tokio::test]
    async fn since_when_people_are_offline_goes_through_a_restart() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wake-offline").await;
        let now = crate::db::now();
        assert!(offline_stored(&state.db).await.is_empty());
        keep_offline(&state.db, &[(users[1].id, now - 5), (users[2].id, now - 9)]).await;
        assert_eq!(offline_stored(&state.db).await, [(users[1].id, now - 5), (users[2].id, now - 9)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_is_told_in_their_direct_conversation_for_it_alone() {
        let (state, data, users) = crate::agent_tools::tests::workspace("wake-tell").await;
        let (bo, agent) = (&users[1], &users[3]);
        // (A place of its own: the jobs and the live sessions are the process's, and other tests work at the same time in
        // the direct conversation their workspace opens first, channel 5. So its conversation is channel 9401.)
        let wake_place = "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (9400, 'channel', 'wake', 1, 0)";
        state.db.conn().await.execute(wake_place, ()).await.unwrap();
        let (direct, _) = crate::chat::direct_between(&state, agent.id, bo.id).await.unwrap();
        assert_eq!(direct.id, 9401);
        let mut bos_page = state.live.connect_as(bo.id);
        let now = crate::db::now();
        let away = back(bo.id, now - 100 * MINUTE, now);
        let posted = async || crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap();
        // Quiet: nothing posted, and nothing shown to Bo of the work.
        let mut given = None;
        tell(&state, agent, bo, &away, Duration::ZERO, async |channel, asks, job, words| {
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
        tell(&state, agent, bo, &away, Duration::ZERO, sent).await.unwrap();
        assert!(posted().await.is_empty());
        let changed = async |_: &Channel, _: &Message, _: &Job, _: &str| {
            Ok(Done::new("quiet".into(), vec!["Claude's changes came into #design.".into()]))
        };
        tell(&state, agent, bo, &away, Duration::ZERO, changed).await.unwrap();
        // (Where changes went is said in the channel they land in, never in a direct conversation.)
        assert!(posted().await.is_empty());
        // An answer for Bo is posted, as the agent's.
        let answer = async |_: &Channel, _: &Message, _: &Job, _: &str| {
            Ok(Done::new("Welcome back. Ada asks: lunch?".into(), Vec::new()))
        };
        tell(&state, agent, bo, &away, Duration::ZERO, answer).await.unwrap();
        let last = posted().await.pop().unwrap();
        assert_eq!((last.author_id, last.by_polybius, last.body.as_str()), (agent.id, false, "Welcome back. Ada asks: lunch?"));
        // Bo asks the agent there meanwhile: the run gives way at once (stopped), and says nothing.
        let waits = async |_: &Channel, _: &Message, job: &Job, _: &str| {
            let theirs = Job::begin(&state, &direct, (direct.id, None), agent.id, bo.id);
            let who = job.stopped().await;
            drop(theirs);
            Ok(Done::ended(crate::ended::stopped(&who, "Claude", ""), Vec::new()))
        };
        let gave_way =
            tokio::time::timeout(Duration::from_secs(5), tell(&state, agent, bo, &away, Duration::ZERO, waits)).await;
        assert!(matches!(gave_way, Ok(Ok(Delivered::Ran))), "{gave_way:?}");
        // Other work under way there already: it waits for it, and here, waiting no longer, is not told.
        let theirs = Job::begin(&state, &direct, (direct.id, None), agent.id, bo.id);
        let never = async |_: &Channel, _: &Message, _: &Job, _: &str| -> Result<Done, String> { panic!("it ran") };
        assert_eq!(tell(&state, agent, bo, &away, Duration::ZERO, never).await, Ok(Delivered::Skipped));
        drop(theirs);
        // A failure says nothing there either.
        let failed = async |_: &Channel, _: &Message, _: &Job, _: &str| Err("no bubblewrap".to_owned());
        assert!(tell(&state, agent, bo, &away, Duration::ZERO, failed).await.is_err());
        assert_eq!(posted().await.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
