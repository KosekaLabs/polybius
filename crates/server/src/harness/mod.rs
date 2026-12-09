//! The harness layer. Polybius runs its agents through coding harnesses, which give models tools for code: Claude Code,
//! for a Claude subscription (models work best in their own), Codex and Antigravity, for a ChatGPT or a Google account,
//! through the bridge (`bridge`), and Polybius's own (`native`), for a model of an API.
//! Every harness runs through one interface, `Harness`, so what belongs to Polybius (resident sessions, their limits
//! and stuck detection, safe points, Stop, the places among the agents at work, the build slot, landing and signing
//! commits, the agents' memory and the workspace) is written once, above them, and reads `HarnessEvent`, never a
//! harness's own words.
//!
//! A driver does three things:
//! - `launch`: what a session needs in the agent's container (its program and the folder it is in, its environment,
//!   its command line), from a `SessionSpec`, which names no harness;
//! - `protocol`: for each of its sessions' processes, what Polybius writes on its input (a message, or Polybius's own
//!   word) and what each line of its output means (`HarnessEvent`);
//! - `kind`: which it is, for the settings and Polybius's words ("{harness} answered with an error").
//!
//! The process itself is Polybius's: `resident` spawns and keeps the agent's one session.
//! The container is the same for every harness (`work::view`); a driver adds only its own program and environment.
//! Each agent's harness, provider, model and effort are a setting (`setting`). Polybius's own harness and the bridge speak
//! Claude Code's stream-json, and reaches its model through Polybius's gateway (`gateway`), with the agent's own provider
//! (`providers`).

pub mod bridge;
pub mod claude_code;
pub mod native;
pub mod setting;
pub mod shell;

use std::{ffi::OsString, path::PathBuf};

use polybius_protocol::ToolUse;

/// The harnesses Polybius knows (see `polybius_protocol::HarnessKind`, which the web app reads too).
pub use polybius_protocol::HarnessKind as Kind;

/// The message that asks one of a harness's sessions to compact its context now, its summary keeping `focus` (see
/// `context::idle_compaction`): Claude Code's `/compact`, which it takes headless too; none for the others, which
/// compact by themselves (Polybius's own and Codex at the head's mark, `SessionSpec::compact_at`; Antigravity asked
/// by the bridge, `harness::bridge::acp`).
pub fn compact_command(kind: Kind, focus: &str) -> Option<String> {
    match kind {
        Kind::ClaudeCode => Some(format!("/compact {focus}")),
        Kind::Polybius | Kind::Codex | Kind::Antigravity => None,
    }
}

/// Whether the harness `kind` reads the workspace's `AGENTS.md` whole by itself, from the folder it works in
/// (`work::view::WORKSPACE`), as a project's instructions: Claude Code does, and Codex (its project document, allowed the
/// whole file: see `bridge::codex`). Polybius's own harness reads none, and Antigravity cuts a rule file off past its
/// size limit: Polybius gives these two the file whole itself, read as the session starts, after what it tells them
/// (`native::prompt::system`, `bridge::Config::instructions`).
pub fn reads_instructions(kind: Kind) -> bool {
    match kind {
        Kind::ClaudeCode | Kind::Codex => true,
        Kind::Polybius | Kind::Antigravity => false,
    }
}

/// The workspace's `AGENTS.md`, as the container shows it, for a harness of `kind` that does not read it whole by itself
/// (see `reads_instructions`).
pub fn instructions_for(kind: Kind) -> Option<PathBuf> {
    (!reads_instructions(kind)).then(|| std::path::Path::new(crate::work::view::WORKSPACE).join(crate::work::INSTRUCTIONS))
}

/// The workspace's instructions as a harness given them is told them (see `instructions_for`), if the file at
/// `instructions` holds anything.
pub fn instructions_told(instructions: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(instructions).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| {
        format!(
            "Contents of {} (the workspace's instructions for agents, read before anything else):\n\n{text}",
            instructions.display()
        )
    })
}

/// A harness, as Polybius runs it.
pub trait Harness: Send + Sync {
    /// Which harness it is.
    fn kind(&self) -> Kind;

