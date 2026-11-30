//! The model providers: where the agents working through Polybius's own harness (see `harness::native`) get their
//! models, through an API (OpenCode Zen, Anthropic, OpenAI, OpenRouter, or any server compatible with OpenAI's) or on
//! the server itself (Ollama, a llama.cpp server). Each agent has its own, made in its setup (`set_own`, see `agents`);
//! the installation keeps them all (`providers` in `accounts.db`, each with its workspace), as their keys' seal is. Each
//! has a kind, a name, an address (the kind's own unless another is given, always with its API's version:
//! `https://api.openai.com/v1`) and an API key, sealed at rest (see `secrets`, for the purpose `provider:<id>`) and never
//! sent back: a browser sees only its last four characters (`key_hint`). The workspace's providers of before, and those
//! an admin shared, made when providers were set up apart, are still read for the suggestions of the message box
//! (`for_suggestions`), and only for them: an agent's own provider is never offered there, nor anyone else's to use.
//!
//! No key enters an agent's container: its harness reaches the provider through Polybius's gateway (see `gateway`),
//! which adds the key, and counts what each agent used (`provider_usage` in `accounts.db`, by day). The models a
//! provider lists are asked of its API (`GET <url>/models`), with its key, from the server, with what each says of
//! itself (`catalog`: OpenCode Zen's say which API each speaks, and where).

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Choice, Id, ProviderModels, User, access::Act};
use serde_json::Value;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now},
    error::{ApiError, ApiResult},
};

/// How a provider's API is spoken: Anthropic's own, or OpenAI's (which the others are compatible with).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Anthropic,
    OpenAi,
}

/// A kind of provider: its id, its name, its address unless another is given, whether it needs a key, and its API.
pub struct Kind {
    pub id: &'static str,
    pub label: &'static str,
    pub url: Option<&'static str>,
    pub needs_key: bool,
    pub style: Style,
}

/// The kinds of providers Polybius knows, OpenCode Zen first (the agents' first provider through an API).
pub const KINDS: [Kind; 7] = [
    Kind {
        id: ZEN,
        label: "OpenCode Zen",
        url: Some("https://opencode.ai/zen/v1"),
        needs_key: true,
        style: Style::OpenAi,
    },
    Kind {
        id: "anthropic",
        label: "Anthropic",
        url: Some("https://api.anthropic.com/v1"),
        needs_key: true,
        style: Style::Anthropic,
    },
    Kind { id: "openai", label: "OpenAI", url: Some("https://api.openai.com/v1"), needs_key: true, style: Style::OpenAi },
    Kind {
        id: "openrouter",
        label: "OpenRouter",
        url: Some("https://openrouter.ai/api/v1"),
        needs_key: true,
        style: Style::OpenAi,
    },
    Kind { id: "openai-compatible", label: "OpenAI-compatible", url: None, needs_key: false, style: Style::OpenAi },
    Kind { id: "ollama", label: "Ollama", url: Some("http://127.0.0.1:11434/v1"), needs_key: false, style: Style::OpenAi },
    Kind {
        id: "llama-cpp",
        label: "llama.cpp server",
        url: Some("http://127.0.0.1:8080/v1"),
        needs_key: false,
        style: Style::OpenAi,
    },
];

/// OpenCode Zen's kind: a catalog of models from many makers, each at the address of the API it speaks (see `catalog`).
pub const ZEN: &str = "opencode-zen";

/// The kind kept as `id`.
pub fn kind(id: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.id == id)
}

/// How long the models' list may take to come.
const LISTING: Duration = Duration::from_secs(10);

/// A provider as kept: its key sealed.
#[derive(Clone, Debug)]
pub struct Stored {
    pub id: Id,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub sealed: Option<String>,
    pub hint: Option<String>,
    pub shared: bool,
}

