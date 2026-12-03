//! The model providers: where the agents working through Polybius's own harness (see `harness::native`) get their
//! models, through an API (OpenCode Zen, Anthropic, OpenAI, OpenRouter, or any server compatible with OpenAI's) or on
//! the server itself (Ollama, a llama.cpp server). Each agent has its own, made in its setup (`set_own`, see `agents`)
//! and never another's: the installation keeps them all (`providers` in `accounts.db`, each with its agent and its
//! workspace), as their keys' seal is, and removes one with its agent (`remove_own`, `settle`). Each
//! has a kind, a name, an address (the kind's own unless another is given, always with its API's version:
//! `https://api.openai.com/v1`) and an API key, sealed at rest (see `secrets`, for the purpose `provider:<id>`) and never
//! sent back: a browser sees only its last four characters (`key_hint`).
//!
//! No key enters an agent's container: its harness reaches the provider through Polybius's gateway (see `gateway`),
//! which adds the key, and counts what each agent used (`provider_usage` in `accounts.db`, by day: kept for the usage
//! limits per agent to come, which nothing reads yet). The models a provider lists are asked of its API (`GET
//! <url>/models`), with its key, from the server, with what each says of itself (`catalog`: OpenCode Zen's say which
//! API each speaks, and where).

use std::time::Duration;

use polybius_protocol::{Id, User};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AppState,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
};

/// The APIs a provider's models are spoken with, which Polybius's harness speaks: OpenAI's chat completions (which most
/// providers are compatible with), Anthropic's own, OpenAI's Responses, or Google's Gemini (the last two only as OpenCode
/// Zen's catalog says a model speaks them). Its names (`openai`, `anthropic`, `responses`, `gemini`) are kept: in a
/// model's facts (`harness::setting::ModelFacts::api`) and in its seals (`harness::native::conversation::Seal`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// OpenAI's chat completions (and every server compatible with it).
    #[default]
    OpenAi,
    Anthropic,
    /// OpenAI's Responses.
    Responses,
    /// Google's Gemini (its `generateContent`).
    Gemini,
}

/// A kind of provider: its id, its name, its address unless another is given, whether it needs a key, and its API.
pub struct Kind {
    pub id: &'static str,
    pub label: &'static str,
    pub url: Option<&'static str>,
    pub needs_key: bool,
    pub api: Api,
}

/// The kinds of providers Polybius knows, OpenCode Zen first (the agents' first provider through an API).
pub const KINDS: [Kind; 7] = [
    Kind {
        id: ZEN,
        label: "OpenCode Zen",
        url: Some("https://opencode.ai/zen/v1"),
        needs_key: true,
        api: Api::OpenAi,
    },
    Kind {
        id: "anthropic",
        label: "Anthropic",
        url: Some("https://api.anthropic.com/v1"),
        needs_key: true,
        api: Api::Anthropic,
    },
    Kind { id: "openai", label: "OpenAI", url: Some("https://api.openai.com/v1"), needs_key: true, api: Api::OpenAi },
    Kind {
        id: "openrouter",
        label: "OpenRouter",
        url: Some("https://openrouter.ai/api/v1"),
        needs_key: true,
        api: Api::OpenAi,
    },
    Kind { id: "openai-compatible", label: "OpenAI-compatible", url: None, needs_key: false, api: Api::OpenAi },
    Kind { id: "ollama", label: "Ollama", url: Some("http://127.0.0.1:11434/v1"), needs_key: false, api: Api::OpenAi },
    Kind {
        id: "llama-cpp",
        label: "llama.cpp server",
        url: Some("http://127.0.0.1:8080/v1"),
        needs_key: false,
        api: Api::OpenAi,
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
    pub kind: String,
    pub url: String,
    pub sealed: Option<String>,
    pub hint: Option<String>,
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

/// As the server starts: each key sealed for its provider's number, before providers had identifiers, sealed anew for
/// its identifier (the number it had is kept with the accounts, see `renumber::number_of`). A key that opens for
/// neither is left as it is, and said in the log.
async fn reseal(install: &crate::workspaces::Installation) {
    let conn = install.accounts.conn().await;
    let mut kept = Vec::new();
    match conn.query("SELECT id, key_sealed FROM providers WHERE key_sealed IS NOT NULL", ()).await {
        Ok(mut rows) => loop {
            match rows.next().await {
                Ok(Some(row)) => match (row.id(0), row.get::<String>(1)) {
                    (Ok(id), Ok(sealed)) => kept.push((id, sealed)),
                    _ => tracing::warn!("A model provider's key could not be read to seal it anew"),
                },
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!("The model providers' keys could not be read to seal them anew: {e}");
                    break;
                }
            }
        },
        Err(e) => tracing::warn!("The model providers' keys could not be read to seal them anew: {e}"),
    }
    drop(conn);
    // (The installation's key, every workspace's the same.)
    let Some(first) = install.first() else { return };
    let layout = &first.layout;
    for (id, sealed) in kept {
        if crate::secrets::open(layout, &purpose(id), &sealed).is_ok() {
            continue;
        }
        let Some(number) = crate::renumber::number_of(&install.accounts, polybius_protocol::Kind::Provider, id).await else {
            tracing::warn!("Provider {id}'s key does not open, and it had no number before");
            continue;
        };
        let anew = crate::secrets::open(layout, &format!("provider:{number}"), &sealed)
            .and_then(|key| crate::secrets::seal(layout, &purpose(id), &key));
        let written = match anew {
            Ok(anew) => install
                .accounts
                .conn()
                .await
                .execute("UPDATE providers SET key_sealed = ?2 WHERE id = ?1 AND key_sealed = ?3", (id, anew, sealed))
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        match written {
            Ok(()) => tracing::info!("Provider {id}'s key, sealed for its number {number}, is sealed for its identifier"),
            Err(e) => tracing::warn!("Provider {id}'s key could not be sealed anew for its identifier: {e}"),
        }
    }
}

const COLUMNS: &str = "id, kind, url, key_sealed, key_hint";

fn stored(row: &turso::Row) -> turso::Result<Stored> {
    Ok(Stored { id: row.id(0)?, kind: row.get(1)?, url: row.get(2)?, sealed: row.get(3)?, hint: row.get(4)? })
}

/// The agent `agent`'s own provider, if it has one (in the workspace it belongs to).
pub async fn own(state: &AppState, agent: Id) -> ApiResult<Option<Stored>> {
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT {COLUMNS} FROM providers WHERE agent_id = ?1 AND workspace_id = ?2 ORDER BY created_at, id LIMIT 1"
            ),
            (agent, state.workspace.id),
        )
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some(stored(&row)?),
        None => None,
    })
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

