//! OpenCode's driver: the harness for models through an API and local ones (Claude Code stays the harness for a Claude
//! subscription). It speaks the Agent Client Protocol over its input and output (`opencode acp`, see `acp`), with the
//! process model of Claude Code's driver: Polybius spawns it in the agent's container and reads its lines, with no port
//! and no password inside the container. Written against OpenCode's V2 documentation (read 2026-11-17); what could not
//! be read there is marked as assumed where it is used.
//!
//! - **Its program:** `POLYBIUS_OPENCODE`, else `opencode` on the server's `PATH`, else where its install script puts
//!   it (`~/.opencode/bin/opencode`), bound read only by its real folder (a single program: npm's wrapper, which looks
//!   for its platform's program beside it in `node_modules`, is followed to it if it can be).
//! - **Its configuration,** made for each session in the place's own folder, outside the agent's (`<place>/opencode`):
//!   `config/opencode.json` and `config/AGENTS.md`, bound read only as OpenCode's global folder
//!   (`~/.config/opencode`), so the agent cannot write rules there; `OPENCODE_DISABLE_PROJECT_CONFIG=1`, so a
//!   repository's own configuration and `AGENTS.md` cannot loosen them. `data/` is bound as its data folder
//!   (`~/.local/share/opencode`: its sessions' database, its logs), each place's its own, as Claude Code's sessions are.
//! - **The model:** one provider of the workspace (see `providers`), reached through Polybius's gateway (see `gateway`):
//!   the provider's `baseURL` is the gateway's, and its key a token valid for this session alone, in the environment
//!   (`POLYBIUS_GATEWAY_TOKEN`). Anthropic is OpenCode's own provider with its address changed; the others are an
//!   OpenAI-compatible provider of Polybius's (`polybius/<model>`).
//! - **The workspace tools** as a local MCP server (`mcp.servers.polybius-workspace`: the same relay as Claude Code's,
//!   `polybius mcp-workspace SOCKET`), outside Code Mode so each is a tool of its own (`polybius-workspace_<tool>`),
//!   allowed in every mode, with a call's time as long as the longest wait of a request.
//! - **Permissions** (`permissions`, rules of `{action, resource, effect}`, the last that matches winning): Polybius's
//!   modes translated (`rules`). Bypass and auto allow everything (auto with what is always asked about, `approvals::ASK`,
//!   asked); accept edits and plan ask about what they do not allow (plan sets OpenCode's `plan` agent too, through the
//!   session's mode). Subagents are always asked, so the agent's limit decides them (see `subagents`); questions to the
//!   user are refused (the agent asks in the conversation). Each ask arrives as an ACP permission request, decided as
//!   Claude Code's are (`harness::decide`).
//! - **Instructions:** OpenCode reads `AGENTS.md` only, the global one first: Polybius's instructions (the conduct
//!   first) and the agent's memory core go there.
//! - **Sessions:** OpenCode chooses a new session's id; Polybius keeps it beside the id it gave the session
//!   (`<place>/opencode/sessions.json`), and loads it by that id later (`session/load`).
//!
//! **To check with a real OpenCode** (its ACP page, read 2026-11-17, says a second prompt during a turn is an error,
//! hence Polybius holds messages until the turn ends; `loadSession`, modes and the permission options as used here):
//! the provider's `package` name for an OpenAI-compatible server; that `settings.apiKey` with `{env:…}` reaches the
//! provider; that its subagents' tool calls come with their child session's id before theirs (`<child>:<call>`, counted
//! as subagents' steps); that its program runs from its own folder alone.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use polybius_protocol::Id;
use serde_json::{Value, json};

use super::{
    Harness, HarnessEvent, Kind, Launch, Protocol, SessionSpec, ToolKind,
    acp::{self, ToolCall},
};
use crate::{
    providers::{Stored, Style},
    work::view::Bind,
};

/// Whether OpenCode's driver is built.
pub const READY: bool = true;

/// The name OpenCode gives the workspace tools (`polybius-workspace_<tool>`: its MCP server's name, then the tool's).
const TOOLS_PREFIX: &str = "polybius-workspace_";

/// The environment variable that carries the session's token for the gateway.
const TOKEN: &str = "POLYBIUS_GATEWAY_TOKEN";

/// The name of Polybius's own provider in OpenCode's configuration (an OpenAI-compatible one).
const PROVIDER: &str = "polybius";

/// What OpenCode needs to run for an agent: its provider (its key opened), its model, and where the gateway listens.
pub struct Setup {
    pub accounts: crate::db::Db,
    pub agent: Id,
    pub provider: Stored,
    pub key: Option<String>,
    pub model: String,
    pub gateway: SocketAddr,
}