impl Stored {
    /// Its kind (one Polybius no longer knows reads as OpenAI-compatible).
    pub fn kind(&self) -> &'static Kind {
        kind(&self.kind).unwrap_or_else(|| kind("openai-compatible").unwrap_or(&KINDS[0]))
    }

    /// Its key, opened (none if it has none).
    pub fn key(&self, layout: &crate::layout::Layout) -> Result<Option<String>, String> {
        match &self.sealed {
            Some(sealed) => crate::secrets::open(layout, &purpose(self.id), sealed).map(Some),
            None => Ok(None),
        }
    }
}

/// What a provider's key is sealed for.
fn purpose(id: Id) -> String {
    format!("provider:{id}")
}

/// Every provider the workspace may use (the shared ones, and its own), the shared ones first, then by name.
pub async fn all(state: &AppState) -> ApiResult<Vec<Stored>> {
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT id, name, kind, url, key_sealed, key_hint, workspace_id IS NULL AS shared FROM providers
             WHERE workspace_id IS NULL OR workspace_id = ?1 ORDER BY shared DESC, name, id",
            [state.workspace.id],
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        found.push(Stored {
            id: row.get(0)?,
            name: row.get(1)?,
            kind: row.get(2)?,
            url: row.get(3)?,
            sealed: row.get(4)?,
            hint: row.get(5)?,
            shared: row.get::<i64>(6)? != 0,
        });
    }
    Ok(found)
}

/// The provider `id`, if the workspace may use it.
pub async fn get(state: &AppState, id: Id) -> ApiResult<Option<Stored>> {
    Ok(all(state).await?.into_iter().find(|p| p.id == id))
}

/// The provider a setting names (its id, as text), if the workspace may use it.
pub async fn named(state: &AppState, id: Option<&str>) -> Option<Stored> {
    let id = id?.trim().parse::<Id>().ok()?;
    get(state, id).await.ok().flatten()
}

/// The providers the suggestions of the message box may be written with: the workspace's of before and those shared,
/// never an agent's own (the one its harness's setting names: its key is for its work alone).
pub async fn for_suggestions(state: &AppState) -> Vec<Stored> {
    let agents = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let mut owned = Vec::new();
    for agent in agents.iter().filter(|u| u.is_agent) {
        let choice = crate::harness::setting::of(&state.db, Some(agent.id)).await;
        owned.extend(choice.provider.as_deref().and_then(|p| p.trim().parse::<Id>().ok()));
    }
    all(state).await.unwrap_or_default().into_iter().filter(|p| !owned.contains(&p.id)).collect()
}

/// The provider a setting of the suggestions names (its id, as text), if they may be written with it (see
/// `for_suggestions`).
pub async fn for_suggestions_named(state: &AppState, id: Option<&str>) -> Option<Stored> {
    let id = id?.trim().parse::<Id>().ok()?;
    for_suggestions(state).await.into_iter().find(|p| p.id == id)
}

/// The providers the suggestions may be written with, as choices.
pub async fn choices(state: &AppState) -> Vec<Choice> {
    for_suggestions(state).await.into_iter().map(|p| Choice { id: p.id.to_string(), label: p.name }).collect()
}

/// A provider's address, tidied: `http` or `https`, no spaces, without its last slash.
fn address(url: &str) -> ApiResult<String> {
    let url = url.trim().trim_end_matches('/');
    let fine = (url.starts_with("http://") || url.starts_with("https://"))
        && url.len() <= 500
        && url.len() > "https://".len()
        && !url.chars().any(|c| c.is_whitespace() || c.is_control());
    if !fine {
        return Err(ApiError::BadRequest("The address is a web address, starting with http:// or https://.".into()));
    }
    Ok(url.to_owned())
}

/// An API key, tidied (none for an empty one).
fn key(key: Option<&str>) -> ApiResult<Option<String>> {
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else { return Ok(None) };
    if key.len() > 1000 || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ApiError::BadRequest("The API key has spaces or is too long: paste it again.".into()));
    }
    Ok(Some(key.to_owned()))
}

