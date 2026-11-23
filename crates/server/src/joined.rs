//! Telling the agents when someone joins the workspace, so an agent can welcome them. Someone joins with an invite:
//! signing up with it (a new account), or, signed in already, accepting one to another workspace (`workspaces::join`).
//! Every agent of the workspace that can work is then told who joined and who invited them, each in its own direct
//! conversation with the newcomer, for the newcomer (their rights: it may write to them there, and reads only what they
//! may read), as Polybius tells it something for it alone (see `told`): nothing of it shows there, and the agent may
//! answer only quiet. It is how Polybius works: no setting turns it off.
//!
//! The notice waits for the newcomer's first connection to the workspace (a welcome is for when they are there): until
//! then it is kept (`joined_untold:<id>` in the workspace's settings, with when they joined), so a restart loses none;
//! a newcomer connected already when they join is told about at once. That first connection is not told besides as
//! someone coming back online (see `wake`). Whatever the notice says, the agent also finds with its `parties` tool:
//! when each person joined the workspace, and who invited them.

use std::time::Duration;

use polybius_protocol::{Channel, Id, Message, User, words::words};

use crate::{AppState, error::ApiError, jobs::Job, told::Delivered, work::Done};

/// How long the notice waits for other work under way in that conversation to end.
const WAIT_AT_MOST: Duration = Duration::from_secs(10 * 60);

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone joins the workspace, Polybius tells you so in your direct conversation with \
     them, for you alone (they see nothing of it), with who invited them, once they first connect: welcome them there \
     with your tools if you like (say who you are and what you can do for them); otherwise answer only the word quiet, \
     and nothing is posted.";

/// The setting that keeps a newcomer's notice until their first connection, with when they joined.
fn untold_key(user: Id) -> String {
    format!("joined_untold:{user}")
}

/// Who invited a person into a workspace, as the agent is told: their name and username.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inviter {
    pub name: String,
    pub username: String,
}

/// When `user` joined the workspace `state` and who invited them (none for the invite the server printed at its start,
/// or one whose maker is gone), as the installation's accounts keep it; none if they are not in it.
pub async fn joined_at(state: &AppState, user: Id) -> Result<Option<(i64, Option<Inviter>)>, ApiError> {
    Ok(all_joined(state).await?.into_iter().find(|(id, ..)| *id == user).map(|(_, at, by)| (at, by)))
}

/// When each person of the workspace `state` joined it and who invited them, as the installation's accounts keep it.
pub async fn all_joined(state: &AppState) -> Result<Vec<(Id, i64, Option<Inviter>)>, ApiError> {
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT m.user_id, m.joined_at,
                    (SELECT u.display_name FROM invites i, users u WHERE i.used_by = m.user_id
                     AND i.workspace_id = m.workspace_id AND u.id = i.created_by ORDER BY i.created_at DESC LIMIT 1),
                    (SELECT u.username FROM invites i, users u WHERE i.used_by = m.user_id
                     AND i.workspace_id = m.workspace_id AND u.id = i.created_by ORDER BY i.created_at DESC LIMIT 1)
             FROM workspace_members m WHERE m.workspace_id = ?1",
            [state.workspace.id],
        )
        .await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        let (name, username): (Option<String>, Option<String>) = (row.get(2)?, row.get(3)?);
        let by = name.zip(username).map(|(name, username)| Inviter { name, username });
        all.push((row.get(0)?, row.get(1)?, by));
    }
    Ok(all)
}

/// `user` joined the workspace `state`: the agents are told at their first connection (at once, if they are connected
/// already).
pub async fn joined(state: &AppState, user: Id) {
    let at = crate::db::now();
    if let Ok(Some(person)) = crate::auth::user_by_id(&state.db, user).await {
        let text = format!("{} (@{}) joined the workspace.", person.display_name, person.username);
        crate::logbook::write_workspace(state, crate::logbook::Entry::new(crate::logbook::kind::PEOPLE, &person.display_name, text)).await;
    }
    if let Err(e) = crate::db::set_setting(&state.db, &untold_key(user), Some(&at.to_string())).await {
        tracing::warn!("The agents will not be told that party {user} joined: {e:?}");
        return;
    }
    if state.live.track(|tracker| tracker.present().contains(&user)) {
        first_connection(state, user).await;
    }
}

/// `user` connected to the workspace while none of their pages was open (`presence::Back`): if they joined and the
/// agents were not told yet, they are told now, in the background. Answers whether they were (their coming back online
/// is then not told besides).
pub async fn first_connection(state: &AppState, user: Id) -> bool {
    let Some(at) = take_untold(state, user).await else { return false };
    let state = state.clone();
    tokio::spawn(async move { tell_agents(&state, user, at).await });
    true
}

