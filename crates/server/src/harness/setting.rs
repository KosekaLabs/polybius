//! Each agent's harness, as the heads choose it (Settings, Agent): the harness it works through (Claude Code, with a
//! subscription, signed in with its own Claude account; Polybius's own, with a model of an API through the agent's own
//! provider, see `native` and `providers::own`; Codex or Antigravity, signed in with its own ChatGPT or Google account, see
//! `bridge`), the model and what is known of it, and the effort (no permission mode: every agent works unrestricted in its
//! container; one kept from before is left aside). Kept for each agent in the workspace's settings (`agent_harness_<id>`, as
//! JSON); until a head chooses, the defaults. A setting kept from before names a harness Polybius no longer has (OpenCode): it
//! reads as the default.

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};

use super::Kind;

/// An agent's harness and how it runs, as kept. Each field empty or missing means the default: Claude Code, the model
/// and effort the server's configuration names (else the harness's own).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What is known of the model, through Polybius's harness (as its provider listed it when it was chosen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<ModelFacts>,
    /// The provider it named before each provider was one agent's own (its id, as `provider`): kept through every
    /// change until `providers::settle` gives the agent its own from it, then cleared (see `settled`). Nothing else
    /// reads it.
    #[serde(default, rename = "provider", skip_serializing_if = "Option::is_none")]
    pub provider_before: Option<String>,
}

/// What is known of a model of an API, as its provider lists it: the API it speaks (`openai`, `anthropic`, `responses`,
/// `gemini`; none: its provider's), where (a provider whose models are at several addresses, OpenCode Zen's), its
/// window, the most it reads when its provider says it apart (`input`, OpenAI's models') and the most it writes at
/// once (in tokens), whether it reads pictures, the efforts it offers, how it thinks (an Anthropic model: `adaptive`,
/// `budget`; one of OpenAI's Responses: `summarized`; a Gemini model: `level`, `budget`), the field its thoughts are
/// given back in (an OpenAI-compatible model's, `reasoning_content`), and which reading of the catalogs this is (`read`:
/// facts kept by an older one are read again, see `FACTS`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<crate::providers::Api>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub images: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    #[serde(default)]
    pub read: u32,
}

/// Which reading of the providers' catalogs the facts kept now come from: raised when Polybius reads more of them, so
/// the facts of a model chosen before are read again before its agent's next request (see `harness::native::target`).
pub const FACTS: u32 = 2;

impl Choice {
    /// The harness it names: Claude Code unless it names another Polybius knows.
    pub fn kind(&self) -> Kind {
        self.harness.as_deref().and_then(Kind::of).unwrap_or(Kind::ClaudeCode)
    }

    /// Itself, each field trimmed and empty ones left out (the default). One kept for a harness Polybius no longer has
    /// (OpenCode) is the default but for the provider it named before (until settled): its model and effort were that
    /// harness's.
    fn tidy(self) -> Self {
        let tidy = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let provider_before = tidy(self.provider_before);
        if tidy(self.harness.clone()).is_some_and(|h| Kind::of(&h).is_none()) {
            return Choice { provider_before, ..Choice::default() };
        }
        Choice {
            harness: tidy(self.harness),
            model: tidy(self.model),
            effort: tidy(self.effort),
            facts: self.facts,
            provider_before,
        }
    }
}

fn key(agent: Id) -> String {
    format!("agent_harness_{agent}")
}

/// The agent `agent`'s harness and how it runs (the defaults, until its own are kept, or if it has no account yet). One
/// that cannot be read is said in the server's log, and reads as the defaults (see `read` for its error).
pub async fn of(db: &crate::db::Db, agent: Option<Id>) -> Choice {
    let Some(agent) = agent else { return Choice::default() };
    read(db, agent).await.unwrap_or_else(|e| {
        tracing::error!("Agent {agent}'s harness setting could not be read, so it has the defaults: {e:?}");
        Choice::default()
    })
}

