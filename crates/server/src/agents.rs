//! Agents in the room: an AI agent is a member of the workspace (`@claude` by default), with a direct conversation with
//! everyone. A workspace has its first agent, which the server's configuration sets up, and as many more as its heads
//! make (see `create`), each with its own handle, name, folders, memory, sessions and rights. An agent answers when it
//! is mentioned in a channel it is a member of (in the message's thread; a mention never makes it a member, and in a
//! channel it is not in it is not asked; a message mentioning none asks none) and in its own direct conversations. Working, it is told of what is new there by a notice and reads it with
//! its tools (see `notices`); only talking, it reads the conversation as the people do: the recent messages, or the
//! whole thread, with the voice messages' transcripts. It never reads a direct conversation between people. Asked
//! anywhere, it works in the workspace, contained on the server, with every channel's repository (see `work`).
//!
//! Where its answers come from is set by `POLYBIUS_AGENT`:
//! - `claude-code`: Claude Code on this server (`claude -p`, the binary in `POLYBIUS_CLAUDE_BIN`, else the tools' (see
//!   `tools`), else `claude` on the `PATH`),
//!   under the account it is signed in with, so a team's Claude subscription. Talking, it runs with every tool switched
//!   off; working in a channel's repository, with its tools, contained, and signed in on its own.
//! - `anthropic`: the Claude API, with the key in `ANTHROPIC_API_KEY`.
//! - `openai`: any server that speaks the OpenAI chat completions API (another provider, or a model the team hosts with
//!   vLLM, llama.cpp or the like), at `POLYBIUS_AGENT_URL` (its base, ending in `/v1`), with `POLYBIUS_AGENT_API_KEY` if it
//!   needs one.
//!
//! `POLYBIUS_AGENT_MODEL` picks the model (required for `openai`), `POLYBIUS_AGENT_EFFORT` the effort (Claude only), and
//! `POLYBIUS_AGENT_USERNAME` and `POLYBIUS_AGENT_NAME` the agent's first handle and its name (`claude`, `Claude`). The heads
//! choose in the settings, for each agent, the harness it works through, the model and the effort (over the
//! environment's): see `harness::setting`. Every agent works unrestricted in its container, with no setting. Without
//! `POLYBIUS_AGENT` (and without an `ANTHROPIC_API_KEY`, which then means `anthropic`), there is no agent.

use std::process::Stdio;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    AgentCode, AgentSetup, AgentSignIn, Channel, ChannelKind, Choice, EditAgent, Event, HarnessChoice, Id, LineAnchor, Message, MessageAt,
    NewMessage, Timestamp, User, mentions,
    words::{phrase, words},
};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::{
    AppState,
    auth::{CurrentUser, user_where},
    db::RowIds,
    ended::Ending,
    error::{ApiError, ApiResult},
    harness::Kind,
};

/// How hard the agent thinks (an effort level), as people read the levels Polybius has words for; another level a
/// harness offers reads as its own name.
pub const EFFORTS: [(&str, &str); 5] = [
    ("low", phrase("Low")),
    ("medium", phrase("Medium")),
    ("high", phrase("High")),
    ("xhigh", phrase("Extra")),
    ("max", phrase("Max")),
];

/// How hard a new agent thinks until a head chooses otherwise (when the server's configuration names no effort).
pub const DEFAULT_EFFORT: &str = "high";

/// The agent's handle in mentions when none is configured, reserved for it in any case.
pub const USERNAME: &str = "claude";
const ANTHROPIC_MODEL: &str = "claude-opus-5-5";
const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// How long an answer may take before it is given up.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// How many recent messages of a channel the agent reads when it is mentioned outside a thread.
const CONTEXT_MESSAGES: i64 = 40;

/// Where the agent's answers come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Claude Code on this server, under the account it is signed in with.
    ClaudeCode { bin: String, model: Option<String>, effort: Option<String> },
    /// The Claude API, with a key.
    Anthropic { key: String, model: String, effort: Option<String> },
    /// A server speaking the OpenAI chat completions API.
    OpenAi { url: String, key: Option<String>, model: String },
}

impl Backend {
    /// The model and the effort it answers with, as chosen (none: the harness's or the service's default).
    pub fn chosen(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Backend::ClaudeCode { model, effort, .. } => (model.as_deref(), effort.as_deref()),
            Backend::Anthropic { model, effort, .. } => (Some(model), effort.as_deref()),
            Backend::OpenAi { model, .. } => (Some(model), None),
        }
    }
}

/// The agent as configured: where it answers from, and who it is in the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub backend: Backend,
    pub username: String,
    pub name: String,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// The agent configured by the environment, if any (read each time, so a change takes effect at the next message).
pub fn configured() -> Option<Agent> {
    configured_from(var)
}

fn configured_from(var: impl Fn(&str) -> Option<String>) -> Option<Agent> {
    let model = var("POLYBIUS_AGENT_MODEL");
    let effort = var("POLYBIUS_AGENT_EFFORT");
    let kind = var("POLYBIUS_AGENT").or_else(|| var("ANTHROPIC_API_KEY").map(|_| "anthropic".to_owned()))?;
    let backend = match kind.as_str() {
        "claude-code" => {
            Backend::ClaudeCode { bin: var("POLYBIUS_CLAUDE_BIN").unwrap_or_else(crate::tools::claude_bin), model, effort }
        }
        "anthropic" => Backend::Anthropic {
            key: var("ANTHROPIC_API_KEY")?,
            model: model.unwrap_or_else(|| ANTHROPIC_MODEL.to_owned()),
            effort,
        },
        "openai" => Backend::OpenAi {
            url: var("POLYBIUS_AGENT_URL")?.trim_end_matches('/').to_owned(),
            key: var("POLYBIUS_AGENT_API_KEY"),
            model: model?,
        },
        _ => return None,
    };
    let username = var("POLYBIUS_AGENT_USERNAME").map(|u| u.to_lowercase()).unwrap_or_else(|| USERNAME.to_owned());
    let name = var("POLYBIUS_AGENT_NAME").unwrap_or_else(|| "Claude".to_owned());
    Some(Agent { backend, username, name })
}

/// The setting that keeps the agent's name as the admin chose it (in the settings' Agents card), in place of the
/// environment's.
pub const NAME_SETTING: &str = "agent_name";

/// The agent as configured, with the name an admin chose in the settings (`agent_name`), and the model and the effort
/// the heads chose for it (its harness's setting, see `harness::setting`), in place of the environment's: the
/// workspace's first agent.
pub async fn configured_in(db: &crate::db::Db) -> Option<Agent> {
    let mut agent = configured()?;
    if let Some(name) = crate::db::setting(db, NAME_SETTING).await.ok().flatten().filter(|n| !n.is_empty()) {
        agent.name = name;
    }
    // (Once it has joined, it is known by its id: its handle is its account's, whatever the heads renamed it to.)
    let joined = match first_id(db).await {
        Some(id) => crate::auth::user_by_id(db, id).await.ok().flatten().filter(|u| u.is_agent && !u.removed),
        None => None,
    };
    let choice = match joined {
        Some(user) => {
            agent.username = user.username;
            crate::harness::setting::of(db, Some(user.id)).await
        }
        None => crate::harness::setting::of_agent(db, &agent.username).await,
    };
    chosen(&mut agent, choice);
    Some(agent)
}

/// The setting that keeps the workspace's first agent's id, once it has joined: it is found by it from then on, so
/// `POLYBIUS_AGENT_USERNAME` only gives its first handle, and the heads may rename it.
const FIRST_SETTING: &str = "first_agent";

/// The workspace's first agent's id, if it has joined: the one kept (`first_agent`), else the agent with the configured
/// handle that no head made, kept from then on.
pub async fn first_id(db: &crate::db::Db) -> Option<Id> {
    if let Some(id) = crate::db::setting(db, FIRST_SETTING).await.ok().flatten().and_then(|v| v.parse::<Id>().ok()) {
        return Some(id);
    }
    let config = configured()?;
    let user = user_where(db, "username = ?1 AND is_agent = 1", config.username.as_str()).await.ok().flatten()?;
    if user.removed || !is_first(db, user.id).await {
        return None;
    }
    if let Err(e) = crate::db::set_setting(db, FIRST_SETTING, Some(&user.id.to_string())).await {
        tracing::warn!("Could not keep the first agent's id: {e:?}");
    }
    Some(user.id)
}

/// `agent` answering with the model and the effort `choice` names, where it names them.
fn chosen(agent: &mut Agent, choice: crate::harness::setting::Choice) {
    let crate::harness::setting::Choice { model, effort, .. } = choice;
    match &mut agent.backend {
        Backend::ClaudeCode { model: m, effort: e, .. } => {
            if model.is_some() {
                *m = model;
            }
            if effort.is_some() {
                *e = effort;
            }
        }
        Backend::Anthropic { model: m, effort: e, .. } => {
            if let Some(model) = model {
                *m = model;
            }
            if effort.is_some() {
                *e = effort;
            }
        }
        Backend::OpenAi { model: m, .. } => {
            if let Some(model) = model {
                *m = model;
            }
        }
    }
}

// Several agents. The workspace's first agent is the one the server's configuration sets up (`POLYBIUS_AGENT`, its
// handle `POLYBIUS_AGENT_USERNAME`); the heads make others in the settings (see `create`). Each answers from where the
// configuration says (its program, or its API), with its own handle, name, picture, harness, model and effort, its own
// folders (its home, its Claude Code sign-in, its sessions, its copies: see `Layout::for_agent`), its own memory and
// its own rights, all by its id.

/// The setting that names the folder of an agent a head made (`agents/<folder>/`, its copies `copies/<folder>…`): the
/// workspace's first agent has none, its folders where they always were.
fn folder_key(agent: Id) -> String {
    format!("agent_folder_{agent}")
}

/// The folder of the agent `agent`'s own, if it is not the workspace's first agent.
pub async fn folder_of(db: &crate::db::Db, agent: Id) -> Option<String> {
    crate::db::setting(db, &folder_key(agent)).await.ok().flatten().filter(|f| !f.is_empty())
}

/// Whether the agent `agent` is the workspace's first agent, the one the server's configuration sets up.
pub async fn is_first(db: &crate::db::Db, agent: Id) -> bool {
    folder_of(db, agent).await.is_none()
}

/// The workspace as the agent `agent` works in it: the same, with the agent's own folders (see `Layout::for_agent`).
pub async fn state_for(state: &AppState, agent: Id) -> AppState {
    let folder = folder_of(&state.db, agent).await;
    AppState { layout: state.layout.for_agent(folder.as_deref()), ..state.clone() }
}

/// The workspace's agents, in the order they joined (those removed left out).
pub async fn all(state: &AppState) -> Vec<User> {
    match crate::auth::all_users(&state.db).await {
        Ok(users) => users.into_iter().filter(|u| u.is_agent && !u.removed).collect(),
        Err(e) => {
            tracing::error!("Could not list the agents: {e}");
            Vec::new()
        }
    }
}

/// The workspace's first agent's account, if an agent is configured and it has joined.
pub async fn first(state: &AppState) -> Option<User> {
    configured()?;
    let id = first_id(&state.db).await?;
    let found = crate::auth::user_by_id(&state.db, id).await.ok().flatten();
    found.filter(|u| u.is_agent && !u.removed)
}

/// The agent `agent` as configured: where its answers come from (the server's configuration, the same for every
/// agent), with its own handle and name, and the model and the effort the heads chose for it. None without an agent
/// configured, or for a removed agent.
pub async fn config_of(db: &crate::db::Db, agent: &User) -> Option<Agent> {
    if !agent.is_agent || agent.removed {
        return None;
    }
    let mut config = configured()?;
    config.username = agent.username.clone();
    config.name = agent.display_name.clone();
    chosen(&mut config, crate::harness::setting::of(db, Some(agent.id)).await);
    Some(config)
}

/// The agent `id` of this workspace, as any request names it: not found if it is no agent here (or was removed).
pub async fn agent_by_id(state: &AppState, id: Id) -> ApiResult<User> {
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent && !u.removed)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// Whether a username belongs to an agent (the default handle, and the one configured).
pub fn reserved(username: &str) -> bool {
    username == USERNAME || configured().is_some_and(|a| a.username == username)
}

/// Makes sure the agent's account exists, if an agent is configured. Returns whether it is in the workspace. Its name
/// is the one the admin chose, else the environment's.
async fn join_space(state: &AppState) -> bool {
    let Some(agent) = configured_in(&state.db).await else {
        if var("POLYBIUS_AGENT").is_some() {
            tracing::error!("POLYBIUS_AGENT is set but incomplete (see the README): no agent in the workspace");
        } else {
            tracing::info!("No agent configured (POLYBIUS_AGENT): no agent in the workspace");
        }
        return false;
    };
    let username = agent.username.clone();
    match user_where(&state.db, "username = ?1", username.as_str()).await {
        Ok(Some(user)) if user.is_agent && !is_first(&state.db, user.id).await => {
            tracing::error!("An agent made in the settings holds the handle {username}, so the configured agent cannot join");
            false
        }
        Ok(Some(user)) if user.is_agent => {
            if user.display_name != agent.name {
                let change = crate::accounts::Change { display_name: Some(&agent.name), ..Default::default() };
                if crate::accounts::change(&state.accounts, user.id, change).await.is_ok() {
                    let _ =
                        crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(user.id)).await;
                }
            }
            tracing::info!(
                "{} (@{username}) is in the workspace, answering through {:?}",
                agent.name,
                kind_name(&agent.backend)
            );
            true
        }
        Ok(Some(_)) => {
            tracing::error!("A person holds the username {username}, so the agent cannot join the workspace");
            false
        }
        Ok(None) => {
            // The handle changed: the workspace's first agent's account takes the new one, keeping its conversations
            // (the agents the heads made are not it).
            let mut firsts = Vec::new();
            for id in crate::accounts::agents_of(&state.accounts, state.workspace.id).await.unwrap_or_default() {
                if is_first(&state.db, id).await {
                    firsts.push(id);
                }
            }
            if let [only] = firsts.as_slice() {
                let change = crate::accounts::Change {
                    username: Some(&username),
                    display_name: Some(&agent.name),
                    ..Default::default()
                };
                if crate::accounts::change(&state.accounts, *only, change).await.is_ok()
                    && crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(*only))
                        .await
                        .is_ok()
                {
                    crate::signing::write_allowed_signers(state).await;
                    if let Ok(Some(user)) = user_where(&state.db, "username = ?1", username.as_str()).await {
                        state.live.send_all(Event::UserJoined(user));
                    }
                    tracing::info!("{} is now @{username}", agent.name);
                    return true;
                }
            }
            // A new agent of this workspace: its account is the installation's, its copy the workspace's.
            let created = match crate::accounts::add_agent(&state.accounts, state.workspace.id, &username, &agent.name).await {
                Ok(id) => crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await,
                Err(e) => Err(e),
            };
            if let Err(e) = created {
                tracing::error!("Could not create the agent's account: {e}");
                return false;
            }
            if let Ok(Some(user)) = user_where(&state.db, "username = ?1", username.as_str()).await {
                state.live.send_all(Event::UserJoined(user));
            }
            tracing::info!("{} (@{username}) joined the workspace", agent.name);
            true
        }
        Err(e) => {
            tracing::error!("Could not look up the agent's account: {e}");
            false
        }
    }
}

