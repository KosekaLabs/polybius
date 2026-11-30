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
//! - **Its context:** before each request, the conversation is measured (the context its provider reported for the last
//!   request, with what was added since estimated; else all of it estimated, `model::estimate`), against the model's
//!   window (as its provider said it in an overflow's words, kept with the conversation; else as its catalog says it;
//!   else taken to be `model::GUESSED_WINDOW`, or the largest context its provider took): past the mark, it is
//!   compacted first (`compact`: its older messages replaced by their summary, its newest kept as they were), and once
//!   more, with fewer kept, when the provider says it does not fit after all; so a session never needs to be started
//!   anew for want of room. Each request asks the model to write no more than the room left. Polybius is told each
//!   compaction as Claude Code tells its own (`compact_boundary`, after a `status` of `compacting` while it runs, or a
//!   `status` of none with what went wrong when it failed), with what each summary's request took
//!   (`compact_usage`), and each request's usage as before, with the window in each turn's result. A compaction that
//!   fails at the mark ends nothing (the request goes as it is, the next step tries again); only one that fails when
//!   the provider says the conversation does not fit ends the turn (with Claude Code's words for a conversation too
//!   long, `model::OVERFLOW`).
//! - **Its conversation** is kept in the place's folder as it goes (`conversation`), and a resumed session loads it
//!   (compacted, as its last compaction left it).
//! - **Its model** is reached through Polybius's gateway: before each request, the server says where and with which
//!   token over the workspace tools' socket (`harness::native::gate`), so the session survives a restart of the server,
//!   and follows a model changed in its setup.

use std::{
    collections::HashMap,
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
    compact::{self, Marks, Tail},
    conversation::{Block, Compaction, Conversation, Message, Role},
    model::{self, Endpoint, Failure, Usage},
    prompt,
    tools::{self, Outcome, Tools, shell::ShellNews},
};

/// How many conversations of a place are kept besides the one under way.
const KEPT: usize = 5;

/// The most tool uses in one turn: past them, the turn ends, saying so.
const MOST_STEPS: usize = 200;

/// The most tool uses of one review (see `Agent::review`): past them, the reviewer is asked for its findings.
const REVIEW_STEPS: usize = 60;