/// The agent `agent`'s harness and how it runs (the defaults, until its own are kept), or why it could not be read.
pub async fn read(db: &crate::db::Db, agent: Id) -> crate::error::ApiResult<Choice> {
    let Some(json) = crate::db::setting(db, &key(agent)).await? else { return Ok(Choice::default()) };
    let kept = serde_json::from_str::<Choice>(&json).map_err(|e| {
        tracing::error!("Agent {agent}'s harness setting is not one Polybius can read ({e})");
        crate::error::ApiError::Internal
    })?;
    Ok(kept.tidy())
}

/// The provider the agent `agent`'s setting named, before each provider was one agent's own (see `providers::settle`):
/// its id, whatever harness it named (one Polybius no longer has, OpenCode, too: the provider, its key with it, stays the
/// agent's, for when it works through an API again), until it is settled. Its error if it could not be read.
pub async fn provider_named_before(db: &crate::db::Db, agent: Id) -> crate::error::ApiResult<Option<Id>> {
    // (Named by its number by the versions before providers had identifiers.)
    let named = read(db, agent).await?.provider_before.and_then(|p| polybius_protocol::Named::parse(&p));
    Ok(named.map(|named| named.id(polybius_protocol::Kind::Provider)))
}

/// The agent `agent` was given its own provider from the one its setting named before (or none could be): its setting
/// names it no more.
pub async fn settled(db: &crate::db::Db, agent: Id) -> crate::error::ApiResult<()> {
    let mut choice = read(db, agent).await?;
    if choice.provider_before.take().is_some() {
        keep(db, agent, choice).await?;
    }
    Ok(())
}

/// As the server starts: each agent's setting kept for a harness Polybius no longer has (OpenCode), kept anew as the
/// default (see `Choice::tidy`: the provider it named before stays, for `providers::settle`, whether or not it ran).
pub async fn migrate(db: &crate::db::Db) {
    let agents = crate::auth::all_users(db).await.unwrap_or_default();
    for agent in agents.iter().filter(|u| u.is_agent) {
        let Ok(Some(json)) = crate::db::setting(db, &key(agent.id)).await else { continue };
        let Ok(kept) = serde_json::from_str::<Choice>(&json) else { continue };
        let gone = kept.harness.as_deref().map(str::trim).is_some_and(|h| !h.is_empty() && Kind::of(h).is_none());
        if gone {
            let was = kept.harness.clone().unwrap_or_default();
            tracing::info!("{}'s harness ({was}) is no more: it is set to the default", agent.username);
            if let Err(e) = keep(db, agent.id, kept.tidy()).await {
                tracing::warn!("{}'s harness could not be set to the default: {e:?}", agent.username);
            }
        }
    }
}

/// The account of the agent with the handle `username`, if it has joined the workspace.
pub async fn agent_id(db: &crate::db::Db, username: &str) -> Option<Id> {
    let found = crate::auth::user_where(db, "username = ?1 AND is_agent = 1", username).await.ok().flatten();
    found.map(|user| user.id)
}

/// The harness and how it runs of the agent with the handle `username`.
pub async fn of_agent(db: &crate::db::Db, username: &str) -> Choice {
    of(db, agent_id(db, username).await).await
}