    /// How a session of it starts in the agent's container, or why it cannot.
    fn launch(&self, spec: &SessionSpec<'_>) -> Result<Launch, String>;

    /// The protocol of one of its sessions' processes: kept between messages, it takes them as they come.
    fn protocol(&self) -> Box<dyn Protocol>;
}

/// What goes into one of a harness's processes, and what comes out, in Polybius's terms.
pub trait Protocol: Send {
    /// What is written on its input for a message, or Polybius's own word (all of it: a line, with its end).
    fn input(&mut self, text: &str) -> Vec<u8>;

    /// What one line it wrote on its output means: nothing for a line that is no event of its (a warning, say).
    fn read(&mut self, line: &str) -> Vec<HarnessEvent>;
}

/// What a session needs, named in Polybius's terms, whatever harness runs it.
pub struct SessionSpec<'a> {
    /// Its container's view (see `work::view`): where the harness finds the agent's own folder, among the rest.
    pub view: &'a crate::work::view::View,
    /// The session's own folder on the server, outside the agent's home (`Layout::agent_session`), where a harness keeps
    /// what is the session's (its configuration for it, its conversation).
    pub folder: &'a std::path::Path,
    /// The harness's session it carries on (`resuming`), or the id the new one takes.
    pub session: &'a str,
    pub resuming: bool,
    /// What the agent is told after the harness's own instructions (see `work::system_prompt`).
    pub system: &'a str,
    /// The model and the effort chosen for the agent, if any (the harness's own default otherwise).
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    /// The workspace tools, when the piece of work has them.
    pub tools: Option<&'a crate::agent_tools::Tools>,
    /// The context, in tokens, past which the harness compacts its context, when Polybius wants it earlier than the
    /// model's window asks: its head's mark for the agent (`context::mark`).
    pub compact_at: Option<u64>,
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
    /// A tool use: its own (`own`), or a subagent's; with the use's id, when the harness gives one.
    Tool { id: Option<String>, kind: ToolKind, own: bool },
    /// One of its own tool uses ended: its result came back, an error's (`is_error`: the tool failed, or was refused)
    /// or not.
    ToolDone { id: Option<String>, is_error: bool },
    /// Something of its subagents' (their tasks), beside the subagent tool's uses and results.
    Subagent(SubagentEvent),
    /// Its background tasks changed: whether any still runs.
    Background { running: bool },
    /// Its background tasks, as its harness lists them when they change (its subagents' and its commands'), for its
    /// `session` tool (see `subagents::tasks_of`).
    Tasks(Vec<BackgroundTask>),
    /// A request of its own (never a subagent's) reported the context it held, in tokens (see `context`).
    Usage { context: u64 },
    /// A request to the model, its own or a subagent's, and the tokens it took (see `usage`).
    Spent(Spent),
    /// A turn's end said the window its model works in, in tokens (see `context`).
    Window { tokens: u64 },
    /// It began to compact its context (Claude Code's `status` of `compacting`): its older messages are being replaced
    /// by their summary, so that its conversation goes on in less room.
    Compacting,
    /// It compacted its context (Claude Code's `compact_boundary`, which Polybius's own harness writes too): by itself
    /// as its window filled (`trigger` `auto`) or as it was asked (`manual`), its context holding about `before_tokens`
    /// tokens before.
    Compacted { trigger: String, before_tokens: u64 },
    /// Its compaction ended otherwise (Claude Code's `status` of anything but `compacting`, none included): when
    /// Polybius's own harness says why (`compact_error`), it failed, and the session goes on as it was.
    CompactingEnded { error: Option<String> },
    /// A turn's end: its answer (as the harness gave it), and whether it failed.
    Result { text: String, is_error: bool },
    /// Its harness says something went wrong that ends nothing (Polybius's own harness's `harness_error`: lines of its
    /// conversation's file it could not read), for the server's log.
    Fault { text: String },
    /// Anything else it said: it shows it alive, and means nothing more.
    Other,
}

/// A background task of a session's, as its harness lists it: its id, its kind (`local_bash` for a command,
/// `local_agent` for a subagent…) and what it was started for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundTask {
    pub id: String,
    pub kind: String,
    pub description: String,
}

