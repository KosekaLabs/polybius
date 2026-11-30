//! `polybius agent run CONFIG`: Polybius's own harness, as it runs in the agent's container in place of Claude Code.
//! It speaks Claude Code's stream-json on its input and output (see `harness::claude_code`), so everything Polybius
//! does with a session (resident sessions and their turns, Stop, safe points, the context and its rollover, the usage,
//! the steps people see) works the same:
//!
//! - **Its input:** a resident session's messages, one JSON line each (`{"type":"user","message":{…}}`), taken as they
//!   come (into the turn under way, at its next step, or into a turn of their own); a piece of work run once is given
//!   what it is asked whole, and its input closes.
//! - **Its output:** `system`/`init` as each turn begins; each message taken echoed (`isReplay`); each answer of the
//!   model as an `assistant` message (its text, its tool uses, its usage); each tool's result as a `user` message; the
//!   commands left running in the background as `background_tasks_changed`; and a `result` as each turn ends (its last
//!   text, or what went wrong, with the turn's usage and the model's window).
//! - **Its loop:** the model is asked (`model`), its tool uses run one after the other (`tools`: Polybius's own here,
//!   in the container, and the server's workspace tools over their socket), their results given back, until it answers
//!   without one, or has used `MOST_STEPS` tools in the turn (the turn then ends, saying so). A command that ends in the
//!   background is told to it: in the turn under way, else in a turn of its own (as Claude Code does).
//! - **Its context:** each request's usage, as its provider reports it, says how full the window is; for a model whose
//!   window its catalog does not say, the window is taken to be `model::GUESSED_WINDOW`, and the conversation's size is
//!   estimated before each request (and stands for the usage when the provider reports none), so Polybius rolls the
//!   session over before it overflows, and a request that would not fit is not sent but told as an overflow.
//! - **Its conversation** is kept in the place's folder as it goes (`conversation`), and a resumed session loads it.
//! - **Its model** is reached through Polybius's gateway: before each request, the server says where and with which
//!   token over the workspace tools' socket (`harness::native::gate`), so the session survives a restart of the server,
//!   and follows a model changed in its setup.

use std::{
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    sync::mpsc,
};

use super::{
    Config,
    conversation::{Block, Conversation, Message, Role},
    model::{self, Endpoint, Failure, Usage},
    prompt,
    tools::{self, Outcome, Tools, shell::ShellNews},
};

/// How many conversations of a place are kept besides the one under way.
const KEPT: usize = 5;

/// The most tool uses in one turn: past them, the turn ends, saying so.
const MOST_STEPS: usize = 200;

/// What comes to the loop: a message sent in, news of the shell, or the input's end.
#[derive(Debug)]
enum Incoming {
    Message(String),
    Shell(ShellNews),
    Closed,
}

/// Where the events go: the process's output, a line each.
#[derive(Clone)]
pub struct Out(Arc<Mutex<Box<dyn Write + Send>>>);

impl Out {
    pub fn new(writer: Box<dyn Write + Send>) -> Out {
        Out(Arc::new(Mutex::new(writer)))
    }

    fn emit(&self, event: &Value) {
        let mut out = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(out, "{event}").and_then(|()| out.flush());
    }
}

/// `polybius agent run CONFIG`, in the agent's container: the harness, reading its input and writing its output.
pub fn main(config: Option<&String>) -> mabe::Result<()> {
    let Some(path) = config else { mabe::bail!("Usage: polybius agent run CONFIG") };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => mabe::bail!("{path} could not be read: {e}"),
    };
    let config: Config = match serde_json::from_str(&text) {
        Ok(config) => config,
        Err(e) => mabe::bail!("{path} is not a configuration: {e}"),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    runtime.block_on(run(config, tokio::io::stdin(), Out::new(Box::new(std::io::stdout()))));
    Ok(())
}