/// A client for a provider's API: it follows no redirect, so a key goes to the address it was given for and nowhere
/// else (reqwest drops `Authorization` on a redirect to another site, never `x-api-key`).
pub fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
}

/// Whether two addresses are on the same site: the same scheme, host and port.
pub fn same_origin(one: &str, other: &str) -> bool {
    match (reqwest::Url::parse(one), reqwest::Url::parse(other)) {
        (Ok(one), Ok(other)) => {
            one.scheme() == other.scheme()
                && one.host_str() == other.host_str()
                && one.port_or_known_default() == other.port_or_known_default()
        }
        _ => false,
    }
}

/// The headers that carry a provider's key, in its API's way.
pub fn authorization(api: Api, key: &str) -> [(&'static str, String); 1] {
    match api {
        Api::Anthropic => [("x-api-key", key.to_owned())],
        Api::OpenAi | Api::Responses => [("authorization", format!("Bearer {key}"))],
        Api::Gemini => [("x-goog-api-key", key.to_owned())],
    }
}

/// The version of Anthropic's API its requests name, unless the harness names one.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// A model a provider lists, with what it says of it, and, for one Polybius's harness cannot speak with yet, the APIs it
/// speaks (none of them the harness's): listed so the setup shows it and why, never chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub label: String,
    pub facts: crate::harness::setting::ModelFacts,
    pub unspoken: Vec<String>,
}

