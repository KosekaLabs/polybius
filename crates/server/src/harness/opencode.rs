//! OpenCode's driver: not built yet. OpenCode is to be the default harness for models through an API and local ones
//! (Claude Code stays the harness for a Claude subscription). Until its driver is built, it is listed in the settings
//! as coming, and an agent set to it cannot work: its launch says so.
//!
//! # What the driver needs (from the design, 2026-11-16)
//!
//! **Over ACP.** It runs `opencode acp`: the Agent Client Protocol, JSON-RPC over its input and output. That keeps the
//! process model of Claude Code's driver (Polybius spawns it in the container and reads its lines), with no port and no
//! password inside the container; `opencode serve`'s event stream also drops events when its reader falls behind. A
//! generic ACP client (`acp.rs`) could serve Gemini CLI and Codex later, through their ACP adapters. The `Protocol` of
//! an ACP harness keeps state (request ids, the ACP session), and needs more than Claude Code's: a handshake written
//! first (`initialize`, then `session/new` or `session/load` with the stored id), and answers written back to its
//! requests (`session/request_permission`). `Protocol` grows a way to say both when this is built.
//!
//! **Events.** `session/update` notifications map onto `HarnessEvent`: a turn begun and ended (`Began`, `Result`), a
//! message taken (`Taken`), tool calls and their ends (`Tool`, `ToolDone`), usage (`Usage`). OpenCode names an MCP
//! server's tools `<server>_<tool>` (`ToolKind::Mcp`, so a step reads the same as with Claude Code). Its subagents always
//! run in the background, as child sessions, with no limit of their own: the `subagent` tool is set to ask, and the ask
//! goes to `subagents`' gate, as Claude Code's hook does.
//!
//! **Its config,** generated for each session as `opencode.json` in the place's session folder, bound read only:
//! - the workspace tools as `mcp.servers.polybius-workspace` (`type: local`, the same relay, `polybius mcp-workspace
//!   SOCKET`), with an `allow` rule on `polybius-workspace_*` and an `execution` timeout longer than the terminal's wait;
//! - Polybius's permission mode as an ordered `permissions` array of `{action, resource, effect}` rules (the last that
//!   matches wins): Plan uses OpenCode's `plan` agent; Auto (which OpenCode lacks) becomes Bypass plus the always-ask
//!   list (`approvals::ASK`); every `ask` arrives over ACP and goes to the same `approvals::Desk` card;
//! - `OPENCODE_DISABLE_PROJECT_CONFIG=1`, so a repository's own `opencode.json` cannot loosen these rules;
//! - `OPENCODE_DB` in the place's own data folder, as Claude Code's session folders are today;
//! - the provider's `baseURL` pointing at Polybius's gateway (`gateway.rs`), with a token valid only while the session
//!   lives: no key enters the container.
//!
//! **Instructions and memory.** It reads `AGENTS.md` only (never `CLAUDE.md`), the global one at
//! `~/.config/opencode/AGENTS.md`: the memory's core is bound read only there. Skills are `SKILL.md` folders, also read
//! from `~/.claude/skills` and `~/.agents/skills`.
//!
//! **Known from its documentation:** `opencode run --format json` (one JSON object per line), `opencode serve` (an HTTP
//! API under `/api`), `opencode acp`; sessions by `--session <id>`, an inbox for input during a turn, and `interrupt`;
//! permission replies `once`, `always` or `reject`; Ollama, LM Studio and vLLM found on their default ports, llama.cpp
//! and others through the OpenAI-compatible recipe.
//!
//! **To check in a spike before building:** whether a prompt sent over ACP during a turn joins that turn (else
//! Polybius holds it until the turn ends, as `notices` does); the schema of `run --format json`; whether the
//! project-config switch also skips a project's `opencode.json`; where `opencode auth` stores keys.

use super::{
    Harness, Kind, Launch, Protocol, SessionSpec, ToolKind,
    acp::{self, ToolCall},
};

/// Whether OpenCode's driver is built: not yet.
pub const READY: bool = false;

/// What an agent set to OpenCode is told it cannot do yet.
pub const NOT_YET: &str = "OpenCode is not available yet: its driver is still to be built";

/// The name OpenCode gives the workspace tools' MCP server (its tools are `polybius-workspace_<tool>`).
const TOOLS_PREFIX: &str = "polybius-workspace_";

/// OpenCode, as Polybius will run it.
pub struct OpenCode;

impl Harness for OpenCode {
    fn kind(&self) -> Kind {
        Kind::OpenCode
    }

    fn launch(&self, _spec: &SessionSpec<'_>) -> Result<Launch, String> {
        Err(NOT_YET.to_owned())
    }

    fn protocol(&self, resident: bool) -> Box<dyn Protocol> {
        Box::new(acp::Client::new(acp::Config {
            cwd: crate::work::view::WORKSPACE.to_owned(),
            load: None,
            mcp_servers: Vec::new(),
            mode: None,
            resident,
            namer: tool,
            own,
            on_session: None,
        }))
    }
}

/// Whether a tool call is OpenCode's own: its subagents' come with their child session's id before their own
/// (`<child>:<call>`, from its ACP page).
pub fn own(call: &ToolCall) -> bool {
    call.id.as_deref().is_none_or(|id| !id.contains(':'))
}

/// What a tool call of OpenCode's is, in Polybius's words. OpenCode reports a call under its tool's own name first
/// (`bash`, `read`, `edit`…: assumed from its ACP agent; its title may change to a description as the call goes on),
/// with the tool's input as `rawInput`; the workspace tools as `polybius-workspace_<tool>`. Any other falls back on the
/// protocol's kinds.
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
        "skill" => ToolKind::Skill { name: text(&["name"]) },
        name => match name.strip_prefix(TOOLS_PREFIX) {
            Some(tool) => ToolKind::Mcp { server: crate::agent_tools::SERVER.to_owned(), tool: tool.to_owned() },
            None => acp::kind_of(call),
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::harness::HarnessEvent;

    #[test]
    fn opencode_speaks_acp() {
        assert_eq!(OpenCode.kind(), Kind::OpenCode);
        assert!(!READY && !Kind::OpenCode.ready());
        let mut protocol = OpenCode.protocol(true);
        assert!(protocol.duplex());
        let opening = crate::harness::acp::tests::written(&protocol.opening());
        assert_eq!(opening[0]["method"], "initialize");
        // A message waits for the session.
        assert!(protocol.input("hello").is_empty());
        assert_eq!(protocol.read(r#"{"jsonrpc":"2.0","method":"session/update"}"#), vec![HarnessEvent::Other]);
    }

    #[test]
    fn its_tools_in_polybius_words() {
        let call = |title: &str, input: serde_json::Value| ToolCall { title: title.into(), input, ..ToolCall::default() };
        assert_eq!(tool(&call("bash", json!({ "command": "ls" }))), ToolKind::Shell { command: "ls".into() });
        assert_eq!(
            tool(&call("edit", json!({ "filePath": "/workspace/a.rs" }))),
            ToolKind::Edit { path: "/workspace/a.rs".into() }
        );
        assert_eq!(tool(&call("write", json!({ "filePath": "b" }))), ToolKind::Write { path: "b".into() });
        assert_eq!(
            tool(&call("task", json!({ "description": "Review" }))),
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
    }
}