/// What a reviewer is asked when it must answer now (its tools used up, or its context near its mark).
const REVIEW_NOW: &str = "Stop looking now: write your findings with what you read and ran so far, and say what you \
                          could not check.";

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
    // (Lines of its file it could not read are said to Polybius, for its log, and to the model, at the head of the
    // next message it takes in: what they held is missing.)
    let mut note = None;
    if !conversation.unread.is_empty() {
        let lines = conversation.unread.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
        let why = format!(
            "lines {lines} of this session's conversation file ({}) could not be read: what they held (messages, the plan, \
             a compaction) is left out of the conversation",
            path.display()
        );
        eprintln!("Polybius's harness: {why}.");
        out.emit(&json!({ "type": "system", "subtype": "harness_error", "error": why, "session_id": config.session }));
        note = Some(format!("(Polybius's harness: {why}. Ask about what is missing if it matters.)"));
    }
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
    let mut agent = Agent {
        config,
        conversation,
        tools,
        system,
        out,
        inbox,
        closed: false,
        client: model::client(),
        model: String::new(),
        measured: None,
        turn_from: 0,
        compacting_spent: Usage::default(),
        compacted_at: None,
        seen: HashMap::new(),
        unlimited: false,
        note,
    };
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
    /// The context its provider reported for the last request with its answer, in tokens, and how many of the
    /// conversation's messages it held (see `context`): none before the first, for a provider that reports none, and
    /// once the messages changed otherwise (mended, compacted).
    measured: Option<(u64, usize)>,
    /// Where the turn under way began in the conversation: a compaction keeps the messages that opened it, and the
    /// model's last message in it.
    turn_from: usize,
    /// What the requests that summarised the conversation took, since the turn last counted it.
    compacting_spent: Usage,
    /// About how many tokens the conversation held right after it was last compacted: it is not compacted again at the
    /// mark before it has grown by `compact::REGROWTH` (none after a compaction failed: the next step tries again).
    compacted_at: Option<u64>,
    /// The largest context each model's provider took in one request (its input and its answer), in tokens: a window
    /// its catalog does not say is at least that.
    seen: HashMap<String, u64>,
    /// Whether the provider refused the most a request asked its model to write (see `model::output_refused`): its
    /// requests ask for none from then on, as far as their API lets them (OpenAI's).
    unlimited: bool,
    /// What the harness itself has to tell the model (lines of its conversation's file it could not read), put at the
    /// head of the next message it takes in, never a turn of its own.
    note: Option<String>,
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
                let text = self.noted(text);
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
                let text = self.noted(text);
                self.conversation.push(Message::user(text));
            }
            Incoming::Shell(ShellNews::Changed) => self.tasks(),
            Incoming::Closed => self.closed = true,
        }
    }

    /// `text`, with the harness's note at its head, if it has one (then told: see `note`, and the conversation's lines
    /// it could not read, not told again once it is kept).
    fn noted(&mut self, text: String) -> String {
        let Some(note) = self.note.take() else { return text };
        self.conversation.told_unread();
        format!("{note}\n\n{text}")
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
        self.turn_from = self.conversation.messages.len();
        self.take(first);
        let mut used = Usage::default();
        let mut last = Usage::default();
        let mut window = None;
        let mut steps = 0u32;
        let mut tool_steps = 0usize;
        loop {
            self.take_waiting();
            let specs = self.tools.specs();
            let asked = self.ask(&specs).await;
            // (What summarising the conversation took counts with the turn's requests.)
            used.add(&std::mem::take(&mut self.compacting_spent));
            let (mut answer, endpoint) = match asked {
                Ok(asked) => asked,
                Err(why) => {
                    self.result(&why, true, &used, &last, window, steps, started);
                    return;
                }
            };
            steps += 1;
            // (A window the provider took more than is at least that; a usage the provider does not report, estimated.)
            let reported = answer.usage != Usage::default();
            if !reported {
                answer.usage.input = model::estimate(&self.system, &specs, &self.conversation.messages);
            }
            used.add(&answer.usage);
            last = answer.usage;
            self.model.clone_from(&endpoint.model);
            self.conversation.push(answer.message.clone());
            let held = answer.usage.input + answer.usage.cache_read + answer.usage.cache_write + answer.usage.output;
            self.measured = reported.then_some((held, self.conversation.messages.len()));
            if reported {
                let seen = self.seen.entry(endpoint.model.clone()).or_default();
                *seen = (*seen).max(held);
            }
            window = Some(self.window(&endpoint));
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
                    None if name == tools::REVIEW => self.review(&id, &input).await,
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

    /// Asks the model, with the conversation as it is: compacted first when it is past its mark (see `compact` and
    /// `weigh`), asking the model to write no more than the room left, tried again while it fails for a reason that
    /// passes (`model::ATTEMPTS` times, waiting `model::MOST_WAIT` in all at most), with a token asked anew once when
    /// the gateway refuses it, with no most once when the provider refuses the one asked (`model::output_refused`),
    /// once more with the conversation mended when the provider refuses what it holds (see `model::mend`), and once
    /// more compacted with the smallest tail when the provider says it does not fit after all (the window its words
    /// say, if they do, kept). Why it failed otherwise: a conversation that does not fit and cannot be compacted, that
    /// does not fit even compacted, or that cannot be mended, among the rest.
    async fn ask(&mut self, specs: &[model::ToolSpec]) -> Result<(model::Answer, Endpoint), String> {
        let mut fresh = false;
        let mut mended = false;
        let mut weighed = false;
        let mut overflowed = false;
        let mut retries = Retries::default();
        let last = loop {
            retries.attempt();
            let mut endpoint = self.endpoint(fresh).await?;
            if !weighed {
                weighed = true;
                self.weigh(&endpoint, specs).await;
            }
            endpoint.limit = self.room(&endpoint, self.context(specs));
            match model::ask(&self.client, &endpoint, &self.system, specs, &self.conversation.messages).await {
                Ok(answer) => return Ok((answer, endpoint)),
                Err(Failure::Overflow(why)) if !overflowed => {
                    overflowed = true;
                    self.learn_window(&endpoint, &why);
                    match self.compact(&endpoint, specs, Tail::Small).await {
                        Ok(true) => {}
                        Ok(false) => return Err(format!("{}: {why}", model::OVERFLOW)),
                        Err(failed) => {
                            return Err(format!("{}: {why} (and it could not be compacted: {failed})", model::OVERFLOW));
                        }
                    }
                }
                Err(Failure::Overflow(why)) => return Err(format!("{}: {why}", model::OVERFLOW)),
                Err(Failure::Final { why, status: Some(400) }) if !self.unlimited && model::output_refused(&why) => {
                    self.unlimited = true;
                }
                Err(Failure::Final { why, status: Some(400) }) if !mended => {
                    let before = self.conversation.messages.clone();
                    if !model::mend(&mut self.conversation.messages, &why) {
                        return Err(why);
                    }
                    mended = true;
                    self.measured = None;
                    self.conversation.mended_from(&before);
                }
                Err(Failure::Final { why, status: Some(400) }) => {
                    return Err(format!("{}: {why}", model::UNREADABLE));
                }
                Err(Failure::Final { why, .. }) => return Err(why),
                Err(Failure::Token(why)) if fresh => return Err(why),
                Err(Failure::Token(_)) => fresh = true,
                Err(Failure::Passing { why, after }) => {
                    if !retries.wait(after).await {
                        break why;
                    }
                }
            }
        };
        Err(retries.told(&last))
    }

    /// Compacts the conversation before a request when it is past its mark, and has grown by `compact::REGROWTH` since
    /// it was last compacted: with the normal tail, or the smallest when the normal one would leave it crowded. A
    /// compaction that fails ends nothing: it was told (`compact`), the request goes as it is, and the next step tries
    /// again (only a provider saying the conversation does not fit makes it count, see `ask`).
    async fn weigh(&mut self, endpoint: &Endpoint, specs: &[model::ToolSpec]) {
        let context = self.context(specs);
        let regrown = self.compacted_at.is_none_or(|after| context >= after + compact::REGROWTH);
        if context <= self.marks(endpoint).mark || !regrown {
            return;
        }
        if let Err(why) = self.compact(endpoint, specs, Tail::Normal).await {
            eprintln!("The conversation could not be compacted at its mark ({why}): it goes on as it is for now.");
        }
    }

    /// The window of the model at `endpoint`, in tokens: as its provider said it (`Conversation::windows`), else as its
    /// catalog says it, else `model::GUESSED_WINDOW`, or the largest context its provider took when that is more.
    fn window(&self, endpoint: &Endpoint) -> u64 {
        if let Some(stated) = self.conversation.windows.get(&endpoint.model) {
            return *stated;
        }
        endpoint.window.unwrap_or_else(|| model::GUESSED_WINDOW.max(self.seen.get(&endpoint.model).copied().unwrap_or(0)))
    }

    /// The marks of the model at `endpoint` (see `compact::Marks`), with the lower mark Polybius set, if any.
    fn marks(&self, endpoint: &Endpoint) -> Marks {
        Marks::new(self.window(endpoint), self.config.compact_at)
    }

    /// The most the next request to `endpoint` may ask its model to write, when the conversation holds `context`
    /// tokens (`compact::Marks::room`): none when its provider refused a most (an OpenAI-compatible server whose model
    /// writes less than asked: its own most then holds).
    fn room(&self, endpoint: &Endpoint, context: u64) -> Option<u64> {
        if self.unlimited && endpoint.api == model::Api::OpenAi {
            return None;
        }
        Some(self.marks(endpoint).room(context, model::most_output(endpoint)))
    }

    /// Keeps the window an overflow's words (`why`) say the model at `endpoint` has, if they say one.
    fn learn_window(&mut self, endpoint: &Endpoint, why: &str) {
        if let Some(window) = model::stated_window(why) {
            self.conversation.set_window(&endpoint.model, window);
        }
    }

    /// About how many tokens the conversation holds now, with the system prompt and the tools (`specs`): what its
    /// provider reported for the last request with its answer, and what was added since (the tools' results, messages
    /// sent in) estimated; else all of it estimated (see `measured`).
    fn context(&self, specs: &[model::ToolSpec]) -> u64 {
        let messages = &self.conversation.messages;
        match self.measured {
            Some((held, upto)) if upto <= messages.len() => held + model::estimate("", &[], &messages[upto..]),
            _ => model::estimate(&self.system, specs, messages),
        }
    }

    /// Compacts the conversation for the model at `endpoint` (see `compact`), its tail as `tail` says (the smallest,
    /// whatever it says, when a normal one would leave it crowded): the messages before the tail summarised, the
    /// conversation the summary, the messages that opened the turn under way and the tail, kept as a line of its file,
    /// and Polybius told (a `status` of `compacting` as it begins, `compact_boundary` once done, as Claude Code tells
    /// its own; a `status` of none with why, if it failed). Whether it was compacted: not when there is nothing before
    /// the tail, nor, at the mark, when what is before it is too little to be worth it (`compact::LEAST_REPLACED`).
    /// Why it could not be, when it failed (the conversation is then as it was).
    async fn compact(&mut self, endpoint: &Endpoint, specs: &[model::ToolSpec], tail: Tail) -> Result<bool, String> {
        let before = self.context(specs);
        let marks = self.marks(endpoint);
        let base = model::estimate(&self.system, specs, &[]);
        let messages = &self.conversation.messages;
        let held = model::estimate("", &[], messages);
        let keep_from = compact::keep_from(messages, self.turn_from);
        let Some(mut at) = compact::cut(messages, marks.tail(base, held, tail), keep_from) else { return Ok(false) };
        let mut tail = tail;
        let kept = |at: usize| messages[at..].iter().map(compact::size).sum::<u64>();
        if tail == Tail::Normal && marks.crowded(base + compact::SUMMARY_OUTPUT + kept(at)) {
            tail = Tail::Small;
            at = compact::cut(messages, marks.tail(base, held, tail), keep_from).unwrap_or(at);
        }
        let opening = compact::opening(messages, self.turn_from, at);
        let older: Vec<Message> =
            messages[..opening.start].iter().chain(&messages[opening.end..at]).cloned().collect();
        if older.is_empty() || (tail == Tail::Normal && older.iter().map(compact::size).sum::<u64>() < compact::LEAST_REPLACED) {
            return Ok(false);
        }
        self.out
            .emit(&json!({ "type": "system", "subtype": "status", "status": "compacting", "session_id": self.config.session }));
        let made = self.compacted(endpoint, specs, &older, opening, at, before).await;
        if let Err(why) = &made {
            self.compacted_at = None;
            self.out.emit(&json!({
                "type": "system",
                "subtype": "status",
                "status": null,
                "compact_error": why,
                "session_id": self.config.session,
            }));
        }
        made.map(|()| true)
    }

    /// The compaction itself (see `compact`): `older` summarised, the conversation kept as the summary, the messages
    /// of `opening` and those from `at` on, and Polybius told it is done (`before`: the context before, in tokens).
    async fn compacted(
        &mut self,
        endpoint: &Endpoint,
        specs: &[model::ToolSpec],
        older: &[Message],
        opening: std::ops::Range<usize>,
        at: usize,
        before: u64,
    ) -> Result<(), String> {
        let summary = self.summarise(endpoint, specs, older).await?;
        let requests = self.open_requests().await;
        let replaced = older.len();
        let first = compact::summary_message(
            &summary,
            replaced,
            &crate::whereabouts::server_now(),
            &self.conversation.todos,
            requests.as_deref(),
        );
        let compaction = Compaction {
            at: crate::db::now(),
            replaced,
            before_tokens: before,
            summary: first.text(),
            from: at,
            opening: self.conversation.messages[opening.clone()].to_vec(),
        };
        self.conversation.compacted(compaction)?;
        // (The turn under way begins right after the summary: with the messages that opened it, kept there, or, when
        // the cut came before it, where it now is in the tail.)
        self.turn_from = if opening.is_empty() { 1 + self.turn_from.saturating_sub(at) } else { 1 };
        self.measured = None;
        let after = self.context(specs);
        self.compacted_at = Some(after);
        self.out.emit(&json!({
            "type": "system",
            "subtype": "compact_boundary",
            "session_id": self.config.session,
            "compact_metadata": { "trigger": "auto", "pre_tokens": before, "post_tokens": after },
        }));
        Ok(())
    }

    /// The requests open for the agent, as the server lists them (`{"gate":"requests"}` over the workspace tools'
    /// socket), written for the summary's message (`context::open_requests`): none when they could not be asked.
    async fn open_requests(&self) -> Option<String> {
        let workspace = self.tools.workspace.as_ref()?;
        let answer = workspace.ask(json!({ "gate": "requests" }), Some(std::time::Duration::from_secs(10))).await;
        match answer {
            Ok(answer) if answer["ok"] == true => {
                Some(crate::context::open_requests(answer["requests"].as_array().map(Vec::as_slice).unwrap_or_default()))
            }
            Ok(answer) => {
                eprintln!("Polybius did not list the requests open for the summary: {}", answer["text"]);
                None
            }
            Err(why) => {
                eprintln!("Polybius could not be asked the requests open for the summary: {why}");
                None
            }
        }
    }

    /// The summary of the conversation for its compaction, by the model at `endpoint`: asked with the conversation as
    /// it is when it leaves room for one (`summary_in_place`, its cache reused); else, or when its provider says it does
    /// not fit after all, of `older` (the messages before the tail) written out (`summary_written`).
    async fn summarise(&mut self, endpoint: &Endpoint, specs: &[model::ToolSpec], older: &[Message]) -> Result<String, String> {
        let asking = model::estimate("", &[], &[Message::user(compact::IN_PLACE)]);
        let context = self.context(specs) + asking;
        if self.marks(endpoint).fits(context, compact::SUMMARY_ROOM) {
            match self.summary_in_place(endpoint, specs, context).await {
                Ok(summary) => return Ok(summary),
                Err(Failure::Overflow(why)) => self.learn_window(endpoint, &why),
                Err(Failure::Passing { why, .. } | Failure::Token(why) | Failure::Final { why, .. }) => return Err(why),
            }
        }
        self.summary_written(endpoint, older).await
    }

    /// The summary asked with the conversation exactly as it is sent (the same system prompt, tools and thinking, so
    /// its provider reads it from its cache) and `compact::IN_PLACE` at its end, when it holds `context` tokens so;
    /// asked again shorter when it was cut short, twice at most.
    async fn summary_in_place(&mut self, endpoint: &Endpoint, specs: &[model::ToolSpec], context: u64) -> Result<String, Failure> {
        let room = self.room(endpoint, context);
        let mut asked = compact::in_place(endpoint, room.unwrap_or(compact::SUMMARY_OUTPUT));
        // (A provider that refused a most is asked none: see `room`.)
        if room.is_none() {
            asked.limit = None;
        }
        let system = self.system.clone();
        let mut ask = compact::IN_PLACE.to_owned();
        let mut most = asked.limit.unwrap_or(compact::SUMMARY_OUTPUT);
        for _ in 0..3 {
            let mut messages = self.conversation.messages.clone();
            messages.push(Message::user(ask.clone()));
            if let Some(summary) = self.summary_request(&asked, &system, specs, &messages).await? {
                return Ok(summary);
            }
            most /= 2;
            ask = compact::shorter(compact::IN_PLACE, most);
        }
        Err(cut_short())
    }

    /// The summary of `older`, the messages before the tail, written out, by the model at `endpoint`: in one request
    /// when they fit its window, else in parts, then the parts' summaries together (see `summary_in_parts`). When the
    /// provider says a request does not fit after all (the parts are measured by an estimate), the parts are made
    /// smaller, twice at most.
    async fn summary_written(&mut self, endpoint: &Endpoint, older: &[Message]) -> Result<String, String> {
        let marks = self.marks(endpoint);
        let mut budget = marks.mark.saturating_sub(compact::overhead()).max(compact::RESULT_CHARS as u64);
        let mut halved = 0;
        loop {
            match self.summary_in_parts(endpoint, older, budget).await {
                Ok(summary) => return Ok(summary),
                Err(Failure::Overflow(why)) if halved < 2 => {
                    self.learn_window(endpoint, &why);
                    halved += 1;
                    budget /= 2;
                }
                Err(
                    Failure::Passing { why, .. } | Failure::Token(why) | Failure::Overflow(why) | Failure::Final { why, .. },
                ) => {
                    return Err(why);
                }
            }
        }
    }

    /// The summary of `older` written out in parts of at most `budget` tokens (`compact::chunks`): one part summarised
    /// whole; more, each summarised, then their summaries made one, in groups that fit while they do not all fit one
    /// request.
    async fn summary_in_parts(&mut self, endpoint: &Endpoint, older: &[Message], budget: u64) -> Result<String, Failure> {
        let parts = compact::chunks(older, budget);
        if let [whole] = parts.as_slice() {
            return self.summary_of(endpoint, compact::whole(whole)).await;
        }
        let mut summaries = Vec::with_capacity(parts.len());
        for (n, part) in parts.iter().enumerate() {
            summaries.push(self.summary_of(endpoint, compact::part(n + 1, parts.len(), part)).await?);
        }
        loop {
            let groups = compact::groups(&summaries, budget);
            if groups.len() <= 1 {
                return self.summary_of(endpoint, compact::merge(&summaries)).await;
            }
            if groups.len() >= summaries.len() {
                let why = "the summaries of the conversation's parts are each too long to be made one".to_owned();
                return Err(Failure::Final { why, status: None });
            }
            let mut fewer = Vec::with_capacity(groups.len());
            for group in groups {
                fewer.push(self.summary_of(endpoint, compact::merge(&group)).await?);
            }
            summaries = fewer;
        }
    }

    /// One summary of the conversation written out, asked with `text` (see `compact::SYSTEM`) of the model at
    /// `endpoint`, with no tools and no thinking (`compact::summarising`); asked again shorter when it was cut short,
    /// twice at most.
    async fn summary_of(&mut self, endpoint: &Endpoint, text: String) -> Result<String, Failure> {
        let request = model::estimate(compact::SYSTEM, &[], &[Message::user(text.as_str())]);
        let room = self.room(endpoint, request);
        let mut asked = compact::summarising(endpoint, room.unwrap_or(compact::SUMMARY_OUTPUT));
        if room.is_none() {
            asked.limit = None;
        }
        let mut ask = text.clone();
        let mut most = asked.limit.unwrap_or(compact::SUMMARY_OUTPUT);
        for _ in 0..3 {
            if let Some(summary) = self.summary_request(&asked, compact::SYSTEM, &[], &[Message::user(ask.as_str())]).await? {
                return Ok(summary);
            }
            most /= 2;
            ask = compact::shorter(&text, most);
        }
        Err(cut_short())
    }

    /// One request for a summary, at `endpoint` as it is asked (`compact::in_place`, `compact::summarising`): tried
    /// again while it fails for a reason that passes, with a token asked anew once when the gateway refuses it (the
    /// same model asked, whatever the server says meanwhile). Its text, or none when it was cut short (it reached the
    /// most it was let write: no summary). What it took counts with the turn (`compacting_spent`), and is told to
    /// Polybius at once (`compact_usage`), for the agent's usage.
    async fn summary_request(
        &mut self,
        endpoint: &Endpoint,
        system: &str,
        specs: &[model::ToolSpec],
        messages: &[Message],
    ) -> Result<Option<String>, Failure> {
        let mut asked = endpoint.clone();
        let mut fresh = false;
        let mut retries = Retries::default();
        loop {
            retries.attempt();
            match model::ask(&self.client, &asked, system, specs, messages).await {
                Ok(answer) => {
                    let mut usage = answer.usage;
                    if usage == Usage::default() {
                        usage.input = model::estimate(system, specs, messages);
                        usage.output = model::estimate("", &[], std::slice::from_ref(&answer.message));
                    }
                    self.compacting_spent.add(&usage);
                    self.out.emit(&json!({
                        "type": "system",
                        "subtype": "compact_usage",
                        "message_id": answer.id,
                        "model": asked.model,
                        "usage": {
                            "input_tokens": usage.input,
                            "cache_read_input_tokens": usage.cache_read,
                            "cache_creation_input_tokens": usage.cache_write,
                            "output_tokens": usage.output,
                        },
                        "session_id": self.config.session,
                    }));
                    if answer.truncated {
                        return Ok(None);
                    }
                    // (A tool used all the same, where the API could not be told none may be, is not run: its text
                    // is the summary.)
                    let summary = answer.message.text().trim().to_owned();
                    if summary.is_empty() {
                        return Err(Failure::Final { why: "the model wrote no summary".into(), status: None });
                    }
                    return Ok(Some(summary));
                }
                Err(Failure::Token(_)) if !fresh => {
                    fresh = true;
                    let renewed = self.endpoint(true).await.map_err(|why| Failure::Final { why, status: None })?;
                    asked.token = renewed.token;
                    asked.url = renewed.url;
                }
                Err(Failure::Passing { why, after }) => {
                    if !retries.wait(after).await {
                        return Err(Failure::Final { why: retries.told(&why), status: None });
                    }
                }
                Err(failure) => return Err(failure),
            }
        }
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
        self.assistant_in(answer, None);
    }

    /// The same, for the subagent the tool use `parent` started, when it is one's (a reviewer's: see `review`).
    fn assistant_in(&self, answer: &model::Answer, parent: Option<&str>) {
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
            "parent_tool_use_id": parent,
            "session_id": self.config.session,
        }));
    }

    /// The review the model asked for with its reviewer's tool (`tools::REVIEW`), as the tool's result: its findings.
    /// Polybius is asked first, as Claude Code's hook asks it before a subagent (`{"gate":"subagent"}`), so it counts
    /// against the agent's limit and, once its findings are told, as a subagent that ran to its end: the review a task
    /// needs before it is closed (see `tasks`). A review refused or not done is the tool's error, and counts as none.
    async fn review(&mut self, id: &str, input: &Value) -> Outcome {
        let Ok(prompt) = tools::text_arg(input, "prompt") else {
            return Outcome::error("`prompt` is missing: say what the task asked, what you changed and what to check.");
        };
        if let Some(workspace) = &self.tools.workspace {
            let asked = workspace.ask(json!({ "gate": "subagent", "tool_use_id": id }), Some(std::time::Duration::from_secs(20)));
            match asked.await {
                Ok(answer) if answer["ok"] == false => {
                    return Outcome::error(answer["text"].as_str().unwrap_or("Polybius refused this review."));
                }
                Ok(_) => {}
                Err(why) => eprintln!("Polybius could not be asked about this review ({why}): it starts."),
            }
        }
        match self.reviewed(id, &prompt).await {
            Ok(found) => Outcome::ok(format!("The reviewer's findings:\n\n{found}")),
            Err(why) => Outcome::error(format!("The review could not be done: {why}")),
        }
    }

    /// A review, its own short loop: the same model through the same gateway, a fresh conversation that begins with
    /// `prompt`, and only the tools that read (`tools::REVIEWING`, in plan mode with nobody to ask, so a command that
    /// would change anything is refused); each of its steps told to Polybius as the subagent of the tool use `parent`'s.
    /// It ends when the reviewer answers without a tool, or once it used `REVIEW_STEPS` tools or neared its mark: then
    /// it is asked for its findings (its tools still listed, as Anthropic's API wants them beside their uses, but each
    /// use answered that none is left), twice at most. Its findings, or why it could not be done.
    async fn reviewed(&mut self, parent: &str, prompt: &str) -> Result<String, String> {
        let tmp = self.config.tmp.clone().unwrap_or_else(|| PathBuf::from("/tmp"));
        let session = format!("{}-review-{parent}", self.config.session);
        let caller = super::permissions::Caller::Native;
        let (mut reviewing, _news) = Tools::new(&session, &tmp, self.config.home.clone(), "plan", caller, None, None);
        let prefix = tools::workspace::prefix();
        let specs: Vec<model::ToolSpec> = reviewing
            .specs()
            .into_iter()
            .filter(|spec| spec.name.strip_prefix(&prefix).is_some_and(|name| tools::REVIEWING.contains(&name)))
            .collect();
        let system = prompt::reviewer();
        let mut messages = vec![Message::user(prompt)];
        let (mut used, mut mark, mut told_now) = (0, None, 0);
        loop {
            let context = model::estimate(&system, &specs, &messages);
            let now = used >= REVIEW_STEPS || mark.is_some_and(|mark: u64| context * 4 > mark * 3);
            if now {
                messages.push(Message::user(REVIEW_NOW));
                told_now += 1;
            }
            let (answer, endpoint) = self.review_ask(&system, &specs, &messages).await?;
            mark = Some(self.marks(&endpoint).mark);
            self.assistant_in(&answer, Some(parent));
            messages.push(answer.message.clone());
            let uses: Vec<(String, String, Value)> = answer
                .message
                .tool_uses()
                .into_iter()
                .map(|(id, name, input)| (id.to_owned(), name.to_owned(), input.clone()))
                .collect();
            let found = answer.message.text();
            if uses.is_empty() || told_now >= 2 {
                return if found.trim().is_empty() { Err("the reviewer wrote no findings".into()) } else { Ok(found) };
            }
            let mut results = Vec::new();
            for (id, name, input) in uses {
                used += 1;
                let outcome = match name.strip_prefix(&prefix) {
                    _ if now => Outcome::error(REVIEW_NOW),
                    Some(tool) if tools::REVIEWING.contains(&tool) => reviewing.run(tool, &input).await,
                    _ => Outcome::error(format!("There is no tool {name}: you only read (file_read, file_glob, file_grep, shell).")),
                };
                self.out.emit(&json!({
                    "type": "user",
                    "message": { "role": "user", "content": [{
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": outcome.text,
                        "is_error": outcome.is_error,
                    }] },
                    "parent_tool_use_id": parent,
                    "session_id": self.config.session,
                }));
                results.push(Block::ToolResult { id, text: outcome.text, is_error: outcome.is_error, images: outcome.images });
            }
            messages.push(Message { role: Role::User, content: results });
        }
    }

    /// Asks the model for a reviewer (see `reviewed`): tried again while it fails for a reason that passes, with a token
    /// asked anew once when the gateway refuses it; its answer and where it was asked, or why it failed.
    async fn review_ask(
        &mut self,
        system: &str,
        specs: &[model::ToolSpec],
        messages: &[Message],
    ) -> Result<(model::Answer, Endpoint), String> {
        let mut fresh = false;
        let mut retries = Retries::default();
        loop {
            retries.attempt();
            let mut endpoint = self.endpoint(fresh).await?;
            endpoint.limit = self.room(&endpoint, model::estimate(system, specs, messages));
            match model::ask(&self.client, &endpoint, system, specs, messages).await {
                Ok(answer) => return Ok((answer, endpoint)),
                Err(Failure::Token(_)) if !fresh => fresh = true,
                Err(Failure::Passing { why, after }) => {
                    if !retries.wait(after).await {
                        return Err(retries.told(&why));
                    }
                }
                Err(Failure::Token(why) | Failure::Overflow(why) | Failure::Final { why, .. }) => return Err(why),
            }
        }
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

/// Why a compaction failed whose summary was cut short each time it was asked, shorter each time.
fn cut_short() -> Failure {
    let why = "the summary was cut short each time it was asked, however short it was asked to be".to_owned();
    Failure::Final { why, status: None }
}

/// How a request is tried again while it fails for a reason that passes: `model::ATTEMPTS` times at most, waiting
/// between them as `model::backoff` says, `model::MOST_WAIT` in all at most.
#[derive(Default)]
struct Retries {
    tried: u32,
    waited: std::time::Duration,
}

impl Retries {
    /// It is tried (once more).
    fn attempt(&mut self) {
        self.tried += 1;
    }

    /// Waits before it is tried again, after it failed for a reason that passes (the provider said to wait `after`):
    /// whether it is to be tried again (not once it was tried enough, or waited enough).
    async fn wait(&mut self, after: Option<std::time::Duration>) -> bool {
        if self.tried >= model::ATTEMPTS {
            return false;
        }
        let wait = model::backoff(self.tried, after);
        if self.waited + wait > model::MOST_WAIT {
            return false;
        }
        tokio::time::sleep(wait).await;
        self.waited += wait;
        true
    }

    /// Why it failed in the end (`last`), with how often and how long it was tried.
    fn told(&self, last: &str) -> String {
        format!("{last} (tried {} times, over {} s)", self.tried, self.waited.as_secs())
    }
}
