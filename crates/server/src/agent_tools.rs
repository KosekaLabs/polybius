//! The agent's own tools in the workspace: who is in it (`parties`), its channels (`channels`), reading its
//! conversations (`read`), and writing in them as people do, through a draft its members see live (`draft`, `attach`,
//! `send`, see `drafting`), or at once (`post`), to answer, to pass a message on ("tell Sam I liked the demo") or to
//! tell someone what needs them. It also checks what a party may see and change (`may`), runs long commands apart from
//! its session and waits for paths to change without polling (`job`, `jobs`, `watch`, `watches`, see `agent_jobs`),
//! updates Polybius (`update`), reads one of the server's terminals when an admin lets it (`terminal`), and browses the
//! web in tabs of its own (`browser_open` and
//! the rest, see `browsing`). It looks up for itself whatever Polybius tells it on its
//! own (see `lookups`): who read a message (`seen`), who downloaded a file it sent (`downloads`), who is here
//! (`presence`), where its session stands (`session`), its branches not merged yet (`unmerged`), what its commits
//! became in a channel (`commits`), what Polybius told
//! it lately (`notices`), what changed in an edited message (`edits`, see `history`), and its requests and what became
//! of them (`requests`: its cards never expire, see `approvals`), what time it is for a person (`time`), and where the
//! person it works for is (`location`, see `whereabouts`). Everyone in the workspace, person or agent, is a
//! party, and each has a role: a head, a member or an agent (and in a channel, a lead). When its memory is Polybius's,
//! it keeps it with them too (`remember`, `recall`, `forget`, `memory_core`: see `memory::tools`).
//!
//! They reach Claude Code as an MCP server, which is this very program (`polybius mcp-workspace SOCKET`, bound read
//! only into the container): each call goes over a socket the server opens for that piece of work only, outside the
//! agent's folder, and is answered there. What a call may do is checked here, never taken from the container: the socket stands for its piece of work, and so for
//! who asked it (the head who turned them on, for a scheduled wake-up).
//!
//! - The agent writes to any party (in its direct conversation with them), and in a channel only if it is in it (its
//!   access to a channel is its own membership), whoever asks; in someone's name, only where they may write
//!   themselves. At most 10 messages a minute (posted or sent), none empty, each recorded with who asked.
//! - Each call of its one session is for a request (`for_request`), open from when its session is given it until the
//!   turn that answers it ends: the one it names (`for`: open; or, for what follows a request up, one whose follow-up is
//!   open, a job's end say, or one answered in the last day), else the one open (a follow-up of someone's work counting
//!   as theirs for what follows it up), else the agent's own; a call that acts for someone is refused while several
//!   people's requests are open and it names none, and one that acts with someone's rights while none is open (but
//!   within a scheduled wake-up's turn, for the head who set it).
//! - The agent reads only where it is a party (its own direct conversations, the channels it is in, and the archived
//!   channels the heads let it read), with its own rights, whoever asks: what it may pass on to the person asking is
//!   its to check (`may`).
//! - It attaches only files in its own folders (its copies, its inbox, its home), never through a link.
//! - It updates Polybius only if an admin let it, and only for someone who may update too (an admin, or a party an
//!   admin let), so no one gets through it an update they could not start themselves, and not while its own background
//!   tasks run (the restart would wait for them). The update starts in the background; the restart waits for the
//!   agent's work to end.
//! - It reads one of the server's terminals (`terminal`, see `terminal_read`) only when an admin lets it (a setting of
//!   the agent's, with no card): one read-only snapshot of its last lines at each call, secret-looking values hidden
//!   (an ended terminal's too, as it last was, until an admin deletes it). Not let, or terminals off, it is refused.
//! - It reads the server beyond its container (`server_list`, `server_read`, `server_run`, see `server_read`) only if
//!   an admin lets it, and only for an admin's requests unless an admin lets it for anyone's: listed only then, and
//!   checked at each call all the same.

