//! Agents in the room: an AI agent is a member of the workspace (`@claude` by default), with a direct conversation with
//! everyone. It answers when it is mentioned in a channel (in the message's thread; a mention invites it into the
//! channel) and in its own direct conversations. Working, it is told of what is new there by a notice and reads it with
//! its tools (see `notices`); only talking, it reads the conversation as the people do: the recent messages, or the
//! whole thread, with the voice messages' transcripts. It never reads a direct conversation between people. Asked
//! anywhere, it works in the workspace, contained on the server, with every channel's repository (see `work`).
//!
//! Where its answers come from is set by `POLYBIUS_AGENT`:
//! - `claude-code`: Claude Code on this server (`claude -p`, the binary in `POLYBIUS_CLAUDE_BIN`, `claude` by default),
//!   under the account it is signed in with, so a team's Claude subscription. Talking, it runs with every tool switched
//!   off; working in a channel's repository, with its tools, contained, and signed in on its own.
//! - `anthropic`: the Claude API, with the key in `ANTHROPIC_API_KEY`.
//! - `openai`: any server that speaks the OpenAI chat completions API (another provider, or a model the team hosts with
//!   vLLM, llama.cpp or the like), at `POLYBIUS_AGENT_URL` (its base, ending in `/v1`), with `POLYBIUS_AGENT_API_KEY` if it
//!   needs one.
//!
//! `POLYBIUS_AGENT_MODEL` picks the model (required for `openai`), `POLYBIUS_AGENT_EFFORT` the effort (Claude only), and
//! `POLYBIUS_AGENT_USERNAME` and `POLYBIUS_AGENT_NAME` the agent's handle and name (`claude`, `Claude`). The heads
//! choose in the settings, for each agent, the harness it works through, the model and the effort (over the
//! environment's), and what it may do on its own as it works (its permission mode): see `harness::setting`. Without
//! `POLYBIUS_AGENT` (and without an `ANTHROPIC_API_KEY`, which then means `anthropic`), there is no agent.

use std::process::Stdio;

use axum::{Json, extract::State};
use polybius_protocol::{
    AgentCode, AgentSetup, AgentSignIn, Channel, ChannelKind, Choice, EditAgent, Event, HarnessChoice, Id, LineAnchor, Message,
    NewMessage, User,
    words::{phrase, words},
};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::{
    AppState,
    auth::{CurrentUser, user_where},
    ended::Ending,
    error::{ApiError, ApiResult},
    harness::Kind,
};

/// The Claude models an admin chooses from, newest first in each line, and how each is shown.
pub const MODELS: [(&str, &str); 4] = [
    ("claude-opus-5-5", "Claude Opus 5.5"),
    ("claude-fable-5-2", "Claude Fable 5.2"),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
    ("claude-haiku-5-5", "Claude Haiku 5.5"),
];

/// How hard the agent thinks (Claude's effort), as people read it.
pub const EFFORTS: [(&str, &str); 5] = [
    ("low", phrase("Low")),
    ("medium", phrase("Medium")),
    ("high", phrase("High")),
    ("xhigh", phrase("Extra")),
    ("max", phrase("Max")),
];

/// What the agent may do on its own while it works (Claude Code's permission modes, one each), as people read it. What a
/// mode would ask about is asked in the conversation (see `approvals`).
pub const PERMISSIONS: [(&str, &str); 4] = [
    ("plan", phrase("Plan")),
    ("accept-edits", phrase("Accept edits")),
    ("auto", phrase("Auto")),
    ("bypass", phrase("Bypass permissions")),
];

