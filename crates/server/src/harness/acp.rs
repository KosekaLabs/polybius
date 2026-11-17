//! A client of the Agent Client Protocol (ACP): JSON-RPC 2.0 over an agent's standard input and output, one message a
//! line. Polybius is the client; the harness (OpenCode's `opencode acp`, and later Gemini CLI or Codex through their ACP
//! adapters) is the agent. It is generic: what is a harness's own (how it names its tools, the mode it starts in, where
//! its session's id is kept) comes in `Config`.
//!
//! What it does, as a `Protocol` (see `harness`):
//! - **The handshake,** written first (`opening`): `initialize` (the protocol's version, and no file system or terminal
//!   of Polybius's offered: the agent uses its own tools, in its container), then, once answered, `session/new` (a new
//!   session, whose id the agent chooses: `Config::on_session` is told it) or `session/load` (one kept, by that id),
//!   then `session/set_mode` if a mode is asked for and the agent offers it (OpenCode's `plan`).
//! - **Prompts:** each message is a `session/prompt` of one text block, its turn running until the agent answers that
//!   request (its `stopReason`). Messages that come while a turn runs, or before the session is ready, wait, and go
//!   together as the next turn's prompt (whether an agent would take a prompt into a turn under way is not said by the
//!   protocol). A turn begins as its prompt is written (`Began`, and `Taken` for each message in it, given by `noted`
//!   or with the line that let it go), and ends with `Result`: the text of the agent's last message (what it wrote after
//!   its last tool call), an error when it failed, was refused or cancelled.
//! - **Session updates** (`session/update`), read only while a turn runs (a session loaded replays its history first,
//!   which is not new work): its message chunks (kept for the result), its thoughts (`Thinking`), its tool calls and
//!   their updates (`Tool`, `ToolDone`; a subagent's, as the harness tells them apart, only shown), its plan (a step of
//!   its own, begun and ended at once), and its usage (`usage_update`: the context it holds and its model's window,
//!   `Usage` and `Window`, as the session usage RFD has it).
//! - **Permission requests** (`session/request_permission`) become `Ask`, answered by `answer` with the agent's own
//!   option to allow or reject once. Any other request of the agent's (the file system's and terminal's methods, which
//!   are not offered) is answered "no such method".
//! - **Cancel** (`cancel`): `session/cancel`, and every request still waiting is answered `cancelled`, as the protocol
//!   asks.
//!
//! Certain, from the protocol's specification (version 1): the methods named above and their parameters, the update
//! kinds, the tool call's fields (`toolCallId`, `title`, `kind`, `status`, `locations`, `rawInput`), the permission
//! options' kinds and the outcomes. Assumed, marked where they are used: `clientInfo` in `initialize` (newer than the
//! first version; an agent that does not know it ignores it), and that an agent answers its requests in the order they
//! were written when the client waits for each (this client never writes two at once before the handshake ends).

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{Ask, HarnessEvent, Protocol, ToolKind};

/// The version of the protocol this client speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// A tool call, as an agent reports it (`tool_call`, `tool_call_update`, or in a permission request): its id, title,
/// kind (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`), status
/// (`pending`, `in_progress`, `completed`, `failed`), the paths it touches, and its input as the agent's own tool took
/// it. Each may be missing in an update.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolCall {
    pub id: Option<String>,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub paths: Vec<String>,
    pub input: Value,
}

impl ToolCall {
    /// A tool call as the protocol writes it.
    pub fn of(value: &Value) -> ToolCall {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let paths = value["locations"].as_array().into_iter().flatten();
        ToolCall {
            id: value["toolCallId"].as_str().map(str::to_owned),
            title: text("title"),
            kind: text("kind"),
            status: text("status"),
            paths: paths.filter_map(|l| l["path"].as_str().map(str::to_owned)).collect(),
            input: value["rawInput"].clone(),
        }
    }