/// What a head sees of the agent `agent`: what it answers through, its harness, its model and effort and their
/// choices (through Polybius's own harness, its own provider: its kind, its address, a hint of its key; the models are
/// listed apart, see `models`), and whether it can work in the workspace. None without an agent configured.
pub async fn setup(state: &AppState, agent: &User) -> ApiResult<Option<AgentSetup>> {
    let Some(config) = config_of(&state.db, agent).await else { return Ok(None) };
    let first = is_first(&state.db, agent.id).await;
    let own = state_for(state, agent.id).await;
    let (model, effort, claude) = match &config.backend {
        Backend::ClaudeCode { model, effort, .. } => (model.clone(), effort.clone(), true),
        Backend::Anthropic { model, effort, .. } => (Some(model.clone()), effort.clone(), true),
        Backend::OpenAi { model, .. } => (Some(model.clone()), None, false),
    };
    let choices =
        |list: &[(&str, &str)]| list.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect();
    let problem = crate::work::unable(&own, &config).await;
    // (Claude Code is offered when configured; Polybius's own harness, Codex and Antigravity are always available.)
    let claude_configured = matches!(config.backend, Backend::ClaudeCode { .. });
    let choice = crate::harness::setting::of(&state.db, Some(agent.id)).await;
    let harness = choice.kind();
    let harnesses = Kind::ALL
        .into_iter()
        .filter(|kind| claude_configured || *kind != Kind::ClaudeCode)
        .map(|kind| HarnessChoice { id: kind.id().to_owned(), label: kind.name().to_owned() })
        .collect();
    // Through Polybius's harness: its own provider, the model chosen of those it lists, the efforts that model offers.
    let api = harness == Kind::Polybius;
    // (Codex and Antigravity: their own programs, signed in to their makers' accounts, see `harness::bridge`.)
    let bridged = crate::harness::bridge::tool_of(harness).is_some();
    let provider = if api { crate::providers::own(state, agent.id).await? } else { None };
    let (signed_in, can_sign_in) = if api {
        (true, false)
    } else if bridged {
        let signed = crate::work::signed_in_to(harness, "", &own.layout, &agent.username).await;
        let can = crate::work::harness_with_home(&own.layout, &agent.username, harness, &[]).is_ok();
        (signed, !signed && can)
    } else if let Backend::ClaudeCode { bin, .. } = &config.backend {
        let signed = crate::work::signed_in_to(harness, bin, &own.layout, &agent.username).await;
        let can = crate::work::claude_with_folder(bin, &own.layout, &agent.username, &[]).is_ok();
        (signed, !signed && can)
    } else {
        (true, false)
    };
    // Through Claude Code: the models its account is offered, as Claude Code lists them (see `claude_models`), the
    // chosen one (none: the default) and the efforts it takes.
    let through_claude = claude && !api && !bridged;
    let listed = match &config.backend {
        Backend::ClaudeCode { bin, .. } if through_claude && signed_in => {
            crate::claude_models::of(bin, &own.layout, &agent.username).await.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let in_use = crate::claude_models::offered(Some(&listed), (model.as_deref(), None)).0;
    let current = crate::claude_models::in_effect(&listed, in_use);
    let efforts: Vec<Choice> = if api {
        let offered = choice.facts.as_ref().map(|f| f.efforts.clone()).unwrap_or_default();
        offered.iter().map(|id| effort_choice(id)).collect()
    } else if bridged {
        efforts_of(harness).iter().map(|id| effort_choice(id)).collect()
    } else if let Some(efforts) = current.and_then(|m| m.efforts.as_ref()) {
        efforts.iter().map(|id| effort_choice(id)).collect()
    } else if claude {
        choices(&EFFORTS)
    } else {
        Vec::new()
    };
    let outdated =
        if through_claude { crate::claude_models::outdated(&listed, model.as_deref(), effort.as_deref()) } else { None };
    let kinds = crate::providers::KINDS
        .iter()
        .map(|k| polybius_protocol::ProviderKind {
            id: k.id.into(),
            label: k.label.into(),
            url: k.url.map(str::to_owned),
            needs_key: k.needs_key,
        })
        .collect();
    Ok(Some(AgentSetup {
        name: config.name.clone(),
        username: config.username.clone(),
        // (Through Polybius's harness, its answers come from an API, whatever the server's configuration says.)
        backend: if api {
            "an API, through Polybius's own harness"
        } else if bridged {
            harness.name()
        } else {
            kind_name(&config.backend)
        }
        .to_owned(),
        harness: harness.id().to_owned(),
        harnesses,
        provider_kind: provider.as_ref().map(|p| p.kind.clone()),
        provider_kinds: if api { kinds } else { Vec::new() },
        provider_url: provider.as_ref().map(|p| p.url.clone()),
        key_hint: provider.as_ref().and_then(|p| p.hint.clone()),
        // (Through Polybius's harness, only the model chosen for it: the environment's is a Claude model.)
        model: if api || bridged {
            choice.model.clone()
        } else if listed.is_empty() {
            model
        } else {
            // (None chosen, or one no longer offered: the default it works with.)
            Some(current.map_or(crate::claude_models::DEFAULT, |m| m.id.as_str()).to_owned())
        },
        effort: if api || bridged { choice.effort.clone() } else { effort },
        models: listed.iter().map(|m| Choice { id: m.id.clone(), label: m.label.clone() }).collect(),
        efforts,
        works: problem.is_none(),
        problem,
        signed_in,
        can_sign_in,
        // (Antigravity cannot be signed out headless.)
        can_sign_out: signed_in && !api && harness != Kind::Antigravity,
        account: harness.account().map(str::to_owned),
        outdated,
        id: agent.id,
        first,
    }))
}

/// The efforts a bridged harness offers: Codex's reasoning efforts (its most is `xhigh`), Antigravity's.
fn efforts_of(harness: Kind) -> Vec<&'static str> {
    let all = EFFORTS.iter().map(|(id, _)| *id);
    match harness {
        Kind::Codex => all.filter(|id| *id != "max").collect(),
        _ => all.collect(),
    }
}

/// An effort a model offers, as people read it (Claude's words where they are the same, else its own).
fn effort_choice(id: &str) -> Choice {
    let label = EFFORTS.iter().find(|(e, _)| *e == id).map_or_else(|| id.to_owned(), |(_, label)| (*label).to_owned());
    Choice { id: id.to_owned(), label }
}

/// `GET /api/agents/{id}/models` (a head): the models the agent's own provider lists (through Polybius's harness),
/// asked of its API with its key, those its harness cannot speak with yet apart, or why they could not be.
pub async fn models(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<polybius_protocol::ProviderModels>> {
    let agent = for_head(&state, &me, id).await?;
    let harness = crate::harness::setting::of(&state.db, Some(agent.id)).await.kind();
    if harness == Kind::Antigravity {
        let own = state_for(&state, agent.id).await;
        return Ok(Json(match antigravity_models(&own.layout, &agent.username).await {
            Ok(models) => polybius_protocol::ProviderModels { models, ..Default::default() },
            Err(problem) => polybius_protocol::ProviderModels { problem: Some(problem), ..Default::default() },
        }));
    }
    if harness == Kind::Codex {
        let problem = Some("Codex does not list its models here: type a model's name, or leave it blank for its default.".to_owned());
        return Ok(Json(polybius_protocol::ProviderModels { problem, ..Default::default() }));
    }
    if harness == Kind::ClaudeCode {
        let problem = Some("Claude Code's models are returned in the agent's setup.".to_owned());
        return Ok(Json(polybius_protocol::ProviderModels { problem, ..Default::default() }));
    }
    let Some(provider) = crate::providers::own(&state, agent.id).await? else {
        let problem = Some("Set its provider up first.".to_owned());
        return Ok(Json(polybius_protocol::ProviderModels { problem, ..Default::default() }));
    };
    Ok(Json(match catalog_of(&state, &provider).await {
        Ok(listed) => {
            let (models, unspoken): (Vec<_>, Vec<_>) = listed.into_iter().partition(|m| m.unspoken.is_empty());
            polybius_protocol::ProviderModels {
                models: models.into_iter().map(|m| Choice { id: m.id, label: m.label }).collect(),
                unspoken: unspoken
                    .into_iter()
                    .map(|m| polybius_protocol::UnspokenModel { id: m.id, label: m.label, apis: m.unspoken })
                    .collect(),
                problem: None,
            }
        }
        Err(problem) => polybius_protocol::ProviderModels { problem: Some(problem), ..Default::default() },
    }))
}

/// Parses `agy models` output (`<id>\t<label>` per line, ignoring status lines without a tab).
fn parse_antigravity_models(stdout: &str) -> Vec<Choice> {
    stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(id, label)| (id.trim(), label.trim()))
        .filter(|(id, _)| !id.is_empty())
        .map(|(id, label)| Choice { id: id.to_owned(), label: if label.is_empty() { id.to_owned() } else { label.to_owned() } })
        .collect()
}

/// Asks Antigravity (`agy models`, contained in the agent's own home) for the models its Google account offers.
async fn antigravity_models(layout: &crate::layout::Layout, agent: &str) -> Result<Vec<Choice>, String> {
    let mut command = crate::work::harness_with_home(layout, agent, Kind::Antigravity, &["models"])?;
    command.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(20), command.output())
        .await
        .map_err(|_| "Antigravity took too long to list its models".to_owned())?
        .map_err(|e| format!("Antigravity could not list its models ({e})"))?;
    if !output.status.success() {
        let problem = String::from_utf8_lossy(&output.stderr);
        let detail = problem.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("sign in to Google first").trim();
        return Err(detail.to_owned());
    }
    Ok(parse_antigravity_models(&String::from_utf8_lossy(&output.stdout)))
}

/// The models `provider` lists, with what it says of each.
async fn catalog_of(state: &AppState, provider: &crate::providers::Stored) -> Result<Vec<crate::providers::Listed>, String> {
    if provider.url.is_empty() {
        return Err("give its address first".into());
    }
    let key = provider.key(&state.layout).map_err(|e| {
        tracing::error!("Provider {}'s key could not be opened: {e}", provider.id);
        "its key cannot be opened on this server: give it again".to_owned()
    })?;
    crate::providers::catalog(&provider.kind, provider.kind().api, &provider.url, key.as_deref()).await
}

/// The agent's setup, as a request answers it.
async fn setup_of(state: &AppState, agent: &User) -> ApiResult<Json<AgentSetup>> {
    setup(state, agent).await?.map(Json).ok_or_else(|| ApiError::NotFound("There is no agent in this workspace.".into()))
}

/// The agent `id`, for a head.
async fn for_head(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    agent_by_id(state, id).await
}

/// What signing the agent `agent` in or out takes (an admin: its account is the server's): the harness whose account it
/// signs in to, the server's Claude Code program (for an agent on Claude Code) and the workspace as it works in it; an
/// error if it works through an API.
async fn signing(state: &AppState, me: &User, agent: &User) -> ApiResult<(Kind, String, AppState)> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::SignInAgent).await?;
    let Some(config) = config_of(&state.db, agent).await else {
        return Err(ApiError::NotFound("There is no agent in this workspace.".into()));
    };
    let kind = crate::harness::setting::of(&state.db, Some(agent.id)).await.kind();
    match (kind, &config.backend) {
        (Kind::Polybius, _) => Err(ApiError::BadRequest("The agent works through an API: it has nothing to sign in to.".into())),
        (Kind::Codex | Kind::Antigravity, _) => Ok((kind, String::new(), state_for(state, agent.id).await)),
        (Kind::ClaudeCode, Backend::ClaudeCode { bin, .. }) => Ok((kind, bin.clone(), state_for(state, agent.id).await)),
        (Kind::ClaudeCode, _) => Err(ApiError::BadRequest("The agent works through an API: it has nothing to sign in to.".into())),
    }
}

/// `POST /api/agents/{id}/sign-in`: starts signing an agent in to its harness's account (Claude, ChatGPT for Codex,
/// Google for Antigravity); answers the page to sign in on, and for Codex the code to enter there.
pub async fn sign_in_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentSignIn>> {
    let agent = agent_by_id(&state, id).await?;
    let (kind, bin, own) = signing(&state, &me, &agent).await?;
    let page = crate::work::start_sign_in(kind, &bin, &own.layout, &agent).await.map_err(|e| ApiError::Conflict(e.into()))?;
    Ok(Json(AgentSignIn { url: page.url, code: page.code }))
}

/// `POST /api/agents/{id}/sign-in/code`: finishes an agent's sign-in with the code from its account's page (none for
/// Codex, whose code was entered on OpenAI's page).
pub async fn sign_in_agent_code(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<AgentCode>,
) -> ApiResult<Json<AgentSetup>> {
    let agent = agent_by_id(&state, id).await?;
    let (_, bin, own) = signing(&state, &me, &agent).await?;
    crate::work::finish_sign_in(&bin, &own.layout, &agent, &form.code).await.map_err(|e| ApiError::BadRequest(e.into()))?;
    crate::claude_models::forget(&own.layout);
    crate::limits::forget(agent.id).await;
    tracing::info!("{} signed {} in to its account", me.username, agent.username);
    setup_of(&state, &agent).await
}

