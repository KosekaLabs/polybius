//! What the agent asks to be allowed to do as it works, approved in the conversation. Outside bypass, what Claude Code
//! would ask about as it works (a command its permission mode does not allow, carrying out its plan, one of the few
//! actions that are hard to undo) comes to Polybius instead of being refused: the request appears as a card where the
//! agent answers, and the people who may decide approve or deny it there. Who may decide is the heads' choice
//! (`agent_approvals`): the conversation's members (and the heads), or the heads only.
//!
//! The way in is Claude Code's permission prompt tool: an MCP server, which is this very program (`polybius
//! mcp-approve SOCKET`, bound read only into the container), relays each request over a socket the server opens for
//! that piece of work only, outside the agent's folder, and answers what was decided. The container can only ask:
//! decisions come from people signed in to Polybius (never the agent), one per request (the first wins). Claude Code
//! then reads only the server's own settings (none a project folder holds, where the agent could write rules allowing
//! more), with what it always asks about added (`ASK`); a plan approved lets it change files on its own (accept edits)
//! as it carries it out.
//!
//! No request expires: a card waits until someone who may decide does, across the end of the work and restarts, and
//! can be decided whenever, with effect at once. The agent's call waits a few minutes (`QUICK`) for a quick answer,
//! which it is given as it comes; past that, it is answered that the request stays open and that the agent will be
//! told when someone decides, and the card goes on waiting. Decided after its call stopped waiting (see `late`), an
//! approval gives the agent a one-time grant of exactly that request (the tool, and a hash of its input as the relay
//! got it), in that conversation, and Polybius tells it so there, for it alone: when it asks the same again there, it is
//! allowed at once, with no new card, and the grant is used up. A denial is told too.
//!
//! The agent's proposals for the workspace's instructions come as cards too (see `instructions`), of their own kind:
//! only a head decides them, whatever the setting or the permission mode, and they wait until one does. Approved after
//! the file changed, the proposal is merged into the file as it is now, if the two do not clash (else it no longer
//! applies, and the agent is told). So do its requests to read one of the server's terminals (its `terminal` tool, see
//! `agent_tools`), of a third kind: only an admin decides them, whatever the setting or the mode; each card names the
//! terminal and how many of its last lines, says why the agent asks and for whom it works, and warns that a terminal
//! may show secrets. It is put to the person who asked if they are an admin, else to the first admin, where the agent
//! works if that admin is in that conversation, else in their own conversation with the agent. Approved while the call
//! still waits, the agent is given one read-only snapshot of those lines, for that request alone; approved later, the
//! snapshot is taken then, and given to the agent in a notice where it asked.
//!
//! A fourth kind is not the agent's to ask: commits it made that are attributed to someone else than whom it worked
//! for (or itself), which Polybius holds on a branch of their own as it brings the work in (see `work::authorship`).
//! Their card is Polybius's (shown with its mark, in its words), names the commits (short hash, subject, author) and
//! who asked, and is posted where the work was asked, with a copy in each head's own conversation with the agent when
//! no head is in that conversation. Only a head decides it, whatever the setting or the mode, and it waits until one
//! does: approved, the commits come in as they would have; denied, they stay on their branch.
//!
//! Each request keeps which agent made it, for whom and where, so the agent looks its requests up again with its
//! `requests` tool (see `agent_tools`): how each was decided, and a terminal's snapshot approved.

use polybius_protocol::words::words;
use std::{
    collections::HashMap,
    io::{BufRead, Write},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    Channel, ChannelKind, Choice, Decide, Event, Id, Message, PermissionRequest, TerminalRead, User,
    access::{self, Act},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
};

use crate::{
    AppState,
    agent_tools::Following,
    auth::CurrentUser,
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

pub(crate) mod late;

pub(crate) use late::{keep_result, of_agent};

/// Who approves what the agent asks, as people read it.
pub const APPROVALS: [(&str, &str); 2] =
    [("members", polybius_protocol::words::phrase("Members")), ("heads", polybius_protocol::words::phrase("Heads only"))];

/// Who approves when nobody chose: the conversation's members (and the heads).
pub const DEFAULT_APPROVALS: &str = "members";

/// Where the container finds this program (for each MCP server it runs as), and the socket of its piece of work.
pub const RELAY_IN_CONTAINER: &str = "/opt/polybius/polybius";
const SOCKET_IN_CONTAINER: &str = "/run/polybius/approve.sock";

/// How long a request's call waits for a quick answer, before the agent is told the request stays open (it is told
/// again when someone decides). The card waits on, for as long as it takes.
const QUICK: Duration = Duration::from_secs(3 * 60);

/// The most a request may hold, in bytes (the relay shortens long inputs, a whole file to write say, before it asks).
const MAX_REQUEST: u64 = 64 * 1024;

/// How many of a piece of work's requests may wait at once, and how many it may make in all: more are denied, so
/// nothing floods the conversation.
const MAX_WAITING: usize = 4;
const MAX_ASKED: usize = 40;

/// How long a text of a request's input stays when the relay passes it on, and how long a summary is.
const MAX_TEXT: usize = 4000;

/// What the harness always asks about outside bypass, whatever its mode lets through: what is hard to undo in the
/// copies (deleting folders, discarding work, rewriting history) or sends code away, as Claude Code's rules name them
/// (each driver says them its own way, see `harness`). (In auto mode, Claude Code's own check lets through what a
/// request plainly asks for: these still come to the team.)
pub(crate) const ASK: &[&str] = &[
    "Bash(rm -r:*)",
    "Bash(rm -rf:*)",
    "Bash(rm -fr:*)",
    "Bash(rm -R:*)",
    "Bash(git push:*)",
    "Bash(git reset --hard:*)",
    "Bash(git clean:*)",
    "Bash(git rebase:*)",
    "Bash(git branch -D:*)",
];

/// A decision on a request, as the relay passes it on: allowed, or denied with what Claude Code is told.
enum Decision {
    Allow,
    Deny(String),
}

/// The requests waiting for an answer, by id, each with the way its answer goes back.
static WAITING: LazyLock<Mutex<HashMap<Id, oneshot::Sender<Decision>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn waiting() -> std::sync::MutexGuard<'static, HashMap<Id, oneshot::Sender<Decision>>> {
    WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long a request's call waits for a quick answer. (A debug build takes `POLYBIUS_APPROVAL_SECONDS` instead, so a
/// try need not wait minutes for the call to stop waiting.)
fn quick() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("POLYBIUS_APPROVAL_SECONDS").ok().and_then(|s| s.trim().parse().ok()) {
        return Duration::from_secs(seconds);
    }
    QUICK
}

/// Who approves, as people read it: the choices for the settings.
pub fn choices() -> Vec<Choice> {
    APPROVALS.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect()
}

/// Who approves the agent's requests, as a head chose it in the settings (`agent_approvals`: `admins` before heads
/// were, read as `heads`), or the default.
pub async fn approvals_in(db: &Db) -> &'static str {
    let chosen = crate::db::setting(db, "agent_approvals").await.ok().flatten().unwrap_or_default();
    let chosen = if chosen == "admins" { "heads".to_owned() } else { chosen };
    APPROVALS.iter().map(|(id, _)| *id).find(|id| *id == chosen).unwrap_or(DEFAULT_APPROVALS)
}

/// Sets who approves the agent's requests (`members`, `heads`; empty: back to the default). Only Claude Code, which
/// works in the workspace, asks.
pub async fn choose(state: &AppState, typed: &str) -> ApiResult<()> {
    let agent = crate::agents::configured()
        .ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    let typed = typed.trim().to_lowercase();
    let chosen = match typed.as_str() {
        "" => Some(""),
        "members" | "member" => Some("members"),
        "heads" | "head" | "heads-only" | "admins" | "admin" | "admins-only" | "admin-only" => Some("heads"),
        _ => None,
    };
    let Some(chosen) = chosen.filter(|_| matches!(agent.backend, crate::agents::Backend::ClaudeCode { .. })) else {
        return Err(ApiError::BadRequest(
            "The agent's requests are approved by members or the heads only (and only Claude Code asks).".into(),
        ));
    };
    crate::db::set_setting(&state.db, "agent_approvals", (!chosen.is_empty()).then_some(chosen)).await
}

/// Who may approve, in words, for the command line and the instructions.
pub fn deciders_in_words(approvals: &str) -> &'static str {
    if approvals == "heads" { "the workspace's heads" } else { "anyone in the conversation, or a head" }
}

/// What the agent is told about asking, when what it would ask about comes to the conversation (`approvals`: who
/// decides).
pub fn told(approvals: &str) -> String {
    format!(
        "What Claude Code would ask permission for is asked of the team in the conversation instead: a card shows what \
         you want to do, for {} to approve or deny, and your tool call waits a few minutes for the answer. If none comes \
         by then, the call is refused for now but the card stays open, and Polybius tells you when someone decides: \
         approved, it is allowed once, so do it again then, exactly as you asked it, and it goes through at once. Do not \
         ask again meanwhile: carry on with other work, or end your turn. Ask only for what the request needs. When \
         something is denied, do not try to do it another way: go on without it, or stop, and say so in your answer.",
        deciders_in_words(approvals)
    )
}

/// Where the agent answers, and so where it asks: the conversation, the thread if any, who asked, and the agent.
#[derive(Clone)]
pub struct Place {
    pub channel: Channel,
    pub thread_root: Option<Id>,
    pub asker: User,
    pub agent: User,
}

/// The requests of one piece of work: the socket the container asks through (the server's own, in a private folder
/// outside the agent's), and the requests made through it.
pub struct Desk {
    socket: PathBuf,
    /// Its socket is in a resident session's own folder of sockets (see `listen_in`).
    in_folder: bool,
    program: PathBuf,
    listening: tokio::task::JoinHandle<()>,
    asked: Arc<Mutex<Vec<Id>>>,
    asking: Asking,
}

/// How a piece of work asks the conversation directly, beside its socket: for a harness that asks over its own
/// protocol (ACP's permission requests, see `harness::acp`), whose requests reach the server without the relay. The
/// same cards, limits, waits and grants as the relay's.
#[derive(Clone)]
pub struct Asking {
    state: AppState,
    place: Place,
    asked: Arc<Mutex<Vec<Id>>>,
    /// Whom the work is for now (the place's `asker` as it is at each request).
    asker: Following,
}

impl Asking {
    /// Asks the conversation about one action (`tool` and its `input`, in Claude Code's terms, see `describe`) and waits
    /// for the answer: allowed, or why not.
    pub async fn ask(&self, tool: &str, input: &Value) -> Result<(), String> {
        let place = Place { asker: self.asker.now(), ..self.place.clone() };
        match ask(&self.state, &place, &self.asked, tool, input).await {
            Decision::Allow => Ok(()),
            Decision::Deny(why) => Err(why),
        }
    }
}