/// What OpenCode needs to run for the agent `agent` with its harness's setting `choice`, or why it cannot (in words
/// that follow "I work through OpenCode, but").
pub async fn setup(state: &crate::AppState, agent: Id, choice: &crate::harness::setting::Choice) -> Result<Setup, String> {
    let provider = crate::providers::named(state, choice.provider.as_deref())
        .await
        .ok_or("no provider is chosen for me (a head chooses one in the settings, Agent)")?;
    let model = choice
        .model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .ok_or("no model is chosen for me (a head chooses one in the settings, Agent)")?;
    let key = provider.key(&state.layout).map_err(|e| {
        tracing::error!("Provider {}'s key could not be opened: {e}", provider.id);
        "my provider's key cannot be opened on this server (a head sets it again in the settings, Providers)".to_owned()
    })?;
    let gateway = crate::gateway::address().ok_or("Polybius's gateway to the providers is not running")?;
    Ok(Setup { accounts: state.accounts.clone(), agent, provider, key, model, gateway })
}

/// Why the agent `agent`, set to OpenCode, cannot work in the workspace (and only talks), if it cannot.
pub async fn unable(state: &crate::AppState, agent: Option<Id>, choice: &crate::harness::setting::Choice) -> Option<String> {
    if let Err(problem) = OpenCode::find() {
        return Some(format!("I work through OpenCode, but {}", lowercase_first(&problem)));
    }
    let agent = agent?;
    setup(state, agent, choice).await.err().map(|problem| format!("I work through OpenCode, but {problem}"))
}

/// A sentence with its first letter in lower case.
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// What a session's launch made, for its protocol: its gateway pass, and how its ACP session starts.
struct Prepared {
    pass: Option<crate::gateway::Pass>,
    load: Option<String>,
    mode: Option<String>,
    sessions: PathBuf,
    session: String,
}

/// OpenCode, at its program's real place, set up for an agent.
pub struct OpenCode {
    program: PathBuf,
    setup: Setup,
    prepared: Mutex<Option<Prepared>>,
}

impl OpenCode {
    /// OpenCode at `program`, set up as `setup` says.
    pub fn new(program: PathBuf, setup: Setup) -> OpenCode {
        OpenCode { program, setup, prepared: Mutex::new(None) }
    }

    /// Its program, as the server finds it: `POLYBIUS_OPENCODE`, `opencode` on the `PATH`, or the install script's place.
    pub fn find() -> Result<PathBuf, String> {
        let configured = std::env::var("POLYBIUS_OPENCODE").ok().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let found = match &configured {
            Some(given) => crate::work::which(given),
            None => crate::work::which("opencode")
                .or_else(|| home.map(|h| h.join(".opencode/bin/opencode")).filter(|p| p.is_file())),
        };
        let Some(found) = found else {
            return Err(match configured {
                Some(given) => format!("OpenCode is not at {given} (POLYBIUS_OPENCODE)"),
                None => "OpenCode is not installed on the server (install it, or set POLYBIUS_OPENCODE to its program)".into(),
            });
        };
        let real = std::fs::canonicalize(&found).map_err(|e| format!("OpenCode could not be found ({e})"))?;
        Ok(native(&real).unwrap_or(real))
    }
}

/// The platform's own program of OpenCode's npm package, when `wrapper` is its script (`bin/opencode` in
/// `opencode-ai`), found beside it in `node_modules` (`opencode-linux-x64/bin/opencode` and the like). Assumed from the
/// package's layout: a program elsewhere is taken as it is.
fn native(wrapper: &Path) -> Option<PathBuf> {
    let head = std::fs::read(wrapper).ok().map(|bytes| bytes.into_iter().take(2).collect::<Vec<u8>>())?;
    if head != b"#!" {
        return None;
    }
    let package = wrapper.parent()?.parent()?;
    let modules = [package.join("node_modules"), package.parent()?.to_path_buf()];
    modules.iter().find_map(|folder| {
        let entries = std::fs::read_dir(folder).ok()?;
        entries.flatten().map(|e| e.path()).find_map(|p| {
            let name = p.file_name()?.to_str()?.to_owned();
            let program = p.join("bin/opencode");
            (name.starts_with("opencode-linux-") && program.is_file()).then_some(program)
        })
    })
}