/// `DELETE /api/agents/{id}/sign-in`: gives up an agent's sign-in under way.
pub async fn cancel_agent_sign_in(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<()> {
    let agent = agent_by_id(&state, id).await?;
    signing(&state, &me, &agent).await?;
    crate::work::cancel_sign_in(agent.id).await;
    Ok(())
}

/// `POST /api/agents/{id}/sign-out`: signs an agent out of its harness's account.
pub async fn sign_out_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentSetup>> {
    let agent = agent_by_id(&state, id).await?;
    let (kind, bin, own) = signing(&state, &me, &agent).await?;
    crate::work::sign_out(kind, &bin, &own.layout, &agent.username).await.map_err(|e| ApiError::Conflict(e.into()))?;
    crate::claude_models::forget(&own.layout);
    crate::limits::forget(agent.id).await;
    tracing::info!("{} signed {} out of its account", me.username, agent.username);
    setup_of(&state, &agent).await
}

/// Sets the agent `agent`'s model and effort, each if given (empty: back to the default), in its harness's setting
/// (see `harness::setting`). Claude Code on a Claude backend takes a model its account is offered and an effort that
/// model takes, as Claude Code lists them (`claude_models`; none listed: any Claude model's full name, and one of
/// `EFFORTS`); Polybius's harness, a model its provider lists (with what it says
/// of it; never one it lists as speaking no API the harness speaks) or another by its name there, and an effort that
/// model offers; another backend, any model it names.
pub async fn choose(
    state: &AppState,
    agent: &User,
    model: Option<&str>,
    effort: Option<&str>,
) -> ApiResult<()> {
    let config = config_of(&state.db, agent)
        .await
        .ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    choose_with(state, agent, &config.backend, model, effort).await
}

/// `choose`, for an agent answering through `backend`.
async fn choose_with(
    state: &AppState,
    agent: &User,
    backend: &Backend,
    model: Option<&str>,
    effort: Option<&str>,
) -> ApiResult<()> {
    let choice = crate::harness::setting::of(&state.db, Some(agent.id)).await;
    let api = choice.kind() == Kind::Polybius;
    let bridged = crate::harness::bridge::tool_of(choice.kind()).is_some();
    let claude = !matches!(backend, Backend::OpenAi { .. }) && !api && !bridged;
    // (Claude Code's default, named: no model chosen.)
    let model = model.map(str::trim).map(|m| if claude && m == crate::claude_models::DEFAULT { "" } else { m });
    // Through Claude Code, the models its account is offered, as it lists them (none known: any Claude model's name).
    let listed = match backend {
        Backend::ClaudeCode { bin, .. } if claude && (model.is_some() || effort.is_some()) => {
            let own = state_for(state, agent.id).await;
            crate::claude_models::of(bin, &own.layout, &agent.username).await.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if let Some(model) = model {
        // (One its account is offered, as Claude Code lists it, whatever its characters; else a sane name.)
        let listed_here = claude && listed.iter().any(|m| m.id == model);
        let sane = model.len() <= 100 && model.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-@".contains(c));
        let fits = !claude
            || if listed.is_empty() {
                model.starts_with("claude-")
            } else {
                crate::claude_models::in_effect(&listed, Some(model)).is_some()
            };
        if !model.is_empty() && !listed_here && !(sane && fits) {
            return Err(ApiError::BadRequest(words("{model} is not a model the agent can use.").with("model", model)));
        }
    }
    // (Through Claude Code, the model in effect once this is set, and the efforts it takes, when listed and said.)
    let in_use = crate::claude_models::offered(Some(&listed), (model.or(choice.model.as_deref()), None)).0;
    let takes = crate::claude_models::in_effect(&listed, in_use).and_then(|m| m.efforts.clone());
    // Through Polybius's harness, what its provider says of the model (none if it does not list it).
    let facts = match (api, model) {
        (true, Some(model)) if !model.is_empty() => {
            let provider = crate::providers::own(state, agent.id)
                .await?
                .ok_or_else(|| ApiError::BadRequest("Set the agent's provider up first.".into()))?;
            let listed = catalog_of(state, &provider).await.unwrap_or_default();
            let found = listed.into_iter().find(|m| m.id == model);
            if let Some(unspoken) = found.as_ref().filter(|m| !m.unspoken.is_empty()) {
                return Err(ApiError::BadRequest(
                    words("{model} speaks only APIs Polybius's harness does not speak yet ({apis}).")
                        .with("model", model)
                        .with("apis", unspoken.unspoken.join(", ")),
                ));
            }
            Some(found.map(|m| m.facts).unwrap_or_default())
        }
        _ => None,
    };
    if let Some(effort) = effort.map(str::trim)
        && !effort.is_empty()
    {
        let offered: Vec<String> = match (&facts, api) {
            (Some(facts), _) => facts.efforts.clone(),
            (None, true) => choice.facts.as_ref().map(|f| f.efforts.clone()).unwrap_or_default(),
            (None, false) if claude => takes.clone().unwrap_or_else(|| EFFORTS.iter().map(|(e, _)| (*e).to_owned()).collect()),
            (None, false) if bridged => efforts_of(choice.kind()).into_iter().map(str::to_owned).collect(),
            (None, false) => Vec::new(),
        };
        if !offered.iter().any(|e| e == effort) {
            return Err(ApiError::BadRequest(if api {
                words("This model offers no effort {effort}.").with("effort", effort)
            } else if choice.kind() == Kind::Codex {
                words("Codex's effort is low, medium, high or xhigh (extra).")
            } else if takes.is_some() {
                words("This model offers no effort {effort}.").with("effort", effort)
            } else {
                words("The effort is low, medium, high, xhigh (extra) or max.")
            }));
        }
    }
    if model.is_none() && effort.is_none() {
        return Ok(());
    }
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if let Some(model) = model {
            choice.model = Some(model.to_owned());
            // (A Claude model with the effort it takes, if the one before is among them.)
            if let Some(takes) = &takes
                && choice.effort.as_ref().is_some_and(|e| !takes.contains(e))
                && effort.is_none()
            {
                choice.effort = None;
            }
            // (A model of an API with the effort it offers, if the one before is among them.)
            if let Some(facts) = &facts
                && choice.effort.as_ref().is_some_and(|e| !facts.efforts.contains(e))
                && effort.is_none()
            {
                choice.effort = None;
            }
            choice.facts = facts;
        }
        if let Some(effort) = effort {
            choice.effort = Some(effort.trim().to_owned());
        }
    })
    .await
}

/// Sets the harness the agent `agent` works through (one of `harness::Kind::ALL`), in its harness's setting. Only an
/// agent that works in the workspace (on Claude Code's backend) has one. A new harness starts with its own default
/// model and effort (through Polybius's, a model of its own provider's, set up next), and its sessions anew (one
/// harness cannot carry on another's).
pub async fn choose_harness(state: &AppState, agent: &User, harness: &str) -> ApiResult<()> {
    let config = config_of(&state.db, agent)
        .await
        .ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    let kind = choose_harness_with(state, agent, &config.backend, harness).await?;
    // (Codex's and Antigravity's own programs come with Polybius's tools: installed once an agent works through them.)
    if let Some(tool) = crate::harness::bridge::tool_of(kind) {
        crate::tools::install_soon(&state.layout, tool);
    }
    Ok(())
}

/// `choose_harness`, for an agent answering through `backend`.
async fn choose_harness_with(state: &AppState, agent: &User, backend: &Backend, harness: &str) -> ApiResult<Kind> {
    let kind = harness_for(backend, harness)?;
    let mut changed = false;
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if choice.kind() != kind {
            changed = true;
            choice.model = None;
            choice.effort = None;
            choice.facts = None;
        }
        choice.harness = Some(kind.id().to_owned());
    })
    .await?;
    if changed {
        crate::work::cancel_sign_in(agent.id).await;
        crate::context::reset_session(state, agent.id).await;
        // (Its compaction mark, its new harness's default.)
        crate::context::forget_mark(&state.db, agent.id).await;
        tracing::info!("{} switched harness to {}: its session starts anew", agent.username, kind.name());
    }
    Ok(kind)
}

/// Sets the agent `agent`'s own provider up, through Polybius's harness (as a head `me` gives it): its kind, its
/// address and its key, each only if given (see `providers::set_own`). Another kind takes another model.
pub async fn set_provider(
    state: &AppState,
    me: &User,
    agent: &User,
    kind: Option<&str>,
    url: Option<&str>,
    key: Option<&str>,
) -> ApiResult<()> {
    let choice = crate::harness::setting::of(&state.db, Some(agent.id)).await;
    if choice.kind() != Kind::Polybius {
        return Err(ApiError::BadRequest("Only an agent working through an API (Polybius) has a provider.".into()));
    }
    let own = crate::providers::own(state, agent.id).await?;
    let before = own.as_ref().map(|p| p.kind.clone());
    crate::providers::set_own(state, me, agent, own, kind, url, key).await?;
    let after = crate::providers::own(state, agent.id).await?.map(|p| p.kind);
    tracing::info!("{} set up {}'s provider ({})", me.username, agent.username, after.as_deref().unwrap_or("?"));
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if before != after {
            choice.model = None;
            choice.effort = None;
            choice.facts = None;
        }
    })
    .await
}

/// The harness `harness` names, if an agent answering through `backend` can work through it.
fn harness_for(backend: &Backend, harness: &str) -> ApiResult<Kind> {
    let Some(kind) = Kind::of(harness) else {
        return Err(ApiError::BadRequest(words("{harness} is not a harness Polybius knows.").with("harness", harness.trim())));
    };
    if kind == Kind::ClaudeCode && !matches!(backend, Backend::ClaudeCode { .. }) {
        return Err(ApiError::BadRequest("The agent answers through an API: it works through no Claude Code harness.".into()));
    }
    Ok(kind)
}

/// A head's (`me`) choices for the agent `agent`: its harness, its provider (through Polybius's harness), its model,
/// how hard it thinks, what it may do on its own and who approves what it asks (the last for every agent of the
/// workspace).
async fn edit_agent(state: &AppState, me: &User, agent: &User, form: &EditAgent) -> ApiResult<Json<AgentSetup>> {
    if let Some(harness) = form.harness.as_deref() {
        choose_harness(state, agent, harness).await?;
    }
    if form.provider_kind.is_some() || form.provider_url.is_some() || form.key.is_some() {
        let given = |v: &Option<String>| v.as_deref().map(str::to_owned);
        let (kind, url, key) = (given(&form.provider_kind), given(&form.provider_url), given(&form.key));
        set_provider(state, me, agent, kind.as_deref(), url.as_deref(), key.as_deref()).await?;
    }
    choose(state, agent, form.model.as_deref(), form.effort.as_deref()).await?;
    setup_of(state, agent).await
}

/// `GET /api/agents/{id}/setup`: an agent, as a head sees it.
pub async fn view_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentSetup>> {
    let agent = for_head(&state, &me, id).await?;
    setup_of(&state, &agent).await
}

/// `PUT /api/agents/{id}/setup`: a head chooses an agent's harness, its model, how hard it thinks, what it may do on
/// its own and who approves what it asks.
pub async fn edit_setup(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<EditAgent>,
) -> ApiResult<Json<AgentSetup>> {
    let agent = for_head(&state, &me, id).await?;
    edit_agent(&state, &me, &agent, &form).await
}

// Making, renaming and removing agents (the heads).

/// An agent's name, as given: at most 64 characters, none a control character, not empty.
fn clean_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("A name is 1 to 64 characters, none of them a control character.".into()));
    }
    Ok(name.to_owned())
}

/// An agent's handle, as given: 2 to 32 lowercase letters, digits, dots, hyphens and underscores, not starting with a
/// dot, and free: no one on the server, and no agent of any workspace, has it (one given up is free at once), nor is it
/// the configured agent's (but to the first agent, `except`) or Polybius's own.
async fn free_handle(state: &AppState, raw: &str, except: Option<Id>) -> ApiResult<String> {
    let handle = raw.trim().trim_start_matches('@').to_lowercase();
    let valid = handle.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !(2..=32).contains(&handle.chars().count()) || !valid || handle.starts_with('.') {
        return Err(ApiError::BadRequest(
            "A handle is 2 to 32 characters: lowercase letters, digits, dots, hyphens and underscores.".into(),
        ));
    }
    // (The configured handle stays the first agent's to take back.)
    let first = match except {
        Some(id) => is_first(&state.db, id).await,
        None => false,
    };
    let configured = !first && (handle == USERNAME || configured().is_some_and(|a| a.username == handle));
    // (Polybius's own is no one else's, see `auth::OWN_HANDLE`.)
    let configured = configured || handle == crate::auth::OWN_HANDLE;
    let taken = crate::accounts::username_taken(&state.accounts, &handle, except).await?
        || user_where(&state.db, "username = ?1", handle.as_str()).await?.is_some_and(|u| Some(u.id) != except);
    if configured || taken {
        return Err(ApiError::Conflict(words("The handle {handle} is taken.").with("handle", handle)));
    }
    Ok(handle)
}

/// A folder name for a new agent's own folders, from its handle: one no other agent of the workspace has, nor the
/// first agent's, nor anything already there.
async fn free_folder(state: &AppState, handle: &str) -> String {
    let mut taken: Vec<String> =
        vec![USERNAME.to_owned(), crate::layout::default_agent(), state.layout.first_agent().to_owned()];
    for agent in crate::auth::all_users(&state.db).await.unwrap_or_default().iter().filter(|u| u.is_agent) {
        if let Some(folder) = folder_of(&state.db, agent.id).await {
            taken.push(folder);
        }
    }
    let base = handle.replace('.', "-");
    let mut folder = base.clone();
    let mut n = 2;
    while taken.contains(&folder) || std::fs::symlink_metadata(state.layout.agents().join(&folder)).is_ok() {
        folder = format!("{base}-{n}");
        n += 1;
    }
    folder
}

/// Makes another agent in the workspace (a head): its account with the name and handle given, its own folders (named
/// after its handle, see `Layout::for_agent`), the harness given (Claude Code by default), Polybius's memory, and a
/// direct conversation with everyone. It answers from where the server's configuration says, as the first agent does,
/// and signs in to its harness's account in the settings (or is given a provider there). Answers its account.
pub async fn create(state: &AppState, me: &User, form: &polybius_protocol::NewAgent) -> ApiResult<User> {
    make(state, me, form, configured().map(|a| a.backend)).await
}

