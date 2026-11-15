//! Polybius deploying itself. The channel whose repository is Polybius's own source (`deploy_channel`, else the channel
//! named polybius) is built at its branch (`deploy_branch`, `dev` unless an admin chooses another) when an admin asks,
//! from the settings or the command line: checked out in a build folder kept between deploys (`POLYBIUS_BUILD`,
//! `~/polybius-build` by default, so each build compiles only what changed; `CARGO_TARGET_DIR` is honoured), built with
//! the server's own toolchain (cargo and Trunk, from `~/.cargo/bin` and `~/.local/node/bin` or the `PATH`) at the
//! lowest priority, its new binary tried, the database backed up, and the binary and the web client (stamped with their
//! commit, in its `version` file) copied beside the running ones. At the restart, they are put in place of the running
//! ones by renames, together, each keeping the one before as `.old`, and the server restarts into the new binary: the
//! same process (to systemd, or to the terminal that started it) runs the new program, with the same arguments and
//! environment. So the web client served is always the running server's: a page asks for a reload only when one brings
//! a new client. The channel hears it: "Deploying abc1234…", then "Deployed abc1234" from the new server once it serves
//! (or why the deploy failed). A rollback puts the `.old` ones back and restarts the same way; and a binary just
//! deployed that cannot start is rolled back by itself when it is started again (systemd does so).
//!
//! One deploy at a time. Its log is `deploy.log` in the workspace's folder; what a restart is for, and the commit of the
//! version kept for a rollback, are in `deploy.json` beside it.
//!
//! A restart (a deploy's, or a rollback's) waits for the agent to reach a safe point first (see `work::safe_point`). The
//! wait holds only the restart, never the conversations: what is asked of the agent meanwhile is answered as usual. The
//! sessions at work are told once that a restart waits, to finish or commit what is under way and start nothing long,
//! and the work under way finishes and comes in as usual, 10 minutes at most. Then nothing new starts (what is asked
//! waits, kept, and runs again once the server is back), and the sessions still at work are told the restart comes in 2
//! minutes, to commit what is done and say where they stand; past those, they are stopped, their commits come onto the
//! main branch, what they left uncommitted onto a branch of its own, and what they were asked runs again after the
//! restart. The conversation the deploy was asked in hears once that it waits, and the deploy's state says for what.
//!
//! Who deploys: the admin, and the parties the admin lets (`may_deploy`, members or agents). The agent deploys only for
//! someone who may deploy too, and the channel hears for whom ("Deploying abc1234, asked by Ada…"). Only the admin
//! decides who may.

use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path as UrlPath, State},
};
use polybius_protocol::{
    Channel, ChannelKind, DeployCommit, DeployGrant, DeployState, Deployment, EditDeployment, Event, Id, User,
};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{now, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The branch deployed unless an admin chooses another.
const DEFAULT_BRANCH: &str = "dev";
/// The channel taken for Polybius's source when none is chosen.
const DEFAULT_CHANNEL: &str = "polybius";
/// How long each build (the server's, the web client's) may take.
const BUILD_TIME: Duration = Duration::from_secs(3 * 60 * 60);
/// How long getting the source may take.
const SOURCE_TIME: Duration = Duration::from_secs(10 * 60);
/// How many of its log's last lines a failed deploy shows.
const TAIL: usize = 25;
/// How many copies of the database deploys keep in the workspace's folder (when backups go nowhere).
const KEEP_COPIES: usize = 10;
/// The file that marks a build folder as Polybius's own (in its `.git`): no other folder is ever cleaned for a build.
const MARK: &str = "polybius-build";
/// How long a restart waits for the agent to finish what it is doing.
const AGENT_WAIT: Duration = Duration::from_secs(10 * 60);
/// Then how long the agent has, once told that the restart comes.
const LAST_CALL: Duration = Duration::from_secs(2 * 60);
/// How long the agent's sessions have to close, their changes coming in, once the wait is over.
const CLOSING: Duration = Duration::from_secs(2 * 60);

/// The commit this binary was built from, when a deploy built it.
pub const COMMIT: Option<&str> = option_env!("POLYBIUS_COMMIT");
/// The file in the web client's folder that names the commit a deploy built it from.
const STAMP: &str = "version";

/// One deploy (or rollback) at a time, and where the current or last one stands.
static RUNNING: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);
static PHASE: LazyLock<Mutex<DeployState>> = LazyLock::new(|| Mutex::new(DeployState::Idle));
/// The server's binary, as it was started.
static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// What `polybius version` prints: the version, and the commit a deploy built it from.
pub fn version() -> String {
    match COMMIT {
        Some(commit) => format!("polybius {} (commit {commit})", env!("CARGO_PKG_VERSION")),
        None => format!("polybius {}", env!("CARGO_PKG_VERSION")),
    }
}

/// The commit of the web client the server serves, as a page compares it with its own (a reload brings that client).
/// See `served_in`.
pub fn running() -> String {
    served_in(&web())
}

/// The commit of the web client in the folder `web`: as its deploy stamped it; else, without a stamp, the one this
/// binary was built from (a deploy put both in place together); else `dev` (a local build, which never asks for a
/// reload).
fn served_in(web: &Path) -> String {
    let stamped = std::fs::read_to_string(web.join(STAMP)).ok().map(|text| text.trim().to_owned());
    match stamped.filter(|id| crate::repos::is_object_id(id)) {
        Some(id) => id,
        None => COMMIT.unwrap_or("dev").to_owned(),
    }
}

/// `GET /api/version`: the commit of the web client the server serves, for a page to tell whether a reload brings a new
/// one.
pub async fn current(CurrentUser(_): CurrentUser) -> Json<polybius_protocol::Version> {
    Json(polybius_protocol::Version { commit: running() })
}

/// The commit named in what `polybius version` printed, if it names one.
fn commit_in(printed: &str) -> Option<String> {
    let rest = printed.split_once("(commit ")?.1;
    let id = rest.split(')').next()?.trim();
    crate::repos::is_object_id(id).then(|| id.to_owned())
}

/// A commit as people read it: its first seven characters.
fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

/// What a deploy leaves for the server that comes after it (`deploy.json` in the workspace's folder).
#[derive(Default, Serialize, Deserialize)]
struct Record {
    /// The commit of the version kept beside the running one (`.old`) for a rollback, if known.
    #[serde(default)]
    previous: Option<String>,
    /// The restart under way, until the new server says it serves.
    #[serde(default)]
    restart: Option<Restart>,
}

/// What a restart is for.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Why {
    Deploy,
    Rollback,
    /// A version just deployed did not start, and the one before was put back.
    Recovery,
}

/// A restart: what it is for, the commit it brings, the conversation told and by whom, and how many times the new
/// binary started without saying it serves.
#[derive(Serialize, Deserialize)]
struct Restart {
    why: Why,
    commit: Option<String>,
    /// For a recovery, the commit of the version that did not start.
    #[serde(default)]
    failed: Option<String>,
    channel: Option<Id>,
    by: Id,
    #[serde(default)]
    starts: u32,
    /// For whom the agent deployed, when it did.
    #[serde(default)]
    asked_by: Option<Id>,
}