/// When `user` joined, if the agents are still to be told, which they are now to be (taken once: two pages opening at
/// once tell them once).
async fn take_untold(state: &AppState, user: Id) -> Option<i64> {
    let key = untold_key(user);
    let at = crate::db::setting(&state.db, &key).await.ok().flatten()?;
    let taken = state.db.conn().await.execute("DELETE FROM settings WHERE key = ?1", [key.as_str()]).await;
    matches!(taken, Ok(n) if n > 0).then(|| at.parse().unwrap_or_else(|_| crate::db::now()))
}

/// Tells every agent of the workspace that can work (Claude Code, contained, signed in) that `user` joined at `at`, each
/// in its own direct conversation with them, all at once.
async fn tell_agents(state: &AppState, user: Id, at: i64) {
    let Ok(Some(person)) = crate::auth::user_by_id(&state.db, user).await else { return };
    if person.is_agent {
        return;
    }
    let inviter = match joined_at(state, user).await {
        Ok(found) => found.and_then(|(_, by)| by),
        Err(e) => {
            tracing::warn!("Who invited party {user} cannot be read: {e:?}");
            None
        }
    };
    let what = format!("that {} joined the workspace", person.username);
    let mut telling = tokio::task::JoinSet::new();
    for (own, config, agent) in crate::told::working_agents(state, &what).await {
        let (person, inviter, what) = (person.clone(), inviter.clone(), what.clone());
        telling.spawn(async move {
            let run = async |c: &Channel, m: &Message, job: &Job, w: &str| {
                crate::work::work(&own, &config, &agent, c, m, job, crate::work::Asked::Told(w)).await
            };
            match tell(&own, &agent, &person, inviter.as_ref(), at, WAIT_AT_MOST, run).await {
                Ok(Delivered::Joined) => tracing::info!("{} is told in its session {what}", agent.username),
                Ok(Delivered::Ran) => tracing::info!("{} was told {what}", agent.username),
                Ok(Delivered::Skipped) => {
                    tracing::info!("{} is not told {what}: other work is under way there", agent.username);
                }
                Err(problem) => tracing::warn!("{} could not be told {what}: {problem}", agent.username),
            }
        });
    }
    while telling.join_next().await.is_some() {}
}

/// Tells `agent` that `person` joined at `at`, invited by `inviter`: in its direct conversation with them (opened if
/// need be), for them, as `told::deliver` does (waiting `wait` at most for other work there), with `run` doing the work.
async fn tell<R>(
    state: &AppState,
    agent: &User,
    person: &User,
    inviter: Option<&Inviter>,
    at: i64,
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
    let say = |joined| told(&person.display_name, &person.username, inviter, at, joined);
    crate::told::deliver(state, agent, person, &direct, None, at, &say, wait, run).await
}

/// Who joined (`name`, `username`), as the notice says it: who they are and who invited them, in Polybius's words.
fn sentence(name: &str, username: &str, inviter: Option<&Inviter>) -> String {
    let who = format!("{name} (@{username})");
    match inviter {
        Some(by) => words("{username} joined the workspace, invited by {inviter}.")
            .with("username", who)
            .with("inviter", format!("{} (@{})", by.name, by.username))
            .english(),
        None => words("{username} joined the workspace.").with("username", who).english(),
    }
}

