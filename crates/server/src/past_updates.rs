//! A command for the server's holder, run once, by hand (`polybius messages updates-as-agents [--dry-run]`): the
//! messages earlier versions posted in conversations about updates (deploys, updates and rollbacks: "Deploying abc1234…",
//! "Updated to dev · abc1234, asked by Ada", posted as whoever started them, some shown as update cards). One an agent
//! started (posted as an agent, or saying who asked it) becomes a plain message of that agent (the one it was posted as,
//! else the workspace's agent of that time: the newest made before it), in today's words ("Polybius update started, to
//! dev · abc1234." / "Polybius is updated to dev · abc1234."), at its place and time. One a person started is deleted:
//! a person says it themselves, if they want it said. Nothing else is touched (commit notices stay). With `--dry-run`,
//! it only lists what would change.
//!
//! No agent reaches it: only the command line does, run by the server's holder. (Updates are no longer posted in any
//! conversation: see `deploy`.)

use polybius_protocol::Id;

use crate::AppState;

/// One message to change: which, where, by whom now, what it says now, and what becomes of it: an agent's plain
/// message (`Some`: by which agent, named, and what it says), or deleted (`None`).
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub id: Id,
    pub channel_id: Id,
    pub channel: String,
    pub at: i64,
    pub before_by: String,
    pub before: String,
    pub after: Option<(Id, String, String)>,
}

/// What an update's message says in today's words, if it is one.
pub fn rewritten(body: &str) -> Option<String> {
    let body = body.trim();
    if body.contains('\n') || body.len() > 300 {
        return None;
    }
    let text = body.trim_end_matches('…').trim_end_matches("...").trim();
    let version = |rest: &str| {
        // (A step it waited at, said after a colon, is left out: the version and who asked.)
        let rest = rest.split(": waiting").next().unwrap_or(rest).trim();
        (!rest.is_empty() && rest.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())).then(|| rest.to_owned())
    };
    // A version as these messages name it: a commit (`abc1234`), or what was followed and its commit (`dev · abc1234`),
    // or the version before (a rollback's).
    let hash = |h: &str| h.len() >= 7 && h.len() <= 40 && h.chars().all(|c| c.is_ascii_hexdigit());
    let versioned = |rest: &str| {
        let words: Vec<&str> = rest.split([',', ':']).next().unwrap_or_default().split(' ').collect();
        match words.as_slice() {
            [commit] => hash(commit),
            [followed, "·", commit] => !followed.is_empty() && hash(commit),
            ["the", "version", "before"] => true,
            _ => false,
        }
    };
    let forms: [(&str, &str); 6] = [
        ("Deploying ", "Polybius update started, to {v}."),
        ("Deployed ", "Polybius is updated to {v}."),
        ("Updating to ", "Polybius update started, to {v}."),
        ("Updated to ", "Polybius is updated to {v}."),
        ("Rolling back to ", "Polybius rollback started, to {v}."),
        ("Rolled back to ", "Polybius is rolled back to {v}."),
    ];
    forms.iter().find_map(|(prefix, form)| {
        let rest = text.strip_prefix(prefix).filter(|rest| versioned(rest))?;
        version(rest).map(|v| form.replace("{v}", &v))
    })
}

