//! What Polybius tells an agent on its own. Two things live here: the way it tells the agent something for it alone,
//! in a place and for a person (someone came back online, see `wake`; someone downloaded a file it sent, see
//! `downloads`; someone started writing, see `writing`), without a message there; and the log of everything it so
//! tells it (those, the notices of people's messages, its scheduled wake-ups, the notes of a restart or of its session's
//! limit, the reminders that come with each turn), which the agent looks up with its `notices` tool, so a notice it
//! missed or forgot is never lost to it.
//!
//! Telling it something for it alone goes into the turn of its session at work in that place, if one is (as a note of
//! Polybius's, which it answers only quiet if there is nothing to say); otherwise, once no other work is under way
//! there (or not at all, when it would come too late), as a piece of work of its own, unseen by the place's members,
//! with the person's rights, which gives way to whatever they ask meanwhile. These notices are how Polybius works:
//! they have no setting.
//!
//! The principle (the Blueprint's "Agents: notices and tools"): whatever Polybius puts into an agent's context on its
//! own, the agent can also ask for itself with a tool call.

use std::time::Duration;

use polybius_protocol::{Channel, Id, Message, User};

use crate::{AppState, agents::Agent, ended::Ending, jobs::Job, jobs::Place, work::Done};

/// How many notices are kept for each agent (the oldest go first).
pub const KEPT: i64 = 200;
/// The most of a notice's words kept, in characters (its reminders can be long): the rest is cut, and said so.
const LONGEST: usize = 8_000;

/// How often the work of telling the agent something looks whether something else was asked of it in that place.
const GIVE_WAY_EVERY: Duration = Duration::from_millis(500);
/// How often telling the agent something looks whether other work in the place ended.
const LOOK_EVERY: Duration = Duration::from_secs(2);

/// How a notice for the agent alone reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// Into the turn of its session at work there.
    Joined,
    /// As a piece of work of its own.
    Ran,
    /// Not at all: other work was under way there for longer than it could wait.
    Skipped,
}

/// The agent `agent`, with the workspace as it works in it (its own folders, see `agents::state_for`) and its
/// configuration, if it can work (Claude Code, contained, signed in); else nothing, and why is logged (`what`: what it
/// would be told).
pub async fn as_agent(state: &AppState, agent: &User, what: &str) -> Option<(AppState, Agent)> {
    let config = crate::agents::config_of(&state.db, agent).await?;
    let own = crate::agents::state_for(state, agent.id).await;
    if let Some(problem) = crate::work::unable(&own, &config).await {
        tracing::info!("{} is not told {what}: {problem}", agent.username);
        return None;
    }
    Some((own, config))
}

/// Every agent of the workspace that can work, each as `as_agent` gives it, with its account.
pub async fn working_agents(state: &AppState, what: &str) -> Vec<(AppState, Agent, User)> {
    let mut working = Vec::new();
    for agent in crate::agents::all(state).await {
        if let Some((own, config)) = as_agent(state, &agent, what).await {
            working.push((own, config, agent));
        }
    }
    working
}