use std::{
    collections::{HashSet, VecDeque},
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use polybius_protocol::{
    Activity, AttachmentKind, Channel, ChannelKind, Id, Kind, Message, Named, NewMessage, PlaceActivity, User, access,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::{AppState, db::now, jobs::Place};

mod browsing;
mod clock;
mod numbers;
mod drafting;
mod history;
mod lookups;
mod own;
mod wake;
mod tasking;
mod terminal_read;
mod unpack;
mod voice;

#[cfg(test)]
pub use browsing::TOOLS as BROWSER_TOOLS;
pub use drafting::{Folders, unsent};
pub(crate) use wake::{wake, wake_for, wake_kept};
/// The longest a workspace tool's call may take before Claude Code gives up on it (it is told to wait that long, and a
/// minute more): what takes longer goes to the background (`job`, `shell`'s own).
pub const LONGEST_CALL: Duration = Duration::from_secs(3 * 60);

/// The tools' MCP server, as Claude Code names it: its tools are `mcp__polybius-workspace__parties` and so on.
/// (Claude Code keeps the name `workspace` for one of its own, and leaves out a server called that.)
pub(crate) const SERVER: &str = "polybius-workspace";

/// Where the container finds the socket of its piece of work.
pub(crate) const SOCKET_IN_CONTAINER: &str = "/run/polybius/workspace.sock";

/// The most a call may hold, in bytes (a message is at most 16,000 characters).
const MAX_CALL: u64 = 128 * 1024;

/// How many messages a piece of work may post or send in a minute.
const MAX_POSTS: usize = 10;
const POSTS_WINDOW: Duration = Duration::from_secs(60);

/// How many messages `read` gives when not told, and at most.
const READ_DEFAULT: i64 = 50;
const READ_MAX: i64 = 200;
/// How many messages `search` gives, unless asked, and at most; the most words it looks for; and the longest text it
/// shows of each message (the rest is read with `read`).
const SEARCH_DEFAULT: i64 = 20;
const SEARCH_MAX: i64 = 50;
const SEARCH_WORDS: usize = 8;
const SEARCH_TEXT: usize = 600;

/// Whom a piece of work is for: who asked it (with whose rights it works), and the agent, with its own folders (where
/// it may attach files from), and the place it works in; and, for a call of an agent's session, the request it is for
/// (its message), when one is (see `for_request`): a job or a watch it sets follows that request up when it ends.
#[derive(Clone)]
pub struct Caller {
    pub asker: User,
    pub agent: User,
    pub folders: Folders,
    pub place: Option<Place>,
    pub request: Option<Id>,
}

impl Caller {
    /// The agent's seat in the place it works in: its own session there, apart from other agents'.
    pub fn seat(&self) -> Option<crate::jobs::Seat> {
        self.place.map(|place| crate::jobs::Seat::new(place, self.agent.id))
    }
}

/// The request a piece of work is on now, shared by what serves it (its tools): whom it is for, and where it was
/// asked. An agent's session changes it with each request it takes, whatever place that is in (see `work::session`).
#[derive(Clone)]
pub struct Following(Arc<Mutex<(User, Option<Place>)>>);

impl Following {
    pub fn new(asker: &User) -> Self {
        Following(Arc::new(Mutex::new((asker.clone(), None))))
    }

    /// Whom it is for now.
    pub fn now(&self) -> User {
        held(&self.0).0.clone()
    }

    /// Where the request it is on now was asked, once a request set it.
    pub fn place(&self) -> Option<Place> {
        held(&self.0).1
    }

    /// It is on `asker`'s request in `place` from now on.
    pub fn set(&self, asker: &User, place: Place) {
        *held(&self.0) = (asker.clone(), Some(place));
    }
}

/// The tools of one piece of work: the socket the container calls through (the server's own, in a private folder
/// outside the agent's), and what its calls share.
pub struct Tools {
    socket: PathBuf,
    /// Its socket is in a resident session's own folder of sockets (see `approvals::listen_in`).
    in_folder: bool,
    program: PathBuf,
    listening: tokio::task::JoinHandle<()>,
    state: AppState,
    agent: Id,
    calls: Arc<Calls>,
    /// Whom its calls are for: the caller's asker, as it is now.
    asker: Following,
    /// The agent's folders, as its container shows them (see `Caller`).
    folders: drafting::Folders,
    /// Whether its tools to read the server are offered (see `server_read`).
    reads_server: bool,
    /// Which tools are offered besides those to read the server: the workspace's, with the memory tools or not, or the
    /// memory tools alone (an import, see `memory::import`).
    offered: Offered,
}

/// Which of the tools a piece of work is offered (besides those that read the server).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Offered {
    /// The workspace tools.
    #[default]
    Workspace,
    /// The workspace tools and the memory tools (its memory is Polybius's).
    WithMemory,
    /// The memory tools alone (an import of its old memory file).
    MemoryOnly,
}

impl Offered {
    /// The tools of a piece of work, with the memory tools if its agent's memory is Polybius's (`memory`).
    pub fn from_memory(memory: bool) -> Self {
        if memory { Offered::WithMemory } else { Offered::Workspace }
    }
}

/// What the calls of a piece of work share: when its latest messages were posted or sent, for the limit; where it
/// wrote them, for its turn's answer; and where it is typing.
#[derive(Default)]
pub struct Calls {
    posted: Mutex<VecDeque<Instant>>,
    /// The places it posted or sent a message in since its last turn ended.
    wrote: Mutex<Vec<Place>>,
    /// The places where it has a draft it wrote in this piece of work, and may still type (for a few seconds after each
    /// change), until its turn ends.
    typing: Mutex<HashSet<Place>>,
    /// How many times it read a terminal (as an admin lets it).
    terminal_reads: Mutex<usize>,
    /// Whether it is an import of the agent's old memory file: only the memory tools answer, and all it remembers is
    /// proposed.
    importing: std::sync::atomic::AtomicBool,
    /// What runs its jobs, and what its container shows its watches (see `agent_jobs`): none until its container is
    /// made, or if it has none.
    jail: Mutex<Option<Arc<crate::agent_jobs::Jail>>>,
    /// The token its harness reaches its model with, through Polybius's own harness (see `harness::native::gate`), and
    /// what it is for (the provider, the address and the model): it lives as long as these tools.
    model: Mutex<Option<(String, crate::gateway::Pass)>>,
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Calls {
    /// The token for the model `what` names (its provider, its address and the model), the one already made for it if
    /// it is the same, else one `make` makes (the one before goes).
    pub fn model_pass(
        &self,
        what: &str,
        make: impl FnOnce() -> Result<crate::gateway::Pass, String>,
    ) -> Result<String, String> {
        let mut held = held(&self.model);
        if let Some((kept, pass)) = held.as_ref()
            && kept == what
        {
            return Ok(pass.token().to_owned());
        }
        let pass = make()?;
        let token = pass.token().to_owned();
        *held = Some((what.to_owned(), pass));
        Ok(token)
    }

    /// Lets the model's token go, for a new one to be made (the gateway refused it).
    pub fn forget_model_pass(&self) {
        *held(&self.model) = None;
    }

    /// What runs its jobs (see `agent_jobs`), once its container is made.
    pub fn jail(&self) -> Option<Arc<crate::agent_jobs::Jail>> {
        held(&self.jail).clone()
    }

    /// What runs its jobs from now on.
    pub fn set_jail(&self, jail: Option<crate::agent_jobs::Jail>) {
        *held(&self.jail) = jail.map(Arc::new);
    }

    /// What runs its jobs from now on, without what it binds from `folders` (see `agent_jobs::Jail::without`): changed
    /// in one step, so a narrowing from elsewhere meanwhile is never undone. Answers what it was and what it is now.
    pub fn narrow_jail(
        &self,
        folders: &[std::path::PathBuf],
    ) -> Option<(Arc<crate::agent_jobs::Jail>, Arc<crate::agent_jobs::Jail>)> {
        let mut jail = held(&self.jail);
        let was = jail.clone()?;
        let narrower = Arc::new(was.without(folders));
        *jail = Some(narrower.clone());
        Some((was, narrower))
    }

    /// What runs its jobs from now on, `was` again, if it is still `narrowed` (what `narrow_jail` took it to from
    /// `was`): never undoing a change made to it since, a narrowing from elsewhere among them.
    pub fn restore_jail(&self, (was, narrowed): (Arc<crate::agent_jobs::Jail>, Arc<crate::agent_jobs::Jail>)) {
        let mut now = held(&self.jail);
        if now.as_ref().is_some_and(|now| Arc::ptr_eq(now, &narrowed)) {
            *now = Some(was);
        }
    }

    /// Whether it is an import of the agent's old memory file.
    fn importing(&self) -> bool {
        self.importing.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Counts a message about to go, unless the minute's are used up: when it was counted, to take it back if it fails.
    /// (Counted before it goes, so calls side by side never pass the limit together.)
    fn count(&self) -> Result<Instant, String> {
        let mut posted = held(&self.posted);
        let now = Instant::now();
        while posted.front().is_some_and(|at| now.duration_since(*at) >= POSTS_WINDOW) {
            posted.pop_front();
        }
        if posted.len() >= MAX_POSTS {
            return Err(format!("You posted {MAX_POSTS} messages in the last minute: wait before posting again."));
        }
        posted.push_back(now);
        Ok(now)
    }

    /// A message counted did not go: it counts for nothing.
    fn uncount(&self, counted: Instant) {
        let mut posted = held(&self.posted);
        if let Some(at) = posted.iter().position(|at| *at == counted) {
            posted.remove(at);
        }
    }

    /// A turn ended: the places where the agent posted or sent a message during it (its answers there). Forgotten, for
    /// the next turn.
    pub fn wrote(&self) -> Vec<Place> {
        std::mem::take(&mut *held(&self.wrote))
    }

    /// A turn of `agent`'s ended: it no longer types where it left a draft, not even for the few seconds after its last
    /// change (the draft stays, to finish or send later).
    pub fn rest(&self, state: &AppState, agent: Id) {
        let places: Vec<Place> = held(&self.typing).drain().collect();
        for (channel_id, thread_root) in places {
            let activity = PlaceActivity { channel_id, thread_root, user_id: agent, activity: Activity::Typing };
            let now = now();
            let audience = crate::presence::Audience::default();
            let changes = state.live.track(|tracker| tracker.activity(activity, false, audience, now));
            state.live.tell(&changes);
        }
    }
}

impl Tools {
    /// Opens the socket for a piece of work for `caller`.
    pub fn open(state: &AppState, caller: Caller) -> Result<Tools, String> {
        Self::open_in(state, caller, None)
    }

    /// Opens the socket for a piece of work for `caller`, in a resident session's own folder of sockets if given (see
    /// `approvals::listen_in`).
    pub fn open_in(state: &AppState, caller: Caller, folder: Option<&Path>) -> Result<Tools, String> {
        let program = crate::approvals::own_program()?;
        let (listener, socket) = match folder {
            Some(folder) => crate::approvals::listen_in(folder, "workspace.sock")?,
            None => crate::approvals::listen(state, "tools")?,
        };
        let calls = Arc::new(Calls::default());
        let agent = caller.agent.id;
        let asker = Following::new(&caller.asker);
        let folders = caller.folders.clone();
        let listening = tokio::spawn({
            let (state, calls, asker) = (state.clone(), calls.clone(), asker.clone());
            async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    if !crate::approvals::ours(&stream) {
                        continue;
                    }
                    // (Each call is for the request the work is on at that moment: whose, and where.)
                    let (state, calls) = (state.clone(), calls.clone());
                    let caller = Caller { asker: asker.now(), place: asker.place().or(caller.place), ..caller.clone() };
                    tokio::spawn(async move { serve(&state, &caller, &calls, stream).await });
                }
            }
        });
        Ok(Tools {
            socket,
            in_folder: folder.is_some(),
            program,
            listening,
            state: state.clone(),
            agent,
            calls,
            asker,
            folders,
            reads_server: false,
            offered: Offered::Workspace,
        })
    }

    /// What runs its jobs from now on (see `work::job_jail`): its container is made.
    pub fn set_jail(&self, jail: Option<crate::agent_jobs::Jail>) {
        self.calls.set_jail(jail);
    }

    /// What runs its jobs, as set (to keep it through a restart).
    pub fn jail(&self) -> Option<crate::agent_jobs::Jail> {
        self.calls.jail().map(|jail| (*jail).clone())
    }

    /// Whom its calls are for, to change it (see `Following`).
    pub fn following(&self) -> Following {
        self.asker.clone()
    }

    /// What its calls share (what runs its jobs among it), to read from outside its piece of work.
    pub fn calls(&self) -> Arc<Calls> {
        self.calls.clone()
    }

    /// The same tools, with the memory tools offered or not (the agent's memory is Polybius's).
    pub fn remembering(mut self, on: bool) -> Self {
        self.offered = Offered::from_memory(on);
        self
    }

    /// The same tools, for an import of the agent's old memory file: the memory tools alone, all it remembers proposed.
    pub fn importing(mut self) -> Self {
        self.offered = Offered::MemoryOnly;
        self.calls.importing.store(true, std::sync::atomic::Ordering::SeqCst);
        self
    }

    /// Which tools are offered (besides those that read the server).
    pub fn offered(&self) -> Offered {
        self.offered
    }

    /// The same tools, with those that read the server offered or not (see `server_read::offered`).
    pub fn reading_server(mut self, offered: bool) -> Self {
        self.reads_server = offered;
        self
    }

    /// The tools as the tool server lists them to this agent.
    pub fn listed(&self) -> Value {
        listing(self.reads_server, self.offered)
    }

    /// A fingerprint of the tools as listed to this agent (see `fingerprint`).
    pub fn fingerprint(&self) -> String {
        fingerprint(self.reads_server, self.offered)
    }

    /// Whether the tools that read the server are offered.
    pub fn reads_server(&self) -> bool {
        self.reads_server
    }

    /// Whether the memory tools are offered beside the workspace's.
    pub fn remembers(&self) -> bool {
        self.offered == Offered::WithMemory
    }

    /// The agent's folders, as its container shows them.
    pub fn folders(&self) -> &drafting::Folders {
        &self.folders
    }

    /// The socket, as the server has it (for tests that call through it).
    #[cfg(test)]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// This program, which the container runs as the tools' server.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Adds the socket to the container's command (besides this program, bound read only at
    /// `approvals::RELAY_IN_CONTAINER`). Comes before the program in bubblewrap's arguments.
    pub fn bind(&self, command: &mut tokio::process::Command) {
        crate::approvals::bind_socket(command, &self.socket, self.in_folder, SOCKET_IN_CONTAINER);
    }

    /// A turn ended: the places where the agent sent a message during it (see `Calls::wrote`).
    pub fn wrote(&self) -> Vec<Place> {
        self.calls.wrote()
    }

    /// A turn ended: the agent no longer types where it left a draft (see `Calls::rest`).
    pub fn rested(&self) {
        self.calls.rest(&self.state, self.agent);
    }
}

impl Drop for Tools {
    /// (However the work ends, nothing listens on its socket afterwards, and the agent types nowhere.)
    fn drop(&mut self) {
        self.listening.abort();
        let _ = std::fs::remove_file(&self.socket);
        self.rested();
    }
}

/// The tools' MCP server, as the harness names it and runs it (`reads_server`: with the tools that read the server
/// listed; `offered`: with the memory tools, or those alone).
pub fn server_with(reads_server: bool, offered: Offered) -> (&'static str, Value) {
    let command = crate::approvals::RELAY_IN_CONTAINER;
    let mut args = vec!["mcp-workspace", SOCKET_IN_CONTAINER];
    if reads_server {
        args.push(SERVER_FLAG);
    }
    match offered {
        Offered::Workspace => {}
        Offered::WithMemory => args.push(MEMORY_FLAG),
        Offered::MemoryOnly => args.push(MEMORY_ONLY_FLAG),
    }
    (SERVER, json!({ "type": "stdio", "command": command, "args": args }))
}

/// The most of what the relay tells a session of a command that ended, in characters.
const MAX_TOLD: usize = 8_000;

/// What tells the tools' MCP server to list the tools that read the server. (Flags it does not know are left aside.)
const SERVER_FLAG: &str = "--server";
/// What tells it to list the memory tools too, or alone.
const MEMORY_FLAG: &str = "--memory";
const MEMORY_ONLY_FLAG: &str = "--memory-only";

/// What the agent is told about the tools (`answers_here`: its tools can name the places it is asked in, where it
/// answers each request through its draft).
pub fn told(answers_here: bool) -> String {
    let answer = if answers_here {
        "Answer each request that way, in the place it was asked (its notice names it, with the arguments that reach \
         it): as soon as you start writing your answer, write it as your draft there, add to it as you go and attach \
         what helps, then send it. What you send is all anyone sees: text you write outside a tool call reaches no one, \
         so once it is sent, end your turn without more words. If you sent a short acknowledgment there first, send \
         your answer there too once the work is done."
    } else {
        "Your answer here is posted for you."
    };
    let terminal = if crate::terminal::shared().enabled() { terminal_read::TOLD } else { "" };
    format!(
        "Your workspace tools (`mcp__{SERVER}__…`) let you see and reach the people here. Everyone in the workspace, \
         person or agent, is a party, with a role: a head (who runs the workspace), a member or an agent; in a channel, \
         its leads run it. `parties` and `channels` say who is where, and which repositories each may have changed; \
         `read` reads your direct conversation with a party, or a channel you are in (with `new` true, only what is \
         new there since you last read it, as a notice gives you to), and `search` finds the messages holding given \
         words in any of them (voice messages' transcripts too). You write as people do, through a draft the \
         others see live as you write it: `draft` sets your draft in a place (to a party, in your direct conversation \
         with them, opened if needed; or in a channel), or adds to it with `append`; `attach` adds a file from your own \
         folders (your copies, your inbox, your home) to it; `send` posts it, with its files. {answer} `post` writes a \
         short message at once, for one-off messages elsewhere. Use the tools when asked (\"tell Sam I liked the \
         demo\": tell Sam, saying who it is from), and on your own when something needs a person or another agent \
         (a finished job, a problem, a question). You are autonomous: you work with your own rights, and may write to \
         anyone, other agents included, whenever you need to. When someone asks you something, check that they may \
         have it before you tell them or do it for them: `may` says what a party may see and change by Polybius's \
         rules (the workspace's instructions may say more), and refuse plainly what they may not have. Whoever answers \
         elsewhere is answered in that conversation, not here. `update` updates Polybius (it installs what Polybius \
         follows, its newest release or in developer mode a build of its source, then restarts into it) when an admin lets you and the person you work for has \
         a terminal on the server: it starts in the background, \
         and Polybius restarts only once your work ends, so after calling it, say that it started and end your turn at \
         once; `version` says which version runs, and what of its source is not live yet. Whatever Polybius tells you \
         on its own, you can also look up: `seen` says who has read up to a message, \
         `downloads` who viewed or downloaded a file you sent, `presence` whether a party is online, idle or offline, \
         `profile` what anyone's profile shows (their role, bio, devices, commits, time connected, channels), \
         `session` how long your session has left, how full its context is and how many subagents run, `unmerged` your \
         work not on a main branch yet, `notices` what Polybius told you lately (a notice you missed, say), `edits` what \
         changed in an edited message, and when, `transcribe` a voice message heard again (when its transcript looks \
         wrong or cut short) or an audio or video file, `unpack` an archive's files (a ZIP or a TAR, a message's or yours) into your home, `edit` and `delete` a message of yours (a slip, a status that changed, one posted in the wrong \
         place), and `requests` your requests and what became of them (approved, denied or still \
         waiting).{terminal}\n\n\
         The workspace and each channel keep a log, which Polybius writes as things happen: one Markdown file a day \
         (UTC), each entry under its moment, never in git (the workspace's in its own folder, a channel's in its data \
         folder's `logs/`). In it: agents' work beginning and ending (for whom, how it went), what Polybius said, \
         commits coming in, cards decided, updates and restarts, compactions, wake-ups, transcriptions, people joining, \
         settings changed and every error (the workspace's error log); and what agents and people wrote there, a \
         project's history included. Read a log only with `logs`, by time (a place, from when, until when, a kind), \
         never as files by line; write a channel's with `log` when something that matters there is decided or done \
         (it replaces a log file kept in the repository). To understand what happened, look there first, rather \
         than search conversations or git."
    )
}

/// How the tools name a conversation (`to`, `from`): `@username` for the agent's direct conversation with a party,
/// `#name` for a channel (`#ID` when another channel has its name). None if they cannot (a conversation with no one
/// else).
pub async fn place_name(state: &AppState, channel: &Channel, agent: Id) -> Option<String> {
    Some(match channel.kind {
        ChannelKind::Direct => {
            let users = crate::auth::all_users(&state.db).await.ok()?;
            let other = channel.members.iter().find(|m| **m != agent)?;
            format!("@{}", users.iter().find(|u| u.id == *other)?.username)
        }
        ChannelKind::Channel => {
            let channels = crate::chat::all_channels(&state.db).await.ok()?;
            let named = channels.iter().filter(|c| c.name == channel.name).count();
            if named > 1 { format!("#{}", channel.id) } else { format!("#{}", channel.name) }
        }
    })
}

/// How the tools name the place a piece of work was asked in (a conversation, and the thread in it), for the agent to
/// answer there: none if they cannot (a conversation with no one else).
pub async fn address(state: &AppState, channel: &Channel, thread_root: Option<Id>, agent: Id) -> Option<String> {
    let to = place_name(state, channel, agent).await?;
    Some(match thread_root {
        Some(root) => format!("`to` {to} with `thread` \"{root}\""),
        None => format!("`to` {to}"),
    })
}

/// The tools whose work serves only their answer: a call of theirs given up (its connection closed, as the relay closes
/// it when Claude Code cancels the call or gives up waiting, or as it ends with its session) stops its work at once.
const GIVEN_UP_WITH_THEIR_CALL: [&str; 1] = ["transcribe"];

/// One call from the container: read (within the size cap), done, answered.
async fn serve(state: &AppState, caller: &Caller, calls: &Calls, stream: tokio::net::UnixStream) {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(reader.take(MAX_CALL + 1));
    let read = reader.read_line(&mut line).await;
    let request = match read {
        Ok(n) if n as u64 <= MAX_CALL => serde_json::from_str::<Value>(&line).ok(),
        _ => None,
    };
    // (The hook before each subagent asks here too: see `subagents`.)
    if let Some(request) = request.as_ref().filter(|r| r["gate"] == "subagent") {
        let answer = crate::subagents::decide(state, caller.agent.id, request).await;
        let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
        return;
    }
    // (And Polybius's own harness, for where its model is reached: see `harness::native`.)
    if request.as_ref().is_some_and(|r| r["gate"] == "model") {
        let fresh = request.as_ref().is_some_and(|r| r["fresh"] == true);
        let answer = crate::harness::native::gate(state, caller.agent.id, calls, fresh).await;
        let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
        return;
    }
    // (And either harness, for the requests open for its session, as it compacts its context: see `context`.)
    if request.as_ref().is_some_and(|r| r["gate"] == "requests") {
        let answer = crate::context::requests(state, caller).await;
        let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
        return;
    }
    // (And the relay, for a command of Polybius's own tools that ended in the background, told to the session at once,
    // and for those still running, which keep the session at work: see `OwnTools`.)
    if let Some(request) = request.as_ref().filter(|r| r["gate"] == "ended" || r["gate"] == "background") {
        let told = match caller.place {
            Some(place) => {
                let seat = crate::jobs::Seat::new(place, caller.agent.id);
                if request["gate"] == "ended" {
                    let text = request["text"].as_str().unwrap_or_default().chars().take(MAX_TOLD).collect::<String>();
                    crate::work::tell_session(seat, &crate::whereabouts::stamped(&text)).await
                } else {
                    let tasks: Vec<crate::harness::BackgroundTask> = request["tasks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(100)
                        .map(|task| crate::harness::BackgroundTask {
                            id: task["task_id"].as_str().unwrap_or_default().chars().take(40).collect(),
                            kind: "local_bash".to_owned(),
                            description: task["description"].as_str().unwrap_or_default().chars().take(200).collect(),
                        })
                        .collect();
                    crate::resident::relayed(seat.agent, tasks);
                    true
                }
            }
            None => false,
        };
        let _ = writer.write_all(format!("{}\n", json!({ "ok": told })).as_bytes()).await;
        return;
    }
    // (And the hook before each shell command, for the agent's ceiling: see `bash_gate`.)
    if request.as_ref().is_some_and(|r| r["gate"] == "bash") {
        let answer = crate::bash_gate::decide(state, caller.agent.id).await;
        let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
        return;
    }
    let tool = request.as_ref().and_then(|r| r["tool"].as_str()).unwrap_or_default().to_owned();
    let work = async {
        match request {
            // (Each call is for a request of the agent's: the one it names, else the one open, else what it works on.)
            Some(request) => match for_request(state, caller, calls, &tool, &request["arguments"]).await {
                Ok(caller) => call(state, &caller, calls, &tool, &request["arguments"]).await,
                Err(problem) => Err(problem),
            },
            None => Err("The call was too large or could not be read.".to_owned()),
        }
    };
    let answer = if GIVEN_UP_WITH_THEIR_CALL.contains(&tool.as_str()) {
        // (The caller writes nothing more: its going away is the call given up, and the work is dropped. The end of
        // what it writes alone is not: a caller may shut its writing and still wait for the answer. It is gone when
        // the connection hangs up altogether (the socket says so as it closes), or fails.)
        let given_up = async {
            let mut byte = [0; 1];
            loop {
                match reader.read(&mut byte).await {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            // (Its readiness tells the hanging up only as an edge, among others already seen: the socket is asked
            // plainly instead, a few times a second, whether the caller hung up (or the connection failed).)
            let socket = std::os::fd::AsRawFd::as_raw_fd(writer.as_ref());
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let mut asked = libc::pollfd { fd: socket, events: 0, revents: 0 };
                // SAFETY: `poll` reads and writes only `asked`, one `pollfd` that outlives the call, and waits not
                // at all (a timeout of 0); `socket` stays open as long as `writer`, borrowed by this future.
                let polled = unsafe { libc::poll(&raw mut asked, 1, 0) };
                if polled < 0 || asked.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    return;
                }
            }
        };
        tokio::select! {
            answer = work => answer,
            () = given_up => {
                tracing::info!("{}'s call to `{tool}` was given up: its work is stopped", caller.agent.username);
                return;
            }
        }
    } else {
        work.await
    };
    let answer = match answer {
        Ok(result) => json!({ "ok": true, "text": result.to_string() }),
        Err(problem) => {
            // (Kept in the server's log, so a refusal the agent only reports can be found again.)
            let place = caller.place.map_or_else(|| "no place".to_owned(), |(channel, _)| format!("channel {channel}"));
            tracing::info!("{}'s call to `{tool}` ({place}) was refused: {problem}", caller.agent.username);
            json!({ "ok": false, "text": problem })
        }
    };
    let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
}

/// The tools that act on the server, or outside the workspace, with the asker's rights, and the one that reads where
/// the asker is (`location`, only for what they ask): named (`for`), their request must still be open (the work under
/// way), never one answered already, even a minute ago.
const WITH_ASKERS_RIGHTS: [&str; 8] =
    ["update", "terminal", "server_list", "server_read", "server_run", "archive", "release", "location"];

/// The tools that keep something for someone or in their name (the channel's log, the memory, a task, a job or a
/// watch): named (`for`), their request may be one answered in the last day too, for what follows an answer (closing
/// its task, writing the log, forgetting what proved wrong).
const FOLLOWING_UP: [&str; 6] = ["log", "remember", "forget", "task", "job", "watch"];

/// Whether `tool` acts for someone (`WITH_ASKERS_RIGHTS` or `FOLLOWING_UP`): with several people's requests open and
/// none named (`for`), Polybius cannot tell whose a call is, and refuses it (a post or a message in someone's name too).
fn for_someone(tool: &str) -> bool {
    WITH_ASKERS_RIGHTS.contains(&tool) || FOLLOWING_UP.contains(&tool)
}

/// The request a call of the agent's session is for, as its caller (whose rights, in which place). A request is open
/// from when its session is given it until the turn that answers it ends (see `work::open_for`): one accepted but not
/// given to it yet lends nothing, nor one someone stopped.
/// - the one its `for` names: a request open; or one whose follow-up is open (a job set for it ended, say), or answered
///   in the last day, but then never to write in someone's name, nor for a tool that acts with the asker's rights
///   (`WITH_ASKERS_RIGHTS`);
/// - without it, the one open (or those open, all one person's in one place); for what follows a request up
///   (`FOLLOWING_UP`), a follow-up of someone's work open counts as theirs there;
/// - with several people's open, a call that acts for someone (`for_someone`, or a post in someone's name) is refused;
///   any other goes on with what the session works on now (its focus, as `Following` has it) if that person's request
///   is open there, else with the agent's own rights only;
/// - with none open, within a scheduled wake-up's turn, the head who set it, where it was set (see `work::waking_for`);
///   otherwise a call that acts for someone (`for_someone`, the memory's included, or a post in someone's name) is
///   refused, and any other goes on with the agent's own rights only, no one else's. (The focus is the last request or
///   follow-up taken, never cleared when answered: it lends no one's rights, or a turn begun for a job's end acted as
///   whoever asked last.)
async fn for_request(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    tool: &str,
    arguments: &Value,
) -> Result<Caller, String> {
    let Some(focus) = caller.place.filter(|_| !calls.importing()) else { return Ok(caller.clone()) };
    let agent = caller.agent.id;
    let open = crate::work::open_for(agent);
    let following = FOLLOWING_UP.contains(&tool);
    // (What may lend its person's rights to this call: the requests open; for what follows one up, follow-ups too.)
    let counted: Vec<&crate::work::OpenAsk> = open.iter().filter(|o| !o.follow_up || following).collect();
    let in_name = matches!(tool, "post" | "send") && arguments["in_their_name"] == true;
    // (With no one's request to act for: the agent's own rights, where its session is.)
    let on_its_own = || Caller { asker: caller.agent.clone(), request: None, ..caller.clone() };
    let refused = |given: &Value| format!("`for` is the message of a request, its id as each notice names it, not {given}.");
    let named = match arguments.get("for") {
        None | Some(Value::Null) => None,
        // (A message by its id, or, as an agent may still name one it was told of before identifiers, by its number.)
        Some(given @ Value::Number(n)) => {
            Some(n.as_i64().map(|n| Id::of_number(Kind::Message, n)).ok_or_else(|| refused(given))?)
        }
        Some(given @ Value::String(said)) => {
            Some(Named::parse(said).map(|named| named.id(Kind::Message)).ok_or_else(|| refused(given))?)
        }
        Some(given) => return Err(refused(given)),
    };
    if let Some(id) = named {
        if let Some(found) = open.iter().find(|o| !o.follow_up && o.message == Some(id)) {
            return as_asker_of(state, caller, Some((found.asker, found.place, Some(id)))).await;
        }
        let followed = open.iter().find(|o| o.follow_up && o.message == Some(id)).map(|o| (o.asker, o.place));
        let lately = match followed {
            Some(_) => None,
            None => crate::pending::answered_lately(&state.db, agent).await.into_iter().find(|(p, _)| p.message == id),
        };
        let Some((asker, place)) = followed.or(lately.map(|(p, _)| (p.asker, p.place))) else {
            return Err(format!(
                "Message {id} is no request of yours, open or answered in the last day: `for` names the message of a \
                 request you were asked (each notice names it)."
            ));
        };
        if in_name {
            return Err(format!(
                "Your request of message {id} is answered: in someone's name, write only for a request still open."
            ));
        }
        // (What acts with the asker's rights does so only while their work is under way: never on the strength of a
        // request answered hours ago.)
        if WITH_ASKERS_RIGHTS.contains(&tool) {
            return Err(format!(
                "Your request of message {id} is answered: `{tool}` acts with its asker's rights, so only for a request \
                 still open (the work under way, not yet answered)."
            ));
        }
        return as_asker_of(state, caller, Some((asker, place, Some(id)))).await;
    }
    let mut whose: Vec<(Place, Id)> = counted.iter().map(|o| (o.place, o.asker)).collect();
    let mut once = HashSet::new();
    whose.retain(|one| once.insert(*one));
    // (One person's requests in one place: whichever is named, the call is for them, there.)
    if let ([_], Some(last)) = (whose.as_slice(), counted.last()) {
        return as_asker_of(state, caller, Some((last.asker, last.place, last.message))).await;
    }
    let waking = crate::work::waking_for(agent);
    if whose.is_empty() {
        if let Some((head, place)) = waking {
            return as_asker_of(state, caller, Some((head, place, None))).await;
        }
        if for_someone(tool) || in_name {
            return Err(format!(
                "No request of yours is open: `{tool}` acts for someone (with their rights, or keeping something for \
                 them or in their name), so only for a request still open, within a scheduled wake-up's turn, or, to \
                 follow up one answered in the last day, with `for` naming its message."
            ));
        }
        return Ok(on_its_own());
    }
    if for_someone(tool) || in_name {
        let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
        let named =
            |id: Id| users.iter().find(|u| u.id == id).map_or_else(|| format!("user {id}"), |u| format!("@{}", u.username));
        let listed: Vec<String> = counted
            .iter()
            .filter_map(|o| {
                let what = if o.follow_up { "followed up for" } else { "asked by" };
                o.message.map(|m| format!("message {m} ({what} {} in channel {})", named(o.asker), o.place.0))
            })
            .collect();
        return Err(format!(
            "Several people's requests are open: say which one this call is for with `for`, the message of its request \
             ({}).",
            listed.join(", ")
        ));
    }
    let asker = caller.asker.id;
    let focused = whose.contains(&(focus, asker)) || waking == Some((asker, focus));
    Ok(if focused { caller.clone() } else { on_its_own() })
}

/// The place `channel` is, as the agent is told: `#name`, or a direct conversation.
pub(crate) fn named_place(channel: &Channel) -> String {
    if channel.kind == ChannelKind::Channel { format!("#{}", channel.name) } else { "that direct conversation".to_owned() }
}

/// Refuses what would act on the channel `channel_id` (or wake the agent's session there) when the agent no longer
/// works there: it is not a member of it (taken out, or never in it), or it is archived (see `work::works_in`). Its
/// tools do what a person in a channel can do, but only in its own channels.
pub(crate) async fn working_in(state: &AppState, agent: Id, channel_id: Id) -> Result<(), String> {
    match crate::work::membership(state, agent, channel_id).await {
        crate::work::Membership::Member => return Ok(()),
        crate::work::Membership::Unknown => return Err(crate::work::not_known_in(channel_id)),
        crate::work::Membership::Out => {}
    }
    match crate::chat::channel_by_id(&state.db, channel_id).await {
        Ok(Some(channel)) => Err(crate::work::no_longer_in(&channel)),
        _ => Err(format!("You do not work in channel {channel_id}: nothing of yours runs there.")),
    }
}

/// `caller`, for `whose` (an asker, in a place, and their request, if known) if any, else as it is.
async fn as_asker_of(state: &AppState, caller: &Caller, whose: Option<(Id, Place, Option<Id>)>) -> Result<Caller, String> {
    let Some((asker, place, request)) = whose else { return Ok(caller.clone()) };
    let asker = crate::auth::user_by_id(&state.db, asker).await.ok().flatten().ok_or("Whoever asked it is gone.")?;
    Ok(Caller { asker, place: Some(place), request, ..caller.clone() })
}

/// Does what a tool is called for, for `caller`: what it answers, or why it cannot.
pub async fn call(state: &AppState, caller: &Caller, calls: &Calls, tool: &str, arguments: &Value) -> Result<Value, String> {
    if crate::memory::tools::TOOLS.contains(&tool) {
        return crate::memory::tools::call(state, caller, calls.importing(), tool, arguments).await;
    }
    if calls.importing() {
        return Err("An import has only the memory tools.".into());
    }
    match tool {
        "parties" => parties(state).await,
        "channels" => channels(state, caller).await,
        "read" => read(state, caller, arguments).await,
        "search" => search(state, caller, arguments).await,
        "post" => post(state, caller, calls, arguments).await,
        "draft" => drafting::draft(state, caller, calls, arguments).await,
        "attach" => drafting::attach(state, caller, calls, arguments).await,
        "send" => drafting::send(state, caller, calls, arguments).await,
        "update" => update(state, caller, arguments).await,
        "version" => version(state, caller).await,
        "logs" => logs(state, caller, arguments).await,
        "log" => log(state, caller, arguments).await,
        "archive" => archive(state, caller, arguments).await,
        "release" => release(state, caller, arguments).await,
        "seen" => lookups::seen(state, caller, arguments).await,
        "downloads" => lookups::downloads(state, caller, arguments).await,
        "presence" => lookups::presence(state, caller, arguments).await,
        "profile" => lookups::profile(state, arguments).await,
        "may" => lookups::may(state, caller, arguments).await,
        "session" => lookups::session(state, caller).await,
        "unmerged" => lookups::unmerged(state, caller).await,
        "commits" => lookups::commits(state, arguments).await,
        "notices" => lookups::notices(state, caller, arguments).await,
        "requests" => lookups::requests(state, caller, arguments).await,
        "task" => tasking::task(state, caller, arguments).await,
        "tasks" => tasking::tasks(state, caller, arguments).await,
        "time" => lookups::time_now(state, caller, arguments).await,
        "location" => Ok(crate::whereabouts::place_of(state, caller.asker.id).await),
        "local_prompt" => crate::local_prompt::tool(state, &caller.agent, &caller.asker, arguments).await,
        "edits" => history::edits(state, caller, arguments).await,
        "transcribe" => voice::transcribe(state, caller, arguments).await,
        "unpack" => unpack::unpack(state, caller, arguments).await,
        "edit" => own::edit(state, caller, arguments).await,
        "delete" => own::delete(state, caller, arguments).await,
        "job" => crate::agent_jobs::job(state, caller, calls, arguments).await,
        "jobs" => crate::agent_jobs::jobs(state, caller, arguments).await,
        "watch" => crate::agent_jobs::watch(state, caller, calls, arguments).await,
        "watches" => crate::agent_jobs::watches(state, caller, arguments).await,
        "docs" => crate::manual::docs(arguments),
        tool if browsing::TOOLS.contains(&tool) => browsing::call(state, caller, tool, arguments).await,
        "terminal" => terminal_read::terminal(state, caller, calls, arguments, &crate::terminal::shared()).await,
        tool if crate::server_read::TOOLS.contains(&tool) => crate::server_read::call(state, caller, tool, arguments).await,
        _ => Err(format!("There is no tool called {tool}.")),
    }
}

/// A database problem, as a tool says it.
fn failed(e: crate::error::ApiError) -> String {
    format!("Polybius could not do it ({e}).")
}

/// A party as the tools show it, with their role in the workspace (`head`, `member` or `agent`).
fn party(user: &User) -> Value {
    json!({ "name": user.display_name, "username": user.username, "role": access::workspace_role(user).id() })
}

/// A member of a channel as the tools show them, with their role in it (`lead` first, then as in the workspace).
fn member(user: &User, channel: &Channel) -> Value {
    json!({ "name": user.display_name, "username": user.username, "role": access::role_in(user, Some(channel)).id() })
}

/// Whether a channel has a repository the agent works in.
fn has_repository(state: &AppState, channel: &Channel) -> bool {
    state.git.path_of(channel.id).is_dir()
}

/// The channels the agent knows of: every one. (The agent is autonomous: it knows the workspace as it is, and checks
/// what the person asking it something may see before it tells them, see `may`.)
async fn known_channels(state: &AppState) -> Result<Vec<Channel>, String> {
    crate::chat::all_channels(&state.db).await.map_err(failed)
}

/// Every party, with the channels each is in, and whether the agent may
/// change each one's repository when they ask (Polybius's own rule: they are in it, or they are a head, whose requests
/// reach every channel).
async fn parties(state: &AppState) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = known_channels(state).await?;
    // (When each person joined the workspace and who invited them: what the notice of their joining says, see `joined`.)
    let joined = crate::joined::all_joined(state).await.map_err(failed)?;
    let listed: Vec<Value> = users
        .iter()
        // (An agent a head removed is no longer a party.)
        .filter(|user| !user.removed)
        .map(|user| {
            let theirs: Vec<Value> = channels
                .iter()
                .filter(|c| c.members.contains(&user.id))
                .map(|c| json!({ "channel": format!("#{}", c.name), "may_change": !user.is_agent && has_repository(state, c) }))
                .collect();
            let mut shown = party(user);
            shown["channels"] = Value::Array(theirs);
            shown["may_update"] = Value::Bool(crate::updates::may_update(user));
            if crate::access::reaches_every_channel(user) {
                shown["may_change_every_channel"] = Value::Bool(true);
            }
            if let Some((_, at, by)) = joined.iter().find(|(id, ..)| *id == user.id).filter(|_| !user.is_agent) {
                shown["joined"] = json!(time(*at, false));
                if let Some(by) = by {
                    shown["invited_by"] = json!(format!("@{}", by.username));
                }
            }
            shown
        })
        .collect();
    Ok(json!({ "parties": listed }))
}

/// Every channel, with its members, and the archived ones the admin lets the agent read.
async fn channels(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = known_channels(state).await?;
    let archived = crate::archive::readable_archived(state, caller.agent.id).await.map_err(failed)?;
    let mut listed: Vec<Value> = channels
        .iter()
        .map(|c| {
            let members: Vec<Value> = users.iter().filter(|u| c.members.contains(&u.id)).map(|u| member(u, c)).collect();
            json!({
                "id": c.id,
                "name": format!("#{}", c.name),
                "display_name": c.shown_name(),
                "topic": c.topic,
                "repository": has_repository(state, c),
                "members": members,
            })
        })
        .collect();
    // (Archived: no one is in them; read only.)
    listed.extend(archived.iter().map(|c| {
        json!({
            "id": c.id,
            "name": format!("#{}", c.name),
            "display_name": c.shown_name(),
            "topic": c.topic,
            "repository": has_repository(state, c),
            "members": [],
            "archived": true,
        })
    }));
    Ok(json!({ "channels": listed }))
}

/// Where a tool reads or writes: a party (`@username`), for the agent's direct conversation with them, or a channel
/// (`#name`: its slug, else its display name when no other channel has it, else its id).
enum Target {
    Party(User),
    Channel(Channel),
}

/// The party or channel a tool is given.
async fn target(state: &AppState, given: &str) -> Result<Target, String> {
    let given = given.trim();
    // (Its prompt shows every `@` as a full-width one, which it may give back.)
    if let Some(username) = given.strip_prefix('@').or_else(|| given.strip_prefix('\u{FF20}')) {
        let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
        return users
            .into_iter()
            .find(|u| u.username.eq_ignore_ascii_case(username.trim()))
            .map(Target::Party)
            .ok_or_else(|| format!("No one in the workspace is called @{}: `parties` lists everyone.", username.trim()));
    }
    let Some(name) = given.strip_prefix('#') else {
        return Err("Give a party as @username, or a channel as #name.".into());
    };
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    find_channel(channels, name.trim()).map(Target::Channel)
}

/// The channel a name gives: the one with that slug (as written, else in any case), else the one with that display
/// name (likewise), else the one with that id.
fn find_channel(channels: Vec<Channel>, name: &str) -> Result<Channel, String> {
    let lower = name.to_lowercase();
    let ways: [&dyn Fn(&Channel) -> bool; 4] =
        [&|c| c.name == name, &|c| c.name.to_lowercase() == lower, &|c| c.shown_name() == name, &|c| {
            c.shown_name().to_lowercase() == lower
        }];
    for way in ways {
        let mut called: Vec<&Channel> = channels.iter().filter(|c| way(c)).collect();
        match called.len() {
            0 => continue,
            1 => return Ok(called.remove(0).clone()),
            _ => return Err(format!("Several channels are called #{name}: name one by its id (#ID), from `channels`.")),
        }
    }
    polybius_protocol::Named::parse(name)
        .map(|named| named.id(polybius_protocol::Kind::Channel))
        .and_then(|id| channels.into_iter().find(|c| c.id == id))
        .ok_or_else(|| format!("There is no channel #{name}: `channels` lists them."))
}

/// A message's id a tool is given, if any: its identifier, or the number that named it before identifiers (which old
/// notes and links still carry).
fn id_in(arguments: &Value, key: &str) -> Result<Option<Id>, String> {
    named_in(arguments, key, Kind::Message)
}

/// The id of a record of `kind` a tool is given as `key`, if any: its identifier, or its old number.
pub(crate) fn named_in(arguments: &Value, key: &str, kind: Kind) -> Result<Option<Id>, String> {
    let wrong = || format!("`{key}` is an id (twelve letters and digits).");
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_i64().map(|n| Some(Id::of_number(kind, n))).ok_or_else(wrong),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => Named::parse(s).map(|named| Some(named.id(kind))).ok_or_else(wrong),
        _ => Err(wrong()),
    }
}

