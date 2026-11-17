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
//! Each agent's harness, provider, model and effort are a setting (`setting`): only Claude Code can be chosen yet, and
//! OpenCode's driver is a stub (`opencode`) that says it is not available.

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

    /// Whether Polybius can run it yet (OpenCode's driver is not built: it is shown as coming).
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

/// What goes into one of a harness's processes, and what comes out, in Polybius's terms.
pub trait Protocol: Send {
    /// What is written on its input for a message, or Polybius's own word (all of it: a resident session's line, with
    /// its end).
    fn input(&mut self, text: &str) -> Vec<u8>;

    /// What one line it wrote on its output means: nothing for a line that is no event of its (a warning, say).
    fn read(&mut self, line: &str) -> Vec<HarnessEvent>;
}

/// What a session needs, named in Polybius's terms, whatever harness runs it.
pub struct SessionSpec<'a> {
    /// Its container's view (see `work::view`): where the harness finds the agent's own folder, among the rest.
    pub view: &'a crate::work::view::View,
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

/// The harness `kind` (the agent's setting, see `setting`), set up from the agent's configuration: Claude Code runs the
/// program the configuration names; a harness Polybius cannot run yet says so as it is launched.
pub fn driver(kind: Kind, agent: &crate::agents::Agent) -> Result<Box<dyn Harness>, String> {
    match (kind, &agent.backend) {
        (Kind::ClaudeCode, crate::agents::Backend::ClaudeCode { bin, .. }) => Ok(Box::new(claude_code::ClaudeCode::find(bin)?)),
        (Kind::ClaudeCode, _) => Err("not Claude Code".into()),
        (Kind::OpenCode, _) => Ok(Box::new(opencode::OpenCode)),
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
        // Only Claude Code runs yet; OpenCode is coming.
        assert!(Kind::ClaudeCode.ready() && !Kind::OpenCode.ready());
    }
}