/// The permission mode when none is chosen: anything, its container being the limit.
pub const DEFAULT_PERMISSIONS: &str = "bypass";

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
            Backend::ClaudeCode { bin: var("POLYBIUS_CLAUDE_BIN").unwrap_or_else(|| "claude".to_owned()), model, effort }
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
/// the heads chose for it (its harness's setting, see `harness::setting`), in place of the environment's.
pub async fn configured_in(db: &crate::db::Db) -> Option<Agent> {
    let mut agent = configured()?;
    if let Some(name) = crate::db::setting(db, NAME_SETTING).await.ok().flatten().filter(|n| !n.is_empty()) {
        agent.name = name;
    }
    let crate::harness::setting::Choice { model, effort, .. } = crate::harness::setting::of_agent(db, &agent.username).await;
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
    Some(agent)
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
        Ok(Some((user, _))) if user.is_agent => {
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
            // The handle changed: the workspace's one agent account takes the new one, keeping its conversations.
            let agents = crate::accounts::agents_of(&state.accounts, state.workspace.id).await.unwrap_or_default();
            if let [only] = agents.as_slice() {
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
                    if let Ok(Some((user, _))) = user_where(&state.db, "username = ?1", username.as_str()).await {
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
            if let Ok(Some((user, _))) = user_where(&state.db, "username = ?1", username.as_str()).await {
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

/// The agent's permission mode, as the heads chose it in the settings (its harness's setting, see `harness::setting`),
/// or the default.
pub async fn permissions_in(db: &crate::db::Db) -> &'static str {
    let username = configured().map_or_else(|| USERNAME.to_owned(), |agent| agent.username);
    let chosen = crate::harness::setting::of_agent(db, &username).await.permissions.unwrap_or_default();
    PERMISSIONS.iter().map(|(id, _)| *id).find(|id| *id == chosen).unwrap_or(DEFAULT_PERMISSIONS)
}

/// A permission mode as it is typed (`bypass`, `accept-edits`…, or Claude Code's own name, `acceptEdits` say), if
/// it is one.
fn permission_mode(typed: &str) -> Option<&'static str> {
    let plain: String = typed.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase();
    match plain.as_str() {
        "plan" => Some("plan"),
        "acceptedits" => Some("accept-edits"),
        "auto" => Some("auto"),
        "bypass" | "bypasspermissions" => Some("bypass"),
        _ => None,
    }
}

/// What an admin sees of the agent: what it answers through, its model and effort and their choices, and whether it
/// can work in the workspace. None without an agent.
pub async fn setup(state: &AppState) -> ApiResult<Option<AgentSetup>> {
    let Some(agent) = configured_in(&state.db).await else { return Ok(None) };
    let (model, effort, claude) = match &agent.backend {
        Backend::ClaudeCode { model, effort, .. } => (model.clone(), effort.clone(), true),
        Backend::Anthropic { model, effort, .. } => (Some(model.clone()), effort.clone(), true),
        Backend::OpenAi { model, .. } => (Some(model.clone()), None, false),
    };
    let choices =
        |list: &[(&str, &str)]| list.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect();
    let problem = crate::work::unable(state, &agent).await;
    // (Only Claude Code works in the workspace, so only it has permissions.)
    let works_with_tools = matches!(agent.backend, Backend::ClaudeCode { .. });
    // (The harnesses are for an agent that works in the workspace: OpenCode can be chosen once there is a provider.)
    let choice = crate::harness::setting::of_agent(&state.db, &agent.username).await;
    let harness = choice.kind();
    let providers = crate::providers::choices(state).await;
    let harnesses = Kind::ALL
        .into_iter()
        .filter(|_| works_with_tools)
        .map(|kind| HarnessChoice {
            id: kind.id().to_owned(),
            label: kind.name().to_owned(),
            ready: kind.ready() && (kind != Kind::OpenCode || !providers.is_empty()),
        })
        .collect();
    // Through OpenCode, its provider's models (listed by the provider, on the page); no effort of Claude's.
    let opencode = harness == Kind::OpenCode;
    let (signed_in, can_sign_in) = match &agent.backend {
        Backend::ClaudeCode { bin, .. } => {
            let signed = crate::work::signed_in(bin, &state.layout).await;
            (signed, !signed && crate::work::claude_with_folder(bin, &state.layout, &[]).is_ok())
        }
        _ => (true, false),
    };
    Ok(Some(AgentSetup {
        name: agent.name.clone(),
        username: agent.username.clone(),
        backend: kind_name(&agent.backend).to_owned(),
        harness: harness.id().to_owned(),
        harnesses,
        provider: choice.provider.clone().filter(|_| opencode),
        providers: if works_with_tools { providers } else { Vec::new() },
        // (Through OpenCode, only the model chosen for it: the environment's is a Claude model.)
        model: if opencode { choice.model.clone() } else { model },
        effort: effort.filter(|_| !opencode),
        models: if claude && !opencode { choices(&MODELS) } else { Vec::new() },
        efforts: if claude && !opencode { choices(&EFFORTS) } else { Vec::new() },
        permissions: permissions_in(&state.db).await.to_owned(),
        permission_modes: if works_with_tools { choices(&PERMISSIONS) } else { Vec::new() },
        approvals: crate::approvals::approvals_in(&state.db).await.to_owned(),
        approval_choices: if works_with_tools { crate::approvals::choices() } else { Vec::new() },
        works: problem.is_none(),
        problem,
        signed_in,
        can_sign_in,
    }))
}

/// The agent's Claude Code program, for signing in and out (an admin: its account is the server's); an error if it
/// answers through an API.
async fn claude_bin(state: &AppState, me: &User) -> ApiResult<String> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::SignInAgent).await?;
    match configured().map(|a| a.backend) {
        Some(Backend::ClaudeCode { bin, .. }) => Ok(bin),
        Some(_) => Err(ApiError::BadRequest("The agent answers through an API: it has nothing to sign in to.".into())),
        None => Err(ApiError::NotFound("There is no agent in this workspace.".into())),
    }
}

/// `POST /api/agent/sign-in`: starts signing the agent in to Claude; answers Claude's page.
pub async fn sign_in(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<AgentSignIn>> {
    let bin = claude_bin(&state, &me).await?;
    let url = crate::work::start_sign_in(&bin, &state.layout).await.map_err(|e| ApiError::Conflict(e.into()))?;
    Ok(Json(AgentSignIn { url }))
}

/// `POST /api/agent/sign-in/code`: finishes it with the code from Claude's page.
pub async fn sign_in_code(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<AgentCode>,
) -> ApiResult<Json<AgentSetup>> {
    let bin = claude_bin(&state, &me).await?;
    crate::work::finish_sign_in(&bin, &state.layout, &form.code).await.map_err(|e| ApiError::BadRequest(e.into()))?;
    tracing::info!("{} signed the agent in to Claude", me.username);
    setup(&state).await?.map(Json).ok_or_else(|| ApiError::NotFound("There is no agent in this workspace.".into()))
}

/// `DELETE /api/agent/sign-in`: gives up a sign-in under way.
pub async fn cancel_sign_in(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<()> {
    claude_bin(&state, &me).await?;
    crate::work::cancel_sign_in().await;
    Ok(())
}

/// `POST /api/agent/sign-out`: signs the agent out of Claude.
pub async fn sign_out(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<AgentSetup>> {
    let bin = claude_bin(&state, &me).await?;
    crate::work::sign_out(&bin, &state.layout).await.map_err(|e| ApiError::Conflict(e.into()))?;
    tracing::info!("{} signed the agent out of Claude", me.username);
    setup(&state).await?.map(Json).ok_or_else(|| ApiError::NotFound("There is no agent in this workspace.".into()))
}

/// Sets the agent's model, effort and permission mode, each if given (empty: back to the default), in its harness's
/// setting (see `harness::setting`). A Claude backend takes a Claude model (one of `MODELS`, or another by its full
/// name) and one of `EFFORTS`; another backend, any model it names. Only Claude Code, which works in the workspace,
/// takes a permission mode (one of `PERMISSIONS`).
pub async fn choose(state: &AppState, model: Option<&str>, effort: Option<&str>, permissions: Option<&str>) -> ApiResult<()> {
    let agent = configured().ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    // (Through OpenCode, a model of its provider's, by its name there, and no effort of Claude's.)
    let opencode = crate::harness::setting::of_agent(&state.db, &agent.username).await.kind() == Kind::OpenCode;
    let claude = !matches!(agent.backend, Backend::OpenAi { .. }) && !opencode;
    if let Some(model) = model.map(str::trim) {
        let sane = model.len() <= 100 && model.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c));
        let fits = !claude || MODELS.iter().any(|(id, _)| *id == model) || model.starts_with("claude-");
        if !model.is_empty() && !(sane && fits) {
            return Err(ApiError::BadRequest(words("{model} is not a model the agent can use.").with("model", model)));
        }
    }
    if let Some(effort) = effort.map(str::trim)
        && !effort.is_empty()
        && !(claude && EFFORTS.iter().any(|(id, _)| *id == effort))
    {
        return Err(ApiError::BadRequest("The effort is low, medium, high, xhigh (extra) or max.".into()));
    }
    let mode = match permissions.map(str::trim) {
        Some(permissions) => {
            let mode = if permissions.is_empty() { Some("") } else { permission_mode(permissions) };
            let Some(mode) = mode.filter(|_| matches!(agent.backend, Backend::ClaudeCode { .. })) else {
                return Err(ApiError::BadRequest(
                    "The permission mode is plan, accept-edits, auto or bypass (and only Claude Code has one).".into(),
                ));
            };
            Some(mode)
        }
        None => None,
    };
    if model.is_none() && effort.is_none() && mode.is_none() {
        return Ok(());
    }
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if let Some(model) = model {
            choice.model = Some(model.trim().to_owned());
        }
        if let Some(effort) = effort {
            choice.effort = Some(effort.trim().to_owned());
        }
        if let Some(mode) = mode {
            choice.permissions = Some(mode.to_owned());
        }
    })
    .await
}

