//! Each agent's harness, as the heads choose it (Settings, Agent): the harness it works through, its model's provider
//! (none: the harness's own sign-in, the Claude account Claude Code is signed in with), the model, the effort, and what
//! it may do on its own (its permission mode). Kept for each agent in the workspace's settings (`agent_harness_<id>`,
//! as JSON). Until a head changes one, the workspace's settings from before, for its one agent (`agent_model`,
//! `agent_effort`, `agent_permissions`), are its values: nothing changes for an agent set up before. Only Claude Code
//! can be chosen yet; OpenCode is coming (see `opencode`).

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};

use super::Kind;

/// An agent's harness and how it runs, as kept. Each field empty or missing means the default: Claude Code, its own
/// sign-in, the model and effort the server's configuration names (else the harness's own), and the default permission
/// mode (`agents::DEFAULT_PERMISSIONS`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
}

impl Choice {
    /// The harness it names: Claude Code unless it names another Polybius knows.
    pub fn kind(&self) -> Kind {
        self.harness.as_deref().and_then(Kind::of).unwrap_or(Kind::ClaudeCode)
    }

    /// Itself, each field trimmed and empty ones left out (the default).
    fn tidy(self) -> Self {
        let tidy = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        Choice {
            harness: tidy(self.harness),
            provider: tidy(self.provider),
            model: tidy(self.model),
            effort: tidy(self.effort),
            permissions: tidy(self.permissions),
        }
    }
}

fn key(agent: Id) -> String {
    format!("agent_harness_{agent}")
}

/// The settings from before, for the workspace's one agent: its values until its own are kept.
async fn before(db: &crate::db::Db) -> Choice {
    let setting = |key: &'static str| async move { crate::db::setting(db, key).await.ok().flatten() };
    Choice {
        harness: None,
        provider: None,
        model: setting("agent_model").await,
        effort: setting("agent_effort").await,
        permissions: setting("agent_permissions").await,
    }
    .tidy()
}

/// The agent `agent`'s harness and how it runs (the settings from before, until its own are kept; those if it has no
/// account yet).
pub async fn of(db: &crate::db::Db, agent: Option<Id>) -> Choice {
    let kept = match agent {
        Some(agent) => crate::db::setting(db, &key(agent)).await.ok().flatten(),
        None => None,
    };
    match kept.and_then(|json| serde_json::from_str::<Choice>(&json).ok()) {
        Some(choice) => choice.tidy(),
        None => before(db).await,
    }
}

/// The account of the agent with the handle `username`, if it has joined the workspace.
pub async fn agent_id(db: &crate::db::Db, username: &str) -> Option<Id> {
    let found = crate::auth::user_where(db, "username = ?1 AND is_agent = 1", username).await.ok().flatten();
    found.map(|(user, _)| user.id)
}

/// The harness and how it runs of the agent with the handle `username`.
pub async fn of_agent(db: &crate::db::Db, username: &str) -> Choice {
    of(db, agent_id(db, username).await).await
}

/// Keeps the agent `agent`'s harness and how it runs (from then on, the settings from before no longer count for it).
pub async fn keep(db: &crate::db::Db, agent: Id, choice: Choice) -> crate::error::ApiResult<()> {
    let json = serde_json::to_string(&choice.tidy()).map_err(|_| crate::error::ApiError::Internal)?;
    crate::db::set_setting(db, &key(agent), Some(&json)).await
}

/// Changes the agent with the handle `username`'s harness and how it runs, as `change` does to what it is now (refused
/// if it has no account yet).
pub async fn change(db: &crate::db::Db, username: &str, change: impl FnOnce(&mut Choice)) -> crate::error::ApiResult<()> {
    let Some(agent) = agent_id(db, username).await else {
        return Err(crate::error::ApiError::NotFound("The agent has not joined the workspace yet.".into()));
    };
    let mut choice = of(db, Some(agent)).await;
    change(&mut choice);
    keep(db, agent, choice).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_agent_keeps_the_settings_from_before_until_it_has_its_own() {
        let (state, data, users) = crate::agent_tools::tests::workspace("harness-setting").await;
        let db = &state.db;
        let claude = &users[3];
        assert!(claude.is_agent);
        // Nothing kept: the defaults.
        assert_eq!(of(db, Some(claude.id)).await, Choice::default());
        assert_eq!(of(db, Some(claude.id)).await.kind(), Kind::ClaudeCode);
        // The workspace's settings from before are its values.
        crate::db::set_setting(db, "agent_model", Some("claude-fable-5-2")).await.unwrap();
        crate::db::set_setting(db, "agent_effort", Some(" high ")).await.unwrap();
        crate::db::set_setting(db, "agent_permissions", Some("auto")).await.unwrap();
        crate::db::set_setting(db, "agent_approvals", Some("heads")).await.unwrap();
        let before = Choice {
            model: Some("claude-fable-5-2".into()),
            effort: Some("high".into()),
            permissions: Some("auto".into()),
            ..Choice::default()
        };
        assert_eq!(of(db, Some(claude.id)).await, before);
        assert_eq!(of_agent(db, "claude").await, before);
        // An agent with no account yet, too.
        assert_eq!(of(db, None).await, before);
        // A change keeps its own, from what it was: the settings from before no longer count for it.
        change(db, "claude", |choice| choice.model = Some("claude-opus-5-5".into())).await.unwrap();
        crate::db::set_setting(db, "agent_effort", Some("low")).await.unwrap();
        let own = of(db, Some(claude.id)).await;
        assert_eq!(own, Choice { model: Some("claude-opus-5-5".into()), ..before.clone() });
        let kept = crate::db::setting(db, &key(claude.id)).await.unwrap().unwrap();
        assert_eq!(kept, r#"{"model":"claude-opus-5-5","effort":"high","permissions":"auto"}"#);
        // Back to a default: empty.
        change(db, "claude", |choice| choice.effort = Some(" ".into())).await.unwrap();
        assert_eq!(of(db, Some(claude.id)).await.effort, None);
        // A person is no agent; a harness Polybius does not know is Claude Code.
        assert!(change(db, "ada", |_| {}).await.is_err());
        let odd = Choice { harness: Some("codex".into()), ..Choice::default() };
        assert_eq!(odd.kind(), Kind::ClaudeCode);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
