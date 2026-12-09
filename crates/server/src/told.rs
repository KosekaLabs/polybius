//! What Polybius tells an agent on its own. Two things live here: the way it tells the agent something for it alone,
//! in a place and for a person (someone came back online, see `wake`; someone downloaded a file it sent, see
//! `downloads`; someone started writing, see `writing`), without a message there; and the log of everything it so
//! tells it (those, the notices of people's messages, its scheduled wake-ups, the notes of a restart or of its session's
//! limit, the reminders that come with each turn), which the agent looks up with its `notices` tool, so a notice it
//! missed or forgot is never lost to it.
//!
//! Telling it something for it alone goes into the turn of its session if it is at work (as a note of Polybius's, which
//! it answers only quiet if there is nothing to say); otherwise into its session as words of Polybius's for that place,
//! unseen by the place's members, with the person's rights, waking it or starting it (once its process starting there
//! is live, or not at all, when it would come too late). These notices are how Polybius works: they have no setting.
//!
//! The principle (the Blueprint's "Agents: notices and tools"): whatever Polybius puts into an agent's context on its
//! own, the agent can also ask for itself with a tool call.

use std::time::Duration;

use polybius_protocol::{Channel, Id, User};

use crate::{AppState, agents::Agent, db::RowIds, jobs::Job, jobs::Place};

/// How many notices are kept for each agent (the oldest go first).
pub const KEPT: i64 = 200;
/// The most of a notice's words kept, in characters (its reminders can be long): the rest is cut, and said so.
const LONGEST: usize = 8_000;

/// How often telling the agent something looks whether its session starting in the place is live.
const LOOK_EVERY: Duration = Duration::from_secs(2);

/// How a notice for the agent alone reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// Into the turn of its session at work.
    Joined,
    /// Into its session, woken or started for it.
    Ran,
    /// Not at all: its session was starting there for longer than it could wait.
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
/// thread `thread_root` in it), for `person`: into the turn of its session if it is at work; otherwise as `tell_in`
/// does with `run`, once no process of its session is starting there, waiting `wait` at most for it (not at all if it
/// is zero).
#[allow(clippy::too_many_arguments)]
pub async fn deliver<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    words: &(dyn Fn(bool) -> String + Sync),
    wait: Duration,
    run: R,
) -> Result<Delivered, String>
where
    R: AsyncFnOnce(&Channel, Job, &str) -> Result<(), String>,
{
    let place = (channel.id, thread_root);
    let seat = crate::jobs::Seat::new(place, agent.id);
    let until = std::time::Instant::now() + wait;
    loop {
        if crate::resident::at_work(seat.agent) && crate::work::tell_session(seat, &words(true)).await {
            return Ok(Delivered::Joined);
        }
        // (Its session's process starting for a request there, not live yet, takes the words once it is: what is told
        // goes into the session then. A request waiting for a place among the agents at work is not starting: the
        // words wait for a place of their own, below, rather than for its wait to end.)
        let starting = !crate::resident::is_live(seat.agent)
            && crate::jobs::snapshot()
                .iter()
                .any(|job| (job.channel_id, job.thread_root) == place && job.user_id == agent.id && !job.queued);
        if !starting {
            break;
        }
        if std::time::Instant::now() >= until {
            return Ok(Delivered::Skipped);
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    tell_in(state, agent, person, channel, thread_root, &words(false), run).await.map(|()| Delivered::Ran)
}

/// `deliver`, into the agent's one session (`config`: its configuration), and how it went logged (`what`: what it is
/// told). Answers whether it was told.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_as_work(
    state: &AppState,
    config: &Agent,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    words: &(dyn Fn(bool) -> String + Sync),
    wait: Duration,
    what: &str,
) -> bool {
    deliver_as_work_while(state, config, agent, person, channel, thread_root, words, wait, what, &|| true).await
}

/// `deliver_as_work`, unless what it tells of is over by the time a turn would begin for it (`still`: whether it holds
/// yet, asked then): an agent waiting for a place may have done meanwhile what it was to be told of. Answers whether it
/// was told, or had no need to be.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_as_work_while(
    state: &AppState,
    config: &Agent,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    words: &(dyn Fn(bool) -> String + Sync),
    wait: Duration,
    what: &str,
    still: &(dyn Fn() -> bool + Sync),
) -> bool {
    let run = async |c: &Channel, job: Job, w: &str| {
        if !still() {
            tracing::info!("{} is not told {what}: it no longer holds", agent.username);
            return Ok(());
        }
        in_session(state, config, agent, person, c, job, w).await
    };
    match deliver(state, agent, person, channel, thread_root, words, wait, run).await {
        Ok(Delivered::Joined) => tracing::info!("{} is told in its session {what}", agent.username),
        Ok(Delivered::Ran) => tracing::info!("{} was told {what}", agent.username),
        Ok(Delivered::Skipped) => {
            tracing::info!("{} is not told {what}: its session was still starting", agent.username);
            return false;
        }
        Err(problem) => {
            tracing::warn!("{} could not be told {what}: {problem}", agent.username);
            return false;
        }
    }
    true
}

