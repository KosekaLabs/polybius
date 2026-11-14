//! What the agent asks to be allowed to do as it works, approved in the conversation. Outside bypass, what Claude Code
//! would ask about as it works (a command its permission mode does not allow, carrying out its plan, one of the few
//! actions that are hard to undo) comes to Polybius instead of being refused: the request appears as a card where the
//! agent answers, and the people who may decide approve or deny it there. Who may decide is the admin's choice
//! (`agent_approvals`): the conversation's members (and the admin), or the admin only.
//!
//! The way in is Claude Code's permission prompt tool: an MCP server, which is this very program (`polybius
//! mcp-approve SOCKET`, bound read only into the container), relays each request over a socket the server opens for
//! that piece of work only, outside the agent's folder, and answers what was decided. The container can only ask:
//! decisions come from people signed in to Polybius (never the agent), one per request (the first wins), and a request
//! nobody answers within 30 minutes, or still waiting when the work ends, is denied. Claude Code then reads only the
//! server's own settings (none a project folder holds, where the agent could write rules allowing more), with what it
//! always asks about added (`ASK`); a plan approved lets it change files on its own (accept edits) as it carries it out.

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
use polybius_protocol::{Channel, ChannelKind, Choice, Decide, Event, Id, Message, PermissionRequest, User};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

/// Who approves what the agent asks, as people read it.
pub const APPROVALS: [(&str, &str); 2] = [("members", "Members"), ("admins", "The admin only")];

/// Who approves when nobody chose: the conversation's members (and the admin).
pub const DEFAULT_APPROVALS: &str = "members";

/// The permission prompt tool, as Claude Code names it: the `approve` tool of the MCP server `polybius`.
const TOOL: &str = "mcp__polybius__approve";

/// Where the container finds this program, and the socket of its piece of work.
const RELAY_IN_CONTAINER: &str = "/opt/polybius/polybius";
const SOCKET_IN_CONTAINER: &str = "/run/polybius/approve.sock";

/// How long a request waits for an answer before it is denied.
const EXPIRY: Duration = Duration::from_secs(30 * 60);

/// The most a request may hold, in bytes (the relay shortens long inputs, a whole file to write say, before it asks).
const MAX_REQUEST: u64 = 64 * 1024;

/// How many of a piece of work's requests may wait at once, and how many it may make in all: more are denied, so
/// nothing floods the conversation.
const MAX_WAITING: usize = 4;
const MAX_ASKED: usize = 40;

/// How long a text of a request's input stays when the relay passes it on, and how long a summary is.
const MAX_TEXT: usize = 4000;

/// What Claude Code always asks about outside bypass, whatever its mode lets through: what is hard to undo in the
/// copies (deleting folders, discarding work, rewriting history) or sends code away. (In auto mode, Claude Code's own
/// check lets through what a request plainly asks for: these still come to the team.)
const ASK: &[&str] = &[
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

/// How long a request waits. (A debug build takes `POLYBIUS_APPROVAL_SECONDS` instead, so a test need not wait half an
/// hour for a request to expire.)
fn expiry() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("POLYBIUS_APPROVAL_SECONDS").ok().and_then(|s| s.trim().parse().ok()) {
        return Duration::from_secs(seconds);
    }
    EXPIRY
}

/// Who approves, as people read it: the choices for the settings.
pub fn choices() -> Vec<Choice> {
    APPROVALS.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect()
}

/// Who approves the agent's requests, as an admin chose it in the settings (`agent_approvals`), or the default.
pub async fn approvals_in(db: &Db) -> &'static str {
    let chosen = crate::db::setting(db, "agent_approvals").await.ok().flatten().unwrap_or_default();
    APPROVALS.iter().map(|(id, _)| *id).find(|id| *id == chosen).unwrap_or(DEFAULT_APPROVALS)
}

