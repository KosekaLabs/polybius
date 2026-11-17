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

use super::{Harness, HarnessEvent, Kind, Launch, Protocol, SessionSpec};

/// Whether OpenCode's driver is built: not yet.
pub const READY: bool = false;

/// What an agent set to OpenCode is told it cannot do yet.
pub const NOT_YET: &str = "OpenCode is not available yet: its driver is still to be built";

/// OpenCode, as Polybius will run it.
pub struct OpenCode;

impl Harness for OpenCode {
    fn kind(&self) -> Kind {
        Kind::OpenCode
    }

    fn launch(&self, _spec: &SessionSpec<'_>) -> Result<Launch, String> {
        Err(NOT_YET.to_owned())
    }

    fn protocol(&self, _resident: bool) -> Box<dyn Protocol> {
        Box::new(NotYet)
    }
}

/// OpenCode's protocol, until it is built: it never runs (its launch fails first), so it writes and reads nothing.
struct NotYet;

impl Protocol for NotYet {
    fn input(&mut self, _text: &str) -> Vec<u8> {
        Vec::new()
    }

    fn read(&mut self, _line: &str) -> Vec<HarnessEvent> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_is_not_available_yet() {
        assert_eq!(OpenCode.kind(), Kind::OpenCode);
        assert!(!READY && !Kind::OpenCode.ready());
        let mut protocol = OpenCode.protocol(true);
        assert!(protocol.input("hello").is_empty());
        assert_eq!(protocol.read(r#"{"jsonrpc":"2.0","method":"session/update"}"#), Vec::<HarnessEvent>::new());
    }
}