/// Gives the agent's one session `words` of Polybius's (logged as `told`) for `person` in `channel`'s place, with `job`
/// showing it at work there (unseen): into its turn, waking it, or starting it.
pub async fn in_session(
    state: &AppState,
    config: &Agent,
    agent: &User,
    person: &User,
    channel: &Channel,
    job: Job,
    words: &str,
) -> Result<(), String> {
    crate::work::resident_told(state, config, agent, channel, person, None, words, "told", job, false).await
}

/// A notice as kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Logged {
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
pub async fn log(state: &AppState, agent: Id, asker: Id, place: Place, kind: &str, words: &str) {
    log_for(state, agent, asker, None, place, kind, words).await;
}

/// `log`, for a notice following up `asker`'s request of the message `request`, if any.
/// Answers whether it was kept (its row written).
async fn log_for(state: &AppState, agent: Id, asker: Id, request: Option<Id>, place: Place, kind: &str, words: &str) -> bool {
    let (channel_id, thread_root) = place;
    let words = if words.chars().count() > LONGEST {
        format!("{}… (cut here)", words.chars().take(LONGEST).collect::<String>())
    } else {
        words.to_owned()
    };
    let conn = state.db.conn().await;
    let kept = conn
        .execute(
            "INSERT INTO agent_notices (id, agent_id, asker_id, channel_id, thread_root, kind, words, at, request_id)
             VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (agent, asker, channel_id, thread_root, kind, words.as_str(), crate::db::now(), request, crate::ids::new()),
        )
        .await;
    let written = kept.is_ok();
    let pruned = match kept {
        Ok(_) => {
            conn.execute(
                "DELETE FROM agent_notices WHERE agent_id = ?1 AND id IN (SELECT id FROM agent_notices WHERE agent_id = ?1
                 ORDER BY at DESC, id DESC LIMIT ?3 OFFSET ?2)",
                (agent, KEPT, i64::MAX),
            )
            .await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = pruned {
        tracing::warn!("A notice to agent {agent} could not be kept: {e}");
    }
    written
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

/// What a notice no session could take was (see `keep_undelivered`): for whom (`asker`, and the request of theirs it
/// follows up, if any), where in its channel, and of what kind.
pub struct Undelivered<'a> {
    pub asker: Id,
    pub request: Option<Id>,
    pub thread_root: Option<Id>,
    pub kind: &'a str,
}

/// Keeps a notice for `agent` (`words`) that no session could take in `channel`, as `kept` says, because its session
/// could not start (`problem`): so it is never lost, it is logged as undelivered (the agent's `notices` show it so),
/// written into the workspace's error log, and given again every `RETRY_EVERY` for a day, through restarts, until a
/// session takes it, still following up the request it was for (see `retry_undelivered`).
/// Answers whether it was kept: if not (its row could not be written), nothing gives it again, and the caller gives it
/// some other way.
#[must_use]
pub async fn keep_undelivered(state: &AppState, agent: &User, channel: &Channel, kept: Undelivered<'_>, words: &str, problem: &str) -> bool {
    let Undelivered { asker, request, thread_root, kind } = kept;
    let place = (channel.id, thread_root);
    if !log_for(state, agent.id, asker, request, place, &format!("{UNDELIVERED}{kind}"), words).await {
        tracing::warn!("{} could not be told its {kind} ({problem}), nor could it be kept to be told again", agent.username);
        return false;
    }
    let text = format!(
        "{} could not be told its {kind}, as no session of its could start ({problem}): Polybius tells it again every {} \
         minutes, for a day.",
        agent.display_name,
        RETRY_EVERY.as_secs() / 60
    );
    tracing::warn!("{text}");
    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, &agent.display_name, text);
    crate::logbook::write_workspace(state, entry.in_place(channel, thread_root)).await;
    true
}

