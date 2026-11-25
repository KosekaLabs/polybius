//! The agents' conduct: a text of general rules for every agent of a workspace, which comes first in each agent's
//! instructions, after its harness's own system prompt and before the workspace's `AGENTS.md` and each project's. Each
//! workspace has its own, set by its heads. Polybius ships a default, the rules learned from working with a team,
//! neutral to any one (`conduct/default.md`); the heads use it, write their own in its place (Settings, "Agents'
//! conduct", or `polybius conduct edit FILE`), or give none. A change applies from each agent's next session: a session
//! under way keeps the instructions it began with, and is told the conduct changed (see `CHANGED`).
//!
//! Kept in the workspace's settings table: `agent_conduct`, which text is given (`edited`, `off`; none: the default),
//! and `agent_conduct_text`, the heads' own text (kept when they go back to the default, until they reset it). (It was
//! the installation's once, kept with the accounts: `move_to_workspaces` gave each workspace that one, and removed it.)
//!
//! An agent never changes the conduct given by itself, whatever its permission mode: it writes the whole new version
//! to `proposals/conduct.md` in its home (`FILE`), and when its work ends Polybius takes it and puts it to the heads
//! on a card, as its diff against the text given now (`offer`, `approvals::propose_conduct`). Approved, it becomes the
//! heads' own text, given from each agent's next session (sessions under way are told); if the text given changed
//! meanwhile, the proposal is merged into it, or, if they clash, no longer applies. Denied, nothing changes. (The
//! default shipped in Polybius's code, `conduct/default.md`, is code like any other.)

use axum::{Json, extract::State};
use polybius_protocol::words::words;
use polybius_protocol::{AgentConduct, ConductMode, EditConduct, MAX_CONDUCT, access::Act};

use crate::{
    AppState,
    access::Access,
    db::Db,
    error::{ApiError, ApiResult},
};

/// Polybius's default conduct text.
pub const DEFAULT: &str = include_str!("conduct/default.md");

/// The file, among the agent's proposals, where it proposes a new version of the conduct.
pub const FILE: &str = "conduct.md";

/// Which text is given.
const MODE: &str = "agent_conduct";
/// The heads' own text.
const TEXT: &str = "agent_conduct_text";

/// What each agent's session under way is told when the text given changes.
pub const CHANGED: &str = "The agents' conduct changed; it applies from your next session.";

/// Tells each session under way that the conduct changed (see `CHANGED`), if the text given is not `before` any more.
pub(crate) async fn tell_if_changed(db: &Db, before: Option<String>) {
    if text(db).await != before {
        let reached = crate::work::tell_every_session(CHANGED).await;
        tracing::info!("{reached} session(s) of the agents told that their conduct changed");
    }
}

/// Gives each workspace the conduct the installation had, when it was the installation's (kept with the accounts):
/// a workspace that has none of its own takes it; then the installation's is removed. Nothing to do once done.
pub async fn move_to_workspaces(install: &crate::workspaces::Installation) -> ApiResult<()> {
    let accounts = &install.accounts;
    let mode = crate::db::setting(accounts, MODE).await?;
    let text = crate::db::setting(accounts, TEXT).await?;
    if mode.is_none() && text.is_none() {
        return Ok(());
    }
    for state in install.all() {
        let has = crate::db::setting(&state.db, MODE).await?.is_some() || crate::db::setting(&state.db, TEXT).await?.is_some();
        if !has {
            crate::db::set_setting(&state.db, MODE, mode.as_deref()).await?;
            crate::db::set_setting(&state.db, TEXT, text.as_deref()).await?;
        }
    }
    crate::db::set_setting(accounts, MODE, None).await?;
    crate::db::set_setting(accounts, TEXT, None).await?;
    tracing::info!("The agents' conduct is each workspace's now: the installation's was given to them");
    Ok(())
}

/// A mode as it is kept (none for the default).
fn kept(mode: ConductMode) -> Option<&'static str> {
    match mode {
        ConductMode::Default => None,
        ConductMode::Edited => Some("edited"),
        ConductMode::Off => Some("off"),
    }
}

/// The agents' conduct as it is set now.
pub async fn current(db: &Db) -> ApiResult<AgentConduct> {
    let mode = match crate::db::setting(db, MODE).await?.as_deref() {
        Some("edited") => ConductMode::Edited,
        Some("off") => ConductMode::Off,
        _ => ConductMode::Default,
    };
    let text = crate::db::setting(db, TEXT).await?.unwrap_or_else(|| DEFAULT.to_owned());
    Ok(AgentConduct { mode, text, default: DEFAULT.to_owned() })
}