/// Sets the harness the agent works through (one of `harness::Kind::ALL` that Polybius can run), in its harness's
/// setting. Only an agent that works in the workspace (on Claude Code) has one. OpenCode needs a provider: the first
/// one, if the agent has none yet. A new harness starts with its own default model and effort (a model is its
/// provider's), and its sessions anew (one harness cannot carry on another's).
pub async fn choose_harness(state: &AppState, harness: &str) -> ApiResult<()> {
    let agent = configured().ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    let kind = harness_for(&agent.backend, harness)?;
    let first = crate::providers::all(state).await?.into_iter().next().map(|p| p.id.to_string());
    if kind == Kind::OpenCode && first.is_none() {
        return Err(ApiError::BadRequest("OpenCode needs a provider: add one in Providers first.".into()));
    }
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if choice.kind() != kind {
            choice.model = None;
            choice.effort = None;
        }
        if kind == Kind::OpenCode && choice.provider.is_none() {
            choice.provider = first;
        }
        choice.harness = Some(kind.id().to_owned());
    })
    .await
}

/// Sets the provider of the agent's model, for OpenCode (a provider's id; empty: none).
pub async fn choose_provider(state: &AppState, provider: &str) -> ApiResult<()> {
    let agent = configured().ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    let provider = provider.trim();
    if !provider.is_empty() && crate::providers::named(state, Some(provider)).await.is_none() {
        return Err(ApiError::BadRequest("There is no such provider.".into()));
    }
    crate::harness::setting::change(&state.db, &agent.username, |choice| {
        if choice.provider.as_deref() != Some(provider) {
            choice.model = None;
        }
        choice.provider = Some(provider.to_owned());
    })
    .await
}