/// `create`, the agents answering through `backend` (none: no agent is configured).
pub(crate) async fn make(
    state: &AppState,
    me: &User,
    form: &polybius_protocol::NewAgent,
    backend: Option<Backend>,
) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    let Some(backend) = backend else {
        return Err(ApiError::BadRequest(
            "No agent can be made here: the server's configuration sets up no agent (POLYBIUS_AGENT).".into(),
        ));
    };
    let name = clean_name(&form.name)?;
    let harness = match form.harness.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        Some(harness) => Some(harness_for(&backend, harness)?),
        None => None,
    };
    let user = {
        let _gate = state.writes.lock().await;
        let handle = free_handle(state, &form.username, None).await?;
        let folder = free_folder(state, &handle).await;
        let id = crate::accounts::add_agent(&state.accounts, state.workspace.id, &handle, &name).await?;
        // (Its folder first: the agent is never seen without it, as if it were the first agent.)
        crate::db::set_setting(&state.db, &folder_key(id), Some(&folder)).await?;
        crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await?;
        // Its own choices from the start, so it can be talked to at once: through Claude, the model and effort the
        // server's configuration names, else Claude Code's default model and the default effort.
        let claude = matches!(backend, Backend::ClaudeCode { .. }) && harness.is_none_or(|k| k == Kind::ClaudeCode);
        let (model, effort) = backend.chosen();
        let choice = crate::harness::setting::Choice {
            harness: harness.map(|k| k.id().to_owned()),
            // (No model named: Claude Code's default, whichever it is when the agent works.)
            model: model.filter(|_| claude).map(str::to_owned),
            effort: claude.then(|| effort.unwrap_or(DEFAULT_EFFORT).to_owned()),
            ..Default::default()
        };
        crate::harness::setting::keep(&state.db, id, choice).await?;
        crate::auth::user_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?
    };
    state.live.send_all(Event::UserJoined(user.clone()));
    crate::drafts::know_agents(state).await;
    for person in crate::auth::all_users(&state.db).await?.into_iter().filter(|u| !u.is_agent) {
        open_direct_between(state, &user, person.id).await;
    }
    // (Codex's and Antigravity's own programs come with Polybius's tools: installed once an agent is made for them.)
    if let Some(tool) = harness.and_then(crate::harness::bridge::tool_of) {
        crate::tools::install_soon(&state.layout, tool);
    }
    // Its wake-ups, off until a head turns them on, followed from now on.
    crate::wakeups::start_agent(state, &user);
    tracing::info!("{} made the agent {} (@{})", me.username, user.display_name, user.username);
    Ok(user)
}

/// Another agent made by the head `head` with the handle `handle` (its name the same), as if an agent were configured:
/// for the tests of what each agent has of its own.
#[cfg(test)]
pub(crate) async fn another(state: &AppState, head: &User, handle: &str) -> User {
    let form = polybius_protocol::NewAgent { name: handle.into(), username: handle.into(), harness: None };
    let backend = Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
    make(state, head, &form, Some(backend)).await.unwrap()
}

/// Changes an agent's handle (a head), the first agent's too (`POLYBIUS_AGENT_USERNAME` only gave it its first). Its
/// folders, its memory, its sessions and its rights stay, all kept by its id; every message mentioning it reads with
/// its new handle, and the old one is free for anyone at once (see `mentions`).
pub async fn rename(state: &AppState, me: &User, agent: &User, form: &polybius_protocol::RenameAgent) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    // (The first agent's id is kept before its handle changes, so that it is still found by it.)
    let _ = first_id(&state.db).await;
    let user = {
        let _gate = state.writes.lock().await;
        let handle = free_handle(state, &form.username, Some(agent.id)).await?;
        if handle != agent.username {
            let change = crate::accounts::Change { username: Some(&handle), ..Default::default() };
            crate::accounts::change(&state.accounts, agent.id, change).await?;
            crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(agent.id)).await?;
            crate::signing::write_allowed_signers(state).await;
        }
        crate::auth::user_by_id(&state.db, agent.id).await?.ok_or(ApiError::Internal)?
    };
    state.live.send_all(Event::UserUpdated(user.clone()));
    tracing::info!("{} renamed the agent @{} @{}", me.username, agent.username, user.username);
    Ok(user)
}

/// Removes an agent made in the settings (a head; the first agent is the server's configuration's): its work is stopped
/// and its sessions closed (what they did comes in onto branches of their own), its memory erased if asked (else kept,
/// by its id), its own provider removed, and it is no longer a party: its handle is free again, and its messages keep their author.
pub async fn remove(state: &AppState, me: &User, agent: &User, erase_memory: bool) -> ApiResult<()> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    if is_first(&state.db, agent.id).await {
        return Err(ApiError::BadRequest(
            "This agent is the server's configuration's (POLYBIUS_AGENT): it is removed there, not here.".into(),
        ));
    }
    crate::wakeups::stop_agent(state, agent.id);
    crate::work::end_agent_work(agent.id, &me.display_name, std::time::Duration::from_secs(60)).await;
    if erase_memory {
        crate::memory::erase_all(&state.db, agent.id).await?;
    }
    // Its own provider goes with it (its key with it; else as the server starts next, see `providers::settle`).
    if let Err(e) = crate::providers::remove_own(state, agent.id).await {
        tracing::warn!("{}'s provider could not be removed: {e:?}", agent.username);
    }
    {
        let _gate = state.writes.lock().await;
        crate::accounts::remove_agent(&state.accounts, &state.db, state.workspace.id, agent.id).await?;
        crate::signing::write_allowed_signers(state).await;
        // Out of every channel (its direct conversations stay, read only, with what was said there).
        let channels = crate::chat::all_channels(&state.db).await?;
        for channel in channels.into_iter().filter(|c| c.kind == ChannelKind::Channel && c.members.contains(&agent.id)) {
            state
                .db
                .conn()
                .await
                .execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (channel.id, agent.id))
                .await?;
            if let Some(channel) = crate::chat::channel_by_id(&state.db, channel.id).await? {
                state.live.send(crate::chat::audience(&channel), Event::ChannelUpdated(channel));
            }
        }
    }
    if let Some(user) = crate::auth::user_by_id(&state.db, agent.id).await? {
        state.live.send_all(Event::UserUpdated(user));
    }
    tracing::info!(
        "{} removed the agent @{} (memory {})",
        me.username,
        agent.username,
        if erase_memory { "erased" } else { "kept" }
    );
    Ok(())
}

/// `POST /api/agents`: a head makes another agent.
pub async fn create_route(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<polybius_protocol::NewAgent>,
) -> ApiResult<Json<User>> {
    crate::error::to_completion(async move { create(&state, &me, &form).await.map(Json) }).await
}

/// `PATCH /api/agents/{id}`: a head changes an agent's handle.
pub async fn rename_route(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<polybius_protocol::RenameAgent>,
) -> ApiResult<Json<User>> {
    let agent = agent_by_id(&state, id).await?;
    rename(&state, &me, &agent, &form).await.map(Json)
}

/// `POST /api/agents/{id}/remove`: a head removes an agent made in the settings, its memory kept or erased.
pub async fn remove_route(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<polybius_protocol::RemoveAgent>,
) -> ApiResult<()> {
    let agent = agent_by_id(&state, id).await?;
    crate::error::to_completion(async move { remove(&state, &me, &agent, form.erase_memory).await }).await
}

fn kind_name(backend: &Backend) -> &'static str {
    match backend {
        Backend::ClaudeCode { .. } => "Claude Code",
        Backend::Anthropic { .. } => "the Claude API",
        Backend::OpenAi { .. } => "an OpenAI-compatible API",
    }
}

/// Whether a message asks for the agent: any message in a direct conversation with it, or a mention of `@username` in
/// a channel it is a member of. A mention elsewhere does not reach it: it can neither read nor answer there (in a
/// direct conversation between people, or a channel it is not in: a mention never makes it a member, only a channel's
/// leads or a head do, in the channel's settings).
pub(crate) fn addressed(body: &str, channel: &Channel, agent: Id, username: &str) -> bool {
    channel.members.contains(&agent) && (channel.kind == ChannelKind::Direct || mentions(body, username))
}

/// Whether an edit from `before` to `after` newly asks for the agent: only in a channel it is a member of, when the
/// mention of `@username` is new. A direct conversation is left out: every message there already asks it.
pub(crate) fn newly_addressed(before: &str, after: &str, channel: &Channel, agent: Id, username: &str) -> bool {
    channel.kind == ChannelKind::Channel
        && channel.members.contains(&agent)
        && !mentions(before, username)
        && mentions(after, username)
}

/// Makes sure the configured agent is in the workspace, and that everyone has a direct conversation with every agent.
/// Returns whether the configured agent is.
pub async fn ensure(state: &AppState) -> bool {
    if !join_space(state).await {
        return false;
    }
    // (Its drafts show to everyone, and it reads the people's.)
    crate::drafts::know_agents(state).await;
    let people = match crate::auth::all_users(&state.db).await {
        Ok(users) => users.into_iter().filter(|u| !u.is_agent).collect::<Vec<_>>(),
        Err(e) => {
            tracing::error!("Could not list the people for the agent's conversations: {e}");
            return true;
        }
    };
    for person in people {
        open_direct_with(state, person.id).await;
    }
    true
}

/// Opens the direct conversation between each agent and `user_id` that is not open yet, if an agent is configured, so
/// every agent is in everyone's sidebar.
pub async fn open_direct_with(state: &AppState, user_id: Id) {
    if configured().is_none() {
        return;
    }
    for agent in all(state).await {
        open_direct_between(state, &agent, user_id).await;
    }
}

/// Opens the direct conversation between `agent` and `user_id`, if it is not open yet.
async fn open_direct_between(state: &AppState, agent: &User, user_id: Id) {
    let _gate = state.writes.lock().await;
    match crate::chat::direct_between(state, user_id, agent.id).await {
        Ok((_, true)) => tracing::info!("Opened {}'s conversation with user {user_id}", agent.display_name),
        Ok((_, false)) => {}
        Err(e) => tracing::error!("Could not open {}'s conversation with user {user_id}: {e}", agent.username),
    }
}

/// Called after every message posted by a person: each agent it asks for answers in the background (in a direct
/// conversation, its agent; in a channel, each agent it mentions, and none it does not). The request is kept until
/// its answer is posted (see `pending`).
pub fn consider(state: &AppState, channel: &Channel, message: &Message, author: &User) {
    ask_if(state, channel, message, author, |agent, channel, message| {
        addressed(&message.body, channel, agent.id, &agent.username)
    });
}

/// Called after every edit by a person: an edit that newly mentions an agent in a channel asks it, as a new message
/// mentioning it would. In a direct conversation every message already asks it, and an edit there reaches the session
/// working on it (see `edited_since`); an edit of a message that already mentioned it asks nothing more. An edit that
/// asks nothing is told to it, if the message was addressed to it and it had read it (see `message_edits::notice`).
pub fn consider_edit(state: &AppState, channel: &Channel, before: &str, message: &Message, author: &User) {
    let before = before.to_owned();
    ask_if(state, channel, message, author, move |agent, channel, message| {
        newly_addressed(&before, &message.body, channel, agent.id, &agent.username)
    });
}

/// Called after an agent posted or sent a message with its workspace tools, for `asker` (whom its work is for): each
/// other agent the message addresses (the other agent of a direct conversation, each agent it mentions in a channel)
/// is asked, as a person's message would ask it, and works for that same person, with their rights (see `asker_of`).
/// Agents keep from waking each other without end by their own judgement; a loose net (see `wake_allowed`) only stops
/// a fault. With `wake` false (a message that needs no answer), each is only told of it, in its session there: into
/// its turn under way, else with its next input, never a turn of its own (see `work::note_for`).
pub fn consider_from_agent(state: &AppState, message: &Message, asker: &User, wake: bool) {
    if configured().is_none() || asker.is_agent {
        return;
    }
    let (state, message, asker) = (state.clone(), message.clone(), asker.id);
    tokio::spawn(async move {
        let channel = match crate::chat::channel_by_id(&state.db, message.channel_id).await {
            Ok(Some(channel)) => channel,
            _ => return,
        };
        // (Its writer: the agent, also when it wrote in its asker's name.)
        let writer = message.via.map_or(message.author_id, |via| via.agent_id);
        for agent in all(&state).await {
            if agent.id == message.author_id
                || agent.id == writer
                || !addressed(&message.body, &channel, agent.id, &agent.username)
            {
                continue;
            }
            if !wake {
                let place = (channel.id, message.thread_root);
                let said = no_answer_words(&state, &channel, &message).await;
                crate::work::note_for(&state, place, agent.id, asker, &said).await;
                continue;
            }
            if !wake_allowed(writer, agent.id) {
                tracing::warn!(
                    "Agent {} has woken {} {AGENT_WAKES} times within the hour: message {} does not wake it",
                    writer,
                    agent.username,
                    message.id
                );
                continue;
            }
            tokio::spawn(ask(state.clone(), agent, channel.clone(), message.clone(), asker));
        }
    });
}

/// What an agent is told of a message from another agent that needs no answer: who wrote, where, and how to read it.
async fn no_answer_words(state: &AppState, channel: &Channel, message: &Message) -> String {
    let author = crate::auth::user_by_id(&state.db, message.author_id).await.ok().flatten();
    let who = author.as_ref().map_or_else(|| "Another agent".to_owned(), |a| format!("{} (@{})", a.display_name, a.username));
    let from = match (channel.kind, &author) {
        (ChannelKind::Direct, Some(a)) => format!("@{}", a.username),
        _ => format!("#{}", channel.name),
    };
    let thread = message.thread_root.map(|t| format!(", \"thread\": \"{t}\"")).unwrap_or_default();
    format!(
        "{who} wrote to you (message {id}), saying it needs no answer: it starts no turn of yours. Read it when it suits \
         you with `read`: {{\"from\": \"{from}\", \"new\": true{thread}}}.",
        id = message.id
    )
}

/// How many times one agent may wake another within `AGENT_WAKE_WINDOW`: far more than any exchange needs, so it only
/// stops two agents caught answering each other by a fault.
const AGENT_WAKES: usize = 30;
const AGENT_WAKE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);

/// The times one agent woke another, oldest first, within the window.
type Wakes = std::collections::VecDeque<std::time::Instant>;

/// When each agent last woke each other agent, by (from, to), within the window.
static WAKES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(Id, Id), Wakes>>> =
    std::sync::LazyLock::new(Default::default);

/// Whether the agent `from` may wake the agent `to` now (and counts it if so).
fn wake_allowed(from: Id, to: Id) -> bool {
    let mut wakes = WAKES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    may_wake(wakes.entry((from, to)).or_default(), std::time::Instant::now())
}

/// Whether one more wake fits in `log` (the wakes within the window, oldest first) at `now`; counts it if so.
fn may_wake(log: &mut Wakes, now: std::time::Instant) -> bool {
    while log.front().is_some_and(|at| now.duration_since(*at) >= AGENT_WAKE_WINDOW) {
        log.pop_front();
    }
    if log.len() >= AGENT_WAKES {
        return false;
    }
    log.push_back(now);
    true
}

