//! Reading the server: an agent's read-only view of the whole server, beyond its container, to look into a problem or
//! plan work without asking someone to paste what a terminal shows. Three tools of the agent's workspace tools (see
//! `agent_tools`), served here by Polybius's own process, as the server's user, never inside the container:
//!
//! - `server_list`: a folder's entries (or one file's), each with its kind, size, time, mode and owner;
//! - `server_read`: a text file, from a line and for so many lines, within a size limit; never a binary file;
//! - `server_run`: one of a fixed list of programs that only read, run directly (no shell, no globbing, no redirection,
//!   no pipes), each with rules on its arguments that refuse whatever writes or changes (`rules`), 20 seconds at most and
//!   200 KB of output at most (cut, with a word, past either; see `exec`). `git` runs in a sandbox with nothing to write
//!   to, and only in a repository no agent can write.
//!
//! **Granted by an admin, per agent, off until then** (Settings, Agents, "Read the server"), and only for an admin's
//! requests, unless an admin turns on "Anyone may ask it to read the server" for that agent: both the agent's right and
//! the asker's are checked at each call, as they are then (an admin turning it off stops the next call). The tools are
//! offered to a piece of work only when both hold as it starts; a call outside them is refused all the same.
//!
//! **Never a secret** (`secrets`): files that commonly hold secrets are refused (by place, by name, and a private key by
//! what it holds), and so are the workspace's own folder (its database, keys, environment file, everyone's files and
//! conversations: the agent reads the workspace through its container, where the workspace's rules hold) and
//! Polybius's backups, for their contents (listing names is free); likely secrets are hidden in every answer.
//!
//! **Accountable:** every call is logged (the agent, the asker, the tool, its arguments, how it went and how much it
//! answered), and the latest are kept for the settings, where admins see them under the agent.
//!
//! **Terminals without asking:** a second right an admin grants per agent, off until then ("Read terminals without
//! asking"): its `terminal` tool (see `agent_tools::terminal_read`) then gives the snapshot of an admin's terminal at
//! once, with no card, its secrets hidden as here, for the same askers (an admin, or anyone if an admin lets it), and
//! each read is kept among the agent's latest calls. Terminals are the server's, shared by every admin (any admin opens,
//! uses and closes each of them), so it reaches any open terminal, whichever admin opened it. Off, or for another
//! asker, the card goes to an admin as before.

mod exec;
mod rules;
pub(crate) mod secrets;

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{BufRead, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path as FsPath, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentServerRead, Id, SERVER_CALLS_KEPT, ServerCall, User, access::Act};
use serde_json::{Value, json};

use crate::{
    AppState,
    access::Access,
    agent_tools::Caller,
    error::{ApiError, ApiResult},
};

pub use secrets::redact;

/// How long a program may run.
const RUN_TIME: Duration = Duration::from_secs(20);

/// The most an answer holds, in bytes.
const CAP: usize = 200 * 1024;

/// How many lines `server_read` gives when not told, and at most.
const READ_DEFAULT: usize = 500;
const READ_MAX: usize = 5000;

/// How many entries `server_list` gives at most.
const LIST_MAX: usize = 2000;

/// How much of a file is looked through for a private key before it is read.
const SNIFF: u64 = 1024 * 1024;

/// How many programs run at once, for all agents together (the server is small).
static RUNNING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// One recording at a time, so none is lost.
static RECORDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn on_key(agent: Id) -> String {
    format!("agent_server_read_{agent}")
}

fn anyone_key(agent: Id) -> String {
    format!("agent_server_read_anyone_{agent}")
}

fn terminals_key(agent: Id) -> String {
    format!("agent_terminals_unasked_{agent}")
}

fn calls_key(agent: Id) -> String {
    format!("agent_server_calls_{agent}")
}

async fn flag(state: &AppState, key: &str) -> bool {
    crate::db::setting(&state.db, key).await.ok().flatten().is_some_and(|v| v.trim() == "1")
}

/// Whether an admin lets the agent `agent` read the server.
pub async fn granted(state: &AppState, agent: Id) -> bool {
    flag(state, &on_key(agent)).await
}

/// Whether an admin lets the agent `agent` read the server for anyone's requests, not only admins'.
async fn for_anyone(state: &AppState, agent: Id) -> bool {
    flag(state, &anyone_key(agent)).await
}

/// Whether an admin lets the agent `agent` read the admins' terminals without asking.
async fn reads_terminals(state: &AppState, agent: Id) -> bool {
    flag(state, &terminals_key(agent)).await
}

/// Whether `agent` reads a terminal at once for `asker`, as things are now: an admin lets it read terminals without
/// asking, and the asker is an admin, or an admin lets it for anyone (see `may_read`).
pub async fn reads_terminals_for(state: &AppState, agent: &User, _asker: &User) -> bool {
    reads_terminals(state, agent.id).await
}

/// Keeps a read of a terminal among the agent's latest calls, and logs it (never what it showed): `shown` names the
/// terminal and the lines, `outcome` how it went.
pub async fn record_terminal(state: &AppState, caller: &Caller, shown: &str, outcome: &str, bytes: u64) {
    let shown = shortened(redact(shown).trim(), 300);
    tracing::info!(
        "{} read a terminal for {}: {shown}: {outcome}, {bytes} bytes",
        caller.agent.username,
        caller.asker.username
    );
    let call = ServerCall {
        at: crate::db::now(),
        asked_by: caller.asker.id,
        tool: "terminal".to_owned(),
        arguments: shown,
        outcome: outcome.to_owned(),
        bytes,
    };
    record(state, caller.agent.id, call).await;
}

/// `record_terminal`, for a read approved after the agent's call stopped waiting (by then, no call: the agent and
/// whom it worked for, by id).
pub async fn record_terminal_of(state: &AppState, agent: Id, asker: Id, shown: &str, outcome: &str, bytes: u64) {
    let shown = shortened(redact(shown).trim(), 300);
    tracing::info!("Agent {agent} read a terminal for party {asker}: {shown}: {outcome}, {bytes} bytes");
    let call = ServerCall {
        at: crate::db::now(),
        asked_by: asker,
        tool: "terminal".to_owned(),
        arguments: shown,
        outcome: outcome.to_owned(),
        bytes,
    };
    record(state, agent, call).await;
}

/// What the agent is told of its `terminal` tool, when it reads terminals without asking for this request.
pub const TOLD_TERMINALS: &str = "

An admin lets you read the admins' terminals without asking: `terminal` gives you     the snapshot at once, with no card (still say why, in `reason`, which is recorded). Read one only when the request     needs it, and never pass on a secret it shows.";

/// Whether `user` is an admin now (an agent never is).
async fn is_admin(state: &AppState, user: &User) -> bool {
    !user.is_agent && crate::access::standing(&state.db, user).await.is_ok_and(|s| s.powers.admin)
}