fn read_record(data: &Path) -> Record {
    std::fs::read(data.join("deploy.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_record(data: &Path, record: &Record) -> std::io::Result<()> {
    let part = data.join(".deploy.json.part");
    std::fs::write(&part, serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, data.join("deploy.json"))
}

fn log_of(data: &Path) -> PathBuf {
    data.join("deploy.log")
}

/// Adds a line to a deploy's log.
fn note(log: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{line}");
    }
}

/// The last lines of a deploy's log, without the terminal's colour codes.
fn tail(log: &Path) -> String {
    let text = std::fs::read(log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let lines: Vec<String> = text.lines().map(plain).filter(|l| !l.trim().is_empty()).collect();
    let first = lines.len().saturating_sub(TAIL);
    lines[first..].iter().map(|l| l.chars().take(400).collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// A line of a program's output without its escape codes (colours) and carriage returns.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                // `ESC [ … letter`: everything up to the letter goes.
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn phase() -> DeployState {
    PHASE.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn set_phase(phase: DeployState) {
    *PHASE.lock().unwrap_or_else(PoisonError::into_inner) = phase;
}

fn step(commit: &str, step: &str, started_at: i64) {
    set_phase(DeployState::Running { commit: Some(commit.to_owned()), step: step.to_owned(), started_at });
}

/// Changes what the deploy (or rollback) under way says it does.
fn set_step(now: &str) {
    if let DeployState::Running { step, .. } = &mut *PHASE.lock().unwrap_or_else(PoisonError::into_inner) {
        now.clone_into(step);
    }
}

/// "1 conversation", "3 conversations".
fn conversations(count: usize) -> String {
    if count == 1 { "1 conversation".to_owned() } else { format!("{count} conversations") }
}

/// How a restart waits for the agent (`what`: "deploy" or "rollback", as the sessions are told).
fn agent_wait(what: &str) -> crate::work::Wait {
    let minutes = LAST_CALL.as_secs() / 60;
    crate::work::Wait {
        cap: AGENT_WAIT,
        note: format!(
            "A {what} is waiting to restart Polybius: finish or commit what is under way, then end your turn; don't start \
             long work until the restart."
        ),
        last_call: LAST_CALL,
        notice: format!("Polybius restarts in {minutes} minutes: commit what is done now, and say where you are."),
        closing: CLOSING,
        poll: Duration::from_secs(1),
        among: |_| true,
    }
}

/// Shows how a restart's wait for the agent goes, in the deploy's state and the log.
fn waiting(stage: crate::work::Waiting) {
    use crate::work::Waiting;
    let now = match stage {
        Waiting::Working(count) => format!("Waiting for the agent to finish in {}", conversations(count)),
        Waiting::LastCall(count) => format!(
            "Waiting for the agent: told it in {} that Polybius restarts in {} minutes",
            conversations(count),
            LAST_CALL.as_secs() / 60
        ),
        Waiting::Closing => "Closing the agent's sessions".to_owned(),
    };
    tracing::info!("{now}");
    set_step(&now);
}

/// What hears how a restart's wait goes: the deploy's state and log, and, once, the conversation the restart was asked
/// in (`channel`, as `by`), which hears that it waits: "Deploy ready: waiting for the agent to finish (2
/// conversations)…" (`what`: "Deploy" or "Rollback").
fn watcher(state: &AppState, channel: Option<Id>, by: Id, what: &'static str) -> impl FnMut(crate::work::Waiting) + use<> {
    let state = state.clone();
    let mut said = false;
    move |stage| {
        waiting(stage);
        if let crate::work::Waiting::Working(count) = stage
            && !said
        {
            said = true;
            let body = format!("{what} ready: waiting for the agent to finish ({})…", conversations(count));
            let state = state.clone();
            tokio::spawn(async move { say(&state, channel, by, &body).await });
        }
    }
}

/// The server's binary, as it was started: once a deploy renames it, the system names it by its new name, so it is
/// remembered at the start.
fn exe() -> Option<PathBuf> {
    EXE.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        // (Replaced by hand while it ran, the system calls it deleted.)
        let shown = exe.to_string_lossy().into_owned();
        Some(shown.strip_suffix(" (deleted)").map_or(exe, PathBuf::from))
    })
    .clone()
}

/// `path` with `suffix` added to its name (`polybius.old`, `web.new`).
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// The web client's folder (`POLYBIUS_WEB`), absolute.
fn web() -> PathBuf {
    let web = crate::web_folder();
    std::path::absolute(&web).unwrap_or(web)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Where Polybius is built: `POLYBIUS_BUILD`, else `polybius-build` in the home folder.
fn build_folder() -> Option<PathBuf> {
    let given = std::env::var_os("POLYBIUS_BUILD").filter(|b| !b.is_empty()).map(PathBuf::from);
    let folder = given.or_else(|| home().map(|h| h.join("polybius-build")))?;
    std::path::absolute(folder).ok()
}

/// The `PATH` builds run with: the toolchain's usual places first (a service's `PATH` lacks them), then the server's.
fn build_path() -> OsString {
    let mut dirs = Vec::new();
    if let Some(home) = home() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/node/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Where the release build puts the server's binary: in `CARGO_TARGET_DIR` if it is set, else in the build's `target`.
fn built_binary(build: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").filter(|t| !t.is_empty()).map(PathBuf::from);
    let target = match target {
        Some(target) if target.is_absolute() => target,
        Some(target) => build.join(target),
        None => build.join("target"),
    };
    target.join("release").join("polybius")
}

/// The channel whose repository is Polybius's source: the one chosen, else the channel named polybius.
async fn source(state: &AppState) -> ApiResult<Option<Channel>> {
    if let Some(id) = setting(&state.db, "deploy_channel").await?.and_then(|id| id.parse::<Id>().ok())
        && let Some(channel) = crate::chat::channel_by_id(&state.db, id).await?
        && channel.kind == ChannelKind::Channel
    {
        return Ok(Some(channel));
    }
    let id: Option<Id> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT id FROM channels WHERE kind = 'channel' AND name = ?1 COLLATE NOCASE ORDER BY id LIMIT 1",
                [DEFAULT_CHANNEL],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Some(row.get(0)?),
            None => None,
        }
    };
    match id {
        Some(id) => crate::chat::channel_by_id(&state.db, id).await,
        None => Ok(None),
    }
}

/// The branch deployed.
async fn branch(state: &AppState) -> ApiResult<String> {
    Ok(setting(&state.db, "deploy_branch").await?.filter(|b| !b.is_empty()).unwrap_or_else(|| DEFAULT_BRANCH.to_owned()))
}

/// What a deploy works with, once everything it needs is there.
struct Ready {
    channel: Channel,
    repo: PathBuf,
    branch: String,
    commit: String,
    build: PathBuf,
    path: OsString,
}

/// Checks what a deploy needs: the source's channel and its branch, the server's own binary, a build folder of
/// Polybius's own outside the workspace, cargo and Trunk. What is missing is said as a `BadRequest`.
async fn ready(state: &AppState) -> ApiResult<Ready> {
    let missing = |text: String| ApiError::BadRequest(text);
    state.git.available()?;
    let channel =
        source(state).await?.ok_or_else(|| missing("Choose the channel whose repository is Polybius's source.".into()))?;
    let branch = branch(state).await?;
    let repo = state.git.path_of(channel.id);
    let commit = state
        .git
        .branch(&repo, &branch)
        .await
        .map_err(|_| missing(format!("The repository of #{} has no branch {branch}.", channel.name)))?;
    if exe().is_none() {
        return Err(missing("The server cannot tell where its own binary is.".into()));
    }
    let build = build_folder().ok_or_else(|| missing("There is no folder to build in: set POLYBIUS_BUILD.".into()))?;
    if build.starts_with(&state.data) || state.data.starts_with(&build) {
        return Err(missing("The build folder (POLYBIUS_BUILD) must be outside the workspace's folder.".into()));
    }
    // A folder that has anything in it is used only if a deploy made it: a build cleans its folder.
    let ours = build.join(".git").join(MARK).is_file();
    let empty = std::fs::read_dir(&build).map_or(true, |mut entries| entries.next().is_none());
    if !ours && !empty {
        return Err(missing(format!(
            "{} has files in it that Polybius did not put there: give POLYBIUS_BUILD an empty or new folder.",
            build.display()
        )));
    }
    let path = build_path();
    for program in ["cargo", "trunk"] {
        if !std::env::split_paths(&path).any(|dir| dir.join(program).is_file()) {
            return Err(missing(format!(
                "{program} is not installed on the server (looked in ~/.cargo/bin, ~/.local/node/bin and the PATH)."
            )));
        }
    }
    Ok(Ready { channel, repo, branch, commit, build, path })
}

/// Says something in a conversation as `by`, among its messages (a record, as a push is: neither the agent nor
/// notifications answer it).
async fn say(state: &AppState, channel: Option<Id>, by: Id, body: &str) {
    let Some(channel) = channel else { return };
    let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel).await else { return };
    match crate::chat::insert_record(&state.db, channel.id, by, body, None).await {
        Ok(id) => {
            if let Err(e) = crate::chat::announce(state, &channel, id).await {
                tracing::warn!("Could not tell #{} about the deploy: {e}", channel.name);
            }
        }
        Err(e) => tracing::warn!("Could not say in #{} how the deploy went: {e}", channel.name),
    }
}

/// ", asked by Ada", when the agent deploys for someone.
fn asked_by(asker: Option<&User>) -> String {
    asker.map(|asker| format!(", asked by {}", asker.display_name)).unwrap_or_default()
}

/// Starts a deploy of the source's branch, by `who` (for `asker`, when the agent deploys): answers the commit it
/// deploys, and goes on in the background. Who may deploy is checked before.
pub async fn start(state: &AppState, who: &User, asker: Option<&User>) -> ApiResult<String> {
    let Ok(running) = RUNNING.clone().try_lock_owned() else {
        return Err(ApiError::Conflict("A deploy is under way already.".into()));
    };
    let ready = ready(state).await?;
    let started_at = now();
    let commit = ready.commit.clone();
    step(&commit, "Getting the source", started_at);
    tracing::info!("{} deploys {commit} from #{}", who.username, ready.channel.name);
    say(state, Some(ready.channel.id), who.id, &format!("Deploying {}{}…", short(&commit), asked_by(asker))).await;
    let (state, who, asker) = (state.clone(), who.clone(), asker.map(|a| a.id));
    tokio::spawn(async move {
        let _running = running;
        let (channel, commit) = (ready.channel.id, ready.commit.clone());
        // (A deploy that works never comes back here: the server restarts into its new version.)
        if let Err(problem) = run(&state, &who, asker, ready, started_at).await {
            let log = log_of(&state.data);
            note(&log, &format!("The deploy failed: {problem}."));
            tracing::warn!("The deploy of {commit} failed: {problem}");
            set_phase(DeployState::Failed {
                commit: Some(commit.clone()),
                problem: problem.clone(),
                log: tail(&log),
                at: now(),
            });
            say(&state, Some(channel), who.id, &format!("The deploy of {} failed: {problem}.", short(&commit))).await;
        }
    });
    Ok(commit)
}

/// Builds, tries, backs up, installs and restarts. Answers only if something failed (what is installed is then as it
/// was).
async fn run(state: &AppState, who: &User, asker: Option<Id>, ready: Ready, started_at: i64) -> Result<(), String> {
    let log = log_of(&state.data);
    let commit = ready.commit.as_str();
    std::fs::write(
        &log,
        format!(
            "Deploying {commit}, the branch {} of #{}, asked by {} in {}.\n",
            ready.branch,
            ready.channel.name,
            who.username,
            ready.build.display()
        ),
    )
    .map_err(|e| format!("its log could not be written ({e})"))?;
    check_out(state, &ready, &log).await.map_err(|e| format!("the source could not be checked out ({e})"))?;
    step(commit, "Building the server", started_at);
    build(&ready, &ready.build, &["cargo", "build", "--release", "-p", "polybius-server"], &log)
        .await
        .map_err(|e| format!("the server did not build ({e})"))?;
    step(commit, "Building the web client", started_at);
    build(&ready, &ready.build.join("crates/web"), &["trunk", "build", "--release", "--dist", "dist-release"], &log)
        .await
        .map_err(|e| format!("the web client did not build ({e})"))?;
    step(commit, "Trying the new version", started_at);
    let binary = built_binary(&ready.build);
    let site = ready.build.join("crates/web/dist-release");
    if !site.join("index.html").is_file() {
        return Err("the web client's build has no index.html".into());
    }
    let printed = try_binary(&binary).await?;
    note(&log, &format!("The new binary answers: {printed}"));
    step(commit, "Backing up the database", started_at);
    let backed_up = back_up(state).await?;
    note(&log, &backed_up);
    step(commit, "Getting it ready to install", started_at);
    let before = read_record(&state.data);
    let exe = exe().ok_or("the server's binary is not known")?;
    let stamp = commit.to_owned();
    let staged = tokio::task::spawn_blocking(move || stage(&binary, &site, &exe, &web(), &stamp))
        .await
        .map_err(|_| "the install stopped".to_owned())?
        .map_err(|e| format!("it could not be installed ({e})"))?;
    let record = Record {
        previous: COMMIT.map(str::to_owned),
        restart: Some(Restart {
            why: Why::Deploy,
            commit: Some(commit.to_owned()),
            failed: None,
            channel: Some(ready.channel.id),
            by: who.id,
            starts: 0,
            asked_by: asker,
        }),
    };
    note(&log, "Ready to install: it goes in place at the restart, once the agent is done.");
    step(commit, "Restarting", started_at);
    let mut installed = None;
    // The binary and the web client go in place together, at the restart (what the restart is for written then too).
    let swap = || {
        let done = staged.swap_in().map_err(|e| format!("it could not be installed ({e})"))?;
        if let Err(e) = write_record(&state.data, &record) {
            done.undo();
            return Err(format!("what the restart is for could not be written ({e})"));
        }
        note(&log, &format!("Installed {} and {}: restarting.", done.exe.display(), done.web.display()));
        installed = Some(done);
        Ok(())
    };
    let problem = restart(state, Some(ready.channel.id), who.id, "Deploy", swap).await;
    // Still here: the new version could not be put in place or started, and the one that runs stays.
    let Some(installed) = installed else { return Err(problem) };
    installed.undo();
    let _ = write_record(&state.data, &before);
    Err(format!("the server could not restart into it ({problem})"))
}

/// Checks the source's commit out in the build folder (made the first time, then kept: the build there is incremental),
/// leaving what git ignores (the build's own files) where it is.
async fn check_out(state: &AppState, ready: &Ready, log: &Path) -> Result<(), String> {
    let build = &ready.build;
    let mark = build.join(".git").join(MARK);
    if !mark.is_file() {
        std::fs::create_dir_all(build).map_err(|e| format!("{} could not be made: {e}", build.display()))?;
        git(state, build, &["init", "--quiet", "--initial-branch=build"], log).await?;
        std::fs::write(&mark, "This folder is where Polybius builds itself to deploy: it changes it as it needs.\n")
            .map_err(|e| format!("{} could not be marked: {e}", build.display()))?;
    }
    let repo = ready.repo.to_string_lossy();
    let spec = format!("+refs/heads/{0}:refs/remotes/source/{0}", ready.branch);
    git(state, build, &["fetch", "--quiet", "--no-tags", "--force", &repo, &spec], log).await?;
    git(state, build, &["checkout", "--quiet", "--force", "--detach", &ready.commit], log).await?;
    git(state, build, &["clean", "-ffdq"], log).await
}

/// Runs git in a folder, what it says going to the log.
async fn git(state: &AppState, dir: &Path, args: &[&str], log: &Path) -> Result<(), String> {
    let mut command = state.git.command();
    command.arg("-C").arg(dir).args(args);
    logged(&mut command, log)?;
    finish(command, SOURCE_TIME, &format!("git {}", args.first().unwrap_or(&""))).await
}

/// Runs a build in `dir`, at the lowest priority and on two cores, with the toolchain's `PATH` and nothing else of the
/// server's environment (its secrets stay out of the build) but what the toolchain reads; what it says goes to the log.
async fn build(ready: &Ready, dir: &Path, args: &[&str], log: &Path) -> Result<(), String> {
    const KEPT: [&str; 18] = [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "XDG_CACHE_HOME",
    ];
    note(log, &format!("\n$ {}", args.join(" ")));
    let mut command = Command::new("nice");
    command.arg("-n").arg("19").args(args).current_dir(dir).env_clear();
    for name in KEPT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("PATH", &ready.path)
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_TERM_COLOR", "never")
        // (Trunk reads it as a flag: true or false.)
        .env("NO_COLOR", "true")
        // (What `polybius version` says it was built from.)
        .env("POLYBIUS_COMMIT", &ready.commit)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    logged(&mut command, log)?;
    finish(command, BUILD_TIME, args.first().unwrap_or(&"the build")).await
}

/// Sends what a command prints, and its errors, to the log.
fn logged(command: &mut Command, log: &Path) -> Result<(), String> {
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(log);
    let file = opened.map_err(|e| format!("its log could not be opened ({e})"))?;
    let errors = file.try_clone().map_err(|e| format!("its log could not be opened ({e})"))?;
    command.stdout(file).stderr(errors);
    Ok(())
}

/// Waits for a command to end, within `limit` (beyond it, the command and what it started are stopped).
async fn finish(mut command: Command, limit: Duration, what: &str) -> Result<(), String> {
    let mut child = command.spawn().map_err(|e| format!("{what} could not start: {e}"))?;
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!("{what} failed, {status}; its log says why")),
        Ok(Err(e)) => Err(format!("{what} failed: {e}")),
        Err(_) => {
            if let Some(id) = child.id().and_then(|id| i32::try_from(id).ok()) {
                // SAFETY: kill only sends a signal, to the process group the command leads (or to nothing).
                unsafe { libc::kill(-id, libc::SIGKILL) };
            }
            let _ = child.kill().await;
            Err(format!("{what} took longer than {} minutes", limit.as_secs() / 60))
        }
    }
}

