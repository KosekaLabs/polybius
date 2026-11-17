//! The harness layer. Polybius sits on top of terminal coding harnesses, which give models good tools for code (and
//! models work best in their own): Claude Code today, OpenCode next (the default for models through an API and local
//! ones), others later. Every harness runs through one interface, `Harness`, so what belongs to Polybius (resident
//! sessions, their limits and stuck detection, safe points, Stop, slots, the build slot, landing and signing commits,
//! the agents' memory and the workspace) is written once, above them, and reads `HarnessEvent`, never a harness's own
//! words.
//!
//! A driver does three things:
//! - `launch`: what a session needs in the agent's container (its program and the folder it is in, its environment,
//!   its command line), from a `SessionSpec`, which names no harness;
//! - `protocol`: for each of its processes, what Polybius writes on its input (a message, or Polybius's own word) and
//!   what each line of its output means (`HarnessEvent`);
//! - `kind`: which it is, for the settings and Polybius's words ("Claude Code answered with an error").
//!
//! The process itself is Polybius's: `resident` spawns and keeps a session, `jobs::follow` a piece of work run once.
//! The container is the same for every harness (`work::view`); a driver adds only its own program and environment.
//! Each agent's harness, provider, model and effort are a setting (`setting`). OpenCode (`opencode`) speaks the Agent
//! Client Protocol (`acp`), and reaches its models through Polybius's gateway (`gateway`), with the workspace's
//! providers (`providers`).

pub mod acp;
pub mod claude_code;
pub mod opencode;
pub mod setting;

use std::{ffi::OsString, path::PathBuf};

/// The harnesses Polybius knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    ClaudeCode,
    OpenCode,
}

impl Kind {
    /// Every harness, in the order the settings list them.
    pub const ALL: [Kind; 2] = [Kind::ClaudeCode, Kind::OpenCode];

    /// How the setting keeps it.
    pub fn id(self) -> &'static str {
        match self {
            Kind::ClaudeCode => "claude-code",
            Kind::OpenCode => "opencode",
        }
    }

    /// Its name, as people read it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::ClaudeCode => "Claude Code",
            Kind::OpenCode => "OpenCode",
        }
    }

    /// The harness kept as `id`, if it is one.
    pub fn of(id: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.id() == id.trim())
    }

    /// Whether Polybius can run it.
    pub fn ready(self) -> bool {
        match self {
            Kind::ClaudeCode => true,
            Kind::OpenCode => opencode::READY,
        }
    }
}

/// A harness, as Polybius runs it.
pub trait Harness: Send + Sync {
    /// Which harness it is.
    fn kind(&self) -> Kind;

    /// How a session of it starts in the agent's container, or why it cannot.
    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String>;

    /// The protocol of one of its processes (`resident`: a session kept between messages, which takes them as they
    /// come; otherwise a piece of work run once, given what it is asked on its input).
    fn protocol(&self, resident: bool) -> Box<dyn Protocol>;
}

/// What goes into one of a harness's processes, and what comes out, in Polybius's terms. A harness that speaks over its
/// input as well as its output (ACP: a handshake, answers to its requests) says so (`duplex`), and has more to write
/// than its messages: what it writes first (`opening`), what comes of each line read or message given (`outgoing`), and
/// events of its own making (`noted`: a turn that begins as its prompt is written).
pub trait Protocol: Send {
    /// What is written on its input for a message, or Polybius's own word (all of it: a resident session's line, with
    /// its end). A duplex harness may hold it (until its session is ready, or its turn ends): nothing is written then.
    fn input(&mut self, text: &str) -> Vec<u8>;

    /// What one line it wrote on its output means: nothing for a line that is no event of its (a warning, say).
    fn read(&mut self, line: &str) -> Vec<HarnessEvent>;

    /// What is written first, as its process starts, before any message (a handshake): nothing for most.
    fn opening(&mut self) -> Vec<u8> {
        Vec::new()
    }

    /// What is to be written now, after a line read (an answer to its request, the handshake's next step, the messages
    /// held until its turn ended): taken.
    fn outgoing(&mut self) -> Vec<u8> {
        Vec::new()
    }

    /// Events of its own making since last asked, not read from its output (a turn begun as `input` wrote its prompt):
    /// taken.
    fn noted(&mut self) -> Vec<HarnessEvent> {
        Vec::new()
    }

    /// What is written to answer one of its requests (`HarnessEvent::Ask`, by its id), as Polybius decided it.
    fn answer(&mut self, _ask: &str, _allowed: bool) -> Vec<u8> {
        Vec::new()
    }

