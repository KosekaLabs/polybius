//! Polybius's own harness ("Polybius"): an agent works through a model of an API (OpenCode Zen, Anthropic, OpenAI or
//! any server compatible with OpenAI's) rather than a subscription's harness. Its harness is this very program, run in
//! the agent's container as `polybius agent run CONFIG` (`run`), which speaks Claude Code's stream-json, so Polybius
//! reads it with Claude Code's own protocol (`claude_code::stream`), and everything above the harness works the same.
//!
//! - **Launched** (`Native::launch`) with what the place's folder on the server holds for it (`<place>/polybius`,
//!   outside the agent's): its configuration (`config.json`, read only at `CONFIG_SHOWN`), what Polybius tells the
//!   agent (Claude Code's same file, `claude_code::SYSTEM_FILE`, read only at its place), and its conversations
//!   (`conversations/`, written at `CONVERSATIONS_SHOWN`), so a resumed session goes on from its own, compacted as it
//!   grows near its model's window (`compact`), so it never has to be started anew for want of room. Claude Code's
//!   folder in the agent's home is hidden under an empty one (its sign-in is no business of a model of an API's), the
//!   agent's memory shown at `MEMORY_SHOWN` instead. It needs the workspace tools' socket: its tools are offered there,
//!   and its model is reached through it.
//! - **The model** is reached through Polybius's gateway (see `gateway`): before each request, the harness asks the
//!   server over the workspace tools' socket (`{"gate":"model"}`, answered by `gate`) where the gateway listens, with
//!   which token, and for which model. The token is valid while the session's tools are (it is kept with them, see
//!   `agent_tools::Calls`), for that agent, its provider and its model only; the key never enters the container. So a
//!   session kept through a restart of the server is given a new token as it goes on, and a model changed in the
//!   agent's setup is used from its next request.
//! - **The requests open** for the agent in the session's place, as Polybius keeps them until each is answered
//!   (`pending`), are told to the harness as it compacts the conversation (`{"gate":"requests"}`, answered by
//!   `requests`), so that its summary lists every one, whatever the model kept of them.
//! - **The agent's provider** is its own (made in its setup, see `agents`): a provider of `providers`, kept for the
//!   agent, with its key sealed; the model chosen from what the provider lists, with what is known of it (the API it
//!   speaks, where, its window: `setting::ModelFacts`).

pub mod commands;
pub mod compact;
pub mod conversation;
pub mod model;
pub mod permissions;
pub mod prompt;
pub mod run;
pub mod tools;

use std::path::{Path, PathBuf};

use polybius_protocol::{Id, words::words};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Harness, Kind, Launch, Protocol, SessionSpec};
use crate::{
    AppState,
    providers::{Stored, Style},
    work::view::Bind,
};

/// Where the container shows the session's configuration, its conversations, and the agent's memory (its core).
pub const CONFIG_SHOWN: &str = "/run/polybius/agent.json";
pub const CONVERSATIONS_SHOWN: &str = "/run/polybius/conversations";
pub const MEMORY_SHOWN: &str = "/run/polybius/memory.md";

/// The folder of the place's own folder that holds what the harness keeps there.
pub const FOLDER: &str = "polybius";

/// A session's configuration, as the harness reads it in its container (every path the container's).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The session's id, and whether it goes on.
    pub session: String,
    pub resuming: bool,
    /// Whether it is kept between messages, or runs once.
    pub resident: bool,
    /// Its permission mode (`agents::PERMISSIONS`).
    pub permissions: String,
    /// The folder of its conversations; what Polybius tells the agent; its memory; the workspace's instructions; its
    /// home.
    pub conversations: PathBuf,
    pub system: PathBuf,
    pub memory: Option<PathBuf>,
    pub instructions: PathBuf,
    pub home: PathBuf,
    /// The workspace tools' socket and the relay's flags (what it offers).
    pub workspace: Option<WorkspaceSocket>,
    /// The approvals' socket, when what the mode does not allow can be asked about.
    pub approvals: Option<PathBuf>,
    /// The model, when it is fixed (the tests), else asked of the server before each request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<model::Endpoint>,
    /// Where its commands' outputs go, when not the container's `/tmp` (the tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp: Option<PathBuf>,
    /// The context, in tokens, past which its conversation is compacted, when Polybius wants it compacted earlier than
    /// its model's window asks (see `compact::Marks`): none, by the window alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
}

/// The workspace tools' socket, and the relay's flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSocket {
    pub socket: PathBuf,
    pub flags: Vec<String>,
}