/// The models a provider of the kind `kind` lists at `url` (its `GET <url>/models`, with its key), sorted, each with
/// what its answer says of it: OpenCode Zen's the API each speaks and where (see `ZEN_APIS`), their window, the most
/// they read when it is less, the most they write, whether they read pictures, their efforts and how they think (only
/// its chat models: those whose APIs Polybius's harness speaks none of are listed as such, `Listed::unspoken`);
/// Anthropic's their window and the most they write; OpenRouter's their window and whether they read pictures.
pub async fn catalog(kind: &str, api: Api, url: &str, key: Option<&str>) -> Result<Vec<Listed>, String> {
    let client = client().timeout(LISTING).build().map_err(|e| e.to_string())?;
    // (Anthropic's list comes by pages, of 20 unless asked for more.)
    let all = if api == Api::Anthropic { "?limit=1000" } else { "" };
    let mut request = client.get(format!("{url}/models{all}"));
    if let Some(key) = key {
        for (name, value) in authorization(api, key) {
            request = request.header(name, value);
        }
    }
    if api == Api::Anthropic {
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
        .filter_map(|m| listed_model(kind, api, m))
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// OpenCode Zen's names of the APIs Polybius's harness speaks, in the order one is preferred when Zen recommends none of
/// them, each with its API (as a model's facts keep it, `ModelFacts::api`, see `harness::native::Target::api`).
const ZEN_APIS: [(&str, Api); 4] = [
    ("chat-completions", Api::OpenAi),
    ("messages", Api::Anthropic),
    ("responses", Api::Responses),
    ("generate-content", Api::Gemini),
];

/// One model of a provider's list, with what it says of it (none for one that is no chat model).
fn listed_model(kind: &str, api: Api, m: &Value) -> Option<Listed> {
    let id = m["id"].as_str().or_else(|| m["name"].as_str())?.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let label = m["display_name"].as_str().or_else(|| m["name"].as_str()).unwrap_or(&id).trim().to_owned();
    let count = |v: &Value| v.as_u64().filter(|n| *n > 0);
    let words = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() };
    let mut facts = crate::harness::setting::ModelFacts { read: crate::harness::setting::FACTS, ..Default::default() };
    match (kind, api) {
        (ZEN, _) => {
            // (Its own API, where it is: the one it recommends if Polybius speaks it, else the first of `ZEN_APIS` it
            // speaks.)
            let apis = &m["api"];
            let offered = |name: &str| apis[name].is_object();
            let recommended = m["recommended_api"]
                .as_str()
                .and_then(|asked| ZEN_APIS.iter().find(|(name, _)| *name == asked))
                .filter(|(name, _)| offered(name));
            let found = recommended.or_else(|| ZEN_APIS.iter().find(|(name, _)| offered(name))).copied();
            // (Its chat models alone, not those of pictures, videos, speech, embeddings or decisions: one its catalog
            // gives no `type` is taken for a chat model only when it speaks an API of the harness's.)
            let chat = m["type"] == "chat" || (m["type"].as_str().is_none() && found.is_some());
            if !chat {
                return None;
            }
            // (A chat model that speaks none of them is listed with the APIs it speaks.)
            let Some((name, spoken)) = found else {
                let unspoken = apis.as_object().into_iter().flatten().map(|(name, _)| name.clone()).collect();
                return Some(Listed { id, label, facts, unspoken });
            };
            facts.api = Some(spoken);
            facts.endpoint = apis[name]["base_url"].as_str().map(|u| u.trim_end_matches('/').to_owned());
            facts.window = count(&m["limit"]["context"]);
            // (What it reads, when less than its window: OpenAI's models', whose window holds what they write too.)
            facts.input = count(&m["limit"]["input"]).filter(|input| facts.window.is_none_or(|window| *input < window));
            facts.output = count(&m["limit"]["output"]);
            facts.images = words(&m["modalities"]["input"]).iter().any(|i| i.starts_with("image"));
            let reasoning = &m["capabilities"]["reasoning"];
            facts.efforts = words(&reasoning["effort"]);
            // (Through Anthropic's API: adaptively for a model that sets its effort itself (Claude 4.6 on, whose list
            // of efforts goes to `max`, or that takes no budget), with a budget for one before; through OpenAI's chat
            // completions, its thoughts given back in the field its catalog names; through its Responses, its
            // reasoning summarized; through Gemini's, at the level its effort names, or with a budget for a model that
            // takes one and no levels.)
            if reasoning["supported"] == true {
                let budget = reasoning["budget"].is_object();
                facts.thinking = match spoken {
                    Api::Anthropic => {
                        let adaptive = !facts.efforts.is_empty() && (!budget || facts.efforts.iter().any(|e| e == "max"));
                        Some(if adaptive { "adaptive" } else { "budget" })
                    }
                    Api::Responses => Some("summarized"),
                    Api::Gemini => Some(if budget && facts.efforts.is_empty() { "budget" } else { "level" }),
                    Api::OpenAi => None,
                }
                .map(str::to_owned);
                facts.reasoning_field = apis[name]["compatibility"]["reasoning_field"].as_str().map(str::to_owned);
            }
        }
        (_, Api::Anthropic) => {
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
    Some(Listed { id, label, facts, unspoken: Vec::new() })
}

/// Sets the agent `agent`'s own provider up, as a head `me` gives it in the agent's setup (`own`: the one it has, if
/// any): its kind, its address (empty: the kind's own, or none yet for a kind without one) and its key (empty: none),
/// each only if given. A new kind takes the kind's address and needs its key given anew, as does an address on another
/// site (a key is for its site alone). Two heads setting it up at once make one: the later one's is a change of it.
/// Answers the provider's id.
pub async fn set_own(
    state: &AppState,
    me: &User,
    agent: &User,
    own: Option<Stored>,
    kind_id: Option<&str>,
    url: Option<&str>,
    key: Option<&str>,
) -> ApiResult<Id> {
    let (url_given, key_given) = (url, key);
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
            let inserted = conn
                .query(
                    "INSERT INTO providers (id, workspace_id, agent_id, name, kind, url, created_by, created_at, updated_at)
                     VALUES (?8, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) RETURNING id",
                    (state.workspace.id, agent.id, name.as_str(), kind.id, url.as_str(), me.id, at, crate::ids::new()),
                )
                .await;
            let made = match inserted {
                Ok(mut rows) => rows.next().await.map(|row| row.map(|row| row.id(0))),
                Err(e) => Err(e),
            };
            match made {
                Ok(Some(id)) => id?,
                Ok(None) => return Err(ApiError::Internal),
                // (Set up by another head at the same moment: an agent has one provider at most, so this is a change of
                // that one.)
                Err(e) => {
                    drop(conn);
                    let Some(theirs) = self::own(state, agent.id).await? else { return Err(e.into()) };
                    return Box::pin(set_own(state, me, agent, Some(theirs), Some(kind.id), url_given, key_given)).await;
                }
            }
        }
    };
    // (An address given where there was none yet is the one the key was given for.)
    let moved = own.as_ref().is_some_and(|own| !own.url.is_empty() && !same_origin(&own.url, &url));
    if key.is_some() || changed_kind || moved {
        set_key(state, id, key.as_deref()).await?;
    }
    Ok(id)
}

/// Removes the agent `agent`'s own provider, its key with it (the agent removed).
pub async fn remove_own(state: &AppState, agent: Id) -> ApiResult<()> {
    let conn = state.accounts.conn().await;
    conn.execute("DELETE FROM providers WHERE agent_id = ?1 AND workspace_id = ?2", (agent, state.workspace.id)).await?;
    Ok(())
}

/// What `settle` did: how many agents were given a provider of their own from one their setting named before, how many
/// providers were removed, and how many workspaces could not be settled whole (said in the server's log: the next start
/// tries again).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub given: u64,
    pub removed: u64,
    pub failed: u64,
}

