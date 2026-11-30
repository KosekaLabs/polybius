//! Claude Code's driver: how Polybius runs it, and what it says as it works.
//!
//! - **Launched** in the agent's container (see `work::contained`) as `claude -p`, its output as JSON lines
//!   (`--output-format stream-json --verbose`). A resident session takes its messages as JSON lines too
//!   (`--input-format stream-json`), and echoes each one as it takes it (`--replay-user-messages`); a piece of work run
//!   once is given what it is asked on its input. It carries a place's session on (`--resume`), or starts it with the id
//!   Polybius chose (`--session-id`). Its permission mode is Polybius's (see `agents::PERMISSIONS`); what the mode would
//!   ask about is asked through Polybius's prompt tool, or refused (`approval_arguments`). Its MCP servers are the
//!   approvals relay and the workspace tools, nothing else (`--strict-mcp-config`); what Polybius tells the agent comes
//!   after Claude Code's own system prompt.
//! - **It compacts its own context** (see `context`): by itself as it fills, at the head's mark for the agent at the
//!   latest (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`, from `SessionSpec::compact_at`: Claude Code compacts a little before
//!   that window is full), and when Polybius asks it, idle past the mark, with a `/compact` message (which it takes
//!   headless too, as a turn that answers nothing: `Kind::compact_command`). As a compaction ends, its `SessionStart`
//!   hook for one (`settings`) gives it back the requests open for its session.
//! - **Read** line by line (`Stream`): every turn starts with a `system`/`init` and ends with a `result`, one turn at a
//!   time; its tool uses come in `assistant` messages and their results in `user` ones (a subagent's carry the
//!   `parent_tool_use_id` of the use that started it); its background tasks in `system` events
//!   (`background_tasks_changed`, `task_started`, `task_notification`, `task_updated`); the context of each request in
//!   its `usage`, and its model's window in the `result`'s `modelUsage`; its context's compaction in a `status` of
//!   `compacting` as it begins, a `compact_boundary` once done, and any other `status` (none included) as it ends
//!   otherwise. Polybius's own harness writes these too, a failed compaction's `status` saying why
//!   (`compact_error`), and what each request that summarised its conversation took (`compact_usage`, with the
//!   request's `message_id` and its `usage` as an assistant message gives it), which Claude Code never writes.
//! - **Its settings**, the server's, read only in the container, hold only the hook that asks Polybius before each
//!   subagent (`settings`, see `subagents`), the one that sends what would block it to the background (see
//!   `bash_gate`), the one that stamps each tool's result with the server's time, and the one that gives a compacted
//!   session back its open requests (see `context::session_context`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use super::{BackgroundTask, Harness, HarnessEvent, Kind, Launch, Protocol, SessionSpec, SubagentEvent, ToolKind};

/// Claude Code's setting for the window its automatic compaction works in, in tokens: it compacts a little before
/// that much context (see `context::mark`).
pub const AUTO_COMPACT_WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// The names Claude Code has given its subagent tool.
const SUBAGENT_TOOLS: [&str; 2] = ["Agent", "Task"];

/// Claude Code's shell tool, which the bash gate sees to before each command (see `bash_gate`).
const SHELL_TOOL: &str = "Bash";

/// The permission prompt tool, as Claude Code names it: the `approve` tool of the MCP server `polybius` (see
/// `approvals::server`).
const PROMPT_TOOL: &str = "mcp__polybius__approve";

/// Claude Code's folders that hold a conversation's sessions (its transcripts, tasks, plans and shell state): each
/// place has its own, bound over the agent's (see `work::place_sessions`, `work::view`).
pub const SESSION_FOLDERS: [&str; 7] =
    ["projects", "sessions", "session-env", "shell-snapshots", "plans", "todos", "file-history"];

/// Claude Code, at its program's real place (bound by its real folder in a container).
pub struct ClaudeCode {
    program: PathBuf,
}

impl ClaudeCode {
    /// Claude Code, as `bin` names it (a path, or a program on the server's `PATH`).
    pub fn find(bin: &str) -> Result<Self, String> {
        program(bin).map(|program| ClaudeCode { program })
    }

    /// Claude Code at `program`, as found (for the tests and the agents' self-test, which run a stand-in for it).
    pub fn at(program: &Path) -> Self {
        ClaudeCode { program: program.to_path_buf() }
    }

    /// What Claude Code's reminder says when a turn has gone long without a word (see `container`).
    pub const SILENT_TURN_REMINDER: &str = "No one has heard from you in a while. If there is something to tell (what you \
        are doing, a finding, a change of plan), tell them with your workspace tools: a short `post` where you were \
        asked. Text you write outside a tool call reaches no one.";

