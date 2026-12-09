//! The harnesses of other makers that Polybius drives through a bridge: OpenAI's Codex (`codex app-server`) and Google's
//! Antigravity (`agy acp`, the Agent Client Protocol). Each is its maker's own program, signed in to its maker's account
//! (a ChatGPT account for Codex, a Google account for Antigravity: see `account`), installed and kept current by
//! Polybius among its tools (`tools`).
//!
//! Neither speaks Claude Code's stream-json, and both answer requests with ids that must be waited for (a thread is
//! started before a turn names it), which a `Protocol` cannot do: so the session's process is this very program, run in
//! the agent's container as `polybius agent bridge CONFIG` (`run`), which starts the harness's own program beside it,
//! speaks its protocol (`codex`, `acp`), and writes Claude Code's stream-json, so that Polybius reads it with Claude
//! Code's own protocol (`claude_code::stream`) and everything above the harness works the same.
//!
//! - **Launched** (`Bridge::launch`) with what the session's folder on the server holds for it (`session/bridge`,
//!   outside the agent's home): its configuration (read only at `CONFIG_SHOWN`), what Polybius tells the agent (Claude
//!   Code's same file, read only), the agent's memory (read only at `native::MEMORY_SHOWN`), and the bridge's own state
//!   (written at `STATE_SHOWN`: the harness's own id for the session, which Polybius's carries on). The harness's
//!   program is bound read only by its real folder; it keeps its sign-in and its conversations in the agent's home, as
//!   it would anywhere (`~/.codex`, `~/.gemini`).
//! - **Unrestricted** in its container, as every agent: Codex with no approvals and no sandbox of its own
//!   (`danger-full-access`), Antigravity with its permissions skipped (and any permission it still asks for granted).
//! - **Its MCP server** is the workspace tools, nothing else; what Polybius tells the agent, with its memory, comes after
//!   the harness's own instructions (Codex's developer instructions, Antigravity's appended system prompt). Both read the
//!   workspace's `AGENTS.md` themselves, from the folder they work in; Antigravity cuts a rule file off past its size
//!   limit, so it is given the file whole too (see `harness::reads_instructions`).
//! - **It compacts its own context**: Codex at the head's mark at the latest (`model_auto_compact_token_limit`), and as a
//!   compaction of Codex's ends, the bridge gives it back the requests open for its session (as Claude Code's hook does,
//!   see `context::requests_after_compaction`); Antigravity by itself, saying nothing of it over ACP.
//! - **A message sent while it works** steers Codex's turn under way (`turn/steer`), and Antigravity's by sending a
//!   second `session/prompt` mid-turn (Antigravity injects it between steps and resolves the earlier prompt early; the
//!   turn ends once all prompts finish), so messages reach both between two of their steps, as with Claude Code.
//! - **What Claude Code's hooks do** (a command that would block sent to the background, the heads' cap on subagents
//!   asked before each, the server's time stamped on each tool's result) the bridged harnesses do not have: their own
//!   programs run their commands and subagents as they do. Their subagents are counted (Codex's and Antigravity's), not capped.

pub mod acp;
pub mod codex;
pub mod run;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Harness, Kind, Launch, Protocol, SessionSpec};
use crate::work::view::Bind;

/// Where the container shows the session's configuration, and the bridge's own state.
pub const CONFIG_SHOWN: &str = "/run/polybius/bridge.json";
pub const STATE_SHOWN: &str = "/run/polybius/bridge";

/// The folder of the session's own folder that holds what the bridge keeps there.
pub const FOLDER: &str = "bridge";

/// A session's configuration, as the bridge reads it in its container (every path the container's).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The harness it drives (`Kind::id`), and its program.
    pub harness: String,
    pub program: PathBuf,
    /// Polybius's id for the session, and whether it goes on.
    pub session: String,
    pub resuming: bool,
    /// The bridge's own folder (the harness's id for the session), what Polybius tells the agent, its memory, and the
    /// workspace's instructions, for a harness that does not read them whole by itself (`harness::instructions_for`).
    pub state: PathBuf,
    pub system: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_instructions: Option<PathBuf>,
    /// The workspace tools' socket (to ask for the requests open after a compaction), and their MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
    pub mcp: Mcp,
    /// The model and effort chosen for the agent (the harness's own defaults otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The context, in tokens, past which it compacts, when Polybius wants it earlier than its model's window asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    /// How long one of its MCP server's calls may take, in seconds.
    pub tool_timeout: u64,
}