/// Tells `agent` something for it alone (`words`, given whether it comes into a turn under way) in `channel` (the
/// thread `thread_root` in it), for `person`, at the time `at`: into the turn of its session at work there, if one is;
/// otherwise as `tell_in` does with `run`, once no other work is under way there (a session live there, even idle, is
/// some: it is never retired for a notice), waiting `wait` at most for it (not at all if it is zero).
#[allow(clippy::too_many_arguments)]
pub async fn deliver<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    at: i64,
    words: &(dyn Fn(bool) -> String + Sync),
    wait: Duration,
    run: R,
) -> Result<Delivered, String>
where
    R: AsyncFnOnce(&Channel, &Message, &Job, &str) -> Result<Done, String>,
{
    let place = (channel.id, thread_root);
    let seat = crate::jobs::Seat::new(place, agent.id);
    let until = std::time::Instant::now() + wait;
    loop {
        if crate::resident::at_work(seat.agent) && crate::work::tell_session(seat, &words(true)).await {
            return Ok(Delivered::Joined);
        }
        // (A session of its live there, even idle, is work under way too: work of its own would retire it, and the
        // person's message, likely right behind, would then start a session cold again. Another agent's is not.)
        let under_way = crate::resident::is_live(seat.agent)
            || crate::jobs::snapshot().iter().any(|job| (job.channel_id, job.thread_root) == place && job.user_id == agent.id);
        if !under_way {
            break;
        }
        if std::time::Instant::now() >= until {
            return Ok(Delivered::Skipped);
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    tell_in(state, agent, person, channel, thread_root, at, &words(false), run).await.map(|()| Delivered::Ran)
}

/// `deliver`, with the agent's own work doing it (`config`: its configuration), and how it went logged (`what`: what
/// it is told).
#[allow(clippy::too_many_arguments)]
pub async fn deliver_as_work(
    state: &AppState,
    config: &Agent,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    at: i64,
    words: &(dyn Fn(bool) -> String + Sync),
    wait: Duration,
    what: &str,
) {
    let run = async |c: &Channel, m: &Message, job: &Job, w: &str| {
        crate::work::work(state, config, agent, c, m, job, crate::work::Asked::Told(w)).await
    };
    match deliver(state, agent, person, channel, thread_root, at, words, wait, run).await {
        Ok(Delivered::Joined) => tracing::info!("{} is told in its session {what}", agent.username),
        Ok(Delivered::Ran) => tracing::info!("{} was told {what}", agent.username),
        Ok(Delivered::Skipped) => tracing::info!("{} is not told {what}: other work is under way there", agent.username),
        Err(problem) => tracing::warn!("{} could not be told {what}: {problem}", agent.username),
    }
}

/// A notice as kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Logged {
    /// Its number, in the order they were given.
    pub id: Id,
    /// Whom the work it came with was for.
    pub asker: Id,
    pub place: Place,
    /// What kind it is: `message`, `wake-up`, `told`, `note`, `restart`.
    pub kind: String,
    pub words: String,
    pub at: i64,
}

/// Keeps a notice given to `agent` in `place`, for the work of `asker`, as the newest of its log (its oldest beyond
/// `KEPT` go). Nothing fails for the caller: a notice that cannot be kept is only logged.
pub async fn log(state: &AppState, agent: Id, asker: Id, (channel_id, thread_root): Place, kind: &str, words: &str) {
    let words = if words.chars().count() > LONGEST {
        format!("{}… (cut here)", words.chars().take(LONGEST).collect::<String>())
    } else {
        words.to_owned()
    };
    let conn = state.db.conn().await;
    let kept = conn
        .execute(
            "INSERT INTO agent_notices (agent_id, asker_id, channel_id, thread_root, kind, words, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (agent, asker, channel_id, thread_root, kind, words.as_str(), crate::db::now()),
        )
        .await;
    let pruned = match kept {
        Ok(_) => {
            conn.execute(
                "DELETE FROM agent_notices WHERE agent_id = ?1 AND id <= (SELECT id FROM agent_notices WHERE agent_id = ?1
                 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                (agent, KEPT),
            )
            .await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = pruned {
        tracing::warn!("A notice to agent {agent} could not be kept: {e}");
    }
}

// Notices no session could take.

/// What a notice no session could take is logged as: this, then its own kind (`undelivered watch`).
const UNDELIVERED: &str = "undelivered ";
/// How often the notices no session could take are given again.
const RETRY_EVERY: Duration = Duration::from_secs(10 * 60);
/// How long after it was first given a notice no session could take is given again (it stays in the agent's
/// `notices` after that, as undelivered).
const RETRY_FOR: i64 = 24 * 60 * 60 * 1000;

/// The notices being given again, by workspace and number (one at a time each: a session that starts can take long).
static RETRYING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(std::path::PathBuf, Id)>>> =
    std::sync::LazyLock::new(Default::default);

fn retrying() -> std::sync::MutexGuard<'static, std::collections::HashSet<(std::path::PathBuf, Id)>> {
    RETRYING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keeps a notice for `agent` (`words`, of the kind `kind`) that no session could take in `channel` (the thread
/// `thread_root` in it), for `asker`, because its session could not start (`problem`): so it is never lost, it is
/// logged as undelivered (the agent's `notices` show it so), written into the workspace's error log, and given again
/// every `RETRY_EVERY` for a day, through restarts, until a session takes it (see `retry_undelivered`).
#[allow(clippy::too_many_arguments)]
pub async fn keep_undelivered(
    state: &AppState,
    agent: &User,
    asker: Id,
    channel: &Channel,
    thread_root: Option<Id>,
    kind: &str,
    words: &str,
    problem: &str,
) {
    log(state, agent.id, asker, (channel.id, thread_root), &format!("{UNDELIVERED}{kind}"), words).await;
    let text = format!(
        "{} could not be told its {kind}, as no session of its could start ({problem}): Polybius tells it again every {} \
         minutes, for a day.",
        agent.display_name,
        RETRY_EVERY.as_secs() / 60
    );
    tracing::warn!("{text}");
    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, &agent.display_name, text);
    crate::logbook::write_workspace(state, entry.in_place(channel, thread_root)).await;
}

/// Says how giving again the undelivered notice `id` went (`taken`: a session took it): taken, its undelivered entry
/// goes (the session logged it anew as it took it); else it stays, to be given again.
pub async fn retried(state: &AppState, id: Id, taken: bool) {
    if taken {
        let conn = state.db.conn().await;
        if let Err(e) = conn.execute("DELETE FROM agent_notices WHERE id = ?1", [id]).await {
            tracing::warn!("The undelivered notice {id} could not be dropped: {e}");
        }
    }
    retrying().remove(&(state.layout.root().to_path_buf(), id));
}

/// The kind a notice given again goes in as, from the kind it was logged as.
fn kind_named(kind: &str) -> &'static str {
    match kind {
        "job" => "job",
        "watch" => "watch",
        "session" => "session",
        _ => "note",
    }
}

/// Gives again, every `RETRY_EVERY` (the first time soon after the server starts), the notices of the workspace
/// (`state`) that no session could take (see `keep_undelivered`), from the last day.
pub fn retry_undelivered(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            retry_once(&state).await;
            tokio::time::sleep(RETRY_EVERY).await;
        }
    });
}