/// Runs `binary version`: answers what it printed, if it runs and says it is Polybius.
async fn try_binary(binary: &Path) -> Result<String, String> {
    let mut command = Command::new(binary);
    command.arg("version").env_clear().stdin(Stdio::null()).kill_on_drop(true);
    if let Some(home) = home() {
        command.env("HOME", home);
    }
    let output = match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("the new binary ({}) does not run: {e}", binary.display())),
        Err(_) => return Err("the new binary did not answer".into()),
    };
    let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || !printed.starts_with("polybius") {
        let said = String::from_utf8_lossy(&output.stderr).trim().chars().take(300).collect::<String>();
        return Err(format!("the new binary does not work ({})", if said.is_empty() { printed } else { said }));
    }
    Ok(printed)
}

/// Backs the workspace up before the new version migrates its database: a whole backup where backups go, if they go
/// somewhere; else (or if it fails) a copy of the database's files in `backups/` of the workspace's folder, as the
/// deploy script did, the last few kept.
async fn back_up(state: &AppState) -> Result<String, String> {
    if let Ok(Some(folder)) = crate::backups::folder(state).await {
        match crate::backups::make(state, &folder).await {
            Ok(backup) => return Ok(format!("Backed up the workspace into {}.", folder.join(&backup.name).display())),
            Err(e) => tracing::warn!("The deploy's backup could not be made ({e}): the database is copied instead."),
        }
    }
    let copies = state.data.join("backups");
    let target = copies.join(crate::backups::stamp(now()));
    std::fs::create_dir_all(&target).map_err(|e| format!("the database could not be copied ({e})"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        // Only the server's user reads the copies: they hold the workspace's secrets.
        let _ = std::fs::set_permissions(&copies, std::fs::Permissions::from_mode(0o700));
    }
    {
        // Held while it is copied, so the copy is one moment of it.
        let conn = state.db.conn().await;
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
        for name in ["polybius.db", "polybius.db-wal", "polybius.db-shm"] {
            let from = state.data.join(name);
            if from.is_file() {
                tokio::fs::copy(&from, target.join(name))
                    .await
                    .map_err(|e| format!("the database could not be copied ({e})"))?;
            }
        }
    }
    let mut kept: Vec<String> = std::fs::read_dir(&copies)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| crate::backups::is_backup_name(name))
        .collect();
    kept.sort();
    for old in kept.iter().rev().skip(KEEP_COPIES) {
        let _ = std::fs::remove_dir_all(copies.join(old));
    }
    Ok(format!("Copied the database into {}.", target.display()))
}