/// The text the agents are given now, if any: the default, the heads' own, or none (off, or an empty text).
pub async fn text(db: &Db) -> Option<String> {
    let conduct = match current(db).await {
        Ok(conduct) => conduct,
        Err(e) => {
            // (The default rather than nothing: a database that cannot be read should not leave agents without it.)
            tracing::warn!("The agents' conduct could not be read, so they get the default: {e}");
            return Some(DEFAULT.to_owned());
        }
    };
    let text = match conduct.mode {
        ConductMode::Default => conduct.default,
        ConductMode::Edited => conduct.text,
        ConductMode::Off => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// The agent's instructions (`rest`) with the conduct (`conduct`, if any) first, under a heading of its own, and what
/// Polybius tells it of this workspace and this piece of work after.
pub fn first(conduct: Option<&str>, rest: &str) -> String {
    match conduct {
        Some(conduct) => format!(
            "# Agents' conduct\n\nThe rules of conduct this workspace's heads give every agent, before the \
             workspace's own instructions:\n\n{}\n\n# This workspace and this piece of work\n\n{rest}",
            conduct.trim()
        ),
        None => rest.to_owned(),
    }
}

/// Sets which text is given and the heads' own text, each if given. Writing a text uses it.
pub async fn set(db: &Db, form: &EditConduct) -> ApiResult<AgentConduct> {
    let mut mode = form.mode;
    if let Some(text) = &form.text {
        if text.chars().count() > MAX_CONDUCT {
            return Err(ApiError::BadRequest(words("The conduct is {max} characters at most.").with("max", MAX_CONDUCT)));
        }
        crate::db::set_setting(db, TEXT, Some(text)).await?;
        mode = mode.or(Some(ConductMode::Edited));
    }
    if let Some(mode) = mode {
        crate::db::set_setting(db, MODE, kept(mode)).await?;
    }
    current(db).await
}

/// Back to the default: the heads' own text is forgotten.
pub async fn reset(db: &Db) -> ApiResult<AgentConduct> {
    crate::db::set_setting(db, MODE, None).await?;
    crate::db::set_setting(db, TEXT, None).await?;
    current(db).await
}

/// `GET /api/conduct`: the workspace's agents' conduct (heads only).
pub async fn view(State(state): State<AppState>, access: Access) -> ApiResult<Json<AgentConduct>> {
    access.require(Act::SetAgentConduct)?;
    Ok(Json(current(&state.db).await?))
}

/// `PUT /api/conduct`: which text the agents are given, and the heads' own text (heads only).
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Json(form): Json<EditConduct>,
) -> ApiResult<Json<AgentConduct>> {
    access.require(Act::SetAgentConduct)?;
    let before = text(&state.db).await;
    let conduct = set(&state.db, &form).await?;
    tracing::info!("{} set the agents' conduct ({:?})", access.me.username, conduct.mode);
    let entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &access.me.display_name, "Set the agents' conduct.");
    crate::logbook::write_workspace(&state, entry).await;
    tell_if_changed(&state.db, before).await;
    Ok(Json(conduct))
}

/// `DELETE /api/conduct`: the agents' conduct back to the default (heads only).
pub async fn reset_to_default(State(state): State<AppState>, access: Access) -> ApiResult<Json<AgentConduct>> {
    access.require(Act::SetAgentConduct)?;
    let before = text(&state.db).await;
    let conduct = reset(&state.db).await?;
    tracing::info!("{} reset the agents' conduct to the default", access.me.username);
    let entry =
        crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &access.me.display_name, "Set the agents' conduct back to the default.");
    crate::logbook::write_workspace(&state, entry).await;
    tell_if_changed(&state.db, before).await;
    Ok(Json(conduct))
}