impl Harness for OpenCode {
    fn kind(&self) -> Kind {
        Kind::OpenCode
    }

    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String> {
        let own = spec.folder.join("opencode");
        let (config, data) = (own.join("config"), own.join("data"));
        for folder in [&config, &data] {
            std::fs::create_dir_all(folder).map_err(|e| format!("{} could not be made ({e})", folder.display()))?;
        }
        // A session kept is loaded by OpenCode's own id for it.
        let sessions = own.join("sessions.json");
        let load = spec.resuming.then(|| known(&sessions, spec.session).unwrap_or_else(|| spec.session.to_owned()));
        let setup = &self.setup;
        let pass =
            crate::gateway::issue(&setup.accounts, setup.agent, &setup.provider, setup.key.clone(), vec![setup.model.clone()])?;
        let home = spec.view.home();
        let settings = configuration(spec, setup, home);
        let written = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
        write(&config.join("opencode.json"), &written)?;
        write(&config.join("AGENTS.md"), &instructions(spec))?;
        let env: Vec<(&'static str, std::ffi::OsString)> =
            vec![(TOKEN, pass.token().into()), ("OPENCODE_DISABLE_PROJECT_CONFIG", "1".into())];
        let mounts = vec![
            Bind { host: config, container: home.join(".config/opencode"), rw: false },
            Bind { host: data, container: home.join(".local/share/opencode"), rw: true },
        ];
        let mode = (spec.permissions == "plan").then(|| "plan".to_owned());
        let prepared = Prepared { pass: Some(pass), load, mode, sessions, session: spec.session.to_owned() };
        *self.prepared.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(prepared);
        Ok(Launch {
            binds: self.program.parent().map(Path::to_path_buf).into_iter().collect(),
            mounts,
            env,
            program: self.program.clone(),
            args: vec!["acp".into()],
        })
    }

    fn protocol(&self, resident: bool) -> Box<dyn Protocol> {
        let prepared = self.prepared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let (pass, load, mode, on_session) = match prepared {
            Some(Prepared { pass, load, mode, sessions, session }) => {
                let keep: Box<dyn FnMut(&str) + Send> = Box::new(move |id: &str| remember(&sessions, &session, id));
                (pass, load, mode, Some(keep))
            }
            None => (None, None, None, None),
        };
        let client = acp::Client::new(acp::Config {
            cwd: crate::work::view::WORKSPACE.to_owned(),
            load,
            mcp_servers: Vec::new(),
            mode,
            resident,
            namer: tool,
            own,
            on_session,
        });
        Box::new(Session { client, _pass: pass })
    }
}

/// A session of OpenCode's, as Polybius speaks with it: its ACP client, and its gateway pass (its token lives as long).
struct Session {
    client: acp::Client,
    _pass: Option<crate::gateway::Pass>,
}

impl Protocol for Session {
    fn input(&mut self, text: &str) -> Vec<u8> {
        self.client.input(text)
    }

    fn read(&mut self, line: &str) -> Vec<HarnessEvent> {
        self.client.read(line)
    }

    fn opening(&mut self) -> Vec<u8> {
        self.client.opening()
    }

    fn outgoing(&mut self) -> Vec<u8> {
        self.client.outgoing()
    }

    fn noted(&mut self) -> Vec<HarnessEvent> {
        self.client.noted()
    }

    fn answer(&mut self, ask: &str, allowed: bool) -> Vec<u8> {
        self.client.answer(ask, allowed)
    }

    fn cancel(&mut self) -> Vec<u8> {
        self.client.cancel()
    }

    fn duplex(&self) -> bool {
        true
    }

    fn ended(&self) -> bool {
        self.client.ended()
    }
}

/// Writes a file of OpenCode's configuration (read by the agent's container, never written by it).
fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("{} could not be written ({e})", path.display()))
}

/// OpenCode's id for the session Polybius knows as `session`, if it made one.
fn known(sessions: &Path, session: &str) -> Option<String> {
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(sessions).ok()?).ok()?;
    kept[session].as_str().map(str::to_owned)
}

/// Keeps OpenCode's id `id` for the session Polybius knows as `session` (the 50 latest are kept).
fn remember(sessions: &Path, session: &str, id: &str) {
    let mut kept: serde_json::Map<String, Value> =
        std::fs::read_to_string(sessions).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    kept.remove(session);
    kept.insert(session.to_owned(), Value::String(id.to_owned()));
    while kept.len() > 50 {
        let Some(oldest) = kept.keys().next().cloned() else { break };
        kept.remove(&oldest);
    }
    let text = Value::Object(kept).to_string();
    if let Err(e) = std::fs::write(sessions, text) {
        tracing::warn!("OpenCode's session id could not be kept in {}: {e}", sessions.display());
    }
}

/// What OpenCode is told before anything (its global `AGENTS.md`): Polybius's instructions, the conduct first, then the
/// agent's memory core (or its own memory file), as Claude Code reads them from its system prompt and its `CLAUDE.md`.
fn instructions(spec: &SessionSpec<'_>) -> String {
    let core = spec.view.host_of(&spec.view.config().join(crate::memory::session::FILE));
    let memory = core.and_then(|path| std::fs::read_to_string(path).ok()).filter(|m| !m.trim().is_empty());
    match memory {
        Some(memory) => format!("{}\n\n{}\n", spec.system.trim_end(), memory.trim_end()),
        None => format!("{}\n", spec.system.trim_end()),
    }
}