/// Whether `agent` may read the server, as things are now: an admin lets it. Else why not, in words for the agent. (Whom
/// it may pass on what it reads to is its to check: an admin, or anyone when an admin lets it read for anyone's
/// requests, see `for_whom`.)
pub async fn may_read(state: &AppState, agent: &User, _asker: &User) -> Result<(), String> {
    if !granted(state, agent.id).await {
        return Err("You may not read the server: no admin has let you (your settings, at the end of your profile: Read the server).".into());
    }
    Ok(())
}

/// Whether what `agent` reads of the server (its files, programs and terminals) may be passed on to `person`: an admin,
/// or anyone when an admin lets the agent read it for anyone's requests.
pub async fn for_whom(state: &AppState, agent: Id, person: &User) -> bool {
    is_admin(state, person).await || for_anyone(state, agent).await
}

/// Whether a piece of work of `agent` for `asker` is offered the tools.
pub async fn offered(state: &AppState, agent: &User, asker: &User) -> bool {
    may_read(state, agent, asker).await.is_ok()
}

/// What the agent is told of the tools, when it is offered them.
pub const TOLD: &str = "\n\nAn admin lets you read the whole server, beyond your container, as the server's own user: \
    `server_list` lists a folder, `server_read` reads a text file, and `server_run` runs one of a fixed set of programs \
    that only read (processes, disks, services and their logs, network, graphics cards, containers, git; no shell, no \
    pipes). Nothing there can change the server. Use them to look into a problem or plan work rather than asking \
    someone to paste what a terminal shows, and keep each look small. Files that hold secrets are refused and \
    secret-looking values are hidden; should you still see a secret (a password, a token, a key), never repeat it, \
    write it down or pass it on to anyone. Each call is recorded, with whom you work for, and admins see it.";

/// The three tools, as the MCP server lists them.
pub fn listing() -> Vec<Value> {
    vec![
        json!({
            "name": "server_list",
            "description": "Lists a folder of the server (beyond your container), as the server's own user: each entry with \
                its kind (file, folder, link and where it leads, other), size, time it was changed (UTC), mode and owner; \
                for a file, that file alone. Names only, never contents; 2000 entries at most. Read only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The folder's full path on the server (`~` is the server's home, not yours)." },
                },
                "required": ["path"],
            },
        }),
        json!({
            "name": "server_read",
            "description": "Reads a text file of the server (beyond your container), as the server's own user: from a line, \
                for so many lines (500 if not said, 5000 at most), 200 KB at most. Never a binary file, a file that holds \
                secrets (keys, credentials, environment files) or the workspace's own folder (read the workspace in your \
                container); secret-looking values are hidden. Read only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The file's full path on the server (`~` is the server's home)." },
                    "offset": { "type": "integer", "description": "The first line to give, from 1 (1 if not said)." },
                    "limit": { "type": "integer", "description": "How many lines: 500 if not said, at most 5000." },
                },
                "required": ["path"],
            },
        }),
        json!({
            "name": "server_run",
            "description": format!(
                "Runs a program that only reads on the server (beyond your container), as the server's own user, directly: \
                 no shell, so no pipes, redirection, globbing or variables. 20 seconds and 200 KB of output at most. The \
                 programs: {}, and env (no arguments). Their arguments are checked: nothing that writes, changes, kills, \
                 follows forever (-f) or runs another program (find -exec) is taken; journalctl and systemctl take their \
                 reading options and verbs (status, show, cat, list-…, is-…) with --user or the system's (give journalctl \
                 -n or --since); git takes -C /full/path and log, show, status, diff, branch, ls-files, rev-parse, \
                 cat-file, for-each-ref; docker ps, images, inspect, logs; tailscale status, serve status; nvidia-smi its \
                 queries. Paths are full paths; `..` is refused. Secret files are refused and secret-looking values hidden. \
                 Answers the exit code, the output and the errors.",
                rules::PROGRAMS.join(", ")
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The program, by name: `journalctl`, `ps`, `git`…" },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Its arguments, one per item, as a shell would split them (no quoting needed)." },
                },
                "required": ["command"],
            },
        }),
    ]
}

/// The tools' names.
pub const TOOLS: [&str; 3] = ["server_list", "server_read", "server_run"];

/// Does what one of the tools is called for, for `caller`, if the agent may read the server for them, and records it.
pub async fn call(state: &AppState, caller: &Caller, tool: &str, arguments: &Value) -> Result<Value, String> {
    let shown = shown_arguments(tool, arguments);
    let answer = match may_read(state, &caller.agent, &caller.asker).await {
        Ok(()) => match tool {
            "server_list" => list(state, arguments).await,
            "server_read" => read(state, arguments).await,
            "server_run" => run(state, arguments).await,
            _ => Err(format!("There is no tool called {tool}.")),
        },
        Err(refused) => Err(refused),
    };
    let (outcome, bytes) = match &answer {
        Ok(value) => {
            let outcome = match value.get("exit") {
                Some(Value::Number(code)) => format!("exit {code}"),
                Some(_) if value["timed_out"] == true => "timed out".to_owned(),
                Some(_) => "stopped".to_owned(),
                None => "ok".to_owned(),
            };
            let outcome = if value["cut"] == true { format!("{outcome}, cut") } else { outcome };
            (outcome, value.to_string().len() as u64)
        }
        Err(why) => (format!("refused: {}", shortened(why, 160)), 0),
    };
    tracing::info!(
        "{} read the server for {}: {tool} {shown}: {outcome}, {bytes} bytes",
        caller.agent.username,
        caller.asker.username
    );
    let recorded =
        ServerCall { at: crate::db::now(), asked_by: caller.asker.id, tool: tool.to_owned(), arguments: shown, outcome, bytes };
    record(state, caller.agent.id, recorded).await;
    answer
}

/// `text`, cut to `most` characters (with an ellipsis).
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(most - 1).collect::<String>())
    }
}

/// A call's arguments as they are recorded and logged: the path (and lines), or the command, its secrets hidden.
fn shown_arguments(tool: &str, arguments: &Value) -> String {
    let shown = match tool {
        "server_run" => {
            let mut words = vec![arguments["command"].as_str().unwrap_or_default().to_owned()];
            if let Some(args) = arguments["args"].as_array() {
                for arg in args {
                    let arg = arg.as_str().map_or_else(|| arg.to_string(), str::to_owned);
                    words.push(if arg.is_empty() || arg.contains(char::is_whitespace) { format!("'{arg}'") } else { arg });
                }
            }
            words.join(" ")
        }
        _ => {
            let mut shown = arguments["path"].as_str().unwrap_or_default().to_owned();
            for key in ["offset", "limit"] {
                if let Some(n) = arguments[key].as_i64() {
                    shown.push_str(&format!(" {key}={n}"));
                }
            }
            shown
        }
    };
    shortened(redact(&shown).trim(), 300)
}

/// Keeps a call among the agent's latest.
async fn record(state: &AppState, agent: Id, call: ServerCall) {
    let _held = RECORDING.lock().await;
    let mut calls = recent(state, agent).await;
    calls.insert(0, call);
    calls.truncate(SERVER_CALLS_KEPT);
    let kept = serde_json::to_string(&calls).unwrap_or_default();
    if let Err(e) = crate::db::set_setting(&state.db, &calls_key(agent), Some(&kept)).await {
        tracing::warn!("A read of the server by agent {agent} could not be recorded: {e}");
    }
}