/// This program, for the container to run as an MCP server, if it is still where it started from. (Replaced since, by
/// an update say, it is not there any more until the server restarts.)
pub fn own_program() -> Result<PathBuf, String> {
    std::env::current_exe()
        .ok()
        .filter(|exe| exe.is_file())
        .ok_or_else(|| "Polybius's own program is not where it started from".into())
}

/// Opens a socket of its own for a piece of work (`kind`: what it is for), in the server's private folder outside the
/// agent's, where only the server's own user may connect.
pub fn listen(state: &AppState, kind: &str) -> Result<(tokio::net::UnixListener, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt;
    static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = state.layout.request_sockets();
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_file(&dir);
        std::fs::create_dir(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
    // (Two opened in the same millisecond still have a socket each.)
    let n = OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let socket = dir.join(format!("{kind}-{}-{n}.sock", now()));
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).map_err(|e| format!("could not open {}: {e}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not make {} private: {e}", socket.display()))?;
    Ok((listener, socket))
}

/// Opens the socket `name` in a resident session's own folder of sockets (`folder`, see `Layout::session_sockets`),
/// made anew if one was left there: the session's container sees the folder itself, so a socket opened again there (by
/// the server back from a restart) is the one it reaches.
pub fn listen_in(folder: &std::path::Path, name: &str) -> Result<(tokio::net::UnixListener, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt;
    if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_file(folder);
        std::fs::create_dir_all(folder).map_err(|e| format!("could not make {}: {e}", folder.display()))?;
    }
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not make {} private: {e}", folder.display()))?;
    let socket = folder.join(name);
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).map_err(|e| format!("could not open {}: {e}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("could not make {} private: {e}", socket.display()))?;
    Ok((listener, socket))
}

/// Where a resident session's own folder of sockets shows in its container.
pub const SOCKETS_IN_CONTAINER: &str = "/run/polybius/sockets";

/// Adds a socket to the container's command, at `in_container`: the socket itself, or, in a resident session's own
/// folder of sockets, the folder (at `SOCKETS_IN_CONTAINER`) and a link to the socket in it, so the socket opened again
/// there after a restart is the one the container reaches.
pub fn bind_socket(command: &mut tokio::process::Command, socket: &std::path::Path, in_folder: bool, in_container: &str) {
    match socket.parent().zip(socket.file_name()).filter(|_| in_folder) {
        Some((folder, name)) => {
            command.arg("--bind").arg(folder.as_os_str()).arg(SOCKETS_IN_CONTAINER);
            let target = std::path::Path::new("sockets").join(name);
            command.arg("--symlink").arg(target.as_os_str()).arg(in_container);
        }
        None => {
            command.arg("--bind").arg(socket.as_os_str()).arg(in_container);
        }
    }
}

/// Whether a connection comes from the server's own user (the container runs as it).
pub fn ours(stream: &tokio::net::UnixStream) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    stream.peer_cred().map(|c| c.uid()).ok() == Some(me)
}

impl Desk {
    /// Opens the socket for a piece of work in `place`, in a resident session's own folder of sockets if given (see
    /// `listen_in`).
    pub fn open_in(state: &AppState, place: Place, folder: Option<&std::path::Path>) -> Result<Desk, String> {
        let program = own_program()?;
        let (listener, socket) = match folder {
            Some(folder) => listen_in(folder, "approve.sock")?,
            None => listen(state, "work")?,
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asker = Following::new(&place.asker);
        let asking = Asking { state: state.clone(), place: place.clone(), asked: asked.clone(), asker: asker.clone() };
        let listening = tokio::spawn({
            let (state, asked, asker) = (state.clone(), asked.clone(), asker.clone());
            async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    if !ours(&stream) {
                        continue;
                    }
                    // (Each request is for whom the work is for at that moment.)
                    let place = Place { asker: asker.now(), ..place.clone() };
                    let (state, asked) = (state.clone(), asked.clone());
                    tokio::spawn(async move { serve(&state, &place, &asked, stream).await });
                }
            }
        });
        Ok(Desk { socket, in_folder: folder.is_some(), program, listening, asked, asking })
    }

    /// How the piece of work asks directly, beside the socket (see `Asking`).
    pub fn asking(&self) -> Asking {
        self.asking.clone()
    }

    /// Whom its requests are for, to change it (see `Following`).
    pub fn following(&self) -> Following {
        self.asking.asker.clone()
    }

    /// This program, which the container runs as the relay.
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// Adds to the container's command what asking takes (besides this program, bound read only at
    /// `RELAY_IN_CONTAINER`): the socket, the way out. (How long the harness lets a call of its wait is the driver's:
    /// `longest_wait`.) Comes before the program in bubblewrap's arguments.
    pub fn bind(&self, command: &mut tokio::process::Command) {
        bind_socket(command, &self.socket, self.in_folder, SOCKET_IN_CONTAINER);
    }

    /// Closes the socket when the work ends: the calls still waiting are answered that their requests stay open, and
    /// their cards wait on (decided later, the agent is told then: see `late`).
    pub fn close(self) {
        self.listening.abort();
        let _ = std::fs::remove_file(&self.socket);
        let asked = std::mem::take(&mut *self.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for id in asked {
            if let Some(answer) = waiting().remove(&id) {
                let _ = answer.send(Decision::Deny(stays_open()));
            }
        }
    }
}

impl Drop for Desk {
    /// (However the work ends, nothing listens on its socket afterwards.)
    fn drop(&mut self) {
        self.listening.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// The relay's MCP server, as the harness runs it (named `polybius`: Claude Code's prompt tool is its `approve`).
pub fn server() -> (&'static str, Value) {
    ("polybius", json!({ "type": "stdio", "command": RELAY_IN_CONTAINER, "args": ["mcp-approve", SOCKET_IN_CONTAINER] }))
}

/// How long a request through the desk may wait for its answer, a workspace tool's call too (which may wait for the
/// admin): the longer of the two. The harness lets a tool's call wait as long, and a little more.
pub fn longest_wait() -> Duration {
    quick().max(crate::agent_tools::LONGEST_WAIT)
}

/// One request from the container: read (within the size cap), asked in the conversation, answered.
async fn serve(state: &AppState, place: &Place, asked: &Mutex<Vec<Id>>, stream: tokio::net::UnixStream) {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let read = BufReader::new(reader.take(MAX_REQUEST + 1)).read_line(&mut line).await;
    let request = match read {
        Ok(n) if n as u64 <= MAX_REQUEST => serde_json::from_str::<Value>(&line).ok(),
        _ => None,
    };
    let decision = match request {
        Some(request) => {
            let tool = request["tool_name"].as_str().unwrap_or_default().chars().take(200).collect::<String>();
            ask(state, place, asked, &tool, &request["input"]).await
        }
        None => Decision::Deny("The request was too large or could not be read.".into()),
    };
    let answer = match decision {
        Decision::Allow => json!({ "allow": true }),
        Decision::Deny(message) => json!({ "allow": false, "message": message }),
    };
    let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
}

/// Asks the conversation about one action and waits a few minutes for the answer (see `QUICK`).
async fn ask(state: &AppState, place: &Place, asked: &Mutex<Vec<Id>>, tool: &str, input: &Value) -> Decision {
    ask_within(state, place, asked, tool, input, quick()).await
}

/// `ask`, waiting `wait` at most for the answer: approved once its call had stopped waiting, the same request is
/// allowed at once, with no card, once (see `late`); else past `wait` the agent is told the request stays open.
async fn ask_within(
    state: &AppState,
    place: &Place,
    asked: &Mutex<Vec<Id>>,
    tool: &str,
    input: &Value,
    wait: Duration,
) -> Decision {
    let hash = late::input_hash(tool, input);
    let spot = (place.channel.id, place.thread_root);
    match late::use_grant(&state.db, place.agent.id, spot, tool, &hash).await {
        Ok(Some(request)) => {
            tracing::info!("The agent's request {request}, approved after its call stopped waiting, is used ({tool})");
            return Decision::Allow;
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("The agent's grants could not be read: {e}"),
    }
    let (made, still_waiting) = {
        let mine = asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let open = waiting();
        (mine.len(), mine.iter().filter(|id| open.contains_key(id)).count())
    };
    if still_waiting >= MAX_WAITING {
        return Decision::Deny("Too many of your requests are waiting for an answer already: wait for those.".into());
    }
    if made >= MAX_ASKED {
        return Decision::Deny("You asked the team too many times in this piece of work: go on without it.".into());
    }
    let (action, summary) = describe(tool, input);
    let deciders = approvals_in(&state.db).await;
    // (What the agent wants to do is its own text: no mention in it reaches anyone.)
    let short = cut(&summary, 600).replace('@', "\u{FF20}");
    let shown = if short.is_empty() {
        String::new()
    } else {
        let fence = fence(&short);
        format!("\n{fence}\n{short}\n{fence}\n")
    };
    let card = Card {
        kind: PERMISSION,
        tool,
        action: &action,
        summary: &summary,
        deciders,
        shown,
        proposal: None,
        by_polybius: false,
        hash: Some(&hash),
    };
    let id = match post(state, place, &card).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("The agent's request could not be posted: {e}");
            return Decision::Deny("The request could not be posted in the conversation, so it is not allowed.".into());
        }
    };
    let (answer, mut answered) = oneshot::channel();
    waiting().insert(id, answer);
    asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(id);
    // (Answered before it was listening: the answer is in the database.)
    if let Ok(Some((state_now, by))) = recorded(&state.db, id).await
        && state_now != "pending"
    {
        waiting().remove(&id);
        return decision_from(&state_now, by.as_deref());
    }
    tokio::select! {
        decided = &mut answered => decided.unwrap_or_else(|_| Decision::Deny(stays_open())),
        () = tokio::time::sleep(wait) => {
            if waiting().remove(&id).is_some() {
                tracing::info!("The agent's request {id} stays open: nobody answered within its call's wait");
                return Decision::Deny(stays_open());
            }
            // (Decided at that very moment: its answer is on its way.)
            answered.await.unwrap_or_else(|_| Decision::Deny(stays_open()))
        }
    }
}

/// What Claude Code is told when nobody answered a request while its call waited (or its work ended first).
fn stays_open() -> String {
    "Nobody has answered yet. The request stays open in the conversation, and Polybius tells you when someone decides: \
     approved, it is allowed once, so do it again then, exactly as you asked it. Do not ask again now: carry on with \
     other work, or end your turn."
        .to_owned()
}

/// The decision a request's recorded state stands for.
fn decision_from(state: &str, by: Option<&str>) -> Decision {
    match state {
        "allowed" => Decision::Allow,
        "denied" => Decision::Deny(denied_by(by.unwrap_or("Someone"))),
        // (A card from before requests waited: it expired.)
        _ => Decision::Deny("Nobody answered in the conversation in time, so it is not allowed.".into()),
    }
}

/// What Claude Code is told when someone denies a request.
fn denied_by(name: &str) -> String {
    format!(
        "{name} denied this in the conversation. Do not try to do it another way: go on without it, or stop, and say so \
         in your answer."
    )
}

/// What an action is, in words, and exactly what it would do (the command, the file, the plan…), short.
fn describe(tool: &str, input: &Value) -> (String, String) {
    let field = |name: &str| input[name].as_str().unwrap_or_default().to_owned();
    let (action, summary) = match tool {
        "Bash" => ("Run this command", field("command")),
        "Edit" | "MultiEdit" => ("Edit this file", field("file_path")),
        "Write" => ("Write this file", field("file_path")),
        "NotebookEdit" => ("Edit this notebook", field("notebook_path")),
        "Read" => ("Read this file", field("file_path")),
        "ExitPlanMode" => ("Carry out this plan", field("plan")),
        "WebFetch" => ("Fetch this page", field("url")),
        "WebSearch" => ("Search the web for this", field("query")),
        "Glob" | "Grep" => ("Search the files for this", field("pattern")),
        "Task" | "Agent" => ("Start this subagent", field("description")),
        _ => ("Use a tool", String::new()),
    };
    let summary = if summary.trim().is_empty() {
        let text = input.to_string();
        if text == "null" { String::new() } else { text }
    } else {
        summary
    };
    let action = if action == "Use a tool" { format!("Use {tool}") } else { action.to_owned() };
    (action, cut(summary.trim(), MAX_TEXT))
}

/// A text cut to `max` characters, saying so.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// A text with its first letter in lower case (`Run this command`: `run this command`).
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// A Markdown fence longer than any run of backticks in `text`.
fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// What a request is: something the agent asks to do as it works, a proposal for the workspace's instructions, or a
/// read of one of the admin's terminals.
const PERMISSION: &str = "permission";
const PROPOSAL: &str = "instructions";
const CONDUCT: &str = "conduct";
const TERMINAL: &str = "terminal";
const AUTHORSHIP: &str = "authorship";

/// Who decides a card, as it says, beside the conversation's members: the workspace's heads (a proposal, held commits,
/// and every request when the heads chose so); an admin, for a terminal's read. (Cards from before heads say `admin`
/// for both: their kind tells them apart.)
const THE_HEADS: &str = "heads";
const THE_ADMINS: &str = "admin";

/// One decision at a time on the proposals, from the check of the file to the record of what was done.
static PROPOSALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One decision at a time on held commits, from the check of their branch to the record of what was done.
static HELD_COMMITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A request's card as it is posted: its kind, the tool, the action in words, exactly what (the summary), who decides,
/// what the card's text shows of it, for a proposal the file it replaces (none if there is none) and the whole new
/// version, kept as shown, whether it is Polybius's own (held commits), not the agent's, and for what the agent asks
/// to do as it works, the hash of its input (what a late approval grants: see `late`).
struct Card<'a> {
    kind: &'a str,
    tool: &'a str,
    action: &'a str,
    summary: &'a str,
    deciders: &'a str,
    shown: String,
    proposal: Option<(Option<&'a str>, &'a str)>,
    by_polybius: bool,
    hash: Option<&'a str>,
}