/// What one request to the model took, as the harness reports it (see `usage`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spent {
    /// The model's message, when the harness names it: one message the harness tells in several events counts once.
    pub message: Option<String>,
    /// The tokens it read anew, read from the cache, and wrote to the cache; and those it wrote out.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// A subagent's request.
    pub subagent: bool,
}

/// What a harness says of its subagents' tasks, as `subagents` counts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentEvent {
    /// A subagent started: the id of the tool use that asked for it, its task's id, and whether it runs in the
    /// background (its tool answers at once, and it goes on until its task ends).
    Started { id: String, task: Option<String>, background: bool },
    /// A task ended (a subagent's, or another): by its tool use's id, or its own; `failed` when it did not run to its
    /// end (it failed, or was stopped).
    Ended { id: Option<String>, task: Option<String>, failed: bool },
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

impl ToolKind {
    /// The kind of use it is, in one word for everyone (`ToolUse`): a workspace tool by what it does (those that write
    /// a message, the memory tools, those that look something up), any other MCP server's, or a tool unknown, working.
    pub fn used(&self) -> ToolUse {
        match self {
            // (A skill is instructions it reads.)
            ToolKind::Read { .. } | ToolKind::Skill { .. } => ToolUse::Reading,
            ToolKind::Edit { .. } | ToolKind::Write { .. } => ToolUse::Editing,
            // (A command by the programs it runs: a search through the shell is a search.)
            ToolKind::Shell { command } => shell::used(command),
            ToolKind::Watch | ToolKind::StopCommand => ToolUse::Executing,
            ToolKind::Search { .. } | ToolKind::Find { .. } | ToolKind::ToolSearch => ToolUse::Searching,
            ToolKind::Fetch { .. } | ToolKind::WebSearch { .. } => ToolUse::Browsing,
            ToolKind::Subagent { .. } => ToolUse::Delegating,
            ToolKind::Plan { .. } => ToolUse::Planning,
            ToolKind::Mcp { server, tool } if server == crate::agent_tools::SERVER => workspace_tool(tool),
            ToolKind::Mcp { .. } | ToolKind::Other { .. } => ToolUse::Working,
        }
    }
}

/// The kind of use a workspace tool is (see `agent_tools`), by its name.
fn workspace_tool(tool: &str) -> ToolUse {
    match tool {
        "draft" | "attach" | "send" | "post" | "ask" | "edit" | "delete" => ToolUse::Writing,
        "remember" | "forget" => ToolUse::Memorizing,
        tool if crate::memory::tools::TOOLS.contains(&tool) => ToolUse::Remembering,
        "update" | "server_run" | "job" => ToolUse::Executing,
        "search" => ToolUse::Searching,
        tool if tool.starts_with("browser_") => ToolUse::Browsing,
        "watch" => ToolUse::Working,
        // (The rest look something up: who is here, a conversation, the drafts, a party's rights, its sessions, a
        // terminal, the server's files.)
        _ => ToolUse::Reading,
    }
}

/// The agent's own tool uses under way in a turn, as its harness's events tell them, in the order they began: each
/// with its id (when the harness gives one) and the kind of use it is. Its harness compacting its context counts as one
/// (`ToolUse::Compacting`), from its beginning to its end, as nothing else is done meanwhile.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OwnTools(Vec<(Option<String>, ToolUse)>);

/// The id the compaction of a context is kept under among the tool uses under way (no tool use's id is ever empty).
const COMPACTION: &str = "";

