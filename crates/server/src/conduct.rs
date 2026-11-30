//! Rules of behaviour for agents are each workspace's own, in its `AGENTS.md` (the workspace's instructions, which its
//! heads approve: see `instructions`). Polybius tells its agents only how Polybius works (see `manual`), never how to
//! behave.
//!
//! Polybius once gave every agent an "agents' conduct" first, a text the heads set apart from `AGENTS.md` (Polybius's
//! default, their own, or none), kept in each workspace's settings (`agent_conduct`: `edited`, `off`, or none for the
//! default; `agent_conduct_text`: the heads' own), and once in the installation's. It is gone: as the server starts,
//! `into_instructions` puts the text each workspace gave at the head of its `AGENTS.md`, once, unless that file holds it
//! already, then forgets the settings. A new workspace's `AGENTS.md` begins as Polybius's default rules
//! (`conduct/default.md`), which its heads change as they like (`seed`).

use crate::{db::Db, error::ApiResult, layout::Layout};

/// Polybius's default rules for agents: a new workspace's `AGENTS.md`, and what a workspace that gave the default
/// conduct finds at the head of its own.
pub const DEFAULT: &str = include_str!("conduct/default.md");

/// Which text was given (`edited`, `off`; none: the default).
const MODE: &str = "agent_conduct";
/// The heads' own text.
const TEXT: &str = "agent_conduct_text";

/// The text a workspace's (or the installation's) settings gave its agents, if any: `None` when nothing was ever set
/// there; `Some(None)` when it gave none (off, or empty).
async fn given(db: &Db) -> ApiResult<Option<Option<String>>> {
    let mode = crate::db::setting(db, MODE).await?;
    let text = crate::db::setting(db, TEXT).await?;
    Ok(match (mode.as_deref(), text) {
        (None, None) => None,
        (Some("off"), _) => Some(None),
        (Some("edited"), Some(text)) => Some(Some(text).filter(|t| !t.trim().is_empty())),
        _ => Some(Some(DEFAULT.to_owned())),
    })
}

/// `conduct` at the head of the instructions `now` (none: there is no file), unless they hold it already.
fn with_conduct(now: Option<&str>, conduct: &str) -> Option<String> {
    let conduct = conduct.trim();
    match now {
        Some(now) if now.contains(conduct) => None,
        Some(now) if now.trim().is_empty() => Some(format!("{conduct}\n")),
        Some(now) => Some(format!("{conduct}\n\n{}", now.trim_start())),
        None => Some(format!("{conduct}\n")),
    }
}

/// Puts the conduct `db`'s settings gave (the installation's `fallback` when the workspace's own never set one) at the
/// head of the workspace's `AGENTS.md`, unless it holds it already, then forgets the settings. A workspace whose
/// settings never said anything gave the default.
async fn move_one(db: &Db, layout: &Layout, fallback: Option<Option<String>>) -> ApiResult<()> {
    let own = given(db).await?;
    // (Done already: nothing left to move.)
    if own.is_none() && crate::db::setting(db, MOVED).await?.is_some() {
        return Ok(());
    }
    let conduct = own.or(fallback).unwrap_or_else(|| Some(DEFAULT.to_owned()));
    if let Some(conduct) = conduct {
        let now = crate::instructions::current(layout).map_err(|e| {
            tracing::error!("The workspace's instructions could not be read to take in the agents' conduct: {e}");
            crate::error::ApiError::Internal
        })?;
        if let Some(new) = with_conduct(now.as_deref(), &conduct) {
            crate::instructions::write(layout, now.as_deref(), &new, crate::db::now()).map_err(|e| {
                tracing::error!("The agents' conduct could not be put into the workspace's instructions: {e:?}");
                crate::error::ApiError::Internal
            })?;
            tracing::info!("The agents' conduct is now at the head of the workspace's {}", crate::work::INSTRUCTIONS);
        }
    }
    crate::db::set_setting(db, MODE, None).await?;
    crate::db::set_setting(db, TEXT, None).await?;
    crate::db::set_setting(db, MOVED, Some("1")).await?;
    Ok(())
}

/// That a workspace's conduct was moved into its instructions (so a later start does not move the default in again).
const MOVED: &str = "agent_conduct_moved";

/// As the server starts: each workspace's agents' conduct, once kept apart, goes at the head of its `AGENTS.md`, once
/// (see the module's words). Nothing to do once done.
pub async fn into_instructions(install: &crate::workspaces::Installation) -> ApiResult<()> {
    let fallback = given(&install.accounts).await?;
    for state in install.all() {
        move_one(&state.db, &state.layout, fallback.clone()).await?;
    }
    crate::db::set_setting(&install.accounts, MODE, None).await?;
    crate::db::set_setting(&install.accounts, TEXT, None).await?;
    Ok(())
}

/// A new workspace's `AGENTS.md`: Polybius's default rules for agents, unless it has one already. (Its conduct is in it
/// then: nothing to move later.)
pub async fn seed(db: &Db, layout: &Layout) -> ApiResult<()> {
    let now = crate::instructions::current(layout).map_err(|_| crate::error::ApiError::Internal)?;
    if now.is_none() {
        crate::instructions::write(layout, None, DEFAULT, crate::db::now()).map_err(|e| {
            tracing::error!("A new workspace's instructions could not be written: {e:?}");
            crate::error::ApiError::Internal
        })?;
    }
    crate::db::set_setting(db, MOVED, Some("1")).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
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
    fn the_conduct_goes_at_the_head_of_the_instructions_once() {
        assert_eq!(with_conduct(None, "Be kind.\n").as_deref(), Some("Be kind.\n"));
        assert_eq!(with_conduct(Some(""), "Be kind.").as_deref(), Some("Be kind.\n"));
        assert_eq!(with_conduct(Some("# Ours\n"), "Be kind.").as_deref(), Some("Be kind.\n\n# Ours\n"));
        assert_eq!(with_conduct(Some("# Ours\n\nBe kind.\n"), "Be kind."), None, "held already");
    }

    #[tokio::test]
    async fn each_workspace_takes_its_conduct_into_its_instructions_once() {
        let (state, data, _) = crate::agent_tools::tests::workspace("conduct-moved").await;
        let read = || crate::instructions::current(&state.layout).unwrap();
        // The heads' own text, given: at the head of the instructions there are.
        std::fs::write(state.layout.instructions(), "# Our rules\n").unwrap();
        crate::db::set_setting(&state.db, MODE, Some("edited")).await.unwrap();
        crate::db::set_setting(&state.db, TEXT, Some("Sing your answers.")).await.unwrap();
        into_instructions(&state.install()).await.unwrap();
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        assert_eq!(crate::db::setting(&state.db, TEXT).await.unwrap(), None);
        // Once: a later start changes nothing (not even the default, though the settings say nothing now).
        into_instructions(&state.install()).await.unwrap();
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        // Off: nothing moved.
        crate::db::set_setting(&state.db, crate::conduct::MOVED, None).await.unwrap();
        crate::db::set_setting(&state.db, MODE, Some("off")).await.unwrap();
        into_instructions(&state.install()).await.unwrap();
        assert_eq!(read().as_deref(), Some("Sing your answers.\n\n# Our rules\n"));
        // The default, never set: the default rules, at the head.
        crate::db::set_setting(&state.db, crate::conduct::MOVED, None).await.unwrap();
        into_instructions(&state.install()).await.unwrap();
        assert!(read().unwrap().starts_with("# How you work here"), "{:?}", read());
        assert!(read().unwrap().ends_with("Sing your answers.\n\n# Our rules\n"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
