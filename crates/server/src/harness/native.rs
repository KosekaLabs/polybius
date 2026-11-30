//! Polybius's own harness ("Polybius"): an agent works through a model of an API (OpenCode Zen, Anthropic, OpenAI or
//! any server compatible with OpenAI's) rather than a subscription's harness. Its harness is this very program, run in
//! the agent's container as `polybius agent run CONFIG` (`run`), which speaks Claude Code's stream-json, so Polybius
//! reads it with Claude Code's own protocol (`claude_code::stream`), and everything above the harness works the same.
//!
//! - **Launched** (`Native::launch`) with what the place's folder on the server holds for it (`<place>/polybius`,
//!   outside the agent's): its configuration (`config.json`, read only at `CONFIG_SHOWN`), what Polybius tells the
//!   agent (Claude Code's same file, `claude_code::SYSTEM_FILE`, read only at its place), and its conversations
//!   (`conversations/`, written at `CONVERSATIONS_SHOWN`), so a resumed session goes on from its own. It needs the
//!   workspace tools' socket: its tools are offered there, and its model is reached through it.
//! - **The model** is reached through Polybius's gateway (see `gateway`): before each request, the harness asks the
//!   server over the workspace tools' socket (`{"gate":"model"}`, answered by `gate`) where the gateway listens, with
//!   which token, and for which model. The token is valid while the session's tools are (it is kept with them, see
//!   `agent_tools::Calls`), for that agent, its provider and its model only; the key never enters the container. So a
//!   session kept through a restart of the server is given a new token as it goes on, and a model changed in the
//!   agent's setup is used from its next request.
//! - **The agent's provider** is its own (made in its setup, see `agents`): a provider of `providers`, kept for the
//!   agent, with its key sealed; the model chosen from what the provider lists, with what is known of it (the API it
//!   speaks, where, its window: `setting::ModelFacts`).

pub mod conversation;
pub mod model;
pub mod permissions;
pub mod prompt;
pub mod run;
pub mod tools;

use std::path::{Path, PathBuf};

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Harness, Kind, Launch, Protocol, SessionSpec};
use crate::{
    AppState,
    providers::{Stored, Style},
    work::view::Bind,
};

/// Where the container shows the session's configuration, and its conversations.
pub const CONFIG_SHOWN: &str = "/run/polybius/agent.json";
pub const CONVERSATIONS_SHOWN: &str = "/run/polybius/conversations";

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
        let config = Config {
            session: spec.session.to_owned(),
            resuming: spec.resuming,
            resident: spec.resident,
            permissions: spec.permissions.to_owned(),
            conversations: CONVERSATIONS_SHOWN.into(),
            system: super::claude_code::SYSTEM_SHOWN.into(),
            memory: Some(spec.view.config().join(crate::memory::session::FILE)),
            instructions: Path::new(crate::work::view::WORKSPACE).join(crate::work::INSTRUCTIONS),
            home: spec.view.home().to_path_buf(),
            workspace: Some(workspace),
            approvals: spec.desk.map(|_| crate::approvals::SOCKET_IN_CONTAINER.into()),
            endpoint: None,
            tmp: None,
        };
        let written = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
        let config_file = own.join("config.json");
        write_whole(&config_file, &written)?;
        Ok(Launch {
            // (This program is bound read only where the container runs it, beside the workspace tools' relay.)
            binds: Vec::new(),
            mounts: vec![
                Bind { host: config_file, container: CONFIG_SHOWN.into(), rw: false },
                Bind { host: system, container: super::claude_code::SYSTEM_SHOWN.into(), rw: false },
                Bind { host: conversations, container: CONVERSATIONS_SHOWN.into(), rw: true },
            ],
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

/// The agent's model, as its setup says (`choice`), or why it cannot work through it (in words that follow "I work
/// through an API, but").
pub async fn target(state: &AppState, choice: &super::setting::Choice) -> Result<Target, String> {
    let provider = crate::providers::named(state, choice.provider.as_deref())
        .await
        .ok_or("no provider is set up for me (a head sets one up in my setup, in the settings)")?;
    let model = choice
        .model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .ok_or("no model is chosen for me (a head chooses one in my setup, in the settings)")?;
    let key = provider.key(&state.layout).map_err(|e| {
        tracing::error!("Provider {}'s key could not be opened: {e}", provider.id);
        "my provider's key cannot be opened on this server (a head gives it again in my setup)".to_owned()
    })?;
    if provider.kind().needs_key && key.is_none() {
        return Err("my provider has no key yet (a head gives it in my setup)".into());
    }
    if provider.url.is_empty() {
        return Err("my provider has no address yet (a head gives it in my setup)".into());
    }
    Ok(Target { provider, key, model, facts: choice.facts.clone().unwrap_or_default() })
}

/// Why the agent `agent`, set to Polybius's harness, cannot work in the workspace (and only talks), if it cannot.
pub async fn unable(state: &AppState, agent: Option<Id>, choice: &super::setting::Choice) -> Option<String> {
    if crate::approvals::own_program().is_err() {
        return Some(
            "I work through an API, but Polybius's own program is not where it started from (it restarts soon)".into(),
        );
    }
    agent?;
    if let Err(problem) = target(state, choice).await {
        return Some(format!("I work through an API, but {problem}"));
    }
    if crate::gateway::address().is_none() {
        return Some("I work through an API, but Polybius's gateway to the providers is not running".into());
    }
    None
}

/// What the server answers the harness over the workspace tools' socket (`{"gate":"model"}`), for the agent `agent`
/// whose session's tools hold `calls`: where its model is reached now (`model::Endpoint`), or why it cannot be.
pub async fn gate(state: &AppState, agent: Id, calls: &crate::agent_tools::Calls) -> Value {
    let refused = |text: String| json!({ "ok": false, "text": text });
    let choice = super::setting::of(&state.db, Some(agent)).await;
    if choice.kind() != Kind::Polybius {
        return refused("This agent does not work through Polybius's harness any more: its session ends.".into());
    }
    let target = match target(state, &choice).await {
        Ok(target) => target,
        Err(problem) => return refused(format!("I cannot reach my model: {problem}.")),
    };
    let Some(gateway) = crate::gateway::address() else {
        return refused("Polybius's gateway to the providers is not running.".into());
    };
    let style = target.style();
    let url = target.url().to_owned();
    let key = format!("{}|{url}|{}", target.provider.id, target.model);
    let token = calls.model_pass(&key, || {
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
        Err(problem) => return refused(format!("No token could be made for the model ({problem}).")),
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
    };
    json!({ "ok": true, "endpoint": endpoint })
}

/// The command line that runs the harness, as `main` dispatches it: `agent run CONFIG`.
pub fn runs(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "agent") && args.get(1).is_some_and(|a| a == "run")
}

#[cfg(test)]
mod tests;
