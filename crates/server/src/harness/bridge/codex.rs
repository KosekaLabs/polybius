//! Codex's side of the bridge: `codex app-server`, OpenAI's JSON-RPC (one message a line, without the `"jsonrpc"`
//! field). The bridge says `initialize` (then `initialized`), starts the session's thread (`thread/start`, unrestricted:
//! no approvals, no sandbox of its own, Polybius's words as its developer instructions) or carries it on
//! (`thread/resume`, by the id it kept), then gives each message as a turn (`turn/start`), or into the turn under way
//! (`turn/steer`). What Codex says as it works (`item/started`, `item/completed`, `thread/tokenUsage/updated`,
//! `turn/completed`, `error`) is written as Claude Code's stream-json.

use serde_json::{Value, json};

use super::{
    Config,
    run::{Flow, Open, Out, Peer, Side, error_of, requests_after_compaction, response_id},
};

/// Where the session is.
#[derive(Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for `initialize`'s answer.
    Starting,
    /// Waiting for the thread.
    Thread,
    /// The thread is there.
    Ready,
}

/// Its turn.
#[derive(Debug, PartialEq, Eq)]
enum Turn {
    Idle,
    /// `turn/start` sent, its answer not yet come.
    Starting,
    /// Under way, by its id.
    Active(String),
}

/// What a request of the bridge's was.
enum Asked {
    Initialize,
    Thread { resuming: bool },
    /// A turn started with these messages (and a note of the bridge's, not a message).
    Start(Vec<String>),
    /// These messages steered the turn under way.
    Steer(Vec<String>),
    /// Anything else, answered or not.
    Other,
}

/// Codex's side.
pub struct Codex {
    config: Config,
    phase: Phase,
    thread: Option<String>,
    turn: Turn,
    /// Messages waiting for the thread, or for the turn they are to start or steer.
    queued: Vec<String>,
    /// What the bridge has to tell it, not a message of Polybius's: the requests open, after a compaction.
    note: Option<String>,
    asked: std::collections::HashMap<u64, Asked>,
    open: Open,
    /// The turn's latest words, and the error it met.
    text: String,
    error: Option<String>,
    /// The context it held at its latest request, and its model's window.
    context: u64,
    window: Option<u64>,
    /// How many requests to its model it has reported (each a message of its own for `usage`).
    requests: u64,
    /// The call that spawned each subagent's thread, and the subagents under way, by thread.
    spawned: std::collections::HashMap<String, String>,
    subagents: std::collections::HashSet<String>,
    /// Its turns that ended, and its totals as last told.
    done: std::collections::HashSet<String>,
    totals: Option<[u64; 5]>,
}

impl Codex {
    pub fn new(config: Config) -> Codex {
        Codex {
            config,
            phase: Phase::Starting,
            thread: None,
            turn: Turn::Idle,
            queued: Vec::new(),
            note: None,
            asked: std::collections::HashMap::new(),
            open: Open::default(),
            text: String::new(),
            error: None,
            context: 0,
            window: None,
            requests: 0,
            spawned: std::collections::HashMap::new(),
            subagents: std::collections::HashSet::new(),
            done: std::collections::HashSet::new(),
            totals: None,
        }
    }

    /// Its effort's name for the effort chosen (Codex says `xhigh` for the most).
    fn effort(&self) -> Option<String> {
        self.config.effort.as_deref().map(|e| if e == "max" { "xhigh" } else { e }.to_owned())
    }

    /// What it is told once for its thread: unrestricted, in the folder the bridge runs in, with Polybius's words.
    fn thread_params(&self) -> Value {
        let mut params = json!({
            "approvalPolicy": "never",
            "sandbox": "danger-full-access",
            "developerInstructions": self.config.instructions(),
        });
        if let Ok(folder) = std::env::current_dir() {
            params["cwd"] = json!(folder);
        }
        if let Some(model) = &self.config.model {
            params["model"] = json!(model);
        }
        params
    }