    /// What Claude Code adds to the container, beside its command line: its program's folder, read only, and its
    /// environment (its folder in the agent's home, no updates, and how long a tool's call may wait for a person: a
    /// request to approve, or a terminal's read).
    pub fn container(&self, view: &crate::work::view::View, desk: bool, tools: bool) -> Launch {
        let mut env: Vec<(&'static str, OsString)> = vec![
            ("CLAUDE_CONFIG_DIR", view.config().as_os_str().to_owned()),
            ("DISABLE_AUTOUPDATER", "1".into()),
        ];
        // (A request to approve waits as long as it may; a workspace tool may wait for the admin: the longer of the two.)
        let longest = match (desk, tools) {
            (true, _) => Some(crate::approvals::longest_wait()),
            (false, true) => Some(crate::agent_tools::LONGEST_WAIT),
            (false, false) => None,
        };
        if let Some(longest) = longest {
            env.push(("MCP_TOOL_TIMEOUT", (longest + Duration::from_secs(60)).as_millis().to_string().into()));
        }
        // Claude Code reminds a long turn that "the user" has not heard from it; with its workspace tools, the agent
        // speaks only through them, and text it writes otherwise reaches no one: the reminder says so.
        if tools {
            env.push(("CLAUDE_CODE_SILENT_TURN_REMINDER_TEXT", Self::SILENT_TURN_REMINDER.into()));
        }
        Launch {
            binds: self.program.parent().map(Path::to_path_buf).into_iter().collect(),
            mounts: Vec::new(),
            env,
            program: self.program.clone(),
            args: Vec::new(),
        }
    }
}

impl Harness for ClaudeCode {
    fn kind(&self) -> Kind {
        Kind::ClaudeCode
    }

    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String> {
        let mut launch = self.container(spec.view, spec.desk.is_some(), spec.tools.is_some());
        // It compacts its context by itself at the head's mark at the latest (Claude Code takes it as the window it
        // compacts in, from 100,000 to 1,000,000 tokens, as the mark is: see `context`).
        if let Some(mark) = spec.compact_at {
            launch.env.push((AUTO_COMPACT_WINDOW, mark.to_string().into()));
        }
        // What the agent is told goes in a file, never on the command line: Linux refuses to start a program one of
        // whose arguments passes 128 KiB, and the manual alone comes near it. Written whole, then named, so that a
        // session still running keeps the one it read.
        std::fs::create_dir_all(spec.folder).map_err(|e| format!("{} could not be made ({e})", spec.folder.display()))?;
        let told = spec.folder.join(SYSTEM_FILE);
        let partial = spec.folder.join(format!("{SYSTEM_FILE}.part"));
        std::fs::write(&partial, spec.system)
            .and_then(|()| std::fs::rename(&partial, &told))
            .map_err(|e| format!("{} could not be written ({e})", told.display()))?;
        launch.mounts.push(crate::work::view::Bind { host: told, container: SYSTEM_SHOWN.into(), rw: false });
        launch.args = arguments(spec);
        Ok(launch)
    }

    fn protocol(&self, resident: bool) -> Box<dyn Protocol> {
        stream(resident)
    }
}

/// Claude Code's stream-json, as Polybius speaks it with one of its processes (`resident`: a session kept between
/// messages): Polybius's own harness speaks it too (see `native`).
pub fn stream(resident: bool) -> Box<dyn Protocol> {
    Box::new(Stream { resident })
}

/// The file in the place's folder that holds what the agent is told (its system prompt, after Claude Code's own), and
/// where its container shows it, read only.
pub const SYSTEM_FILE: &str = "system-prompt.md";
pub const SYSTEM_SHOWN: &str = "/run/polybius/system-prompt.md";

/// Claude Code's program, resolved (it is bound by its real folder in a container).
pub fn program(bin: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(crate::work::which(bin).ok_or_else(|| format!("Claude Code is not at {bin}"))?)
        .map_err(|e| format!("Claude Code could not be found ({e})"))
}