    /// A text of its input, the first of `keys` it has.
    pub fn input_text(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|key| self.input[*key].as_str()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    /// The path it works on: its first location, or its input's path.
    pub fn path(&self) -> String {
        self.paths
            .first()
            .cloned()
            .or_else(|| self.input_text(&["filePath", "file_path", "path"]))
            .unwrap_or_else(|| self.title.trim().to_owned())
    }
}

/// What a tool call is in Polybius's words, by the protocol's kinds alone: what an agent that names its tools its own
/// way refines (see `Config::namer`).
pub fn kind_of(call: &ToolCall) -> ToolKind {
    let or_title = |keys: &[&str]| call.input_text(keys).unwrap_or_else(|| call.title.trim().to_owned());
    match call.kind.as_str() {
        "read" => ToolKind::Read { path: call.path() },
        "edit" => ToolKind::Edit { path: call.path() },
        "execute" => ToolKind::Shell { command: or_title(&["command", "cmd"]) },
        "search" => ToolKind::Search { pattern: or_title(&["pattern", "query"]) },
        "fetch" => match call.input_text(&["query"]) {
            Some(query) if call.input_text(&["url"]).is_none() => ToolKind::WebSearch { query },
            _ => ToolKind::Fetch { url: or_title(&["url"]) },
        },
        _ => ToolKind::Other { name: call.title.trim().to_owned() },
    }
}

/// An MCP server the session is given (`session/new`'s `mcpServers`, run by the agent over its input and output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

/// What is told the agent's id of a new session.
pub type OnSession = Box<dyn FnMut(&str) + Send>;

/// What is the harness's own, for its client.
pub struct Config {
    /// The folder the session works in, as the agent sees it (absolute).
    pub cwd: String,
    /// The session to load (by the agent's own id), or none: a new one.
    pub load: Option<String>,
    /// The MCP servers given to the session (none when the harness's own configuration names them).
    pub mcp_servers: Vec<McpServer>,
    /// The mode the session is set to once it is ready (`session/set_mode`), if the agent offers it.
    pub mode: Option<String>,
    /// Whether the session is kept between messages (each turn waits for the next message); else one turn is all.
    pub resident: bool,
    /// How the harness's tool calls read in Polybius's words (`kind_of`, refined by its own tools' names).
    pub namer: fn(&ToolCall) -> ToolKind,
    /// Whether a tool call is the agent's own, not one of its subagents' (shown as a step, never counted as its own).
    pub own: fn(&ToolCall) -> bool,
    /// Told the agent's id of a new session (to keep, so it can be loaded later).
    pub on_session: Option<OnSession>,
}

/// Where the client stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Its `initialize` is written, not answered yet.
    Initializing,
    /// Its session is being made or loaded (or its mode set).
    Opening,
    /// Its session is ready for prompts.
    Ready,
    /// The handshake failed: nothing more is written.
    Failed,
}

/// One of its requests, waiting for the agent's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Initialize,
    NewSession,
    LoadSession,
    SetMode,
    Prompt,
}

/// The turn under way: what the agent wrote since its last tool call, and whether a tool call came after its text.
#[derive(Debug, Default)]
struct Turn {
    text: String,
    after_tool: bool,
}

/// A permission request of the agent's, waiting for its answer: its JSON-RPC id, and its options (id, kind).
struct Request {
    id: Value,
    options: Vec<(String, String)>,
}

/// An ACP client, as one harness process's `Protocol`.
pub struct Client {
    config: Config,
    stage: Stage,
    next: u64,
    waiting: HashMap<u64, Waiting>,
    session: Option<String>,
    /// Messages waiting for the next turn.
    queue: Vec<String>,
    turn: Option<Turn>,
    /// Its tool calls under way, by id.
    tools: HashSet<String>,
    /// Steps of its own, for their ids.
    steps: u64,
    /// Its permission requests waiting for an answer, by the `Ask`'s id.
    requests: HashMap<String, Request>,
    /// What is to be written, and events of its own making (a turn begun as its prompt is written).
    out: Vec<u8>,
    noted: Vec<HarnessEvent>,
    /// The handshake failed, or its one turn ended: nothing more is to come of it.
    ended: bool,
}

impl Client {
    pub fn new(config: Config) -> Client {
        Client {
            config,
            stage: Stage::Initializing,
            next: 0,
            waiting: HashMap::new(),
            session: None,
            queue: Vec::new(),
            turn: None,
            tools: HashSet::new(),
            steps: 0,
            requests: HashMap::new(),
            out: Vec::new(),
            noted: Vec::new(),
            ended: false,
        }
    }

    /// The agent's id of its session, once it has one.
    #[cfg(test)]
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    fn write(&mut self, message: &Value) {
        self.out.extend_from_slice(message.to_string().as_bytes());
        self.out.push(b'\n');
    }