/// Polybius's own harness.
pub struct Native;

impl Harness for Native {
    fn kind(&self) -> Kind {
        Kind::Polybius
    }

    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String> {
        let Some(tools) = spec.tools else {
            return Err("Polybius's harness needs the workspace tools, which could not be opened for this work".into());
        };
        let own = spec.folder.join(FOLDER);
        let conversations = own.join("conversations");
        std::fs::create_dir_all(&conversations).map_err(|e| format!("{} could not be made ({e})", conversations.display()))?;
        let system = spec.folder.join(super::claude_code::SYSTEM_FILE);
        write_whole(&system, spec.system)?;
        let (_, server) = crate::agent_tools::server_with(tools.reads_server(), tools.offered());
        let args: Vec<String> =
            server["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let workspace = WorkspaceSocket {
            socket: crate::agent_tools::SOCKET_IN_CONTAINER.into(),
            flags: args.into_iter().skip(2).collect(),
        };
        // (The agent's memory, as Polybius keeps it for the session, where the view binds it for Claude Code.)
        let memory = spec.view.host_of(&spec.view.config().join(crate::memory::session::FILE)).filter(|m| m.is_file());
        let config = Config {
            session: spec.session.to_owned(),
            resuming: spec.resuming,
            resident: spec.resident,
            permissions: spec.permissions.to_owned(),
            conversations: CONVERSATIONS_SHOWN.into(),
            system: super::claude_code::SYSTEM_SHOWN.into(),
            memory: memory.as_ref().map(|_| MEMORY_SHOWN.into()),
            instructions: Path::new(crate::work::view::WORKSPACE).join(crate::work::INSTRUCTIONS),
            home: spec.view.home().to_path_buf(),
            workspace: Some(workspace),
            approvals: spec.desk.map(|_| crate::approvals::SOCKET_IN_CONTAINER.into()),
            endpoint: None,
            tmp: None,
            compact_at: spec.compact_at,
        };
        let written = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
        let config_file = own.join("config.json");
        write_whole(&config_file, &written)?;
        // Claude Code's folder in its home (its sign-in, its settings, its own sessions) is hidden: an empty folder over
        // it. (Its memory, which Polybius binds there for Claude Code, is shown at a place of its own instead.)
        let empty = own.join("empty");
        std::fs::create_dir_all(&empty).map_err(|e| format!("{} could not be made ({e})", empty.display()))?;
        let mut mounts = vec![
            Bind { host: config_file, container: CONFIG_SHOWN.into(), rw: false },
            Bind { host: system, container: super::claude_code::SYSTEM_SHOWN.into(), rw: false },
            Bind { host: conversations, container: CONVERSATIONS_SHOWN.into(), rw: true },
            Bind { host: empty, container: spec.view.config().to_path_buf(), rw: false },
        ];
        mounts.extend(memory.map(|host| Bind { host, container: MEMORY_SHOWN.into(), rw: false }));
        Ok(Launch {
            // (This program is bound read only where the container runs it, beside the workspace tools' relay.)
            binds: Vec::new(),
            mounts,
            env: Vec::new(),
            program: crate::approvals::RELAY_IN_CONTAINER.into(),
            args: ["agent", "run", CONFIG_SHOWN].map(str::to_owned).to_vec(),
        })
    }

    fn protocol(&self, resident: bool) -> Box<dyn Protocol> {
        super::claude_code::stream(resident)
    }
}

/// Writes a file whole, then names it, so a session still running keeps the one it read.
fn write_whole(path: &Path, text: &str) -> Result<(), String> {
    let partial = path.with_extension("part");
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|e| format!("{} could not be written ({e})", path.display()))
}

/// What the agent's model is, as the server reaches it: its provider (its key opened), the model, and what is known of
/// it.
pub struct Target {
    pub provider: Stored,
    pub key: Option<String>,
    pub model: String,
    pub facts: super::setting::ModelFacts,
}

impl Target {
    /// The API the model speaks.
    pub fn style(&self) -> Style {
        match self.facts.api.as_deref() {
            Some("anthropic") => Style::Anthropic,
            Some("openai") => Style::OpenAi,
            _ => self.provider.kind().style,
        }
    }

    /// Where the model's API is: its own address (a provider whose models are at several), else its provider's.
    pub fn url(&self) -> &str {
        self.facts.endpoint.as_deref().unwrap_or(&self.provider.url)
    }
}