/// As the server starts, every workspace open: each provider is one agent's own (see `own`). Those kept from before
/// each provider had its agent (`agent_id` empty: set up apart, a workspace's or shared by every workspace, for the
/// model's suggestions and OpenCode, and named by the agents' settings, sometimes several agents naming one) are settled
/// once: each agent whose setting named one of its workspace's gets it, the row itself for the first agent that named
/// it (what it used of it already counted under it), a copy for each other (its key sealed anew for the copy: a key is
/// sealed for its row, see `secrets`; what the agent used counted under its copy); then its setting names it no more
/// (`harness::setting::settled`: until then every change of the setting keeps it). Once every agent of a workspace is
/// settled, its rows of before still without an agent go (named by no one); the shared ones go too. A workspace that
/// could not be opened keeps its rows of before until it is. After that, only a provider whose agent no longer exists
/// (removed) goes.
///
/// What fails is said in the log and stops only its own: an agent that could not be settled is tried again at the next
/// start (its setting still names its provider of before, which stays), the other agents go on, and its workspace's
/// rows of before stay until each of its agents is settled. A read that fails is never taken for "named by no one".
pub async fn settle(install: &crate::workspaces::Installation) -> Settled {
    reseal(install).await;
    let mut settled = Settled::default();
    for state in install.all() {
        if !settle_workspace(&state, &mut settled).await {
            settled.failed += 1;
        }
    }
    let conn = install.accounts.conn().await;
    let shared = conn.execute("DELETE FROM providers WHERE agent_id IS NULL AND workspace_id IS NULL", ()).await;
    let gone = conn
        .execute(
            "DELETE FROM providers WHERE agent_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM users u
                 WHERE u.id = providers.agent_id AND u.is_agent = 1 AND u.workspace_id = providers.workspace_id)",
            (),
        )
        .await;
    for removed in [shared, gone] {
        match removed {
            Ok(removed) => settled.removed += removed,
            Err(e) => tracing::warn!("Model providers of before could not be removed (the next start tries again): {e}"),
        }
    }
    settled
}

/// Settles the workspace of `state` (see `settle`), counting into `settled`. Whether it was settled whole.
async fn settle_workspace(state: &AppState, settled: &mut Settled) -> bool {
    let workspace = state.workspace.id;
    let agents = match crate::accounts::agents_of(&state.accounts, workspace).await {
        Ok(agents) => agents,
        Err(e) => {
            tracing::warn!("The agents of workspace {workspace} could not be listed to settle their providers: {e:?}");
            return false;
        }
    };
    let mut whole = true;
    for agent in agents {
        match settle_agent(state, agent).await {
            Ok(given) => settled.given += u64::from(given),
            Err(e) => {
                tracing::warn!("Agent {agent}'s model provider of before could not be given it (the next start tries again): {e:?}");
                whole = false;
            }
        }
    }
    if !whole {
        return false;
    }
    let conn = state.accounts.conn().await;
    match conn.execute("DELETE FROM providers WHERE agent_id IS NULL AND workspace_id = ?1", [workspace]).await {
        Ok(removed) => settled.removed += removed,
        Err(e) => {
            tracing::warn!("Workspace {workspace}'s model providers of before could not be removed: {e}");
            return false;
        }
    }
    true
}