/// Removes a file or a folder, if it is there.
fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Puts `new` in place of `current`, which becomes `current.old` (the one before it goes). If it fails, `current` is
/// as it was.
fn swap_in(new: &Path, current: &Path) -> std::io::Result<()> {
    let old = beside(current, ".old");
    remove(&old)?;
    let had = std::fs::symlink_metadata(current).is_ok();
    if had {
        std::fs::rename(current, &old)?;
    }
    if let Err(e) = std::fs::rename(new, current) {
        if had {
            let _ = std::fs::rename(&old, current);
        }
        return Err(e);
    }
    Ok(())
}

/// Exchanges `current` and `current.old` (a rollback; and a rollback of it puts things back).
fn exchange(current: &Path) -> std::io::Result<()> {
    let old = beside(current, ".old");
    let aside = beside(current, ".rollback");
    remove(&aside)?;
    std::fs::rename(current, &aside)?;
    if let Err(e) = std::fs::rename(&old, current) {
        let _ = std::fs::rename(&aside, current);
        return Err(e);
    }
    std::fs::rename(&aside, &old)
}

/// Dates every file in a folder now, as the web client in it comes into service: a page that asks whether its copy of
/// a file is still current (by its date) then gets this one, even when an older build comes back (a rollback).
fn freshen(dir: &Path) {
    let now = std::time::SystemTime::now();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => freshen(&path),
            Ok(kind) if kind.is_file() => {
                if let Ok(file) = std::fs::File::options().write(true).open(&path) {
                    let _ = file.set_modified(now);
                }
            }
            _ => {}
        }
    }
}

/// A build copied beside the running one (`.new`), to go in place at the restart: the server's binary, and the web
/// client's folder.
struct Staged {
    exe: PathBuf,
    web: PathBuf,
}

impl Staged {
    /// Puts the build in place by renames, the binary and the web client together, each keeping what was there as
    /// `.old`. If anything fails, what runs is as it was, and the copies go.
    fn swap_in(self) -> std::io::Result<Installed> {
        let (exe_new, web_new) = (beside(&self.exe, ".new"), beside(&self.web, ".new"));
        let swapped = swap_in(&exe_new, &self.exe).and_then(|()| {
            swap_in(&web_new, &self.web).inspect_err(|_| {
                let _ = std::fs::rename(&self.exe, &exe_new);
                let _ = std::fs::rename(beside(&self.exe, ".old"), &self.exe);
            })
        });
        if let Err(e) = swapped {
            let _ = remove(&exe_new);
            let _ = remove(&web_new);
            return Err(e);
        }
        Ok(Installed { exe: self.exe, web: self.web })
    }
}

/// What an install put in place: the server's binary and the web client's folder.
struct Installed {
    exe: PathBuf,
    web: PathBuf,
}

impl Installed {
    /// Puts back what was there before (the `.old` ones).
    fn undo(&self) {
        for current in [&self.exe, &self.web] {
            let old = beside(current, ".old");
            if std::fs::symlink_metadata(&old).is_ok() {
                let _ = remove(current);
                let _ = std::fs::rename(&old, current);
            }
        }
        freshen(&self.web);
    }
}

