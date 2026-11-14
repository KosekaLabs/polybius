//! The agent's own tools in the workspace: who is in it (`parties`), its channels (`channels`), and reading and posting
//! in its conversations when it wants (`read`, `post`), to pass a message on ("tell Sam I liked the demo") or to tell
//! someone what needs them. Everyone in the workspace, person or agent, is a party, and each has a role: the admin
//! (exactly one), an agent, or a member.
//!
//! They reach Claude Code as an MCP server, which is this very program (`polybius mcp-workspace SOCKET`, bound read
//! only into the container), beside the approvals relay: each call goes over a socket the server opens for that piece
//! of work only, outside the agent's folder, and is answered there. They are there in every permission mode. What a
//! call may do is checked here, never taken from the container: the socket stands for its piece of work, and so for
//! who asked it (the admin, for a scheduled look).
//!
//! - A direct message may go to any party. A channel message goes only to a channel the asker is in (the agent joins
//!   it, as a mention would have it). At most 10 posts a minute in a piece of work, none empty, each recorded with who
//!   asked.
//! - The agent reads only where it is a party (its own direct conversations, the channels it is in), and only what the
//!   asker can see too (a member, the other party of that direct conversation, or the admin): what it reads goes back
//!   to them.

use std::{
    collections::VecDeque,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use polybius_protocol::{AttachmentKind, Channel, Id, Message, NewMessage, User};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::{AppState, auth::role, db::now};

/// The tools' MCP server, as Claude Code names it: its tools are `mcp__polybius-workspace__parties` and so on.
/// (Claude Code keeps the name `workspace` for one of its own, and leaves out a server called that.)
const SERVER: &str = "polybius-workspace";

/// Where the container finds the socket of its piece of work.
const SOCKET_IN_CONTAINER: &str = "/run/polybius/workspace.sock";

/// The most a call may hold, in bytes (a message is at most 16,000 characters).
const MAX_CALL: u64 = 128 * 1024;

/// How many posts a piece of work may make in a minute.
const MAX_POSTS: usize = 10;
const POSTS_WINDOW: Duration = Duration::from_secs(60);

/// How many messages `read` gives when not told, and at most.
const READ_DEFAULT: i64 = 50;
const READ_MAX: i64 = 200;

/// Whom a piece of work is for: who asked it (with whose rights it works), and the agent.
#[derive(Clone)]
pub struct Caller {
    pub asker: User,
    pub agent: User,
}

/// The tools of one piece of work: the socket the container calls through (the server's own, in a private folder
/// outside the agent's), and what its calls share.
pub struct Tools {
    socket: PathBuf,
    program: PathBuf,
    listening: tokio::task::JoinHandle<()>,
}

/// What the calls of a piece of work share: when its latest posts were made, for the limit.
#[derive(Default)]
pub struct Calls {
    posted: Mutex<VecDeque<Instant>>,
}

impl Tools {
    /// Opens the socket for a piece of work for `caller`.
    pub fn open(state: &AppState, caller: Caller) -> Result<Tools, String> {
        let program = crate::approvals::own_program()?;
        let (listener, socket) = crate::approvals::listen(state, "tools")?;
        let calls = Arc::new(Calls::default());
        let listening = tokio::spawn({
            let state = state.clone();
            async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    if !crate::approvals::ours(&stream) {
                        continue;
                    }
                    let (state, caller, calls) = (state.clone(), caller.clone(), calls.clone());
                    tokio::spawn(async move { serve(&state, &caller, &calls, stream).await });
                }
            }
        });
        Ok(Tools { socket, program, listening })
    }

    /// This program, which the container runs as the tools' server.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Adds the socket to the container's command (besides this program, bound read only at
    /// `approvals::RELAY_IN_CONTAINER`). Comes before the program in bubblewrap's arguments.
    pub fn bind(&self, command: &mut tokio::process::Command) {
        command.arg("--bind").arg(self.socket.as_os_str()).arg(SOCKET_IN_CONTAINER);
    }
}