    fn request(&mut self, method: &str, params: Value, waiting: Waiting) {
        let id = self.next;
        self.next += 1;
        self.waiting.insert(id, waiting);
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    fn respond(&mut self, id: Value, result: Value) {
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn mcp_servers(&self) -> Value {
        let servers =
            self.config.mcp_servers.iter().map(|s| json!({ "name": s.name, "command": s.command, "args": s.args, "env": [] }));
        Value::Array(servers.collect())
    }

    /// The prompt of the messages waiting, if the session is ready and no turn runs: written, and the events of the turn
    /// it begins.
    fn prompt(&mut self) -> Vec<HarnessEvent> {
        if self.stage != Stage::Ready || self.turn.is_some() || self.queue.is_empty() || self.ended {
            return Vec::new();
        }
        let Some(session) = self.session.clone() else { return Vec::new() };
        let messages = std::mem::take(&mut self.queue);
        let blocks: Vec<Value> = messages.iter().map(|text| json!({ "type": "text", "text": text })).collect();
        self.request("session/prompt", json!({ "sessionId": session, "prompt": blocks }), Waiting::Prompt);
        self.turn = Some(Turn::default());
        std::iter::once(HarnessEvent::Began).chain(messages.iter().map(|_| HarnessEvent::Taken)).collect()
    }

    /// The handshake failed: why, as a turn's failed end (no turn began, so a session that cannot be loaded reads as one
    /// that never began).
    fn failed(&mut self, why: String) -> Vec<HarnessEvent> {
        self.stage = Stage::Failed;
        self.ended = true;
        vec![HarnessEvent::Result { text: why, is_error: true }]
    }

    /// The session is ready: its mode is set first, if asked for and offered; then the messages waiting go.
    fn opened(&mut self, result: &Value) -> Vec<HarnessEvent> {
        let offered = |mode: &str| {
            result["modes"]["availableModes"].as_array().into_iter().flatten().any(|m| m["id"].as_str() == Some(mode))
        };
        let current = result["modes"]["currentModeId"].as_str();
        if let Some(mode) = self.config.mode.clone()
            && current != Some(mode.as_str())
            && offered(&mode)
            && let Some(session) = self.session.clone()
        {
            self.request("session/set_mode", json!({ "sessionId": session, "modeId": mode }), Waiting::SetMode);
            return vec![HarnessEvent::Other];
        }
        self.stage = Stage::Ready;
        let began = self.prompt();
        if began.is_empty() { vec![HarnessEvent::Other] } else { began }
    }

    /// The answer to one of its requests.
    fn answered(&mut self, message: &Value) -> Vec<HarnessEvent> {
        let Some(waiting) = message["id"].as_u64().and_then(|id| self.waiting.remove(&id)) else {
            return vec![HarnessEvent::Other];
        };
        let error = message.get("error").map(|e| {
            let said = e["message"].as_str().unwrap_or("unknown error");
            match e["data"].as_str().or_else(|| e["data"]["message"].as_str()) {
                Some(more) if !more.is_empty() && more != said => format!("{said} ({more})"),
                _ => said.to_owned(),
            }
        });
        let result = &message["result"];
        match (waiting, error) {
            (Waiting::Initialize, Some(e)) => self.failed(format!("it could not start ({e})")),
            (Waiting::Initialize, None) => {
                // (An agent that speaks another version says the one it speaks: this client speaks the first.)
                if result["protocolVersion"].as_u64().is_some_and(|v| v != PROTOCOL_VERSION) {
                    let theirs = result["protocolVersion"].clone();
                    return self.failed(format!("it speaks version {theirs} of the Agent Client Protocol, not 1"));
                }
                let cwd = self.config.cwd.clone();
                let servers = self.mcp_servers();
                self.stage = Stage::Opening;
                match self.config.load.clone() {
                    Some(id) if result["agentCapabilities"]["loadSession"] == true => {
                        self.session = Some(id.clone());
                        let params = json!({ "sessionId": id, "cwd": cwd, "mcpServers": servers });
                        self.request("session/load", params, Waiting::LoadSession);
                        vec![HarnessEvent::Other]
                    }
                    Some(_) => self.failed("it cannot load a session it kept".into()),
                    None => {
                        self.request("session/new", json!({ "cwd": cwd, "mcpServers": servers }), Waiting::NewSession);
                        vec![HarnessEvent::Other]
                    }
                }
            }
            (Waiting::NewSession, Some(e)) => self.failed(format!("its session could not be made ({e})")),
            (Waiting::LoadSession, Some(e)) => self.failed(format!("its session could not be loaded ({e})")),
            (Waiting::NewSession, None) => {
                let Some(id) = result["sessionId"].as_str().map(str::to_owned) else {
                    return self.failed("it made a session without an id".into());
                };
                if let Some(told) = self.config.on_session.as_mut() {
                    told(&id);
                }
                self.session = Some(id);
                self.opened(result)
            }
            (Waiting::LoadSession, None) => self.opened(result),
            // (A mode it would not set: the session goes on in its own.)
            (Waiting::SetMode, _) => {
                self.stage = Stage::Ready;
                let began = self.prompt();
                if began.is_empty() { vec![HarnessEvent::Other] } else { began }
            }
            (Waiting::Prompt, error) => {
                let turn = self.turn.take().unwrap_or_default();
                self.tools.clear();
                let (text, is_error) = match error {
                    Some(e) => (e, true),
                    None => match result["stopReason"].as_str() {
                        Some("cancelled") => ("The turn was cancelled.".to_owned(), true),
                        Some("refusal") => (non_empty(turn.text, "The model refused to go on."), true),
                        _ => (turn.text, false),
                    },
                };
                let mut events = vec![HarnessEvent::Result { text, is_error }];
                if self.config.resident {
                    events.extend(self.prompt());
                } else {
                    self.ended = true;
                }
                events
            }
        }
    }

    /// A notification of the agent's: its session's updates, read while a turn runs.
    fn notified(&mut self, message: &Value) -> Vec<HarnessEvent> {
        if message["method"] != "session/update" {
            return vec![HarnessEvent::Other];
        }
        let params = &message["params"];
        let ours = self.session.as_deref().is_some_and(|s| params["sessionId"].as_str().is_none_or(|id| id == s));
        let Some(turn) = self.turn.as_mut().filter(|_| ours) else { return vec![HarnessEvent::Other] };
        let update = &params["update"];
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                if let Some(text) = update["content"]["text"].as_str().filter(|_| update["content"]["type"] == "text") {
                    // (Its answer is what it wrote last: text before a tool call was said on the way.)
                    if turn.after_tool {
                        turn.text.clear();
                        turn.after_tool = false;
                    }
                    turn.text.push_str(text);
                }
                vec![HarnessEvent::Other]
            }
            "agent_thought_chunk" => vec![HarnessEvent::Thinking],
            "tool_call" => {
                let call = ToolCall::of(update);
                let kind = (self.config.namer)(&call);
                let id = call.id.clone();
                // (A subagent's is shown, and nothing more: only the agent's own are waited for.)
                if !(self.config.own)(&call) {
                    return vec![HarnessEvent::Tool { id, kind, own: false }];
                }
                turn.after_tool = true;
                let mut events = vec![HarnessEvent::Tool { id: id.clone(), kind, own: true }];
                match (&id, call.status.as_str()) {
                    (Some(_), "completed" | "failed") => events.push(HarnessEvent::ToolDone { id }),
                    (Some(id), _) => {
                        self.tools.insert(id.clone());
                    }
                    (None, _) => {}
                }
                events
            }
            "usage_update" => {
                let context = update["used"].as_u64().map(|context| HarnessEvent::Usage { context });
                let window = update["size"].as_u64().filter(|n| *n > 0).map(|tokens| HarnessEvent::Window { tokens });
                let said: Vec<HarnessEvent> = context.into_iter().chain(window).collect();
                if said.is_empty() { vec![HarnessEvent::Other] } else { said }
            }
            "tool_call_update" => {
                let call = ToolCall::of(update);
                match call.id {
                    Some(id) if matches!(call.status.as_str(), "completed" | "failed") && self.tools.remove(&id) => {
                        vec![HarnessEvent::ToolDone { id: Some(id) }]
                    }
                    _ => vec![HarnessEvent::Other],
                }
            }
            "plan" => {
                let entries = update["entries"].as_array().into_iter().flatten();
                let doing = entries
                    .clone()
                    .find(|e| e["status"] == "in_progress")
                    .and_then(|e| e["content"].as_str())
                    .map(|s| s.trim().to_owned());
                self.steps += 1;
                let id = Some(format!("plan-{}", self.steps));
                vec![
                    HarnessEvent::Tool { id: id.clone(), kind: ToolKind::Plan { doing }, own: true },
                    HarnessEvent::ToolDone { id },
                ]
            }
            _ => vec![HarnessEvent::Other],
        }
    }