/// The command line's `polybius conduct show|reset|edit FILE`, for a workspace (the server's holder stands for its
/// heads): what it answers.
pub async fn command(state: &AppState, words: &[&str]) -> Result<String, String> {
    let said = |e: ApiError| e.to_string();
    match words {
        [] | ["show"] => {
            let conduct = current(&state.db).await.map_err(said)?;
            Ok(match conduct.mode {
                ConductMode::Default => format!("The agents get Polybius's default conduct:\n\n{}", conduct.default.trim_end()),
                ConductMode::Edited => format!("The agents get the heads' own conduct:\n\n{}", conduct.text.trim_end()),
                ConductMode::Off => "The agents get no conduct text.".to_owned(),
            })
        }
        ["reset"] => {
            let before = text(&state.db).await;
            reset(&state.db).await.map_err(said)?;
            tell_if_changed(&state.db, before).await;
            Ok("The agents get Polybius's default conduct again, from each agent's next session.".to_owned())
        }
        ["edit", file] => {
            let text = std::fs::read_to_string(file).map_err(|e| format!("Could not read {file}: {e}"))?;
            if text.trim().is_empty() {
                return Err(format!("{file} is empty: `polybius conduct reset` goes back to the default."));
            }
            let before = self::text(&state.db).await;
            set(&state.db, &EditConduct { mode: Some(ConductMode::Edited), text: Some(text) }).await.map_err(said)?;
            tell_if_changed(&state.db, before).await;
            Ok(format!("The agents get the conduct in {file}, from each agent's next session."))
        }
        _ => Err("Use `polybius conduct show`, `polybius conduct reset` or `polybius conduct edit FILE`.".to_owned()),
    }
}

/// When a piece of work ends: the agent's proposal for the conduct, if it left one that differs from the text given
/// now, goes to the heads as a card where the work was asked (`channel`, in the thread `thread_root`, by `asker`).
pub async fn offer(
    state: &AppState,
    channel: &polybius_protocol::Channel,
    thread_root: Option<polybius_protocol::Id>,
    asker: &polybius_protocol::User,
    agent: &polybius_protocol::User,
) {
    let max = MAX_CONDUCT * 4;
    let taken = match crate::work::take_proposal_of(state, FILE, max).await {
        Ok(Some(taken)) => taken,
        Ok(None) => return,
        Err(problem) => {
            tracing::warn!("The agent's proposal for the conduct could not be taken: {problem}");
            return;
        }
    };
    let content = match String::from_utf8(taken) {
        Ok(text) if text.chars().count() > MAX_CONDUCT => {
            Err(words("it is longer than {max} characters").with("max", MAX_CONDUCT))
        }
        Ok(text) if text.trim().is_empty() => Err(words("it is empty")),
        Ok(text) => Ok(text),
        Err(_) => Err(words("it is not text (UTF-8)")),
    };
    let content = match content {
        Ok(content) => content,
        Err(why) => {
            let body = words("{agent} proposed a new conduct for the agents, but {why}, so it was not put to the heads.")
                .with("agent", &agent.display_name)
                .with("why", why);
            crate::ended::notice(state, channel, agent, thread_root, &body.into()).await;
            return;
        }
    };
    let base = text(&state.db).await;
    if base.as_deref() == Some(content.as_str()) {
        return;
    }
    let diff = crate::instructions::diff(base.as_deref().unwrap_or_default(), &content);
    let place = crate::approvals::Place { channel: channel.clone(), thread_root, asker: asker.clone(), agent: agent.clone() };
    match crate::approvals::propose_conduct(state, &place, &diff, base.as_deref(), &content).await {
        Ok(id) => tracing::info!("The agent proposed a new conduct (request {id})"),
        Err(e) => tracing::error!("The agent's proposal for the conduct could not be posted: {e}"),
    }
}

/// What came of an approved proposal (`base`: the text given when it was proposed, `content`: the proposal): given now
/// as it was proposed (`Some(false)`), merged with what changed since (`Some(true)`), or clashing with it (`None`:
/// nothing changes).
pub async fn apply(db: &Db, base: Option<&str>, content: &str) -> ApiResult<Option<bool>> {
    let now = text(db).await;
    let (merged, text) = if now.as_deref() == base {
        (false, content.to_owned())
    } else {
        match crate::instructions::merge(base.unwrap_or_default(), now.as_deref().unwrap_or_default(), content) {
            Some(text) => (true, text),
            None => return Ok(None),
        }
    };
    let before = now;
    set(db, &EditConduct { mode: Some(ConductMode::Edited), text: Some(text) }).await?;
    tell_if_changed(db, before).await;
    Ok(Some(merged))
}

#[cfg(test)]
mod tests {
    use axum::extract::State;

    use super::*;

    #[test]
    fn the_default_is_neutral_and_says_how_agents_speak() {
        assert!(DEFAULT.starts_with("# How you work here"));
        assert!(DEFAULT.contains("**Never write regular chat messages.**"));
        assert!(DEFAULT.contains("`draft`, `send`") && DEFAULT.contains("(`post`)"));
        assert!(DEFAULT.contains("**Answer at once.**"));
        assert!(DEFAULT.contains("**Times in the reader's own time.**") && DEFAULT.contains("`time` tool"));
        assert!(!DEFAULT.contains("never a swarm"));
        // No team's or company's own names: none of the repository's internal words (see `internal_words`), and in any
        // copy, no address or link.
        let lower = DEFAULT.to_lowercase();
        for word in crate::internal_words::words() {
            assert!(!crate::internal_words::holds(&lower, &word), "{word}");
        }
        assert!(!DEFAULT.contains("://"));
        assert!(DEFAULT.split_whitespace().all(|w| w.rsplit_once('@').is_none_or(|(_, domain)| !domain.contains('.'))));
    }

