//! An agent's local system prompt: its own ways, tied to no channel. One per agent, empty unless written: the heads
//! write it in the agent's settings (`GET` and `PUT /api/agents/{id}/local-prompt`), and the agent reads and replaces
//! its own with its `local_prompt` tool, for itself alone. It comes after Polybius's manual (the global system prompt,
//! which ships with Polybius and says what goes where: the workspace's `AGENTS.md` for the ways every agent shares, a
//! channel's for that project's, the local prompt for one agent's own) and the workspace's part, at the end of what the
//! agent is told as its session's process starts (see `work::setup`). Changed by a head, the agent's session under way
//! is told to read it again, as with an approved `AGENTS.md`; every change is written in the workspace's log (who,
//! when), and the settings show who changed it last, and when.

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Id, LocalPrompt, User, access::Act, words::words};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// The most it may hold, in bytes.
pub const MAX: usize = 32 * 1024;

/// As it is kept, in the workspace's settings: its text, and who changed it last, when.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Kept {
    text: String,
    /// (As a version before people had identifiers kept them, too.)
    #[serde(default, deserialize_with = "polybius_protocol::id::user_if_kept")]
    by: Option<Id>,
    at: Option<i64>,
}

fn key(agent: Id) -> String {
    format!("agent_local_prompt_{agent}")
}

async fn kept(state: &AppState, agent: Id) -> ApiResult<Kept> {
    let json = crate::db::setting(&state.db, &key(agent)).await?;
    Ok(json.map_or_else(Kept::default, |json| {
        serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("The local system prompt kept for agent {agent} cannot be read ({e}): it is taken as empty");
            Kept::default()
        })
    }))
}

/// The agent's local system prompt, if it has one (not empty).
pub async fn text(state: &AppState, agent: Id) -> Option<String> {
    kept(state, agent).await.ok().map(|k| k.text).filter(|t| !t.trim().is_empty())
}

/// What the agent is told of its local system prompt as its session's process starts: the prompt itself, if it has
/// one.
pub fn told(text: &str) -> String {
    format!(
        "\n\n## Your local system prompt\n\nYour own ways, tied to no channel, after the workspace's `AGENTS.md` and each \
         channel's (the heads write it in your settings; you read and replace it with `local_prompt`):\n\n{}",
        text.trim()
    )
}

/// What the agent's session is told once a head (`by`) changed its local system prompt.
pub fn changed(by: &str) -> String {
    format!("Your local system prompt changed (written by {by}): read it again with `local_prompt`.")
}

/// Why a text cannot be the local system prompt, if it cannot.
fn refused(text: &str) -> Option<polybius_protocol::words::Words> {
    (text.len() > MAX).then(|| words("A local system prompt holds 32 KB at most."))
}

/// Writes `text` as `agent`'s local system prompt, by `by` (a head, or the agent itself; `asked_by`: whoever the agent
/// did it for, when it did it for someone), at once: written in the workspace's log, and a head's change told to the
/// agent's session under way. Nothing happens if it is the same.
async fn write(state: &AppState, agent: &User, by: &User, asked_by: Option<&User>, text: &str) -> ApiResult<Kept> {
    if let Some(why) = refused(text) {
        return Err(ApiError::BadRequest(why));
    }
    let text = if text.trim().is_empty() { String::new() } else { text.to_owned() };
    let before = kept(state, agent.id).await?;
    if before.text == text {
        return Ok(before);
    }
    let now = Kept { text, by: Some(by.id), at: Some(crate::db::now()) };
    let json = serde_json::to_string(&now).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &key(agent.id), Some(&json)).await?;
    let mut said = match (now.text.is_empty(), by.id == agent.id) {
        (true, true) => "Emptied its own local system prompt".to_owned(),
        (false, true) => format!("Changed its own local system prompt ({} characters now)", now.text.chars().count()),
        (true, false) => format!("Emptied {}'s local system prompt", agent.display_name),
        (false, false) => {
            format!("Changed {}'s local system prompt ({} characters now)", agent.display_name, now.text.chars().count())
        }
    };
    if let Some(asker) = asked_by.filter(|a| a.id != by.id) {
        said.push_str(&format!(", asked by {}", asker.display_name));
    }
    said.push('.');
    tracing::info!("{}: {said}", by.username);
    crate::logbook::write_workspace(state, crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &by.display_name, said))
        .await;
    if by.id != agent.id {
        let reached = crate::work::tell_agent(agent.id, &changed(&by.display_name)).await;
        tracing::info!("{reached} session(s) of {} told that its local system prompt changed", agent.username);
    }
    Ok(now)
}

/// As the settings show it.
fn shown(kept: Kept) -> LocalPrompt {
    LocalPrompt { text: kept.text, changed_by: kept.by, changed_at: kept.at }
}

/// The agent whose local system prompt a head (`me`) reads or writes.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, Act::ManageAgent)?;
    crate::agents::agent_by_id(state, id).await
}

/// `GET /api/agents/{id}/local-prompt`: an agent's local system prompt, and who changed it last, when (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<LocalPrompt>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(shown(kept(&state, agent.id).await?)))
}