    /// A request of the agent's: a permission request is asked; any other is answered "no such method".
    fn requested(&mut self, message: &Value) -> Vec<HarnessEvent> {
        let id = message["id"].clone();
        if message["method"] != "session/request_permission" {
            let error = json!({ "code": -32601, "message": "Method not found" });
            self.write(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
            return vec![HarnessEvent::Other];
        }
        let params = &message["params"];
        let call = ToolCall::of(&params["toolCall"]);
        let options = params["options"].as_array().into_iter().flatten();
        let options = options
            .filter_map(|o| Some((o["optionId"].as_str()?.to_owned(), o["kind"].as_str().unwrap_or_default().to_owned())))
            .collect();
        let key = id.to_string();
        self.requests.insert(key.clone(), Request { id, options });
        let kind = (self.config.namer)(&call);
        let (tool, input) = in_approval_terms(&kind, &call);
        vec![HarnessEvent::Ask(Ask { id: key, call: call.id, kind, tool, input })]
    }
}

fn non_empty(text: String, otherwise: &str) -> String {
    if text.trim().is_empty() { otherwise.to_owned() } else { text }
}

/// A tool call asked about, as the approvals read one (a tool's name and input in Claude Code's terms, which its cards
/// put in words: `Bash` and its `command`, `Edit` and its `file_path`…), so a card reads the same whatever the harness.
pub fn in_approval_terms(kind: &ToolKind, call: &ToolCall) -> (String, Value) {
    let (tool, input) = match kind {
        ToolKind::Read { path } => ("Read", json!({ "file_path": path })),
        ToolKind::Edit { path } => ("Edit", json!({ "file_path": path })),
        ToolKind::Write { path } => ("Write", json!({ "file_path": path })),
        ToolKind::Shell { command } => ("Bash", json!({ "command": command })),
        ToolKind::Search { pattern } => ("Grep", json!({ "pattern": pattern })),
        ToolKind::Find { pattern } => ("Glob", json!({ "pattern": pattern })),
        ToolKind::Fetch { url } => ("WebFetch", json!({ "url": url })),
        ToolKind::WebSearch { query } => ("WebSearch", json!({ "query": query })),
        ToolKind::Subagent { description } => ("Task", json!({ "description": description })),
        ToolKind::Mcp { server, tool } => return (format!("mcp__{server}__{tool}"), call.input.clone()),
        _ if call.kind == "switch_mode" => ("ExitPlanMode", json!({ "plan": call.input_text(&["plan"]).unwrap_or_default() })),
        ToolKind::Other { name } if !name.is_empty() => return (name.clone(), call.input.clone()),
        _ => return (call.title.trim().to_owned(), call.input.clone()),
    };
    (tool.to_owned(), input)
}

impl Protocol for Client {
    fn input(&mut self, text: &str) -> Vec<u8> {
        self.queue.push(text.to_owned());
        let began = self.prompt();
        self.noted.extend(began);
        std::mem::take(&mut self.out)
    }