/// The changes to make in the workspace `state`, oldest first.
pub async fn changes(state: &AppState) -> Result<Vec<Change>, String> {
    let failed = |e: turso::Error| e.to_string();
    let conn = state.db.conn().await;
    let mut agents: Vec<(Id, String, i64)> = Vec::new();
    let mut rows = conn
        .query("SELECT id, display_name, created_at FROM users WHERE is_agent = 1 ORDER BY created_at, id", ())
        .await
        .map_err(failed)?;
    while let Some(row) = rows.next().await.map_err(failed)? {
        agents.push((row.get(0).map_err(failed)?, row.get(1).map_err(failed)?, row.get(2).map_err(failed)?));
    }
    drop(rows);
    let Some(first) = agents.first().cloned() else { return Ok(Vec::new()) };
    let mut list = Vec::new();
    let mut rows = conn
        .query(
            "SELECT m.id, c.name, m.created_at, u.display_name, m.body, m.author_id, u.is_agent, m.channel_id FROM messages m
             JOIN channels c ON c.id = m.channel_id JOIN users u ON u.id = m.author_id
             WHERE m.thread_root IS NULL ORDER BY m.id",
            (),
        )
        .await
        .map_err(failed)?;
    while let Some(row) = rows.next().await.map_err(failed)? {
        let body: String = row.get(4).map_err(failed)?;
        let Some(after) = rewritten(&body) else { continue };
        let at: i64 = row.get(2).map_err(failed)?;
        let before_by: String = row.get(3).map_err(failed)?;
        let author: Id = row.get(5).map_err(failed)?;
        let by_agent = row.get::<i64>(6).map_err(failed)? != 0;
        let after = if by_agent {
            Some((author, before_by.clone(), after))
        } else if body.contains(", asked by ") {
            let (agent, name, _) = agents.iter().rev().find(|(_, _, made)| *made <= at).cloned().unwrap_or(first.clone());
            Some((agent, name, after))
        } else {
            None
        };
        list.push(Change {
            id: row.get(0).map_err(failed)?,
            channel_id: row.get(7).map_err(failed)?,
            channel: row.get(1).map_err(failed)?,
            at,
            before_by,
            before: body,
            after,
        });
    }
    Ok(list)
}