/// The position of the message `id` (given as `key`), for paging (see `MessageAt`): an unknown one is refused.
async fn position(state: &AppState, id: Id, key: &str) -> Result<polybius_protocol::Timestamp, String> {
    crate::chat::position_of(&state.db, id).await.map_err(failed)?.ok_or_else(|| format!("There is no message {id} (`{key}`)."))
}

/// The thread `root` names in `channel`: its first message's id (a reply's thread, if a reply is given).
async fn thread_in(state: &AppState, channel: &Channel, root: Option<Id>) -> Result<Option<Id>, String> {
    let Some(root) = root else { return Ok(None) };
    let message = crate::chat::message_by_id(&state.db, root).await.map_err(failed)?;
    match message.filter(|m| m.channel_id == channel.id) {
        Some(m) => Ok(Some(m.thread_root.unwrap_or(m.id))),
        None => Err(format!("There is no message {root} there.")),
    }
}

/// Whether the agent may write to `place`: to any party but itself, in any channel (which it joins if it is not in it).
/// It is autonomous: what it writes, and to whom, is its own judgement.
fn may_write(caller: &Caller, place: &Target) -> Result<(), String> {
    match place {
        Target::Party(party) if party.id == caller.agent.id => Err("That is you: write to someone else.".into()),
        Target::Channel(channel) if channel.archived_at.is_some() => {
            Err(format!("#{} is archived: it is read only.", channel.name))
        }
        _ => Ok(()),
    }
}

/// Whether the agent may write in its asker's name to `place`: they let the agents write for them (their settings),
/// and may write there themselves (a channel they are in; anyone but the agent itself, in their direct conversation).
async fn may_write_for(state: &AppState, caller: &Caller, place: &Target) -> Result<(), String> {
    let asker = as_now(state, &caller.asker).await?;
    if asker.is_agent {
        return Err("You write in a person's name only, and you work for an agent now.".into());
    }
    if !crate::signing::agents_write(state, &asker).await {
        return Err(format!(
            "{} does not let the agents write in their name (their settings, In your name): write as yourself, or ask them to turn it on.",
            asker.display_name
        ));
    }
    match place {
        Target::Party(party) if party.id == caller.agent.id => {
            Err(format!("That is you: in {}'s name, write to someone else.", asker.display_name))
        }
        Target::Channel(channel) if !channel.members.contains(&asker.id) => Err(format!(
            "{} is not in #{}: in their name, you write only where they may write themselves.",
            asker.display_name, channel.name
        )),
        _ => Ok(()),
    }
}

/// Where the agent writes to `place`: the conversation (its direct one with a party, opened the first time; a channel it
/// is in: its access to a channel is its own membership, which the heads and the channel's leads give), how it is
/// named, and the thread `thread` names in it.
async fn enter(
    state: &AppState,
    agent: &User,
    place: Target,
    thread: Option<Id>,
) -> Result<(Channel, String, Option<Id>), String> {
    let (channel, said) = match place {
        Target::Party(party) => {
            let _gate = state.writes.lock().await;
            let direct = crate::chat::direct_between(state, agent.id, party.id).await.map_err(failed)?.0;
            (direct, format!("@{}", party.username))
        }
        Target::Channel(channel) => {
            if !channel.members.contains(&agent.id) {
                return Err(format!(
                    "You are not in #{}: you write only in the channels you are in (its leads or a head add you).",
                    channel.name
                ));
            }
            (channel.clone(), format!("#{}", channel.name))
        }
    };
    let thread_root = thread_in(state, &channel, thread).await?;
    Ok((channel, said, thread_root))
}

/// Whether a message the agent posts or sends asks the other agents it addresses (`wake`, true unless said false).
fn wakes(arguments: &Value) -> bool {
    arguments["wake"].as_bool() != Some(false)
}

/// Keeps who asked for a message the agent posted or sent, and where it wrote it, for its turn's answer.
async fn record(state: &AppState, calls: &Calls, asker: &User, posted: &Message, said: &str, wake: bool) {
    held(&calls.wrote).push((posted.channel_id, posted.thread_root));
    let recorded = state
        .db
        .conn()
        .await
        .execute(
            "INSERT INTO agent_posts (message_id, channel_id, asked_by, created_at) VALUES (?1, ?2, ?3, ?4)",
            (posted.id, posted.channel_id, asker.id, now()),
        )
        .await;
    if let Err(e) = recorded {
        tracing::error!("The agent's message {} could not be recorded: {e}", posted.id);
    }
    tracing::info!("The agent wrote message {} to {said}, for {}", posted.id, asker.username);
    // Another agent it writes to is asked, as by a person, and works for the same person; or only told, with no turn
    // of its own, when the message needs no answer (`wake` false).
    crate::agents::consider_from_agent(state, posted, asker, wake);
}

/// `post`: a message from the agent at once, to a party or in a channel, recorded with who asked. Answers its id.
async fn post(state: &AppState, caller: &Caller, calls: &Calls, arguments: &Value) -> Result<Value, String> {
    let (asker, agent) = (&caller.asker, &caller.agent);
    let text = arguments["text"].as_str().unwrap_or_default().trim();
    if text.is_empty() {
        return Err("A message cannot be empty.".into());
    }
    clock::refused(text, "posted")?;
    numbers::refused(text, "posted")?;
    let to = arguments["to"].as_str().unwrap_or_default();
    let thread = id_in(arguments, "thread")?;
    let place = target(state, to).await?;
    may_write(caller, &place)?;
    let in_their_name = arguments["in_their_name"].as_bool().unwrap_or(false);
    if in_their_name {
        may_write_for(state, caller, &place).await?;
    }
    let counted = calls.count()?;
    let made = async {
        if in_their_name {
            let (channel, said) = match place {
                Target::Party(party) => {
                    let _gate = state.writes.lock().await;
                    let direct = crate::chat::direct_between(state, asker.id, party.id).await.map_err(failed)?.0;
                    (direct, format!("@{}", party.username))
                }
                Target::Channel(channel) => {
                    let said = format!("#{}", channel.name);
                    (channel, said)
                }
            };
            let thread_root = thread_in(state, &channel, thread).await?;
            let form = NewMessage { body: text.to_owned(), thread_root, attachments: Vec::new(), anchor: None };
            let via = polybius_protocol::Via {
                agent_id: agent.id,
                asked_in: caller.place.map(|(channel, _)| channel),
                asked_thread: caller.place.and_then(|(_, thread)| thread),
            };
            let (posted, _) = crate::chat::post_via(state, channel.id, asker, form, via)
                .await
                .map_err(|e| format!("It could not be posted: {e}"))?;
            return Ok::<_, String>((posted, format!("{said}, in {}'s name", asker.display_name)));
        }
        let (channel, said, thread_root) = enter(state, agent, place, thread).await?;
        let form = NewMessage { body: text.to_owned(), thread_root, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(state, channel.id, agent, form, None)
            .await
            .map_err(|e| format!("It could not be posted: {e}"))?;
        Ok::<_, String>((posted, said))
    };
    let (posted, said) = made.await.inspect_err(|_| calls.uncount(counted))?;
    record(state, calls, asker, &posted, &said, wakes(arguments)).await;
    Ok(json!({ "id": posted.id, "to": said, "thread": posted.thread_root }))
}

/// A party as it is now (an admin may have changed what it may do since the work began).
async fn as_now(state: &AppState, user: &User) -> Result<User, String> {
    crate::auth::user_by_id(&state.db, user.id)
        .await
        .map_err(failed)?
        .ok_or_else(|| format!("{} is no longer in the workspace.", user.display_name))
}

/// `update`: updates Polybius to what it follows in its update source, if an admin lets the agent update, for someone
/// with a terminal on the server (people update only from there), and its
/// session has no background task running (the restart would wait for it). Whether someone who asks for it may have it
/// is the agent's to check (`may`). It starts in the background and answers at once; the restart waits for the agent's
/// work to end, which the answer says.
async fn update(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let (agent, asker) = (as_now(state, &caller.agent).await?, caller.asker.clone());
    if !crate::updates::may_update(&agent) {
        return Err("You may not update Polybius: no admin has let you (Server → Settings → Updates).".into());
    }
    // (People update only from a terminal on the server: an agent updates only for someone who has one.)
    if crate::access::require_of(&state.db, &asker, access::Act::UseTerminal).await.is_err() {
        return Err(format!(
            "Not for {}: Polybius is updated only for someone with a terminal on the server (the Server view).",
            asker.display_name
        ));
    }
    // (A restart ends every call: no update while one is under way, in any workspace of the server.)
    if crate::deploy::calls_under_way(state) {
        return Err("Not now: a call is under way, and the restart would end it. `presence` shows the calls; update \
                    once they have ended."
            .into());
    }
    if caller.seat().is_some_and(|seat| crate::resident::in_background(seat.agent)) {
        return Err(format!(
            "Not now: your subagents or background commands are still running here, and the restart would wait for them. \
             Wait until they finish, or say so to {}.",
            asker.display_name
        ));
    }
    if args.get("after_turn").and_then(Value::as_bool).unwrap_or(false) {
        let Some(seat) = caller.seat() else {
            return Err("`after_turn` works only for work in a place: call `update` without it.".into());
        };
        crate::wakeups::updated_from(state, agent.id, seat.place, asker.id).await;
        crate::updates::after_turn(seat, agent, asker);
        return Ok(json!({
            "updating": "once this turn ends",
            "next": "Once this turn ends, your commits of it come in and the update starts from them; then Polybius \
                     restarts into it. Say that it is coming, keep your memory current, and end your turn now. If it \
                     cannot start, your next input here says why; once Polybius is back, it wakes you to carry on.",
        }));
    }
    let commit = crate::updates::apply(state, &agent, Some(&asker), caller.seat())
        .await
        .map_err(|e| format!("The update could not start: {e}"))?;
    tracing::info!("The agent updates Polybius to {commit}, for {}", asker.username);
    if let Some(seat) = caller.seat() {
        crate::wakeups::updated_from(state, agent.id, seat.place, asker.id).await;
    }
    Ok(json!({
        "updating_to": crate::deploy::named(None, &commit),
        "next": "It gets ready now (a build, or a release downloaded and checked), then Polybius restarts into it once your work ends: say that it started, keep your \
                 memory current, end your turn now, and do not wait for it. Once it is back, Polybius wakes you to see \
                 that it is live and carry on your work.",
    }))
}

/// Which log a tool names: `workspace` (or nothing), or a channel (`#name`).
async fn book(state: &AppState, given: Option<&str>) -> Result<crate::logbook::Book, String> {
    match given.map(str::trim).filter(|g| !g.is_empty()) {
        None => Ok(crate::logbook::Book::Workspace),
        Some(g) if g.eq_ignore_ascii_case("workspace") => Ok(crate::logbook::Book::Workspace),
        Some(g) => match target(state, g).await? {
            Target::Channel(channel) if channel.kind != ChannelKind::Direct => Ok(crate::logbook::Book::Channel(channel)),
            _ => Err("A log is the workspace's (`workspace`) or a channel's (`#name`): a direct conversation's entries \
                      are in the workspace's."
                .into()),
        },
    }
}

/// `logs`: a log's entries in a span of time (the last day's if none is given), oldest first, each with its moment:
/// the workspace's (only what is about the conversations the person the agent works for is in, unless they have a
/// terminal on the server), or a channel's they may read.
async fn logs(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let asker = &caller.asker;
    let book = book(state, args["place"].as_str()).await?;
    let all = crate::access::require_of(&state.db, asker, access::Act::UseTerminal).await.is_ok();
    if let crate::logbook::Book::Channel(channel) = &book
        && !all
        && crate::chat::accessible_channel(&state.db, channel.id, asker).await.is_err()
    {
        return Err(format!("{} cannot read #{}, so neither can you for them.", asker.display_name, channel.name));
    }
    let time = |key: &str| -> Result<Option<i64>, String> {
        match args[key].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            None => Ok(None),
            Some(t) => crate::db::parse_utc(t)
                .map(Some)
                .ok_or_else(|| format!("`{key}` is a time in UTC, such as 2026-11-22 09:30 (or a day, 2026-11-22).")),
        }
    };
    let to = time("to")?.map_or_else(crate::db::now, |t| {
        if args["to"].as_str().is_some_and(|s| s.trim().len() == 10) { t + 86_400_000 - 1 } else { t }
    });
    let from = time("from")?.unwrap_or(to - 86_400_000);
    let kinds: Vec<String> = match &args["kind"] {
        Value::String(k) if !k.trim().is_empty() => vec![k.trim().to_owned()],
        Value::Array(ks) => ks.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    if let Some(unknown) = kinds.iter().find(|k| !crate::logbook::kind::ALL.contains(&k.as_str())) {
        return Err(format!("There is no kind {unknown}: {}.", crate::logbook::kind::ALL.join(", ")));
    }
    let last = args["last"].as_u64().map_or(100, |n| n.clamp(1, 500)) as usize;
    // (The conversations they are in: what the workspace's log says of the others is left out.)
    let visible: std::collections::HashSet<Id> = if all {
        std::collections::HashSet::new()
    } else {
        let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
        channels.into_iter().filter(|c| c.members.contains(&asker.id)).map(|c| c.id).collect()
    };
    let span = crate::logbook::Span { from, to, kinds: &kinds, last: last + 1 };
    let mut entries = crate::logbook::read(state, &book, &span, |id| all || visible.contains(&id)).await;
    let more = entries.len() > last;
    if more {
        entries.remove(0);
    }
    let shown: Vec<Value> = entries.iter().map(crate::logbook::Entry::shown).collect();
    Ok(json!({
        "log": match &book {
            crate::logbook::Book::Workspace => "workspace".to_owned(),
            crate::logbook::Book::Channel(c) => format!("#{}", c.name),
        },
        "from": format!("{} UTC", crate::db::utc(from)),
        "to": format!("{} UTC", crate::db::utc(to)),
        "entries": shown,
        "earlier_in_span": more,
    }))
}

/// `log`: writes an entry in a channel's log, as the agent, for the person it works for (who may change the channel).
async fn log(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let asker = &caller.asker;
    let crate::logbook::Book::Channel(channel) = book(state, args["place"].as_str()).await? else {
        return Err("Give the channel whose log to write in (`#name`): the workspace's log is Polybius's own.".into());
    };
    if !crate::access::may_change_channel(asker, &channel) {
        let (name, channel) = (&asker.display_name, &channel.name);
        return Err(format!("{name} may not change #{channel}, so you cannot write in its log for them."));
    }
    working_in(state, caller.agent.id, channel.id).await?;
    let text = args["text"].as_str().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Err("Say what happened (`text`).".into());
    }
    if text.chars().count() > 16_000 {
        return Err("An entry is 16,000 characters at most: say it shorter, or in several.".into());
    }
    let title = args["title"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let text = match title {
        Some(title) => format!("**{}**\n\n{text}", title.replace('\n', " ")),
        None => text.to_owned(),
    };
    let who = format!("{} for {}", caller.agent.display_name, asker.display_name);
    let entry = crate::logbook::Entry::new(crate::logbook::kind::NOTE, &who, text);
    let at = format!("{} UTC", crate::db::utc(entry.at));
    crate::logbook::write(state, &crate::logbook::Book::Channel(channel.clone()), entry).await;
    Ok(json!({ "written": true, "log": format!("#{}", channel.name), "at": at }))
}

/// `archive`: takes a file or a folder out of a channel's repository into the archive (see `folders::archive_path`),
/// when the heads let the agent archive, for someone who may change that channel.
async fn archive(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let agent = as_now(state, &caller.agent).await?;
    let asker = as_now(state, &caller.asker).await?;
    if !crate::archiving::agent_may(state, agent.id).await {
        return Err("The heads have not let you archive (your settings, at the end of your profile: Rights): ask one of them.".into());
    }
    let Some(place) = args["channel"].as_str().map(str::trim).filter(|c| !c.is_empty()) else {
        return Err("Say whose repository (`channel`, `#name`).".into());
    };
    let channel = match target(state, place).await? {
        Target::Channel(channel) if channel.kind == ChannelKind::Channel && channel.archived_at.is_none() => channel,
        _ => return Err("Only a channel's repository has files to archive (`#name`).".into()),
    };
    if !crate::access::may_change_channel(&asker, &channel) {
        let (name, channel) = (&asker.display_name, &channel.name);
        return Err(format!("{name} may not change #{channel}, so you cannot archive in it for them."));
    }
    working_in(state, agent.id, channel.id).await?;
    let Some(path) = args["path"].as_str().filter(|p| !p.trim().is_empty()) else {
        return Err("Say what to archive (`path`, in the repository: `old/notes.md`, `drafts`).".into());
    };
    state.git.available().map_err(failed)?;
    let repo = state.git.path_of(channel.id);
    if !repo.exists() {
        return Err(format!("#{} has no repository yet.", channel.name));
    }
    let kept = crate::folders::archive_path(state, &channel, &repo, path, &agent, Some(&asker)).await.map_err(failed)?;
    Ok(
        json!({ "archived": path.trim().trim_matches('/'), "channel": format!("#{}", channel.name), "kept": kept.to_string_lossy() }),
    )
}

/// `release`: cuts a release of a channel's repository by its versioning scheme (see `versioning`), for someone who may
/// change that channel.
async fn release(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let agent = as_now(state, &caller.agent).await?;
    let asker = as_now(state, &caller.asker).await?;
    let Some(place) = args["channel"].as_str().map(str::trim).filter(|c| !c.is_empty()) else {
        return Err("Say whose repository (`channel`, `#name`).".into());
    };
    let channel = match target(state, place).await? {
        Target::Channel(channel) if channel.kind == ChannelKind::Channel && channel.archived_at.is_none() => channel,
        _ => return Err("Only a channel's repository has versions (`#name`).".into()),
    };
    if !crate::access::may_change_channel(&asker, &channel) {
        let (name, channel) = (&asker.display_name, &channel.name);
        return Err(format!("{name} may not change #{channel}, so you cannot release it for them."));
    }
    working_in(state, agent.id, channel.id).await?;
    let step = crate::versioning::Step::parse(
        args["action"].as_str().unwrap_or_default(),
        args["name"].as_str(),
        args["number"].as_u64(),
        args["branch"].as_str(),
    )?;
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    state.git.available().map_err(failed)?;
    let repo = state.git.path_of(channel.id);
    if !repo.exists() {
        return Err(format!("#{} has no repository yet.", channel.name));
    }
    let released =
        crate::versioning::release(state, &channel, &repo, step, dry_run, &agent, Some(&asker)).await.map_err(failed)?;
    let mut answer = serde_json::to_value(&released).map_err(|e| e.to_string())?;
    answer["channel"] = json!(format!("#{}", channel.name));
    answer["versioning"] = json!(crate::versioning::scheme_name(channel.versioning));
    Ok(answer)
}

/// Which version of Polybius runs: with what is not in it yet and how updates go, for an agent that may update or
/// works for someone who may (what `polybius update` says on the server); else only which version runs.
async fn version(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let agent = as_now(state, &caller.agent).await?;
    let asker = as_now(state, &caller.asker).await?;
    if crate::updates::may_update(&agent) || crate::updates::may_update(&asker) {
        crate::updates::check_if_stale(state).await;
        // (With how the last update went, step by step, as its log ends: the server's own file, which the agent
        // cannot read.)
        let log = crate::deploy::tail(&state.layout.update_log());
        return Ok(json!({
            "version": crate::updates::described(state).await.map_err(failed)?,
            "last_update_log": (!log.is_empty()).then_some(log),
        }));
    }
    let running = crate::updates::overview(state).await.map_err(failed)?.running;
    Ok(json!({
        "runs": running.commit.as_deref().map_or_else(
            || "a version built by hand: which commit is not known".to_owned(),
            |commit| crate::deploy::named(running.follows.as_deref(), commit),
        ),
        "built_at": running.built_at.map(crate::db::utc),
    }))
}

/// Where the agent reads `from`: its direct conversation with a party (none if there is none yet), or a channel it is
/// in, or an archived one the admin lets it read. With how it is named. (It reads with its own rights: what it may pass
/// on to whoever asks is its to check, see `may`.)
async fn readable(state: &AppState, caller: &Caller, from: &str) -> Result<(Option<Channel>, String), String> {
    let agent = &caller.agent;
    let found = match target(state, from).await {
        Ok(found) => found,
        // An archived channel the admin lets it read, for this request (no one is in it: only reading).
        Err(problem) => {
            let Some(name) = from.trim().strip_prefix('#').or_else(|| from.trim().strip_prefix('\u{FF03}')) else {
                return Err(problem);
            };
            let archived = crate::archive::readable_archived(state, agent.id).await.map_err(failed)?;
            return match find_channel(archived, name.trim()) {
                Ok(channel) => {
                    let said = format!("#{} (archived)", channel.name);
                    Ok((Some(channel), said))
                }
                Err(_) => Err(problem),
            };
        }
    };
    match found {
        Target::Party(party) => {
            if party.id == agent.id {
                return Err("That is you: read someone's conversation with you.".into());
            }
            let direct = crate::chat::direct_of(&state.db, agent.id, party.id).await.map_err(failed)?;
            Ok((direct, format!("@{}", party.username)))
        }
        Target::Channel(channel) => {
            if !channel.members.contains(&agent.id) {
                return Err(format!("You are not in #{}: you read only the channels you are in.", channel.name));
            }
            let said = format!("#{}", channel.name);
            Ok((Some(channel), said))
        }
    }
}

/// `read`: a conversation the agent is in and the asker can see too, oldest first: what is new there since the agent
/// last read it (`new`: the messages after its mark, the newest `limit` of them, and before them those it had read and
/// were edited since), or a page of it (`before` pages back). Neither asked for, it gives what is new if anything is,
/// else the latest page. The agent has read the place then: its mark moves up to the newest message it was given (an
/// older page moves nothing back). The files of what it is given go into the inbox of its piece of work, where it opens
/// them. A message it had read and was edited since comes as how many times it was edited, pointing at `edits`, not
/// its text again, unless asked for `whole`.
async fn read(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let from = arguments["from"].as_str().unwrap_or_default();
    let thread = id_in(arguments, "thread")?;
    let before = match (id_in(arguments, "before")?, id_in(arguments, "through")?) {
        (Some(_), Some(_)) => return Err("`before` reads older than a message, `through` up to one: give one.".into()),
        (Some(before), None) => Some(position(state, before, "before").await?),
        // (Up to it and itself: before the next position, as no two messages share one.)
        (None, Some(through)) => Some(position(state, through, "through").await? + 1),
        (None, None) => None,
    };
    let limit = arguments["limit"].as_i64().unwrap_or(READ_DEFAULT).clamp(1, READ_MAX);
    let asked = match &arguments["new"] {
        Value::Null => None,
        Value::Bool(new) => Some(*new),
        _ => return Err("`new` is true or false.".into()),
    };
    if asked == Some(true) && before.is_some() {
        return Err("`new` gives what is new there, `before` and `through` page back: ask for one or the other.".into());
    }
    let whole = match &arguments["whole"] {
        Value::Null => false,
        Value::Bool(whole) => *whole,
        _ => return Err("`whole` is true or false.".into()),
    };
    let (channel, said) = readable(state, caller, from).await?;
    let Some(channel) = channel else { return Ok(json!({ "from": said, "messages": [], "older": false })) };
    let thread_root = thread_in(state, &channel, thread).await?;
    let agent = caller.agent.id;
    // (When it last read there, before this read: what it had read and was edited since is counted from then.)
    let read_at = crate::reads::last_read(&state.db, agent, channel.id, thread_root).await.map_err(failed)?.map(|(_, at)| at);
    let news = match (asked, before) {
        (Some(true), _) | (None, None) => Some(crate::notices::news(state, agent, (channel.id, thread_root), limit).await?),
        _ => None,
    };
    // (Not asked for, and nothing is new: the latest page.)
    let news = news.filter(|news| asked == Some(true) || !news.is_empty());
    let new = news.is_some();
    let (messages, edited, left_out) = match news {
        Some(news) => {
            if let Some(newest) = news.newest {
                crate::reads::mark(state, agent, &channel, thread_root, newest).await;
            }
            if !news.edited.is_empty() {
                crate::reads::reread(&state.db, agent, channel.id, thread_root, now()).await;
            }
            (news.messages, news.edited, news.left_out)
        }
        None => {
            // (One more than asked says whether there are older ones.)
            let before = before.unwrap_or(polybius_protocol::Timestamp::MAX);
            let mut messages =
                crate::chat::messages_before(&state.db, channel.id, thread_root, before, limit + 1).await.map_err(failed)?;
            if messages.len() as i64 > limit {
                messages.remove(0);
            }
            if let Some(newest) = messages.last() {
                crate::reads::mark(state, agent, &channel, thread_root, newest.at()).await;
            }
            (messages, HashSet::new(), 0)
        }
    };
    // What it had read and was edited since comes as how many times, not its text again (unless asked for whole): a
    // message edited only before Polybius kept edits comes whole.
    let mut withheld = std::collections::HashMap::new();
    if let (false, Some(read_at)) = (whole, read_at) {
        for id in &edited {
            let count = crate::message_edits::count_since(&state.db, *id, read_at).await.map_err(failed)?;
            if count > 0 {
                withheld.insert(*id, count);
            }
        }
    }
    let first = messages.first().map(Message::at);
    let oldest = first.map_or(polybius_protocol::Timestamp::MAX, |m| m.at);
    let older = !crate::chat::messages_before(&state.db, channel.id, thread_root, oldest, 1).await.map_err(failed)?.is_empty();
    let inbox = given(state, caller, &messages).await;
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let shown: Vec<Value> = messages
        .iter()
        .map(|m| {
            let mut shown = message(m, &users, inbox.as_ref());
            if edited.contains(&m.id) {
                shown["edited_since_you_read"] = Value::Bool(true);
            }
            match withheld.get(&m.id) {
                Some(count) => edited_since(&shown, m.id, *count),
                None => shown,
            }
        })
        .collect();
    let mut answer = json!({ "from": said, "thread": thread_root, "new": new, "messages": shown, "older": older });
    if new && shown.is_empty() {
        answer["note"] = json!("Nothing is new there since you last read it.");
    } else if left_out > 0 {
        answer["left_out"] = json!(left_out);
        let first = first.map(|m| m.id.to_string()).unwrap_or_default();
        answer["note"] = json!(format!(
            "{left_out} older new {} not shown: page back with `before` \"{first}\".",
            if left_out == 1 { "message is" } else { "messages are" }
        ));
    }
    Ok(answer)
}

/// `search`: the messages holding every word asked for (in their text, or a voice message's transcript), in one
/// conversation (`in`, as `read` takes it) or in every one the agent is in, newest first, each with where it is (and
/// its thread) for `read` to take it from there. It marks nothing read.
async fn search(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let text = arguments["text"].as_str().unwrap_or_default();
    let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    if words.is_empty() {
        return Err("Say what to look for in `text`.".into());
    }
    if words.len() > SEARCH_WORDS {
        return Err(format!("Look for {SEARCH_WORDS} words at most."));
    }
    let limit = arguments["limit"].as_i64().unwrap_or(SEARCH_DEFAULT).clamp(1, SEARCH_MAX);
    let before = match id_in(arguments, "before")? {
        Some(before) => Some(position(state, before, "before").await?),
        None => None,
    };
    let agent = caller.agent.id;
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    // Where it looks, each with how `read` names it.
    let places: Vec<(Channel, String)> = match arguments["in"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        Some(place) => match readable(state, caller, place).await? {
            (Some(channel), said) => vec![(channel, said)],
            (None, said) => return Ok(json!({ "in": said, "messages": [], "older": false })),
        },
        None => crate::chat::conversations_of(&state.db, agent)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|c| {
                let said = place_named(&c, agent, &users);
                (c, said)
            })
            .collect(),
    };
    let ids: Vec<Id> = places.iter().map(|(c, _)| c.id).collect();
    let mut found = crate::chat::search_ids(state, &ids, &words, before, limit + 1).await.map_err(failed)?;
    let older = found.len() as i64 > limit;
    found.truncate(limit as usize);
    let mut messages = crate::chat::messages_by_ids(&state.db, &found).await.map_err(failed)?;
    messages.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    let shown: Vec<Value> = messages
        .iter()
        .map(|m| {
            let mut shown = message(m, &users, None);
            if let Some((_, said)) = places.iter().find(|(c, _)| c.id == m.channel_id) {
                shown["in"] = json!(said);
            }
            if let Some(root) = m.thread_root {
                shown["thread"] = json!(root);
            }
            if let Some(text) = shown["text"].as_str().filter(|t| t.chars().count() > SEARCH_TEXT) {
                let cut: String = text.chars().take(SEARCH_TEXT).collect();
                shown["text"] = json!(format!("{cut}…"));
                shown["cut"] = Value::Bool(true);
            }
            shown
        })
        .collect();
    let mut answer = json!({ "text": text, "messages": shown, "older": older });
    if let [(_, said)] = places.as_slice()
        && arguments["in"].is_string()
    {
        answer["in"] = json!(said);
    }
    if shown.is_empty() {
        answer["note"] = json!("No message holds all those words there.");
    } else if older {
        let last = messages.last().map(|m| m.id.to_string()).unwrap_or_default();
        answer["note"] = json!(format!("There are older ones: ask again with `before` \"{last}\"."));
    }
    Ok(answer)
}