    /// What stops its turn under way without ending its process: nothing if it has no such word.
    fn cancel(&mut self) -> Vec<u8> {
        Vec::new()
    }

    /// Whether it speaks over its input too: its input then stays open through a piece of work run once (until its turn
    /// ends), else it is closed once what it is asked is written.
    fn duplex(&self) -> bool {
        false
    }

    /// Whether nothing more is to come of it (its handshake failed, or its one turn ended): its process is ended then.
    fn ended(&self) -> bool {
        false
    }
}

/// What a session needs, named in Polybius's terms, whatever harness runs it.
pub struct SessionSpec<'a> {
    /// Its container's view (see `work::view`): where the harness finds the agent's own folder, among the rest.
    pub view: &'a crate::work::view::View,
    /// The place's own folder on the server, outside the agent's (`Layout::session`), where a harness keeps what is the
    /// place's (its configuration for the session, its sessions' data).
    pub folder: &'a std::path::Path,
    /// The harness's session it carries on (`resuming`), or the id the new one takes.
    pub session: &'a str,
    pub resuming: bool,
    /// Whether it is kept between messages (`resident`), or runs once.
    pub resident: bool,
    /// What the agent may do on its own (Polybius's permission mode, see `agents::PERMISSIONS`).
    pub permissions: &'a str,
    /// What the agent is told after the harness's own instructions (see `work::system_prompt`).
    pub system: &'a str,
    /// The model and the effort chosen for the agent, if any (the harness's own default otherwise).
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    /// Where what its permission mode would ask about is asked (the conversation); none: it is refused.
    pub desk: Option<&'a crate::approvals::Desk>,
    /// The workspace tools, when the piece of work has them.
    pub tools: Option<&'a crate::agent_tools::Tools>,
}

/// How a session of a harness starts in the agent's container: what the driver adds to the container Polybius makes.
pub struct Launch {
    /// Folders of the harness's own, bound read only where they are (its program's).
    pub binds: Vec<PathBuf>,
    /// What else of the server it is given, each where the container shows it (its configuration and data folders over
    /// the agent's home), after the view's own.
    pub mounts: Vec<crate::work::view::Bind>,
    /// Its environment, set after Polybius's own.
    pub env: Vec<(&'static str, OsString)>,
    /// Its program, and its command line.
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// What a harness's process says as it works, in Polybius's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEvent {
    /// A turn began, for a message or by itself (Claude Code's `init`). The first one means its session began.
    Began,
    /// A message sent in was taken, into a turn of its own or the one under way.
    Taken,
    /// It is thinking (a thought of its own, streamed): it shows it alive, at work on its turn.
    Thinking,
    /// It asks to be allowed to do something (its own permission request, see `Ask`): answered through the protocol's
    /// `answer`.
    Ask(Ask),
    /// A tool use: its own (`own`), or a subagent's; with the use's id, when the harness gives one.
    Tool { id: Option<String>, kind: ToolKind, own: bool },
    /// One of its own tool uses ended: its result came back.
    ToolDone { id: Option<String> },
    /// Something of its subagents' (their tasks), beside the subagent tool's uses and results.
    Subagent(SubagentEvent),
    /// Its background tasks changed: whether any still runs.
    Background { running: bool },
    /// A request of its own (never a subagent's) reported the context it held, in tokens (see `rollover`).
    Usage { context: u64 },
    /// A turn's end said the window its model works in, in tokens (see `rollover`).
    Window { tokens: u64 },
    /// A turn's end: its answer (as the harness gave it), and whether it failed.
    Result { text: String, is_error: bool },
    /// Anything else it said: it shows it alive, and means nothing more.
    Other,
}

/// A harness's request to be allowed to do something, as Polybius decides it (a subagent by the agent's limit, see
/// `subagents`; anything else by the people, see `approvals`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// Its id, to answer it with.
    pub id: String,
    /// The id of the tool call it is about, when the harness gives one.
    pub call: Option<String>,
    /// What it asks to do.
    pub kind: ToolKind,
    /// The same, as a tool's name and input in the words the approvals know (Claude Code's: `Bash` and its `command`,
    /// `Edit` and its `file_path`…), so its card reads the same whatever the harness.
    pub tool: String,
    pub input: serde_json::Value,
}

impl Ask {
    /// Whether it asks to start a subagent.
    pub fn subagent(&self) -> bool {
        matches!(self.kind, ToolKind::Subagent { .. })
    }
}