/// The harness `harness` names, if an agent answering through `backend` can work through it now.
fn harness_for(backend: &Backend, harness: &str) -> ApiResult<Kind> {
    if !matches!(backend, Backend::ClaudeCode { .. }) {
        return Err(ApiError::BadRequest("The agent answers through an API: it works through no harness.".into()));
    }
    let Some(kind) = Kind::of(harness) else {
        return Err(ApiError::BadRequest(words("{harness} is not a harness Polybius knows.").with("harness", harness.trim())));
    };
    if !kind.ready() {
        return Err(ApiError::BadRequest(words("{harness} is not available yet.").with("harness", kind.name())));
    }
    Ok(kind)
}

/// `GET /api/agent`: the agent, as a head sees it.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<AgentSetup>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::ManageAgent)?;
    setup(&state).await?.map(Json).ok_or_else(|| ApiError::NotFound("There is no agent in this workspace.".into()))
}

/// `PUT /api/agent`: a head chooses the agent's harness, its model, how hard it thinks, what it may do on its own and who
/// approves what it asks.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditAgent>,
) -> ApiResult<Json<AgentSetup>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::ManageAgent)?;
    if let Some(provider) = form.provider.as_deref() {
        choose_provider(&state, provider).await?;
    }
    if let Some(harness) = form.harness.as_deref() {
        choose_harness(&state, harness).await?;
    }
    choose(&state, form.model.as_deref(), form.effort.as_deref(), form.permissions.as_deref()).await?;
    if let Some(approvals) = form.approvals.as_deref() {
        crate::approvals::choose(&state, approvals).await?;
    }
    setup(&state).await?.map(Json).ok_or_else(|| ApiError::NotFound("There is no agent in this workspace.".into()))
}

fn kind_name(backend: &Backend) -> &'static str {
    match backend {
        Backend::ClaudeCode { .. } => "Claude Code",
        Backend::Anthropic { .. } => "the Claude API",
        Backend::OpenAi { .. } => "an OpenAI-compatible API",
    }
}

/// Whether a message asks for the agent: any message in a direct conversation with it, or a mention of `@username` in
/// a channel. A mention in a direct conversation between people does not reach it: it cannot read or answer there.
fn addressed(body: &str, channel: &Channel, agent: Id, username: &str) -> bool {
    match channel.kind {
        ChannelKind::Direct => return channel.members.contains(&agent),
        ChannelKind::Channel => {}
    }
    mentions(body, username)
}

/// Whether `body` mentions `username`: `@` and the whole handle (letters, digits, `.`, `_`, `-`, without a final `.`),
/// as the client marks them, so `@claude.smith` is someone else, and `me@claude.ai` is no mention at all.
pub fn mentions(body: &str, username: &str) -> bool {
    let lower = body.to_lowercase();
    lower.match_indices('@').any(|(at, _)| {
        let before_ok = lower[..at].chars().last().is_none_or(|c| !c.is_alphanumeric());
        let after = &lower[at + 1..];
        let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(after.len());
        before_ok && after[..len].trim_end_matches('.') == username
    })
}