/// The workspace's undelivered notices from the last day: each one's number, agent, asker, place, kind and words.
async fn undelivered(state: &AppState) -> Vec<(Id, Id, Id, Place, String, String)> {
    let conn = state.db.conn().await;
    let rows = conn
        .query(
            "SELECT id, agent_id, asker_id, channel_id, thread_root, kind, words FROM agent_notices
             WHERE kind LIKE ?1 AND at >= ?2 ORDER BY id",
            (format!("{UNDELIVERED}%"), crate::db::now() - RETRY_FOR),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows else { return found };
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> turso::Result<(Id, Id, Id, Place, String, String)> {
            let kind: String = row.get(5)?;
            let kind = kind.strip_prefix(UNDELIVERED).unwrap_or(&kind).to_owned();
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, (row.get(3)?, row.get(4)?), kind, row.get(6)?))
        };
        if let Ok(notice) = read() {
            found.push(notice);
        }
    }
    found
}

/// Gives each undelivered notice of the last day again, unless it is being given already.
async fn retry_once(state: &AppState) {
    let root = state.layout.root().to_path_buf();
    for (id, agent, asker, (channel_id, thread_root), kind, words) in undelivered(state).await {
        if !retrying().insert((root.clone(), id)) {
            continue;
        }
        let user = async |id: Id| crate::auth::user_by_id(&state.db, id).await.ok().flatten();
        let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
        let (Some(agent), Some(asker), Some(channel)) = (user(agent).await, user(asker).await, channel) else {
            retried(state, id, false).await;
            continue;
        };
        let said =
            format!("(No session of yours could start to be told this at first: Polybius tells you again now.)\n{words}");
        let kind = kind_named(&kind);
        let given = crate::agent_tools::wake_kept(state, &agent, &asker, &channel, thread_root, said, kind, None, Some(id));
        if let Err(problem) = given.await {
            tracing::info!("{}'s undelivered notice {id} waits on: {problem}", agent.username);
            retried(state, id, false).await;
        }
    }
}

