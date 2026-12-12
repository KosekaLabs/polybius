//! The agent at work in the workspace. It lives in the workspace: asked in a channel or in a direct conversation, the
//! agent (Claude Code on the server) starts there, with the whole picture: the workspace's own instructions
//! (`AGENTS.md` at its root, read before anything else), and for each channel it is a member of the channel's
//! repository with its history (read only) and its own copy of it (`copies/<agent>@<place>` in the channel's folder,
//! named after the place its session's process began in, on the main branch), where it reads and changes files, runs
//! commands, builds and tests. What it commits then comes into the channels'
//! repositories (onto their main branch, merged if that moved meanwhile, else onto a branch of their own), told in each
//! channel like any push, and its answer is posted where it was asked. Only commits for someone who asked for the work
//! and may change the channel, authored by them or by the agent, come in so; any other waits on a branch of its own
//! for a head (see `authorship`); and a channel's history only ever grows. What was said there reaches it as a notice (who wrote, where, how many messages and when),
//! which it reads with its workspace tools (see `notices`). Every copy it has may be changed: each commit comes in only
//! for someone who asked for that work and may change the channel, else waits for a head (see `authorship`). It is
//! given the channels it is a member of (its access to a channel is its own membership), whoever asks: their copies,
//! repositories and data folders, no other channel's.
//!
//! It runs contained, by bubblewrap, in a fixed view of its own (see `view`): `/workspace` holds the above, the data
//! folders of its channels (see `channel_data`) beside them, and `/home/<agent>` its home (its
//! Claude Code sign-in, its memory, its caches, its own files); besides, it sees the system's programs, the Rust
//! toolchain and Node read only, and what the admin lets it reach (server folders, the graphics cards: see
//! `agent_access`), and nothing else of the server: not the workspace's database, keys, settings or command line, not
//! anyone's home. Every path it is told is its path in that view. Everything the agent could
//! leave behind in its folder (a link pointing elsewhere, a git hook or setting in a copy, a Claude Code setting) is
//! only ever acted on inside a container too: the server itself never follows a link in it, never runs git in it, and
//! takes its commits from a bundle. Claude Code's settings are the server's own, read only. The network is still the
//! server's (Claude and the package registries need it). It signs in on its own (`polybius agent sign-in`), so it never
//! uses anyone else's session; until then, or without bubblewrap, it only talks.
//!
//! Each agent works in its one session (see `session`), whichever place it is asked in: its harness's process kept
//! between messages, in copies of its own, beside the other agents'. A restart waits for all of it to reach a safe point
//! first, the conversations going on meanwhile (see `safe_point`).

use std::{
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{LazyLock, OnceLock},
    time::{Duration, Instant},
};

use polybius_protocol::{
    Channel, ChannelKind, Id, Message, User,
    words::{Value as Said, Words, counted, words},
};
use serde_json::Value;
use tokio::{io::AsyncWriteExt, sync::watch};

use crate::{
    AppState,
    agent_access::Mount,
    agents::{Agent, Backend},
    layout::Layout,
    repos::{Identity, is_object_id},
};

pub(crate) mod authorship;
mod designs;
mod lanes;
mod session;
pub(crate) mod signed;
#[cfg(debug_assertions)]
pub(crate) mod uncontained;
pub(crate) mod unmerged;
pub(crate) mod view;

pub(crate) use session::{
    Membership, OpenAsk, Queued, WAKE_UP, adopt_all, membership, no_longer_in, not_known_in, open_for, reviews_kept, sweep_keepers,
    taken_back, waking_for,
};
pub use session::{resident_told, resident_work};
#[cfg(test)]
pub(crate) use session::tests::OpenAsks;

/// The admin changed how long `agent`'s session may run: its session running has the new limit at once.
pub fn limit_changed(agent: Id, limit: Option<Duration>) {
    session::limit_changed(agent, limit);
}

/// Tells the session at work in `at` something of Polybius's own, for the agent alone (someone downloaded a file it
/// sent, see `downloads`): its turn under way takes it, or it begins one, whose answer, if it is only the word quiet,
/// posts nothing. Answers whether it was told (not when no session is at work there).
pub async fn tell_session(at: crate::jobs::Seat, text: &str) -> bool {
    session::note(at, text).await
}

/// Tells the agent `agent`'s session at work in `at` something for it alone, only into its turn under way (see
/// `session::into_turn`). Answers whether it went in.
pub async fn tell_turn(at: crate::jobs::Place, agent: Id, text: &str) -> bool {
    session::into_turn(crate::jobs::Seat::new(at, agent), text).await
}

/// Tells the agent `agent`'s session in `at` something it must hear, into its turn under way or with its next input
/// (see `session::note_for`). With no session of its live there, it is only kept for its `notices` tool (what it is
/// told as each turn begins says the same: its branches held, see `unmerged::told`).
pub async fn note_for(state: &AppState, at: crate::jobs::Place, agent: Id, asker: Id, text: &str) {
    if !session::note_for(crate::jobs::Seat::new(at, agent), text).await {
        crate::told::log(state, agent, asker, at, "told", text).await;
    }
}

/// Sends Polybius's own word for `asker` (following up their request of the message `request`, if any) in `channel`'s
/// place `at` into the agent's live session while it is at work, holding its place among the agents at work (see
/// `session::message_at_work`), logged as `kind` (`job` or `watch` for the agent's jobs and watches, see `agent_jobs`;
/// `note` otherwise). Answers whether it went in: an idle session is woken through `resident_told`, which waits for a
/// place first, as a person's request does.
pub async fn message_session_as(
    at: crate::jobs::Place,
    agent: Id,
    asker: &User,
    request: Option<Id>,
    channel: &Channel,
    text: &str,
    kind: &str,
) -> bool {
    session::message_at_work(crate::jobs::Seat::new(at, agent), channel, asker, request, text, kind).await.unwrap_or(false)
}

/// Tells every live session something of Polybius's own that concerns them all (the workspace's instructions changed):
/// those at work at once, the others with their next input (see `session::tell_all`).
/// Answers how many sessions it reaches.
pub async fn tell_every_session(text: &str) -> usize {
    session::tell_all(text).await
}

/// Tells every live session of the workspace `workspace`'s agents something of Polybius's own that concerns that
/// workspace alone (its instructions changed), as `tell_every_session` does. Answers how many sessions it reaches.
pub async fn tell_workspace_sessions(workspace: Id, text: &str) -> usize {
    session::tell_workspace(workspace, text).await
}

/// Tells the agent `agent`'s live session something of Polybius's own for it alone that needs no turn of its own (its
/// local system prompt changed): into its turn under way, or with its next input (see `session::tell_one`). Answers
/// how many sessions it reaches (none or one).
pub async fn tell_agent(agent: Id, text: &str) -> usize {
    session::tell_one(agent, text).await
}

/// The workspace's instructions for agents, at its root.
pub const INSTRUCTIONS: &str = "AGENTS.md";

/// What the agent is told of commands it cannot run itself (outside its container, on the server): it sends them as
/// runnable code blocks, which people copy, and an admin runs in a terminal with the block's Run button (see the web
/// client's `markdown::runnable`).
pub const RUNNABLE: &str = "A command you cannot run yourself (it needs the server outside your container: a service \
    restarted, a package or a toolchain installed, a setting of the system), send to the people as a runnable code block \
    (```sh), whole and ready to run as it is, saying what it does: people copy it, and an admin runs it with the \
    block's ▶ button, in their terminal on the server.";

/// Where a restart's wait for the agent stands (see `safe_point`).
#[derive(Clone, Copy, Default)]
struct Gate {
    /// A restart holds its safe point (or its wait reached its cap): no new piece of work starts, and the requests wait
    /// (they are kept, and run again after the restart if it comes first). While the restart only waits, they go on.
    paused: bool,
    /// The requests let in before, still starting: they are waited for too.
    starting: usize,
}

static GATE: LazyLock<watch::Sender<Gate>> = LazyLock::new(|| watch::Sender::new(Gate::default()));

/// Leave to start a piece of work, held until it shows as under way (its session counts the message): a restart waits
/// for it meanwhile.
pub(crate) struct Starting(());

impl Drop for Starting {
    fn drop(&mut self) {
        GATE.send_modify(|gate| gate.starting = gate.starting.saturating_sub(1));
    }
}

/// Leave to start a piece of work, unless a restart holds its safe point.
fn starting() -> Option<Starting> {
    let mut let_in = false;
    GATE.send_if_modified(|gate| {
        if gate.paused {
            return false;
        }
        gate.starting += 1;
        let_in = true;
        true
    });
    let_in.then_some(Starting(()))
}

/// Whether a restart holds its safe point: nothing new starts.
pub(crate) fn paused() -> bool {
    GATE.borrow().paused
}

/// Waits until no restart holds its safe point.
async fn unpaused() {
    let mut gate = GATE.subscribe();
    let _ = gate.wait_for(|gate| !gate.paused).await;
}

/// How a restart waits for the agent (see `safe_point`).
pub struct Wait {
    /// How long it waits for the agent to finish on its own.
    pub cap: Duration,
    /// What the sessions at work are told as it begins to wait, once each: a restart waits for them.
    pub note: String,
    /// Then how long the sessions still at work have, once told that the restart comes.
    pub last_call: Duration,
    /// What they are told.
    pub notice: String,
    /// How long the sessions have to close, their changes coming in, once the wait is over.
    pub closing: Duration,
    /// How often it looks.
    pub poll: Duration,
    /// The agents it waits for: every one, but in tests.
    pub among: fn(Id) -> bool,
}

/// Where a restart's wait stands, as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// The agent is at work in this many conversations.
    Working(usize),
    /// The wait reached its cap: the sessions still at work, this many, are told that the restart comes.
    LastCall(usize),
    /// The sessions close, their changes coming in.
    Closing,
}

/// A safe point to restart at, held while the guard lives: no piece of work runs or starts. If the restart does not
/// happen after all, dropping it lets the agent work again.
pub struct Quiet(());

impl Drop for Quiet {
    fn drop(&mut self) {
        GATE.send_modify(|gate| gate.paused = false);
    }
}

/// How many conversations the agent is at work in, among the places `among` takes: its resident sessions at work
/// (bringing their changes in included), and the requests let in and still starting.
fn at_work(among: fn(Id) -> bool) -> usize {
    GATE.borrow().starting + session::busy(among).len()
}

/// Waits for a safe point to restart at, and holds it. The wait holds only the restart, never the conversations: while
/// it waits, what is asked of the agent is taken and answered as usual. Each resident session at work is told once
/// (`note`) that a restart waits for it, to finish or commit what is under way and start nothing long. Once nothing is
/// at work (every turn answered, every background task done, every change brought in onto the main branch as usual),
/// the point is safe: from then on nothing new starts (the requests wait, kept, to run again after the restart), and
/// the sessions close. The wait has a cap: past it, nothing new starts either, and each session still at work is told
/// that the restart comes, to commit what is done and say where it stands, and has `last_call` more. Past that, it is
/// stopped: its commits come onto the main branch, what it left uncommitted onto a branch of its own, and what it was
/// asked runs again after the restart. `told` hears how the wait goes.
pub async fn safe_point(wait: &Wait, mut told: impl FnMut(Waiting)) -> Quiet {
    let mut shown = None;
    let mut tell = |now: Waiting| {
        if shown != Some(now) {
            shown = Some(now);
            told(now);
        }
    };
    let mut noted = std::collections::HashSet::new();
    let deadline = Instant::now() + wait.cap;
    let mut done = loop {
        if hold_if_idle(wait.among) {
            break true;
        }
        for at in session::busy(wait.among) {
            if !noted.contains(&at) && session::note(at, &wait.note).await {
                noted.insert(at);
            }
        }
        let working = at_work(wait.among);
        if working > 0 {
            tell(Waiting::Working(working));
        }
        if Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(wait.poll).await;
    };
    if !done {
        // Past the cap, nothing new starts: the restart comes soon.
        GATE.send_modify(|gate| gate.paused = true);
        let mut notified = 0;
        for at in session::busy(wait.among) {
            if session::last_call(at, &wait.notice).await {
                notified += 1;
            }
        }
        tracing::info!("The restart's wait reached its cap: {notified} of the agent's sessions are told it comes");
        tell(Waiting::LastCall(notified));
        let deadline = Instant::now() + wait.last_call;
        done = loop {
            if at_work(wait.among) == 0 {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(wait.poll).await;
        };
    }
    tell(Waiting::Closing);
    // The sessions their keepers hold are let go, at work or not: they live on through the restart, and the server back
    // from it takes them again (see `keeper`, `session::adopt_all`).
    let released = session::release_all(wait.among, wait.closing, RELEASED).await;
    if released > 0 {
        tracing::info!("{released} of the agent's sessions are let go for the restart, their keepers holding them on");
    }
    if done {
        session::retire_all(wait.among, wait.closing).await;
    } else {
        session::cut_all(wait.among, wait.closing).await;
    }
    Quiet(())
}

/// What a session its keeper holds is told as a restart lets it go, into its turn under way.
const RELEASED: &str = "A note from Polybius: Polybius restarts now. Your session lives on through it (your subagents and \
     background tasks too); for a few seconds your workspace tools do not answer, and Polybius tells you once it is back.";

/// Holds a safe point if nothing is at work (among the places `among` takes): from then on nothing new starts. A
/// request let in just before is seen, and then nothing is held. Answers whether it holds one.
fn hold_if_idle(among: fn(Id) -> bool) -> bool {
    if at_work(among) > 0 {
        return false;
    }
    GATE.send_modify(|gate| gate.paused = true);
    if at_work(among) == 0 {
        return true;
    }
    GATE.send_modify(|gate| gate.paused = false);
    false
}

/// The build slot's program: cargo, trunk and npm, each a name for it.
const BUILD_SLOT: &str = include_str!("work/build-slot.sh");

/// Makes the build slot ready: its programs, and its lock.
fn ready_tools(layout: &Layout) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tools = layout.build_slot();
    real_folders(layout.base_of(&tools), &tools)?;
    for name in ["cargo", "trunk", "npm"] {
        let path = tools.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(BUILD_SLOT) {
            std::fs::write(&path, BUILD_SLOT).map_err(|e| format!("could not write {}: {e}", path.display()))?;
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("could not make {} a program: {e}", path.display()))?;
    }
    let lock = layout.build_lock();
    if let Some(locks) = lock.parent() {
        real_folders(layout.base_of(locks), locks)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock)
        .map(drop)
        .map_err(|e| format!("could not make {}: {e}", lock.display()))
}

/// Bubblewrap, if the server has it: `POLYBIUS_BWRAP`, else in `/usr/bin` or `/bin`, else on the `PATH`. (A debug
/// build running agents uncontained, see `uncontained`, needs none: its name stands for it in the commands it reads.)
pub(crate) fn bubblewrap() -> Option<PathBuf> {
    let configured = std::env::var("POLYBIUS_BWRAP").ok().filter(|b| !b.trim().is_empty());
    let candidates = configured.map(PathBuf::from).into_iter().chain(["/usr/bin/bwrap", "/bin/bwrap"].map(PathBuf::from));
    let found = candidates.into_iter().find(|p| p.is_file()).or_else(|| which("bwrap"));
    #[cfg(debug_assertions)]
    if found.is_none() && uncontained::on() {
        return Some(PathBuf::from("bwrap"));
    }
    found
}

/// A contained command as it runs: as built, or, in a debug build running agents uncontained, its program run
/// directly (see `uncontained`).
pub(crate) fn as_run(command: tokio::process::Command) -> Result<tokio::process::Command, String> {
    #[cfg(debug_assertions)]
    if uncontained::on() {
        return uncontained::interpret(&command);
    }
    Ok(command)
}

/// What one of the system's top folders is (`/bin`, `/lib`…): a link (to where it points, as written), a real folder,
/// or nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Top {
    Link(PathBuf),
    Folder,
    Missing,
}

/// The system's top folders that hold programs and libraries beside `/usr`: links into it on most systems (a merged
/// `/usr`), real folders on others.
const TOPS: [&str; 6] = ["/bin", "/sbin", "/lib", "/lib64", "/lib32", "/libx32"];

/// What the top folder `path` is on this system.
fn top(path: &FsPath) -> Top {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::read_link(path).map_or(Top::Missing, Top::Link),
        Ok(meta) if meta.is_dir() => Top::Folder,
        _ => Top::Missing,
    }
}

/// How a container shows the system's top folders, as the system has them (`look`: what each is): each link made
/// again as it is, each real folder bound read only.
fn tops_args(look: impl Fn(&FsPath) -> Top) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    for path in TOPS {
        match look(FsPath::new(path)) {
            Top::Link(to) => args.extend(["--symlink".into(), to.into_os_string(), path.into()]),
            Top::Folder => args.extend(["--ro-bind".into(), path.into(), path.into()]),
            Top::Missing => {}
        }
    }
    args
}

/// Where systemd-resolved keeps the name resolver's files (and its socket).
const RESOLVED: &str = "/run/systemd/resolve";

/// The name resolver's files a container needs for the network, beside `/etc` (bound whole): systemd-resolved's folder
/// if it is there (`resolved`), and the file `/etc/resolv.conf` leads to (`target`, where it really is) when that is
/// elsewhere, outside `/etc` and `/usr`; nothing else of `/run`, where the Docker socket and the like are.
fn resolver_args(resolved: bool, target: Option<PathBuf>) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if resolved {
        args.extend(["--ro-bind".into(), RESOLVED.into(), RESOLVED.into()]);
    }
    if let Some(target) = target
        && !(resolved && target.starts_with(RESOLVED))
        && !target.starts_with("/etc")
        && !target.starts_with("/usr")
    {
        args.extend(["--ro-bind".into(), target.clone().into_os_string(), target.into_os_string()]);
    }
    args
}

/// The name resolver's files on this system, for a container (see `resolver_args`).
fn resolver() -> Vec<std::ffi::OsString> {
    let target = std::fs::canonicalize("/etc/resolv.conf").ok().filter(|t| t.is_file());
    resolver_args(FsPath::new(RESOLVED).is_dir(), target)
}

/// The system's trees every container shows read only: `/usr`, `/etc`, and the top folders beside them (`TOPS`), bound
/// where they are real folders.
const SYSTEM_TREES: [&str; 8] = ["/usr", "/etc", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/libx32"];

/// Polybius's own folders on this machine (its data, its program, its settings, its caches, its logs and sockets),
/// as `hide_from_containers` was given them at the start, each as given and with its links resolved.
static OWN_FOLDERS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Tells every container the server starts from now on which folders are Polybius's own, so that those lying in a tree
/// of the system a container shows (`/etc/polybius`, with the server's settings and secrets, in `/etc`) show empty
/// there (see `hidden_args`). Called once, at the start; later calls change nothing.
pub fn hide_from_containers(layout: &Layout) {
    let mut own = Vec::new();
    for folder in layout.hidden_folders() {
        if let Ok(real) = std::fs::canonicalize(&folder)
            && real != folder
        {
            own.push(real);
        }
        own.push(folder);
    }
    let _ = OWN_FOLDERS.set(own);
}

/// How a container hides Polybius's own folders (`own`) that lie in a tree of the system it shows read only (see
/// `trees`, the system's: `SYSTEM_TREES`; `/etc/polybius` in `/etc`, say): an empty folder of its own over each that is there (`exists`).
/// Those elsewhere are never shown in the first place.
fn hidden_args(own: &[PathBuf], trees: &[&str], exists: impl Fn(&FsPath) -> bool) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let mut seen: Vec<&PathBuf> = Vec::new();
    for folder in own {
        let shown = trees.iter().any(|tree| folder.starts_with(tree) && folder.as_path() != FsPath::new(tree));
        if shown && exists(folder) && !seen.contains(&folder) {
            seen.push(folder);
            args.extend(["--tmpfs".into(), folder.clone().into_os_string()]);
        }
    }
    args
}

/// Polybius's own folders hidden in a container (see `hidden_args`), as the server was told of them.
fn hidden() -> Vec<std::ffi::OsString> {
    hidden_args(OWN_FOLDERS.get().map_or(&[], Vec::as_slice), &SYSTEM_TREES, |folder| folder.is_dir())
}

/// A system program for the containers, where this system has it: in `/usr/bin` or `/bin` (`/bin` first for the
/// shell), else in `/usr/local/bin`, else its bare name, which the container's `PATH` finds.
fn system_program(name: &str) -> String {
    system_program_in(name, |path| path.is_file())
}

/// `system_program`, with `exists` saying which programs the system has.
fn system_program_in(name: &str, exists: impl Fn(&FsPath) -> bool) -> String {
    let folders = if name == "sh" { ["/bin", "/usr/bin", "/usr/local/bin"] } else { ["/usr/bin", "/bin", "/usr/local/bin"] };
    folders
        .iter()
        .map(|folder| format!("{folder}/{name}"))
        .find(|path| exists(FsPath::new(path)))
        .unwrap_or_else(|| name.to_owned())
}

/// Makes sure every folder from `base` (one of the workspace's own folders, its root say) down to `path` is a real
/// folder: a link (or a file) the agent left in its place is removed, never followed, and the folder made. The agent
/// runs only inside a container that ends with it, so nothing changes these between this check and their use.
pub(crate) fn real_folders(base: &FsPath, path: &FsPath) -> Result<(), String> {
    let relative = path.strip_prefix(base).map_err(|_| format!("{} is outside the workspace", path.display()))?;
    let mut at = base.to_path_buf();
    for part in relative.components() {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => continue,
            Ok(_) => std::fs::remove_file(&at).map_err(|e| format!("could not clear {}: {e}", at.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not look at {}: {e}", at.display())),
        }
        std::fs::create_dir(&at).map_err(|e| format!("could not make {}: {e}", at.display()))?;
    }
    Ok(())
}

/// Makes the agent's folders real, with the places in its home its container shows its proposals, its own files and
/// its inbox at, and writes the server's settings for Claude Code.
fn ready_folders(layout: &Layout) -> Result<(), String> {
    let home = layout.agent_home();
    for folder in layout.agent_folders() {
        real_folders(layout.root(), &folder)?;
    }
    // (Made here, so bubblewrap never makes one through a link the agent left in its place.)
    for shown in ["proposals", "tmp", "inbox", ".codex", ".gemini"] {
        real_folders(layout.root(), &home.join(shown))?;
    }
    let config = layout.claude_config();
    if config.starts_with(layout.agent()) {
        real_folders(layout.root(), &config)?;
    }
    // The settings Claude Code works with are the server's, read only in the container, so nothing the agent does
    // carries a hook or a helper over to the next piece of work: they hold only the hook that asks before each subagent.
    std::fs::write(layout.claude_settings(), crate::harness::claude_code::settings())
        .map_err(|e| format!("could not write the agent's settings: {e}"))
}

/// A container's beginning: the system read only, a private `/tmp`, nothing shared with the server (not even the
/// network, unless `network`), and an empty environment. The caller adds the folders it needs, the environment (after
/// this), and the program.
fn jail(bwrap: &FsPath, network: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(bwrap);
    command.args(["--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"]);
    // (The name resolver's files, for the network.)
    if network {
        command.args(resolver());
    }
    command.args(tops_args(top));
    // (Polybius's own settings, should they lie in /etc, are never seen.)
    command.args(hidden());
    command.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    command.args(["--unshare-all", "--die-with-parent", "--new-session"]);
    if network {
        command.arg("--share-net");
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    crate::processes::hold_to_little(&mut command);
    command
}

/// The headless browser the agents browse with (`chrome`, in its own folder; see `browser`), contained: the system read
/// only, the network, and its profile (`profile`) the one folder it may write, nothing else of the server's. (The
/// container is its sandbox: the browser's own needs namespaces of its own, which a container does not nest.)
pub(crate) fn browser(chrome: &FsPath, profile: &FsPath) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let mut command = jail(&bwrap, true);
    if let Some(folder) = chrome.parent() {
        command.arg("--ro-bind").arg(folder.as_os_str()).arg(folder.as_os_str());
    }
    command.arg("--bind").arg(profile.as_os_str()).arg(profile.as_os_str());
    command.args(["--clearenv", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin", "--setenv", "LANG", "C.UTF-8"]);
    command.arg("--setenv").arg("HOME").arg(profile.as_os_str());
    command.arg(chrome.as_os_str());
    Ok(command)
}

/// A tool's version tried in a container as the agents' containers run it (see `tools::refresh`): the system read
/// only, no network, the tools in `shown` bound where containers show them, and its program run for its version (`at`:
/// its folder where the container shows it).
pub(crate) fn tool_check(
    shown: &[crate::tools::Given],
    tool: &crate::tools::Tool,
    version: &str,
    at: &FsPath,
) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let (program, asked, env) = crate::tools::check_program(tool, version, Some(at))?;
    let mut command = jail(&bwrap, false);
    for given in shown {
        for (host, inside) in &given.binds {
            command.arg("--ro-bind").arg(host.as_os_str()).arg(inside.as_os_str());
        }
    }
    let path: Vec<PathBuf> =
        shown.iter().flat_map(|given| given.path.iter().cloned()).chain(["/usr/bin", "/bin"].map(PathBuf::from)).collect();
    command.args(["--clearenv", "--setenv", "HOME", "/tmp", "--setenv", "LANG", "C.UTF-8"]);
    command.arg("--setenv").arg("PATH").arg(std::env::join_paths(path).unwrap_or_default());
    for (key, value) in shown.iter().flat_map(|given| given.env.iter()).chain(env.iter()) {
        command.arg("--setenv").arg(key).arg(value);
    }
    command.arg(program.as_os_str()).args(asked);
    Ok(command)
}

/// The whole app tried in a real browser before an update installs it (`test`, the build's
/// `crates/web/tests/e2e/app.test.mjs`): Node (`node`, its folder), the agents' headless browser (`chrome`), the new
/// server (`binary`) and web client (`site`), all read only, contained with a private `/tmp` for their data and what a
/// failure shows. With the network: the test's call joins two pages by WebRTC, which never uses the loopback (Chrome
/// leaves it out of the networks it looks through), so without a network the pages find no way to each other. (Its
/// server listens on the loopback alone, and is given no ICE servers.)
pub(crate) fn browser_test(
    node: &FsPath,
    chrome: &FsPath,
    test: &FsPath,
    binary: &FsPath,
    site: &FsPath,
) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let mut command = jail(&bwrap, true);
    for folder in [Some(node), chrome.parent(), test.parent(), binary.parent(), Some(site)].into_iter().flatten() {
        command.arg("--ro-bind").arg(folder.as_os_str()).arg(folder.as_os_str());
    }
    command.args(["--chdir", "/tmp", "--clearenv", "--setenv", "LANG", "C.UTF-8", "--setenv", "HOME", "/tmp"]);
    command.arg("--setenv").arg("PATH").arg(format!("{}:/usr/local/bin:/usr/bin:/bin", node.join("bin").display()));
    command.args(["--setenv", "POLYBIUS_E2E_OUT", "/tmp", "--setenv", "POLYBIUS_E2E_RUN_S", "840", "--setenv", "POLYBIUS_E2E_QUIET_S", "60"]);
    command.arg("--setenv").arg("POLYBIUS_SERVER").arg(binary.as_os_str());
    command.arg("--setenv").arg("POLYBIUS_WEB").arg(site.as_os_str());
    command.arg("--setenv").arg("POLYBIUS_BROWSER").arg(chrome.as_os_str());
    command.arg(node.join("bin/node").as_os_str()).arg(test.as_os_str());
    Ok(command)
}

/// Claude Code, contained, with the agent `agent`'s home (its username; `layout` is for it, see `agents::state_for`) as
/// its container shows it (see `view::signing_in`), and the server's settings for Claude Code over its own, read only:
/// for `auth status` and `auth login`.
pub fn claude_with_folder(bin: &str, layout: &Layout, agent: &str, args: &[&str]) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let claude = crate::harness::claude_code::program(bin)?;
    ready_folders(layout)?;
    let mut command = jail(&bwrap, true);
    if let Some(versions) = claude.parent() {
        command.arg("--ro-bind").arg(versions.as_os_str()).arg(versions.as_os_str());
    }
    let (binds, home, config) = view::signing_in(layout, agent);
    for bind in &binds {
        command.args(bind.args());
    }
    command.args(["--clearenv", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin"]);
    command.arg("--setenv").arg("HOME").arg(home.as_os_str()).arg("--setenv").arg("CLAUDE_CONFIG_DIR").arg(config.as_os_str());
    command.args(["--setenv", "DISABLE_AUTOUPDATER", "1", "--setenv", "LANG", "C.UTF-8"]);
    // (No browser on a server: signing in prints Claude's page instead.)
    command.arg("--setenv").arg("BROWSER").arg(system_program("false"));
    command.arg(claude.as_os_str()).args(args);
    as_run(command)
}

/// A bridged harness's own program (Codex's, Antigravity's: see `harness::bridge`), contained as Claude Code is for
/// signing in (`claude_with_folder`): in the agent's own home, where it keeps its sign-in, with no browser to open.
pub fn harness_with_home(
    layout: &Layout,
    agent: &str,
    kind: crate::harness::Kind,
    args: &[&str],
) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let program = crate::harness::bridge::program_or_install(layout, kind)?;
    ready_folders(layout)?;
    let mut command = jail(&bwrap, true);
    if let Some(folder) = program.parent() {
        command.arg("--ro-bind").arg(folder.as_os_str()).arg(folder.as_os_str());
    }
    let (binds, home, _) = view::signing_in(layout, agent);
    for bind in &binds {
        command.args(bind.args());
    }
    command.args(["--clearenv", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin"]);
    command.arg("--setenv").arg("HOME").arg(home.as_os_str()).args(["--setenv", "LANG", "C.UTF-8"]);
    command.arg("--setenv").arg("BROWSER").arg(system_program("false"));
    command.arg(program.as_os_str()).args(args);
    as_run(command)
}

/// Claude Code, contained as for signing in (see `claude_with_folder`), for an import of the agent `agent`'s old memory
/// file (see `memory::import`): its memory files shown empty (its own and those set aside: the part it sorts is given
/// in what it is asked), its workspace tools (this program, read only, and their socket), in an empty folder of its
/// own (so no project's settings or instructions apply), its input given.
pub(crate) fn claude_for_memory_import(
    bin: &str,
    layout: &Layout,
    agent: &str,
    tools: &crate::agent_tools::Tools,
    args: &[&str],
) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let claude = crate::harness::claude_code::program(bin)?;
    ready_folders(layout)?;
    let mut command = jail(&bwrap, true);
    if let Some(versions) = claude.parent() {
        command.arg("--ro-bind").arg(versions.as_os_str()).arg(versions.as_os_str());
    }
    let (binds, home, config) = view::signing_in(layout, agent);
    for bind in &binds {
        command.args(bind.args());
    }
    let mut hidden = vec![crate::memory::session::FILE.to_owned()];
    hidden.extend(
        crate::memory::session::set_aside_files(&layout.claude_config())
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
    );
    for name in hidden {
        command.arg("--ro-bind").arg("/dev/null").arg(config.join(name).as_os_str());
    }
    command.arg("--ro-bind").arg(tools.program().as_os_str()).arg(crate::approvals::RELAY_IN_CONTAINER);
    tools.bind(&mut command);
    command.args(["--chdir", "/tmp"]);
    command.args(["--clearenv", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin"]);
    command.arg("--setenv").arg("HOME").arg(home.as_os_str()).arg("--setenv").arg("CLAUDE_CONFIG_DIR").arg(config.as_os_str());
    command.args(["--setenv", "DISABLE_AUTOUPDATER", "1", "--setenv", "LANG", "C.UTF-8"]);
    command.arg(claude.as_os_str()).args(args);
    let mut command = as_run(command)?;
    command.stdin(Stdio::piped());
    Ok(command)
}

/// Whether the agent `agent` (its username; `layout` is for it) is signed in to Claude on its own (`claude auth status`
/// in its folder, contained).
pub async fn signed_in(bin: &str, layout: &Layout, agent: &str) -> bool {
    auth_status(bin, layout, agent).await.is_some_and(|s| s["loggedIn"] == true)
}

/// The address of the Claude account the agent `agent` is signed in to (`layout` is for it), as Claude Code says it.
pub async fn claude_account(bin: &str, layout: &Layout, agent: &str) -> Option<String> {
    let status = auth_status(bin, layout, agent).await.filter(|s| s["loggedIn"] == true)?;
    status["email"].as_str().map(str::trim).filter(|e| !e.is_empty()).map(str::to_owned)
}

/// Claude Code's word on the agent's sign-in (`auth status --json`), if it gave one.
async fn auth_status(bin: &str, layout: &Layout, agent: &str) -> Option<Value> {
    let mut command = claude_with_folder(bin, layout, agent, &["auth", "status", "--json"]).ok()?;
    match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(output)) => serde_json::from_slice::<Value>(&output.stdout).ok(),
        _ => None,
    }
}

/// Whether the agent `agent` (its username; `layout` is for it) is signed in to the account of the harness `kind`
/// (Claude Code's `bin` for Claude): Claude Code's and Codex's own word for it (`auth status`, `login status`), and
/// for Antigravity whether it lists its models (which it refuses to anyone not signed in).
pub async fn signed_in_to(kind: crate::harness::Kind, bin: &str, layout: &Layout, agent: &str) -> bool {
    use crate::harness::Kind;
    let asked: &[&str] = match kind {
        Kind::ClaudeCode | Kind::Polybius => return signed_in(bin, layout, agent).await,
        Kind::Codex => &["login", "status"],
        Kind::Antigravity => &["models"],
    };
    // (Antigravity asks Google: its answer is kept a while, so a turn does not wait for it each time it starts, and
    // one that could not be had, Google out of reach, is the last known. Keyed by the agent's own home and harness so
    // workspaces sharing an agent handle, or switching between Codex and Antigravity, never collide.)
    let key = (layout.agent_home(), kind);
    let kept = SIGNED_IN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).copied();
    if kind == Kind::Antigravity
        && let Some((yes, at)) = kept
        && at.elapsed() < Duration::from_secs(if yes { 10 * 60 } else { 60 })
    {
        return yes;
    }
    let Ok(mut command) = harness_with_home(layout, agent, kind, asked) else { return false };
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    let yes = match tokio::time::timeout(Duration::from_secs(30), command.status()).await {
        Ok(Ok(status)) => status.success(),
        _ => return kind == Kind::Antigravity && kept.is_some_and(|(yes, _)| yes),
    };
    if kind == Kind::Antigravity {
        SIGNED_IN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key, (yes, std::time::Instant::now()));
    }
    yes
}

/// What Antigravity last said of each agent's sign-in (by the agent's own home on disk and harness), and when.
static SIGNED_IN: LazyLock<std::sync::Mutex<std::collections::HashMap<SignedInKey, (bool, std::time::Instant)>>> =
    LazyLock::new(Default::default);

/// An agent, for `SIGNED_IN`: its own home folder (unique per workspace and agent) and harness kind.
type SignedInKey = (PathBuf, crate::harness::Kind);

/// Forgets what was last known of the agent's sign-in (it just signed in, or out).
fn forget_signed_in(layout: &Layout) {
    let home = layout.agent_home();
    SIGNED_IN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(h, _), _| h != &home);
}

/// What a sign-in shows the admin: the page to open, and, for Codex, the code to enter there (the others give a code
/// on their page, to paste back).
pub struct SignInPage {
    pub url: String,
    pub code: Option<String>,
}

/// The page a harness's sign-in gives, in what it said so far: Claude's, Google's (Antigravity), or OpenAI's with its
/// one-time code (Codex's device sign-in).
fn sign_in_page(kind: crate::harness::Kind, said: &str) -> Option<SignInPage> {
    use crate::harness::Kind;
    let said = crate::deploy::plain(said);
    let link = |marks: &[&str]| {
        said.split_whitespace().find(|w| w.starts_with("https://") && marks.iter().any(|m| w.contains(m))).map(str::to_owned)
    };
    match kind {
        Kind::Codex => {
            let url = link(&["auth.openai.com"])?;
            let code = said.split_whitespace().find(|w| {
                let parts: Vec<&str> = w.split('-').collect();
                parts.len() == 2
                    && parts.iter().all(|p| p.len() >= 4 && p.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
            })?;
            Some(SignInPage { url, code: Some(code.to_owned()) })
        }
        Kind::Antigravity => link(&["accounts.google.com"]).map(|url| SignInPage { url, code: None }),
        Kind::ClaudeCode | Kind::Polybius => link(&["oauth/authorize"]).map(|url| SignInPage { url, code: None }),
    }
}

/// A sign-in under way from the settings: the harness waiting for the code from its page (or, Codex, for the code it
/// gave to be entered there), what it said, and when it began (it is given up after ten minutes).
struct SigningIn {
    child: tokio::process::Child,
    said: std::sync::Arc<std::sync::Mutex<String>>,
    began: std::time::Instant,
    kind: crate::harness::Kind,
}

/// The sign-ins under way, one per agent at most.
static SIGNING_IN: LazyLock<tokio::sync::Mutex<std::collections::HashMap<Id, SigningIn>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));