/// Whether an edit from `before` to `after` newly asks for the agent: only in a channel, when the mention of
/// `@username` is new. A direct conversation is left out: every message there already asks it.
pub(crate) fn newly_addressed(before: &str, after: &str, channel: &Channel, username: &str) -> bool {
    channel.kind == ChannelKind::Channel && !mentions(before, username) && mentions(after, username)
}

/// Makes sure the configured agent is in the workspace, and that everyone has a direct conversation with it. Returns
/// whether it is.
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

/// Opens the direct conversation between the agent and `user_id`, if there is an agent and it is not open yet, so
/// Claude is in everyone's sidebar.
pub async fn open_direct_with(state: &AppState, user_id: Id) {
    let Some(config) = configured() else { return };
    let Ok(Some((agent, _))) = user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str()).await else {
        return;
    };
    let _gate = state.writes.lock().await;
    match crate::chat::direct_between(state, user_id, agent.id).await {
        Ok((_, true)) => tracing::info!("Opened {}'s conversation with user {user_id}", agent.display_name),
        Ok((_, false)) => {}
        Err(e) => tracing::error!("Could not open the agent's conversation with user {user_id}: {e}"),
    }
}

/// Called after every message posted by a person: if it asks for the agent, the agent answers in the background. The
/// request is kept until its answer is posted (see `pending`).
pub fn consider(state: &AppState, channel: &Channel, message: &Message, author: &User) {
    ask_if(state, channel, message, author, |config, agent, channel, message| {
        addressed(&message.body, channel, agent.id, &config.username)
    });
}

/// Called after every edit by a person: an edit that newly mentions the agent in a channel asks it, as a new message
/// mentioning it would. In a direct conversation every message already asks it, and an edit there reaches the session
/// working on it (see `edited_since`); an edit of a message that already mentioned it asks nothing more. An edit that
/// asks nothing is told to it, if the message was addressed to it and it had read it (see `message_edits::notice`).
pub fn consider_edit(state: &AppState, channel: &Channel, before: &str, message: &Message, author: &User) {
    let before = before.to_owned();
    ask_if(state, channel, message, author, move |config, _, channel, message| {
        newly_addressed(&before, &message.body, channel, &config.username)
    });
}

/// The agent answers `message` in the background if `asks` says the message asks for it, and the author is a person.
fn ask_if<F>(state: &AppState, channel: &Channel, message: &Message, author: &User, asks: F)
where
    F: FnOnce(&Agent, &User, &Channel, &Message) -> bool + Send + 'static,
{
    // Without a configuration (removed since the agent joined), it stays quiet rather than answer with errors.
    if configured().is_none() || author.is_agent {
        return;
    }
    let (state, channel, message) = (state.clone(), channel.clone(), message.clone());
    tokio::spawn(async move {
        let Some(config) = configured_in(&state.db).await else { return };
        let Ok(Some((agent, _))) = user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str()).await
        else {
            return;
        };
        if !asks(&config, &agent, &channel, &message) {
            return;
        }
        // Mentioned in a channel it is not in: the mention invites it.
        let channel = match crate::chat::add_member(&state, channel, agent.id).await {
            Ok(channel) => channel,
            Err(e) => {
                tracing::error!("Could not bring the agent into channel: {e}");
                return;
            }
        };
        crate::pending::accept(&state.db, message.id, place_of(&channel, &message), message.author_id).await;
        carry(&state, &config, &agent, channel, message, false).await;
    });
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
    let message = with_transcripts(state, message).await;
    let place = place_of(&channel, &message);
    let thinking = |active| Event::Thinking { channel_id: place.0, thread_root: place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(&channel), thinking(true));
    // It works in the workspace if it can (from a channel or a direct conversation alike); otherwise it talks.
    let unable = crate::work::unable(state, config).await;
    let worked = match &unable {
        None => {
            // Its members see how the work goes, and the admin may stop it.
            let job = crate::jobs::Job::begin(state, &channel, place, agent.id, message.author_id);
            if crate::resident::enabled() {
                match crate::work::resident_work(state, config, agent, &channel, &message, job, again).await {
                    // The place's session answers, as each turn ends, and forgets the request then.
                    Ok(None) => return,
                    Ok(Some(done)) => Some(Ok(done)),
                    Err(problem) => Some(Err(problem)),
                }
            } else {
                let asked = if again { crate::work::Asked::Again } else { crate::work::Asked::Message };
                Some(crate::work::work(state, config, agent, &channel, &message, &job, asked).await)
            }
        }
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
        crate::pending::answered(&state.db, &[message.id]).await;
    }
    state.live.send(crate::chat::audience(&channel), thinking(false));
}