impl Drop for Tools {
    /// (However the work ends, nothing listens on its socket afterwards.)
    fn drop(&mut self) {
        self.listening.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// The tools' MCP server, as Claude Code's `--mcp-config` names it and runs it.
pub fn server() -> (&'static str, Value) {
    let command = crate::approvals::RELAY_IN_CONTAINER;
    (SERVER, json!({ "type": "stdio", "command": command, "args": ["mcp-workspace", SOCKET_IN_CONTAINER] }))
}

/// The rule that lets Claude Code use the tools without asking, in every permission mode.
pub fn allowed() -> String {
    format!("mcp__{SERVER}")
}

/// What the agent is told about the tools (`asker`: who asked the work).
pub fn told(asker: &User) -> String {
    let asker = &asker.display_name;
    format!(
        "Your workspace tools (`mcp__{SERVER}__…`) let you see and reach the people here. Everyone in the workspace, \
         person or agent, is a party, with a role: the admin (one), an agent, or a member. `parties` and `channels` say \
         who is where, and which repositories you may change for whom; `read` reads your direct conversation with a \
         party, or a channel you are in, when {asker} can see it too; `post` writes as you, to a party (in your direct \
         conversation with them, opened if needed) or in a channel {asker} is in. Use them when asked (\"tell Sam I \
         liked the demo\": post it to Sam, saying it is from {asker}), and on your own when something needs a person (a \
         finished job, a problem). Use them sparingly, and never to reach what {asker} may not see or change. Whoever \
         answers there is answered in that conversation, not here. Your answer here is posted for you: never post it."
    )
}

/// One call from the container: read (within the size cap), done, answered.
async fn serve(state: &AppState, caller: &Caller, calls: &Calls, stream: tokio::net::UnixStream) {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let read = BufReader::new(reader.take(MAX_CALL + 1)).read_line(&mut line).await;
    let request = match read {
        Ok(n) if n as u64 <= MAX_CALL => serde_json::from_str::<Value>(&line).ok(),
        _ => None,
    };
    let answer = match request {
        Some(request) => {
            let tool = request["tool"].as_str().unwrap_or_default();
            call(state, caller, calls, tool, &request["arguments"]).await
        }
        None => Err("The call was too large or could not be read.".to_owned()),
    };
    let answer = match answer {
        Ok(result) => json!({ "ok": true, "text": result.to_string() }),
        Err(problem) => json!({ "ok": false, "text": problem }),
    };
    let _ = writer.write_all(format!("{answer}\n").as_bytes()).await;
}

/// Does what a tool is called for, for `caller`: what it answers, or why it cannot.
pub async fn call(state: &AppState, caller: &Caller, calls: &Calls, tool: &str, arguments: &Value) -> Result<Value, String> {
    match tool {
        "parties" => parties(state).await,
        "channels" => channels(state).await,
        "read" => read(state, caller, arguments).await,
        "post" => post(state, caller, calls, arguments).await,
        _ => Err(format!("There is no tool called {tool}.")),
    }
}

/// A database problem, as a tool says it.
fn failed(e: crate::error::ApiError) -> String {
    format!("Polybius could not do it ({e}).")
}

/// A party as the tools show it.
fn party(user: &User) -> Value {
    json!({ "name": user.display_name, "username": user.username, "role": role(user) })
}

/// Whether a channel has a repository the agent works in.
fn has_repository(state: &AppState, channel: &Channel) -> bool {
    state.git.path_of(channel.id).is_dir()
}

/// Every party, with the channels each is in, and whether the agent may change each one's repository when they ask
/// (Polybius's own rule: they are in it, or they are the admin, whose requests reach every channel).
async fn parties(state: &AppState) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let listed: Vec<Value> = users
        .iter()
        .map(|user| {
            let theirs: Vec<Value> = channels
                .iter()
                .filter(|c| c.members.contains(&user.id))
                .map(|c| json!({ "channel": format!("#{}", c.name), "may_change": !user.is_agent && has_repository(state, c) }))
                .collect();
            let mut shown = party(user);
            shown["channels"] = Value::Array(theirs);
            if role(user) == "admin" {
                shown["may_change_every_channel"] = Value::Bool(true);
            }
            shown
        })
        .collect();
    Ok(json!({ "parties": listed }))
}

/// Every channel, with its members.
async fn channels(state: &AppState) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let listed: Vec<Value> = channels
        .iter()
        .map(|c| {
            let members: Vec<Value> = users.iter().filter(|u| c.members.contains(&u.id)).map(party).collect();
            json!({
                "id": c.id,
                "name": format!("#{}", c.name),
                "topic": c.topic,
                "repository": has_repository(state, c),
                "members": members,
            })
        })
        .collect();
    Ok(json!({ "channels": listed }))
}