/// Copies a build beside the places it goes to (`.new` beside `exe` and `web`), the web client stamped with the commit
/// it was built from (its `version` file). Nothing that runs changes: the build goes in place at the restart.
fn stage(binary: &Path, site: &Path, exe: &Path, web: &Path, commit: &str) -> std::io::Result<Staged> {
    use std::os::unix::fs::PermissionsExt;
    let (exe_new, web_new) = (beside(exe, ".new"), beside(web, ".new"));
    remove(&exe_new)?;
    remove(&web_new)?;
    std::fs::copy(binary, &exe_new)?;
    std::fs::set_permissions(&exe_new, std::fs::Permissions::from_mode(0o755))?;
    crate::backups::copy_plain(site, &web_new)?;
    std::fs::write(web_new.join(STAMP), format!("{commit}\n"))?;
    Ok(Staged { exe: exe.to_owned(), web: web.to_owned() })
}

/// Restarts the server: once the agent is at a safe point (see the top), `swap` puts the new version in place, and,
/// the drafts committed and nothing being written, the process is replaced by the program now in place, with the same
/// arguments and environment. The conversation `channel` hears once, as `by`, that the restart (`what`: "Deploy" or
/// "Rollback") waits for the agent. Answers only if it could not (what `swap` answered, if it failed).
async fn restart(
    state: &AppState,
    channel: Option<Id>,
    by: Id,
    what: &'static str,
    swap: impl FnOnce() -> Result<(), String>,
) -> String {
    let wait = agent_wait(&what.to_lowercase());
    restart_with(state, &wait, watcher(state, channel, by, what), swap, replace_process).await
}

/// `restart`, waiting for the agent as `wait` says (`told` hears how it goes), putting the new version in place with
/// `swap`, and replacing the process with `exec`.
async fn restart_with(
    state: &AppState,
    wait: &crate::work::Wait,
    told: impl FnMut(crate::work::Waiting),
    swap: impl FnOnce() -> Result<(), String>,
    exec: impl FnOnce() -> std::io::Error,
) -> String {
    // (A moment for the answer to whoever asked to reach them.)
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Nothing the agent runs outlives the old process unseen.
    let quiet = crate::work::safe_point(wait, told).await;
    set_step("Installing");
    if let Err(problem) = swap() {
        // Nothing changed: the agent works again, and the requests that waited go on.
        drop(quiet);
        crate::pending::resume_set_aside(state);
        return problem;
    }
    set_step("Restarting");
    crate::folders::flush_all_drafts(state).await;
    let writes = state.writes.lock().await;
    let conn = state.db.conn().await;
    // The messages being written are kept as they are now, the database held from here on: none changed before is
    // left unwritten.
    crate::drafts::flush_on(state, &conn).await;
    let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    tracing::info!("Restarting into the version now in place");
    let error = exec();
    drop(conn);
    drop(writes);
    // Still here: the agent works again, the requests that waited go on, and what the wait cut short runs again.
    drop(quiet);
    crate::pending::resume_set_aside(state);
    error.to_string()
}

/// Replaces this process with the server's binary (as it is now), run with the same arguments and environment.
/// Answers only if it could not.
fn replace_process() -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let Some(exe) = exe() else { return std::io::Error::other("the server's binary is not known") };
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec()
}

/// Rolls back to the version kept beside the running one, asked by `who`: tries it, and restarts into it (in the
/// background), swapping it in with its web client at the restart. Answers the commit it puts back, if known.
pub async fn roll_back(state: &AppState, who: &User) -> ApiResult<Option<String>> {
    let Ok(running) = RUNNING.clone().try_lock_owned() else {
        return Err(ApiError::Conflict("A deploy is under way: roll back once it is done.".into()));
    };
    let exe = exe().ok_or_else(|| ApiError::BadRequest("The server cannot tell where its own binary is.".into()))?;
    let old = beside(&exe, ".old");
    if !old.is_file() {
        return Err(ApiError::BadRequest("There is no earlier version to put back.".into()));
    }
    let printed = try_binary(&old).await.map_err(|e| ApiError::BadRequest(format!("The earlier version cannot run: {e}.")))?;
    let before = read_record(&state.data);
    let back = commit_in(&printed).or_else(|| before.previous.clone());
    let channel = source(state).await?.map(|c| c.id);
    let said = match &back {
        Some(commit) => format!("Rolling back to {}…", short(commit)),
        None => "Rolling back to the version before…".to_owned(),
    };
    say(state, channel, who.id, &said).await;
    tracing::info!("{} rolls back to {}", who.username, back.as_deref().unwrap_or("the version before"));
    let started_at = now();
    set_phase(DeployState::Running { commit: back.clone(), step: "Rolling back".into(), started_at });
    let (state, who, commit) = (state.clone(), who.clone(), back.clone());
    tokio::spawn(async move {
        let _running = running;
        let web = web();
        let restart_for = Record {
            previous: COMMIT.map(str::to_owned),
            restart: Some(Restart {
                why: Why::Rollback,
                commit: commit.clone(),
                failed: None,
                channel,
                by: who.id,
                starts: 0,
                asked_by: None,
            }),
        };
        // (Whether the web client was exchanged too: a version installed by hand may have none kept.)
        let mut swapped: Option<bool> = None;
        // The version before and its web client go back in place together, at the restart.
        let swap = || {
            exchange(&exe).map_err(|e| format!("the earlier version could not be put back ({e})"))?;
            let with_web = std::fs::symlink_metadata(beside(&web, ".old")).is_ok();
            let put_back = if with_web { exchange(&web) } else { Ok(()) };
            if let Err(e) = put_back.and_then(|()| write_record(&state.data, &restart_for)) {
                if with_web {
                    let _ = exchange(&web);
                }
                let _ = exchange(&exe);
                return Err(format!("the earlier version could not be put back ({e})"));
            }
            if with_web {
                freshen(&web);
            }
            swapped = Some(with_web);
            Ok(())
        };
        let problem = restart(&state, channel, who.id, "Rollback", swap).await;
        let problem = match swapped {
            Some(with_web) => {
                // Still here: what ran stays.
                let _ = exchange(&exe);
                if with_web {
                    let _ = exchange(&web);
                    freshen(&web);
                }
                let _ = write_record(&state.data, &before);
                format!("the server could not restart into it ({problem})")
            }
            None => problem,
        };
        tracing::warn!("The rollback failed: {problem}");
        set_phase(DeployState::Failed { commit, problem: problem.clone(), log: String::new(), at: now() });
        say(&state, channel, who.id, &format!("The rollback failed: {problem}.")).await;
    });
    Ok(back)
}

/// Called as the server starts, before it opens the workspace: remembers where its binary is, and counts the starts of
/// a version a deploy just installed. When that version started once already without serving (it failed, and systemd
/// started it again), the version before is put back and the server restarts into it.
pub fn recover(data: &Path) {
    let Some(exe) = exe() else { return };
    let mut record = read_record(data);
    let Some(restart) = record.restart.as_mut() else { return };
    restart.starts += 1;
    let failed = restart.why == Why::Deploy && restart.starts > 1 && beside(&exe, ".old").is_file();
    if !failed {
        let _ = write_record(data, &record);
        return;
    }
    tracing::error!("The version just deployed did not start: putting the one before back.");
    if let Err(e) = exchange(&exe) {
        tracing::error!("The version before could not be put back: {e}");
        return;
    }
    let web = web();
    if std::fs::symlink_metadata(beside(&web, ".old")).is_ok() {
        match exchange(&web) {
            Ok(()) => freshen(&web),
            Err(e) => tracing::error!("The web client before could not be put back: {e}"),
        }
    }
    let (channel, by, failed) = (restart.channel, restart.by, restart.commit.clone());
    let recovered = Record {
        previous: failed.clone(),
        restart: Some(Restart {
            why: Why::Recovery,
            commit: record.previous.clone(),
            failed,
            channel,
            by,
            starts: 0,
            asked_by: None,
        }),
    };
    let _ = write_record(data, &recovered);
    let error = replace_process();
    tracing::error!("Could not restart into the version before: {error}");
}