/// The harness for `config`, its input `input` and its output `out`, until its input ends (a resident session) or its
/// one turn does.
pub async fn run(config: Config, input: impl AsyncRead + Unpin + Send + 'static, out: Out) {
    let path = Conversation::file(&config.conversations, &config.session);
    let conversation = if config.resuming {
        match Conversation::load(path.clone()) {
            Some(conversation) => conversation,
            None => {
                // (As Claude Code says it: Polybius starts the session anew.)
                let why = format!("No conversation found with session ID: {}", config.session);
                out.emit(&json!({ "type": "result", "subtype": "error_during_execution", "is_error": true, "errors": [why], "session_id": config.session }));
                return;
            }
        }
    } else {
        Conversation::new(path.clone())
    };
    super::conversation::prune(&config.conversations, &path, KEPT);
    let (send, inbox) = mpsc::unbounded_channel();
    let told = std::fs::read_to_string(&config.system).unwrap_or_default();
    let tmp = config.tmp.clone().unwrap_or_else(|| PathBuf::from("/tmp"));
    let workspace = config.workspace.clone().map(|w| tools::workspace::Workspace { socket: w.socket, flags: w.flags });
    // (A plan approved earlier in the session is still approved: its mode is kept with its conversation.)
    let mode = match conversation.mode.as_deref() {
        Some("accept-edits") if config.permissions == "plan" => "accept-edits",
        _ => config.permissions.as_str(),
    };
    let system = prompt::system(mode, &told, config.memory.as_deref(), &config.instructions);
    let (mut tools, mut heard) = Tools::new(
        &config.session,
        &tmp,
        config.home.clone(),
        mode,
        super::permissions::Caller::Native,
        config.approvals.clone(),
        workspace,
    );
    tools.todos = conversation.todos.clone();
    {
        let send = send.clone();
        tokio::spawn(async move {
            while let Some(news) = heard.recv().await {
                if send.send(Incoming::Shell(news)).is_err() {
                    break;
                }
            }
        });
    }
    tokio::spawn(read_input(input, config.resident, send));
    let mut agent =
        Agent { config, conversation, tools, system, out, inbox, closed: false, client: model::client(), model: String::new() };
    agent.serve().await;
}

/// Reads the input: a resident session's messages line by line, or a piece of work's whole.
async fn read_input(input: impl AsyncRead + Unpin, resident: bool, send: mpsc::UnboundedSender<Incoming>) {
    if !resident {
        let mut text = String::new();
        let _ = BufReader::new(input).read_to_string(&mut text).await;
        let _ = send.send(Incoming::Message(text));
        let _ = send.send(Incoming::Closed);
        return;
    }
    let mut lines = BufReader::new(input).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        if message["type"] != "user" {
            continue;
        }
        let content = &message["message"]["content"];
        let text = match content {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n\n"),
            _ => continue,
        };
        if send.send(Incoming::Message(text)).is_err() {
            return;
        }
    }
    let _ = send.send(Incoming::Closed);
}

/// The harness at work on a session.
struct Agent {
    config: Config,
    conversation: Conversation,
    tools: Tools,
    system: String,
    out: Out,
    inbox: mpsc::UnboundedReceiver<Incoming>,
    closed: bool,
    client: reqwest::Client,
    /// The model the last request went to.
    model: String,
}

impl Agent {
    /// Its loop: a turn for each message (or each command that ended) that comes while it is idle, until its input
    /// ends.
    async fn serve(&mut self) {
        while !self.closed {
            let Some(incoming) = self.inbox.recv().await else { break };
            match incoming {
                Incoming::Closed => break,
                Incoming::Shell(ShellNews::Changed) => self.tasks(),
                first => {
                    self.turn(first).await;
                    if !self.config.resident {
                        break;
                    }
                }
            }
        }
    }