/// Where a tool reads or posts: a party (`@username`), for the agent's direct conversation with them, or a channel
/// (`#name`, or `#id` when no channel is called that).
enum Target {
    Party(User),
    Channel(Channel),
}

/// The party or channel a tool is given.
async fn target(state: &AppState, given: &str) -> Result<Target, String> {
    let given = given.trim();
    if let Some(username) = given.strip_prefix('@') {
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
    let name = name.trim();
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let mut called: Vec<Channel> = channels.iter().filter(|c| c.name == name).cloned().collect();
    if called.is_empty() {
        called = channels.iter().filter(|c| c.name.to_lowercase() == name.to_lowercase()).cloned().collect();
    }
    match called.len() {
        1 => Ok(Target::Channel(called.remove(0))),
        0 => name
            .parse::<Id>()
            .ok()
            .and_then(|id| channels.into_iter().find(|c| c.id == id))
            .map(Target::Channel)
            .ok_or_else(|| format!("There is no channel #{name}: `channels` lists them.")),
        _ => Err(format!("Several channels are called #{name}: name one by its id (#ID), from `channels`.")),
    }
}

/// A message id a tool is given, if any.
fn id_in(arguments: &Value, key: &str) -> Result<Option<Id>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_i64().map(Some).ok_or_else(|| format!("`{key}` is a message id.")),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => s.trim().parse().map(Some).map_err(|_| format!("`{key}` is a message id.")),
        _ => Err(format!("`{key}` is a message id.")),
    }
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