    fn read(&mut self, line: &str) -> Vec<HarnessEvent> {
        // (Anything that is not a JSON-RPC message, a log line say, is not part of the protocol.)
        let Ok(message) = serde_json::from_str::<Value>(line) else { return Vec::new() };
        if message["jsonrpc"] != "2.0" {
            return Vec::new();
        }
        match (message.get("method").is_some(), message.get("id").is_some_and(|id| !id.is_null())) {
            (true, true) => self.requested(&message),
            (true, false) => self.notified(&message),
            (false, true) => self.answered(&message),
            (false, false) => vec![HarnessEvent::Other],
        }
    }

    fn opening(&mut self) -> Vec<u8> {
        // (`clientInfo` is newer than the protocol's first version: an agent that does not know it ignores it.)
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
            "clientInfo": { "name": "polybius", "title": "Polybius", "version": env!("CARGO_PKG_VERSION") },
        });
        self.request("initialize", params, Waiting::Initialize);
        std::mem::take(&mut self.out)
    }

    fn outgoing(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn noted(&mut self) -> Vec<HarnessEvent> {
        std::mem::take(&mut self.noted)
    }

    fn answer(&mut self, ask: &str, allowed: bool) -> Vec<u8> {
        let Some(request) = self.requests.remove(ask) else { return Vec::new() };
        let wanted: [&str; 2] = if allowed { ["allow_once", "allow_always"] } else { ["reject_once", "reject_always"] };
        // (Allowed once, never always: each time is asked again. An agent with no such option is told it was cancelled.)
        let chosen = wanted.iter().find_map(|kind| request.options.iter().find(|(_, k)| k == kind)).map(|(id, _)| id.clone());
        let outcome = match chosen {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        self.respond(request.id, json!({ "outcome": outcome }));
        std::mem::take(&mut self.out)
    }

    fn cancel(&mut self) -> Vec<u8> {
        if let (Some(_), Some(session)) = (&self.turn, self.session.clone()) {
            self.write(&json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session } }));
            for (_, request) in std::mem::take(&mut self.requests) {
                self.respond(request.id, json!({ "outcome": { "outcome": "cancelled" } }));
            }
        }
        std::mem::take(&mut self.out)
    }

    fn duplex(&self) -> bool {
        true
    }

    fn ended(&self) -> bool {
        self.ended
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn config(load: Option<&str>, resident: bool) -> Config {
        Config {
            cwd: "/workspace".into(),
            load: load.map(str::to_owned),
            mcp_servers: vec![McpServer { name: "tools".into(), command: "/opt/tools".into(), args: vec!["serve".into()] }],
            mode: None,
            resident,
            namer: kind_of,
            own: |call| call.id.as_deref().is_none_or(|id| !id.starts_with("child:")),
            on_session: None,
        }
    }

    /// The messages written, each parsed.
    pub(crate) fn written(bytes: &[u8]) -> Vec<Value> {
        let text = std::str::from_utf8(bytes).unwrap();
        assert!(text.is_empty() || text.ends_with('\n'), "{text}");
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn line(value: Value) -> String {
        value.to_string()
    }

    fn update(update: Value) -> String {
        line(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s1", "update": update } }))
    }

    /// A client through its handshake, its new session `s1` ready.
    fn ready(resident: bool) -> Client {
        let mut client = Client::new(config(None, resident));
        client.opening();
        client.read(&line(json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1, "agentCapabilities": {} } })));
        client.outgoing();
        client.read(&line(json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } })));
        client.outgoing();
        client
    }

    #[test]
    fn the_handshake_then_a_new_session_then_the_messages_waiting() {
        let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut config = config(None, true);
        config.on_session = Some(Box::new({
            let told = told.clone();
            move |id| told.lock().unwrap().push(id.to_owned())
        }));
        let mut client = Client::new(config);
        let opening = written(&client.opening());
        assert_eq!(opening.len(), 1);
        assert_eq!(opening[0]["method"], "initialize");
        assert_eq!(opening[0]["params"]["protocolVersion"], 1);
        assert_eq!(opening[0]["params"]["clientCapabilities"]["terminal"], false);
        // A message before the session is ready waits.
        assert!(client.input("Hello").is_empty());
        assert!(client.noted().is_empty());
        let events = client.read(&line(
            json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } } }),
        ));
        assert_eq!(events, vec![HarnessEvent::Other]);
        let new = written(&client.outgoing());
        assert_eq!(new[0]["method"], "session/new");
        assert_eq!(new[0]["params"]["cwd"], "/workspace");
        assert_eq!(
            new[0]["params"]["mcpServers"][0],
            json!({ "name": "tools", "command": "/opt/tools", "args": ["serve"], "env": [] })
        );
        // The session made, its id is told, and the message goes as a turn of its own.
        let events = client.read(&line(json!({ "jsonrpc": "2.0", "id": new[0]["id"], "result": { "sessionId": "s1" } })));
        assert_eq!(events, vec![HarnessEvent::Began, HarnessEvent::Taken]);
        assert_eq!(*told.lock().unwrap(), vec!["s1".to_owned()]);
        assert_eq!(client.session(), Some("s1"));
        let prompt = written(&client.outgoing());
        assert_eq!(prompt[0]["method"], "session/prompt");
        assert_eq!(prompt[0]["params"], json!({ "sessionId": "s1", "prompt": [{ "type": "text", "text": "Hello" }] }));
        assert!(!client.ended());
    }

    #[test]
    fn a_kept_session_is_loaded_and_its_history_is_not_new_work() {
        let mut client = Client::new(config(Some("kept"), true));
        client.opening();
        client.input("Again");
        client.read(&line(
            json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } } }),
        ));
        let load = written(&client.outgoing());
        assert_eq!(load[0]["method"], "session/load");
        assert_eq!(load[0]["params"]["sessionId"], "kept");
        // Its history comes back first: nothing of it is a step.
        let replay = line(json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "kept",
            "update": { "sessionUpdate": "tool_call", "toolCallId": "old", "title": "bash", "kind": "execute" } } }));
        assert_eq!(client.read(&replay), vec![HarnessEvent::Other]);
        let events = client.read(&line(json!({ "jsonrpc": "2.0", "id": 1, "result": null })));
        assert_eq!(events, vec![HarnessEvent::Began, HarnessEvent::Taken]);
        assert_eq!(written(&client.outgoing())[0]["params"]["sessionId"], "kept");
    }

    #[test]
    fn a_session_that_cannot_be_loaded_never_begins() {
        // The agent cannot load sessions at all.
        let mut client = Client::new(config(Some("kept"), false));
        client.opening();
        let events = client
            .read(&line(json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1, "agentCapabilities": {} } })));
        assert!(matches!(&events[..], [HarnessEvent::Result { is_error: true, .. }]), "{events:?}");
        assert!(client.ended() && client.outgoing().is_empty());
        // The agent cannot find it.
        let mut client = Client::new(config(Some("gone"), false));
        client.opening();
        client.read(&line(
            json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } } }),
        ));
        client.outgoing();
        let events = client
            .read(&line(json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32002, "message": "Resource not found" } })));
        assert_eq!(
            events,
            vec![HarnessEvent::Result { text: "its session could not be loaded (Resource not found)".into(), is_error: true }]
        );
        // Another version of the protocol.
        let mut client = Client::new(config(None, false));
        client.opening();
        let events = client.read(&line(json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 2 } })));
        assert!(matches!(&events[..], [HarnessEvent::Result { is_error: true, text }] if text.contains("version 2")));
    }

    #[test]
    fn a_turn_streams_its_updates_and_ends_with_its_last_message() {
        let mut client = ready(true);
        let prompt = written(&client.input("Fix it"));
        assert_eq!(client.noted(), vec![HarnessEvent::Began, HarnessEvent::Taken]);
        let id = prompt[0]["id"].clone();
        let text =
            |t: &str| update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": t } }));
        assert_eq!(client.read(&text("Looking.")), vec![HarnessEvent::Other]);
        assert_eq!(
            client
                .read(&update(json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "hm" } }))),
            vec![HarnessEvent::Thinking]
        );
        let call =
            update(json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Run the tests", "kind": "execute",
            "status": "pending", "rawInput": { "command": "cargo test" } }));
        assert_eq!(
            client.read(&call),
            vec![HarnessEvent::Tool {
                id: Some("t1".into()),
                kind: ToolKind::Shell { command: "cargo test".into() },
                own: true
            }]
        );
        let progress = update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress" }));
        assert_eq!(client.read(&progress), vec![HarnessEvent::Other]);
        let done = update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed" }));
        assert_eq!(client.read(&done), vec![HarnessEvent::ToolDone { id: Some("t1".into()) }]);
        // (Once only.)
        assert_eq!(client.read(&done), vec![HarnessEvent::Other]);
        // A plan is a step begun and ended at once.
        let plan = update(json!({ "sessionUpdate": "plan", "entries": [
            { "content": "Read", "priority": "high", "status": "completed" },
            { "content": "Fix the test", "priority": "high", "status": "in_progress" } ] }));
        let events = client.read(&plan);
        assert!(
            matches!(&events[..], [HarnessEvent::Tool { kind: ToolKind::Plan { doing: Some(d) }, own: true, .. }, HarnessEvent::ToolDone { .. }] if d == "Fix the test"),
            "{events:?}"
        );
        // A subagent's tool call is shown, never counted as its own; its end is nothing.
        let theirs = update(json!({ "sessionUpdate": "tool_call", "toolCallId": "child:c1", "title": "grep", "kind": "search",
            "rawInput": { "pattern": "todo" } }));
        assert_eq!(
            client.read(&theirs),
            vec![HarnessEvent::Tool {
                id: Some("child:c1".into()),
                kind: ToolKind::Search { pattern: "todo".into() },
                own: false
            }]
        );
        let ended = update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "child:c1", "status": "completed" }));
        assert_eq!(client.read(&ended), vec![HarnessEvent::Other]);
        // Its usage: the context it holds, and its model's window.
        let usage = update(
            json!({ "sessionUpdate": "usage_update", "used": 1540, "size": 200000, "cost": { "amount": 0.01, "currency": "USD" } }),
        );
        assert_eq!(client.read(&usage), vec![HarnessEvent::Usage { context: 1540 }, HarnessEvent::Window { tokens: 200_000 }]);
        client.read(&text("Fixed, "));
        client.read(&text("and tested."));
        // A message during the turn waits for the next.
        assert!(client.input("And the docs?").is_empty());
        assert!(client.noted().is_empty());
        let events = client.read(&line(json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } })));
        assert_eq!(
            events,
            vec![
                HarnessEvent::Result { text: "Fixed, and tested.".into(), is_error: false },
                HarnessEvent::Began,
                HarnessEvent::Taken
            ]
        );
        let next = written(&client.outgoing());
        assert_eq!(next[0]["params"]["prompt"][0]["text"], "And the docs?");
        // Cancelled, the turn failed.
        let events =
            client.read(&line(json!({ "jsonrpc": "2.0", "id": next[0]["id"], "result": { "stopReason": "cancelled" } })));
        assert!(matches!(&events[..], [HarnessEvent::Result { is_error: true, .. }]));
        assert!(!client.ended(), "a resident session goes on");
    }

    #[test]
    fn a_run_once_ends_with_its_turn() {
        let mut client = ready(false);
        let prompt = written(&client.input("Once"));
        let events = client.read(&line(json!({ "jsonrpc": "2.0", "id": prompt[0]["id"], "error": { "code": -32603, "message": "Internal error", "data": "model unreachable" } })));
        assert_eq!(events, vec![HarnessEvent::Result { text: "Internal error (model unreachable)".into(), is_error: true }]);
        assert!(client.ended());
    }

    #[test]
    fn permission_requests_are_asked_and_answered_with_the_agents_options() {
        let mut client = ready(true);
        client.input("Clean up");
        let ask = line(json!({ "jsonrpc": "2.0", "id": "p-7", "method": "session/request_permission", "params": {
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t2", "title": "rm -rf build", "kind": "execute", "rawInput": { "command": "rm -rf build" } },
            "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "always", "name": "Always", "kind": "allow_always" },
                { "optionId": "no", "name": "Reject", "kind": "reject_once" } ] } }));
        let events = client.read(&ask);
        let [HarnessEvent::Ask(asked)] = &events[..] else { panic!("{events:?}") };
        assert_eq!(asked.id, "\"p-7\"");
        assert_eq!(asked.call.as_deref(), Some("t2"));
        assert_eq!((asked.tool.as_str(), &asked.input), ("Bash", &json!({ "command": "rm -rf build" })));
        let answer = written(&client.answer(&asked.id, true));
        assert_eq!(
            answer[0],
            json!({ "jsonrpc": "2.0", "id": "p-7", "result": { "outcome": { "outcome": "selected", "optionId": "yes" } } })
        );
        // Once only.
        assert!(client.answer(&asked.id, false).is_empty());
        let events = client.read(&ask.replace("p-7", "p-8"));
        let [HarnessEvent::Ask(asked)] = &events[..] else { panic!() };
        assert_eq!(written(&client.answer(&asked.id, false))[0]["result"]["outcome"]["optionId"], "no");
        // A request it is not offered is answered "no such method".
        client.read(&line(
            json!({ "jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": { "path": "/etc/passwd" } }),
        ));
        let refused = written(&client.outgoing());
        assert_eq!(refused[0]["error"]["code"], -32601);
        // Cancelled: the turn is told, and what still waits is answered so.
        let events = client.read(&ask.replace("p-7", "p-9"));
        assert!(matches!(&events[..], [HarnessEvent::Ask(_)]));
        let cancel = written(&client.cancel());
        assert_eq!(cancel[0], json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "s1" } }));
        assert_eq!(cancel[1]["id"], "p-9");
        assert_eq!(cancel[1]["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn a_mode_is_set_before_the_first_prompt_when_offered() {
        let mut config = config(None, true);
        config.mode = Some("plan".into());
        let mut client = Client::new(config);
        client.opening();
        client.input("Plan it");
        client.read(&line(json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 1 } })));
        client.outgoing();
        let modes = json!({ "currentModeId": "build", "availableModes": [{ "id": "build", "name": "Build" }, { "id": "plan", "name": "Plan" }] });
        assert_eq!(
            client.read(&line(json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1", "modes": modes } }))),
            vec![HarnessEvent::Other]
        );
        let set = written(&client.outgoing());
        assert_eq!(set[0]["method"], "session/set_mode");
        assert_eq!(set[0]["params"]["modeId"], "plan");
        assert_eq!(
            client.read(&line(json!({ "jsonrpc": "2.0", "id": 2, "result": {} }))),
            vec![HarnessEvent::Began, HarnessEvent::Taken]
        );
        assert_eq!(written(&client.outgoing())[0]["method"], "session/prompt");
    }

    #[test]
    fn tool_calls_by_the_protocols_kinds() {
        let call = |kind: &str, input: Value| ToolCall { kind: kind.into(), title: "t".into(), input, ..ToolCall::default() };
        assert_eq!(kind_of(&call("read", json!({ "filePath": "/a" }))), ToolKind::Read { path: "/a".into() });
        let with_location = ToolCall { kind: "edit".into(), paths: vec!["/b".into()], ..ToolCall::default() };
        assert_eq!(kind_of(&with_location), ToolKind::Edit { path: "/b".into() });
        assert_eq!(kind_of(&call("search", json!({ "pattern": "fn main" }))), ToolKind::Search { pattern: "fn main".into() });
        assert_eq!(kind_of(&call("fetch", json!({ "url": "https://x" }))), ToolKind::Fetch { url: "https://x".into() });
        assert_eq!(kind_of(&call("fetch", json!({ "query": "acp" }))), ToolKind::WebSearch { query: "acp".into() });
        assert_eq!(kind_of(&call("think", Value::Null)), ToolKind::Other { name: "t".into() });
        let mcp = ToolKind::Mcp { server: "polybius-workspace".into(), tool: "post".into() };
        assert_eq!(
            in_approval_terms(&mcp, &call("other", json!({ "to": "bo" }))),
            ("mcp__polybius-workspace__post".into(), json!({ "to": "bo" }))
        );
        let switch = call("switch_mode", json!({ "plan": "1. Do it" }));
        assert_eq!(in_approval_terms(&kind_of(&switch), &switch), ("ExitPlanMode".into(), json!({ "plan": "1. Do it" })));
    }
}