    /// Takes in what came: a message (echoed, as Claude Code does), a command's end (told to the model), the list of
    /// commands in the background (told to Polybius), the input's end.
    fn take(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Message(text) => {
                self.out.emit(&json!({
                    "type": "user",
                    "message": { "role": "user", "content": text },
                    "parent_tool_use_id": null,
                    "session_id": self.config.session,
                    "isReplay": true,
                }));
                self.conversation.push(Message::user(text));
            }
            Incoming::Shell(ShellNews::Ended(said)) => {
                let text = crate::whereabouts::stamped(&format!("<task-notification>\n{said}\n</task-notification>"));
                self.out.emit(&json!({
                    "type": "user",
                    "message": { "role": "user", "content": text },
                    "parent_tool_use_id": null,
                    "session_id": self.config.session,
                    "isReplay": true,
                    "origin": { "kind": "task-notification" },
                }));
                self.conversation.push(Message::user(text));
            }
            Incoming::Shell(ShellNews::Changed) => self.tasks(),
            Incoming::Closed => self.closed = true,
        }
    }

    /// Takes in all that came meanwhile.
    fn take_waiting(&mut self) {
        while let Ok(incoming) = self.inbox.try_recv() {
            self.take(incoming);
        }
    }

    /// Tells Polybius which commands run in the background.
    fn tasks(&self) {
        let tasks: Vec<Value> = self
            .tools
            .shell
            .running()
            .into_iter()
            .map(|r| json!({ "task_id": r.id, "task_type": "local_bash", "description": r.description }))
            .collect();
        self.out.emit(&json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks, "session_id": self.config.session }));
    }

    /// One turn, from what began it until the model answers without a tool use (or fails).
    async fn turn(&mut self, first: Incoming) {
        let started = Instant::now();
        let names: Vec<String> = self.tools.specs().into_iter().map(|t| t.name).collect();
        self.out.emit(&json!({
            "type": "system",
            "subtype": "init",
            "session_id": self.config.session,
            "cwd": crate::work::view::WORKSPACE,
            "tools": names,
            "permissionMode": self.tools.mode,
        }));
        self.take(first);
        let mut used = Usage::default();
        let mut last = Usage::default();
        let mut window = None;
        let mut steps = 0u32;
        let mut tool_steps = 0usize;
        loop {
            self.take_waiting();
            let specs = self.tools.specs();
            let (mut answer, endpoint) = match self.ask(&specs).await {
                Ok(asked) => asked,
                Err(why) => {
                    self.result(&why, true, &used, &last, window, steps, started);
                    return;
                }
            };
            steps += 1;
            // (A window the catalog does not say is guessed; a usage the provider does not report, estimated.)
            window = Some(endpoint.window.unwrap_or(model::GUESSED_WINDOW));
            if answer.usage == Usage::default() {
                answer.usage.input = model::estimate(&self.system, &specs, &self.conversation.messages);
            }
            used.add(&answer.usage);
            last = answer.usage;
            self.model.clone_from(&endpoint.model);
            self.conversation.push(answer.message.clone());
            self.assistant(&answer);
            let uses: Vec<(String, String, Value)> = answer
                .message
                .tool_uses()
                .into_iter()
                .map(|(id, name, input)| (id.to_owned(), name.to_owned(), input.clone()))
                .collect();
            if uses.is_empty() {
                let mut text = answer.message.text();
                if answer.truncated {
                    text.push_str("\n\n(The answer was cut short: it reached the most the model may write at once.)");
                }
                self.result(&text, false, &used, &last, window, steps, started);
                return;
            }
            let mut results = Vec::new();
            tool_steps += uses.len();
            for (id, name, input) in uses {
                // (A workspace tool by the name Claude Code gives it; the plan's tool by its own.)
                let prefix = tools::workspace::prefix();
                let outcome = match name.strip_prefix(&prefix) {
                    Some(tool) => self.tools.run(tool, &input).await,
                    None if name == tools::PLAN => self.tools.run(&name, &input).await,
                    None => Outcome::error(format!("There is no tool {name}: use one of those you are given.")),
                };
                if name.strip_prefix(&prefix) == Some("todo_write") && !outcome.is_error {
                    self.conversation.set_todos(self.tools.todos.clone());
                }
                // (Its plan approved, the mode it switched to is kept, for a session that goes on later.)
                if self.conversation.mode.as_deref() != Some(self.tools.mode.as_str())
                    && self.tools.mode != self.config.permissions
                {
                    self.conversation.set_mode(&self.tools.mode);
                }
                let outcome = self.stamped(outcome);
                self.out.emit(&json!({
                    "type": "user",
                    "message": { "role": "user", "content": [{
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": outcome.text,
                        "is_error": outcome.is_error,
                    }] },
                    "parent_tool_use_id": null,
                    "session_id": self.config.session,
                }));
                results.push(Block::ToolResult { id, text: outcome.text, is_error: outcome.is_error, images: outcome.images });
            }
            self.conversation.push(Message { role: Role::User, content: results });
            if tool_steps >= MOST_STEPS {
                let text = format!(
                    "This turn used {tool_steps} tools, more than the {MOST_STEPS} a turn may: it ends here, its last step \
                     done. Say where the work stands, and go on in the next turn."
                );
                self.conversation.push(Message::user(format!("(Polybius ended your turn: {text})")));
                self.result(&text, false, &used, &last, window, steps, started);
                return;
            }
        }
    }

    /// A tool's result, stamped with the server's time (and the commands of the session gone quiet in the
    /// background), as Claude Code's hook stamps its own (see `whereabouts::tool_time`).
    fn stamped(&self, mut outcome: Outcome) -> Outcome {
        let quiet = crate::bash_gate::quiet_note(&json!({ "session_id": self.config.session }))
            .map(|note| format!("\n\n{note}"))
            .unwrap_or_default();
        outcome.text =
            format!("{}\n\n[{}, the server's time]{quiet}", outcome.text.trim_end(), crate::whereabouts::server_now());
        outcome
    }

    /// Asks the model, with the conversation as it is: tried again while it fails for a reason that passes (`ATTEMPTS`
    /// times, waiting `MOST_WAIT` in all at most), with a token asked anew once when the gateway refuses it, and once
    /// more with the conversation mended when the provider refuses what it holds (see `model::mend`); a conversation
    /// that does not fit, or cannot be mended, is told so that Polybius rolls the session over.
    async fn ask(&mut self, specs: &[model::ToolSpec]) -> Result<(model::Answer, Endpoint), String> {
        let mut fresh = false;
        let mut mended = false;
        let mut waited = std::time::Duration::ZERO;
        let mut attempt = 0;
        let last = loop {
            attempt += 1;
            let endpoint = self.endpoint(fresh).await?;
            // (A model whose window is not known: what would not fit the one guessed is not sent.)
            if endpoint.window.is_none() {
                let estimated = model::estimate(&self.system, specs, &self.conversation.messages);
                if estimated > model::GUESSED_WINDOW {
                    return Err(format!(
                        "{}: the conversation holds about {estimated} tokens, more than the {} this model is taken to \
                         read (its catalog does not say its window).",
                        model::OVERFLOW,
                        model::GUESSED_WINDOW
                    ));
                }
            }
            match model::ask(&self.client, &endpoint, &self.system, specs, &self.conversation.messages).await {
                Ok(answer) => return Ok((answer, endpoint)),
                Err(Failure::Overflow(why)) => return Err(format!("{}: {why}", model::OVERFLOW)),
                Err(Failure::Final { why, status: Some(400) }) if !mended => {
                    if !model::mend(&mut self.conversation.messages, &why) {
                        return Err(why);
                    }
                    mended = true;
                    self.conversation.rewrite();
                }
                Err(Failure::Final { why, status: Some(400) }) => {
                    return Err(format!("{}: {why}", model::UNREADABLE));
                }
                Err(Failure::Final { why, .. }) => return Err(why),
                Err(Failure::Token(why)) if fresh => return Err(why),
                Err(Failure::Token(_)) => fresh = true,
                Err(Failure::Passing { why, after }) => {
                    if attempt >= model::ATTEMPTS {
                        break why;
                    }
                    let wait = model::backoff(attempt, after);
                    if waited + wait > model::MOST_WAIT {
                        break why;
                    }
                    tokio::time::sleep(wait).await;
                    waited += wait;
                }
            }
        };
        Err(format!("{last} (tried {attempt} times, over {} s)", waited.as_secs()))
    }

    /// Where the model is reached now: the configuration's (in the tests), else as the server says (a token made anew
    /// when `fresh`).
    async fn endpoint(&self, fresh: bool) -> Result<Endpoint, String> {
        if let Some(fixed) = &self.config.endpoint {
            return Ok(fixed.clone());
        }
        let Some(workspace) = &self.tools.workspace else {
            return Err("Polybius's harness has no way to its model here (no workspace socket).".into());
        };
        let asked = json!({ "gate": "model", "fresh": fresh });
        let answer = workspace.ask(asked, Some(std::time::Duration::from_secs(30))).await?;
        if answer["ok"] != true {
            return Err(answer["text"].as_str().unwrap_or("Polybius gave no model to work with.").to_owned());
        }
        serde_json::from_value(answer["endpoint"].clone())
            .map_err(|e| format!("Polybius's answer about the model was unclear ({e})."))
    }

    /// Tells Polybius the model's answer, as Claude Code's `assistant` message.
    fn assistant(&self, answer: &model::Answer) {
        let content: Vec<Value> = answer
            .message
            .content
            .iter()
            .filter_map(|block| match block {
                Block::Text { text } => Some(json!({ "type": "text", "text": text })),
                Block::Thinking { text, .. } => Some(json!({ "type": "thinking", "thinking": text })),
                Block::ToolUse { id, name, input } => {
                    Some(json!({ "type": "tool_use", "id": id, "name": name, "input": input }))
                }
                _ => None,
            })
            .collect();
        let usage = &answer.usage;
        self.out.emit(&json!({
            "type": "assistant",
            "message": {
                "id": answer.id,
                "role": "assistant",
                "model": self.model,
                "content": content,
                "usage": {
                    "input_tokens": usage.input,
                    "cache_read_input_tokens": usage.cache_read,
                    "cache_creation_input_tokens": usage.cache_write,
                    "output_tokens": usage.output,
                },
            },
            "parent_tool_use_id": null,
            "session_id": self.config.session,
        }));
    }

    /// Tells Polybius the turn ended, as Claude Code's `result`: its last text or what went wrong, what the turn took,
    /// and the model's window (from its last request's context).
    #[allow(clippy::too_many_arguments)]
    fn result(
        &self,
        text: &str,
        is_error: bool,
        used: &Usage,
        last: &Usage,
        window: Option<u64>,
        steps: u32,
        started: Instant,
    ) {
        let mut event = json!({
            "type": "result",
            "subtype": if is_error { "error_during_execution" } else { "success" },
            "is_error": is_error,
            "result": text,
            "session_id": self.config.session,
            "num_turns": steps,
            "duration_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "usage": {
                "input_tokens": used.input,
                "cache_read_input_tokens": used.cache_read,
                "cache_creation_input_tokens": used.cache_write,
                "output_tokens": used.output,
            },
        });
        if let Some(window) = window
            && !self.model.is_empty()
        {
            event["modelUsage"] = json!({ self.model.clone(): {
                "inputTokens": last.input,
                "outputTokens": last.output,
                "cacheReadInputTokens": last.cache_read,
                "cacheCreationInputTokens": last.cache_write,
                "contextWindow": window,
            } });
        }
        self.out.emit(&event);
    }
}