/// `post`: a message from the agent, to a party or in a channel, recorded with who asked. Answers its id.
async fn post(state: &AppState, caller: &Caller, calls: &Calls, arguments: &Value) -> Result<Value, String> {
    let (asker, agent) = (&caller.asker, &caller.agent);
    let text = arguments["text"].as_str().unwrap_or_default().trim();
    if text.is_empty() {
        return Err("A message cannot be empty.".into());
    }
    let to = arguments["to"].as_str().unwrap_or_default();
    let thread = id_in(arguments, "thread")?;
    let place = target(state, to).await?;
    match &place {
        Target::Party(party) if party.id == agent.id => return Err("That is you: post to someone else.".into()),
        Target::Channel(channel) if !channel.members.contains(&asker.id) => {
            return Err(format!(
                "{} is not in #{}, so you cannot post there for them: ask someone who is in it.",
                asker.display_name, channel.name
            ));
        }
        _ => {}
    }
    // A post is counted before it is made, so calls side by side never pass the limit together; one that fails is not.
    let counted = {
        let mut posted = calls.posted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        while posted.front().is_some_and(|at| now.duration_since(*at) >= POSTS_WINDOW) {
            posted.pop_front();
        }
        if posted.len() >= MAX_POSTS {
            return Err(format!("You posted {MAX_POSTS} messages in the last minute: wait before posting again."));
        }
        posted.push_back(now);
        now
    };
    let uncount = || {
        let mut posted = calls.posted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = posted.iter().position(|at| *at == counted) {
            posted.remove(at);
        }
    };
    let made = async {
        // The direct conversation is opened the first time; the agent joins a channel it is not in.
        let (channel, said) = match place {
            Target::Party(party) => {
                let _gate = state.writes.lock().await;
                let direct = crate::chat::direct_between(state, agent.id, party.id).await.map_err(failed)?.0;
                (direct, format!("@{}", party.username))
            }
            Target::Channel(channel) => {
                let said = format!("#{}", channel.name);
                (crate::chat::add_member(state, channel, agent.id).await.map_err(failed)?, said)
            }
        };
        let thread_root = thread_in(state, &channel, thread).await?;
        let form = NewMessage { body: text.to_owned(), thread_root, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(state, channel.id, agent, form, None)
            .await
            .map_err(|e| format!("It could not be posted: {e}"))?;
        Ok::<_, String>((posted, channel, said, thread_root))
    };
    let (posted, channel, said, thread_root) = made.await.inspect_err(|_| uncount())?;
    let recorded = state
        .db
        .conn()
        .await
        .execute(
            "INSERT INTO agent_posts (message_id, channel_id, asked_by, created_at) VALUES (?1, ?2, ?3, ?4)",
            (posted.id, channel.id, asker.id, now()),
        )
        .await;
    if let Err(e) = recorded {
        tracing::error!("The agent's post {} could not be recorded: {e}", posted.id);
    }
    tracing::info!("The agent posted message {} to {said}, for {}", posted.id, asker.username);
    Ok(json!({ "id": posted.id, "to": said, "thread": thread_root }))
}

/// `read`: a page of a conversation the agent is in and the asker can see too, oldest first.
async fn read(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let (asker, agent) = (&caller.asker, &caller.agent);
    let from = arguments["from"].as_str().unwrap_or_default();
    let thread = id_in(arguments, "thread")?;
    let before = id_in(arguments, "before")?.unwrap_or(Id::MAX);
    let limit = arguments["limit"].as_i64().unwrap_or(READ_DEFAULT).clamp(1, READ_MAX);
    let (channel, said) = match target(state, from).await? {
        Target::Party(party) => {
            if party.id == agent.id {
                return Err("That is you: read someone's conversation with you.".into());
            }
            if party.id != asker.id && !asker.is_admin {
                return Err(format!(
                    "Only {} and the admin see your conversation with them, and {} asked this work: you cannot read it \
                     for them.",
                    party.display_name, asker.display_name
                ));
            }
            let said = format!("@{}", party.username);
            match crate::chat::direct_of(&state.db, agent.id, party.id).await.map_err(failed)? {
                Some(direct) => (direct, said),
                None => return Ok(json!({ "from": said, "messages": [], "older": false })),
            }
        }
        Target::Channel(channel) => {
            if !channel.members.contains(&agent.id) {
                return Err(format!("You are not in #{}: you read only the channels you are in.", channel.name));
            }
            if !channel.members.contains(&asker.id) && !asker.is_admin {
                return Err(format!(
                    "{} is not in #{}, and asked this work: you cannot read it for them.",
                    asker.display_name, channel.name
                ));
            }
            let said = format!("#{}", channel.name);
            (channel, said)
        }
    };
    let thread_root = thread_in(state, &channel, thread).await?;
    // (One more than asked says whether there are older ones.)
    let mut messages =
        crate::chat::messages_before(&state.db, channel.id, thread_root, before, limit + 1).await.map_err(failed)?;
    let older = messages.len() as i64 > limit;
    if older {
        messages.remove(0);
    }
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let shown: Vec<Value> = messages.iter().map(|m| message(m, &users)).collect();
    Ok(json!({ "from": said, "thread": thread_root, "messages": shown, "older": older }))
}

/// A message as `read` shows it: who wrote it (with their role), when, what it says, and what it carries, by name.
fn message(m: &Message, users: &[User]) -> Value {
    let author = users.iter().find(|u| u.id == m.author_id);
    let attachments: Vec<String> = m
        .attachments
        .iter()
        .map(|a| match (&a.kind, &a.transcript) {
            (AttachmentKind::Voice, Some(t)) if !t.is_empty() => format!("voice message: {t}"),
            (AttachmentKind::Voice, _) => "voice message, no transcript".to_owned(),
            _ => a.name.clone(),
        })
        .collect();
    let time = crate::db::utc(m.created_at);
    let mut shown = json!({
        "id": m.id,
        "author": author.map_or("Someone", |u| u.display_name.as_str()),
        "username": author.map(|u| u.username.as_str()),
        "role": author.map(role),
        "time": format!("{} UTC", &time[..16]),
        "text": m.body,
    });
    if !attachments.is_empty() {
        shown["attachments"] = json!(attachments);
    }
    if m.reply_count > 0 && m.thread_root.is_none() {
        shown["replies"] = json!(m.reply_count);
    }
    if m.edited_at.is_some() {
        shown["edited"] = Value::Bool(true);
    }
    shown
}

/// The tools as the MCP server lists them.
fn listing() -> Value {
    let place = "`@username` for your direct conversation with that party, or `#channel` (its name, or `#ID` when two \
                 share a name)";
    json!({ "tools": [
        {
            "name": "parties",
            "description": "Everyone in the workspace, people and agents: each is a party, with a role (admin: exactly one; \
                agent; member), the channels they are in, and for each whether you may change its repository when they \
                ask (they are in it; the admin may have any channel changed).",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "channels",
            "description": "Every channel of the workspace: its id, name, topic, whether it has a repository, and its \
                members with their roles.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "read",
            "description": "Reads a conversation you are in, oldest first: your direct conversation with a party, or a \
                channel you are in, or a thread in either. Only what the person you work for can see too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": format!("Where to read: {place}.") },
                    "thread": { "type": "integer", "description": "A thread's first message id, to read that thread." },
                    "limit": { "type": "integer", "description": "How many messages, 50 if not given, at most 200." },
                    "before": { "type": "integer", "description": "Only messages older than this message id, to page back." },
                },
                "required": ["from"],
            },
        },
        {
            "name": "post",
            "description": "Posts a message as you, to a party (in your direct conversation with them, opened if needed) \
                or in a channel the person you work for is in, in a thread if given. When you pass a message on, say \
                whom it is from. At most 10 a minute. Answers the message's id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": format!("Where to post: {place}.") },
                    "text": { "type": "string", "description": "The message, in Markdown." },
                    "thread": { "type": "integer", "description": "A thread's first message id, to answer in that thread." },
                },
                "required": ["to", "text"],
            },
        },
    ] })
}