/// The agent's latest calls, newest first.
async fn recent(state: &AppState, agent: Id) -> Vec<ServerCall> {
    crate::db::setting(&state.db, &calls_key(agent))
        .await
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------------
// What may not be read.

/// The server's home, with its links resolved.
fn server_home() -> Option<PathBuf> {
    std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok())
}

/// The folders and files whose contents no read reaches (besides `secrets::secret_path`'s): the workspace's own folder,
/// Polybius's environment file and keys, its backups; and for git, the folders any agent may write.
struct Guarded {
    /// The workspace's folder and Polybius's own files, as given and with links resolved.
    workspace: Vec<PathBuf>,
    /// The backups' folder, likewise.
    backups: Vec<PathBuf>,
    /// The server folders an agent may write in, with links resolved.
    writable: Vec<PathBuf>,
}

/// A path and, if it exists, the same with its links resolved.
fn both(path: &FsPath) -> Vec<PathBuf> {
    let mut found = vec![path.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(path)
        && real != path
    {
        found.push(real);
    }
    found
}

impl Guarded {
    async fn of(state: &AppState) -> Self {
        let layout = &state.layout;
        let mut workspace: Vec<PathBuf> = layout.private_folders().iter().flat_map(|folder| both(folder)).collect();
        for file in [layout.environment(), layout.push_key(), layout.keys(), layout.database()] {
            workspace.extend(both(&file));
        }
        let backups = crate::backups::folder(state).await.ok().flatten().map(|b| both(&b)).unwrap_or_default();
        let mut writable = Vec::new();
        for agent in crate::auth::all_users(&state.db).await.unwrap_or_default().into_iter().filter(|u| u.is_agent) {
            for folder in crate::agent_access::folders(state, agent.id).await.into_iter().filter(|f| f.writable) {
                writable.extend(both(FsPath::new(&folder.path)));
            }
        }
        Guarded { workspace, backups, writable }
    }

    /// Why the contents of `path` (as given, and `real`, with its links resolved) may not be read, if they may not.
    fn refusal(&self, path: &FsPath, real: &FsPath) -> Option<String> {
        for p in [path, real] {
            if let Some(why) = secrets::secret_path(p) {
                return Some(format!("{} {why}: it is never read.", p.display()));
            }
            if self.workspace.iter().any(|w| p.starts_with(w)) {
                return Some(format!(
                    "{} is the workspace's own (its database, keys, everyone's files and conversations): read the \
                     workspace in your container, where its rules hold.",
                    p.display()
                ));
            }
            if self.backups.iter().any(|b| p.starts_with(b)) {
                return Some(format!("{} is in Polybius's backups, which hold its database and keys.", p.display()));
            }
            // (An agent changes what is there, a folder into a link to anywhere, between this check and the read: it
            // reads those folders in its own container, as they are given to it.)
            if self.writable.iter().any(|w| p.starts_with(w)) {
                return Some(format!(
                    "{} is in a folder an agent may write: read it in your container, where it is given to you.",
                    p.display()
                ));
            }
        }
        None
    }
}

/// A path the tools are given: `~` is the server's home; it must be full, and never go up a folder.
fn given_path(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Give a path.".into());
    }
    let expanded = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let home = std::env::var("HOME").map_err(|_| "The server has no home folder.".to_owned())?;
            format!("{home}{rest}")
        }
        _ => raw.to_owned(),
    };
    if !expanded.starts_with('/') {
        return Err(format!("{raw} is not a full path: give it from the root (/…), as the server has it."));
    }
    if expanded.split('/').any(|part| part == "..") {
        return Err(format!("{raw} goes up a folder (`..`): give the path whole."));
    }
    Ok(PathBuf::from(expanded))
}

/// The real path of `path` (its links resolved), or why it cannot be had.
fn real_path(path: &FsPath) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{} is not on the server.", path.display()),
        std::io::ErrorKind::PermissionDenied => format!("The server's user may not reach {}.", path.display()),
        _ => format!("{} cannot be reached ({e}).", path.display()),
    })
}

/// Checks that the file `path` (`real`: its links resolved) holds no private key.
fn no_private_key(path: &FsPath, real: &FsPath) -> Result<(), String> {
    let mut head = Vec::new();
    if let Ok(file) = std::fs::File::open(real) {
        let _ = file.take(SNIFF).read_to_end(&mut head);
    }
    if secrets::holds_private_key(&head) {
        return Err(format!("{} holds a private key: it is never read.", path.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// `server_list`.

/// The system's accounts' or groups' names, by id, from `/etc/passwd` or `/etc/group`.
fn names(file: &str) -> HashMap<u32, String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(':');
            let name = parts.next()?;
            let id = parts.nth(1)?.parse().ok()?;
            Some((id, name.to_owned()))
        })
        .collect()
}

/// A mode as `ls` shows it (`drwxr-xr-x`).
fn mode_shown(kind: char, mode: u32) -> String {
    let mut shown = String::from(kind);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        shown.push(if bits & 4 != 0 { 'r' } else { '-' });
        shown.push(if bits & 2 != 0 { 'w' } else { '-' });
        shown.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    shown
}

/// An entry of a folder, as `server_list` shows it.
fn entry(name: &str, path: &FsPath, users: &HashMap<u32, String>, groups: &HashMap<u32, String>) -> Value {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return json!({ "name": name, "kind": "unreadable" });
    };
    let kind = meta.file_type();
    let (kind_word, kind_char) = if kind.is_symlink() {
        ("link", 'l')
    } else if kind.is_dir() {
        ("folder", 'd')
    } else if kind.is_file() {
        ("file", '-')
    } else {
        ("other", '?')
    };
    let mut shown = json!({
        "name": name,
        "kind": kind_word,
        "size": meta.len(),
        "modified": crate::db::utc(meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000),
        "mode": format!("{} ({:04o})", mode_shown(kind_char, meta.permissions().mode()), meta.permissions().mode() & 0o7777),
        "owner": users.get(&meta.uid()).cloned().unwrap_or_else(|| meta.uid().to_string()),
        "group": groups.get(&meta.gid()).cloned().unwrap_or_else(|| meta.gid().to_string()),
    });
    if kind.is_symlink()
        && let Ok(target) = std::fs::read_link(path)
    {
        shown["target"] = json!(target.display().to_string());
    }
    shown
}