/// How `read` names a conversation the agent is in: `#channel`, or `@party` for its direct conversation with them.
fn place_named(channel: &Channel, agent: Id, users: &[User]) -> String {
    if channel.kind == ChannelKind::Channel {
        return format!("#{}", channel.name);
    }
    let other = channel.members.iter().find(|id| **id != agent).copied().unwrap_or(agent);
    users.iter().find(|u| u.id == other).map_or_else(|| format!("#{}", channel.id), |u| format!("@{}", u.username))
}

/// A message the agent had read and was edited `count` times since, as `read` shows it (`shown`: as it shows a message):
/// who wrote it and when, how many times it was edited, and how to see what changed, without its text again.
fn edited_since(shown: &Value, id: Id, count: i64) -> Value {
    let times = if count == 1 { "once".to_owned() } else { format!("{count} times") };
    let mut short = json!({
        "id": id,
        "edited_since_you_read": true,
        "edits_since_you_read": count,
        "note": format!(
            "Edited {times} since you read it: `edits` shows what changed ({{\"message\": \"{id}\"}}); `read` with \
             `whole` true gives its whole text."
        ),
    });
    for key in ["author", "username", "role", "time", "replies", "edits", "kind"] {
        if let Some(value) = shown.get(key) {
            short[key] = value.clone();
        }
    }
    short
}

/// The files of the messages the agent reads, given to it in its inbox (see `inbox`): none outside a piece of work, or
/// when they could not be given (it is told only their names then).
async fn given(state: &AppState, caller: &Caller, messages: &[Message]) -> Option<crate::inbox::Inbox> {
    caller.place?;
    if messages.iter().all(|m| m.attachments.iter().all(|a| a.kind == AttachmentKind::Voice)) {
        return None;
    }
    let shown = crate::work::view::home(&state.layout, &caller.agent.username).join("inbox");
    let mut inbox = crate::inbox::Inbox::of_agent(&state.layout, &shown);
    inbox.replan(messages);
    match inbox.fill(state).await {
        Ok(()) => Some(inbox),
        Err(problem) => {
            tracing::warn!("The files the agent read could not be given to it: {problem}");
            None
        }
    }
}

/// A time as the tools show it: in UTC, to the minute (`seconds`: to the second).
pub(crate) fn time(at: i64, seconds: bool) -> String {
    let time = crate::db::utc(at);
    format!("{} UTC", &time[..if seconds { 19 } else { 16 }])
}

/// The device a message was sent from, in words: its name and its kind ("iPhone, a phone"), or its kind alone.
pub(crate) fn device_words(device: &polybius_protocol::SentFrom) -> String {
    let kind = device.kind.as_str();
    let article = format!("a {kind}");
    if device.name.trim().is_empty() { article } else { format!("{}, {article}", device.name.trim()) }
}

/// A file placed in a message's text, as `read` shows it there: `[attached: name, at path]`, or a voice message by its
/// length and transcript (`[voice 0:12: "…"]`).
fn placed(attachment: &polybius_protocol::Attachment, inbox: Option<&crate::inbox::Inbox>) -> String {
    if attachment.kind != AttachmentKind::Voice {
        return format!("[attached: {}]", crate::inbox::given(inbox, attachment));
    }
    let seconds = attachment.duration_ms.unwrap_or(0).max(0).div_euclid(1000);
    let length = format!("{}:{:02}", seconds / 60, seconds % 60);
    let sound = crate::inbox::sound(inbox, attachment).map(|at| format!(", its sound at {at}")).unwrap_or_default();
    match attachment.transcript.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(said) => format!("[voice {length}: \"{said}\"{sound}]"),
        None => format!("[voice {length}, no transcript yet{sound}]"),
    }
}

/// A message as `read` shows it: who wrote it (with their role), when, what it says (with `[attached: name, at path]`
/// where it placed a file, the path in `inbox`, if given; `[voice 0:12: "…"]` where it placed a voice message), and
/// what it carries (each file by name and where it is, each
/// voice message by its transcript).
fn message(m: &Message, users: &[User], inbox: Option<&crate::inbox::Inbox>) -> Value {
    let author = users.iter().find(|u| u.id == m.author_id);
    let attachments: Vec<String> = m
        .attachments
        .iter()
        .map(|a| match (&a.kind, &a.transcript) {
            (AttachmentKind::Voice, Some(t)) if !t.is_empty() => match crate::inbox::sound(inbox, a) {
                Some(at) => format!("voice message: {t} (its sound at {at})"),
                None => format!("voice message: {t}"),
            },
            (AttachmentKind::Voice, _) => match crate::inbox::sound(inbox, a) {
                Some(at) => format!("voice message, no transcript (its sound at {at})"),
                None => "voice message, no transcript".to_owned(),
            },
            _ => crate::inbox::given(inbox, a),
        })
        .collect();
    let mut shown = json!({
        "id": m.id,
        "author": author.map_or("Someone", |u| u.display_name.as_str()),
        "username": author.map(|u| u.username.as_str()),
        "role": author.map(|a| access::workspace_role(a).id()),
        "time": time(m.created_at, false),
        "text": polybius_protocol::marks::replace(&m.body, |id| m.attachments.iter().find(|a| a.id == id).map(|a| placed(a, inbox))),
    });
    if let Some(device) = &m.sent_from {
        shown["sent_from"] = json!(device_words(device));
    }
    // A message an agent wrote in its author's name: theirs, written by that agent at their request.
    if let Some(via) = &m.via {
        let agent = users.iter().find(|u| u.id == via.agent_id);
        shown["written_by"] = json!(format!(
            "{} (@{}), in {}'s name, as they asked",
            agent.map_or("an agent", |a| a.display_name.as_str()),
            agent.map_or("", |a| a.username.as_str()),
            author.map_or("their author", |u| u.display_name.as_str()),
        ));
    }
    if !attachments.is_empty() {
        shown["attachments"] = json!(attachments);
    }
    if m.reply_count > 0 && m.thread_root.is_none() {
        shown["replies"] = json!(m.reply_count);
    }
    if m.last_edit().is_some() {
        shown["edited"] = Value::Bool(true);
    }
    if m.edits > 0 {
        shown["edits"] = json!(m.edits);
    }
    // A commit notice is posted as from its commits' author, in words Polybius wrote: not what they said. A notice of
    // Polybius's own (about its agent: its work stopped, failed or cut short, where its changes went) is Polybius's.
    if m.push.is_some() {
        shown["kind"] = json!("commit notice");
    }
    // A card asking for approval: what it asks, and how it was decided (what it came to, for held commits).
    if let Some(card) = &m.permission {
        let mut shown_card =
            json!({ "asks": card.action, "about": card.summary.chars().take(500).collect::<String>(), "state": card.state });
        if let Some(by) = &card.decided_by {
            shown_card["decided_by"] = json!(by);
        }
        if let Some(at) = card.decided_at {
            shown_card["decided_at"] = json!(time(at, false));
        }
        if let Some(outcome) = card.authorship.as_ref().and_then(|held| held.outcome.as_ref()) {
            shown_card["outcome"] = json!(outcome);
        }
        shown["card"] = shown_card;
    }
    if m.by_polybius {
        shown["author"] = json!("Polybius");
        shown["username"] = Value::Null;
        shown["role"] = Value::Null;
        shown["kind"] = json!("notice from Polybius");
    }
    shown
}

/// The tools as the MCP server lists them (`reads_server`: with those that read the server; `offered`: with the memory
/// tools, or those alone).
fn listing(reads_server: bool, offered: Offered) -> Value {
    // (An import is no one's request: its tools name none, see `for_request`.)
    if offered == Offered::MemoryOnly {
        return json!({ "tools": crate::memory::tools::listing() });
    }
    let mut listed = workspace_listing();
    if let Some(tools) = listed["tools"].as_array_mut() {
        tools.push(crate::manual::listing());
        tools.extend(browsing::listing());
        if reads_server {
            tools.extend(crate::server_read::listing());
        }
        if offered == Offered::WithMemory {
            tools.extend(crate::memory::tools::listing());
        }
        with_for(tools);
        // Polybius's own tools for files, commands and the web first, run in the container (see `harness::native::tools`):
        // they reach no request, and take no `for`.
        let own = crate::harness::native::tools::listing();
        tools.splice(0..0, own);
    }
    listed
}

/// Gives each of `tools` the request's `for`: every tool that reaches Polybius may name the request it is for (see
/// `for_request`), as each call of them goes through it.
fn with_for(tools: &mut [Value]) {
    for tool in tools {
        tool["inputSchema"]["properties"]["for"] = json!({ "type": "string", "description": FOR });
    }
}

/// A fingerprint of the tools as the MCP server lists them (`reads_server`, `offered`: see `listing`), their names,
/// descriptions and schemas, with the reviewer Polybius's harness adds to them (`harness::native::tools::REVIEW`): the
/// SHA-256 of their listing, in hexadecimal. A session lists its tools once, as it starts, from the program it started
/// (the relay for Claude Code, Polybius's harness itself), and a session its keeper holds through an update goes on
/// with that older program, whose own tools (files, commands) run its older code too: no `tools/list_changed` can come
/// from it, as it knows nothing of the new tools. So its record keeps the fingerprint of the tools it was started with,
/// and a version whose tools differ does not take it back, but ends it (see `work::session::adopt`): its conversation
/// goes on in a new session, with the new tools.
pub fn fingerprint(reads_server: bool, offered: Offered) -> String {
    let review = crate::harness::native::tools::review_spec();
    let listed = json!([listing(reads_server, offered), [review.name, review.description, review.schema]]);
    crate::ids::sha256_hex(listed.to_string())
}

/// What the request's `for` is, on every tool that reaches Polybius (see `with_for`).
const FOR: &str = "The message of the request this call is for, its id (each notice names it): its person's rights, in \
    its place. Without it, the one request open, else the one you work on now while it is open, else your own rights \
    only; with several people's requests open, a call that acts for someone needs it. It names a request still open, or \
    one answered in the last day (to follow it up; the one a job or a watch was set for, however long ago, in the turn \
    its end begins), but update, terminal, the server tools, archive, release, location and a message in someone's name \
    need one still open.";

/// Every tool Polybius may give an agent, as the tool server lists them (those that read the server and the memory tools
/// included: the self-test's longest launch, and the tests).
pub fn every_tool() -> Value {
    listing(true, Offered::WithMemory)
}