/// The agent `agent`'s model, as its setup says (`choice`) with its own provider, or why it cannot work through it (in
/// words that follow "I work through an API, but").
pub async fn target(state: &AppState, agent: Id, choice: &super::setting::Choice) -> Result<Target, String> {
    let provider = crate::providers::own(state, agent)
        .await
        .map_err(|e| {
            tracing::error!("Agent {agent}'s provider could not be read: {e:?}");
            words("my provider could not be read on this server (it is said in its log)").to_string()
        })?
        .ok_or_else(|| words("no provider is set up for me (a head sets one up in my setup, in the settings)").to_string())?;
    let model = choice
        .model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .ok_or_else(|| words("no model is chosen for me (a head chooses one in my setup, in the settings)").to_string())?;
    let key = provider.key(&state.layout).map_err(|e| {
        tracing::error!("Provider {}'s key could not be opened: {e}", provider.id);
        words("my provider's key cannot be opened on this server (a head gives it again in my setup)").to_string()
    })?;
    if provider.kind().needs_key && key.is_none() {
        return Err(words("my provider has no key yet (a head gives it in my setup)").to_string());
    }
    if provider.url.is_empty() {
        return Err(words("my provider has no address yet (a head gives it in my setup)").to_string());
    }
    let facts = choice.facts.clone().unwrap_or_default();
    let target = Target { provider, key, model, facts };
    // The key goes only where its provider is: a model's own address on its provider's site, never another's.
    if !same_origin(target.url(), &target.provider.url) {
        return Err(words("my model's address is not on my provider's site, so its key is not sent there (a head chooses the model again in my setup)").to_string());
    }
    Ok(target)
}

/// Whether two addresses are on the same site: the same scheme, host and port.
fn same_origin(one: &str, other: &str) -> bool {
    match (reqwest::Url::parse(one), reqwest::Url::parse(other)) {
        (Ok(one), Ok(other)) => {
            one.scheme() == other.scheme()
                && one.host_str() == other.host_str()
                && one.port_or_known_default() == other.port_or_known_default()
        }
        _ => false,
    }
}

/// The agent's model as its setup says (`choice`), its facts read again first if an older reading of its provider's
/// catalog kept them (see `setting::FACTS`): once in the server's life for each agent, so a catalog that cannot be
/// reached is not asked before each request.
async fn current(state: &AppState, agent: Id, mut choice: super::setting::Choice) -> super::setting::Choice {
    static READ: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<Id>>> =
        std::sync::LazyLock::new(Default::default);
    let stale = choice.facts.as_ref().is_some_and(|f| f.read < super::setting::FACTS);
    if !stale || !READ.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(agent) {
        return choice;
    }
    let (Some(model), Ok(Some(provider))) = (choice.model.clone(), crate::providers::own(state, agent).await) else {
        return choice;
    };
    let key = provider.key(&state.layout).ok().flatten();
    let Ok(listed) = crate::providers::catalog(&provider.kind, provider.kind().style, &provider.url, key.as_deref()).await
    else {
        return choice;
    };
    if let Some(found) = listed.into_iter().find(|m| m.id == model) {
        choice.facts = Some(found.facts.clone());
        let username = crate::auth::user_by_id(&state.db, agent).await.ok().flatten().map(|u| u.username);
        if let Some(username) = username {
            let kept = super::setting::change(&state.db, &username, |c| {
                if c.model.as_deref() == Some(model.as_str()) {
                    c.facts = Some(found.facts);
                }
            });
            if let Err(e) = kept.await {
                tracing::warn!("Agent {agent}'s model's facts, read again, could not be kept: {e:?}");
            }
        }
    }
    choice
}

/// Why the agent `agent`, set to Polybius's harness, cannot work in the workspace (and only talks), if it cannot.
pub async fn unable(state: &AppState, agent: Option<Id>, choice: &super::setting::Choice) -> Option<String> {
    if crate::approvals::own_program().is_err() {
        return Some(
            words("I work through an API, but Polybius's own program is not where it started from (it restarts soon)").to_string(),
        );
    }
    let agent = agent?;
    if let Err(problem) = target(state, agent, choice).await {
        return Some(words("I work through an API, but {problem}").with("problem", problem).to_string());
    }
    if crate::gateway::address().is_none() {
        return Some(words("I work through an API, but Polybius's gateway to the providers is not running").to_string());
    }
    None
}

