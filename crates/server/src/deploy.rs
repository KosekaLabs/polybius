//! Polybius installing an update of itself (see `updates` for where updates come from and who asks for them). The
//! commit followed in the update source is fetched and checked out in a build folder kept between updates
//! (`POLYBIUS_BUILD`, by default the program folder's `build/` in the new layout and `~/polybius-build` in the legacy
//! one, so each build compiles only what changed; `CARGO_TARGET_DIR` is honoured), built with the server's own toolchain (cargo and Trunk, from `~/.cargo/bin` and `~/.local/node/bin` or
//! the `PATH`) at the lowest priority, its new binary tried, the database backed up, and the binary and the web client
//! (stamped with their commit, in its `version` file) copied beside the running ones. At the restart, they are put in
//! place of the running ones by renames, together, each keeping the one before as `.old`, and the server restarts into
//! the new binary: the same process (to systemd, or to the terminal that started it) runs the new program, with the
//! same arguments and environment. So the web client served is always the running server's: a page asks for a reload
//! only when one brings a new client. What it says of how it goes is kept for the Updates section: "Updating to v1 ·
//! abc1234…", then "Updated to v1 · abc1234" from the new server once it serves (or why the update failed). Nothing is
//! posted in a conversation: no message speaks for whoever started it, a person or an agent (an agent that updates says
//! so itself, as itself). A notice an earlier version posted is still changed in place. A rollback puts the `.old` ones back and restarts the same
//! way; and a binary just installed that cannot start is rolled back by itself when it is started again (systemd does
//! so).
//!
//! One update at a time. Its log is `update.log` (in the program folder's `logs/`, or the legacy data folder); what a
//! restart is for, the commit of the version kept for a rollback, and the last notice, are in `update.json` (in the
//! program's folder, or the legacy data folder). The restart that moves the folders to the new layout goes the same
//! way (see `layout::migrate`).
//!
//! A restart (an update's, or a rollback's) waits for the agent to reach a safe point first (see `work::safe_point`).
//! The wait holds only the restart, never the conversations: what is asked of the agent meanwhile is answered as
//! usual. The sessions at work are told once that a restart waits, to finish or commit what is under way and start
//! nothing long, and the work under way finishes and comes in as usual, 10 minutes at most. Then nothing new starts
//! (what is asked waits, kept, and runs again once the server is back), and the sessions still at work are told the
//! restart comes in 2 minutes, to commit what is done and say where they stand; past those, they are stopped, their
//! commits come onto the main branch, what they left uncommitted onto a branch of its own, and what they were asked
//! runs again after the restart. The notice says once that it waits, and the update's state says for what.

use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{Json, extract::State};
use polybius_protocol::{
    Id, UpdateNotice, UpdateState, User,
    words::{Words, counted, words},
};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult},
    layout::Layout,
};

/// How long each build (the server's, the web client's) may take.
pub(crate) const BUILD_TIME: Duration = Duration::from_secs(3 * 60 * 60);
/// How long getting the source may take.
pub(crate) const SOURCE_TIME: Duration = Duration::from_secs(10 * 60);
/// How many of its log's last lines a failed update shows.
const TAIL: usize = 25;
/// How many copies of the database updates keep in the workspace's folder (when backups go nowhere).
const KEEP_COPIES: usize = 10;
/// The file that marks a build folder as Polybius's own (in its `.git`): no other folder is ever cleaned for a build.
const MARK: &str = "polybius-build";
/// How long a restart waits for the agent to finish what it is doing.
const AGENT_WAIT: Duration = Duration::from_secs(10 * 60);
/// Then how long the agent has, once told that the restart comes.
const LAST_CALL: Duration = Duration::from_secs(2 * 60);
/// How long the agent's sessions have to close, their changes coming in, once the wait is over.
const CLOSING: Duration = Duration::from_secs(2 * 60);

/// The commit this binary was built from, when an update built it.
pub const COMMIT: Option<&str> = option_env!("POLYBIUS_COMMIT");
/// What the update that built this binary followed (`v1`, `dev`, `v1-alameda.0`), when one built it.
pub const FOLLOWED: Option<&str> = option_env!("POLYBIUS_REF");
/// When the update that built this binary began, in milliseconds since 1970, when one built it.
const BUILT_AT: Option<&str> = option_env!("POLYBIUS_BUILT_AT");
/// The file in the web client's folder that names the commit an update built it from.
const STAMP: &str = "version";

/// One update (or rollback) at a time, and where the current or last one stands.
static RUNNING: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);
static PHASE: LazyLock<Mutex<UpdateState>> = LazyLock::new(|| Mutex::new(UpdateState::Idle));
/// Held while git works in the build folder (an update getting its source, a check listing new commits), so two never
/// meet there.
pub(crate) static FOLDER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What `polybius version` prints: the version, and the commit an update built it from, with what it followed.
pub fn version() -> String {
    let followed = FOLLOWED.map(|f| format!(" from {f}")).unwrap_or_default();
    match COMMIT {
        Some(commit) => format!("polybius {} (commit {commit}){followed}", env!("CARGO_PKG_VERSION")),
        None => format!("polybius {}", env!("CARGO_PKG_VERSION")),
    }
}

/// When this binary was built, if an update built it; else when it was put in place (its file's date), if known.
pub fn built_at(layout: &Layout) -> Option<i64> {
    if let Some(at) = BUILT_AT.and_then(|at| at.parse().ok()) {
        return Some(at);
    }
    let modified = std::fs::metadata(layout.program()?).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// The commit of the web client the server serves, as a page compares it with its own (a reload brings that client).
/// See `served_in`.
pub fn running(layout: &Layout) -> String {
    served_in(&web(layout))
}

/// The commit of the web client in the folder `web`: as its update stamped it; else, without a stamp, the one this
/// binary was built from (an update put both in place together); else `dev` (a local build, which never asks for a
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
pub async fn current(State(state): State<AppState>, CurrentUser(_): CurrentUser) -> Json<polybius_protocol::Version> {
    Json(polybius_protocol::Version { commit: running(&state.layout) })
}

/// The commit named in what `polybius version` printed, if it names one.
fn commit_in(printed: &str) -> Option<String> {
    let rest = printed.split_once("(commit ")?.1;
    let id = rest.split(')').next()?.trim();
    crate::repos::is_object_id(id).then(|| id.to_owned())
}

/// A commit as people read it: its first seven characters.
pub(crate) fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

/// A version as people read it: what it followed and its commit ("v1 · abc1234"), or its commit alone.
pub(crate) fn named(followed: Option<&str>, commit: &str) -> String {
    match followed.filter(|f| !f.is_empty()) {
        Some(followed) => format!("{followed} · {}", short(commit)),
        None => short(commit),
    }
}

/// What an update leaves for the server that comes after it (`Layout::update_record`).
#[derive(Default, Serialize, Deserialize)]
struct Record {
    /// The commit of the version kept beside the running one (`.old`) for a rollback, if known.
    #[serde(default)]
    previous: Option<String>,
    /// The restart under way, until the new server says it serves.
    #[serde(default)]
    restart: Option<Restart>,
    /// The last thing said about an update or a rollback, for the Updates section.
    #[serde(default)]
    last: Option<UpdateNotice>,
}

/// What a restart is for.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Why {
    // (Named so in the records an earlier version wrote.)
    #[serde(rename = "deploy")]
    Update,
    Rollback,
    /// A version just installed did not start, and the one before was put back.
    Recovery,
    /// The folders move to the new layout (see `layout::migrate`).
    Moved,
}

/// A restart: what it is for, the commit it brings and what that followed, by whom, the notice to change once it is
/// done, and how many times the new binary started without saying it serves.
#[derive(Serialize, Deserialize)]
struct Restart {
    why: Why,
    commit: Option<String>,
    /// What the commit brought followed (`v1`), if known.
    #[serde(default)]
    followed: Option<String>,
    /// For a recovery, the commit of the version that did not start.
    #[serde(default)]
    failed: Option<String>,
    /// The conversation an earlier version told, which hears the outcome in a message of its own (this version
    /// changes its notice instead, and leaves this empty).
    #[serde(default)]
    channel: Option<Id>,
    by: Id,
    #[serde(default)]
    starts: u32,
    /// For whom the agent updated, when it did.
    #[serde(default)]
    asked_by: Option<Id>,
    /// The notice to change once the restart is done, if one was posted.
    #[serde(default)]
    notice: Option<Id>,
}