/// What the agent is told: who joined (`name`, `username`), when, and who invited them; that it is for it alone; and
/// what to answer when it has nothing to say to them. `joined`: it comes into a turn under way.
fn told(name: &str, username: &str, inviter: Option<&Inviter>, at: i64, joined: bool) -> String {
    let said = format!("{} (At {}.)", sentence(name, username, inviter), crate::notices::clock(at));
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} If you mean to welcome them, do it in your \
             direct conversation with them; otherwise carry on with your work. If this is all you have to answer, answer \
             only the word quiet, and nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, in your direct conversation with {name}, now that they first connect, for you \
         alone: they see nothing of it. Welcome them here if you like, with your tools (say who you are and what you can \
         do for them): nothing you write outside a tool call reaches them. When you have nothing to say to them, send \
         nothing, and answer only quiet."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::Done;

    #[test]
    fn what_the_agent_is_told() {
        let by = Inviter { name: "Ada".into(), username: "ada".into() };
        let at = 1_800_000_000_000;
        let said = told("Dee", "dee", Some(&by), at, false);
        assert!(said.starts_with("Dee (@dee) joined the workspace, invited by Ada (@ada). (At "), "{said}");
        assert!(said.contains("in your direct conversation with Dee") && said.contains("answer only quiet"), "{said}");
        assert!(
            told("Dee", "dee", None, at, true)
                .starts_with("Polybius tells you, for you alone (no one sees this): Dee (@dee) joined the workspace. (At ")
        );
        assert!(TOLD.contains("joins the workspace") && TOLD.contains("answer only the word quiet"));
    }

    #[tokio::test]
    async fn the_agent_is_told_at_the_newcomers_first_connection() {
        let (state, data, users) = crate::agent_tools::tests::workspace("joined").await;
        let (ada, cy, agent) = (&users[0], &users[2], &users[3]);
        // Cy joined with Ada's invite.
        state
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO invites (token_hash, workspace_id, created_by, created_at, expires_at, used_by)
                 VALUES ('cy-invite', ?1, ?2, 1, 9999999999999, ?3)",
                (state.workspace.id, ada.id, cy.id),
            )
            .await
            .unwrap();
        // (Its membership's time, as the accounts keep it: the test workspace's are all 0.)
        let (_, by) = joined_at(&state, cy.id).await.unwrap().unwrap();
        assert_eq!(by, Some(Inviter { name: "Ada".into(), username: "ada".into() }));
        // Ada came with the server's own invite: no one invited her.
        assert_eq!(joined_at(&state, ada.id).await.unwrap().map(|(_, by)| by), Some(None));

        // Not connected: kept for their first connection, then told once.
        joined(&state, cy.id).await;
        assert!(crate::db::setting(&state.db, &untold_key(cy.id)).await.unwrap().is_some());
        assert_eq!(take_untold(&state, ada.id).await, None, "Ada did not join just now");
        assert!(take_untold(&state, cy.id).await.is_some_and(|at| at > 0));
        assert_eq!(take_untold(&state, cy.id).await, None, "told once");
        assert!(!first_connection(&state, cy.id).await);
        assert_eq!(crate::db::setting(&state.db, &untold_key(cy.id)).await.unwrap(), None);

        // (A place of its own: the jobs and the live sessions are the process's, and other tests work in the direct
        // conversation their workspace opens first, channel 5. So the agent's conversation with Cy is channel 9501.)
        let place_of_its_own =
            "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (9500, 'channel', 'joined', 1, 0)";
        state.db.conn().await.execute(place_of_its_own, ()).await.unwrap();
        // Told in their direct conversation with the agent, for Cy, nothing posted when quiet.
        let mut given = None;
        let delivered = tell(&state, agent, cy, by.as_ref(), 1_000, Duration::ZERO, async |channel, asks, job, words| {
            given = Some((channel.id, job.place(), asks.author_id, words.to_owned()));
            Ok(Done::new("quiet".into(), Vec::new()))
        })
        .await
        .unwrap();
        assert_eq!(delivered, Delivered::Ran);
        let (channel, place, asker, words) = given.unwrap();
        let direct = crate::chat::direct_of(&state.db, agent.id, cy.id).await.unwrap().unwrap();
        assert_eq!((channel, place, asker), (9501, (9501, None), cy.id));
        assert!(words.starts_with("Cy (@cy) joined the workspace, invited by Ada (@ada)."), "{words}");
        assert!(crate::chat::messages_after(&state.db, direct.id, None, 0, 50).await.unwrap().is_empty());

        // A second agent is told too, by itself, in its own direct conversation with Cy, working in its own folders.
        let aria = crate::agents::another(&state, ada, "aria").await;
        assert_eq!(crate::agents::all(&state).await.iter().map(|a| a.id).collect::<Vec<_>>(), [agent.id, aria.id]);
        let own = crate::agents::state_for(&state, aria.id).await;
        let mut given = None;
        let delivered = tell(&own, &aria, cy, by.as_ref(), 1_000, Duration::ZERO, async |channel, asks, job, words| {
            given = Some((channel.id, job.place(), asks.author_id, words.to_owned()));
            Ok(Done::new("quiet".into(), Vec::new()))
        })
        .await
        .unwrap();
        assert_eq!(delivered, Delivered::Ran);
        let (channel, place, asker, words) = given.unwrap();
        let hers = crate::chat::direct_of(&state.db, aria.id, cy.id).await.unwrap().unwrap();
        assert_eq!((channel, place, asker), (hers.id, (hers.id, None), cy.id));
        assert_ne!(hers.id, direct.id);
        assert!(words.starts_with("Cy (@cy) joined the workspace"), "{words}");
        // Once removed, it is no longer among the agents told.
        crate::agents::remove(&state, ada, &aria, false).await.unwrap();
        assert_eq!(crate::agents::all(&state).await.iter().map(|a| a.id).collect::<Vec<_>>(), [agent.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