/// Keeps a provider's key, sealed (none: it has none any more).
async fn set_key(state: &AppState, id: Id, key: Option<&str>) -> ApiResult<()> {
    let (sealed, hint) = match key {
        Some(key) => {
            let sealed = crate::secrets::seal(&state.layout, &purpose(id), key).map_err(|e| {
                tracing::error!("A provider's key could not be sealed: {e}");
                ApiError::Internal
            })?;
            (Some(sealed), Some(crate::secrets::hint(key)))
        }
        None => (None, None),
    };
    let conn = state.accounts.conn().await;
    conn.execute(
        "UPDATE providers SET key_sealed = ?1, key_hint = ?2, updated_at = ?3 WHERE id = ?4",
        (sealed, hint, now(), id),
    )
    .await?;
    Ok(())
}

/// `GET /api/providers/{id}/models` (heads, for the suggestions): the models a provider they may be written with
/// lists, asked of its API with its key.
pub async fn models(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<ProviderModels>> {
    crate::access::require_of(&state.db, &me, Act::SetSuggestions).await?;
    let provider = for_suggestions(&state)
        .await
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::NotFound("There is no such provider.".into()))?;
    let key = provider.key(&state.layout).map_err(|e| {
        tracing::error!("Provider {id}'s key could not be opened: {e}");
        ApiError::Internal
    })?;
    Ok(Json(match listed(provider.kind().style, &provider.url, key.as_deref()).await {
        Ok(models) => ProviderModels { models, problem: None },
        Err(problem) => ProviderModels { models: Vec::new(), problem: Some(problem) },
    }))
}

/// The headers that carry a provider's key, in its API's way.
pub fn authorization(style: Style, key: &str) -> [(&'static str, String); 1] {
    match style {
        Style::Anthropic => [("x-api-key", key.to_owned())],
        Style::OpenAi => [("authorization", format!("Bearer {key}"))],
    }
}

/// The version of Anthropic's API its requests name, unless the harness names one.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The models a provider's API lists (`GET <url>/models`: `{"data": [{"id": …}]}` for both APIs), sorted.
pub async fn listed(style: Style, url: &str, key: Option<&str>) -> Result<Vec<Choice>, String> {
    let models = catalog("", style, url, key).await?;
    Ok(models.into_iter().map(|m| Choice { id: m.id, label: m.label }).collect())
}

/// A model a provider lists, with what it says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub label: String,
    pub facts: crate::harness::setting::ModelFacts,
}