/// Called once the server serves: says in the source's channel what the restart brought, if a deploy or a rollback
/// asked for it.
pub fn started(state: &AppState) {
    let mut record = read_record(&state.data);
    let Some(restart) = record.restart.take() else { return };
    if let Err(e) = write_record(&state.data, &record) {
        tracing::warn!("Could not note that the restart is done: {e}");
    }
    let named = |commit: &Option<String>| commit.as_deref().map(short);
    let body = match restart.why {
        Why::Deploy => format!("Deployed {}", named(&restart.commit).unwrap_or_else(|| "the new version".into())),
        Why::Rollback => match named(&restart.commit) {
            Some(commit) => format!("Rolled back to {commit}"),
            None => "Rolled back to the version before".to_owned(),
        },
        Why::Recovery => format!(
            "{} did not start, so the version before{} is back",
            named(&restart.failed).map_or_else(|| "The version just deployed".to_owned(), |c| format!("The deploy of {c}")),
            named(&restart.commit).map(|c| format!(" ({c})")).unwrap_or_default()
        ),
    };
    tracing::info!("{body}");
    let state = state.clone();
    tokio::spawn(async move {
        // (For whom the agent deployed, by their name now.)
        let asker = match restart.asked_by {
            Some(id) => crate::auth::user_by_id(&state.db, id).await.ok().flatten(),
            None => None,
        };
        let body = format!("{body}{}", asked_by(asker.as_ref()));
        say(&state, restart.channel, restart.by, &body).await;
    });
}

/// A commit of the source, with its message's first line (empty if the repository does not have it).
async fn describe(state: &AppState, repo: &Path, id: &str) -> DeployCommit {
    let ran = state.git.run(repo, &["log", "-1", "--format=%s", "--end-of-options", id], None, 4096).await;
    let summary = ran.ok().filter(|r| r.ok).map(|r| r.text().trim().to_owned()).unwrap_or_default();
    DeployCommit { id: id.to_owned(), summary }
}

/// How many commits `tip` has that `base` does not (none if the repository cannot tell).
async fn ahead(state: &AppState, repo: &Path, base: &str, tip: &str) -> Option<i64> {
    let range = format!("{base}..{tip}");
    let ran = state.git.run(repo, &["rev-list", "--count", "--end-of-options", &range], None, 64).await.ok()?;
    if !ran.ok {
        return None;
    }
    ran.text().trim().parse().ok()
}

/// The deployment, as an admin sees it.
pub async fn overview(state: &AppState) -> ApiResult<Deployment> {
    let channel = source(state).await?;
    let branch = branch(state).await?;
    let repo = channel.as_ref().map(|c| state.git.path_of(c.id));
    let deployed = match (COMMIT, &repo) {
        (Some(id), Some(repo)) => Some(describe(state, repo, id).await),
        (Some(id), None) => Some(DeployCommit { id: id.to_owned(), summary: String::new() }),
        (None, _) => None,
    };
    let tip = match &repo {
        Some(repo) => state.git.branch(repo, &branch).await.ok(),
        None => None,
    };
    let (waiting, ahead) = match (&tip, &repo) {
        (Some(tip), Some(repo)) if Some(tip.as_str()) != COMMIT => {
            let count = match COMMIT {
                Some(running) => ahead(state, repo, running, tip).await,
                None => None,
            };
            (Some(describe(state, repo, tip).await), count)
        }
        _ => (None, None),
    };
    let problem = match ready(state).await {
        Ok(_) => None,
        Err(ApiError::BadRequest(problem)) => Some(problem),
        Err(e) => return Err(e),
    };
    let can_roll_back = exe().is_some_and(|exe| beside(&exe, ".old").is_file());
    let previous = read_record(&state.data).previous.filter(|_| can_roll_back);
    Ok(Deployment {
        channel: channel.as_ref().map(|c| c.id),
        channel_name: channel.map(|c| c.name),
        branch,
        deployed,
        waiting,
        ahead,
        state: phase(),
        previous,
        can_roll_back,
        problem,
    })
}

/// Chooses the source's channel and its branch, each if given (an empty branch: back to `dev`).
pub async fn choose(state: &AppState, channel: Option<Id>, branch: Option<&str>) -> ApiResult<()> {
    if let Some(id) = channel {
        let found = crate::chat::channel_by_id(&state.db, id).await?.filter(|c| c.kind == ChannelKind::Channel);
        if found.is_none() {
            return Err(ApiError::NotFound("There is no such channel.".into()));
        }
        set_setting(&state.db, "deploy_channel", Some(&id.to_string())).await?;
    }
    if let Some(branch) = branch.map(str::trim) {
        if branch.is_empty() {
            set_setting(&state.db, "deploy_branch", None).await?;
        } else if state.git.valid_branch(branch).await {
            set_setting(&state.db, "deploy_branch", Some(branch)).await?;
        } else {
            return Err(ApiError::BadRequest(format!("{branch} is not a branch's name.")));
        }
    }
    Ok(())
}

/// The deployment in words, for the command line.
pub async fn described(state: &AppState) -> ApiResult<String> {
    let d = overview(state).await?;
    let about =
        |c: &DeployCommit| if c.summary.is_empty() { short(&c.id) } else { format!("{} ({})", short(&c.id), c.summary) };
    let mut lines = vec![match &d.channel_name {
        Some(name) => format!("Polybius deploys from #{name}, its branch {}.", d.branch),
        None => "No channel is Polybius's source: choose one with `polybius deploy channel NAME`.".to_owned(),
    }];
    lines.push(match &d.deployed {
        Some(commit) => format!("Running {}.", about(commit)),
        None => "The version running was not deployed from Polybius.".to_owned(),
    });
    match (&d.waiting, d.ahead) {
        (Some(commit), Some(n)) => {
            lines.push(format!(
                "Waiting on {}: {}, {n} commit{} ahead.",
                d.branch,
                about(commit),
                if n == 1 { "" } else { "s" }
            ));
        }
        (Some(commit), None) => lines.push(format!("On {}: {}.", d.branch, about(commit))),
        (None, _) if d.deployed.is_some() => lines.push(format!("Nothing new on {}.", d.branch)),
        (None, _) => {}
    }
    match &d.state {
        DeployState::Idle => {
            if let Some(problem) = &d.problem {
                lines.push(format!("It cannot deploy: {problem}"));
            }
        }
        DeployState::Running { commit, step, started_at } => {
            let minutes = (now() - started_at).max(0) / 60_000;
            let what = commit.as_deref().map(short).unwrap_or_default();
            lines.push(format!("Deploying {what}: {}, for {minutes} min so far.", step.to_lowercase()));
        }
        DeployState::Failed { commit, problem, log, .. } => {
            let what = commit.as_deref().map(short).unwrap_or_default();
            lines.push(format!("The last attempt ({what}) failed: {problem}."));
            if !log.is_empty() {
                lines.push(log.clone());
            }
        }
    }
    if d.can_roll_back {
        lines.push(match &d.previous {
            Some(commit) => format!("A rollback puts {} back.", short(commit)),
            None => "A rollback puts the version before back.".to_owned(),
        });
    }
    let users = crate::auth::all_users(&state.db).await?;
    let granted: Vec<String> =
        users.iter().filter(|u| u.may_deploy && !u.is_admin).map(|u| format!("@{}", u.username)).collect();
    lines.push(if granted.is_empty() {
        "Only the admin deploys (`polybius deploy allow USERNAME` lets someone).".to_owned()
    } else {
        format!("The admin deploys, and so may {}.", granted.join(", "))
    });
    lines.push(format!("The log: {}", log_of(&state.data).display()));
    Ok(lines.join("\n"))
}

/// Whether a party may deploy Polybius (and roll it back): the admin always, anyone else once the admin lets them.
pub fn may_deploy(user: &User) -> bool {
    user.is_admin || user.may_deploy
}