/// Whom the work a message asks for is for: its author, or, for a message an agent wrote with its workspace tools,
/// whom that agent's work was for then (its `agent_posts` record), so an agent asked by another works with that
/// person's rights, never with an agent's.
pub(crate) async fn asker_of(state: &AppState, message: &Message) -> Result<User, String> {
    let user = |id| async move {
        crate::auth::user_by_id(&state.db, id).await.map_err(|e| e.to_string())?.ok_or_else(|| "the asker left".to_owned())
    };
    let author = user(message.author_id).await?;
    if !author.is_agent {
        return Ok(author);
    }
    let asked_by = {
        let conn = state.db.conn().await;
        match conn.query("SELECT asked_by FROM agent_posts WHERE message_id = ?1", [message.id]).await {
            Ok(mut rows) => match rows.next().await {
                Ok(Some(row)) => row.id(0).ok(),
                _ => None,
            },
            Err(_) => None,
        }
    };
    match asked_by {
        Some(id) => user(id).await,
        None => Ok(author),
    }
}

/// Each agent `asks` says the message asks for answers it in the background, if the author is a person.
fn ask_if<F>(state: &AppState, channel: &Channel, message: &Message, author: &User, asks: F)
where
    F: Fn(&User, &Channel, &Message) -> bool + Send + 'static,
{
    // Without a configuration (removed since the agents joined), they stay quiet rather than answer with errors.
    if configured().is_none() || author.is_agent {
        return;
    }
    let (state, channel, message) = (state.clone(), channel.clone(), message.clone());
    tokio::spawn(async move {
        for agent in all(&state).await {
            if asks(&agent, &channel, &message) {
                let asker = message.author_id;
                tokio::spawn(ask(state.clone(), agent, channel.clone(), message.clone(), asker));
            }
        }
    });
}

/// The agent `agent` answers `message`, in a conversation it is a member of (see `addressed`); the request is kept
/// until its answer is posted.
async fn ask(state: AppState, agent: User, channel: Channel, message: Message, asker: Id) {
    let Some(config) = config_of(&state.db, &agent).await else { return };
    if !channel.members.contains(&agent.id) {
        return;
    }
    crate::pending::accept(&state.db, message.id, place_of(&channel, &message), asker, agent.id).await;
    carry(&state, &config, &agent, channel, message, false).await;
}

/// Where the agent answers a message: in a channel, the message's thread; in a direct conversation, where it is.
pub(crate) fn place_of(channel: &Channel, message: &Message) -> crate::jobs::Place {
    let thread_root = match channel.kind {
        ChannelKind::Channel => Some(message.thread_root.unwrap_or(message.id)),
        ChannelKind::Direct => message.thread_root,
    };
    (channel.id, thread_root)
}

/// The agent answers a request kept (see `pending`): it works in the workspace if it can, otherwise it talks. The
/// request is forgotten once its answer is posted, unless a restart cut it short (it runs again after the restart).
/// `again`: a restart cut it short before.
async fn carry(state: &AppState, config: &Agent, agent: &User, channel: Channel, message: Message, again: bool) {
    // (In its own folders: its home, its sign-in, its sessions, its copies.)
    let state = &state_for(state, agent.id).await;
    let message = with_transcripts(state, message).await;
    let place = place_of(&channel, &message);
    let thinking = |active| Event::Thinking { channel_id: place.0, thread_root: place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(&channel), thinking(true));
    // It works in the workspace if it can (from a channel or a direct conversation alike); otherwise it talks.
    let unable = crate::work::unable(state, config).await;
    let harness = crate::harness::setting::of(&state.db, Some(agent.id)).await.kind();
    let worked = match &unable {
        None => {
            // Its members see how the work goes, and the admin may stop it.
            let asker = asker_of(state, &message).await.map_or(message.author_id, |asker| asker.id);
            let job = crate::jobs::Job::begin(state, &channel, place, agent.id, asker);
            match crate::work::resident_work(state, config, agent, &channel, &message, job, again).await {
                // The agent's session answers, as each turn ends, and forgets the request then.
                Ok(None) => return,
                Ok(Some(done)) => Some(Ok(done)),
                Err(problem) => Some(Err(problem)),
            }
        }
        // Only a legacy talk-only backend or Claude Code falls back to uncontained talk-only answering; Codex,
        // Antigravity and Polybius's own harness never fall back to host `claude -p`.
        Some(reason) if harness != Kind::ClaudeCode => Some(Err(reason.clone())),
        Some(_) => None,
    };
    let resumes = matches!(&worked, Some(Ok(done)) if done.resumes);
    // Its answer is its own; what went wrong, and where its changes went, Polybius says itself.
    let ending = match worked {
        Some(Ok(done)) => Ending::of_done(done),
        Some(Err(problem)) => {
            tracing::warn!("The agent could not work on message {}: {problem}", message.id);
            Ending::notice(crate::ended::failed(&agent.display_name, &problem, false), &[])
        }
        None => match answer(state, config, agent.id, &channel, &message, unable.as_deref()).await {
            Ok(text) => Ending::of(text, false, None, &[]),
            Err(problem) => {
                tracing::warn!("The agent could not answer message {}: {problem}", message.id);
                Ending::notice(crate::ended::not_answered(&agent.display_name, &problem), &[])
            }
        },
    };
    crate::ended::post(state, &channel, agent, place.1, message.anchor.clone(), ending).await;
    if resumes {
        crate::pending::set_aside(&[message.id]);
    } else {
        crate::pending::answered(&state.db, agent.id, &[message.id]).await;
    }
    // (Not while another message there is at work or waits for its turn: its own still shows.)
    if !crate::jobs::at_work_at(crate::jobs::Seat::new(place, agent.id)) {
        state.live.send(crate::chat::audience(&channel), thinking(false));
    }
}

/// Runs a request kept again (at start-up, or when a restart did not happen after all), in its place, by the agent it
/// asked. One whose message, conversation or agent is gone, whose channel was archived, or whose agent is no longer a
/// member of its channel (taken out of it since), is dropped.
pub(crate) async fn carry_again(state: AppState, pending: crate::pending::Pending) {
    carry_kept(state, pending, true).await;
}

/// `carry_again` (`again`: a restart cut its work short) or `carry_anew`.
async fn carry_kept(state: AppState, pending: crate::pending::Pending, again: bool) {
    if configured().is_none() {
        tracing::warn!("No agent to run again the request of message {}: it stays kept", pending.message);
        return;
    }
    let agent = agent_by_id(&state, pending.agent).await.ok();
    let Some((config, agent)) = (match agent {
        Some(agent) => config_of(&state.db, &agent).await.map(|config| (config, agent)),
        None => None,
    }) else {
        tracing::info!("The agent asked by message {} is gone: its request is dropped", pending.message);
        crate::pending::answered(&state.db, pending.agent, &[pending.message]).await;
        return;
    };
    let channel = crate::chat::channel_by_id(&state.db, pending.place.0)
        .await
        .map(|c| c.filter(|c| c.archived_at.is_none() && c.members.contains(&agent.id)));
    let message = crate::chat::message_by_id(&state.db, pending.message).await;
    let (Ok(Some(channel)), Ok(Some(message))) = (channel, message) else {
        tracing::info!("The request of message {} to the agent is gone: it is dropped", pending.message);
        crate::pending::answered(&state.db, agent.id, &[pending.message]).await;
        return;
    };
    tracing::info!("{} runs again the request of message {} in channel {}", agent.username, message.id, channel.id);
    carry(&state, &config, &agent, channel, message, again).await;
}

/// One scheduled wake-up (see `wakeups`), its wake-ups being on every `minutes`: the agent `agent` starts on its own,
/// tied to no channel, with the rights of the head who turned its wake-ups on (`by`, while they are a head; else the
/// workspace's first head), in a thread of its direct conversation with them, which goes on from one wake-up to the
/// next (see `wake_thread`). It says something only with its tools: its final text is never posted, only where its
/// changes went. Nothing else wakes it there.
pub(crate) async fn wake_up(state: &AppState, agent: &User, minutes: i64, by: Option<Id>) -> Result<(), String> {
    let config = config_of(&state.db, agent).await.ok_or("there is no agent")?;
    // (In its own folders.)
    let state = &state_for(state, agent.id).await;
    if let Some(problem) = crate::work::unable(state, &config).await {
        return Err(problem);
    }
    let said = |e: ApiError| e.to_string();
    let agent = agent.clone();
    let users = crate::auth::all_users(&state.db).await.map_err(said)?;
    let head_of = |u: &&User| !u.is_agent && polybius_protocol::access::workspace_role(u) == polybius_protocol::Role::Head;
    let head = by
        .and_then(|id| users.iter().filter(head_of).find(|u| u.id == id))
        .or_else(|| users.iter().find(head_of))
        .cloned()
        .ok_or("the workspace has no head")?;
    let every = crate::wakeups::every(minutes);
    let (channel, root) = wake_thread(state, &agent, &head, minutes).await?;
    // It goes into the agent's one session, for the head it is for (whose rights it has).
    let place = (channel.id, Some(root));
    let entry = crate::logbook::Entry::new(
        crate::logbook::kind::WAKE,
        &agent.display_name,
        format!("Woken on its schedule, for {}.", head.display_name),
    );
    crate::logbook::write_in(state, &channel, Some(root), entry).await;
    let standing = format!(
        "No one has written: this is your scheduled wake-up, {every}, set up by {head}, a head of the workspace, with \
         their rights. It is tied to no channel. Do what is due by your memory and the workspace's {instructions}: \
         follow what is under way and act on what needs it. Say something only with your workspace tools (send here, or \
         post where it belongs, to whoever should know); nothing you write otherwise is posted. If nothing needs a \
         person, send nothing and answer only the word quiet.",
        head = head.display_name,
        instructions = crate::work::INSTRUCTIONS,
    );
    let job = crate::jobs::Job::begin(state, &channel, place, agent.id, head.id);
    let thinking = |active| Event::Thinking { channel_id: place.0, thread_root: place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(&channel), thinking(true));
    // It goes into the agent's one session: what it starts (subagents, background tasks) lives past its turn. With
    // nothing left running, the session's process closes at once.
    let kind = crate::work::WAKE_UP;
    let run = crate::work::resident_told(state, &config, &agent, &channel, &head, None, &standing, kind, job, true).await;
    if let Err(problem) = &run {
        state.live.send(crate::chat::audience(&channel), thinking(false));
        tracing::warn!("{}'s wake-up could not go into its session: {problem}", agent.username);
        if !problem.ends_with("stopped it") {
            let text = format!("{}'s scheduled wake-up could not start its session ({problem}).", agent.display_name);
            let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, &agent.display_name, text);
            crate::logbook::write_workspace(state, entry.in_place(&channel, place.1)).await;
        }
    }
    run
}

/// The thread of the agent `agent`'s scheduled wake-ups in its direct conversation with `head`, and that conversation:
/// made by the first wake-up (and again if it was deleted, or when they are another head's), opened by Polybius's
/// notice saying how often they come (`minutes`, its wake-ups' interval), as a notice of its own (the agent's words come
/// in the thread). Only a scheduled wake-up makes it (see `wake_up`).
pub(crate) async fn wake_thread(state: &AppState, agent: &User, head: &User, minutes: i64) -> Result<(Channel, Id), String> {
    let said = |e: ApiError| e.to_string();
    let (channel, _) = crate::chat::direct_between(state, agent.id, head.id).await.map_err(said)?;
    let key = crate::wakeups::place_key(agent.id);
    let kept = crate::wakeups::thread_kept(state, agent.id).await.map_err(said)?;
    if let Some((channel_id, id)) = kept
        && channel_id == channel.id
        && crate::chat::message_by_id(&state.db, id).await.map_err(said)?.is_some()
    {
        return Ok((channel, id));
    }
    let body = crate::wakeups::opening_words(&agent.display_name, &head.display_name, minutes);
    let root = crate::chat::post_notice(state, channel.id, agent, None, &body.into()).await.map_err(said)?;
    crate::db::set_setting(&state.db, &key, Some(&format!("{} {}", channel.id, root.id))).await.map_err(said)?;
    Ok((channel, root.id))
}

/// Whether the agent's answer says nothing: empty, or only the word quiet (on its scheduled wake-ups, or when told someone
/// came back, it answers so when nothing needs a person, and nothing is posted; nor is a turn that ends so text written
/// outside a tool call, see `speaking`).
pub(crate) fn quiet(answer: &str) -> bool {
    let words = answer.trim().trim_matches(|c: char| !c.is_alphanumeric());
    words.is_empty() || words.eq_ignore_ascii_case("quiet")
}