/// Keeps the agent `agent`'s harness and how it runs.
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
    let mut choice = read(db, agent).await?;
    change(&mut choice);
    keep(db, agent, choice).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Api;

    #[tokio::test]
    async fn an_agent_has_the_defaults_until_it_has_its_own() {
        let (state, data, users) = crate::agent_tools::tests::workspace("harness-setting").await;
        let db = &state.db;
        let claude = &users[3];
        assert!(claude.is_agent);
        // Nothing kept: the defaults.
        assert_eq!(of(db, Some(claude.id)).await, Choice::default());
        assert_eq!(of(db, Some(claude.id)).await.kind(), Kind::ClaudeCode);
        assert_eq!(of_agent(db, "claude").await, Choice::default());
        // An agent with no account yet, too.
        assert_eq!(of(db, None).await, Choice::default());
        // Its own, as kept (each field trimmed).
        let chosen = Choice {
            model: Some("claude-fable-5-2".into()),
            effort: Some(" high ".into()),
            ..Choice::default()
        };
        keep(db, claude.id, chosen.clone()).await.unwrap();
        let kept = Choice { effort: Some("high".into()), ..chosen };
        assert_eq!(of(db, Some(claude.id)).await, kept);
        // A change keeps the rest as it was.
        change(db, "claude", |choice| choice.model = Some("claude-opus-5-5".into())).await.unwrap();
        let own = of(db, Some(claude.id)).await;
        assert_eq!(own, Choice { model: Some("claude-opus-5-5".into()), ..kept.clone() });
        let kept = crate::db::setting(db, &key(claude.id)).await.unwrap().unwrap();
        assert_eq!(kept, r#"{"model":"claude-opus-5-5","effort":"high"}"#);
        // A permission mode kept from before agents worked unrestricted is left aside, and dropped at the next change.
        let before = r#"{"model":"claude-opus-5-5","effort":"high","permissions":"plan"}"#;
        crate::db::set_setting(db, &key(claude.id), Some(before)).await.unwrap();
        assert_eq!(of(db, Some(claude.id)).await, own);
        // Back to a default: empty.
        change(db, "claude", |choice| choice.effort = Some(" ".into())).await.unwrap();
        assert_eq!(of(db, Some(claude.id)).await.effort, None);
        // A person is no agent; a harness Polybius does not know is Claude Code.
        assert!(change(db, "ada", |_| {}).await.is_err());
        let odd = Choice { harness: Some("gemini".into()), ..Choice::default() };
        assert_eq!(odd.kind(), Kind::ClaudeCode);
        // One kept for OpenCode is the default as it is read, and kept so as the server starts.
        let opencode = r#"{"harness":"opencode","provider":"4","model":"qwen3:8b","permissions":"plan"}"#;
        crate::db::set_setting(db, &key(claude.id), Some(opencode)).await.unwrap();
        let read = of(db, Some(claude.id)).await;
        assert_eq!(read, Choice { provider_before: Some("4".into()), ..Choice::default() });
        migrate(db).await;
        let kept = crate::db::setting(db, &key(claude.id)).await.unwrap().unwrap();
        assert_eq!(kept, r#"{"provider":"4"}"#, "the provider it named stays until settled");
        // A change keeps it too; once settled, it is named no more.
        change(db, "claude", |choice| choice.effort = Some("low".into())).await.unwrap();
        assert_eq!(provider_named_before(db, claude.id).await.unwrap(), Some(crate::ids::provider(4)));
        settled(db, claude.id).await.unwrap();
        assert_eq!(provider_named_before(db, claude.id).await.unwrap(), None);
        let kept = crate::db::setting(db, &key(claude.id)).await.unwrap().unwrap();
        assert_eq!(kept, r#"{"effort":"low"}"#);
        // Polybius's own, with what is known of its model.
        let api = Choice {
            harness: Some("polybius".into()),
            model: Some("kimi-k3.1-pro".into()),
            facts: Some(ModelFacts { api: Some(Api::OpenAi), window: Some(1_048_576), ..ModelFacts::default() }),
            ..Choice::default()
        };
        keep(db, claude.id, api.clone()).await.unwrap();
        assert_eq!(of(db, Some(claude.id)).await, api);
        assert_eq!(api.kind(), Kind::Polybius);
        // Facts keep each API by the name they always kept it by.
        let names = [(Api::OpenAi, "openai"), (Api::Anthropic, "anthropic"), (Api::Responses, "responses"), (Api::Gemini, "gemini")];
        for (api, name) in names {
            let kept = format!(r#"{{"api":"{name}","read":2}}"#);
            let facts = serde_json::from_str::<ModelFacts>(&kept).unwrap();
            assert_eq!(facts.api, Some(api));
            assert_eq!(serde_json::to_string(&facts).unwrap(), kept);
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