/// For whom a notice of the agent `agent`'s, set in the conversation `channel_id` following up `asker`'s request of
/// the message `request` (if any), is told now, following up which request, and what its words add of it (see
/// `agent_jobs::tell`, `retry_once`). A follow-up lasts as long as the request it follows: while it is open or was
/// answered in the last day (see `pending::followed_up`), it follows it up, for its asker, the words naming it; past
/// that, or with its asker gone from the workspace or out of that conversation (taken out of the channel: nothing of
/// it is theirs any more), it is a plain notice, the agent's own, which follows no one's request up (a job set again
/// on each follow-up would otherwise keep its asker's name going for ever), the words saying why. Set for no request,
/// it is told for its asker, while they are there.
pub async fn told_for(
    state: &AppState,
    agent: &User,
    asker: Id,
    request: Option<Id>,
    channel_id: Id,
) -> (User, Option<Id>, Option<String>) {
    let asker = crate::auth::user_by_id(&state.db, asker).await.ok().flatten();
    let own = |why: String| (agent.clone(), None, Some(why));
    let on_its_own = "it follows no one's request up, and what you do of it is on your own account";
    // (Its asker no longer in the conversation it was set in, or that conversation gone or not to be read: as gone.)
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
    if let Some(asker) = &asker
        && asker.id != agent.id
        && !channel.as_ref().is_some_and(|c| c.members.contains(&asker.id))
    {
        let named =
            channel.as_ref().map_or_else(|| "the conversation it was set in".to_owned(), crate::agent_tools::named_place);
        let what = match request {
            Some(request) => format!("@{}'s request of message {request}", asker.username),
            None => format!("@{}", asker.username),
        };
        return own(format!("It was set for {what}, who is no longer in {named}: {on_its_own}."));
    }
    match (asker, request) {
        (Some(asker), None) => (asker, None, None),
        (Some(asker), Some(request)) if crate::pending::followed_up(&state.db, agent.id, request).await => {
            let words = format!(
                "It was set for @{}'s request of message {request}: what follows it up (`log`, `ticket`, `remember`, \
                 `forget`, `job`, `watch`) names it with `for` ({request}).",
                asker.username
            );
            (asker, Some(request), Some(words))
        }
        (Some(asker), Some(request)) => own(format!(
            "It was set for @{}'s request of message {request}, which is no longer open nor answered in the last day: \
             {on_its_own}.",
            asker.username
        )),
        (None, Some(request)) => own(format!(
            "It was set for the request of message {request}, of someone no longer in the workspace: {on_its_own}."
        )),
        (None, None) => own(format!("It was set for someone no longer in the workspace: {on_its_own}.")),
    }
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

/// An undelivered notice as kept: its id, agent, asker, the request it follows up (if any), place, kind and words.
type Kept = (Id, Id, Id, Option<Id>, Place, String, String);

/// The workspace's undelivered notices from the last day (see `Kept`).
async fn undelivered(state: &AppState) -> Vec<Kept> {
    let conn = state.db.conn().await;
    let rows = conn
        .query(
            "SELECT id, agent_id, asker_id, channel_id, thread_root, kind, words, request_id FROM agent_notices
             WHERE kind LIKE ?1 AND at >= ?2 ORDER BY at, id",
            (format!("{UNDELIVERED}%"), crate::db::now() - RETRY_FOR),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows else { return found };
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> turso::Result<Kept> {
            let kind: String = row.get(5)?;
            let kind = kind.strip_prefix(UNDELIVERED).unwrap_or(&kind).to_owned();
            Ok((row.id(0)?, row.id(1)?, row.id(2)?, row.id_if_any(7)?, (row.id(3)?, row.id_if_any(4)?), kind, row.get(6)?))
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
    for (id, agent, asker, request, (channel_id, thread_root), kind, words) in undelivered(state).await {
        if !retrying().insert((root.clone(), id)) {
            continue;
        }
        let agent = crate::auth::user_by_id(&state.db, agent).await.ok().flatten();
        let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
        let (Some(agent), Some(channel)) = (agent, channel) else {
            retried(state, id, false).await;
            continue;
        };
        // (For whom, and following up which request, read again now: a request it followed up may be past its window,
        // its asker gone; then it is the agent's own, and its words say so.)
        let (whom, followed, why) = told_for(state, &agent, asker, request, channel_id).await;
        let mut said =
            format!("(Your session could not start to be told this at first: Polybius tells you again now.)\n{words}");
        if (whom.id, followed) != (asker, request)
            && let Some(why) = why
        {
            said.push_str(&format!("\n(Now: {why})"));
        }
        let (asker, request) = (whom, followed);
        let kind = kind_named(&kind);
        let given = crate::agent_tools::wake_kept(state, &agent, &asker, request, &channel, thread_root, said, kind, Some(id));
        if let Err(problem) = given.await {
            tracing::info!("{}'s undelivered notice {id} waits on: {problem}", agent.username);
            retried(state, id, false).await;
        }
    }
}

/// Where a notice stands among an agent's, to list those after it: when it was told, and its id (see `logged`).
pub type NoticeAt = (i64, Id);

/// When the notice `id` to `agent` was told, with its id (see `NoticeAt`), if it is kept.
pub async fn notice_at(state: &AppState, agent: Id, id: Id) -> Option<NoticeAt> {
    let conn = state.db.conn().await;
    let mut rows = conn.query("SELECT at FROM agent_notices WHERE agent_id = ?1 AND id = ?2", (agent, id)).await.ok()?;
    Some((rows.next().await.ok()??.get(0).ok()?, id))
}

/// The newest `limit` notices given to `agent` (after the notice `after`, and from the time `from`, when given),
/// oldest first.
pub async fn logged(state: &AppState, agent: Id, after: Option<NoticeAt>, from: Option<i64>, limit: i64) -> Vec<Logged> {
    let conn = state.db.conn().await;
    // (After a notice: told after it, or in the same millisecond and after it in a fixed order, as they are listed.)
    let (after_at, after_id) = after.map_or((i64::MIN, String::new()), |(at, id)| (at, id.to_string()));
    let rows = conn
        .query(
            "SELECT id, asker_id, channel_id, thread_root, kind, words, at FROM agent_notices
             WHERE agent_id = ?1 AND (at > ?2 OR (at = ?2 AND id > ?3)) AND at >= ?4 ORDER BY at DESC, id DESC LIMIT ?5",
            (agent, after_at, after_id, from.unwrap_or(0), limit),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows else { return found };
    while let Ok(Some(row)) = rows.next().await {
        let read = || -> turso::Result<Logged> {
            Ok(Logged {
                id: row.id(0)?,
                asker: row.id(1)?,
                place: (row.id(2)?, row.id_if_any(3)?),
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

/// Tells `agent` something for it alone (`words`) in `channel` (the thread `thread_root` in it, if given), for
/// `person` (with their rights: it may write to them there, and reads only what they may read), with `run` giving it to
/// its session, given that conversation, the work (unseen: the place's members see nothing of it) and the words. The
/// session answers as its turn ends, as for anything else it takes; only with its tools (see `speaking`).
pub async fn tell_in<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    channel: &Channel,
    thread_root: Option<Id>,
    words: &str,
    run: R,
) -> Result<(), String>
where
    R: AsyncFnOnce(&Channel, Job, &str) -> Result<(), String>,
{
    let job = Job::unseen(state, (channel.id, thread_root), agent.id, person.id);
    run(channel, job, words).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, m, u};


    #[tokio::test]
    async fn notices_are_kept_newest_last_and_pruned() {
        let (state, data, users) = crate::agent_tools::tests::workspace("told-log").await;
        let (bo, agent) = (users[1].id, users[3].id);
        log(&state, agent, bo, (c(3), None), "message", "Bo wrote to you.").await;
        log(&state, agent, bo, (c(3), Some(m(1))), "told", &"x".repeat(LONGEST + 5)).await;
        log(&state, users[2].id, bo, (c(3), None), "message", "Not the agent's.").await;
        let got = logged(&state, agent, None, None, 10).await;
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].kind.as_str(), got[0].words.as_str(), got[0].place), ("message", "Bo wrote to you.", (c(3), None)));
        assert!(got[1].words.ends_with("… (cut here)") && got[1].words.chars().count() == LONGEST + 12);
        assert_eq!(got[1].place, (c(3), Some(m(1))));
        // After a notice, or the newest few.
        assert_eq!(logged(&state, agent, notice_at(&state, agent, got[0].id).await, None, 10).await.len(), 1);
        assert_eq!(logged(&state, agent, None, None, 1).await[0].id, got[1].id);
        assert!(logged(&state, agent, None, Some(crate::db::now() + 60_000), 10).await.is_empty());
        // Only the newest are kept.
        for n in 0..KEPT {
            log(&state, agent, bo, (c(3), None), "message", &format!("Notice {n}.")).await;
        }
        let got = logged(&state, agent, None, None, KEPT + 10).await;
        assert_eq!(got.len() as i64, KEPT);
        assert_eq!(got.last().unwrap().words, format!("Notice {}.", KEPT - 1));
        assert_eq!(got[0].words, "Notice 0.");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A notice following up a request is told for its asker while that request is followed up; past its window, or
    /// with its asker gone or out of the channel it was set in, it is the agent's own, its words saying why; one for no
    /// request, for its asker.
    #[tokio::test]
    async fn a_notice_follows_its_request_up_only_while_that_request_is_followed_up_and_its_asker_is_there() {
        let (state, data, users) = crate::agent_tools::tests::workspace("told-for").await;
        let (bo, agent) = (&users[1], &users[3]);
        let gone = u(999);
        let place = (c(3), None);
        // For no request: for its asker, nothing added; its asker gone, the agent's own.
        let (whom, request, why) = told_for(&state, agent, bo.id, None, c(3)).await;
        assert_eq!((whom.id, request, why), (bo.id, None, None));
        let (whom, request, why) = told_for(&state, agent, gone, None, c(3)).await;
        assert_eq!((whom.id, request), (agent.id, None));
        assert!(why.unwrap().contains("no longer in the workspace"));
        // Its asker not in the channel it was set in (taken out of it, or never in it), or that channel gone: the
        // agent's own.
        let (whom, request, why) = told_for(&state, agent, bo.id, None, c(2)).await;
        assert_eq!((whom.id, request), (agent.id, None));
        assert!(why.unwrap().contains("@bo, who is no longer in #design"));
        let (whom, _, why) = told_for(&state, agent, bo.id, None, c(99)).await;
        assert!(whom.id == agent.id && why.unwrap().contains("no longer in the conversation it was set in"));
        // For a request open, then answered within the day: it follows it up, for its asker, naming it.
        crate::pending::accept(&state.db, m(41), place, bo.id, agent.id).await;
        let (whom, request, why) = told_for(&state, agent, bo.id, Some(m(41)), c(3)).await;
        assert_eq!((whom.id, request), (bo.id, Some(m(41))));
        assert!(why.unwrap().contains(&format!("names it with `for` ({})", m(41))));
        crate::pending::answered(&state.db, agent.id, &[m(41)]).await;
        assert_eq!(told_for(&state, agent, bo.id, Some(m(41)), c(3)).await.1, Some(m(41)));
        // Its asker gone: the agent's own, though the request is still followed up.
        let (whom, request, why) = told_for(&state, agent, gone, Some(m(41)), c(3)).await;
        assert_eq!((whom.id, request), (agent.id, None));
        assert!(why.unwrap().contains("someone no longer in the workspace"));
        // Answered more than a day ago (a follow-up never answers it again, so a chain of jobs set from its follow-ups
        // ends there too), or never kept: the agent's own.
        crate::pending::backdate(&state.db, agent.id, m(41), 25 * 3_600_000).await;
        let (whom, request, why) = told_for(&state, agent, bo.id, Some(m(41)), c(3)).await;
        assert_eq!((whom.id, request), (agent.id, None));
        let why = why.unwrap();
        assert!(why.contains("no longer open nor answered in the last day") && !why.contains("names it with"), "{why}");
        crate::pending::answered(&state.db, agent.id, &[m(41)]).await;
        assert_eq!(told_for(&state, agent, bo.id, Some(m(41)), c(3)).await.1, None, "answering it again moves nothing");
        assert_eq!(told_for(&state, agent, bo.id, Some(m(99)), c(3)).await.1, None);
        // Followed up, but its asker taken out of the channel since: the agent's own.
        crate::pending::accept(&state.db, m(42), place, bo.id, agent.id).await;
        assert_eq!(told_for(&state, agent, bo.id, Some(m(42)), c(3)).await.1, Some(m(42)));
        let out = "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2";
        state.db.conn().await.execute(out, (c(3), bo.id)).await.unwrap();
        let (whom, request, why) = told_for(&state, agent, bo.id, Some(m(42)), c(3)).await;
        assert_eq!((whom.id, request), (agent.id, None));
        assert!(why.unwrap().contains(&format!("@bo's request of message {}, who is no longer in #team", m(42))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_notice_no_session_could_take_is_kept_logged_as_an_error_and_given_again_for_a_day() {
        let (state, data, users) = crate::agent_tools::tests::workspace("told-undelivered").await;
        let (bo, agent) = (&users[1], &users[3]);
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let words = "A note from Polybius: your watch 7 fired.";
        let kept = Undelivered { asker: bo.id, request: Some(m(7)), thread_root: Some(m(1)), kind: "watch" };
        assert!(keep_undelivered(&state, agent, &team, kept, words, "it could not start").await);
        // Its notices show it, undelivered.
        let got = logged(&state, agent.id, None, None, 10).await;
        assert_eq!((got.len(), got[0].kind.as_str(), got[0].words.as_str()), (1, "undelivered watch", words));
        assert_eq!(got[0].place, (c(3), Some(m(1))));
        // The workspace's error log says so, in its place.
        let kinds = [crate::logbook::kind::ERROR.to_owned()];
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &kinds, last: 10 };
        let errors = crate::logbook::read(&state, &crate::logbook::Book::Workspace, &span, |_| true).await;
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].text.contains("could not be told its watch") && errors[0].text.contains("it could not start"));
        assert_eq!((errors[0].channel, errors[0].thread), (Some(c(3)), Some(m(1))));
        // Given again: the agent cannot work here (it is not signed in), so it waits on, given again later.
        let pending = undelivered(&state).await;
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].3, pending[0].5.as_str(), pending[0].6.as_str()), (Some(m(7)), "watch", words), "still for its request");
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
