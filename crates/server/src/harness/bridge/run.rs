//! The bridge's loop, in the agent's container: it starts the harness's own program, reads Polybius's messages on its
//! input (Claude Code's stream-json) and the harness's lines on its output (JSON-RPC), hands each to the harness's side
//! (`Side`: `codex`, `acp`), and writes what they mean as Claude Code's stream-json (`Out`), until its input ends.

use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::Config;

/// What reaches the loop.
pub enum Incoming {
    /// A message of Polybius's for the session.
    Message(String),
    /// Polybius's input ended: the session closes.
    Closed,
    /// A line the harness wrote.
    Line(String),
    /// The harness's output ended: it stopped.
    Ended,
}

/// What the harness's side says the loop is to do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Go,
    /// The session cannot go on: the bridge ends, with this exit code.
    End(i32),
}

/// What Polybius reads, written as Claude Code's stream-json.
pub struct Out {
    writer: Box<dyn Write + Send>,
    session: String,
    /// When a line that only shows it alive was last written.
    alive: Option<Instant>,
}

/// How often a line that only shows the session alive is written, at most, while the harness writes nothing else that
/// means something (its thoughts, its words as they come).
const ALIVE_EVERY: Duration = Duration::from_secs(5);

impl Out {
    pub fn new(writer: Box<dyn Write + Send>, session: &str) -> Out {
        Out { writer, session: session.to_owned(), alive: None }
    }

    fn emit(&mut self, mut event: Value) {
        event["session_id"] = json!(self.session);
        let _ = writeln!(self.writer, "{event}").and_then(|()| self.writer.flush());
    }

    /// A turn began.
    pub fn began(&mut self) {
        self.emit(json!({ "type": "system", "subtype": "init" }));
    }

    /// A message of Polybius's was taken (Claude Code's echo of it).
    pub fn taken(&mut self, text: &str) {
        self.emit(json!({ "type": "user", "isReplay": true, "message": { "role": "user", "content": text } }));
    }

    /// One of its tool uses began, in Claude Code's words for it (`name`, `input`).
    pub fn tool(&mut self, id: &str, name: &str, input: Value) {
        let block = json!({ "type": "tool_use", "id": id, "name": name, "input": input });
        self.emit(json!({ "type": "assistant", "message": { "content": [block] }, "parent_tool_use_id": null }));
    }

    /// One of its tool uses ended.
    pub fn tool_done(&mut self, id: &str, is_error: bool) {
        let block = json!({ "type": "tool_result", "tool_use_id": id, "is_error": is_error });
        self.emit(json!({ "type": "user", "message": { "content": [block] }, "parent_tool_use_id": null }));
    }

    /// A subagent started, spawned by its tool use `id`, its task `task`; it runs beside the turn.
    pub fn subagent_started(&mut self, id: &str, task: &str) {
        self.emit(json!({
            "type": "system",
            "subtype": "task_started",
            "task_type": "local_agent",
            "tool_use_id": id,
            "task_id": task,
            "is_backgrounded": true,
        }));
    }

    /// A subagent ended: run to its end, or not (it failed, or was stopped).
    pub fn subagent_ended(&mut self, id: &str, task: &str, completed: bool) {
        let status = if completed { "completed" } else { "stopped" };
        self.emit(json!({ "type": "system", "subtype": "task_notification", "tool_use_id": id, "task_id": task, "status": status }));
    }

    /// What one of its requests to its model took: the tokens it read anew, read from the cache, wrote to it, and
    /// wrote out.
    pub fn spent(&mut self, message: &str, input: u64, cache_read: u64, cache_write: u64, output: u64) {
        let usage = json!({
            "input_tokens": input,
            "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write,
            "output_tokens": output,
        });
        self.emit(json!({ "type": "system", "subtype": "request_usage", "message_id": message, "usage": usage }));
    }

    /// The context it holds, in tokens, and its model's window if it says it.
    pub fn context(&mut self, tokens: u64, window: Option<u64>) {
        self.emit(json!({ "type": "system", "subtype": "context", "tokens": tokens, "window": window }));
    }

    /// It began to compact its context.
    pub fn compacting(&mut self) {
        self.emit(json!({ "type": "system", "subtype": "status", "status": "compacting" }));
    }

    /// It compacted its context, which held about `before` tokens: by itself (`auto`), or asked (`manual`).
    pub fn compacted(&mut self, trigger: &str, before: u64) {
        let metadata = json!({ "trigger": trigger, "pre_tokens": before });
        self.emit(json!({ "type": "system", "subtype": "compact_boundary", "compact_metadata": metadata }));
    }

    /// Its compaction ended without compacting, for why (`error`).
    pub fn compact_failed(&mut self, error: &str) {
        self.emit(json!({ "type": "system", "subtype": "status", "status": null, "compact_error": error }));
    }