/// The message once its voice recordings are transcribed, when transcription is on (it runs in the background after
/// the upload, see `voice`); after two minutes the agent reads it as it is.
async fn with_transcripts(state: &AppState, message: Message) -> Message {
    let waiting = |m: &Message| {
        m.attachments.iter().any(|a| a.kind == polybius_protocol::AttachmentKind::Voice && a.transcript.is_none())
    };
    if !waiting(&message) || !crate::transcribe::on(state).await {
        return message;
    }
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        match crate::chat::message_by_id(&state.db, message.id).await {
            Ok(Some(fresh)) if !waiting(&fresh) => return fresh,
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    message
}

/// Posts the agent's answer in a place. An answer to a comment on a line of a pull request's changes stays on that
/// line.
pub(crate) async fn post_answer(
    state: &AppState,
    channel: &Channel,
    agent: &User,
    thread_root: Option<Id>,
    anchor: Option<LineAnchor>,
    body: String,
) {
    let form = NewMessage { body, thread_root, attachments: Vec::new(), anchor: None };
    let anchor = anchor.filter(|_| thread_root.is_some());
    if let Err(e) = crate::chat::post_anchored(state, channel.id, agent, form, anchor).await {
        tracing::error!("Could not post the agent's answer: {e}");
    }
}

/// An answer cut to what a message holds, saying so, rather than refused.
pub(crate) fn fit(text: String) -> String {
    const NOTE: &str = "\n\n(This was longer than a message holds: Polybius cut it here.)";
    if text.chars().count() <= crate::chat::MAX_BODY {
        return text;
    }
    let kept: String = text.chars().take(crate::chat::MAX_BODY - NOTE.chars().count()).collect();
    format!("{kept}{NOTE}")
}

/// The conversation as the agent reads it: the thread, or the channel's recent messages.
async fn transcript(state: &AppState, reader: Id, channel: &Channel, message: &Message) -> Result<String, String> {
    transcript_since(state, reader, channel, message, None, None).await.map(|(text, _)| text)
}

/// The conversation as the agent `reader` reads it (the thread, or the channel's recent messages), only what came after
/// the position `after` if given (see `MessageAt`), up to the request, and the newest message in it. With an `inbox`
/// (to work), the files attached to them are given to the agent there, and it is told where. The agent has read the
/// place up to the request then (its read receipt).
pub async fn transcript_since(
    state: &AppState,
    reader: Id,
    channel: &Channel,
    message: &Message,
    after: Option<Timestamp>,
    inbox: Option<&mut crate::inbox::Inbox>,
) -> Result<(String, MessageAt), String> {
    let mut messages = place_messages(state, channel, message).await?;
    // Up to the request itself: what came after it is the next piece of work's, read then (a request waiting its turn
    // must not act on a later message, someone else's maybe, with this asker's rights).
    messages.retain(|m| after.is_none_or(|after| m.created_at > after) && m.created_at <= message.created_at);
    let newest = message.at();
    let inbox = inbox.map(|inbox| {
        inbox.replan(&messages);
        &*inbox
    });
    let rendered = render(state, &messages, inbox).await?;
    crate::reads::mark(state, reader, channel, message.thread_root, newest).await;
    Ok((rendered, newest))
}

/// The messages of the place a message is in, up to the position `seen`, edited after `seen_at`: what a session read
/// there and has changed since, rendered as `transcript_since` renders them, each after a line saying so. Empty when
/// none was.
pub async fn edited_since(
    state: &AppState,
    channel: &Channel,
    message: &Message,
    seen: Timestamp,
    seen_at: i64,
) -> Result<String, String> {
    let mut messages = place_messages(state, channel, message).await?;
    messages.retain(|m| edited(m, seen, seen_at));
    let mut out = String::new();
    for m in messages {
        out.push_str("Edited since you read it:\n");
        out.push_str(&render(state, std::slice::from_ref(&m), None).await?);
    }
    Ok(out)
}

/// Whether a message was read up to the position `seen` and edited after `seen_at`.
fn edited(message: &Message, seen: Timestamp, seen_at: i64) -> bool {
    message.created_at <= seen && message.edited_at.is_some_and(|at| at > seen_at)
}

/// The messages of the place a message is in: its thread, whole, or the conversation's latest outside threads.
async fn place_messages(state: &AppState, channel: &Channel, message: &Message) -> Result<Vec<Message>, String> {
    let limit = message.thread_root.is_none().then_some(CONTEXT_MESSAGES);
    crate::chat::messages_in(&state.db, channel.id, message.thread_root, limit).await.map_err(|e| e.to_string())
}

/// Messages as the agent reads them, one line each: who, when, and what they said or attached.
async fn render(state: &AppState, messages: &[Message], inbox: Option<&crate::inbox::Inbox>) -> Result<String, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(|e| e.to_string())?;
    let name = |id: Id| users.iter().find(|u| u.id == id).map_or("Someone".to_owned(), |u| u.display_name.clone());
    let mut out = String::new();
    for m in messages {
        let seconds = m.created_at / 1000;
        let clock = format!("{:02}:{:02} UTC", (seconds / 3600) % 24, (seconds / 60) % 60);
        // A commit notice is posted as from its commits' author: said so, not to be read as their words. A notice of
        // Polybius's own is Polybius's, not its agent's.
        match (m.speaks_for_polybius(), m.push.is_some()) {
            (true, _) => out.push_str(&format!("Polybius ({clock}) [Polybius's notice]:")),
            (false, true) => out.push_str(&format!("{} ({clock}) [commit notice]:", name(m.author_id))),
            (false, false) => out.push_str(&format!("{} ({clock}):", name(m.author_id))),
        }
        if let Some(anchor) = &m.anchor {
            out.push_str(&quoted(anchor));
        }
        out.push_str(&said(m, inbox));
        out.push('\n');
    }
    Ok(out)
}

/// What a message says and carries, as the agent reads it: its text, each file it placed there where it sits (`[attached:
/// …]`, where to find it), then its other files and its voice messages (by their transcripts).
fn said(m: &Message, inbox: Option<&crate::inbox::Inbox>) -> String {
    use polybius_protocol::AttachmentKind::Voice;
    let placed = polybius_protocol::marks::placed(&m.body);
    let file = |id: Id| m.attachments.iter().find(|a| a.id == id && a.kind != Voice);
    let text = polybius_protocol::marks::replace(m.body.trim(), |id| {
        file(id).map(|a| crate::inbox::said(inbox, a).trim_start().to_owned())
    });
    let mut out = String::new();
    if !text.trim().is_empty() {
        out.push(' ');
        out.push_str(text.trim());
    }
    for a in &m.attachments {
        match (&a.kind, &a.transcript) {
            (Voice, Some(t)) if !t.is_empty() => out.push_str(&format!(" [voice message: {t}]")),
            (Voice, _) => out.push_str(" [voice message, no transcript]"),
            _ if placed.contains(&a.id) => {}
            _ => out.push_str(&crate::inbox::said(inbox, a)),
        }
    }
    out
}

/// What a comment on a line of a pull request's changes is about, as the agent reads it: the file, the line, and the
/// lines of the patch it quotes.
fn quoted(anchor: &polybius_protocol::LineAnchor) -> String {
    let side = match anchor.side {
        polybius_protocol::Side::Old => " (as it was before the changes)",
        polybius_protocol::Side::New => "",
    };
    // The fence is longer than any run of backticks in the lines (a Markdown file's own fences, say).
    let longest =
        anchor.excerpt.iter().map(|line| line.text.split(|c| c != '`').map(str::len).max().unwrap_or(0)).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let mut out = format!(" [commenting on line {} of {}{side}:\n{fence}diff\n", anchor.line, anchor.path);
    for line in &anchor.excerpt {
        let mark = match line.kind {
            polybius_protocol::LineKind::Kept => ' ',
            polybius_protocol::LineKind::Added => '+',
            polybius_protocol::LineKind::Removed => '-',
        };
        out.push(mark);
        out.push_str(&line.text);
        out.push('\n');
    }
    out.push_str(&fence);
    out.push(']');
    out
}

/// What the agent is told about itself and the room, when it talks (`unable`: why it cannot work in a repository).
fn system_prompt(agent: &Agent, unable: Option<&str>) -> String {
    let limits = match unable {
        Some(reason) => format!(
            "Here you cannot change files, run anything on the server or browse the web, because {reason}; say so \
             when asked to, rather than pretending."
        ),
        None => "You cannot change files, run anything on the server or browse the web here; say so when asked to, \
                 rather than pretending."
            .to_owned(),
    };
    let base = format!(
        "You are {name}, a member of this team's workspace in Polybius, the team's own app for conversations, notes \
         and whiteboards. People mention you as @{username} in channels, where you answer in the message's thread, or \
         write to you directly. You see the conversation as a transcript: each message starts with its author's name and \
         the time; voice messages appear with their transcripts, and a comment on a line of a pull request's changes with \
         the lines it quotes. Answer the latest message addressed to you, in the \
         language it is written in, briefly and plainly, as a helpful colleague would in a team chat; use Markdown only \
         when it helps (lists, code).",
        name = agent.name,
        username = agent.username,
    );
    format!("{base} {limits}")
}

/// Asks the agent (`me`, its account) for its answer to `message`.
async fn answer(
    state: &AppState,
    agent: &Agent,
    me: Id,
    channel: &Channel,
    message: &Message,
    unable: Option<&str>,
) -> Result<String, String> {
    let place = match channel.kind {
        ChannelKind::Channel => format!("the channel #{}", channel.name),
        ChannelKind::Direct => "a direct conversation with you".to_owned(),
    };
    let conversation = transcript(state, me, channel, message).await?;
    let prompt = format!(
        "This is {place}. The conversation so far, oldest first:\n\n{conversation}\nAnswer the last message addressed to you."
    );
    let system = system_prompt(agent, unable);
    let text = match &agent.backend {
        Backend::ClaudeCode { bin, model, effort } => {
            // Claude Code reads the file named by `@path` in its prompt, so no `@` from the chat reaches it as typed: a
            // fullwidth ＠ still reads as a mention to the model and never names a file.
            let prompt = prompt.replace('@', "\u{FF20}");
            let workdir = std::env::temp_dir().join("polybius-agent");
            claude_code(bin, model.as_deref(), effort.as_deref(), &system, &prompt, &workdir).await?
        }
        Backend::Anthropic { key, model, effort } => anthropic(key, model, effort.as_deref(), &system, &prompt).await?,
        Backend::OpenAi { url, key, model } => openai(url, key.as_deref(), model, &system, &prompt).await?,
    };
    let text = text.trim().to_owned();
    if text.is_empty() { Err("the answer was empty".to_owned()) } else { Ok(text) }
}

/// Claude Code, headless (`claude -p`): no tools, no MCP servers, nothing kept between answers. It runs in an empty
/// folder of its own outside any checkout (so no project's settings or instructions apply), on the account it is signed
/// in with: an API key in the server's environment is not passed on, so it never bills that instead.
async fn claude_code(
    bin: &str,
    model: Option<&str>,
    effort: Option<&str>,
    system: &str,
    prompt: &str,
    workdir: &std::path::Path,
) -> Result<String, String> {
    tokio::fs::create_dir_all(workdir).await.map_err(|e| format!("could not prepare the agent's folder: {e}"))?;
    let mut command = tokio::process::Command::new(bin);
    command
        .args(["-p", "--output-format", "json", "--tools", "", "--strict-mcp-config", "--no-session-persistence"])
        .args(["--setting-sources", "project", "--system-prompt", system])
        .current_dir(workdir)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    if let Some(effort) = effort {
        command.args(["--effort", effort]);
    }
    let mut child = command.spawn().map_err(|e| format!("Claude Code could not be started ({bin}): {e}"))?;
    // Fed while its output is read, so a long conversation and a chatty process never wait on each other; if it exits
    // early (an error), the write fails quietly and its own message is what is reported.
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = prompt.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&bytes).await;
        });
    }
    let output = tokio::time::timeout(ANSWER_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "Claude Code took too long".to_owned())?
        .map_err(|e| format!("Claude Code failed: {e}"))?;
    let parsed: Option<Value> = serde_json::from_slice(&output.stdout).ok();
    match parsed {
        Some(result) if result["is_error"] != true && output.status.success() => {
            Ok(result["result"].as_str().unwrap_or_default().to_owned())
        }
        Some(result) => Err(format!("Claude Code answered with an error: {}", result["result"].as_str().unwrap_or("unknown"))),
        None => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(format!("Claude Code failed: {}", stderr.lines().last().unwrap_or("no output")))
        }
    }
}

/// The Claude API (Messages), with the server-side refusal fallback.
async fn anthropic(key: &str, model: &str, effort: Option<&str>, system: &str, prompt: &str) -> Result<String, String> {
    let mut request = json!({
        "model": model,
        "max_tokens": 16000,
        "system": system,
        // If a safety classifier declines, the API retries on the model suited to that kind of refusal.
        "fallbacks": "default",
        "messages": [{ "role": "user", "content": prompt }],
    });
    // Only when configured: not every model takes an effort, and the default model's own default is medium.
    if let Some(effort) = effort {
        request["output_config"] = json!({ "effort": effort });
    }
    // (No redirect is followed: the key goes only to Anthropic's address, see `providers::client`.)
    let client = crate::providers::client().build().map_err(|e| e.to_string())?;
    let response = client
        .post(ANTHROPIC_URL)
        .header("x-api-key", key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .json(&request)
        .timeout(ANSWER_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("the Claude API could not be reached: {e}"))?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|_| format!("the Claude API answered {status}"))?;
    if !status.is_success() {
        let detail = body["error"]["message"].as_str().unwrap_or("unknown error");
        return Err(format!("the Claude API answered {status}: {detail}"));
    }
    // (Polybius never answers in its place: a refusal is said as Polybius's notice.)
    if body["stop_reason"] == "refusal" {
        return Err("it declined this one".to_owned());
    }
    let text: Vec<&str> = body["content"]
        .as_array()
        .map(|blocks| blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect())
        .unwrap_or_default();
    Ok(text.join("\n\n"))
}