/// The newest `limit` notices given to `agent` (after the notice `after`, and from the time `from`, when given),
/// oldest first.
pub async fn logged(state: &AppState, agent: Id, after: Option<Id>, from: Option<i64>, limit: i64) -> Vec<Logged> {
    let conn = state.db.conn().await;
    let rows = conn
        .query(
            "SELECT id, asker_id, channel_id, thread_root, kind, words, at FROM agent_notices
             WHERE agent_id = ?1 AND id > ?2 AND at >= ?3 ORDER BY id DESC LIMIT ?4",
            (agent, after.unwrap_or(0), from.unwrap_or(0), limit),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows else { return found };
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> turso::Result<Logged> {
            Ok(Logged {
                id: row.get(0)?,
                asker: row.get(1)?,
                place: (row.get(2)?, row.get(3)?),
                kind: row.get(4)?,
                words: row.get(5)?,
                at: row.get(6)?,
            })
        };
        match read() {
            Ok(logged) => found.push(logged),
            Err(e) => tracing::warn!("A notice to agent {agent} could not be read: {e}"),
        }
    }
    found.reverse();
    found
}

/// Whether other work is under way in `place` than the agent being told something there (`ours`): something someone
/// asked of it there since.
pub fn asked_meanwhile(jobs: &[polybius_protocol::AgentJob], place: Place, ours: u64) -> bool {
    jobs.iter().any(|job| job.id != ours && (job.channel_id, job.thread_root) == place)
}

