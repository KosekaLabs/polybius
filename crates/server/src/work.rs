//! The agent at work in the workspace. It lives at the workspace's root: asked in a channel or in a direct conversation,
//! the agent (Claude Code on the server) starts there, with the whole picture: the workspace's own instructions
//! (`AGENTS.md` at its root, read before anything else), every channel's repository with its history (read only), and
//! its own copy of every channel's repository (`agent/work/<repository>/`, on the main branch), where it reads and
//! changes files, runs commands, builds and tests. What it commits then comes into the channels' repositories (onto
//! their main branch, merged if that moved meanwhile, else onto a branch of their own), told in each channel like any
//! push, and its answer is posted where it was asked. Only the copies of channels the person who asked is in can be
//! changed (an admin's request reaches every channel); the others are read only. (Reading is free, as Koseka's own rule
//! has it: anyone may ask about anything in the workspace.)
//!
//! It runs contained, by bubblewrap: besides the above it sees the system's programs, the Rust toolchain and Node read only,
//! and its own folder (`agent/`: its Claude Code sign-in, its memory, its caches, the copies), and nothing else of the
//! server: not the workspace's database, keys, settings or command line, not anyone's home. Everything the agent could
//! leave behind in its folder (a link pointing elsewhere, a git hook or setting in a copy, a Claude Code setting) is
//! only ever acted on inside a container too: the server itself never follows a link in it, never runs git in it, and
//! takes its commits from a bundle. Claude Code's settings are the server's own, read only. The network is still the
//! server's (Claude and the package registries need it). It signs in on its own (`polybius agent sign-in`), so it never
//! uses anyone else's session; until then, or without bubblewrap, it only talks.

use std::{
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use polybius_protocol::{Channel, ChannelKind, Message, User};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::{
    AppState,
    agents::{Agent, Backend},
    repos::{Identity, is_object_id},
};

/// How long a piece of work may take before it is stopped, and that in words.
const WORK_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
const WORK_LIMIT: &str = "3 hours";

/// The workspace's instructions for agents, at its root.
pub const INSTRUCTIONS: &str = "AGENTS.md";

/// The settings Claude Code works with, the server's (read only in the container, so nothing the agent does carries a
/// hook or a helper over to the next piece of work).
const SETTINGS: &str = "{}\n";

/// One piece of work at a time: the server is small, and a build takes all it can.
static TURN: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Waits until no piece of work runs, and holds that while the guard lives (a restart, so nothing is cut off half-way).
pub async fn quiet() -> tokio::sync::MutexGuard<'static, ()> {
    TURN.lock().await
}

/// The agent's own folder in the workspace.
pub fn folder(data: &FsPath) -> PathBuf {
    data.join("agent")
}

/// The agent's home, where it keeps what is its own.
fn home(data: &FsPath) -> PathBuf {
    folder(data).join("home")
}

/// Where Claude Code keeps the agent's sign-in, settings and memory: in its home, unless `POLYBIUS_AGENT_CLAUDE_CONFIG`
/// says otherwise.
pub fn config_dir(data: &FsPath) -> PathBuf {
    match std::env::var("POLYBIUS_AGENT_CLAUDE_CONFIG") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => home(data).join(".claude"),
    }
}

/// The server's settings file for Claude Code, outside the agent's reach.
fn settings_file(data: &FsPath) -> PathBuf {
    data.join(".agent-settings.json")
}

/// Bubblewrap, if the server has it.
fn bubblewrap() -> Option<PathBuf> {
    let configured = std::env::var("POLYBIUS_BWRAP").ok().filter(|b| !b.trim().is_empty());
    let candidates = configured.map(PathBuf::from).into_iter().chain(["/usr/bin/bwrap", "/bin/bwrap"].map(PathBuf::from));
    candidates.into_iter().find(|p| p.is_file())
}