fn deployers_only(me: &User) -> ApiResult<()> {
    if may_deploy(me) {
        Ok(())
    } else {
        Err(ApiError::Forbidden("Only the admin, and those the admin lets, deploy Polybius.".into()))
    }
}

/// Lets a party (a member or an agent) deploy Polybius, or no longer: the admin's to decide, and the admin always may.
/// Answers the party as it is now, and tells everyone.
pub async fn grant(state: &AppState, user_id: Id, on: bool) -> ApiResult<User> {
    let user = crate::auth::user_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    if user.is_admin {
        return Err(ApiError::BadRequest("The admin always may deploy.".into()));
    }
    state.db.conn().await.execute("UPDATE users SET may_deploy = ?1 WHERE id = ?2", (on, user_id)).await?;
    let user = crate::auth::user_by_id(&state.db, user_id).await?.ok_or(ApiError::Internal)?;
    tracing::info!("@{} {} deploy Polybius", user.username, if on { "may now" } else { "may no longer" });
    state.live.send_all(Event::UserUpdated(user.clone()));
    Ok(user)
}

/// `PUT /api/deploy/grants/{id}`: lets a party deploy, or no longer (the admin only).
pub async fn set_grant(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    UrlPath(id): UrlPath<Id>,
    Json(form): Json<DeployGrant>,
) -> ApiResult<Json<User>> {
    if !me.is_admin {
        return Err(ApiError::Forbidden("Only the admin decides who may deploy Polybius.".into()));
    }
    to_completion(async move { Ok(Json(grant(&state, id, form.may_deploy).await?)) }).await
}

/// `GET /api/deploy`: the deployment (those who may deploy).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Deployment>> {
    deployers_only(&me)?;
    Ok(Json(overview(&state).await?))
}