/// `server_list`: a folder's entries, sorted by name (or a file's own), 2000 at most.
async fn list(_state: &AppState, arguments: &Value) -> Result<Value, String> {
    let path = given_path(arguments["path"].as_str().unwrap_or_default())?;
    let listed = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let users = names("/etc/passwd");
        let groups = names("/etc/group");
        let meta = std::fs::metadata(&path).map_err(|_| real_path(&path).err().unwrap_or_default())?;
        if !meta.is_dir() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return Ok(json!({ "path": path.display().to_string(), "entries": [entry(&name, &path, &users, &groups)] }));
        }
        let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(&path)
            .map_err(|e| format!("{} cannot be listed ({e}).", path.display()))?
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        found.sort();
        let total = found.len();
        let entries: Vec<Value> = found.iter().take(LIST_MAX).map(|(name, p)| entry(name, p, &users, &groups)).collect();
        let mut answer = json!({ "path": path.display().to_string(), "entries": entries });
        if let Ok(real) = std::fs::canonicalize(&path)
            && real != path
        {
            answer["real_path"] = json!(real.display().to_string());
        }
        if total > LIST_MAX {
            answer["note"] = json!(format!("{} more entries are not shown.", total - LIST_MAX));
        }
        Ok(answer)
    });
    match tokio::time::timeout(RUN_TIME, listed).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => Err("The folder could not be listed.".into()),
        Err(_) => Err("Listing the folder took too long.".into()),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// `server_read`.

/// `server_read`: a text file's lines, from `offset` for `limit` of them, 200 KB at most, its secrets hidden.
async fn read(state: &AppState, arguments: &Value) -> Result<Value, String> {
    let path = given_path(arguments["path"].as_str().unwrap_or_default())?;
    let offset = arguments["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = (arguments["limit"].as_u64().unwrap_or(READ_DEFAULT as u64) as usize).clamp(1, READ_MAX);
    let guarded = Guarded::of(state).await;
    let real = real_path(&path)?;
    if let Some(why) = guarded.refusal(&path, &real) {
        return Err(why);
    }
    let read = tokio::task::spawn_blocking(move || read_lines(&path, &real, offset, limit));
    match tokio::time::timeout(RUN_TIME, read).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => Err("The file could not be read.".into()),
        Err(_) => Err("Reading the file took too long.".into()),
    }
}