impl OwnTools {
    /// Takes in what its harness said: a tool use of its own begins, or one ends (its result came back): the one of
    /// that id, else the first begun without one; with no id, the first begun. Its context's compaction begins, or
    /// ends (only by its own end).
    pub fn took(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::Tool { id, kind, own: true } => self.0.push((id.clone(), kind.used())),
            HarnessEvent::Compacting => {
                if !self.0.iter().any(|(id, _)| id.as_deref() == Some(COMPACTION)) {
                    self.0.push((Some(COMPACTION.to_owned()), ToolUse::Compacting));
                }
            }
            HarnessEvent::Compacted { .. } | HarnessEvent::CompactingEnded { .. } => {
                self.0.retain(|(id, _)| id.as_deref() != Some(COMPACTION));
            }
            HarnessEvent::ToolDone { id, .. } => {
                let ended = match id {
                    Some(id) => self
                        .0
                        .iter()
                        .position(|(began, _)| began.as_deref() == Some(id.as_str()))
                        .or_else(|| self.0.iter().position(|(began, _)| began.is_none())),
                    // (Never the compaction, which only its end ends.)
                    None => self.0.iter().position(|(began, _)| began.as_deref() != Some(COMPACTION)),
                };
                if let Some(at) = ended {
                    self.0.remove(at);
                }
            }
            _ => {}
        }
    }

    /// None is under way any more (a turn begins or ends: whatever was missed).
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// How many are under way.
    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// The kind of the latest begun still under way, if any.
    pub fn latest(&self) -> Option<ToolUse> {
        self.0.last().map(|(_, used)| *used)
    }
}