/// `PUT /api/deploy`: chooses the source's channel and branch (those who may deploy).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditDeployment>,
) -> ApiResult<Json<Deployment>> {
    deployers_only(&me)?;
    to_completion(async move {
        choose(&state, form.channel, form.branch.as_deref()).await?;
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// `POST /api/deploy`: deploys the source's branch (those who may deploy); it goes on in the background.
pub async fn deploy_now(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Deployment>> {
    deployers_only(&me)?;
    to_completion(async move {
        start(&state, &me, None).await?;
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// `POST /api/deploy/rollback`: puts the version before back (those who may deploy); it goes on in the background.
pub async fn rollback(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Deployment>> {
    deployers_only(&me)?;
    to_completion(async move {
        roll_back(&state, &me).await?;
        Ok(Json(overview(&state).await?))
    })
    .await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The tests that start a deploy take turns: there is one deploy at a time.
    pub(crate) async fn one_deploy_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
        static DEPLOYS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        DEPLOYS.lock().await
    }

    /// A workspace of its own: Ada (the admin), Bo and Cy (members) and Claude (the agent).
    pub(crate) async fn people(name: &str) -> (AppState, PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-deployers-{}-{name}", std::process::id()));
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
                        ('claude', 'Claude', '!', 0, 1, 0);",
            )
            .await
            .unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    /// A party as the server reads them for a request.
    async fn as_now(state: &AppState, user: &User) -> CurrentUser {
        CurrentUser(crate::auth::user_by_id(&state.db, user.id).await.unwrap().unwrap())
    }

    #[tokio::test]
    async fn only_the_admin_decides_who_may_deploy() {
        let (state, data, users) = people("grants").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        assert!(ada.may_deploy && !bo.may_deploy && !cy.may_deploy && !claude.may_deploy);
        let form = |on| Json(DeployGrant { may_deploy: on });
        // Not a member, even one who may deploy.
        let refused = set_grant(State(state.clone()), as_now(&state, bo).await, UrlPath(cy.id), form(true)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let mut heard = state.live.listen();
        let Json(granted) =
            set_grant(State(state.clone()), as_now(&state, ada).await, UrlPath(bo.id), form(true)).await.unwrap();
        assert!(granted.may_deploy);
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::UserUpdated(granted.clone())));
        let refused = set_grant(State(state.clone()), as_now(&state, bo).await, UrlPath(cy.id), form(true)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(!as_now(&state, cy).await.0.may_deploy);
        // The agent too; the admin always may; no one else.
        grant(&state, claude.id, true).await.unwrap();
        assert!(as_now(&state, claude).await.0.may_deploy);
        assert!(matches!(grant(&state, ada.id, false).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(grant(&state, 99, true).await, Err(ApiError::NotFound(_))));
        // Taken back.
        let Json(taken) =
            set_grant(State(state.clone()), as_now(&state, ada).await, UrlPath(bo.id), form(false)).await.unwrap();
        assert!(!taken.may_deploy);
        assert!(!as_now(&state, bo).await.0.may_deploy);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_admin_and_those_let_deploy() {
        let _one = one_deploy_at_a_time().await;
        let (state, data, users) = people("checks").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        grant(&state, bo.id, true).await.unwrap();
        let forbidden = |r: &ApiResult<Json<Deployment>>| matches!(r, Err(ApiError::Forbidden(_)));
        // The admin, and Bo (let): each reaches the deploy, which stops at what is missing here (its source).
        for who in [ada, bo] {
            assert!(view(State(state.clone()), as_now(&state, who).await).await.is_ok());
            let deployed = deploy_now(State(state.clone()), as_now(&state, who).await).await;
            assert!(
                matches!(&deployed, Err(ApiError::BadRequest(said)) if said.starts_with("Choose the channel")),
                "{:?}",
                deployed.err()
            );
            let rolled = rollback(State(state.clone()), as_now(&state, who).await).await;
            assert!(matches!(rolled, Err(ApiError::BadRequest(_))));
            let branch = EditDeployment { channel: None, branch: Some("main".into()) };
            let Json(chosen) = edit(State(state.clone()), as_now(&state, who).await, Json(branch)).await.unwrap();
            assert_eq!(chosen.branch, "main");
        }
        // Cy (not let): nothing.
        assert!(forbidden(&view(State(state.clone()), as_now(&state, cy).await).await));
        assert!(forbidden(&deploy_now(State(state.clone()), as_now(&state, cy).await).await));
        assert!(forbidden(&rollback(State(state.clone()), as_now(&state, cy).await).await));
        let branch = EditDeployment { channel: None, branch: Some("dev".into()) };
        assert!(forbidden(&edit(State(state.clone()), as_now(&state, cy).await, Json(branch)).await));
        // Who may deploy is said in the deployment's words.
        assert!(described(&state).await.unwrap().contains("The admin deploys, and so may @bo."));
        grant(&state, bo.id, false).await.unwrap();
        assert!(forbidden(&deploy_now(State(state.clone()), as_now(&state, bo).await).await));
        assert!(described(&state).await.unwrap().contains("Only the admin deploys"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_server_says_which_version_it_runs() {
        let (state, data, users) = people("version").await;
        // From its own endpoint, and with the workspace a page reads each time its live connection opens.
        let Json(version) = current(as_now(&state, &users[1]).await).await;
        assert_eq!(serde_json::to_value(&version).unwrap(), serde_json::json!({ "commit": "dev" }));
        let Json(workspace) = crate::chat::workspace(State(state.clone()), as_now(&state, &users[1]).await).await.unwrap();
        assert_eq!(workspace.version, running());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_agent_says_for_whom() {
        let ada = User {
            id: 1,
            username: "ada".into(),
            display_name: "Ada".into(),
            is_admin: true,
            is_agent: false,
            avatar: None,
            may_deploy: true,
            github_login: None,
            github_id: None,
            bio: String::new(),
        };
        assert_eq!(asked_by(Some(&ada)), ", asked by Ada");
        assert_eq!(asked_by(None), "");
    }

    #[test]
    fn versions_name_their_commit() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(commit_in(&format!("polybius 0.0.0 (commit {id})")), Some(id.to_owned()));
        assert_eq!(commit_in("polybius 0.0.0"), None);
        assert_eq!(commit_in("polybius 0.0.0 (commit nonsense)"), None);
        assert!(version().starts_with("polybius "));
        // (A test is not built by a deploy.)
        assert_eq!(running(), "dev");
        assert_eq!(short(id), "0123456");
    }

    #[test]
    fn logs_lose_their_colours() {
        assert_eq!(plain("\u{1b}[1m\u{1b}[32mCompiling\u{1b}[0m polybius\r"), "Compiling polybius");
    }

    #[test]
    fn swaps_keep_the_one_before() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-test-{}", now()));
        std::fs::create_dir_all(&root).unwrap();
        let (current, new) = (root.join("polybius"), root.join("polybius.new"));
        std::fs::write(&current, "one").unwrap();
        std::fs::write(&new, "two").unwrap();
        swap_in(&new, &current).unwrap();
        assert_eq!(std::fs::read_to_string(&current).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(beside(&current, ".old")).unwrap(), "one");
        exchange(&current).unwrap();
        assert_eq!(std::fs::read_to_string(&current).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(beside(&current, ".old")).unwrap(), "two");
        assert!(!beside(&current, ".rollback").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_restart_comes_once_the_agent_is_done_and_only_then_swaps_the_version() {
        use crate::resident::{
            self, Happening,
            tests::{QUICK, fake_claude, folder, next},
        };
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let data = std::env::temp_dir().join(format!("polybius-deploy-restart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(data.clone()).await.unwrap();
        // The running version, and a new build staged beside it.
        let (exe, web, build) = (data.join("bin/polybius"), data.join("web"), data.join("build"));
        for dir in [exe.parent().unwrap(), &web, &build.join("site")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&exe, "old binary").unwrap();
        std::fs::write(web.join("index.html"), "old page").unwrap();
        std::fs::write(build.join("polybius"), "new binary").unwrap();
        std::fs::write(build.join("site/index.html"), "new page").unwrap();
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let staged = stage(&build.join("polybius"), &build.join("site"), &exe, &web, commit).unwrap();
        let in_place = || (std::fs::read_to_string(&exe).unwrap(), std::fs::read_to_string(web.join("index.html")).unwrap());
        // The agent is at work in a conversation, with a task in the background.
        let place = (9111, None);
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        resident::spawn_with(place, 7, fake_claude("restart"), resident::tests::data(), sender, QUICK).unwrap();
        resident::send(place, "go on in the background").await.unwrap();
        let answered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let watching = {
            let answered = answered.clone();
            tokio::spawn(async move {
                loop {
                    match next(&mut events).await {
                        Happening::Result { text, .. } => answered.lock().unwrap().push(text),
                        Happening::Closed { .. } => break,
                        _ => {}
                    }
                }
            })
        };
        let wait = crate::work::tests::quick_wait(|at| at.0 == 9111, Duration::from_secs(20));
        let mut told = Vec::new();
        let mut at_restart = None;
        let mut installed = None;
        let writing = polybius_protocol::DraftUpdate { channel_id: 5, body: "Half a thought".into(), ..Default::default() };
        let problem = restart_with(
            &state,
            &wait,
            |stage| {
                // Someone writes while it waits.
                state.live.drafts(|d| d.update(1, 1, writing.clone(), Vec::new(), &[1, 2], now()));
                told.push((stage, in_place(), served_in(&web)));
            },
            || {
                installed = Some(staged.swap_in().map_err(|e| e.to_string())?);
                Ok(())
            },
            || {
                let agent = (answered.lock().unwrap().clone(), resident::is_live(place), crate::work::paused());
                at_restart = Some((agent, in_place(), served_in(&web)));
                std::io::Error::other("no restart in a test")
            },
        )
        .await;
        // It restarted only once the session had finished its work (told once that a restart waits) and closed.
        assert_eq!(problem, "no restart in a test");
        let ((answers, live, paused), files, served) = at_restart.unwrap();
        assert_eq!(answers, ["Started it.", "It finished.", "Noted."]);
        assert!(!live && paused);
        assert_eq!(told.first().map(|t| t.0), Some(crate::work::Waiting::Working(1)));
        assert_eq!(told.last().map(|t| t.0), Some(crate::work::Waiting::Closing));
        // While it waited, the old version stayed in place, its page served as the running server's; the new one, its
        // web client stamped with its commit, went in place only at the restart.
        for (_, files, served) in &told {
            assert_eq!(files, &("old binary".to_owned(), "old page".to_owned()));
            assert_eq!(served, "dev");
        }
        assert_eq!(files, ("new binary".to_owned(), "new page".to_owned()));
        assert_eq!(served, commit);
        // What was written while it waited is kept, for the server it restarts into.
        let kept: String = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM drafts WHERE user_id = 1 AND channel_id = 5", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(kept, "Half a thought");
        // The restart failed: the agent works again, and what ran comes back.
        assert!(!crate::work::paused());
        installed.unwrap().undo();
        assert_eq!(in_place(), ("old binary".to_owned(), "old page".to_owned()));
        assert_eq!(served_in(&web), "dev");
        tokio::time::timeout(Duration::from_secs(5), watching).await.unwrap().unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(folder("restart"));
    }

    #[test]
    fn the_client_served_is_named_by_its_stamp() {
        let web = std::env::temp_dir().join(format!("polybius-deploy-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&web);
        std::fs::create_dir_all(&web).unwrap();
        // No stamp: the binary's own commit (none in a test, so dev).
        assert_eq!(served_in(&web), "dev");
        let id = "89abcdef0123456789abcdef0123456789abcdef";
        std::fs::write(web.join(STAMP), format!("{id}\n")).unwrap();
        assert_eq!(served_in(&web), id);
        // Not a commit: as if there were none.
        std::fs::write(web.join(STAMP), "nonsense").unwrap();
        assert_eq!(served_in(&web), "dev");
        std::fs::remove_dir_all(&web).unwrap();
    }

    #[test]
    fn a_web_client_put_back_is_dated_now() {
        let web = std::env::temp_dir().join(format!("polybius-deploy-freshen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&web);
        std::fs::create_dir_all(web.join("ui")).unwrap();
        let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for name in ["index.html", "ui/blur.js"] {
            std::fs::write(web.join(name), "x").unwrap();
            std::fs::File::options().write(true).open(web.join(name)).unwrap().set_modified(long_ago).unwrap();
        }
        freshen(&web);
        for name in ["index.html", "ui/blur.js"] {
            let modified = std::fs::metadata(web.join(name)).unwrap().modified().unwrap();
            assert!(modified.elapsed().unwrap() < Duration::from_secs(60), "{name} is dated now");
            assert_eq!(std::fs::read_to_string(web.join(name)).unwrap(), "x");
        }
        std::fs::remove_dir_all(&web).unwrap();
    }

    #[tokio::test]
    async fn the_conversation_hears_once_that_the_deploy_waits() {
        use crate::work::Waiting;
        let (state, data, users) = people("waits").await;
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'polybius', 1, 0)", ())
            .await
            .unwrap();
        let channel = crate::chat::all_channels(&state.db).await.unwrap()[0].id;
        let mut told = watcher(&state, Some(channel), users[0].id, "Deploy");
        for stage in [Waiting::Working(2), Waiting::Working(1), Waiting::Working(3), Waiting::LastCall(1), Waiting::Closing] {
            told(stage);
        }
        let said = || async {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM messages WHERE channel_id = ?1", [channel]).await.unwrap();
            let mut said = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                said.push(row.get::<String>(0).unwrap());
            }
            said
        };
        let mut heard = Vec::new();
        for _ in 0..50 {
            heard = said().await;
            if !heard.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(heard, ["Deploy ready: waiting for the agent to finish (2 conversations)…"]);
        assert_eq!(said().await, heard, "said once, not again");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