/// The workspace tools, as the MCP server lists them.
fn workspace_listing() -> Value {
    let place = "`@username` for your direct conversation with that party, or `#channel` (its short name, or its \
                 display name when no other channel has it, or `#ID`)";
    let thread = json!({ "type": "string", "description": "A thread's first message id, for that thread." });
    let wake = json!({ "type": "boolean", "description": "false: another agent it addresses is only told of it, \
        with its next input or into its turn under way, and starts no turn for it (for what needs no answer). true if \
        not given: it is asked, as by a person." });
    json!({ "tools": [
        {
            "name": "parties",
            "description": "Everyone in the workspace, people and agents: each is a party, with a role in the workspace \
                (head: they run it; member; agent), every channel they are in, and for each whether you may change its repository when they ask (they are in it; a head \
                may have any channel changed), whether they may update Polybius, and for a person when they joined the \
                workspace (`joined`) and who invited them (`invited_by`; none for the invite the server printed at its \
                start).",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "channels",
            "description": "Every channel of the workspace: its id, its short name (`#name`, which follows the name people see when it is renamed), the name people see, its topic, whether \
                it has a repository, and its members with their roles there (lead: they run it); then the archived \
                channels the heads let you read, if any (`archived`, no members; read only).",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "read",
            "description": "Reads a conversation you are in, oldest first: your direct conversation with a party, or a \
                channel you are in, or a thread in either. Only what the person you work for can see too; and the \
                archived channels the heads let you read. With `new`, what is new there since you last read it (your \
                own messages included, and what you had read and was edited since): what a notice tells you of, with \
                the arguments it gives. Without `new`, `before` or `through`, what is new if anything is, else the latest \
                messages. \
                Each message comes with its author, their role and the time, its files where you find them \
                (`[attached: name, at path]`) and its voice messages' transcripts (timed blocks, a line each: \
                `[0:12–0:31] what was said`, `[0:31–0:36] …` for a pause, the quiet at the start and end included; one \
                block with no pause as its text alone). A message you had read and was \
                edited since comes as how many times it was edited, not its text again: `edits` shows what changed \
                (or ask with `whole` true for its text).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": format!("Where to read: {place}.") },
                    "thread": { "type": "string", "description": "A thread's first message id, to read that thread." },
                    "new": { "type": "boolean", "description": "true: only what is new there since you last read it; \
                        false: the latest messages, read or not." },
                    "limit": { "type": "integer", "description": "How many messages, 50 if not given, at most 200 (with \
                        `new`, the newest of what is new)." },
                    "before": { "type": "string", "description": "Only messages older than this message (its id), to page back." },
                    "through": { "type": "string", "description": "Only messages up to and including this one (its id): to \
                        read from a message back." },
                    "whole": { "type": "boolean", "description": "true: the whole text of messages you had read and \
                        were edited since, too, not only how many times they were edited." },
                },
                "required": ["from"],
            },
        },
        {
            "name": "search",
            "description": "Finds the messages holding every word you give (in their text, or a voice message's \
                transcript; letters' case aside), in one conversation you may read (`in`, as with `read`) or in every \
                conversation and channel you are in, newest first. Each comes as `read` shows it, with where it is \
                (`in`) and its thread, if it is in one: `read` takes it from there (with `through` its id, or \
                `thread`). Marks nothing read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The words to find, all of them, anywhere in a message \
                        (8 at most): `release day`, `Ada passkey`." },
                    "in": { "type": "string", "description": format!("Where to look, if in one place only: {place}.") },
                    "limit": { "type": "integer", "description": "How many messages, 20 if not given, at most 50." },
                    "before": { "type": "string", "description": "Only messages older than this message (its id), to page back." },
                },
                "required": ["text"],
            },
        },
        {
            "name": "post",
            "description": "Posts a short message as you at once, to a party (in your direct conversation with them, \
                opened if needed) or in a channel the person you work for is in, in a thread if given: for one-off \
                messages; answer through `draft` and `send`. When you pass a message on, say whom it is from; with \
                `in_their_name`, it goes as the person you work for, when they ask you to write for them. At most 10 \
                messages a minute, sent ones included. A clock time is written with its zone (`00:04 UTC`): one \
                without is refused. Answers the message's id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": format!("Where to post: {place}.") },
                    "text": { "type": "string", "description": "The message, in Markdown." },
                    "thread": { "type": "string", "description": "A thread's first message id, to answer in that thread." },
                    "wake": wake,
                    "in_their_name": {
                        "type": "boolean",
                        "description": "true: posts it in the name of the person you work for, as they asked you to (only when they did, and only where they may write: a channel they are in, or their direct conversation with someone). It is their message (their name, the notifications as from them), shown as written by you for them. Only if they let the agents write for them (their settings).",
                    },
                },
                "required": ["to", "text"],
            },
        },
        {
            "name": "draft",
            "description": "Writes your draft in a place, which its members see live as you write it, as people's: to a \
                party (in your direct conversation with them, opened if needed) or in a channel the person you work for \
                is in, in a thread if given. Sets its text, or adds to it with `append` (write as you go); its files stay. \
                Empty, with no files, it is gone; `discard` drops it whole, its files too. Nothing is posted until you \
                `send` it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": format!("Where: {place}.") },
                    "text": { "type": "string", "description": "The text, in Markdown: 16,000 characters at most in all." },
                    "thread": thread,
                    "append": { "type": "boolean", "description": "Add the text to the end of the draft, rather than replace it." },
                    "discard": { "type": "boolean", "description": "Drop the draft, its files too (the text is not needed)." },
                },
                "required": ["to"],
            },
        },
        {
            "name": "attach",
            "description": "Adds a file to your draft in a place (made if there is none): a file in your own folders \
                (your copies of the repositories, your inbox, your home), never through a link, 100 MB at most, 20 files \
                a message at most. Each shows as a miniature (a picture, a video's frame, a document's page, or its \
                kind's icon), sound as a player. Name it in your draft's words as `[attached: name]` where it goes, \
                as `read` shows files: it stands there once sent; a file not named shows after the words.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": format!("Where: {place}.") },
                    "path": { "type": "string", "description": "The file's path: absolute, or from `/workspace` or `~`." },
                    "thread": thread,
                },
                "required": ["to", "path"],
            },
        },
        {
            "name": "send",
            "description": "Sends your draft in a place: it becomes a message as you, with its files, recorded with \
                whom you work for. Counts among the 10 messages a minute. A clock time is written with its zone \
                (`00:04 UTC`): a draft with one without is refused, and stays. Answers the message's id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": format!("Where: {place}.") },
                    "thread": thread,
                    "wake": wake,
                },
                "required": ["to"],
            },
        },
        {
            "name": "terminal",
            "description": "Reads one of the server's terminals, if an admin lets you (a setting of yours, with no \
                card; else it is refused): one read-only snapshot of its last lines as plain text, its secret-looking \
                values hidden, with the terminal's name and the time. Only when terminals are on and one is open or \
                kept: a terminal whose shell ended (it exited, or Polybius restarted) stays readable as it last was, \
                and says when it ended, until an admin deletes it. Read one only when the request needs what it shows, \
                say exactly why, and never pass on a secret you read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "description": "Why you need to read it, in a sentence: it is \
                        recorded with the read." },
                    "session": { "type": "string", "description": "Which terminal: its name (`Terminal 2`), its \
                        number (`2`) or its id, open or ended. Not given: the one used last." },
                    "lines": { "type": "integer", "description": "How many of its last lines: 200 if not given, at \
                        most 2000." },
                },
                "required": ["reason"],
            },
        },
        {
            "name": "update",
            "description": "Updates Polybius: installs what it follows (its newest release of a version, or a tag; in \
                developer mode a build of its source's branch or tag, as set in Server → Settings → Updates), then restarts into the new version. Only when an admin lets you update \
                and the person you work for has a terminal on the server (people update only from there), and not while a call is under way (a restart ends it) or your own \
                subagents or background commands run. It starts in the background and answers at once; Polybius restarts only once \
                your work ends, so after calling it, say that it started and end your turn at once (do not wait for it \
                or check on it): once it is back, Polybius wakes you to carry on. Its notice says how it goes. With \
                `after_turn`, it starts only once this turn ends and your commits of it are in, so that it takes them: \
                call it last, then end your turn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "after_turn": { "type": "boolean", "description": "true: start it once this turn ends and its \
                        commits are in (they come in only then), rather than now, from what is in already." },
                },
            },
        },
        {
            "name": "version",
            "description": "Which version of Polybius runs now, and what it follows; for those who may update (you or \
                the person you work for, as with `update`), also what of its source is not in it yet (what the next \
                update would bring, commit by commit), an update's step while one is under way, why the last one \
                failed, if it did, and how its log ends (each step it took, the tests it ran). To know whether a \
                change is live yet.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "logs",
            "description": "Reads a log by time, never by line: the workspace's (`workspace`, the default) or a \
                channel's (`#name`). Each is kept by Polybius as one Markdown file a day (UTC), every entry under its \
                moment, outside git: the workspace's in the workspace's folder, a channel's in its data folder's \
                `logs/`. Polybius writes in them what happened: `work` (an agent's work beginning and ending, for whom, \
                how it went), `notice` (what Polybius said in a conversation), `commits` (commits coming in), `card` \
                (cards decided), `server` (updates, starts), `session` (compactions), `wake-up`, `voice` (transcriptions), \
                `people` (joining, channels made), `settings`, `task` (tasks added, moved, done, dropped) and `error` \
                (what went wrong: the workspace's error log); and `note`, what agents and people wrote (`log`), the project's history included. Gives the entries \
                from `from` to `to`, oldest first, each with its moment, kind, who and where (the newest `last` if \
                there are more). The workspace's shows only what is about the conversations the person you work for is \
                in, unless they have a terminal on the server. To trace back what went on, and before you work in a \
                channel: what was decided and done there.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "place": { "type": "string", "description": "`workspace` (the default), or `#channel`." },
                    "from": { "type": "string", "description": "From when, in UTC: `2026-11-22 09:30`, or a day \
                        (`2026-11-22`, from its start). A day before `to` if not given." },
                    "to": { "type": "string", "description": "Until when, in UTC (a day: to its end). Now if not \
                        given." },
                    "kind": { "type": "string", "description": "Only entries of this kind (`note`, `work`, `notice`, \
                        `commits`, `card`, `server`, `session`, `wake-up`, `voice`, `people`, `settings`, `task`, `error`)." },
                    "last": { "type": "integer", "description": "At most so many entries, the newest of the span \
                        (100 if not given, at most 500)." },
                },
            },
        },
        {
            "name": "log",
            "description": "Writes an entry in a channel's log, as you, for the person you work for (who may change \
                that channel): Polybius puts it under the moment it is written, in that day's file. This is where a \
                project's history goes (what was decided and why, what was done, what happened), in place of a log \
                file in its repository: write one when something that matters is decided or done, short and plain, \
                so the next person (or the next you) finds it with `logs`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "place": { "type": "string", "description": "The channel, `#name`." },
                    "title": { "type": "string", "description": "What happened, in a few words (shown first, in \
                        bold)." },
                    "text": { "type": "string", "description": "The entry, in Markdown: 16,000 characters at most." },
                },
                "required": ["place", "text"],
            },
        },
        {
            "name": "archive",
            "description": "Takes a file or a folder out of a channel's repository and keeps it in the server's \
                archive, outside the workspace, when the heads let you archive and the person you work for may change \
                that channel: it is copied as the channel's main branch holds it (commit what you changed first), then \
                removed in a commit, and the channel's log says where it is kept. For what is done with but worth \
                keeping (old notes, a folder replaced); delete what is not. Your copy follows once your work comes in.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "The channel, `#name`." },
                    "path": { "type": "string", "description": "The file or folder, as a path in the repository \
                        (`.polybius/Old plan.md`, `drafts`)." },
                },
                "required": ["channel", "path"],
            },
        },
        {
            "name": "release",
            "description": "Cuts a release of a channel's repository by the versioning its channel follows, for \
                someone who may change that channel; never write a version or a version tag by hand. Phased \
                Versioning (the default): `generation` cuts the next version branch (v1, v2…) from the main branch; \
                `phase` with a `name` tags a version branch's last commit vN-name.0 (the name's first letter follows \
                the last phase's: a first, after z a again); `revision` tags it vN-phase.i+1. Semantic Versioning: \
                `major`, `minor`, `patch` tag the main branch's last commit vX.Y.Z. Before tagging, it sets the \
                version in the root Cargo.toml (and Cargo.lock) and in the files .oyo.toml lists (`version-files`), \
                in a commit on that branch. Merge what the release holds onto the branch first; `dry_run` says what \
                it would make, making nothing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "The channel, `#name`." },
                    "action": { "type": "string", "enum": ["generation", "phase", "revision", "major", "minor", "patch"],
                        "description": "What to cut: `generation`, `phase` or `revision` (Phased Versioning); `major`, \
                        `minor` or `patch` (Semantic Versioning)." },
                    "name": { "type": "string", "description": "The new phase's name (`phase`): lowercase letters." },
                    "number": { "type": "integer", "description": "The generation's number (`generation`), if not the next." },
                    "branch": { "type": "string", "description": "The version branch (`phase`, `revision`): its latest if not given." },
                    "dry_run": { "type": "boolean", "description": "true: only say what it would make." },
                },
                "required": ["channel", "action"],
            },
        },
        {
            "name": "seen",
            "description": "Who has read a message, in a conversation you may read (as with `read`): each of its parties \
                whose read mark there is at or past it, with when their mark last moved, and those who have not read it \
                yet (its author left out). Works in direct conversations, channels and threads.",
            "inputSchema": {
                "type": "object",
                "properties": { "message": { "type": "string", "description": "The message's id." } },
                "required": ["message"],
            },
        },
        {
            "name": "downloads",
            "description": "For a file you sent (or each file of a message you sent): who viewed it (shown in the \
                conversation, opened in a tab, played or previewed) and who downloaded it, each with the first and \
                latest time and how many times, and the people there who have not downloaded it. Only your own files, \
                where the person you work for can see them. What a downloads notice tells you of.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "A message you sent with files: all of them." },
                    "file": { "type": "string", "description": "One file: its id, or its name (in \
                        `message` if given, else the newest you sent with that name)." },
                },
            },
        },
        {
            "name": "presence",
            "description": "Whether a party is here, as everyone sees it in the sidebar (never where they are): \
                online (active in the last five minutes), idle (connected, not active since: since when), available \
                (an agent set up and ready, not at work), in another workspace (connected in another workspace of the server, and \
                nothing more of it) or offline (when they were last online), the devices they are on, what they are doing (writing, and whether to you; \
                recording; an agent thinking, or the kind of tool it uses: reading, editing, executing, searching, \
                browsing, delegating, planning, remembering, memorizing, writing, working), an agent's subagents, and the calls \
                under way (where and who, for those you may see; how many others). Without `party`, everyone.",
            "inputSchema": {
                "type": "object",
                "properties": { "party": { "type": "string", "description": "A party, as @username." } },
            },
        },
        {
            "name": "profile",
            "description": "What a party's profile shows, for anyone, whatever channels you share with them: their \
                name, username, role, whether an agent, bio and GitHub account; for a person, when they joined the \
                workspace and who invited them; the channels they are in, with their role in each; a person's devices, \
                each with its theme and mode and whether it is open; the commits that count as theirs over the last \
                year (the contribution calendar's numbers: in all, the last 30 and 7 days, by project, the busiest day, \
                the latest); and their time connected (the last 7 and 30 days and all that is kept, on a phone and on a \
                computer, and by day over the last week).",
            "inputSchema": {
                "type": "object",
                "properties": { "party": { "type": "string", "description": "A party, as @username." } },
                "required": ["party"],
            },
        },
        {
            "name": "may",
            "description": "What a party may see and change, by Polybius's rules: check it before you tell someone \
                something or change something for them. You are autonomous and work with your own rights, so whether \
                the person asking may have what they ask is yours to check. In general: their role, whether they reach \
                every channel (a head), their channels, whether they may update Polybius, and whether what you read of \
                the server may be passed on to them. As asked: whether they see a conversation (`see`), may change a \
                channel's repository (`change`), may know one of your memories (`memory`). The workspace's instructions \
                may say more: follow them too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "party": { "type": "string", "description": "A party, as @username." },
                    "see": { "type": "string", "description": format!("A conversation: {place}.") },
                    "change": { "type": "string", "description": "A channel, as #name: whether they may have its \
                        repository changed." },
                    "memory": { "type": "string", "description": "One of your memories, by its id: whether they may know it." },
                },
                "required": ["party"],
            },
        },
        {
            "name": "session",
            "description": "Where your one session stands: the requests open in it, whatever place (each with its \
                message, to name as `for`, its place, who asked and since when) and the one your tools act for now; \
                when its process started, its limit (the admin's setting), when it ends and the time left (you are told \
                twenty minutes before to round things up), your subagents running (in all, and the most you may \
                run), your background tasks, how full your context is (its tokens, its window, where your harness \
                compacts it, and how often it did), when you next wake up on your own (your scheduled wake-ups), and \
                an update or restart under way.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "unmerged",
            "description": "Your earlier work that is not on a main branch yet but on branches of its own (it clashed, \
                was unfinished, or waits for a head for its authorship), in the channels you may change for the person \
                you work for: each branch, its repository and why, whether it came from here, and whether to leave it \
                (a head decides those). What you are told of as each turn begins.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "commits",
            "description": "What commits of your copy of a channel are in its repository: Polybius makes your commits \
                again as they come in (signed, for whom they are), which changes their ids, so cite the channel's. For \
                each id: the channel's, whether it was made again and whether it is on the main branch; or that it is \
                not there yet (a turn's commits come in once it ends).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "The channel, as `#name`." },
                    "ids": { "type": "array", "items": { "type": "string" }, "description": "Commit ids as your copy has \
                        them (7 characters at least), 50 at most." },
                },
                "required": ["channel", "ids"],
            },
        },
        {
            "name": "notices",
            "description": "What Polybius told you on its own lately, oldest first: the notices of people's messages, \
                your scheduled wake-ups, what it told you for you alone (someone back online, a download), the notes of a \
                restart or of your session's limit, and the reminders that came with them. Each with its id, time, \
                place, kind and words. Only those of work asked by the person you work for (all, for a head).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since": { "type": "string", "description": "Only those after this notice (its id), or from this \
                        time (UTC, as `2026-11-16 22:50`)." },
                    "limit": { "type": "integer", "description": "How many, the newest: 20 if not given, at most 100." },
                },
            },
        },
        {
            "name": "edits",
            "description": "A message's edit history, as Polybius keeps it: each edit with its time (and how long after \
                the message was posted) and what it changed, as a short word diff ([-taken out-]{+put in+}, with a \
                little unchanged text around it); its whole text now only if you ask. What a notice of an edit points \
                at: read what changed here rather than the whole message again. Only a message the person you work for \
                can see too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "The message's id." },
                    "text": { "type": "boolean", "description": "true: its whole text now, too." },
                },
                "required": ["message"],
            },
        },
        {
            "name": "transcribe",
            "description": "Speech written down by the server's model (Parakeet Redux, on its processor: nothing \
                leaves the server), in the language spoken, which the model finds itself (some twenty-five European \
                languages). Either a message's voice recordings heard again (`message` alone): one transcribed before \
                by another model, or cut short, and this gives what was said; the message keeps its own transcript (its \
                sender corrects theirs). Or any audio or video file (MP3, M4A, \
                MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC…): a message's file (`message` and `file`, its name as `read` \
                shows it), or one in your folders or a channel's data folder (`path`, as your container shows it). \
                A call answers within three minutes with what was heard by then (how much sound that is depends on \
                the server: its processor, and how busy it is): a longer file \
                (or a long stretch, an hour at most) takes several calls, its answer's `next` saying so and where to go \
                on from (`from` \"12:34.56\", no word lost or repeated); `from` and `to` choose any stretch. Both come \
                as timed blocks, a line each, their times first: `[0:12–0:31] what was said`, or `[0:31–0:36] …` for a \
                pause, the quiet at the start and end included (`[0:00–0:04] …`): they span the whole stretch heard. \
                A stretch with no speech at all comes back empty: no block, not even its quiet. Polybius keeps \
                nothing of it: write the text wherever the work needs it, when the person you work for wants it kept. \
                Only a message the person you work for can see too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "The message's id." },
                    "file": { "type": "string", "description": "One of the message's files, by its name: an audio or \
                        video file to transcribe (without it, the message's voice recordings)." },
                    "path": { "type": "string", "description": "An audio or video file in your own folders (your \
                        copies, your inbox, your home) or in a channel's data folder (read only ones too), as your \
                        container shows it." },
                    "from": { "type": ["number", "string"], "description": "Where to start in a file: seconds (`90`) or \
                        `m:ss` / `h:mm:ss` (`1:30`, `12:34.56`), as an answer's `next` gives it. Its start if not given." },
                    "to": { "type": ["number", "string"], "description": "Where to stop in a file, as `from`. Its end \
                        (an hour after `from` at most) if not given." },
                },
            },
        },
        {
            "name": "unpack",
            "description": "Takes an archive's files out into your home, to work with them: a ZIP, or a TAR (.tar, \
                .tar.gz, .tgz). A message's file (`message`, and `file` by its name as `read` shows it), or one in \
                your own folders (`path`, as your container shows it). They go into a new folder, \
                `~/tmp/unpacked/<its name>`, which the answer gives with the files it holds; names leading outside it \
                and links are left out. 7z and RAR are not opened. Only a message the person you work for can see too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "The message's id." },
                    "file": { "type": "string", "description": "The archive among the message's files, by its name \
                        (not needed when it holds one file)." },
                    "path": { "type": "string", "description": "An archive in your own folders (your copies, your \
                        inbox, your home), as your container shows it." },
                },
            },
        },
        {
            "name": "edit",
            "description": "Gives a message of yours a new text, as a person corrects theirs: a slip, a wrong figure, \
                a status that changed. It shows as edited, its history keeps what it said before, and an agent it \
                newly mentions is asked. Its files stay: name one in the text as `read` shows it (`[attached: name]`) \
                to keep it there, else it shows after the text. A clock time is written with its zone (`00:04 UTC`). \
                Only your own messages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "Your message's id (as `post` or `send` answered)." },
                    "text": { "type": "string", "description": "Its whole new text, in Markdown." },
                },
                "required": ["message", "text"],
            },
        },
        {
            "name": "delete",
            "description": "Deletes a message of yours, with its files: one posted by mistake, or in the wrong place. \
                A thread's first message only if no one else replied in it (their replies would go with it): edit it \
                instead. Only your own messages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "Your message's id." },
                },
                "required": ["message"],
            },
        },
        {
            "name": "requests",
            "description": "Your requests and what became of them, newest first: your proposals for an AGENTS.md (the \
                workspace's or a channel's) and your commits held for a head (and, from before agents worked \
                unrestricted, what you asked to do as you worked and your reads of a terminal). Each with its id, \
                what it asks, where, for whom, whether it waits or was approved or denied, by whom and when; a terminal's \
                read approved then keeps its snapshot (ask for that request alone to read it). Cards never expire: what \
                Polybius tells you of a decision, you find here too. Only those of work asked by the person you work for \
                (all, for a head).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request": { "type": "string", "description": "One request, by its id: with its snapshot, for a \
                        terminal's read approved." },
                    "open": { "type": "boolean", "description": "true: only those still waiting." },
                    "limit": { "type": "integer", "description": "How many, the newest: 20 if not given, at most 50." },
                },
            },
        },
        {
            "name": "task",
            "description": "Changes one task of a ranked list (a channel's, or the workspace's for what is tied to no \
                channel), for the person you work for: `add` puts in a new one, asked by them (last in the list: only \
                the workspace's heads, or a channel's leads in its list, place one at a `rank`); `edit` gives it a new \
                `title` or `text`; `move` gives it a new `rank` (heads and leads only); `start` says you are on it, \
                `wait` that it waits (`waiting_on`: a person, a card, another agent), `open` that it waits its turn \
                again; `patch` records a temporary solution that landed while the final one is still to come (`note`: what \
                landed; `final`: the final solution; `agreed`: the message in which whoever asked agreed to it), the \
                task staying in its list; `done` closes it once its work landed (`note`: what landed; `review`: what your subagent's \
                review found and ran; refused until a subagent of yours ran to its end since the task began), `drop` \
                takes it out unfinished (`note`: why, and who decided). Every change is told to the list's people and \
                written in its log. Answers the task (its ID, rank and title, and `cite`: how to cite it to people, the \
                ID as a link), with how many stay open and the first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "edit", "move", "start", "wait", "open", "patch", "done", "drop"],
                        "description": "What to do." },
                    "list": { "type": "string", "description": "For `add`: the list, `#channel` or `workspace`." },
                    "task": { "type": "string", "description": "The task's ID (all but `add`), as `tasks` shows it: \
                        letters and digits, never its rank." },
                    "title": { "type": "string", "description": "What it is, in a few words (one line, 200 characters at \
                        most)." },
                    "text": { "type": "string", "description": "What is asked, in full, in Markdown (16,000 characters at \
                        most): enough for whoever does it, without the conversation." },
                    "rank": { "type": "integer", "description": "Its place (1: first), for `add` or `move`: heads and \
                        leads only." },
                    "message": { "type": "string", "description": "For `add`: the message it was asked in, as `read` gives \
                        its id." },
                    "waiting_on": { "type": "string", "description": "For `wait`: what it waits for, in a few words." },
                    "note": { "type": "string", "description": "For `done`: what landed (commits, where it is, what is \
                        left); for `patch`: what landed for now and what it leaves out; for `drop`: why, and who \
                        decided." },
                    "final": { "type": "string", "description": "For `patch`: the final, clean solution still to come." },
                    "agreed": { "type": "string", "description": "For `patch`: the message in which whoever asked for \
                        the task agreed to a temporary solution, as `read` gives its id." },
                    "review": { "type": "string", "description": "For `done`: what your subagent's review found, what it \
                        ran (the tests, the rehearsal) and what you changed after it." },
                },
                "required": ["action"],
            },
        },
        {
            "name": "tasks",
            "description": "The tasks, in their order (1 first): a list's (`#channel`, or `workspace`), or every list the \
                person you work for sees (the workspace's, then each channel's with tasks). Each with its ID, rank, \
                title, how to cite it to people (`cite`: the ID as a link, the rank and the title), text (cut short \
                past 600 characters: `task` for one whole), who asked and when, the message it came from, its state \
                (open, under way, waiting and on what) and the agent on it; with `closed`, the latest done or dropped \
                instead, with how each ended. Each list says whether that person may set its \
                order (`may_rank`). Look at it before you start work, and after a compaction: the first open task is next.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list": { "type": "string", "description": "`#channel`, or `workspace`; not given: every list." },
                    "task": { "type": "string", "description": "One task, whole, by its ID." },
                    "closed": { "type": "boolean", "description": "true: the latest closed tasks (done or dropped)." },
                    "limit": { "type": "integer", "description": "With `closed`: how many per list (50 if not given, at \
                        most 200)." },
                },
            },
        },
        {
            "name": "time",
            "description": "What time it is now for a person, where they are: their time zone (as their device is set), \
                its offset from UTC today (summer time included), and the date, day and time there; the time in UTC \
                too. Give every time you write to someone in their own time, with its offset (`19:05 UTC+1`): this \
                tells you which. Without `party`, the person you work for. Anyone's time zone may be told.",
            "inputSchema": {
                "type": "object",
                "properties": { "party": { "type": "string", "description": "A person, as @username." } },
            },
        },
        {
            "name": "location",
            "description": "Where the person you work for is, as their device last said it (if they let Polybius know \
                their location): latitude and longitude, rounded to about a kilometre, how sure, their time zone and \
                when it was said. Only theirs: never anyone else's, and never pass it on unless they ask.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "local_prompt",
            "description": "Your local system prompt: your own ways, tied to no channel, for you alone, after the \
                workspace's AGENTS.md and each channel's (empty unless written; the heads write it in your settings too). \
                Without `text`, it answers it, with who changed it last and when; with `text`, it replaces the whole of it \
                (empty: none), at once. Each change is written in the workspace's log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The whole new local system prompt, in Markdown (empty: \
                        none; 32 KB at most). Leave it out to read it." },
                },
            },
        },
        {
            "name": "job",
            "description": "Starts a long command as a job: it runs in your container as this session does (the same \
                folders and rights), at the lowest priority, apart from this session, so it lives on when the session's \
                process ends or is cut, and through Polybius's restarts. Its output goes to a log in your files \
                (`~/tmp/jobs/<number>.log`). When it ends, Polybius tells your session its exit code and the log's \
                last lines, in the place you started it from, waking it if idle: no need to poll it or keep a background command \
                alive. It runs 24 hours at most unless you say (`hours`, 7 days at most). Use it for what outlasts a \
                turn (a training chain, a long build or test run); follow the project's rules for the graphics card.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The command, run by bash." },
                    "purpose": { "type": "string", "description": "What it is for, in a few words: said back when \
                        it ends, and in `jobs`." },
                    "folder": { "type": "string", "description": "The folder it runs in, as your container shows \
                        it: /workspace if not given." },
                    "hours": { "type": "number", "description": "How long it may run before it is stopped: 24 if not \
                        given, at most 168." },
                },
                "required": ["command", "purpose"],
            },
        },
        {
            "name": "jobs",
            "description": "Your jobs: those running (with when each stops at the latest) and those ended in the last \
                day (how each ended), each with its command, folder and log; or stops one (`stop`), its end then told \
                here quietly.",
            "inputSchema": {
                "type": "object",
                "properties": { "stop": { "type": "string", "description": "A job's id, to stop it." } },
            },
        },
        {
            "name": "watch",
            "description": "Waits for a path your container shows (a file or a folder: in your copies, the data \
                folders, your home) to appear, change, disappear, or contain a text, and tells your session once it \
                does, in the place you set it from, waking it if idle: instead of polling it with a background command. Polybius \
                looks every few seconds; a watch fires once, and ends unfired after 24 hours unless you say (`hours`, \
                7 days at most), and you are told then too. What already holds is said at once, and nothing is set.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The path, as your container shows it (absolute, from \
                        /workspace, or from `~`)." },
                    "until": { "type": "string", "enum": ["appears", "changes", "disappears", "contains"],
                        "description": "What to wait for: `contains` if `text` is given, else `changes` if the path is \
                        there now, else `appears`. A folder changes when what it holds does." },
                    "text": { "type": "string", "description": "For `contains`: the text the file is to hold (its last \
                        megabyte is read)." },
                    "note": { "type": "string", "description": "What it is for, said back when it fires." },
                    "hours": { "type": "number", "description": "How long it waits: 24 if not given, at most 168." },
                },
                "required": ["path"],
            },
        },
        {
            "name": "watches",
            "description": "Your watches: those waiting (with when each ends) and those ended in the last day (how); \
                or stops one (`stop`).",
            "inputSchema": {
                "type": "object",
                "properties": { "stop": { "type": "string", "description": "A watch's id, to stop it." } },
            },
        },
    ] })
}