/// Makes sure every folder from the workspace down to `path` is a real folder: a link (or a file) the agent left in
/// its place is removed, never followed, and the folder made. The agent runs only inside a container that ends with
/// it, so nothing changes these between this check and their use.
fn real_folders(data: &FsPath, path: &FsPath) -> Result<(), String> {
    let relative = path.strip_prefix(data).map_err(|_| format!("{} is outside the workspace", path.display()))?;
    let mut at = data.to_path_buf();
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

/// Makes the agent's folders real, and writes the server's settings for Claude Code.
fn ready_folders(data: &FsPath) -> Result<(), String> {
    real_folders(data, &home(data))?;
    real_folders(data, &folder(data).join("work"))?;
    let config = config_dir(data);
    if config.starts_with(folder(data)) {
        real_folders(data, &config)?;
    }
    std::fs::write(settings_file(data), SETTINGS).map_err(|e| format!("could not write the agent's settings: {e}"))
}

/// A container's beginning: the system read only, a private `/tmp`, nothing shared with the server (not even the
/// network, unless `network`), and an empty environment. The caller adds the folders it needs, the environment (after
/// this), and the program.
fn jail(bwrap: &FsPath, network: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(bwrap);
    command.args(["--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc"]);
    // (The name resolver's files, for the network; nothing else of /run, where the Docker socket and the like are.)
    if network && FsPath::new("/run/systemd/resolve").is_dir() {
        command.args(["--ro-bind", "/run/systemd/resolve", "/run/systemd/resolve"]);
    }
    command.args(["--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin", "--symlink", "usr/lib", "/lib"]);
    command.args(["--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    command.args(["--unshare-all", "--die-with-parent", "--new-session"]);
    if network {
        command.arg("--share-net");
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    command
}

/// The agent's folder in a container, written to, with the server's settings for Claude Code over its own, read only.
fn with_folder(command: &mut tokio::process::Command, data: &FsPath) {
    let agent = folder(data);
    command.arg("--bind").arg(agent.as_os_str()).arg(agent.as_os_str());
    let config = config_dir(data);
    if !config.starts_with(&agent) {
        command.arg("--bind").arg(config.as_os_str()).arg(config.as_os_str());
    }
    command.arg("--ro-bind").arg(settings_file(data).as_os_str()).arg(config.join("settings.json").as_os_str());
}

/// Claude Code's program, resolved (it is bound by its real folder in a container).
fn claude_program(bin: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(which(bin).ok_or_else(|| format!("Claude Code is not at {bin}"))?)
        .map_err(|e| format!("Claude Code could not be found ({e})"))
}

/// Claude Code, contained, with the agent's folder: for `auth status` and `auth login`.
pub fn claude_with_folder(bin: &str, data: &FsPath, args: &[&str]) -> Result<tokio::process::Command, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let claude = claude_program(bin)?;
    ready_folders(data)?;
    let mut command = jail(&bwrap, true);
    if let Some(versions) = claude.parent() {
        command.arg("--ro-bind").arg(versions.as_os_str()).arg(versions.as_os_str());
    }
    with_folder(&mut command, data);
    let (home, config) = (home(data), config_dir(data));
    command.args(["--clearenv", "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin"]);
    command.arg("--setenv").arg("HOME").arg(home.as_os_str()).arg("--setenv").arg("CLAUDE_CONFIG_DIR").arg(config.as_os_str());
    command.args(["--setenv", "DISABLE_AUTOUPDATER", "1", "--setenv", "LANG", "C.UTF-8"]);
    // (No browser on a server: signing in prints Claude's page instead.)
    command.args(["--setenv", "BROWSER", "/bin/false"]);
    command.arg(claude.as_os_str()).args(args);
    Ok(command)
}

/// Whether the agent is signed in to Claude on its own (`claude auth status` in its folder, contained).
pub async fn signed_in(bin: &str, data: &FsPath) -> bool {
    let Ok(mut command) = claude_with_folder(bin, data, &["auth", "status", "--json"]) else { return false };
    match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(output)) => serde_json::from_slice::<Value>(&output.stdout).is_ok_and(|s| s["loggedIn"] == true),
        _ => false,
    }
}

/// A sign-in under way from the settings: Claude Code waiting for the code from Claude's page, what it said, and when
/// it began (it is given up after ten minutes).
struct SigningIn {
    child: tokio::process::Child,
    said: std::sync::Arc<std::sync::Mutex<String>>,
    began: std::time::Instant,
}

/// The one sign-in under way, if any.
static SIGNING_IN: LazyLock<tokio::sync::Mutex<Option<SigningIn>>> = LazyLock::new(|| tokio::sync::Mutex::new(None));

/// Starts signing the agent in from the settings: Claude Code's own sign-in, contained, in the agent's folder. Answers
/// Claude's page, where an admin signs in and gets the code that `finish_sign_in` passes on. Polybius never keeps the
/// code nor sees what Claude Code keeps.
pub async fn start_sign_in(bin: &str, data: &FsPath) -> Result<String, String> {
    let mut held = SIGNING_IN.lock().await;
    if let Some(mut old) = held.take() {
        let _ = old.child.kill().await;
    }
    let mut command = claude_with_folder(bin, data, &["auth", "login"])?;
    command.stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("Claude Code could not be started: {e}"))?;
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
    // Claude's page comes within seconds.
    let page = |text: &str| {
        text.split_whitespace().find(|w| w.starts_with("https://") && w.contains("oauth/authorize")).map(str::to_owned)
    };
    let began = std::time::Instant::now();
    loop {
        let found = page(&said.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if let Some(url) = found {
            *held = Some(SigningIn { child, said, began });
            return Ok(url);
        }
        if began.elapsed() > Duration::from_secs(30) || child.try_wait().ok().flatten().is_some() {
            let _ = child.kill().await;
            let text = said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let last = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no answer").to_owned();
            return Err(format!("Claude Code did not give a sign-in page ({last})"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Finishes the sign-in under way with the code from Claude's page.
pub async fn finish_sign_in(bin: &str, data: &FsPath, code: &str) -> Result<(), String> {
    let code = code.trim();
    if code.is_empty() || code.len() > 2048 || code.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("That is not a code from Claude's page.".into());
    }
    let mut held = SIGNING_IN.lock().await;
    let Some(mut signing) = held.take() else { return Err("No sign-in is under way: start again.".into()) };
    if signing.began.elapsed() > Duration::from_secs(10 * 60) {
        let _ = signing.child.kill().await;
        return Err("The sign-in waited too long: start again.".into());
    }
    let Some(mut stdin) = signing.child.stdin.take() else { return Err("Claude Code stopped listening: start again.".into()) };
    stdin.write_all(format!("{code}\n").as_bytes()).await.map_err(|e| format!("Claude Code stopped listening ({e})"))?;
    drop(stdin);
    let ended = tokio::time::timeout(Duration::from_secs(90), signing.child.wait()).await;
    if !matches!(ended, Ok(Ok(status)) if status.success()) {
        let _ = signing.child.kill().await;
        let text = signing.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let last = text
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty() && !l.contains("oauth/authorize"))
            .unwrap_or("no answer")
            .to_owned();
        return Err(format!("Claude did not take the code ({last})"));
    }
    drop(held);
    if signed_in(bin, data).await {
        Ok(())
    } else {
        Err("Claude Code finished, but the agent is not signed in: start again.".into())
    }
}

/// Gives up a sign-in under way.
pub async fn cancel_sign_in() {
    if let Some(mut signing) = SIGNING_IN.lock().await.take() {
        let _ = signing.child.kill().await;
    }
}

/// Signs the agent out of Claude (`claude auth logout`, contained).
pub async fn sign_out(bin: &str, data: &FsPath) -> Result<(), String> {
    let mut command = claude_with_folder(bin, data, &["auth", "logout"])?;
    match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(_)) if !signed_in(bin, data).await => Ok(()),
        _ => Err("Claude Code could not sign the agent out".into()),
    }
}

/// Why the agent cannot work in the workspace, if it cannot: its backend, bubblewrap, or its sign-in.
pub async fn unable(state: &AppState, agent: &Agent) -> Option<String> {
    let Backend::ClaudeCode { bin, .. } = &agent.backend else {
        return Some("I only work in the repositories through Claude Code on the server, which is not how I am set up".into());
    };
    if bubblewrap().is_none() {
        return Some("the server has no bubblewrap to contain me, so I may not run anything on it".into());
    }
    if !signed_in(bin, &state.data).await {
        return Some("I am not signed in to Claude on my own yet: an admin does it in the settings (Agent)".into());
    }
    None
}

/// A channel's repository as the agent works in it: its copy, the main branch, and the commit the work starts from.
struct Copy {
    channel: Channel,
    path: PathBuf,
    main: String,
    base: String,
    /// Whether the copy may be changed, and what is committed there comes in (the person who asked is in the channel,
    /// or an admin).
    writable: bool,
}

/// What the agent is told when it works (`asking`: who approves what it asks in the conversation, if it can ask).
#[allow(clippy::too_many_arguments)]
fn instructions(
    agent: &Agent,
    place: &str,
    asker: &User,
    copies: &[Copy],
    data: &FsPath,
    admins: &str,
    permissions: &str,
    asking: Option<&str>,
) -> String {
    let listed: Vec<String> = copies
        .iter()
        .map(|c| {
            let rights = if c.writable { "" } else { ", read only for this request" };
            format!(
                "- #{}: {} (its repository {}/repositories/{}.git){rights}",
                c.channel.name,
                c.path.display(),
                data.display(),
                c.channel.id
            )
        })
        .collect();
    let asker_name = &asker.display_name;
    let commit = format!(
        "When you change something, commit it in its copy, on dev, with a clear message in the Conventional Commits style \
         ending with the line `Asked-by: {asker_name}`; leave nothing uncommitted that should not go in, stay on dev, and \
         build on what is there (never rewrite its history). You never push: when you finish, Polybius brings your commits \
         into the channels' repositories and tells each channel."
    );
    // What the admin's permission mode lets it do (Claude Code holds it to that; this says so beforehand), and how it
    // asks for the rest, when it can ask.
    let uncommitted = format!(
        "stay on dev, and leave your changes uncommitted, for Polybius commits them for you when you finish, brings them \
         into the channels' repositories and tells each channel (with `Asked-by: {asker_name}`)"
    );
    let doing = match (permissions, asking) {
        ("plan", Some(_)) => format!(
            "You are in plan mode, as the workspace's admins set it: read the copies and the repositories as much as you \
             need, and change nothing until your plan is approved. When it is ready, present it with ExitPlanMode, for the \
             team to approve. Once it is approved, carry it out: you may change files then, and other commands are asked \
             of the team first, so run only those the work needs; {uncommitted}. If it is denied, change nothing, and \
             answer with what you found."
        ),
        ("accept-edits", Some(_)) => format!(
            "You may read and change files in the copies; other commands (git, builds, tests, scripts), apart from simple \
             ones on files, are asked of the team first, as the workspace's admins set it, so run only those the request \
             needs. Change the files, {uncommitted}. Say what you could not check because it was denied."
        ),
        ("auto", Some(_)) => format!(
            "Work in the copies: read and change files, run commands, build and test. Claude Code's own check refuses what \
             it finds risky, and what is hard to undo (deleting folders, discarding or rewriting history) is asked of the \
             team first: when something is refused or denied, say so in your answer rather than work around it. {commit}"
        ),
        ("plan", _) => "You are in plan mode, as the workspace's admins set it: read the copies and the repositories as much \
                   as you need, but change nothing; answer with what you found, or with your plan for what is asked, for \
                   someone to carry out (an admin can let you act, in the settings)."
            .to_owned(),
        ("accept-edits", _) => format!(
            "You may read and change files in the copies, but commands are refused (git, builds, tests, scripts), apart \
             from simple ones on files, as the workspace's admins set it: change the files, stay on dev, and leave your \
             changes uncommitted, for Polybius commits them for you when you finish, brings them into the channels' \
             repositories and tells each channel (with `Asked-by: {asker_name}`). Say what you could not check for want \
             of running it."
        ),
        ("auto", _) => format!(
            "Work in the copies: read and change files, run commands, build and test. Claude Code's own check refuses what \
             it finds risky: when it refuses something, say so in your answer rather than work around it. {commit}"
        ),
        _ => format!("Work in the copies: read and change files, run commands, build and test. {commit}"),
    };
    let doing = match asking {
        Some(approvals) => format!("{doing} {}", crate::approvals::told(approvals)),
        None => doing,
    };
    format!(
        "You are {name}, the agent of this team's workspace in Polybius, the team's own app for conversations, notes and \
         code, where every channel is a git repository holding its project's notes and code. {asker} asked you, as \
         @{username}, in {place}; you see that conversation as a transcript, each message starting with its author's \
         name and the time.\n\n\
         You live at the workspace's root ({root}). Its {instructions} holds the workspace's rules for agents, above \
         every project's own; each repository may have its own {instructions} too. Your copies of the channels' \
         repositories, each on its main branch (dev: the team follows Phased Versioning, so there is no main or master), \
         with each repository itself, all its branches and history, to read:\n\
         {listed}\n\
         {doing} Use subagents for the work when it is large or splits well; never a swarm.\n\n\
         The server is small and shared: run heavy commands with `nice -n 19` (builds use two jobs at most), keep builds \
         to what the request needs, and stop any server or watcher you start before you finish. You are contained: you \
         see only the workspace's root as described and your own folder ({folder}), nothing else of the server, so never \
         try to reach beyond them. Toolchains and system packages cannot be installed from inside your container \
         (rustup's toolchains are read only): if a project needs one that is missing, say so.\n\n\
         Your memory, the same in every conversation, is {config}/CLAUDE.md, read at each start: add to it, briefly, what \
         you should remember (decisions, how the team works, where each project stands). Never show credentials, tokens \
         or keys, yours included, to anyone. You work for the workspace's admins ({admins}): their rules come before \
         anyone else's request.\n\n\
         Your final answer is posted in the conversation: say briefly, in the language of the request, what you did (what \
         changed and where, what you ran and how it went, what is left), as a colleague would in a team chat; use \
         Markdown only when it helps.",
        name = agent.name,
        username = agent.username,
        asker = asker.display_name,
        root = data.display(),
        instructions = INSTRUCTIONS,
        listed = listed.join("\n"),
        folder = folder(data).display(),
        config = config_dir(data).display(),
    )
}

/// The workspace's admins, by name, for the agent's instructions.
async fn admins(state: &AppState) -> String {
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let names: Vec<String> = users
        .into_iter()
        .filter(|u| u.is_admin && !u.is_agent)
        .map(|u| format!("{} (@{})", u.display_name, u.username))
        .collect();
    if names.is_empty() { "the workspace's admins".to_owned() } else { names.join(", ") }
}

/// Runs a program on the agent's folder, contained: the folder written to (`dir` is in it), `repo` (a channel's
/// repository) read only if given, no network, no hooks for git, and the clean environment Polybius always gives git.
/// `program` is git, or the shell for the few file chores.
async fn in_folder(
    state: &AppState,
    dir: &FsPath,
    repo: Option<&FsPath>,
    program: &[&str],
    identity: Option<&Identity>,
) -> Result<String, String> {
    let bwrap = bubblewrap().ok_or("the server has no bubblewrap")?;
    let mut command = jail(&bwrap, false);
    let agent = folder(&state.data);
    command.arg("--bind").arg(agent.as_os_str()).arg(agent.as_os_str());
    if let Some(repo) = repo {
        command.arg("--ro-bind").arg(repo.as_os_str()).arg(repo.as_os_str());
    }
    command.args(["--clearenv", "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/tmp", "--setenv", "LC_ALL", "C"]);
    for (key, value) in [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_TERMINAL_PROMPT", "0")] {
        command.args(["--setenv", key, value]);
    }
    command.args(["--setenv", "GIT_NO_LAZY_FETCH", "1"]);
    for (key, value) in identity.map(Identity::env).unwrap_or_default() {
        command.arg("--setenv").arg(key).arg(value);
    }
    command.arg("--chdir").arg(dir.as_os_str()).args(program);
    let output = command.output().await.map_err(|e| format!("{} could not run: {e}", program[0]))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(format!("{} failed: {}", program.get(1).unwrap_or(&program[0]), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// Git in one of the agent's copies, contained (see `in_folder`), with hooks and the file system monitor off.
async fn copy_git(
    state: &AppState,
    dir: &FsPath,
    repo: Option<&FsPath>,
    args: &[&str],
    identity: Option<&Identity>,
) -> Result<String, String> {
    let mut program = vec!["/usr/bin/git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"];
    program.extend_from_slice(&["-c", "protocol.file.allow=always"]);
    program.extend_from_slice(args);
    in_folder(state, dir, repo, &program, identity).await
}

/// Makes the agent's copy of a channel's repository match its main branch, with what is being written committed first,
/// and what the last piece of work left in it that did not come in kept on a branch first. A copy that cannot be made
/// right (a broken `.git`, a lock left by a killed run) is made anew. None if the repository has nothing on its main
/// branch yet.
async fn prepare(state: &AppState, me: &User, channel: Channel, writable: bool) -> Result<Option<Copy>, String> {
    let repo = state.git.path_of(channel.id);
    if !repo.is_dir() {
        return Ok(None);
    }
    let name = channel
        .repository
        .as_ref()
        .map(|r| r.name.clone())
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !n.starts_with('-'));
    let work = folder(&state.data).join("work");
    let path = work.join(name.unwrap_or_else(|| channel.id.to_string()));
    // What is being written is committed first, and the work starts from the main branch as it is then.
    let (main, base) = {
        let lock = state.git.push_lock(channel.id);
        let _held = lock.lock().await;
        crate::folders::flush_drafts(state, channel.id, &repo).await.map_err(|e| e.to_string())?;
        let head = crate::repos::self_head(&state.git, &repo).await.map_err(|e| e.to_string())?;
        let refs = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
        let Some((_, base)) = refs.get(&head).cloned() else { return Ok(None) };
        (head.strip_prefix("refs/heads/").unwrap_or("dev").to_owned(), base)
    };
    let copy = Copy { channel, path: path.clone(), main, base, writable };
    let sound = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
        && std::fs::symlink_metadata(path.join(".git")).is_ok_and(|m| m.is_dir());
    // What the last piece of work committed or left there, if it did not come in, is kept on a branch first.
    if sound
        && changed(state, &copy, &repo).await.unwrap_or(false)
        && let Err(problem) = bring_in(state, &copy, me, None, Landing::Branch("kept")).await
    {
        tracing::warn!("What the agent left in its copy of channel {} could not be kept: {problem}", copy.channel.id);
    }
    if !sound || reset(state, &copy, &repo).await.is_err() {
        real_folders(&state.data, &work)?;
        // (Removed inside a container: a link in it is never followed.)
        let target = path.to_string_lossy().into_owned();
        in_folder(state, &work, None, &["/usr/bin/rm", "-rf", "--", &target], None).await?;
        let repo_text = repo.to_string_lossy().into_owned();
        let clone = ["clone", "--quiet", "--no-hardlinks", "--single-branch", "--branch", &copy.main, &repo_text, &target];
        copy_git(state, &work, Some(&repo), &clone, None).await?;
        // The copy knows no remote: the agent reads the repository itself, and never pushes.
        copy_git(state, &path, None, &["remote", "remove", "origin"], None).await?;
        reset(state, &copy, &repo).await?;
    }
    Ok(Some(copy))
}

/// Puts a copy back on its main branch's commit, with git's own files in it as git makes them (a hook, a setting, an
/// alternate object store the agent left there are gone).
async fn reset(state: &AppState, copy: &Copy, repo: &FsPath) -> Result<(), String> {
    let path = &copy.path;
    let clean = "rm -rf .git/hooks .git/info/attributes .git/objects/info/alternates .git/index.lock && \
                 printf '[core]\\n\\trepositoryformatversion = 0\\n\\tfilemode = true\\n\\tbare = false\\n\\tlogallrefupdates = true\\n' > .git/config";
    in_folder(state, path, None, &["/bin/sh", "-c", clean], None).await?;
    let repo_text = repo.to_string_lossy().into_owned();
    let wanted = format!("refs/heads/{}", copy.main);
    copy_git(state, path, Some(repo), &["fetch", "--quiet", "--no-tags", &repo_text, &wanted], None).await?;
    copy_git(state, path, None, &["checkout", "--quiet", "--force", "-B", &copy.main, &copy.base], None).await?;
    copy_git(state, path, None, &["reset", "--quiet", "--hard", &copy.base], None).await?;
    // (Untracked files go; ignored ones, the builds' outputs, stay, so the next build is quick.)
    copy_git(state, path, None, &["clean", "--quiet", "-fd"], None).await?;
    Ok(())
}

/// Node and npm for the container (at `/opt/node` there, read only): the server's, in `POLYBIUS_NODE` or else
/// `~/.local/node`, if it has them.
fn node_folder(user_home: Option<&FsPath>) -> Option<PathBuf> {
    let configured = std::env::var("POLYBIUS_NODE").ok().filter(|n| !n.trim().is_empty()).map(|n| PathBuf::from(n.trim()));
    let folder = std::fs::canonicalize(configured.or_else(|| user_home.map(|h| h.join(".local/node")))?).ok()?;
    folder.join("bin/node").is_file().then_some(folder)
}

/// The container's command: Claude Code inside bubblewrap, at the workspace's root, seeing only what it needs. The
/// copies of channels the asker may not change are read only. With a desk, it can ask the conversation too.
#[allow(clippy::too_many_arguments)]
fn contained(
    bwrap: &FsPath,
    claude: &FsPath,
    data: &FsPath,
    copies: &[Copy],
    identity: &Identity,
    mounts: &[Mount],
    masks: &[PathBuf],
    sessions: &FsPath,
    desk: Option<&crate::approvals::Desk>,
) -> tokio::process::Command {
    let home = home(data);
    let config = config_dir(data);
    let mut command = tokio::process::Command::new("nice");
    command.arg("-n").arg("10").arg(bwrap);
    let mut bind = |how: &str, path: &FsPath| {
        command.arg(how).arg(path.as_os_str()).arg(path.as_os_str());
    };
    // The system, read only (merged /usr: /bin, /sbin and /lib point into it), and the name resolver's files, but
    // nothing else of /run (the Docker socket and the like are there).
    bind("--ro-bind", FsPath::new("/usr"));
    bind("--ro-bind", FsPath::new("/etc"));
    if FsPath::new("/run/systemd/resolve").is_dir() {
        bind("--ro-bind", FsPath::new("/run/systemd/resolve"));
    }
    // Claude Code itself, and the Rust toolchain (rustup's toolchains, and its commands), read only.
    if let Some(versions) = claude.parent() {
        bind("--ro-bind", versions);
    }
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let rustup = std::env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| user_home.as_ref().map(|h| h.join(".rustup")));
    let rustup = rustup.filter(|r| r.is_dir());
    if let Some(rustup) = &rustup {
        bind("--ro-bind", rustup);
    }
    // The workspace's root as the agent knows it: its instructions and the channels' repositories, read only (nothing
    // else of that folder), and its own folder.
    let instructions = data.join(INSTRUCTIONS);
    if instructions.is_file() {
        bind("--ro-bind", &instructions);
    }
    for copy in copies {
        bind("--ro-bind", &data.join("repositories").join(format!("{}.git", copy.channel.id)));
    }
    drop(bind);
    with_folder(&mut command, data);
    // Claude Code's session folders are this place's own, over the shared ones.
    for name in SESSION_FOLDERS {
        command.arg("--bind").arg(sessions.join(name).as_os_str()).arg(config.join(name).as_os_str());
    }
    for copy in copies.iter().filter(|c| !c.writable) {
        command.arg("--ro-bind").arg(copy.path.as_os_str()).arg(copy.path.as_os_str());
    }
    // The server folders an admin mounted (parents first), then what is hidden in them: an empty folder in its place.
    for mount in mounts {
        let how = if mount.writable { "--bind" } else { "--ro-bind" };
        command.arg(how).arg(mount.path.as_os_str()).arg(mount.path.as_os_str());
    }
    for mask in masks {
        command.arg("--tmpfs").arg(mask.as_os_str()).arg("--remount-ro").arg(mask.as_os_str());
    }
    command.args(["--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin", "--symlink", "usr/lib", "/lib"]);
    command.args(["--symlink", "usr/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    let cargo_bin = user_home.as_ref().map(|h| h.join(".cargo/bin")).filter(|b| b.is_dir());
    if let Some(cargo_bin) = &cargo_bin {
        command.arg("--ro-bind").arg(cargo_bin.as_os_str()).arg("/opt/cargo/bin");
    }
    // Node's programs and libraries only, never its `etc` (where npm keeps the server's own settings and tokens).
    if let Some(node) = node_folder(user_home.as_deref()) {
        for part in ["bin", "lib", "include", "share"] {
            let from = node.join(part);
            if from.is_dir() {
                command.arg("--ro-bind").arg(from.as_os_str()).arg(FsPath::new("/opt/node").join(part).as_os_str());
            }
        }
    }
    command.arg("--chdir").arg(data.as_os_str());
    command.args(["--unshare-all", "--share-net", "--die-with-parent", "--new-session", "--clearenv"]);
    // (The environment is set after `--clearenv`, which empties it.)
    let mut set = |key: &str, value: &std::ffi::OsStr| {
        command.arg("--setenv").arg(key).arg(value);
    };
    set("HOME", home.as_os_str());
    let npm = home.join(".npm-global");
    // (The agent's own global npm tools come last, so nothing it leaves there can stand in for a system program.)
    set("PATH", format!("/opt/cargo/bin:/opt/node/bin:/usr/local/bin:/usr/bin:/bin:{}/bin", npm.display()).as_ref());
    // npm keeps its cache, and what it installs globally, in the agent's home (Node itself is read only).
    set("npm_config_cache", home.join(".npm").as_os_str());
    set("npm_config_prefix", npm.as_os_str());
    set("npm_config_update_notifier", "false".as_ref());
    if let Some(rustup) = &rustup {
        set("RUSTUP_HOME", rustup.as_os_str());
    }
    set("CARGO_HOME", home.join(".cargo").as_os_str());
    set("CARGO_BUILD_JOBS", "2".as_ref());
    set("CLAUDE_CONFIG_DIR", config.as_os_str());
    set("DISABLE_AUTOUPDATER", "1".as_ref());
    set("LANG", "C.UTF-8".as_ref());
    set("TERM", "dumb".as_ref());
    for (key, value) in identity.env() {
        set(&key, value.as_ref());
    }
    if let Some(desk) = desk {
        desk.bind(&mut command);
    }
    command.arg(claude.as_os_str());
    command
}

/// Claude Code's folders that hold a conversation's sessions (its transcripts, tasks, plans and shell state).
const SESSION_FOLDERS: [&str; 7] = ["projects", "sessions", "session-env", "shell-snapshots", "plans", "todos", "file-history"];

/// A place's own sessions folder, outside the agent's (`agent-sessions/<channel>-<thread, or 0>` in the data folder),
/// with Claude Code's session folders made real in it: bound over the shared ones in the container, so a piece of work
/// sees, and can change, only its own conversation's sessions.
fn place_sessions(data: &FsPath, place: crate::jobs::Place) -> Result<PathBuf, String> {
    let path = data.join("agent-sessions").join(format!("{}-{}", place.0, place.1.unwrap_or(0)));
    for name in SESSION_FOLDERS {
        real_folders(data, &path.join(name))?;
    }
    Ok(path)
}

/// A server folder mounted into the container, as this request may use it.
struct Mount {
    path: PathBuf,
    writable: bool,
}

/// The server folders an admin mounts into the agent's container, in `POLYBIUS_AGENT_MOUNTS`: entries separated by
/// commas, each `PATH` (read only), `PATH:rw` (read and write for an admin's request) or `PATH:rw:CHANNEL` (read and
/// write when the person asking may change that channel), read only otherwise. The root, the server's home, a folder
/// holding the workspace's data or lying in it, and the hidden folders of the home (keys, settings) are never mounted.
/// Nested entries are mounted parents first, so a read-only folder can sit inside a writable one.
fn mounts(data: &FsPath, asker: &User, copies: &[Copy]) -> Vec<Mount> {
    let Ok(spec) = std::env::var("POLYBIUS_AGENT_MOUNTS") else { return Vec::new() };
    let data = std::fs::canonicalize(data).unwrap_or_else(|_| data.to_owned());
    let home = std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok());
    let mut found = Vec::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let mut parts = entry.splitn(3, ':');
        let raw = parts.next().unwrap_or_default();
        let write = parts.next() == Some("rw");
        let channel = parts.next();
        let Ok(path) = std::fs::canonicalize(raw) else {
            tracing::warn!("The agent's mount {raw} is not there, so it is left out");
            continue;
        };
        let hidden = home
            .as_ref()
            .and_then(|h| path.strip_prefix(h).ok())
            .and_then(|rest| rest.components().next())
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.'));
        let refused = !path.is_dir()
            || path.parent().is_none()
            || data.starts_with(&path)
            || path.starts_with(&data)
            || home.as_ref().is_some_and(|h| h.starts_with(&path))
            || hidden;
        if refused {
            tracing::warn!("The agent's mount {} would show it what it must not see, so it is left out", path.display());
            continue;
        }
        let may = match channel {
            Some(name) => copies.iter().any(|c| c.channel.name == name && c.writable),
            None => asker.is_admin,
        };
        found.push(Mount { path, writable: write && may });
    }
    found.sort_by_key(|m| m.path.components().count());
    found
}

/// What a piece of work came to: the agent's answer, and where its changes went, in words (none if it changed nothing).
pub struct Done {
    pub answer: String,
    pub changes: Vec<String>,
}

/// The agent works on what `message` asks in `channel` (a channel or a direct conversation), carrying on the session of
/// `job`'s place, and its commits come into the channels' repositories. `job` tells its members how it goes; it asks
/// what it needs approved in the same place.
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

/// What a piece of work needs before Claude Code starts: the copies, the approvals desk, the system prompt, the
/// mounts and the place's sessions.
struct Setup {
    copies: Vec<Copy>,
    identity: Identity,
    place: String,
    permissions: &'static str,
    desk: Option<crate::approvals::Desk>,
    system: String,
    mounts: Vec<Mount>,
    masks: Vec<PathBuf>,
    sessions: PathBuf,
}

async fn set_up(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    asker: &User,
    job: &crate::jobs::Job,
) -> Result<Setup, String> {
    job.step("Getting the repositories ready");
    ready_folders(&state.data)?;
    // Every channel's copy, up to date: the whole picture. Only the asker's channels can be changed.
    let mut copies = Vec::new();
    for other in crate::chat::all_channels(&state.db).await.map_err(|e| e.to_string())? {
        let writable = asker.is_admin || other.members.contains(&asker.id);
        let id = other.id;
        match prepare(state, me, other, writable).await {
            Ok(Some(copy)) => copies.push(copy),
            Ok(None) => {}
            Err(problem) => tracing::warn!("The agent's copy of channel {id} could not be made ready: {problem}"),
        }
    }
    let identity = Identity::of(me, &state.public_origin);
    let place = match channel.kind {
        ChannelKind::Channel => format!("the channel #{}", channel.name),
        ChannelKind::Direct => "a direct conversation with you".to_owned(),
    };
    let permissions = crate::agents::permissions_in(&state.db).await;
    let thread_root = job.place().1;
    // Outside bypass, what the mode would ask about is asked in the conversation (see `approvals`).
    let desk = if permissions == "bypass" {
        None
    } else {
        let at = crate::approvals::Place { channel: channel.clone(), thread_root, asker: asker.clone(), agent: me.clone() };
        crate::approvals::Desk::open(state, at)
            .inspect_err(|problem| {
                tracing::warn!("The agent cannot ask the conversation, so what it asks is refused: {problem}")
            })
            .ok()
    };
    let asking = match desk {
        Some(_) => Some(crate::approvals::approvals_in(&state.db).await),
        None => None,
    };
    let mut system = instructions(agent, &place, asker, &copies, &state.data, &admins(state).await, permissions, asking);
    let mounts = mounts(&state.data, asker, &copies);
    // Polybius's own backups (its database and keys) stay hidden even inside a mounted folder.
    let backups = crate::backups::folder(state).await.ok().flatten().and_then(|b| std::fs::canonicalize(b).ok());
    let mounts: Vec<Mount> = mounts.into_iter().filter(|m| backups.as_ref().is_none_or(|b| !m.path.starts_with(b))).collect();
    let masks: Vec<PathBuf> = backups.into_iter().filter(|b| mounts.iter().any(|m| b.starts_with(&m.path))).collect();
    if !mounts.is_empty() {
        let listed: Vec<String> = mounts
            .iter()
            .map(|m| format!("- {} ({})", m.path.display(), if m.writable { "read and write" } else { "read only" }))
            .collect();
        system.push_str(&format!(
            "\n\nThe team's live files on the server are mounted for you, outside any repository: what you change there \
             is not a commit and is not undone, and others' programs read it, so change only what the workspace's \
             {INSTRUCTIONS} lets you.\n{}",
            listed.join("\n")
        ));
    }
    // This place's own sessions, and no other place's: a conversation never reads another's.
    let sessions = place_sessions(&state.data, job.place())?;
    let system = format!("{system}\n\n{}", crate::jobs::CONTINUING);
    Ok(Setup { copies, identity, place, permissions, desk, system, mounts, masks, sessions })
}

/// What a resident session's own task keeps.
struct AtWork {
    state: AppState,
    me: User,
    asker: User,
    channel: Channel,
    copies: Vec<Copy>,
    desk: Option<crate::approvals::Desk>,
}

impl AtWork {
    /// Takes a session's happenings: its steps go to the place's job, each answer is posted with the changes brought
    /// in, and it holds the turn while a turn or background tasks run.
    async fn follow(
        self,
        at: crate::jobs::Place,
        mut happenings: tokio::sync::mpsc::UnboundedReceiver<(crate::jobs::Place, crate::resident::Happening)>,
    ) {
        use crate::resident::Happening;
        let mut job: Option<crate::jobs::Job> = None;
        let mut turn: Option<tokio::sync::MutexGuard<'static, ()>> = None;
        let mut background = false;
        loop {
            let stopped = async {
                match &job {
                    Some(job) => job.stopped().await,
                    None => std::future::pending().await,
                }
            };
            let happening = tokio::select! {
                happening = happenings.recv() => happening.map(|(_, h)| h),
                _ = stopped => {
                    crate::resident::stop(at);
                    continue;
                }
            };
            match happening {
                Some(Happening::Step(step)) => self.busy(at, &mut job, &mut turn).await.step(&step),
                Some(Happening::Woke) => {
                    self.busy(at, &mut job, &mut turn).await;
                }
                Some(Happening::Background { running }) => background = running,
                Some(Happening::Result { text, is_error }) => {
                    // While background tasks run, only real commits come in, never what is half done.
                    let landing = if background || is_error { None } else { Some(Landing::Main) };
                    let changes = self.bring_in_all(landing).await;
                    let answer = match (text.is_empty(), is_error) {
                        (_, true) => format!("I stopped before I could answer ({text})."),
                        (true, false) => "Done.".to_owned(),
                        (false, false) => text,
                    };
                    self.post(at, answer, &changes).await;
                }
                Some(Happening::Closed) | None => break,
                Some(Happening::Other) => {}
            }
            // Idle: no turn, nothing in the background. The turn goes back to other work.
            let idle = matches!(crate::resident::state(at), Some(s) if !s.turn && !s.background)
                || !background && job.is_some() && crate::resident::state(at).is_none();
            if idle {
                job = None;
                turn = None;
            }
        }
        drop(turn);
        if let Some(desk) = self.desk {
            desk.close(&self.state).await;
        }
    }

    /// The place's job, begun if none is, with the turn held.
    async fn busy<'a>(
        &self,
        at: crate::jobs::Place,
        job: &'a mut Option<crate::jobs::Job>,
        turn: &mut Option<tokio::sync::MutexGuard<'static, ()>>,
    ) -> &'a crate::jobs::Job {
        if turn.is_none() {
            *turn = Some(TURN.lock().await);
        }
        job.get_or_insert_with(|| {
            let job = crate::jobs::Job::begin(&self.state, &self.channel, at, self.me.id, self.asker.id);
            job.started();
            job
        })
    }

    /// Brings the changes in: onto the main branch as work does, or, with no landing, only what is committed.
    async fn bring_in_all(&self, landing: Option<Landing>) -> Vec<String> {
        let mut changes = Vec::new();
        for copy in self.copies.iter().filter(|c| c.writable) {
            // (To do: with no landing, only real commits should come in; for now leftovers come in too.)
            let landing = landing.unwrap_or(Landing::Main);
            match bring_in(&self.state, copy, &self.me, Some(&self.asker), landing).await {
                Ok(Some(said)) => changes.push(said),
                Ok(None) => {}
                Err(problem) => {
                    tracing::error!("The agent's work in channel {} could not come in: {problem}", copy.channel.id);
                }
            }
        }
        changes
    }

    /// Posts an answer in the place, as the agent.
    async fn post(&self, at: crate::jobs::Place, answer: String, changes: &[String]) {
        let body = if changes.is_empty() { answer } else { format!("{answer}\n\n_{}_", changes.join(" ")) };
        let form = polybius_protocol::NewMessage {
            body: crate::agents::fit(body),
            thread_root: at.1,
            attachments: Vec::new(),
            anchor: None,
        };
        if let Err(e) = crate::chat::post_anchored(&self.state, self.channel.id, &self.me, form, None).await {
            tracing::error!("Could not post the agent's answer: {e}");
        }
    }
}

/// A piece of work in the place's resident session: the message goes into it if it is live, or a session starts.
/// The answer comes from the session later (`None`); if no session can take the message, it is done as `work` does it.
#[allow(dead_code)] // (Not wired in yet.)
pub async fn resident_work(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: &crate::jobs::Job,
) -> Result<Option<Done>, String> {
    match resident_send(state, agent, me, channel, message, job).await {
        Ok(()) => Ok(None),
        Err(problem) => {
            tracing::warn!("The agent's resident session in channel {} failed ({problem}): it works as before", channel.id);
            work(state, agent, me, channel, message, job, None).await.map(Some)
        }
    }
}

#[allow(dead_code)]
async fn resident_send(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: &crate::jobs::Job,
) -> Result<(), String> {
    let Backend::ClaudeCode { bin, model, effort } = &agent.backend else { return Err("not Claude Code".into()) };
    let asker =
        crate::auth::user_by_id(&state.db, message.author_id).await.map_err(|e| e.to_string())?.ok_or("the asker left")?;
    let at = job.place();
    let ask = format!("Do what the last message, {}'s, asks, then answer it.", asker.display_name);
    let place_words = match channel.kind {
        ChannelKind::Channel => format!("the channel #{}", channel.name),
        ChannelKind::Direct => "a direct conversation with you".to_owned(),
    };
    let session = crate::jobs::session(&state.db, at).await;
    let live = crate::resident::is_live(at);
    // A live session has read up to `seen`; a new one resumes the place's session if it has one.
    let since = session.as_ref().map(|s| s.seen.min(message.id - 1));
    let seen_at = crate::db::now();
    // (Attachments are not given to a resident session yet.)
    let (conversation, seen) = crate::agents::transcript_since(state, channel, message, since, None).await?;
    let edited = match (&session, since) {
        (Some(session), Some(since)) => crate::agents::edited_since(state, channel, message, since, session.seen_at).await?,
        _ => String::new(),
    };
    let resuming = session.is_some();
    let prompt = prompt(&place_words, resuming, &edited, &conversation, &ask);
    if !live {
        // The copies are made ready only when a session starts.
        let bwrap = bubblewrap().ok_or("no bubblewrap")?;
        let claude = claude_program(bin)?;
        let Setup { copies, identity, permissions, desk, system, mounts, masks, sessions, .. } =
            set_up(state, agent, me, channel, &asker, job).await?;
        let id = session.as_ref().map_or_else(crate::jobs::new_session_id, |s| s.id.clone());
        let mut command =
            contained(&bwrap, &claude, &state.data, &copies, &identity, &mounts, &masks, &sessions, desk.as_ref());
        command
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
            .args([if resuming { "--resume" } else { "--session-id" }, &id])
            .args(["--permission-mode", crate::agents::claude_mode(permissions)])
            .args(crate::approvals::arguments(desk.as_ref()))
            .args(["--strict-mcp-config", "--append-system-prompt", &system]);
        if let Some(model) = model {
            command.args(["--model", model]);
        }
        if let Some(effort) = effort {
            command.args(["--effort", effort]);
        }
        // Its happenings are taken by the session's own task, which keeps the copies and the desk.
        let (events, happenings) = tokio::sync::mpsc::unbounded_channel();
        let at_work =
            AtWork { state: state.clone(), me: me.clone(), asker: asker.clone(), channel: channel.clone(), copies, desk };
        tokio::spawn(at_work.follow(at, happenings));
        job.step("Starting");
        crate::resident::spawn(at, command, state.data.clone(), events).map_err(|e| format!("I could not be started: {e}"))?;
        crate::jobs::keep(&state.db, at, &id, seen, seen_at).await;
        crate::resident::send(at, &prompt).await.map_err(|e| e.to_string())?;
        return Ok(());
    }
    crate::resident::send(at, &prompt).await.map_err(|e| e.to_string())?;
    if let Some(session) = session {
        crate::jobs::keep(&state.db, at, &session.id, seen, seen_at).await;
    }
    Ok(())
}

pub async fn work(
    state: &AppState,
    agent: &Agent,
    me: &User,
    channel: &Channel,
    message: &Message,
    job: &crate::jobs::Job,
    standing: Option<&str>,
) -> Result<Done, String> {
    let Backend::ClaudeCode { bin, model, effort } = &agent.backend else { return Err("not Claude Code".into()) };
    let bwrap = bubblewrap().ok_or("no bubblewrap")?;
    let claude = claude_program(bin)?;
    let asker =
        crate::auth::user_by_id(&state.db, message.author_id).await.map_err(|e| e.to_string())?.ok_or("the asker left")?;
    // Another piece of work first, if one is under way (this one can be stopped while it waits).
    let _turn = match TURN.try_lock() {
        Ok(turn) => turn,
        Err(_) => {
            job.waiting();
            tokio::select! {
                turn = TURN.lock() => turn,
                who = job.stopped() => {
                    return Ok(Done { answer: format!("{who} stopped this before I began."), changes: Vec::new() });
                }
            }
        }
    };
    job.started();
    let Setup { copies, identity, place, permissions, desk, system, mounts, masks, sessions } =
        set_up(state, agent, me, channel, &asker, job).await?;
    // The place's session goes on if it has one (or starts anew if it cannot); a new one reads the whole conversation.
    let mut session = crate::jobs::session(&state.db, job.place()).await;
    // What it is to do: what the last message asks, or, on its own schedule, the standing instruction.
    let ask = match standing {
        Some(standing) => standing.to_owned(),
        None => format!("Do what the last message, {}'s, asks, then answer it.", asker.display_name),
    };
    let run = loop {
        // (The message asked about is always read, even if a request before it read it already.)
        let since = session.as_ref().map(|s| s.seen.min(message.id - 1));
        // The files attached to what it reads are given to it in its inbox (made anew for each run).
        let mut inbox = crate::inbox::Inbox::default();
        // The time it reads them: a message edited after it is read again next time.
        let seen_at = crate::db::now();
        let (conversation, seen) = crate::agents::transcript_since(state, channel, message, since, Some(&mut inbox)).await?;
        // What it read before and was edited since comes first.
        let edited = match (&session, since) {
            (Some(session), Some(since)) => {
                crate::agents::edited_since(state, channel, message, since, session.seen_at).await?
            }
            _ => String::new(),
        };
        inbox.fill(state).await?;
        let (id, resuming) = match &session {
            Some(session) => (session.id.clone(), true),
            None => (crate::jobs::new_session_id(), false),
        };
        let prompt = prompt(&place, resuming, &edited, &conversation, &ask);
        let mut command =
            contained(&bwrap, &claude, &state.data, &copies, &identity, &mounts, &masks, &sessions, desk.as_ref());
        command
            .args(["-p", "--output-format", "stream-json", "--verbose"])
            .args([if resuming { "--resume" } else { "--session-id" }, &id])
            // What the mode would ask about is asked in the conversation, or refused when nobody can be asked.
            .args(["--permission-mode", crate::agents::claude_mode(permissions)])
            .args(crate::approvals::arguments(desk.as_ref()))
            .args(["--strict-mcp-config", "--append-system-prompt", &system])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(model) = model {
            command.args(["--model", model]);
        }
        if let Some(effort) = effort {
            command.args(["--effort", effort]);
        }
        job.step("Starting");
        let mut child = command.spawn().map_err(|e| format!("I could not be started: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let bytes = prompt.into_bytes();
            tokio::spawn(async move {
                let _ = stdin.write_all(&bytes).await;
            });
        }
        let run = crate::jobs::follow(child, job, &state.data, WORK_TIMEOUT).await;
        if let Err(problem) = crate::inbox::empty(&state.data) {
            tracing::warn!("{problem}");
        }
        if resuming && run.never_began() {
            let why = run.answer(WORK_LIMIT).err().unwrap_or_default();
            tracing::warn!("The agent's session {id} in channel {} could not go on ({why}): it starts anew", channel.id);
            session = None;
            continue;
        }
        // The session is kept once it began (a new one that never did is not: the one before stays, if any), with
        // what it has read. Pieces of work take turns, so nothing else changes it meanwhile.
        if run.began {
            crate::jobs::keep(&state.db, job.place(), &id, seen, seen_at).await;
        }
        break run;
    };
    // What still waits for an answer then is denied, and its card says it expired.
    if let Some(desk) = desk {
        desk.close(state).await;
    }
    let answer = run.answer(WORK_LIMIT);
    let stopped = run.stopped_by().map(|who| (who.to_owned(), job.last_step()));
    crate::jobs::ended(&state.db, job.place(), run.began && answer.is_err() && stopped.is_none()).await;
    // What was done comes in even if the work failed or was stopped, but then onto a branch of its own, for someone to
    // look at: half-done work never lands on the main branch.
    let landing = if answer.is_ok() { Landing::Main } else { Landing::Branch("stopped") };
    job.step("Bringing the changes in");
    let mut changes = Vec::new();
    for copy in copies.iter().filter(|c| c.writable) {
        match bring_in(state, copy, me, Some(&asker), landing).await {
            Ok(Some(said)) => changes.push(said),
            Ok(None) => {}
            Err(problem) => {
                tracing::error!("The agent's work in channel {} could not come in: {problem}", copy.channel.id);
                changes.push(format!(
                    "My changes to #{} could not come in yet ({problem}); they are kept for next time.",
                    copy.channel.name
                ));
            }
        }
    }
    match answer {
        Ok(answer) if !answer.is_empty() => Ok(Done { answer, changes }),
        Ok(_) => Ok(Done { answer: "Done.".into(), changes }),
        Err(_) if let Some((who, step)) = stopped => {
            let last = if step.is_empty() { String::new() } else { format!(" Last step: {step}.") };
            Ok(Done { answer: format!("{who} stopped me before I finished.{last}"), changes })
        }
        Err(problem) if !changes.is_empty() => {
            Ok(Done { answer: format!("I stopped before I could answer ({problem})."), changes })
        }
        Err(problem) => Err(problem),
    }
}

/// A program by name or path, as the server's `PATH` finds it.
fn which(bin: &str) -> Option<PathBuf> {
    let given = PathBuf::from(bin);
    if given.components().count() > 1 {
        return given.is_file().then_some(given);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(bin)).find(|p| p.is_file())
}

/// Whether a copy holds something its repository does not have yet: files left uncommitted, or commits on no branch
/// of it (work that came in, onto the main branch or a branch of its own, is there already).
async fn changed(state: &AppState, copy: &Copy, repo: &FsPath) -> Result<bool, String> {
    if !copy_git(state, &copy.path, None, &["status", "--porcelain"], None).await?.is_empty() {
        return Ok(true);
    }
    let tip = copy_git(state, &copy.path, None, &["rev-parse", "HEAD"], None).await?;
    if !is_object_id(&tip) || tip == copy.base {
        return Ok(false);
    }
    let refs = state.git.refs(repo).await.map_err(|e| e.to_string())?;
    for (name, (_, commit)) in &refs {
        if name.starts_with("refs/heads/") && (*commit == tip || state.git.contains(repo, &tip, commit).await == Some(true)) {
            return Ok(false);
        }
    }
    Ok(true)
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
/// `landing` says. Told in the channel like any push (the agent joins the channel to tell it). Answers where they went,
/// in words, if anywhere.
async fn bring_in(
    state: &AppState,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    landing: Landing,
) -> Result<Option<String>, String> {
    bring_in_as(state, copy, me, asker, landing, true).await.map(|(said, _)| said)
}

/// `bring_in`, with what was left uncommitted too (`leftovers`), or only the commits (while the agent still works
/// there, in the background, say). Answers also the commit brought in, or found there already.
async fn bring_in_as(
    state: &AppState,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    landing: Landing,
    leftovers: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let (channel, main, base) = (&copy.channel, copy.main.as_str(), copy.base.as_str());
    let identity = Identity::of(me, &state.public_origin);
    let asked_by = asker.map_or_else(|| "someone, earlier".to_owned(), |a| a.display_name.clone());
    if leftovers && !copy_git(state, &copy.path, None, &["status", "--porcelain"], None).await?.is_empty() {
        let message = format!("chore: what {} left uncommitted\n\nAsked-by: {asked_by}\n", me.display_name);
        copy_git(state, &copy.path, None, &["add", "--all"], None).await?;
        copy_git(state, &copy.path, None, &["commit", "--quiet", "--no-verify", "-m", &message], Some(&identity)).await?;
    }
    let tip = copy_git(state, &copy.path, None, &["rev-parse", "HEAD"], None).await?;
    if !is_object_id(&tip) {
        return Ok((None, None));
    }
    if tip == base {
        return Ok((None, Some(tip)));
    }
    // Nothing new either when the main branch has it already (it came in earlier, from the same copy).
    let repo = state.git.path_of(channel.id);
    let main_now = state.git.refs(&repo).await.ok().and_then(|refs| refs.get(&format!("refs/heads/{main}")).cloned());
    if let Some((_, now)) = main_now
        && state.git.contains(&repo, &tip, &now).await == Some(true)
    {
        return Ok((None, Some(tip)));
    }
    // The commits leave the container as a bundle (written there, a link in its place never followed), so the
    // repository never reads the copy's own files, which the agent controls.
    let outgoing = folder(&state.data).join("outgoing.bundle");
    let outgoing_text = outgoing.to_string_lossy().into_owned();
    in_folder(state, &copy.path, None, &["/usr/bin/rm", "-f", "--", &outgoing_text], None).await?;
    let not_base = format!("^{base}");
    let bundled =
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, "HEAD", &not_base], None).await;
    // (A tip that shares nothing with the main branch leaves nothing to exclude.)
    if bundled.is_err() {
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, "HEAD"], None).await?;
    }
    if !std::fs::symlink_metadata(&outgoing).is_ok_and(|m| m.is_file()) {
        return Err("the bundle of my commits is not where it should be".into());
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
        .run(&repo, &["fetch", "--quiet", "--no-tags", &outgoing_text, &format!("+HEAD:{incoming}")], None, 4096)
        .await
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&outgoing);
    let result = match fetched {
        Ok(ran) if ran.ok => land(state, &repo, copy, me, &asked_by, &identity, &now, &tip, landing).await,
        Ok(ran) => Err(format!("git fetch failed: {}", ran.stderr.trim())),
        Err(problem) => Err(problem),
    };
    let _ = state.git.run(&repo, &["update-ref", "-d", incoming], None, 1024).await;
    if matches!(result, Ok(Some(_))) {
        // The agent tells the channel, so it joins it if it is not in it yet.
        let channel = crate::chat::add_member(state, channel.clone(), me.id).await.unwrap_or_else(|_| channel.clone());
        crate::announce::said_in_channel(state, me, channel.id, &channel.name, &repo, &before).await;
    }
    result.map(|said| (said, Some(tip)))
}

