//! Antigravity's side of the bridge: `agy acp`, the Agent Client Protocol (JSON-RPC 2.0, one message a line). The
//! bridge says `initialize`, opens the session (`session/new`, with the workspace tools as its MCP server and Polybius's
//! words appended to its system prompt, `_meta.antigravity.systemPrompt.append`) or carries it on (`session/resume`, else
//! `session/load`, by the id it kept), sets its model and effort where it offers them, then gives each message as a
//! prompt (`session/prompt`), steering mid-turn by sending new prompts immediately while a turn is under way (Antigravity
//! injects the new prompt between steps and resolves the earlier prompt early; the turn ends once all prompts finish). What it says as it works (`session/update`: its words, its tool
//! calls, its context) and what each prompt took (its answer's `usage`, when it gives one) is written as Claude Code's
//! stream-json; the permissions it still asks for are granted (it runs unrestricted, its permissions skipped). It
//! compacts its context by itself near its window, saying nothing of it over ACP; so once a turn ends with nothing
//! waiting and its context past the heads' mark (`Config::compact_at`), the bridge asks it to compact (`/compact`, a
//! prompt of the bridge's own: no turn of Polybius's, its compaction told as Claude Code tells one), the messages that
//! come meanwhile given after it, with the requests open (`requests_after_compaction`).

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{
    Config,
    run::{Flow, Open, Out, Peer, Side, error_of, requests_after_compaction, response_id},
};

/// What asks it to compact its context now (one of the commands it offers, taken as a prompt).
const COMPACT: &str = "/compact";

/// What a request of the bridge's was.
enum Asked {
    Initialize,
    New,
    Resume,
    Load,
    /// A prompt, with the messages it gave.
    Prompt,
    /// Its compaction, asked by the bridge past the mark (`COMPACT`).
    Compact,
    Other,
}

/// Antigravity's side.
pub struct Acp {
    config: Config,
    session: Option<String>,
    /// Loading a session replays its history as updates: those are not this turn's.
    loading: bool,
    /// Its prompts under way: a turn ends once all have their answer.
    prompts: HashSet<u64>,
    /// Messages waiting for the session (or for its compaction's end).
    queued: Vec<String>,
    /// Whether the compaction the bridge asked for runs.
    compacting: bool,
    /// What the bridge has to tell it, not a message of Polybius's: the requests open, after a compaction.
    note: Option<String>,
    asked: HashMap<u64, Asked>,
    open: Open,
    /// The tool calls told, by id.
    told: HashSet<String>,
    /// The `invoke_subagent` calls under way, by tool call id.
    subagents: HashSet<String>,
    /// The turn's latest words, and the error it met.
    text: String,
    error: Option<String>,
    /// Whether its words came after a tool call (its last words, then, start anew).
    after_tool: bool,
    context: u64,
    window: Option<u64>,
}

impl Acp {
    pub fn new(config: Config) -> Acp {
        Acp {
            config,
            session: None,
            loading: false,
            prompts: HashSet::new(),
            queued: Vec::new(),
            compacting: false,
            note: None,
            asked: HashMap::new(),
            open: Open::default(),
            told: HashSet::new(),
            subagents: HashSet::new(),
            text: String::new(),
            error: None,
            after_tool: false,
            context: 0,
            window: None,
        }
    }