/// The models a provider of the kind `kind` lists at `url` (its `GET <url>/models`, with its key), sorted, each with
/// what its answer says of it: OpenCode Zen's the API each speaks and where (only those Polybius's harness speaks:
/// OpenAI's chat completions, Anthropic's messages), their window, the most they write, whether they read pictures and
/// their efforts; Anthropic's their window and the most they write; OpenRouter's their window and whether they read
/// pictures.
pub async fn catalog(kind: &str, style: Style, url: &str, key: Option<&str>) -> Result<Vec<Listed>, String> {
    let client = reqwest::Client::builder().timeout(LISTING).build().map_err(|e| e.to_string())?;
    // (Anthropic's list comes by pages, of 20 unless asked for more.)
    let all = if style == Style::Anthropic { "?limit=1000" } else { "" };
    let mut request = client.get(format!("{url}/models{all}"));
    if let Some(key) = key {
        for (name, value) in authorization(style, key) {
            request = request.header(name, value);
        }
    }
    if style == Style::Anthropic {
        request = request.header("anthropic-version", ANTHROPIC_VERSION);
    }
    let answer = request.send().await.map_err(|e| format!("it could not be reached ({})", short_error(e)))?;
    let status = answer.status();
    if !status.is_success() {
        return Err(format!("it answered {status}"));
    }
    let body: Value = answer.json().await.map_err(|_| "its answer was not a list of models".to_owned())?;
    let mut models: Vec<Listed> = body["data"]
        .as_array()
        .or_else(|| body["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| listed_model(kind, style, m))
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// One model of a provider's list, with what it says of it (none for one Polybius's harness cannot speak with).
fn listed_model(kind: &str, style: Style, m: &Value) -> Option<Listed> {
    let id = m["id"].as_str().or_else(|| m["name"].as_str())?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let label = m["display_name"].as_str().or_else(|| m["name"].as_str()).unwrap_or(&id).trim().to_owned();
    let count = |v: &Value| v.as_u64().filter(|n| *n > 0);
    let words = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() };
    let mut facts = crate::harness::setting::ModelFacts { read: crate::harness::setting::FACTS, ..Default::default() };
    match (kind, style) {
        (ZEN, _) => {
            // (Its own API, where it is: the one it recommends if Polybius speaks it, else either it speaks.)
            let apis = &m["api"];
            let spoken = |api: &str| match api {
                "chat-completions" => Some("openai"),
                "messages" => Some("anthropic"),
                _ => None,
            };
            let recommended = m["recommended_api"].as_str().filter(|a| spoken(a).is_some() && apis[*a].is_object());
            let api = recommended.or_else(|| ["chat-completions", "messages"].into_iter().find(|a| apis[*a].is_object()))?;
            facts.api = spoken(api).map(str::to_owned);
            facts.endpoint = apis[api]["base_url"].as_str().map(|u| u.trim_end_matches('/').to_owned());
            facts.window = count(&m["limit"]["context"]);
            facts.output = count(&m["limit"]["output"]);
            facts.images = words(&m["modalities"]["input"]).iter().any(|i| i.starts_with("image"));
            let reasoning = &m["capabilities"]["reasoning"];
            facts.efforts = words(&reasoning["effort"]);
            // (Through Anthropic's API: adaptively for a model that sets its effort itself (Claude 4.6 on, whose list
            // of efforts goes to `max`, or that takes no budget), with a budget for one before; through OpenAI's, its
            // thoughts given back in the field its catalog names.)
            if reasoning["supported"] == true {
                if api == "messages" {
                    let budget = reasoning["budget"].is_object();
                    let adaptive = !facts.efforts.is_empty() && (!budget || facts.efforts.iter().any(|e| e == "max"));
                    facts.thinking = Some(if adaptive { "adaptive" } else { "budget" }.to_owned());
                }
                facts.reasoning_field = apis[api]["compatibility"]["reasoning_field"].as_str().map(str::to_owned);
            }
        }
        (_, Style::Anthropic) => {
            facts.window = count(&m["max_input_tokens"]);
            facts.output = count(&m["max_tokens"]);
            facts.images = true;
            facts.efforts = crate::agents::EFFORTS.iter().map(|(e, _)| (*e).to_owned()).collect();
            // (What its capabilities say of its thinking: adaptive, else with a budget.)
            let thinking = &m["capabilities"]["thinking"];
            facts.thinking = if thinking["types"]["adaptive"]["supported"] == true {
                Some("adaptive".to_owned())
            } else if thinking["types"]["enabled"]["supported"] == true || thinking["supported"] == true {
                Some("budget".to_owned())
            } else {
                None
            };
        }
        _ => {
            facts.window = count(&m["context_length"]).or_else(|| count(&m["context_window"]));
            facts.images = words(&m["architecture"]["input_modalities"]).iter().any(|i| i == "image");
        }
    }
    Some(Listed { id, label, facts })
}

/// The agent's own provider, as its setup names it (`choice`): one of its workspace's, never a shared one.
pub async fn own(state: &AppState, choice: &crate::harness::setting::Choice) -> Option<Stored> {
    named(state, choice.provider.as_deref()).await.filter(|p| !p.shared)
}

/// Sets the agent `agent`'s own provider up, as a head `me` gives it in the agent's setup (`own`: the one it has, if
/// any): its kind, its address (empty: the kind's own, or none yet for a kind without one) and its key (empty: none),
/// each only if given. A new kind takes the kind's address and needs its key given anew. Answers the provider's id.
pub async fn set_own(
    state: &AppState,
    me: &User,
    agent: &User,
    own: Option<Stored>,
    kind_id: Option<&str>,
    url: Option<&str>,
    key: Option<&str>,
) -> ApiResult<Id> {
    let current = own.as_ref().map(|p| p.kind.clone());
    let kind_id = kind_id.map(str::trim).filter(|k| !k.is_empty()).map(str::to_owned).or(current.clone());
    let Some(kind) = kind_id.as_deref().and_then(kind) else {
        return Err(ApiError::BadRequest("Choose the provider's kind.".into()));
    };
    let changed_kind = current.as_deref() != Some(kind.id);
    let url = match (url.map(str::trim), &own) {
        (Some(""), _) | (None, None) => None,
        (Some(url), _) => Some(address(url)?),
        (None, Some(own)) if !changed_kind => Some(own.url.clone()),
        (None, Some(_)) => None,
    };
    // (A kind without an address of its own waits for it: its agent cannot work until it is given.)
    let url = url.or_else(|| kind.url.map(str::to_owned)).unwrap_or_default();
    let key = self::key(key)?;
    let name = format!("{} (@{})", kind.label, agent.username).chars().take(64).collect::<String>();
    let at = now();
    let id = match &own {
        Some(own) => {
            let conn = state.accounts.conn().await;
            conn.execute(
                "UPDATE providers SET name = ?1, kind = ?2, url = ?3, updated_at = ?4 WHERE id = ?5",
                (name.as_str(), kind.id, url.as_str(), at, own.id),
            )
            .await?;
            own.id
        }
        None => {
            let conn = state.accounts.conn().await;
            let mut rows = conn
                .query(
                    "INSERT INTO providers (workspace_id, name, kind, url, created_by, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) RETURNING id",
                    (state.workspace.id, name.as_str(), kind.id, url.as_str(), me.id, at),
                )
                .await?;
            rows.next().await?.ok_or(ApiError::Internal)?.get(0)?
        }
    };
    if key.is_some() || changed_kind {
        set_key(state, id, key.as_deref()).await?;
    }
    Ok(id)
}

/// Removes the agent's own provider (its agent removed, or set to another harness for good).
pub async fn remove_own(state: &AppState, own: &Stored) {
    if own.shared {
        return;
    }
    let conn = state.accounts.conn().await;
    if let Err(e) = conn.execute("DELETE FROM providers WHERE id = ?1 AND workspace_id = ?2", (own.id, state.workspace.id)).await {
        tracing::warn!("Provider {} could not be removed: {e}", own.id);
    }
}

/// An error of reqwest's, without its URL (which says nothing a person needs here).
fn short_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "it took too long".into()
    } else if e.is_connect() {
        "nothing answered at that address".into()
    } else {
        e.without_url().to_string()
    }
}