    /// Text items for its input.
    fn input(texts: &[String]) -> Value {
        Value::Array(texts.iter().map(|text| json!({ "type": "text", "text": text, "text_elements": [] })).collect())
    }

    /// Starts a turn with `texts` (and the bridge's note, first).
    fn start_turn(&mut self, texts: Vec<String>, peer: &mut Peer) {
        let Some(thread) = self.thread.clone() else { return };
        let mut given: Vec<String> = self.note.take().into_iter().collect();
        given.extend(texts.iter().cloned());
        let mut params = json!({ "threadId": thread, "input": Self::input(&given) });
        if let Some(effort) = self.effort() {
            params["effort"] = json!(effort);
        }
        let id = peer.request("turn/start", params);
        self.asked.insert(id, Asked::Start(texts));
        self.turn = Turn::Starting;
        self.text.clear();
        self.error = None;
    }

    /// Steers the turn under way with `texts`.
    fn steer(&mut self, texts: Vec<String>, peer: &mut Peer) {
        let (Some(thread), Turn::Active(turn)) = (self.thread.clone(), &self.turn) else { return };
        let params = json!({ "threadId": thread, "expectedTurnId": turn, "input": Self::input(&texts) });
        let id = peer.request("turn/steer", params);
        self.asked.insert(id, Asked::Steer(texts));
    }

    /// What it answered to a request of the bridge's.
    fn answered(&mut self, id: u64, line: &Value, peer: &mut Peer, out: &mut Out) -> Flow {
        let Some(asked) = self.asked.remove(&id) else { return Flow::Go };
        let error = error_of(line);
        match asked {
            Asked::Initialize => {
                if let Some(error) = error {
                    out.result("", Some(&format!("Codex did not start ({error})")), None, 0);
                    return Flow::End(1);
                }
                peer.notify("initialized", None);
                let resuming = self.config.resuming;
                let mut params = self.thread_params();
                let method = if resuming {
                    let Some(kept) = self.config.kept_id() else {
                        out.lost(&self.config.session);
                        return Flow::End(1);
                    };
                    params["threadId"] = json!(kept);
                    "thread/resume"
                } else {
                    "thread/start"
                };
                let id = peer.request(method, params);
                self.asked.insert(id, Asked::Thread { resuming });
                self.phase = Phase::Thread;
            }
            Asked::Thread { resuming } => {
                let thread = line["result"]["thread"]["id"].as_str().map(str::to_owned);
                let Some(thread) = thread.filter(|_| error.is_none()) else {
                    if resuming {
                        out.lost(&self.config.session);
                    } else {
                        let why = error.unwrap_or_else(|| "no thread".into());
                        out.result("", Some(&format!("Codex could not start the session ({why})")), None, 0);
                    }
                    return Flow::End(1);
                };
                self.config.keep_id(&thread);
                self.thread = Some(thread);
                self.phase = Phase::Ready;
                if !self.queued.is_empty() {
                    let queued = std::mem::take(&mut self.queued);
                    self.start_turn(queued, peer);
                }
            }
            Asked::Start(texts) => {
                let turn = line["result"]["turn"]["id"].as_str().map(str::to_owned);
                match (turn, error) {
                    // (One that ended before this answer was said ended then, its messages taken.)
                    (Some(turn), None) if self.done.contains(&turn) => {}
                    (Some(turn), None) => {
                        if self.turn != Turn::Active(turn.clone()) {
                            out.began();
                        }
                        for text in &texts {
                            out.taken(text);
                        }
                        self.turn = Turn::Active(turn);
                        if !self.queued.is_empty() {
                            let queued = std::mem::take(&mut self.queued);
                            self.steer(queued, peer);
                        }
                    }
                    (_, error) => {
                        // (Its messages were not taken: the turn failed before it began.)
                        self.turn = Turn::Idle;
                        out.began();
                        for text in &texts {
                            out.taken(text);
                        }
                        let why = error.unwrap_or_else(|| "it gave no turn".into());
                        out.result("", Some(&format!("Codex could not start a turn ({why})")), self.window, self.context);
                        if !self.queued.is_empty() {
                            let queued = std::mem::take(&mut self.queued);
                            self.start_turn(queued, peer);
                        }
                    }
                }
            }
            Asked::Steer(texts) => {
                if error.is_none() {
                    for text in &texts {
                        out.taken(text);
                    }
                } else {
                    // (The turn ended meanwhile: they start the next one.)
                    self.queued.extend(texts);
                    if self.turn == Turn::Idle {
                        let queued = std::mem::take(&mut self.queued);
                        self.start_turn(queued, peer);
                    }
                }
            }
            Asked::Other => {}
        }
        Flow::Go
    }