/// What a harness says of its subagents' tasks, as `subagents` counts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentEvent {
    /// A subagent started: the id of the tool use that asked for it, its task's id, and whether it runs in the
    /// background (its tool answers at once, and it goes on until its task ends).
    Started { id: String, task: Option<String>, background: bool },
    /// A task ended (a subagent's, or another): by its tool use's id, or its own.
    Ended { id: Option<String>, task: Option<String> },
}

/// What a tool use is, whatever harness names it: a step reads the same whatever the harness (see `jobs::step`).
/// Each holds what its words show, trimmed, as the harness gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolKind {
    /// Reading a file.
    Read { path: String },
    /// Changing a file (a notebook too).
    Edit { path: String },
    /// Writing a file anew.
    Write { path: String },
    /// Running a command.
    Shell { command: String },
    /// Searching files for a pattern.
    Search { pattern: String },
    /// Looking for files by name.
    Find { pattern: String },
    /// Reading a page on the web.
    Fetch { url: String },
    /// Searching the web.
    WebSearch { query: String },
    /// Handing work to a subagent.
    Subagent { description: String },
    /// Planning the work: what is under way now, if anything.
    Plan { doing: Option<String> },
    /// Watching a command it left running.
    Watch,
    /// Stopping a command it left running.
    StopCommand,
    /// Using a skill.
    Skill { name: String },
    /// Looking up its tools.
    ToolSearch,
    /// A tool of an MCP server: the server's name, and the tool's.
    Mcp { server: String, tool: String },
    /// Any other tool, by its name (none: it works).
    Other { name: String },
}

/// What Polybius answers a harness's own request (`HarnessEvent::Ask`) in `place`, for the agent `agent`: a subagent as
/// the agent's limit allows (see `subagents`), anything else as the people decide in the conversation (`desk`, see
/// `approvals`), refused when nobody can be asked (bypass, which asks about nothing but subagents).
pub async fn decide(
    state: &crate::AppState,
    agent: polybius_protocol::Id,
    place: crate::jobs::Place,
    desk: Option<&crate::approvals::Asking>,
    ask: &Ask,
) -> bool {
    if ask.subagent() {
        let request = serde_json::json!({ "tool_use_id": ask.call });
        return crate::subagents::decide(state, agent, Some(place), &request).await["ok"] == true;
    }
    match desk {
        Some(desk) => desk.ask(&ask.tool, &ask.input).await.is_ok(),
        None => false,
    }
}

/// Who decides a harness's own requests in one piece of work run once (see `decide`).
#[derive(Clone)]
pub struct Answers {
    pub state: crate::AppState,
    pub agent: polybius_protocol::Id,
    pub place: crate::jobs::Place,
    pub desk: Option<crate::approvals::Asking>,
}

impl Answers {
    /// Whether `ask` is allowed (see `decide`).
    pub async fn decide(&self, ask: &Ask) -> bool {
        decide(&self.state, self.agent, self.place, self.desk.as_ref(), ask).await
    }
}

/// The harness the agent `me` works through (its setting, see `setting`), set up: Claude Code runs the program the
/// agent's configuration names; OpenCode, with the agent's provider and model, or why it cannot.
pub async fn driver(
    state: &crate::AppState,
    me: polybius_protocol::Id,
    agent: &crate::agents::Agent,
) -> Result<Box<dyn Harness>, String> {
    let choice = setting::of(&state.db, Some(me)).await;
    match (choice.kind(), &agent.backend) {
        (Kind::ClaudeCode, crate::agents::Backend::ClaudeCode { bin, .. }) => Ok(Box::new(claude_code::ClaudeCode::find(bin)?)),
        (Kind::ClaudeCode, _) => Err("not Claude Code".into()),
        (Kind::OpenCode, _) => {
            let program = opencode::OpenCode::find()?;
            let setup = opencode::setup(state, me, &choice).await?;
            Ok(Box::new(opencode::OpenCode::new(program, setup)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harnesses_by_their_ids() {
        for kind in Kind::ALL {
            assert_eq!(Kind::of(kind.id()), Some(kind));
        }
        assert_eq!(Kind::of(" claude-code "), Some(Kind::ClaudeCode));
        assert_eq!(Kind::of("codex"), None);
        assert_eq!((Kind::ClaudeCode.name(), Kind::OpenCode.name()), ("Claude Code", "OpenCode"));
        // Both run.
        assert!(Kind::ClaudeCode.ready() && Kind::OpenCode.ready());
    }
}