/// A fingerprint of a key, to tell one key from another without keeping it: the start of its SHA-256, in hex.
fn fingerprint(key: Option<&str>) -> String {
    use sha2::Digest;
    let Some(key) = key else { return "none".into() };
    sha2::Sha256::digest(key.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// What the server answers the harness over the workspace tools' socket (`{"gate":"model"}`), for the agent `agent`
/// whose session's tools hold `calls`: where its model is reached now (`model::Endpoint`), or why it cannot be. The
/// token is the one made for the same provider, address, model and key (a key given anew makes a new one, see
/// `fingerprint`), unless `fresh` asks for a new one (the gateway refused the one before).
pub async fn gate(state: &AppState, agent: Id, calls: &crate::agent_tools::Calls, fresh: bool) -> Value {
    let refused = |text: String| json!({ "ok": false, "text": text });
    let choice = super::setting::of(&state.db, Some(agent)).await;
    if choice.kind() != Kind::Polybius {
        return refused(words("This agent does not work through Polybius's harness any more: its session ends.").to_string());
    }
    let choice = current(state, agent, choice).await;
    let target = match target(state, agent, &choice).await {
        Ok(target) => target,
        Err(problem) => return refused(words("I cannot reach my model: {problem}.").with("problem", problem).to_string()),
    };
    let Some(gateway) = crate::gateway::address() else {
        return refused(words("Polybius's gateway to the providers is not running.").to_string());
    };
    let style = target.style();
    let url = target.url().to_owned();
    let what = format!("{}|{url}|{}|{}", target.provider.id, target.model, fingerprint(target.key.as_deref()));
    if fresh {
        calls.forget_model_pass();
    }
    let token = calls.model_pass(&what, || {
        crate::gateway::issue(
            &state.accounts,
            agent,
            target.provider.id,
            style,
            &url,
            target.key.clone(),
            vec![target.model.clone()],
        )
    });
    let token = match token {
        Ok(token) => token,
        Err(problem) => {
            return refused(words("No token could be made for the model ({problem}).").with("problem", problem).to_string());
        }
    };
    let facts = &target.facts;
    let endpoint = model::Endpoint {
        url: format!("http://{gateway}/v1"),
        token,
        api: match style {
            Style::Anthropic => model::Api::Anthropic,
            Style::OpenAi => model::Api::OpenAi,
        },
        model: target.model.clone(),
        effort: choice.effort.clone(),
        window: facts.window,
        output: facts.output,
        images: facts.images,
        thinking: facts.thinking.clone().filter(|_| style == Style::Anthropic),
        reasoning_field: facts.reasoning_field.clone().filter(|_| style == Style::OpenAi),
        completion_tokens: target.provider.kind == "openai" && style == Style::OpenAi,
        limit: None,
        tools_barred: false,
    };
    json!({ "ok": true, "endpoint": endpoint })
}

/// What the server answers the harness over the workspace tools' socket (`{"gate":"requests"}`), for the session of
/// `caller` (its agent, its place): the requests it took that are not answered yet (see `pending`), oldest first, each
/// with its message's id, its place as the tools name it, who asked (`@username`), and since when (the server's time,
/// as everything put into an agent's context is stamped).
pub async fn requests(state: &AppState, caller: &crate::agent_tools::Caller) -> Value {
    let Some(place) = caller.place else { return json!({ "ok": true, "requests": [] }) };
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let channel = crate::chat::channel_by_id(&state.db, place.0).await.ok().flatten();
    let name = match &channel {
        Some(channel) => crate::agent_tools::place_name(state, channel, caller.agent.id).await,
        None => None,
    };
    let name = name.unwrap_or_else(|| format!("channel {}", place.0));
    let place_words = match place.1 {
        Some(thread) => format!("{name}, thread {thread}"),
        None => name,
    };
    let zone = jiff::tz::TimeZone::system();
    let listed: Vec<Value> = crate::pending::of(&state.db, caller.agent.id, place)
        .await
        .into_iter()
        .map(|pending| {
            let asker = users.iter().find(|u| u.id == pending.asker).map_or_else(|| format!("user {}", pending.asker), |u| format!("@{}", u.username));
            json!({
                "message": pending.message,
                "place": place_words,
                "asker": asker,
                "since": crate::whereabouts::in_zone(pending.at, &zone),
            })
        })
        .collect();
    json!({ "ok": true, "requests": listed })
}

/// The command line that runs the harness, as `main` dispatches it: `agent run CONFIG`.
pub fn runs(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "agent") && args.get(1).is_some_and(|a| a == "run")
}

#[cfg(test)]
mod tests;