/// A server speaking the OpenAI chat completions API (another provider, or a self-hosted model).
async fn openai(url: &str, key: Option<&str>, model: &str, system: &str, prompt: &str) -> Result<String, String> {
    let request = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": prompt },
        ],
    });
    let client = crate::providers::client().build().map_err(|e| e.to_string())?;
    let mut call = client.post(format!("{url}/chat/completions")).json(&request).timeout(ANSWER_TIMEOUT);
    if let Some(key) = key {
        call = call.bearer_auth(key);
    }
    let response = call.send().await.map_err(|e| format!("the agent's API could not be reached: {e}"))?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|_| format!("the agent's API answered {status}"))?;
    if !status.is_success() {
        let detail = body["error"]["message"].as_str().unwrap_or("unknown error");
        return Err(format!("the agent's API answered {status}: {detail}"));
    }
    Ok(body["choices"][0]["message"]["content"].as_str().unwrap_or_default().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, f, u};
    use polybius_protocol::ChannelKind;

    use crate::providers::Api;

    #[test]
    fn files_are_read_where_they_were_placed() {
        use polybius_protocol::{Attachment, AttachmentKind, marks::mark};
        let file = |n: i64, name: &str, kind: AttachmentKind| Attachment {
            id: f(n),
            name: name.into(),
            mime: String::new(),
            size: 1,
            kind,
            duration_ms: None,
            transcript: (kind == AttachmentKind::Voice).then(|| "Hello".into()),
        };
        let message = Message {
            id: crate::ids::m(9),
            channel_id: c(1),
            author_id: u(1),
            thread_root: None,
            body: format!("Look at this {} and tell me.", mark(f(1))),
            created_at: 0,
            edited_at: None,
            rewritten_at: None,
            edits: 0,
            reply_count: 0,
            attachments: vec![
                file(1, "plan.png", AttachmentKind::Image),
                file(2, "notes.pdf", AttachmentKind::File),
                file(3, "voice.webm", AttachmentKind::Voice),
            ],
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
            notice: None,
            sent_from: None,
            via: None,
        };
        // The placed one in the text, the others after it.
        assert_eq!(
            said(&message, None),
            " Look at this [attached: plan.png] and tell me. [attached: notes.pdf] [voice message: Hello]"
        );
    }

    fn channel(kind: ChannelKind, members: Vec<Id>) -> Channel {
        Channel {
            id: c(1),
            kind,
            name: "general".into(),
            display_name: "General".into(),
            topic: String::new(),
            members,
            icon: None,
            created_by: u(1),
            repository: None,
            leads: Vec::new(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        }
    }

    #[test]
    fn quoted_lines_keep_their_fence() {
        use polybius_protocol::{LineAnchor, LineKind, PatchLine, Side};
        let line = |kind, text: &str| PatchLine { kind, old: None, new: Some(1), text: text.into() };
        let anchor = LineAnchor {
            pull_id: u(1),
            path: "README.md".into(),
            side: Side::New,
            line: 2,
            commit: "a".repeat(40),
            excerpt: vec![line(LineKind::Kept, "Run:"), line(LineKind::Added, "````sh")],
        };
        let text = quoted(&anchor);
        assert!(text.contains("line 2 of README.md:\n`````diff\n Run:\n+````sh\n`````]"), "{text}");
    }

    #[test]
    fn long_answers_fit_in_a_message() {
        let long = "a".repeat(crate::chat::MAX_BODY + 500);
        let fitted = fit(long);
        assert_eq!(fitted.chars().count(), crate::chat::MAX_BODY);
        assert!(fitted.ends_with("Polybius cut it here.)"));
        assert_eq!(fit("short".into()), "short");
    }

    #[test]
    fn an_agent_wakes_another_freely_and_a_fault_is_stopped() {
        let start = std::time::Instant::now();
        let mut log = Wakes::new();
        for i in 0..AGENT_WAKES {
            assert!(may_wake(&mut log, start + std::time::Duration::from_secs(i as u64)), "wake {i}");
        }
        // One more within the hour is a fault: it is stopped, and not counted.
        assert!(!may_wake(&mut log, start + std::time::Duration::from_secs(600)));
        assert_eq!(log.len(), AGENT_WAKES);
        // An hour after the first, there is room again.
        assert!(may_wake(&mut log, start + AGENT_WAKE_WINDOW));
    }

    #[test]
    fn mentions_and_directs() {
        let general = channel(ChannelKind::Channel, vec![u(1), u(2), u(9)]);
        assert!(addressed("hey @claude, help", &general, u(9), "claude"));
        assert!(addressed("@Claude?", &general, u(9), "claude"));
        assert!(!addressed("mail me at me@claude.ai", &general, u(9), "claude"));
        assert!(!addressed("@claudette hi", &general, u(9), "claude"));
        assert!(!addressed("@claude.smith can you review it?", &general, u(9), "claude"));
        assert!(addressed("thanks @claude.", &general, u(9), "claude"));
        assert!(!addressed("hello", &general, u(9), "claude"));
        assert!(addressed("hello", &channel(ChannelKind::Direct, vec![u(1), u(9)]), u(9), "claude"));
        // A direct conversation between people never reaches it, mention or not.
        assert!(!addressed("@claude what do you think?", &channel(ChannelKind::Direct, vec![u(1), u(2)]), u(9), "claude"));
        // Nor a channel it is not a member of: a mention there asks it nothing.
        let theirs = channel(ChannelKind::Channel, vec![u(1), u(2)]);
        assert!(!addressed("ask @aria", &theirs, u(8), "aria"));
    }

    #[test]
    fn edits_that_add_a_mention() {
        let general = channel(ChannelKind::Channel, vec![u(1), u(2), u(9)]);
        assert!(newly_addressed("can you help?", "@claude can you help?", &general, u(9), "claude"));
        // Already asked, or no longer asked: nothing new.
        assert!(!newly_addressed("@claude help", "@claude, help please", &general, u(9), "claude"));
        assert!(!newly_addressed("@claude help", "help", &general, u(9), "claude"));
        assert!(!newly_addressed("help", "@claude.smith help", &general, u(9), "claude"));
        // In a direct conversation every message already asks it.
        assert!(!newly_addressed("help", "@claude help", &channel(ChannelKind::Direct, vec![u(1), u(9)]), u(9), "claude"));
        // In a channel it is not in, a new mention asks it nothing.
        assert!(!newly_addressed("help", "@claude help", &channel(ChannelKind::Channel, vec![u(1), u(2)]), u(9), "claude"));
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn configuration() {
        assert_eq!(configured_from(env(&[])), None);
        let code = configured_from(env(&[("POLYBIUS_AGENT", "claude-code")])).unwrap();
        assert_eq!(code.backend, Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None });
        assert_eq!((code.username.as_str(), code.name.as_str()), ("claude", "Claude"));
        // A key alone means the Claude API, as before agents were pluggable.
        let api = configured_from(env(&[("ANTHROPIC_API_KEY", "k")])).unwrap();
        assert!(matches!(api.backend, Backend::Anthropic { ref model, .. } if model == "claude-opus-5-5"));
        // An OpenAI-compatible server needs its address and a model; it may have its own handle and name.
        assert_eq!(configured_from(env(&[("POLYBIUS_AGENT", "openai"), ("POLYBIUS_AGENT_URL", "http://x/v1")])), None);
        let local = configured_from(env(&[
            ("POLYBIUS_AGENT", "openai"),
            ("POLYBIUS_AGENT_URL", "http://127.0.0.1:8000/v1/"),
            ("POLYBIUS_AGENT_MODEL", "qwen"),
            ("POLYBIUS_AGENT_USERNAME", "Aria"),
            ("POLYBIUS_AGENT_NAME", "Aria"),
        ]))
        .unwrap();
        assert_eq!(local.backend, Backend::OpenAi { url: "http://127.0.0.1:8000/v1".into(), key: None, model: "qwen".into() });
        assert_eq!(local.username, "aria");
        assert_eq!(configured_from(env(&[("POLYBIUS_AGENT", "something-else")])), None);
    }

    #[test]
    fn edited_messages_are_read_again() {
        // (The message numbered `n` before identifiers, posted at the moment `n`.)
        let message = |n: i64, edited_at: Option<i64>| Message {
            id: crate::ids::m(n),
            channel_id: c(1),
            author_id: u(1),
            thread_root: None,
            body: "Hello".into(),
            created_at: n,
            edited_at,
            rewritten_at: None,
            edits: 0,
            reply_count: 0,
            attachments: Vec::new(),
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
            notice: None,
            sent_from: None,
            via: None,
        };
        // Read up to message 5 at the time 2,000.
        assert!(edited(&message(5, Some(2_001)), 5, 2_000));
        assert!(!edited(&message(5, Some(2_000)), 5, 2_000));
        assert!(!edited(&message(5, None), 5, 2_000));
        // A newer message is in the transcript itself.
        assert!(!edited(&message(6, Some(2_001)), 5, 2_000));
    }

    #[test]
    fn a_message_asks_only_the_agents_it_is_for() {
        let agent = |id: Id, username: &str| User {
            id,
            username: username.into(),
            display_name: username.into(),
            role: polybius_protocol::Role::Agent,
            is_agent: true,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        let agents = [agent(u(9), "claude"), agent(u(10), "aria")];
        let asked = |body: &str, channel: &Channel| -> Vec<Id> {
            agents.iter().filter(|a| addressed(body, channel, a.id, &a.username)).map(|a| a.id).collect()
        };
        let general = channel(ChannelKind::Channel, vec![u(1), u(2), u(9), u(10)]);
        // In a channel, the agent mentioned, every agent mentioned, or none.
        assert_eq!(asked("@aria can you look?", &general), [u(10)]);
        assert_eq!(asked("@claude and @aria, together", &general), [u(9), u(10)]);
        assert!(asked("no one in particular", &general).is_empty());
        // In a direct conversation, its own agent, mention or not.
        assert_eq!(asked("hello", &channel(ChannelKind::Direct, vec![u(1), u(10)])), [u(10)]);
        assert_eq!(asked("@claude hello", &channel(ChannelKind::Direct, vec![u(1), u(10)])), [u(10)]);
    }

    #[tokio::test]
    async fn heads_make_rename_and_remove_agents_each_with_its_own_things() {
        let (state, data, users) = crate::agent_tools::tests::workspace("several-agents").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let backend = || Some(Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None });
        let form = |name: &str, handle: &str| polybius_protocol::NewAgent {
            name: name.into(),
            username: handle.into(),
            harness: None,
        };
        // Only a head makes one, only when an agent can answer, with a free handle (never Polybius's own).
        assert!(matches!(make(&state, bo, &form("Aria", "aria"), backend()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(make(&state, ada, &form("Aria", "aria"), None).await, Err(ApiError::BadRequest(_))));
        for taken in ["claude", "bo", "Ada", "polybius"] {
            assert!(matches!(make(&state, ada, &form("X", taken), backend()).await, Err(ApiError::Conflict(_))), "{taken}");
        }
        assert!(matches!(make(&state, ada, &form("X", "a"), backend()).await, Err(ApiError::BadRequest(_))));
        let aria = make(&state, ada, &form(" Aria ", "@Aria"), backend()).await.unwrap();
        assert_eq!((aria.username.as_str(), aria.display_name.as_str(), aria.is_agent), ("aria", "Aria", true));
        assert_eq!(all(&state).await.iter().map(|a| a.id).collect::<Vec<_>>(), [claude.id, aria.id]);
        // The first agent keeps its folders; the new one has its own, beside them.
        assert!(is_first(&state.db, claude.id).await && !is_first(&state.db, aria.id).await);
        let (mine, hers) = (state_for(&state, claude.id).await.layout, state_for(&state, aria.id).await.layout);
        assert_eq!(mine, state.layout);
        assert_eq!(hers.agent_home(), state.layout.root().join("agents/aria/home"));
        assert_ne!(mine.claude_config(), hers.claude_config());
        assert_ne!(mine.agent_session(), hers.agent_session());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        assert_ne!(mine.copy_of(&general, None), hers.copy_of(&general, None));
        assert_eq!(mine.build_lock(), hers.build_lock(), "one build slot for all");
        // Its own choices from the start, not the first agent's, each filled in so it works at once.
        crate::harness::setting::change(&state.db, "claude", |c| c.model = Some("claude-fable-5-2".into())).await.unwrap();
        let hers = crate::harness::setting::of(&state.db, Some(aria.id)).await;
        assert_eq!((hers.model.as_deref(), hers.effort.as_deref()), (None, Some(DEFAULT_EFFORT)));
        assert_eq!(crate::harness::setting::of(&state.db, Some(claude.id)).await.model.as_deref(), Some("claude-fable-5-2"));
        // A direct conversation with everyone.
        for person in [ada, bo, &users[2]] {
            assert!(crate::chat::direct_of(&state.db, aria.id, person.id).await.unwrap().is_some(), "{}", person.username);
        }
        // Its rights are its own.
        crate::db::set_setting(&state.db, &format!("agent_gpu_{}", aria.id), Some("1")).await.unwrap();
        assert!(crate::agent_access::gpu_on(&state, aria.id).await && !crate::agent_access::gpu_on(&state, claude.id).await);
        // Its sessions are its own, in the same place.
        let five = crate::ids::m(5);
        crate::jobs::keep(&state.db, (c(1), Some(five)), aria.id, "s-aria", Some(MessageAt { id: five, at: 5 }), 0).await;
        assert!(crate::jobs::session(&state.db, (c(1), Some(five)), claude.id).await.is_none());
        assert_eq!(crate::jobs::session(&state.db, (c(1), Some(five)), aria.id).await.unwrap().id, "s-aria");
        // Its memory is its own.
        let memory = crate::memory::New {
            agent_id: aria.id,
            kind: polybius_protocol::memory::MemoryKind::Fact,
            key: Some("lunch".into()),
            summary: None,
            text: "Lunch is at noon.".into(),
            audience: polybius_protocol::memory::Audience::Workspace,
            audience_id: None,
            subject_id: None,
            due_at: None,
            source: (None, None, None),
            asked_by: None,
            written_by: Some(aria.id),
            pinned: false,
            status: polybius_protocol::memory::MemoryStatus::Active,
            imported: false,
        };
        crate::memory::insert(&state.db, &memory).await.unwrap();
        assert!(crate::memory::of_agent(&state.db, claude.id).await.unwrap().is_empty());
        assert_eq!(crate::memory::of_agent(&state.db, aria.id).await.unwrap().len(), 1);
        // Its handle changes (its things stay, by its id), the first agent's too; the old handle is free at once, for
        // another agent as for itself.
        let to = |handle: &str| polybius_protocol::RenameAgent { username: handle.into() };
        let renamed = rename(&state, ada, &aria, &to("ari")).await.unwrap();
        assert_eq!(renamed.username, "ari");
        assert_eq!(state_for(&state, aria.id).await.layout.agent_home(), state.layout.root().join("agents/aria/home"));
        let other = make(&state, ada, &form("X", "aria"), backend()).await.unwrap();
        assert_eq!(other.username, "aria");
        remove(&state, ada, &other, true).await.unwrap();
        let first = rename(&state, ada, claude, &to("cl")).await.unwrap();
        assert_eq!((first.id, first.username.as_str()), (claude.id, "cl"));
        assert!(matches!(rename(&state, ada, &renamed, &to("claude")).await, Err(ApiError::Conflict(_))));
        let claude = &rename(&state, ada, &first, &to("claude")).await.unwrap();
        assert_eq!(claude.username, "claude");
        // Removed, its memory kept: no longer a party, its handle free again, its row kept for its messages.
        assert!(matches!(remove(&state, ada, claude, false).await, Err(ApiError::BadRequest(_))));
        remove(&state, ada, &renamed, false).await.unwrap();
        assert_eq!(all(&state).await.iter().map(|a| a.id).collect::<Vec<_>>(), [claude.id]);
        let gone = crate::auth::user_by_id(&state.db, aria.id).await.unwrap().unwrap();
        assert!(gone.removed && gone.username.starts_with("ari~"));
        assert_eq!(crate::memory::of_agent(&state.db, aria.id).await.unwrap().len(), 1, "kept");
        assert!(matches!(agent_by_id(&state, aria.id).await, Err(ApiError::NotFound(_))));
        // The handle is free again: another agent takes it, with a folder of its own.
        let again = make(&state, ada, &form("Ari", "ari"), backend()).await.unwrap();
        assert_eq!(folder_of(&state.db, again.id).await.as_deref(), Some("ari"));
        remove(&state, ada, &again, true).await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A stand-in for OpenCode Zen's catalog on the loopback (its models' list, as Zen gives it), answering only with
    /// the key `zen-key-0000wxyz`.
    async fn fake_zen() -> String {
        async fn listing(headers: axum::http::HeaderMap) -> (axum::http::StatusCode, Json<Value>) {
            if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer zen-key-0000wxyz") {
                return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({ "error": "no" })));
            }
            // (Its models' addresses on its own site, as Zen's are.)
            let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let at = |path: &str| format!("http://{host}{path}");
            let list = json!({ "object": "list", "data": [
                { "id": "kimi-k3.1-pro", "name": "Kimi K3.1 Pro",
                  "modalities": { "input": ["text", "image/png"], "output": ["text"] },
                  "capabilities": { "reasoning": { "supported": true, "effort": ["low", "high", "max"] } },
                  "limit": { "context": 1_048_576, "output": 1_048_576 },
                  "api": { "chat-completions": { "base_url": at("/inference/openai/v1"),
                      "compatibility": { "reasoning_field": "reasoning_content" } } },
                  "recommended_api": "chat-completions" },
                { "id": "claude-opus-5-5", "name": "Claude Opus 5.5",
                  "limit": { "context": 1_000_000, "output": 128_000 },
                  "capabilities": { "reasoning": { "supported": true, "effort": ["low", "medium", "high", "xhigh"] } },
                  "api": { "messages": { "base_url": at("/inference/anthropic/v1/") } },
                  "recommended_api": "messages" },
                { "id": "gpt-5.5", "name": "GPT-5.5", "type": "chat",
                  "capabilities": { "reasoning": { "supported": true, "effort": ["none", "low", "medium", "high", "xhigh"] } },
                  "limit": { "context": 1_050_000, "input": 922_000, "output": 128_000 },
                  "api": { "responses": { "base_url": at("/inference/openai/v1") } },
                  "recommended_api": "responses" },
                // (Recommended through an API Polybius does not speak: through the other it speaks.)
                { "id": "gemini-4-neon", "name": "Gemini 4 Neon", "type": "chat",
                  "capabilities": { "reasoning": { "supported": true, "effort": ["low", "medium", "high", "xhigh"] } },
                  "limit": { "context": 1_048_576, "output": 65_536 },
                  "api": { "generate-content": { "base_url": at("/inference/google/v1beta") },
                      "interactions": { "base_url": at("/inference/google/v1beta") } },
                  "recommended_api": "interactions" },
                // (A chat model only through an API Polybius does not speak yet: shown, never offered.)
                { "id": "gemini-deep-think", "name": "Gemini Deep Think", "type": "chat",
                  "api": { "interactions": { "base_url": at("/inference/google/v1beta") } },
                  "recommended_api": "interactions" },
                // (No chat models: not listed at all.)
                { "id": "gemini-nano-banana", "type": "image",
                  "api": { "images": { "base_url": at("/inference/google/v1beta") },
                      "generate-content": { "base_url": at("/inference/google/v1beta") } },
                  "recommended_api": "images" },
                { "id": "text-embedding-4", "type": "embedding",
                  "api": { "embeddings": { "base_url": at("/inference/openai/v1") } } },
            ] });
            (axum::http::StatusCode::OK, Json(list))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let app = axum::Router::new().route("/v1/models", axum::routing::get(listing));
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{at}/v1")
    }

    #[tokio::test]
    async fn an_agent_working_through_an_api_has_its_own_provider_and_a_model_of_its_catalog() {
        let (state, data, users) = crate::agent_tools::tests::workspace("agent-api-setup").await;
        let (ada, claude) = (&users[0], &users[3]);
        let code = Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        let zen = fake_zen().await;
        let choice = || async { crate::harness::setting::of(&state.db, Some(claude.id)).await };
        let own_now = || async { crate::providers::own(&state, claude.id).await.unwrap().unwrap() };
        // A provider is only for an agent working through an API.
        let given = set_provider(&state, ada, claude, Some("opencode-zen"), Some(&zen), Some("zen-key-0000wxyz")).await;
        assert!(matches!(given, Err(ApiError::BadRequest(_))));
        crate::harness::setting::change(&state.db, "claude", |c| c.harness = Some("polybius".into())).await.unwrap();
        set_provider(&state, ada, claude, Some("opencode-zen"), Some(&zen), Some(" zen-key-0000wxyz ")).await.unwrap();
        let own = own_now().await;
        assert_eq!((own.kind.as_str(), own.url.as_str(), own.hint.as_deref()), ("opencode-zen", zen.as_str(), Some("…wxyz")));
        assert!(!own.sealed.as_deref().unwrap().contains("zen-key"), "the key is sealed");
        // Its catalog: its chat models, each with what Zen says of it, those Polybius speaks with offered, the one it
        // cannot speak with yet shown apart with the APIs it speaks.
        let listed = catalog_of(&state, &own).await.unwrap();
        assert_eq!(
            listed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["claude-opus-5-5", "gemini-4-neon", "gemini-deep-think", "gpt-5.5", "kimi-k3.1-pro"]
        );
        let Json(models) = models(State(state.clone()), CurrentUser(ada.clone()), Path(claude.id)).await.unwrap();
        let offered: Vec<&str> = models.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!((offered, models.problem), (vec!["claude-opus-5-5", "gemini-4-neon", "gpt-5.5", "kimi-k3.1-pro"], None));
        let unspoken = polybius_protocol::UnspokenModel {
            id: "gemini-deep-think".into(),
            label: "Gemini Deep Think".into(),
            apis: vec!["interactions".into()],
        };
        assert_eq!(models.unspoken, [unspoken]);
        // A model chosen with what is known of it; an effort it offers, not another.
        choose_with(&state, claude, &code, Some("kimi-k3.1-pro"), None).await.unwrap();
        let facts = choice().await.facts.unwrap();
        assert_eq!(facts.api, Some(Api::OpenAi));
        let site = zen.trim_end_matches("/v1").to_owned();
        assert_eq!(facts.endpoint, Some(format!("{site}/inference/openai/v1")));
        assert_eq!((facts.reasoning_field.as_deref(), facts.thinking.as_deref()), (Some("reasoning_content"), None));
        assert_eq!((facts.window, facts.images), (Some(1_048_576), true));
        assert_eq!(facts.efforts, ["low", "high", "max"]);
        assert!(matches!(choose_with(&state, claude, &code, None, Some("xhigh")).await, Err(ApiError::BadRequest(_))));
        choose_with(&state, claude, &code, None, Some("max")).await.unwrap();
        assert_eq!(choice().await.effort.as_deref(), Some("max"));
        // Another model: its own API and address; the effort it does not offer goes.
        choose_with(&state, claude, &code, Some("claude-opus-5-5"), None).await.unwrap();
        let now = choice().await;
        let facts = now.facts.clone().unwrap();
        assert_eq!((facts.api, facts.endpoint), (Some(Api::Anthropic), Some(format!("{site}/inference/anthropic/v1"))));
        assert_eq!(facts.thinking.as_deref(), Some("adaptive"), "an Anthropic model that sets its own effort thinks adaptively");
        assert_eq!(now.effort, None);
        // What the harness is given: through the gateway, its token for that model and address alone.
        crate::gateway::tests::started();
        let calls = crate::agent_tools::Calls::default();
        let answer = crate::harness::native::gate(&state, claude.id, &calls, false).await;
        assert_eq!(answer["ok"], true, "{answer}");
        let endpoint = &answer["endpoint"];
        assert_eq!((endpoint["api"].as_str(), endpoint["model"].as_str()), (Some("anthropic"), Some("claude-opus-5-5")));
        assert_eq!(endpoint["thinking"], "adaptive");
        assert!(endpoint["url"].as_str().unwrap().starts_with("http://127.0.0.1:"));
        let token = endpoint["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("polybius-") && !answer.to_string().contains("zen-key"));
        // (The same token while the model is the same.)
        assert_eq!(crate::harness::native::gate(&state, claude.id, &calls, false).await["endpoint"]["token"], token.as_str());
        // A Gemini model and one of OpenAI's Responses: each its own API, address and thinking, as the gateway reaches
        // it; one whose APIs Polybius speaks none of is never chosen.
        choose_with(&state, claude, &code, Some("gemini-4-neon"), Some("xhigh")).await.unwrap();
        let facts = choice().await.facts.unwrap();
        assert_eq!((facts.api, facts.endpoint), (Some(Api::Gemini), Some(format!("{site}/inference/google/v1beta"))));
        let endpoint = crate::harness::native::gate(&state, claude.id, &calls, false).await["endpoint"].clone();
        let said = |key: &str| endpoint[key].as_str().map(str::to_owned);
        let api = (said("api"), said("thinking"), said("effort"));
        assert_eq!(api, (Some("gemini".into()), Some("level".into()), Some("xhigh".into())));
        assert_eq!((endpoint["window"].as_u64(), endpoint["output"].as_u64()), (Some(1_048_576), Some(65_536)));
        choose_with(&state, claude, &code, Some("gpt-5.5"), None).await.unwrap();
        let facts = choice().await.facts.unwrap();
        assert_eq!((facts.api, facts.endpoint), (Some(Api::Responses), Some(format!("{site}/inference/openai/v1"))));
        let endpoint = crate::harness::native::gate(&state, claude.id, &calls, false).await["endpoint"].clone();
        assert_eq!((endpoint["api"].as_str(), endpoint["thinking"].as_str()), (Some("responses"), Some("summarized")));
        // (Its window holds what it writes too: what it reads, apart; the efforts it offers, for its summaries.)
        let limits = (endpoint["window"].as_u64(), endpoint["input"].as_u64(), endpoint["output"].as_u64());
        assert_eq!(limits, (Some(1_050_000), Some(922_000), Some(128_000)));
        assert_eq!(endpoint["efforts"], json!(["none", "low", "medium", "high", "xhigh"]));
        let refused = choose_with(&state, claude, &code, Some("gemini-deep-think"), None).await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))), "{refused:?}");
        assert_eq!(choice().await.model.as_deref(), Some("gpt-5.5"));
        // Another kind: its key and model go; the key is never shown back.
        set_provider(&state, ada, claude, Some("anthropic"), None, None).await.unwrap();
        let now = choice().await;
        let own = own_now().await;
        assert_eq!((own.url.as_str(), own.hint.as_deref(), now.model.as_deref()), ("https://api.anthropic.com/v1", None, None));
        assert!(crate::harness::native::target(&state, claude.id, &now).await.is_err(), "no key, no model yet");
        // An OpenAI-compatible server waits for its address.
        set_provider(&state, ada, claude, Some("openai-compatible"), None, None).await.unwrap();
        let own = own_now().await;
        assert_eq!(own.url, "");
        assert_eq!(catalog_of(&state, &own).await.unwrap_err(), "give its address first");
        // Its provider goes with it.
        let made = make(&state, ada, &polybius_protocol::NewAgent { name: "Ari".into(), username: "ari".into(), harness: Some("polybius".into()) }, Some(code.clone())).await.unwrap();
        set_provider(&state, ada, &made, Some("opencode-zen"), None, Some("k-0000abcd")).await.unwrap();
        assert!(crate::providers::own(&state, made.id).await.unwrap().is_some());
        remove(&state, ada, &made, true).await.unwrap();
        assert!(crate::providers::own(&state, made.id).await.unwrap().is_none());
        let conn = state.accounts.conn().await;
        let mut rows = conn.query("SELECT COUNT(*) FROM providers WHERE agent_id = ?1", [made.id]).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0, "its key went with it");
        drop(rows);
        drop(conn);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn antigravity_models_are_parsed_from_tab_lines() {
        let out = "Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\nclaude-opus-5-5-high\tClaude Opus 5.5 (High)\n";
        let got = parse_antigravity_models(out);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].id.as_str(), got[0].label.as_str()), ("gemini-4-neon-high", "Gemini 4 Neon (High)"));
        assert_eq!((got[1].id.as_str(), got[1].label.as_str()), ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"));
    }

    #[test]
    fn the_harnesses_an_agent_can_work_through() {
        let code = Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        assert_eq!(harness_for(&code, "claude-code").unwrap(), Kind::ClaudeCode);
        assert_eq!(harness_for(&code, "polybius").unwrap(), Kind::Polybius);
        assert!(matches!(harness_for(&code, "opencode"), Err(ApiError::BadRequest(_))));
        assert_eq!(harness_for(&code, "codex").unwrap(), Kind::Codex);
        assert_eq!(harness_for(&code, "antigravity").unwrap(), Kind::Antigravity);
        assert!(matches!(harness_for(&code, "gemini"), Err(ApiError::BadRequest(_))));
        let api = Backend::Anthropic { key: "k".into(), model: "claude-opus-5-5".into(), effort: None };
        assert!(matches!(harness_for(&api, "claude-code"), Err(ApiError::BadRequest(_))));
        assert_eq!(harness_for(&api, "polybius").unwrap(), Kind::Polybius);
        assert_eq!(harness_for(&api, "codex").unwrap(), Kind::Codex);
        assert_eq!(harness_for(&api, "antigravity").unwrap(), Kind::Antigravity);
    }

    #[tokio::test]
    async fn switching_an_agents_harness_resets_its_session() {
        let (state, data, users) = crate::agent_tools::tests::workspace("agent-switch-harness").await;
        let claude = &users[3];
        let code = Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        // Seed an existing Claude Code session (as an established agent has before switching).
        crate::jobs::keep_agent_session(&state.db, claude.id, "old-claude-session", Some(Kind::ClaudeCode)).await;
        assert_eq!(crate::jobs::agent_session(&state.db, claude.id).await.as_deref(), Some("old-claude-session"));

        // Re-selecting the same harness keeps the session intact.
        choose_harness_with(&state, claude, &code, "claude-code").await.unwrap();
        assert_eq!(crate::jobs::agent_session(&state.db, claude.id).await.as_deref(), Some("old-claude-session"));

        // Switching to Antigravity forgets the old session and clears model/effort.
        crate::harness::setting::change(&state.db, &claude.username, |c| c.model = Some("claude-opus-5-5".into())).await.unwrap();
        choose_harness_with(&state, claude, &code, "antigravity").await.unwrap();
        assert_eq!(crate::jobs::agent_session(&state.db, claude.id).await, None, "old harness session must be forgotten");
        let after = crate::harness::setting::of(&state.db, Some(claude.id)).await;
        assert_eq!((after.kind(), after.model.as_deref()), (Kind::Antigravity, None));

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