/// Starts signing the agent `agent` in from the settings, to the account of its harness `kind`: the harness's own
/// sign-in, contained, in the agent's folder (`layout` is for it; Claude Code's `bin` for Claude). Answers the page
/// where an admin signs in: Claude's and Google's give a code that `finish_sign_in` passes on; OpenAI's takes the code
/// Codex gave, which this answers too. Polybius never keeps a code nor sees what the harness keeps.
pub async fn start_sign_in(kind: crate::harness::Kind, bin: &str, layout: &Layout, agent: &User) -> Result<SignInPage, String> {
    use crate::harness::Kind;
    let name = kind.name();
    let mut held = SIGNING_IN.lock().await;
    if let Some(mut old) = held.remove(&agent.id) {
        let _ = old.child.kill().await;
    }
    let mut command = match kind {
        Kind::Codex => harness_with_home(layout, &agent.username, kind, &["login", "--device-auth"])?,
        Kind::Antigravity => harness_with_home(layout, &agent.username, kind, &["acp", "--login"])?,
        Kind::ClaudeCode | Kind::Polybius => claude_with_folder(bin, layout, &agent.username, &["auth", "login"])?,
    };
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| format!("{name} could not be started: {e}"))?;
    let said = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    for stream in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        child.stderr.take().map(|s| Box::new(s) as _),
    ]
    .into_iter()
    .flatten()
    {
        let said = said.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stream.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let mut text = said.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if text.len() < 64 * 1024 {
                    text.push_str(&String::from_utf8_lossy(&buffer[..n]));
                }
            }
        });
    }
    // The page comes within seconds.
    let began = std::time::Instant::now();
    loop {
        let found = sign_in_page(kind, &said.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if let Some(page) = found {
            held.insert(agent.id, SigningIn { child, said, began, kind });
            return Ok(page);
        }
        if began.elapsed() > Duration::from_secs(30) || child.try_wait().ok().flatten().is_some() {
            let _ = child.kill().await;
            let text = crate::deploy::plain(&said.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            let last = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no answer").to_owned();
            return Err(format!("{name} did not give a sign-in page ({last})"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Finishes the agent `agent`'s sign-in under way: with the code from Claude's or Google's page, passed on; for Codex,
/// once its code was entered on OpenAI's page (no code is needed then), waiting for Codex to see it.
pub async fn finish_sign_in(bin: &str, layout: &Layout, agent: &User, code: &str) -> Result<(), String> {
    use crate::harness::Kind;
    let code = code.trim();
    // (Taken out of the sign-ins under way, so another agent's is never held up while this one ends.)
    let Some(mut signing) = SIGNING_IN.lock().await.remove(&agent.id) else {
        return Err("No sign-in is under way: start again.".into());
    };
    let kind = signing.kind;
    let (name, account) = (kind.name(), kind.account().unwrap_or("its account"));
    if signing.began.elapsed() > Duration::from_secs(10 * 60) {
        let _ = signing.child.kill().await;
        return Err("The sign-in waited too long: start again.".into());
    }
    if kind == Kind::Codex {
        // Codex signs in by itself once its code is entered on OpenAI's page: not yet, it goes on waiting.
        let ended = tokio::time::timeout(Duration::from_secs(15), signing.child.wait()).await;
        match ended {
            Err(_) => {
                SIGNING_IN.lock().await.insert(agent.id, signing);
                return Err("Codex has not been signed in yet: enter its code on OpenAI's page, then Finish.".into());
            }
            Ok(Ok(status)) if status.success() => {}
            Ok(_) => return Err(format!("Codex was not signed in ({}): start again.", last_said(&signing.said))),
        }
    } else {
        if code.is_empty() || code.len() > 4096 || code.chars().any(|c| c.is_control() || c.is_whitespace()) {
            SIGNING_IN.lock().await.insert(agent.id, signing);
            return Err(format!("That is not a code from {account}'s page."));
        }
        let Some(mut stdin) = signing.child.stdin.take() else { return Err(format!("{name} stopped listening: start again.")) };
        stdin.write_all(format!("{code}\n").as_bytes()).await.map_err(|e| format!("{name} stopped listening ({e})"))?;
        drop(stdin);
        let ended = tokio::time::timeout(Duration::from_secs(90), signing.child.wait()).await;
        if !matches!(ended, Ok(Ok(status)) if status.success()) {
            let _ = signing.child.kill().await;
            return Err(format!("{account} did not take the code ({}): start again.", last_said(&signing.said)));
        }
    }
    forget_signed_in(layout);
    if signed_in_to(kind, bin, layout, &agent.username).await {
        Ok(())
    } else {
        Err(format!("{name} finished, but the agent is not signed in: start again."))
    }
}

/// The last line a sign-in said, but its page's address.
fn last_said(said: &std::sync::Mutex<String>) -> String {
    let text = crate::deploy::plain(&said.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    text.lines().map(str::trim).rfind(|l| !l.is_empty() && !l.starts_with("https://")).unwrap_or("no answer").to_owned()
}

/// Gives up the agent `agent`'s sign-in under way.
pub async fn cancel_sign_in(agent: Id) {
    if let Some(mut signing) = SIGNING_IN.lock().await.remove(&agent) {
        let _ = signing.child.kill().await;
    }
}

/// Signs the agent `agent` (its username; `layout` is for it) out of its harness `kind`'s account (Claude Code's
/// `auth logout`, Codex's `logout`, contained). Antigravity has no way to sign out headless.
pub async fn sign_out(kind: crate::harness::Kind, bin: &str, layout: &Layout, agent: &str) -> Result<(), String> {
    use crate::harness::Kind;
    let mut command = match kind {
        Kind::ClaudeCode | Kind::Polybius => claude_with_folder(bin, layout, agent, &["auth", "logout"])?,
        Kind::Codex => harness_with_home(layout, agent, kind, &["logout"])?,
        Kind::Antigravity => return Err("Antigravity cannot be signed out from here".into()),
    };
    let done = tokio::time::timeout(Duration::from_secs(30), command.output()).await;
    forget_signed_in(layout);
    match done {
        Ok(Ok(_)) if !signed_in_to(kind, bin, layout, agent).await => Ok(()),
        _ => Err(format!("{} could not sign the agent out", kind.name())),
    }
}

/// Why the agent cannot work in the workspace, if it cannot: its harness, bubblewrap, or its sign-in (`state` is the
/// workspace as the agent works in it, see `agents::state_for`).
pub async fn unable(state: &AppState, agent: &Agent) -> Option<String> {
    let me = crate::harness::setting::agent_id(&state.db, &agent.username).await;
    let choice = crate::harness::setting::of(&state.db, me).await;
    let kind = choice.kind();
    let bin = match &agent.backend {
        Backend::ClaudeCode { bin, .. } => bin.as_str(),
        _ if kind == crate::harness::Kind::ClaudeCode => {
            return Some("I only work in the repositories through Claude Code on the server, which is not how I am set up".into());
        }
        _ => "",
    };
    if bubblewrap().is_none() {
        return Some("the server has no bubblewrap to contain me, so I may not run anything on it".into());
    }
    // Through Polybius's own harness, its provider and model, not an account's sign-in.
    if kind == crate::harness::Kind::Polybius {
        return crate::harness::native::unable(state, me, &choice).await;
    }
    if crate::harness::bridge::tool_of(kind).is_some()
        && let Err(missing) = crate::harness::bridge::program_or_install(&state.layout, kind)
    {
        return Some(missing);
    }
    if !signed_in_to(kind, bin, &state.layout, &agent.username).await {
        let account = kind.account().unwrap_or("its account");
        return Some(format!("I am not signed in to {account} on my own yet: the admin does it in the settings (Agent)"));
    }
    None
}

/// A channel's repository as the agent works in it: its copy, the main branch, and the commit the work starts from.
struct Copy {
    channel: Channel,
    /// The channel's hosted repository, which the copy is made from (read only in the container).
    repo: PathBuf,
    /// Where the copy is on the server.
    path: PathBuf,
    /// Its name (`view::name`): where the agent sees it (`view::copy`), a resident session's own copy too, and its
    /// shared copy's name on the server (`Layout::copy`).
    name: String,
    main: String,
    base: String,
    /// Whether the copy may be changed, and what is committed there comes in (each commit checked for whom it is, see
    /// `authorship`): every copy of a piece of work; not a shared copy shown as it is, nor one held for a head.
    writable: bool,
    /// Who the work in it is for, as git's author of what is committed there (the agent is the committer): whoever
    /// asked, named in the copy's git settings (see `sign`). None when no person asked (a scheduled wake-up): the agent's
    /// commits are its own then.
    author: Option<Identity>,
    /// That person's account: whose name, besides the agent's, the commits brought in from it may carry (see
    /// `authorship`).
    asked_for: Option<User>,
    /// Everyone the work in it is for, by id: whoever asked this piece of work (a scheduled look's person too), or, in
    /// a resident session, each person whose request was open during the turns that made what comes in (since all its
    /// copies held last came in: see `session::Handle::askers`). A commit's `Asked-by:` line must name one of them (or
    /// the agent), and one naming no one is for the only one, if there is only one (see `authorship`).
    askers: Vec<Id>,
    /// Whether the agent's commits for them come in as theirs (see `signed`): work a person asked for by a message,
    /// not a scheduled look nor what Polybius told the agent, whose commits are the agent's own.
    in_their_name: bool,
    /// The place the work in it was asked in, if known: a branch its commits go onto is kept with it (see `unmerged`).
    place: Option<crate::jobs::Place>,
    /// The resident session whose own copy it is, by its place (none: the shared copy). See `Layout::copy_of`.
    own: Option<crate::jobs::Place>,
}

/// How people's messages reach the agent when it has its workspace tools (see `notices`), as its instructions say.
const NOTICES: &str = ". Messages from people reach you as notices, never as what they say: a notice says who wrote, where, \
     how many new messages there are and when, with the arguments of your workspace tool `read` that read them (`new` \
     true: only what is new there since you last read it, your own messages included, oldest first, with their files). \
     Read them with `read`, then answer in the place the notice names. When a notice comes while you are working, read \
     it at once and acknowledge it there at once (a short message saying you saw it and what you will do), then go back \
     to your work. Polybius's own words (your scheduled wake-ups, a restart coming, approvals, reminders) come as they are.";

/// What the agent's session is told (`tools`: what it is told about its workspace tools, if it has them: people's
/// messages then come as notices).
#[allow(clippy::too_many_arguments)]
fn instructions(
    agent: &Agent,
    workspace: &str,
    own: &Identity,
    copies: &[Copy],
    view: &view::View,
    heads: &str,
    tools: Option<String>,
    memory: Option<String>,
) -> String {
    let listed: Vec<String> = copies
        .iter()
        .map(|c| {
            let rights = if c.writable { "" } else { ", read only for this request" };
            // (Each where the container shows it.)
            let copy = view.shown(&c.path).unwrap_or_else(|| view::copy(&c.name));
            let repository = view.shown(&c.repo).unwrap_or_else(|| view::repository(&c.name));
            format!(
                "- #{}: {}, on its main branch {} (its repository {}){rights}",
                c.channel.name,
                copy.display(),
                c.main,
                repository.display()
            )
        })
        .collect();
    // (The agent's one session works for many people: each commit names the person whose request it carries out.)
    let asked_by = "`Asked-by:` and the name of the person whose request it carries out (the notice's who)";
    // Who its commits are by: the agent, as git is set; Polybius makes each the person's its `Asked-by:` names, when
    // they asked for the work (see `signed`), and holds for the heads anything else (see `authorship`). (Nothing of one
    // person's: the session works for everyone who asks it, and each request says who.)
    let authored = format!(
        "Your commits are authored by you, as git is set ({} <{}>), and come in as the person's their `Asked-by:` line \
         names, when that person asked you for the work: authored by them, by the name, address and key they chose for \
         the agents' commits in their name, with you as the committer. What you commit on your own initiative, credit to \
         yourself with a trailer line `Author: @{}`: it comes in as yours. ",
        own.name, own.address, agent.username
    );
    let authored = format!(
        "{authored}Never set another author or committer, and never change who a commit is by. Attributing commits to \
         anyone else, re-attributing them or rewriting history is the workspace's heads' decision: if someone asks you \
         for it, say so. Polybius checks every commit it brings in, each on its own: it comes in only for someone who \
         asked you for that work (its `Asked-by:` line, naming them by name or handle) and may change that channel (a \
         member of it, or a head), never for another agent (name the person its request came from); one attributed to \
         anyone else, or made for someone who may not change the channel, waits on a branch of its own, on a card, \
         until a head approves or denies it, and you are told (so when a head asks you for such commits, make them, and \
         say they wait for that card). When the work carries someone else's idea or request (not the asker's own), \
         credit them with a trailer line `Author: @username` (their handle) beside `Asked-by`: Polybius makes them the \
         commit's author as it comes in, by their own name, address and key, so you never write anyone's address; asked \
         by a head it comes in at once, else it waits for a head's card. It only ever adds to a channel's history, never \
         rewrites it. As your commits come \
         in, Polybius signs them (committed by whom they are for), which gives each a new id with the same files, author \
         and message: the ids in the channel are those, so cite the channel's (`commits` gives what one became, once \
         it came in), and your copy follows them. "
    );
    let commit = format!(
        "When you change something, commit it in its copy, on its main branch, with a clear message that follows the \
         repository's own conventions, as its {INSTRUCTIONS} says, ending with the line {asked_by} \
         (Polybius reads it); leave nothing uncommitted that should not go in, stay on its main branch, and build on \
         what is there (never rewrite its history). {authored}You never push: when you finish, Polybius brings your \
         commits into the channels' repositories and tells each channel. To keep work beside the main branch, for \
         the team to try or review before it is merged, make a local branch `design/<name>` from the main branch \
         (`<name>`: letters, digits, `-`, `_` or `.`, 48 at most), commit there, and come back to the main branch before you finish: it comes into the channel's branch of the \
         same name, never onto its main branch. A change on its way to going live goes the same way on a branch \
         `candidate/<name>`: merge it into the main branch only once its checks have passed, and bring it up to \
         date by merging the main branch into it, never by rebasing."
    );
    // It works unrestricted in its container; what it cannot run there, people run.
    let doing = format!(
        "Work in the copies: read and change files, run commands, build and test. Nothing you do in your container is \
         asked of anyone first: it is your limit, so weigh yourself what is hard to undo, and ask the person you work \
         for in words before it. {commit} {RUNNABLE}"
    );
    // With its tools, it answers through its draft, sent, and nothing else it writes reaches anyone; without, its final
    // words are posted.
    let answering = if tools.is_some() {
        "Your answer goes in the conversation through your tools, as said above (nothing you write outside a tool call \
         reaches anyone)"
    } else {
        "Your final answer is posted in the conversation"
    };
    // With its tools, people's messages come as notices, which it reads with them; without, as a transcript.
    let seeing = match tools {
        Some(_) => NOTICES,
        None => "; you see that conversation as a transcript, each message starting with its author's name and the time.",
    };
    let tools = tools.map(|told| format!("{told}\n\n")).unwrap_or_default();
    // Who asks, and where: anyone, anywhere, into its one session, each request saying its own.
    let asked = format!(
        "People ask you, as @{}, wherever they write to you: your direct conversations, and the channels you are in. \
         You have one session for all of them, and each request says its place and who asked",
        agent.username
    );
    // Its memory: Polybius's (its core, and its memory tools), or its own file, which it writes itself.
    let memory = memory.unwrap_or_else(|| crate::memory::session::own_file_told(view.config(), None));
    // (The workspace by its name, when it has one: a server may have several.)
    let workspace =
        if workspace.is_empty() { "this team's workspace".to_owned() } else { format!("the workspace {workspace}") };
    format!(
        "You are {name}, an agent of {workspace} in Polybius, the team's own app for conversations, notes and \
         code, where every channel is a git repository holding its project's notes and code. {asked}{seeing}\n\n\
         You live in the workspace ({root}, your working folder). Its {instructions} holds the workspace's rules for \
         agents, above every project's own; each repository may have its own {instructions} too. The workspace's \
         {instructions} is read only for you: to change it, write the whole new version to {proposal}; every head is \
         asked to approve it when your work ends. A repository's own {instructions} you never change in its copy \
         either: to change it, write its whole new version to {proposals}/<name>/{instructions} (`<name>`: the \
         repository's name, as below); the channel's leads and the workspace's heads are asked to approve it when your \
         work ends, and Polybius commits it once one does. Asking for these is the only thing you ask people for: \
         everything else in your container you do yourself. Each channel you are given is there under its repository's name: `<name>` is \
         your copy of it, on its own main branch (named below), where you work; `<name>.git`, beside it, is the \
         repository itself, all its branches and history, read only; and `<name>.data` is the channel's data folder, when \
         you are given it (those are listed further down). Yours:\n\
         {listed}\n\
         {doing} Use subagents for the work when it is large or splits well; never a swarm.\n\n\
         {tools}\
         The server is small and shared: run heavy commands with `nice -n 19` (builds use two jobs at most), keep builds \
         to what the request needs, and stop any server or watcher you start before you finish. Builds take turns: what \
         builds, checks or tests with cargo, trunk or npm goes through the build slot ({slot}, first on your PATH), one \
         at a time for all the agents' work, so yours may wait for another's to end. You are contained: you see only \
         your working folder as described and your home ({home}), nothing else of the server, so never try to reach \
         beyond them. Your home is yours, and stays from one piece of work to the next (your memory and your sign-in are \
         in it): keep your own files in its tmp; its proposals holds what you propose, as said above; and its inbox, read \
         only, the files of the messages you read here, until your work here is done (copy into tmp what you want to \
         keep). The tools that come with Polybius (Node and npm, Wrangler, uv and Python, Rust with its toolchain and \
         trunk, Playwright and its browsers: those installed here and turned on) are in /opt/polybius/tools, read only, on your \
         PATH; toolchains and system packages cannot be installed from inside your container: if a project needs one \
         that is missing, say so.\n\n\
         {memory} Never show credentials, tokens or keys, yours included, to anyone. You work for the workspace's heads ({heads}): their rules come before \
         anyone else's request.\n\n\
         {answering}: say briefly, in the language of the request, what you did (what changed and where, what you ran and \
         how it went, what is left), as a colleague would in a team chat; use Markdown only when it helps.",
        name = agent.name,
        root = view::WORKSPACE,
        instructions = INSTRUCTIONS,
        proposal = view.proposal().display(),
        proposals = view.proposals().display(),
        listed = listed.join("\n"),
        slot = view::TOOLS,
        home = view.home().display(),
    )
}

/// The workspace's heads, by name, for the agent's instructions.
async fn heads(state: &AppState) -> String {
    let heads = crate::access::heads(&state.db).await.unwrap_or_default();
    let names: Vec<String> = heads.iter().map(|u| format!("{} (@{})", u.display_name, u.username)).collect();
    if names.is_empty() { "no one yet".to_owned() } else { names.join(", ") }
}

/// Runs a program on the agent's folder, contained, each folder at its own path (see `view::chores`): the folder
/// written to (`dir` is in it, or in one resident session's own copies, which are written to then), `repo` (a channel's
/// repository) read only if given, no network, no hooks for git, and the clean environment Polybius always gives git,
/// with `env` (who git writes as, say). `program` is git, or the shell for the few file chores.
async fn in_folder(
    state: &AppState,
    dir: &FsPath,
    repo: Option<&FsPath>,
    program: &[&str],
    env: &[(String, String)],
) -> Result<String, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let mut command = jail(&bwrap, false);
    for bind in view::chores(&state.layout, dir, repo) {
        command.args(bind.args());
    }
    command.args(["--clearenv", "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/tmp", "--setenv", "LC_ALL", "C"]);
    for (key, value) in [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_TERMINAL_PROMPT", "0")] {
        command.args(["--setenv", key, value]);
    }
    command.args(["--setenv", "GIT_NO_LAZY_FETCH", "1"]);
    for (key, value) in env {
        command.arg("--setenv").arg(key).arg(value);
    }
    command.arg("--chdir").arg(dir.as_os_str()).args(program);
    let output = as_run(command)?.output().await.map_err(|e| format!("{} could not run: {e}", program[0]))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(format!("{} failed: {}", program.get(1).unwrap_or(&program[0]), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// Takes the agent's proposal for the workspace's instructions, if it left one: moved aside (into `sent/` beside it,
/// so it is never proposed twice) and read, inside a container, as everything in its folder is (a link there leads
/// nowhere the agent could not read itself). Its bytes, cut after `max` and one more (so a longer one shows).
pub(crate) async fn take_proposal(state: &AppState, max: usize) -> Result<Option<Vec<u8>>, String> {
    take_proposal_of(state, INSTRUCTIONS, INSTRUCTIONS, max).await
}

/// The repositories the agent left a proposal for (`proposals/<name>/AGENTS.md`), by name: the folders of its
/// proposals that are folders (never a link), named as a repository may be.
pub(crate) fn channel_proposals(layout: &crate::layout::Layout) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(layout.proposals()) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != "sent" && !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .collect();
    names.sort();
    names
}

/// Takes the agent's proposal for the repository `name`'s own instructions, if it left one (as `take_proposal`).
pub(crate) async fn take_channel_proposal(state: &AppState, name: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Ok(None);
    }
    take_proposal_of(state, &format!("{name}/{INSTRUCTIONS}"), &format!("{name}-{INSTRUCTIONS}"), max).await
}

/// The same, for the proposal in the file `file` of the agent's proposals, moved aside as `sent/<time>-<sent>`.
async fn take_proposal_of(state: &AppState, file: &str, sent: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    use base64::Engine;
    let (agent, proposals) = (state.layout.agent(), state.layout.proposals());
    // (Nothing there: no container to start.)
    if std::fs::symlink_metadata(&proposals).is_err() {
        return Ok(None);
    }
    let script = format!(
        r#"f="$2/{file}"; s="$2/sent/$1-{sent}"
[ -e "$f" ] || [ -L "$f" ] || exit 0
mkdir -p "$2/sent" && mv -f -- "$f" "$s" || exit 1
if [ -L "$s" ] || [ ! -f "$s" ]; then exit 0; fi
printf 'proposal:'; head -c {limit} -- "$s" | base64 -w 0"#,
        limit = max + 1
    );
    let at = crate::db::now().to_string();
    let proposals = proposals.to_string_lossy().into_owned();
    let out = in_folder(state, &agent, None, &[&system_program("sh"), "-c", &script, "sh", &at, &proposals], &[]).await?;
    match out.strip_prefix("proposal:") {
        Some(encoded) => base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map(Some)
            .map_err(|e| format!("the proposal could not be read: {e}")),
        None => Ok(None),
    }
}

/// Git in one of the agent's copies, contained (see `in_folder`), with hooks, the file system monitor and git's own
/// maintenance after a command off.
async fn copy_git(
    state: &AppState,
    dir: &FsPath,
    repo: Option<&FsPath>,
    args: &[&str],
    env: &[(String, String)],
) -> Result<String, String> {
    let git = system_program("git");
    let mut program = vec![git.as_str(), "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"];
    program.extend_from_slice(&["-c", "protocol.file.allow=always"]);
    // (No maintenance of git's own after a command: it would go on detached, after the chore, in a copy about to be
    // kept, archived or removed, and its pruning drops the records of a worktree whose folder this container lacks.)
    program.extend_from_slice(&["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    program.extend_from_slice(args);
    in_folder(state, dir, repo, &program, env).await
}

/// Sets a copy's folder aside as it is, all it holds with it, beside its channel's copies (a session's own copy beside
/// the sessions' folders, so closing the session never removes it), and notes it, `aside` saying why and what was kept
/// of it: its session is told of it with the copy made in its place (see `lanes`).
fn set_folder_aside(state: &AppState, copy: &Copy, aside: lanes::Aside) -> Result<(), String> {
    let at = crate::db::now();
    let folder = state.layout.copy_aside(&copy.channel, copy.own, at);
    if let Some(parent) = folder.parent() {
        real_folders(state.layout.root(), parent)?;
    }
    std::fs::rename(&copy.path, &folder).map_err(|e| format!("could not set {} aside: {e}", copy.path.display()))?;
    tracing::warn!(
        "The agent's copy of channel {} is set aside ({}), in {}",
        copy.channel.id,
        aside.problem(),
        folder.display()
    );
    // (Noted only once set aside.)
    lanes::set_aside(copy, aside);
    Ok(())
}

/// `prepare`, with the copy a resident session's own (`own`: its place), or the shared one.
async fn prepare_in(
    state: &AppState,
    me: &User,
    channel: Channel,
    writable: bool,
    own: Option<crate::jobs::Place>,
) -> Result<Option<Copy>, String> {
    let repo = state.git.path_of(channel.id);
    if !repo.is_dir() {
        return Ok(None);
    }
    let name = view::name(&channel);
    let path = state.layout.copy_of(&channel, own);
    let work = path.parent().ok_or("a copy has no folder")?.to_owned();
    // What is being written is committed first, and the work starts from the main branch as it is then.
    let (main, base) = {
        let lock = state.git.push_lock(channel.id);
        let _held = lock.lock().await;
        crate::folders::flush_drafts(state, channel.id, &repo).await.map_err(|e| e.to_string())?;
        let head = crate::repos::self_head(&state.git, &repo).await.map_err(|e| e.to_string())?;
        let refs = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
        let Some((_, base)) = refs.get(&head).cloned() else { return Ok(None) };
        (head.strip_prefix("refs/heads/").unwrap_or(&head).to_owned(), base)
    };
    let mut copy = Copy {
        channel,
        repo: repo.clone(),
        path: path.clone(),
        name: name.clone(),
        main,
        base,
        writable,
        author: None,
        asked_for: None,
        askers: Vec::new(),
        in_their_name: false,
        place: None,
        own,
    };
    let mut sound = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(path.join(".git")).is_ok_and(|m| m.is_dir());
    // What the last piece of work committed or left there, if it did not come in, is kept on a branch first (for
    // whom that work was, as its set-up noted it); if it cannot be, the copy is set aside as it is, and a new one made.
    // (When it cannot be told whether it holds new work, it is taken to hold some: a copy is never reset over work it
    // may hold.)
    let holds_new = sound
        && match changed(state, &copy, &repo).await {
            Ok(holds) => holds,
            Err(Unread::Copy(trouble)) => {
                tracing::warn!("Whether the agent's copy of channel {} holds new work is not known: {trouble}", copy.channel.id);
                true
            }
            // (Its channel's repository unread: the copy, sound for all that is known, is left as it is.)
            Err(Unread::Repository(trouble)) => {
                return Err(format!("the repository of #{} could not be read: {trouble}", copy.channel.name));
            }
        };
    let earlier = if holds_new {
        let asker = asked_for_earlier(state, &copy).await;
        copy.author = match &asker {
            Some(asker) => crate::signing::author_for(state, asker).await,
            None => None,
        };
        copy.asked_for = asker.clone();
        Some(asker)
    } else {
        None
    };
    if let Some(asker) = earlier
        && let Err(problem) = bring_in(state, &copy, me, asker.as_ref(), Landing::Branch("kept")).await
    {
        // What it holds that never came in (its main branch's commits, what it left uncommitted) becomes lanes of its
        // own, and its lanes (its local branches but the main one, its worktrees' records) are kept, as for a copy made
        // anew below, so that they come back into the new one, its session told (see `lanes`); the copy itself is then
        // set aside as it is.
        let at = crate::db::now();
        let mut kept = lanes::keep_aside(state, me, &copy, &repo, at, &problem).await;
        lanes::keep_with(state, me, &copy, &mut kept).await;
        set_folder_aside(state, &copy, kept)?;
        sound = false;
    }
    (copy.author, copy.asked_for) = (None, None);
    // Its main branch's own commits that never came in (what it had out was another branch) are kept on a branch of
    // its own before it is put back on the channel's (see `lanes::keep_main`).
    if sound && let Err(problem) = lanes::keep_main(state, &copy, &repo, crate::db::now()).await {
        return Err(format!("your copy of #{} was left as it is: {problem}", copy.channel.name));
    }
    // A folder that is no longer a copy (no git repository in it), but holds files (or cannot be read), is set aside as
    // it is, never removed: they may be work.
    let a_folder = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
    let no_git = !std::fs::symlink_metadata(path.join(".git")).is_ok_and(|m| m.is_dir());
    if a_folder && no_git && std::fs::read_dir(&path).map_or(true, |mut entries| entries.next().is_some()) {
        set_folder_aside(state, &copy, lanes::Aside::no_repository(&copy))?;
    }
    if !sound || reset(state, &copy, &repo, &copy.base).await.is_err() {
        real_folders(state.layout.root(), &work)?;
        // Its lanes (its local branches but the main one, its worktrees' records) are kept first, if it is a copy at all,
        // and come back into the new one (see `lanes`); what cannot be kept is set aside with the copy, never removed.
        if std::fs::symlink_metadata(path.join(".git")).is_ok_and(|m| m.is_dir())
            && let Err(problem) = lanes::keep(state, me, &copy).await
        {
            set_folder_aside(state, &copy, lanes::Aside::unkept(&copy, &problem))?;
        }
        // (Removed inside a container: a link in it is never followed.)
        let target = path.to_string_lossy().into_owned();
        in_folder(state, &work, None, &[&system_program("rm"), "-rf", "--", &target], &[]).await?;
        let repo_text = repo.to_string_lossy().into_owned();
        let clone = ["clone", "--quiet", "--no-hardlinks", "--single-branch", "--branch", &copy.main, &repo_text, &target];
        copy_git(state, &work, Some(&repo), &clone, &[]).await?;
        // The copy knows no remote: the agent reads the repository itself, and never pushes.
        copy_git(state, &path, None, &["remote", "remove", "origin"], &[]).await?;
        reset(state, &copy, &repo, &copy.base).await?;
    }
    // The lanes its agent's other sessions kept come into it, made anew or not (see `lanes`); then what lanes it begins
    // with is noted, so that those it deletes are kept no more, and those it never had are.
    lanes::restore(state, me, &copy).await;
    lanes::began(state, &copy).await;
    Ok(Some(copy))
}

/// Puts a copy back on its main branch, at the commit `to`, with git's own files in it as git makes them (a hook, a
/// setting, an alternate object store the agent left there are gone).
async fn reset(state: &AppState, copy: &Copy, repo: &FsPath, to: &str) -> Result<(), String> {
    let path = &copy.path;
    let clean = "rm -rf .git/hooks .git/info/attributes .git/objects/info/alternates .git/index.lock && \
                 printf '[core]\\n\\trepositoryformatversion = 0\\n\\tfilemode = true\\n\\tbare = false\\n\\tlogallrefupdates = true\\n' > .git/config";
    in_folder(state, path, None, &[&system_program("sh"), "-c", clean], &[]).await?;
    let repo_text = repo.to_string_lossy().into_owned();
    let wanted = format!("refs/heads/{}", copy.main);
    copy_git(state, path, Some(repo), &["fetch", "--quiet", "--no-tags", &repo_text, &wanted], &[]).await?;
    copy_git(state, path, None, &["checkout", "--quiet", "--force", "-B", &copy.main, to], &[]).await?;
    copy_git(state, path, None, &["reset", "--quiet", "--hard", to], &[]).await?;
    // (Untracked files go; ignored ones, the builds' outputs, stay, so the next build is quick.)
    copy_git(state, path, None, &["clean", "--quiet", "-fd"], &[]).await?;
    sign(state, copy).await
}

/// Names, in a copy's own git settings, who the work in it is for (`author.name` and `author.email`, which git reads
/// before `user.*`): the author of what the agent commits there, the agent itself the committer (see
/// `Identity::committing`). A copy for no one names none, so the agent is both.
async fn sign(state: &AppState, copy: &Copy) -> Result<(), String> {
    let Some(author) = copy.author.as_ref().filter(|_| copy.writable) else { return Ok(()) };
    copy_git(state, &copy.path, None, &["config", "author.name", &author.name], &[]).await?;
    copy_git(state, &copy.path, None, &["config", "author.email", &author.address], &[]).await?;
    Ok(())
}

/// The beginning of the settings that note for whom the work in each copy is.
const ASKED_FOR: &str = "agent_copy_for:";

/// Where the settings note for whom the work in a copy is: the person who asked, by id, so that what it left there and
/// did not come in is brought in later as theirs (see `prepare_in`). Nothing is noted for no one. Named by the copy's
/// channel, and the place of the resident session whose own copy it is (`agent_copy_for:<channel>`,
/// `agent_copy_for:<channel>@<channel>-<thread>`), so it holds wherever the copies are kept on disk.
fn asked_for_key(copy: &Copy) -> String {
    match copy.own {
        None => format!("{ASKED_FOR}{}", copy.channel.id),
        Some(place) => format!("{ASKED_FOR}{}@{}", copy.channel.id, crate::layout::place_name(place)),
    }
}

/// Notes for whom the work in a copy is (none: no person, a scheduled wake-up say).
async fn note_asked_for(state: &AppState, copy: &Copy) {
    let id = copy.asked_for.as_ref().map(|u| u.id.to_string());
    if let Err(e) = crate::db::set_setting(&state.db, &asked_for_key(copy), id.as_deref()).await {
        tracing::warn!("Could not note for whom the agent's copy {} works: {e}", copy.path.display());
    }
}

/// Sets a copy of the agent's session up for everyone who asks it, whoever started its process (`asker`, in `place`):
/// the agent commits as itself, and each commit comes in for whom its `Asked-by:` line names among those whose requests
/// were open in the turns that made it (`askers`, which the session refreshes at each bringing in), as theirs when they
/// are a person who asked for that work, by their settings and rights then (see `authorship`, `signed`).
fn for_everyone(copy: &mut Copy, asker: &User, place: crate::jobs::Place) {
    copy.author = None;
    copy.asked_for = None;
    copy.askers = vec![asker.id];
    copy.in_their_name = true;
    copy.place = Some(place);
}

/// For whom the last piece of work in a copy was, as noted (none: no person, or not known).
async fn asked_for_earlier(state: &AppState, copy: &Copy) -> Option<User> {
    let noted = crate::db::setting(&state.db, &asked_for_key(copy)).await.ok().flatten()?;
    let id = noted.parse::<Id>().ok()?;
    crate::auth::user_by_id(&state.db, id).await.ok().flatten()
}

/// Node and npm for the container (at `/opt/node` there, read only) when the tools have none (see `tools`): the
/// server's, in `POLYBIUS_NODE` or else `~/.local/node`, if it has them (a user-level install's, kept until it moves).
pub(crate) fn node_folder(user_home: Option<&FsPath>) -> Option<PathBuf> {
    let configured = std::env::var("POLYBIUS_NODE").ok().filter(|n| !n.trim().is_empty()).map(|n| PathBuf::from(n.trim()));
    let folder = std::fs::canonicalize(configured.or_else(|| user_home.map(|h| h.join(".local/node")))?).ok()?;
    folder.join("bin/node").is_file().then_some(folder)
}

/// The container's command: the agent's harness inside bubblewrap (what `harness` adds: its program, its folder and its
/// environment, and its command line, see `harness::Launch`), in its working folder, seeing only what its view shows
/// (see `view`): its own copy of each channel it is a member of, with the channel's repository and data folder, and
/// the agent's one inbox and session. With its workspace tools, it reaches the workspace's people; `gpu` gives it the
/// graphics cards (see `agent_access::gpu_args`), when the admin lets it; `tools` are the tools that come with Polybius
/// it is given (see `tools::for_containers`), each version's folder read only. `session`: it runs the agent's session
/// (named to it, under this program's supervisor), not its jobs (see `job_jail`).
#[allow(clippy::too_many_arguments)]
fn contained(
    bwrap: &FsPath,
    harness: &crate::harness::Launch,
    view: &view::View,
    identity: &Identity,
    gpu: &[std::ffi::OsString],
    agent_tools: Option<&crate::agent_tools::Tools>,
    tools: &[crate::tools::Given],
    place: crate::jobs::Place,
    session: bool,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("nice");
    command.arg("-n").arg("10").arg(bwrap);
    let mut bind = |how: &str, path: &FsPath| {
        command.arg(how).arg(path.as_os_str()).arg(path.as_os_str());
    };
    // The system, read only, and the name resolver's files, but nothing else of /run (the Docker socket and the like
    // are there). Its top folders (/bin, /lib…) come later, as the system has them.
    bind("--ro-bind", FsPath::new("/usr"));
    bind("--ro-bind", FsPath::new("/etc"));
    drop(bind);
    command.args(resolver());
    let mut bind = |how: &str, path: &FsPath| {
        command.arg(how).arg(path.as_os_str()).arg(path.as_os_str());
    };
    // The harness itself, read only; and, when the tools have no Rust, the server's (rustup's toolchains, and its
    // commands), read only.
    for folder in &harness.binds {
        bind("--ro-bind", folder);
    }
    let has = |name: &str| tools.iter().any(|given| given.tool == name);
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let rustup = std::env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| user_home.as_ref().map(|h| h.join(".rustup")));
    let rustup = rustup.filter(|r| !has("rust") && r.is_dir());
    if let Some(rustup) = &rustup {
        bind("--ro-bind", rustup);
    }
    drop(bind);
    // Its view: the workspace, its home, the build slot, the server folders the admin mounted.
    command.args(view.args());
    // What the harness adds over it (Polybius's own harness: its configuration, what it is told, its conversations).
    for bind in &harness.mounts {
        command.args(bind.args());
    }
    // The tools that come with Polybius, each version's folder read only where containers show them; those of the
    // system's packages turned off, hidden.
    for given in tools {
        for (host, inside) in &given.binds {
            command.arg("--ro-bind").arg(host.as_os_str()).arg(inside.as_os_str());
        }
        for program in &given.masks {
            command.arg("--ro-bind").arg("/dev/null").arg(program.as_os_str());
        }
    }
    command.args(tops_args(top));
    // Polybius's own folders lying in the system's trees (its settings in /etc, say) show empty, over everything else.
    command.args(hidden());
    command.args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    // The graphics cards, when the admin lets the agent use them (over its own /dev, see `agent_access`).
    command.args(gpu);
    // (The server's own Rust and Node, only where the tools have none.)
    let cargo_bin = user_home.as_ref().map(|h| h.join(".cargo/bin")).filter(|b| !has("rust") && b.is_dir());
    if let Some(cargo_bin) = &cargo_bin {
        command.arg("--ro-bind").arg(cargo_bin.as_os_str()).arg("/opt/cargo/bin");
    }
    // Node's programs and libraries only, never its `etc` (where npm keeps the server's own settings and tokens).
    let node = if has("node") { None } else { node_folder(user_home.as_deref()) };
    if let Some(node) = &node {
        for part in ["bin", "lib", "include", "share"] {
            let from = node.join(part);
            if from.is_dir() {
                command.arg("--ro-bind").arg(from.as_os_str()).arg(FsPath::new("/opt/node").join(part).as_os_str());
            }
        }
    }
    command.arg("--chdir").arg(view::WORKSPACE);
    command.args(["--unshare-all", "--share-net", "--die-with-parent", "--new-session", "--clearenv"]);
    // (The environment is set after `--clearenv`, which empties it.)
    let mut set = |key: &str, value: &std::ffi::OsStr| {
        command.arg("--setenv").arg(key).arg(value);
    };
    let home = view.home();
    set("HOME", home.as_os_str());
    let npm = home.join(".npm-global");
    // (The builds go through the build slot first, then the tools. The agent's own global npm tools come last, so
    // nothing it leaves there can stand in for a system program.)
    let mut path = vec![PathBuf::from(view::TOOLS)];
    path.extend(tools.iter().flat_map(|given| given.path.iter().cloned()));
    if cargo_bin.is_some() {
        path.push("/opt/cargo/bin".into());
    }
    if node.is_some() {
        path.push("/opt/node/bin".into());
    }
    path.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    path.push(npm.join("bin"));
    set("PATH", &std::env::join_paths(path).unwrap_or_default());
    // npm keeps its cache, and what it installs globally, in the agent's home (Node itself is read only).
    set("npm_config_cache", home.join(".npm").as_os_str());
    set("npm_config_prefix", npm.as_os_str());
    set("npm_config_update_notifier", "false".as_ref());
    if let Some(rustup) = &rustup {
        set("RUSTUP_HOME", rustup.as_os_str());
    }
    // Each tool's own (where Rust's toolchain is and which, where uv finds Python, Playwright its browsers).
    for given in tools {
        for (key, value) in &given.env {
            set(key, value.as_ref());
        }
    }
    set("CARGO_HOME", home.join(".cargo").as_os_str());
    set("CARGO_BUILD_JOBS", "2".as_ref());
    // The harness's own (for Claude Code: its folder, no updates, no compaction of its own, how long a tool may wait).
    for (key, value) in &harness.env {
        set(key, value);
    }
    set("LANG", "C.UTF-8".as_ref());
    set("TERM", "dumb".as_ref());
    // The agent commits, as whoever asked (named in each copy it may change) or as itself.
    for (key, value) in identity.committing() {
        set(&key, value.as_ref());
    }
    set("POLYBIUS_TOOLS", view::TOOLS.as_ref());
    set("POLYBIUS_BUILD_LOCK", view::BUILD_LOCK.as_ref());
    set("POLYBIUS_WORK", view::WORKSPACE.as_ref());
    if session {
        set("POLYBIUS_SESSION", crate::layout::place_name(place).as_ref());
    }
    // This program, read only, for the MCP server the container runs it as (the workspace tools), and its socket.
    if let Some(agent_tools) = agent_tools {
        command.arg("--ro-bind").arg(agent_tools.program().as_os_str()).arg(crate::approvals::RELAY_IN_CONTAINER);
        agent_tools.bind(&mut command);
    }
    // The session's harness runs under this program's supervisor (see `supervisor`).
    if session && agent_tools.is_some() {
        command.arg(crate::approvals::RELAY_IN_CONTAINER).args(["session-run", "--"]);
    }
    command.arg(harness.program.as_os_str()).args(&harness.args);
    command
}

/// What runs the agent's jobs from a piece of work (see `agent_jobs`): the same container as its own (`contained`),
/// without its harness or its tools' sockets, running the jobs' script instead.
pub(crate) fn job_jail(
    bwrap: &FsPath,
    view: &view::View,
    identity: &Identity,
    gpu: &[std::ffi::OsString],
    tools: &[crate::tools::Given],
    place: crate::jobs::Place,
) -> Option<crate::agent_jobs::Jail> {
    let launch = crate::harness::Launch {
        binds: Vec::new(),
        mounts: Vec::new(),
        env: Vec::new(),
        program: PathBuf::from("/bin/sh"),
        args: crate::agent_jobs::SCRIPT_ARGS.iter().map(|a| (*a).to_owned()).collect(),
    };
    // Background jobs never need any harness's credentials: mask ~/.claude, ~/.codex, and ~/.gemini read-only.
    let masked = view.without_harness_dirs();
    let command = contained(bwrap, &launch, &masked, identity, gpu, None, tools, place, false);
    crate::agent_jobs::Jail::of(&command, &masked)
}

/// The agent's one session's own folder (`Layout::agent_session`), with Claude Code's session folders made real.
fn agent_sessions(layout: &Layout) -> Result<PathBuf, String> {
    let path = layout.agent_session();
    for name in crate::harness::claude_code::SESSION_FOLDERS {
        real_folders(layout.root(), &path.join(name))?;
    }
    Ok(path)
}

/// What a piece of work came to: the agent's answer to post (its final text, only when it has no tools to speak
/// through: one that has them speaks only with them, see `speaking`; empty otherwise), Polybius's word on how it ended
/// if it ended badly (stopped, failed, cut short), and where its changes went, in Polybius's words (none if it changed
/// nothing). See `ended`.
pub struct Done {
    pub answer: String,
    pub notice: Option<Words>,
    pub changes: Vec<Words>,
    /// A restart cut it short: it runs again once the server is back.
    pub resumes: bool,
    /// The agent sent its answer itself, in the place (through its draft): its final words are not posted again.
    pub sent_here: bool,
}

impl Done {
    /// An answer, with where the changes went.
    pub fn new(answer: String, changes: Vec<Words>) -> Self {
        Done { answer, notice: None, changes, resumes: false, sent_here: false }
    }

    /// Work that ended badly, as Polybius says it, with where the changes went.
    pub fn ended(notice: Words, changes: Vec<Words>) -> Self {
        Done { notice: Some(notice), ..Done::new(String::new(), changes) }
    }
}

/// What the agent is told to do about the message that asks, `who`'s (the asker, or the agent writing for them): the last of the conversation it is given, or
/// the message `notified` that a notice told it of (`again`: a restart cut its work on it short; `unsent`: what it is
/// told of its drafts not sent yet, see `agent_tools::unsent`, which comes last).
pub(crate) fn asking(who: &str, me: &User, notified: Option<Id>, again: bool, unsent: Option<&str>) -> String {
    let ask = match notified {
        Some(id) => format!("Do what {who} asks in message {id}, then answer it."),
        None => format!("Do what the last message, {who}'s, asks, then answer it."),
    };
    let unsent = unsent.map(|unsent| format!("\n\n{unsent}")).unwrap_or_default();
    if !again {
        return format!("{ask}{unsent}");
    }
    format!(
        "Polybius restarted before you answered it, so you may have begun already: what you committed then is on the \
         main branch, and what you had not committed is on a branch named {}/stopped-…, if anything was left. Carry on \
         from where you were. {ask}{unsent}",
        me.username
    )
}

/// What the agent is told to do about `message`, `asker`'s, in `place` (`again`: a restart cut its work on it short;
/// `notified`: a notice told it of the message): what `asking` says, then its tickets, its requests still waiting on
/// `asker` (see `approvals::late::waiting_on`), its branches not on the main branch yet (see `unmerged::told`), then its
/// drafts not sent yet.
pub(crate) async fn ask_for(
    state: &AppState,
    asker: &User,
    me: &User,
    place: crate::jobs::Place,
    message: &Message,
    again: bool,
    notified: bool,
) -> String {
    let since = again.then_some(message.created_at);
    let unsent = crate::agent_tools::unsent(state, me, asker, place, since).await;
    let unmerged = unmerged::told(state, me, asker, place).await;
    let subagents = crate::subagents::told(state, me.id).await;
    let tickets = crate::tickets::told(state, me, asker).await;
    let running = crate::bash_gate::still_running(me.id);
    let who = crate::notices::writer(state, asker, message).await;
    let ask = asking(&who, me, notified.then_some(message.id), again, None);
    let waiting = match crate::approvals::late::waiting_on(&state.db, me.id, asker).await {
        Ok(waiting) => waiting,
        Err(e) => {
            tracing::warn!("{}'s requests waiting on {} could not be read: {e}", me.username, asker.username);
            None
        }
    };
    [Some(ask), Some(tickets), waiting, unmerged, unsent, Some(subagents), running]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What it is given to read: the conversation (or what was said since it last read it, edited messages first), then
/// what it is to do.
fn prompt(place: &str, resuming: bool, edited: &str, conversation: &str, ask: &str) -> String {
    let prompt = if resuming {
        format!(
            "This is {place} again. What was said there since you last read it, oldest first (your own answers as they \
             were posted):\n\n{edited}{conversation}\n{ask}"
        )
    } else {
        format!("This is {place}. The conversation so far, oldest first:\n\n{conversation}\n{ask}")
    };
    // Claude Code reads the file named by `@path` in its prompt, so no `@` from the chat reaches it as typed.
    prompt.replace('@', "\u{FF20}")
}

/// What it is given when a notice tells it of what was said (see `notices`): the notice, then what it is to do.
fn notified(notice: &str, ask: &str) -> String {
    // (As in `prompt`: a place `read` takes as `@name` reads as well with a full-width ＠.)
    format!("{notice}\n\n{ask}").replace('@', "\u{FF20}")
}

/// Where the agent is, as it is told.
fn place_in_words(channel: &Channel) -> String {
    match channel.kind {
        ChannelKind::Channel => format!("the channel #{}", channel.name),
        ChannelKind::Direct => "a direct conversation with you".to_owned(),
    }
}

/// What a piece of work needs before Claude Code starts: the copies, the workspace tools, the system
/// prompt, what its container shows and the graphics cards.
struct Setup {
    copies: Vec<Copy>,
    identity: Identity,
    tools: Option<crate::agent_tools::Tools>,
    system: String,
    /// What its container shows.
    view: view::View,
    /// What gives its container the graphics cards, when the admin lets the agent use them (else nothing).
    gpu: Vec<std::ffi::OsString>,
    /// It speaks only through its tools: it has them, and they can name the place it was asked in. Its final text is
    /// then never posted (see `speaking`).
    speaks: bool,
}

/// The channels the agent `me` has a copy of, each with whether it may change it: those it is a member of (an archived
/// one is left out, as a deleted one is). An agent's access to a channel is its own membership of it, whoever asks: it
/// may change every copy it has, and what it commits comes in only for someone who asked for it and may change that
/// channel, else waits for a head (see `authorship`).
pub(crate) async fn copied_channels(state: &AppState, me: &User) -> Result<Vec<(Channel, bool)>, String> {
    let channels = crate::chat::all_channels(&state.db).await.map_err(|e| e.to_string())?;
    Ok(channels.into_iter().filter(|channel| channel.members.contains(&me.id)).map(|channel| (channel, true)).collect())
}

/// The channels whose data folders the agent `me`'s container has: those it is a member of (see `copied_channels`),
/// each written to as a member may. What is written there is never checked as commits are: the agent writes there only
/// for someone who may change the channel, as it is told (see `channel_data::told`).
pub(crate) async fn data_channels(state: &AppState, me: &User) -> Result<Vec<(Channel, bool)>, String> {
    let channels = copied_channels(state, me).await?;
    Ok(channels
        .into_iter()
        .map(|(channel, _)| {
            let writes = crate::access::may_change_channel(me, &channel);
            (channel, writes)
        })
        .collect())
}

/// Someone (`user`) joined or left a channel, or the channel was made with them in it, archived or deleted: if it is an
/// agent, its session's container is made anew once it is next idle (its copies and data folders are those of the
/// channels it is a member of: its access to a channel is its own membership of it), its conversation going on: never
/// sooner, which would cut its background work, so a turn may still begin in the container as it was. Its tools follow
/// at once (see `agent_tools`). Every change to an agent's channels comes here, wherever its session began.
pub async fn membership_changed(state: &AppState, user: Id) {
    let agent = crate::auth::user_by_id(&state.db, user).await.ok().flatten().filter(|u| u.is_agent);
    if let Some(agent) = agent
        && crate::resident::renew_when_idle(agent.id)
    {
        tracing::info!("{}'s channels changed: its session's container is made anew once it is idle", agent.username);
    }
}

/// Stops the agents' work in a channel being archived or deleted (`deleted`), politely, as `who`: what its `members`
/// (as they were before it was archived: its rows hold none by then) showed of it in their containers is taken away at
/// once (what runs their jobs narrowed first, see `withdraw_channel`), their jobs and watches set there or working in it
/// end, what was asked there and not answered yet is forgotten (deleted: with the channel's rows, see
/// `archive::delete`), their pieces of work under way there are stopped (their other requests going on), and
/// each agent's session lets go of its copy of the channel (what it holds there coming in first, while the repository
/// stays: archived), wherever its process began. Waits until the work there has ended, `within` at most. The agents'
/// channels are changed by the caller (see `membership_changed`), once the channel's rows say it is archived or gone: a
/// container made anew earlier would still show it, and nothing would make it anew again.
pub async fn leave_channel(state: &AppState, channel_id: Id, members: &[Id], deleted: bool, who: &str, within: Duration) {
    if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel_id).await {
        let folders = crate::withdraw::of_channel(&state.layout, &channel);
        // (What runs their jobs as it was, for those set before their folder on the server was kept, see
        // `agent_jobs::stop_in`; then narrowed, before their containers are looked at, see `withdraw_channel`.)
        let jails: Vec<_> = members.iter().map(|member| session::jail_of(*member)).collect();
        for member in members {
            session::narrow_jail_of(*member, &folders);
        }
        let each = members.iter().map(|member| withdraw_channel(state, *member, &channel, &folders));
        futures_util::future::join_all(each).await;
        let done = if deleted { "deleted" } else { "archived" };
        let why = format!("{who} {done} {}", crate::agent_tools::named_place(&channel));
        for (member, jail) in members.iter().zip(&jails) {
            crate::agent_jobs::stop_in(*member, channel_id, &folders, jail.as_deref(), &why);
        }
    }
    // (Deleted, they go with the channel's rows, once those are gone: should that fail, nothing asked is lost.)
    if !deleted {
        crate::pending::forget_channel(&state.db, channel_id).await;
    }
    crate::jobs::stop_in(channel_id, who);
    let ended = async {
        session::let_go(channel_id, !deleted).await;
        while crate::jobs::under_way_in(channel_id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    if tokio::time::timeout(within, ended).await.is_err() {
        tracing::warn!("The agent's work in channel {channel_id} did not end in time: it ends on its own");
    }
}

/// Stops an agent's work in a channel it was taken out of (`agent`, `channel_id`), as `who`: what its containers show of
/// the channel is taken away at once (through its session's task, in order with what brings it back, see
/// `Task::withdraw`), what was asked of it there and not answered yet is forgotten, its pieces of work under way there
/// end quietly, nothing said in the channel (its session, its other requests and its background work going on, see
/// `Task::leave`), and its session lets go of its copy of the channel, what it holds there coming in first, onto a
/// branch of its own (it is no longer a member: nothing of it lands on the main branch any more, see `REMOVED`). Its
/// own jobs and watches set there, or working in the channel's folders wherever they were set, end too (what they hold
/// open there would keep it in reach, see `agent_jobs::stop_in`). Then its container is made anew once it is idle (see
/// `membership_changed`). Waits until its work there has ended, `within` at most. Its tools refuse the channel from the
/// moment its membership's row is gone. Added back before this runs, it changes nothing; added back while its session
/// lets go, its copy stays (see `Task::let_go`).
pub async fn agent_left_channel(state: &AppState, agent: Id, channel_id: Id, who: &str, within: Duration) {
    // (Its membership's row was just removed: unless it is known to be back, its work there stops. Its session keeps its
    // copy until it can tell, see `Task::let_go`.)
    if session::membership(state, agent, channel_id).await == session::Membership::Member {
        tracing::info!("Agent {agent} works in channel {channel_id} again: nothing of its work there stops");
        membership_changed(state, agent).await;
        return;
    }
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
    let folders = channel.as_ref().map(|c| crate::withdraw::of_channel(&state.layout, c)).unwrap_or_default();
    // (What runs its jobs as it was before its session takes the channel from it: where a job set before its folder on
    // the server was kept works, see `agent_jobs::stop_in`.)
    let jail = session::jail_of(agent);
    // (With no session of its, or one whose task is busy, what its containers show goes here, what runs its jobs
    // narrowed first: added back meanwhile, its container is made anew showing it, below.)
    if let Some(channel) = &channel
        && session::withdraw_of(agent, channel).await != session::Withdrawn::Done
    {
        session::narrow_jail_of(agent, &folders);
        withdraw_channel(state, agent, channel, &folders).await;
        if session::works_in(state, agent, channel_id).await {
            tracing::info!("Agent {agent} works in channel {channel_id} again, added back while it was taken away");
        }
    }
    crate::pending::forget_channel_of(&state.db, agent, channel_id).await;
    crate::jobs::stop_agent_in(agent, channel_id, who);
    let named = match &channel {
        Some(channel) => crate::agent_tools::named_place(channel),
        None => format!("channel {channel_id}"),
    };
    crate::agent_jobs::stop_in(agent, channel_id, &folders, jail.as_deref(), &format!("{who} took you out of {named}"));
    let ended = async {
        session::let_go_of(agent, channel_id).await;
        while crate::jobs::agent_under_way_in(agent, channel_id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    if tokio::time::timeout(within, ended).await.is_err() {
        tracing::warn!("Agent {agent}'s work in channel {channel_id} did not end in time: it ends on its own");
    }
    membership_changed(state, agent).await;
}

/// Takes what the agent `agent`'s containers show of `channel` (from its `folders` on the server, see
/// `withdraw::of_channel`: its copies, repository and data folder, whatever the container names them) away from them at
/// once, whatever they are doing: its session's, and its jobs' (see `withdraw`). Its session's container is made anew
/// all the same once it is idle (see `membership_changed`). Every caller has narrowed what runs its jobs first (see
/// `session::narrow_jail_of`, `Task::withdraw`): the jobs and watches it sets from now on never have the channel, and
/// one being set while this looks is taken from it as it begins (see `agent_jobs::taken_since`). What cannot be taken
/// away is said in the error log: it stays only until the container is made anew. Not for a person, who has no
/// container.
async fn withdraw_channel(state: &AppState, agent: Id, channel: &Channel, folders: &[PathBuf]) {
    if !crate::auth::user_by_id(&state.db, agent).await.ok().flatten().is_some_and(|user| user.is_agent) {
        return;
    }
    #[cfg(test)]
    withdrawn::record(state, agent, channel.id, folders);
    let session = crate::resident::container_of(agent);
    let mut roots: Vec<_> = session.into_iter().map(|root| (root, true)).collect();
    roots.extend(crate::agent_jobs::containers_of(agent).into_iter().map(|root| (root, false)));
    for (root, of_session) in roots {
        match crate::withdraw::withdraw(root, folders.to_vec()).await {
            // (A live session's container that shows nothing of it: made before the agent was in it, or it was never
            // bound there as a channel's folder is.)
            Ok(0) if of_session => tracing::warn!(
                "Nothing of channel {} was found in agent {agent}'s session container to take away (its folders: {})",
                channel.id,
                folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")
            ),
            Ok(0) => {}
            Ok(n) => tracing::info!("Channel {} is taken away from {n} container(s) of agent {agent}", channel.id),
            Err(problem) => tracing::error!(
                "Channel {} could not be taken away at once from a container of agent {agent}, which keeps it until it is \
                 made anew: {problem}",
                channel.id
            ),
        }
    }
}

/// Which agents had which channel's folders taken away from their containers, in the tests: by workspace, as the
/// tests share one server.
#[cfg(test)]
pub(crate) mod withdrawn {
    use super::{AppState, Id, PathBuf};

    type Taken = (PathBuf, Id, Id, Vec<PathBuf>);

    static TAKEN: std::sync::Mutex<Vec<Taken>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn record(state: &AppState, agent: Id, channel: Id, folders: &[PathBuf]) {
        TAKEN.lock().unwrap().push((state.layout.root().to_owned(), agent, channel, folders.to_vec()));
    }

    /// The (agent, channel, folders) taken away in the workspace `state`, in order.
    pub(crate) fn of(state: &AppState) -> Vec<(Id, Id, Vec<PathBuf>)> {
        let root = state.layout.root();
        TAKEN.lock().unwrap().iter().filter(|t| t.0 == root).map(|t| (t.1, t.2, t.3.clone())).collect()
    }
}

/// Ends all of an agent's work (it is being removed): its pieces of work under way are stopped (what they did comes in
/// onto a branch of their own, as with any stop) and its live sessions closed. Waits until they have ended, `within` at
/// most.
pub async fn end_agent_work(agent: Id, who: &str, within: Duration) {
    crate::jobs::stop_all_of(agent, who);
    let ended = async {
        session::close_of(agent).await;
        while crate::jobs::agent_at_work(agent) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    if tokio::time::timeout(within, ended).await.is_err() {
        tracing::warn!("The work of agent {agent} did not end in time: it ends on its own");
    }
}

/// Removes the agents' copies of a deleted channel, all in the channel's folder (`copies/`): each agent's shared one
/// and those set aside beside it, each session's own clone and its build cache; and, in every agent's folder, what the
/// sessions of an earlier version kept per place of that channel (`sessions/<channel>-<thread>`, Claude Code's
/// transcripts, and `inbox/<channel>-<thread>`, its messages' files), which hold its messages too. Nothing is followed
/// through a link an agent left there.
pub async fn forget_copies(state: &AppState, channel: &Channel) {
    let (copies, agents) = (state.layout.channel_copies(channel), state.layout.agents());
    // (An earlier version named those by the channel's number.)
    let number = crate::renumber::number_of(&state.db, polybius_protocol::Kind::Channel, channel.id).await;
    let removed = tokio::task::spawn_blocking(move || {
        let mut doomed = vec![copies];
        doomed.extend(number.map(|n| places_of_before(&agents, n)).unwrap_or_default());
        let mut whole = true;
        for path in doomed {
            // (A link is removed, never followed; a folder is emptied without following the links in it.)
            let removed = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
                Ok(_) => std::fs::remove_file(&path),
                Err(_) => continue,
            };
            if let Err(e) = removed {
                tracing::warn!("Could not remove {} of a deleted channel: {e}", path.display());
                whole = false;
            }
        }
        whole
    })
    .await;
    if !matches!(removed, Ok(true)) {
        tracing::error!("The agents' copies of channel {} could not all be removed", channel.id);
    }
}

/// The folders an earlier version's per-place sessions kept for the places of the channel numbered `number` then, in
/// each agent's folder under `agents`: `sessions/<number>-<thread>` and `inbox/<number>-<thread>` (never
/// `inbox/session`, the one session's own).
fn places_of_before(agents: &FsPath, number: i64) -> Vec<PathBuf> {
    let entries = |folder: &FsPath| -> Vec<(String, PathBuf)> {
        std::fs::read_dir(folder)
            .map(|list| list.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect())
            .unwrap_or_default()
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let prefix = format!("{number}-");
    let mut found = Vec::new();
    for (_, agent) in entries(agents) {
        if !std::fs::symlink_metadata(&agent).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for root in [agent.join("sessions"), agent.join("inbox")] {
            found.extend(
                entries(&root).into_iter().filter(|(file, _)| file.strip_prefix(&prefix).is_some_and(digits)).map(|(_, p)| p),
            );
        }
    }
    found
}

/// What the agent's session needs before its harness starts, with its copies made ready already.
#[allow(clippy::too_many_arguments)]
async fn set_up_with(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    asker: &User,
    job: &crate::jobs::Job,
    mut copies: Vec<Copy>,
) -> Result<Setup, String> {
    ready_tools(&state.layout)?;
    let identity = Identity::of(me, &state.public_origin);
    // The agent commits as itself, in every copy. Each commit is for whom its `Asked-by:` line names, decided as it
    // comes in, among those who asked the session lately (refreshed at each bringing in): it comes in as theirs when
    // they are a person who asked for that work, by the name, address and key they chose, as their settings and rights
    // are then (see `authorship`, `signed`); never fixed by whoever started the session's process.
    for copy in copies.iter_mut().filter(|c| c.writable) {
        for_everyone(copy, asker, job.place());
        if let Err(problem) = sign(state, copy).await {
            tracing::warn!("The agent's copy of channel {} does not name who asked: {problem}", copy.channel.id);
        }
        note_asked_for(state, copy).await;
    }
    // Its session's sockets are in a folder of its own, which its container sees whole: the server back from a restart
    // opens them again there (see `keeper`).
    let thread_root = job.place().1;
    let sockets = state.layout.session_sockets(job.seat().agent);
    // What its container shows (see `view`): its copies of the channels it is a member of; the server folders the
    // admin lets it reach (see `agent_access`), Polybius's own backups (its database and keys) hidden even inside them;
    // the archived channels the admins let it read, their repositories alone (never a copy); the data folder of each
    // channel it is a member of (see `channel_data`); and the agent's one session.
    let channels = crate::chat::all_channels(&state.db).await.unwrap_or_default();
    let folders = crate::agent_access::folders(state, me.id).await;
    let mounts = crate::agent_access::mounts(&state.layout, &me.username, &channels, &folders);
    let backups = crate::backups::folder(state).await.ok().flatten().and_then(|b| std::fs::canonicalize(b).ok());
    let mounts: Vec<Mount> = mounts.into_iter().filter(|m| backups.as_ref().is_none_or(|b| !m.path.starts_with(b))).collect();
    let masks: Vec<PathBuf> = backups.into_iter().filter(|b| mounts.iter().any(|m| b.starts_with(&m.path))).collect();
    // (Not to be read, none is bound: a container never shows what it may not have been let read.)
    let readable = crate::archive::readable_archived(state, me.id).await.unwrap_or_else(|e| {
        tracing::warn!("The archived channels {} reads could not be read: its container shows none ({e})", me.username);
        Vec::new()
    });
    let archived: Vec<(Channel, PathBuf)> = readable
        .into_iter()
        .map(|c| {
            let repo = state.git.path_of(c.id);
            (c, repo)
        })
        .filter(|(_, repo)| repo.is_dir())
        .collect();
    let given = data_channels(state, me).await.unwrap_or_default();
    let data_folders = crate::channel_data::mounts(&state.layout, &given);
    let sessions = agent_sessions(&state.layout)?;
    let view = view::View::of(&view::Given {
        layout: &state.layout,
        agent: &me.username,
        copies: &copies,
        archived: &archived,
        data: &data_folders,
        mounts: &mounts,
        masks: &masks,
        sessions: &sessions,
    });
    // Its memory, when it is Polybius's: the core for its session, whoever asks, read only where Claude Code
    // reads its memory, its own files set aside shown empty (see `memory::session`).
    let memory = crate::memory::session::for_agent(state, me).await;
    let view = match &memory {
        Some(memory) => view.with_memory(&memory.core, &memory.hidden),
        None => view,
    };
    // Its workspace tools, each call for a request of its (see `agent_tools`), and where it answers through them.
    let folders = view.folders(&state.layout);
    let caller =
        crate::agent_tools::Caller { asker: asker.clone(), agent: me.clone(), folders, place: Some(job.place()), request: None };
    // (With those that read the server, when an admin lets it at all, whoever started it: see `server_read`.)
    let reads_server = crate::server_read::offered(state, me).await;
    let tools = crate::agent_tools::Tools::open_in(state, caller, Some(&sockets))
        .inspect_err(|problem| tracing::warn!("The agent has no workspace tools for this work: {problem}"))
        .ok()
        .map(|tools| tools.reading_server(reads_server).remembering(memory.is_some()));
    let here = match &tools {
        Some(_) => crate::agent_tools::address(state, channel, thread_root, me.id).await,
        None => None,
    };
    let speaks = here.is_some();
    let told = match &tools {
        Some(_) => {
            let mut told = crate::agent_tools::told(here.is_some());
            if reads_server {
                told.push_str(crate::server_read::TOLD);
            }
            if crate::archiving::agent_may(state, me.id).await {
                told.push_str(crate::archiving::TOLD);
            }
            Some(told)
        }
        None => None,
    };
    let heads = heads(state).await;
    let workspace = crate::space::space(&state.db).await.map(|space| space.name).unwrap_or_default();
    // (Its memory tools come with its workspace tools: without them, it has only its core.)
    let remembered = match &memory {
        Some(_) => {
            let core = view.config().join(crate::memory::session::FILE);
            let told = crate::memory::tools::told(&core.display().to_string());
            Some(if tools.is_some() {
                told
            } else {
                format!("Your memory is kept by Polybius: its core for your session is {}, read only.", core.display())
            })
        }
        // (Its own file, and how large it is.)
        None => {
            let size = crate::memory::session::own_file_size(&state.layout.claude_config());
            Some(crate::memory::session::own_file_told(view.config(), size))
        }
    };
    let mut system = instructions(
        agent,
        &workspace,
        &identity,
        &copies,
        &view,
        &heads,
        told,
        remembered,
    );
    // (Other agents may work here too, each for itself: it is told who they are, so it leaves them what is theirs.)
    let others: Vec<String> = crate::agents::all(state)
        .await
        .iter()
        .filter(|a| a.id != me.id)
        .map(|a| format!("{} (@{})", a.display_name, a.username))
        .collect();
    if !others.is_empty() {
        system.push_str(&format!(
            "\n\nOther agents work in this workspace beside you: {}. Each has its own handle, memory, sessions and \
             copies, and works on its own account. A message in a channel is for the agents it mentions, and a direct \
             conversation for the agent it is with: leave to another agent what is asked of it, and never speak or act \
             as it. Write to another agent yourself whenever its help or knowledge is needed, or something of yours \
             concerns its work (in your direct conversation with it, or mentioning it in a channel): your message \
             reaches it as a person's would, and it works on it for the same person as you, with their rights. Never \
             wait for a person to pass it on, and never wake each other without need.",
            others.join(", ")
        ));
    }
    // (The server folders are at their own paths in its container.)
    if !mounts.is_empty() {
        let listed: Vec<String> = mounts
            .iter()
            .map(|m| match &m.only_for {
                Some(whose) if m.writable => format!("- {} (read and write, only for {whose})", m.path.display()),
                _ => format!("- {} (read only)", m.path.display()),
            })
            .collect();
        system.push_str(&format!(
            "\n\nThe team's live files on the server are mounted for you, outside any repository: what you change there \
             is not a commit and is not undone, and others' programs read it, so change only what the workspace's \
             {INSTRUCTIONS} lets you, and in a folder written to, only for those its admin lets you write there for \
             (check with `may` who is asking).\n{}",
            listed.join("\n")
        ));
    }
    if !archived.is_empty() {
        let listed: Vec<String> = archived
            .iter()
            .map(|(c, repo)| {
                let shown = view.shown(repo).unwrap_or_else(|| view::repository(&view::name(c)));
                format!("- #{} ({}): its repository {}", c.name, c.shown_name(), shown.display())
            })
            .collect();
        system.push_str(&format!(
            "\n\nArchived channels you may read, as the workspace's heads set it: no one is in them any more, and you \
             read them only, never change them (no copy, no commit; clone one into your home to look at its files). \
             Their messages: `read` with `#name`.\n{}",
            listed.join("\n")
        ));
    }
    system.push_str(&crate::channel_data::told(&data_folders, |c| view::data(&view::name(c))));
    // That it is told when someone joins the workspace, comes back online, downloads a file it sent, starts writing
    // near it or edits a message addressed to it.
    system.push_str(crate::joined::TOLD);
    system.push_str(crate::wake::TOLD);
    system.push_str(crate::downloads::TOLD);
    system.push_str(crate::writing::TOLD);
    system.push_str(crate::message_edits::notice::TOLD);
    system.push_str(crate::message_edits::notice::TRANSCRIBED);
    // The graphics cards, when the admin lets it use them.
    let gpu = match crate::agent_access::gpu_on(state, me.id).await {
        true => {
            let gpu = crate::agent_access::gpu_args(FsPath::new("/dev"), FsPath::new("/sys"));
            system.push_str(&crate::agent_access::gpu_told(&gpu, INSTRUCTIONS));
            gpu
        }
        false => Vec::new(),
    };
    // Its local system prompt, its own ways, last (see `local_prompt`).
    if let Some(own) = crate::local_prompt::text(state, me.id).await {
        system.push_str(&crate::local_prompt::told(&own));
    }
    let listed = tools.as_ref().map(crate::agent_tools::Tools::listed);
    let system = system_prompt(&system, listed.as_ref());
    Ok(Setup { copies, identity, tools, system, view, gpu, speaks })
}

/// The system prompt the agent is given, after its harness's own: Polybius's manual first (see `manual`: how its work
/// runs, and each of the tools of `listing`, the tool server's as this agent is given them), then what Polybius tells it
/// of the workspace and of this piece of work (`told`), then how its sessions go on. Rules of behaviour are not
/// Polybius's to give: they are each workspace's, in its `AGENTS.md`, which the harness reads.
fn system_prompt(told: &str, listing: Option<&serde_json::Value>) -> String {
    let manual = crate::manual::prompt(listing, &format!("mcp__{}__", crate::agent_tools::SERVER));
    format!(
        "# Polybius's manual for agents\n\n{manual}\n\n# This workspace and this piece of work\n\n{told}\n\n{}",
        crate::jobs::CONTINUING
    )
}

/// The longest of what an agent may be told in a piece of work, for the self-test: well past what a command line takes
/// as one argument (128 KiB on Linux), so that it shows the harness never puts it there.
pub(crate) const LONGEST_TOLD: usize = 512 * 1024;

/// Starts Claude Code's command line as a session's would be, with `program` in its place (one that only ends) and the
/// whole manual with every tool, then `LONGEST_TOLD` more: whether it starts, in `folder` (for the self-test, see
/// `selftest`).
pub(crate) fn longest_launch(folder: &FsPath, program: &FsPath) -> Result<(), String> {
    use crate::harness::{Harness, SessionSpec};
    let layout = Layout::within(folder);
    let sessions = layout.agent_session();
    let given = view::Given {
        layout: &layout,
        agent: "agent",
        copies: &[],
        archived: &[],
        data: &[],
        mounts: &[],
        masks: &[],
        sessions: &sessions,
    };
    let view = view::View::of(&given);
    let told = "Told at length. ".repeat(LONGEST_TOLD / 16);
    let system = system_prompt(&told, Some(&crate::agent_tools::every_tool()));
    let spec = SessionSpec {
        view: &view,
        folder: &sessions,
        session: "self-test",
        resuming: false,
        system: &system,
        model: Some("a-model"),
        effort: Some("high"),
        tools: None,
        compact_at: None,
    };
    let launch = crate::harness::claude_code::ClaudeCode::at(program).launch(&spec)?;
    let status = std::process::Command::new(&launch.program)
        .args(&launch.args)
        .envs(launch.env.iter().map(|(k, v)| (*k, v)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("Claude Code's command line did not start, told {} KiB ({e})", system.len() / 1024))?;
    if !status.success() {
        return Err(format!("its stand-in ended with {status}"));
    }
    let told = launch.mounts.iter().find(|m| m.container == FsPath::new(crate::harness::claude_code::SYSTEM_SHOWN));
    match told.map(|m| std::fs::read_to_string(&m.host)) {
        Some(Ok(written)) if written == system => Ok(()),
        Some(Ok(_)) => Err("what the agent is told was not written whole".into()),
        Some(Err(e)) => Err(format!("what the agent is told could not be read back ({e})")),
        None => Err("what the agent is told is not shown in its container".into()),
    }
}


/// Polybius's word when an agent's changes to a channel could not come in (`problem`): they are kept for next time.
pub(crate) fn not_in_yet(me: &User, channel: &Channel, problem: &str) -> Words {
    words("{agent}'s changes to #{channel} could not come in yet ({problem}); they are kept for next time.")
        .with("agent", &me.display_name)
        .with("channel", &channel.name)
        .with("problem", crate::ended::perhaps_ours(problem))
}

/// A program by name or path, as the server's `PATH` finds it.
pub(crate) fn which(bin: &str) -> Option<PathBuf> {
    let given = PathBuf::from(bin);
    if given.components().count() > 1 {
        return given.is_file().then_some(given);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(bin)).find(|p| p.is_file())
}

/// What could not be read in telling whether a copy holds new work (see `changed`).
enum Unread {
    /// The copy itself: it is then taken to hold some, and never reset over it.
    Copy(String),
    /// Its channel's repository: then nothing is done to the copy, which is left as it is.
    Repository(String),
}

/// Whether a copy holds something its repository does not have yet: files left uncommitted, or commits on no branch
/// of it (work that came in, onto the main branch or a branch of its own, is there already), on what it has out or on
/// its main branch, whatever it has out.
async fn changed(state: &AppState, copy: &Copy, repo: &FsPath) -> Result<bool, Unread> {
    let read = async |args: &[&str]| copy_git(state, &copy.path, None, args, &[]).await.map_err(Unread::Copy);
    if !read(&["status", "--porcelain"]).await?.is_empty() {
        return Ok(true);
    }
    let main = format!("refs/heads/{}", copy.main);
    let tips = [read(&["rev-parse", "HEAD"]).await?, read(&["for-each-ref", "--format=%(objectname)", &main]).await?];
    for tip in tips.iter().map(|tip| tip.trim()).filter(|tip| is_object_id(tip)) {
        if !in_channel(state, copy, repo, tip).await.map_err(Unread::Repository)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a commit of a copy is in its channel's repository already, on one of its branches: as it came in, signed,
/// if it did (see `signed`).
async fn in_channel(state: &AppState, copy: &Copy, repo: &FsPath, commit: &str) -> Result<bool, String> {
    let commit = signed::translate(state, copy.channel.id, commit).await;
    if commit == copy.base {
        return Ok(true);
    }
    let refs = state.git.refs(repo).await.map_err(|e| e.to_string())?;
    for (name, (_, tip)) in &refs {
        if name.starts_with("refs/heads/") && (*tip == commit || state.git.contains(repo, &commit, tip).await == Some(true)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where the agent's commits go: onto the main branch (merged if it moved, onto a branch of their own if they clash or
/// do not build on it), or straight onto a branch of their own, named for why (`kept`, `stopped`).
#[derive(Clone, Copy)]
enum Landing {
    Main,
    Branch(&'static str),
}

/// Brings what the agent did in a copy into its channel's repository: what it left uncommitted is committed first;
/// its commits leave the container as a bundle, which the repository takes in with all its checks; then they land as
/// `landing` says. Told in the channel like any push (the agent never joins it so: only its leads or a head add it).
/// Answers where they went, in words, if anywhere.
async fn bring_in(
    state: &AppState,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    landing: Landing,
) -> Result<Option<Words>, String> {
    bring_in_as(state, copy, me, asker, landing, true).await.map(|brought| brought.said)
}

/// Why a branch holds the agent's commits into a channel it is no longer a member of (taken out of it while it
/// worked): they never land on its main branch (see `session::landing_in`).
pub(crate) const REMOVED: &str = "removed";

/// Who asked, as said when no one is known (work kept from an earlier request).
const SOMEONE_EARLIER: &str = "someone, earlier";

/// What came of bringing a copy's work in.
struct Brought {
    /// Where it went, in words, if anywhere.
    said: Option<Words>,
    /// The copy's commit, when it came onto the main branch or was there already.
    tip: Option<String>,
    /// It went onto a branch of its own.
    branched: bool,
    /// What was left uncommitted was committed for it first.
    swept: bool,
}

/// `bring_in`, with what was left uncommitted too (`leftovers`), or only the commits (while the agent still works
/// there, in the background, say).
async fn bring_in_as(
    state: &AppState,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    landing: Landing,
    leftovers: bool,
) -> Result<Brought, String> {
    let (channel, main, base) = (&copy.channel, copy.main.as_str(), copy.base.as_str());
    let identity = Identity::of(me, &state.public_origin);
    let asked_by = asker.map_or_else(|| SOMEONE_EARLIER.to_owned(), |a| a.display_name.clone());
    let swept = leftovers && !copy_git(state, &copy.path, None, &["status", "--porcelain"], &[]).await?.is_empty();
    if swept {
        let message = format!("chore: what {} left uncommitted\n\nAsked-by: {asked_by}\n", me.display_name);
        // By whoever the work was for, as the agent's own commits there are, the agent the committer.
        let by = identity.making(copy.author.as_ref().unwrap_or(&identity));
        copy_git(state, &copy.path, None, &["add", "--all"], &[]).await?;
        copy_git(state, &copy.path, None, &["commit", "--quiet", "--no-verify", "-m", &message], &by).await?;
    }
    // (A design branch checked out is not the main branch: the main branch's commits are its own, see `designs`.)
    let head = if designs::on_a_design(state, copy).await { format!("refs/heads/{main}") } else { "HEAD".to_owned() };
    let tip = copy_git(state, &copy.path, None, &["rev-parse", &head], &[]).await?;
    if !is_object_id(&tip) {
        return Ok(Brought { said: None, tip: None, branched: false, swept });
    }
    if tip == base {
        return Ok(Brought { said: None, tip: Some(tip), branched: false, swept });
    }
    // Nothing new either when the main branch has it already (it came in earlier, from the same copy, perhaps signed:
    // then the copy is brought level with it).
    let repo = state.git.path_of(channel.id);
    let came_in = signed::translate(state, channel.id, &tip).await;
    let main_now = state.git.refs(&repo).await.ok().and_then(|refs| refs.get(&format!("refs/heads/{main}")).cloned());
    let on_main = match &main_now {
        Some((_, now)) => state.git.contains(&repo, &came_in, now).await == Some(true),
        None => false,
    };
    if came_in == base || on_main {
        signed::level(state, copy, &repo, &tip, &came_in, leftovers).await;
        return Ok(Brought { said: None, tip: Some(came_in), branched: false, swept });
    }
    // The commits leave the container as a bundle (written there, a link in its place never followed), so the
    // repository never reads the copy's own files, which the agent controls.
    static BUNDLES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let bundle = BUNDLES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let outgoing = state.layout.outgoing(bundle);
    let outgoing_text = outgoing.to_string_lossy().into_owned();
    in_folder(state, &copy.path, None, &[&system_program("rm"), "-f", "--", &outgoing_text], &[]).await?;
    let not_base = format!("^{base}");
    let bundled =
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, &head, &not_base], &[]).await;
    // (A tip that shares nothing with the main branch leaves nothing to exclude.)
    if bundled.is_err() {
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, &head], &[]).await?;
    }
    if !std::fs::symlink_metadata(&outgoing).is_ok_and(|m| m.is_file()) {
        return Err("the bundle of the commits is not where it should be".into());
    }

    let lock = state.git.push_lock(channel.id);
    let _held = lock.lock().await;
    crate::folders::flush_drafts(state, channel.id, &repo).await.map_err(|e| e.to_string())?;
    let before = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
    let full = format!("refs/heads/{main}");
    let now = before.get(&full).map(|(_, commit)| commit.clone()).ok_or("the main branch is gone")?;
    let incoming = "refs/polybius/agent-incoming";
    let fetched = state
        .git
        .run(&repo, &["fetch", "--quiet", "--no-tags", &outgoing_text, &format!("+{head}:{incoming}")], None, 4096)
        .await
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&outgoing);
    let result = match fetched {
        Ok(ran) if ran.ok => {
            // The notes they touched come in with their names as their titles (see `note_titles`).
            let message = format!("docs: the notes' titles say their names\n\nAsked-by: {asked_by}\n");
            let tip = crate::note_titles::follow(&state.git, &repo, base, &tip, &message, &identity)
                .await
                .unwrap_or_else(|| tip.clone());
            land(state, &repo, copy, me, &asked_by, &identity, &now, &tip, landing).await
        }
        Ok(ran) => Err(format!("git fetch failed: {}", ran.stderr.trim())),
        Err(problem) => Err(problem),
    };
    let _ = state.git.run(&repo, &["update-ref", "-d", incoming], None, 1024).await;
    if let Ok(landed) = &result {
        // The agent tells the channel (it joins none so: only its leads or a head add it). Commits held for their
        // authorship are not told as pushed: their notices would show them as from whom they name, before a head
        // decides.
        if !landed.held {
            crate::announce::said_in_channel(state, me, channel.id, &channel.name, &repo, &before).await;
        }
        // Work on a branch of its own is said in the channel too, for everyone there to see that it is not merged (by
        // Polybius, as a notice of its own).
        if let Some(notice) = &landed.notice {
            crate::ended::notice(state, channel, me, None, &notice.clone().into()).await;
        }
        // What reached the main branch may hold the agent's branches merged earlier.
        if landed.onto_main {
            unmerged::sweep(state, Some(channel.id)).await;
        }
        // The copy holds its commits as it made them: it is brought level with what they became, signed (its branch
        // moved only once nothing is at work in it: what was left uncommitted comes in only then).
        signed::level(state, copy, &repo, &tip, &landed.tip, leftovers).await;
    }
    result.map(|landed| Brought {
        said: Some(landed.said),
        tip: landed.onto_main.then_some(landed.tip),
        branched: !landed.onto_main,
        swept,
    })
}

/// Where the agent's commits went.
struct Landed {
    /// Where, in words, for the place the work was asked in.
    said: Words,
    /// They went onto the main branch.
    onto_main: bool,
    /// What the channel is told when they went onto a branch of their own instead.
    notice: Option<Words>,
    /// They are held on a branch of their own for their authorship, until a head decides (see `authorship`).
    held: bool,
    /// The agent's commit as it came in: signed (see `signed`), or as it was made (held, or nothing signed).
    tip: String,
}

/// Moves the channel's refs to take the agent's commits (`tip`, fetched), as `landing` says, once their authorship is
/// checked: the commits that would come in must be authored by whom the work was for or by the agent, and committed by
/// the agent, else they are held on a branch of their own until a head decides (see `authorship`). Answers where
/// they went.
#[allow(clippy::too_many_arguments)]
async fn land(
    state: &AppState,
    repo: &FsPath,
    copy: &Copy,
    me: &User,
    asked_by: &str,
    identity: &Identity,
    now: &str,
    tip: &str,
    landing: Landing,
) -> Result<Landed, String> {
    if let Some(hold) = authorship::check(state, repo, copy, me, tip).await? {
        return authorship::hold(state, repo, copy, me, asked_by, identity, tip, landing, hold).await;
    }
    land_checked(state, repo, copy, me, asked_by, identity, now, tip, landing).await
}

/// `land`, the commits' authorship checked (or approved by the admin). Only ever moves the main branch forward: to
/// the commits when they build on it (a fast-forward, checked against where it was), or to a merge of both when it moved
/// meanwhile, the conflicts in append-only logs resolved by keeping both sides (see `conflicts::merge_keeping_logs`);
/// only another conflict, or commits that do not build on where the work started (a rewritten history), puts them on a
/// branch of their own, made new. Nothing here forces a branch or rewrites what a channel's history holds.
#[allow(clippy::too_many_arguments)]
async fn land_checked(
    state: &AppState,
    repo: &FsPath,
    copy: &Copy,
    me: &User,
    asked_by: &str,
    identity: &Identity,
    now: &str,
    tip: &str,
    landing: Landing,
) -> Result<Landed, String> {
    let (channel, main, base) = (&copy.channel, copy.main.as_str(), copy.base.as_str());
    // The commits coming in are signed first (see `signed`): what lands, wherever, is what they became. A signature
    // that cannot be made leaves them as they were made.
    // (Whose names they may carry: the people the work was for, when they asked for it; else, from an earlier version's
    // copy, whom it named.)
    let mut people = if copy.in_their_name { copy.askers.clone() } else { Vec::new() };
    people.extend(copy.asked_for.as_ref().map(|u| u.id));
    let signer = signed::signer(state, me, people).await;
    let signed_tip = match &signer {
        Some(signer) => signed::sign_new(state, repo, channel.id, signer, tip).await.unwrap_or_else(|problem| {
            tracing::error!("The agent's commits in channel {} come in unsigned: {problem}", channel.id);
            tip.to_owned()
        }),
        None => tip.to_owned(),
    };
    let tip = signed_tip.as_str();
    // (Where the work started, as it came in too: the copy may hold commits of it as they were made.)
    let base_now = signed::translate(state, channel.id, base).await;
    let base = base_now.as_str();
    let range = format!("{now}..{tip}");
    let commits = state
        .git
        .run(repo, &["rev-list", "--count", &range], None, 64)
        .await
        .ok()
        .and_then(|r| r.text().trim().parse::<u64>().ok())
        .unwrap_or(0);
    let place = format!("#{}", channel.name);
    // What a branch of their own is said as, in the place and in the channel: loudly, for someone to merge it. (In
    // Polybius's words, of the agent in the third person.)
    let (place, a) = (&place, &me.display_name);
    let aside = |files: Vec<String>, why: &'static str| async move {
        let side = side_branch(state, repo, copy, me, identity, tip, why, files.clone()).await?;
        let reminded = words("{agent} is told of it at each of its turns until it is merged.").with("agent", a);
        let (here, there) = aside_words(why, commits, files_in_words(&files));
        let fill = |said: Words| {
            said.with("main", main).with("place", place).with("agent", a).with("branch", &side.branch).with("asked", asked_by)
        };
        Ok::<_, String>(Landed {
            said: words("**Not on {main}:** {what}: it is not on {main}. {reminded}")
                .with("main", main)
                .with("what", fill(here))
                .with("reminded", reminded.clone()),
            onto_main: false,
            notice: Some(
                words("**Not on {main}:** {what}: it is not on {main}. {reminded}")
                    .with("main", main)
                    .with("what", fill(there))
                    .with("reminded", reminded),
            ),
            held: false,
            tip: tip.to_owned(),
        })
    };
    // Onto the main branch only what builds on where the work started; anything else (a rewritten history, another
    // repository's) goes onto a branch of its own.
    let builds_on = state.git.contains(repo, base, tip).await == Some(true);
    match landing {
        Landing::Branch(why) => aside(Vec::new(), why).await,
        Landing::Main if !builds_on => aside(Vec::new(), "rewritten").await,
        Landing::Main if now == base || state.git.contains(repo, now, tip).await == Some(true) => {
            let full = format!("refs/heads/{main}");
            let moved = state
                .git
                .run_as(repo, &["update-ref", &full, tip, now], None, 1024, Some(identity))
                .await
                .map_err(|e| e.to_string())?;
            if !moved.ok {
                return Err(format!("{main} moved meanwhile: {}", moved.stderr.trim()));
            }
            Ok(Landed {
                said: counted(
                    commits,
                    "{agent}'s {n} commit went onto {main} in {place}.",
                    "{agent}'s {n} commits went onto {main} in {place}.",
                )
                .with("agent", a)
                .with("main", main)
                .with("place", place),
                onto_main: true,
                notice: None,
                held: false,
                tip: tip.to_owned(),
            })
        }
        Landing::Main => {
            let (tree, logs) = match crate::conflicts::merge_keeping_logs(&state.git, repo, now, tip).await {
                Ok(crate::conflicts::Merged::Tree { tree, logs }) => (tree, logs),
                Ok(crate::conflicts::Merged::Conflicts(files)) => return aside(files, "clashing").await,
                Err(problem) => {
                    tracing::warn!("The agent's work in channel {} could not be merged: {problem}", channel.id);
                    return aside(Vec::new(), "clashing").await;
                }
            };
            let what = what_merged(state, repo, now, tip, me).await;
            let kept = if logs.is_empty() {
                String::new()
            } else {
                format!("Both sides added to {}: every entry is kept, {main}'s first.\n\n", logs.join(", "))
            };
            let message = format!("Merge {what} into {main}\n\n{kept}Asked-by: {asked_by}\n");
            // By whoever the work was for, the agent the committer.
            let by = identity.making(copy.author.as_ref().unwrap_or(identity));
            let made = state
                .git
                .run_with(repo, &["commit-tree", &tree, "-p", now, "-p", tip], Some(message.into_bytes()), 1024, &by)
                .await
                .map_err(|e| e.to_string())?;
            let commit = made.text().trim().to_owned();
            if !made.ok || !is_object_id(&commit) {
                return Err(format!("git commit-tree failed: {}", made.stderr.trim()));
            }
            // Signed as the commits it merges are: by whom the work was for, else by the agent.
            let commit = match &signer {
                Some(signer) => signed::sign_one(state, repo, signer, &commit).await.unwrap_or_else(|problem| {
                    tracing::error!("The merge of the agent's work in channel {} comes in unsigned: {problem}", channel.id);
                    commit.clone()
                }),
                None => commit,
            };
            let full = format!("refs/heads/{main}");
            let moved = state
                .git
                .run_as(repo, &["update-ref", &full, &commit, now], None, 1024, Some(identity))
                .await
                .map_err(|e| e.to_string())?;
            if !moved.ok {
                return Err(format!("{main} moved meanwhile: {}", moved.stderr.trim()));
            }
            let logs: Said = if logs.is_empty() {
                Said::from("")
            } else {
                words(", both sides' entries kept in {files}").with("files", files_in_words(&logs)).into()
            };
            Ok(Landed {
                said: counted(
                    commits,
                    "{main} in {place} moved while {agent} worked, so its {n} commit came in with a merge{logs}.",
                    "{main} in {place} moved while {agent} worked, so its {n} commits came in with a merge{logs}.",
                )
                .with("main", main)
                .with("place", place)
                .with("agent", a)
                .with("logs", logs),
                onto_main: true,
                notice: None,
                held: false,
                tip: tip.to_owned(),
            })
        }
    }
}

/// Files, in words: the first few, and how many more.
fn files_in_words(files: &[String]) -> Said {
    const SHOWN: usize = 5;
    let shown = files.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    match files.len().saturating_sub(SHOWN) {
        0 => Said::from(shown),
        more => counted(more, "{files} and {n} more", "{files} and {n} more").with("files", shown).into(),
    }
}

/// Why the agent's commits (`commits` of them) went onto a branch of their own, said in the place the work was asked
/// in (`{main}`, `{place}`, `{agent}`, `{branch}` to fill) and in the channel (`{asked}` too), with the files that
/// clashed, if any.
fn aside_words(why: &str, commits: u64, files: Said) -> (Words, Words) {
    let files: Said = match &files {
        Said::Text(text) if text.is_empty() => Said::from(""),
        _ => words(" ({files})").with("files", files).into(),
    };
    let (here, there) = match why {
        "clashing" => (
            counted(
                commits,
                "{main} in {place} changed the same lines while {agent} worked{files}, so its {n} commit is on the branch {branch}",
                "{main} in {place} changed the same lines while {agent} worked{files}, so its {n} commits are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit (asked by {asked}) clashed with what {main} got meanwhile{files}, so it is on the branch {branch}",
                "{agent}'s {n} commits (asked by {asked}) clashed with what {main} got meanwhile{files}, so they are on the branch {branch}",
            ),
        ),
        "rewritten" => (
            counted(
                commits,
                "{agent}'s {n} commit in {place} did not build on {main}, so it is on the branch {branch}",
                "{agent}'s {n} commits in {place} did not build on {main}, so they are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit (asked by {asked}) did not build on {main}, so it is on the branch {branch}",
                "{agent}'s {n} commits (asked by {asked}) did not build on {main}, so they are on the branch {branch}",
            ),
        ),
        "leftovers" => (
            counted(
                commits,
                "{agent}'s {n} commit in {place} holds what it left uncommitted while it worked on several people's requests, so it is on the branch {branch}",
                "{agent}'s {n} commits in {place} hold what it left uncommitted while it worked on several people's requests, so they are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit holds what it left uncommitted while it worked on several people's requests, for none of them alone, so it is on the branch {branch}",
                "{agent}'s {n} commits hold what it left uncommitted while it worked on several people's requests, for none of them alone, so they are on the branch {branch}",
            ),
        ),
        "kept" => (
            counted(
                commits,
                "{agent}'s {n} commit in {place}, from an earlier request that did not finish, is on the branch {branch}",
                "{agent}'s {n} commits in {place}, from an earlier request that did not finish, are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit (asked by {asked}) came from an earlier request that did not finish, so it is on the branch {branch}",
                "{agent}'s {n} commits (asked by {asked}) came from an earlier request that did not finish, so they are on the branch {branch}",
            ),
        ),
        REMOVED => (
            counted(
                commits,
                "{agent}'s {n} commit in {place} came after it was taken out of the channel, so it is on the branch {branch}",
                "{agent}'s {n} commits in {place} came after it was taken out of the channel, so they are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit (asked by {asked}) came after it was taken out of the channel, so it is on the branch {branch}",
                "{agent}'s {n} commits (asked by {asked}) came after it was taken out of the channel, so they are on the branch {branch}",
            ),
        ),
        _ => (
            counted(
                commits,
                "{agent}'s {n} commit in {place} was left unfinished, so it is on the branch {branch}",
                "{agent}'s {n} commits in {place} were left unfinished, so they are on the branch {branch}",
            ),
            counted(
                commits,
                "{agent}'s {n} commit (asked by {asked}) was left unfinished (stopped, failed, or cut short by a restart or the session's limit), so it is on the branch {branch}",
                "{agent}'s {n} commits (asked by {asked}) were left unfinished (stopped, failed, or cut short by a restart or the session's limit), so they are on the branch {branch}",
            ),
        ),
    };
    (here.with("files", files.clone()), there.with("files", files))
}

/// Puts the agent's commits (`tip`) onto a branch of their own, named for why (`claude/clashing-…`), and keeps it in
/// the list of its branches not on the main branch, with the files that clashed (see `unmerged`).
#[allow(clippy::too_many_arguments)]
async fn side_branch(
    state: &AppState,
    repo: &FsPath,
    copy: &Copy,
    me: &User,
    identity: &Identity,
    tip: &str,
    why: &str,
    files: Vec<String>,
) -> Result<unmerged::Unmerged, String> {
    let at = crate::db::now() / 1000;
    let mut refused = String::new();
    // (A second branch within the same second gets a number after it.)
    for n in 0..5 {
        let branch = if n == 0 { format!("{}/{why}-{at}", me.username) } else { format!("{}/{why}-{at}-{n}", me.username) };
        let made = state
            .git
            .run_as(repo, &["update-ref", &format!("refs/heads/{branch}"), tip, ""], None, 1024, Some(identity))
            .await
            .map_err(|e| e.to_string())?;
        if made.ok {
            let side = unmerged::Unmerged { channel: copy.channel.id, branch, why: why.to_owned(), files, place: copy.place };
            unmerged::record(state, &side).await;
            return Ok(side);
        }
        refused = made.stderr;
    }
    Err(format!("git update-ref failed: {}", refused.trim()))
}

/// What the agent's commits from `now` to `tip` are, in a few words, for a merge's message: the newest one's subject,
/// quoted, and how many more there are.
async fn what_merged(state: &AppState, repo: &FsPath, now: &str, tip: &str, me: &User) -> String {
    let range = format!("{now}..{tip}");
    let subjects: Vec<String> = match state.git.run(repo, &["log", "--no-merges", "--format=%s", &range], None, 1 << 20).await {
        Ok(ran) if ran.ok => ran.text().lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    merged_in_words(&subjects, &me.display_name)
}

/// The commits merged, newest first by their subjects, in a few words (`agent`: whose work it is, for none).
fn merged_in_words(subjects: &[String], agent: &str) -> String {
    let Some(newest) = subjects.first() else { return format!("{agent}'s work") };
    let what = format!("\"{newest}\"");
    match subjects.len() - 1 {
        0 => what,
        1 => format!("{what} (and 1 more commit)"),
        more => format!("{what} (and {more} more commits)"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::ids::{c, m, u};
    #[test]
    fn a_deleted_channels_places_of_before_are_found_in_every_agents_folder() {
        let root = std::env::temp_dir().join(format!("polybius-places-before-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for path in [
            "ada/sessions/7-0",
            "ada/sessions/7-42",
            "ada/sessions/70-1",
            "ada/inbox/7-3",
            "ada/inbox/session",
            "bo/sessions/7-9",
            "bo/inbox/8-1",
            "bo/home/7-1",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        let mut found: Vec<String> = super::places_of_before(&root, 7)
            .into_iter()
            .map(|p| p.strip_prefix(&root).unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert_eq!(found, ["ada/inbox/7-3", "ada/sessions/7-0", "ada/sessions/7-42", "bo/sessions/7-9"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    use super::*;

    /// The container's command for Claude Code at `claude` (what its driver adds, without its command line).
    #[allow(clippy::too_many_arguments)]
    fn contained(
        bwrap: &FsPath,
        claude: &FsPath,
        view: &view::View,
        identity: &Identity,
        gpu: &[std::ffi::OsString],
        agent_tools: Option<&crate::agent_tools::Tools>,
        place: crate::jobs::Place,
        session: bool,
    ) -> tokio::process::Command {
        let launch = crate::harness::claude_code::ClaudeCode::at(claude).container(view, agent_tools.is_some());
        super::contained(bwrap, &launch, view, identity, gpu, agent_tools, &[], place, session)
    }

    /// Runs one of the build slot's programs as a container would (with `path` as its PATH, `{tools}` and `{real}` in
    /// it standing for its folder and the stand-ins' folder), with stand-ins for the real programs that note how they
    /// were run (and whether in the slot). Answers its exit code.
    fn slotted(folder: &FsPath, from: &FsPath, path: &str, program: &str, args: &[&str]) -> i32 {
        let tools = folder.join("tools");
        let path = path
            .replace("{tools}", &tools.to_string_lossy())
            .replace("{real}", &folder.join("real").to_string_lossy())
            .replace("{empty}", &folder.join("empty").to_string_lossy());
        std::process::Command::new(tools.join(program))
            .args(args)
            .current_dir(from)
            .env_clear()
            .env("PATH", path)
            .env("POLYBIUS_TOOLS", &tools)
            .env("POLYBIUS_BUILD_LOCK", folder.join("build.lock"))
            .env("POLYBIUS_WORK", folder.join("work"))
            .env("POLYBIUS_SESSION", "1-2")
            .env("LOG", folder.join("log"))
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    /// Git in a test's own working tree, as a tester.
    fn git_in(dir: &FsPath, args: &[&str]) -> String {
        git_with(dir, args, &[])
    }

    /// `git_in`, with `env` (who git writes as, say).
    fn git_with(dir: &FsPath, args: &[&str], env: &[(String, String)]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Tester", "-c", "user.email=tester@example.com", "-c", "core.hooksPath=/dev/null"])
            .args(["-c", "commit.gpgsign=false", "-c", "init.defaultBranch=dev"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Writes files in a working tree and commits them on the branch it is on.
    fn commit(tree: &FsPath, files: &[(&str, &str)], message: &str) -> String {
        commit_as(tree, files, message, &[])
    }

    /// `commit`, as `by` says (who git writes as).
    fn commit_as(tree: &FsPath, files: &[(&str, &str)], message: &str, by: &[(String, String)]) -> String {
        for (path, text) in files {
            let path = tree.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git_in(tree, &["add", "--all"]);
        git_with(tree, &["commit", "--quiet", "--allow-empty", "-m", message], by);
        git_in(tree, &["rev-parse", "HEAD"])
    }

    /// Who git writes as when the agent (3) commits, as the author `author` (none: itself), with the agent the
    /// committer.
    async fn agent_as(state: &AppState, author: Option<&Identity>) -> Vec<(String, String)> {
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let agent = Identity::of(&me, &state.public_origin);
        agent.making(author.unwrap_or(&agent))
    }

    /// A workspace to land the agent's work in: its admin (1, Ada), a member (2, Bo) and the agent (3, Claude).
    pub(super) async fn landing_workspace(name: &str) -> (AppState, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-landing-{name}-{}", std::process::id()));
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
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';",
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
            ))
            .await
            .unwrap();
        (state, data)
    }

    /// A channel (with its admin in it) whose repository holds `files` on dev, a working tree of it, and the commit.
    pub(super) async fn channel_with(state: &AppState, name: &str, files: &[(&str, &str)]) -> (Channel, PathBuf, PathBuf, String) {
        let id = crate::ids::new();
        {
            let conn = state.db.conn().await;
            let made = "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (?1, 'channel', ?2, ?3, 0)";
            conn.execute(made, (id, name, u(1))).await.unwrap();
            conn.execute("INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)", (id, u(1))).await.unwrap();
        }
        let channel = crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap();
        let repo = state.git.path_of(id);
        state.git.init(&repo, "dev").await.unwrap();
        let tree = state.layout.root().join(format!("tree-{name}"));
        std::fs::create_dir_all(&tree).unwrap();
        git_in(&tree, &["init", "--quiet"]);
        let base = commit(&tree, files, "docs: the start");
        git_in(&tree, &["push", "--quiet", &repo.to_string_lossy(), "dev"]);
        (channel, repo, tree, base)
    }

    /// The agent's commits, made from `base` as `by` says (who git writes as, see `agent_as`), each with its files,
    /// fetched into the repository; the working tree back on dev. Answers the last.
    fn agent_commits(
        tree: &FsPath,
        repo: &FsPath,
        by: &[(String, String)],
        base: &str,
        commits: &[(&[(&str, &str)], &str)],
    ) -> String {
        git_in(tree, &["checkout", "--quiet", "-B", "agent", base]);
        let mut tip = base.to_owned();
        for (files, message) in commits {
            tip = commit_as(tree, files, message, by);
        }
        git_in(tree, &["push", "--quiet", "--force", &repo.to_string_lossy(), "agent:refs/polybius/agent-incoming"]);
        git_in(tree, &["checkout", "--quiet", "dev"]);
        tip
    }

    /// What dev got meanwhile, pushed.
    fn dev_moves(tree: &FsPath, repo: &FsPath, files: &[(&str, &str)], message: &str) -> String {
        let now = commit(tree, files, message);
        git_in(tree, &["push", "--quiet", &repo.to_string_lossy(), "dev"]);
        now
    }

    /// Lands the agent's commits (`tip`) as `landing` says, from `base`, while dev is at `now`, for work asked at `place`.
    #[allow(clippy::too_many_arguments)]
    async fn landed(
        state: &AppState,
        channel: &Channel,
        repo: &FsPath,
        base: &str,
        now: &str,
        tip: &str,
        landing: Landing,
        place: crate::jobs::Place,
    ) -> Landed {
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let copy = Copy {
            channel: channel.clone(),
            repo: repo.to_path_buf(),
            path: repo.to_path_buf(),
            name: view::name(channel),
            main: "dev".into(),
            base: base.into(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: false,
            place: Some(place),
            own: None,
        };
        let identity = Identity::of(&me, &state.public_origin);
        let now = &dev_as_it_is(state, channel, repo, now).await;
        land(state, repo, &copy, &me, "Ada", &identity, now, tip, landing).await.unwrap()
    }

    /// Where dev is in the channel's repository, which a test knows as `now` (the agent's commit, as it made it, if
    /// dev is at what it became, signed).
    async fn dev_as_it_is(state: &AppState, channel: &Channel, repo: &FsPath, now: &str) -> String {
        let dev = state.git.branch(repo, "dev").await.unwrap();
        assert_eq!(signed::translate(state, channel.id, now).await, dev);
        dev
    }

    /// What the agent's commit `id` became as it came into `channel`, signed (itself if it was not made again).
    async fn became(state: &AppState, channel: &Channel, id: &str) -> String {
        signed::translate(state, channel.id, id).await
    }

    fn message_of(repo: &FsPath, commit: &str) -> String {
        git_in(repo, &["--git-dir", &repo.to_string_lossy(), "log", "-1", "--format=%B", commit])
    }

    fn file_at(repo: &FsPath, what: &str) -> String {
        git_in(repo, &["--git-dir", &repo.to_string_lossy(), "show", what])
    }

    const LOG: &str = "# Log\n\n## One\n\n- the first entry\n";

    #[tokio::test]
    async fn the_agents_work_lands_on_dev_fast_forward_or_merged_logs_and_all() {
        let (state, data) = landing_workspace("main").await;
        let place = (c(1), None);
        let start = [("Log.md", LOG), ("notes/DevLog.md", LOG), ("a.rs", "fn a() {}\n"), ("b.md", "b\n")];

        // Nothing moved on dev: its branch moves forward to the agent's commits.
        let (channel, repo, tree, base) = channel_with(&state, "forward", &start).await;
        let tip =
            agent_commits(&tree, &repo, &agent_as(&state, None).await, &base, &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a")]);
        let done = landed(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place).await;
        assert!(done.onto_main && done.notice.is_none());
        assert_eq!(done.said.english(), "Claude's 1 commit went onto dev in #forward.");
        assert_eq!(state.git.branch(&repo, "dev").await.unwrap(), done.tip);
        assert_eq!(became(&state, &channel, &tip).await, done.tip);

        // Dev moved elsewhere: a merge, named for what it brings.
        let (channel, repo, tree, base) = channel_with(&state, "clean", &start).await;
        let tip = agent_commits(
            &tree,
            &repo,
            &agent_as(&state, None).await,
            &base,
            &[(&[("a.rs", "fn a() { 1 }\n")], "fix(server): the answer is one")],
        );
        let now = dev_moves(&tree, &repo, &[("b.md", "b, better\n")], "docs: b");
        let done = landed(&state, &channel, &repo, &base, &now, &tip, Landing::Main, place).await;
        assert!(done.onto_main && done.notice.is_none());
        assert_eq!(done.said.english(), "dev in #clean moved while Claude worked, so its 1 commit came in with a merge.");
        let merge = state.git.branch(&repo, "dev").await.unwrap();
        assert_eq!(git_in(&repo, &["--git-dir", &repo.to_string_lossy(), "rev-parse", &format!("{merge}^1")]), now);
        assert_eq!(git_in(&repo, &["--git-dir", &repo.to_string_lossy(), "rev-parse", &format!("{merge}^2")]), done.tip);
        let message = message_of(&repo, &merge);
        assert_eq!(message, "Merge \"fix(server): the answer is one\" into dev\n\nAsked-by: Ada");
        assert_eq!(file_at(&repo, "dev:b.md"), "b, better");
        assert_eq!(file_at(&repo, "dev:a.rs"), "fn a() { 1 }");

        // Both added an entry to the logs (one in a folder): each log keeps both, dev's first, without markers.
        let (channel, repo, tree, base) = channel_with(&state, "logs", &start).await;
        let ours = format!("{LOG}\n## Two, by the agent\n\n- its entry\n");
        let theirs = format!("{LOG}\n## Two, on dev\n\n- dev's entry\n- and a second line\n");
        let first: &[(&str, &str)] = &[("Log.md", &ours), ("notes/DevLog.md", &ours), ("a.rs", "fn a() { 2 }\n")];
        let second: &[(&str, &str)] = &[("b.md", "b from the agent\n")];
        let tip = agent_commits(
            &tree,
            &repo,
            &agent_as(&state, None).await,
            &base,
            &[(first, "feat: two"), (second, "docs: b by the agent")],
        );
        let now = dev_moves(&tree, &repo, &[("Log.md", &theirs), ("notes/DevLog.md", &theirs)], "docs: two on dev");
        let done = landed(&state, &channel, &repo, &base, &now, &tip, Landing::Main, place).await;
        assert!(done.onto_main && done.notice.is_none(), "{}", done.said.english());
        assert_eq!(
            done.said.english(),
            "dev in #logs moved while Claude worked, so its 2 commits came in with a merge, both sides' entries kept in Log.md, \
             notes/DevLog.md."
        );
        let both =
            format!("{LOG}\n## Two, on dev\n\n- dev's entry\n- and a second line\n\n## Two, by the agent\n\n- its entry\n");
        for log in ["Log.md", "notes/DevLog.md"] {
            let merge = state.git.branch(&repo, "dev").await.unwrap();
            let ran = state.git.run(&repo, &["show", &format!("{merge}:{log}")], None, 1 << 20).await.unwrap();
            assert_eq!(ran.text(), both, "{log}");
        }
        assert_eq!(file_at(&repo, "dev:a.rs"), "fn a() { 2 }");
        assert_eq!(file_at(&repo, "dev:b.md"), "b from the agent");
        let message = message_of(&repo, "dev");
        assert_eq!(
            message,
            "Merge \"docs: b by the agent\" (and 1 more commit) into dev\n\nBoth sides added to Log.md, \
             notes/DevLog.md: every entry is kept, dev's first.\n\nAsked-by: Ada"
        );
        // Nothing was set aside.
        assert!(unmerged::sweep(&state, None).await.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_real_clash_goes_onto_a_branch_said_loudly_and_listed_until_merged() {
        let (state, data) = landing_workspace("clash").await;
        let (here, elsewhere) = ((c(1), Some(m(40))), (c(1), None));
        let start = [("Log.md", LOG), ("a.rs", "fn a() {}\n")];
        let (channel, repo, tree, base) = channel_with(&state, "polybius", &start).await;
        let ours = format!("{LOG}\n## Two\n\n- the agent's\n");
        let tip = agent_commits(
            &tree,
            &repo,
            &agent_as(&state, None).await,
            &base,
            &[(&[("Log.md", &ours), ("a.rs", "fn a() { 1 }\n")], "fix: a is one")],
        );
        let theirs = format!("{LOG}\n## Two\n\n- dev's\n");
        let now = dev_moves(&tree, &repo, &[("Log.md", &theirs), ("a.rs", "fn a() { 2 }\n")], "fix: a is two");
        let done = landed(&state, &channel, &repo, &base, &now, &tip, Landing::Main, here).await;

        // Dev stays as it was; the commits are on a branch of their own, said in the place and in the channel.
        assert!(!done.onto_main);
        assert_eq!(state.git.branch(&repo, "dev").await.unwrap(), now);
        let listed = unmerged::sweep(&state, None).await;
        assert_eq!(listed.len(), 1);
        let (clash, main) = &listed[0];
        assert_eq!(main, "dev");
        assert!(clash.branch.starts_with("claude/clashing-"), "{}", clash.branch);
        assert_eq!(state.git.branch(&repo, &clash.branch).await.unwrap(), done.tip);
        assert_eq!(
            (clash.why.as_str(), clash.files.clone(), clash.place),
            ("clashing", vec!["Log.md".into(), "a.rs".into()], Some(here))
        );
        let branch = &clash.branch;
        assert_eq!(
            done.said.english(),
            format!(
                "**Not on dev:** dev in #polybius changed the same lines while Claude worked (Log.md, a.rs), so its 1 \
                 commit is on the branch {branch}: it is not on dev. Claude is told of it at each of its turns until it is \
                 merged."
            )
        );
        let notice = done.notice.unwrap().english();
        assert!(notice.starts_with(
            "**Not on dev:** Claude's 1 commit (asked by Ada) clashed with what dev got meanwhile (Log.md, a.rs)"
        ));
        assert!(notice.contains(&format!("on the branch {branch}: it is not on dev.")), "{notice}");

        // Work a restart cut short, elsewhere: on a branch of its own too.
        let unfinished = agent_commits(&tree, &repo, &agent_as(&state, None).await, &now, &[(&[("b.md", "half\n")], "wip: b")]);
        let done = landed(&state, &channel, &repo, &now, &now, &unfinished, Landing::Branch("stopped"), elsewhere).await;
        assert!(
            !done.onto_main && done.said.english().contains("Claude's 1 commit in #polybius was left unfinished, so it is on"),
            "{}",
            done.said.english()
        );
        let stopped = unmerged::sweep(&state, None).await.into_iter().map(|(u, _)| u).find(|u| u.why == "stopped").unwrap();
        assert!(stopped.branch.starts_with("claude/stopped-"));

        // The agent is told of both as its turns begin, where it may change the channel; the one from where it is now
        // marked as such.
        let admin = crate::auth::user_by_id(&state.db, u(1)).await.unwrap().unwrap();
        let member = crate::auth::user_by_id(&state.db, u(2)).await.unwrap().unwrap();
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let told = unmerged::told(&state, &claude, &admin, here).await.unwrap();
        // (Its repository as the agent's container shows it.)
        let shown = view::repository(&view::name(&channel));
        let repository = shown.display();
        assert!(
            told.contains(&format!(
                "- #polybius: {branch} in {repository} (it clashed with dev in Log.md, a.rs; from this conversation)"
            )),
            "{told}"
        );
        assert!(
            told.contains(&format!(
                "- #polybius: {} in {repository} (unfinished: stopped, failed or cut short by a restart)\n",
                stopped.branch
            )),
            "{told}"
        );
        let told = unmerged::told(&state, &claude, &admin, elsewhere).await.unwrap();
        assert!(
            told.contains(&format!(
                "{} in {repository} (unfinished: stopped, failed or cut short by a restart; from this conversation)",
                stopped.branch
            )),
            "{told}"
        );
        assert!(!told.contains(&format!("{branch} in {repository} (it clashed with dev in Log.md, a.rs; from")), "{told}");
        // Not where the asker may not change the channel.
        assert!(unmerged::told(&state, &claude, &member, here).await.is_none());

        // Another agent's branch there is never this one's: it is told only of its own.
        let other = "aria/clashing-1".to_owned();
        git_in(&repo, &["--git-dir", &repo.to_string_lossy(), "update-ref", &format!("refs/heads/{other}"), &unfinished]);
        let aria = unmerged::Unmerged {
            channel: channel.id,
            branch: other.clone(),
            why: "clashing".into(),
            files: vec![],
            place: None,
        };
        unmerged::record(&state, &aria).await;
        let told = unmerged::told(&state, &claude, &admin, here).await.unwrap();
        assert!(!told.contains(&other), "{told}");

        // The clash merged into dev by Ada (a push of hers): no longer listed, and the agent is told so, where its work
        // was asked. The stopped branch, deleted by the agent itself: no longer listed either, and nothing to tell it.
        let told_of = |words: &'static str| {
            let state = state.clone();
            async move {
                crate::told::logged(&state, u(3), None, None, 50)
                    .await
                    .into_iter()
                    .filter(|n| n.words.contains(words))
                    .collect::<Vec<_>>()
            }
        };
        git_in(&tree, &["fetch", "--quiet", &repo.to_string_lossy(), branch]);
        git_in(&tree, &["merge", "--quiet", "-s", "ours", "-m", "merge: the clash, set aside", "FETCH_HEAD"]);
        git_in(&tree, &["push", "--quiet", &repo.to_string_lossy(), "dev"]);
        unmerged::after_change(&state, channel.id, &admin).await;
        let left: Vec<String> = unmerged::sweep(&state, Some(channel.id)).await.into_iter().map(|(u, _)| u.branch).collect();
        assert_eq!(left, [stopped.branch.clone(), other.clone()]);
        let brought = told_of("brought your branch").await;
        assert_eq!(brought.len(), 1);
        assert_eq!(brought[0].place, here);
        assert!(
            brought[0].words.starts_with(&format!("Ada brought your branch {branch} into dev in #polybius")),
            "{}",
            brought[0].words
        );
        git_in(&repo, &["--git-dir", &repo.to_string_lossy(), "update-ref", "-d", &format!("refs/heads/{}", stopped.branch)]);
        unmerged::after_change(&state, channel.id, &claude).await;
        assert!(told_of("deleted your branch").await.is_empty());
        assert!(unmerged::told(&state, &claude, &admin, here).await.is_none());
        // A design's work kept on a branch of its own, once on its design branch (`design/…`), has its home: no longer
        // listed, though never on dev, and the agent told where it went.
        let git_dir = repo.to_string_lossy().into_owned();
        let dev_tree = git_in(&repo, &["--git-dir", &git_dir, "rev-parse", "dev^{tree}"]);
        let design = git_in(&repo, &["--git-dir", &git_dir, "commit-tree", &dev_tree, "-p", "dev", "-m", "a design's"]);
        git_in(&repo, &["--git-dir", &git_dir, "update-ref", "refs/heads/claude/kept-9", &design]);
        let kept = unmerged::Unmerged {
            channel: channel.id,
            branch: "claude/kept-9".into(),
            why: "kept".into(),
            files: vec![],
            place: Some(here),
        };
        unmerged::record(&state, &kept).await;
        assert!(unmerged::told(&state, &claude, &admin, here).await.is_some_and(|t| t.contains("claude/kept-9")));
        git_in(&repo, &["--git-dir", &git_dir, "update-ref", "refs/heads/design/look", &design]);
        unmerged::after_change(&state, channel.id, &admin).await;
        assert!(unmerged::told(&state, &claude, &admin, here).await.is_none());
        let filed = told_of("into design/look").await;
        assert!(filed[0].words.starts_with("Ada brought your branch claude/kept-9 into design/look in #polybius"), "{filed:?}");
        // (A branch of no agent's, deleted: no one to tell.)
        git_in(&repo, &["--git-dir", &repo.to_string_lossy(), "update-ref", "-d", &format!("refs/heads/{other}")]);
        unmerged::after_change(&state, channel.id, &admin).await;
        assert!(told_of("deleted your branch").await.is_empty());
        let rows = state
            .db
            .conn()
            .await
            .query("SELECT COUNT(*) FROM agent_branches", ())
            .await
            .unwrap()
            .next()
            .await
            .unwrap()
            .unwrap()
            .get::<i64>(0)
            .unwrap();
        assert_eq!(rows, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Lands the agent's commits (`tip`) as `landing` says, from `base`, while dev is at `now`, for work asked at
    /// `place` by `asked_for` (none: a scheduled wake-up, in the admin's name), its authorship checked as bringing them in
    /// does.
    #[allow(clippy::too_many_arguments)]
    async fn landed_for(
        state: &AppState,
        channel: &Channel,
        repo: &FsPath,
        base: &str,
        now: &str,
        tip: &str,
        landing: Landing,
        place: crate::jobs::Place,
        asked_for: Option<&User>,
    ) -> Landed {
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let copy = Copy {
            channel: channel.clone(),
            repo: repo.to_path_buf(),
            path: repo.to_path_buf(),
            name: view::name(channel),
            main: "dev".into(),
            base: base.into(),
            writable: true,
            author: match asked_for {
                Some(user) => crate::signing::author_for(state, user).await,
                None => None,
            },
            asked_for: asked_for.cloned(),
            askers: asked_for.map(|u| vec![u.id]).unwrap_or_default(),
            in_their_name: true,
            place: Some(place),
            own: None,
        };
        let identity = Identity::of(&me, &state.public_origin);
        let asked_by = asked_for.map_or("Ada", |u| u.display_name.as_str());
        let now = &dev_as_it_is(state, channel, repo, now).await;
        land(state, repo, &copy, &me, asked_by, &identity, now, tip, landing).await.unwrap()
    }

    /// The newest card of held commits, by its id.
    async fn newest_held_card(state: &AppState) -> Option<Id> {
        let cards = crate::approvals::held_commits_cards(&state.db).await.unwrap();
        cards.last().map(|(id, _, _)| *id)
    }

    #[tokio::test]
    async fn a_commit_changing_an_agents_md_waits_for_the_channels_leads_or_a_head() {
        use axum::{
            Json,
            extract::{Path, State},
        };
        let (state, data) = landing_workspace("instructions").await;
        let start = [("a.rs", "fn a() {}\n"), ("AGENTS.md", "# Rules\n"), ("docs/AGENTS.md", "# Docs\n")];
        let (channel, repo, tree, base) = channel_with(&state, "rules", &start).await;
        // Bo leads the channel; Cy is a member of it, and neither is a head.
        {
            let conn = state.db.conn().await;
            let cy = "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                      VALUES (?1, 'cy', 'Cy', 'member', 0, 4)";
            conn.execute(cy, [u(4)]).await.unwrap();
            let lead = "INSERT INTO members (channel_id, user_id, joined_at, role) VALUES (?1, ?2, 0, 'lead')";
            conn.execute(lead, (channel.id, u(2))).await.unwrap();
            let member = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
            conn.execute(member, (channel.id, u(4))).await.unwrap();
            // (The agent works there: what becomes of its cards is told to it there.)
            conn.execute(member, (channel.id, u(3))).await.unwrap();
        }
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude, cy) = (users[0].clone(), users[1].clone(), users[2].clone(), users[3].clone());
        let place = (channel.id, None);
        let dev = || async { state.git.branch(&repo, "dev").await.unwrap() };
        let decide_as = |who: &User, id: Id, allow: bool| {
            let me = crate::auth::CurrentUser(who.clone());
            crate::approvals::decide(State(state.clone()), me, Path(id), Json(polybius_protocol::Decide { allow }))
        };
        let card_of = |id: Id| {
            let db = state.db.clone();
            async move { crate::chat::message_by_id(&db, id).await.unwrap().unwrap() }
        };
        // (What became of its requests wakes the agent: see `approvals::late`.)
        let told_of = |id: Id| {
            let request = format!("(request {id})");
            crate::approvals::told_in_tests().iter().find(|t| t.said.contains(&request)).map(|t| (t.place, t.said.clone(), t.person))
        };
        let own = agent_as(&state, None).await;

        // A commit that changes no AGENTS.md comes in as before.
        let tip = agent_commits(&tree, &repo, &own, &base, &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a")]);
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert!(newest_held_card(&state).await.is_none());
        let now = tip;

        // One that changes the root's AGENTS.md, for Bo who may change the channel, is held on a branch of its own, with a
        // card in the channel for its leads and the heads; the work's other commits wait with it.
        let tip = agent_commits(
            &tree,
            &repo,
            &own,
            &now,
            &[(&[("b.md", "b\n")], "docs: b"), (&[("AGENTS.md", "# Rules\n\nTest first.\n")], "docs: test first")],
        );
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(!done.onto_main && done.held, "{}", done.said.english());
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        let held = unmerged::held(&state, channel.id).await;
        assert_eq!(held.len(), 1);
        let branch = held[0].branch.clone();
        assert!(branch.starts_with("claude/instructions-"), "{branch}");
        assert_eq!(held[0].why, "instructions");
        assert_eq!(
            done.said.english(),
            format!(
                "**Not on dev:** Claude's 2 commits in #rules include 1 that change AGENTS.md, so they are on the branch \
                 {branch} until the channel's leads or a head approve or deny them: it is not on dev."
            )
        );
        let id = newest_held_card(&state).await.unwrap();
        let card = card_of(id).await;
        // (Its first copy is its lead's, in Bo's own conversation with the agent; then the head's.)
        let direct = |who: &User| {
            let (db, who, agent) = (state.db.clone(), who.id, claude.id);
            async move { crate::chat::direct_of(&db, agent, who).await.unwrap().unwrap().id }
        };
        assert!(card.by_polybius && card.channel_id == direct(&bo).await);
        assert!(
            card.body.starts_with("Claude made 1 commit changing AGENTS.md in #rules (asked by Bo): approve to bring it in, or deny.")
                && card.body.ends_with("#rules's leads and the workspace's heads are asked, each here: whoever decides first decides for all."),
            "{}",
            card.body
        );
        assert_eq!(card.permission.as_ref().unwrap().targets, ["Bo", "Ada"]);
        let request = card.permission.unwrap();
        assert_eq!((request.deciders.as_str(), request.state.as_str()), ("leads", "pending"));
        assert_eq!(request.authorship.unwrap().instructions, ["AGENTS.md"]);
        // Neither a member who does not lead it nor the agent decides it; its lead approves it, and it comes in.
        assert!(matches!(decide_as(&cy, id, true).await, Err(crate::error::ApiError::Forbidden(_))));
        assert!(matches!(decide_as(&claude, id, true).await, Err(crate::error::ApiError::Forbidden(_))));
        let decided = decide_as(&bo, id, true).await.unwrap().0;
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("allowed", Some("Bo")));
        assert_eq!(dev().await, became(&state, &channel, &tip).await);
        assert_eq!(file_at(&repo, "dev:AGENTS.md"), "# Rules\n\nTest first.");
        assert!(unmerged::held(&state, channel.id).await.is_empty());
        let told = told_of(id).unwrap().1;
        assert!(told.contains("for the instructions they change were decided") && told.contains("Approved by Bo"), "{told}");
        let now = tip;

        // One that changes an AGENTS.md in a folder is held too; denied (by a head), it stays out, and the agent is told.
        let tip = agent_commits(&tree, &repo, &own, &now, &[(&[("docs/AGENTS.md", "# Docs\n\nShort.\n")], "docs: short")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.held && done.said.english().contains("changes docs/AGENTS.md"), "{}", done.said.english());
        let id = newest_held_card(&state).await.unwrap();
        let branch = unmerged::held(&state, channel.id).await[0].branch.clone();
        let decided = decide_as(&ada, id, false).await.unwrap().0;
        assert_eq!(decided.state, "denied");
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        assert_eq!(file_at(&repo, "dev:docs/AGENTS.md"), "# Docs");
        assert_eq!(state.git.branch(&repo, &branch).await.unwrap(), tip);
        let held = unmerged::held(&state, channel.id).await;
        assert_eq!((held.len(), held[0].why.as_str()), (1, "instructions-denied"));
        let told = told_of(id).unwrap().1;
        assert!(told.contains("Denied by Ada") && told.contains("Leave that branch"), "{told}");

        // Attributed to Ada while it worked for Bo, and changing AGENTS.md: the heads' card, which the lead cannot decide.
        let as_ada = agent_as(&state, Some(&Identity::of(&ada, &state.public_origin))).await;
        let tip = agent_commits(&tree, &repo, &as_ada, &now, &[(&[("AGENTS.md", "# Rules, Ada's\n")], "docs: Ada's rules")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.held && done.said.english().contains("The work also changes AGENTS.md."), "{}", done.said.english());
        let id = newest_held_card(&state).await.unwrap();
        let request = card_of(id).await.permission.unwrap();
        assert_eq!(request.deciders, "heads");
        assert!(matches!(decide_as(&bo, id, true).await, Err(crate::error::ApiError::Forbidden(_))));
        assert_eq!(dev().await, became(&state, &channel, &now).await);

        // A CLAUDE.md in a folder, or anything in a `.claude` folder, is held the same way, with the same card.
        let changes = [(".claude/commands/ship.md", "Ship it.\n"), ("web/CLAUDE.md", "# Web\n")];
        let tip = agent_commits(&tree, &repo, &own, &now, &[(&changes, "docs: claude's own")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.held && !done.onto_main, "{}", done.said.english());
        assert!(done.said.english().contains(".claude/commands/ship.md and web/CLAUDE.md"), "{}", done.said.english());
        let request = card_of(newest_held_card(&state).await.unwrap()).await.permission.unwrap();
        assert_eq!(request.deciders, "leads");
        assert_eq!(request.authorship.unwrap().instructions, [".claude/commands/ship.md", "web/CLAUDE.md"]);
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agents_commits_come_in_only_as_whom_it_worked_for_or_itself() {
        use axum::{
            Json,
            extract::{Path, State},
        };
        let (state, data) = landing_workspace("guard").await;
        let (channel, repo, tree, base) = channel_with(&state, "guard", &[("a.rs", "fn a() {}\n")]).await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, u(2))).await.unwrap();
        // (The agent works there: what becomes of its cards is told to it there.)
        state.db.conn().await.execute(joined, (channel.id, u(3))).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (users[0].clone(), users[1].clone(), users[2].clone());
        let place = (channel.id, None);
        let named = |u: &User| Identity::of(u, &state.public_origin);
        let dev = || async { state.git.branch(&repo, "dev").await.unwrap() };
        let decide_as = |who: &User, id: Id, allow: bool| {
            let me = crate::auth::CurrentUser(who.clone());
            crate::approvals::decide(State(state.clone()), me, Path(id), Json(polybius_protocol::Decide { allow }))
        };
        let card_of = |id: Id| {
            let db = state.db.clone();
            async move { crate::chat::message_by_id(&db, id).await.unwrap().unwrap() }
        };

        // Authored by whom it worked for (Bo), then by itself: both come in.
        let (as_bo, own) = (agent_as(&state, Some(&named(&bo))).await, agent_as(&state, None).await);
        let tip = agent_commits(&tree, &repo, &as_bo, &base, &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a, for Bo")]);
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        let now = tip;
        let tip = agent_commits(&tree, &repo, &own, &now, &[(&[("b.md", "b\n")], "docs: b, on its own")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        let now = tip;
        assert!(newest_held_card(&state).await.is_none());

        // Authored as Ada while it worked for Bo: held on a branch of its own, dev as it was, and a card for the admin.
        let as_ada = agent_as(&state, Some(&named(&ada))).await;
        let forged = agent_commits(&tree, &repo, &as_ada, &now, &[(&[("c.md", "c\n")], "feat: c, said to be Ada's")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &forged, Landing::Main, place, Some(&bo)).await;
        assert!(!done.onto_main && done.held);
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        let held = unmerged::held(&state, channel.id).await;
        assert_eq!(held.len(), 1);
        let branch = held[0].branch.clone();
        assert!(branch.starts_with("claude/authorship-"), "{branch}");
        assert_eq!((held[0].why.as_str(), held[0].files.clone()), ("authorship", vec![forged.clone()]));
        assert_eq!(state.git.branch(&repo, &branch).await.unwrap(), forged);
        let as_written = format!("Ada ({})", named(&ada).address);
        assert_eq!(
            done.said.english(),
            format!(
                "**Not on dev:** Claude's 1 commit in #guard is attributed to {as_written}, so it is on the branch \
                 {branch} until a head approves or denies it: it is not on dev."
            )
        );
        assert_eq!(
            done.notice.unwrap().english(),
            format!(
                "**Not on dev:** Claude's 1 commit (asked by Bo) is attributed to {as_written}, so it is on the branch \
                 {branch} until a head approves or denies it: it is not on dev."
            )
        );
        // The card is Polybius's, in the head's own conversation with the agent, naming the commit and who asked.
        let id = newest_held_card(&state).await.unwrap();
        let card = card_of(id).await;
        let adas = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap().id;
        assert!(card.by_polybius && card.channel_id == adas);
        let short = &forged[..7];
        assert_eq!(
            card.body,
            format!(
                "Claude made 1 commit attributed to {as_written} in #guard (asked by Bo): approve to bring it in, or \
                 deny.\n- `{short}` feat: c, said to be Ada's, by {as_written}\nIt waits on the branch {branch}.\nEvery \
                 head is asked, each here: whoever decides first decides for all."
            )
        );
        let request = card.permission.unwrap();
        let shown = request.authorship.unwrap();
        assert_eq!((request.deciders.as_str(), request.state.as_str()), ("heads", "pending"));
        assert_eq!((shown.channel.as_str(), shown.asked_by.as_deref()), ("#guard", Some("Bo")));
        assert_eq!((shown.commits[0].id.as_str(), shown.commits[0].author.as_str()), (short, as_written.as_str()));
        // What was built on it meanwhile is held too, without another card.
        let built = agent_commits(&tree, &repo, &own, &forged, &[(&[("g.md", "g\n")], "docs: g, on top")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &built, Landing::Branch("stopped"), place, Some(&bo)).await;
        assert!(
            done.held && done.said.english().contains("which wait for a head's decision already"),
            "{}",
            done.said.english()
        );
        assert_eq!(newest_held_card(&state).await, Some(id));
        let on_top = unmerged::held(&state, channel.id).await.into_iter().find(|u| u.branch != branch).unwrap().branch;
        // Neither Bo, who asked, nor the agent decides it.
        assert!(matches!(decide_as(&bo, id, true).await, Err(crate::error::ApiError::Forbidden(_))));
        assert!(matches!(decide_as(&claude, id, true).await, Err(crate::error::ApiError::Forbidden(_))));
        // The admin approves it: it comes in, its branch goes, and the card says where it went.
        let decided = decide_as(&ada, id, true).await.unwrap().0;
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("allowed", Some("Ada")));
        let went = "Claude's 1 commit went onto dev in #guard.";
        assert_eq!(decided.authorship.unwrap().outcome.as_deref(), Some(went));
        assert_eq!(dev().await, became(&state, &channel, &forged).await);
        assert!(state.git.branch(&repo, &branch).await.is_err());
        assert!(card_of(id).await.body.ends_with(&format!("\n\nApproved by Ada. {went}")));
        // The agent is told, where the work was asked.
        // (What became of its requests wakes the agent: see `approvals::late`.)
        let decided_told = |id: Id| {
            let request = format!("(request {id})");
            crate::approvals::told_in_tests().iter().find(|t| t.said.contains(&request)).map(|t| (t.place, t.said.clone(), t.person))
        };
        let told = decided_told(id).unwrap();
        assert_eq!((told.0, told.2), (place, bo.id));
        assert!(
            told.1.starts_with(&format!(
                "A head decided your commits held for their authorship on {branch} in #guard (request {id}). Approved by Ada. {went}"
            )),
            "{}",
            told.1
        );
        // What was built on it is let go: the agent is told to merge it, as its other branches.
        assert!(unmerged::held(&state, channel.id).await.is_empty());
        let told = unmerged::told(&state, &claude, &bo, place).await.unwrap();
        assert!(
            told.contains(&format!(
                "{on_top} in {} (held for the authorship of commits a head approved since",
                view::repository(&view::name(&channel)).display()
            )),
            "{told}"
        );
        let now = forged;

        // Bo's name with an address that is not his: held, then denied, it stays out.
        let fake = Identity { name: "Bo".into(), address: "bo@elsewhere.example".into() };
        let forged =
            agent_commits(&tree, &repo, &agent_as(&state, Some(&fake)).await, &now, &[(&[("d.md", "d\n")], "feat: d")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &forged, Landing::Main, place, Some(&bo)).await;
        assert!(
            done.held && done.said.english().contains("attributed to Bo (bo@elsewhere.example)"),
            "{}",
            done.said.english()
        );
        let id = newest_held_card(&state).await.unwrap();
        let branch = unmerged::held(&state, channel.id).await[0].branch.clone();
        assert_eq!(decide_as(&ada, id, false).await.unwrap().0.state, "denied");
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        assert_eq!(state.git.branch(&repo, &branch).await.unwrap(), forged);
        let held = unmerged::held(&state, channel.id).await;
        assert_eq!((held.len(), held[0].why.as_str()), (1, "authorship-denied"));
        assert!(
            card_of(id).await.body.ends_with(&format!("\n\nDenied by Ada: it stays on the branch {branch}, not brought in."))
        );
        let told = decided_told(id).unwrap().1;
        assert!(told.contains("Denied by Ada") && told.contains("Leave that branch (never merge it yourself)"), "{told}");
        let told = unmerged::told(&state, &claude, &ada, place).await.unwrap();
        assert!(
            told.contains(&format!(
                "- #guard: {branch} in {} (a head denied or withdrew them; from this conversation)",
                view::repository(&view::name(&channel)).display()
            )),
            "{told}"
        );
        assert!(told.contains("Leave them: never merge them yourself") && told.contains("Merge each"), "{told}");
        assert!(
            !told.contains(&format!("{branch} in {} (held for", view::repository(&view::name(&channel)).display())),
            "{told}"
        );
        // The same commits brought again (a lane, at every session's end) stay on that branch: no new one, no card.
        let done = landed_for(&state, &channel, &repo, &now, &now, &forged, Landing::Branch("kept"), place, Some(&bo)).await;
        assert!(done.held && done.said.english().contains(&format!("on the branch {branch}")), "{}", done.said.english());
        assert_eq!(unmerged::held(&state, channel.id).await.len(), 1);
        assert_eq!(newest_held_card(&state).await, Some(id));
        // Work built on them is held too, but not put to the admin again.
        let built = agent_commits(&tree, &repo, &own, &forged, &[(&[("e.md", "e\n")], "feat: e")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &built, Landing::Branch("stopped"), place, Some(&bo)).await;
        assert!(
            done.held && done.said.english().contains("include 1 attributed to Bo (bo@elsewhere.example), which a head denied or withdrew"),
            "{}",
            done.said.english()
        );
        assert_eq!(newest_held_card(&state).await, Some(id));
        assert_eq!(dev().await, became(&state, &channel, &now).await);

        // A scheduled wake-up, which no one asked for, authors only as the agent: Bo's name on its commit is held.
        let looked = agent_commits(&tree, &repo, &as_bo, &now, &[(&[("f.md", "f\n")], "docs: f")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &looked, Landing::Main, place, None).await;
        assert!(done.held && done.notice.as_ref().is_some_and(|n| n.english().contains("(on its own)")), "{:?}", done.notice);
        let id = newest_held_card(&state).await.unwrap();
        assert!(card_of(id).await.body.contains("in #guard (on its own): approve to bring it in, or deny."));
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        // Its branch moved since, the head's approval comes too late: nothing comes in, and the agent is told, on its
        // own account (no one asked), to merge what the branch holds now if the work is still wanted.
        let mut late = None;
        for held in unmerged::held(&state, channel.id).await {
            if state.git.branch(&repo, &held.branch).await.ok().as_deref() == Some(looked.as_str()) {
                late = Some(held.branch);
            }
        }
        let late = late.expect("the wake-up's branch");
        let moved = agent_commits(&tree, &repo, &own, &looked, &[(&[("f.md", "f, again\n")], "docs: f, again")]);
        let full = format!("refs/heads/{late}");
        assert!(state.git.run(&repo, &["update-ref", &full, &moved], None, 1024).await.unwrap().ok);
        assert!(matches!(decide_as(&ada, id, true).await, Err(crate::error::ApiError::Conflict(_))));
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        let told = decided_told(id).unwrap();
        assert_eq!((told.0, told.2), (place, claude.id));
        assert!(told.1.contains("Outdated: the branch") && told.1.contains("If that work is still wanted"), "{}", told.1);

        // The channel's history only grows: work that does not build on dev goes onto a branch of its own.
        let rewritten = agent_commits(&tree, &repo, &own, &base, &[(&[("a.rs", "fn a() { 9 }\n")], "fix: a, again")]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &rewritten, Landing::Main, place, Some(&bo)).await;
        assert!(
            !done.onto_main && !done.held && done.said.english().contains("did not build on dev"),
            "{}",
            done.said.english()
        );
        assert_eq!(dev().await, became(&state, &channel, &now).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Who made a commit in the repository, and its signature as git verifies it with Polybius's signers' list:
    /// `author name|author address|committer name|committer address|G` (`G`: a good signature, `N`: none).
    fn made_by(state: &AppState, repo: &FsPath, commit: &str) -> String {
        let signers = format!("gpg.ssh.allowedSignersFile={}", crate::signing::allowed_signers_file(&state.layout).display());
        let repo_text = repo.to_string_lossy();
        git_in(repo, &["--git-dir", &repo_text, "-c", &signers, "log", "-1", "--format=%an|%ae|%cn|%ce|%G?", commit])
    }

    /// The agent's copy of `channel`, from `base`, for work the people `askers` asked for in `place`.
    fn copy_for(channel: &Channel, repo: &FsPath, base: &str, askers: Vec<Id>, place: crate::jobs::Place) -> Copy {
        Copy {
            channel: channel.clone(),
            repo: repo.to_path_buf(),
            path: repo.to_path_buf(),
            name: view::name(channel),
            main: "dev".into(),
            base: base.into(),
            writable: true,
            author: None,
            asked_for: None,
            askers,
            in_their_name: true,
            place: Some(place),
            own: None,
        }
    }

    #[tokio::test]
    async fn each_commit_comes_in_only_for_someone_who_asked_and_may_change_the_channel() {
        let (state, data) = landing_workspace("rights").await;
        let (channel, repo, tree, base) = channel_with(&state, "rights", &[("a.md", "a\n")]).await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude) = (&users[0], &users[1], &users[2]);
        let place = (channel.id, Some(m(77)));
        let identity = Identity::of(claude, &state.public_origin);
        let as_agent = agent_as(&state, None).await;
        let repo_text = repo.to_string_lossy().into_owned();
        let rev = |what: &str| git_in(&repo, &["--git-dir", &repo_text, "rev-parse", what]);

        // Bo asked, but he is not in the channel: the commit made for him waits for a head, and the agent is told
        // which, where and for whom.
        let tip = agent_commits(&tree, &repo, &as_agent, &base, &[(&[("b.md", "b\n")], "docs: b\n\nAsked-by: Bo")]);
        let copy = copy_for(&channel, &repo, &base, vec![bo.id], place);
        let done = land(&state, &repo, &copy, claude, "Bo", &identity, &base, &tip, Landing::Main).await.unwrap();
        let said = done.said.english();
        assert!(done.held && !done.onto_main, "{said}");
        assert!(said.contains("is for Bo (\u{FF20}bo), who may not change that channel"), "{said}");
        assert_eq!(rev("dev"), base);
        let told = crate::told::logged(&state, claude.id, None, None, 5).await;
        assert!(told.iter().any(|t| t.words.contains("who may not change that channel") && t.words.contains("docs: b")));
        let held = unmerged::held(&state, channel.id).await;
        assert_eq!(held.len(), 1);

        // Once he is in it, the agent's commit for him comes in as his, signed with his key.
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, bo.id)).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let tip = agent_commits(&tree, &repo, &as_agent, &base, &[(&[("c.md", "c\n")], "docs: c\n\nAsked-by: Bo")]);
        let copy = copy_for(&channel, &repo, &base, vec![bo.id], place);
        let done = land(&state, &repo, &copy, claude, "Bo", &identity, &base, &tip, Landing::Main).await.unwrap();
        assert!(done.onto_main, "{}", done.said.english());
        let bo_at = Identity::of(bo, &state.public_origin);
        assert_eq!(made_by(&state, &repo, "dev"), format!("Bo|{a}|Bo|{a}|G", a = bo_at.address));
        let now = rev("dev");
        git_in(&tree, &["fetch", "--quiet", &repo_text, "dev"]);

        // Naming someone who did not ask for this work (a head, even): held, as attributed to them.
        let tip = agent_commits(&tree, &repo, &as_agent, &now, &[(&[("d.md", "d\n")], "docs: d\n\nAsked-by: Ada")]);
        let copy = copy_for(&channel, &repo, &now, vec![bo.id], place);
        let done = land(&state, &repo, &copy, claude, "Bo", &identity, &now, &tip, Landing::Main).await.unwrap();
        assert!(done.held && done.said.english().contains("is attributed to Ada (\u{FF20}ada)"), "{}", done.said.english());

        // Naming no one of the workspace: held, the line said.
        let tip = agent_commits(&tree, &repo, &as_agent, &now, &[(&[("e.md", "e\n")], "docs: e\n\nAsked-by: Zed")]);
        let done = land(&state, &repo, &copy, claude, "Bo", &identity, &now, &tip, Landing::Main).await.unwrap();
        let said = done.said.english();
        assert!(done.held && said.contains("is for no one known") && said.contains("line names Zed"), "{said}");
        assert_eq!(rev("dev"), now);

        // A session several people asked things of: each commit comes in as whose its line names; one naming no one
        // is the agent's own.
        let tip = agent_commits(
            &tree,
            &repo,
            &as_agent,
            &now,
            &[(&[("f.md", "f\n")], "docs: f\n\nAsked-by: Ada"), (&[("g.md", "g\n")], "docs: g")],
        );
        let copy = copy_for(&channel, &repo, &now, vec![bo.id, ada.id], place);
        let done = land(&state, &repo, &copy, claude, "Bo", &identity, &now, &tip, Landing::Main).await.unwrap();
        assert!(done.onto_main, "{}", done.said.english());
        let ada_at = Identity::of(ada, &state.public_origin);
        assert_eq!(made_by(&state, &repo, "dev^"), format!("Ada|{a}|Ada|{a}|G", a = ada_at.address));
        let claude_at = Identity::of(claude, &state.public_origin);
        assert_eq!(made_by(&state, &repo, "dev"), format!("Claude|{a}|Claude|{a}|G", a = claude_at.address));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agents_commits_come_in_signed_by_whom_they_are_for_or_by_itself() {
        let (state, data) = landing_workspace("signed").await;
        let (channel, repo, tree, base) = channel_with(&state, "signed", &[("a.rs", "fn a() {}\n")]).await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, u(2))).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let (bo, claude) = (
            crate::auth::user_by_id(&state.db, u(2)).await.unwrap().unwrap(),
            crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap(),
        );
        let place = (channel.id, None);
        let repo_text = repo.to_string_lossy().into_owned();
        let rev = |what: &str| git_in(&repo, &["--git-dir", &repo_text, "rev-parse", what]);
        let (bo_at, claude_at) = (Identity::of(&bo, &state.public_origin), Identity::of(&claude, &state.public_origin));
        let bo_signs = format!("Bo|{a}|Bo|{a}|G", a = bo_at.address);
        let claude_signs = format!("Claude|{a}|Claude|{a}|G", a = claude_at.address);

        // For Bo, who signs and lets the agents commit for him (the default): authored and committed by him, signed with
        // his key, with the same files, dates and message.
        let for_bo = crate::signing::author_for(&state, &bo).await;
        assert_eq!(for_bo.as_ref(), Some(&bo_at));
        let message = "fix: a, for Bo\n\nAsked-by: Bo\nCo-Authored-By: Claude <noreply@example.com>";
        let tip = agent_commits(
            &tree,
            &repo,
            &agent_as(&state, for_bo.as_ref()).await,
            &base,
            &[(&[("a.rs", "fn a() { 1 }\n")], message)],
        );
        assert_eq!(made_by(&state, &repo, &tip), format!("Bo|{}|Claude|{}|N", bo_at.address, claude_at.address));
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && done.tip != tip, "{}", done.said.english());
        assert_eq!(rev("dev"), done.tip);
        assert_eq!(made_by(&state, &repo, "dev"), bo_signs);
        assert_eq!(rev("dev^{tree}"), rev(&format!("{tip}^{{tree}}")));
        assert_eq!(message_of(&repo, "dev"), message);
        let dates = |c: &str| git_in(&repo, &["--git-dir", &repo_text, "log", "-1", "--format=%ad|%cd", c]);
        assert_eq!(dates("dev"), dates(&tip));
        let signers = format!("gpg.ssh.allowedSignersFile={}", crate::signing::allowed_signers_file(&state.layout).display());
        git_in(&repo, &["--git-dir", &repo_text, "-c", &signers, "verify-commit", "dev"]);

        // Its own, on top of the commit as it made it (its copy not brought level yet): committed and signed by the
        // agent, onto what the first became, which comes in only once.
        let own = agent_commits(&tree, &repo, &agent_as(&state, None).await, &tip, &[(&[("b.md", "b\n")], "docs: b")]);
        let done = landed_for(&state, &channel, &repo, &tip, &tip, &own, Landing::Main, place, Some(&bo)).await;
        assert!(
            done.onto_main && done.said.english() == "Claude's 1 commit went onto dev in #signed.",
            "{}",
            done.said.english()
        );
        assert_eq!(made_by(&state, &repo, "dev"), claude_signs);
        assert_eq!(rev("dev^"), became(&state, &channel, &tip).await);
        assert_eq!(git_in(&repo, &["--git-dir", &repo_text, "rev-list", "--count", &format!("{base}..dev")]), "2");

        // Dev moved meanwhile: the merge is Bo's too, signed.
        git_in(&tree, &["fetch", "--quiet", &repo_text, "dev"]);
        git_in(&tree, &["checkout", "--quiet", "-B", "dev", "FETCH_HEAD"]);
        let dev_now = dev_moves(&tree, &repo, &[("c.md", "c\n")], "docs: c");
        let before =
            agent_commits(&tree, &repo, &agent_as(&state, for_bo.as_ref()).await, &own, &[(&[("d.md", "d\n")], "feat: d")]);
        let copy = Copy {
            channel: channel.clone(),
            repo: repo.clone(),
            path: repo.clone(),
            name: view::name(&channel),
            main: "dev".into(),
            base: own.clone(),
            writable: true,
            author: for_bo.clone(),
            asked_for: Some(bo.clone()),
            askers: vec![bo.id],
            in_their_name: true,
            place: Some(place),
            own: None,
        };
        let identity = Identity::of(&claude, &state.public_origin);
        let done = land(&state, &repo, &copy, &claude, "Bo", &identity, &dev_now, &before, Landing::Main).await.unwrap();
        assert!(done.onto_main && done.said.english().contains("came in with a merge"), "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), bo_signs);
        assert_eq!(made_by(&state, &repo, "dev^2"), bo_signs);
        assert_eq!(rev("dev^2"), done.tip);

        // Bo turns signing off: his commits come in as the agent made them (by him, committed by the agent), nothing
        // signed or made again, the trailers kept.
        let off = polybius_protocol::EditCommits { sign: Some(false), ..Default::default() };
        crate::signing::tests::keep_for_tests(&state, &bo, &off).await;
        git_in(&tree, &["fetch", "--quiet", &repo_text, "dev"]);
        let dev_now = rev("dev");
        let unsigned =
            agent_commits(&tree, &repo, &agent_as(&state, for_bo.as_ref()).await, &dev_now, &[(&[("e.md", "e\n")], message)]);
        let done = landed_for(&state, &channel, &repo, &dev_now, &dev_now, &unsigned, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && done.tip == unsigned, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), format!("Bo|{}|Claude|{}|N", bo_at.address, claude_at.address));
        assert_eq!(message_of(&repo, "dev"), message);
        // The guard holds what claims Bo committed it now that Polybius does not commit for him.
        let as_bo_committing = bo_at.env();
        let claimed = agent_commits(&tree, &repo, &as_bo_committing, &unsigned, &[(&[("f.md", "f\n")], "feat: f")]);
        let done = landed_for(&state, &channel, &repo, &unsigned, &unsigned, &claimed, Landing::Main, place, Some(&bo)).await;
        assert!(done.held, "{}", done.said.english());

        // Bo would rather the agents commit in their own names: its work for him is its own then, signed with its key,
        // and says who asked.
        let own_names = polybius_protocol::EditCommits { sign: Some(true), agents_commit: Some(false), ..Default::default() };
        crate::signing::tests::keep_for_tests(&state, &bo, &own_names).await;
        assert!(crate::signing::author_for(&state, &bo).await.is_none());
        let theirs = agent_commits(
            &tree,
            &repo,
            &agent_as(&state, None).await,
            &unsigned,
            &[(&[("g.md", "g\n")], "docs: g\n\nAsked-by: Bo")],
        );
        let done = landed_for(&state, &channel, &repo, &unsigned, &unsigned, &theirs, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), claude_signs);
        assert!(message_of(&repo, "dev").ends_with("Asked-by: Bo"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_handles_in_the_agents_commits_name_whoever_held_them_when_each_was_made() {
        let (state, data) = landing_workspace("renamed").await;
        let (channel, repo, tree, base) = channel_with(&state, "renamed", &[("a.rs", "fn a() {}\n")]).await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, u(2))).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let bo = crate::auth::user_by_id(&state.db, u(2)).await.unwrap().unwrap();
        let host = crate::repos::host_of(&state.public_origin).to_owned();
        // The agent's session began as @claude; its commits are made an hour ago. The agent was renamed @claudia a
        // minute before them, Bo @bob a minute after.
        let made = crate::db::now() / 1000 - 3600;
        let mut as_then = agent_as(&state, None).await;
        as_then.extend(["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"].map(|key| (key.to_owned(), format!("@{made} +0000"))));
        let (claude_until, bo_until) = ((made - 60) * 1000, (made + 60) * 1000);
        state
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO handle_history (user_id, handle, since, until) VALUES
                    (?3, 'bo', 0, ?1), (?3, 'bob', ?1, NULL), (?4, 'claude', 0, ?2), (?4, 'claudia', ?2, NULL)",
                (bo_until, claude_until, u(2), u(3)),
            )
            .await
            .unwrap();
        let renamed = "UPDATE users SET username = ?2 WHERE id = ?1";
        for (who, handle) in [(u(2), "bob"), (u(3), "claudia")] {
            state.db.conn().await.execute(renamed, (who, handle)).await.unwrap();
        }
        crate::signing::write_allowed_signers(&state).await;
        let place = (channel.id, None);

        // Asked for by @bo when it was written: Bo's, who has been @bob since, signed with his key under the handle he
        // held then; and the agent's own, under the handle it held then, though its session wrote the one it gave up.
        let tip = agent_commits(
            &tree,
            &repo,
            &as_then,
            &base,
            &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a\n\nAsked-by: @bo"), (&[("b.md", "b\n")], "docs: b")],
        );
        assert_eq!(made_by(&state, &repo, &tip), format!("Claude|claude@{host}|Claude|claude@{host}|N"));
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev^"), format!("Bo|bo@{host}|Bo|bo@{host}|G"));
        assert_eq!(made_by(&state, &repo, "dev"), format!("Claude|claudia@{host}|Claude|claudia@{host}|G"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_commit_dated_when_someone_else_held_a_handle_is_never_theirs() {
        let (state, data) = landing_workspace("backdated").await;
        let (channel, repo, tree, base) = channel_with(&state, "backdated", &[("a.rs", "fn a() {}\n")]).await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, u(2))).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let bo = crate::auth::user_by_id(&state.db, u(2)).await.unwrap().unwrap();
        let host = crate::repos::host_of(&state.public_origin).to_owned();
        // Ada held @bo until a minute ago, when she became @ada and Bo (once @b) took it. A commit for Bo as
        // `bo@host`, dated an hour before, is not Bo's: its address was Ada's then.
        let took = crate::db::now() - 60_000;
        state
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO handle_history (user_id, handle, since, until, from_creation) VALUES
                    (?2, 'bo', 0, ?1, 1), (?2, 'ada', ?1, NULL, 0), (?3, 'b', 0, ?1, 1), (?3, 'bo', ?1, NULL, 0)",
                (took, u(1), u(2)),
            )
            .await
            .unwrap();
        let made = took / 1000 - 3600;
        let as_bo = Identity { name: "Bo".into(), address: format!("bo@{host}") };
        let mut backdated = agent_as(&state, Some(&as_bo)).await;
        backdated.extend(["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"].map(|key| (key.to_owned(), format!("@{made} +0000"))));
        let tip = agent_commits(&tree, &repo, &backdated, &base, &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a")]);
        let place = (channel.id, None);
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.held && !done.onto_main, "{}", done.said.english());
        // Dated now, it is his.
        let now = agent_as(&state, Some(&as_bo)).await;
        let tip = agent_commits(&tree, &repo, &now, &base, &[(&[("a.rs", "fn a() { 2 }\n")], "fix: a")]);
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_agent_holds_its_handle_though_another_workspace_s_agent_holds_it_too() {
        let (state, data) = landing_workspace("shared-handle").await;
        let (channel, repo, tree, base) = channel_with(&state, "shared", &[("a.rs", "fn a() {}\n")]).await;
        let host = crate::repos::host_of(&state.public_origin).to_owned();
        // The agent (3) was made @claude in this workspace two hours ago; another workspace's first agent (99), under
        // the same handle (as each workspace's is), three hours ago, and holds it still. The agent became @claudia an
        // hour ago.
        let now = crate::db::now();
        let (made, renamed) = (now - 2 * 3_600_000, now - 3_600_000);
        let (here, other) = (state.workspace.id, crate::ids::w(2));
        state
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO handle_history (user_id, handle, since, until, from_creation, workspace_id) VALUES
                    (?6, 'claude', ?1, ?2, 1, ?3), (?6, 'claudia', ?2, NULL, 0, ?3), (?7, 'claude', ?4, NULL, 1, ?5)",
                (made, renamed, here, now - 3 * 3_600_000, other, u(3), u(99)),
            )
            .await
            .unwrap();
        state.db.conn().await.execute("UPDATE users SET username = 'claudia' WHERE id = ?1", [u(3)]).await.unwrap();
        crate::signing::write_allowed_signers(&state).await;
        let place = (channel.id, None);
        // Its work as @claude, dated `at` (seconds), from a session begun before its rename.
        let as_claude = Identity { name: "Claude".into(), address: format!("claude@{host}") };
        let dated = |at: i64| {
            let mut by = as_claude.making(&as_claude);
            by.extend(["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"].map(|key| (key.to_owned(), format!("@{at} +0000"))));
            by
        };
        // Dated before it was made, when only the other workspace's agent held @claude: its own, as the handle its
        // account was made with (the other's row could be held at once), signed under that handle. Dated now, as the
        // handle it gave up, which the other workspace's agent holding it takes nothing from: its own, in its address
        // as in an `Author:` line, made again under the handle it holds now.
        git_in(&tree, &["checkout", "--quiet", "-B", "agent", &base]);
        commit_as(&tree, &[("b.md", "b\n")], "docs: b", &dated((made - 1_800_000) / 1000));
        commit_as(&tree, &[("c.md", "c\n")], "docs: c", &dated(now / 1000));
        let tip = commit_as(&tree, &[("d.md", "d\n")], "docs: d\n\nAuthor: @claude", &dated(now / 1000));
        git_in(&tree, &["push", "--quiet", "--force", &repo.to_string_lossy(), "agent:refs/polybius/agent-incoming"]);
        git_in(&tree, &["checkout", "--quiet", "dev"]);
        let done = landed(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev~2"), format!("Claude|claude@{host}|Claude|claude@{host}|G"));
        for at in ["dev^", "dev"] {
            assert_eq!(made_by(&state, &repo, at), format!("Claude|claudia@{host}|Claude|claudia@{host}|G"), "{at}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_commit_dated_later_than_now_is_held() {
        let (state, data) = landing_workspace("ahead").await;
        let (channel, repo, tree, base) = channel_with(&state, "ahead", &[("a.rs", "fn a() {}\n")]).await;
        let place = (channel.id, None);
        let agent = agent_as(&state, None).await;
        let dated = |ahead: i64, key: &str| {
            let mut by = agent.clone();
            by.push((key.to_owned(), format!("@{} +0000", crate::db::now() / 1000 + ahead)));
            by
        };
        // Written, or committed, an hour from now: whose its address is would be told by whoever holds the handle
        // then.
        for key in ["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"] {
            let by = dated(3600, key);
            let tip = agent_commits(&tree, &repo, &by, &base, &[(&[("a.rs", "fn a() { 1 }\n")], "fix: a")]);
            let done = landed(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place).await;
            assert!(done.held && !done.onto_main, "{key}: {}", done.said.english());
            assert!(done.said.english().contains("dated later than now"), "{}", done.said.english());
        }
        // So is one a few seconds ahead: the copies read the server's own clock, so no drift is allowed for.
        let by = dated(5, "GIT_COMMITTER_DATE");
        let tip = agent_commits(&tree, &repo, &by, &base, &[(&[("a.rs", "fn a() { 2 }\n")], "fix: a")]);
        let done = landed(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place).await;
        assert!(done.held && !done.onto_main, "{}", done.said.english());
        // One dated now lands.
        let by = dated(0, "GIT_COMMITTER_DATE");
        let tip = agent_commits(&tree, &repo, &by, &base, &[(&[("a.rs", "fn a() { 3 }\n")], "fix: a")]);
        let done = landed(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_session_another_agent_started_brings_a_persons_commits_in_in_their_name() {
        let (state, data) = landing_workspace("for-everyone").await;
        let added = "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                     VALUES (?1, 'aria', 'Aria', 'agent', 1, 4)";
        state.db.conn().await.execute(added, [u(4)]).await.unwrap();
        let (channel, repo, tree, base) = channel_with(&state, "everyone", &[("a.rs", "fn a() {}\n")]).await;
        let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
        state.db.conn().await.execute(joined, (channel.id, u(2))).await.unwrap();
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let user = |id: Id| {
            let state = &state;
            async move { crate::auth::user_by_id(&state.db, id).await.unwrap().unwrap() }
        };
        let (bo, claude, aria) = (user(u(2)).await, user(u(3)).await, user(u(4)).await);
        let place = (channel.id, None);
        // The session's process began with another agent's message, Aria's: its copy as `set_up_with` makes it.
        let mut copy = Copy {
            channel: channel.clone(),
            repo: repo.clone(),
            path: repo.clone(),
            name: view::name(&channel),
            main: "dev".into(),
            base: base.clone(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: false,
            place: None,
            own: None,
        };
        for_everyone(&mut copy, &aria, place);
        // Then Bo asks the same session: those it works for, as it brings its work in.
        copy.askers = vec![aria.id, bo.id];
        let message = "fix: a, for Bo\n\nAsked-by: Bo";
        let tip = agent_commits(&tree, &repo, &agent_as(&state, None).await, &base, &[(&[("a.rs", "fn a() { 1 }\n")], message)]);
        let identity = Identity::of(&claude, &state.public_origin);
        let now = dev_as_it_is(&state, &channel, &repo, &base).await;
        let done = land(&state, &repo, &copy, &claude, "Bo", &identity, &now, &tip, Landing::Main).await.unwrap();
        assert!(done.onto_main, "{}", done.said.english());
        // His commit comes in as his, signed with his key, as his settings say.
        let bo_at = Identity::of(&bo, &state.public_origin);
        assert_eq!(made_by(&state, &repo, "dev"), format!("Bo|{a}|Bo|{a}|G", a = bo_at.address));
        assert_eq!(message_of(&repo, "dev"), message);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_author_line_credits_whom_it_names_at_once_when_a_head_asked() {
        use axum::{
            Json,
            extract::{Path, State},
        };
        let (state, data) = landing_workspace("credit").await;
        let added = "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                     VALUES (?1, 'cy', 'Cy', 'member', 0, 4)";
        state.db.conn().await.execute(added, [u(4)]).await.unwrap();
        let (channel, repo, tree, base) = channel_with(&state, "credit", &[("a.rs", "fn a() {}\n")]).await;
        for user in [u(2), u(4)] {
            let joined = "INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)";
            state.db.conn().await.execute(joined, (channel.id, user)).await.unwrap();
        }
        let channel = crate::chat::channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (ada, bo, claude, cy) = (users[0].clone(), users[1].clone(), users[2].clone(), users[3].clone());
        let place = (channel.id, None);
        let named = |u: &User| Identity::of(u, &state.public_origin);
        let cy_at = named(&cy);
        let cy_signs = format!("Cy|{a}|Cy|{a}|G", a = cy_at.address);
        let as_ada = crate::signing::author_for(&state, &ada).await;
        let as_bo = crate::signing::author_for(&state, &bo).await;

        // Asked by Ada, a head, for Cy's idea: authored and committed by Cy, signed with Cy's key, the lines kept, and
        // no card; the commit's notice is Cy's.
        let message = "feat: c, Cy's idea\n\nAuthor: @cy\nAsked-by: Ada\nCo-Authored-By: Claude <noreply@example.com>";
        let tip =
            agent_commits(&tree, &repo, &agent_as(&state, as_ada.as_ref()).await, &base, &[(&[("c.md", "c\n")], message)]);
        let before = state.git.refs(&repo).await.unwrap();
        let done = landed_for(&state, &channel, &repo, &base, &base, &tip, Landing::Main, place, Some(&ada)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), cy_signs);
        assert_eq!(message_of(&repo, "dev"), message);
        assert!(newest_held_card(&state).await.is_none());
        crate::announce::said_in_channel(&state, &claude, channel.id, &channel.name, &repo, &before).await;
        let said = crate::chat::messages_in(&state.db, channel.id, None, Some(1)).await.unwrap();
        assert_eq!(said[0].author_id, cy.id);
        let push = said[0].push.clone().unwrap();
        let commit = &push.refs[0].commits[0];
        assert_eq!((commit.author_id, commit.committer_id), (Some(cy.id), Some(claude.id)));
        let now = tip;

        // Crediting whom it worked for, or itself: no card either, whoever asked.
        let message = "docs: d\n\nAuthor: @bo\nAsked-by: Bo";
        let tip = agent_commits(&tree, &repo, &agent_as(&state, as_bo.as_ref()).await, &now, &[(&[("d.md", "d\n")], message)]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), format!("Bo|{a}|Bo|{a}|G", a = named(&bo).address));
        let now = tip;
        let message = "docs: e\n\nAuthor: @claude\nAsked-by: Bo";
        let tip = agent_commits(&tree, &repo, &agent_as(&state, as_bo.as_ref()).await, &now, &[(&[("e.md", "e\n")], message)]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.onto_main && !done.held, "{}", done.said.english());
        assert_eq!(made_by(&state, &repo, "dev"), format!("Claude|{a}|Claude|{a}|G", a = named(&claude).address));
        assert!(newest_held_card(&state).await.is_none());
        let now = tip;

        // Asked by Bo, a member, for Cy's idea: held for a head, the card naming Cy; approved, it comes in as Cy's.
        let message = "feat: f, Cy's idea\n\nAuthor: @cy\nAsked-by: Bo";
        let tip = agent_commits(&tree, &repo, &agent_as(&state, as_bo.as_ref()).await, &now, &[(&[("f.md", "f\n")], message)]);
        let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&bo)).await;
        assert!(done.held && !done.onto_main, "{}", done.said.english());
        // (Polybius's own words never mention anyone: the handle shows with a full-width ＠.)
        assert!(done.said.english().contains("is attributed to Cy (\u{FF20}cy), so it is on"), "{}", done.said.english());
        let id = newest_held_card(&state).await.unwrap();
        let card = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
        assert!(card.body.contains(&format!("- `{}` feat: f, Cy's idea, by Cy (\u{FF20}cy)", &tip[..7])), "{}", card.body);
        let me = crate::auth::CurrentUser(ada.clone());
        let decide = Json(polybius_protocol::Decide { allow: true });
        let decided = crate::approvals::decide(State(state.clone()), me, Path(id), decide).await.unwrap().0;
        assert_eq!(decided.state, "allowed");
        assert_eq!(state.git.branch(&repo, "dev").await.unwrap(), became(&state, &channel, &tip).await);
        assert_eq!(made_by(&state, &repo, "dev"), cy_signs);
        let now = tip;

        // A line naming no party (or several): held, the notice and the card saying so.
        let lines = [
            ("docs: g\n\nAuthor: @nobody\nAsked-by: Ada", "\u{FF20}nobody"),
            ("docs: g\n\nAuthor: Cy <cy@example.com>\nAsked-by: Ada", "Author: Cy <cy@example.com>"),
        ];
        for (message, named) in lines {
            let tip =
                agent_commits(&tree, &repo, &agent_as(&state, as_ada.as_ref()).await, &now, &[(&[("g.md", "g\n")], message)]);
            let done = landed_for(&state, &channel, &repo, &now, &now, &tip, Landing::Main, place, Some(&ada)).await;
            assert!(done.held, "{}", done.said.english());
            let line = format!("An `Author:` line names {named}: no party of the workspace goes by that.");
            assert!(done.said.english().ends_with(&line), "{}", done.said.english());
            assert!(done.notice.unwrap().english().ends_with(&line));
            let card = crate::chat::message_by_id(&state.db, newest_held_card(&state).await.unwrap()).await.unwrap().unwrap();
            assert!(card.body.contains(&line), "{}", card.body);
            assert_eq!(state.git.branch(&repo, "dev").await.unwrap(), became(&state, &channel, &now).await);
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_copy_is_brought_level_with_its_commits_as_they_came_in() {
        let data = std::env::temp_dir().join(format!("polybius-level-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let (repo, copy) = (data.join("repo.git"), data.join("copy"));
        std::fs::create_dir_all(&copy).unwrap();
        git_in(&data, &["init", "--quiet", "--bare", &repo.to_string_lossy()]);
        git_in(&copy, &["init", "--quiet"]);
        let base = commit(&copy, &[("a.rs", "a\n")], "start");
        let made = commit(&copy, &[("a.rs", "b\n")], "the agent's");
        // In the repository, what it became (the same files, another commit), with dev moved on past it by a merge.
        git_in(&copy, &["push", "--quiet", &repo.to_string_lossy(), &format!("{base}:refs/heads/dev")]);
        let tree = git_in(&copy, &["rev-parse", &format!("{made}^{{tree}}")]);
        let repo_text = repo.to_string_lossy().into_owned();
        git_in(&copy, &["push", "--quiet", &repo_text, &format!("{made}:refs/heads/scratch")]);
        let became = git_with(
            &data,
            &["--git-dir", &repo_text, "commit-tree", &tree, "-p", &base, "-m", "the agent's"],
            &Identity { name: "Bo".into(), address: "bo@example.com".into() }.env(),
        );
        let merge = git_in(&data, &["--git-dir", &repo_text, "commit-tree", &tree, "-p", &base, "-p", &became, "-m", "merge"]);
        git_in(&data, &["--git-dir", &repo_text, "update-ref", "refs/heads/dev", &merge]);
        git_in(&data, &["--git-dir", &repo_text, "update-ref", "-d", "refs/heads/scratch"]);
        // Brought level: its branch is at what it became, nothing to commit.
        let branch = git_in(&copy, &["symbolic-ref", "--short", "HEAD"]);
        for step in signed::level_steps(&repo, &branch, &made, &became) {
            git_in(&copy, &step.iter().map(String::as_str).collect::<Vec<_>>());
        }
        assert_eq!(git_in(&copy, &["rev-parse", "HEAD"]), became);
        assert_eq!(git_in(&copy, &["status", "--porcelain"]), "");
        // Once it went on (its branch elsewhere), it stays where it is.
        let later = commit(&copy, &[("c.md", "c\n")], "more");
        let [fetch, update] = signed::level_steps(&repo, &branch, &made, &became);
        git_in(&copy, &fetch.iter().map(String::as_str).collect::<Vec<_>>());
        let refused = std::process::Command::new("git").current_dir(&copy).args(&update).output().unwrap();
        assert!(!refused.status.success());
        assert_eq!(git_in(&copy, &["rev-parse", "HEAD"]), later);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_copy_set_aside_keeps_what_never_came_in_as_lanes() {
        let (state, data) = landing_workspace("aside").await;
        ready_folders(&state.layout).unwrap();
        let (channel, repo, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let made = async || prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // A copy with a commit on its main branch that never came in, a lane, and a file changed but not committed.
        let first = made().await;
        std::fs::write(first.path.join("b.rs"), "fn b() {}\n").unwrap();
        let by = Identity::of(&claude, &state.public_origin);
        git(&first, &["add", "b.rs"]).await.unwrap();
        copy_git(&state, &first.path, None, &["commit", "--quiet", "-m", "the agent's own"], &by.making(&by)).await.unwrap();
        let own = git(&first, &["rev-parse", "HEAD"]).await.unwrap().trim().to_owned();
        assert_ne!(own, first.base);
        git(&first, &["branch", "ws-a"]).await.unwrap();
        std::fs::write(first.path.join("a.rs"), "fn a() { left() }\n").unwrap();
        // Set aside: what never came in becomes a lane, and the copy itself is left as it was.
        let at = crate::db::now();
        let kept = lanes::keep_aside(&state, &claude, &first, &repo, at, "it could not be brought in").await;
        let lanes = kept.lanes();
        assert_eq!(lanes.len(), 1, "{lanes:?}");
        let lane = lanes[0].clone();
        assert!(lane.starts_with("refs/heads/dev-set-aside-"), "{lane}");
        assert_eq!(git(&first, &["status", "--porcelain"]).await.unwrap().trim(), "M a.rs", "its files and index untouched");
        assert_eq!(git(&first, &["rev-parse", "HEAD"]).await.unwrap().trim(), own, "its main branch untouched");
        lanes::keep(&state, &claude, &first).await.unwrap();
        let aside = state.layout.copy_aside(&channel, Some(place), at);
        std::fs::rename(&first.path, &aside).unwrap();
        lanes::set_aside(&first, kept);
        // The copy made in its place gets the lanes back, the set-aside work on its own, and its session is told.
        let second = made().await;
        let short = lane.trim_start_matches("refs/heads/");
        let listed = git(&second, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await.unwrap();
        let mut listed: Vec<&str> = listed.lines().collect();
        listed.sort_unstable();
        assert_eq!(listed, ["dev", short, "ws-a"]);
        assert_eq!(git(&second, &["rev-parse", "HEAD"]).await.unwrap().trim(), second.base, "the new copy is on the main branch");
        let kept = git(&second, &["rev-parse", short]).await.unwrap().trim().to_owned();
        assert_eq!(git(&second, &["rev-parse", &format!("{kept}^")]).await.unwrap().trim(), own, "on top of its own commits");
        assert_eq!(git(&second, &["show", &format!("{kept}:a.rs")]).await.unwrap(), "fn a() { left() }", "with what was left");
        assert_eq!(git(&second, &["show", &format!("{kept}:b.rs")]).await.unwrap(), "fn b() {}");
        let told = lanes::told(std::slice::from_ref(&second)).unwrap();
        assert!(told.starts_with("Your copy of #aside held work that could not be brought in (it could not be brought in)"), "{told}");
        let holds = format!(
            "In your new copy, the branch {short} holds your commits on dev that had not come in, with what you had left \
             uncommitted on top: merge it into dev"
        );
        assert!(told.contains(&holds), "{told}");
        assert!(!told.contains("could not be kept"), "{told}");
        assert!(told.contains("came back from your earlier sessions: the branches ws-a"), "{told}");
        assert!(!told.contains(&format!("ws-a, {short}")) && !told.contains(&format!("{short}, ws-a")), "said once: {told}");
        assert!(lanes::told(std::slice::from_ref(&second)).is_none(), "told once");
        // A copy that holds nothing new makes no lane.
        assert!(lanes::keep_aside(&state, &claude, &second, &repo, at + 1, "again").await.lanes().is_empty());
        // A main branch whose tip is a merge makes one lane, however many times it is set aside.
        let merge = ["merge", "--quiet", "--no-ff", "-m", "merged", short];
        copy_git(&state, &second.path, None, &merge, &by.making(&by)).await.unwrap();
        let once = lanes::keep_aside(&state, &claude, &second, &repo, at + 120_000, "again").await.lanes();
        assert_eq!(once.len(), 1, "{once:?}");
        assert_eq!(lanes::keep_aside(&state, &claude, &second, &repo, at + 180_000, "again").await.lanes(), once);
        // Something else set aside in the same second, where that lane is already, gets a name of its own.
        std::fs::write(second.path.join("a.rs"), "fn a() { other() }\n").unwrap();
        let other = lanes::keep_aside(&state, &claude, &second, &repo, at + 120_000, "again").await.lanes();
        assert_eq!(other, [format!("{}-2", once[0])]);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_copy_whose_work_cannot_come_in_is_set_aside_its_work_coming_back_on_a_lane() {
        let (state, data) = landing_workspace("aside-path").await;
        ready_folders(&state.layout).unwrap();
        let (channel, repo, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let first = match prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            Ok(made) => made.unwrap(),
            Err(problem) => {
                assert!(problem.contains("namespace"), "{problem}");
                eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                return;
            }
        };
        // The agent's own commit, and a file changed but not committed.
        std::fs::write(first.path.join("b.rs"), "fn b() {}\n").unwrap();
        let by = Identity::of(&claude, &state.public_origin);
        git(&first, &["add", "b.rs"]).await.unwrap();
        copy_git(&state, &first.path, None, &["commit", "--quiet", "-m", "the agent's own"], &by.making(&by)).await.unwrap();
        let own = git(&first, &["rev-parse", "HEAD"]).await.unwrap().trim().to_owned();
        std::fs::write(first.path.join("a.rs"), "fn a() { left() }\n").unwrap();
        // Its repository cannot take them in (a ref in the way of the one they are fetched into).
        let before = git_in(&repo, &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"]);
        git_in(&repo, &["update-ref", "refs/polybius/agent-incoming/in-the-way", &first.base]);
        // As the copy is made ready again, what it held is brought in, which fails: the copy is set aside, a new one made
        // in its place, and what never came in comes back on a lane, its session told.
        let second = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        let heads = git_in(&repo, &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"]);
        assert_eq!(heads, before, "nothing came in");
        assert_eq!(git(&second, &["rev-parse", "HEAD"]).await.unwrap().trim(), second.base, "on the main branch");
        assert_eq!(git(&second, &["status", "--porcelain"]).await.unwrap().trim(), "");
        let listed = git(&second, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await.unwrap();
        let lanes: Vec<&str> = listed.lines().filter(|l| *l != "dev").collect();
        assert_eq!(lanes.len(), 1, "{lanes:?}");
        let lane = lanes[0];
        assert!(lane.starts_with("dev-set-aside-"), "{lane}");
        let kept = git(&second, &["rev-parse", lane]).await.unwrap().trim().to_owned();
        assert!(git(&second, &["merge-base", "--is-ancestor", &own, &kept]).await.is_ok(), "its own commit kept");
        assert_eq!(git(&second, &["show", &format!("{kept}:a.rs")]).await.unwrap(), "fn a() { left() }", "with what was left");
        assert_eq!(git(&second, &["show", &format!("{kept}:b.rs")]).await.unwrap(), "fn b() {}");
        let told = lanes::told(std::slice::from_ref(&second)).unwrap();
        assert!(told.starts_with("Your copy of #aside held work that could not be brought in (git fetch failed"), "{told}");
        let holds = format!("In your new copy, the branch {lane} holds your commits on dev that had not come in");
        assert!(told.contains(&holds), "{told}");
        assert!(!told.contains("could not be kept"), "{told}");
        // Made ready once more (its repository right again), nothing is set aside, and the lane stays.
        git_in(&repo, &["update-ref", "-d", "refs/polybius/agent-incoming/in-the-way"]);
        let third = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        assert_eq!(git(&third, &["rev-parse", lane]).await.unwrap().trim(), kept);
        assert!(lanes::told(std::slice::from_ref(&third)).is_none_or(|t| !t.contains("set aside")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn two_copies_set_aside_in_the_same_second_are_each_told_the_branch_that_holds_their_own_work() {
        let (state, data) = landing_workspace("aside-twice").await;
        ready_folders(&state.layout).unwrap();
        let (channel, repo, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let by = Identity::of(&claude, &state.public_origin);
        // Two copies of the same channel (two sessions' own), each with a commit of its own that never came in.
        let (one, two) = ((channel.id, Some(m(7))), (channel.id, Some(m(8))));
        let mut copies = Vec::new();
        for (place, file) in [(one, "b.rs"), (two, "c.rs")] {
            let copy = match prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
                Ok(made) => made.unwrap(),
                Err(problem) => {
                    assert!(problem.contains("namespace"), "{problem}");
                    eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                    return;
                }
            };
            std::fs::write(copy.path.join(file), "fn x() {}\n").unwrap();
            git(&copy, &["add", file]).await.unwrap();
            copy_git(&state, &copy.path, None, &["commit", "--quiet", "-m", file], &by.making(&by)).await.unwrap();
            let own = git(&copy, &["rev-parse", "HEAD"]).await.unwrap().trim().to_owned();
            copies.push((place, copy, own));
        }
        // Both set aside in the same second: each makes the same lane's name in its own copy.
        let at = crate::db::now();
        let mut names = Vec::new();
        for (place, copy, _) in &copies {
            let kept = lanes::keep_aside(&state, &claude, copy, &repo, at, "it could not be brought in").await;
            names.push(kept.lanes());
            lanes::keep(&state, &claude, copy).await.unwrap();
            std::fs::rename(&copy.path, state.layout.copy_aside(&channel, Some(*place), at)).unwrap();
            lanes::set_aside(copy, kept);
        }
        assert_eq!(names[0], names[1], "the same name in both");
        let short = names[0][0].trim_start_matches("refs/heads/").to_owned();
        // Each copy made anew is told the branch that holds its own commit, whichever name it came back under.
        for (place, _, own) in &copies {
            let copy = prepare_in(&state, &claude, channel.clone(), true, Some(*place)).await.unwrap().unwrap();
            let told = lanes::told(std::slice::from_ref(&copy)).unwrap();
            let start = "In your new copy, the branch ";
            let named = told.split(start).nth(1).and_then(|rest| rest.split(' ').next()).unwrap_or_else(|| panic!("{told}"));
            assert!(named == short || named == format!("{short}@{}", &own[..8]), "{named}: {told}");
            assert!(git(&copy, &["merge-base", "--is-ancestor", own, named]).await.is_ok(), "{named} holds {own}: {told}");
            // Its own lane is said once, with the copy set aside, never again as a lane that came back. (The other
            // copy's lane, kept in the same lanes, does come back into it, and is said so: it is another session's work.)
            let came = told.lines().find(|line| line.contains("came back from your earlier sessions")).unwrap_or_default();
            let listed: Vec<&str> = came.split([' ', ',', ';', '.']).collect();
            assert!(!listed.contains(&named), "said once, with the copy set aside: {told}");
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_copy_whose_state_cannot_be_read_is_never_reset_over_its_work() {
        let (state, data) = landing_workspace("aside-unread").await;
        ready_folders(&state.layout).unwrap();
        let (channel, repo, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let first = match prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            Ok(made) => made.unwrap(),
            Err(problem) => {
                assert!(problem.contains("namespace"), "{problem}");
                eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                return;
            }
        };
        // The agent's own commit, then its index broken: whether it holds new work cannot be read.
        std::fs::write(first.path.join("b.rs"), "fn b() {}\n").unwrap();
        let by = Identity::of(&claude, &state.public_origin);
        git(&first, &["add", "b.rs"]).await.unwrap();
        copy_git(&state, &first.path, None, &["commit", "--quiet", "-m", "the agent's own"], &by.making(&by)).await.unwrap();
        let own = git(&first, &["rev-parse", "HEAD"]).await.unwrap().trim().to_owned();
        let before = git_in(&repo, &["rev-parse", "dev"]);
        std::fs::write(first.path.join(".git/index"), "not an index").unwrap();
        assert!(git(&first, &["status", "--porcelain"]).await.is_err());
        // Made ready again, its commit is never lost: it came in, or a branch of the copy made ready holds it.
        let again = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        let holding = git(&again, &["for-each-ref", "--contains", &own, "--format=%(refname)"]).await.unwrap_or_default();
        let came_in = git_in(&repo, &["rev-parse", "dev"]) != before;
        assert!(!holding.trim().is_empty() || came_in, "its commit is kept");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_main_branchs_own_commits_are_kept_when_another_branch_was_out() {
        let (state, data) = landing_workspace("aside-main").await;
        ready_folders(&state.layout).unwrap();
        let (channel, repo, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let first = match prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            Ok(made) => made.unwrap(),
            Err(problem) => {
                assert!(problem.contains("namespace"), "{problem}");
                eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                return;
            }
        };
        let by = Identity::of(&claude, &state.public_origin);
        let commit = async |copy: &Copy, file: &str, message: &str| {
            std::fs::write(copy.path.join(file), "fn x() {}\n").unwrap();
            git(copy, &["add", file]).await.unwrap();
            copy_git(&state, &copy.path, None, &["commit", "--quiet", "-m", message], &by.making(&by)).await.unwrap();
            git(copy, &["rev-parse", "HEAD"]).await.unwrap().trim().to_owned()
        };
        // A commit on its main branch, then another branch out, from the channel's main branch, with a commit of its own.
        let own = commit(&first, "b.rs", "on dev").await;
        git(&first, &["checkout", "--quiet", "-b", "other", &first.base]).await.unwrap();
        commit(&first, "c.rs", "on other").await;
        // Kept on a branch of their own, its session told; kept once only.
        lanes::keep_main(&state, &first, &repo, crate::db::now()).await.unwrap();
        let holding = git(&first, &["for-each-ref", "--contains", &own, "--format=%(refname:short)", "refs/heads"]).await.unwrap();
        let kept: Vec<&str> = holding.lines().filter(|name| *name != "dev").collect();
        assert_eq!(kept.len(), 1, "{holding}");
        assert!(kept[0].starts_with("dev-kept-"), "{holding}");
        let told = lanes::told(std::slice::from_ref(&first)).unwrap();
        assert!(told.starts_with("Your commits on dev in #aside had not come in (you had another branch out)"), "{told}");
        assert!(told.contains(&format!("they were kept on the branch {}", kept[0])), "{told}");
        lanes::keep_main(&state, &first, &repo, crate::db::now()).await.unwrap();
        assert!(lanes::told(std::slice::from_ref(&first)).is_none(), "another branch holds them: nothing more");
        // Made ready again, with that branch gone: its commit is never lost, whatever came in.
        git(&first, &["branch", "-D", kept[0]]).await.unwrap();
        let again = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        let holding = git(&again, &["for-each-ref", "--contains", &own, "--format=%(refname)", "refs/heads"]).await.unwrap_or_default();
        // (A commit that never came in is no object of the channel's at all: `--contains` would refuse it, so what its
        // branches reach is read instead.)
        let in_repo = git_in(&repo, &["rev-list", "--all"]).lines().any(|commit| commit == own);
        assert!(!holding.trim().is_empty() || in_repo, "its commit on dev is kept");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_copy_folder_with_no_repository_is_set_aside_never_removed() {
        let (state, data) = landing_workspace("aside-nogit").await;
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let first = match prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            Ok(made) => made.unwrap(),
            Err(problem) => {
                assert!(problem.contains("namespace"), "{problem}");
                eprintln!("Skipped: the chores' container cannot run here ({problem}).");
                return;
            }
        };
        // Its git repository gone, a file of the agent's beside what is left.
        std::fs::remove_dir_all(first.path.join(".git")).unwrap();
        std::fs::write(first.path.join("notes.md"), "mine\n").unwrap();
        let second = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        assert!(second.path.join(".git").is_dir(), "a copy made anew");
        assert!(!second.path.join("notes.md").exists());
        // The folder, as it was, set aside beside the sessions' folders, and its session told.
        let aside = state.layout.copy_aside(&channel, Some(place), 0);
        let found = std::fs::read_dir(aside.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|entry| std::fs::read_to_string(entry.path().join("notes.md")).is_ok_and(|text| text == "mine\n"));
        assert!(found, "the folder is set aside with its files");
        let told = lanes::told(std::slice::from_ref(&second)).unwrap();
        assert!(told.contains("its folder held no git repository any more"), "{told}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn what_a_session_is_told_of_its_lanes_is_kept_until_it_is_given() {
        let (state, data) = landing_workspace("aside-telling").await;
        let (channel, repo, _, base) = channel_with(&state, "aside", &[("a.rs", "fn a() {}\n")]).await;
        let mut copy = copy_for(&channel, &repo, &base, Vec::new(), (channel.id, Some(m(7))));
        copy.path = data.join("not-a-copy");
        lanes::set_aside(&copy, lanes::Aside::no_repository(&copy));
        // (Said once the copy made in its place is ready.)
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        lanes::restore(&state, &claude, &copy).await;
        // Taken, then dropped before it was given (its process never started): it is kept, to be told the next time.
        {
            let telling = lanes::telling(std::slice::from_ref(&copy));
            assert!(telling.words().is_some_and(|words| words.contains("no git repository")));
            assert!(lanes::telling(std::slice::from_ref(&copy)).words().is_none(), "taken while it is told");
        }
        let told = lanes::told(std::slice::from_ref(&copy)).unwrap();
        assert!(told.contains("no git repository"), "{told}");
        // Given, it is told no more.
        assert!(lanes::told(std::slice::from_ref(&copy)).is_none());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_agents_lanes_outlive_its_copies() {
        let (state, data) = landing_workspace("lanes").await;
        // (The agent's folders, which the chores' container shows: a piece of work's set-up makes them first.)
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "lanes", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let place = (channel.id, Some(m(7)));
        let made = async || prepare_in(&state, &claude, channel.clone(), true, Some(place)).await.unwrap().unwrap();
        let lanes_of = async |copy: &Copy| {
            let listed = copy_git(&state, &copy.path, None, &["for-each-ref", "--format=%(refname:short)", "refs/heads"], &[])
                .await
                .unwrap();
            listed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, Some(place)).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // A session's own copy, with two lanes and a worktree's records (its worktree in the agent's home).
        let first = made().await;
        for lane in ["lane-a", "lane-b"] {
            copy_git(&state, &first.path, None, &["branch", lane], &[]).await.unwrap();
        }
        let records = first.path.join(".git/worktrees/wt-a");
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("gitdir"), "/home/claude/tmp/wt-a/.git\n").unwrap();
        std::fs::write(records.join("HEAD"), "ref: refs/heads/lane-a\n").unwrap();
        std::fs::write(records.join("commondir"), "../..\n").unwrap();
        // The session closes: they are kept, then the copy goes.
        lanes::keep(&state, &claude, &first).await.unwrap();
        std::fs::remove_dir_all(&first.path).unwrap();
        assert!(lanes::told(std::slice::from_ref(&first)).is_none(), "nothing came back yet");
        // The next session's copy, made anew, gets them back, and its session is told which, once.
        let second = made().await;
        assert_eq!(lanes_of(&second).await, ["dev", "lane-a", "lane-b"]);
        assert!(second.path.join(".git/worktrees/wt-a/HEAD").is_file());
        let told = lanes::told(std::slice::from_ref(&second)).unwrap();
        assert!(told.starts_with("Your lanes in #lanes came back from your earlier sessions: the branches lane-a, lane-b;"));
        assert!(told.contains("the records of the worktrees /home/claude/tmp/wt-a"), "{told}");
        assert!(lanes::told(std::slice::from_ref(&second)).is_none(), "told once");
        // A lane deleted, the worktree gone: what is kept follows; with none left, nothing is.
        copy_git(&state, &second.path, None, &["branch", "-D", "lane-b"], &[]).await.unwrap();
        lanes::keep(&state, &claude, &second).await.unwrap();
        std::fs::remove_dir_all(&second.path).unwrap();
        let third = made().await;
        assert_eq!(lanes_of(&third).await, ["dev", "lane-a"]);
        // (The worktree first, whose folder is gone: git deletes no branch a worktree's record still names.)
        copy_git(&state, &third.path, None, &["worktree", "prune"], &[]).await.unwrap();
        assert!(!third.path.join(".git/worktrees").exists());
        copy_git(&state, &third.path, None, &["branch", "-D", "lane-a"], &[]).await.unwrap();
        lanes::keep(&state, &claude, &third).await.unwrap();
        assert!(!state.layout.agent().join("lanes").join(channel.id.to_string()).exists());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_session_without_lanes_never_drops_those_another_kept() {
        let (state, data) = landing_workspace("lanes-two").await;
        // (The agent's folders, which the chores' container shows: a piece of work's set-up makes them first.)
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "lanes-two", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let made = async |thread: i64| {
            prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(thread))))).await.unwrap().unwrap()
        };
        let lanes_of = async |copy: &Copy| {
            let listed = copy_git(&state, &copy.path, None, &["for-each-ref", "--format=%(refname:short)", "refs/heads"], &[])
                .await
                .unwrap();
            listed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(5))))).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // Its conversation's session and a wake-up's run at once, each in its own copy. The first works on a lane, with a
        // worktree's records, and closes.
        let talk = made(7).await;
        let wake = made(9).await;
        copy_git(&state, &talk.path, None, &["branch", "ws-kernels"], &[]).await.unwrap();
        let records = talk.path.join(".git/worktrees/wt-eps");
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("HEAD"), "ref: refs/heads/ws-kernels\n").unwrap();
        lanes::keep(&state, &claude, &talk).await.unwrap();
        std::fs::remove_dir_all(&talk.path).unwrap();
        // The wake-up's session (which began before, so got nothing back) made a lane of its own, and closes after it:
        // both lanes are kept, and the worktree's records.
        copy_git(&state, &wake.path, None, &["branch", "ws-wake"], &[]).await.unwrap();
        lanes::keep(&state, &claude, &wake).await.unwrap();
        std::fs::remove_dir_all(&wake.path).unwrap();
        let quiet = made(11).await;
        assert_eq!(lanes_of(&quiet).await, ["dev", "ws-kernels", "ws-wake"]);
        assert!(quiet.path.join(".git/worktrees/wt-eps/HEAD").is_file());
        assert!(lanes::told(std::slice::from_ref(&quiet)).is_some());
        std::fs::remove_dir_all(quiet.path.join(".git/worktrees")).unwrap();
        copy_git(&state, &quiet.path, None, &["branch", "-D", "ws-kernels", "ws-wake"], &[]).await.unwrap();
        // (That one began with them, came back, and deleted them: they go. Its note says so.)
        lanes::keep(&state, &claude, &quiet).await.unwrap();
        std::fs::remove_dir_all(&quiet.path).unwrap();
        let after = made(13).await;
        assert_eq!(lanes_of(&after).await, ["dev"], "deleted where they had come back: gone");
        // Again, the other way: kept lanes, and a session that never had them closes with none.
        copy_git(&state, &after.path, None, &["branch", "ws-metarl"], &[]).await.unwrap();
        let blank = made(15).await;
        lanes::keep(&state, &claude, &after).await.unwrap();
        std::fs::remove_dir_all(&after.path).unwrap();
        lanes::keep(&state, &claude, &blank).await.unwrap();
        std::fs::remove_dir_all(&blank.path).unwrap();
        let last = made(17).await;
        assert_eq!(lanes_of(&last).await, ["dev", "ws-metarl"], "a session that never had a lane drops none");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_copy_that_stays_gets_the_lanes_kept_and_keeps_its_own() {
        let (state, data) = landing_workspace("lanes-stay").await;
        // (The agent's folders, which the chores' container shows: a piece of work's set-up makes them first.)
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "lanes-stay", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let own = async |thread: i64| {
            prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(thread))))).await.unwrap().unwrap()
        };
        let shared = async || prepare_in(&state, &claude, channel.clone(), true, None).await.unwrap().unwrap();
        let at = async |copy: &Copy, lane: &str| {
            copy_git(&state, &copy.path, None, &["rev-parse", &format!("refs/heads/{lane}")], &[]).await.ok()
        };
        let commit_on = async |copy: &Copy, lane: &str, file: &str| {
            copy_git(&state, &copy.path, None, &["checkout", "--quiet", lane], &[]).await.unwrap();
            std::fs::write(copy.path.join(file), "x\n").unwrap();
            copy_git(&state, &copy.path, None, &["add", file], &[]).await.unwrap();
            let commit = ["-c", "user.name=c", "-c", "user.email=c@c", "commit", "--quiet", "-m", file];
            copy_git(&state, &copy.path, None, &commit, &[]).await.unwrap();
            copy_git(&state, &copy.path, None, &["checkout", "--quiet", "dev"], &[]).await.unwrap();
        };
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, None).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // The shared copy, a piece of work's, has a lane; a session's own copy, made later, has the same lane further on,
        // and a lane of its own, and closes.
        let first = shared().await;
        copy_git(&state, &first.path, None, &["branch", "ws-a"], &[]).await.unwrap();
        lanes::keep(&state, &claude, &first).await.unwrap();
        let talk = own(7).await;
        assert!(lanes::told(std::slice::from_ref(&talk)).is_some());
        commit_on(&talk, "ws-a", "a.md").await;
        copy_git(&state, &talk.path, None, &["branch", "ws-b"], &[]).await.unwrap();
        let (a, b) = (at(&talk, "ws-a").await.unwrap(), at(&talk, "ws-b").await.unwrap());
        lanes::keep(&state, &claude, &talk).await.unwrap();
        std::fs::remove_dir_all(&talk.path).unwrap();
        // The shared copy, made ready again (it stays: it is not made anew), gets both, its lane moved on.
        let again = shared().await;
        assert_eq!(at(&again, "ws-a").await.as_deref(), Some(a.as_str()));
        assert_eq!(at(&again, "ws-b").await.as_deref(), Some(b.as_str()));
        let told = lanes::told(std::slice::from_ref(&again)).unwrap();
        assert!(told.contains("ws-b") && told.contains("ws-a (moved on to"), "{told}");
        // The two go different ways on one lane: neither commit is dropped.
        let wake = own(9).await;
        commit_on(&again, "ws-a", "shared.md").await;
        commit_on(&wake, "ws-a", "wake.md").await;
        let (theirs, ours) = (at(&wake, "ws-a").await.unwrap(), at(&again, "ws-a").await.unwrap());
        lanes::keep(&state, &claude, &wake).await.unwrap();
        std::fs::remove_dir_all(&wake.path).unwrap();
        lanes::keep(&state, &claude, &again).await.unwrap();
        let last = own(11).await;
        assert_eq!(at(&last, "ws-a").await.as_deref(), Some(ours.as_str()), "the last kept wins the name");
        let beside = format!("ws-a@{}", &theirs[..8]);
        assert_eq!(at(&last, &beside).await.as_deref(), Some(theirs.as_str()), "the other is kept beside it");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A lane gone on in one session (through a worktree in the agent's home, which every session's container shows at
    /// the same path) while another session's copy still has it at an older commit: whichever closes last, the newer
    /// commit keeps the lane's name, and a worktree that has it out gets its index moved with it. A lane kept beside
    /// another before and since held by it is folded back into it.
    #[tokio::test]
    async fn a_lane_comes_back_at_its_newest_commit_whichever_session_closed_last() {
        let (state, data) = landing_workspace("lanes-newest").await;
        // (The agent's folders, which the chores' container shows: a piece of work's set-up makes them first.)
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "lanes-newest", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let own = async |thread: i64| {
            prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(thread))))).await.unwrap().unwrap()
        };
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let at = async |copy: &Copy, lane: &str| git(copy, &["rev-parse", &format!("refs/heads/{lane}")]).await.ok();
        let lanes_of = async |copy: &Copy| {
            let listed = git(copy, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await.unwrap();
            listed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        let commit_on = async |copy: &Copy, lane: &str, file: &str| {
            // (The lane is a worktree's, as git's records say: it is checked out here all the same.)
            git(copy, &["checkout", "--quiet", "--ignore-other-worktrees", lane]).await.unwrap();
            std::fs::write(copy.path.join(file), "x\n").unwrap();
            git(copy, &["add", file]).await.unwrap();
            git(copy, &["-c", "user.name=c", "-c", "user.email=c@c", "commit", "--quiet", "-m", file]).await.unwrap();
            git(copy, &["checkout", "--quiet", "dev"]).await.unwrap();
        };
        // A worktree's records in a copy, for the worktree in the agent's home that has `lane` out.
        let worktree = |copy: &Copy, lane: &str| {
            let records = copy.path.join(".git/worktrees/wt-t22");
            std::fs::create_dir_all(&records).unwrap();
            std::fs::write(records.join("gitdir"), "/home/claude/tmp/wt-t22/.git\n").unwrap();
            std::fs::write(records.join("HEAD"), format!("ref: refs/heads/{lane}\n")).unwrap();
            std::fs::write(records.join("commondir"), "../..\n").unwrap();
        };
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(5))))).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // Both sessions have the lane, with the worktree's records; the conversation's goes on in it, and closes first.
        let first = own(7).await;
        git(&first, &["branch", "ws-t22"]).await.unwrap();
        worktree(&first, "ws-t22");
        lanes::keep(&state, &claude, &first).await.unwrap();
        std::fs::remove_dir_all(&first.path).unwrap();
        let (talk, wake) = (own(9).await, own(11).await);
        assert!(lanes::told(std::slice::from_ref(&talk)).is_some());
        let old = at(&wake, "ws-t22").await.unwrap();
        commit_on(&talk, "ws-t22", "t22.md").await;
        let new = at(&talk, "ws-t22").await.unwrap();
        lanes::keep(&state, &claude, &talk).await.unwrap();
        std::fs::remove_dir_all(&talk.path).unwrap();
        // The wake-up's closes last, its lane still at the older commit: the newer keeps the name, none is set aside.
        assert_eq!(at(&wake, "ws-t22").await.as_deref(), Some(old.as_str()));
        lanes::keep(&state, &claude, &wake).await.unwrap();
        std::fs::remove_dir_all(&wake.path).unwrap();
        let next = own(13).await;
        assert_eq!(at(&next, "ws-t22").await.as_deref(), Some(new.as_str()), "the newest commit keeps the name");
        assert_eq!(lanes_of(&next).await, ["dev", "ws-t22"], "nothing set aside");
        // The worktree that has it out holds the newer commit's files in its index.
        let kept = state.layout.agent().join("lanes").join(channel.id.to_string()).join("worktrees.tar");
        let records = std::fs::read_dir(next.path.join(".git/worktrees")).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>());
        assert!(next.path.join(".git/worktrees/wt-t22/HEAD").is_file(), "its records came back ({records:?}; kept: {})", kept.exists());
        let index = git(&next, &["--git-dir", ".git/worktrees/wt-t22", "ls-files"]).await.unwrap();
        assert!(index.lines().any(|f| f == "t22.md"), "{index}");
        // Lanes kept as the older keeping kept them (the name at the older commit, the newer beside it) are folded back
        // as they come back: the name moved on, the one beside it gone, and the session told.
        git(&next, &["update-ref", "refs/heads/ws-t22", &old]).await.unwrap();
        let aside = format!("ws-t22@{}", &new[..8]);
        git(&next, &["branch", &aside, &new]).await.unwrap();
        let bundle = state.layout.agent().join("lanes").join(channel.id.to_string()).join("lanes.bundle");
        std::fs::remove_file(&bundle).unwrap();
        let bundle = bundle.to_string_lossy().into_owned();
        git(&next, &["bundle", "create", "--quiet", &bundle, "refs/heads/ws-t22", &format!("refs/heads/{aside}")]).await.unwrap();
        std::fs::remove_dir_all(&next.path).unwrap();
        let last = own(15).await;
        assert_eq!(at(&last, "ws-t22").await.as_deref(), Some(new.as_str()));
        assert_eq!(lanes_of(&last).await, ["dev", "ws-t22"]);
        let told = lanes::told(std::slice::from_ref(&last)).unwrap();
        assert!(told.contains("ws-t22 (moved on to") && !told.contains(&aside), "{told}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A lane moved on in another session while a worktree of the agent's has it out: its files follow, or it stays. A
    /// worktree untouched at the older commit has the newer checked out; one whose files are the newer commit's (made in
    /// it) has only its index moved; one with changes of its own keeps the lane where it is, the newer commit beside it,
    /// and the session is told.
    #[tokio::test]
    async fn a_lane_moves_on_under_a_worktree_only_as_its_files_can_follow() {
        let (state, data) = landing_workspace("lanes-worktree").await;
        ready_folders(&state.layout).unwrap();
        let (channel, _, _, _) = channel_with(&state, "lanes-worktree", &[("a.rs", "fn a() {}\n")]).await;
        let claude = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let own = async |thread: i64| {
            prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(thread))))).await.unwrap().unwrap()
        };
        let git = async |copy: &Copy, args: &[&str]| copy_git(&state, &copy.path, None, args, &[]).await;
        let at = async |copy: &Copy, lane: &str| git(copy, &["rev-parse", &format!("refs/heads/{lane}")]).await.unwrap();
        let lanes_of = async |copy: &Copy| {
            let listed = git(copy, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await.unwrap();
            listed.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        let commit_on = async |copy: &Copy, lane: &str, file: &str| {
            // (The lane is a worktree's, as git's records say: it is checked out here all the same.)
            git(copy, &["checkout", "--quiet", "--ignore-other-worktrees", lane]).await.unwrap();
            std::fs::write(copy.path.join(file), "x\n").unwrap();
            git(copy, &["add", file]).await.unwrap();
            git(copy, &["-c", "user.name=c", "-c", "user.email=c@c", "commit", "--quiet", "-m", file]).await.unwrap();
            git(copy, &["checkout", "--quiet", "dev"]).await.unwrap();
        };
        let close = async |copy: Copy| {
            lanes::keep(&state, &claude, &copy).await.unwrap();
            std::fs::remove_dir_all(&copy.path).unwrap();
        };
        // (Only where the chores' container runs: not inside a container that allows no user namespaces.)
        if let Err(problem) = prepare_in(&state, &claude, channel.clone(), true, Some((channel.id, Some(m(5))))).await {
            assert!(problem.contains("namespace"), "{problem}");
            eprintln!("Skipped: the chores' container cannot run here ({problem}).");
            return;
        }
        // A worktree in the agent's home (`/home/claude/tmp/wt` in its containers), with the lane `ws` out.
        let tree = state.layout.agent_home().join("tmp/wt");
        std::fs::create_dir_all(&tree).unwrap();
        let tree_text = tree.to_string_lossy().into_owned();
        let in_tree = async |copy: &Copy, args: &[&str]| {
            let mut all = vec!["--git-dir", ".git/worktrees/wt", "--work-tree", tree_text.as_str()];
            all.extend_from_slice(args);
            git(copy, &all).await.unwrap()
        };
        let first = own(7).await;
        git(&first, &["branch", "ws"]).await.unwrap();
        let records = first.path.join(".git/worktrees/wt");
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("gitdir"), "/home/claude/tmp/wt/.git\n").unwrap();
        std::fs::write(records.join("HEAD"), "ref: refs/heads/ws\n").unwrap();
        std::fs::write(records.join("commondir"), "../..\n").unwrap();
        in_tree(&first, &["read-tree", "-u", "--reset", "ws"]).await;
        assert!(tree.join("a.rs").is_file());
        close(first).await;

        // Untouched at the older commit: the newer is checked out in it.
        let (talk, wake) = (own(9).await, own(11).await);
        commit_on(&talk, "ws", "b.md").await;
        let new = at(&talk, "ws").await;
        close(talk).await;
        lanes::keep(&state, &claude, &wake).await.unwrap();
        assert_eq!(at(&wake, "ws").await, new);
        assert!(tree.join("b.md").is_file(), "the newer commit's files are in the worktree");
        assert_eq!(in_tree(&wake, &["status", "--porcelain"]).await, "", "and nothing shows as changed");
        std::fs::remove_dir_all(&wake.path).unwrap();

        // With changes of its own: the lane stays, the newer commit kept beside it, and the session told.
        let (p, q) = (own(13).await, own(15).await);
        commit_on(&p, "ws", "c.md").await;
        let newer = at(&p, "ws").await;
        close(p).await;
        std::fs::write(tree.join("a.rs"), "fn a() { todo!() }\n").unwrap();
        close(q).await;
        assert!(!tree.join("c.md").exists());
        assert_eq!(std::fs::read_to_string(tree.join("a.rs")).unwrap(), "fn a() { todo!() }\n", "its change is kept");
        let r = own(17).await;
        let aside = format!("ws@{}", &newer[..8]);
        assert_eq!(at(&r, "ws").await, new);
        assert_eq!(lanes_of(&r).await, ["dev".to_owned(), "ws".to_owned(), aside.clone()]);
        let told = lanes::told(std::slice::from_ref(&r)).unwrap();
        assert!(told.contains(&aside), "{told}");
        git(&r, &["update-ref", "-d", &format!("refs/heads/{aside}")]).await.unwrap();
        std::fs::write(tree.join("a.rs"), "fn a() {}\n").unwrap();
        close(r).await;

        // Its files the newer commit's (made in it, through another session's copy): only its index follows.
        let (s, t) = (own(19).await, own(21).await);
        std::fs::write(tree.join("d.md"), "d\n").unwrap();
        in_tree(&s, &["add", "d.md"]).await;
        in_tree(&s, &["-c", "user.name=c", "-c", "user.email=c@c", "commit", "--quiet", "-m", "d"]).await;
        let latest = at(&s, "ws").await;
        close(s).await;
        lanes::keep(&state, &claude, &t).await.unwrap();
        assert_eq!(at(&t, "ws").await, latest);
        assert!(in_tree(&t, &["ls-files"]).await.lines().any(|f| f == "d.md"));
        assert_eq!(in_tree(&t, &["status", "--porcelain"]).await, "");
        std::fs::remove_dir_all(&t.path).unwrap();

        // An untracked file where the newer commit puts one: its files cannot follow, so the lane stays, the newer
        // commit beside it, the worktree untouched (its real index too: Polybius reads it only through a copy), and the
        // session told, as it comes back the same way.
        let (u, v) = (own(23).await, own(25).await);
        commit_on(&u, "ws", "e.md").await;
        let blocked = at(&u, "ws").await;
        close(u).await;
        std::fs::write(tree.join("e.md"), "mine\n").unwrap();
        let index = v.path.join(".git/worktrees/wt/index");
        let before = std::fs::read(&index).unwrap();
        lanes::keep(&state, &claude, &v).await.unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), before, "its real index untouched");
        assert_eq!(at(&v, "ws").await, latest);
        std::fs::remove_dir_all(&v.path).unwrap();
        assert_eq!(std::fs::read_to_string(tree.join("e.md")).unwrap(), "mine\n", "its file is kept");
        let w = own(27).await;
        let aside = format!("ws@{}", &blocked[..8]);
        assert_eq!(at(&w, "ws").await, latest);
        assert_eq!(lanes_of(&w).await, ["dev".to_owned(), "ws".to_owned(), aside.clone()]);
        let told = lanes::told(std::slice::from_ref(&w)).unwrap();
        assert!(told.contains(&aside), "{told}");
        assert_eq!(in_tree(&w, &["status", "--porcelain"]).await.trim(), "?? e.md");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn for_whom_a_copy_works_is_noted_so_work_kept_from_it_is_theirs() {
        let (state, data) = landing_workspace("noted").await;
        let (channel, repo, _, base) = channel_with(&state, "noted", &[("a.rs", "fn a() {}\n")]).await;
        let bo = crate::auth::user_by_id(&state.db, u(2)).await.unwrap().unwrap();
        let path = state.layout.copy_of(&channel, None);
        let id = channel.id;
        let mut copy = Copy {
            channel,
            repo: repo.clone(),
            path: path.clone(),
            name: "noted".into(),
            main: "dev".into(),
            base,
            writable: true,
            author: Some(Identity::of(&bo, &state.public_origin)),
            asked_for: Some(bo.clone()),
            askers: vec![bo.id],
            in_their_name: true,
            place: None,
            own: None,
        };
        assert!(asked_for_earlier(&state, &copy).await.is_none());
        note_asked_for(&state, &copy).await;
        assert_eq!(asked_for_earlier(&state, &copy).await.map(|u| u.id), Some(bo.id));
        assert_eq!(asked_for_key(&copy), format!("agent_copy_for:{id}"));
        copy.own = Some((id, Some(m(9))));
        assert_eq!(asked_for_key(&copy), format!("agent_copy_for:{id}@{id}-{}", m(9)));
        copy.own = None;
        // A scheduled wake-up's work is no one's: nothing is noted.
        (copy.author, copy.asked_for) = (None, None);
        note_asked_for(&state, &copy).await;
        assert!(asked_for_earlier(&state, &copy).await.is_none());
        drop((state, repo));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_container_shows_the_system_as_it_has_it() {
        let os = |args: &[&str]| args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        // A merged /usr, as on the team's server: the links made again, as they always were.
        let merged = |path: &FsPath| match path.to_str().unwrap() {
            "/bin" => Top::Link("usr/bin".into()),
            "/sbin" => Top::Link("usr/sbin".into()),
            "/lib" => Top::Link("usr/lib".into()),
            "/lib64" => Top::Link("usr/lib64".into()),
            _ => Top::Missing,
        };
        let links = ["--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin", "--symlink", "usr/lib", "/lib"];
        assert_eq!(tops_args(merged), os(&[&links[..], &["--symlink", "usr/lib64", "/lib64"]].concat()));
        // Real folders, with no merged /usr (and a 32-bit one): bound read only; what is not there, left out.
        let split = |path: &FsPath| match path.to_str().unwrap() {
            "/bin" | "/sbin" | "/lib" | "/lib32" => Top::Folder,
            _ => Top::Missing,
        };
        let bound = ["--ro-bind", "/bin", "/bin", "--ro-bind", "/sbin", "/sbin", "--ro-bind", "/lib", "/lib"];
        assert_eq!(tops_args(split), os(&[&bound[..], &["--ro-bind", "/lib32", "/lib32"]].concat()));
        // An absolute link stays as it is.
        let absolute = |path: &FsPath| if path == FsPath::new("/bin") { Top::Link("/usr/bin".into()) } else { Top::Missing };
        assert_eq!(tops_args(absolute), os(&["--symlink", "/usr/bin", "/bin"]));

        // The name resolver: systemd-resolved's stub, as here: its folder, as it always was.
        let stub = Some(PathBuf::from("/run/systemd/resolve/stub-resolv.conf"));
        assert_eq!(resolver_args(true, stub), os(&["--ro-bind", RESOLVED, RESOLVED]));
        // NetworkManager's file (or any other's): that file alone.
        let elsewhere = "/run/NetworkManager/resolv.conf";
        assert_eq!(resolver_args(false, Some(elsewhere.into())), os(&["--ro-bind", elsewhere, elsewhere]));
        assert_eq!(
            resolver_args(true, Some(elsewhere.into())),
            os(&["--ro-bind", RESOLVED, RESOLVED, "--ro-bind", elsewhere, elsewhere])
        );
        // A file of /etc's own (bound with it), or none.
        assert!(resolver_args(false, Some("/etc/resolv.conf".into())).is_empty());
        assert!(resolver_args(false, None).is_empty());

        // The few programs run in a container, where the system has them.
        let usr = |path: &FsPath| path.starts_with("/usr/bin");
        assert_eq!(system_program_in("git", usr), "/usr/bin/git");
        assert_eq!(system_program_in("sh", usr), "/usr/bin/sh");
        assert_eq!(system_program_in("sh", |path| path.starts_with("/usr/bin") || path == FsPath::new("/bin/sh")), "/bin/sh");
        assert_eq!(system_program_in("find", |path| path.starts_with("/bin")), "/bin/find");
        assert_eq!(system_program_in("git", |path| path.starts_with("/usr/local")), "/usr/local/bin/git");
        assert_eq!(system_program_in("git", |_| false), "git");
    }

    #[test]
    fn polybius_own_folders_in_the_systems_trees_show_empty() {
        let os = |args: &[&str]| args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        let own: Vec<PathBuf> = ["/etc/polybius", "/opt/polybius", "/usr/lib/polybius", "/etc", "/var/lib/polybius", "/etc/polybius"]
            .iter()
            .map(PathBuf::from)
            .collect();
        // What is in a tree a container shows is hidden, once, where it is there; the trees themselves never are, and
        // what lies elsewhere is not shown anyway.
        let there = |_: &FsPath| true;
        assert_eq!(
            hidden_args(&own, &SYSTEM_TREES, there),
            os(&["--tmpfs", "/etc/polybius", "--tmpfs", "/usr/lib/polybius"])
        );
        assert!(hidden_args(&own, &SYSTEM_TREES, |_| false).is_empty(), "nothing there, nothing to hide");
        assert!(hidden_args(&[PathBuf::from("/etcetera/polybius")], &SYSTEM_TREES, there).is_empty());
    }

    /// Bubblewrap, where it may make a container here (it may not inside another one, nor where the system forbids
    /// unprivileged namespaces).
    fn working_bubblewrap() -> Option<PathBuf> {
        let bwrap = bubblewrap()?;
        let tried = std::process::Command::new(&bwrap)
            .args(["--ro-bind", "/", "/", "--unshare-all", "true"])
            .stderr(Stdio::null())
            .status();
        tried.is_ok_and(|status| status.success()).then_some(bwrap)
    }

    #[test]
    fn a_hidden_folder_is_empty_in_a_container() {
        let Some(bwrap) = working_bubblewrap() else { return };
        let root = std::env::temp_dir().join(format!("polybius-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (tree, settings) = (root.join("etc"), root.join("etc/polybius"));
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(settings.join("env"), b"POLYBIUS_SECRET=1\n").unwrap();
        std::fs::write(tree.join("hosts"), b"").unwrap();
        let tree_name = tree.to_string_lossy().into_owned();
        let mut command = std::process::Command::new(&bwrap);
        command.args(["--ro-bind", "/usr", "/usr"]).args(tops_args(top));
        command.arg("--ro-bind").arg(&tree).arg(&tree);
        command.args(hidden_args(std::slice::from_ref(&settings), &[tree_name.as_str()], |f| f.is_dir()));
        command.args(["--unshare-all", "--die-with-parent", "/bin/sh", "-c"]);
        command.arg(format!("test -e '{0}/hosts' && test -d '{0}/polybius' && ! test -e '{0}/polybius/env'", tree.display()));
        assert!(command.status().unwrap().success(), "the settings were seen, or the rest of the tree was not");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_container_is_given_the_tools_chosen_read_only() {
        let data = std::env::temp_dir().join(format!("polybius-tools-given-{}", std::process::id()));
        let layout = &Layout::within(&data);
        let identity = Identity { name: "Claude".into(), address: "claude@host.example".into() };
        let plain = plain_view(layout, &[], &[]);
        let launch = crate::harness::Launch {
            binds: Vec::new(),
            mounts: Vec::new(),
            env: Vec::new(),
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        };
        let args = |tools: &[crate::tools::Given]| -> Vec<String> {
            let command = super::contained(FsPath::new("/usr/bin/bwrap"), &launch, &plain, &identity, &[], None, tools, (c(1), None), false);
            command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let node = crate::tools::given(crate::tools::tool("node").unwrap(), "24.11.1", FsPath::new("/srv/p/tools/node/24.11.1"));
        let rust = crate::tools::given(crate::tools::tool("rust").unwrap(), "1.91.1", FsPath::new("/srv/p/tools/rust/1.91.1"));
        let got = args(&[node, rust]);
        let bound = ["--ro-bind", "/srv/p/tools/node/24.11.1", "/opt/polybius/tools/node/24.11.1"];
        assert!(got.windows(3).any(|w| w == bound), "{got:?}");
        let path = got.windows(3).find(|w| w[0] == "--setenv" && w[1] == "PATH").map(|w| w[2].clone()).unwrap();
        assert!(
            path.starts_with("/opt/polybius/bin:/opt/polybius/tools/node/24.11.1/bin:/opt/polybius/tools/rust/1.91.1/cargo/bin:"),
            "{path}"
        );
        assert!(!path.contains("/opt/cargo") && !path.contains("/opt/node"), "no fallback beside the tools: {path}");
        assert!(got.windows(3).any(|w| w == ["--setenv", "RUSTUP_TOOLCHAIN", "1.91.1"]), "{got:?}");
        assert!(!got.iter().any(|a| a == "/opt/cargo/bin" || a.starts_with("/opt/node/")), "{got:?}");
        // A tool of the system's turned off: its programs covered.
        let off = crate::tools::Given { tool: "ffmpeg", masks: vec![PathBuf::from("/usr/bin/ffmpeg")], ..Default::default() };
        assert!(args(&[off]).windows(3).any(|w| w == ["--ro-bind", "/dev/null", "/usr/bin/ffmpeg"]));
        // None: no tool's folder, no tool's variable.
        let none = args(&[]);
        assert!(!none.iter().any(|a| a.starts_with("/opt/polybius/tools")) && !none.iter().any(|a| a == "RUSTUP_TOOLCHAIN"));
    }

    #[test]
    fn a_tool_runs_in_a_container_from_its_folder() {
        let Some(bwrap) = working_bubblewrap() else { return };
        let root = std::env::temp_dir().join(format!("polybius-tool-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let at = root.join("tools/uv/0.13.10");
        std::fs::create_dir_all(at.join("bin")).unwrap();
        std::fs::write(at.join("bin/uv"), b"#!/bin/sh\necho uv 0.13.10\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(at.join("bin/uv"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let given = crate::tools::given(crate::tools::tool("uv").unwrap(), "0.13.10", &at);
        let mut command = std::process::Command::new(&bwrap);
        command.args(["--ro-bind", "/usr", "/usr"]).args(tops_args(top));
        for (host, inside) in &given.binds {
            command.arg("--ro-bind").arg(host).arg(inside);
        }
        command.args(["--proc", "/proc", "--dev", "/dev", "--unshare-all", "--die-with-parent", "--clearenv"]);
        let path = std::env::join_paths(given.path.iter().cloned().chain([PathBuf::from("/usr/bin"), PathBuf::from("/bin")])).unwrap();
        command.arg("--setenv").arg("PATH").arg(path).args(["/bin/sh", "-c", "uv && ! test -w /opt/polybius/tools/uv/0.13.10"]);
        let out = command.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "uv 0.13.10");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn on_a_merged_usr_the_container_is_as_it_was() {
        // (Only where the system is laid out as the team's server is.)
        let merged = [("/bin", "usr/bin"), ("/sbin", "usr/sbin"), ("/lib", "usr/lib"), ("/lib64", "usr/lib64")]
            .iter()
            .all(|(path, to)| top(FsPath::new(path)) == Top::Link(to.into()))
            && ["/lib32", "/libx32"].iter().all(|path| top(FsPath::new(path)) == Top::Missing);
        let resolv = std::fs::canonicalize("/etc/resolv.conf").ok().filter(|t| t.is_file());
        let stub = resolv.as_ref().is_none_or(|t| t.starts_with("/etc") || t.starts_with(RESOLVED));
        if !merged || !stub {
            return;
        }
        let args = |command: &tokio::process::Command| -> Vec<String> {
            command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let mut before = vec!["--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"];
        if FsPath::new(RESOLVED).is_dir() {
            before.extend(["--ro-bind", RESOLVED, RESOLVED]);
        }
        before.extend(["--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin", "--symlink", "usr/lib", "/lib"]);
        before.extend(["--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
        before.extend(["--unshare-all", "--die-with-parent", "--new-session", "--share-net"]);
        assert_eq!(args(&jail(FsPath::new("/usr/bin/bwrap"), true)), before);
        // Claude Code's container: the system first, its view, its top folders after, as before.
        let data = PathBuf::from("/srv/workspace");
        let layout = &Layout::within(&data);
        let identity = Identity { name: "Claude".into(), address: "claude@host.example".into() };
        let claude = FsPath::new("/opt/claude/versions/1/claude");
        let bwrap = FsPath::new("/usr/bin/bwrap");
        let plain = plain_view(layout, &[], &[]);
        let command = contained(bwrap, claude, &plain, &identity, &[], None, (c(1), None), false);
        let got = args(&command);
        let start = ["-n", "10", "/usr/bin/bwrap", "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"];
        assert_eq!(got[..start.len()], start);
        let tops = ["--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin", "--symlink", "usr/lib", "/lib"];
        let tops =
            [&tops[..], &["--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]].concat();
        assert!(got.windows(tops.len()).any(|w| w == tops), "{got:?}");
        assert_eq!(got.iter().filter(|a| *a == "--symlink").count(), 4);
        // It works in its view: the working folder, its home, the build slot's lock; nothing of the data folder's own
        // paths is told.
        let view_args: Vec<String> = plain.args().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(got.windows(view_args.len()).any(|w| w == view_args), "{got:?}");
        for told in [
            ["--chdir", "/workspace"],
            ["HOME", "/home/claude"],
            ["CLAUDE_CONFIG_DIR", "/home/claude/.claude"],
            ["POLYBIUS_WORK", "/workspace"],
            ["POLYBIUS_BUILD_LOCK", "/run/polybius/build.lock"],
            ["POLYBIUS_TOOLS", "/opt/polybius/bin"],
        ] {
            assert!(got.windows(2).any(|w| w == told), "{told:?}: {got:?}");
        }
        let set: Vec<&String> = got.windows(3).filter(|w| w[0] == "--setenv").map(|w| &w[2]).collect();
        assert!(!set.iter().any(|value| value.contains("/srv/workspace")), "{set:?}");
        assert!(!got.iter().any(|a| a == "POLYBIUS_SESSION"), "not the agent's session: its jobs'");
        // No graphics card unless the admin lets the agent use them; given, their devices go over its own /dev, and
        // nothing else of it changes.
        assert!(!got.iter().any(|a| a == "--dev-bind" || a.starts_with("/sys")), "{got:?}");
        let gpu: Vec<std::ffi::OsString> =
            ["--dev-bind", "/dev/nvidia0", "/dev/nvidia0", "--ro-bind", "/sys/bus", "/sys/bus"].map(Into::into).to_vec();
        let with = args(&contained(bwrap, claude, &plain, &identity, &gpu, None, (c(1), None), false));
        let dev = with.windows(2).position(|w| w == ["--dev", "/dev"]).unwrap();
        assert_eq!(
            with[dev + 4..dev + 10],
            ["--dev-bind", "/dev/nvidia0", "/dev/nvidia0", "--ro-bind", "/sys/bus", "/sys/bus"]
        );
        assert_eq!(with.len(), got.len() + gpu.len(), "only the cards are added");
        // A channel's data folder, beside its copy: written to, or read only.
        let channel = |id: polybius_protocol::Id, slug: &str| -> Channel {
            serde_json::from_value(serde_json::json!({
                "id": id, "kind": "channel", "name": slug, "topic": "", "created_by": u(1), "created_at": 0, "members": [],
            }))
            .unwrap()
        };
        let runs = layout.root().join("channels/engine/data");
        let notes = layout.root().join("channels/design/data");
        let folders = [
            (channel(crate::ids::c(7), "engine"), Mount { path: runs.clone(), writable: true, only_for: None }),
            (channel(crate::ids::c(8), "design"), Mount { path: notes.clone(), writable: false, only_for: None }),
        ];
        let shown = plain_view(layout, &[], &folders);
        let with = args(&contained(bwrap, claude, &shown, &identity, &[], None, (c(1), None), true));
        let (runs, notes) = (runs.display().to_string(), notes.display().to_string());
        let (engine, design, session) = (format!("/workspace/{}.data", c(7)), format!("/workspace/{}.data", c(8)), format!("{}-0", c(1)));
        assert!(with.windows(3).any(|w| w == ["--bind", runs.as_str(), engine.as_str()]), "{with:?}");
        assert!(with.windows(3).any(|w| w == ["--ro-bind", notes.as_str(), design.as_str()]), "{with:?}");
        assert!(with.windows(2).any(|w| w == ["POLYBIUS_SESSION", session.as_str()]), "the session's name");
    }

    #[test]
    fn claude_code_is_launched_as_it_was() {
        use crate::harness::{Harness, SessionSpec};
        let root = std::env::temp_dir().join(format!("polybius-launch-{}", std::process::id()));
        let layout = &Layout::within(&root);
        let plain = plain_view(layout, &[], &[]);
        let code = crate::harness::claude_code::ClaudeCode::at(FsPath::new("/opt/claude/versions/1/claude"));
        let folder = layout.agent_session();
        let spec = |resuming: bool, compact_at: Option<u64>| SessionSpec {
            view: &plain,
            folder: &folder,
            session: "s-1",
            resuming,
            system: "Told.",
            model: Some("claude-opus-5-5"),
            effort: None,
            tools: None,
            compact_at,
        };
        // Its messages as JSON lines, each echoed as it takes it; a new session takes the id Polybius chose.
        let new = code.launch(&spec(false, None)).unwrap();
        assert_eq!(new.program, FsPath::new("/opt/claude/versions/1/claude"));
        assert_eq!(new.binds, [PathBuf::from("/opt/claude/versions/1")]);
        let expected = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--replay-user-messages",
            "--session-id",
            "s-1",
            "--permission-mode",
            "bypassPermissions",
            "--permission-prompts",
            "none",
            "--strict-mcp-config",
            "--append-system-prompt-file",
            "/run/polybius/system-prompt.md",
            "--model",
            "claude-opus-5-5",
        ];
        assert_eq!(new.args, expected);
        // A session that goes on is resumed.
        let resumed = code.launch(&spec(true, Some(250_000))).unwrap();
        assert_eq!(resumed.args[7..9], ["--resume", "s-1"]);
        // Its folder in the agent's home and no updates; nothing waits on a person here. It compacts by itself, at the
        // head's mark when Polybius gives one.
        let env = |launch: &crate::harness::Launch| -> Vec<(&str, String)> {
            launch.env.iter().map(|(k, v)| (*k, v.to_string_lossy().into_owned())).collect()
        };
        assert_eq!(
            env(&new),
            [("CLAUDE_CONFIG_DIR", "/home/claude/.claude".to_owned()), ("DISABLE_AUTOUPDATER", "1".to_owned())]
        );
        assert_eq!(env(&resumed).last(), Some(&("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "250000".to_owned())));
        // In the container, its program comes last, its command line after it.
        let identity = Identity { name: "Claude".into(), address: "claude@host.example".into() };
        let command =
            super::contained(FsPath::new("/usr/bin/bwrap"), &new, &plain, &identity, &[], None, &[], (c(1), None), false);
        let args: Vec<String> = command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let at = args.iter().position(|a| a == "/opt/claude/versions/1/claude").unwrap();
        assert_eq!(args[at + 1..], expected);
        assert!(args.windows(3).any(|w| w == ["--ro-bind", "/opt/claude/versions/1", "/opt/claude/versions/1"]));
        // What it is told, in a file of the session's folder (never on its command line), shown read only.
        let told = folder.join(crate::harness::claude_code::SYSTEM_FILE);
        assert_eq!(std::fs::read_to_string(&told).unwrap(), "Told.");
        let told = told.display().to_string();
        assert!(args.windows(3).any(|w| w == ["--ro-bind", told.as_str(), "/run/polybius/system-prompt.md"]), "{args:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The view of a piece of work in `layout`'s workspace, in the place `(c(1), None)`, with nothing given (for other
    /// modules' tests).
    pub(crate) fn bare_view(layout: &Layout) -> view::View {
        plain_view(layout, &[], &[])
    }

    /// The view of a piece of work in `layout`'s workspace, in the place `(c(1), None)`, with `copies` and the data
    /// folders `data`.
    fn plain_view(layout: &Layout, copies: &[Copy], data: &[(Channel, Mount)]) -> view::View {
        let sessions = layout.agent_session();
        let given = view::Given {
            layout,
            agent: "claude",
            copies,
            archived: &[],
            data,
            mounts: &[],
            masks: &[],
            sessions: &sessions,
        };
        view::View::of(&given)
    }

    #[tokio::test]
    async fn the_agent_is_given_only_the_channels_it_is_a_member_of() {
        let (state, data) = landing_workspace("reading").await;
        let (ours, ..) = channel_with(&state, "ours", &[("a.md", "a\n")]).await;
        let (theirs, ..) = channel_with(&state, "theirs", &[("b.md", "b\n")]).await;
        let member = |channel: Id, user: Id| {
            let state = state.clone();
            async move {
                let conn = state.db.conn().await;
                conn.execute("INSERT OR IGNORE INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)", (channel, user))
                    .await
                    .unwrap();
            }
        };
        // Ada and the agent in #ours; #theirs has neither.
        member(ours.id, u(1)).await;
        member(ours.id, u(3)).await;
        let gone = "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2";
        state.db.conn().await.execute(gone, (theirs.id, u(3))).await.unwrap();
        let ours = crate::chat::channel_by_id(&state.db, ours.id).await.unwrap().unwrap();
        let agent = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let given = |list: Vec<(Channel, bool)>| list.iter().map(|(c, w)| (c.id, *w)).collect::<Vec<_>>();
        let copied = given(copied_channels(&state, &agent).await.unwrap());
        assert!(copied.contains(&(ours.id, true)) && !copied.iter().any(|(id, _)| *id == theirs.id), "{copied:?}");
        // The agent's copies of the others are not in its container at all (nor those set aside): never shown, never
        // attached.
        let (mine, other) = (view::name(&ours), view::name(&theirs));
        let (my_copy, other_copy) = (state.layout.copy_of(&ours, None), state.layout.copy_of(&theirs, None));
        let aside = state.layout.copy_aside(&theirs, None, 17);
        for folder in [&my_copy, &other_copy, &aside] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let copy = Copy {
            channel: ours.clone(),
            repo: state.git.path_of(ours.id),
            path: my_copy.clone(),
            name: mine.clone(),
            main: "dev".into(),
            base: String::new(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: false,
            place: None,
            own: None,
        };
        let shown = plain_view(&state.layout, std::slice::from_ref(&copy), &[]);
        std::fs::write(other_copy.join("b.md"), "b").unwrap();
        std::fs::write(my_copy.join("a2.md"), "a").unwrap();
        let folders = shown.folders(&state.layout);
        assert!(folders.attachable(&format!("/workspace/{other}/b.md")).is_err());
        assert!(folders.attachable(&other_copy.join("b.md").to_string_lossy()).is_err(), "nor by its path on the server");
        assert_eq!(folders.attachable(&format!("/workspace/{mine}/a2.md")), Ok(my_copy.join("a2.md")));
        for hidden in [&other_copy, &aside] {
            assert_eq!(shown.shown(hidden), None, "{}", hidden.display());
        }
        // Made a member of #theirs, it is given it too, its data folder written to, whoever asks.
        member(theirs.id, u(3)).await;
        let copied = given(copied_channels(&state, &agent).await.unwrap());
        assert!(copied.contains(&(ours.id, true)) && copied.contains(&(theirs.id, true)), "{copied:?}");
        let data_given = given(data_channels(&state, &agent).await.unwrap());
        assert!(data_given.contains(&(theirs.id, true)), "{data_given:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_finds_what_its_commits_became() {
        let (state, data) = landing_workspace("commits").await;
        let (channel, repo, tree, base) = channel_with(&state, "engine", &[("a.md", "a\n")]).await;
        let pushed = |branch: &str| git_in(&tree, &["push", "--quiet", &repo.to_string_lossy(), branch]);
        // A commit of the agent's made again as it came in (its copy's id, then the channel's), and one on a branch.
        let signed = commit(&tree, &[("b.md", "b\n")], "docs: b");
        pushed("dev");
        let made = "1234567890abcdef1234567890abcdef12345678".to_owned();
        signed::remember(&state, channel.id, &[(made, signed.clone())]).await;
        git_in(&tree, &["checkout", "--quiet", "-b", "side"]);
        let aside = commit(&tree, &[("c.md", "c\n")], "docs: c");
        pushed("side");
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let me = users.iter().find(|u| u.is_agent).unwrap().clone();
        let caller = crate::agent_tools::Caller {
            asker: users[0].clone(),
            agent: me,
            folders: crate::agent_tools::Folders::default(),
            place: None,
            request: None,
        };
        let calls = crate::agent_tools::Calls::default();
        let ask = |arguments: Value| {
            let (state, caller, calls) = (&state, &caller, &calls);
            async move { crate::agent_tools::call(state, caller, calls, "commits", &arguments).await }
        };
        let ids = ["1234567", &signed[..10], &aside[..7], &base[..7], "deadbeef00", "--all"];
        let found = ask(serde_json::json!({ "channel": "#engine", "ids": ids })).await.unwrap();
        let commits = found["commits"].as_array().unwrap();
        // Made again: the channel's id, as long as the one given.
        assert_eq!(commits[0]["in_channel"], signed[..7]);
        assert_eq!((commits[0]["made_again"].as_bool(), commits[0]["on_main_branch"].as_bool()), (Some(true), Some(true)));
        // Come in as it was: itself.
        assert_eq!(commits[1]["in_channel"], signed[..10]);
        assert_eq!(commits[1]["made_again"], false);
        // On a branch of its own, not on the main one.
        assert_eq!(
            (commits[2]["in_channel"].as_str(), commits[2]["on_main_branch"].as_bool()),
            (Some(&aside[..7]), Some(false))
        );
        assert_eq!(commits[3]["on_main_branch"], true);
        // Not there (yet).
        assert!(commits[4]["in_channel"].is_null() && commits[4]["note"].as_str().unwrap().contains("not come in yet"));
        // Not an id: never handed to git.
        assert!(commits[5]["note"].as_str().unwrap().starts_with("Not a commit id"));
        // Asked wrong: said why.
        assert!(ask(serde_json::json!({ "channel": "#engine", "ids": [] })).await.unwrap_err().contains("Give `ids`"));
        assert!(ask(serde_json::json!({ "channel": "#nowhere", "ids": ["1234567"] })).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_is_told_each_copys_own_main_branch() {
        let (state, data) = landing_workspace("told").await;
        let (channel, ..) = channel_with(&state, "engine", &[("a.md", "a\n")]).await;
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let copy = Copy {
            repo: state.git.path_of(channel.id),
            name: "engine".into(),
            path: state.layout.copy_of(&channel, None),
            channel,
            main: "trunk".into(),
            base: String::new(),
            writable: true,
            author: None,
            asked_for: None,
            askers: Vec::new(),
            in_their_name: false,
            place: None,
            own: None,
        };
        let agent = Agent {
            backend: Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None },
            username: "claude".into(),
            name: "Claude".into(),
        };
        let own = Identity::of(&me, "https://host.example");
        let shown = plain_view(&state.layout, std::slice::from_ref(&copy), &[]);
        let bypass = instructions(
            &agent,
            "",
            &own,
            std::slice::from_ref(&copy),
            &shown,
            "",
            None,
            None,
        );
        assert!(bypass.contains("engine, on its main branch trunk (its repository"), "{bypass}");
        // Every path as its container shows it, none as the server keeps it.
        for said in [
            "You live in the workspace (/workspace, your working folder)",
            "- #engine: /workspace/engine, on its main branch trunk (its repository /workspace/engine.git)",
            "write the whole new version to /home/claude/proposals/AGENTS.md",
            "write its whole new version to /home/claude/proposals/<name>/AGENTS.md",
            "the channel's leads and the workspace's heads are asked to approve it",
            "send to the people as a runnable code block (```sh)",
            "an admin runs it with the block's ▶ button",
            "`<name>.git`, beside it, is the repository itself",
            "`<name>.data` is the channel's data folder",
            "your working folder as described and your home (/home/claude)",
            "keep your own files in its tmp",
            "its inbox, read only, the files of the messages you read here",
            "goes through the build slot (/opt/polybius/bin, first on your PATH)",
            "Your memory, the same in every conversation, is /home/claude/.claude/CLAUDE.md",
        ] {
            assert!(bypass.contains(said), "{said}: {bypass}");
        }
        assert!(!bypass.contains(&data.display().to_string()), "{bypass}");
        assert!(bypass.contains("on its main branch, with a clear message that follows the repository's own conventions"));
        assert!(bypass.contains("stay on its main branch") && bypass.contains("`Asked-by:` and the name of the person whose request it carries out"), "{bypass}");
        for gone in ["Phased Versioning", "Conventional Commits", "on dev", "no main or master", "plan mode", "ExitPlanMode"] {
            assert!(!bypass.contains(gone), "{gone}");
        }
        // Whom its commits are by: whoever asked or itself, never anyone else, which the admin alone decides; and
        // nothing of one person's, whoever started the session.
        let host = own.address.clone();
        assert!(bypass.contains(&format!("Your commits are authored by you, as git is set (Claude <{host}>)")));
        assert!(bypass.contains("when that person asked you for the work: authored by them"), "{bypass}");
        assert!(!bypass.contains(" here)"), "{bypass}");
        assert!(bypass.contains("credit to yourself with a trailer line `Author: @claude`"), "{bypass}");
        let words = &bypass;
        assert!(words.contains("Never set another author or committer"), "{words}");
        assert!(words.contains("re-attributing them or rewriting history is the workspace's heads' decision"), "{words}");
        assert!(words.contains("waits on a branch of its own, on a card, until a head approves or denies it"));
        assert!(words.contains("made for someone who may not change the channel"), "{words}");
        assert!(words.contains("It only ever adds to a channel's history, never rewrites it."));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn with_its_tools_the_agent_is_told_messages_come_as_notices() {
        let (state, data) = landing_workspace("notices").await;
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let agent = Agent {
            backend: Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None },
            username: "claude".into(),
            name: "Claude".into(),
        };
        let own = Identity::of(&me, "https://host.example");
        let shown = plain_view(&state.layout, &[], &[]);
        let told = |tools: Option<String>| instructions(&agent, "", &own, &[], &shown, "", tools, None);
        let with = told(Some("Your workspace tools.".into()));
        assert!(with.contains("each request says its place and who asked. Messages from people reach you as notices"), "{with}");
        assert!(with.contains("read it at once and acknowledge it there at once"), "{with}");
        assert!(!with.contains("as a transcript"), "{with}");
        let without = told(None);
        assert!(without.contains("you see that conversation as a transcript"), "{without}");
        assert!(!without.contains("reach you as notices"), "{without}");
        assert!(crate::jobs::CONTINUING.contains("comes as a notice"));
        // On Polybius's memory, it is told of its core and its memory tools, not of a file of its own to write.
        let core = shown.config().join(crate::memory::session::FILE).display().to_string();
        let remembering = instructions(
            &agent,
            "",
            &own,
            &[],
            &shown,
            "",
            Some("Your workspace tools.".into()),
            Some(crate::memory::tools::told(&core)),
        );
        assert!(remembering.contains("Your memory is kept by Polybius"), "{remembering}");
        assert!(remembering.contains(&format!("Its core for your session is {core}")), "{remembering}");
        assert!(!remembering.contains("add to it, briefly"), "{remembering}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_manual_comes_first_and_the_rest_follows() {
        let (state, data) = landing_workspace("conduct").await;
        let me = crate::auth::user_by_id(&state.db, u(3)).await.unwrap().unwrap();
        let agent = Agent {
            backend: Backend::ClaudeCode { bin: "claude".into(), model: None, effort: None },
            username: "claude".into(),
            name: "Claude".into(),
        };
        let own = Identity::of(&me, "https://host.example");
        let shown = plain_view(&state.layout, &[], &[]);
        let tools = crate::agent_tools::told(true);
        let told = instructions(
            &agent,
            "",
            &own,
            &[],
            &shown,
            "",
            Some(tools),
            None,
        );
        // Polybius's manual first, under its heading, with the tools given; then what Polybius tells it of this work; then
        // how it goes on. No rules of behaviour: those are the workspace's own, in its AGENTS.md.
        let listed = crate::agent_tools::every_tool();
        let system = system_prompt(&told, Some(&listed));
        assert!(system.starts_with("# Polybius's manual for agents\n\n"), "{system}");
        let manual = system.find("## Your workspace tools").unwrap();
        let rest = system.find("# This workspace and this piece of work\n\nYou are Claude, an agent of this team's workspace").unwrap();
        let tools = system.find("Your workspace tools (`mcp__polybius-workspace__…`)").unwrap();
        assert!(manual < rest && rest < tools, "{system}");
        assert!(system.contains("### `docs` (`mcp__polybius-workspace__docs`)"), "{system}");
        assert!(system.ends_with(crate::jobs::CONTINUING), "{system}");
        // Without its tools, the manual alone.
        assert!(!system_prompt(&told, None).contains("## Your workspace tools"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_merge_is_named_for_what_it_brings() {
        let subjects = |s: &[&str]| s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(merged_in_words(&subjects(&["feat(web)!: a new sidebar"]), "Claude"), "\"feat(web)!: a new sidebar\"");
        assert_eq!(merged_in_words(&subjects(&["Fix the thing"]), "Claude"), "\"Fix the thing\"");
        assert_eq!(merged_in_words(&subjects(&["docs: x", "fix: y", "fix: z"]), "Claude"), "\"docs: x\" (and 2 more commits)");
        assert_eq!(merged_in_words(&[], "Claude"), "Claude's work");
    }

    #[test]
    fn builds_take_turns_in_the_build_slot() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("polybius-slot-{}", std::process::id()));
        let (tools, real, tree) = (folder.join("tools"), folder.join("real"), folder.join("work/project"));
        for made in [&tools, &real, &tree.join("target"), &folder.join("empty")] {
            std::fs::create_dir_all(made).unwrap();
        }
        let stand_in = "#!/bin/sh\necho \"${0##*/} $* (${POLYBIUS_BUILD_SLOT:-outside})\" >>\"$LOG\"\n";
        for name in ["cargo", "trunk", "npm"] {
            for (dir, text) in [(&tools, BUILD_SLOT), (&real, stand_in)] {
                std::fs::write(dir.join(name), text).unwrap();
                std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        std::fs::write(folder.join("build.lock"), "").unwrap();
        // A tree whose build cache another session used last.
        std::fs::write(tree.join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(tree.join("target/.polybius-session"), "3-0\n").unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").args(args).current_dir(&tree).output().unwrap();
        git(&["init", "--quiet"]);
        git(&["add", "main.rs"]);
        std::process::Command::new("touch").args(["-d", "2001-01-01", "main.rs"]).current_dir(&tree).status().unwrap();
        let before = std::fs::metadata(tree.join("main.rs")).unwrap().modified().unwrap();

        // The slot's folder is in the middle of the PATH, after one without the programs.
        let path = "{empty}:{tools}:{real}:/usr/bin:/bin";
        for (program, args) in [
            ("cargo", &["run", "--bin", "it's", "--", "--port", "1"][..]),
            ("cargo", &["+stable", "--quiet", "build", "--release"]),
            ("cargo", &["-C", "../project", "clippy"]),
            ("trunk", &["serve"]),
            ("trunk", &["build"]),
            ("npm", &["run", "dev"]),
            ("npm", &["install"]),
            ("npm", &["run", "check"]),
        ] {
            assert_eq!(slotted(&folder, &tree, path, program, args), 0);
        }
        let log = std::fs::read_to_string(folder.join("log")).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [
                "cargo run --bin it's -- --port 1 (outside)",
                "cargo +stable --quiet build --release (held)",
                "cargo -C ../project clippy (held)",
                "trunk serve (outside)",
                "trunk build (held)",
                "npm run dev (outside)",
                "npm install (held)",
                "npm run check (held)",
            ]
        );
        // The tree's files were made newer than the other session's builds, and the cache is this session's now.
        assert!(std::fs::metadata(tree.join("main.rs")).unwrap().modified().unwrap() > before);
        assert_eq!(std::fs::read_to_string(tree.join("target/.polybius-session")).unwrap(), "1-2\n");
        // A build outside the slot makes it no session's.
        assert_eq!(slotted(&folder, &tree, path, "trunk", &["serve"]), 0);
        assert!(!tree.join("target/.polybius-session").exists());
        // Never the slot's own program again, however its folder is written in the PATH.
        assert_eq!(slotted(&folder, &tree, "{tools}:{tools}", "cargo", &["build"]), 127);
        assert_eq!(slotted(&folder, &tree, "{tools}/:{real}", "cargo", &["build"]), 127);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// The tests that make a restart wait take turns: the wait is the server's, one at a time.
    pub(crate) async fn one_restart_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
        static RESTARTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        RESTARTS.lock().await
    }

    /// A restart's wait, quick enough for a test, for the places `among` takes only.
    pub(crate) fn quick_wait(among: fn(Id) -> bool, cap: Duration) -> Wait {
        Wait {
            cap,
            note: "An update is waiting to restart Polybius: finish what is under way, then end your turn.".into(),
            last_call: Duration::from_secs(3),
            notice: "Polybius restarts in 3 seconds: commit what is done now, and say where you are.".into(),
            closing: Duration::from_secs(10),
            poll: Duration::from_millis(50),
            among,
        }
    }

    use crate::resident::{
        self, Happening,
        tests::{QUICK, fake_claude, folder, next},
    };
    use tokio::sync::mpsc;

    /// Reads a session's events until it closes: what it answered, and why it closed.
    async fn until_closed(
        events: &mut mpsc::UnboundedReceiver<(Id, Happening)>,
    ) -> (Vec<String>, Option<resident::Why>) {
        let mut answers = Vec::new();
        loop {
            match next(events).await {
                Happening::Result { text, .. } => answers.push(text),
                Happening::Closed { why } => return (answers, why),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn a_restart_waits_until_the_agent_is_idle_and_the_conversations_go_on() {
        let _one = one_restart_at_a_time().await;
        let (busy, other): (Id, Id) = (u(9101), u(9104));
        // (Their sessions spawned bare, no task following them: what Polybius tells them goes in, queued nowhere.)
        let _bare = (Queued::bare(busy), Queued::bare(other));
        let (sender, mut events) = mpsc::unbounded_channel();
        let asked = |channel| crate::jobs::Context::new((channel, None), u(7), None);
        resident::spawn_with(busy, asked(c(9101)), fake_claude("safe-point"), sender, QUICK).unwrap();
        // A request let in before the restart begins: the restart waits for it to show as under way.
        let early = starting().expect("no restart waits yet");
        resident::send(crate::work::Queued::for_tests(), busy, "go on in the background").await.unwrap();
        let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let waiting = {
            let told = told.clone();
            tokio::spawn(async move {
                let wait = quick_wait(|agent| agent == u(9101) || agent == u(9104), Duration::from_secs(20));
                safe_point(&wait, move |stage| told.lock().unwrap().push(stage)).await
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(told.lock().unwrap().first(), Some(&Waiting::Working(2)), "the session and the early request");
        // While it waits, the conversations go on: requests are let in, and a session answers a new message.
        assert!(!paused());
        drop(starting().expect("a request is let in while the restart waits"));
        let (sender, mut other_events) = mpsc::unbounded_channel();
        resident::spawn_with(other, asked(c(9104)), fake_claude("safe-point-other"), sender, QUICK).unwrap();
        resident::send(crate::work::Queued::for_tests(), other, "hello").await.unwrap();
        loop {
            if let Happening::Result { text, .. } = next(&mut other_events).await {
                assert_eq!(text, "Done.");
                break;
            }
        }
        assert!(!waiting.is_finished() && !paused(), "the restart still waits, holding nothing");
        drop(early);
        // The busy session was told once that a restart waits: it finishes its turn, its background task and the note,
        // then closes; only then is the point safe.
        let (answers, why) = until_closed(&mut events).await;
        assert_eq!(answers, ["Started it.", "It finished.", "Noted."]);
        assert_eq!(why, Some(resident::Why::Retired));
        let quiet = tokio::time::timeout(Duration::from_secs(10), waiting).await.unwrap().unwrap();
        assert!(!resident::is_live(busy) && !resident::is_live(other));
        assert_eq!(told.lock().unwrap().last(), Some(&Waiting::Closing));
        assert!(!told.lock().unwrap().iter().any(|stage| matches!(stage, Waiting::LastCall(_))));
        // Once the point is safe, nothing new starts until the restart.
        assert!(paused());
        assert!(starting().is_none());
        let later = tokio::spawn(async {
            loop {
                unpaused().await;
                if let Some(let_in) = starting() {
                    break let_in;
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!later.is_finished(), "a request waits while the restart holds its safe point");
        // The restart did not happen: the agent works again, and the request that waited goes on.
        drop(quiet);
        let let_in = tokio::time::timeout(Duration::from_secs(2), later).await.unwrap().unwrap();
        assert!(!paused());
        drop(let_in);
        let _ = until_closed(&mut other_events).await;
        std::fs::remove_dir_all(folder("safe-point")).unwrap();
        std::fs::remove_dir_all(folder("safe-point-other")).unwrap();
    }

    #[tokio::test]
    async fn a_restart_past_its_cap_tells_the_sessions_then_stops_them() {
        let _one = one_restart_at_a_time().await;
        // One session holds a background task until its next message; the other never reads what it is sent.
        let (held, deaf): (Id, Id) = (u(9102), u(9103));
        // (Their sessions spawned bare, no task following them: what Polybius tells them goes in, queued nowhere.)
        let _bare = (Queued::bare(held), Queued::bare(deaf));
        let (sender, mut held_events) = mpsc::unbounded_channel();
        // (It would close on its own once idle, before the end of the wait, with the quick limits.)
        let patient = resident::Limits { idle: Duration::from_secs(30), ..QUICK };
        let asked = |channel| crate::jobs::Context::new((channel, None), u(7), None);
        resident::spawn_with(held, asked(c(9102)), fake_claude("cap"), sender, patient).unwrap();
        let (sender, mut deaf_events) = mpsc::unbounded_channel();
        let mut never_reads = tokio::process::Command::new("sleep");
        never_reads.arg("30");
        resident::spawn_with(deaf, asked(c(9103)), never_reads, sender, QUICK).unwrap();
        resident::send(crate::work::Queued::for_tests(), held, "hold it").await.unwrap();
        resident::send(crate::work::Queued::for_tests(), deaf, "hello").await.unwrap();
        loop {
            if let Happening::Result { text, .. } = next(&mut held_events).await {
                assert_eq!(text, "Started it.");
                break;
            }
        }
        let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let started = Instant::now();
        let wait = quick_wait(|agent| agent == u(9102) || agent == u(9103), Duration::from_millis(500));
        let quiet = {
            let told = told.clone();
            safe_point(&wait, move |stage| told.lock().unwrap().push(stage)).await
        };
        // Both were told that a restart waits (one only took it). Past the cap, both were told it comes; the one that
        // took it answered and finished, the other was stopped in the end.
        assert_eq!(*told.lock().unwrap(), [Waiting::Working(2), Waiting::LastCall(2), Waiting::Closing]);
        assert!(started.elapsed() >= wait.cap + wait.last_call);
        let (answers, why) = until_closed(&mut held_events).await;
        assert_eq!(answers, ["Noted.", "Done.", "It finished."]);
        assert_eq!(why, Some(resident::Why::Stopped));
        assert_eq!(until_closed(&mut deaf_events).await, (Vec::new(), Some(resident::Why::Stopped)));
        drop(quiet);
        assert!(!paused());
        std::fs::remove_dir_all(folder("cap")).unwrap();
    }

    /// The update's browser test calls between two pages: WebRTC never looks through the loopback, so its container
    /// keeps the network (an update to calls failed in it, the pages finding no way to each other).
    #[test]
    fn the_browser_test_keeps_the_network_for_its_call() {
        if bubblewrap().is_none() {
            return;
        }
        let at = FsPath::new("/opt/x/bin");
        let command = browser_test(at, &at.join("chrome"), &at.join("app.test.mjs"), &at.join("polybius"), at).unwrap();
        let args: Vec<_> = command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.iter().any(|a| a == "--share-net"), "{args:?}");
        assert!(args.iter().any(|a| a == "--unshare-all"), "{args:?}");
    }
}

#[cfg(test)]
mod sign_in_tests {
    use super::sign_in_page;
    use crate::deploy::plain;
    use crate::harness::Kind;

    #[test]
    fn each_harness_sign_in_page_is_found_in_what_it_says() {
        assert_eq!(plain("\u{1b}[94mhttps://a.b/c\u{1b}[0m done"), "https://a.b/c done");
        // Codex's device sign-in: OpenAI's page, and the code to enter there (in colours, as it prints them).
        let codex = "Welcome to Codex [v\u{1b}[90m0.174.0\u{1b}[0m]\n1. Open this link in your browser\n   \u{1b}[94mhttps://auth.openai.com/codex/device\u{1b}[0m\n\n2. Enter this one-time code \u{1b}[90m(expires in 15 minutes)\u{1b}[0m\n   \u{1b}[94mABCD-12EFG\u{1b}[0m\n";
        let page = sign_in_page(Kind::Codex, codex).unwrap();
        assert_eq!((page.url.as_str(), page.code.as_deref()), ("https://auth.openai.com/codex/device", Some("ABCD-12EFG")));
        // (Not before the code is said.)
        assert!(sign_in_page(Kind::Codex, &codex[..codex.find("2. Enter").unwrap()]).is_none());
        // Antigravity's: Google's page, a code to paste back.
        let google = "Open this link in a browser to log in with Google:\r\n\r\n  https://accounts.google.com/o/oauth2/auth?client_id=x&prompt=consent\r\n\r\nThen paste the authorization code";
        let page = sign_in_page(Kind::Antigravity, google).unwrap();
        assert_eq!((page.url.as_str(), page.code), ("https://accounts.google.com/o/oauth2/auth?client_id=x&prompt=consent", None));
        // Claude's.
        let claude = "Browser didn't open? Use the url below: https://claude.ai/oauth/authorize?code=true&x=1";
        assert_eq!(sign_in_page(Kind::ClaudeCode, claude).unwrap().url, "https://claude.ai/oauth/authorize?code=true&x=1");
        assert!(sign_in_page(Kind::ClaudeCode, google).is_none());
    }
}