/// The lines of the file `path` (`real`: its links resolved) from `offset`, `limit` of them (see `read`).
fn read_lines(path: &FsPath, real: &FsPath, offset: usize, limit: usize) -> Result<Value, String> {
    let meta = std::fs::metadata(real).map_err(|e| format!("{} cannot be read ({e}).", path.display()))?;
    if meta.is_dir() {
        return Err(format!("{} is a folder: list it with server_list.", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("{} is not a plain file (a device, a pipe or a socket).", path.display()));
    }
    no_private_key(path, real)?;
    let file = std::fs::File::open(real).map_err(|e| format!("{} cannot be read ({e}).", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let mut text: Vec<u8> = Vec::new();
    let mut line = Vec::new();
    let (mut number, mut given, mut more, mut cut) = (0usize, 0usize, false, false);
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line).map_err(|e| format!("{} cannot be read ({e}).", path.display()))?;
        if n == 0 {
            break;
        }
        number += 1;
        if line.contains(&0) {
            return Err(format!("{} is a binary file: only text is read.", path.display()));
        }
        if number < offset {
            continue;
        }
        if given == limit {
            more = true;
            break;
        }
        if text.len() + line.len() > CAP {
            text.extend_from_slice(&line[..CAP.saturating_sub(text.len())]);
            cut = true;
            more = true;
            break;
        }
        text.extend_from_slice(&line);
        given += 1;
    }
    if std::str::from_utf8(&text).is_err() && String::from_utf8_lossy(&text).matches('\u{FFFD}').count() > text.len() / 100 + 4
    {
        return Err(format!("{} is not text (it is not UTF-8): only text is read.", path.display()));
    }
    let mut answer = json!({
        "path": path.display().to_string(),
        "from_line": offset,
        "lines": given,
        "text": redact(&String::from_utf8_lossy(&text)),
        "more": more,
    });
    if real != path {
        answer["real_path"] = json!(real.display().to_string());
    }
    if cut {
        answer["cut"] = json!(true);
        answer["note"] = json!(format!("Cut at {} KB: read on from line {} with `offset`.", CAP / 1024, offset + given));
    } else if more {
        answer["note"] = json!(format!("There is more: read on from line {} with `offset`.", offset + given));
    } else if number < offset {
        answer["note"] = json!(format!("The file has {number} lines."));
    }
    Ok(answer)
}

// ---------------------------------------------------------------------------------------------------------------------
// `server_run`.

/// The environment a program gets: the system's folders for programs, the home, the user, a plain language, no pager
/// and no colours, and what reaching the user's services takes; nothing else of the server's own.
fn environment() -> Vec<(String, OsString)> {
    let mut env: Vec<(String, OsString)> = vec![
        ("PATH".into(), exec::system_path().into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("LC_ALL".into(), "C.UTF-8".into()),
        ("TERM".into(), "dumb".into()),
        ("NO_COLOR".into(), "1".into()),
        ("SYSTEMD_COLORS".into(), "0".into()),
        ("SYSTEMD_PAGER".into(), "cat".into()),
        ("PAGER".into(), "cat".into()),
        ("GIT_PAGER".into(), "cat".into()),
    ];
    for key in ["HOME", "USER", "LOGNAME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "DOCKER_HOST", "TZ"] {
        if let Some(value) = std::env::var_os(key) {
            env.push((key.to_owned(), value));
        }
    }
    env
}

/// What git is given besides: the settings that keep a repository from running anything (`rules::GIT_SETTINGS`),
/// attributes from the empty tree, no lock, no prompt, no fetch.
fn git_environment() -> Vec<(String, OsString)> {
    let mut env = vec![
        ("GIT_CONFIG_COUNT".to_owned(), OsString::from(rules::GIT_SETTINGS.len().to_string())),
        ("GIT_ATTR_SOURCE".to_owned(), rules::EMPTY_TREE.into()),
        ("GIT_OPTIONAL_LOCKS".to_owned(), "0".into()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".into()),
        ("GIT_NO_LAZY_FETCH".to_owned(), "1".into()),
        ("GIT_ATTR_NOSYSTEM".to_owned(), "1".into()),
    ];
    for (at, (key, value)) in rules::GIT_SETTINGS.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{at}"), (*key).into()));
        env.push((format!("GIT_CONFIG_VALUE_{at}"), (*value).into()));
    }
    env
}

/// Whether git runs in a sandbox here: bubblewrap is there, and can make one. (Without it, git does not run, unless
/// for the tests.)
fn sandbox() -> Option<PathBuf> {
    static WORKS: OnceLock<Option<PathBuf>> = OnceLock::new();
    WORKS
        .get_or_init(|| {
            let bwrap = crate::work::bubblewrap()?;
            let works = std::process::Command::new(&bwrap)
                .args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-pid", "--unshare-net"])
                .args(["--die-with-parent", "--", "/bin/true"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !works {
                tracing::warn!("Bubblewrap cannot make a sandbox here: agents reading the server cannot run git");
            }
            works.then_some(bwrap)
        })
        .clone()
}

/// What makes git's sandbox: the system read only, nothing to write to, no network, no other process, no socket (`/tmp`
/// and `/run` emptied, but the repository's own folder in `/tmp`, if it is there: `repository`, links resolved), and
/// the folders of secrets and the workspace's own (`hidden`) empty.
fn sandbox_args(hidden: &[PathBuf], repository: &FsPath) -> Vec<OsString> {
    let mut args: Vec<OsString> =
        ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"]
            .iter()
            .map(OsString::from)
            .collect();
    if let Ok(rest) = repository.strip_prefix("/tmp")
        && let Some(first) = rest.components().next()
    {
        let kept = FsPath::new("/tmp").join(first);
        args.extend(["--ro-bind".into(), kept.clone().into_os_string(), kept.into_os_string()]);
    }
    args.extend(
        ["--unshare-pid", "--unshare-net", "--unshare-ipc", "--unshare-uts", "--die-with-parent", "--new-session"]
            .map(OsString::from),
    );
    // (A folder or file inside one emptied already is gone with it.)
    let mut emptied: Vec<&PathBuf> = Vec::new();
    for path in hidden {
        if emptied.iter().any(|e| path.starts_with(e)) {
            continue;
        }
        if path.is_dir() {
            emptied.push(path);
        }
        if path.is_dir() {
            args.extend([
                "--tmpfs".into(),
                path.clone().into_os_string(),
                "--remount-ro".into(),
                path.clone().into_os_string(),
            ]);
        } else if path.is_file() {
            args.extend(["--ro-bind".into(), "/dev/null".into(), path.clone().into_os_string()]);
        }
    }
    args
}

/// The folders and files emptied in git's sandbox: the workspace's own, the backups, and a home's folders and files of
/// secrets.
fn hidden_from_git(guarded: &Guarded) -> Vec<PathBuf> {
    let mut hidden: Vec<PathBuf> = guarded.workspace.iter().chain(&guarded.backups).cloned().collect();
    if let Some(home) = server_home() {
        for name in [".ssh", ".gnupg", ".aws", ".kube", ".docker", ".password-store", ".claude", ".config/gh", ".wrangler"] {
            hidden.push(home.join(name));
        }
        for name in [".git-credentials", ".netrc", ".pgpass", ".npmrc", ".pypirc"] {
            hidden.push(home.join(name));
        }
    }
    // (Real paths only, and each once: a link is mounted over where it leads.)
    let mut real: Vec<PathBuf> = hidden.iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect();
    real.sort();
    real.dedup();
    real.retain(|p| p != FsPath::new("/"));
    real
}

#[cfg(test)]
static UNSANDBOXED_GIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `server_run`: a program that only reads (see `rules`), checked whole, run directly, its output's secrets hidden.
async fn run(state: &AppState, arguments: &Value) -> Result<Value, String> {
    let command = arguments["command"].as_str().unwrap_or_default().trim();
    let args: Vec<String> = match &arguments["args"] {
        Value::Null => Vec::new(),
        Value::Array(items) => items
            .iter()
            .map(|a| a.as_str().map(str::to_owned).ok_or_else(|| "Each of `args` is a string.".to_owned()))
            .collect::<Result<_, _>>()?,
        _ => return Err("`args` is a list of strings, one per argument.".into()),
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let args: Vec<String> = args
        .into_iter()
        .map(|a| match a.strip_prefix('~') {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("{home}{rest}"),
            _ => a,
        })
        .collect();
    let mut plan = rules::check(command, &args)?;
    let shown = format!("{} {}", plan.program, args.join(" "));
    if plan.builtin_env {
        let mut vars: Vec<(String, String)> =
            std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
        vars.sort();
        let text: String = vars
            .iter()
            .map(|(k, v)| if secrets::secret_name(k) { format!("{k}={}\n", secrets::REDACTED) } else { format!("{k}={v}\n") })
            .collect();
        return Ok(json!({ "command": "env", "exit": 0, "stdout": redact(&text), "stderr": "" }));
    }
    let guarded = Guarded::of(state).await;
    for path in &plan.reads {
        let path = given_path(&path.display().to_string())
            .map_err(|_| format!("Name the files `{}` reads as full paths: {} is not one.", plan.program, path.display()))?;
        let real = real_path(&path)?;
        if let Some(why) = guarded.refusal(&path, &real) {
            return Err(why);
        }
        if real.is_file() {
            no_private_key(&path, &real)?;
        } else if real.starts_with("/proc") && plan.grep {
            return Err("grep does not search the folders of /proc: read their files with server_read.".into());
        } else if plan.program != "grep" {
            return Err(format!("{} is not a plain file for `{}`.", path.display(), plan.program));
        }
    }
    let mut sandboxed: Option<Vec<OsString>> = None;
    let mut repository_real: Option<PathBuf> = None;
    if let Some(repository) = &plan.repository {
        let real = real_path(repository)?;
        if let Some(why) = guarded.refusal(repository, &real) {
            return Err(why);
        }
        if guarded.writable.iter().any(|w| real.starts_with(w) || repository.starts_with(w)) {
            return Err(format!(
                "{} is in a folder an agent may write, where a repository's settings could run a program: read its \
                 files with server_read instead.",
                repository.display()
            ));
        }
        #[cfg(test)]
        let unsandboxed = UNSANDBOXED_GIT.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let unsandboxed = false;
        match sandbox() {
            Some(_) => sandboxed = Some(sandbox_args(&hidden_from_git(&guarded), &real)),
            None if unsandboxed => {}
            None => return Err("git runs here only in a sandbox (bubblewrap), which this server cannot make.".into()),
        }
        repository_real = Some(real);
    }
    if plan.grep {
        let mut folders = guarded.workspace.clone();
        folders.extend(guarded.backups.iter().cloned());
        plan.args.splice(0..0, secrets::grep_exclusions(&folders));
    }
    let found =
        exec::find_program(plan.program).ok_or_else(|| format!("`{}` is not installed on the server.", plan.program))?;
    let mut env = environment();
    if plan.program == "git" {
        env.extend(git_environment());
    }
    // The program and its arguments, in git's sandbox if it has one.
    let command = |args: Vec<OsString>| -> Result<(PathBuf, Vec<OsString>), String> {
        match &sandboxed {
            Some(around) => {
                let mut wrapped = around.clone();
                wrapped.push("--".into());
                wrapped.push(found.clone().into_os_string());
                wrapped.extend(args);
                Ok((sandbox().ok_or("No sandbox.")?, wrapped))
            }
            None => Ok((found.clone(), args)),
        }
    };
    let _slot = RUNNING.acquire().await.map_err(|_| "The server is stopping.".to_owned())?;
    // A repository first: git -C on a folder that is none would read files as `diff --no-index` does.
    if let (Some(repository), Some(real)) = (&plan.repository, &repository_real) {
        let probe = ["-C".into(), real.clone().into_os_string(), "rev-parse".into(), "--git-dir".into()].into();
        let (program, args) = command(probe)?;
        let checked = exec::execute(exec::Run { program: &program, args: &args, env: &env, time: RUN_TIME, cap: 4096 }).await?;
        if checked.code != Some(0) {
            return Err(format!("{} is not in a git repository.", repository.display()));
        }
    }
    let (program, args) = command(plan.args.iter().map(OsString::from).collect())?;
    let ran = exec::execute(exec::Run { program: &program, args: &args, env: &env, time: RUN_TIME, cap: CAP }).await?;
    let mut answer = json!({
        "command": shown.trim(),
        "exit": ran.code,
        "stdout": redact(&String::from_utf8_lossy(&ran.stdout).replace('\0', "")),
        "stderr": redact(&String::from_utf8_lossy(&ran.stderr).replace('\0', "")),
    });
    if ran.timed_out {
        answer["timed_out"] = json!(true);
        answer["note"] = json!(format!("Stopped after {} seconds: what it wrote until then is above.", RUN_TIME.as_secs()));
    } else if ran.cut {
        answer["cut"] = json!(true);
        answer["note"] = json!(format!("Its output was cut at {} KB, and it was stopped: narrow it down.", CAP / 1024));
    }
    Ok(answer)
}

// ---------------------------------------------------------------------------------------------------------------------
// The settings.

/// The agent `id`, for someone who may give agents access to the server (an admin), else refused.
async fn agent_for(state: &AppState, access: &Access, id: Id) -> ApiResult<User> {
    access.require(Act::GiveAgentServerAccess)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

async fn view_of(state: &AppState, agent: Id) -> AgentServerRead {
    AgentServerRead {
        on: granted(state, agent).await,
        anyone: for_anyone(state, agent).await,
        terminals: reads_terminals(state, agent).await,
        calls: recent(state, agent).await,
    }
}

/// `GET /api/agents/{id}/server`: whether an agent may read the server, for whom, and its latest reads (admins only).
pub async fn view(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<AgentServerRead>> {
    let agent = agent_for(&state, &access, id).await?;
    Ok(Json(view_of(&state, agent.id).await))
}

/// `PUT /api/agents/{id}/server`: an admin lets an agent read the server, for admins' requests or anyone's, or takes
/// it back, from its next call.
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<AgentServerRead>,
) -> ApiResult<Json<AgentServerRead>> {
    let agent = agent_for(&state, &access, id).await?;
    crate::db::set_setting(&state.db, &on_key(agent.id), form.on.then_some("1")).await?;
    crate::db::set_setting(&state.db, &anyone_key(agent.id), form.anyone.then_some("1")).await?;
    crate::db::set_setting(&state.db, &terminals_key(agent.id), form.terminals.then_some("1")).await?;
    let now = view_of(&state, agent.id).await;
    tracing::info!(
        "{} {} {} read the server{}, and {} read terminals without asking",
        access.me.username,
        if now.on { "lets" } else { "does not let" },
        agent.username,
        if now.anyone { " (for anyone's requests)" } else { "" },
        if now.terminals { "lets it" } else { "does not let it" },
    );
    Ok(Json(now))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::agent_tools::tests::{caller, workspace};

    /// The agent's latest calls, for other modules' tests.
    pub(crate) async fn recent_calls(state: &AppState, agent: Id) -> Vec<ServerCall> {
        recent(state, agent).await
    }

    /// A folder of the tests' own, outside the workspace.
    fn outside(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("polybius-serverread-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    async fn set(state: &AppState, agent: Id, on: bool, anyone: bool) {
        crate::db::set_setting(&state.db, &on_key(agent), on.then_some("1")).await.unwrap();
        crate::db::set_setting(&state.db, &anyone_key(agent), anyone.then_some("1")).await.unwrap();
    }

    fn run_args(command: &str, args: &[&str]) -> Value {
        json!({ "command": command, "args": args })
    }

    #[tokio::test]
    async fn the_agent_reads_the_server_only_when_let_and_for_whom_it_may() {
        let (state, data, users) = workspace("serverread-rights").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let (for_ada, for_bo) = (caller(&users, 0), caller(&users, 1));
        let uptime = run_args("uptime", &[]);
        // Off until an admin turns it on: refused, and recorded as refused.
        assert!(!offered(&state, agent, ada).await);
        let refused = call(&state, &for_ada, "server_run", &uptime).await.unwrap_err();
        assert!(refused.contains("no admin has let you"), "{refused}");
        // On: whoever asks (the agent is autonomous; what it may pass on is its own to check, `for_whom`, as `may` says).
        set(&state, agent.id, true, false).await;
        assert!(offered(&state, agent, ada).await && offered(&state, agent, bo).await);
        assert!(for_whom(&state, agent.id, ada).await && !for_whom(&state, agent.id, bo).await);
        let ran = call(&state, &for_ada, "server_run", &uptime).await.unwrap();
        assert_eq!(ran["exit"], 0, "{ran}");
        assert!(call(&state, &for_bo, "server_run", &uptime).await.is_ok());
        // An admin may let it pass on what it reads to anyone.
        set(&state, agent.id, true, true).await;
        assert!(for_whom(&state, agent.id, bo).await);
        assert!(call(&state, &for_bo, "server_list", &json!({ "path": "/" })).await.is_ok());
        // Turned off, the next call is refused, whoever asks.
        set(&state, agent.id, false, true).await;
        assert!(call(&state, &for_ada, "server_list", &json!({ "path": "/" })).await.is_err());
        // Every call was recorded, newest first, with who asked and how it went.
        let calls = recent(&state, agent.id).await;
        let seen: Vec<(&str, Id, &str)> = calls.iter().map(|c| (c.tool.as_str(), c.asked_by, c.outcome.as_str())).collect();
        assert_eq!(seen[0], ("server_list", ada.id, &*calls[0].outcome));
        assert!(calls[0].outcome.starts_with("refused"));
        assert_eq!((seen[1].0, seen[1].1, seen[1].2), ("server_list", bo.id, "ok"));
        assert!(calls[2].outcome.starts_with("exit") && calls[2].asked_by == bo.id);
        assert_eq!((calls[3].outcome.as_str(), calls[3].arguments.as_str()), ("exit 0", "uptime"));
        assert!(calls[4].outcome.starts_with("refused"));
        assert_eq!(calls.len(), 5);
        // Through the agent's tools too.
        set(&state, agent.id, true, false).await;
        let calls_shared = crate::agent_tools::Calls::default();
        let listed = crate::agent_tools::call(&state, &for_ada, &calls_shared, "server_list", &json!({ "path": "/" })).await;
        assert!(listed.unwrap()["entries"].as_array().is_some_and(|e| !e.is_empty()));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_an_admin_sets_it() {
        let (state, data, users) = workspace("serverread-settings").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let access_of = |user: &User| {
            let user = user.clone();
            let state = state.clone();
            async move { Access { standing: crate::access::standing(&state.db, &user).await.unwrap(), me: user } }
        };
        let put_all = |access: Access, id: Id, on: bool, anyone: bool, terminals: bool| {
            edit(State(state.clone()), access, Path(id), Json(AgentServerRead { on, anyone, terminals, calls: Vec::new() }))
        };
        let put = |access: Access, id: Id, on: bool, anyone: bool| put_all(access, id, on, anyone, false);
        assert!(matches!(view(State(state.clone()), access_of(bo).await, Path(agent.id)).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(put(access_of(bo).await, agent.id, true, false).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(put(access_of(agent).await, agent.id, true, false).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(put(access_of(ada).await, bo.id, true, false).await, Err(ApiError::NotFound(_))));
        assert!(!granted(&state, agent.id).await);
        let now = put(access_of(ada).await, agent.id, true, true).await.unwrap().0;
        assert!(now.on && now.anyone && granted(&state, agent.id).await);
        let now = view(State(state.clone()), access_of(ada).await, Path(agent.id)).await.unwrap().0;
        assert!(now.on && now.anyone && now.calls.is_empty());
        let now = put(access_of(ada).await, agent.id, false, false).await.unwrap().0;
        assert!(!now.on && !granted(&state, agent.id).await);
        // Reading terminals without asking: an admin's alone too, and apart from reading the server.
        assert!(matches!(put_all(access_of(bo).await, agent.id, false, false, true).await, Err(ApiError::Forbidden(_))));
        assert!(!reads_terminals(&state, agent.id).await);
        let now = put_all(access_of(ada).await, agent.id, false, false, true).await.unwrap().0;
        assert!(now.terminals && !now.on && reads_terminals(&state, agent.id).await);
        // Whoever asks (what it may pass on to them is its own to check).
        assert!(reads_terminals_for(&state, agent, ada).await && reads_terminals_for(&state, agent, bo).await);
        assert!(put_all(access_of(ada).await, agent.id, false, true, true).await.unwrap().0.anyone);
        let now = put_all(access_of(ada).await, agent.id, false, true, false).await.unwrap().0;
        assert!(!now.terminals && !reads_terminals_for(&state, agent, ada).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn files_are_listed_and_read_but_never_secrets() {
        let (state, data, users) = workspace("serverread-files").await;
        set(&state, users[3].id, true, false).await;
        let ada = caller(&users, 0);
        let root = outside("files");
        std::fs::create_dir_all(root.join(".ssh")).unwrap();
        std::fs::write(root.join(".ssh/id_ed25519"), "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n").unwrap();
        std::fs::write(root.join("app.conf"), "name = web\npassword = hunter2\nport = 8080\n").unwrap();
        std::fs::write(root.join("notes.txt"), (1..=30).map(|n| format!("line {n}\n")).collect::<String>()).unwrap();
        std::fs::write(root.join("disguised.txt"), "x\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\n").unwrap();
        std::fs::write(root.join("program"), b"\x7fELF\0\0\0").unwrap();
        std::fs::write(root.join(".env"), "TOKEN=abc\n").unwrap();
        std::os::unix::fs::symlink(root.join(".ssh/id_ed25519"), root.join("innocent")).unwrap();
        let at = |name: &str| root.join(name).display().to_string();
        let tool = |name: &'static str, arguments: Value| {
            let (state, ada) = (state.clone(), ada.clone());
            async move { call(&state, &ada, name, &arguments).await }
        };
        // Listing shows names, kinds and links; secrets' names too, never their contents.
        let listed = tool("server_list", json!({ "path": root.display().to_string() })).await.unwrap();
        let names: Vec<&str> = listed["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, [".env", ".ssh", "app.conf", "disguised.txt", "innocent", "notes.txt", "program"]);
        let link = listed["entries"].as_array().unwrap().iter().find(|e| e["name"] == "innocent").unwrap();
        assert_eq!(link["kind"], "link");
        assert!(link["mode"].as_str().unwrap().starts_with("lrwx"));
        // Reading: by lines, secrets hidden.
        let read = tool("server_read", json!({ "path": at("notes.txt"), "offset": 10, "limit": 3 })).await.unwrap();
        assert_eq!(read["text"], "line 10\nline 11\nline 12\n");
        assert_eq!(read["more"], true);
        let read = tool("server_read", json!({ "path": at("app.conf") })).await.unwrap();
        assert_eq!(read["text"], "name = web\npassword = [redacted]\nport = 8080\n");
        // Never a secret: by place, by name, by a link to one, by what it holds; never a binary or a folder.
        for (path, why) in [
            (at(".ssh/id_ed25519"), "never read"),
            (at(".env"), "never read"),
            (at("innocent"), "never read"),
            (at("disguised.txt"), "private key"),
            (at("program"), "binary"),
            (root.display().to_string(), "folder"),
            (format!("{}/../etc/passwd", root.display()), "goes up"),
            ("etc/passwd".to_owned(), "full path"),
            ("/proc/self/environ".to_owned(), "never read"),
        ] {
            let refused = tool("server_read", json!({ "path": path })).await.unwrap_err();
            assert!(refused.contains(why), "{path}: {refused}");
        }
        // Nor the workspace's own folder, its database or its environment file.
        for path in [state.layout.database(), state.layout.environment(), data.join("anything")] {
            std::fs::write(&path, "x\n").unwrap_or_default();
            let refused = tool("server_read", json!({ "path": path.display().to_string() })).await.unwrap_err();
            assert!(refused.contains("workspace's own"), "{refused}");
        }
        // The same holds for what programs read.
        let refused = tool("server_run", run_args("tail", &["-n", "5", &at(".ssh/id_ed25519")])).await.unwrap_err();
        assert!(refused.contains("never read"), "{refused}");
        let refused = tool("server_run", run_args("head", &[&at("disguised.txt")])).await.unwrap_err();
        assert!(refused.contains("private key"), "{refused}");
        let ran = tool("server_run", run_args("head", &["-n", "2", &at("app.conf")])).await.unwrap();
        assert_eq!(ran["stdout"], "name = web\npassword = [redacted]\n");
        let ran = tool("server_run", run_args("grep", &["-rn", "BEGIN\\|TOKEN\\|password", &root.display().to_string()]))
            .await
            .unwrap();
        let found = ran["stdout"].as_str().unwrap();
        assert!(found.contains("app.conf:2:password = [redacted]"), "{found}");
        assert!(
            !found.contains("hunter2") && !found.contains(".ssh") && !found.contains(".env") && !found.contains("TOKEN=abc"),
            "{found}"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn programs_run_checked_and_their_secrets_are_hidden() {
        let (state, data, users) = workspace("serverread-run").await;
        set(&state, users[3].id, true, false).await;
        let ada = caller(&users, 0);
        for refused in [
            run_args("rm", &["-rf", "/tmp/x"]),
            run_args("find", &["/tmp", "-delete"]),
            run_args("tail", &["-f", "/etc/hostname"]),
            run_args("systemctl", &["restart", "polybius"]),
            run_args("journalctl", &["--vacuum-size=1G"]),
            json!({ "command": "ls", "args": "-la /" }),
        ] {
            assert!(call(&state, &ada, "server_run", &refused).await.is_err(), "{refused}");
        }
        let ran = call(&state, &ada, "server_run", &run_args("ls", &["/"])).await.unwrap();
        assert_eq!(ran["exit"], 0);
        assert!(ran["stdout"].as_str().unwrap().contains("etc"));
        // `env` is the server's own environment, its secrets hidden.
        // SAFETY: the tests set this variable only here, and read it through `env` only.
        unsafe { std::env::set_var("POLYBIUS_TEST_SECRET_TOKEN", "abc123") };
        let ran = call(&state, &ada, "server_run", &run_args("env", &[])).await.unwrap();
        let shown = ran["stdout"].as_str().unwrap();
        assert!(shown.contains("POLYBIUS_TEST_SECRET_TOKEN=[redacted]") && !shown.contains("abc123"), "{shown}");
        // Output is cut at its limit (the limit itself is tested in `exec`): a word says so.
        let ran = call(&state, &ada, "server_run", &run_args("find", &["/usr", "-maxdepth", "3"])).await.unwrap();
        assert!(ran["stdout"].as_str().unwrap().len() <= CAP);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A command in `dir`, which must succeed.
    fn sh(dir: &FsPath, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@x")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@x")
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    #[tokio::test]
    async fn git_reads_a_repository_and_its_settings_run_nothing() {
        let (state, data, users) = workspace("serverread-git").await;
        set(&state, users[3].id, true, false).await;
        UNSANDBOXED_GIT.store(true, std::sync::atomic::Ordering::SeqCst);
        let ada = caller(&users, 0);
        let root = outside("git");
        let repo = root.join("repo");
        let marker = root.join("ran");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "dev"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        sh(&repo, &["add", "a.txt"]);
        sh(&repo, &["commit", "-q", "-m", "first"]);
        // A repository whose settings would run programs: a filter on every file, a monitor, a pager, an external diff,
        // a text conversion, a hook.
        let touch = format!("touch {}", marker.display());
        for (key, value) in [
            ("filter.evil.clean", touch.as_str()),
            ("filter.evil.smudge", touch.as_str()),
            ("core.fsmonitor", touch.as_str()),
            ("core.pager", touch.as_str()),
            ("diff.external", touch.as_str()),
            ("diff.evil.textconv", touch.as_str()),
        ] {
            sh(&repo, &["config", key, value]);
        }
        std::fs::write(repo.join(".gitattributes"), "* filter=evil diff=evil\n").unwrap();
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::write(repo.join(".git/hooks/post-index-change"), format!("#!/bin/sh\n{touch}\n")).unwrap();
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        let repo_path = repo.display().to_string();
        for args in [
            vec!["-C", &repo_path, "status", "--short"],
            vec!["-C", &repo_path, "diff"],
            vec!["-C", &repo_path, "log", "-p", "-n", "1"],
            vec!["-C", &repo_path, "show", "HEAD"],
        ] {
            let ran = call(&state, &ada, "server_run", &run_args("git", &args)).await.unwrap();
            assert_eq!(ran["exit"], 0, "{args:?}: {ran}");
            assert!(!marker.exists(), "git ran a repository's program for {args:?}");
        }
        let ran = call(&state, &ada, "server_run", &run_args("git", &["-C", &repo_path, "log", "--format=%s"])).await.unwrap();
        assert_eq!(ran["stdout"], "first\n");
        let ran = call(&state, &ada, "server_run", &run_args("git", &["-C", &repo_path, "diff"])).await.unwrap();
        assert!(ran["stdout"].as_str().unwrap().contains("+two"), "{ran}");
        // Not a repository: refused before it could read files as `diff --no-index` does.
        let refused =
            call(&state, &ada, "server_run", &run_args("git", &["-C", &root.display().to_string(), "diff", "a", "b"]))
                .await
                .unwrap_err();
        assert!(refused.contains("not in a git repository"), "{refused}");
        // Nor where an agent may write, nor the workspace's own repositories.
        crate::db::set_setting(
            &state.db,
            &format!("agent_folders_{}", users[3].id),
            Some(&json!([{ "path": root.display().to_string(), "writable": true }]).to_string()),
        )
        .await
        .unwrap();
        let refused = call(&state, &ada, "server_run", &run_args("git", &["-C", &repo_path, "log"])).await.unwrap_err();
        assert!(refused.contains("an agent may write"), "{refused}");
        // Nothing there is read or searched from the server either (the agent could swap a folder for a link between
        // the check and the read): it is read in the agent's container.
        std::fs::write(root.join("note.txt"), "hello\n").unwrap();
        let note = root.join("note.txt").display().to_string();
        let refused = call(&state, &ada, "server_read", &json!({ "path": note })).await.unwrap_err();
        assert!(refused.contains("an agent may write"), "{refused}");
        let refused = call(&state, &ada, "server_run", &run_args("grep", &["-r", "hello", &root.display().to_string()]))
            .await
            .unwrap_err();
        assert!(refused.contains("an agent may write"), "{refused}");
        let inside = state.layout.channels();
        std::fs::create_dir_all(&inside).unwrap();
        let refused = call(&state, &ada, "server_run", &run_args("git", &["-C", &inside.display().to_string(), "log"]))
            .await
            .unwrap_err();
        assert!(refused.contains("workspace's own"), "{refused}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_sandbox_hides_secrets_and_writes_nowhere() {
        let root = outside("sandbox");
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::write(root.join("env"), "x").unwrap();
        std::fs::create_dir_all(root.join("ws/inner")).unwrap();
        let hidden = [root.join("env"), root.join("gone"), root.join("ws"), root.join("ws/inner")];
        let args: Vec<String> =
            sandbox_args(&hidden, FsPath::new("/srv/repo")).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let text = args.join(" ");
        assert!(text.starts_with("--ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run"), "{text}");
        for wanted in ["--unshare-pid", "--unshare-net", "--die-with-parent", "--new-session"] {
            assert!(args.iter().any(|a| a == wanted), "{wanted}");
        }
        let ws = root.join("ws").display().to_string();
        assert!(text.contains(&format!("--tmpfs {ws} --remount-ro {ws}")), "{text}");
        assert!(text.contains(&format!("--ro-bind /dev/null {}", root.join("env").display())), "{text}");
        assert!(!text.contains("gone") && !text.contains("inner"), "{text}");
        // A repository in /tmp stays there, read only.
        let args: Vec<String> =
            sandbox_args(&[], FsPath::new("/tmp/work/repo/src")).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.join(" ").contains("--tmpfs /tmp --tmpfs /run --ro-bind /tmp/work /tmp/work"), "{args:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn calls_are_shown_with_their_secrets_hidden() {
        let shown =
            shown_arguments("server_run", &run_args("grep", &["-r", "ghp_abcdefghijklmnopqrstuvwxyz0123456789", "/srv"]));
        assert_eq!(shown, "grep -r ghp_[redacted] /srv");
        assert_eq!(
            shown_arguments("server_run", &run_args("journalctl", &["--since", "1 hour ago"])),
            "journalctl --since '1 hour ago'"
        );
        assert_eq!(shown_arguments("server_read", &json!({ "path": "/var/log/x", "offset": 5 })), "/var/log/x offset=5");
    }
}