/// `polybius mcp-workspace SOCKET`, run by Claude Code in the container: the MCP server (over its standard input and
/// output) of the workspace tools. Each call goes to Polybius through `SOCKET`, in a thread of its own, and its answer
/// comes back as the tool's result.
pub fn relay(socket: Option<&String>) -> mabe::Result<()> {
    let Some(socket) = socket.cloned() else { mabe::bail!("Usage: polybius mcp-workspace SOCKET") };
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
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            }),
            "tools/list" => listing(),
            "tools/call" => {
                let (out, socket, params) = (out.clone(), socket.clone(), message["params"].clone());
                std::thread::spawn(move || {
                    let (ok, text) = call_through(&socket, &params);
                    let result = json!({ "content": [{ "type": "text", "text": text }], "isError": !ok });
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

/// Calls a tool through the socket: whether it went, and what it answered.
fn call_through(socket: &str, params: &Value) -> (bool, String) {
    let request = json!({ "tool": params["name"], "arguments": params["arguments"] });
    let answered = (|| -> std::io::Result<Value> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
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
mod tests {
    use super::*;

    /// A workspace of its own: Ada (the admin), Bo and Cy (members), and the agent; #general (Ada, Bo, the agent),
    /// #design (Cy alone) and #team (Bo, Cy, the agent); a direct conversation between Bo and Cy.
    async fn workspace(name: &str) -> (AppState, PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-tools-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(data.clone()).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 1, 0, 0), ('bo', 'Bo', '!', 0, 0, 0), ('cy', 'Cy', '!', 0, 0, 0),
                        ('claude', 'Claude', '!', 0, 1, 0);
                 INSERT INTO channels (kind, name, created_by, created_at)
                 VALUES ('channel', 'general', 1, 0), ('channel', 'design', 3, 0), ('channel', 'team', 2, 0),
                        ('direct', '', 2, 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES (1, 1, 0), (1, 2, 0), (1, 4, 0), (2, 3, 0), (3, 2, 0), (3, 3, 0), (3, 4, 0), (4, 2, 0), (4, 3, 0);
                 INSERT INTO messages (channel_id, author_id, thread_root, body, created_at)
                 VALUES (3, 2, NULL, 'Lunch?', 0), (3, 3, 1, 'Yes.', 1000), (4, 2, NULL, 'Between us.', 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    fn caller(users: &[User], asker: usize) -> Caller {
        Caller { asker: users[asker].clone(), agent: users[3].clone() }
    }

    #[test]
    fn the_tools_are_listed() {
        let listed = listing();
        let names: Vec<&str> = listed["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["parties", "channels", "read", "post"]);
        assert_eq!(listed["tools"][3]["inputSchema"]["required"], json!(["to", "text"]));
        assert_eq!(listed["tools"][2]["inputSchema"]["required"], json!(["from"]));
        let (name, config) = server();
        assert_eq!((name, config["args"][0].as_str()), ("polybius-workspace", Some("mcp-workspace")));
        assert_eq!(allowed(), "mcp__polybius-workspace");
        // Without Polybius to answer, a call says so, as an error.
        let (ok, text) = call_through("/nonexistent/workspace.sock", &json!({ "name": "parties", "arguments": {} }));
        assert!(!ok && text.contains("could not be reached"), "{text}");
    }

    #[tokio::test]
    async fn parties_and_channels_with_their_rights() {
        let (state, data, users) = workspace("parties").await;
        let calls = Calls::default();
        let got = call(&state, &caller(&users, 1), &calls, "parties", &json!({})).await.unwrap();
        let parties = got["parties"].as_array().unwrap();
        let roles: Vec<&str> = parties.iter().map(|p| p["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["admin", "member", "member", "agent"]);
        assert_eq!(parties[0]["may_change_every_channel"], true);
        assert!(parties[1].get("may_change_every_channel").is_none());
        let bo: Vec<&str> = parties[1]["channels"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
        assert_eq!(bo, ["#general", "#team"]);
        // No channel here has a repository yet, and the agent never changes one for an agent.
        assert_eq!(parties[1]["channels"][0]["may_change"], false);
        assert_eq!(parties[3]["channels"][0]["may_change"], false);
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
    async fn posts_go_where_the_asker_may_post() {
        let (state, data, users) = workspace("post").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let post = |to: &str, text: &str| json!({ "to": to, "text": text });
        // A direct message to any party, its conversation opened the first time, recorded with who asked.
        assert!(crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().is_none());
        let sent = call(&state, &bo, &calls, "post", &post("@cy", "Bo likes your picture.")).await.unwrap();
        let direct = crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().unwrap();
        let id = sent["id"].as_i64().unwrap();
        let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
        assert_eq!(
            (message.channel_id, message.author_id, message.body.as_str()),
            (direct.id, users[3].id, "Bo likes your picture.")
        );
        let asked: i64 = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT asked_by FROM agent_posts WHERE message_id = ?1", [id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(asked, users[1].id);
        // The same conversation the next time.
        call(&state, &bo, &calls, "post", &post("@CY", "And your shoes.")).await.unwrap();
        assert_eq!(crate::chat::direct_of(&state.db, users[3].id, users[2].id).await.unwrap().unwrap().id, direct.id);
        // In a channel the asker is in, in a thread too.
        call(&state, &bo, &calls, "post", &json!({ "to": "#team", "text": "Me too.", "thread": 2 })).await.unwrap();
        let thread = crate::chat::thread_messages(&state.db, 1).await.unwrap();
        assert_eq!(thread.last().unwrap().body, "Me too.");
        // The agent joins a channel it is not in, where the asker is.
        call(&state, &caller(&users, 2), &calls, "post", &post("#design", "Done.")).await.unwrap();
        let design = crate::chat::channel_by_id(&state.db, 2).await.unwrap().unwrap();
        assert!(design.members.contains(&users[3].id));
        // Never where the asker is not, nor empty, nor to itself, nor anywhere unknown.
        let refused = call(&state, &bo, &calls, "post", &post("#design", "Hello")).await.unwrap_err();
        assert!(refused.contains("Bo is not in #design"), "{refused}");
        assert!(call(&state, &bo, &calls, "post", &post("@cy", "  ")).await.is_err());
        assert!(call(&state, &bo, &calls, "post", &post("@claude", "Hi")).await.is_err());
        assert!(call(&state, &bo, &calls, "post", &post("@nobody", "Hi")).await.is_err());
        assert!(call(&state, &bo, &calls, "post", &post("general", "Hi")).await.is_err());
        // A thread of another conversation is not one here.
        assert!(call(&state, &bo, &calls, "post", &json!({ "to": "#general", "text": "Hi", "thread": 1 })).await.is_err());
        // The admin may post only where she is too.
        let ada = caller(&users, 0);
        assert!(call(&state, &ada, &Calls::default(), "post", &post("#design", "Hello")).await.is_err());
        let joined = call(&state, &ada, &Calls::default(), "post", &post("#general", "Hello")).await.unwrap();
        assert_eq!(joined["to"], "#general");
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
            assert!(call(&state, &bo, &fresh, "post", &json!({ "to": "#design", "text": "No" })).await.is_err());
        }
        call(&state, &bo, &fresh, "post", &json!({ "to": "@cy", "text": "Yes" })).await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_reads_only_where_it_and_the_asker_may() {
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
        assert_eq!((texts, got["thread"].as_i64()), (vec!["Lunch?", "Yes."], Some(1)));
        // Paged: the newest first, then what came before.
        let got = call(&state, &cy, &calls, "read", &json!({ "from": "#team", "thread": 1, "limit": 1 })).await.unwrap();
        assert_eq!((got["messages"][0]["text"].as_str(), got["older"].as_bool()), (Some("Yes."), Some(true)));
        let got = call(&state, &cy, &calls, "read", &json!({ "from": "#team", "thread": 1, "before": 2 })).await.unwrap();
        assert_eq!((got["messages"][0]["text"].as_str(), got["older"].as_bool()), (Some("Lunch?"), Some(false)));
        // Not a channel the asker is not in (the admin sees what the agent sees), nor one the agent is not in.
        assert!(call(&state, &caller(&users, 2), &calls, "read", &from("#general")).await.is_err());
        assert!(call(&state, &ada, &calls, "read", &from("#team")).await.is_ok());
        let refused = call(&state, &ada, &calls, "read", &from("#design")).await.unwrap_err();
        assert!(refused.contains("You are not in #design"), "{refused}");
        // Its own direct conversation with a party: for that party, or the admin. None yet reads as empty.
        call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "From Bo: hello." })).await.unwrap();
        let got = call(&state, &cy, &calls, "read", &from("@cy")).await.unwrap();
        assert_eq!(
            (got["messages"][0]["text"].as_str(), got["messages"][0]["role"].as_str()),
            (Some("From Bo: hello."), Some("agent"))
        );
        assert!(call(&state, &ada, &calls, "read", &from("@cy")).await.is_ok());
        let refused = call(&state, &bo, &calls, "read", &from("@cy")).await.unwrap_err();
        assert!(refused.contains("Only Cy and the admin"), "{refused}");
        let got = call(&state, &bo, &calls, "read", &from("@bo")).await.unwrap();
        assert_eq!(got["messages"], json!([]));
        assert!(crate::chat::direct_of(&state.db, users[3].id, users[1].id).await.unwrap().is_none(), "reading opens nothing");
        // Never a conversation between two others: there is no way to name one.
        assert!(call(&state, &ada, &calls, "read", &from("#4")).await.is_err());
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
        let (read, newest) = crate::agents::transcript_since(&state, &direct, &answer, Some(first.id), None).await.unwrap();
        assert_eq!(newest, answer.id);
        let lines: Vec<&str> = read.lines().collect();
        assert_eq!(lines.len(), 2, "{read}");
        assert!(lines[0].starts_with("Claude (") && lines[0].ends_with("From Bo: nice picture."), "{read}");
        assert!(lines[1].ends_with("Thanks, tell him."), "{read}");
        assert!(sent["id"].as_i64().unwrap() > first.id);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