/// Posts a request's card where the agent answers (and, when only the heads decide and none is in that conversation,
/// in each head's direct conversation with the agent too), and tells everyone concerned. Answers the request's id (its
/// first card's).
async fn post(state: &AppState, place: &Place, card: &Card<'_>) -> ApiResult<Id> {
    let channel = crate::chat::channel_by_id(&state.db, place.channel.id).await?.unwrap_or_else(|| place.channel.clone());
    let heads = crate::access::heads(&state.db).await?;
    let heads_here: Vec<&User> = heads.iter().filter(|a| channel.members.contains(&a.id)).collect();
    let heads_only = card.deciders != "members";
    let (wanted, shown) = (lowercase_first(card.action), &card.shown);
    let body = if heads_only {
        let who = if heads_here.is_empty() {
            "The workspace's heads".to_owned()
        } else {
            heads_here.iter().map(|a| format!("@{}", a.username)).collect::<Vec<_>>().join(", ")
        };
        format!("{who}: may I {wanted}?{shown}\nOnly a head can approve or deny it, in Polybius.")
    } else {
        format!(
            "@{}: may I {wanted}?{shown}\nApprove or deny it in Polybius: anyone in this conversation, or a head, can.",
            place.asker.username
        )
    };
    let id = record(state, &channel, place.thread_root, place, &body, None, card).await?;
    // Only the heads decide, and none can see the conversation: each is asked in their own conversation with the agent.
    if heads_only && heads_here.is_empty() {
        let from = match channel.kind {
            ChannelKind::Channel => format!("in #{}", channel.name),
            ChannelKind::Direct => "in a direct conversation".to_owned(),
        };
        let body = format!(
            "{} asked me something {from}, and I need a head's approval to {wanted}.{shown}\nApprove or deny it here.",
            place.asker.display_name
        );
        for head in &heads {
            let direct = {
                let _gate = state.writes.lock().await;
                crate::chat::direct_between(state, head.id, place.agent.id).await
            };
            match direct {
                Ok((direct, _)) => {
                    if let Err(e) = record(state, &direct, None, place, &body, Some(id), card).await {
                        tracing::error!("Could not ask head {} about the agent's request: {e}", head.id);
                    }
                }
                Err(e) => tracing::error!("Could not open head {}'s conversation with the agent: {e}", head.id),
            }
        }
    }
    Ok(id)
}

/// Posts a card proposing a new version of the workspace's instructions (`base`: the file as it is, none if there is
/// none; `content`: the whole new version, kept as the card shows it), for a head to decide, whenever one does.
pub async fn propose(
    state: &AppState,
    place: &Place,
    diff: &crate::instructions::Diff,
    base: Option<&str>,
    content: &str,
) -> ApiResult<Id> {
    let lines = |n: usize| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    let shown = format!("\n({} added, {} removed: the card shows them.)\n", lines(diff.added), lines(diff.removed));
    let action = format!("Change the workspace's {}", crate::work::INSTRUCTIONS);
    let card = Card {
        kind: PROPOSAL,
        tool: crate::work::INSTRUCTIONS,
        action: &action,
        summary: &diff.text,
        deciders: THE_HEADS,
        shown,
        proposal: Some((base, content)),
        by_polybius: false,
        hash: None,
    };
    post(state, place, &card).await
}

/// Posts a card proposing a new version of the agents' conduct (`base`: the text given now, none if none; `content`:
/// the whole new version), for a head to decide, whenever one does (see `conduct`).
pub async fn propose_conduct(
    state: &AppState,
    place: &Place,
    diff: &crate::instructions::Diff,
    base: Option<&str>,
    content: &str,
) -> ApiResult<Id> {
    let lines = |n: usize| if n == 1 { "1 line".to_owned() } else { format!("{n} lines") };
    let shown = format!("\n({} added, {} removed: the card shows them.)\n", lines(diff.added), lines(diff.removed));
    let card = Card {
        kind: CONDUCT,
        tool: "Agents' conduct",
        action: "Change the agents' conduct",
        summary: &diff.text,
        deciders: THE_HEADS,
        shown,
        proposal: Some((base, content)),
        by_polybius: false,
        hash: None,
    };
    post(state, place, &card).await
}

/// A request to read one of the admin's terminals: which one (its id, and its name as the card shows it), whether it
/// had ended (what it showed last, kept until an admin deletes it), how many of its last lines, and why the agent asks.
pub struct TerminalAsk {
    pub id: Id,
    pub name: String,
    pub ended: bool,
    pub lines: usize,
    pub reason: String,
}

/// What became of a request to read a terminal while its call waited: approved or denied by an admin (by name), still
/// waiting for the admin asked (by name: the card stays open, and the agent is told when one decides), the agent's
/// work ended first (the card stays open too), or its card could not be posted.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalAnswer {
    Approved { request: Id, by: String },
    Denied { request: Id, by: String },
    Waiting { request: Id, admin: String },
    Ended { request: Id },
    Unposted,
}

/// How a terminal's read is put on its card: `last 200 lines`, `last 2,000 lines`.
pub(crate) fn last_lines(lines: usize) -> String {
    if lines == 1 {
        return "last line".to_owned();
    }
    let digits = lines.to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("last {grouped} lines")
}

/// Asks the admin, on a card, whether the agent may read the terminal `ask` names, for whom it works in `place`, and
/// waits for the answer: `wait` at most, and no longer than its work lasts (`ended`); the card waits on after that, for
/// an admin to decide whenever (see `late`). Only an admin decides it, whatever the approvals setting or the permission
/// mode. The card is posted where the agent works if the admin is in that conversation, else in the admin's own
/// conversation with the agent; it says for whom the agent works when that is someone else, since what it reads may
/// reach them in its answer.
pub async fn ask_terminal(
    state: &AppState,
    place: &Place,
    ask: &TerminalAsk,
    wait: Duration,
    ended: impl std::future::Future<Output = ()>,
) -> TerminalAnswer {
    let mut summary = json!({ "reason": ask.reason, "session": ask.name, "id": ask.id, "lines": ask.lines });
    if ask.ended {
        summary["ended"] = json!(true);
    }
    let summary = summary.to_string();
    let card = Card {
        kind: TERMINAL,
        tool: "terminal",
        action: "Read a terminal on the server",
        summary: &summary,
        deciders: THE_ADMINS,
        shown: String::new(),
        proposal: None,
        by_polybius: false,
        hash: None,
    };
    let (id, admin) = match post_terminal(state, place, ask, &card).await {
        Ok(posted) => posted,
        Err(e) => {
            tracing::error!("The agent's request to read a terminal could not be posted: {e}");
            return TerminalAnswer::Unposted;
        }
    };
    tracing::info!(
        "The agent asks to read {} (terminal {}, {}), for {} (request {id})",
        ask.name,
        ask.id,
        last_lines(ask.lines),
        place.asker.username
    );
    let (answer, mut answered) = oneshot::channel();
    waiting().insert(id, answer);
    let settled = || async {
        match recorded(&state.db, id).await {
            Ok(Some((now, by))) if now == "allowed" => TerminalAnswer::Approved { request: id, by: by.unwrap_or_default() },
            Ok(Some((now, by))) if now == "denied" => TerminalAnswer::Denied { request: id, by: by.unwrap_or_default() },
            _ => TerminalAnswer::Waiting { request: id, admin: admin.clone() },
        }
    };
    // (Answered before it was listening: the answer is in the database.)
    if let Ok(Some((now, _))) = recorded(&state.db, id).await
        && now != "pending"
    {
        waiting().remove(&id);
        return settled().await;
    }
    // Whether the work ended first (else the answer came, or the wait ran out).
    let work_ended = tokio::select! {
        decided = &mut answered => {
            if decided.is_ok() {
                return settled().await;
            }
            false
        }
        () = tokio::time::sleep(wait) => false,
        () = ended => true,
    };
    if waiting().remove(&id).is_some() {
        tracing::info!("The agent's request {id} to read a terminal stays open: no admin answered within its call's wait");
        return if work_ended { TerminalAnswer::Ended { request: id } } else { TerminalAnswer::Waiting { request: id, admin } };
    }
    // (Decided at that very moment: its answer is on its way.)
    let _ = answered.await;
    settled().await
}