/// An MCP server it is given (the workspace tools): its name, its program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mcp {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl Config {
    /// What the agent is told after the harness's own instructions: Polybius's words, then its memory, then the
    /// workspace's instructions when it is given them, each read as the session starts.
    pub fn instructions(&self) -> String {
        let mut told = std::fs::read_to_string(&self.system).unwrap_or_default();
        let memory = self.memory.as_ref().and_then(|m| std::fs::read_to_string(m).ok()).unwrap_or_default();
        if !memory.trim().is_empty() {
            told = format!("{told}\n\n{}", memory.trim_end());
        }
        if let Some(rules) = self.workspace_instructions.as_deref().and_then(super::instructions_told) {
            told = format!("{told}\n\n{rules}");
        }
        told
    }

    /// The harness's own id for this session, as the bridge kept it as the session began.
    pub fn kept_id(&self) -> Option<String> {
        let kept = std::fs::read_to_string(self.state.join(self.id_file())).ok()?;
        Some(kept.trim().to_owned()).filter(|id| !id.is_empty())
    }

    /// Keeps the harness's own id for this session, for when it goes on.
    pub fn keep_id(&self, id: &str) {
        let file = self.state.join(self.id_file());
        let partial = file.with_extension("part");
        let _ = std::fs::write(&partial, id).and_then(|()| std::fs::rename(&partial, &file));
        // (The sessions before it never go on again: their ids go.)
        for entry in std::fs::read_dir(&self.state).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "id") && path != file {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// The file that holds the harness's id for Polybius's session (one per session, so a session started anew never
    /// goes on from another's).
    fn id_file(&self) -> String {
        id_file_for(&self.session)
    }
}

/// The file name that holds a bridged harness's own id for Polybius's session `session`.
fn id_file_for(session: &str) -> String {
    let safe: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    format!("{safe}.id")
}

/// Whether a bridged harness has a kept id for Polybius's session `session` in `folder` (`Layout::agent_session`).
pub fn has_kept_id(folder: &Path, session: &str) -> bool {
    let path = folder.join(FOLDER).join(id_file_for(session));
    std::fs::read_to_string(path).ok().is_some_and(|id| !id.trim().is_empty())
}

/// Whether `folder` (`Layout::agent_session`) has a kept bridge session id for `session` that is compatible with
/// `kind`: checks the `.id` file and, if `bridge.json` records `session` for a different harness, rejects it.
pub fn has_kept_id_for(folder: &Path, session: &str, kind: Kind) -> bool {
    if !has_kept_id(folder, session) {
        return false;
    }
    if let Ok(text) = std::fs::read_to_string(folder.join("bridge.json"))
        && let Ok(config) = serde_json::from_str::<Value>(&text)
        && config["session"].as_str() == Some(session)
        && let Some(recorded) = config["harness"].as_str().and_then(Kind::of)
        && recorded != kind
    {
        return false;
    }
    true
}

/// A harness Polybius drives through the bridge, its program at its real place on the server.
pub struct Bridge {
    kind: Kind,
    program: PathBuf,
}

impl Bridge {
    /// The harness `kind` (Codex or Antigravity), its program as Polybius's tools have it installed now.
    pub fn installed(layout: &crate::layout::Layout, kind: Kind) -> Result<Self, String> {
        Ok(Bridge { kind, program: program_or_install(layout, kind)? })
    }
}

/// A bridged harness's program as Polybius's tools have it installed now; if it is not there yet, its install starts
/// and the error says so.
pub fn program_or_install(layout: &crate::layout::Layout, kind: Kind) -> Result<PathBuf, String> {
    let tool = tool_of(kind).ok_or_else(|| format!("{} is not driven through the bridge", kind.name()))?;
    program(layout, tool).ok_or_else(|| {
        crate::tools::install_soon(layout, tool);
        format!("{} is not installed on the server yet: Polybius is installing it now, try again shortly", kind.name())
    })
}