    /// A turn ended: its answer, whether it failed (and why), and its model's window.
    pub fn result(&mut self, text: &str, error: Option<&str>, window: Option<u64>, context: u64) {
        let mut event = json!({
            "type": "result",
            "subtype": if error.is_some() { "error_during_execution" } else { "success" },
            "is_error": error.is_some(),
            "result": text,
        });
        if let Some(error) = error {
            event["errors"] = json!([error]);
            if text.trim().is_empty() {
                event["result"] = json!(error);
            }
        }
        if let Some(window) = window {
            event["modelUsage"] = json!({ "model": { "contextWindow": window, "inputTokens": context } });
        }
        self.emit(event);
    }

    /// Something went wrong that ends nothing, for the server's log.
    pub fn fault(&mut self, error: &str) {
        self.emit(json!({ "type": "system", "subtype": "harness_error", "error": error }));
    }

    /// The harness's session Polybius asked to carry on is gone: reported as Claude Code says it so the error is clear
    /// (a head starts the session anew when it cannot be resumed).
    pub fn lost(&mut self, session: &str) {
        let why = format!("No conversation found with session ID: {session}");
        self.emit(json!({ "type": "result", "subtype": "error_during_execution", "is_error": true, "errors": [why] }));
    }

    /// It is at work, saying nothing that means more (written every few seconds at most).
    pub fn alive(&mut self) {
        if self.alive.is_some_and(|at| at.elapsed() < ALIVE_EVERY) {
            return;
        }
        self.alive = Some(Instant::now());
        self.emit(json!({ "type": "system", "subtype": "progress" }));
    }
}

/// The harness's program, as the bridge speaks with it: JSON-RPC, one message a line (Codex leaves out the
/// `"jsonrpc"` field, which ACP wants).
pub struct Peer {
    input: Option<ChildStdin>,
    next: u64,
    jsonrpc: bool,
}

impl Peer {
    pub fn new(input: ChildStdin, jsonrpc: bool) -> Peer {
        Peer { input: Some(input), next: 1, jsonrpc }
    }

    /// A peer that writes nowhere (the tests read what it would have written from `sent`).
    #[cfg(test)]
    pub fn detached(jsonrpc: bool) -> Peer {
        Peer { input: None, next: 1, jsonrpc }
    }

    fn write(&mut self, mut message: Value) {
        if self.jsonrpc {
            message["jsonrpc"] = json!("2.0");
        }
        #[cfg(test)]
        SENT.with(|sent| sent.borrow_mut().push(message.clone()));
        if let Some(input) = self.input.as_mut() {
            let _ = writeln!(input, "{message}").and_then(|()| input.flush());
        }
    }

    /// Sends a request; answers its id.
    pub fn request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.write(json!({ "id": id, "method": method, "params": params }));
        id
    }

    /// Sends a notification.
    pub fn notify(&mut self, method: &str, params: Option<Value>) {
        let mut message = json!({ "method": method });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.write(message);
    }

    /// Answers one of its requests.
    pub fn answer(&mut self, id: &Value, result: Value) {
        self.write(json!({ "id": id, "result": result }));
    }

    /// Refuses one of its requests.
    pub fn refuse(&mut self, id: &Value, code: i64, message: &str) {
        self.write(json!({ "id": id, "error": { "code": code, "message": message } }));
    }

    /// Closes its input: it ends once done.
    fn close(&mut self) {
        self.input = None;
    }
}