/// `polybius mcp-workspace SOCKET [--server] [--memory|--memory-only]`, run by Claude Code in the container: the MCP
/// server (over its standard input and output) of the workspace tools (with `--server`, those that read the server too;
/// with `--memory`, the memory tools too; with `--memory-only`, those alone). Each call goes to Polybius through
/// `SOCKET`, in a thread of its own, and its answer comes back as the tool's result. A call Claude Code gives up
/// (`notifications/cancelled`: it was interrupted, or waited as long as it is told to) has its connection closed, which
/// stops its work on the server for the tools whose work serves only their answer (see `serve`), and is not answered.
pub fn relay(socket: Option<&String>, flags: &[String]) -> mabe::Result<()> {
    let Some(socket) = socket.cloned() else {
        mabe::bail!("Usage: polybius mcp-workspace SOCKET [--server] [--memory|--memory-only]")
    };
    let (reads_server, offered) = flagged(flags);
    let own = Arc::new(OwnTools::new(&socket, flags));
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let say = |out: &Mutex<std::io::Stdout>, message: Value| {
        let mut out = held(out);
        let _ = writeln!(out, "{message}").and_then(|()| out.flush());
    };
    let under_way = UnderWay::default();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        if message["method"] == "notifications/cancelled" {
            under_way.cancel(&message["params"]["requestId"]);
            continue;
        }
        // (Another notification, `notifications/initialized` say, is answered by nothing.)
        let Some(id) = message.get("id").cloned() else { continue };
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            }),
            "tools/list" => listing(reads_server, offered),
            "tools/call" => {
                let (out, socket, params, own) = (out.clone(), socket.clone(), message["params"].clone(), own.clone());
                let name = params["name"].as_str().unwrap_or_default().to_owned();
                // Polybius's own tools run here, in the container; the others on the server.
                let here = crate::harness::native::tools::is_own(&name) && offered != Offered::MemoryOnly;
                if !here {
                    // (Before the next line is read, so that a cancel that follows finds it.)
                    under_way.begin(&id);
                }
                let under_way = under_way.clone();
                std::thread::spawn(move || {
                    let mut result = if here {
                        own.call(&name, &params["arguments"])
                    } else {
                        let (ok, text) = call_through(&socket, &params, |stream| under_way.connected(&id, stream));
                        if !under_way.end(&id) {
                            // (Given up: answered by nothing, as MCP has it.)
                            return;
                        }
                        json!({ "content": content(ok, text), "isError": !ok })
                    };
                    // (A command of its own that ended in the background, which the server could not tell the session,
                    // is told with the next call's answer.)
                    if let (Some(told), Some(content)) = (own.news(), result["content"].as_array_mut()) {
                        content.push(json!({ "type": "text", "text": told }));
                    }
                    say(&out, json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                });
                continue;
            }
            "ping" => json!({}),
            _ => {
                say(&out, json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "No such method." } }));
                continue;
            }
        };
        say(&out, json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
    Ok(())
}

/// Polybius's own tools, as the relay runs them for a harness that calls them through it (Claude Code): the same code
/// as Polybius's harness runs (`harness::native::tools::Tools`), on a runtime of the relay's own.
/// They run unrestricted, as the agent's harness does: its container is the limit.
///
/// - **Commands left running:** as one ends, the server is told at once (`{"gate":"ended"}`), which tells the session
///   (in its turn under way, or in a turn of its own, as Claude Code's own background commands are told), even if the
///   agent calls nothing more; and the list of those running goes to the server as it changes (`{"gate":"background"}`),
///   so the session counts as at work in the background, and a retirement waits for them. Only when the
///   server cannot be told (it is restarting, say) is the end told with the next call's answer.
struct OwnTools {
    runtime: tokio::runtime::Runtime,
    tools: tokio::sync::Mutex<crate::harness::native::tools::Tools>,
    told: Arc<Mutex<Vec<String>>>,
}

impl OwnTools {
    fn new(socket: &str, flags: &[String]) -> OwnTools {
        use crate::harness::native::{
            permissions::Caller,
            tools::{Tools, shell::ShellNews, workspace::Workspace},
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap_or_else(|e| panic!("the relay's runtime could not be made: {e}"));
        // (Its session's name, which its container is given; a test's relay, run outside any, has none.)
        let session = std::env::var("POLYBIUS_SESSION").unwrap_or_else(|_| "session".to_owned());
        let workspace = Workspace { socket: socket.into(), flags: flags.to_vec() };
        let told = Arc::new(Mutex::new(Vec::new()));
        let tools = runtime.block_on(async {
            let (tools, mut heard) =
                Tools::new(&session, Path::new("/tmp"), Caller::Relayed, Some(workspace.clone()));
            let (told, running) = (told.clone(), tools.shell.running_list());
            tokio::spawn(async move {
                while let Some(news) = heard.recv().await {
                    match news {
                        ShellNews::Ended(said) => {
                            let text = format!("<task-notification>\n{said}\n</task-notification>");
                            let asked = workspace.ask(json!({ "gate": "ended", "text": text }), Some(Duration::from_secs(10)));
                            if !asked.await.is_ok_and(|answer| answer["ok"] == true) {
                                held(&told).push(said);
                            }
                        }
                        ShellNews::Changed => {
                            let tasks: Vec<Value> = held(&running)
                                .iter()
                                .map(|r| json!({ "task_id": r.id, "task_type": "local_bash", "description": r.description }))
                                .collect();
                            let _ = workspace.ask(json!({ "gate": "background", "tasks": tasks }), Some(Duration::from_secs(10))).await;
                        }
                    }
                }
            });
            tools
        });
        OwnTools { runtime, tools: tokio::sync::Mutex::new(tools), told }
    }

    /// Calls one of them: its answer, as MCP gives it (a picture as a picture). (Claude Code's own hook stamps it with the server's time, as it stamps every tool's result: see
    /// `whereabouts::tool_time`.)
    fn call(&self, name: &str, arguments: &Value) -> Value {
        let outcome = self.runtime.block_on(async {
            self.tools.lock().await.run(name, arguments).await
        });
        let mut content: Vec<Value> = outcome
            .images
            .iter()
            .map(|image| json!({ "type": "image", "data": image.data, "mimeType": image.media_type }))
            .collect();
        content.push(json!({ "type": "text", "text": outcome.text }));
        json!({ "content": content, "isError": outcome.is_error })
    }

    /// What ended in the background since last told, and that the server could not tell the session, in words.
    fn news(&self) -> Option<String> {
        let ended = std::mem::take(&mut *held(&self.told));
        (!ended.is_empty()).then(|| format!("<task-notification>\n{}\n</task-notification>", ended.join("\n\n")))
    }
}

/// What the relay's flags (see `server_with`) say it offers: the tools that read the server, and which others (its
/// flags for Polybius's own tools, `own_tools_flags`, change nothing of what it lists).
fn flagged(flags: &[String]) -> (bool, Offered) {
    let reads_server = flags.iter().any(|f| f == SERVER_FLAG);
    let offered = if flags.iter().any(|f| f == MEMORY_ONLY_FLAG) {
        Offered::MemoryOnly
    } else if flags.iter().any(|f| f == MEMORY_FLAG) {
        Offered::WithMemory
    } else {
        Offered::Workspace
    };
    (reads_server, offered)
}

/// The tools the relay would list with `flags` (as MCP's `tools/list` answers), for a harness that offers them as its
/// own (see `harness::native`).
pub fn listing_for(flags: &[String]) -> Value {
    let (reads_server, offered) = flagged(flags);
    listing(reads_server, offered)
}

/// What a tool answered, as MCP gives it: its text; or, when it answered a picture (`image`, see `browsing`), the
/// picture as an image, with the rest as text.
fn content(ok: bool, text: String) -> Value {
    if ok
        && text.starts_with('{')
        && text.contains("\"image\"")
        && let Ok(Value::Object(mut answer)) = serde_json::from_str::<Value>(&text)
        && let Some(image) = answer.remove("image").filter(|i| i["data"].is_string())
    {
        return json!([
            { "type": "image", "data": image["data"], "mimeType": image["mimeType"].as_str().unwrap_or("image/jpeg") },
            { "type": "text", "text": Value::Object(answer).to_string() },
        ]);
    }
    json!([{ "type": "text", "text": text }])
}

/// The relay's calls under way on the server, by their request's id (as JSON), each with its connection once made: a
/// call given up (`cancel`) has it shut, which the server sees as the call given up.
#[derive(Clone, Default)]
struct UnderWay(Arc<Mutex<std::collections::HashMap<String, Option<std::os::unix::net::UnixStream>>>>);

impl UnderWay {
    /// The call `id` begins.
    fn begin(&self, id: &Value) {
        held(&self.0).insert(id.to_string(), None);
    }