/// OpenCode's configuration for a session (V2's: `providers`, `mcp.servers`, `permissions`).
pub fn configuration(spec: &SessionSpec<'_>, setup: &Setup, home: &Path) -> Value {
    let base = format!("http://{}/v1", setup.gateway);
    let key = format!("{{env:{TOKEN}}}");
    let model = &setup.model;
    let (id, provider) = match setup.provider.kind().style {
        // OpenCode's own Anthropic provider, through the gateway.
        Style::Anthropic => ("anthropic", json!({ "env": [TOKEN], "settings": { "baseURL": base, "apiKey": key } })),
        Style::OpenAi => (
            PROVIDER,
            json!({
                "name": format!("{} (through Polybius)", setup.provider.name),
                "package": "@opencode/ai/providers/openai-compatible",
                "env": [TOKEN],
                "settings": { "baseURL": base, "apiKey": key },
                "models": { model: { "name": model, "modelID": model } },
            }),
        ),
    };
    let mut settings = json!({
        "$schema": "https://opencode.ai/config.json",
        "update": "disable",
        "model": format!("{id}/{model}"),
        "providers": { id: provider },
        "permissions": rules(spec.permissions, home),
    });
    if let Some(tools) = spec.tools {
        let (name, server) = crate::agent_tools::server_with(tools.reads_server(), tools.offered());
        let mut command = vec![server["command"].clone()];
        command.extend(server["args"].as_array().cloned().unwrap_or_default());
        let wait = crate::approvals::longest_wait() + Duration::from_secs(60);
        let timeout = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        settings["mcp"] = json!({ "servers": { name: {
            "type": "local",
            "command": command,
            "codemode": false,
            "timeout": { "execution": timeout },
        } } });
    }
    settings
}

/// Polybius's permission mode (see `agents::PERMISSIONS`) as OpenCode's rules, the last that matches winning.
pub fn rules(permissions: &str, home: &Path) -> Value {
    let rule = |action: &str, resource: &str, effect: &str| json!({ "action": action, "resource": resource, "effect": effect });
    let mut rules = Vec::new();
    match permissions {
        "plan" | "accept-edits" => {
            rules.push(rule("*", "*", "ask"));
            for action in ["read", "glob", "grep", "skill"] {
                rules.push(rule(action, "*", "allow"));
            }
            if permissions == "accept-edits" {
                rules.push(rule("edit", "*", "allow"));
            }
            // Its own home and the container's temporary folder are its own too.
            for folder in [home.to_path_buf(), PathBuf::from("/tmp")] {
                rules.push(rule("external_directory", &format!("{}/*", folder.display()), "allow"));
            }
        }
        _ => rules.push(rule("*", "*", "allow")),
    }
    // What is always asked about, outside bypass (Claude Code's `Bash(git push:*)` is OpenCode's `git push *`).
    if permissions != "bypass" {
        for pattern in crate::approvals::ASK {
            if let Some(command) = pattern.strip_prefix("Bash(").and_then(|p| p.strip_suffix(')')) {
                let command = command.strip_suffix(":*").map_or_else(|| command.to_owned(), |prefix| format!("{prefix} *"));
                rules.push(rule("shell", &command, "ask"));
            }
        }
    }
    // The workspace tools in every mode; subagents always asked (the agent's limit); no questions put to the user.
    rules.push(rule(&format!("{TOOLS_PREFIX}*"), "*", "allow"));
    rules.push(rule("subagent", "*", "ask"));
    rules.push(rule("question", "*", "deny"));
    Value::Array(rules)
}

/// Whether a tool call is OpenCode's own: its subagents' come with their child session's id before their own
/// (`<child>:<call>`, from its ACP page).
pub fn own(call: &ToolCall) -> bool {
    call.id.as_deref().is_none_or(|id| !id.contains(':'))
}