    /// One of its notifications.
    fn notified(&mut self, method: &str, params: &Value, peer: &mut Peer, out: &mut Out) {
        // (Its subagents' threads are streamed too: only the session's own thread is the session's.)
        if let (Some(thread), Some(own)) = (params["threadId"].as_str(), self.thread.as_deref())
            && thread != own
        {
            out.alive();
            return;
        }
        match method {
            "item/started" => self.item(&params["item"], false, peer, out),
            "item/completed" => self.item(&params["item"], true, peer, out),
            "thread/tokenUsage/updated" => self.usage(params, out),
            "error" => {
                if params["willRetry"] != true {
                    let said = params["error"]["message"].as_str().unwrap_or("Codex met an error").to_owned();
                    self.error = Some(said);
                } else {
                    out.alive();
                }
            }
            "turn/started" => {
                // (A turn it began by itself, or before its `turn/start` was answered.)
                let Some(id) = params["turn"]["id"].as_str() else { return };
                if matches!(self.turn, Turn::Idle | Turn::Starting) && !self.done.contains(id) {
                    out.began();
                    // (Its messages are taken now: its `turn/start`'s answer finds them said.)
                    if self.turn == Turn::Starting {
                        for text in self.take_starting() {
                            out.taken(&text);
                        }
                    } else {
                        self.text.clear();
                        self.error = None;
                    }
                    self.turn = Turn::Active(id.to_owned());
                }
            }
            "turn/completed" => {
                let turn = &params["turn"];
                let id = turn["id"].as_str().unwrap_or_default().to_owned();
                match &self.turn {
                    Turn::Active(active) if *active == id => {}
                    // (It ended before its `turn/start` was answered: its messages were taken, and the turn began.)
                    Turn::Starting => {
                        out.began();
                        for text in self.take_starting() {
                            out.taken(&text);
                        }
                    }
                    _ => {
                        out.alive();
                        return;
                    }
                }
                self.done.insert(id);
                let error = (turn["status"] == "failed").then(|| {
                    turn["error"]["message"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| self.error.clone())
                        .unwrap_or_else(|| "the turn failed".into())
                });
                self.open.end_all(out);
                out.result(&self.text, error.as_deref(), self.window, self.context);
                self.turn = Turn::Idle;
                self.text.clear();
                self.error = None;
                if !self.queued.is_empty() {
                    let queued = std::mem::take(&mut self.queued);
                    self.start_turn(queued, peer);
                }
            }
            _ => out.alive(),
        }
    }