    /// What opens or carries on its session: the folder, the workspace tools, and (when starting anew, `with_prompt`)
    /// Polybius's words appended to the system prompt. Resuming or loading a session keeps the system prompt Antigravity
    /// persisted when the session opened; passing `systemPrompt.append` again on resume would duplicate it on every restart.
    fn session_params(&self, with_prompt: bool) -> Value {
        let folder = std::env::current_dir().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into());
        let mcp = &self.config.mcp;
        let mut params = json!({
            "cwd": folder,
            "mcpServers": [{ "name": mcp.name, "command": mcp.command, "args": mcp.args, "env": [] }],
        });
        if with_prompt {
            params["_meta"] = json!({ "antigravity": { "systemPrompt": { "append": self.config.instructions() } } });
        }
        params
    }

    /// Sends a prompt of `texts` (each a message of Polybius's, taken as it is sent): begins a turn if none runs,
    /// else steers the running turn mid-flight.
    fn prompt(&mut self, texts: Vec<String>, peer: &mut Peer, out: &mut Out) {
        let Some(session) = self.session.clone() else { return };
        if self.prompts.is_empty() {
            out.began();
            self.text.clear();
            self.error = None;
            self.after_tool = false;
        }
        // (The bridge's note first, which is no message: nothing is said taken of it.)
        let given = self.note.take().into_iter().chain(texts.iter().cloned());
        let blocks: Vec<Value> = given.map(|text| json!({ "type": "text", "text": text })).collect();
        let id = peer.request("session/prompt", json!({ "sessionId": session, "prompt": blocks }));
        self.asked.insert(id, Asked::Prompt);
        self.prompts.insert(id);
        for text in &texts {
            out.taken(text);
        }
    }

    /// The session is open: its model and effort set where it offers them, the messages that waited given.
    fn opened(&mut self, result: &Value, peer: &mut Peer, out: &mut Out) {
        let Some(session) = self.session.clone() else { return };
        if let Some(model) = self.config.model.clone() {
            let available = result["models"]["availableModels"].as_array();
            let exact = available.and_then(|list| {
                list.iter().find_map(|m| {
                    let id = m["modelId"].as_str()?;
                    let name = m["name"].as_str().unwrap_or_default();
                    (id.eq_ignore_ascii_case(&model) || name.eq_ignore_ascii_case(&model)).then(|| id.to_owned())
                })
            });
            if let Some(model_id) = exact {
                let id = peer.request("session/set_model", json!({ "sessionId": session, "modelId": model_id }));
                self.asked.insert(id, Asked::Other);
            } else if let Some((option, value)) = config_option(result, "model", &model) {
                let params = json!({ "sessionId": session, "configId": option, "value": value });
                let id = peer.request("session/set_config_option", params);
                self.asked.insert(id, Asked::Other);
            } else if available.is_some_and(|m| !m.is_empty()) {
                let id = peer.request("session/set_model", json!({ "sessionId": session, "modelId": model }));
                self.asked.insert(id, Asked::Other);
            } else {
                out.fault(&format!("Antigravity offers no model {model}: it works with its own default"));
            }
        }
        if let Some(effort) = self.config.effort.clone() {
            match config_option(result, "thought_level", &effort) {
                Some((option, value)) => {
                    let params = json!({ "sessionId": session, "configId": option, "value": value });
                    let id = peer.request("session/set_config_option", params);
                    self.asked.insert(id, Asked::Other);
                }
                None => out.fault(&format!("Antigravity offers no effort {effort}: it thinks as it does by default")),
            }
        }
        self.next(peer, out);
    }

    /// The messages that waited, given as the next prompt, if none runs (nor the compaction).
    fn next(&mut self, peer: &mut Peer, out: &mut Out) {
        if self.prompts.is_empty() && !self.compacting && !self.queued.is_empty() {
            let texts = std::mem::take(&mut self.queued);
            self.prompt(texts, peer, out);
        }
    }

    /// A turn ended with nothing waiting: past the heads' mark, it is asked to compact now, while nobody waits on it.
    /// Not a turn of Polybius's: its compaction is told as Claude Code tells one, and the messages that come meanwhile
    /// wait for its end.
    fn compact_past_mark(&mut self, peer: &mut Peer, out: &mut Out) {
        let (Some(mark), Some(session)) = (self.config.compact_at, self.session.clone()) else { return };
        if self.compacting || !self.prompts.is_empty() || !self.queued.is_empty() || self.context < mark {
            return;
        }
        let prompt = json!([{ "type": "text", "text": COMPACT }]);
        let id = peer.request("session/prompt", json!({ "sessionId": session, "prompt": prompt }));
        self.asked.insert(id, Asked::Compact);
        self.compacting = true;
        out.compacting();
    }

    /// What a prompt of `id` took (`usage`, its answer's), when it says it.
    fn spend(&self, id: u64, usage: &Value, out: &mut Out) {
        if usage.is_object() {
            let count = |key: &str| usage[key].as_u64().unwrap_or(0);
            let message = format!("agy-{}-{id}", self.session.as_deref().unwrap_or_default());
            let output = count("outputTokens") + count("thoughtTokens");
            out.spent(&message, count("inputTokens"), count("cachedReadTokens"), count("cachedWriteTokens"), output);
        }
    }

    fn answered(&mut self, id: u64, line: &Value, peer: &mut Peer, out: &mut Out) -> Flow {
        let Some(asked) = self.asked.remove(&id) else { return Flow::Go };
        let error = error_of(line);
        match asked {
            Asked::Initialize => {
                if let Some(error) = error {
                    out.result("", Some(&format!("Antigravity did not start ({error})")), None, 0);
                    return Flow::End(1);
                }
                if self.config.resuming {
                    let Some(kept) = self.config.kept_id() else {
                        out.lost(&self.config.session);
                        return Flow::End(1);
                    };
                    let mut params = self.session_params(false);
                    params["sessionId"] = json!(kept);
                    self.session = Some(kept);
                    let id = peer.request("session/resume", params);
                    self.asked.insert(id, Asked::Resume);
                } else {
                    let id = peer.request("session/new", self.session_params(true));
                    self.asked.insert(id, Asked::New);
                }
            }
            Asked::New => {
                let session = line["result"]["sessionId"].as_str().map(str::to_owned);
                let Some(session) = session.filter(|_| error.is_none()) else {
                    let why = error.unwrap_or_else(|| "no session".into());
                    out.result("", Some(&format!("Antigravity could not open the session ({why})")), None, 0);
                    return Flow::End(1);
                };
                self.config.keep_id(&session);
                self.session = Some(session);
                self.opened(&line["result"], peer, out);
            }
            Asked::Resume => {
                if error.is_some() {
                    // (Not carried on as it was: loaded again from its history, which it replays.)
                    let mut params = self.session_params(false);
                    params["sessionId"] = json!(self.session);
                    self.loading = true;
                    let id = peer.request("session/load", params);
                    self.asked.insert(id, Asked::Load);
                } else {
                    self.opened(&line["result"], peer, out);
                }
            }
            Asked::Load => {
                self.loading = false;
                if error.is_some() {
                    out.lost(&self.config.session);
                    return Flow::End(1);
                }
                self.opened(&line["result"], peer, out);
            }
            Asked::Prompt => {
                self.prompts.remove(&id);
                let result = &line["result"];
                if let Some(error) = error {
                    self.error = Some(error);
                } else if result["stopReason"] == "refusal" {
                    self.error.get_or_insert_with(|| "the model refused".into());
                }
                self.spend(id, &result["usage"], out);
                if self.prompts.is_empty() {
                    self.open.end_all(out);
                    for subagent in self.subagents.drain() {
                        out.subagent_ended(&subagent, &subagent, false);
                    }
                    out.result(&self.text, self.error.as_deref(), self.window, self.context);
                    self.text.clear();
                    self.error = None;
                    self.next(peer, out);
                    self.compact_past_mark(peer, out);
                }
            }
            Asked::Compact => {
                self.compacting = false;
                self.spend(id, &line["result"]["usage"], out);
                match error {
                    Some(error) => out.compact_failed(&error),
                    None => {
                        out.compacted("manual", self.context);
                        // (Measured anew by its next turn: what it says as it compacts is what it held before.)
                        self.context = 0;
                        // (As Claude Code's hook does: the requests open, given back to the compacted session.)
                        self.note = Some(requests_after_compaction(&self.config));
                    }
                }
                self.next(peer, out);
            }
            Asked::Other => {
                if let Some(error) = error {
                    out.fault(&format!("Antigravity refused a setting ({error})"));
                }
            }
        }
        Flow::Go
    }

    /// One of its updates.
    fn update(&mut self, update: &Value, out: &mut Out) {
        if self.loading {
            return;
        }
        // (What it says as it compacts is no answer, and what it measures then is what it held before.)
        if self.compacting {
            out.alive();
            return;
        }
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                if self.after_tool {
                    self.text.clear();
                    self.after_tool = false;
                }
                if let Some(text) = update["content"]["text"].as_str() {
                    self.text.push_str(text);
                }
                out.alive();
            }
            "tool_call" | "tool_call_update" => {
                let Some(id) = update["toolCallId"].as_str() else { return };
                // (A tool call is told once, by its first word, a call or an update.)
                if self.told.insert(id.to_owned()) {
                    let (name, input) = tool(update, &self.config.mcp.name);
                    self.open.began(id);
                    out.tool(id, &name, input);
                    if update["name"].as_str() == Some("invoke_subagent") {
                        self.subagents.insert(id.to_owned());
                        out.subagent_started(id, id);
                    }
                    self.after_tool = true;
                }
                if let Some(status @ ("completed" | "failed")) = update["status"].as_str()
                    && self.open.ended(id)
                {
                    out.tool_done(id, status == "failed");
                    if self.subagents.remove(id) {
                        out.subagent_ended(id, id, status == "completed");
                    }
                }
            }
            "usage_update" => {
                if let Some(used) = update["used"].as_u64() {
                    self.context = used;
                    self.window = update["size"].as_u64().filter(|s| *s > 0).or(self.window);
                    out.context(self.context, self.window);
                }
            }
            _ => out.alive(),
        }
    }
}