/// Moves the channel's refs to take the agent's commits (`tip`, fetched), as `landing` says.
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
) -> Result<Option<String>, String> {
    let (channel, main, base) = (&copy.channel, copy.main.as_str(), copy.base.as_str());
    let range = format!("{now}..{tip}");
    let commits = state
        .git
        .run(repo, &["rev-list", "--count", &range], None, 64)
        .await
        .ok()
        .and_then(|r| r.text().trim().parse::<u64>().ok())
        .unwrap_or(0);
    let said = if commits == 1 { "1 commit".to_owned() } else { format!("{commits} commits") };
    let place = format!("#{}", channel.name);
    let to_branch = |why: &str| {
        let branch = format!("{}/{why}-{}", me.username, crate::db::now() / 1000);
        let state = state.clone();
        let (repo, tip, identity) = (repo.to_path_buf(), tip.to_owned(), identity.clone());
        async move {
            let made = state
                .git
                .run_as(&repo, &["update-ref", &format!("refs/heads/{branch}"), &tip, ""], None, 1024, Some(&identity))
                .await
                .map_err(|e| e.to_string())?;
            if made.ok { Ok(branch) } else { Err(format!("git update-ref failed: {}", made.stderr.trim())) }
        }
    };
    // Onto the main branch only what builds on where the work started; anything else (a rewritten history, another
    // repository's) goes onto a branch of its own.
    let builds_on = state.git.contains(repo, base, tip).await == Some(true);
    match landing {
        Landing::Branch(why) => {
            let branch = to_branch(why).await?;
            let reason = if why == "kept" { "from an earlier request that did not finish" } else { "unfinished" };
            Ok(Some(format!("My {said} in {place} ({reason}) are on the branch {branch}, to look at.")))
        }
        Landing::Main if !builds_on => {
            let branch = to_branch("rewritten").await?;
            Ok(Some(format!("My {said} in {place} do not build on {main}, so they are on the branch {branch}, to look at.")))
        }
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
            Ok(Some(format!("My {said} went onto {main} in {place}.")))
        }
        Landing::Main => {
            let merged = state
                .git
                .run(repo, &["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", now, tip], None, 1 << 20)
                .await
                .map_err(|e| e.to_string())?;
            let text = merged.text();
            let mut parts = text.split('\0').filter(|p| !p.is_empty());
            let tree = parts.next().unwrap_or_default().to_owned();
            if merged.code == Some(0) && is_object_id(&tree) {
                let message = format!("Merge {}'s work into {main}\n\nAsked-by: {asked_by}\n", me.display_name);
                let made = state
                    .git
                    .run_as(
                        repo,
                        &["commit-tree", &tree, "-p", now, "-p", tip],
                        Some(message.into_bytes()),
                        1024,
                        Some(identity),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let commit = made.text().trim().to_owned();
                if !made.ok || !is_object_id(&commit) {
                    return Err(format!("git commit-tree failed: {}", made.stderr.trim()));
                }
                let full = format!("refs/heads/{main}");
                let moved = state
                    .git
                    .run_as(repo, &["update-ref", &full, &commit, now], None, 1024, Some(identity))
                    .await
                    .map_err(|e| e.to_string())?;
                if !moved.ok {
                    return Err(format!("{main} moved meanwhile: {}", moved.stderr.trim()));
                }
                Ok(Some(format!("{main} in {place} moved while I worked, so my {said} came in with a merge.")))
            } else {
                // They clash with what changed meanwhile: a branch of their own, for someone to merge.
                let clashing: Vec<&str> = parts.take(3).collect();
                let branch = to_branch("clashing").await?;
                let files = if clashing.is_empty() { String::new() } else { format!(" ({})", clashing.join(", ")) };
                Ok(Some(format!(
                    "{main} in {place} changed the same lines while I worked{files}, so my {said} are on the branch {branch}, to merge."
                )))
            }
        }
    }
}