    /// The messages of the `turn/start` not answered yet, taken (said once).
    fn take_starting(&mut self) -> Vec<String> {
        self.asked
            .values_mut()
            .find_map(|asked| match asked {
                Asked::Start(texts) => Some(std::mem::take(texts)),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// What its requests took so far, and the context it holds: each request's spending from how its totals grew (it
    /// may tell the same totals more than once), the first totals of a thread carried on taken as they were.
    fn usage(&mut self, params: &Value, out: &mut Out) {
        let usage = &params["tokenUsage"];
        let read = |breakdown: &Value| {
            let count = |key: &str| breakdown[key].as_u64().unwrap_or(0);
            [count("inputTokens"), count("cachedInputTokens"), count("cacheWriteInputTokens"), count("outputTokens"), count("totalTokens")]
        };
        let total = read(&usage["total"]);
        let before = self.totals.replace(total);
        let before = match before {
            Some(before) => Some(before),
            None if self.config.resuming => None,
            None => Some([0; 5]),
        };
        if let Some(before) = before
            && total[4] > before[4]
        {
            let grew = |i: usize| total[i].saturating_sub(before[i]);
            let (input, cached) = (grew(0), grew(1));
            self.requests += 1;
            let message = format!("codex-{}-{}", params["turnId"].as_str().unwrap_or_default(), self.requests);
            out.spent(&message, input.saturating_sub(cached), cached, grew(2), grew(3));
        }
        self.context = read(&usage["last"])[0];
        self.window = usage["modelContextWindow"].as_u64().filter(|w| *w > 0).or(self.window);
        out.context(self.context, self.window);
    }

    /// One of its items began or ended.
    fn item(&mut self, item: &Value, done: bool, peer: &mut Peer, out: &mut Out) {
        let id = item["id"].as_str().unwrap_or_default().to_owned();
        let failed = matches!(item["status"].as_str(), Some("failed" | "declined"));
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" => {
                if done {
                    self.text = item["text"].as_str().unwrap_or_default().to_owned();
                }
                out.alive();
            }
            "contextCompaction" => {
                if done {
                    out.compacted("auto", self.context);
                    // (As Claude Code's hook does: the requests open, given back to the compacted session.)
                    let note = requests_after_compaction(&self.config);
                    if matches!(self.turn, Turn::Active(_)) {
                        self.steer_note(note, peer);
                    } else {
                        self.note = Some(note);
                    }
                } else {
                    out.compacting();
                }
            }
            // Its subagents: each spawned by a tool call of its, then started, interacted with, and ended.
            "subAgentActivity" => {
                let thread = item["agentThreadId"].as_str().unwrap_or_default().to_owned();
                let spawned = self.spawned.get(&thread).cloned().unwrap_or_else(|| thread.clone());
                match item["kind"].as_str() {
                    Some("started") => {
                        if self.subagents.insert(thread.clone()) {
                            out.subagent_started(&spawned, &thread);
                        }
                    }
                    Some(kind @ ("completed" | "interrupted")) if self.subagents.remove(&thread) => {
                        out.subagent_ended(&spawned, &thread, kind == "completed");
                    }
                    _ => out.alive(),
                }
            }
            kind => {
                // (The thread a subagent's spawning call started, to name that call as the subagent's.)
                if kind == "collabAgentToolCall" && item["tool"] == "spawnAgent" {
                    for thread in item["receiverThreadIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                        self.spawned.insert(thread.to_owned(), id.clone());
                    }
                }
                let Some((name, input)) = tool(kind, item) else {
                    out.alive();
                    return;
                };
                if !done {
                    if self.open.began(&id) {
                        out.tool(&id, &name, input);
                    }
                } else {
                    if self.open.began(&id) {
                        out.tool(&id, &name, input);
                    }
                    self.open.ended(&id);
                    out.tool_done(&id, failed || item["success"] == false);
                }
            }
        }
    }

    /// Gives the turn under way the bridge's note (not a message: nothing is said taken).
    fn steer_note(&mut self, note: String, peer: &mut Peer) {
        let (Some(thread), Turn::Active(turn)) = (self.thread.clone(), &self.turn) else { return };
        let params = json!({ "threadId": thread, "expectedTurnId": turn, "input": Self::input(&[note]) });
        let id = peer.request("turn/steer", params);
        self.asked.insert(id, Asked::Other);
    }
}

/// A tool use of Codex's, as Claude Code would name it (its name, its input), if the item is one.
pub fn tool(kind: &str, item: &Value) -> Option<(String, Value)> {
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
    Some(match kind {
        "commandExecution" => ("Bash".to_owned(), json!({ "command": text("command") })),
        "fileChange" => {
            let path = item["changes"].as_array().and_then(|c| c.first()).and_then(|c| c["path"].as_str());
            ("Edit".to_owned(), json!({ "file_path": path.unwrap_or_default() }))
        }
        "mcpToolCall" => {
            let arguments = match &item["arguments"] {
                Value::String(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
                other => other.clone(),
            };
            (format!("mcp__{}__{}", text("server"), text("tool")), arguments)
        }
        "dynamicToolCall" => (text("tool"), item["arguments"].clone()),
        "webSearch" => ("WebSearch".to_owned(), json!({ "query": text("query") })),
        "collabAgentToolCall" if item["tool"] == "spawnAgent" => ("Agent".to_owned(), json!({ "description": text("prompt") })),
        "collabAgentToolCall" if item["tool"] == "wait" => ("Monitor".to_owned(), json!({})),
        "collabAgentToolCall" => (text("tool"), json!({})),
        "imageView" => ("Read".to_owned(), json!({ "file_path": text("path") })),
        _ => return None,
    })
}

impl Side for Codex {
    fn args(&self) -> Vec<String> {
        let mut args = vec!["app-server".to_owned()];
        let mut set = |key: String, value: String| args.extend(["-c".to_owned(), format!("{key}={value}")]);
        // (TOML takes JSON's strings and arrays of strings as they are.)
        let quoted = |text: &str| Value::String(text.to_owned()).to_string();
        set("check_for_update_on_startup".into(), "false".into());
        // (Keep large workspace and channel AGENTS.md files whole rather than truncating at Codex's 32 KiB default.)
        set("project_doc_max_bytes".into(), "262144".into());
        // (Its commands see the container's whole environment, the key broker's placeholders among it.)
        set("shell_environment_policy.inherit".into(), quoted("all"));
        set("shell_environment_policy.ignore_default_excludes".into(), "true".into());
        let server = format!("mcp_servers.{}", quoted(&self.config.mcp.name));
        set(format!("{server}.command"), quoted(&self.config.mcp.command));
        set(format!("{server}.args"), json!(self.config.mcp.args).to_string());
        set(format!("{server}.tool_timeout_sec"), self.config.tool_timeout.to_string());
        set(format!("{server}.startup_timeout_sec"), "60".into());
        if let Some(mark) = self.config.compact_at {
            set("model_auto_compact_token_limit".into(), mark.to_string());
        }
        args
    }

    fn jsonrpc(&self) -> bool {
        false
    }

    fn start(&mut self, peer: &mut Peer, _out: &mut Out) -> Flow {
        let version = crate::deploy::version();
        let params = json!({ "clientInfo": { "name": "polybius", "title": "Polybius", "version": version } });
        let id = peer.request("initialize", params);
        self.asked.insert(id, Asked::Initialize);
        Flow::Go
    }

    fn message(&mut self, text: String, peer: &mut Peer, _out: &mut Out) -> Flow {
        match (&self.phase, &self.turn) {
            (Phase::Ready, Turn::Idle) => self.start_turn(vec![text], peer),
            (Phase::Ready, Turn::Active(_)) => self.steer(vec![text], peer),
            _ => self.queued.push(text),
        }
        Flow::Go
    }

    fn line(&mut self, line: &Value, peer: &mut Peer, out: &mut Out) -> Flow {
        if let Some(id) = response_id(line) {
            return self.answered(id, line, peer, out);
        }
        let Some(method) = line["method"].as_str() else { return Flow::Go };
        // One of its requests: approvals are granted (it asks none, unrestricted), anything else refused.
        if let Some(id) = line.get("id").filter(|id| !id.is_null()) {
            if method.ends_with("requestApproval") {
                peer.answer(id, json!({ "decision": "accept" }));
            } else {
                peer.refuse(id, -32601, "Polybius's bridge does not answer this");
            }
            return Flow::Go;
        }
        self.notified(method, &line["params"], peer, out);
        Flow::Go
    }

    fn in_turn(&self) -> bool {
        self.turn != Turn::Idle
    }
}