/// The record, from its file, else from the one an earlier version kept it in (when the new one is not there yet).
fn read_record(layout: &Layout) -> Record {
    let read = |path: PathBuf| std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    read(layout.update_record()).or_else(|| read(layout.earlier_update_record())).unwrap_or_default()
}

/// Writes the record (a temporary file beside it first, then renamed over it), and forgets an earlier version's.
fn write_record(layout: &Layout, record: &Record) -> std::io::Result<()> {
    let path = layout.update_record();
    let mut part = OsString::from(".");
    part.push(path.file_name().unwrap_or_default());
    part.push(".part");
    let part = path.with_file_name(part);
    std::fs::write(&part, serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, &path)?;
    let _ = std::fs::remove_file(layout.earlier_update_record());
    Ok(())
}

/// Whether this workspace was ever updated (deployed, as it was called) by Polybius: it kept a log or a record of it.
pub(crate) fn ever_updated(layout: &Layout) -> bool {
    [layout.update_log(), layout.earlier_update_log(), layout.update_record(), layout.earlier_update_record()]
        .iter()
        .any(|path| path.is_file())
}

/// The last thing said about an update or a rollback, if anything was.
pub(crate) fn last_notice(layout: &Layout) -> Option<UpdateNotice> {
    read_record(layout).last
}

/// Keeps what was last said about an update or a rollback, for the Updates section.
fn remember(layout: &Layout, said: &Words) {
    let mut record = read_record(layout);
    record.last = Some(UpdateNotice { text: said.english(), at: now(), words: Some(said.clone()) });
    if let Err(e) = write_record(layout, &record) {
        tracing::warn!("Could not keep what was said about the update: {e}");
    }
}

/// Adds a line to an update's log.
pub(crate) fn note(log: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{line}");
    }
}