/// Runs a request kept again (at start-up, or when a restart did not happen after all), in its place. One whose
/// message or conversation is gone, or whose channel was archived, is dropped.
pub(crate) async fn carry_again(state: AppState, pending: crate::pending::Pending) {
    let Some(config) = configured_in(&state.db).await else {
        tracing::warn!("No agent to run again the request of message {}: it stays kept", pending.message);
        return;
    };
    let Ok(Some((agent, _))) = user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str()).await else {
        tracing::warn!("The agent has no account to run again the request of message {}", pending.message);
        return;
    };
    let channel = crate::chat::channel_by_id(&state.db, pending.place.0).await.map(|c| c.filter(|c| c.archived_at.is_none()));
    let message = crate::chat::message_by_id(&state.db, pending.message).await;
    let (Ok(Some(channel)), Ok(Some(message))) = (channel, message) else {
        tracing::info!("The request of message {} to the agent is gone: it is dropped", pending.message);
        crate::pending::answered(&state.db, &[pending.message]).await;
        return;
    };
    tracing::info!("The agent runs again the request of message {} in channel {}", message.id, channel.id);
    carry(&state, &config, &agent, channel, message, true).await;
}

/// One scheduled look at a channel (see `looks`). A channel archived or deleted meanwhile is not looked in on.
pub(crate) async fn look_in(state: &AppState, channel_id: Id, minutes: i64) -> Result<(), String> {
    let config = configured_in(&state.db).await.ok_or("there is no agent")?;
    if let Some(problem) = crate::work::unable(state, &config).await {
        return Err(problem);
    }
    let said = |e: ApiError| e.to_string();
    let (agent, _) = user_where(&state.db, "username = ?1 AND is_agent = 1", config.username.as_str())
        .await
        .map_err(said)?
        .ok_or("the agent has no account")?;
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.map_err(said)?;
    let Some(channel) = channel.filter(|c| c.kind == ChannelKind::Channel && c.archived_at.is_none()) else {
        tracing::info!("The agent does not look in on channel {channel_id}: it is gone or archived");
        return Ok(());
    };
    // The look is for one of the channel's leads (the first of them in it), else the workspace's first head: its work
    // has their rights.
    let users = crate::auth::all_users(&state.db).await.map_err(said)?;
    let lead = channel
        .members
        .iter()
        .find_map(|m| users.iter().find(|u| u.id == *m && !u.is_agent && polybius_protocol::access::leads(&channel, u.id)));
    let head = || users.iter().find(|u| polybius_protocol::access::workspace_role(u) == polybius_protocol::Role::Head);
    let admin = lead.or_else(head).cloned().ok_or("the workspace has no head")?;
    let name = channel.name.clone();
    let every = crate::looks::every(minutes);
    let channel = crate::chat::add_member(state, channel, agent.id).await.map_err(said)?;
    // Its thread there, made the first time (and again if it was deleted).
    let key = format!("agent_schedule_thread_{}", channel.id);
    let kept = crate::db::setting(&state.db, &key).await.map_err(said)?.and_then(|id| id.parse::<Id>().ok());
    let root = match kept {
        Some(id) if crate::chat::message_by_id(&state.db, id).await.map_err(said)?.is_some() => id,
        _ => {
            // (Polybius's words, as a notice of its own: the agent's come in the thread.)
            let body = words(
                "{agent} looks in on #{channel} here {every}, on its own, and says something when something needs a person.",
            )
            .with("agent", &agent.display_name)
            .with("channel", &name)
            .with("every", crate::looks::every_words(minutes));
            let root = crate::chat::post_notice(state, channel.id, &agent, None, &body.into()).await.map_err(said)?;
            crate::db::set_setting(&state.db, &key, Some(&root.id.to_string())).await.map_err(said)?;
            root.id
        }
    };
    // The look goes on from the thread's newest message, in the name of whom it is for (whose rights it has).
    let thread = crate::chat::thread_messages(&state.db, root).await.map_err(said)?;
    let mut message = thread.last().cloned().ok_or("the thread is empty")?;
    message.author_id = admin.id;
    let standing = format!(
        "No one has written: this is your scheduled look at #{name}, {every}, set up by the workspace's heads, for \
         {admin}. Do what the workspace's {instructions} says to do on these looks for this channel: follow what \
         is under way and act on what is due. If nothing needs a person, send nothing and answer only the word quiet; \
         otherwise send here, with your workspace tools, a short message saying what they should know or decide (what \
         is for someone in particular may go to them directly).",
        admin = admin.display_name,
        instructions = crate::work::INSTRUCTIONS
    );
    let place = (channel.id, Some(root));
    let job = crate::jobs::Job::begin(state, &channel, place, agent.id, admin.id);
    let thinking = |active| Event::Thinking { channel_id: place.0, thread_root: place.1, user_id: agent.id, active };
    state.live.send(crate::chat::audience(&channel), thinking(true));
    let done =
        crate::work::work(state, &config, &agent, &channel, &message, &job, crate::work::Asked::Standing(&standing)).await;
    // (Its members' progress line goes away even when the look was quiet and nothing is posted.)
    state.live.send(crate::chat::audience(&channel), thinking(false));
    let done = done?;
    let quiet = quiet(&done.answer);
    // (A look a restart cut short does not run again: the next one comes on time, so it is said only when it left
    // changes. A quiet look says nothing, and only where its changes went is said, as when the agent sent what it had
    // to say itself, through its tools: its final text has nothing to post then, see `speaking`.)
    let answer = if quiet || done.resumes { String::new() } else { done.answer };
    let notice = match (done.resumes, done.notice) {
        (true, _) if done.changes.is_empty() => None,
        (true, _) => Some(words("A restart of Polybius cut {agent}'s look short.").with("agent", &agent.display_name)),
        (false, notice) => notice,
    };
    let ending = Ending::of(answer, done.sent_here, notice, &done.changes);
    crate::ended::post(state, &channel, &agent, Some(root), None, ending).await;
    Ok(())
}