/// The command: lists the changes (`apply` false), or makes them, each told to its conversation.
pub async fn command(state: &AppState, apply: bool) -> Result<String, String> {
    let list = changes(state).await?;
    if list.is_empty() {
        return Ok("No message about an update to change.".into());
    }
    let mut lines: Vec<String> = list
        .iter()
        .map(|c| {
            let after = match &c.after {
                Some((_, name, text)) => format!("{name}: \"{text}\""),
                None => "deleted".to_owned(),
            };
            format!(
                "#{} {} (message {}): {}: \"{}\" -> {after}",
                c.channel,
                &crate::db::utc(c.at)[..16],
                c.id,
                c.before_by,
                c.before
            )
        })
        .collect();
    if !apply {
        lines.push(format!("{} message(s) would change. Run it again without --dry-run to change them.", list.len()));
        return Ok(lines.join("\n"));
    }
    let failed = |e: crate::error::ApiError| e.to_string();
    for c in &list {
        match &c.after {
            Some((agent, _, text)) => {
                state
                    .db
                    .conn()
                    .await
                    .execute(
                        "UPDATE messages SET author_id = ?1, body = ?2, push = NULL WHERE id = ?3",
                        (*agent, text.as_str(), c.id),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if let Err(e) = crate::chat::retell(state, c.id).await {
                    tracing::warn!("Could not tell message {} changed: {e}", c.id);
                }
            }
            None => {
                let doomed = [c.id];
                crate::files::delete_for(&state.db, &state.layout.files(), &doomed).await.map_err(failed)?;
                crate::comments::forget(&state.db, &doomed).await.map_err(failed)?;
                crate::message_edits::forget(&state.db, &doomed).await.map_err(failed)?;
                state.db.conn().await.execute("DELETE FROM messages WHERE id = ?1", [c.id]).await.map_err(|e| e.to_string())?;
                if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, c.channel_id).await {
                    let event = polybius_protocol::Event::MessageDeleted { channel_id: c.channel_id, id: c.id, root: None };
                    state.live.send(crate::chat::audience(&channel), event);
                }
            }
        }
    }
    tracing::info!("{} message(s) about updates became their agents' plain messages, or were deleted", list.len());
    lines.push(format!("{} message(s) changed.", list.len()));
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_s_message_reads_as_today() {
        assert_eq!(
            rewritten("Deploying 6efe68b, asked by Bo…").as_deref(),
            Some("Polybius update started, to 6efe68b, asked by Bo.")
        );
        assert_eq!(rewritten("Deployed 6efe68b").as_deref(), Some("Polybius is updated to 6efe68b."));
        assert_eq!(rewritten("Updated to dev · 854298d").as_deref(), Some("Polybius is updated to dev · 854298d."));
        assert_eq!(
            rewritten("Updated to dev · e558508, asked by Ada").as_deref(),
            Some("Polybius is updated to dev · e558508, asked by Ada.")
        );
        assert_eq!(
            rewritten("Updating to v1 · 0123456: waiting for the agents to finish in 2 conversations…").as_deref(),
            Some("Polybius update started, to v1 · 0123456.")
        );
        assert_eq!(rewritten("Rolled back to 89abcde").as_deref(), Some("Polybius is rolled back to 89abcde."));
        assert_eq!(
            rewritten("Rolling back to the version before…").as_deref(),
            Some("Polybius rollback started, to the version before.")
        );
        // Not an update's message.
        for other in [
            "Deployed the site yesterday",
            "Updated to the latest notes, see below",
            "Deploying soon",
            "Updated to dev · abc\nand more",
            "@claude Updated to dev?",
        ] {
            assert!(rewritten(other).is_none(), "{other}");
        }
    }

    #[tokio::test]
    async fn update_messages_become_the_agent_s_of_that_time() {
        let (state, data, users) = crate::agent_tools::tests::workspace("past-updates").await;
        let (ada, claude) = (&users[0], &users[3]);
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "UPDATE users SET created_at = 0 WHERE id = {claude};
                 INSERT INTO users (username, display_name, password_hash, role, is_agent, created_at)
                 VALUES ('aria', 'Aria', '!', 'agent', 1, 5000);
                 INSERT INTO messages (channel_id, author_id, body, created_at) VALUES
                    (1, {claude}, 'Deploying 6efe68b, asked by Bo…', 1000),
                    (1, {ada}, 'Deployed 6efe68b, asked by Bo', 2000),
                    (1, {ada}, 'A word of mine', 3000),
                    (1, {ada}, 'Updated to dev · 1234abc', 4000),
                    (1, {ada}, 'Updated to dev · 854298d, asked by Ada', 6000);",
                claude = claude.id,
                ada = ada.id
            ))
            .await
            .unwrap();
        let listed = command(&state, false).await.unwrap();
        assert!(listed.contains("4 message(s) would change"), "{listed}");
        assert!(
            listed.contains(
                "\"Deploying 6efe68b, asked by Bo…\" -> Claude: \"Polybius update started, to 6efe68b, asked by Bo.\""
            ),
            "{listed}"
        );
        assert!(listed.contains("Ada: \"Updated to dev · 1234abc\" -> deleted"), "{listed}");
        assert!(listed.contains("-> Aria: \"Polybius is updated to dev · 854298d, asked by Ada.\""), "{listed}");
        // Nothing changed yet; then changed, once.
        assert_eq!(changes(&state).await.unwrap().len(), 4);
        assert!(command(&state, true).await.unwrap().ends_with("4 message(s) changed."));
        assert_eq!(command(&state, true).await.unwrap(), "No message about an update to change.");
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT u.username, m.body FROM messages m JOIN users u ON u.id = m.author_id ORDER BY m.created_at, m.id",
                (),
            )
            .await
            .unwrap();
        let mut said = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            said.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap()));
        }
        // (The workspace's own messages from before, Bo's and Cy's, left aside.)
        let said: Vec<(&str, &str)> =
            said.iter().map(|(a, b)| (a.as_str(), b.as_str())).filter(|(a, _)| !["bo", "cy"].contains(a)).collect();
        assert_eq!(
            said,
            [
                ("claude", "Polybius update started, to 6efe68b, asked by Bo."),
                ("claude", "Polybius is updated to 6efe68b, asked by Bo."),
                ("ada", "A word of mine"),
                ("aria", "Polybius is updated to dev · 854298d, asked by Ada."),
            ]
        );
        drop(rows);
        drop(conn);
        let _ = std::fs::remove_dir_all(data);
    }
}