    #[test]
    fn it_comes_first_under_its_heading() {
        let rest = "You are Claude.\n\nYour workspace tools…";
        let both = first(Some("Be kind.\n"), rest);
        assert!(both.starts_with("# Agents' conduct\n\n"), "{both}");
        let (conduct, after) = both.split_once("# This workspace and this piece of work\n\n").unwrap();
        assert!(conduct.contains("Be kind."));
        assert_eq!(after, rest, "what Polybius tells it comes after, whole");
        assert_eq!(first(None, rest), rest);
    }

    #[tokio::test]
    async fn heads_use_edit_reset_or_turn_it_off() {
        let (state, data, users) = crate::agent_tools::tests::workspace("conduct").await;
        let (ada, bo) = (&users[0], &users[1]);
        let as_ = async |u: &polybius_protocol::User| crate::access::tests::as_access(&state, u).await;
        // A member who is no head cannot see or change it.
        let refused = view(State(state.clone()), as_(bo).await).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let refused = edit(State(state.clone()), as_(bo).await, Json(EditConduct::default())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        // The default to begin with: agents get it.
        let Json(shown) = view(State(state.clone()), as_(ada).await).await.unwrap();
        assert_eq!((shown.mode, shown.text.as_str(), shown.default.as_str()), (ConductMode::Default, DEFAULT, DEFAULT));
        assert_eq!(text(&state.db).await.as_deref(), Some(DEFAULT));
        // Written, it is used.
        let form = EditConduct { mode: None, text: Some("Be brief.".into()) };
        let Json(edited) = edit(State(state.clone()), as_(ada).await, Json(form)).await.unwrap();
        assert_eq!((edited.mode, edited.text.as_str()), (ConductMode::Edited, "Be brief."));
        assert_eq!(text(&state.db).await.as_deref(), Some("Be brief."));
        // Back to the default, the text is kept for later; off, there is none.
        let back = EditConduct { mode: Some(ConductMode::Default), text: None };
        let Json(back) = edit(State(state.clone()), as_(ada).await, Json(back)).await.unwrap();
        assert_eq!((back.mode, back.text.as_str()), (ConductMode::Default, "Be brief."));
        assert_eq!(text(&state.db).await.as_deref(), Some(DEFAULT));
        let off = EditConduct { mode: Some(ConductMode::Off), text: None };
        let Json(_) = edit(State(state.clone()), as_(ada).await, Json(off)).await.unwrap();
        assert_eq!(text(&state.db).await, None);
        // Too long, refused.
        let long = EditConduct { mode: None, text: Some("a".repeat(MAX_CONDUCT + 1)) };
        assert!(matches!(edit(State(state.clone()), as_(ada).await, Json(long)).await, Err(ApiError::BadRequest(_))));
        // Reset: the default again, the heads' text forgotten.
        let Json(reset) = reset_to_default(State(state.clone()), as_(ada).await).await.unwrap();
        assert_eq!((reset.mode, reset.text.as_str()), (ConductMode::Default, DEFAULT));
        assert_eq!(crate::db::setting(&state.db, TEXT).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_command_line_shows_edits_and_resets() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-cli").await;
        assert!(command(&state, &["show"]).await.unwrap().starts_with("The agents get Polybius's default conduct:"));
        let file = data.join("conduct.md");
        std::fs::write(&file, "Answer in French.\n").unwrap();
        let path = file.to_string_lossy().into_owned();
        command(&state, &["edit", &path]).await.unwrap();
        assert_eq!(text(&state.db).await.as_deref(), Some("Answer in French.\n"));
        assert!(command(&state, &["show"]).await.unwrap().ends_with("Answer in French."));
        std::fs::write(&file, "  \n").unwrap();
        assert!(command(&state, &["edit", &path]).await.is_err(), "an empty file changes nothing");
        assert!(command(&state, &["edit", "/nowhere/conduct.md"]).await.is_err());
        command(&state, &["reset"]).await.unwrap();
        assert_eq!(text(&state.db).await.as_deref(), Some(DEFAULT));
        assert!(command(&state, &["unknown"]).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