/// The tool that holds a bridged harness's program.
pub fn tool_of(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Codex => Some("codex"),
        Kind::Antigravity => Some("antigravity"),
        Kind::ClaudeCode | Kind::Polybius => None,
    }
}

/// The program of the tool `tool` (`codex`, `antigravity`) in its version in use, links resolved, if it is installed.
pub fn program(layout: &crate::layout::Layout, tool: &str) -> Option<PathBuf> {
    let (_, folder) = crate::tools::current(layout, tool)?;
    let program = folder.join("bin").join(crate::tools::program_name(tool));
    program.is_file().then_some(program)
}

impl Harness for Bridge {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String> {
        let Some(tools) = spec.tools else {
            return Err(format!("{} needs the workspace tools, which could not be opened for this work", self.kind.name()));
        };
        let own = spec.folder.join(FOLDER);
        std::fs::create_dir_all(&own).map_err(|e| format!("{} could not be made ({e})", own.display()))?;
        let system = spec.folder.join(super::claude_code::SYSTEM_FILE);
        write_whole(&system, spec.system)?;
        let (name, server) = crate::agent_tools::server_with(tools.reads_server(), tools.offered());
        let mcp = Mcp {
            name: name.to_owned(),
            command: server["command"].as_str().unwrap_or(crate::approvals::RELAY_IN_CONTAINER).to_owned(),
            args: server["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
        };
        // (The agent's memory, as Polybius keeps it for the session, where the view binds it for Claude Code.)
        let memory = spec.view.host_of(&spec.view.config().join(crate::memory::session::FILE)).filter(|m| m.is_file());
        let config = Config {
            harness: self.kind.id().to_owned(),
            program: self.program.clone(),
            session: spec.session.to_owned(),
            resuming: spec.resuming,
            state: STATE_SHOWN.into(),
            system: super::claude_code::SYSTEM_SHOWN.into(),
            memory: memory.as_ref().map(|_| super::native::MEMORY_SHOWN.into()),
            workspace_instructions: super::instructions_for(self.kind),
            socket: Some(crate::agent_tools::SOCKET_IN_CONTAINER.into()),
            mcp,
            model: spec.model.map(str::to_owned),
            effort: spec.effort.map(str::to_owned),
            compact_at: spec.compact_at,
            tool_timeout: (crate::agent_tools::LONGEST_CALL + std::time::Duration::from_secs(60)).as_secs(),
        };
        let written = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
        let config_file = spec.folder.join("bridge.json");
        write_whole(&config_file, &written)?;
        let empty = spec.folder.join("empty");
        std::fs::create_dir_all(&empty).map_err(|e| format!("{} could not be made ({e})", empty.display()))?;
        let mut mounts = vec![
            Bind { host: config_file, container: CONFIG_SHOWN.into(), rw: false },
            Bind { host: system, container: super::claude_code::SYSTEM_SHOWN.into(), rw: false },
            Bind { host: own, container: STATE_SHOWN.into(), rw: true },
        ];
        for dir in spec.view.sibling_harness_dirs(self.kind) {
            mounts.push(Bind { host: empty.clone(), container: dir, rw: false });
        }
        mounts.extend(memory.map(|host| Bind { host, container: super::native::MEMORY_SHOWN.into(), rw: false }));
        Ok(Launch {
            binds: self.program.parent().map(Path::to_path_buf).into_iter().collect(),
            mounts,
            env: Vec::new(),
            program: crate::approvals::RELAY_IN_CONTAINER.into(),
            args: ["agent", "bridge", CONFIG_SHOWN].map(str::to_owned).to_vec(),
        })
    }

    fn protocol(&self) -> Box<dyn Protocol> {
        super::claude_code::stream()
    }
}

/// Writes a file whole, then names it, so a session still running keeps the one it read.
fn write_whole(path: &Path, text: &str) -> Result<(), String> {
    let partial = path.with_extension("part");
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|e| format!("{} could not be written ({e})", path.display()))
}

/// The command line that runs the bridge, as `main` dispatches it: `agent bridge CONFIG`.
pub fn runs(args: &[String]) -> bool {
    args.first().is_some_and(|a| a == "agent") && args.get(1).is_some_and(|a| a == "bridge")
}

#[cfg(test)]
mod tests;