/// Sets who approves the agent's requests (`members`, `admins`; empty: back to the default). Only Claude Code, which
/// works in the workspace, asks.
pub async fn choose(state: &AppState, typed: &str) -> ApiResult<()> {
    let agent = crate::agents::configured()
        .ok_or_else(|| ApiError::NotFound("There is no agent (POLYBIUS_AGENT is not set).".into()))?;
    let typed = typed.trim().to_lowercase();
    let chosen = match typed.as_str() {
        "" => Some(""),
        "members" | "member" => Some("members"),
        "admins" | "admin" | "admins-only" | "admin-only" => Some("admins"),
        _ => None,
    };
    let Some(chosen) = chosen.filter(|_| matches!(agent.backend, crate::agents::Backend::ClaudeCode { .. })) else {
        return Err(ApiError::BadRequest(
            "The agent's requests are approved by members or the admin only (and only Claude Code asks).".into(),
        ));
    };
    crate::db::set_setting(&state.db, "agent_approvals", (!chosen.is_empty()).then_some(chosen)).await
}

/// Who may approve, in words, for the command line and the instructions.
pub fn deciders_in_words(approvals: &str) -> &'static str {
    if approvals == "admins" { "the admin" } else { "anyone in the conversation, or the admin" }
}

/// What the agent is told about asking, when what it would ask about comes to the conversation (`approvals`: who
/// decides).
pub fn told(approvals: &str) -> String {
    format!(
        "What Claude Code would ask permission for is asked of the team in the conversation instead: a card shows what \
         you want to do, for {} to approve or deny, and your tool call waits for the answer (half an hour at most). Ask \
         only for what the request needs. When something is denied, do not try to do it another way: go on without it, \
         or stop, and say so in your answer.",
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
    program: PathBuf,
    listening: tokio::task::JoinHandle<()>,
    asked: Arc<Mutex<Vec<Id>>>,
}

impl Desk {
    /// Opens the socket for a piece of work in `place`.
    pub fn open(state: &AppState, place: Place) -> Result<Desk, String> {
        use std::os::unix::fs::PermissionsExt;
        // (Replaced since it started, by an update say, the program is not there any more until the server restarts.)
        let program = std::env::current_exe().ok().filter(|exe| exe.is_file());
        let Some(program) = program else { return Err("Polybius's own program is not where it started from".into()) };
        let dir = state.data.join(".agent-requests");
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_file(&dir);
            std::fs::create_dir(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
        let socket = dir.join(format!("work-{}.sock", now()));
        let _ = std::fs::remove_file(&socket);
        let listener =
            tokio::net::UnixListener::bind(&socket).map_err(|e| format!("could not open {}: {e}", socket.display()))?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("could not make {} private: {e}", socket.display()))?;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let listening = tokio::spawn({
            let (state, asked) = (state.clone(), asked.clone());
            async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    // SAFETY: geteuid has no preconditions and cannot fail.
                    let me = unsafe { libc::geteuid() };
                    if stream.peer_cred().map(|c| c.uid()).ok() != Some(me) {
                        continue;
                    }
                    let (state, place, asked) = (state.clone(), place.clone(), asked.clone());
                    tokio::spawn(async move { serve(&state, &place, &asked, stream).await });
                }
            }
        });
        Ok(Desk { socket, program, listening, asked })
    }

    /// Adds to the container's command what asking takes: this program, read only, and the socket, the way out, and
    /// the time an answer may take (the relay waits as long as a request does). Comes before the program in
    /// bubblewrap's arguments, after its environment is cleared.
    pub fn bind(&self, command: &mut tokio::process::Command) {
        command.arg("--ro-bind").arg(self.program.as_os_str()).arg(RELAY_IN_CONTAINER);
        command.arg("--bind").arg(self.socket.as_os_str()).arg(SOCKET_IN_CONTAINER);
        let wait = (expiry() + Duration::from_secs(60)).as_millis().to_string();
        command.arg("--setenv").arg("MCP_TOOL_TIMEOUT").arg(wait);
    }

    /// Closes the socket when the work ends: what still waits is denied, and its cards say it expired.
    pub async fn close(self, state: &AppState) {
        self.listening.abort();
        let _ = std::fs::remove_file(&self.socket);
        let asked = std::mem::take(&mut *self.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for id in asked {
            if settle(&state.db, id, "expired", None).await.unwrap_or(false) {
                retell(state, id).await;
            }
            if let Some(answer) = waiting().remove(&id) {
                let _ = answer.send(Decision::Deny("The work ended before anyone answered.".into()));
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

/// Claude Code's arguments for what its permission mode would ask about. With a desk: asked through Polybius (the
/// prompt tool and its server), with only the server's own settings (none a project folder holds, where the agent
/// could write rules allowing more) and what it always asks about. Without one (bypass, or no way to ask): refused.
pub fn arguments(desk: Option<&Desk>) -> Vec<String> {
    if desk.is_none() {
        return vec!["--permission-prompts".into(), "none".into()];
    }
    let server = json!({
        "mcpServers": { "polybius": { "type": "stdio", "command": RELAY_IN_CONTAINER, "args": ["mcp-approve", SOCKET_IN_CONTAINER] } }
    });
    let settings = json!({ "permissions": { "ask": ASK } });
    let arguments = [
        "--permission-prompts",
        "host",
        "--permission-prompt-tool",
        TOOL,
        "--mcp-config",
        &server.to_string(),
        "--setting-sources",
        "user",
        "--settings",
        &settings.to_string(),
    ];
    arguments.into_iter().map(str::to_owned).collect()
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

/// Asks the conversation about one action and waits for the answer (or the request's expiry).
async fn ask(state: &AppState, place: &Place, asked: &Mutex<Vec<Id>>, tool: &str, input: &Value) -> Decision {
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
    let id = match post(state, place, tool, &action, &summary, deciders).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!("The agent's request could not be posted: {e}");
            return Decision::Deny("The request could not be posted in the conversation, so it is not allowed.".into());
        }
    };
    let (answer, answered) = oneshot::channel();
    waiting().insert(id, answer);
    asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(id);
    // (Answered before it was listening: the answer is in the database.)
    if let Ok(Some((state_now, by))) = recorded(&state.db, id).await
        && state_now != "pending"
    {
        waiting().remove(&id);
        return decision_from(&state_now, by.as_deref());
    }
    match tokio::time::timeout(expiry(), answered).await {
        Ok(Ok(decision)) => decision,
        _ => {
            waiting().remove(&id);
            if settle(&state.db, id, "expired", None).await.unwrap_or(false) {
                retell(state, id).await;
                return Decision::Deny("Nobody answered in the conversation in time, so it is not allowed.".into());
            }
            // (Answered at the last moment.)
            match recorded(&state.db, id).await {
                Ok(Some((state_now, by))) => decision_from(&state_now, by.as_deref()),
                _ => Decision::Deny("The request was lost.".into()),
            }
        }
    }
}

/// The decision a request's recorded state stands for.
fn decision_from(state: &str, by: Option<&str>) -> Decision {
    match state {
        "allowed" => Decision::Allow,
        "denied" => Decision::Deny(denied_by(by.unwrap_or("Someone"))),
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

/// Posts a request's card where the agent answers (and, when only admins decide and none is in that conversation, in
/// each admin's direct conversation with the agent too), and tells everyone concerned. Answers the request's id (its
/// first card's).
async fn post(state: &AppState, place: &Place, tool: &str, action: &str, summary: &str, deciders: &str) -> ApiResult<Id> {
    let users = crate::auth::all_users(&state.db).await?;
    let channel = crate::chat::channel_by_id(&state.db, place.channel.id).await?.unwrap_or_else(|| place.channel.clone());
    let admins: Vec<&User> = users.iter().filter(|u| u.is_admin && !u.is_agent).collect();
    let admins_here: Vec<&User> = admins.iter().copied().filter(|a| channel.members.contains(&a.id)).collect();
    // (What the agent wants to do is its own text: no mention in it reaches anyone.)
    let short = cut(summary, 600).replace('@', "\u{FF20}");
    let shown = if short.is_empty() {
        String::new()
    } else {
        let fence = fence(&short);
        format!("\n{fence}\n{short}\n{fence}\n")
    };
    let wanted = lowercase_first(action);
    let body = if deciders == "admins" {
        let who = if admins_here.is_empty() {
            "The admin".to_owned()
        } else {
            admins_here.iter().map(|a| format!("@{}", a.username)).collect::<Vec<_>>().join(", ")
        };
        format!("{who}: may I {wanted}?{shown}\nOnly the admin can approve or deny it, in Polybius.")
    } else {
        format!(
            "@{}: may I {wanted}?{shown}\nApprove or deny it in Polybius: anyone in this conversation, or the admin, can.",
            place.asker.username
        )
    };
    let id = record(state, &channel, place.thread_root, &place.agent, &body, None, tool, action, summary, deciders).await?;
    // Only admins decide, and none can see the conversation: each is asked in their own conversation with the agent.
    if deciders == "admins" && admins_here.is_empty() {
        let from = match channel.kind {
            ChannelKind::Channel => format!("in #{}", channel.name),
            ChannelKind::Direct => "in a direct conversation".to_owned(),
        };
        let body = format!(
            "{} asked me something {from}, and I need the admin's approval to {wanted}.{shown}\nApprove or deny it here.",
            place.asker.display_name
        );
        for admin in admins {
            let direct = {
                let _gate = state.writes.lock().await;
                crate::chat::direct_between(state, admin.id, place.agent.id).await
            };
            match direct {
                Ok((direct, _)) => {
                    let copy = record(state, &direct, None, &place.agent, &body, Some(id), tool, action, summary, deciders);
                    if let Err(e) = copy.await {
                        tracing::error!("Could not ask admin {} about the agent's request: {e}", admin.id);
                    }
                }
                Err(e) => tracing::error!("Could not open admin {}'s conversation with the agent: {e}", admin.id),
            }
        }
    }
    Ok(id)
}

/// Writes one card of a request (`of`: the request it is a copy of) in `channel`, in the thread `thread_root` if it is
/// still there, and tells the conversation's members (with notifications). Answers the card's id.
#[allow(clippy::too_many_arguments)]
async fn record(
    state: &AppState,
    channel: &Channel,
    thread_root: Option<Id>,
    agent: &User,
    body: &str,
    of: Option<Id>,
    tool: &str,
    action: &str,
    summary: &str,
    deciders: &str,
) -> ApiResult<Id> {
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
        conn.execute(
            "INSERT INTO messages (channel_id, author_id, thread_root, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            (channel.id, agent.id, thread_root, body.as_str(), created),
        )
        .await?;
        let message_id = conn.last_insert_rowid();
        let request_id = of.unwrap_or(message_id);
        conn.execute(
            "INSERT INTO agent_requests (message_id, request_id, tool, action, summary, deciders, state, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)",
            (message_id, request_id, tool, action, summary, deciders, created),
        )
        .await?;
        (message_id, thread_root)
    };
    let message = crate::chat::message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    let root = match thread_root {
        Some(root) => crate::chat::message_by_id(&state.db, root).await?,
        None => None,
    };
    state.live.send(crate::chat::audience(channel), Event::MessagePosted { message: message.clone(), root });
    crate::push::notify(state, channel, &message, agent);
    Ok(message_id)
}

/// Records a request's outcome (`allowed`, `denied`, `expired`), by `by` if someone decided, unless it has one already,
/// and says it at the end of each of its cards' texts (what transcripts and notifications read). Answers whether this
/// was it: the first decision wins.
async fn settle(db: &Db, id: Id, outcome: &str, by: Option<&User>) -> ApiResult<bool> {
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
    let said = match outcome {
        "allowed" => format!("\n\nApproved by {name}."),
        "denied" => format!("\n\nDenied by {name}."),
        _ => "\n\nExpired: nobody answered in time.".to_owned(),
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
                "SELECT r.message_id, r.request_id, r.tool, r.action, r.summary, r.deciders, r.state, u.display_name
                 FROM agent_requests r LEFT JOIN users u ON u.id = r.decided_by WHERE r.message_id IN ({placeholders})"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let message_id: Id = row.get(0)?;
        let request = PermissionRequest {
            id: row.get(1)?,
            tool: row.get(2)?,
            action: row.get(3)?,
            summary: row.get(4)?,
            deciders: row.get(5)?,
            state: row.get(6)?,
            decided_by: row.get(7)?,
        };
        if let Some(message) = messages.iter_mut().find(|m| m.id == message_id) {
            message.permission = Some(request);
        }
    }
    Ok(())
}

/// Requests left waiting when the server stopped are expired: nothing is waiting for their answer any more.
pub async fn expire_left(db: &Db) {
    let expired = db
        .conn()
        .await
        .execute("UPDATE agent_requests SET state = 'expired', decided_at = ?1 WHERE state = 'pending'", [now()])
        .await;
    if let Err(e) = expired {
        tracing::error!("Could not expire the agent's earlier requests: {e}");
    }
}

/// `POST /api/agent/requests/{id}`: someone who may decide approves or denies what the agent asked. In members mode,
/// the conversation's members (in a direct conversation, its person) and any admin may; in admins mode, only admins.
pub async fn decide(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<Decide>,
) -> ApiResult<Json<PermissionRequest>> {
    to_completion(async move {
        let not_found = || ApiError::NotFound("This request does not exist.".into());
        let (channel_id, deciders) = {
            let conn = state.db.conn().await;
            let mut rows = conn
                .query(
                    "SELECT m.channel_id, r.deciders FROM agent_requests r JOIN messages m ON m.id = r.message_id
                     WHERE r.message_id = ?1 AND r.request_id = ?1",
                    [id],
                )
                .await?;
            let Some(row) = rows.next().await? else { return Err(not_found()) };
            (row.get::<Id>(0)?, row.get::<String>(1)?)
        };
        let member = crate::chat::channel_by_id(&state.db, channel_id).await?.is_some_and(|c| c.members.contains(&me.id));
        if me.is_agent {
            return Err(ApiError::Forbidden("An agent never decides what an agent may do.".into()));
        }
        if !member && !me.is_admin {
            return Err(not_found());
        }
        if deciders == "admins" && !me.is_admin {
            return Err(ApiError::Forbidden("Only the admin can approve or deny this.".into()));
        }
        let outcome = if form.allow { "allowed" } else { "denied" };
        if !settle(&state.db, id, outcome, Some(&me)).await? {
            let said = match recorded(&state.db, id).await? {
                Some((state, Some(by))) if state == "allowed" => format!("{by} approved it already."),
                Some((state, Some(by))) if state == "denied" => format!("{by} denied it already."),
                _ => "It expired: nothing waits for an answer any more.".to_owned(),
            };
            return Err(ApiError::Conflict(said));
        }
        tracing::info!("{} {outcome} the agent's request {id}", me.username);
        if let Some(answer) = waiting().remove(&id) {
            let decision = if form.allow { Decision::Allow } else { Decision::Deny(denied_by(&me.display_name)) };
            let _ = answer.send(decision);
        }
        retell(&state, id).await;
        let card = crate::chat::message_by_id(&state.db, id).await?;
        card.and_then(|m| m.permission).map(Json).ok_or(ApiError::Internal)
    })
    .await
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn asked_or_refused() {
        assert_eq!(arguments(None), ["--permission-prompts", "none"]);
        assert_eq!(deciders_in_words("admins"), "the admin");
        assert_eq!(deciders_in_words("members"), "anyone in the conversation, or the admin");
    }
}