/// Counts what an agent asked of a provider through the gateway (in the installation's accounts, `accounts`): one
/// request, and its tokens.
pub async fn record(accounts: &Db, agent: Id, provider: Id, input: u64, output: u64) {
    let day = now() / 86_400_000;
    let (input, output) = (i64::try_from(input).unwrap_or(i64::MAX), i64::try_from(output).unwrap_or(i64::MAX));
    let conn = accounts.conn().await;
    let counted = conn
        .execute(
            "INSERT INTO provider_usage (agent_id, provider_id, day, requests, input_tokens, output_tokens)
             VALUES (?1, ?2, ?3, 1, ?4, ?5)
             ON CONFLICT (agent_id, provider_id, day) DO UPDATE SET requests = requests + 1,
                 input_tokens = input_tokens + excluded.input_tokens, output_tokens = output_tokens + excluded.output_tokens",
            (agent, provider, day, input, output),
        )
        .await;
    if let Err(e) = counted {
        tracing::warn!("What agent {agent} used of provider {provider} could not be counted: {e}");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::{Router, routing};

    use super::*;

    /// A stand-in for a provider's API on the loopback, answering `/v1/models` only with the key `good-key-0000a1b2`.
    pub(crate) async fn fake_models() -> String {
        async fn listing(headers: axum::http::HeaderMap) -> (axum::http::StatusCode, Json<Value>) {
            let bearer = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer good-key-0000a1b2");
            let anthropic = headers.get("x-api-key").and_then(|v| v.to_str().ok()) == Some("good-key-0000a1b2")
                && headers.contains_key("anthropic-version");
            if !bearer && !anthropic {
                return (axum::http::StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "no" })));
            }
            let list = serde_json::json!({ "data": [{ "id": "qwen3:8b" }, { "id": "claude-x", "display_name": "Claude X" }, { "id": "qwen3:8b" }] });
            (axum::http::StatusCode::OK, Json(list))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/v1/models", routing::get(listing))).await });
        format!("http://{at}/v1")
    }

    /// Adds a provider of the workspace's of before (as they were set up apart), of the kind `kind` at `url`, with its
    /// key: its id.
    pub(crate) async fn add(state: &AppState, kind: &str, url: &str, key: Option<&str>) -> Id {
        let id: Id = {
            let conn = state.accounts.conn().await;
            let mut rows = conn
                .query(
                    "INSERT INTO providers (workspace_id, name, kind, url, created_by, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5) RETURNING id",
                    (state.workspace.id, format!("My {kind}"), kind, url, now()),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        set_key(state, id, key).await.unwrap();
        id
    }

    #[tokio::test]
    async fn keys_are_sealed_and_an_agents_own_provider_is_never_offered_to_the_suggestions() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let upstream = fake_models().await;
        let id = add(&state, "openai-compatible", &upstream, Some("good-key-0000a1b2")).await;
        // The key is never in the database as it is.
        let stored = get(&state, id).await.unwrap().unwrap();
        assert!(!stored.sealed.as_deref().unwrap().contains("good-key"));
        assert_eq!(stored.hint.as_deref(), Some("…a1b2"));
        assert_eq!(stored.key(&state.layout).unwrap().as_deref(), Some("good-key-0000a1b2"));
        // Its models, from its API, with its key, for a head who sets the suggestions; not for a member.
        let Json(listed) = models(State(state.clone()), CurrentUser(ada.clone()), Path(id)).await.unwrap();
        assert_eq!(listed.problem, None);
        assert_eq!(listed.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-x", "qwen3:8b"]);
        assert!(matches!(models(State(state.clone()), CurrentUser(bo.clone()), Path(id)).await, Err(ApiError::Forbidden(_))));
        // An agent's own provider: never among the suggestions' choices, nor its models listed for them.
        crate::harness::setting::change(&state.db, "claude", |c| c.harness = Some("polybius".into())).await.unwrap();
        let own = set_own(&state, ada, claude, None, Some("openai"), None, Some("sk-agent-0000wxyz")).await.unwrap();
        crate::harness::setting::change(&state.db, "claude", |c| c.provider = Some(own.to_string())).await.unwrap();
        let offered: Vec<String> = choices(&state).await.into_iter().map(|c| c.id).collect();
        assert_eq!(offered, [id.to_string()]);
        assert!(for_suggestions_named(&state, Some(&own.to_string())).await.is_none());
        assert!(matches!(models(State(state.clone()), CurrentUser(ada.clone()), Path(own)).await, Err(ApiError::NotFound(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// What was counted, as (agent, provider, requests, input, output).
    pub(crate) async fn used(accounts: &Db) -> Vec<(Id, Id, i64, i64, i64)> {
        let conn = accounts.conn().await;
        let mut rows = conn
            .query("SELECT agent_id, provider_id, requests, input_tokens, output_tokens FROM provider_usage", ())
            .await
            .unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            found.push((
                row.get(0).unwrap(),
                row.get(1).unwrap(),
                row.get(2).unwrap(),
                row.get(3).unwrap(),
                row.get(4).unwrap(),
            ));
        }
        found
    }

    #[tokio::test]
    async fn usage_is_counted_per_agent_and_provider() {
        let (state, data, users) = crate::agent_tools::tests::workspace("provider-usage").await;
        record(&state.accounts, users[3].id, 7, 100, 20).await;
        record(&state.accounts, users[3].id, 7, 50, 5).await;
        assert_eq!(used(&state.accounts).await, vec![(users[3].id, 7, 2, 150, 25)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