/// Claude Code's command line for a session.
fn arguments(spec: &SessionSpec<'_>) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut add = |more: &[&str]| args.extend(more.iter().map(|a| (*a).to_owned()));
    if spec.resident {
        add(&["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
        // (It echoes each message as it takes it: the session waits for none once all are echoed.)
        add(&["--replay-user-messages"]);
    } else {
        add(&["-p", "--output-format", "stream-json", "--verbose"]);
    }
    add(&[if spec.resuming { "--resume" } else { "--session-id" }, spec.session]);
    // What the mode would ask about is asked in the conversation, or refused when nobody can be asked.
    add(&["--permission-mode", mode(spec.permissions)]);
    args.extend(approval_arguments(spec.desk));
    args.extend(mcp_arguments(spec.desk, spec.tools, spec.permissions));
    args.extend(["--strict-mcp-config", "--append-system-prompt-file", SYSTEM_SHOWN].map(str::to_owned));
    if let Some(model) = spec.model {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    if let Some(effort) = spec.effort {
        args.extend(["--effort".to_owned(), effort.to_owned()]);
    }
    args
}

/// A permission mode (Polybius's, see `agents::PERMISSIONS`) as Claude Code names it.
pub fn mode(permissions: &str) -> &'static str {
    match permissions {
        "plan" => "plan",
        "accept-edits" => "acceptEdits",
        "auto" => "auto",
        _ => "bypassPermissions",
    }
}

/// Claude Code's arguments for what its permission mode would ask about. With a desk: asked through Polybius (the
/// prompt tool, whose server comes in `approvals::server`), with only the server's own settings (none a project folder
/// holds, where the agent could write rules allowing more) and what it always asks about (`approvals::ASK`). Without one
/// (bypass, or no way to ask): refused.
pub fn approval_arguments(desk: Option<&crate::approvals::Desk>) -> Vec<String> {
    if desk.is_none() {
        return vec!["--permission-prompts".into(), "none".into()];
    }
    let settings = json!({ "permissions": { "ask": crate::approvals::ASK } });
    let arguments = [
        "--permission-prompts",
        "host",
        "--permission-prompt-tool",
        PROMPT_TOOL,
        "--setting-sources",
        "user",
        "--settings",
        &settings.to_string(),
    ];
    arguments.into_iter().map(str::to_owned).collect()
}

/// Claude Code's MCP servers, in one `--mcp-config`: the workspace tools (allowed in every permission mode: Polybius's
/// own tools among them, which the relay runs in Polybius's mode `permissions`, asking through the desk if any), and the
/// approvals relay with a desk.
pub fn mcp_arguments(
    desk: Option<&crate::approvals::Desk>,
    tools: Option<&crate::agent_tools::Tools>,
    permissions: &str,
) -> Vec<String> {
    let mut servers = serde_json::Map::new();
    let mut arguments = Vec::new();
    if desk.is_some() {
        let (name, server) = crate::approvals::server();
        servers.insert(name.to_owned(), server);
    }
    if let Some(tools) = tools {
        let (name, mut server) = crate::agent_tools::server_with(tools.reads_server(), tools.offered());
        if let Some(args) = server["args"].as_array_mut() {
            let flags = crate::agent_tools::own_tools_flags(permissions, desk.is_some());
            args.extend(flags.into_iter().map(Value::String));
        }
        servers.insert(name.to_owned(), server);
        arguments.extend(["--allowedTools".to_owned(), allowed_tools()]);
    }
    if !servers.is_empty() {
        arguments.extend(["--mcp-config".to_owned(), json!({ "mcpServers": servers }).to_string()]);
    }
    arguments
}

/// The rule that lets Claude Code use the workspace tools without asking, in every permission mode.
pub fn allowed_tools() -> String {
    format!("mcp__{}", crate::agent_tools::SERVER)
}

/// The settings Polybius gives Claude Code (over the agent's own, read only): the hook that asks before each subagent
/// (`polybius subagent-gate SOCKET`, see `subagents::gate`), the one that sends a shell command that would block the
/// agent to the background (`polybius bash-gate SOCKET`, see `bash_gate`), and the one that stamps each tool's result with the
/// server's time (`polybius tool-time`, see `whereabouts::tool_time`), and the one that gives a session back the requests
/// open for it once its context is compacted (`polybius session-context SOCKET`, see `context::session_context`).
pub fn settings() -> String {
    let command = format!("{} subagent-gate {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER);
    let hook = json!({ "type": "command", "command": command, "timeout": 30 });
    let time =
        json!({ "type": "command", "command": format!("{} tool-time", crate::approvals::RELAY_IN_CONTAINER), "timeout": 5 });
    let bash = json!({
        "type": "command",
        "command": format!("{} bash-gate {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER),
        "timeout": 10,
    });
    let context = json!({
        "type": "command",
        "command": format!("{} session-context {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER),
        "timeout": 15,
    });
    let settings = json!({ "hooks": {
        "PreToolUse": [
            { "matcher": SUBAGENT_TOOLS.join("|"), "hooks": [hook] },
            { "matcher": SHELL_TOOL, "hooks": [bash] },
        ],
        "PostToolUse": [{ "matcher": "*", "hooks": [time] }],
        "SessionStart": [{ "matcher": "compact", "hooks": [context] }],
    } });
    format!("{settings}\n")
}

/// Claude Code's stream, for one of its processes.
struct Stream {
    resident: bool,
}

impl Protocol for Stream {
    fn input(&mut self, text: &str) -> Vec<u8> {
        if !self.resident {
            return text.as_bytes().to_vec();
        }
        let mut line = user_line(text);
        line.push('\n');
        line.into_bytes()
    }

    fn read(&mut self, line: &str) -> Vec<HarnessEvent> {
        // (Anything that is not an event, a warning say, is not part of the stream.)
        match serde_json::from_str::<Value>(line) {
            Ok(event) => events(&event),
            Err(_) => Vec::new(),
        }
    }
}

/// A user message, as the line Claude Code reads on its input (without the line's end).
fn user_line(text: &str) -> String {
    json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
}

/// What one event of Claude Code's means. An assistant message may hold several tool uses, so one event may give
/// several.
pub fn events(event: &Value) -> Vec<HarnessEvent> {
    // (A subagent's own events name the tool use that started it.)
    let own = event["parent_tool_use_id"].is_null();
    let blocks =
        |kind: &'static str| event["message"]["content"].as_array().into_iter().flatten().filter(move |b| b["type"] == kind);
    let id = |value: &Value| value.as_str().map(str::to_owned);
    match event["type"].as_str() {
        Some("assistant") => {
            let tools = blocks("tool_use").map(|b| HarnessEvent::Tool {
                id: id(&b["id"]),
                kind: tool(b["name"].as_str().unwrap_or_default(), &b["input"]),
                own,
            });
            let usage = context_of(event).map(|context| HarnessEvent::Usage { context });
            let spent = spent_of(event).map(HarnessEvent::Spent);
            tools.chain(usage).chain(spent).collect()
        }
        Some("result") => {
            let is_error = event["is_error"].as_bool().unwrap_or(false);
            // (A failed turn may say why in its errors rather than its result.)
            let errors: Vec<&str> =
                event["errors"].as_array().map(|e| e.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let text = event["result"].as_str().map(str::to_owned).unwrap_or_else(|| errors.join("; "));
            let window = window_of(event).map(|tokens| HarnessEvent::Window { tokens });
            window.into_iter().chain([HarnessEvent::Result { text, is_error }]).collect()
        }
        Some("user") => {
            // Its echo of a message sent in. (The news of a background task taken into a turn is echoed too, and is
            // not one.)
            let echo = event["isReplay"] == true && event["origin"]["kind"] != "task-notification";
            let taken = echo.then_some(HarnessEvent::Taken);
            // Its own tools' results (a subagent's are its own).
            let done: Vec<HarnessEvent> = if own {
                blocks("tool_result")
                    .map(|b| HarnessEvent::ToolDone { id: id(&b["tool_use_id"]), is_error: b["is_error"] == true })
                    .collect()
            } else {
                Vec::new()
            };
            let said: Vec<HarnessEvent> = taken.into_iter().chain(done).collect();
            if said.is_empty() { vec![HarnessEvent::Other] } else { said }
        }
        Some("system") => match event["subtype"].as_str() {
            Some("init") => vec![HarnessEvent::Began],
            // Its context's compaction: as it begins, and once done (by itself, or asked), with what it held before.
            Some("status") if event["status"] == "compacting" => vec![HarnessEvent::Compacting],
            // (Any other status ends it, none included: a compaction never shows as under way for good.)
            Some("status") => {
                vec![HarnessEvent::CompactingEnded { error: event["compact_error"].as_str().map(str::to_owned) }]
            }
            // Something that went wrong in Polybius's own harness and ends nothing: for the server's log.
            Some("harness_error") => {
                vec![HarnessEvent::Fault { text: event["error"].as_str().unwrap_or("something went wrong").to_owned() }]
            }
            // What a request that summarised the conversation took (Polybius's own harness), counted as any.
            Some("compact_usage") => spent_of(event).map(HarnessEvent::Spent).into_iter().collect(),
            Some("compact_boundary") => {
                let metadata = &event["compact_metadata"];
                vec![HarnessEvent::Compacted {
                    trigger: metadata["trigger"].as_str().unwrap_or("auto").to_owned(),
                    before_tokens: metadata["pre_tokens"].as_u64().unwrap_or(0),
                }]
            }
            // It lists the tasks that run: an empty list means none.
            Some("background_tasks_changed") => {
                let tasks: Vec<BackgroundTask> = event["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|task| BackgroundTask {
                        id: task["task_id"].as_str().unwrap_or_default().to_owned(),
                        kind: task["task_type"].as_str().unwrap_or_default().to_owned(),
                        description: task["description"]
                            .as_str()
                            .or_else(|| task["command"].as_str())
                            .unwrap_or_default()
                            .to_owned(),
                    })
                    .collect();
                vec![HarnessEvent::Background { running: !tasks.is_empty() }, HarnessEvent::Tasks(tasks)]
            }
            Some("task_started") if event["task_type"] == "local_agent" && event["tool_use_id"].is_string() => {
                vec![HarnessEvent::Subagent(SubagentEvent::Started {
                    id: id(&event["tool_use_id"]).unwrap_or_default(),
                    task: id(&event["task_id"]),
                    background: event["is_backgrounded"] == true,
                })]
            }
            // (A task that ran to its end says `completed`; one that failed or was stopped says otherwise.)
            Some("task_notification") => {
                vec![HarnessEvent::Subagent(SubagentEvent::Ended {
                    id: id(&event["tool_use_id"]),
                    task: id(&event["task_id"]),
                    failed: event["status"].as_str().is_some_and(|status| status != "completed"),
                })]
            }
            Some("task_updated") if event["patch"]["status"].as_str().is_some_and(|s| s != "running" && s != "pending") => {
                vec![HarnessEvent::Subagent(SubagentEvent::Ended {
                    id: None,
                    task: id(&event["task_id"]),
                    failed: event["patch"]["status"] != "completed",
                })]
            }
            _ => vec![HarnessEvent::Other],
        },
        _ => vec![HarnessEvent::Other],
    }
}

/// What a tool use of Claude Code's is, by its name and its input.
pub fn tool(name: &str, input: &Value) -> ToolKind {
    let text = |key: &str| input[key].as_str().unwrap_or_default().trim().to_owned();
    match name {
        "Read" => ToolKind::Read { path: text("file_path") },
        "Edit" | "MultiEdit" => ToolKind::Edit { path: text("file_path") },
        "Write" => ToolKind::Write { path: text("file_path") },
        "NotebookEdit" => ToolKind::Edit { path: text("notebook_path") },
        "Bash" => ToolKind::Shell { command: text("command") },
        "Grep" => ToolKind::Search { pattern: text("pattern") },
        "Glob" => ToolKind::Find { pattern: text("pattern") },
        "WebFetch" => ToolKind::Fetch { url: text("url") },
        "WebSearch" => ToolKind::WebSearch { query: text("query") },
        "Task" | "Agent" => ToolKind::Subagent { description: text("description") },
        "TodoWrite" => ToolKind::Plan {
            doing: input["todos"]
                .as_array()
                .and_then(|todos| todos.iter().find(|t| t["status"] == "in_progress"))
                .and_then(|todo| todo["activeForm"].as_str().or_else(|| todo["content"].as_str()))
                .map(str::to_owned),
        },
        "BashOutput" | "Monitor" => ToolKind::Watch,
        "KillShell" | "KillBash" | "TaskStop" => ToolKind::StopCommand,
        "Skill" => ToolKind::Skill { name: text("skill") },
        "ToolSearch" => ToolKind::ToolSearch,
        other => match other.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
            // (Polybius's own tools for files and commands read as their kind, whichever harness calls them.)
            Some((server, tool)) if server == crate::agent_tools::SERVER && super::native::tools::is_own(tool) => {
                super::native::tools::kind(tool, input).unwrap_or(ToolKind::Other { name: other.to_owned() })
            }
            Some((server, tool)) => ToolKind::Mcp { server: server.to_owned(), tool: tool.to_owned() },
            None => ToolKind::Other { name: other.to_owned() },
        },
    }
}

/// What the context of a session's own request was, from a line of its stream: input, cache read and cache creation
/// tokens of an assistant message of its own (none for its subagents', or a line without usage).
fn context_of(event: &Value) -> Option<u64> {
    if event["type"] != "assistant" || !event["parent_tool_use_id"].is_null() {
        return None;
    }
    let usage = &event["message"]["usage"];
    if !usage.is_object() {
        return None;
    }
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    Some(count("input_tokens") + count("cache_creation_input_tokens") + count("cache_read_input_tokens"))
}

/// What one of its requests took, its own or a subagent's: the usage its assistant message reports (each content
/// block of one message comes as an event of its own, with the message's id and usage: see `usage`); or the usage a
/// `compact_usage` line gives, with its request's `message_id`.
fn spent_of(event: &Value) -> Option<crate::harness::Spent> {
    let (usage, id) = match event["type"].as_str() {
        Some("system") => (&event["usage"], &event["message_id"]),
        _ => (&event["message"]["usage"], &event["message"]["id"]),
    };
    if !usage.is_object() {
        return None;
    }
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    Some(crate::harness::Spent {
        message: id.as_str().map(str::to_owned),
        input: count("input_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
        output: count("output_tokens"),
        subagent: !event["parent_tool_use_id"].is_null(),
    })
}

/// The window the harness says, at a turn's end: that of the model it used most (its subagents may use another).
fn window_of(event: &Value) -> Option<u64> {
    if event["type"] != "result" {
        return None;
    }
    let models = event["modelUsage"].as_object()?;
    models
        .values()
        .filter_map(|usage| {
            let window = usage["contextWindow"].as_u64().filter(|w| *w > 0)?;
            let count = |key: &str| usage[key].as_u64().unwrap_or(0);
            Some((count("inputTokens") + count("cacheReadInputTokens") + count("cacheCreationInputTokens"), window))
        })
        .max_by_key(|(used, _)| *used)
        .map(|(_, window)| window)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What a line of Claude Code's means, as a resident session reads it.
    pub(crate) fn read(line: &str) -> Vec<HarnessEvent> {
        ClaudeCode::at(Path::new("/opt/claude/claude")).protocol(true).read(line)
    }

    /// How many of its own tool uses a list of events begins and ends.
    pub(crate) fn own_tools(events: &[HarnessEvent]) -> (usize, usize) {
        let began = events.iter().filter(|e| matches!(e, HarnessEvent::Tool { own: true, .. })).count();
        let ended = events.iter().filter(|e| matches!(e, HarnessEvent::ToolDone { .. })).count();
        (began, ended)
    }

    #[test]
    fn the_stream_says_the_context_and_the_window() {
        let own: Value = serde_json::from_str(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":2,"cache_creation_input_tokens":17321,
               "cache_read_input_tokens":11275,"output_tokens":513}},"parent_tool_use_id":null}"#,
        )
        .unwrap();
        assert_eq!(context_of(&own), Some(28_598));
        let theirs: Value = serde_json::from_str(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":5}},"parent_tool_use_id":"toolu_a1"}"#,
        )
        .unwrap();
        assert_eq!(context_of(&theirs), None, "a subagent's request is not the session's context");
        assert_eq!(context_of(&json!({"type": "assistant", "message": {"content": []}})), None);
        let result = json!({"type": "result", "modelUsage": {
            "claude-opus-5-5": {"inputTokens": 10, "cacheReadInputTokens": 90000, "cacheCreationInputTokens": 0, "contextWindow": 1000000},
            "claude-haiku-5-5": {"inputTokens": 3000, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "contextWindow": 200000},
        }});
        assert_eq!(window_of(&result), Some(1_000_000));
        assert_eq!(window_of(&json!({"type": "result", "modelUsage": {}})), None);
    }

    /// Its compaction, in the shapes of the Agent SDK's `status` and `compact_boundary` messages.
    #[test]
    fn a_compaction_in_events() {
        assert_eq!(
            read(r#"{"type":"system","subtype":"status","status":"compacting","session_id":"s","uuid":"u1"}"#),
            [HarnessEvent::Compacting]
        );
        // Any other status ends it: none (Claude Code's own, once done), or none with why it failed.
        assert_eq!(
            read(r#"{"type":"system","subtype":"status","status":null,"session_id":"s"}"#),
            [HarnessEvent::CompactingEnded { error: None }]
        );
        assert_eq!(
            read(r#"{"type":"system","subtype":"status","status":null,"compact_error":"the model wrote no summary"}"#),
            [HarnessEvent::CompactingEnded { error: Some("the model wrote no summary".into()) }]
        );
        // What a request that summarised took is counted as any request.
        let usage = r#"{"type":"system","subtype":"compact_usage","message_id":"msg_9","usage":{"input_tokens":12,"cache_read_input_tokens":90000,"cache_creation_input_tokens":40,"output_tokens":3000}}"#;
        assert_eq!(
            read(usage),
            [HarnessEvent::Spent(crate::harness::Spent {
                message: Some("msg_9".into()),
                input: 12,
                cache_read: 90_000,
                cache_write: 40,
                output: 3000,
                subagent: false,
            })]
        );
        let boundary = r#"{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"u2","compact_metadata":{"trigger":"auto","pre_tokens":167204}}"#;
        assert_eq!(read(boundary), [HarnessEvent::Compacted { trigger: "auto".into(), before_tokens: 167_204 }]);
        let asked =
            r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":5000}}"#;
        assert_eq!(read(asked), [HarnessEvent::Compacted { trigger: "manual".into(), before_tokens: 5000 }]);
    }

    /// A `/compact` asked of a resident session (as Claude Code 2.1.318 wrote it headless, recorded, cut short): its
    /// compaction begins (its hook runs) and ends, a new `init`, the boundary, the summary (no echo), the echo of the
    /// command's output (the one message it took), and a turn that answers nothing.
    #[test]
    fn a_compaction_asked_in_events() {
        assert_eq!(Kind::ClaudeCode.compact_command("Keep the requests."), Some("/compact Keep the requests.".into()));
        assert_eq!(Kind::Polybius.compact_command("Keep the requests."), None);
        let lines = [
            r#"{"type":"system","subtype":"status","status":"compacting","session_id":"s"}"#,
            r#"{"type":"system","subtype":"hook_started","hook_name":"SessionStart:compact","session_id":"s"}"#,
            r#"{"type":"system","subtype":"status","status":null,"session_id":"s"}"#,
            r#"{"type":"system","subtype":"init","cwd":"/workspace","session_id":"s","tools":["Bash"]}"#,
            r#"{"type":"system","subtype":"compact_boundary","session_id":"s","compact_metadata":{"trigger":"manual","pre_tokens":24171,"post_tokens":6507,"duration_ms":4004}}"#,
            r#"{"type":"user","message":{"role":"user","content":"This session is being continued from a previous conversation."},"isReplay":false,"session_id":"s"}"#,
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Compacted </local-command-stdout>"},"isReplay":true,"session_id":"s"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"","session_id":"s"}"#,
        ];
        let events: Vec<HarnessEvent> = lines.iter().flat_map(|line| read(line)).collect();
        assert_eq!(
            events,
            [
                HarnessEvent::Compacting,
                HarnessEvent::Other,
                HarnessEvent::CompactingEnded { error: None },
                HarnessEvent::Began,
                HarnessEvent::Compacted { trigger: "manual".into(), before_tokens: 24_171 },
                HarnessEvent::Other,
                HarnessEvent::Taken,
                HarnessEvent::Result { text: String::new(), is_error: false },
            ]
        );
    }

    /// The hook that gives a compacted session back its open requests, beside the others.
    #[test]
    fn the_settings_give_a_compacted_session_its_requests() {
        let settings: Value = serde_json::from_str(&settings()).unwrap();
        let starts = settings["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0]["matcher"], "compact");
        assert_eq!(
            starts[0]["hooks"][0]["command"],
            format!("{} session-context {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER)
        );
        assert_eq!(starts[0]["hooks"][0]["type"], "command");
        assert_eq!(settings["hooks"]["PreToolUse"].as_array().map(Vec::len), Some(2));
    }

    // Lines as Claude Code wrote them (recorded on the server, cut short).

    #[test]
    fn a_turn_in_events() {
        assert_eq!(
            read(r#"{"type":"system","subtype":"init","cwd":"/workspace","session_id":"s","tools":["Bash"]}"#),
            [HarnessEvent::Began]
        );
        let echo = r#"{"type":"user","message":{"role":"user","content":"Say hello."},"parent_tool_use_id":null,"session_id":"s","isReplay":true}"#;
        assert_eq!(read(echo), [HarnessEvent::Taken]);
        let done = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":2310,"num_turns":1,"result":"hello\n","session_id":"s","total_cost_usd":0.01,"modelUsage":{"claude-opus-5-5":{"inputTokens":3,"outputTokens":5,"cacheReadInputTokens":20000,"cacheCreationInputTokens":120,"contextWindow":1000000}}}"#;
        // (Its answer as it gave it: who reads it trims it.)
        assert_eq!(
            read(done),
            [HarnessEvent::Window { tokens: 1_000_000 }, HarnessEvent::Result { text: "hello\n".into(), is_error: false }]
        );
        let failed = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: s"]}"#;
        assert_eq!(
            read(failed),
            [HarnessEvent::Result { text: "No conversation found with session ID: s".into(), is_error: true }]
        );
    }

    #[test]
    fn tool_uses_and_their_results_in_events() {
        let uses = r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Let me look."},{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/workspace/polybius/Cargo.toml"}},{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"cargo test -q","description":"Run the tests"}}],"usage":{"input_tokens":4,"cache_creation_input_tokens":96,"cache_read_input_tokens":12900,"output_tokens":80}},"parent_tool_use_id":null,"session_id":"s"}"#;
        assert_eq!(
            read(uses),
            [
                HarnessEvent::Tool {
                    id: Some("toolu_1".into()),
                    kind: ToolKind::Read { path: "/workspace/polybius/Cargo.toml".into() },
                    own: true
                },
                HarnessEvent::Tool {
                    id: Some("toolu_2".into()),
                    kind: ToolKind::Shell { command: "cargo test -q".into() },
                    own: true
                },
                HarnessEvent::Usage { context: 13_000 },
                HarnessEvent::Spent(crate::harness::Spent {
                    message: Some("m1".into()),
                    input: 4,
                    cache_read: 12_900,
                    cache_write: 96,
                    output: 80,
                    subagent: false,
                }),
            ]
        );
        let results = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_1","type":"tool_result","content":"[package]"},{"tool_use_id":"toolu_2","type":"tool_result","content":"ok"}]},"parent_tool_use_id":null,"session_id":"s"}"#;
        assert_eq!(
            read(results),
            [
                HarnessEvent::ToolDone { id: Some("toolu_1".into()), is_error: false },
                HarnessEvent::ToolDone { id: Some("toolu_2".into()), is_error: false }
            ]
        );
        let failed = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_3","type":"tool_result","content":"refused","is_error":true}]},"parent_tool_use_id":null,"session_id":"s"}"#;
        assert_eq!(read(failed), [HarnessEvent::ToolDone { id: Some("toolu_3".into()), is_error: true }]);
        // A subagent's tool uses are steps, not the session's own; its results are not counted, nor is its context the
        // session's, but what its requests take is spent all the same.
        let theirs = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_9","name":"Grep","input":{"pattern":"TURN"}}],"usage":{"input_tokens":5}},"parent_tool_use_id":"toolu_a1"}"#;
        assert_eq!(
            read(theirs),
            [
                HarnessEvent::Tool {
                    id: Some("toolu_9".into()),
                    kind: ToolKind::Search { pattern: "TURN".into() },
                    own: false
                },
                HarnessEvent::Spent(crate::harness::Spent { input: 5, subagent: true, ..Default::default() }),
            ]
        );
        let their_result = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9"}]},"parent_tool_use_id":"toolu_a1"}"#;
        assert_eq!(read(their_result), [HarnessEvent::Other]);
        assert_eq!(own_tools(&read(uses)), (2, 0));
        assert_eq!(own_tools(&read(results)), (0, 2));
        assert_eq!(own_tools(&read(theirs)), (0, 0));
        // Text alone says nothing; nor does a line that is no event.
        assert_eq!(
            read(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."}]},"parent_tool_use_id":null}"#),
            Vec::<HarnessEvent>::new()
        );
        assert_eq!(read("a warning, not an event"), Vec::<HarnessEvent>::new());
    }

    #[test]
    fn background_tasks_and_subagents_in_events() {
        let running = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","task_type":"local_agent","description":"List"}]}"#;
        let task = BackgroundTask { id: "a1".into(), kind: "local_agent".into(), description: "List".into() };
        assert_eq!(read(running), [HarnessEvent::Background { running: true }, HarnessEvent::Tasks(vec![task])]);
        assert_eq!(
            read(r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#),
            [HarnessEvent::Background { running: false }, HarnessEvent::Tasks(Vec::new())]
        );
        let agent = r#"{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_a1","task_type":"local_agent","is_backgrounded":true}"#;
        assert_eq!(
            read(agent),
            [HarnessEvent::Subagent(SubagentEvent::Started {
                id: "toolu_a1".into(),
                task: Some("a1".into()),
                background: true
            })]
        );
        // A command in the background is no subagent.
        let command = r#"{"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"toolu_b1","task_type":"local_bash","is_backgrounded":true}"#;
        assert_eq!(read(command), [HarnessEvent::Other]);
        let ended = r#"{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_a1","status":"completed","summary":"Done"}"#;
        assert_eq!(
            read(ended),
            [HarnessEvent::Subagent(SubagentEvent::Ended {
                id: Some("toolu_a1".into()),
                task: Some("a1".into()),
                failed: false
            })]
        );
        let stopped = r#"{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_a1","status":"failed","summary":"Error"}"#;
        assert_eq!(
            read(stopped),
            [HarnessEvent::Subagent(SubagentEvent::Ended { id: Some("toolu_a1".into()), task: Some("a1".into()), failed: true })]
        );
        let over = r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"failed"}}"#;
        assert_eq!(
            read(over),
            [HarnessEvent::Subagent(SubagentEvent::Ended { id: None, task: Some("a1".into()), failed: true })]
        );
        let done = r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"completed"}}"#;
        assert_eq!(
            read(done),
            [HarnessEvent::Subagent(SubagentEvent::Ended { id: None, task: Some("a1".into()), failed: false })]
        );
        let still = r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"running"}}"#;
        assert_eq!(read(still), [HarnessEvent::Other]);
        let asked = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_a1","name":"Agent","input":{"description":"List the files","prompt":"ls /","run_in_background":true}}]},"parent_tool_use_id":null}"#;
        assert_eq!(
            read(asked),
            [HarnessEvent::Tool {
                id: Some("toolu_a1".into()),
                kind: ToolKind::Subagent { description: "List the files".into() },
                own: true
            }]
        );
        // The news of a task taken into a turn is no message of anyone's.
        let news = r#"{"type":"user","message":{"role":"user","content":"<task-notification>"},"isReplay":true,"origin":{"kind":"task-notification"}}"#;
        assert_eq!(read(news), [HarnessEvent::Other]);
    }

    #[test]
    fn tools_by_kind() {
        assert_eq!(tool("NotebookEdit", &json!({ "notebook_path": " a.ipynb " })), ToolKind::Edit { path: "a.ipynb".into() });
        assert_eq!(tool("Glob", &json!({ "pattern": "**/*.rs" })), ToolKind::Find { pattern: "**/*.rs".into() });
        assert_eq!(
            tool("WebFetch", &json!({ "url": "https://example.com" })),
            ToolKind::Fetch { url: "https://example.com".into() }
        );
        assert_eq!(tool("TodoWrite", &json!({ "todos": [] })), ToolKind::Plan { doing: None });
        assert_eq!(tool("KillShell", &json!({})), ToolKind::StopCommand);
        assert_eq!(
            tool("mcp__polybius-workspace__read", &json!({})),
            ToolKind::Mcp { server: "polybius-workspace".into(), tool: "read".into() }
        );
        assert_eq!(tool("mcp__odd", &json!({})), ToolKind::Other { name: "mcp__odd".into() });
        assert_eq!(tool("", &json!({})), ToolKind::Other { name: String::new() });
    }

    #[test]
    fn messages_go_in_as_it_reads_them() {
        let code = ClaudeCode::at(Path::new("/opt/claude/claude"));
        // A resident session reads one JSON line per message; a piece of work run once, what it is asked as it is.
        let line = String::from_utf8(code.protocol(true).input("say \"hi\"\nthen go")).unwrap();
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let back: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(back["message"]["content"], "say \"hi\"\nthen go");
        assert_eq!(code.protocol(false).input("Do it.\n"), b"Do it.\n");
    }

    #[test]
    fn the_permission_modes_as_claude_code_names_them() {
        assert_eq!(mode("plan"), "plan");
        assert_eq!(mode("accept-edits"), "acceptEdits");
        assert_eq!(mode("auto"), "auto");
        assert_eq!(mode("bypass"), "bypassPermissions");
        assert_eq!(mode(""), "bypassPermissions");
    }
}