#[cfg(test)]
thread_local! {
    /// What the peers of this thread's tests wrote.
    pub static SENT: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A harness's side of the bridge: what it says first, what it does with a message of Polybius's, and with a line of
/// its own.
pub trait Side {
    /// Its program's command line (after the program).
    fn args(&self) -> Vec<String>;
    /// Whether its JSON-RPC carries the `"jsonrpc"` field.
    fn jsonrpc(&self) -> bool;
    /// What it is sent as it starts.
    fn start(&mut self, peer: &mut Peer, out: &mut Out) -> Flow;
    /// A message of Polybius's.
    fn message(&mut self, text: String, peer: &mut Peer, out: &mut Out) -> Flow;
    /// A line it wrote (one JSON-RPC message).
    fn line(&mut self, line: &Value, peer: &mut Peer, out: &mut Out) -> Flow;
    /// Whether a turn is under way (as its program stops).
    fn in_turn(&self) -> bool;
}

/// The id of a response, if the line is one (an answer or an error to a request of the bridge's).
pub fn response_id(line: &Value) -> Option<u64> {
    if line.get("method").is_some() {
        return None;
    }
    line["id"].as_u64()
}

/// What an error response says.
pub fn error_of(line: &Value) -> Option<String> {
    let error = line.get("error")?;
    Some(error["message"].as_str().map_or_else(|| error.to_string(), str::to_owned))
}

/// A message's text, as Polybius writes it on its input (a string, or text blocks).
pub fn message_text(line: &str) -> Option<String> {
    let message: Value = serde_json::from_str(line).ok()?;
    if message["type"] != "user" {
        return None;
    }
    match &message["message"]["content"] {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n\n")),
        _ => None,
    }
}

/// The requests open for the session, asked of the server over the workspace tools' socket, in the words Claude
/// Code's hook gives a compacted session (see `context::requests_after_compaction`).
pub fn requests_after_compaction(config: &Config) -> String {
    crate::context::requests_after_compaction(config.socket.as_deref())
}

/// `polybius agent bridge CONFIG`, in the agent's container: the bridge, until its input ends.
pub fn main(config: Option<&String>) -> mabe::Result<()> {
    let Some(path) = config else { mabe::bail!("Usage: polybius agent bridge CONFIG") };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => mabe::bail!("{path} could not be read: {e}"),
    };
    let config: Config = match serde_json::from_str(&text) {
        Ok(config) => config,
        Err(e) => mabe::bail!("{path} is not a configuration: {e}"),
    };
    let mut side: Box<dyn Side> = match crate::harness::Kind::of(&config.harness) {
        Some(crate::harness::Kind::Codex) => Box::new(super::codex::Codex::new(config.clone())),
        Some(crate::harness::Kind::Antigravity) => Box::new(super::acp::Acp::new(config.clone())),
        _ => mabe::bail!("{} is not a harness of the bridge's", config.harness),
    };
    let code = serve(&config, side.as_mut(), Box::new(std::io::stdout()));
    std::process::exit(code);
}

/// Runs the harness's program for `config` with its side `side`, Polybius's messages read on this program's input and
/// what they mean written to `writer`, until either ends. Answers the exit code.
pub fn serve(config: &Config, side: &mut dyn Side, writer: Box<dyn Write + Send>) -> i32 {
    let mut out = Out::new(writer, &config.session);
    let name = crate::harness::Kind::of(&config.harness).map_or("the harness", |k| k.name());
    let mut child = match Command::new(&config.program)
        .args(side.args())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let why = format!("{name} could not be started ({e})");
            out.result("", Some(&why), None, 0);
            return 1;
        }
    };
    let (send, inbox) = mpsc::channel();
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        out.result("", Some(&format!("{name} could not be spoken with")), None, 0);
        let _ = child.kill();
        return 1;
    };
    {
        let send = send.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if send.send(Incoming::Line(line)).is_err() {
                    return;
                }
            }
            let _ = send.send(Incoming::Ended);
        });
    }
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Some(text) = message_text(&line)
                && send.send(Incoming::Message(text)).is_err()
            {
                return;
            }
        }
        let _ = send.send(Incoming::Closed);
    });
    let mut peer = Peer::new(input, side.jsonrpc());
    let code = drive(side, &mut peer, &mut out, &inbox, name);
    peer.close();
    finish(&mut child);
    code
}

/// The loop itself: each thing that reaches it handed to the harness's side. Answers the exit code.
pub fn drive(side: &mut dyn Side, peer: &mut Peer, out: &mut Out, inbox: &mpsc::Receiver<Incoming>, name: &str) -> i32 {
    if let Flow::End(code) = side.start(peer, out) {
        return code;
    }
    while let Ok(incoming) = inbox.recv() {
        let flow = match incoming {
            Incoming::Message(text) => side.message(text, peer, out),
            Incoming::Line(line) => match serde_json::from_str::<Value>(&line) {
                Ok(value) => side.line(&value, peer, out),
                // (Anything that is not one of its messages, a warning say, is not part of the protocol.)
                Err(_) => Flow::Go,
            },
            Incoming::Closed => return 0,
            Incoming::Ended => {
                let why = format!("{name} stopped");
                if side.in_turn() {
                    out.result("", Some(&why), None, 0);
                } else {
                    out.fault(&why);
                }
                return 1;
            }
        };
        if let Flow::End(code) = flow {
            return code;
        }
    }
    0
}

/// Lets the harness's program end on its own, its input closed, then kills it.
fn finish(child: &mut Child) {
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(5) {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The tools of a turn whose start it said but not yet their end, by id: so each tool use's end is said once, and those
/// a turn left open are ended with it.
#[derive(Default)]
pub struct Open(HashSet<String>);

impl Open {
    /// A tool use began: whether it is new.
    pub fn began(&mut self, id: &str) -> bool {
        self.0.insert(id.to_owned())
    }

    /// A tool use ended: whether it was open.
    pub fn ended(&mut self, id: &str) -> bool {
        self.0.remove(id)
    }

    /// Every tool use still open, ended (a turn's end).
    pub fn end_all(&mut self, out: &mut Out) {
        for id in self.0.drain() {
            out.tool_done(&id, true);
        }
    }
}