/// What a tool call of OpenCode's is, in Polybius's words. OpenCode reports a call under its tool's name (assumed from
/// its ACP agent; its title may change to a description as the call goes on), with the tool's input as `rawInput`: V2's
/// names (`shell`, `subagent`, a `path`), V1's too (`bash`, `task`, a `filePath`); the workspace tools as
/// `polybius-workspace_<tool>`. Any other falls back on the protocol's kinds.
pub fn tool(call: &ToolCall) -> ToolKind {
    let text = |keys: &[&str]| call.input_text(keys).unwrap_or_default();
    match call.title.trim() {
        "shell" | "bash" => ToolKind::Shell { command: text(&["command"]) },
        "read" => ToolKind::Read { path: call.path() },
        "write" => ToolKind::Write { path: call.path() },
        "edit" | "multiedit" | "patch" | "apply_patch" => ToolKind::Edit { path: call.path() },
        "grep" => ToolKind::Search { pattern: text(&["pattern"]) },
        "glob" | "list" => ToolKind::Find { pattern: text(&["pattern", "path"]) },
        "webfetch" => ToolKind::Fetch { url: text(&["url"]) },
        "websearch" | "codesearch" => ToolKind::WebSearch { query: text(&["query"]) },
        "subagent" | "task" => ToolKind::Subagent { description: text(&["description", "prompt"]) },
        "todowrite" => ToolKind::Plan {
            doing: call.input["todos"]
                .as_array()
                .and_then(|todos| todos.iter().find(|t| t["status"] == "in_progress"))
                .and_then(|todo| todo["content"].as_str())
                .map(str::to_owned),
        },
        "skill" => ToolKind::Skill { name: text(&["name", "skill", "id"]) },
        name => match name.strip_prefix(TOOLS_PREFIX) {
            Some(tool) => ToolKind::Mcp { server: crate::agent_tools::SERVER.to_owned(), tool: tool.to_owned() },
            None => acp::kind_of(call),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        io::{BufRead, Write},
    };

    use serde_json::json;

    use super::*;
    use crate::resident::{self, Happening};

    #[test]
    fn its_tools_in_polybius_words() {
        let call = |title: &str, input: Value| ToolCall { title: title.into(), input, ..ToolCall::default() };
        assert_eq!(tool(&call("shell", json!({ "command": "ls" }))), ToolKind::Shell { command: "ls".into() });
        assert_eq!(tool(&call("bash", json!({ "command": "ls" }))), ToolKind::Shell { command: "ls".into() });
        assert_eq!(
            tool(&call("edit", json!({ "path": "/workspace/a.rs" }))),
            ToolKind::Edit { path: "/workspace/a.rs".into() }
        );
        assert_eq!(tool(&call("write", json!({ "filePath": "b" }))), ToolKind::Write { path: "b".into() });
        assert_eq!(
            tool(&call("subagent", json!({ "description": "Review" }))),
            ToolKind::Subagent { description: "Review".into() }
        );
        let todos =
            json!({ "todos": [{ "content": "a", "status": "completed" }, { "content": "b", "status": "in_progress" }] });
        assert_eq!(tool(&call("todowrite", todos)), ToolKind::Plan { doing: Some("b".into()) });
        assert_eq!(
            tool(&call("polybius-workspace_post", json!({}))),
            ToolKind::Mcp { server: "polybius-workspace".into(), tool: "post".into() }
        );
        // Unknown by name: by the protocol's kind.
        let other =
            ToolCall { title: "Fetching".into(), kind: "fetch".into(), input: json!({ "url": "u" }), ..ToolCall::default() };
        assert_eq!(tool(&other), ToolKind::Fetch { url: "u".into() });
        // A subagent's tool call carries its child session's id first.
        assert!(own(&ToolCall { id: Some("call_1".into()), ..ToolCall::default() }));
        assert!(!own(&ToolCall { id: Some("ses_child:call_1".into()), ..ToolCall::default() }));
    }

    #[test]
    fn each_mode_as_opencodes_rules() {
        let home = Path::new("/home/claude");
        let effect = |rules: &Value, action: &str, resource: &str| {
            // (The last rule that matches wins; `*` matches anything, a trailing ` *` the bare command too.)
            let matches = |pattern: &str, value: &str| {
                pattern == "*"
                    || pattern == value
                    || pattern.strip_suffix('*').is_some_and(|p| value.starts_with(p) || value == p.trim_end())
            };
            rules
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|r| matches(r["action"].as_str().unwrap(), action) && matches(r["resource"].as_str().unwrap(), resource))
                .map(|r| r["effect"].as_str().unwrap().to_owned())
                .unwrap_or_else(|| "ask".into())
        };
        let bypass = rules("bypass", home);
        assert_eq!(effect(&bypass, "shell", "git push origin dev"), "allow");
        assert_eq!(effect(&bypass, "edit", "/workspace/a"), "allow");
        assert_eq!(effect(&bypass, "subagent", "general"), "ask", "the limit decides subagents, in every mode");
        assert_eq!(effect(&bypass, "question", "*"), "deny");
        let auto = rules("auto", home);
        assert_eq!(effect(&auto, "shell", "cargo test"), "allow");
        assert_eq!(effect(&auto, "shell", "git push origin dev"), "ask");
        assert_eq!(effect(&auto, "shell", "git push"), "ask");
        assert_eq!(effect(&auto, "shell", "rm -rf target"), "ask");
        let edits = rules("accept-edits", home);
        assert_eq!(effect(&edits, "edit", "/workspace/a"), "allow");
        assert_eq!(effect(&edits, "read", "/workspace/a"), "allow");
        assert_eq!(effect(&edits, "shell", "cargo test"), "ask");
        assert_eq!(effect(&edits, "polybius-workspace_post", "*"), "allow");
        assert_eq!(effect(&edits, "external_directory", "/home/claude/tmp/x"), "allow");
        let plan = rules("plan", home);
        assert_eq!(effect(&plan, "edit", "/workspace/a"), "ask");
        assert_eq!(effect(&plan, "grep", "fn"), "allow");
    }

    /// A stand-in for `opencode acp`: this test binary, run again with `POLYBIUS_FAKE_ACP` set, speaks ACP on its input
    /// and output as OpenCode's page says it does. It answers `initialize` (it loads sessions) and `session/new` (with
    /// its modes) or `session/load` (replaying its history first); for a prompt, it thinks, runs a command, asks to run
    /// one more (and runs it only if allowed), calls the workspace tool `parties` through the socket
    /// `POLYBIUS_FAKE_TOOLS` names (as the relay would), reports its usage, says what it did, and ends its turn. It ends
    /// with its input.
    #[test]
    fn fake_acp_agent() {
        if std::env::var_os("POLYBIUS_FAKE_ACP").is_none() {
            return;
        }
        let out = std::io::stdout();
        let say = |message: Value| {
            let mut out = out.lock();
            let _ = writeln!(out, "{message}").and_then(|()| out.flush());
        };
        let update = |session: &str, update: Value| {
            say(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update } }));
        };
        let token = std::env::var("POLYBIUS_GATEWAY_TOKEN").unwrap_or_default();
        let mut lines = std::io::stdin().lock().lines();
        let mut next = || lines.next().and_then(Result::ok).and_then(|l| serde_json::from_str::<Value>(&l).ok());
        while let Some(message) = next() {
            let id = message["id"].clone();
            let params = &message["params"];
            match message["method"].as_str().unwrap_or_default() {
                "initialize" => say(json!({ "jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": 1, "agentCapabilities": { "loadSession": true } } })),
                "session/new" => {
                    let modes = json!({ "currentModeId": "build", "availableModes": [{ "id": "build", "name": "Build" }, { "id": "plan", "name": "Plan" }] });
                    say(json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "ses_fake1", "modes": modes } }));
                }
                "session/load" => {
                    let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                    update(
                        &session,
                        json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "Before" } }),
                    );
                    update(
                        &session,
                        json!({ "sessionUpdate": "tool_call", "toolCallId": "old", "title": "shell", "kind": "execute", "status": "completed" }),
                    );
                    say(json!({ "jsonrpc": "2.0", "id": id, "result": null }));
                }
                "session/set_mode" => say(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                "session/prompt" => {
                    let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                    let asked = params["prompt"][0]["text"].as_str().unwrap_or_default().to_owned();
                    update(
                        &session,
                        json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "Hmm." } }),
                    );
                    update(
                        &session,
                        json!({ "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "shell", "kind": "execute",
                        "status": "pending", "rawInput": { "command": "cargo test" } }),
                    );
                    update(
                        &session,
                        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed" }),
                    );
                    // It asks, and waits for the answer.
                    say(json!({ "jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {
                        "sessionId": session,
                        "toolCall": { "toolCallId": "call_2", "title": "shell", "kind": "execute", "rawInput": { "command": "rm -rf build" } },
                        "options": [
                            { "optionId": "once", "name": "Allow once", "kind": "allow_once" },
                            { "optionId": "always", "name": "Always allow", "kind": "allow_always" },
                            { "optionId": "reject", "name": "Reject", "kind": "reject_once" } ] } }));
                    let answer = next().unwrap_or_default();
                    let allowed = answer["id"] == "perm-1" && answer["result"]["outcome"]["optionId"] == "once";
                    if allowed {
                        update(
                            &session,
                            json!({ "sessionUpdate": "tool_call", "toolCallId": "call_2", "title": "shell", "kind": "execute",
                            "status": "completed", "rawInput": { "command": "rm -rf build" } }),
                        );
                    }
                    // A workspace tool, through Polybius's socket.
                    let socket = std::env::var("POLYBIUS_FAKE_TOOLS").unwrap_or_default();
                    let parties = (|| -> std::io::Result<Value> {
                        let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
                        writeln!(stream, "{}", json!({ "tool": "parties", "arguments": {} }))?;
                        let mut line = String::new();
                        std::io::BufReader::new(stream).read_line(&mut line)?;
                        serde_json::from_str(&line).map_err(std::io::Error::other)
                    })()
                    .unwrap_or_default();
                    update(
                        &session,
                        json!({ "sessionUpdate": "tool_call", "toolCallId": "call_3", "title": "polybius-workspace_parties",
                        "kind": "other", "status": "completed", "rawInput": {} }),
                    );
                    update(&session, json!({ "sessionUpdate": "usage_update", "used": 2048, "size": 128000 }));
                    let knows_ada = parties["ok"] == true && parties["text"].as_str().unwrap_or_default().contains("Ada");
                    let said = format!(
                        "Asked {asked:?}; removed: {allowed}; parties: {knows_ada}; token: {}",
                        token.starts_with("polybius-")
                    );
                    update(
                        &session,
                        json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": said } }),
                    );
                    say(json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn",
                        "usage": { "inputTokens": 2000, "outputTokens": 48, "totalTokens": 2048 } } }));
                }
                _ if !id.is_null() => {
                    say(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } }))
                }
                _ => {}
            }
        }
        std::process::exit(0);
    }

    /// The fake agent's command, with what the launch gives the harness's environment.
    fn fake(launch: &Launch, tools: &Path) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command.args(["harness::opencode::tests::fake_acp_agent", "--exact", "--test-threads=1", "-q"]);
        command.env("POLYBIUS_FAKE_ACP", "1").env("POLYBIUS_FAKE_TOOLS", tools);
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        command
    }

    async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<(crate::jobs::Seat, Happening)>) -> Happening {
        tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("an event").1
    }

    #[tokio::test]
    async fn opencode_works_through_the_driver_with_a_fake_agent() {
        let (state, data, users) = crate::agent_tools::tests::workspace("opencode-driver").await;
        let layout = state.layout.clone();
        let place: crate::jobs::Place = (1, None);
        let folder = layout.session(place);
        let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
        let view = crate::work::tests::bare_view(&layout);
        let provider = Stored {
            id: 4,
            name: "Local".into(),
            kind: "ollama".into(),
            url: "http://127.0.0.1:11434/v1".into(),
            sealed: None,
            hint: None,
            shared: false,
        };
        let setup = |accounts: &crate::db::Db| Setup {
            accounts: accounts.clone(),
            agent: users[3].id,
            provider: provider.clone(),
            key: Some("sk-local-0000a1b2".into()),
            model: "qwen3:8b".into(),
            gateway: "127.0.0.1:4100".parse().unwrap(),
        };
        let spec = |resuming: bool, session: &'static str| SessionSpec {
            view: &view,
            folder: &folder,
            session,
            resuming,
            resident: true,
            permissions: "plan",
            system: "Polybius's instructions.",
            model: Some("qwen3:8b"),
            effort: None,
            desk: None,
            tools: Some(&tools),
        };
        let code = OpenCode::new(PathBuf::from("/opt/opencode/bin/opencode"), setup(&state.accounts));
        let launch = code.launch(&spec(false, "polybius-session-1")).unwrap();
        // Its program, from its own folder, as `opencode acp`; its folders bound over the agent's home.
        assert_eq!(
            (launch.program.as_path(), launch.args.as_slice()),
            (Path::new("/opt/opencode/bin/opencode"), &["acp".to_owned()][..])
        );
        assert_eq!(launch.binds, [PathBuf::from("/opt/opencode/bin")]);
        let own = folder.join("opencode");
        assert_eq!(
            launch.mounts,
            [
                Bind { host: own.join("config"), container: "/home/claude/.config/opencode".into(), rw: false },
                Bind { host: own.join("data"), container: "/home/claude/.local/share/opencode".into(), rw: true },
            ]
        );
        // The token in its environment, never the key; no project's configuration.
        let env: HashMap<&str, String> = launch.env.iter().map(|(k, v)| (*k, v.to_string_lossy().into_owned())).collect();
        assert!(env[TOKEN].starts_with("polybius-"));
        assert_eq!(env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
        let written = std::fs::read_to_string(own.join("config/opencode.json")).unwrap();
        assert!(!written.contains("sk-local") && !written.contains(&env[TOKEN]), "{written}");
        let settings: Value = serde_json::from_str(&written).unwrap();
        assert_eq!(settings["model"], "polybius/qwen3:8b");
        assert_eq!(settings["providers"]["polybius"]["settings"]["baseURL"], "http://127.0.0.1:4100/v1");
        assert_eq!(settings["providers"]["polybius"]["settings"]["apiKey"], "{env:POLYBIUS_GATEWAY_TOKEN}");
        let server = &settings["mcp"]["servers"]["polybius-workspace"];
        assert_eq!(server["command"], json!(["/opt/polybius/polybius", "mcp-workspace", "/run/polybius/workspace.sock"]));
        assert_eq!(server["codemode"], false);
        // (Long enough for a call waiting on a card: a few minutes, then the card waits on without it.)
        assert!(server["timeout"]["execution"].as_u64().unwrap() > 3 * 60 * 1000);
        assert!(
            settings["permissions"]
                .as_array()
                .unwrap()
                .contains(&json!({ "action": "subagent", "resource": "*", "effect": "ask" }))
        );
        assert_eq!(std::fs::read_to_string(own.join("config/AGENTS.md")).unwrap(), "Polybius's instructions.\n");

        // The full driver, in a resident session: the handshake, a new session in OpenCode's plan mode, a turn.
        let seat = crate::jobs::Seat::new(place, users[3].id);
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let command = fake(&launch, tools.socket());
        resident::spawn(seat, users[0].id, command, code.protocol(true), layout.clone(), sender, resident::LIMITS).unwrap();
        resident::send(seat, "Clean the build").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert_eq!(next(&mut events).await, Happening::Step("Running cargo test".into()));
        let Happening::Ask(asked) = next(&mut events).await else { panic!("no ask") };
        assert_eq!((asked.tool.as_str(), &asked.input), ("Bash", &json!({ "command": "rm -rf build" })));
        // Nobody can be asked here (no desk): refused; but allowed, it goes on.
        assert!(!crate::harness::decide(&state, users[3].id, place, None, &asked).await);
        assert!(resident::answer(seat, &asked.id, true).await);
        assert_eq!(next(&mut events).await, Happening::Step("Running rm -rf build".into()));
        let Happening::Step(step) = next(&mut events).await else { panic!("no step") };
        assert!(step.contains("parties"), "{step}");
        assert_eq!(next(&mut events).await, Happening::Context { tokens: 2048 });
        assert_eq!(next(&mut events).await, Happening::Window { tokens: 128_000 });
        let Happening::Result { text, is_error: false } = next(&mut events).await else { panic!("no result") };
        assert_eq!(text, r#"Asked "Clean the build"; removed: true; parties: true; token: true"#);
        // OpenCode's id for the session is kept beside Polybius's.
        assert_eq!(known(&own.join("sessions.json"), "polybius-session-1").as_deref(), Some("ses_fake1"));
        resident::close(seat).await;
        while !matches!(next(&mut events).await, Happening::Closed { .. }) {}

        // Carried on: loaded by OpenCode's id, its history not taken for new work.
        let code = OpenCode::new(PathBuf::from("/opt/opencode/bin/opencode"), setup(&state.accounts));
        let launch = code.launch(&spec(true, "polybius-session-1")).unwrap();
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        resident::spawn(
            seat,
            users[0].id,
            fake(&launch, tools.socket()),
            code.protocol(true),
            layout.clone(),
            sender,
            resident::LIMITS,
        )
        .unwrap();
        resident::send(seat, "Again").await.unwrap();
        assert_eq!(next(&mut events).await, Happening::Turn);
        assert_eq!(next(&mut events).await, Happening::Taken);
        assert_eq!(next(&mut events).await, Happening::Step("Running cargo test".into()));
        let Happening::Ask(asked) = next(&mut events).await else { panic!("no ask") };
        // Refused this time: it does not run it.
        assert!(resident::answer(seat, &asked.id, false).await);
        let Happening::Step(step) = next(&mut events).await else { panic!("no step") };
        assert!(step.contains("parties"), "{step}");
        loop {
            if let Happening::Result { text, .. } = next(&mut events).await {
                assert!(text.contains("removed: false"), "{text}");
                break;
            }
        }
        resident::close(seat).await;
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_piece_of_work_run_once_through_opencode() {
        // The same fake, once: its input stays open for the handshake and the answer, and closes with its turn.
        let (state, data, users) = crate::agent_tools::tests::workspace("opencode-once").await;
        let layout = state.layout.clone();
        let folder = layout.session((2, None));
        let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
        let view = crate::work::tests::bare_view(&layout);
        let provider = Stored {
            id: 5,
            name: "Claude".into(),
            kind: "anthropic".into(),
            url: "https://api.anthropic.com/v1".into(),
            sealed: None,
            hint: None,
            shared: true,
        };
        let setup = Setup {
            accounts: state.accounts.clone(),
            agent: users[3].id,
            provider,
            key: Some("k".into()),
            model: "claude-x".into(),
            gateway: "127.0.0.1:4101".parse().unwrap(),
        };
        let code = OpenCode::new(PathBuf::from("/opt/opencode/bin/opencode"), setup);
        let spec = SessionSpec {
            view: &view,
            folder: &folder,
            session: "once-1",
            resuming: false,
            resident: false,
            permissions: "bypass",
            system: "Told.",
            model: None,
            effort: None,
            desk: None,
            tools: Some(&tools),
        };
        let launch = code.launch(&spec).unwrap();
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(folder.join("opencode/config/opencode.json")).unwrap()).unwrap();
        // Anthropic: OpenCode's own provider, its address the gateway's.
        assert_eq!(settings["model"], "anthropic/claude-x");
        assert_eq!(settings["providers"]["anthropic"]["settings"]["baseURL"], "http://127.0.0.1:4101/v1");
        let mut command = fake(&launch, tools.socket());
        command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let child = command.spawn().unwrap();
        let job = crate::jobs::Job::unseen(&state, (2, None), users[3].id, users[0].id);
        let answers = crate::harness::Answers { state: state.clone(), agent: users[3].id, place: (2, None), desk: None };
        let run =
            crate::jobs::follow(child, Kind::OpenCode, code.protocol(false), "Once", Some(answers), &job, &layout, None).await;
        assert!(run.began);
        // Nobody to ask (bypass): its request was refused.
        let answer = run.answer("an hour").unwrap();
        assert_eq!(answer, r#"Asked "Once"; removed: false; parties: true; token: true"#);
        drop(job);
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