/// The last lines of an update's log, without the terminal's colour codes.
pub(crate) fn tail(log: &Path) -> String {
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

pub(crate) fn phase() -> UpdateState {
    PHASE.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn set_phase(phase: UpdateState) {
    *PHASE.lock().unwrap_or_else(PoisonError::into_inner) = phase;
}

fn step(commit: &str, step: Words, started_at: i64) {
    set_phase(UpdateState::Running { commit: Some(commit.to_owned()), step: step.english(), started_at, said: Some(step) });
}

/// Changes what the update (or rollback) under way says it does.
fn set_step(now: Words) {
    if let UpdateState::Running { step, said, .. } = &mut *PHASE.lock().unwrap_or_else(PoisonError::into_inner) {
        *step = now.english();
        *said = Some(now);
    }
}

/// "1 conversation", "3 conversations", for each reader's language.
fn conversations_said(count: usize) -> Words {
    counted(count, "{n} conversation", "{n} conversations")
}

/// How a restart waits for the agent (`what`: "An update" or "A rollback", as the sessions are told).
fn agent_wait(what: &str) -> crate::work::Wait {
    let minutes = LAST_CALL.as_secs() / 60;
    crate::work::Wait {
        cap: AGENT_WAIT,
        note: format!(
            "{what} is waiting to restart Polybius: finish or commit what is under way, then end your turn; don't start \
             long work until the restart."
        ),
        last_call: LAST_CALL,
        notice: format!("Polybius restarts in {minutes} minutes: commit what is done now, and say where you are."),
        closing: CLOSING,
        poll: Duration::from_secs(1),
        among: |_| true,
    }
}

/// Shows how a restart's wait for the agent goes, in the update's state and the log.
fn waiting(stage: crate::work::Waiting) {
    use crate::work::Waiting;
    let now = match stage {
        Waiting::Working(count) => {
            words("Waiting for the agents to finish in {conversations}").with("conversations", conversations_said(count))
        }
        Waiting::LastCall(count) => {
            words("Waiting for the agents: told them in {conversations} that Polybius restarts in {minutes} minutes")
                .with("conversations", conversations_said(count))
                .with("minutes", LAST_CALL.as_secs() / 60)
        }
        Waiting::Closing => words("Closing the agents' sessions"),
    };
    tracing::info!("{now}");
    set_step(now);
}

/// What hears how a restart's wait goes: the update's state and log, and, once, its notice, which then says that it
/// waits: "Updating to v1 · abc1234: waiting for the agents to finish in 2 conversations…" (`doing`: what the notice
/// said, without its ellipsis).
fn watcher(state: &AppState, notice: Option<Notice>, doing: Words) -> impl FnMut(crate::work::Waiting) + use<> {
    let state = state.clone();
    let mut said = false;
    move |stage| {
        waiting(stage);
        if let crate::work::Waiting::Working(count) = stage
            && !said
        {
            said = true;
            let body = words("{doing}: waiting for the agents to finish in {conversations}…")
                .with("doing", doing.clone())
                .with("conversations", conversations_said(count));
            let state = state.clone();
            tokio::spawn(async move { tell(&state, notice, body).await });
        }
    }
}

/// `path` with `suffix` added to its name (`polybius.old`, `web.new`).
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// The web client's folder (`Layout::web`), absolute.
pub(crate) fn web(layout: &Layout) -> PathBuf {
    let web = layout.web();
    std::path::absolute(&web).unwrap_or(web)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The `PATH` builds run with: the toolchain's usual places first (a service's `PATH` lacks them), then the server's.
pub(crate) fn build_path() -> OsString {
    let mut dirs = Vec::new();
    if let Some(home) = home() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/node/bin"));
    }
    // (CUDA's compiler, where NVIDIA's packages put it, for the server built for the graphics card.)
    let cuda = PathBuf::from("/usr/local/cuda/bin");
    if cuda.is_dir() {
        dirs.push(cuda);
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Where the builds in `build` put what they make: `CARGO_TARGET_DIR` if it is set, else the build's `target`.
pub(crate) fn target_of(build: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").filter(|t| !t.is_empty()).map(PathBuf::from);
    match target {
        Some(target) if target.is_absolute() => target,
        Some(target) => build.join(target),
        None => build.join("target"),
    }
}

/// Where the release build puts the server's binary.
fn built_binary(build: &Path) -> PathBuf {
    target_of(build).join("release").join("polybius")
}

/// The Cargo target folder updates build in, for its clean (see `builds`): only in a build folder Polybius made (marked
/// so), and only inside it (a `CARGO_TARGET_DIR` elsewhere is the server's admin's own, never cleaned).
pub(crate) fn update_target(layout: &Layout) -> Option<PathBuf> {
    let build = layout.build()?;
    let target = target_of(&build);
    (build.join(".git").join(MARK).is_file() && target.starts_with(&build) && target != build).then_some(target)
}

/// The Cargo target previews build in (see `previews`): their build folder's own `target`, beside the updates' build
/// folder, once Polybius made that folder. Never the updates' target: two checkouts building in one target are taken by
/// Cargo for the same crates, and what one built could be taken for the other's (a preview built against the protocol
/// of the last update, or an update against a preview's).
pub(crate) fn previews_target(layout: &Layout) -> Option<PathBuf> {
    let build = beside(&layout.build()?, "-previews");
    build.join(".git").join(MARK).is_file().then(|| build.join("target"))
}

/// Whether an update (or a rollback) is under way.
pub(crate) fn under_way() -> bool {
    RUNNING.try_lock().is_err()
}

/// The build folder (`Layout::build`), if Polybius may build there: outside the workspace's folder, and either made by
/// Polybius (marked so) or empty (a build cleans its folder). Else why not.
pub(crate) fn usable_build_folder(layout: &Layout) -> Result<PathBuf, String> {
    let build = layout.build().ok_or("There is no folder to build in: set POLYBIUS_BUILD.")?;
    usable_as_build(layout, build)
}

/// `build`, if Polybius may build there: outside the workspace's folder, and either made by Polybius (marked so) or
/// empty. Else why not.
pub(crate) fn usable_as_build(layout: &Layout, build: PathBuf) -> Result<PathBuf, String> {
    if layout.overlaps(&build) {
        return Err("The build folder (POLYBIUS_BUILD) must be outside the workspace's folder.".into());
    }
    let ours = build.join(".git").join(MARK).is_file();
    let empty = std::fs::read_dir(&build).map_or(true, |mut entries| entries.next().is_none());
    if !ours && !empty {
        return Err(format!(
            "{} has files in it that Polybius did not put there: give POLYBIUS_BUILD an empty or new folder.",
            build.display()
        ));
    }
    Ok(build)
}

/// Makes the build folder a git repository of Polybius's own, the first time (kept from then on).
pub(crate) async fn prepare_build_folder(state: &AppState, build: &Path, log: Option<&Path>) -> Result<(), String> {
    let mark = build.join(".git").join(MARK);
    if mark.is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(build).map_err(|e| format!("{} could not be made: {e}", build.display()))?;
    let mut command = state.git.command();
    command.arg("-C").arg(build).args(["init", "--quiet", "--initial-branch=build"]);
    match log {
        Some(log) => {
            logged(&mut command, log)?;
            finish(command, SOURCE_TIME, "git init").await?;
        }
        None => {
            let output = command.output().await.map_err(|e| format!("git could not start: {e}"))?;
            if !output.status.success() {
                return Err(format!("git init failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
            }
        }
    }
    std::fs::write(&mark, "This folder is where Polybius builds its updates: it changes it as it needs.\n")
        .map_err(|e| format!("{} could not be marked: {e}", build.display()))
}

/// Where the commits of what is followed are kept in the build folder, once fetched (`refs/remotes/source/v1`).
pub(crate) fn fetched_as(followed: &str) -> String {
    format!("refs/remotes/source/{followed}")
}

/// What an update builds: its source (a git address or a folder), the reference followed there (`refs/heads/v1`,
/// `refs/tags/v1-alameda.0`) and how people read it (`v1`), and the commit it leads to.
#[derive(Clone, Debug)]
pub struct Target {
    pub source: String,
    pub reference: String,
    pub followed: String,
    pub commit: String,
}

/// What an update works with, once everything it needs is there.
struct Ready {
    target: Target,
    build: PathBuf,
    path: OsString,
}

/// Checks what an update needs: the server's own binary, a build folder of Polybius's own outside the workspace,
/// cargo and Trunk. What is missing is said as a `BadRequest`.
async fn ready(state: &AppState, target: Target) -> ApiResult<Ready> {
    let missing = |text: String| ApiError::BadRequest(text.into());
    state.git.available()?;
    if state.layout.program().is_none() {
        return Err(missing("The server cannot tell where its own binary is.".into()));
    }
    let build = usable_build_folder(&state.layout).map_err(missing)?;
    let path = build_path();
    for program in ["cargo", "trunk"] {
        if !std::env::split_paths(&path).any(|dir| dir.join(program).is_file()) {
            return Err(missing(format!(
                "{program} is not installed on the server (looked in ~/.cargo/bin, ~/.local/node/bin and the PATH)."
            )));
        }
    }
    Ok(Ready { target, build, path })
}

/// Why an update cannot start here, if it cannot (what `ready` would say, without a target).
pub(crate) async fn cannot_start(state: &AppState) -> Option<String> {
    let target = Target { source: String::new(), reference: String::new(), followed: String::new(), commit: String::new() };
    match ready(state, target).await {
        Ok(_) => None,
        Err(ApiError::BadRequest(problem)) => Some(problem.english()),
        Err(e) => Some(e.to_string()),
    }
}

/// An update's (or a rollback's) notice an earlier version posted in a conversation, changed in place as it goes on.
#[derive(Clone, Copy)]
struct Notice {
    message: Id,
}

/// Keeps what an update or a rollback says of how it goes for the Updates section. Nothing is posted in a
/// conversation (there is no notice to change: `None`).
fn announce(state: &AppState, said: &Words) -> Option<Notice> {
    remember(&state.layout, said);
    None
}

/// Changes the notice of an update or a rollback in place (if one was posted), and keeps what it says for the Updates
/// section.
async fn tell(state: &AppState, notice: Option<Notice>, said: Words) {
    remember(&state.layout, &said);
    let Some(Notice { message }) = notice else { return };
    let state = &state.in_workspace_of(message);
    match crate::chat::change_notice(&state.db, message, &said.into()).await {
        Ok(_) => {
            if let Err(e) = crate::chat::retell(state, message).await {
                tracing::warn!("Could not tell how the update goes: {e}");
            }
        }
        Err(e) => tracing::warn!("Could not change the update's notice: {e}"),
    }
}

/// Tells every agent something of an update or a restart (who started it, its build done, the restart beginning), as a
/// small notice: into each session's turn under way, else with its next input, and kept for its `notices` tool (see
/// `work::tell_every_session`); its `session` tool says how the update goes.
async fn tell_agents(text: &str) {
    let reached = crate::work::tell_every_session(text).await;
    tracing::info!("The agents' sessions are told of the update ({reached})");
}

/// Who did something, in words for the agents: `Ada`, or `Claude, for Ada` when an agent did it for someone.
fn by_whom(who: &User, asker: Option<&User>) -> String {
    match asker {
        Some(asker) if asker.id != who.id => format!("{}, for {}", who.display_name, asker.display_name),
        _ => who.display_name.clone(),
    }
}

/// The time of day now, as the agents read it (`14:05 UTC`).
fn time_now() -> String {
    let at = crate::db::utc(now());
    format!("{} UTC", at.get(11..16).unwrap_or(&at))
}

/// What was done, and for whom, when the agent did it for someone: "Updated to v1 · abc1234, asked by Ada".
fn asked_by(done: Words, asker: Option<&User>) -> Words {
    match asker {
        Some(asker) => words("{done}, asked by {name}").with("done", done).with("name", &asker.display_name),
        None => done,
    }
}

/// Starts an update to `target`, by `who` (for `asker`, when the agent updates, from its session at `from`): answers the
/// commit it brings, and goes on in the background. Who may update is checked before.
pub async fn start(
    state: &AppState,
    who: &User,
    asker: Option<&User>,
    target: Target,
    from: Option<crate::jobs::Seat>,
) -> ApiResult<String> {
    let Ok(running) = RUNNING.clone().try_lock_owned() else {
        return Err(ApiError::Conflict("An update is under way already.".into()));
    };
    let ready = ready(state, target).await?;
    let started_at = now();
    let commit = ready.target.commit.clone();
    let version = named(Some(&ready.target.followed), &commit);
    step(&commit, words("Getting the source"), started_at);
    tracing::info!("{} updates Polybius to {version}, from {}", who.username, ready.target.source);
    let doing = asked_by(words("Updating to {version}").with("version", &version), asker);
    let notice = announce(state, &words("{doing}…").with("doing", doing.clone()));
    crate::updates::tell_under_way(state).await;
    tell_agents(&format!(
        "{} started an update of Polybius to {version} at {}. It builds now (your `session` tool says how far it is); \
         then Polybius restarts, once the work under way ends. Once it is back, it carries on the work the restart cut \
         short, and wakes every other agent once in its wake-ups' thread, in a fresh session (keep your handoff \
         current before you end).",
        by_whom(who, asker),
        time_now()
    ))
    .await;
    let asking = asker.cloned();
    let (state, who, asker, answer) = (state.clone(), who.clone(), asker.map(|a| a.id), commit.clone());
    tokio::spawn(async move {
        let _running = running;
        // (An update that works never comes back here: the server restarts into its new version.)
        if let Err(problem) = run(&state, &who, asker, ready, started_at, notice, doing).await {
            let log = state.layout.update_log();
            note(&log, &format!("The update failed: {problem}."));
            tracing::warn!("The update to {version} failed: {problem}");
            set_phase(UpdateState::Failed {
                commit: Some(commit.clone()),
                problem: problem.clone(),
                log: tail(&log),
                at: now(),
            });
            let failed = words("The update to {version} failed: {problem}.")
                .with("version", &version)
                .with("problem", crate::ended::perhaps_ours(&problem));
            tell(&state, notice, failed).await;
            // The agent that asked for it waits for the restart, which never comes: it is woken where it asked.
            if let (Some(seat), Some(asker)) = (from, asking) {
                let said = failed_words(&time_now(), &version, &problem, &tail(&log));
                crate::updates::wake_seat(&state, who.clone(), asker, seat, said);
            }
        }
    });
    Ok(answer)
}

/// What the agent that asked for an update is told when it failed (`at`, `version`, `problem`, the log's end `log`).
fn failed_words(at: &str, version: &str, problem: &str, log: &str) -> String {
    let log = log.trim();
    let log = if log.is_empty() { String::new() } else { format!("\n\nHow its log ends:\n```\n{log}\n```") };
    format!(
        "A note from Polybius: the update you asked for, to {version}, failed at {at}: {problem}. Polybius did not \
         restart and runs as before (`version` says more). Fix what failed and update again, or tell the person you \
         work for why not.{log}"
    )
}

/// Builds, tries, backs up, installs and restarts. Answers only if something failed (what is installed is then as it
/// was).
async fn run(
    state: &AppState,
    who: &User,
    asker: Option<Id>,
    ready: Ready,
    started_at: i64,
    notice: Option<Notice>,
    doing: Words,
) -> Result<(), String> {
    let log = state.layout.update_log();
    let target = &ready.target;
    let commit = target.commit.as_str();
    std::fs::write(
        &log,
        format!(
            "Updating to {commit}, {} of {}, asked by {} in {}.\n",
            target.followed,
            target.source,
            who.username,
            ready.build.display()
        ),
    )
    .map_err(|e| format!("its log could not be written ({e})"))?;
    check_out(state, &ready, &log).await.map_err(|e| format!("the source could not be checked out ({e})"))?;
    // (A clean of the build folders under way ends first: it never meets a build.)
    let _no_clean = crate::builds::hold().await;
    step(commit, words("Building the server"), started_at);
    build_server(&ready, &log).await.map_err(|e| format!("the server did not build ({e})"))?;
    step(commit, words("Building the web client"), started_at);
    build(&ready, &ready.build.join("crates/web"), &["trunk", "build", "--release", "--dist", "dist-release"], &log)
        .await
        .map_err(|e| format!("the web client did not build ({e})"))?;
    step(commit, words("Trying the new version"), started_at);
    let binary = built_binary(&ready.build);
    let site = ready.build.join("crates/web/dist-release");
    if !site.join("index.html").is_file() {
        return Err("the web client's build has no index.html".into());
    }
    let printed = try_binary(&binary).await?;
    note(&log, &format!("The new binary answers: {printed}"));
    // An agent's life, through the new version's own code (with a stand-in for its harness): a version that breaks
    // the agents is never installed.
    step(commit, words("Testing the agents"), started_at);
    let tested = self_test(&binary).await?;
    note(&log, &tested);
    // The interface, used as a person would in a real browser: a version that crashes there is never installed.
    step(commit, words("Trying the interface in a browser"), started_at);
    let tried = try_in_browser(&state.layout, &ready.build, &binary, &site).await?;
    note(&log, &tried);
    let version = named(Some(&target.followed), commit);
    // (With what its browser test said, so an agent watching the update knows whether the interface was tried.)
    tell_agents(&format!(
        "The update to {version} finished building at {}, and the new version answers: Polybius installs it and \
         restarts next. {tried}",
        time_now()
    ))
    .await;
    step(commit, words("Backing up the database"), started_at);
    let backed_up = back_up(state).await?;
    note(&log, &backed_up);
    step(commit, words("Getting it ready to install"), started_at);
    let before = read_record(&state.layout);
    let exe = state.layout.program().ok_or("the server's binary is not known")?;
    let (stamp, web) = (commit.to_owned(), web(&state.layout));
    let staged = tokio::task::spawn_blocking(move || stage(&binary, &site, &exe, &web, &stamp))
        .await
        .map_err(|_| "the install stopped".to_owned())?
        .map_err(|e| format!("it could not be installed ({e})"))?;
    let record = Record {
        previous: COMMIT.map(str::to_owned),
        restart: Some(Restart {
            why: Why::Update,
            commit: Some(commit.to_owned()),
            followed: Some(target.followed.clone()),
            failed: None,
            channel: None,
            by: who.id,
            starts: 0,
            asked_by: asker,
            notice: notice.map(|n| n.message),
        }),
        last: read_record(&state.layout).last,
    };
    note(&log, "Ready to install: it goes in place at the restart, once the agents are done.");
    step(commit, words("Restarting"), started_at);
    let mut installed = None;
    // The binary and the web client go in place together, at the restart (what the restart is for written then too).
    let swap = || {
        let done = staged.swap_in().map_err(|e| format!("it could not be installed ({e})"))?;
        if let Err(e) = write_record(&state.layout, &record) {
            done.undo();
            return Err(format!("what the restart is for could not be written ({e})"));
        }
        note(&log, &format!("Installed {} and {}: restarting.", done.exe.display(), done.web.display()));
        installed = Some(done);
        Ok(())
    };
    let problem = restart(state, notice, doing, "An update", swap).await;
    // Still here: the new version could not be put in place or started, and the one that runs stays.
    let Some(installed) = installed else { return Err(problem) };
    installed.undo();
    let _ = write_record(&state.layout, &Record { last: read_record(&state.layout).last, ..before });
    Err(format!("the server could not restart into it ({problem})"))
}

/// Fetches what is followed from the source into the build folder (made the first time, then kept: the build there is
/// incremental) and checks its commit out, leaving what git ignores (the build's own files) where it is.
async fn check_out(state: &AppState, ready: &Ready, log: &Path) -> Result<(), String> {
    let build = &ready.build;
    let target = &ready.target;
    let _folder = FOLDER.lock().await;
    prepare_build_folder(state, build, Some(log)).await?;
    let spec = format!("+{}:{}", target.reference, fetched_as(&target.followed));
    let mut fetch = state.git.command();
    fetch.arg("-C").arg(build).args(["fetch", "--quiet", "--no-tags", "--force", &target.source, &spec]);
    crate::updates::remote_env(&mut fetch);
    logged(&mut fetch, log)?;
    finish(fetch, SOURCE_TIME, "git fetch").await?;
    git(state, build, &["checkout", "--quiet", "--force", "--detach", &target.commit], log).await?;
    git(state, build, &["clean", "-ffdq"], log).await
}

/// Runs git in a folder, what it says going to the log.
pub(crate) async fn git(state: &AppState, dir: &Path, args: &[&str], log: &Path) -> Result<(), String> {
    let mut command = state.git.command();
    command.arg("-C").arg(dir).args(args);
    logged(&mut command, log)?;
    finish(command, SOURCE_TIME, &format!("git {}", args.first().unwrap_or(&""))).await
}

/// Runs a build in `dir`, at the lowest priority and on two cores, with the toolchain's `PATH` and nothing else of the
/// server's environment (its secrets stay out of the build) but what the toolchain reads; what it says goes to the log.
async fn build(ready: &Ready, dir: &Path, args: &[&str], log: &Path) -> Result<(), String> {
    build_with(ready, dir, args, &[], log).await
}

/// The server, built to transcribe on the graphics card (`cuda`) when the server has CUDA's compiler and a card it
/// can build for; else, or if that build fails, without.
async fn build_server(ready: &Ready, log: &Path) -> Result<(), String> {
    const ARGS: [&str; 5] = ["cargo", "build", "--release", "-p", "polybius-server"];
    if let Some(arch) = cuda_arch(&ready.path).await {
        let args = [&ARGS[..], &["--features", "cuda"]].concat();
        let cap = arch.to_string();
        match build_with(ready, &ready.build, &args, &[("CUDA_COMPUTE_CAP", &cap)], log).await {
            Ok(()) => return Ok(()),
            Err(problem) => note(log, &format!("The build for the graphics card failed ({problem}): built without it.")),
        }
    }
    build(ready, &ready.build, &ARGS, log).await
}

/// The architecture to build the card's kernels for (`89` for `sm_89`): `CUDA_COMPUTE_CAP` if set, else the card's own
/// (`nvidia-smi`) if the CUDA compiler found on `path` (`nvcc`) knows it, else the newest it knows below it, whose code
/// the card's driver compiles for the card as it loads it. None without a card or a compiler.
async fn cuda_arch(path: &std::ffi::OsStr) -> Option<u32> {
    let nvcc = std::env::split_paths(path).map(|d| d.join("nvcc")).find(|p| p.is_file())?;
    if let Some(set) = std::env::var("CUDA_COMPUTE_CAP").ok().and_then(|c| c.trim().parse().ok()) {
        return Some(set);
    }
    let run = |program: PathBuf, args: &'static [&'static str]| async move {
        let mut command = Command::new(program);
        command.args(args).kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(20), command.output()).await.ok()?.ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let card = run(PathBuf::from("nvidia-smi"), &["--query-gpu=compute_cap", "--format=csv,noheader", "-i", "0"]).await?;
    let card: u32 = card.trim().replace('.', "").parse().ok()?;
    let known = run(nvcc, &["--list-gpu-arch"]).await?;
    let known: Vec<u32> = known.lines().filter_map(|l| l.trim().strip_prefix("compute_")?.parse().ok()).collect();
    arch_for(card, &known)
}

/// `cuda_arch`'s choice, for a card of architecture `card` and a compiler knowing `known`. Below the card's own, never
/// 90: candle builds Hopper's kernels for `sm_90a`, which runs on Hopper alone.
fn arch_for(card: u32, known: &[u32]) -> Option<u32> {
    if known.contains(&card) {
        return Some(card);
    }
    known.iter().copied().filter(|a| *a < card && *a != 90).max()
}

async fn build_with(ready: &Ready, dir: &Path, args: &[&str], env: &[(&str, &str)], log: &Path) -> Result<(), String> {
    let shown: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).chain(args.iter().map(|a| (*a).to_owned())).collect();
    note(log, &format!("\n$ {}", shown.join(" ")));
    let mut command = build_command(&ready.path, dir, args);
    command.envs(env.iter().copied());
    command
        // (What `polybius version` says it was built from, and the Updates section.)
        .env("POLYBIUS_COMMIT", &ready.target.commit)
        .env("POLYBIUS_REF", &ready.target.followed)
        .env("POLYBIUS_BUILT_AT", now().to_string());
    logged(&mut command, log)?;
    finish(command, BUILD_TIME, args.first().unwrap_or(&"the build")).await
}

/// A build's command, to run in `dir`: at the lowest priority and on two cores, with `path` as its `PATH` and nothing
/// else of the server's environment (its secrets stay out of the build) but what the toolchain reads.
pub(crate) fn build_command(path: &std::ffi::OsStr, dir: &Path, args: &[&str]) -> Command {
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
    let mut command = Command::new("nice");
    command.arg("-n").arg("19").args(args).current_dir(dir).env_clear();
    for name in KEPT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("PATH", path)
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_TERM_COLOR", "never")
        // (Trunk reads it as a flag: true or false.)
        .env("NO_COLOR", "true")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    command
}

/// Sends what a command prints, and its errors, to the log.
pub(crate) fn logged(command: &mut Command, log: &Path) -> Result<(), String> {
    let opened = std::fs::OpenOptions::new().create(true).append(true).open(log);
    let file = opened.map_err(|e| format!("its log could not be opened ({e})"))?;
    let errors = file.try_clone().map_err(|e| format!("its log could not be opened ({e})"))?;
    command.stdout(file).stderr(errors);
    Ok(())
}

/// Waits for a command to end, within `limit` (beyond it, the command and what it started are stopped).
pub(crate) async fn finish(mut command: Command, limit: Duration, what: &str) -> Result<(), String> {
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

/// Runs the new version's test of the whole app in a real browser (`crates/web/tests/e2e/app.test.mjs`, contained:
/// see `work::browser_test`): what it said, or why it failed. Without the test (an older version), Node or a headless
/// browser on the server, or if the test cannot begin there (exit 2), it says so and the update goes on: only a step
/// that ran and failed stops it.
async fn try_in_browser(layout: &Layout, build: &Path, binary: &Path, site: &Path) -> Result<String, String> {
    let test = build.join("crates/web/tests/e2e/app.test.mjs");
    if !test.is_file() {
        return Ok("The interface was not tried in a browser: this version has no browser test.".into());
    }
    let Some(node) = crate::work::node_folder(home().as_deref()) else {
        return Ok("The interface was not tried in a browser: the server has no Node (POLYBIUS_NODE).".into());
    };
    let chrome = match crate::browser::program(layout).await {
        Ok(chrome) => chrome,
        Err(e) => return Ok(format!("The interface was not tried in a browser: there is no headless browser ({e}).")),
    };
    let mut command = match crate::work::browser_test(&node, &chrome, &test, binary, site) {
        Ok(command) => command,
        Err(e) => return Ok(format!("The interface was not tried in a browser ({e}).")),
    };
    let output = match tokio::time::timeout(Duration::from_secs(300), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("the new version's browser test did not run ({e})")),
        Err(_) => return Err("the new version's browser test did not end in time".into()),
    };
    let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    // (2: it could not begin, its server or browser not started there: the server's own matter, not the version's.)
    // (Nor is a container that could not be made: bubblewrap's own words.)
    if let Some(why) = said.lines().find(|l| l.starts_with("bwrap:")).filter(|_| !output.status.success()) {
        let why: String = why.chars().take(400).collect();
        return Ok(format!("The interface could not be tried in a browser on this server: {why}"));
    }
    if output.status.code() == Some(2) {
        let why: String = said.lines().find(|l| l.starts_with("FAIL")).unwrap_or("no word of why").chars().take(400).collect();
        return Ok(format!("The interface could not be tried in a browser on this server: {why}"));
    }
    if output.status.success() {
        let total = said.lines().rfind(|l| l.contains(" passed, ")).unwrap_or("it passed").trim();
        return Ok(format!("The interface works in a browser: {total}."));
    }
    // What failed, and the first words of why.
    let failed: Vec<&str> =
        said.lines().filter(|l| l.starts_with("FAIL") || l.starts_with("  Error") || l.starts_with("  Assertion")).collect();
    let problem = if failed.is_empty() { said.trim().to_owned() } else { failed.join(" ") };
    let problem: String = problem.chars().take(600).collect();
    Err(format!("the new version's interface fails in a browser ({problem})"))
}

/// Runs the new binary's agents' self-test (`polybius self-test`, see `selftest`): what it said, or why it failed.
async fn self_test(binary: &Path) -> Result<String, String> {
    let mut command = Command::new(binary);
    command.arg("self-test").env_clear().stdin(Stdio::null()).kill_on_drop(true);
    if let Some(home) = home() {
        command.env("HOME", home);
    }
    let output = match tokio::time::timeout(Duration::from_secs(180), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("the new version's agents' self-test did not run ({e})")),
        Err(_) => return Err("the new version's agents' self-test did not end in time".into()),
    };
    let said = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() {
        let problem = String::from_utf8_lossy(&output.stderr);
        let problem = problem.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no word of why").trim();
        let problem: String = problem.trim_start_matches("Error: ").chars().take(600).collect();
        return Err(format!("the new version breaks the agents ({problem})"));
    }
    Ok(said)
}

/// Backs the workspace up before the new version migrates its database: a whole backup where backups go, if they go
/// somewhere; else (or if it fails) a copy of the database's files in `backups/` of the workspace's folder, as the
/// deploy script of old did, the last few kept.
async fn back_up(state: &AppState) -> Result<String, String> {
    if let Ok(Some(folder)) = crate::backups::folder(state).await {
        match crate::backups::make(state, &folder).await {
            Ok(backup) => return Ok(format!("Backed up the workspace into {}.", folder.join(&backup.name).display())),
            Err(e) => tracing::warn!("The update's backup could not be made ({e}): the database is copied instead."),
        }
    }
    let copies = state.layout.database_copies();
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
        let files = [
            (state.layout.database(), "polybius.db"),
            (state.layout.database_log(), "polybius.db-wal"),
            (state.layout.database_index(), "polybius.db-shm"),
        ];
        for (from, name) in files {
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
/// arguments and environment. The notice (saying `doing`) says once that the restart waits for the agent, who is told
/// that `what` ("An update", "A rollback") waits. Answers only if it could not (what `swap` answered, if it failed).
async fn restart(
    state: &AppState,
    notice: Option<Notice>,
    doing: Words,
    what: &str,
    swap: impl FnOnce() -> Result<(), String>,
) -> String {
    let wait = agent_wait(what);
    tell_agents(&format!(
        "{what} restarts Polybius: the restart begins at {}. It waits for the work under way to end ({} minutes at most, \
         then {} more for what is still at work), then restarts. Once it is back, it carries on the work the restart cut \
         short. Finish or commit what is under way, and start nothing long.",
        time_now(),
        AGENT_WAIT.as_secs() / 60,
        LAST_CALL.as_secs() / 60
    ))
    .await;
    restart_with(state, &wait, watcher(state, notice, doing), swap, || replace_process(&state.layout)).await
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
    set_step(words("Installing"));
    if let Err(problem) = swap() {
        // Nothing changed: the agent works again, and the requests that waited go on.
        drop(quiet);
        crate::pending::resume_set_aside(state);
        return problem;
    }
    set_step(words("Restarting"));
    crate::folders::flush_all_drafts(state).await;
    let writes = state.writes.lock().await;
    let conn = state.db.conn().await;
    // The messages being written are kept as they are now, the database held from here on: none changed before is
    // left unwritten.
    crate::drafts::flush_on(state, &conn).await;
    let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    // The terminals' shells end with this process: the new one keeps them, ended.
    crate::terminal::save();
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
fn replace_process(layout: &Layout) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let Some(exe) = layout.program() else { return std::io::Error::other("the server's binary is not known") };
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec()
}

/// Restarts the server for its next start to move its folders to the new layout (see `layout::migrate`): once the
/// agent is at a safe point, `due` asks for the move, and the process is replaced as for an update (one notice says so
/// where updates are announced, changed by the server once the folders moved, or why they did not). Answers why not, if
/// it could not (it does not come back otherwise).
pub(crate) async fn restart_to_move(state: &AppState, by: Id, due: impl FnOnce() -> Result<(), String>) -> String {
    let Ok(running) = RUNNING.clone().try_lock_owned() else { return "an update is under way".into() };
    let doing = words("Moving Polybius's folders to their new places");
    let notice = announce(state, &words("{doing}…").with("doing", doing.clone()));
    let moving = words("Moving the folders");
    set_phase(UpdateState::Running {
        commit: COMMIT.map(str::to_owned),
        step: moving.english(),
        started_at: now(),
        said: Some(moving),
    });
    let before = read_record(&state.layout);
    let record = Record {
        previous: before.previous.clone(),
        restart: Some(Restart {
            why: Why::Moved,
            commit: COMMIT.map(str::to_owned),
            followed: FOLLOWED.map(str::to_owned),
            failed: None,
            channel: None,
            by,
            starts: 0,
            asked_by: None,
            notice: notice.map(|n| n.message),
        }),
        last: before.last.clone(),
    };
    let swap = || {
        due()?;
        write_record(&state.layout, &record).map_err(|e| format!("what the restart is for could not be written ({e})"))
    };
    let problem = restart(state, notice, doing, "Moving Polybius's folders", swap).await;
    let _ = write_record(&state.layout, &Record { last: read_record(&state.layout).last, ..before });
    set_phase(UpdateState::Failed { commit: None, problem: problem.clone(), log: String::new(), at: now() });
    let failed =
        words("Polybius's folders could not be moved: {problem}.").with("problem", crate::ended::perhaps_ours(&problem));
    tell(state, notice, failed).await;
    drop(running);
    problem
}

/// Whether there is a version kept beside the running one, to roll back to.
pub(crate) fn can_roll_back(layout: &Layout) -> bool {
    layout.program().is_some_and(|exe| beside(&exe, ".old").is_file())
}

/// The commit a rollback would put back, if known.
pub(crate) fn previous(layout: &Layout) -> Option<String> {
    read_record(layout).previous.filter(|_| can_roll_back(layout))
}

/// Rolls back to the version kept beside the running one, asked by `who`: tries it, and restarts into it (in the
/// background), swapping it in with its web client at the restart. Answers the commit it puts back, if known.
pub async fn roll_back(state: &AppState, who: &User) -> ApiResult<Option<String>> {
    let Ok(running) = RUNNING.clone().try_lock_owned() else {
        return Err(ApiError::Conflict("An update is under way: roll back once it is done.".into()));
    };
    let exe =
        state.layout.program().ok_or_else(|| ApiError::BadRequest("The server cannot tell where its own binary is.".into()))?;
    let old = beside(&exe, ".old");
    if !old.is_file() {
        return Err(ApiError::BadRequest("There is no earlier version to put back.".into()));
    }
    let printed = try_binary(&old)
        .await
        .map_err(|e| ApiError::BadRequest(words("The earlier version cannot run: {e}.").with("e", e.to_string())))?;
    let before = read_record(&state.layout);
    let back = commit_in(&printed).or_else(|| before.previous.clone());
    let doing = match &back {
        Some(commit) => words("Rolling back to {commit}").with("commit", short(commit)),
        None => words("Rolling back to the version before"),
    };
    let notice = announce(state, &words("{doing}…").with("doing", doing.clone()));
    crate::updates::tell_under_way(state).await;
    tracing::info!("{} rolls back to {}", who.username, back.as_deref().unwrap_or("the version before"));
    let started_at = now();
    let rolling = words("Rolling back");
    set_phase(UpdateState::Running { commit: back.clone(), step: rolling.english(), started_at, said: Some(rolling) });
    let (state, who, commit) = (state.clone(), who.clone(), back.clone());
    tokio::spawn(async move {
        let _running = running;
        let web = web(&state.layout);
        let restart_for = Record {
            previous: COMMIT.map(str::to_owned),
            restart: Some(Restart {
                why: Why::Rollback,
                commit: commit.clone(),
                followed: None,
                failed: None,
                channel: None,
                by: who.id,
                starts: 0,
                asked_by: None,
                notice: notice.map(|n| n.message),
            }),
            last: read_record(&state.layout).last,
        };
        // (Whether the web client was exchanged too: a version installed by hand may have none kept.)
        let mut swapped: Option<bool> = None;
        // The version before and its web client go back in place together, at the restart.
        let swap = || {
            exchange(&exe).map_err(|e| format!("the earlier version could not be put back ({e})"))?;
            let with_web = std::fs::symlink_metadata(beside(&web, ".old")).is_ok();
            let put_back = if with_web { exchange(&web) } else { Ok(()) };
            if let Err(e) = put_back.and_then(|()| write_record(&state.layout, &restart_for)) {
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
        let problem = restart(&state, notice, doing, "A rollback", swap).await;
        let problem = match swapped {
            Some(with_web) => {
                // Still here: what ran stays.
                let _ = exchange(&exe);
                if with_web {
                    let _ = exchange(&web);
                    freshen(&web);
                }
                let _ = write_record(&state.layout, &Record { last: read_record(&state.layout).last, ..before });
                format!("the server could not restart into it ({problem})")
            }
            None => problem,
        };
        tracing::warn!("The rollback failed: {problem}");
        set_phase(UpdateState::Failed { commit, problem: problem.clone(), log: String::new(), at: now() });
        let failed = words("The rollback failed: {problem}.").with("problem", crate::ended::perhaps_ours(&problem));
        tell(&state, notice, failed).await;
    });
    Ok(back)
}

/// Called as the server starts, before it opens the workspace: remembers where its binary is, and counts the starts of
/// a version an update just installed. When that version started once already without serving (it failed, and systemd
/// started it again), the version before is put back and the server restarts into it.
pub fn recover(layout: &Layout) {
    let Some(exe) = layout.program() else { return };
    let mut record = read_record(layout);
    let Some(restart) = record.restart.as_mut() else { return };
    restart.starts += 1;
    let failed = restart.why == Why::Update && restart.starts > 1 && beside(&exe, ".old").is_file();
    if !failed {
        let _ = write_record(layout, &record);
        return;
    }
    tracing::error!("The version just installed did not start: putting the one before back.");
    if let Err(e) = exchange(&exe) {
        tracing::error!("The version before could not be put back: {e}");
        return;
    }
    let web = web(layout);
    if std::fs::symlink_metadata(beside(&web, ".old")).is_ok() {
        match exchange(&web) {
            Ok(()) => freshen(&web),
            Err(e) => tracing::error!("The web client before could not be put back: {e}"),
        }
    }
    let recovered = Record {
        previous: restart.commit.clone(),
        restart: Some(Restart {
            why: Why::Recovery,
            commit: record.previous.clone(),
            followed: restart.followed.clone(),
            failed: restart.commit.clone(),
            channel: restart.channel,
            by: restart.by,
            starts: 0,
            asked_by: None,
            notice: restart.notice,
        }),
        last: record.last.clone(),
    };
    let _ = write_record(layout, &recovered);
    let error = replace_process(layout);
    tracing::error!("Could not restart into the version before: {error}");
}

/// What a restart brought, in words: "Updated to v1 · abc1234", "Rolled back to abc1234"…
fn outcome(restart: &Restart) -> Words {
    let followed = restart.followed.as_deref();
    match restart.why {
        Why::Update => match &restart.commit {
            Some(commit) => words("Updated to {version}").with("version", named(followed, commit)),
            None => words("Updated to the new version"),
        },
        Why::Rollback => match &restart.commit {
            Some(commit) => words("Rolled back to {commit}").with("commit", short(commit)),
            None => words("Rolled back to the version before"),
        },
        Why::Moved => words("Moved Polybius's folders to their new places"),
        Why::Recovery => {
            let failed = match restart.failed.as_deref() {
                Some(c) => words("The update to {version}").with("version", named(followed, c)),
                None => words("The version just installed"),
            };
            let said = match restart.commit.as_deref() {
                Some(c) => words("{what} did not start, so the version before ({commit}) is back").with("commit", short(c)),
                None => words("{what} did not start, so the version before is back"),
            };
            said.with("what", failed)
        }
    }
}

/// What the restart the server starts from was, for the agents (`updated to dev · abc1234 by Ada`): from what the
/// version before left (see `Record`), else that it was restarted on the server.
pub async fn restart_said(state: &AppState) -> String {
    let Some(restart) = read_record(&state.layout).restart else { return "restarted on the server".to_owned() };
    let what = lowered(&outcome(&restart).english());
    let user = |id: Id| async move { crate::auth::user_by_id(&state.db, id).await.ok().flatten() };
    let asker = match restart.asked_by {
        Some(id) => user(id).await,
        None => None,
    };
    match user(restart.by).await {
        Some(who) => format!("{what} by {}", by_whom(&who, asker.as_ref())),
        None => what,
    }
}

/// A sentence of Polybius's own as part of another: its first letter lowered (`Updated to…` → `updated to…`).
fn lowered(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Called once the server serves: says what the restart brought, if an update or a rollback asked for it, changing its
/// notice in place (or, for an update an earlier version started, in a message of its own where it told it began).
pub fn started(state: &AppState) {
    let mut record = read_record(&state.layout);
    let Some(restart) = record.restart.take() else {
        // (Restarted on the server, not by an update: the agents are woken all the same.)
        crate::wakeups::serving("restarted on the server".to_owned());
        return;
    };
    if let Err(e) = write_record(&state.layout, &record) {
        tracing::warn!("Could not note that the restart is done: {e}");
    }
    let body = match restart.why {
        // (Where they are now; or, a move that failed and was undone, why, the server serving from the old folders.)
        Why::Moved if state.layout.is_v2() => words("{moved}: the data in {data}, the program in {program}")
            .with("moved", outcome(&restart))
            .with("data", state.layout.data().display().to_string())
            .with("program", state.layout.home().unwrap_or(state.layout.data()).display().to_string()),
        Why::Moved => {
            let failed = std::fs::read_to_string(state.layout.data().join(crate::layout::migrate::FAILED)).unwrap_or_default();
            words("Polybius's folders were not moved ({problem}); it serves from the old ones")
                .with("problem", crate::ended::perhaps_ours(failed.trim().trim_end_matches('.')))
        }
        _ => outcome(&restart),
    };
    tracing::info!("{body}");
    if restart.why == Why::Update {
        // (What the update's build left behind is cleaned at the next quiet moment.)
        crate::builds::due_now();
    }
    let state = state.clone();
    tokio::spawn(async move {
        // (For whom the agent updated, by their name now.)
        let asker = match restart.asked_by {
            Some(id) => crate::auth::user_by_id(&state.db, id).await.ok().flatten(),
            None => None,
        };
        // Every agent is woken, told what the restart was and who did it (see `wakeups::after_restart`).
        let who = crate::auth::user_by_id(&state.db, restart.by).await.ok().flatten();
        let what = body.english();
        let what = match &who {
            Some(who) => format!("{} by {}", lowered(&what), by_whom(who, asker.as_ref())),
            None => lowered(&what),
        };
        crate::wakeups::serving(what);
        let body = asked_by(body, asker.as_ref());
        match (restart.notice, restart.channel) {
            (Some(message), _) => tell(&state, Some(Notice { message }), body).await,
            // (An update an earlier version started in a channel without a notice to change: nothing is posted.)
            (None, _) => remember(&state.layout, &body),
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_card_s_kernels_are_built_for_what_its_driver_runs() {
        let cuda_12_4 = [50, 52, 53, 60, 61, 62, 70, 72, 75, 80, 86, 87, 89, 90];
        // A Blackwell card (12.0) with CUDA 12.4: Ada's code (8.9), never Hopper's own (9.0a).
        assert_eq!(arch_for(120, &cuda_12_4), Some(89));
        assert_eq!(arch_for(86, &cuda_12_4), Some(86));
        assert_eq!(arch_for(90, &cuda_12_4), Some(90));
        assert_eq!(arch_for(120, &[89, 90, 100, 120]), Some(120));
        assert_eq!(arch_for(30, &cuda_12_4), None);
    }

    #[test]
    fn what_a_restart_was_reads_within_a_sentence() {
        assert_eq!(lowered("Updated to dev · abc1234"), "updated to dev · abc1234");
        assert_eq!(lowered(""), "");
        let someone = |id: i64, name: &str| -> User {
            serde_json::from_value(serde_json::json!({ "id": id, "username": name.to_lowercase(), "display_name": name }))
                .unwrap()
        };
        let (ada, claude) = (someone(1, "Ada"), someone(3, "Claude"));
        assert_eq!(by_whom(&ada, None), "Ada");
        assert_eq!(by_whom(&claude, Some(&ada)), "Claude, for Ada");
        assert_eq!(by_whom(&ada, Some(&ada)), "Ada");
        assert!(time_now().ends_with(" UTC") && time_now().len() == 9);
    }

    /// The tests that start an update take turns: there is one update at a time.
    pub(crate) async fn one_update_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
        static UPDATES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        UPDATES.lock().await
    }

    /// A workspace of its own: Ada (the admin), Bo and Cy (members) and Claude (the agent).
    pub(crate) async fn people(name: &str) -> (AppState, PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-deployers-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::legacy(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 'head', 0, 0), ('bo', 'Bo', '!', 'member', 0, 0), ('cy', 'Cy', '!', 'member', 0, 0),
                        ('claude', 'Claude', '!', 'agent', 1, 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';",
            )
            .await
            .unwrap();
        crate::accounts::take_in(&state).await.unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    /// A party as the server reads them for a request.
    pub(crate) async fn as_now(state: &AppState, user: &User) -> CurrentUser {
        CurrentUser(crate::auth::user_by_id(&state.db, user.id).await.unwrap().unwrap())
    }

    #[tokio::test]
    async fn the_server_says_which_version_it_runs() {
        let (state, data, users) = people("version").await;
        // From its own endpoint, and with the workspace a page reads each time its live connection opens.
        let Json(version) = current(axum::extract::State(state.clone()), as_now(&state, &users[1]).await).await;
        assert_eq!(serde_json::to_value(&version).unwrap(), serde_json::json!({ "commit": "dev" }));
        let Json(workspace) =
            crate::chat::workspace(axum::extract::State(state.clone()), as_now(&state, &users[1]).await).await.unwrap();
        assert_eq!(workspace.version, running(&state.layout));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_agent_says_for_whom() {
        let ada = User {
            id: 1,
            username: "ada".into(),
            display_name: "Ada".into(),
            role: polybius_protocol::Role::Head,
            is_agent: false,
            avatar: None,
            may_update: true,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        assert_eq!(asked_by(words("Updated"), Some(&ada)).english(), "Updated, asked by Ada");
        assert_eq!(asked_by(words("Updated"), None).english(), "Updated");
    }

    #[test]
    fn versions_name_their_commit() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(commit_in(&format!("polybius 0.0.0 (commit {id})")), Some(id.to_owned()));
        assert_eq!(commit_in(&format!("polybius 0.0.0 (commit {id}) from v1")), Some(id.to_owned()));
        assert_eq!(commit_in("polybius 0.0.0"), None);
        assert_eq!(commit_in("polybius 0.0.0 (commit nonsense)"), None);
        assert!(version().starts_with("polybius "));
        // (A test is not built by a deploy.)
        assert_eq!(running(&Layout::legacy("data")), "dev");
        assert_eq!(short(id), "0123456");
        assert_eq!(named(Some("v1"), id), "v1 · 0123456");
        assert_eq!(named(None, id), "0123456");
        assert_eq!(named(Some(""), id), "0123456");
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
        let state = crate::open_workspace(crate::layout::Layout::legacy(&data)).await.unwrap();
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
        let place = crate::jobs::Seat::new((9111, None), 7);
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
    async fn nothing_is_posted_and_an_earlier_notice_is_changed_in_place() {
        use crate::work::Waiting;
        let (state, data, users) = people("notice").await;
        let ada = users[0].id;
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'news', 1, 0)", ())
            .await
            .unwrap();
        let channel = crate::chat::all_channels(&state.db).await.unwrap()[0].id;
        let said = || async {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM messages WHERE channel_id = ?1 ORDER BY id", [channel]).await.unwrap();
            let mut said = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                said.push(row.get::<String>(0).unwrap());
            }
            said
        };
        let until = |wanted: Vec<&'static str>| {
            let said = &said;
            async move {
                for _ in 0..100 {
                    if said().await == wanted {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(said().await, wanted);
            }
        };
        // Nothing is ever posted, the old setting of a channel to announce in or not: the Updates section knows.
        crate::db::set_setting(&state.accounts, "update_announce", Some(&channel.to_string())).await.unwrap();
        assert!(announce(&state, &words("{doing}…").with("doing", words("Rolling back to the version before"))).is_none());
        assert_eq!(last_notice(&state.layout).unwrap().text, "Rolling back to the version before…");
        assert!(said().await.is_empty());
        // A notice an earlier version posted is changed in place, once, as the restart waits for the agent.
        let id = "0123456789abcdef0123456789abcdef01234567";
        let doing = words("Updating to {version}").with("version", "v1 · 0123456");
        let posted =
            crate::chat::insert_notice(&state.db, channel, ada, &words("Updating to v1 · 0123456…").into()).await.unwrap();
        let notice = Some(Notice { message: posted });
        until(vec!["Updating to v1 · 0123456…"]).await;
        let mut told = watcher(&state, notice, doing);
        for stage in [Waiting::Working(2), Waiting::Working(1), Waiting::Working(3), Waiting::LastCall(1), Waiting::Closing] {
            told(stage);
        }
        until(vec!["Updating to v1 · 0123456: waiting for the agents to finish in 2 conversations…"]).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(said().await.len(), 1, "changed once, never posted again");
        // The new server, once it serves, changes the same notice.
        let restart = |notice: Option<Id>, channel: Option<Id>, followed: Option<&str>| Restart {
            why: Why::Update,
            commit: Some(id.to_owned()),
            followed: followed.map(str::to_owned),
            failed: None,
            channel,
            by: ada,
            starts: 1,
            asked_by: None,
            notice,
        };
        let record = Record { restart: Some(restart(notice.map(|n| n.message), None, Some("v1"))), ..Record::default() };
        write_record(&state.layout, &record).unwrap();
        started(&state);
        until(vec!["Updated to v1 · 0123456"]).await;
        assert_eq!(last_notice(&state.layout).unwrap().text, "Updated to v1 · 0123456");
        assert!(read_record(&state.layout).restart.is_none());
        // An update an earlier version started in a channel without a notice to change: nothing is posted any more.
        let earlier = format!(
            r#"{{"previous": null, "restart": {{"why": "deploy", "commit": "{id}", "channel": {channel}, "by": {ada}, "starts": 0}}}}"#
        );
        std::fs::write(state.layout.earlier_update_record(), earlier).unwrap();
        let _ = std::fs::remove_file(state.layout.update_record());
        assert!(read_record(&state.layout).restart.is_some_and(|r| r.why == Why::Update && r.channel == Some(channel)));
        started(&state);
        for _ in 0..100 {
            if last_notice(&state.layout).is_some_and(|n| n.text == "Updated to 0123456") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(last_notice(&state.layout).unwrap().text, "Updated to 0123456");
        assert_eq!(said().await, vec!["Updated to v1 · 0123456"]);
        assert!(!state.layout.earlier_update_record().exists());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_kept_commit_outside_any_history_is_only_named() {
        // The commit kept for a rollback, and the one a rollback brings back, may be in no repository any more (a
        // history rewritten): they are only named, never looked up.
        let (state, data, users) = people("kept-commit").await;
        let gone = "89abcdef0123456789abcdef0123456789abcdef";
        let restart = Restart {
            why: Why::Rollback,
            commit: Some(gone.to_owned()),
            followed: None,
            failed: None,
            channel: None,
            by: users[0].id,
            starts: 1,
            asked_by: None,
            notice: None,
        };
        write_record(&state.layout, &Record { previous: Some(gone.to_owned()), restart: Some(restart), last: None }).unwrap();
        // (No version is kept beside a test's binary: nothing to roll back to, said without a look at any history.)
        assert_eq!(previous(&state.layout), None);
        started(&state);
        for _ in 0..100 {
            if last_notice(&state.layout).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(last_notice(&state.layout).map(|n| n.text).as_deref(), Some("Rolled back to 89abcde"));
        assert_eq!(read_record(&state.layout).previous.as_deref(), Some(gone));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn restarts_say_what_they_brought() {
        let (one, two) = ("0123456789abcdef0123456789abcdef01234567", "89abcdef0123456789abcdef0123456789abcdef");
        let restart = |why, commit: Option<&str>, failed: Option<&str>, followed: Option<&str>| Restart {
            why,
            commit: commit.map(str::to_owned),
            followed: followed.map(str::to_owned),
            failed: failed.map(str::to_owned),
            channel: None,
            by: 1,
            starts: 0,
            asked_by: None,
            notice: None,
        };
        let outcome = |restart: &Restart| outcome(restart).english();
        assert_eq!(outcome(&restart(Why::Update, Some(one), None, Some("dev"))), "Updated to dev · 0123456");
        assert_eq!(outcome(&restart(Why::Rollback, Some(one), None, None)), "Rolled back to 0123456");
        assert_eq!(outcome(&restart(Why::Rollback, None, None, None)), "Rolled back to the version before");
        assert_eq!(
            outcome(&restart(Why::Recovery, Some(one), Some(two), Some("v1"))),
            "The update to v1 · 89abcde did not start, so the version before (0123456) is back"
        );
    }
}