/// `PUT /api/agents/{id}/local-prompt`: a head writes an agent's local system prompt (empty: none). It applies at once:
/// its session under way is told to read it again.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<LocalPrompt>,
) -> ApiResult<Json<LocalPrompt>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(shown(write(&state, &agent, &me, None, &form.text).await?)))
}

/// The `local_prompt` tool: the agent's own local system prompt, read (no `text`), or replaced by `text` (empty: none),
/// for itself alone. `asker`: whom it works for now, named in the log when it changes it.
pub async fn tool(state: &AppState, agent: &User, asker: &User, arguments: &serde_json::Value) -> Result<serde_json::Value, String> {
    let failed = |e: ApiError| match e {
        ApiError::BadRequest(why) => why.to_string(),
        e => format!("Polybius could not do it ({e})."),
    };
    let now = match arguments.get("text") {
        None | Some(serde_json::Value::Null) => kept(state, agent.id).await.map_err(failed)?,
        Some(serde_json::Value::String(text)) => write(state, agent, agent, Some(asker), text).await.map_err(failed)?,
        Some(_) => return Err("`text` is the whole new local system prompt, as text (empty: none).".into()),
    };
    let by = match now.by {
        Some(id) => crate::auth::user_by_id(&state.db, id).await.ok().flatten().map(|u| format!("@{}", u.username)),
        None => None,
    };
    Ok(serde_json::json!({
        "text": now.text,
        "changed_by": by,
        "changed_at": now.at.map(|at| format!("{} UTC", crate::db::utc(at))),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_head_writes_it_the_agent_reads_and_replaces_its_own_and_each_change_is_logged() {
        let (state, data, users) = crate::agent_tools::tests::workspace("local-prompt").await;
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[3].clone());
        // Empty unless written.
        assert_eq!(text(&state, claude.id).await, None);
        let read = tool(&state, &claude, &bo, &serde_json::json!({})).await.unwrap();
        assert_eq!(read["text"], "");
        assert!(read["changed_by"].is_null());
        // A head writes it.
        let edit_as = |who: &User, text: &str| {
            edit(State(state.clone()), CurrentUser(who.clone()), Path(claude.id), Json(LocalPrompt { text: text.into(), ..LocalPrompt::default() }))
        };
        let written = edit_as(&ada, "Answer in verse.\n").await.unwrap().0;
        assert_eq!((written.text.as_str(), written.changed_by), ("Answer in verse.\n", Some(ada.id)));
        assert!(written.changed_at.is_some());
        assert_eq!(text(&state, claude.id).await.as_deref(), Some("Answer in verse.\n"));
        // Only a head.
        assert!(matches!(edit_as(&bo, "Be loud.").await, Err(ApiError::Forbidden(_))));
        assert!(view(State(state.clone()), CurrentUser(bo.clone()), Path(claude.id)).await.is_err());
        // The agent reads it, and replaces it, for itself.
        let read = tool(&state, &claude, &bo, &serde_json::json!({})).await.unwrap();
        assert_eq!((read["text"].as_str(), read["changed_by"].as_str()), (Some("Answer in verse.\n"), Some("@ada")));
        let replaced = tool(&state, &claude, &bo, &serde_json::json!({ "text": "Answer in prose." })).await.unwrap();
        assert_eq!((replaced["text"].as_str(), replaced["changed_by"].as_str()), (Some("Answer in prose."), Some("@claude")));
        // Too long, or not text: refused, nothing changed.
        let long = "a".repeat(MAX + 1);
        assert!(tool(&state, &claude, &bo, &serde_json::json!({ "text": long })).await.is_err());
        assert!(tool(&state, &claude, &bo, &serde_json::json!({ "text": 3 })).await.is_err());
        assert_eq!(text(&state, claude.id).await.as_deref(), Some("Answer in prose."));
        // Emptied: none.
        tool(&state, &claude, &bo, &serde_json::json!({ "text": "  \n" })).await.unwrap();
        assert_eq!(text(&state, claude.id).await, None);
        // Each change in the workspace's log: who, when.
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &[crate::logbook::kind::SETTINGS.to_owned()], last: 100 };
        let logged: Vec<(String, String)> = crate::logbook::read(&state, &crate::logbook::Book::Workspace, &span, |_| true)
            .await
            .into_iter()
            .map(|e| (e.who, e.text))
            .collect();
        assert_eq!(
            logged,
            [
                ("Ada".to_owned(), "Changed Claude's local system prompt (17 characters now).".to_owned()),
                ("Claude".to_owned(), "Changed its own local system prompt (16 characters now), asked by Bo.".to_owned()),
                ("Claude".to_owned(), "Emptied its own local system prompt, asked by Bo.".to_owned()),
            ]
        );
        // One kept by a version before people had identifiers names its writer by number.
        let before = r#"{"text":"Answer in rhyme.","by":1,"at":5}"#;
        crate::db::set_setting(&state.db, &key(claude.id), Some(before)).await.unwrap();
        let read = kept(&state, claude.id).await.unwrap();
        assert_eq!((read.text.as_str(), read.by, read.at), ("Answer in rhyme.", Some(crate::ids::u(1)), Some(5)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_agent_is_told_it_and_what_changed() {
        assert!(told("Answer in verse.\n").ends_with(":\n\nAnswer in verse."));
        assert_eq!(changed("Ada"), "Your local system prompt changed (written by Ada): read it again with `local_prompt`.");
    }
}