/// The value of one of its session's options for `wanted` (its model, or its thinking level): the option of that
/// category, and its choice whose value or name is `wanted` (letters' case aside), if it offers one.
fn config_option(result: &Value, category: &str, wanted: &str) -> Option<(String, String)> {
    let wanted = wanted.to_ascii_lowercase();
    let options = result["configOptions"].as_array()?;
    let option = options.iter().find(|o| o["category"] == category || o["id"] == category)?;
    let choices: Vec<&Value> = option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|choice| match choice["options"].as_array() {
            // (Choices may come in groups.)
            Some(grouped) => grouped.iter().collect::<Vec<_>>(),
            None => vec![choice],
        })
        .collect();
    let found = choices.iter().find(|c| {
        c["value"].as_str().is_some_and(|v| v.to_ascii_lowercase() == wanted)
            || c["name"].as_str().is_some_and(|n| n.to_ascii_lowercase() == wanted)
    })?;
    Some((option["id"].as_str()?.to_owned(), found["value"].as_str()?.to_owned()))
}

/// A tool call of Antigravity's, as Claude Code would name it (its name, its input), by its kind, its title, its raw
/// input and the places it names; a call of the MCP server `server`'s by its tool's name.
pub fn tool(call: &Value, server: &str) -> (String, Value) {
    let raw = if call["rawInput"].is_null() { &call["args"] } else { &call["rawInput"] };
    let title = call["title"].as_str().unwrap_or_default();
    let call_name = call["name"].as_str().unwrap_or_default();
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| raw[*k].as_str().filter(|s| !s.trim().is_empty()))
            .map(str::to_owned)
            .unwrap_or_else(|| title.to_owned())
    };
    let path = || {
        call["locations"]
            .as_array()
            .and_then(|l| l.first())
            .and_then(|l| l["path"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| text(&["path", "Path", "file_path", "filePath", "AbsolutePath", "TargetFile"]))
    };
    // (A call of the workspace tools is named by them, its server's name first, then the tool's.)
    for candidate in [call_name, title] {
        if let Some(rest) = candidate.strip_prefix("mcp__").unwrap_or(candidate).strip_prefix(server) {
            let rest = rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if !name.is_empty() {
                return (format!("mcp__{server}__{name}"), raw.clone());
            }
        }
    }
    match call["kind"].as_str().unwrap_or_default() {
        "execute" => return ("Bash".to_owned(), json!({ "command": text(&["command", "CommandLine", "cmd"]) })),
        "read" => return ("Read".to_owned(), json!({ "file_path": path() })),
        "edit" | "delete" | "move" => return ("Edit".to_owned(), json!({ "file_path": path() })),
        "search" => return ("Grep".to_owned(), json!({ "pattern": text(&["query", "pattern", "Query"]) })),
        "fetch" => return ("WebFetch".to_owned(), json!({ "url": text(&["url", "Url"]) })),
        _ => {}
    }
    match call_name {
        "run_command" | "command_status" | "send_command_input" => {
            ("Bash".to_owned(), json!({ "command": text(&["command", "CommandLine", "cmd"]) }))
        }
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" => {
            ("Read".to_owned(), json!({ "file_path": path() }))
        }
        "edit_file" | "write_file" | "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
            ("Edit".to_owned(), json!({ "file_path": path() }))
        }
        "grep_search" | "find_by_name" | "list_dir" => {
            ("Grep".to_owned(), json!({ "pattern": text(&["query", "pattern", "Query", "Pattern"]) }))
        }
        "search_web" | "read_url_content" => ("WebFetch".to_owned(), json!({ "url": text(&["url", "Url", "query"]) })),
        "invoke_subagent" => {
            let description = text(&["Role", "role", "TypeName", "type_name", "description"]);
            ("Agent".to_owned(), json!({ "description": description }))
        }
        _ => (
            if !title.is_empty() {
                title.to_owned()
            } else if !call_name.is_empty() {
                call_name.to_owned()
            } else {
                "tool".to_owned()
            },
            raw.clone(),
        ),
    }
}