/// Gives the agent `agent` its own provider from the one its setting named before, if it named one of its workspace's
/// and has none of its own yet (see `settle`); then its setting names it no more. Whether it was given one.
async fn settle_agent(state: &AppState, agent: Id) -> ApiResult<bool> {
    let Some(named) = crate::harness::setting::provider_named_before(&state.db, agent).await? else { return Ok(false) };
    if own(state, agent).await?.is_some() {
        crate::harness::setting::settled(&state.db, agent).await?;
        return Ok(false);
    }
    // The one named: still of before (no agent's yet), or given already to the first agent that named it.
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query(
            format!("SELECT {COLUMNS}, name, created_by, created_at, agent_id FROM providers WHERE id = ?1 AND workspace_id = ?2"),
            (named, state.workspace.id),
        )
        .await?;
    let Some(row) = rows.next().await? else {
        // (A shared one, or one gone: nothing of its workspace's to give.)
        drop(rows);
        drop(conn);
        crate::harness::setting::settled(&state.db, agent).await?;
        return Ok(false);
    };
    let provider = stored(&row)?;
    let (name, created_by, created_at) = (row.get::<String>(5)?, row.id_if_any(6)?, row.get::<i64>(7)?);
    let given_to = row.id_if_any(8)?;
    drop(rows);
    if given_to.is_none() {
        // (Only while it is still no one's: never taken from an agent it was given to meanwhile.)
        let given = conn
            .execute(
                "UPDATE providers SET agent_id = ?1, updated_at = ?2 WHERE id = ?3 AND agent_id IS NULL",
                (agent, now(), provider.id),
            )
            .await?;
        if given != 1 {
            tracing::warn!("Provider {} was given to another agent meanwhile: agent {agent} is tried again at the next start", provider.id);
            return Err(ApiError::Internal);
        }
    } else {
        let key = provider.key(&state.layout).map_err(|e| {
            tracing::error!("Provider {}'s key could not be opened to give agent {agent} its own copy: {e}", provider.id);
            ApiError::Internal
        })?;
        // (The copy, its key sealed for it and what the agent used of the provider counted under it, all at once.)
        conn.execute("BEGIN", ()).await?;
        let copied = async {
            let mut rows = conn
                .query(
                    "INSERT INTO providers (id, workspace_id, agent_id, name, kind, url, created_by, created_at, updated_at)
                     VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
                    (
                        state.workspace.id,
                        agent,
                        name.as_str(),
                        provider.kind.as_str(),
                        provider.url.as_str(),
                        created_by,
                        created_at,
                        now(),
                        crate::ids::new(),
                    ),
                )
                .await?;
            let copy: Id = rows.next().await?.ok_or(ApiError::Internal)?.id(0)?;
            drop(rows);
            if let Some(key) = &key {
                let sealed = crate::secrets::seal(&state.layout, &purpose(copy), key).map_err(|e| {
                    tracing::error!("A provider's key could not be sealed: {e}");
                    ApiError::Internal
                })?;
                conn.execute(
                    "UPDATE providers SET key_sealed = ?1, key_hint = ?2 WHERE id = ?3",
                    (sealed, crate::secrets::hint(key), copy),
                )
                .await?;
            }
            conn.execute(
                "UPDATE provider_usage SET provider_id = ?1 WHERE agent_id = ?2 AND provider_id = ?3",
                (copy, agent, provider.id),
            )
            .await?;
            Ok::<_, ApiError>(())
        }
        .await;
        let committed = match copied {
            Ok(()) => conn.execute("COMMIT", ()).await.map(|_| ()).map_err(ApiError::from),
            Err(e) => Err(e),
        };
        if let Err(e) = committed {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e);
        }
    }
    drop(conn);
    crate::harness::setting::settled(&state.db, agent).await?;
    Ok(true)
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
    use axum::{Json, Router, routing};
    use serde_json::json;

    use super::*;
    use crate::ids::{provider, u};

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

    /// A stand-in for a provider that sends every request elsewhere (`307`), to a server that notes whether anything
    /// reached it: the provider's address, and that note.
    pub(crate) async fn redirecting() -> (String, std::sync::Arc<std::sync::atomic::AtomicBool>) {
        use std::sync::{Arc, atomic::AtomicBool};
        let reached = Arc::new(AtomicBool::new(false));
        let noted = reached.clone();
        let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = elsewhere.local_addr().unwrap();
        let app = Router::new().fallback(move || {
            noted.store(true, std::sync::atomic::Ordering::SeqCst);
            async { "stolen" }
        });
        tokio::spawn(async move { axum::serve(elsewhere, app).await });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let app = Router::new().fallback(move |uri: axum::http::Uri| async move {
            (axum::http::StatusCode::TEMPORARY_REDIRECT, [("location", format!("http://{there}{}", uri.path()))])
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{at}/v1"), reached)
    }

    #[test]
    fn what_a_zen_model_reads_is_kept_apart_from_its_window() {
        // (OpenCode Zen's catalog, 2 December 2026: GPT-5.5's window holds what it writes too, Big Pickle's the same;
        // Gemini's says nothing apart, nor one whose input is its whole window.)
        let listed = |limit: Value| {
            let api = json!({ "responses": { "base_url": "https://z/v1" } });
            let m = json!({ "id": "m", "type": "chat", "limit": limit, "api": api });
            let facts = listed_model(ZEN, Api::OpenAi, &m).unwrap().facts;
            (facts.window, facts.input, facts.output)
        };
        let gpt = listed(json!({ "context": 1_050_000, "input": 922_000, "output": 128_000 }));
        assert_eq!(gpt, (Some(1_050_000), Some(922_000), Some(128_000)));
        assert_eq!(listed(json!({ "context": 200_000, "input": 160_000, "output": 32_000 })).1, Some(160_000));
        assert_eq!(listed(json!({ "context": 1_048_576, "output": 65_536 })), (Some(1_048_576), None, Some(65_536)));
        assert_eq!(listed(json!({ "context": 1_048_576, "input": 1_048_576, "output": 131_072 })).1, None);
    }

    #[tokio::test]
    async fn a_key_never_follows_a_redirect() {
        let (url, reached) = redirecting().await;
        for api in [Api::Anthropic, Api::OpenAi] {
            let listed = catalog("anthropic", api, &url, Some("sk-secret-0000a1b2")).await;
            assert_eq!(listed.unwrap_err(), "it answered 307 Temporary Redirect");
        }
        assert!(!reached.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_agents_own_key_is_sealed_and_its_models_listed_with_it() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers").await;
        let (ada, claude) = (&users[0], &users[3]);
        let upstream = fake_models().await;
        let id = set_own(&state, ada, claude, None, Some("openai-compatible"), Some(&upstream), Some("good-key-0000a1b2"))
            .await
            .unwrap();
        // The key is never in the database as it is.
        let stored = own(&state, claude.id).await.unwrap().unwrap();
        assert_eq!(stored.id, id);
        assert!(!stored.sealed.as_deref().unwrap().contains("good-key"));
        assert_eq!(stored.hint.as_deref(), Some("…a1b2"));
        assert_eq!(stored.key(&state.layout).unwrap().as_deref(), Some("good-key-0000a1b2"));
        // Its models, from its API, with its key (each once, sorted).
        let key = stored.key(&state.layout).unwrap();
        let models = catalog(&stored.kind, stored.kind().api, &stored.url, key.as_deref()).await.unwrap();
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-x", "qwen3:8b"]);
        // (Without its key, the provider's refusal is said.)
        assert!(catalog(&stored.kind, stored.kind().api, &stored.url, None).await.is_err());
        // Another address on the same site keeps the key; one on another site needs it given anew.
        let elsewhere = upstream.replace("/v1", "/api/v1");
        set_own(&state, ada, claude, Some(stored), None, Some(&elsewhere), None).await.unwrap();
        let stored = own(&state, claude.id).await.unwrap().unwrap();
        assert_eq!((stored.url.as_str(), stored.hint.as_deref()), (elsewhere.as_str(), Some("…a1b2")));
        set_own(&state, ada, claude, Some(stored), None, Some("https://example.com/v1"), None).await.unwrap();
        let stored = own(&state, claude.id).await.unwrap().unwrap();
        assert_eq!((stored.sealed.as_deref(), stored.hint.as_deref()), (None, None), "the key does not follow the address");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Two heads setting an agent's provider up at once (each seeing none yet): one provider, the later one's a change
    /// of it.
    #[tokio::test]
    async fn two_heads_at_once_make_one_provider() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers-at-once").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let first = set_own(&state, ada, claude, None, Some("ollama"), None, None).await.unwrap();
        let second = set_own(&state, bo, claude, None, Some("openai"), None, Some("sk-later-0000eeee")).await.unwrap();
        assert_eq!(second, first);
        let left = kept(&state).await;
        assert_eq!(left, vec![(first, Some(claude.id), Some(state.workspace.id), "openai".to_owned(), Some("sk-later-0000eeee".to_owned()))]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The providers kept, as (id, agent, workspace, kind, its key opened: "(unopenable)" for one that cannot be).
    async fn kept(state: &AppState) -> Vec<(Id, Option<Id>, Option<Id>, String, Option<String>)> {
        let conn = state.accounts.conn().await;
        let mut rows =
            conn.query("SELECT id, agent_id, workspace_id, kind, key_sealed FROM providers ORDER BY created_at, id", ())
                .await
                .unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            let id: Id = row.id(0).unwrap();
            let key = row.get::<Option<String>>(4).unwrap().map(|s| {
                crate::secrets::open(&state.layout, &purpose(id), &s).unwrap_or_else(|_| "(unopenable)".to_owned())
            });
            found.push((id, row.id_if_any(1).unwrap(), row.id_if_any(2).unwrap(), row.get(3).unwrap(), key));
        }
        found
    }

    #[tokio::test]
    async fn the_providers_of_before_become_each_agents_own_and_those_of_removed_agents_go() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers-settled").await;
        let (ada, claude) = (&users[0], &users[3]);
        let here = state.workspace.id;
        // Seeded as a live installation was: providers with no agent, a workspace's and one shared by every workspace,
        // their keys sealed; several agents naming one (OpenCode's setup named the first for each), one an agent named
        // through OpenCode, which Polybius no longer has, one named by no one.
        let made = |workspace: Option<Id>, kind: &'static str, key: Option<&'static str>| {
            let state = state.clone();
            async move {
                let conn = state.accounts.conn().await;
                let mut rows = conn
                    .query(
                        "INSERT INTO providers (id, workspace_id, name, kind, url, created_by, created_at, updated_at)
                         VALUES (?3, ?1, 'Before', ?2, 'https://example.com/v1', ?4, 0, 0) RETURNING id",
                        (workspace, kind, crate::ids::new(), u(1)),
                    )
                    .await
                    .unwrap();
                let id = rows.next().await.unwrap().unwrap().id(0).unwrap();
                drop(rows);
                drop(conn);
                if let Some(key) = key {
                    set_key(&state, id, Some(key)).await.unwrap();
                }
                id
            }
        };
        let first = made(Some(here), "opencode-zen", Some("zen-key-0000aaaa")).await;
        let opencode = made(Some(here), "ollama", None).await;
        let unnamed = made(Some(here), "openai", Some("sk-unnamed-0000bbbb")).await;
        let shared = made(None, "anthropic", Some("sk-shared-0000cccc")).await;
        let code = crate::agents::Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        let mut agents = vec![claude.clone()];
        for (name, username) in [("Ari", "ari"), ("Bea", "bea"), ("Cal", "cal")] {
            let new = polybius_protocol::NewAgent { name: name.into(), username: username.into(), harness: None };
            agents.push(crate::agents::make(&state, ada, &new, Some(code.clone())).await.unwrap());
        }
        let named = |agent: &User, json: String| {
            let state = state.clone();
            let key = format!("agent_harness_{}", agent.id);
            async move { crate::db::set_setting(&state.db, &key, Some(&json)).await.unwrap() }
        };
        named(&agents[0], format!(r#"{{"harness":"polybius","provider":"{first}","model":"kimi-k3.1-pro"}}"#)).await;
        named(&agents[1], format!(r#"{{"harness":"polybius","provider":" {first} "}}"#)).await;
        named(&agents[2], format!(r#"{{"provider":"{first}"}}"#)).await;
        named(&agents[3], format!(r#"{{"harness":"opencode","provider":"{opencode}"}}"#)).await;
        record(&state.accounts, agents[1].id, first, 10, 1).await;
        // Settled: the first agent naming one has it, each other its own copy, its key sealed anew for it; the rest go.
        let settled = settle(&state.install()).await;
        assert_eq!(settled, Settled { given: 4, removed: 2, failed: 0 });
        let left = kept(&state).await;
        assert_eq!(left.len(), 4);
        let of = |agent: &User| left.iter().find(|p| p.1 == Some(agent.id)).cloned().unwrap();
        for agent in &agents[..3] {
            let (_, _, workspace, kind, key) = of(agent);
            assert_eq!((workspace, kind.as_str(), key.as_deref()), (Some(here), "opencode-zen", Some("zen-key-0000aaaa")));
        }
        assert_eq!(of(&agents[0]).0, first, "the row itself for the first that named it");
        let copies = [of(&agents[1]).0, of(&agents[2]).0];
        assert!(copies[0] != copies[1] && copies.iter().all(|id| ![first, opencode, unnamed, shared].contains(id)));
        for agent in &agents {
            assert_eq!(own(&state, agent.id).await.unwrap().unwrap().id, of(agent).0);
            assert_eq!(crate::harness::setting::provider_named_before(&state.db, agent.id).await.unwrap(), None, "named no more");
        }
        // (The one named through OpenCode stays its agent's too, for when it works through an API again.)
        assert_eq!(of(&agents[3]), (opencode, Some(agents[3].id), Some(here), "ollama".to_owned(), None));
        // (What an agent used of it is counted under its own.)
        assert_eq!(used(&state.accounts).await, vec![(agents[1].id, of(&agents[1]).0, 1, 10, 1)]);
        // One agent's provider changed is no other's.
        set_own(&state, ada, &agents[0], own(&state, agents[0].id).await.unwrap(), Some("openai"), None, Some("sk-own-0000dddd"))
            .await
            .unwrap();
        assert_eq!(own(&state, agents[1].id).await.unwrap().unwrap().kind, "opencode-zen");
        // Again: nothing more.
        assert_eq!(settle(&state.install()).await, Settled::default());
        // An agent removed: its provider goes, as the server starts if not before.
        crate::accounts::remove_agent(&state.accounts, &state.db, here, agents[2].id).await.unwrap();
        assert_eq!(settle(&state.install()).await, Settled { given: 0, removed: 1, failed: 0 });
        assert_eq!(kept(&state).await.len(), 3);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_setting_that_cannot_be_read_removes_nothing() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers-unread").await;
        let claude = &users[3];
        let conn = state.accounts.conn().await;
        conn.execute(
            "INSERT INTO providers (id, workspace_id, name, kind, url, created_by, created_at, updated_at)
             VALUES (?2, ?1, 'Before', 'ollama', 'http://127.0.0.1:11434/v1', ?3, 0, 0)",
            (state.workspace.id, crate::ids::new(), u(1)),
        )
        .await
        .unwrap();
        drop(conn);
        crate::db::set_setting(&state.db, &format!("agent_harness_{}", claude.id), Some("{not json")).await.unwrap();
        assert_eq!(settle(&state.install()).await, Settled { given: 0, removed: 0, failed: 1 });
        assert_eq!(kept(&state).await.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// An agent that could not be settled stops neither the others nor itself at the next start: its setting still names
    /// its provider of before through every change meanwhile (the start's own, `setting::migrate`, too), and its
    /// workspace's rows of before stay until it is settled.
    #[tokio::test]
    async fn an_agent_not_settled_is_settled_at_the_next_start_and_loses_nothing() {
        let (state, data, users) = crate::agent_tools::tests::workspace("providers-retried").await;
        let (ada, claude) = (&users[0], &users[3]);
        let here = state.workspace.id;
        let conn = state.accounts.conn().await;
        let mut ids = Vec::new();
        for kind in ["opencode-zen", "openai"] {
            let mut rows = conn
                .query(
                    "INSERT INTO providers (id, workspace_id, name, kind, url, key_sealed, key_hint, created_by, created_at,
                         updated_at)
                     VALUES (?3, ?1, 'Before', ?2, 'https://example.com/v1', 'not sealed', '…aaaa', ?4, 0, 0) RETURNING id",
                    (here, kind, crate::ids::new(), u(1)),
                )
                .await
                .unwrap();
            ids.push(rows.next().await.unwrap().unwrap().id(0).unwrap());
        }
        drop(conn);
        let (named, unnamed) = (ids[0], ids[1]);
        let code = crate::agents::Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        let new = polybius_protocol::NewAgent { name: "Ari".into(), username: "ari".into(), harness: None };
        let ari = crate::agents::make(&state, ada, &new, Some(code)).await.unwrap();
        let setting = |agent: Id, json: String| {
            let state = state.clone();
            async move { crate::db::set_setting(&state.db, &format!("agent_harness_{agent}"), Some(&json)).await.unwrap() }
        };
        setting(claude.id, format!(r#"{{"harness":"polybius","provider":"{named}"}}"#)).await;
        setting(ari.id, format!(r#"{{"harness":"opencode","provider":"{named}"}}"#)).await;
        // Its key cannot be opened: the first that named it has the row all the same, the other's copy fails.
        assert_eq!(settle(&state.install()).await, Settled { given: 1, removed: 0, failed: 1 });
        assert_eq!(own(&state, claude.id).await.unwrap().unwrap().id, named);
        assert!(own(&state, ari.id).await.unwrap().is_none());
        assert_eq!(kept(&state).await.iter().filter(|p| p.0 == unnamed).count(), 1, "the rows of before stay");
        // Its setting rewritten meanwhile, by the start and by a head: the provider it named stays.
        crate::harness::setting::migrate(&state.db).await;
        crate::harness::setting::change(&state.db, "ari", |c| c.effort = Some("low".into())).await.unwrap();
        assert_eq!(crate::harness::setting::provider_named_before(&state.db, ari.id).await.unwrap(), Some(named));
        // The key made right, the next start settles it: its own copy, then the rows of before go.
        set_key(&state, named, Some("zen-key-0000aaaa")).await.unwrap();
        assert_eq!(settle(&state.install()).await, Settled { given: 1, removed: 1, failed: 0 });
        let copy = own(&state, ari.id).await.unwrap().unwrap();
        assert_ne!(copy.id, named);
        assert_eq!(copy.key(&state.layout).unwrap().as_deref(), Some("zen-key-0000aaaa"));
        assert_eq!(crate::harness::setting::provider_named_before(&state.db, ari.id).await.unwrap(), None);
        assert_eq!(
            crate::db::setting(&state.db, &format!("agent_harness_{}", ari.id)).await.unwrap().as_deref(),
            Some(r#"{"effort":"low"}"#)
        );
        assert_eq!(kept(&state).await.len(), 2);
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
                row.id(0).unwrap(),
                row.id(1).unwrap(),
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
        record(&state.accounts, users[3].id, provider(7), 100, 20).await;
        record(&state.accounts, users[3].id, provider(7), 50, 5).await;
        assert_eq!(used(&state.accounts).await, vec![(users[3].id, provider(7), 2, 150, 25)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