/// The admin a terminal's read is put to: whoever asked the agent's work, if they are an admin, else the first admin
/// (the terminals are the server's, shared by its admins, any of whom may decide).
pub(crate) async fn admin_to_ask(state: &AppState, asker: &User) -> ApiResult<Option<User>> {
    let admins = crate::access::admins(&state.db).await?;
    Ok(admins.iter().find(|a| a.id == asker.id).or(admins.first()).cloned())
}

/// Posts a terminal read's card: where the agent works if the admin is in that conversation (mentioning them), else in
/// the admin's own conversation with the agent. Answers its id, and the admin's name.
async fn post_terminal(state: &AppState, place: &Place, ask: &TerminalAsk, card: &Card<'_>) -> ApiResult<(Id, String)> {
    let admin = admin_to_ask(state, &place.asker)
        .await?
        .ok_or_else(|| ApiError::NotFound("This server has no admin to ask.".into()))?;
    let admin = &admin;
    let channel = crate::chat::channel_by_id(&state.db, place.channel.id).await?.unwrap_or_else(|| place.channel.clone());
    let (agent, asker) = (&place.agent, &place.asker);
    // (The reason is the agent's own text: no mention in it reaches anyone.)
    let reason = cut(&ask.reason, 500).replace('@', "\u{FF20}");
    let what = format!(
        "{} asks to read a terminal on the server (session \"{}\", {}{})",
        agent.display_name,
        ask.name.replace('@', "\u{FF20}"),
        if ask.ended { "ended, " } else { "" },
        last_lines(ask.lines)
    );
    let warning = "Terminal output may hold secrets (passwords, tokens, keys).";
    let reach = if asker.id == admin.id {
        String::new()
    } else {
        format!(" What it reads may reach {} in its answer.", asker.display_name)
    };
    if channel.members.contains(&admin.id) {
        let whom = if asker.id == admin.id { String::new() } else { format!(", for {}", asker.display_name) };
        let body = format!(
            "@{}: {what}{whom}: {reason}\n{warning}{reach} Only an admin can approve or deny it, in Polybius.",
            admin.username
        );
        let id = record(state, &channel, place.thread_root, place, &body, None, card).await?;
        return Ok((id, admin.display_name.clone()));
    }
    let whom = if asker.id == admin.id { "you".to_owned() } else { asker.display_name.clone() };
    let from = match channel.kind {
        ChannelKind::Channel => format!("in #{}", channel.name),
        ChannelKind::Direct => "in a direct conversation".to_owned(),
    };
    let body = format!("{what}, for {whom} {from}: {reason}\n{warning}{reach} Approve or deny it here.");
    let direct = {
        let _gate = state.writes.lock().await;
        crate::chat::direct_between(state, admin.id, agent.id).await?.0
    };
    let id = record(state, &direct, None, place, &body, None, card).await?;
    Ok((id, admin.display_name.clone()))
}

/// Posts the card of commits held for their authorship (see `work::authorship`; `action`: its title, `summary`: what
/// is kept of them, `text`: what it says of them), as Polybius's, for a head to decide: where the work was asked
/// (`place`), mentioning the heads in that conversation, and if none is, a copy in each head's own conversation with the
/// agent too. It waits until a head decides. Answers its id.
pub async fn hold_commits(state: &AppState, place: &Place, action: &str, summary: &str, text: &str) -> ApiResult<Id> {
    let channel = crate::chat::channel_by_id(&state.db, place.channel.id).await?.unwrap_or_else(|| place.channel.clone());
    let heads = crate::access::heads(&state.db).await?;
    let heads_here: Vec<&User> = heads.iter().filter(|a| channel.members.contains(&a.id)).collect();
    let card = Card {
        kind: AUTHORSHIP,
        tool: "git",
        action,
        summary,
        deciders: THE_HEADS,
        shown: String::new(),
        proposal: None,
        by_polybius: true,
        hash: None,
    };
    let body = if heads_here.is_empty() {
        format!("{text}\nOnly a head can approve or deny it, in Polybius.")
    } else {
        let who = heads_here.iter().map(|a| format!("@{}", a.username)).collect::<Vec<_>>().join(", ");
        format!("{who}: {text}\nOnly a head can approve or deny it, in Polybius.")
    };
    let id = record(state, &channel, place.thread_root, place, &body, None, &card).await?;
    if heads_here.is_empty() {
        let body = format!("{text}\nApprove or deny it here.");
        for head in &heads {
            let direct = {
                let _gate = state.writes.lock().await;
                crate::chat::direct_between(state, head.id, place.agent.id).await
            };
            match direct {
                Ok((direct, _)) => {
                    if let Err(e) = record(state, &direct, None, place, &body, Some(id), &card).await {
                        tracing::error!("Could not ask head {} about the agent's held commits: {e}", head.id);
                    }
                }
                Err(e) => tracing::error!("Could not open head {}'s conversation with the agent: {e}", head.id),
            }
        }
    }
    Ok(id)
}

/// The cards of held commits (their first card each), with their state and what is kept of them, oldest first.
pub(crate) async fn held_commits_cards(db: &Db) -> ApiResult<Vec<(Id, String, String)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT request_id, state, summary FROM agent_requests WHERE kind = ?1 AND message_id = request_id
             ORDER BY request_id",
            [AUTHORSHIP],
        )
        .await?;
    let mut cards = Vec::new();
    while let Some(row) = rows.next().await? {
        cards.push((row.get(0)?, row.get(1)?, row.get(2)?));
    }
    Ok(cards)
}

/// Writes one card of a request (`of`: the request it is a copy of) in `channel`, in the thread `thread_root` if it is
/// still there, made where the agent works (`asked`: the agent, for whom, where), and tells the conversation's members
/// (with notifications). A proposal's versions are kept with its first card. Answers the card's id.
async fn record(
    state: &AppState,
    channel: &Channel,
    thread_root: Option<Id>,
    asked: &Place,
    body: &str,
    of: Option<Id>,
    card: &Card<'_>,
) -> ApiResult<Id> {
    let agent = &asked.agent;
    let body: String = body.chars().take(crate::chat::MAX_BODY).collect();
    let (message_id, thread_root) = {
        // From the check to the insert, the thread cannot be deleted.
        let _gate = state.writes.lock().await;
        let thread_root = match thread_root {
            Some(root) => {
                crate::chat::message_by_id(&state.db, root).await?.filter(|m| m.channel_id == channel.id).map(|_| root)
            }
            None => None,
        };
        let conn = state.db.conn().await;
        let created = now();
        let polybius = card.by_polybius.then_some(crate::chat::BY_POLYBIUS);
        conn.execute(
            "INSERT INTO messages (channel_id, author_id, thread_root, body, created_at, push) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            (channel.id, agent.id, thread_root, body.as_str(), created, polybius),
        )
        .await?;
        let message_id = conn.last_insert_rowid();
        let request_id = of.unwrap_or(message_id);
        conn.execute(
            "INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                         agent_id, asked_by, asked_in, asked_thread, input_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10, ?11, ?12, ?13)",
            (
                message_id,
                request_id,
                card.kind,
                card.tool,
                card.action,
                card.summary,
                card.deciders,
                created,
                agent.id,
                asked.asker.id,
                asked.channel.id,
                asked.thread_root,
                card.hash,
            ),
        )
        .await?;
        if let (None, Some((base, content))) = (of, card.proposal) {
            conn.execute(
                "INSERT INTO instructions_proposals (request_id, base, content) VALUES (?1, ?2, ?3)",
                (message_id, base, content),
            )
            .await?;
        }
        (message_id, thread_root)
    };
    let message = crate::chat::message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    let root = match thread_root {
        Some(root) => crate::chat::message_by_id(&state.db, root).await?,
        None => None,
    };
    state.live.send(crate::chat::audience(channel), Event::MessagePosted { message: message.clone(), root });
    if card.by_polybius {
        let polybius = User { display_name: "Polybius".to_owned(), ..agent.clone() };
        crate::push::notify(state, channel, &message, &polybius);
    } else {
        crate::push::notify(state, channel, &message, agent);
    }
    Ok(message_id)
}

/// Records a request's outcome (`allowed`, `denied`, or `outdated` for a proposal or held commits), by `by` if someone
/// decided, unless it has one already, and says it at the end of each of its cards' texts (what transcripts and
/// notifications read). Answers whether this was it: the first decision wins.
async fn settle(db: &Db, id: Id, outcome: &str, by: Option<&User>) -> ApiResult<bool> {
    settle_saying(db, id, outcome, by, None).await
}

/// `settle`, with what the cards' texts say of it (`said`), if not the usual words.
async fn settle_saying(db: &Db, id: Id, outcome: &str, by: Option<&User>, said: Option<String>) -> ApiResult<bool> {
    let conn = db.conn().await;
    let changed = conn
        .execute(
            "UPDATE agent_requests SET state = ?1, decided_by = ?2, decided_at = ?3 WHERE request_id = ?4 AND state = 'pending'",
            (outcome, by.map(|u| u.id), now(), id),
        )
        .await?;
    if changed == 0 {
        return Ok(false);
    }
    let name = by.map_or("Someone", |u| u.display_name.as_str());
    let said = match (said, outcome) {
        (Some(said), _) => format!("\n\n{said}"),
        (None, "allowed") => format!("\n\nApproved by {name}."),
        (None, "denied") => format!("\n\nDenied by {name}."),
        (None, _) => format!("\n\nOutdated: {} changed since, so nothing was written.", crate::work::INSTRUCTIONS),
    };
    conn.execute(
        "UPDATE messages SET body = body || ?1 WHERE id IN (SELECT message_id FROM agent_requests WHERE request_id = ?2)",
        (said.as_str(), id),
    )
    .await?;
    Ok(true)
}

/// A request's state and who decided it, by name, if it exists.
async fn recorded(db: &Db, id: Id) -> ApiResult<Option<(String, Option<String>)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT r.state, u.display_name FROM agent_requests r LEFT JOIN users u ON u.id = r.decided_by
             WHERE r.message_id = ?1",
            [id],
        )
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((row.get(0)?, row.get(1)?)),
        None => None,
    })
}