/// The harness the agent `me` works through (its setting, see `setting`), set up: Claude Code runs the program the
/// agent's configuration names; Polybius's own, this program, with the agent's provider and model (asked of the server
/// as it works, see `native`).
pub async fn driver(
    state: &crate::AppState,
    me: polybius_protocol::Id,
    agent: &crate::agents::Agent,
) -> Result<Box<dyn Harness>, String> {
    let choice = setting::of(&state.db, Some(me)).await;
    match (choice.kind(), &agent.backend) {
        (Kind::ClaudeCode, crate::agents::Backend::ClaudeCode { bin, .. }) => Ok(Box::new(claude_code::ClaudeCode::find(bin)?)),
        (Kind::ClaudeCode, _) => Err("not Claude Code".into()),
        (Kind::Polybius, _) => {
            native::target(state, me, &choice).await?;
            Ok(Box::new(native::Native))
        }
        (Kind::Codex | Kind::Antigravity, _) => {
            Ok(Box::new(bridge::Bridge::installed(&state.layout, choice.kind())?))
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
        assert_eq!(Kind::of("codex"), Some(Kind::Codex));
        assert_eq!(Kind::of("antigravity"), Some(Kind::Antigravity));
        assert_eq!(Kind::of("gemini"), None);
        // (OpenCode is no harness of Polybius's any more: a setting that names it reads as the default.)
        assert_eq!(Kind::of("opencode"), None);
        assert_eq!((Kind::ClaudeCode.name(), Kind::Polybius.name()), ("Claude Code", "Polybius"));
    }

    #[test]
    fn each_tool_use_in_one_word() {
        let used = |name: &str| claude_code::tool(name, &serde_json::json!({})).used();
        assert_eq!(used("Read"), ToolUse::Reading);
        for name in ["Edit", "MultiEdit", "Write", "NotebookEdit"] {
            assert_eq!(used(name), ToolUse::Editing, "{name}");
        }
        for name in ["Bash", "BashOutput", "Monitor", "KillShell", "TaskStop"] {
            assert_eq!(used(name), ToolUse::Executing, "{name}");
        }
        for name in ["Grep", "Glob", "ToolSearch"] {
            assert_eq!(used(name), ToolUse::Searching, "{name}");
        }
        assert_eq!((used("WebFetch"), used("WebSearch")), (ToolUse::Browsing, ToolUse::Browsing));
        assert_eq!((used("Task"), used("Agent")), (ToolUse::Delegating, ToolUse::Delegating));
        assert_eq!(used("TodoWrite"), ToolUse::Planning);
        // The workspace tools, by what they do.
        let workspace = |tool: &str| used(&format!("mcp__{}__{tool}", crate::agent_tools::SERVER));
        for tool in ["draft", "attach", "send", "post", "ask", "edit", "delete"] {
            assert_eq!(workspace(tool), ToolUse::Writing, "{tool}");
        }
        for tool in ["recall", "memory_core"] {
            assert_eq!(workspace(tool), ToolUse::Remembering, "{tool}");
        }
        for tool in ["remember", "forget"] {
            assert_eq!(workspace(tool), ToolUse::Memorizing, "{tool}");
        }
        for tool in ["read", "notices", "edits", "seen", "profile", "parties", "channels", "presence", "session"] {
            assert_eq!(workspace(tool), ToolUse::Reading, "{tool}");
        }
        for tool in ["unmerged", "requests", "may", "session", "downloads", "terminal", "server_read"] {
            assert_eq!(workspace(tool), ToolUse::Reading, "{tool}");
        }
        assert_eq!((workspace("update"), workspace("server_run")), (ToolUse::Executing, ToolUse::Executing));
        assert_eq!((workspace("job"), workspace("watch")), (ToolUse::Executing, ToolUse::Working));
        assert_eq!(workspace("search"), ToolUse::Searching);
        for tool in crate::agent_tools::BROWSER_TOOLS {
            assert_eq!(workspace(tool), ToolUse::Browsing, "{tool}");
        }
        // Polybius's own tools, by their kind, whichever harness calls them.
        assert_eq!((workspace("file_read"), workspace("file_edit")), (ToolUse::Reading, ToolUse::Editing));
        assert_eq!((workspace("file_grep"), workspace("web_fetch")), (ToolUse::Searching, ToolUse::Browsing));
        assert_eq!((workspace("todo_write"), workspace("shell_stop")), (ToolUse::Planning, ToolUse::Executing));
        // Anything else works.
        assert_eq!(used("mcp__other__read"), ToolUse::Working);
        assert_eq!(used("LSP"), ToolUse::Working);
        assert_eq!(ToolKind::Other { name: String::new() }.used(), ToolUse::Working);
    }

    #[test]
    fn the_latest_own_tool_use_under_way() {
        let tool = |id: &str, kind: ToolKind, own| HarnessEvent::Tool { id: Some(id.into()), kind, own };
        let done = |id: &str| HarnessEvent::ToolDone { id: Some(id.into()), is_error: false };
        let mut under_way = OwnTools::default();
        assert_eq!(under_way.latest(), None);
        // Two side by side: the latest shows, then the other once it ended.
        under_way.took(&tool("t1", ToolKind::Read { path: String::new() }, true));
        under_way.took(&tool("t2", ToolKind::Shell { command: String::new() }, true));
        assert_eq!((under_way.count(), under_way.latest()), (2, Some(ToolUse::Executing)));
        under_way.took(&done("t2"));
        assert_eq!(under_way.latest(), Some(ToolUse::Reading));
        // A subagent's tool uses are not its own; a result of a use not known ends nothing.
        under_way.took(&tool("s1", ToolKind::Edit { path: String::new() }, false));
        under_way.took(&done("t9"));
        assert_eq!((under_way.count(), under_way.latest()), (1, Some(ToolUse::Reading)));
        under_way.took(&done("t1"));
        assert_eq!(under_way.latest(), None);
        // Without ids, the first begun ends first.
        under_way.took(&HarnessEvent::Tool { id: None, kind: ToolKind::Plan { doing: None }, own: true });
        under_way.took(&HarnessEvent::Tool { id: None, kind: ToolKind::Watch, own: true });
        under_way.took(&HarnessEvent::ToolDone { id: None, is_error: false });
        assert_eq!((under_way.count(), under_way.latest()), (1, Some(ToolUse::Executing)));
        under_way.clear();
        assert_eq!(under_way.count(), 0);
        // Compacting its context shows as such until it is done, whatever began or ended meanwhile.
        under_way.took(&HarnessEvent::Compacting);
        under_way.took(&HarnessEvent::ToolDone { id: None, is_error: false });
        assert_eq!(under_way.latest(), Some(ToolUse::Compacting));
        under_way.took(&HarnessEvent::Compacted { trigger: "auto".into(), before_tokens: 900_000 });
        assert_eq!(under_way.latest(), None);
        // A compaction that ends otherwise (failed, or said done with no boundary) ends it too.
        under_way.took(&HarnessEvent::Compacting);
        under_way.took(&HarnessEvent::CompactingEnded { error: Some("the model wrote no summary".into()) });
        assert_eq!(under_way.latest(), None);
    }
}