impl Side for Acp {
    fn args(&self) -> Vec<String> {
        ["acp", "--dangerously-skip-permissions", "--disable-telemetry"].map(str::to_owned).to_vec()
    }

    fn jsonrpc(&self) -> bool {
        true
    }

    fn start(&mut self, peer: &mut Peer, _out: &mut Out) -> Flow {
        let version = crate::deploy::version();
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
            "clientInfo": { "name": "polybius", "title": "Polybius", "version": version },
        });
        let id = peer.request("initialize", params);
        self.asked.insert(id, Asked::Initialize);
        Flow::Go
    }

    fn message(&mut self, text: String, peer: &mut Peer, out: &mut Out) -> Flow {
        let open = self.session.is_some() && !self.asked.values().any(|a| matches!(a, Asked::Initialize | Asked::New | Asked::Resume | Asked::Load));
        if open && !self.compacting {
            self.prompt(vec![text], peer, out);
        } else {
            self.queued.push(text);
        }
        Flow::Go
    }

    fn line(&mut self, line: &Value, peer: &mut Peer, out: &mut Out) -> Flow {
        if let Some(id) = response_id(line) {
            return self.answered(id, line, peer, out);
        }
        let Some(method) = line["method"].as_str() else { return Flow::Go };
        if let Some(id) = line.get("id").filter(|id| !id.is_null()) {
            if method == "session/request_permission" {
                let options = line["params"]["options"].as_array().cloned().unwrap_or_default();
                let pick = ["allow_always", "allow_once"]
                    .iter()
                    .find_map(|kind| options.iter().find(|o| o["kind"] == *kind))
                    .or_else(|| options.first());
                match pick.and_then(|o| o["optionId"].as_str()) {
                    Some(option) => peer.answer(id, json!({ "outcome": { "outcome": "selected", "optionId": option } })),
                    None => peer.answer(id, json!({ "outcome": { "outcome": "cancelled" } })),
                }
            } else {
                peer.refuse(id, -32601, "Polybius's bridge does not answer this");
            }
            return Flow::Go;
        }
        if method == "session/update" {
            self.update(&line["params"]["update"], out);
        } else {
            out.alive();
        }
        Flow::Go
    }

    fn in_turn(&self) -> bool {
        !self.prompts.is_empty()
    }
}