    /// The call `id` reached the server through `stream` (shut at once if it was given up meanwhile).
    fn connected(&self, id: &Value, stream: &std::os::unix::net::UnixStream) {
        match held(&self.0).get_mut(&id.to_string()) {
            Some(kept) => *kept = stream.try_clone().ok(),
            None => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    /// The call `id` is given up: its connection shut, if made.
    fn cancel(&self, id: &Value) {
        if let Some(Some(stream)) = held(&self.0).remove(&id.to_string()) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The call `id` ended: whether it is still wanted (not given up meanwhile).
    fn end(&self, id: &Value) -> bool {
        held(&self.0).remove(&id.to_string()).is_some()
    }
}

/// Calls a tool through the socket: whether it went, and what it answered.
fn call_through(
    socket: &str,
    params: &Value,
    connected: impl FnOnce(&std::os::unix::net::UnixStream),
) -> (bool, String) {
    let request = json!({ "tool": params["name"], "arguments": params["arguments"] });
    let answered = (|| -> std::io::Result<Value> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        connected(&stream);
        writeln!(stream, "{request}")?;
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(std::io::Error::other)
    })();
    match answered {
        Ok(answer) => (answer["ok"] == true, answer["text"].as_str().unwrap_or_default().to_owned()),
        Err(e) => (false, format!("Polybius could not be reached ({e}).")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ids::{c, f, m, u};


    /// The id a tool answered (a message's, a thread's, a file's), as its JSON gives it.
    pub(crate) fn id_of(value: &Value) -> Id {
        value.as_str().and_then(Id::parse).unwrap_or_else(|| panic!("no id: {value}"))
    }

    /// The workspace's message `n` (1 to 3, see `m`) as a read mark names it, at its position.
    pub(crate) fn at(n: i64) -> polybius_protocol::MessageAt {
        polybius_protocol::MessageAt { id: m(n), at: [0, 1000, 1001][usize::try_from(n - 1).unwrap()] }
    }

    #[test]
    fn no_tool_has_a_for_of_its_own_as_every_tool_s_for_names_its_request() {
        // (`listing` gives every tool that reaches Polybius the request's `for`, over whatever the tool said: a `for` of
        // its own would be taken from it, and the tool could no longer be called.)
        let workspace = workspace_listing()["tools"].as_array().cloned().unwrap();
        let others = [vec![crate::manual::listing()], browsing::listing(), crate::server_read::listing(), crate::memory::tools::listing()];
        for tool in workspace.iter().chain(others.iter().flatten()) {
            let name = tool["name"].as_str().unwrap_or_default();
            assert!(tool["inputSchema"]["properties"].get("for").is_none(), "{name} has a `for` of its own");
        }
        let listed = listing(true, Offered::WithMemory);
        for tool in listed["tools"].as_array().unwrap() {
            let required = tool["inputSchema"]["required"].as_array().cloned().unwrap_or_default();
            let name = tool["name"].as_str().unwrap_or_default();
            assert!(!required.iter().any(|r| r == "for"), "{name} requires the request's `for`");
        }
    }

    #[test]
    fn every_tool_that_reaches_polybius_may_name_its_request() {
        // (Each call of them goes through `for_request`, which may need the request named: a tool listed without its
        // `for` could not be called at all with several people's requests open. The container's own tools reach none.)
        let own: Vec<Value> = crate::harness::native::tools::listing().iter().map(|t| t["name"].clone()).collect();
        let lists = [listing(true, Offered::WithMemory), listing(false, Offered::Workspace)];
        for listed in &lists {
            for tool in listed["tools"].as_array().unwrap() {
                let (name, takes) = (&tool["name"], tool["inputSchema"]["properties"].get("for").is_some());
                assert_eq!(takes, !own.contains(name), "{name}: its `for`");
            }
        }
        let names = |listed: &Value| listed["tools"].as_array().unwrap().iter().map(|t| t["name"].clone()).collect::<Vec<_>>();
        for tool in ["remember", "recall", "forget", "memory_core", "server_run", "browser_open", "docs"] {
            assert!(names(&lists[0]).contains(&json!(tool)), "{tool} is listed");
        }
        // (An import's tools name no request: no one asked it.)
        let import = listing(false, Offered::MemoryOnly);
        assert!(import["tools"].as_array().unwrap().iter().all(|t| t["inputSchema"]["properties"].get("for").is_none()));
    }

    /// The rule that lets Claude Code use the tools without asking (see `harness::claude_code`).
    fn allowed() -> String {
        crate::harness::claude_code::allowed_tools()
    }

    /// A workspace of its own: Ada (the admin), Bo and Cy (members), and the agent; #general (Ada, Bo, the agent),
    /// #design (Cy alone) and #team (Bo, Cy, the agent); a direct conversation between Bo and Cy.
    pub(crate) async fn workspace(name: &str) -> (AppState, PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-tools-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3), ('{u4}', 'claude', 'Claude', 'agent', 1, 4);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{u1}', 0), ('{c2}', 'channel', 'design', '{u3}', 0),
                        ('{c3}', 'channel', 'team', '{u2}', 0), ('{c4}', 'direct', '', '{u2}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0), ('{c1}', '{u4}', 0), ('{c2}', '{u3}', 0),
                        ('{c3}', '{u2}', 0), ('{c3}', '{u3}', 0), ('{c3}', '{u4}', 0), ('{c4}', '{u2}', 0), ('{c4}', '{u3}', 0);
                 INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at)
                 VALUES ('{one}', '{c3}', '{u2}', NULL, 'Lunch?', 10), ('{two}', '{c3}', '{u3}', '{one}', 'Yes.', 1000),
                        ('{three}', '{c4}', '{u2}', NULL, 'Between us.', 1001);",
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
                u4 = u(4),
                one = m(1),
                two = m(2),
                three = m(3),
                c1 = c(1),
                c2 = c(2),
                c3 = c(3),
                c4 = c(4),
            ))
            .await
            .unwrap();
        crate::accounts::take_in(&state).await.unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    pub(crate) fn caller(users: &[User], asker: usize) -> Caller {
        Caller { asker: users[asker].clone(), agent: users[3].clone(), folders: Folders::default(), place: None, request: None }
    }

    #[tokio::test]
    async fn each_call_of_the_session_is_for_a_request_of_the_agents() {
        let (state, data, users) = workspace("for-requests").await;
        let calls = Calls::default();
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        // (Its session's handle, for a wake-up, is the agent's: no other test's meanwhile.)
        let _turn = crate::resident::tests::agent_turn(agent.id).await;
        // Its session works for Cy now (its focus), in #team.
        let working = Caller { place: Some((c(3), None)), ..caller(&users, 2) };
        let call = |tool: &'static str, arguments: Value| {
            let (state, working, calls) = (&state, working.clone(), &calls);
            async move { for_request(state, &working, calls, tool, &arguments).await }
        };
        // No request open: where its session is (#team), but never with Cy's rights, nor anyone's but its own: the
        // focus is only the last request taken, answered maybe long ago. What acts for someone is refused, the memory's
        // writes included.
        for tool in ["read", "post", "recall", "memory_core", "search"] {
            let got = call(tool, json!({})).await.unwrap();
            assert_eq!((got.asker.id, got.place), (agent.id, Some((c(3), None))), "{tool}");
        }
        for tool in WITH_ASKERS_RIGHTS.into_iter().chain(FOLLOWING_UP) {
            assert!(call(tool, json!({})).await.err().unwrap_or_default().contains("No request of yours is open"), "{tool}");
        }
        assert!(FOLLOWING_UP.contains(&"forget") && FOLLOWING_UP.contains(&"remember"));
        assert!(call("post", json!({ "in_their_name": true })).await.err().unwrap_or_default().contains("No request"));
        // Within a scheduled wake-up's turn, for the head who set it, where it was set: with their rights, every call,
        // until that turn ends.
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let open = crate::work::OpenAsks::new(&state, &general, (c(1), Some(m(9))), agent);
        open.wake_up((c(1), Some(m(9))), ada.id);
        for tool in WITH_ASKERS_RIGHTS.into_iter().chain(FOLLOWING_UP).chain(["read", "recall"]) {
            let got = call(tool, json!({})).await.unwrap();
            assert_eq!((got.asker.id, got.place), (ada.id, Some((c(1), Some(m(9))))), "{tool}");
        }
        open.all_answered();
        assert!(call("server_run", json!({})).await.err().unwrap_or_default().contains("No request of yours is open"));
        assert_eq!(call("recall", json!({})).await.unwrap().asker.id, agent.id);
        // A request accepted but not given to its session yet lends nothing.
        crate::pending::accept(&state.db, m(101), (c(3), Some(m(5))), ada.id, agent.id).await;
        assert!(call("server_run", json!({})).await.err().unwrap_or_default().contains("No request of yours is open"));
        assert_eq!(call("post", json!({})).await.unwrap().asker.id, agent.id);
        // Given, one open: that one's person and place, and that request.
        open.request(m(101), (c(3), Some(m(5))), ada.id);
        let got = call("post", json!({})).await.unwrap();
        assert_eq!((got.asker.id, got.place, got.request), (ada.id, Some((c(3), Some(m(5)))), Some(m(101))));
        // Two of the same person's in the same place: theirs too, for every tool, never the focus.
        crate::pending::accept(&state.db, m(100), (c(3), Some(m(5))), ada.id, agent.id).await;
        open.request(m(100), (c(3), Some(m(5))), ada.id);
        for tool in WITH_ASKERS_RIGHTS.into_iter().chain(FOLLOWING_UP).chain(["read", "post"]) {
            let got = call(tool, json!({})).await.unwrap();
            assert_eq!((got.asker.id, got.place), (ada.id, Some((c(3), Some(m(5))))), "{tool}");
        }
        crate::pending::answered(&state.db, agent.id, &[m(100)]).await;
        open.answered(m(100));
        // Two people's open: what acts for someone needs `for`, whichever group it is in; anything else goes on with
        // its focus while that person's request is open there (Bo's, in #team), else with its own rights only (Cy's
        // is not).
        crate::pending::accept(&state.db, m(102), (c(3), None), bo.id, agent.id).await;
        open.request(m(102), (c(3), None), bo.id);
        for tool in WITH_ASKERS_RIGHTS.into_iter().chain(FOLLOWING_UP) {
            assert!(call(tool, json!({})).await.err().unwrap_or_default().contains("say which one this call is for"), "{tool}");
        }
        assert!(call("post", json!({ "in_their_name": true })).await.is_err());
        assert_eq!(call("read", json!({})).await.unwrap().asker.id, agent.id);
        let on_bos = Caller { asker: bo.clone(), ..working.clone() };
        assert_eq!(for_request(&state, &on_bos, &calls, "read", &json!({})).await.unwrap().asker.id, bo.id);
        let got = call("task", json!({ "for": m(102) })).await.unwrap();
        assert_eq!((got.asker.id, got.place), (bo.id, Some((c(3), None))));
        // A message that is no request of its: refused.
        assert!(call("read", json!({ "for": 999 })).await.err().unwrap_or_default().contains("no request of yours"));
        // A `for` that is no whole number is refused, never taken as none.
        for odd in [json!("no message"), json!(102.5), json!([102])] {
            let refused = call("read", json!({ "for": odd })).await.err().unwrap_or_default();
            assert!(refused.contains("its id as each notice"), "{odd}: {refused}");
        }
        // Answered, a request may still be named, for what follows an answer (its task closed, the log written), but
        // never to write in someone's name, nor for what acts with its asker's rights.
        crate::pending::answered(&state.db, agent.id, &[m(101)]).await;
        open.answered(m(101));
        assert_eq!(call("read", json!({ "for": 101 })).await.unwrap().asker.id, ada.id);
        assert!(call("post", json!({ "for": 101, "in_their_name": true })).await.err().unwrap_or_default().contains("is answered"));
        for tool in WITH_ASKERS_RIGHTS {
            assert!(call(tool, json!({ "for": 101 })).await.err().unwrap_or_default().contains("acts with its asker's rights"), "{tool}");
        }
        for tool in FOLLOWING_UP {
            let got = call(tool, json!({ "for": 101 })).await.unwrap();
            assert_eq!((got.asker.id, got.place), (ada.id, Some((c(3), Some(m(5))))), "{tool}");
        }
        // Hours after, still within the day: the same.
        crate::pending::backdate(&state.db, agent.id, m(101), 3 * 3_600_000).await;
        assert_eq!(call("read", json!({ "for": 101 })).await.unwrap().asker.id, ada.id);
        for tool in WITH_ASKERS_RIGHTS {
            assert!(call(tool, json!({ "for": 101 })).await.err().unwrap_or_default().contains("acts with its asker's rights"), "{tool}");
        }
        for tool in FOLLOWING_UP {
            assert_eq!(call(tool, json!({ "for": 101 })).await.unwrap().asker.id, ada.id, "{tool}");
        }
        // Past the day, it is no request of the agent's any more, for any tool.
        crate::pending::backdate(&state.db, agent.id, m(101), 22 * 3_600_000).await;
        for tool in ["read", "log", "task", "server_read"] {
            assert!(call(tool, json!({ "for": 101 })).await.err().unwrap_or_default().contains("no request of yours"), "{tool}");
        }
        // A follow-up of it open (a job set for it ended), even past the day: what follows it up names it, and acts for
        // Ada there; nothing else does, and nothing acts with her rights.
        open.follow_up((c(3), Some(m(5))), ada.id, Some(m(101)));
        for tool in FOLLOWING_UP {
            let got = call(tool, json!({ "for": 101 })).await.unwrap();
            assert_eq!((got.asker.id, got.place, got.request), (ada.id, Some((c(3), Some(m(5)))), Some(m(101))), "{tool}");
            assert!(call(tool, json!({})).await.err().unwrap_or_default().contains("say which one"), "{tool}: Bo's is open");
        }
        for tool in WITH_ASKERS_RIGHTS {
            assert!(call(tool, json!({ "for": 101 })).await.err().unwrap_or_default().contains("acts with its asker's rights"), "{tool}");
        }
        // While open, the same tools go for it.
        assert_eq!(call("server_read", json!({ "for": 102 })).await.unwrap().asker.id, bo.id);
        // Once Bo's is answered too, nothing is open: a later turn (a job's end) acts with no one's rights, Ada's (who
        // asked last) no more than his, even working for him.
        crate::pending::answered(&state.db, agent.id, &[m(102)]).await;
        open.answered(m(102));
        // With only the follow-up open, what follows a request up acts for Ada, named or not; nothing else does.
        for tool in FOLLOWING_UP {
            let got = call(tool, json!({})).await.unwrap();
            assert_eq!((got.asker.id, got.place, got.request), (ada.id, Some((c(3), Some(m(5)))), Some(m(101))), "{tool}");
        }
        for tool in WITH_ASKERS_RIGHTS {
            assert!(call(tool, json!({})).await.err().unwrap_or_default().contains("No request of yours is open"), "{tool}");
        }
        assert_eq!(call("post", json!({})).await.unwrap().asker.id, agent.id);
        open.all_answered();
        for tool in WITH_ASKERS_RIGHTS.into_iter().chain(FOLLOWING_UP) {
            assert!(call(tool, json!({})).await.err().unwrap_or_default().contains("No request of yours is open"), "{tool}");
        }
        assert_eq!(for_request(&state, &on_bos, &calls, "recall", &json!({})).await.unwrap().asker.id, agent.id);
        drop(open);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn channels_are_found_by_slug_display_name_or_id() {
        let (state, data, _) = workspace("find-channel").await;
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "UPDATE channels SET display_name = 'Website redesign' WHERE id = '{}';
                 UPDATE channels SET display_name = 'Crew' WHERE id IN ('{}', '{}');",
                c(2),
                c(1),
                c(3)
            ))
            .await
            .unwrap();
        let channels = crate::chat::all_channels(&state.db).await.unwrap();
        let found = |name: &str| find_channel(channels.clone(), name).map(|c| c.id);
        // By its slug, as written or in any case.
        assert_eq!(found("design"), Ok(c(2)));
        assert_eq!(found("DESIGN"), Ok(c(2)));
        assert_eq!(found("general"), Ok(c(1)));
        // By its display name, when no other channel has it.
        assert_eq!(found("Website redesign"), Ok(c(2)));
        assert_eq!(found("website REDESIGN"), Ok(c(2)));
        assert!(found("Crew").unwrap_err().contains("Several channels"));
        // By its id (or the number it had), else not at all.
        assert_eq!(found(c(3).as_str()), Ok(c(3)));
        assert_eq!(found("3"), Ok(c(3)));
        assert!(found("nowhere").unwrap_err().contains("There is no channel"));
        // The channels' list names each by its slug, and by the name people see.
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let listed = super::channels(&state, &caller(&users, 0)).await.unwrap();
        let design = listed["channels"].as_array().unwrap().iter().find(|ch| ch["id"] == c(2).as_str()).unwrap().clone();
        assert_eq!((design["name"].as_str(), design["display_name"].as_str()), (Some("#design"), Some("Website redesign")));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn polybiuss_own_tools_run_in_the_relay_unrestricted() {
        let folder = std::env::temp_dir().join(format!("polybius-relay-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        let write = json!({ "file_path": file.to_str().unwrap(), "content": "hello" });
        // (No server on the socket: its own tools need none.)
        let socket = folder.join("none.sock").display().to_string();
        let own = OwnTools::new(&socket, &[]);
        assert_eq!(own.call("file_write", &write)["isError"], false);
        let read = own.call("file_read", &json!({ "file_path": file.to_str().unwrap() }));
        assert_eq!(read["content"], json!([{ "type": "text", "text": "     1\thello\n" }]));
        // What was once always asked about (deleting a folder) runs too.
        let gone = folder.join("gone");
        std::fs::create_dir_all(gone.join("in")).unwrap();
        let ran = own.call("shell", &json!({ "command": format!("rm -r {}", gone.display()) }));
        assert_eq!(ran["isError"], false, "{ran}");
        assert!(!gone.exists());
        assert_eq!(own.news(), None);
        // Listed with the workspace's, first.
        assert_eq!(listing_for(&[])["tools"][0]["name"], "file_read");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_picture_answered_reaches_the_agent_as_an_image() {
        let answer = json!({ "tab": 2, "image": { "data": "AAAA", "mimeType": "image/jpeg" } }).to_string();
        assert_eq!(
            content(true, answer),
            json!([{ "type": "image", "data": "AAAA", "mimeType": "image/jpeg" }, { "type": "text", "text": "{\"tab\":2}" }])
        );
        // Anything else is text, a refusal too.
        assert_eq!(content(true, "{\"a\":1}".into()), json!([{ "type": "text", "text": "{\"a\":1}" }]));
        assert_eq!(content(false, "No \"image\".".into()), json!([{ "type": "text", "text": "No \"image\"." }]));
    }

    #[test]
    fn a_voice_message_placed_reads_in_place() {
        let voice = |transcript: Option<&str>| polybius_protocol::Attachment {
            id: f(3),
            name: "voice.webm".into(),
            mime: "audio/webm".into(),
            size: 1,
            kind: AttachmentKind::Voice,
            duration_ms: Some(72_400),
            transcript: transcript.map(str::to_owned),
        };
        let body = format!("Listen {} please.", polybius_protocol::marks::mark(f(3)));
        let shown = |a| polybius_protocol::marks::replace(&body, |_| Some(placed(&a, None)));
        assert_eq!(shown(voice(Some(" Call Bo. "))), "Listen [voice 1:12: \"Call Bo.\"] please.");
        assert_eq!(shown(voice(None)), "Listen [voice 1:12, no transcript yet] please.");
    }

    #[test]
    fn the_tools_are_listed() {
        let listed = listing(false, Offered::Workspace);
        // (A tool's required arguments, found by its name.)
        let required = |listed: &Value, name: &str| -> Value {
            let tools = listed["tools"].as_array().unwrap();
            tools.iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("no tool {name}"))["inputSchema"]["required"]
                .clone()
        };
        let names: Vec<&str> = listed["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "file_read",
                "file_write",
                "file_edit",
                "file_glob",
                "file_grep",
                "shell",
                "shell_stop",
                "web_fetch",
                "todo_write",
                "parties",
                "channels",
                "read",
                "search",
                "post",
                "draft",
                "attach",
                "send",
                "terminal",
                "update",
                "version",
                "logs",
                "log",
                "archive",
                "release",
                "seen",
                "downloads",
                "presence",
                "profile",
                "may",
                "session",
                "unmerged",
                "commits",
                "notices",
                "edits",
                "transcribe",
                "unpack",
                "edit",
                "delete",
                "requests",
                "task",
                "tasks",
                "time",
                "location",
                "local_prompt",
                "job",
                "jobs",
                "watch",
                "watches",
                "docs",
                "browser_tabs",
                "browser_open",
                "browser_read",
                "browser_click",
                "browser_type",
                "browser_press",
                "browser_scroll",
                "browser_go",
                "browser_screenshot",
                "browser_image",
                "browser_rename",
                "browser_close",
                "browser_share"
            ]
        );
        assert_eq!(required(&listed, "edits"), json!(["message"]));
        assert_eq!(required(&listed, "profile"), json!(["party"]));
        assert_eq!(required(&listed, "may"), json!(["party"]));
        // The tools that read the server, only when offered.
        let with = listing(true, Offered::Workspace);
        let names: Vec<&str> = with["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names[62..], ["server_list", "server_read", "server_run"]);
        // The memory tools, when its memory is Polybius's; alone, in an import.
        let named = |listed: Value| -> Vec<String> {
            listed["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(named(listing(true, Offered::WithMemory))[65..], ["remember", "recall", "forget", "memory_core"]);
        assert_eq!(named(listing(false, Offered::MemoryOnly)), ["remember", "recall", "forget", "memory_core"]);
        assert_eq!(
            server_with(false, Offered::WithMemory).1["args"],
            json!(["mcp-workspace", SOCKET_IN_CONTAINER, "--memory"])
        );
        assert_eq!(
            server_with(true, Offered::MemoryOnly).1["args"],
            json!(["mcp-workspace", SOCKET_IN_CONTAINER, "--server", "--memory-only"])
        );
        assert_eq!(required(&with, "server_run"), json!(["command"]));
        assert_eq!(required(&listed, "job"), json!(["command", "purpose"]));
        assert_eq!(required(&listed, "watch"), json!(["path"]));
        assert_eq!(server_with(true, Offered::Workspace).1["args"], json!(["mcp-workspace", SOCKET_IN_CONTAINER, "--server"]));
        assert_eq!(server_with(false, Offered::Workspace).1["args"], json!(["mcp-workspace", SOCKET_IN_CONTAINER]));
        assert_eq!(required(&listed, "attach"), json!(["to", "path"]));
        assert_eq!(required(&listed, "send"), json!(["to"]));
        assert_eq!(required(&listed, "post"), json!(["to", "text"]));
        assert_eq!(required(&listed, "read"), json!(["from"]));
        assert_eq!(required(&listed, "search"), json!(["text"]));
        assert_eq!(required(&listed, "edits"), json!(["message"]));
        assert_eq!(required(&listed, "edit"), json!(["message", "text"]));
        assert_eq!(required(&listed, "delete"), json!(["message"]));
        let (name, config) = server_with(false, Offered::Workspace);
        assert_eq!((name, config["args"][0].as_str()), ("polybius-workspace", Some("mcp-workspace")));
        assert_eq!(allowed(), "mcp__polybius-workspace");
        // Without Polybius to answer, a call says so, as an error.
        let (ok, text) = call_through("/nonexistent/workspace.sock", &json!({ "name": "parties", "arguments": {} }), |_| {});
        assert!(!ok && text.contains("could not be reached"), "{text}");
    }

    #[test]
    fn a_call_claude_code_gives_up_is_shut_and_left_unanswered() {
        let dir = std::env::temp_dir().join(format!("polybius-under-way-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("workspace.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let under_way = UnderWay::default();
        let id = json!(7);
        under_way.begin(&id);
        let calling = std::thread::spawn({
            let (under_way, id, socket) = (under_way.clone(), id.clone(), socket.to_string_lossy().into_owned());
            move || {
                let params = json!({ "name": "transcribe", "arguments": { "path": "talk.mp3" } });
                let said = call_through(&socket, &params, |stream| under_way.connected(&id, stream));
                (said, under_way.end(&id))
            }
        });
        // The server has the call, and works on it.
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        let mut reading = std::io::BufReader::new(stream);
        reading.read_line(&mut line).unwrap();
        assert!(line.contains("transcribe"), "{line}");
        // Claude Code gives it up (`notifications/cancelled`): the server sees the connection end, and the call is
        // left unanswered.
        under_way.cancel(&id);
        let mut rest = Vec::new();
        assert_eq!(std::io::Read::read_to_end(&mut reading, &mut rest).unwrap(), 0, "the connection ended");
        let ((ok, _), wanted) = calling.join().unwrap();
        assert!(!ok && !wanted);
        // A call given up before it reached the server is shut as it does.
        under_way.begin(&id);
        under_way.cancel(&id);
        let (pair, other) = std::os::unix::net::UnixStream::pair().unwrap();
        under_way.connected(&id, &pair);
        assert_eq!(std::io::Read::read(&mut &other, &mut [0; 1]).unwrap(), 0);
        assert!(!under_way.end(&id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_agent_updates_when_it_is_let() {
        use crate::resident::{
            Happening,
            tests::{QUICK, fake_claude, folder, next},
        };
        let _one = crate::deploy::tests::one_update_at_a_time().await;
        let (state, data, users) = workspace("update").await;
        // (A source that is not there: an update stops at it, here.)
        let nowhere = data.join("nowhere.git").to_string_lossy().into_owned();
        let form = polybius_protocol::EditUpdates {
            mode: Some(polybius_protocol::UpdateMode::Developer),
            source: Some(nowhere),
            ..Default::default()
        };
        crate::updates::choose(&state, None, &form).await.unwrap();
        let calls = Calls::default();
        let (ada, bo) = (caller(&users, 0), caller(&users, 1));
        let update = |who: &Caller| {
            let (state, who) = (state.clone(), who.clone());
            async move { call(&state, &who, &Calls::default(), "update", &json!({})).await.unwrap_err() }
        };
        let stops_at_the_source = "The update could not start: The source could not be reached";
        // Not let: not even for the admin.
        let refused = update(&ada).await;
        assert!(refused.starts_with("You may not update Polybius"), "{refused}");
        // `version`: which version runs; for those who may update (here the admin it works for), what of the source is
        // not in it yet and how updates go; for anyone else, only which version runs.
        let full = call(&state, &ada, &calls, "version", &json!({})).await.unwrap();
        assert!(full["version"].as_str().unwrap().starts_with("Polybius is in developer mode: it builds "), "{full}");
        let only = call(&state, &bo, &calls, "version", &json!({})).await.unwrap();
        assert!(only.get("version").is_none() && only["runs"].is_string(), "{only}");
        crate::updates::grant(&state, users[3].id, true, None).await.unwrap();
        // (Let, the agent sees it all, whoever it works for.)
        let let_now = call(&state, &bo, &calls, "version", &json!({})).await.unwrap();
        assert!(let_now["version"].is_string(), "{let_now}");
        // Let, it updates for someone with a terminal on the server (here the admin): it starts (and stops here at the
        // source, which is not there). For anyone else, never: people update only from a terminal.
        let started = update(&ada).await;
        assert!(started.starts_with(stops_at_the_source), "{started}");
        let refused = update(&bo).await;
        assert!(refused.starts_with("Not for "), "{refused}");
        let got = call(&state, &bo, &calls, "parties", &json!({})).await.unwrap();
        let may: Vec<bool> = got["parties"].as_array().unwrap().iter().map(|p| p["may_update"].as_bool().unwrap()).collect();
        assert_eq!(may, [true, false, false, true]);
        // Not while its own background tasks run (the restart would wait for them): it is told to wait, or to say so.
        let place = crate::jobs::Seat::new((c(9301), None), ada.agent.id);
        let _turn = crate::resident::tests::agent_turn(ada.agent.id).await;
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let focus = crate::jobs::Context::new(place.place, users[0].id, None);
        crate::resident::spawn_with(place.agent, focus, fake_claude("update"), sender, QUICK).unwrap();
        crate::resident::send(crate::work::Queued::for_tests(), place.agent, "hold it").await.unwrap();
        while !matches!(next(&mut events).await, Happening::Background { running: true }) {}
        let busy = Caller { place: Some(place.place), ..ada.clone() };
        let refused = update(&busy).await;
        assert!(refused.starts_with("Not now: your subagents") && refused.ends_with("say so to Ada."), "{refused}");
        // (Its one session's tasks, wherever it is asked.)
        let elsewhere = Caller { place: Some((c(9302), None)), ..ada.clone() };
        assert!(update(&elsewhere).await.starts_with("Not now: your subagents"));
        // Once they are done, it goes on as before.
        crate::resident::close(place.agent).await;
        assert!(update(&elsewhere).await.starts_with(stops_at_the_source));
        let _ = std::fs::remove_dir_all(folder("update"));
        // Asked for once its turn ends, it waits for it: nothing starts now, and the turn's end starts it (here, it
        // stops at the source, which the session hears with its next input). A turn that failed drops it.
        let later = Caller { place: Some((c(9303), None)), ..ada.clone() };
        let seat = later.seat().unwrap();
        let waits = call(&state, &later, &calls, "update", &json!({ "after_turn": true })).await.unwrap();
        assert_eq!(waits["updating"], "once this turn ends");
        assert!(crate::updates::after_turn_pending(seat));
        let said = crate::updates::start_after_turn(&state, seat, false).await.unwrap();
        assert!(said.contains("could not start: The source could not be reached"), "{said}");
        assert!(!crate::updates::after_turn_pending(seat));
        call(&state, &later, &calls, "update", &json!({ "after_turn": true })).await.unwrap();
        let dropped = crate::updates::start_after_turn(&state, seat, true).await.unwrap();
        assert!(dropped.contains("did not start"), "{dropped}");
        assert!(crate::updates::start_after_turn(&state, seat, false).await.is_none());
        // Taken back from the agent: no more, for anyone.
        crate::updates::grant(&state, users[3].id, false, None).await.unwrap();
        assert!(update(&ada).await.starts_with("You may not update Polybius"));
        assert!(told(false).contains("`update` updates Polybius"));
        assert!(told(false).contains("`version` says which version runs"));
        assert!(told(true).contains("Answer each request that way, in the place it was asked"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_reads_the_archived_channels_it_is_let_read() {
        let (state, data, users) = workspace("archived").await;
        let calls = Calls::default();
        crate::archive::archive(&state, &users[0], c(3)).await.unwrap();
        let (ada, bo) = (caller(&users, 0), caller(&users, 1));
        let from_team = json!({ "from": "#team" });
        // Not until the admin lets it.
        assert!(call(&state, &ada, &calls, "read", &from_team).await.is_err());
        crate::db::set_setting(&state.db, &format!("agent_archived_{}", users[3].id), Some("all")).await.unwrap();
        let got = call(&state, &ada, &calls, "read", &from_team).await.unwrap();
        assert_eq!(got["from"], "#team (archived)");
        assert_eq!(got["messages"][0]["text"], "Lunch?", "{got}");
        let listed = call(&state, &ada, &calls, "channels", &json!({})).await.unwrap();
        let team = listed["channels"].as_array().unwrap().iter().find(|c| c["name"] == "#team").unwrap().clone();
        assert_eq!((team["archived"].as_bool(), team["members"].as_array().map(Vec::len)), (Some(true), Some(0)));
        // Read only: nothing is written there.
        let post = json!({ "to": "#team", "text": "Hello" });
        assert!(call(&state, &ada, &calls, "post", &post).await.is_err());
        // Whoever asks: what it may tell them is its own to check.
        assert!(call(&state, &bo, &calls, "read", &from_team).await.is_ok());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn parties_and_channels_with_their_rights() {
        let (state, data, users) = workspace("parties").await;
        let calls = Calls::default();
        // Bo joined with Ada's invite.
        let invited = "INSERT INTO invites (token_hash, workspace_id, created_by, created_at, expires_at, used_by)
                       VALUES ('bo-invite', ?1, ?2, 1, 9999999999999, ?3)";
        state.accounts.conn().await.execute(invited, (state.workspace.id, users[0].id, users[1].id)).await.unwrap();
        let got = call(&state, &caller(&users, 1), &calls, "parties", &json!({})).await.unwrap();
        let parties = got["parties"].as_array().unwrap();
        let roles: Vec<&str> = parties.iter().map(|p| p["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["head", "member", "member", "agent"]);
        assert_eq!(parties[0]["may_change_every_channel"], true);
        // When each person joined, and who invited them (Ada came with the server's own invite); an agent joins nothing.
        assert!(parties[0]["joined"].as_str().unwrap().ends_with(" UTC"));
        assert!(parties[0].get("invited_by").is_none() && parties[3].get("joined").is_none());
        assert_eq!(parties[1]["invited_by"], "@ada");
        assert!(parties[1].get("may_change_every_channel").is_none());
        let bo: Vec<&str> = parties[1]["channels"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
        assert_eq!(bo, ["#general", "#team"]);
        // No channel here has a repository yet, and the agent never changes one for an agent.
        assert_eq!(parties[1]["channels"][0]["may_change"], false);
        assert_eq!(parties[3]["channels"][0]["may_change"], false);
        // The agent knows every channel, whoever asks (it checks what it may tell them, with `may`).
        let named = |got: Value| -> Vec<String> {
            got["channels"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_owned()).collect()
        };
        let got = call(&state, &caller(&users, 1), &calls, "channels", &json!({})).await.unwrap();
        assert_eq!(named(got), ["#design", "#general", "#team"]);
        let got = call(&state, &caller(&users, 1), &calls, "parties", &json!({})).await.unwrap();
        let cy: Vec<&str> =
            got["parties"][2]["channels"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
        assert_eq!(cy, ["#design", "#team"]);
        let got = call(&state, &caller(&users, 1), &calls, "channels", &json!({})).await.unwrap();
        let channels = got["channels"].as_array().unwrap();
        assert_eq!(channels.len(), 3, "direct conversations are not channels");
        let design = channels.iter().find(|c| c["name"] == "#design").unwrap();
        assert_eq!(design["members"], json!([{ "name": "Cy", "username": "cy", "role": "member" }]));
        assert!(call(&state, &caller(&users, 1), &calls, "nothing", &json!({})).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_message_an_agent_wrote_works_for_whom_it_wrote_it() {
        let (state, data, users) = workspace("agent-asker").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        // The agent writes for Bo: an agent asked by that message works for Bo, with Bo's rights, and is told who wrote.
        let sent = call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "Bo asks: have a look?" })).await.unwrap();
        let message = crate::chat::message_by_id(&state.db, id_of(&sent["id"])).await.unwrap().unwrap();
        assert_eq!(message.author_id, users[3].id);
        assert_eq!(crate::agents::asker_of(&state, &message).await.unwrap().id, users[1].id);
        let who = crate::notices::writer(&state, &users[1], &message).await;
        assert_eq!(who, format!("{} (an agent, for {})", users[3].display_name, users[1].display_name));
        // A person's own message works for its author, named as they are.
        let mut own = message.clone();
        own.author_id = users[2].id;
        assert_eq!(crate::agents::asker_of(&state, &own).await.unwrap().id, users[2].id);
        assert_eq!(crate::notices::writer(&state, &users[2], &own).await, users[2].display_name);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn posts_go_where_the_asker_may_post() {
        let (state, data, users) = workspace("post").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let post = |to: &str, text: &str| json!({ "to": to, "text": text });
        // A direct message to any party, its conversation opened the first time, recorded with who asked.
        assert!(crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().is_none());
        let sent = call(&state, &bo, &calls, "post", &post("@cy", "Bo likes your picture.")).await.unwrap();
        let direct = crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().unwrap();
        let id = id_of(&sent["id"]);
        let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
        assert_eq!(
            (message.channel_id, message.author_id, message.body.as_str()),
            (direct.id, users[3].id, "Bo likes your picture.")
        );
        let asked: Id = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT asked_by FROM agent_posts WHERE message_id = ?1", [id]).await.unwrap();
            crate::db::RowIds::id(&rows.next().await.unwrap().unwrap(), 0).unwrap()
        };
        assert_eq!(asked, users[1].id);
        // The same conversation the next time.
        call(&state, &bo, &calls, "post", &post("@CY", "And your shoes.")).await.unwrap();
        assert_eq!(crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().unwrap().id, direct.id);
        // In a channel the asker is in, in a thread too.
        call(&state, &bo, &calls, "post", &json!({ "to": "#team", "text": "Me too.", "thread": 2 })).await.unwrap();
        let thread = crate::chat::messages_in(&state.db, c(3), Some(m(1)), None).await.unwrap();
        assert_eq!(thread.last().unwrap().body, "Me too.");
        // Never in a channel it is not in, whoever asked: its access to a channel is its own membership.
        let refused = call(&state, &bo, &calls, "post", &post("#design", "Done.")).await.unwrap_err();
        assert!(refused.contains("You are not in #design"), "{refused}");
        let design = crate::chat::channel_by_id(&state.db, c(2)).await.unwrap().unwrap();
        assert!(!design.members.contains(&users[3].id));
        // Never empty, nor to itself, nor anywhere unknown.
        assert!(call(&state, &bo, &calls, "post", &post("@cy", "  ")).await.is_err());
        let bare = call(&state, &bo, &calls, "post", &post("@cy", "Live since 00:04.")).await.unwrap_err();
        assert!(bare.contains("\"00:04\"") && bare.contains("00:04 UTC"), "{bare}");
        call(&state, &bo, &calls, "post", &post("@cy", "Live since 00:04 UTC.")).await.unwrap();
        assert!(call(&state, &bo, &calls, "post", &post("@claude", "Hi")).await.is_err());
        assert!(call(&state, &bo, &calls, "post", &post("@nobody", "Hi")).await.is_err());
        assert!(call(&state, &bo, &calls, "post", &post("general", "Hi")).await.is_err());
        // A thread of another conversation is not one here.
        assert!(call(&state, &bo, &calls, "post", &json!({ "to": "#general", "text": "Hi", "thread": 1 })).await.is_err());
        let ada = caller(&users, 0);
        let joined = call(&state, &ada, &Calls::default(), "post", &post("#general", "Hello")).await.unwrap();
        assert_eq!(joined["to"], "#general");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_writes_in_its_askers_name_only_where_they_may_and_as_they_let_it() {
        let (state, data, users) = workspace("in-their-name").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let as_bo = |to: &str, text: &str| json!({ "to": to, "text": text, "in_their_name": true });
        // To Cy, in Bo's own conversation with Cy: Bo's message, written through the agent, never Bo's own doing.
        let sent = call(&state, &bo, &calls, "post", &as_bo("@cy", "Lunch at noon?")).await.unwrap();
        let message = crate::chat::message_by_id(&state.db, id_of(&sent["id"])).await.unwrap().unwrap();
        let direct = crate::chat::direct_of(&state.db, users[1].id, users[2].id).await.unwrap().unwrap();
        assert_eq!((message.channel_id, message.author_id), (direct.id, users[1].id));
        assert_eq!(message.via.map(|v| v.agent_id), Some(users[3].id));
        assert!(!message.is_own(users[1].id) && !message.is_own(users[2].id));
        assert!(!direct.members.contains(&users[3].id), "the agent joins nothing");
        // As `read` shows it.
        let shown = super::message(&message, &users, None);
        assert_eq!(shown["author"], users[1].display_name.as_str());
        assert!(shown["written_by"].as_str().unwrap().contains(&users[3].display_name));
        // In a channel Bo is in; never one Bo is not in, nor to the agent itself.
        call(&state, &bo, &calls, "post", &json!({ "to": "#team", "text": "Me too.", "thread": 2, "in_their_name": true }))
            .await
            .unwrap();
        let thread = crate::chat::messages_in(&state.db, c(3), Some(m(1)), None).await.unwrap();
        assert_eq!((thread.last().unwrap().author_id, thread.last().unwrap().via.is_some()), (users[1].id, true));
        let design = crate::chat::channel_by_id(&state.db, c(2)).await.unwrap().unwrap();
        if !design.members.contains(&users[1].id) {
            assert!(call(&state, &bo, &calls, "post", &as_bo("#design", "Hi")).await.is_err());
        }
        assert!(call(&state, &bo, &calls, "post", &as_bo("@claude", "Hi")).await.is_err());
        // Turned off in Bo's settings: refused.
        let off = polybius_protocol::EditCommits { agents_write: Some(false), ..Default::default() };
        crate::signing::tests::keep_for_tests(&state, &users[1], &off).await;
        let refused = call(&state, &bo, &calls, "post", &as_bo("@cy", "Again?")).await.unwrap_err();
        assert!(refused.contains("does not let"), "{refused}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn posts_are_limited_to_ten_a_minute() {
        let (state, data, users) = workspace("limit").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        for n in 0..MAX_POSTS {
            call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": format!("Message {n}") })).await.unwrap();
        }
        let refused = call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "One more" })).await.unwrap_err();
        assert!(refused.contains("last minute"), "{refused}");
        // The minute is a session's own: another piece of work posts.
        call(&state, &bo, &Calls::default(), "post", &json!({ "to": "@cy", "text": "Elsewhere" })).await.unwrap();
        // A refused post counts for nothing.
        let fresh = Calls::default();
        for _ in 0..MAX_POSTS + 2 {
            assert!(call(&state, &bo, &fresh, "post", &json!({ "to": "@nobody", "text": "No" })).await.is_err());
        }
        call(&state, &bo, &fresh, "post", &json!({ "to": "@cy", "text": "Yes" })).await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_reads_where_it_is() {
        let (state, data, users) = workspace("read").await;
        let calls = Calls::default();
        let (ada, bo, cy) = (caller(&users, 0), caller(&users, 1), caller(&users, 2));
        let from = |place: &str| json!({ "from": place });
        // A channel both are in, oldest first, its threads counted; a thread read whole.
        let got = call(&state, &bo, &calls, "read", &from("#team")).await.unwrap();
        assert_eq!(got["messages"].as_array().unwrap().len(), 1);
        assert_eq!(got["messages"][0]["text"], "Lunch?");
        assert_eq!(got["messages"][0]["role"], "member");
        assert_eq!(got["messages"][0]["replies"], 1);
        assert_eq!(got["messages"][0]["time"], "1970-01-01 00:00 UTC");
        let got = call(&state, &cy, &calls, "read", &json!({ "from": "#team", "thread": 2 })).await.unwrap();
        let texts: Vec<&str> = got["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect();
        assert_eq!((texts, got["thread"].as_str()), (vec!["Lunch?", "Yes."], Some(m(1).as_str())));
        // Paged: the newest first, then what came before.
        let got = call(&state, &cy, &calls, "read", &json!({ "from": "#team", "thread": 1, "limit": 1 })).await.unwrap();
        assert_eq!((got["messages"][0]["text"].as_str(), got["older"].as_bool()), (Some("Yes."), Some(true)));
        let got = call(&state, &cy, &calls, "read", &json!({ "from": "#team", "thread": 1, "before": 2 })).await.unwrap();
        assert_eq!((got["messages"][0]["text"].as_str(), got["older"].as_bool()), (Some("Lunch?"), Some(false)));
        // It has read each place up to the newest message it was given there (an older page moves nothing back).
        let marks: Vec<(Option<Id>, Id)> =
            crate::reads::marks(&state.db, c(3)).await.unwrap().iter().map(|mark| (mark.thread_root, mark.message.id)).collect();
        assert_eq!(marks, [(None, m(1)), (Some(m(1)), m(2))]);
        // Any channel the agent is in, whoever asks (it reads with its own rights, and checks what it may tell them);
        // never one it is not in.
        assert!(call(&state, &caller(&users, 2), &calls, "read", &from("#general")).await.is_ok());
        assert!(call(&state, &ada, &calls, "read", &from("#team")).await.is_ok());
        let refused = call(&state, &ada, &calls, "read", &from("#design")).await.unwrap_err();
        assert!(refused.contains("You are not in #design"), "{refused}");
        // Its own direct conversation with any party, whoever asks. None yet reads as empty.
        call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "From Bo: hello." })).await.unwrap();
        let got = call(&state, &cy, &calls, "read", &from("@cy")).await.unwrap();
        assert_eq!(
            (got["messages"][0]["text"].as_str(), got["messages"][0]["role"].as_str()),
            (Some("From Bo: hello."), Some("agent"))
        );
        assert!(call(&state, &ada, &calls, "read", &from("@cy")).await.is_ok());
        assert!(call(&state, &bo, &calls, "read", &from("@cy")).await.is_ok());
        let got = call(&state, &bo, &calls, "read", &from("@bo")).await.unwrap();
        assert_eq!(got["messages"], json!([]));
        assert!(crate::chat::direct_of(&state.db, users[3].id, users[1].id).await.unwrap().is_none(), "reading opens nothing");
        // Never a conversation between two others: there is no way to name one.
        assert!(call(&state, &ada, &calls, "read", &from("#4")).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
    #[tokio::test]
    async fn search_finds_every_word_where_the_agent_is() {
        let (state, data, users) = workspace("search").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let search = async |arguments: Value| call(&state, &bo, &calls, "search", &arguments).await;
        let texts = |got: &Value| -> Vec<String> {
            got["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap().to_owned()).collect()
        };
        assert!(search(json!({ "text": "  " })).await.unwrap_err().contains("`text`"));
        // In a channel it is in, case aside; a reply with its thread.
        let got = search(json!({ "text": "LUNCH" })).await.unwrap();
        assert_eq!((texts(&got), got["messages"][0]["in"].as_str()), (vec!["Lunch?".to_owned()], Some("#team")));
        let got = search(json!({ "text": "yes" })).await.unwrap();
        assert_eq!((got["messages"][0]["in"].as_str(), got["messages"][0]["thread"].as_str()), (Some("#team"), Some(m(1).as_str())));
        // Never where it is not.
        assert_eq!(texts(&search(json!({ "text": "between" })).await.unwrap()), Vec::<String>::new());
        // Its direct conversations too, newest first; every word, anywhere in the message.
        call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "From Bo: is lunch at noon?" })).await.unwrap();
        let got = search(json!({ "text": "lunch" })).await.unwrap();
        assert_eq!(texts(&got), ["From Bo: is lunch at noon?", "Lunch?"]);
        assert_eq!(got["messages"][0]["in"], "@cy");
        assert_eq!(texts(&search(json!({ "text": "noon lunch" })).await.unwrap()), ["From Bo: is lunch at noon?"]);
        // In one place; never one it is not in.
        let got = search(json!({ "text": "lunch", "in": "#team" })).await.unwrap();
        assert_eq!((texts(&got), got["in"].as_str()), (vec!["Lunch?".to_owned()], Some("#team")));
        assert!(search(json!({ "text": "lunch", "in": "#design" })).await.unwrap_err().contains("not in #design"));
        // Paged back.
        let got = search(json!({ "text": "lunch", "limit": 1 })).await.unwrap();
        assert_eq!(got["older"], true);
        let last = id_of(&got["messages"][0]["id"]);
        assert!(got["note"].as_str().unwrap().contains(&format!("`before` \"{last}\"")));
        let got = search(json!({ "text": "lunch", "before": last })).await.unwrap();
        assert_eq!((texts(&got), got["older"].as_bool()), (vec!["Lunch?".to_owned()], Some(false)));
        // A voice message, by its transcript; and it marks nothing read.
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
                 VALUES (?1, ?2, ?3, 'voice.webm', 'audio/webm', 10, 'voice', 3000, 'Pizza on Friday', 0)",
                (f(1), m(1), crate::ids::u(2)),
            )
            .await
            .unwrap();
        let got = search(json!({ "text": "pizza friday" })).await.unwrap();
        assert_eq!(got["messages"][0]["id"], m(1).as_str());
        assert!(crate::reads::marks(&state.db, c(4)).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn read_gives_what_is_new_once_with_its_files_in_place() {
        use polybius_protocol::marks::mark;
        let (state, data, users) = workspace("read-new").await;
        let calls = Calls::default();
        let (ada, agent) = (users[0].clone(), users[3].clone());
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let place = (direct.id, None);
        // Ada's picture (1) and voice message (2), stored.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, transcript, created_at)
                 VALUES ('{}', '{u1}', 'plan.png', 'image/png', 3, 'image', NULL, 0),
                        ('{}', '{u1}', 'voice.webm', 'audio/webm', 3, 'voice', 'Call me.', 0);",
                f(1),
                f(2),
                u1 = crate::ids::u(1),
            ))
            .await
            .unwrap();
        std::fs::create_dir_all(state.layout.files()).unwrap();
        std::fs::write(crate::files::file_path(&state.layout.files(), f(1)), "png").unwrap();
        let say = |body: String, attachments: Vec<Id>| NewMessage { body, thread_root: None, attachments, anchor: None };
        let (hello, _) = crate::chat::post_anchored(&state, direct.id, &ada, say("Hello.".into(), vec![]), None).await.unwrap();
        let look = say(format!("Look at {} please.", mark(f(1))), vec![f(1), f(2)]);
        let (looked, _) = crate::chat::post_anchored(&state, direct.id, &ada, look, None).await.unwrap();
        // Read in a piece of work there: what is new, oldest first, each file where it sits and where to find it.
        let ada_asks = Caller { place: Some(place), ..caller(&users, 0) };
        let read = |arguments: Value| {
            let (state, caller) = (state.clone(), ada_asks.clone());
            async move { call(&state, &caller, &Calls::default(), "read", &arguments).await }
        };
        let got = read(json!({ "from": "@ada", "new": true })).await.unwrap();
        let inbox = state.layout.agent_inbox().join(looked.id.as_str()).join("plan.png");
        // (Told where its container shows it.)
        let shown = crate::work::view::home(&state.layout, &users[3].username).join(format!("inbox/{}/plan.png", looked.id));
        assert_eq!((got["new"].as_bool(), got["older"].as_bool()), (Some(true), Some(false)));
        let messages = got["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["text"], "Hello.");
        assert_eq!(messages[1]["text"], format!("Look at [attached: plan.png, at {}] please.", shown.display()));
        // (A voice message comes with its sound, beside its transcript.)
        let sound = shown.with_file_name("voice.webm");
        assert_eq!(
            messages[1]["attachments"],
            json!([format!("plan.png, at {}", shown.display()), format!("voice message: Call me. (its sound at {})", sound.display())])
        );
        assert_eq!(std::fs::read_to_string(&inbox).unwrap(), "png");
        // Its mark moved there (its read receipt): nothing is new any more.
        let read_up_to = |state: AppState| async move {
            crate::reads::last_read(&state.db, u(4), direct.id, None).await.unwrap().map(|(mark, _)| mark.id)
        };
        assert_eq!(read_up_to(state.clone()).await, Some(looked.id));
        let got = read(json!({ "from": "@ada", "new": true })).await.unwrap();
        assert_eq!((got["messages"].as_array().unwrap().len(), got["older"].as_bool()), (0, Some(true)));
        assert_eq!(got["note"], "Nothing is new there since you last read it.");
        // Not told, it gives the latest messages then (read already).
        let got = read(json!({ "from": "@ada" })).await.unwrap();
        assert_eq!((got["new"].as_bool(), got["messages"].as_array().unwrap().len()), (Some(false), 2));
        // A message that came while it wrote stays new, its own answer after it too; not told, it gives what is new.
        let (third, _) = crate::chat::post_anchored(&state, direct.id, &ada, say("Third.".into(), vec![]), None).await.unwrap();
        call(&state, &ada_asks, &calls, "post", &json!({ "to": "@ada", "text": "On it." })).await.unwrap();
        assert_eq!(read_up_to(state.clone()).await, Some(looked.id));
        let got = read(json!({ "from": "@ada" })).await.unwrap();
        let texts: Vec<&str> = got["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect();
        assert_eq!((got["new"].as_bool(), texts), (Some(true), vec!["Third.", "On it."]));
        // What it had read and was edited since is new again, said so.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let edited = "UPDATE messages SET body = 'Hello again.', edited_at = ?1 WHERE id = ?2";
        state.db.conn().await.execute(edited, (now(), hello.id)).await.unwrap();
        let got = read(json!({ "from": "@ada", "new": true })).await.unwrap();
        assert_eq!(got["messages"].as_array().unwrap().len(), 1);
        assert_eq!(
            (got["messages"][0]["text"].as_str(), got["messages"][0]["edited_since_you_read"].as_bool()),
            (Some("Hello again."), Some(true))
        );
        assert!(read(json!({ "from": "@ada", "new": true })).await.unwrap()["messages"].as_array().unwrap().is_empty());
        // Only the newest of many, and how many were left out is said.
        for n in 0..3 {
            crate::chat::post_anchored(&state, direct.id, &ada, say(format!("More {n}."), vec![]), None).await.unwrap();
        }
        let got = read(json!({ "from": "@ada", "new": true, "limit": 2 })).await.unwrap();
        let texts: Vec<&str> = got["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect();
        assert_eq!((texts, got["left_out"].as_i64()), (vec!["More 1.", "More 2."], Some(1)));
        let first = id_of(&got["messages"][0]["id"]);
        assert_eq!(got["note"], format!("1 older new message is not shown: page back with `before` \"{first}\"."));
        assert!(third.created_at < crate::chat::position_of(&state.db, first).await.unwrap().unwrap());
        // `new` pages nothing back.
        assert!(read(json!({ "from": "@ada", "new": true, "before": first })).await.unwrap_err().contains("one or the other"));
        assert!(read(json!({ "from": "@ada", "new": "yes" })).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_answer_to_a_post_reads_it_first() {
        let (state, data, users) = workspace("answer").await;
        let (agent, cy) = (users[3].clone(), users[2].clone());
        // The agent's conversation with Cy, where it last read Cy's first message.
        let (direct, _) = crate::chat::direct_between(&state, agent.id, cy.id).await.unwrap();
        let say = |body: &str| NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (first, _) = crate::chat::post_anchored(&state, direct.id, &cy, say("Hi."), None).await.unwrap();
        // Bo has it tell Cy something, from another piece of work; Cy answers there.
        let sent = call(
            &state,
            &caller(&users, 1),
            &Calls::default(),
            "post",
            &json!({ "to": "@cy", "text": "From Bo: nice picture." }),
        )
        .await
        .unwrap();
        let (answer, _) = crate::chat::post_anchored(&state, direct.id, &cy, say("Thanks, tell him."), None).await.unwrap();
        // That place's session reads what was said since, the post among it, as its own answer.
        let (read, newest) =
            crate::agents::transcript_since(&state, agent.id, &direct, &answer, Some(first.created_at), None).await.unwrap();
        assert_eq!(newest, answer.at());
        let lines: Vec<&str> = read.lines().collect();
        assert_eq!(lines.len(), 2, "{read}");
        assert!(lines[0].starts_with("Claude (") && lines[0].ends_with("From Bo: nice picture."), "{read}");
        assert!(lines[1].ends_with("Thanks, tell him."), "{read}");
        assert!(crate::chat::position_of(&state.db, id_of(&sent["id"])).await.unwrap().unwrap() > first.created_at);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_logs_are_read_by_time_and_only_where_one_may_read() {
        let (state, data, users) = workspace("logs").await;
        let calls = Calls::default();
        let channels = crate::chat::all_channels(&state.db).await.unwrap();
        let named = |name: &str| channels.iter().find(|c| c.name == name).unwrap();
        let (design, team) = (named("design"), named("team"));
        let write = |kind: &str, text: &str, channel: &Channel| {
            crate::logbook::write_workspace(&state, crate::logbook::Entry::new(kind, "Claude", text).in_place(channel, None))
        };
        write(crate::logbook::kind::WORK, "Claude began work for Cy.", design).await;
        write(crate::logbook::kind::WORK, "Claude began work for Bo.", team).await;
        let started = crate::logbook::Entry::new(crate::logbook::kind::SERVER, "Polybius", "Started.");
        crate::logbook::write_workspace(&state, started).await;
        let read =
            async |asker: usize, arguments: Value| call(&state, &caller(&users, asker), &calls, "logs", &arguments).await;
        // (Leaving out the one the workspace wrote as it opened, "Started (its version).".)
        let texts = |got: &Value| -> Vec<String> {
            let all = got["entries"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap().to_owned());
            all.filter(|text| !text.starts_with("Started (")).collect()
        };
        // Ada, with a terminal on the server, reads all of the workspace's; Bo only what is about where Bo is.
        let all = read(0, json!({})).await.unwrap();
        assert_eq!(texts(&all), ["Claude began work for Cy.", "Claude began work for Bo.", "Started."]);
        assert_eq!(all["log"], "workspace");
        assert!(all["entries"][0]["at"].as_str().unwrap().ends_with(" UTC"));
        assert_eq!(texts(&read(1, json!({ "place": "workspace" })).await.unwrap()), ["Claude began work for Bo.", "Started."]);
        // By kind, and the newest so many.
        assert_eq!(texts(&read(0, json!({ "kind": "server" })).await.unwrap()), ["Started."]);
        let last = read(0, json!({ "last": 1 })).await.unwrap();
        assert_eq!(texts(&last), ["Started."]);
        assert_eq!(last["earlier_in_span"], true);
        assert!(read(0, json!({ "kind": "gossip" })).await.unwrap_err().contains("There is no kind gossip"));
        assert!(read(0, json!({ "from": "yesterday" })).await.unwrap_err().contains("a time in UTC"));
        // A span before any of it: nothing.
        assert!(texts(&read(0, json!({ "from": "2020-01-01", "to": "2020-01-02" })).await.unwrap()).is_empty());
        // A channel's log: only one its asker may read; never a direct conversation's.
        assert!(read(1, json!({ "place": "#design" })).await.unwrap_err().contains("cannot read #design"));
        // Writing: a channel's only, for someone who may change it, and something to say.
        let log = async |asker: usize, arguments: Value| call(&state, &caller(&users, asker), &calls, "log", &arguments).await;
        assert!(log(1, json!({ "text": "Done." })).await.unwrap_err().contains("Give the channel"));
        assert!(log(1, json!({ "place": "#design", "text": "Done." })).await.unwrap_err().contains("may not change #design"));
        assert!(log(1, json!({ "place": "#team", "text": "  " })).await.unwrap_err().contains("Say what happened"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