/// Tells everyone who sees one of a request's cards that it changed.
async fn retell(state: &AppState, id: Id) {
    let cards: Vec<Id> = {
        let conn = state.db.conn().await;
        let Ok(mut rows) = conn.query("SELECT message_id FROM agent_requests WHERE request_id = ?1", [id]).await else {
            return;
        };
        let mut cards = Vec::new();
        while let Ok(Some(row)) = rows.next().await {
            if let Ok(card) = row.get(0) {
                cards.push(card);
            }
        }
        cards
    };
    for card in cards {
        if let Err(e) = crate::chat::retell(state, card).await {
            tracing::warn!("Could not tell about the agent's request {id}: {e}");
        }
    }
}

/// Gives the messages that are requests' cards their request.
pub async fn attach(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let ids: Vec<turso::Value> = messages.iter().map(|m| m.id.into()).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT r.message_id, r.request_id, r.tool, r.action, r.summary, r.deciders, r.state, u.display_name,
                        r.decided_at, r.kind
                 FROM agent_requests r LEFT JOIN users u ON u.id = r.decided_by WHERE r.message_id IN ({placeholders})"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let message_id: Id = row.get(0)?;
        let summary: String = row.get(4)?;
        let kind: String = row.get(9)?;
        // (A terminal's read keeps which terminal, how much and why, together: the card shows each. Held commits keep
        // what the card shows of them, and what Polybius needs to bring them in.)
        let (summary, terminal, authorship) = if kind == TERMINAL {
            let kept: Value = serde_json::from_str(&summary).unwrap_or_default();
            let read = TerminalRead {
                session: kept["session"].as_str().unwrap_or_default().to_owned(),
                lines: kept["lines"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
                ended: kept["ended"].as_bool().unwrap_or(false),
            };
            (kept["reason"].as_str().unwrap_or_default().to_owned(), Some(read), None)
        } else if kind == AUTHORSHIP {
            let held = serde_json::from_str::<crate::work::authorship::Held>(&summary).ok();
            (String::new(), None, held.map(|held| held.shown()))
        } else {
            (summary, None, None)
        };
        let request = PermissionRequest {
            id: row.get(1)?,
            tool: row.get(2)?,
            action: row.get(3)?,
            summary,
            deciders: row.get(5)?,
            state: row.get(6)?,
            decided_by: row.get(7)?,
            decided_at: row.get(8)?,
            terminal,
            authorship,
        };
        if let Some(message) = messages.iter_mut().find(|m| m.id == message_id) {
            message.permission = Some(request);
        }
    }
    Ok(())
}

/// `POST /api/agent/requests/{id}`: someone who may decide approves or denies what the agent asked, whenever: no
/// request expires. In members mode, the conversation's members (in a direct conversation, its person) and the heads
/// may; in heads mode, and for a proposal for the workspace's instructions or held commits always, only a head; for a
/// terminal's read, only an admin. A request whose call still waits is answered there; one whose call stopped waiting
/// takes effect at once all the same, and the agent is told (see `late`).
pub async fn decide(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<Decide>,
) -> ApiResult<Json<PermissionRequest>> {
    to_completion(async move { decide_with(&state, &me, id, form.allow, &crate::terminal::shared()).await }).await
}

/// `decide`, by `me`, with the server's `terminals` (where a terminal's read approved late is taken from).
pub(crate) async fn decide_with(
    state: &AppState,
    me: &User,
    id: Id,
    allow: bool,
    terminals: &Arc<crate::terminal::Terminals>,
) -> ApiResult<Json<PermissionRequest>> {
    let not_found = || ApiError::NotFound("This request does not exist.".into());
    let (channel_id, deciders, kind) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT m.channel_id, r.deciders, r.kind FROM agent_requests r JOIN messages m ON m.id = r.message_id
                 WHERE r.message_id = ?1 AND r.request_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(not_found()) };
        (row.get::<Id>(0)?, row.get::<String>(1)?, row.get::<String>(2)?)
    };
    let member = crate::chat::channel_by_id(&state.db, channel_id).await?.is_some_and(|c| c.members.contains(&me.id));
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent never decides what an agent may do.".into()));
    }
    let standing = crate::access::standing(&state.db, me).await?;
    if !reaches(&standing, member, &kind) {
        return Err(not_found());
    }
    if let Some(act) = power_for(&kind, &deciders) {
        crate::access::require(&standing, act)?;
    }
    // The log says who decided which card (whatever comes of it after).
    if let Some(channel) = crate::chat::channel_by_id(&state.db, channel_id).await? {
        let decided = if allow { "approved" } else { "denied" };
        let text = format!("{} {decided} card {id} ({kind}).", me.display_name);
        crate::logbook::write_in(state, &channel, None, crate::logbook::Entry::new(crate::logbook::kind::CARD, &me.display_name, text))
            .await;
    }
    if kind == PROPOSAL {
        return decide_proposal(state, id, me, allow).await;
    }
    if kind == CONDUCT {
        return decide_conduct(state, id, me, allow).await;
    }
    if kind == AUTHORSHIP {
        return decide_held_commits(state, id, me, allow).await;
    }
    let outcome = if allow { "allowed" } else { "denied" };
    if !settle(&state.db, id, outcome, Some(me)).await? {
        return Err(decided_already(&state.db, id).await);
    }
    // Its call still waiting is answered; else the decision takes effect all the same, and the agent is told.
    let decision = if allow { Decision::Allow } else { Decision::Deny(denied_by(&me.display_name)) };
    let answered = waiting().remove(&id).is_some_and(|answer| answer.send(decision).is_ok());
    let when = if answered { "" } else { " after its call stopped waiting" };
    tracing::info!("{} {outcome} the agent's request {id}{when}", me.username);
    retell(state, id).await;
    if !answered {
        late::decided(state, id, me, allow, terminals).await;
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// Whether someone of `standing` reaches a card of `kind` (`member`: they are in its conversation).
fn reaches(standing: &access::Standing, member: bool, kind: &str) -> bool {
    member || access::may(standing, Act::ReachEveryChannel, None) || (kind == TERMINAL && standing.powers.admin)
}

/// What deciding a card of `kind`, decided by `deciders`, takes, when it takes a power at all (`None`: being in its
/// conversation is enough).
fn power_for(kind: &str, deciders: &str) -> Option<Act> {
    if kind == TERMINAL {
        Some(Act::UseTerminal)
    } else if kind == CONDUCT {
        Some(Act::SetAgentConduct)
    } else if deciders != "members" || kind != PERMISSION {
        Some(Act::DecideForHeads)
    } else {
        None
    }
}

/// The cards waiting for the signed-in person: every request still open that they may decide, oldest first, each as
/// its card (the one in a conversation they are in, if one of its cards is, else its first), so none is lost however far
/// back it was posted.
pub async fn waiting_cards(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<Message>>> {
    Ok(Json(waiting_for(&state, &me).await?))
}

/// `waiting`, for `me`.
pub(crate) async fn waiting_for(state: &AppState, me: &User) -> ApiResult<Vec<Message>> {
    if me.is_agent {
        return Ok(Vec::new());
    }
    let standing = crate::access::standing(&state.db, me).await?;
    // Each open request's cards: (request, card, its conversation, kind, deciders), oldest request first.
    let cards: Vec<(Id, Id, Id, String, String)> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT r.request_id, r.message_id, m.channel_id, r.kind, r.deciders FROM agent_requests r
                 JOIN messages m ON m.id = r.message_id WHERE r.state = 'pending'
                 ORDER BY r.request_id, r.message_id",
                (),
            )
            .await?;
        let mut cards = Vec::new();
        while let Some(row) = rows.next().await? {
            cards.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?));
        }
        cards
    };
    // (request, card shown, whether they are in its conversation)
    let mut chosen: Vec<(Id, Id, bool)> = Vec::new();
    let mut members: HashMap<Id, bool> = HashMap::new();
    for (request, card, channel, kind, deciders) in cards {
        if power_for(&kind, &deciders).is_some_and(|act| !access::may(&standing, act, None)) {
            continue;
        }
        let member = match members.get(&channel) {
            Some(member) => *member,
            None => {
                let member = crate::chat::channel_by_id(&state.db, channel).await?.is_some_and(|c| c.members.contains(&me.id));
                members.insert(channel, member);
                member
            }
        };
        if !reaches(&standing, member, &kind) {
            continue;
        }
        match chosen.last_mut() {
            // (Its first card is already there: one in a conversation they are in takes its place.)
            Some((last, shown, in_it)) if *last == request => {
                if member && !*in_it {
                    (*shown, *in_it) = (card, true);
                }
            }
            _ => chosen.push((request, card, member)),
        }
    }
    let mut messages = Vec::new();
    for (_, card, _) in chosen {
        if let Some(message) = crate::chat::message_by_id(&state.db, card).await?
            && message.permission.as_ref().is_some_and(|p| p.state == "pending")
        {
            messages.push(message);
        }
    }
    Ok(messages)
}

/// Why a request cannot be decided any more: someone did, it no longer applies, or (a card from before requests
/// waited) it expired.
async fn decided_already(db: &Db, id: Id) -> ApiError {
    let said = match recorded(db, id).await {
        Ok(Some((state, Some(by)))) if state == "allowed" => format!("{by} approved it already."),
        Ok(Some((state, Some(by)))) if state == "denied" => format!("{by} denied it already."),
        Ok(Some((state, _))) if state == "outdated" => format!(
            "{} changed since it was proposed, and the proposal clashes with the change: it no longer applies.",
            crate::work::INSTRUCTIONS
        ),
        Err(e) => return e,
        _ => "It expired: nothing waits for an answer any more.".to_owned(),
    };
    ApiError::Conflict(said.into())
}