/// Whether the agent's answer says nothing: empty, or only the word quiet (on its scheduled looks, or when told someone
/// came back, it answers so when nothing needs a person, and nothing is posted; nor is a turn that ends so text written
/// outside a tool call, see `speaking`).
pub(crate) fn quiet(answer: &str) -> bool {
    let words = answer.trim().trim_matches(|c: char| !c.is_alphanumeric());
    words.is_empty() || words.eq_ignore_ascii_case("quiet")
}

/// The message once its voice recordings are transcribed, when a transcription command is configured (it runs in the
/// background after the upload); after two minutes the agent reads it as it is.
async fn with_transcripts(state: &AppState, message: Message) -> Message {
    let waiting = |m: &Message| {
        m.attachments.iter().any(|a| a.kind == polybius_protocol::AttachmentKind::Voice && a.transcript.is_none())
    };
    if !waiting(&message) || std::env::var("POLYBIUS_TRANSCRIBE").is_err() {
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
/// the message `after` if given, up to the request, and the newest message in it. With an `inbox` (to work), the files
/// attached to them are given to the agent there, and it is told where. The agent has read the place up to the request
/// then (its read receipt).
pub async fn transcript_since(
    state: &AppState,
    reader: Id,
    channel: &Channel,
    message: &Message,
    after: Option<Id>,
    inbox: Option<&mut crate::inbox::Inbox>,
) -> Result<(String, Id), String> {
    let mut messages = place_messages(state, channel, message).await?;
    // Up to the request itself: what came after it is the next piece of work's, read then (a request waiting its turn
    // must not act on a later message, someone else's maybe, with this asker's rights).
    messages.retain(|m| after.is_none_or(|after| m.id > after) && m.id <= message.id);
    let newest = message.id;
    let inbox = inbox.map(|inbox| {
        inbox.replan(&messages);
        &*inbox
    });
    let rendered = render(state, &messages, inbox).await?;
    crate::reads::mark(state, reader, channel, message.thread_root, newest).await;
    Ok((rendered, newest))
}

/// The messages of the place a message is in, up to `seen`, edited after `seen_at`: what a session read there and
/// has changed since, rendered as `transcript_since` renders them, each after a line saying so. Empty when none was.
pub async fn edited_since(
    state: &AppState,
    channel: &Channel,
    message: &Message,
    seen: Id,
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

/// Whether a message was read up to `seen` and edited after `seen_at`.
fn edited(message: &Message, seen: Id, seen_at: i64) -> bool {
    message.id <= seen && message.edited_at.is_some_and(|at| at > seen_at)
}

/// The messages of the place a message is in: its thread, or the channel's latest outside threads.
async fn place_messages(state: &AppState, channel: &Channel, message: &Message) -> Result<Vec<Message>, String> {
    match message.thread_root {
        Some(root) => crate::chat::thread_messages(&state.db, root).await.map_err(|e| e.to_string()),
        None => crate::chat::recent_messages(&state.db, channel.id, CONTEXT_MESSAGES).await.map_err(|e| e.to_string()),
    }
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
        match (m.by_polybius, m.push.is_some()) {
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
    let response = reqwest::Client::new()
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
    let mut call = reqwest::Client::new().post(format!("{url}/chat/completions")).json(&request).timeout(ANSWER_TIMEOUT);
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
    use polybius_protocol::ChannelKind;

    #[test]
    fn files_are_read_where_they_were_placed() {
        use polybius_protocol::{Attachment, AttachmentKind, marks::mark};
        let file = |id: Id, name: &str, kind: AttachmentKind| Attachment {
            id,
            name: name.into(),
            mime: String::new(),
            size: 1,
            kind,
            duration_ms: None,
            transcript: (kind == AttachmentKind::Voice).then(|| "Hello".into()),
        };
        let message = Message {
            id: 9,
            channel_id: 1,
            author_id: 1,
            thread_root: None,
            body: format!("Look at this {} and tell me.", mark(1)),
            created_at: 0,
            edited_at: None,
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
        };
        // The placed one in the text, the others after it.
        assert_eq!(
            said(&message, None),
            " Look at this [attached: plan.png] and tell me. [attached: notes.pdf] [voice message: Hello]"
        );
    }

    fn channel(kind: ChannelKind, members: Vec<Id>) -> Channel {
        Channel {
            id: 1,
            kind,
            name: "general".into(),
            display_name: "General".into(),
            topic: String::new(),
            members,
            last_message_id: None,
            icon: None,
            has_folder: false,
            created_by: 1,
            repository: None,
            leads: Vec::new(),
            picture: None,
            archived_at: None,
        }
    }

    #[test]
    fn quoted_lines_keep_their_fence() {
        use polybius_protocol::{LineAnchor, LineKind, PatchLine, Side};
        let line = |kind, text: &str| PatchLine { kind, old: None, new: Some(1), text: text.into() };
        let anchor = LineAnchor {
            pull_id: 1,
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
    fn mentions_and_directs() {
        let general = channel(ChannelKind::Channel, vec![1, 2]);
        assert!(addressed("hey @claude, help", &general, 9, "claude"));
        assert!(addressed("@Claude?", &general, 9, "claude"));
        assert!(!addressed("mail me at me@claude.ai", &general, 9, "claude"));
        assert!(!addressed("@claudette hi", &general, 9, "claude"));
        assert!(!addressed("@claude.smith can you review it?", &general, 9, "claude"));
        assert!(addressed("thanks @claude.", &general, 9, "claude"));
        assert!(!addressed("hello", &general, 9, "claude"));
        assert!(addressed("ask @aria", &general, 9, "aria"));
        assert!(addressed("hello", &channel(ChannelKind::Direct, vec![1, 9]), 9, "claude"));
        // A direct conversation between people never reaches it, mention or not.
        assert!(!addressed("@claude what do you think?", &channel(ChannelKind::Direct, vec![1, 2]), 9, "claude"));
    }

    #[test]
    fn edits_that_add_a_mention() {
        let general = channel(ChannelKind::Channel, vec![1, 2]);
        assert!(newly_addressed("can you help?", "@claude can you help?", &general, "claude"));
        // Already asked, or no longer asked: nothing new.
        assert!(!newly_addressed("@claude help", "@claude, help please", &general, "claude"));
        assert!(!newly_addressed("@claude help", "help", &general, "claude"));
        assert!(!newly_addressed("help", "@claude.smith help", &general, "claude"));
        // In a direct conversation every message already asks it.
        assert!(!newly_addressed("help", "@claude help", &channel(ChannelKind::Direct, vec![1, 9]), "claude"));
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
        let message = |id: Id, edited_at: Option<i64>| Message {
            id,
            channel_id: 1,
            author_id: 1,
            thread_root: None,
            body: "Hello".into(),
            created_at: 1_000,
            edited_at,
            edits: 0,
            reply_count: 0,
            attachments: Vec::new(),
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
            notice: None,
        };
        // Read up to message 5 at the time 2,000.
        assert!(edited(&message(5, Some(2_001)), 5, 2_000));
        assert!(!edited(&message(5, Some(2_000)), 5, 2_000));
        assert!(!edited(&message(5, None), 5, 2_000));
        // A newer message is in the transcript itself.
        assert!(!edited(&message(6, Some(2_001)), 5, 2_000));
    }

    #[test]
    fn the_harnesses_an_agent_can_work_through() {
        let code = Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None };
        assert_eq!(harness_for(&code, "claude-code").unwrap(), Kind::ClaudeCode);
        assert_eq!(harness_for(&code, "opencode").unwrap(), Kind::OpenCode);
        assert!(matches!(harness_for(&code, "codex"), Err(ApiError::BadRequest(_))));
        let api = Backend::Anthropic { key: "k".into(), model: "claude-opus-5-5".into(), effort: None };
        assert!(matches!(harness_for(&api, "claude-code"), Err(ApiError::BadRequest(_))));
    }
}