/// Tells `agent` something for it alone (`words`) in `channel` (the thread `thread_root` in it, if given), for
/// `person` (with their rights: it may write to them there, and reads only what they may read), at the time `at`, with
/// `run` doing the work, given that conversation, what asks (theirs, as far as whom it works for goes: it reads nothing
/// of it), the work (unseen: the place's members see nothing of it) and the words. Posts its answer there only if it has
/// one to post (it speaks through its tools: see `speaking`) and it is not quiet; Polybius's own word only where its
/// changes went, if it changed something. What someone asks of the agent
/// there meanwhile goes first: this gives way (stopped, as from the settings), so their message never waits on it.
#[allow(clippy::too_many_arguments)]
pub async fn tell_in<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    at: i64,
    words: &str,
    run: R,
) -> Result<(), String>
where
    R: AsyncFnOnce(&Channel, &Message, &Job, &str) -> Result<Done, String>,
{
    let asks = Message {
        id: 0,
        channel_id: channel.id,
        author_id: person.id,
        thread_root,
        body: String::new(),
        created_at: at,
        edited_at: None,
        edits: 0,
        reply_count: 0,
        attachments: Vec::new(),
        push: None,
        pull: None,
        anchor: None,
        permission: None,
        by_polybius: false,
        notice: None,
        sent_from: None,
        via: None,
    };
    let place = (channel.id, thread_root);
    let job = Job::unseen(state, place, agent.id, person.id);
    let mut gave_way = false;
    let done = {
        let mut run = std::pin::pin!(run(channel, &asks, &job, words));
        loop {
            tokio::select! {
                done = &mut run => break done,
                () = tokio::time::sleep(GIVE_WAY_EVERY) => {
                    if !gave_way && asked_meanwhile(&crate::jobs::snapshot(), place, job.id()) {
                        gave_way = true;
                        job.stop("Polybius");
                    }
                }
            }
        }
    };
    drop(job);
    // Having given way is how this is meant to go, not a failure: the agent's next run, for whoever asked, carries on
    // (told of the changes it left on a branch of their own), and nothing is said of it here.
    if gave_way {
        return done.map(|_| ());
    }
    let done = done?;
    // (A run a restart cut short does not run again, and says nothing unless it left changes.)
    let answer = if crate::agents::quiet(&done.answer) || done.resumes { String::new() } else { done.answer };
    let notice = match (done.changes.is_empty(), done.resumes) {
        (true, _) => None,
        (false, true) => Some(
            polybius_protocol::words::words("A restart of Polybius cut {agent}'s work short.")
                .with("agent", &agent.display_name),
        ),
        (false, false) => done.notice,
    };
    let ending = Ending::of(answer, done.sent_here, notice, &done.changes);
    crate::ended::post(state, channel, agent, thread_root, None, ending).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notices_are_kept_newest_last_and_pruned() {
        let (state, data, users) = crate::agent_tools::tests::workspace("told-log").await;
        let (bo, agent) = (users[1].id, users[3].id);
        log(&state, agent, bo, (3, None), "message", "Bo wrote to you.").await;
        log(&state, agent, bo, (3, Some(1)), "told", &"x".repeat(LONGEST + 5)).await;
        log(&state, users[2].id, bo, (3, None), "message", "Not the agent's.").await;
        let got = logged(&state, agent, None, None, 10).await;
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].kind.as_str(), got[0].words.as_str(), got[0].place), ("message", "Bo wrote to you.", (3, None)));
        assert!(got[1].words.ends_with("… (cut here)") && got[1].words.chars().count() == LONGEST + 12);
        assert_eq!(got[1].place, (3, Some(1)));
        // After a notice, or the newest few.
        assert_eq!(logged(&state, agent, Some(got[0].id), None, 10).await.len(), 1);
        assert_eq!(logged(&state, agent, None, None, 1).await[0].id, got[1].id);
        assert!(logged(&state, agent, None, Some(crate::db::now() + 60_000), 10).await.is_empty());
        // Only the newest are kept.
        for n in 0..KEPT {
            log(&state, agent, bo, (3, None), "message", &format!("Notice {n}.")).await;
        }
        let got = logged(&state, agent, None, None, KEPT + 10).await;
        assert_eq!(got.len() as i64, KEPT);
        assert_eq!(got.last().unwrap().words, format!("Notice {}.", KEPT - 1));
        assert_eq!(got[0].words, "Notice 0.");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_notice_no_session_could_take_is_kept_logged_as_an_error_and_given_again_for_a_day() {
        let (state, data, users) = crate::agent_tools::tests::workspace("told-undelivered").await;
        let (bo, agent) = (&users[1], &users[3]);
        let team = crate::chat::channel_by_id(&state.db, 3).await.unwrap().unwrap();
        let words = "A note from Polybius: your watch 7 fired.";
        keep_undelivered(&state, agent, bo.id, &team, Some(1), "watch", words, "it could not start").await;
        // Its notices show it, undelivered.
        let got = logged(&state, agent.id, None, None, 10).await;
        assert_eq!((got.len(), got[0].kind.as_str(), got[0].words.as_str()), (1, "undelivered watch", words));
        assert_eq!(got[0].place, (3, Some(1)));
        // The workspace's error log says so, in its place.
        let kinds = [crate::logbook::kind::ERROR.to_owned()];
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &kinds, last: 10 };
        let errors = crate::logbook::read(&state, &crate::logbook::Book::Workspace, &span, |_| true).await;
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].text.contains("could not be told its watch") && errors[0].text.contains("it could not start"));
        assert_eq!((errors[0].channel, errors[0].thread), (Some(3), Some(1)));
        // Given again: the agent cannot work here (it is not signed in), so it waits on, given again later.
        let pending = undelivered(&state).await;
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].4.as_str(), pending[0].5.as_str()), ("watch", words));
        retry_once(&state).await;
        assert_eq!(undelivered(&state).await.len(), 1);
        assert!(!retrying().contains(&(state.layout.root().to_path_buf(), got[0].id)));
        // Older than a day, it is no longer given again (its notices still show it).
        let conn = state.db.conn().await;
        conn.execute("UPDATE agent_notices SET at = ?1", [crate::db::now() - RETRY_FOR - 1000]).await.unwrap();
        drop(conn);
        assert!(undelivered(&state).await.is_empty());
        assert_eq!(logged(&state, agent.id, None, None, 10).await.len(), 1);
        // Taken, it goes (the session logged it anew).
        retried(&state, got[0].id, true).await;
        assert!(logged(&state, agent.id, None, None, 10).await.is_empty());
        assert_eq!(
            (kind_named("job"), kind_named("session"), kind_named("note"), kind_named("odd")),
            ("job", "session", "note", "note")
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