/// A head (`me`, checked already) decides a proposal for the workspace's instructions, whenever. Approved, the version
/// kept with its card is written; if the file changed since it was proposed, the proposal is merged into the file as
/// it is now (see `instructions::merge`), and if the two clash it no longer applies (outdated), and the agent is told.
/// The conversation hears what was written. Denied, nothing changes.
async fn decide_proposal(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    use crate::instructions::{Applied, Unwritten};
    let _one = PROPOSALS.lock().await;
    let (base, content, state_now, channel_id, thread_root, agent_id) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT p.base, p.content, r.state, m.channel_id, m.thread_root, m.author_id
                 FROM agent_requests r JOIN instructions_proposals p ON p.request_id = r.request_id
                 JOIN messages m ON m.id = r.message_id WHERE r.message_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        let base: Option<String> = row.get(0)?;
        let content: String = row.get(1)?;
        (base, content, row.get::<String>(2)?, row.get::<Id>(3)?, row.get::<Option<Id>>(4)?, row.get::<Id>(5)?)
    };
    if state_now != "pending" {
        return Err(decided_already(&state.db, id).await);
    }
    let (outcome, applied) = if allow {
        let layout = state.layout.clone();
        let written =
            tokio::task::spawn_blocking(move || crate::instructions::apply(&layout, base.as_deref(), &content, now())).await;
        match written {
            Ok(Ok(applied)) => ("allowed", Some(applied)),
            Ok(Err(Unwritten::Changed)) => ("outdated", None),
            Ok(Err(Unwritten::Failed(problem))) => {
                tracing::error!("The workspace's {} could not be written: {problem}", crate::work::INSTRUCTIONS);
                return Err(ApiError::Internal);
            }
            Err(_) => return Err(ApiError::Internal),
        }
    } else {
        ("denied", None)
    };
    let by = (outcome != "outdated").then_some(me);
    let said = match (outcome, applied) {
        (_, Some(Applied::Merged)) => Some(format!(
            "Approved by {}. {file} had changed since it was proposed: the proposal was merged into it.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        )),
        ("outdated", _) => Some(format!(
            "Outdated: {} changed since, and the proposal clashes with the change, so nothing was written.",
            crate::work::INSTRUCTIONS
        )),
        _ => None,
    };
    if !settle_saying(&state.db, id, outcome, by, said).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's proposal {id} for {}", me.username, crate::work::INSTRUCTIONS);
    retell(state, id).await;
    if outcome == "outdated" {
        late::proposal_outdated(state, id, me).await;
        return Err(decided_already(&state.db, id).await);
    }
    // The agent is told, where it proposed it (it waits on nothing: never a turn of its own).
    let told = match (outcome, applied) {
        ("denied", _) => format!(
            "{} denied your proposal for the workspace's {file} (request {id}): nothing was written.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
        (_, Some(Applied::Merged)) => format!(
            "{} approved your proposal for the workspace's {file} (request {id}): it was merged with the changes made \
             since, and is in your container now.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
        _ => format!(
            "{} approved your proposal for the workspace's {file} (request {id}): it is written, and in your container \
             now.",
            me.display_name,
            file = crate::work::INSTRUCTIONS
        ),
    };
    late::note(state, id, me, &told).await;
    if outcome == "allowed"
        && let (Some(channel), Some(agent)) =
            (crate::chat::channel_by_id(&state.db, channel_id).await?, crate::auth::user_by_id(&state.db, agent_id).await?)
    {
        // (Polybius's word, as a notice of its own, not the agent's.)
        let body = match applied {
            Some(Applied::Merged) => words("{file} updated, approved by {name} and merged with the changes made since.")
                .with("file", crate::work::INSTRUCTIONS)
                .with("name", &me.display_name),
            _ => words("{file} updated, approved by {name}.")
                .with("file", crate::work::INSTRUCTIONS)
                .with("name", &me.display_name),
        };
        crate::ended::notice(state, &channel, &agent, thread_root, &body.into()).await;
    }
    if outcome == "allowed" {
        // Each session under way is told: its container shows the new text already (written in place). (Whether
        // there was no file before: no session under way shows one then.)
        let new = applied == Some(Applied::Made);
        let reached = crate::work::tell_every_session(&crate::instructions::changed(&me.display_name, new)).await;
        tracing::info!("{reached} session(s) of the agent told that {} changed", crate::work::INSTRUCTIONS);
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// A head (`me`, checked already) decides a proposal for the agents' conduct, whenever. Approved, it becomes the text
/// given (merged with what changed since, or outdated if the two clash: see `conduct::apply`), and the agent is told;
/// denied, nothing changes.
async fn decide_conduct(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    let _one = PROPOSALS.lock().await;
    let (base, content, state_now, channel_id, thread_root, agent_id) = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT p.base, p.content, r.state, m.channel_id, m.thread_root, m.author_id
                 FROM agent_requests r JOIN instructions_proposals p ON p.request_id = r.request_id
                 JOIN messages m ON m.id = r.message_id WHERE r.message_id = ?1",
                [id],
            )
            .await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        let base: Option<String> = row.get(0)?;
        let content: String = row.get(1)?;
        (base, content, row.get::<String>(2)?, row.get::<Id>(3)?, row.get::<Option<Id>>(4)?, row.get::<Id>(5)?)
    };
    if state_now != "pending" {
        return Err(decided_already(&state.db, id).await);
    }
    let applied = if allow { crate::conduct::apply(&state.db, base.as_deref(), &content).await? } else { None };
    let outcome = match (allow, applied) {
        (false, _) => "denied",
        (true, Some(_)) => "allowed",
        (true, None) => "outdated",
    };
    let by = (outcome != "outdated").then_some(me);
    let said = match (outcome, applied) {
        (_, Some(true)) => Some(format!(
            "Approved by {}. The agents' conduct had changed since it was proposed: the proposal was merged into it.",
            me.display_name
        )),
        ("outdated", _) => Some(
            "Outdated: the agents' conduct changed since, and the proposal clashes with the change, so nothing changed."
                .to_owned(),
        ),
        _ => None,
    };
    if !settle_saying(&state.db, id, outcome, by, said).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's proposal {id} for the agents' conduct", me.username);
    retell(state, id).await;
    let told = match outcome {
        "denied" => {
            format!("{} denied your proposal for the agents' conduct (request {id}): nothing changed.", me.display_name)
        }
        "outdated" => format!(
            "Your proposal for the agents' conduct (request {id}) no longer applies: the conduct changed since, and the two \
             clash. Nothing changed."
        ),
        _ => format!(
            "{} approved your proposal for the agents' conduct (request {id}): it is given from each agent's next session.",
            me.display_name
        ),
    };
    late::note(state, id, me, &told).await;
    if outcome == "allowed"
        && let (Some(channel), Some(agent)) =
            (crate::chat::channel_by_id(&state.db, channel_id).await?, crate::auth::user_by_id(&state.db, agent_id).await?)
    {
        let body = words("The agents' conduct changed, approved by {name}.").with("name", &me.display_name);
        crate::ended::notice(state, &channel, &agent, thread_root, &body.into()).await;
    }
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// The admin (`me`, checked already) decides commits held for their authorship (see `work::authorship`). Approved,
/// they come in as they would have (onto the main branch, or a branch of their own if they clash), unless their branch
/// changed since (then nothing comes in); denied, they stay on their branch, flagged. The card says which, and where
/// they went.
async fn decide_held_commits(state: &AppState, id: Id, me: &User, allow: bool) -> ApiResult<Json<PermissionRequest>> {
    use crate::work::authorship::{self, Approved};
    let _one = HELD_COMMITS.lock().await;
    let (summary, state_now) = {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT summary, state FROM agent_requests WHERE message_id = ?1 AND request_id = ?1", [id]).await?;
        let Some(row) = rows.next().await? else { return Err(ApiError::Internal) };
        (row.get::<String>(0)?, row.get::<String>(1)?)
    };
    let mut held: authorship::Held = serde_json::from_str(&summary).map_err(|_| ApiError::Internal)?;
    let branch = held.branch.clone();
    let outdated =
        || ApiError::Conflict(words("The branch {branch} changed since it was held: nothing came in.").with("branch", &branch));
    match state_now.as_str() {
        "pending" => {}
        "outdated" => return Err(outdated()),
        _ => return Err(decided_already(&state.db, id).await),
    }
    let (outcome, said) = if allow {
        match authorship::approve(state, &held).await {
            Ok(Approved::Landed(went)) => {
                let said = format!("Approved by {}. {went}", me.display_name);
                held.outcome = Some(went.english());
                ("allowed", said)
            }
            Ok(Approved::Outdated) => ("outdated", format!("Outdated: the branch {branch} changed since, so nothing came in.")),
            Err(problem) => {
                tracing::error!("The agent's held commits on {branch} could not come in: {problem}");
                return Err(ApiError::Conflict(
                    words("They could not come in: {problem}. Try again.").with("problem", problem),
                ));
            }
        }
    } else {
        authorship::deny(state, &held).await;
        let stay = if held.commits.len() + held.others == 1 { "it stays" } else { "they stay" };
        ("denied", format!("Denied by {}: {stay} on the branch {branch}, not brought in.", me.display_name))
    };
    if outcome == "allowed"
        && let Ok(kept) = serde_json::to_string(&held)
    {
        let conn = state.db.conn().await;
        conn.execute("UPDATE agent_requests SET summary = ?1 WHERE request_id = ?2", (kept.as_str(), id)).await?;
    }
    let by = (outcome != "outdated").then_some(me);
    if !settle_saying(&state.db, id, outcome, by, Some(said.clone())).await? {
        return Err(decided_already(&state.db, id).await);
    }
    tracing::info!("{} {outcome} the agent's held commits {id} (branch {branch})", me.username);
    retell(state, id).await;
    if outcome == "outdated" {
        return Err(outdated());
    }
    // The agent is told, where the work was asked (it waits on nothing: never a turn of its own).
    let leave = if outcome == "denied" {
        " Leave that branch (never merge it yourself): if its changes are still wanted, ask whoever asked for them."
    } else {
        ""
    };
    let told = format!(
        "A head decided your commits held for their authorship on {branch} in #{} (request {id}). {said}{leave}",
        held.channel_name
    );
    let at = held.place.unwrap_or((held.channel, None));
    crate::work::note_for(state, at, held.agent, held.author.unwrap_or(me.id), &told).await;
    let card = crate::chat::message_by_id(&state.db, id).await?;
    card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
}

/// `polybius mcp-approve SOCKET`, run by Claude Code in the container: the MCP server (over its standard input and
/// output) with one tool, `approve`, Claude Code's permission prompt tool. Each request goes to Polybius through
/// `SOCKET`, and what was decided comes back as Claude Code expects it: `{"behavior":"allow","updatedInput":…}` (the
/// input as Claude Code gave it) or `{"behavior":"deny","message":…}`. Each request is answered when it is decided, in
/// a thread of its own, so everything else is still answered meanwhile.
pub fn relay(socket: Option<&String>) -> mabe::Result<()> {
    let Some(socket) = socket.cloned() else { mabe::bail!("Usage: polybius mcp-approve SOCKET") };
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let say = |out: &Mutex<std::io::Stdout>, message: Value| {
        let mut out = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(out, "{message}").and_then(|()| out.flush());
    };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        // (A notification, `notifications/initialized` say, is answered by nothing.)
        let Some(id) = message.get("id").cloned() else { continue };
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "polybius", "version": env!("CARGO_PKG_VERSION") },
            }),
            "tools/list" => json!({ "tools": [{
                "name": "approve",
                "description": "Asks the team in the conversation whether the agent may use a tool.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tool_name": { "type": "string" },
                        "input": { "type": "object" },
                        "tool_use_id": { "type": "string" },
                    },
                    "required": ["tool_name", "input"],
                },
            }] }),
            "tools/call" => {
                let (out, socket, arguments) = (out.clone(), socket.clone(), message["params"]["arguments"].clone());
                std::thread::spawn(move || {
                    let decided = ask_through(&socket, &arguments);
                    let result = json!({ "content": [{ "type": "text", "text": decided.to_string() }] });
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

/// Asks Polybius through the socket about one tool use, and answers as Claude Code expects. Long texts in the input
/// are shortened for the asking; the input allowed is Claude Code's own, whole. A plan approved is carried out with
/// changes to files allowed (accept edits), as Claude Code itself offers it; anything else still asks.
fn ask_through(socket: &str, arguments: &Value) -> Value {
    let input = arguments.get("input").cloned().unwrap_or_else(|| json!({}));
    // A command is shown whole or not asked about: what is approved is what runs, never a longer one cut on its card.
    if let Some(command) = input["command"].as_str()
        && command.chars().count() > MAX_TEXT
    {
        return json!({
            "behavior": "deny",
            "message": "The command is too long to show the team whole: write it to a script file, then ask to run that.",
        });
    }
    let request = json!({ "tool_name": arguments["tool_name"], "input": shortened(&input) });
    let asked = (|| -> std::io::Result<Value> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        writeln!(stream, "{request}")?;
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(std::io::Error::other)
    })();
    match asked {
        Ok(answer) if answer["allow"] == true && arguments["tool_name"] == "ExitPlanMode" => json!({
            "behavior": "allow",
            "updatedInput": input,
            "updatedPermissions": [{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }],
        }),
        Ok(answer) if answer["allow"] == true => json!({ "behavior": "allow", "updatedInput": input }),
        Ok(answer) => json!({
            "behavior": "deny",
            "message": answer["message"].as_str().unwrap_or("It was not allowed."),
        }),
        Err(e) => {
            json!({ "behavior": "deny", "message": format!("Polybius could not ask the team ({e}), so it is not allowed.") })
        }
    }
}

/// A tool's input with every long text cut, to fit in a request.
fn shortened(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(cut(text, MAX_TEXT)),
        Value::Array(items) => Value::Array(items.iter().take(50).map(shortened).collect()),
        Value::Object(fields) => Value::Object(fields.iter().take(50).map(|(k, v)| (k.clone(), shortened(v))).collect()),
        other => other.clone(),
    }
}

/// Held by the tests that wait for an answer on a card: the requests waiting are known by their card's id, server-wide,
/// and two test workspaces number their messages alike.
#[cfg(test)]
pub(crate) static CARDS_IN_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code's arguments for what its permission mode would ask about (see `harness::claude_code`).
    fn arguments(desk: Option<&Desk>) -> Vec<String> {
        crate::harness::claude_code::approval_arguments(desk)
    }

    /// A workspace in `data` (made anew, or opened again: `fresh`) with Ada (a head and an admin), Bo (a member) and
    /// the agent Claude, all three in #general.
    async fn people(data: &std::path::Path, fresh: bool) -> (AppState, User, User, User, Channel) {
        if fresh {
            let _ = std::fs::remove_dir_all(data);
            std::fs::create_dir_all(data).unwrap();
        }
        let state = crate::open_workspace(crate::layout::Layout::within(data)).await.unwrap();
        if fresh {
            state
                .db
                .conn()
                .await
                .execute_batch(
                    "INSERT INTO users (username, display_name, role, is_agent, created_at)
                     VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0),
                            ('claude', 'Claude', 'agent', 1, 0);
                     INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                     INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0);
                     INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0), (1, 2, 0), (1, 3, 0);",
                )
                .await
                .unwrap();
        }
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        (state, users[0].clone(), users[1].clone(), users[2].clone(), channel)
    }

    /// How many requests there are.
    async fn requests_in(state: &AppState) -> i64 {
        let mut rows = state.db.conn().await.query("SELECT COUNT(*) FROM agent_requests", ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// What the agent was told of the request `id` decided late, if it was.
    fn told_of(id: Id) -> Option<late::ToldInTests> {
        late::told_in_tests().iter().find(|(_, _, said)| said.contains(&format!(" request {id} "))).cloned()
    }

    #[tokio::test]
    async fn a_request_decided_after_its_call_stopped_waiting_takes_effect_once() {
        let _cards = CARDS_IN_TESTS.lock().await;
        late::told_in_tests().clear();
        let data = std::env::temp_dir().join(format!("polybius-late-{}", std::process::id()));
        let (state, ada, bo, claude, channel) = people(&data, true).await;
        let place = Place { channel: channel.clone(), thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let asked = Mutex::new(Vec::new());
        let terminals = crate::terminal::Terminals::for_tests(false);
        let short = Duration::from_millis(100);
        let run = json!({ "command": "cargo test", "description": "Run the tests" });
        let deny_message = |decision: Decision| match decision {
            Decision::Allow => panic!("allowed"),
            Decision::Deny(message) => message,
        };

        // Nobody answers while the call waits: it is told the request stays open, and the card waits on.
        let said = deny_message(ask_within(&state, &place, &asked, "Bash", &run, short).await);
        assert!(said.starts_with("Nobody has answered yet. The request stays open"), "{said}");
        let id = *asked.lock().unwrap().last().unwrap();
        assert_eq!(recorded(&state.db, id).await.unwrap().unwrap().0, "pending");
        // More of them than may wait at once: those no call waits for any more do not count.
        for _ in 0..MAX_WAITING {
            let said = deny_message(ask_within(&state, &place, &asked, "Bash", &json!({ "command": "ls" }), short).await);
            assert!(said.contains("stays open"), "{said}");
        }
        // Approved later: it takes effect at once, a grant of exactly that request, and the agent is told where it asked.
        let card = decide_with(&state, &ada, id, true, &terminals).await.unwrap().0;
        assert_eq!((card.state.as_str(), card.decided_by.as_deref()), ("allowed", Some("Ada")));
        let (agent, at, said) = told_of(id).expect("the agent is told");
        assert_eq!((agent, at), (claude.id, (1, None)));
        assert!(
            said.starts_with(&format!("Ada approved your request {id} to run this command `cargo test`, after your call"))
                && said.contains("It is allowed once"),
            "{said}"
        );
        // Asked again there, exactly so (its keys in any order), it goes through at once, with no new card, once.
        let cards = requests_in(&state).await;
        let again = json!({ "description": "Run the tests", "command": "cargo test" });
        assert!(matches!(ask_within(&state, &place, &asked, "Bash", &again, short).await, Decision::Allow));
        assert_eq!(requests_in(&state).await, cards);
        let said = deny_message(ask_within(&state, &place, &asked, "Bash", &again, short).await);
        assert!(said.contains("stays open") && requests_in(&state).await == cards + 1, "{said}");
        // Not elsewhere, nor something else.
        let thread = Place { thread_root: Some(id), ..place.clone() };
        let later = *asked.lock().unwrap().last().unwrap();
        assert_eq!(decide_with(&state, &ada, later, true, &terminals).await.unwrap().0.state, "allowed");
        assert!(matches!(ask_within(&state, &thread, &asked, "Bash", &run, short).await, Decision::Deny(_)));
        let other = json!({ "command": "cargo test --release" });
        assert!(matches!(ask_within(&state, &place, &asked, "Bash", &other, short).await, Decision::Deny(_)));
        assert!(matches!(ask_within(&state, &place, &asked, "Bash", &run, short).await, Decision::Allow));

        // Denied later: told so, and nothing is granted.
        let denied = asked.lock().unwrap()[1];
        assert_eq!(decide_with(&state, &bo, denied, false, &terminals).await.unwrap().0.state, "denied");
        let (_, _, said) = told_of(denied).expect("the agent is told");
        assert!(said.starts_with(&format!("Bo denied your request {denied} to run this command `ls`.")), "{said}");
        assert!(matches!(
            ask_within(&state, &place, &asked, "Bash", &json!({ "command": "ls" }), short).await,
            Decision::Deny(_)
        ));
        // Decided while its call waits: answered there, and no notice.
        let quick = {
            let (state, place) = (state.clone(), place.clone());
            tokio::spawn(async move {
                let asked = Mutex::new(Vec::new());
                let decided =
                    ask_within(&state, &place, &asked, "Bash", &json!({ "command": "pwd" }), Duration::from_secs(30)).await;
                (decided, asked.lock().unwrap()[0])
            })
        };
        let waiting_id = loop {
            let found: Vec<Id> = waiting().keys().copied().collect();
            if let Some(id) = found.first() {
                break *id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(decide_with(&state, &ada, waiting_id, true, &terminals).await.unwrap().0.state, "allowed");
        let (decided, quick_id) = quick.await.unwrap();
        assert!(matches!(decided, Decision::Allow) && quick_id == waiting_id);
        assert!(told_of(waiting_id).is_none());

        // A card still waiting when the server restarts waits on, and is decided after it.
        let left = asked.lock().unwrap()[2];
        drop(state);
        let (state, ada, ..) = people(&data, false).await;
        assert_eq!(recorded(&state.db, left).await.unwrap().unwrap().0, "pending");
        assert_eq!(decide_with(&state, &ada, left, true, &terminals).await.unwrap().0.state, "allowed");
        assert!(told_of(left).is_some());
        let mut rows =
            state.db.conn().await.query("SELECT COUNT(*) FROM agent_grants WHERE request_id = ?1", [left]).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 1);
        drop(rows);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn long_commands_are_never_asked() {
        let long = "x".repeat(MAX_TEXT + 1);
        let answer = ask_through("/nonexistent", &json!({ "tool_name": "Bash", "input": { "command": long } }));
        assert_eq!(answer["behavior"], "deny");
        assert!(answer["message"].as_str().unwrap().contains("script file"));
    }

    #[test]
    fn requests_in_words() {
        let (action, summary) = describe("Bash", &json!({ "command": "cargo test", "description": "Run the tests" }));
        assert_eq!((action.as_str(), summary.as_str()), ("Run this command", "cargo test"));
        let (action, summary) = describe("Write", &json!({ "file_path": "/w/a.txt", "content": "x" }));
        assert_eq!((action.as_str(), summary.as_str()), ("Write this file", "/w/a.txt"));
        let (action, summary) = describe("mcp__x__y", &json!({ "a": 1 }));
        assert_eq!((action.as_str(), summary.as_str()), ("Use mcp__x__y", "{\"a\":1}"));
        let long = "x".repeat(MAX_TEXT + 10);
        assert_eq!(describe("Bash", &json!({ "command": long })).1.chars().count(), MAX_TEXT);
        assert_eq!(fence("a ```` b"), "`````");
        let short = shortened(&json!({ "content": "y".repeat(MAX_TEXT * 2), "n": 3 }));
        assert_eq!(short["content"].as_str().map(|s| s.chars().count()), Some(MAX_TEXT));
        assert_eq!(short["n"], 3);
        assert_eq!(lowercase_first("Run this command"), "run this command");
        assert_eq!(lowercase_first(""), "");
    }

    #[tokio::test]
    async fn only_a_head_decides_a_proposal_for_the_conduct() {
        let _cards = CARDS_IN_TESTS.lock().await;
        let data = std::env::temp_dir().join(format!("polybius-conduct-proposal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0), ('claude', 'Claude', 'agent', 1, 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0), (1, 2, 0), (1, 3, 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let place = Place { channel, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let given = || {
            let db = state.db.clone();
            async move { crate::conduct::text(&db).await.unwrap_or_default() }
        };
        let edit = |text: &str| {
            let db = state.db.clone();
            let form = polybius_protocol::EditConduct { mode: None, text: Some(text.to_owned()) };
            async move { crate::conduct::set(&db, &form).await.unwrap() }
        };
        let proposed = |base: String, content: &'static str| {
            let (state, place) = (state.clone(), place.clone());
            async move {
                let diff = crate::instructions::diff(&base, content);
                propose_conduct(&state, &place, &diff, Some(&base), content).await.unwrap()
            }
        };
        let decide_as = |who: &User, id: Id, allow: bool| {
            decide(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(Decide { allow }))
        };
        edit("One.\nTwo.\nThree.\nFour.\nFive.\n").await;

        // Neither a member (even the one who asked) nor the agent decides it; nothing changes meanwhile.
        let id = proposed(given().await, "One.\nTwo.\nThree.\nFour.\nFive.\nSix.\n").await;
        assert!(matches!(decide_as(&bo, id, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(decide_as(&claude, id, true).await, Err(ApiError::Forbidden(_))));
        assert_eq!(given().await, "One.\nTwo.\nThree.\nFour.\nFive.\n");
        // A head approves: it is the text given.
        let card = decide_as(&ada, id, true).await.unwrap().0;
        assert_eq!((card.state.as_str(), card.deciders.as_str(), card.tool.as_str()), ("allowed", "heads", "Agents' conduct"));
        assert_eq!(given().await, "One.\nTwo.\nThree.\nFour.\nFive.\nSix.\n");
        // Denied: nothing changes.
        let id = proposed(given().await, "Nothing.\n").await;
        assert_eq!(decide_as(&ada, id, false).await.unwrap().0.state, "denied");
        assert_eq!(given().await, "One.\nTwo.\nThree.\nFour.\nFive.\nSix.\n");
        // Changed since, far from it: merged. Changed since where it changes too: outdated, nothing changes.
        let base = given().await;
        let id = proposed(base.clone(), "One.\nTwo.\nThree.\nFour.\nFive.\nSix!\n").await;
        edit("Zero.\nOne.\nTwo.\nThree.\nFour.\nFive.\nSix.\n").await;
        assert_eq!(decide_as(&ada, id, true).await.unwrap().0.state, "allowed");
        assert_eq!(given().await, "Zero.\nOne.\nTwo.\nThree.\nFour.\nFive.\nSix!\n");
        let id = proposed(given().await, "Zero.\nOne.\nTwo.\nThree.\nFour.\nFive.\nSix?\n").await;
        edit("Zero.\nOne.\nTwo.\nThree.\nFour.\nFive.\nSix;\n").await;
        let _ = decide_as(&ada, id, true).await;
        assert_eq!(state_of_request(&state.db, id).await, "outdated");
        assert_eq!(given().await, "Zero.\nOne.\nTwo.\nThree.\nFour.\nFive.\nSix;\n");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_cards_waiting_for_someone_are_those_they_may_decide() {
        let _cards = CARDS_IN_TESTS.lock().await;
        let data = std::env::temp_dir().join(format!("polybius-waiting-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0), ('claude', 'Claude', 'agent', 1, 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 2, 0), (1, 3, 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let place = Place { channel, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let waiting_ids = |who: &User| {
            let (state, who) = (state.clone(), who.clone());
            async move { waiting_for(&state, &who).await.unwrap().iter().map(|m| m.id).collect::<Vec<Id>>() }
        };
        assert!(waiting_ids(&ada).await.is_empty());

        // Held commits, which only a head decides, in a channel the head is not in: waiting for the head alone.
        let held = hold_commits(&state, &place, "claude/authorship-1", "2 commits attributed to Ada", "commits").await.unwrap();
        let shown = waiting_ids(&ada).await;
        assert_eq!(shown.len(), 1, "{shown:?}");
        let card = crate::chat::message_by_id(&state.db, shown[0]).await.unwrap().unwrap();
        assert_eq!(card.permission.as_ref().map(|p| p.id), Some(held));
        assert_ne!(card.channel_id, 1, "the copy in the head's own conversation, which the head is in");
        assert!(waiting_ids(&bo).await.is_empty());
        assert!(waiting_ids(&claude).await.is_empty());

        // Decided, it waits no more.
        assert!(settle(&state.db, held, "denied", Some(&ada)).await.unwrap());
        assert!(waiting_ids(&ada).await.is_empty());
        let _ = std::fs::remove_dir_all(&data);
    }

    async fn state_of_request(db: &crate::db::Db, id: Id) -> String {
        recorded(db, id).await.unwrap().unwrap().0
    }

    #[tokio::test]
    async fn only_the_admin_decides_a_proposal() {
        let _cards = CARDS_IN_TESTS.lock().await;
        let data = std::env::temp_dir().join(format!("polybius-proposal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = crate::layout::Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let file = layout.instructions();
        std::fs::write(&file, "Be kind.\n").unwrap();
        let state = crate::open_workspace(layout).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0), ('claude', 'Claude', 'agent', 1, 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0), (1, 2, 0), (1, 3, 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let place = Place { channel, thread_root: None, asker: bo.clone(), agent: claude.clone() };
        let proposed = |base: &'static str, content: &'static str| {
            let (state, place) = (state.clone(), place.clone());
            async move {
                let diff = crate::instructions::diff(base, content);
                propose(&state, &place, &diff, Some(base), content).await.unwrap()
            }
        };
        let decide_as = |who: &User, id: Id, allow: bool| {
            decide(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(Decide { allow }))
        };
        let state_of = |id: Id| {
            let db = state.db.clone();
            async move { recorded(&db, id).await.unwrap().unwrap().0 }
        };
        let read = || std::fs::read_to_string(&file).unwrap();

        // Neither a member (even the one who asked) nor the agent decides it, whatever the approvals setting.
        let id = proposed("Be kind.\n", "Be kind.\nBe brief.\n").await;
        assert!(matches!(decide_as(&bo, id, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(decide_as(&claude, id, true).await, Err(ApiError::Forbidden(_))));
        assert_eq!((state_of(id).await.as_str(), read().as_str()), ("pending", "Be kind.\n"));
        // The admin's approval writes exactly what the card was made with, and keeps the version before.
        let card = decide_as(&ada, id, true).await.unwrap().0;
        assert_eq!(
            (card.state.as_str(), card.decided_by.as_deref(), card.deciders.as_str()),
            ("allowed", Some("Ada"), "heads")
        );
        assert_eq!(card.summary, "@@ -1 +1,2 @@\n Be kind.\n+Be brief.\n");
        assert_eq!(read(), "Be kind.\nBe brief.\n");
        let kept: Vec<_> = std::fs::read_dir(state.layout.instructions_history()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "Be kind.\n");
        assert!(matches!(decide_as(&ada, id, false).await, Err(ApiError::Conflict(_))));
        // The conversation heard the approval, and the agent is told where it proposed it, for whom it worked.
        let said = crate::chat::message_by_id(&state.db, id + 1).await.unwrap().unwrap();
        assert_eq!(said.body, "AGENTS.md updated, approved by Ada.");
        let told_of = |id: Id| {
            let state = state.clone();
            async move {
                let request = format!("(request {id})");
                crate::told::logged(&state, 3, None, None, 50).await.into_iter().find(|n| n.words.contains(&request)).unwrap()
            }
        };
        let told = told_of(id).await;
        assert_eq!((told.place, told.asker), ((1, None), bo.id));
        assert_eq!(
            told.words,
            format!(
                "Ada approved your proposal for the workspace's AGENTS.md (request {id}): it is written, and in your container now."
            )
        );
        // A proposal made on the version before, clashing with the change since, no longer applies: nothing is
        // written, and the agent is told where it proposed it.
        let stale = proposed("Be kind.\n", "Be loud.\n").await;
        assert!(matches!(decide_as(&ada, stale, true).await, Err(ApiError::Conflict(_))));
        assert_eq!((state_of(stale).await.as_str(), read().as_str()), ("outdated", "Be kind.\nBe brief.\n"));
        let told = late::told_in_tests().iter().find(|(_, _, said)| said.contains(&format!("(request {stale})"))).cloned();
        let (agent, place, said) = told.expect("the agent is told");
        assert_eq!((agent, place), (claude.id, (1, None)));
        assert!(said.starts_with("Ada approved your proposal for the workspace's AGENTS.md"), "{said}");
        // One made on the version before, apart from the change since, is merged into the file as it is now.
        let apart = proposed("Be kind.\n", "Hello.\nBe kind.\n").await;
        let card = decide_as(&ada, apart, true).await.unwrap().0;
        assert_eq!((card.state.as_str(), read().as_str()), ("allowed", "Hello.\nBe kind.\nBe brief.\n"));
        let body = crate::chat::message_by_id(&state.db, apart).await.unwrap().unwrap().body;
        assert!(
            body.ends_with("Approved by Ada. AGENTS.md had changed since it was proposed: the proposal was merged into it.")
        );
        // Denied, nothing changes.
        let denied = proposed("Hello.\nBe kind.\nBe brief.\n", "Be.\n").await;
        assert_eq!(decide_as(&ada, denied, false).await.unwrap().0.state, "denied");
        assert_eq!(read(), "Hello.\nBe kind.\nBe brief.\n");
        assert!(told_of(denied).await.words.starts_with("Ada denied your proposal"));
        assert!(told_of(apart).await.words.contains("it was merged with the changes made since"));
        // A proposal waits as long as it takes: decided more than a week later, it takes effect at once.
        let waiting = proposed("Hello.\nBe kind.\nBe brief.\n", "Be.\n").await;
        let aged = "UPDATE agent_requests SET created_at = created_at - ?1 WHERE request_id = ?2";
        state.db.conn().await.execute(aged, (8 * 24 * 3_600_000_i64, waiting)).await.unwrap();
        assert_eq!(state_of(waiting).await, "pending");
        assert_eq!(decide_as(&ada, waiting, true).await.unwrap().0.state, "allowed");
        assert_eq!(read(), "Be.\n");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn asked_or_refused() {
        assert_eq!(arguments(None), ["--permission-prompts", "none"]);
        assert_eq!(deciders_in_words("heads"), "the workspace's heads");
        assert_eq!(deciders_in_words("members"), "anyone in the conversation, or a head");
    }
}
