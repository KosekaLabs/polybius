//! Polybius installing an update of itself (see `updates` for where updates come from and who asks for them). From the
//! releases, the release's archive for this machine is downloaded and its signature checked (see `releases`): nothing
//! is built, and what follows from "its new binary tried" is the same. In developer mode, the
//! commit followed in the update source is fetched and checked out in a build folder kept between updates
//! (`POLYBIUS_BUILD`, by default the program folder's `build/`, and `~/polybius-build` for a development checkout, so
//! each build compiles only what changed; `CARGO_TARGET_DIR` is honoured), built with the server's own toolchain (cargo and Trunk, from `~/.cargo/bin` and `~/.local/node/bin` or
//! the `PATH`) at the lowest priority, its new binary tried, the database backed up, and the binary and the web client
//! (stamped with their commit, in its `version` file) copied beside the running ones. At the restart, they are put in
//! place of the running ones by renames, together, each keeping the one before as `.old`, and the server restarts into
//! the new binary: the same process (to systemd, or to the terminal that started it) runs the new program, with the
//! same arguments and environment. So the web client served is always the running server's: a page asks for a reload
//! only when one brings a new client. What it says of how it goes is kept for the Updates section: "Updating to v1 ·
//! abc1234…", then "Updated to v1 · abc1234" from the new server once it serves (or why the update failed). Nothing is
//! posted in a conversation: no message speaks for whoever started it, a person or an agent (an agent that updates says
//! so itself, as itself). A rollback puts the `.old` ones back and restarts the same way, with the data as the update's
//! backup holds it (see `rollback`: what was written since is set aside first, in a backup of its own); and a binary
//! just installed that cannot start is rolled back by itself, with its data, when it is started again (systemd does
//! so).
//!
//! One update at a time. Its log is `update.log` (in the program folder's `logs/`); what a restart is for, the commit
//! of the version kept for a rollback, the backup the update made for it, and the last notice, are in `update.json`
//! (in the program's folder).
//!
//! A restart (an update's, or a rollback's) waits for the agent to reach a safe point first (see `work::safe_point`).
//! The wait holds only the restart, never the conversations: what is asked of the agent meanwhile is answered as
//! usual. The sessions at work are told once that a restart waits, to finish or commit what is under way and start
//! nothing long, and the work under way finishes and comes in as usual, 10 minutes at most. Then nothing new starts
//! (what is asked waits, kept, and runs again once the server is back), and the sessions still at work are told the
//! restart comes in 2 minutes, to commit what is done and say where they stand; past those, they are stopped, their
//! commits come onto the main branch, what they left uncommitted onto a branch of its own, and what they were asked
//! runs again after the restart. What is said of the update says once that it waits, and its state says for what.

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
const BUILD_TIME: Duration = Duration::from_secs(3 * 60 * 60);
/// How long getting the source may take.
const SOURCE_TIME: Duration = Duration::from_secs(10 * 60);
/// How many of its log's last lines a failed update shows.
const TAIL: usize = 25;
/// How many backups of the records updates keep in the workspace's folder (when backups go nowhere).
const KEEP_COPIES: usize = 10;
/// The file that marks a build folder as Polybius's own (in its `.git`): no other folder is ever cleaned for a build.
const MARK: &str = "polybius-build";
/// How long a restart waits for the agent to finish what it is doing.
const AGENT_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long a restart waits for the calls under way to end.
const CALL_WAIT: Duration = Duration::from_secs(2 * 60 * 60);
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

/// A version as people read it: what it followed and its commit ("v1 · abc1234"), or its commit alone; a release whose
/// commit is not known is named by its tag alone (`commit` its tag).
pub(crate) fn named(followed: Option<&str>, commit: &str) -> String {
    let commit = if crate::repos::is_object_id(commit) { short(commit) } else { commit.to_owned() };
    match followed.filter(|f| !f.is_empty() && *f != commit) {
        Some(followed) => format!("{followed} · {commit}"),
        None => commit,
    }
}

/// What an update leaves for the server that comes after it (`Layout::update_record`).
#[derive(Clone, Default, Serialize, Deserialize)]
struct Record {
    /// The commit of the version kept beside the running one (`.old`) for a rollback, if known.
    #[serde(default)]
    previous: Option<String>,
    /// The backup the update that installed the running version made before it, which a rollback puts back (none: an
    /// update by a version that kept none for it, or a rollback since).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<PathBuf>,
    /// The restart under way, until the new server says it serves.
    #[serde(default)]
    restart: Option<Restart>,
    /// The last thing said about an update or a rollback, for the Updates section.
    #[serde(default)]
    last: Option<UpdateNotice>,
    /// The program a swap puts in place with this record, written before it (see `with_record`), until both are on
    /// the disk: a start that finds another program in place (a stop came before the rename reached the disk) puts
    /// back the record it replaced (`was`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placed: Option<crate::rollback::Identity>,
    /// The record this one replaced, while `placed` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    was: Option<Box<Record>>,
    /// The commit Polybius never installs by itself (see `updates::install_by_itself`), until what it follows has
    /// another: the last one an update went to, so one whose update failed, or that did not start, is not tried again;
    /// and the one a rollback left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<String>,
    /// What an update set aside (see `Staged::set_aside`), removed once the version it installs serves (see `started`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    set_aside: Vec<PathBuf>,
    /// The moment of the places where an update's swap holds the program and the web client before aside (see
    /// `Staged::held`), while they go with the versions the record names: the update's own, until the version it
    /// installs serves, and its undo's or its failed swap's, which put back the ones they go with (see
    /// `Installed::with_held`, `with_record`). A start puts back beside the ones in place only what this names (see
    /// `held_back`, `web_held_back`), and the record forgets it once nothing held there is left (see `held_gone`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held_at: Option<u128>,
}

/// What a restart is for.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Why {
    // (`deploy` in the record: the version an update replaces writes it so, and the one a rollback brings back reads
    // it so.)
    #[serde(rename = "deploy")]
    Update,
    Rollback,
    /// A version just installed did not start, and the one before was put back.
    Recovery,
}

/// A restart: what it is for, the commit it brings and what that followed, by whom, and how many times the new binary
/// started without saying it serves.
#[derive(Clone, Serialize, Deserialize)]
struct Restart {
    why: Why,
    commit: Option<String>,
    /// What the commit brought followed (`v1`), if known.
    #[serde(default)]
    followed: Option<String>,
    /// For a recovery, the commit of the version that did not start.
    #[serde(default)]
    failed: Option<String>,
    by: Id,
    #[serde(default)]
    starts: u32,
    /// For whom the agent updated, when it did.
    #[serde(default)]
    asked_by: Option<Id>,
    /// An update Polybius installed by itself (see `updates::install_by_itself`): `by` is then the admin it ran as.
    #[serde(default)]
    by_itself: bool,
    /// For an update, the program it put in place (see `rollback::Identity`), kept while its restart is under way: a
    /// start of another program (the version before, put back by hand, or by a start of an earlier version that wrote
    /// its record after the exchange and stopped in between) is not one of the version it installed failing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<crate::rollback::Identity>,
}

/// The record, from its file.
fn read_record(layout: &Layout) -> Record {
    std::fs::read(layout.update_record()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Writes the record for good: a temporary file beside it first, written to the disk, then renamed over it, its folder
/// written to the disk too.
fn write_record(layout: &Layout, record: &Record) -> std::io::Result<()> {
    let path = layout.update_record();
    let mut part = OsString::from(".");
    part.push(path.file_name().unwrap_or_default());
    part.push(".part");
    let part = path.with_file_name(part);
    let mut file = std::fs::File::create(&part)?;
    file.write_all(&serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?)?;
    file.sync_all()?;
    std::fs::rename(&part, &path)?;
    crate::rollback::sync_dir(path.parent().unwrap_or(Path::new(".")))
}

/// The last thing said about an update or a rollback, if anything was.
pub(crate) fn last_notice(layout: &Layout) -> Option<UpdateNotice> {
    read_record(layout).last
}

/// The commit Polybius never installs by itself, if one is held (see `Record::held`).
pub(crate) fn held(layout: &Layout) -> Option<String> {
    read_record(layout).held
}

/// Holds `commit` (see `Record::held`).
pub(crate) fn keep_held(layout: &Layout, commit: &str) {
    let mut record = read_record(layout);
    record.held = Some(commit.to_owned());
    if let Err(e) = write_record(layout, &record) {
        tracing::warn!("Could not keep which commit is not installed by itself again: {e}");
    }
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
fn note(log: &Path, line: &str) {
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

/// What hears how a restart's wait goes: the update's state and log, and, once, what is said of it for the Updates
/// section, which then says that it waits: "Updating to v1 · abc1234: waiting for the agents to finish in 2
/// conversations…" (`doing`: what was said, without its ellipsis).
fn watcher(state: &AppState, doing: Words) -> impl FnMut(crate::work::Waiting) + use<> {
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
            remember(&state.layout, &body);
        }
    }
}

/// `path` with `suffix` added to its name (`polybius.old`, `web.new`).
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// The web client's folder (`Layout::web`), absolute: the program's own `web/` even while a swap stopped in the middle
/// left none there (as a swap by renames may, on a disk that cannot exchange two folders at once), one it set beside
/// that place being there (see `beside_web`): where the start puts it back (see `web_follows`).
pub(crate) fn web(layout: &Layout) -> PathBuf {
    let own = layout.home().join("web");
    let own = std::path::absolute(&own).unwrap_or(own);
    let given = std::env::var("POLYBIUS_WEB").is_ok_and(|given| !given.trim().is_empty());
    if !given && !own.is_dir() && !beside_web(&own).is_empty() {
        return own;
    }
    let web = layout.web();
    std::path::absolute(&web).unwrap_or(web)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The `PATH` builds run with, and the variables the tools need: the tools' trunk, Rust and Node first (see `tools`),
/// then the toolchain's usual places in the server's home (a user-level install's, while there are no tools), then the
/// server's own `PATH`.
fn build_path(layout: &Layout) -> (OsString, Vec<(String, String)>) {
    let mut dirs = Vec::new();
    let mut env = Vec::new();
    for name in ["trunk", "rust", "node"] {
        let Some(tool) = crate::tools::tool(name) else { continue };
        if let Some((version, at)) = crate::tools::current(layout, name) {
            let (path, vars) = crate::tools::on_server(tool, &version, &at);
            dirs.extend(path);
            env.extend(vars);
        }
    }
    if let Some(home) = home() {
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".local/node/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    (std::env::join_paths(dirs).unwrap_or_default(), env)
}

/// Where the builds in `build` put what they make: `CARGO_TARGET_DIR` if it is set, else the build's `target`.
fn target_of(build: &Path) -> PathBuf {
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

/// Removes what the previews of the interface (removed since) left in the program's folder: each built client in
/// `previews/` (a folder holding an `index.html`), then `previews/` itself once empty, their log, and the folder they
/// built in beside the updates' (`<build>-previews`, only if Polybius made it, marked so). Run once as the server
/// starts, apart from it: the build folder alone may hold a Cargo target of several hundred megabytes.
pub(crate) fn tidy_previews(layout: &Layout) {
    let log = layout.update_log().with_file_name("preview.log");
    let build = layout.build().map(|build| beside(&build, "-previews"));
    tidy_previews_in(&layout.home().join("previews"), &log, build.as_deref());
}

fn tidy_previews_in(previews: &Path, log: &Path, build: Option<&Path>) {
    let gone = |path: &Path, what: &str| match std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path)) {
        Ok(()) => tracing::info!("Removed {what} the previews left, no longer used: {}", path.display()),
        Err(e) => tracing::warn!("Could not remove {}: {e}", path.display()),
    };
    if let Ok(entries) = std::fs::read_dir(previews) {
        for entry in entries.flatten() {
            if entry.path().join("index.html").is_file() {
                gone(&entry.path(), "a built client");
            }
        }
        if std::fs::read_dir(previews).is_ok_and(|mut left| left.next().is_none()) {
            gone(previews, "the folder");
        }
    }
    if log.is_file() {
        gone(log, "the log");
    }
    if let Some(build) = build.filter(|build| build.join(".git").join(MARK).is_file()) {
        gone(build, "the build folder");
    }
}

/// Whether an update (or a rollback) is under way.
pub(crate) fn under_way() -> bool {
    RUNNING.try_lock().is_err()
}

/// The build folder (`Layout::build`), if Polybius may build there: outside the workspace's folder, and either made by
/// Polybius (marked so) or empty (a build cleans its folder). Else why not.
pub(crate) fn usable_build_folder(layout: &Layout) -> Result<PathBuf, String> {
    let build = layout.build().ok_or("There is no folder to build in: set POLYBIUS_BUILD.")?;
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

/// Where an update's version comes from: in developer mode, a source (a git address or a folder) and the reference
/// followed there (`refs/heads/v1`, `refs/tags/v1-alameda.0`), built here; or a release, downloaded and checked.
#[derive(Clone, Debug)]
pub enum Origin {
    Source { source: String, reference: String },
    Release(crate::releases::Release),
}

/// What an update installs: where it comes from, how people read what it followed (`v1`; a release's tag), and the
/// commit it brings (a release's, when the release names it, else its tag until its binary says).
#[derive(Clone, Debug)]
pub struct Target {
    pub origin: Origin,
    pub followed: String,
    pub commit: String,
    /// Polybius installs it by itself, no one having asked (see `updates::install_by_itself`).
    pub by_itself: bool,
}

impl Target {
    /// Where it comes from, in words for its log.
    fn whence(&self) -> String {
        match &self.origin {
            Origin::Source { source, .. } => source.clone(),
            Origin::Release(release) => format!("the release {}", release.tag),
        }
    }
}

/// What an update works with, once everything it needs is there (for a release, only its target: no build).
struct Ready {
    target: Target,
    build: PathBuf,
    path: OsString,
    /// The tools' variables (where Rust's toolchain is, and which).
    env: Vec<(String, String)>,
}

/// Checks what an update needs: the server's own binary; for a release, a machine releases are built for and a key to
/// check them with; else a build folder of Polybius's own outside the workspace, cargo and Trunk. What is missing is
/// said as a `BadRequest`.
async fn ready(state: &AppState, target: Target) -> ApiResult<Ready> {
    let missing = |text: String| ApiError::BadRequest(text.into());
    if state.layout.program().is_none() {
        return Err(missing("The server cannot tell where its own binary is.".into()));
    }
    if let Origin::Release(_) = &target.origin {
        crate::releases::target().map_err(|e| missing(format!("{e}: update it in developer mode.")))?;
        if crate::releases::keys().is_empty() {
            return Err(missing(
                "This build of Polybius carries no key to check a release's signature with, so it installs no release: \
                 update it in developer mode (polybius update source local PATH|URL [BRANCH])."
                    .into(),
            ));
        }
        return Ok(Ready { target, build: PathBuf::new(), path: OsString::new(), env: Vec::new() });
    }
    state.git.available()?;
    let build = usable_build_folder(&state.layout).map_err(missing)?;
    let (path, env) = build_path(&state.layout);
    for program in ["cargo", "trunk"] {
        if !std::env::split_paths(&path).any(|dir| dir.join(program).is_file()) {
            return Err(missing(format!(
                "{program} is not installed on the server (looked in the tools, ~/.cargo/bin, ~/.local/node/bin and the \
                 PATH): polybius tools install rust trunk node."
            )));
        }
    }
    Ok(Ready { target, build, path, env })
}

/// Why an update cannot start here in `mode`, if it cannot (what `ready` would say, without a target).
pub(crate) async fn cannot_start(state: &AppState, mode: polybius_protocol::UpdateMode) -> Option<String> {
    let origin = match mode {
        polybius_protocol::UpdateMode::Releases => Origin::Release(crate::releases::Release::default()),
        polybius_protocol::UpdateMode::Developer => Origin::Source { source: String::new(), reference: String::new() },
    };
    let target = Target { origin, followed: String::new(), commit: String::new(), by_itself: false };
    match ready(state, target).await {
        Ok(_) => None,
        Err(ApiError::BadRequest(problem)) => Some(problem.english()),
        Err(e) => Some(e.to_string()),
    }
}

/// Tells every agent something of an update or a restart (who started it, its build done, the restart beginning), as a
/// small notice: into each session's turn under way, else with its next input, and kept for its `notices` tool (see
/// `work::tell_every_session`); its `session` tool says how the update goes.
async fn tell_agents(text: &str) {
    let reached = crate::work::tell_every_session(text).await;
    tracing::info!("The agents' sessions are told of the update ({reached})");
}

/// Who started an update Polybius installs by itself, in words for the agents.
const BY_ITSELF: &str = "Polybius itself (it installs updates by itself)";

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
    let by = if target.by_itself { BY_ITSELF.to_owned() } else { by_whom(who, asker) };
    let ready = ready(state, target).await?;
    let started_at = now();
    let commit = ready.target.commit.clone();
    let version = named(Some(&ready.target.followed), &commit);
    let first = match &ready.target.origin {
        Origin::Source { .. } => words("Getting the source"),
        Origin::Release(_) => words("Downloading the release"),
    };
    step(&commit, first, started_at);
    // (Whatever comes of it, Polybius never starts an update to this commit by itself again: to this release, when it
    // names no commit.)
    let held = match &ready.target.origin {
        Origin::Release(release) if commit.is_empty() => &release.tag,
        _ => &commit,
    };
    if !held.is_empty() {
        keep_held(&state.layout, held);
    }
    tracing::info!("{} updates Polybius to {version}, from {}", who.username, ready.target.whence());
    let doing = asked_by(words("Updating to {version}").with("version", &version), asker);
    remember(&state.layout, &words("{doing}…").with("doing", doing.clone()));
    crate::updates::tell_under_way(state).await;
    tell_agents(&format!(
        "{} started an update of Polybius to {version} at {}. It gets ready now (your `session` tool says how far it is); \
         then Polybius restarts, once the work under way ends. Once it is back, your session goes on where it was (it \
         lives on through the restart, or resumes its conversation), and the work the restart cut short is carried \
         on.",
        by,
        time_now()
    ))
    .await;
    let asking = asker.cloned();
    let (state, who, asker, answer) = (state.clone(), who.clone(), asker.map(|a| a.id), commit.clone());
    tokio::spawn(async move {
        let _running = running;
        // (An update that works never comes back here: the server restarts into its new version.)
        if let Err(problem) = run(&state, &who, asker, ready, started_at, doing).await {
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
            remember(&state.layout, &failed);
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
    doing: Words,
) -> Result<(), String> {
    let log = state.layout.update_log();
    let target = &ready.target;
    let place = match &target.origin {
        Origin::Source { .. } => format!(" in {}", ready.build.display()),
        Origin::Release(_) => String::new(),
    };
    std::fs::write(
        &log,
        format!(
            "Updating to {}, {} of {}, asked by {}{place}.\n",
            target.commit,
            target.followed,
            target.whence(),
            who.username
        ),
    )
    .map_err(|e| format!("its log could not be written ({e})"))?;
    // (A clean of the build folders under way ends first: it never meets a build.)
    let _no_clean = match &target.origin {
        Origin::Source { .. } => Some(crate::builds::hold().await),
        Origin::Release(_) => None,
    };
    let obtained = obtain(state, &ready, &log, started_at).await?;
    let outcome = install(state, who, asker, &ready, &obtained, started_at, doing).await;
    // (Still here: it failed. What was downloaded goes; a build stays, for the next one.)
    if let Some(fetched) = &obtained.fetched {
        fetched.remove();
    }
    outcome
}

/// A new version, ready to try: its server, its web client, its browser test (if it has one), the commit it was built
/// from, and, for a release, what was downloaded.
#[derive(Debug)]
pub(crate) struct Obtained {
    binary: PathBuf,
    site: PathBuf,
    test: Option<PathBuf>,
    commit: String,
    printed: String,
    fetched: Option<crate::releases::Fetched>,
}

/// Gets the new version: builds it from its source, or downloads the release and checks its signature; then tries
/// its binary (`polybius version`): a release's must say it was built from the commit the release names.
async fn obtain(state: &AppState, ready: &Ready, log: &Path, started_at: i64) -> Result<Obtained, String> {
    let target = &ready.target;
    let commit = target.commit.as_str();
    let (binary, site, test, fetched) = match &target.origin {
        Origin::Source { .. } => {
            check_out(state, ready, log).await.map_err(|e| format!("the source could not be checked out ({e})"))?;
            step(commit, words("Building the server"), started_at);
            build_server(ready, log).await.map_err(|e| format!("the server did not build ({e})"))?;
            step(commit, words("Building the web client"), started_at);
            build(ready, &ready.build.join("crates/web"), &["trunk", "build", "--release", "--dist", "dist-release"], log)
                .await
                .map_err(|e| format!("the web client did not build ({e})"))?;
            let site = ready.build.join("crates/web/dist-release");
            if !site.join("index.html").is_file() {
                return Err("the web client's build has no index.html".into());
            }
            let test = Some(ready.build.join("crates/web/tests/e2e/app.test.mjs")).filter(|t| t.is_file());
            (built_binary(&ready.build), site, test, None)
        }
        Origin::Release(release) => {
            let fetched = crate::releases::fetch(&state.layout, release, &crate::releases::keys(), |line| note(log, line))
                .await
                .map_err(|e| format!("the release could not be got ({e})"))?;
            (fetched.binary.clone(), fetched.web.clone(), fetched.test.clone(), Some(fetched))
        }
    };
    let mut obtained = Obtained { binary, site, test, commit: commit.to_owned(), printed: String::new(), fetched };
    step(commit, words("Trying the new version"), started_at);
    let tried = try_binary(&obtained.binary).await.and_then(|printed| {
        let built = commit_in(&printed);
        if let Origin::Release(release) = &target.origin {
            match (&release.commit, &built) {
                (Some(named), Some(built)) if !named.eq_ignore_ascii_case(built) => {
                    return Err(format!(
                        "the release {} says it was built from {}, but its binary from {}",
                        release.tag,
                        short(named),
                        short(built)
                    ));
                }
                _ => {}
            }
            if let Some(built) = built {
                obtained.commit = built;
            }
        }
        Ok(printed)
    });
    match tried {
        Ok(printed) => {
            note(log, &format!("The new binary answers: {printed}"));
            obtained.printed = printed;
            Ok(obtained)
        }
        Err(problem) => {
            if let Some(fetched) = &obtained.fetched {
                fetched.remove();
            }
            Err(problem)
        }
    }
}

/// Tries the new version (its agents, the migration on a copy of the data, its interface), then installs it and
/// restarts into it. Answers only if something failed (what is installed is then as it was).
async fn install(
    state: &AppState,
    who: &User,
    asker: Option<Id>,
    ready: &Ready,
    obtained: &Obtained,
    started_at: i64,
    doing: Words,
) -> Result<(), String> {
    let log = state.layout.update_log();
    let target = &ready.target;
    let commit = obtained.commit.as_str();
    let (binary, site) = (obtained.binary.clone(), obtained.site.clone());
    // An agent's life, through the new version's own code (with a stand-in for its harness): a version that breaks
    // the agents is never installed.
    step(commit, words("Testing the agents"), started_at);
    let tested = self_test(&binary).await?;
    note(&log, &tested);
    // The new version on a copy of the real data, never the data itself: a version that cannot migrate it, or read it
    // after, is never installed.
    step(commit, words("Rehearsing the migration on a copy of the data"), started_at);
    let rehearsed = rehearse_migration(state, &binary).await?;
    note(&log, &rehearsed);
    // The interface, used as a person would in a real browser: a version that crashes there is never installed.
    step(commit, words("Trying the interface in a browser"), started_at);
    let tried = try_in_browser(&state.layout, obtained.test.as_deref(), &binary, &site).await?;
    note(&log, &tried);
    let version = named(Some(&target.followed), commit);
    // (With what its browser test said, so an agent watching the update knows whether the interface was tried.)
    tell_agents(&format!(
        "The update to {version} is ready at {} (built, or downloaded and checked), and the new version answers: \
         Polybius installs it and restarts next. {tried}",
        time_now()
    ))
    .await;
    step(commit, words("Getting it ready to install"), started_at);
    // Where the restart backs the data up for a rollback (once the calls and the agents are done, nothing being written:
    // nothing written while the update waits is lost by a rollback).
    let backup_in = backup_place(state).await?;
    let before = read_record(&state.layout);
    let exe = state.layout.program().ok_or("the server's binary is not known")?;
    let (stamp, web) = (commit.to_owned(), web(&state.layout));
    // (The web clients of the version that runs and of the one before: never a staging's own to remove.)
    let theirs: Vec<String> = COMMIT.map(str::to_owned).into_iter().chain(before.previous.clone()).collect();
    let staged = tokio::task::spawn_blocking(move || stage(&binary, &site, &exe, &web, &stamp, &theirs))
        .await
        .map_err(|_| "the install stopped".to_owned())?
        .map_err(|e| format!("it could not be installed ({e})"))?;
    let mut record = Record {
        previous: COMMIT.map(str::to_owned),
        backup: None,
        restart: Some(Restart {
            why: Why::Update,
            commit: Some(commit.to_owned()),
            followed: Some(target.followed.clone()),
            failed: None,
            by: who.id,
            starts: 0,
            asked_by: asker,
            by_itself: target.by_itself,
            program: None,
        }),
        last: read_record(&state.layout).last,
        placed: None,
        was: None,
        held: before.held.clone(),
        set_aside: staged.set_aside(),
        held_at: Some(moment_of(&staged.held[0])),
    };
    note(&log, "Ready to install: it goes in place at the restart, once the agents are done.");
    step(commit, words("Restarting"), started_at);
    // The binary and the web client go in place together, at the restart (what the restart is for written then too,
    // with the backup it made for a rollback and the program it put in place); if the restart does not happen, what ran
    // comes back, with its record.
    let swap = |backup: Option<&Path>| {
        record.backup = backup.map(Path::to_owned);
        // (The program it puts in place keeps the identity of its copy beside it: a rename.)
        if let Some(restart) = record.restart.as_mut() {
            restart.program = crate::rollback::Identity::of(&beside(&staged.exe, ".new"));
        }
        let layout = &state.layout;
        let done = with_record(layout, &record, &beside(&staged.exe, ".new"), || staged.swap_in())
            .map_err(|e| format!("it could not be installed ({e})"))?;
        note(
            &log,
            &if done.with_web {
                format!("Installed {} and {}: restarting.", done.exe.display(), done.web.display())
            } else {
                format!(
                    "Installed {}, not yet {}, which the start puts in place: restarting.",
                    done.exe.display(),
                    done.web.display()
                )
            },
        );
        Ok(move || {
            let back = done.with_held(Record { last: read_record(layout).last, ..before });
            with_record(layout, &back, &beside(&done.exe, ".old"), || done.undo())
                .map_err(|e| format!("{} could not be put back ({e})", done.exe.display()))?;
            written_to_disk(layout, Some(&done.exe))
        })
    };
    let Unrestarted { problem, halt, swapped, holding: _holding } =
        restart(state, doing, "An update", Data::BackUp(backup_in), swap).await;
    // Still here: the new version could not be put in place or started, and the one that runs stays (back in place,
    // or Polybius stops here).
    halt_if(&state.layout, halt);
    if swapped { Err(format!("the server could not restart into it ({problem})")) } else { Err(problem) }
}

/// Fetches what is followed from the source into the build folder (made the first time, then kept: the build there is
/// incremental) and checks its commit out, leaving what git ignores (the build's own files) where it is.
async fn check_out(state: &AppState, ready: &Ready, log: &Path) -> Result<(), String> {
    let build = &ready.build;
    let target = &ready.target;
    let Origin::Source { source, reference } = &target.origin else { return Err("a release has no source".into()) };
    let _folder = FOLDER.lock().await;
    prepare_build_folder(state, build, Some(log)).await?;
    let spec = format!("+{reference}:{}", fetched_as(&target.followed));
    let mut fetch = state.git.command();
    fetch.arg("-C").arg(build).args(["fetch", "--quiet", "--no-tags", "--force", source, &spec]);
    crate::updates::remote_env(&mut fetch);
    logged(&mut fetch, log)?;
    finish(fetch, SOURCE_TIME, "git fetch").await?;
    git(state, build, &["checkout", "--quiet", "--force", "--detach", &target.commit], log).await?;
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
    build_with(ready, dir, args, &[], log).await
}

/// The server.
async fn build_server(ready: &Ready, log: &Path) -> Result<(), String> {
    build(ready, &ready.build, &["cargo", "build", "--release", "-p", "polybius-server"], log).await
}

async fn build_with(ready: &Ready, dir: &Path, args: &[&str], env: &[(&str, &str)], log: &Path) -> Result<(), String> {
    let shown: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).chain(args.iter().map(|a| (*a).to_owned())).collect();
    note(log, &format!("\n$ {}", shown.join(" ")));
    let mut command = build_command(&ready.path, dir, args);
    command.envs(ready.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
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
fn build_command(path: &std::ffi::OsStr, dir: &Path, args: &[&str]) -> Command {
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

/// Runs the new version's test of the whole app in a real browser (`test`: a build's
/// `crates/web/tests/e2e/app.test.mjs`, a release's `tests/e2e/app.test.mjs`; contained: see `work::browser_test`):
/// what it said, or why it failed. Without the test (an older version), Node or a headless browser on the server, or
/// if the test cannot begin there (exit 2), it says so and the update goes on: only a step that ran and failed stops
/// it.
async fn try_in_browser(layout: &Layout, test: Option<&Path>, binary: &Path, site: &Path) -> Result<String, String> {
    let Some(test) = test else {
        return Ok("The interface was not tried in a browser: this version has no browser test.".into());
    };
    let node = crate::tools::current(layout, "node").map(|(_, at)| at).or_else(|| crate::work::node_folder(home().as_deref()));
    let Some(node) = node else {
        return Ok("The interface was not tried in a browser: the server has no Node (polybius tools install node).".into());
    };
    let chrome = match crate::browser::program(layout).await {
        Ok(chrome) => chrome,
        Err(e) => return Ok(format!("The interface was not tried in a browser: there is no headless browser ({e}).")),
    };
    let mut command = match crate::work::browser_test(&node, &chrome, test, binary, site) {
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
    run_new(binary, &["self-test".as_ref()], Duration::from_secs(180), "the new version's agents' self-test", "the new version breaks the agents").await
}

/// Runs the new binary with `args`, with nothing of the server's environment but its home, for `limit` at most: what
/// it printed, or why it failed (`what` did not run or end; `failed`, with the last line it wrote of why).
async fn run_new(binary: &Path, args: &[&std::ffi::OsStr], limit: Duration, what: &str, failed: &str) -> Result<String, String> {
    let mut command = Command::new(binary);
    command.args(args).env_clear().stdin(Stdio::null()).kill_on_drop(true);
    if let Some(home) = home() {
        command.env("HOME", home);
    }
    let output = match tokio::time::timeout(limit, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("{what} did not run ({e})")),
        Err(_) => return Err(format!("{what} did not end in time")),
    };
    let said = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() {
        let problem = String::from_utf8_lossy(&output.stderr);
        let problem = problem.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no word of why").trim();
        let problem: String = problem.trim_start_matches("Error: ").chars().take(600).collect();
        return Err(format!("{failed} ({problem})"));
    }
    Ok(said)
}

/// Rehearses the migration on the new binary (`polybius rehearse-migration`, see `migration_rehearsal`), with copies
/// of the installation's databases made here, each one moment of it (held, its log written into it, while it is
/// copied), in a private folder beside the database's copies, removed after (and those a stopped server left, before):
/// what it said, or why it failed.
async fn rehearse_migration(state: &AppState, binary: &Path) -> Result<String, String> {
    use crate::migration_rehearsal::{ACCOUNTS, PREFIX, WORKSPACES, copy_database, new_folder, remove_old};
    let copies = state.layout.database_copies();
    let folder = copies.join(format!("{PREFIX}{}", now()));
    let made = async {
        std::fs::create_dir_all(&copies).map_err(|e| e.to_string())?;
        remove_old(&copies);
        new_folder(&folder).map_err(|e| e.to_string())?;
        {
            let conn = state.accounts.conn().await;
            checkpoint(&conn, "the accounts").await;
            copy_database(&state.layout.accounts(), &folder.join(ACCOUNTS)).await.map_err(|e| e.to_string())?;
        }
        for workspace in state.install().all() {
            let conn = workspace.db.conn().await;
            checkpoint(&conn, workspace.layout.workspace()).await;
            let to = folder.join(WORKSPACES).join(format!("{}.db", workspace.layout.workspace()));
            copy_database(&workspace.layout.database(), &to).await.map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    };
    let outcome = match made.await {
        Err(e) => Err(format!("the data could not be copied for the migration's rehearsal ({e})")),
        Ok(()) => {
            let args = ["rehearse-migration".as_ref(), "--copies".as_ref(), folder.as_os_str()];
            run_new(binary, &args, Duration::from_secs(600), "the migration's rehearsal", "the new version does not migrate a copy of the data").await
        }
    };
    let _ = std::fs::remove_dir_all(&folder);
    outcome
}

/// Writes a database's log into it before it is copied (its log is copied too, if that fails).
async fn checkpoint(conn: &turso::Connection, which: &str) {
    if let Err(e) = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await {
        tracing::warn!("The log of {which}'s database could not be written into it before its copy ({e}): it is copied with it.");
    }
}

/// Where an update backs the data up for its rollback, and how many backups are kept there: where backups go, else
/// `backups/` of the workspace's folder (made if need be).
async fn backup_place(state: &AppState) -> Result<BackupPlace, String> {
    if let Ok(Some(folder)) = crate::backups::folder(state).await {
        return Ok(BackupPlace { folder, keep: crate::backups::keep_count(state).await });
    }
    Ok(BackupPlace { folder: copies_folder(&state.layout)?, keep: KEEP_COPIES })
}

/// Where an update backs the data up for its rollback (see `backup_place`).
#[derive(Clone, Debug)]
pub(crate) struct BackupPlace {
    folder: PathBuf,
    keep: usize,
}

/// Backs up, for a rollback to put back (see `rollback`), the installation's records (every database, the attachments,
/// the pictures, the instructions, the layout's record) into `place`, kept out of the rotation until a later update
/// has made its own: at the update's restart, its databases `held` (none taken), nothing being written. Answers where.
async fn back_up_for_rollback(
    state: &AppState,
    place: &BackupPlace,
    held: Option<&crate::backups::Held<'_>>,
) -> Result<PathBuf, String> {
    let made = crate::backups::Made {
        scope: crate::backups::Scope::Records,
        kept: Some(crate::backups::Kept::Update),
        held,
        keep: place.keep,
    };
    let backup = crate::backups::make_as(state, &place.folder, &made)
        .await
        .map_err(|e| format!("the data could not be backed up for a rollback ({})", e.words().english()))?;
    Ok(place.folder.join(&backup.name))
}

/// The folder updates back the records up in when backups go nowhere (`backups/` in the workspace's folder), made if
/// need be, which only the server's user reads: the copies hold the workspaces' secrets.
fn copies_folder(layout: &Layout) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let copies = layout.database_copies();
    std::fs::create_dir_all(&copies).map_err(|e| format!("{} could not be made ({e})", copies.display()))?;
    let _ = std::fs::set_permissions(&copies, std::fs::Permissions::from_mode(0o700));
    Ok(copies)
}

/// Where the backups an update keeps for its rollback may be: where backups go, and the workspace's `backups/`.
async fn update_backup_folders(state: &AppState) -> Vec<PathBuf> {
    let mut folders = vec![state.layout.database_copies()];
    if let Ok(Some(folder)) = crate::backups::folder(state).await {
        folders.push(folder);
    }
    folders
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

/// Puts the program `new` in place of `current`, which stays beside it as `current.old` (what is there goes: an
/// update's swap holds it aside first, see `hold_aside`): kept there first, the very file (see `keep_beside`), written
/// to the disk, then `new` renamed over `current` in one rename, so a stop never leaves no program in place (a stop in
/// between leaves the program in place beside itself, which the next start removes: see `not_beside_itself`). If it
/// fails, `current` is as it was. A rename said to have failed but made all the same (`new` gone, another program in
/// place) is the swap done: what was kept beside is then the only one left of the program that was in place, and stays.
fn swap_in(new: &Path, current: &Path) -> std::io::Result<()> {
    let old = beside(current, ".old");
    remove(&old)?;
    if std::fs::symlink_metadata(current).is_ok() {
        keep_beside(current, &old)?;
        sync_folder(current);
    }
    if let Err(e) = renamed(new, current) {
        // (Made all the same, on a disk over the network say: the swap is done, and an undo would lose the program.)
        if std::fs::symlink_metadata(new).is_err() && std::fs::symlink_metadata(current).is_ok() && !same_program(current, &old)
        {
            sync_folder(current);
            tracing::warn!(
                "{} said it could not go to {} ({e}), but it went: the swap is done",
                new.display(),
                current.display()
            );
            return Ok(());
        }
        // (Only a second link to, or a copy of, the program still in place.)
        if same_program(current, &old) {
            let _ = remove(&old);
        }
        return Err(e);
    }
    sync_folder(current);
    Ok(())
}

/// Keeps the program `current` at `old` too: the very file, a second link to it (it keeps its identity, as a rename
/// would: see `rollback::Identity`), else, on a disk that links no file twice, a copy with its time, made beside it
/// first (`old.part`), written to the disk, then renamed to `old`: so `old` is never a copy cut short by a stop, nor
/// one without its time (which would pass for a version before: see `not_beside_itself`). A stop while it is made leaves
/// `old.part`, which the next start removes. Never over something already at `old` (every caller makes room for it
/// first): that may be the only copy of a program, and nothing is done.
fn keep_beside(current: &Path, old: &Path) -> std::io::Result<()> {
    let taken = || {
        std::fs::symlink_metadata(old).is_ok().then(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} is there already: {} is not kept there", old.display(), current.display()),
            )
        })
    };
    if let Some(taken) = taken() {
        return Err(taken);
    }
    if linked(current, old).is_ok() {
        return Ok(());
    }
    let part = beside(old, ".part");
    remove(&part)?;
    let copied = copied_with_time(current, &part).and_then(|()| match taken() {
        Some(taken) => Err(taken),
        None => renamed(&part, old),
    });
    if copied.is_err() {
        let _ = remove(&part);
    }
    copied
}

/// Copies the file `from` to `to`, with its time, written to the disk.
fn copied_with_time(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    // (Opened to read: a file its owner may not write still takes the time it is given.)
    let copy = std::fs::File::open(to)?;
    copy.set_modified(std::fs::metadata(from)?.modified()?)?;
    copy.sync_all()
}

/// A second link to a file (one a test can make fail: see `rollback::tests::fail`).
fn linked(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if crate::rollback::tests::fails(to) {
        return Err(std::io::Error::other("a failure made for a test"));
    }
    std::fs::hard_link(from, to)
}

/// Writes the folder `path` is in to the disk (what a rename did there lasts through a stop once it is); a failure is
/// only said, the restart writing it again before the process is replaced (see `written_to_disk`).
fn sync_folder(path: &Path) {
    if let Some(folder) = path.parent()
        && let Err(e) = crate::rollback::sync_dir(folder)
    {
        tracing::warn!("{} could not be written to the disk: {e}", folder.display());
    }
}

/// Puts the web client's folder `new` in place of `current`, which goes beside it as `current.old` (what is there goes
/// first: an update's swap holds it aside before, see `hold_aside`): exchanged with it at once where the system and its
/// disk can (see `exchange_paths`), so a stop never leaves no web client in place, then the one before, now at `new`,
/// renamed beside it. A stop in between leaves it at `new`, which the next start puts beside (see `web_follows`). If it
/// fails, `current` is as it was.
fn swap_in_folder(new: &Path, current: &Path) -> std::io::Result<()> {
    let old = beside(current, ".old");
    remove(&old)?;
    if std::fs::symlink_metadata(current).is_err() {
        renamed(new, current)?;
    } else {
        exchange_paths(new, current)?;
        if let Err(e) = renamed(new, &old) {
            return Err(match exchange_paths(current, new) {
                Ok(()) => e,
                Err(undo) => std::io::Error::other(format!("{e}, and what was {} is at {} ({undo})", current.display(), new.display())),
            });
        }
    }
    sync_folder(current);
    Ok(())
}

/// Exchanges `current` and `current.old` (a rollback; and a rollback of it puts things back): see `exchange_paths`.
fn exchange(current: &Path) -> std::io::Result<()> {
    exchange_paths(current, &beside(current, ".old"))
}

/// Exchanges `current` and `old`: at once, where the system and its disk can (a stop never leaves one without the
/// other); else by renames (see `exchange_by_renames`). (One a test can make fail, by `old`: see `rollback::tests::fail`.)
fn exchange_paths(current: &Path, old: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if crate::rollback::tests::fails(old) {
        return Err(std::io::Error::other("a failure made for a test"));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other);
        let (from, to) = (c(current)?, c(old)?);
        // SAFETY: both paths are NUL-terminated strings that live through the call.
        let done = unsafe {
            libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_EXCHANGE)
        };
        if done == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        // (A disk or a system that cannot exchange at once: by renames, then.)
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) {
            return Err(error);
        }
    }
    if std::fs::symlink_metadata(current).is_ok_and(|meta| meta.is_file()) {
        exchange_files(current, old)
    } else {
        exchange_by_renames(current, old)
    }
}

/// Exchanges the files `current` and `old` (programs) where they cannot be at once, never leaving `current` without
/// one: `current` kept at `current.swap` too (the very file, a second link to it, which keeps its identity: see
/// `keep_beside`), then `old` renamed over `current`, then `current.swap` renamed to `old`, each step written to the
/// disk. A stop in between leaves `current.swap`, which the next start puts right (see `not_beside_itself`). If a step
/// fails, what was done is undone the same way, and both are as they were (unless an undo fails too, which the error
/// says; or the second step was made though it said it failed, the program that was in place then left at
/// `current.swap` for the next start to put beside). A last step said to have failed but made all the same is the
/// exchange done. What another exchange left at `current.swap` goes first if it is either program; else nothing is
/// done.
fn exchange_files(current: &Path, old: &Path) -> std::io::Result<()> {
    let swap = beside(current, ".swap");
    if std::fs::symlink_metadata(&swap).is_ok() {
        if !(same_program(current, &swap) || same_program(old, &swap)) {
            return Err(std::io::Error::other(format!(
                "what an exchange left at {} is neither {} nor {}: it stays, for the next start to put back",
                swap.display(),
                current.display(),
                old.display()
            )));
        }
        remove(&swap)?;
    }
    keep_beside(current, &swap)?;
    sync_folder(current);
    if let Err(e) = renamed(old, current) {
        // (Only while it is still the program in place: a rename that said it failed may have been made all the same,
        // on a disk over the network say, and then it is the only one left of the program that was in place, which the
        // next start puts beside it.)
        if same_program(current, &swap) {
            let _ = remove(&swap);
        }
        sync_folder(current);
        return Err(e);
    }
    sync_folder(current);
    if let Err(e) = renamed(&swap, old) {
        // (Said to have failed, but made all the same, on a disk over the network say: the exchange is done, and an
        // undo would find `old` taken.)
        if std::fs::symlink_metadata(&swap).is_err() && std::fs::symlink_metadata(old).is_ok() {
            sync_folder(current);
            tracing::warn!("{} said it could not go to {} ({e}), but it went: the exchange is done", swap.display(), old.display());
            return Ok(());
        }
        // (`current` holds what was `old`, `swap` what was `current`: the one kept at `old` too, the other put back.)
        let undone = keep_beside(current, old).and_then(|()| renamed(&swap, current));
        sync_folder(current);
        return match undone {
            Ok(()) => Err(e),
            Err(undo) => Err(std::io::Error::other(format!(
                "{e}, and the exchange could not be undone ({undo}): what was {} is at {}",
                current.display(),
                swap.display()
            ))),
        };
    }
    sync_folder(current);
    Ok(())
}

/// Whether `a` and `b` are the very same program: the same file, or a copy of it with its time and its bytes (see
/// `keep_beside`).
fn same_program(a: &Path, b: &Path) -> bool {
    let (Ok(one), Ok(other)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) else { return false };
    if !(one.is_file() && other.is_file()) {
        return false;
    }
    let identity = crate::rollback::Identity::of(a);
    let alike = one.len() == other.len() && one.modified().ok() == other.modified().ok();
    (identity.is_some() && identity == crate::rollback::Identity::of(b))
        || (alike && std::fs::read(a).ok().is_some_and(|bytes| std::fs::read(b).ok() == Some(bytes)))
}

/// Exchanges `current` and `old` by three renames (`current` going to `current.rollback` meanwhile): if one fails,
/// those made are undone, and both are as they were (unless an undo fails too, which the error says). What an exchange
/// that could not be undone left at `current.rollback` is kept, under a name of its own (`.rollback-<ms>`).
fn exchange_by_renames(current: &Path, old: &Path) -> std::io::Result<()> {
    let aside = beside(current, ".rollback");
    if std::fs::symlink_metadata(&aside).is_ok() {
        let kept = beside(current, &format!(".rollback-{}", now()));
        renamed(&aside, &kept)?;
        tracing::warn!("What an exchange left at {} is kept at {}", aside.display(), kept.display());
    }
    renamed(current, &aside)?;
    if let Err(e) = renamed(old, current) {
        return match renamed(&aside, current) {
            Ok(()) => Err(e),
            Err(undo) => Err(std::io::Error::other(format!("{e}, and {} is at {} ({undo})", current.display(), aside.display()))),
        };
    }
    if let Err(e) = renamed(&aside, old) {
        return match renamed(current, old).and_then(|()| renamed(&aside, current)) {
            Ok(()) => Err(e),
            Err(undo) => Err(std::io::Error::other(format!(
                "{e}, and the exchange could not be undone ({undo}): what was {} is at {}",
                current.display(),
                aside.display()
            ))),
        };
    }
    Ok(())
}

/// A rename (one a test can make fail, or say it failed once made: see `rollback::tests::fail`,
/// `rollback::tests::made_but_fails`).
fn renamed(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if crate::rollback::tests::fails(to) {
        return Err(std::io::Error::other("a failure made for a test"));
    }
    #[cfg(test)]
    if crate::rollback::tests::made_but_failing(to) {
        std::fs::rename(from, to)?;
        return Err(std::io::Error::other("a failure made for a test, once the rename was made"));
    }
    std::fs::rename(from, to)
}

/// Puts a program in place by `put` (with its web client), the program at `coming` going in place, its record
/// (`record`) written first: so a failure never leaves a version in place with another's record (which could name a
/// backup that is not its data's for a rollback, or none). If the program cannot be put in place, the record goes back
/// as it was. The record names the program it comes with and the record it replaced (`placed`, `was`) until both are
/// on the disk (see `written_to_disk`): a stop before the renames reach it leaves the record alone there, which the
/// next start puts back (see `record_follows`). Answers what `put` did, or why not.
fn with_record<T>(
    layout: &Layout,
    record: &Record,
    coming: &Path,
    put: impl FnOnce() -> std::io::Result<T>,
) -> Result<T, String> {
    let was = read_record(layout);
    let placed = crate::rollback::Identity::of(coming);
    let replaced = Record { placed: None, was: None, ..was.clone() };
    let written = Record { placed, was: placed.map(|_| Box::new(replaced)), ..record.clone() };
    write_record(layout, &written).map_err(|e| format!("its record could not be written ({e})"))?;
    // (What `put` held aside, which it puts back as it fails, stays named should it not all go back: the next start
    // puts it back. See `Record::held_at`.)
    let back = Record { held_at: record.held_at.or(was.held_at), ..was };
    put().map_err(|e| {
        if let Err(again) = write_record(layout, &back) {
            tracing::error!("The update's record could not be put back as it was: {again}");
        }
        e.to_string()
    })
}

/// Writes to the disk the folders of the program in place (`exe`, if known) and of the update's record: what was put
/// in place lasts through a stop once they are; then the record no longer needs the way back it kept (see
/// `with_record`).
fn written_to_disk(layout: &Layout, exe: Option<&Path>) -> Result<(), String> {
    for folder in [exe.and_then(Path::parent), layout.update_record().parent()].into_iter().flatten() {
        crate::rollback::sync_dir(folder).map_err(|e| format!("{} could not be written to the disk ({e})", folder.display()))?;
    }
    let record = read_record(layout);
    if exe.is_some() && (record.placed.is_some() || record.was.is_some()) {
        write_record(layout, &Record { placed: None, was: None, ..record })
            .map_err(|e| format!("the update's record could not be written again ({e})"))?;
    }
    if let Some(exe) = exe {
        held_gone(layout, exe);
    }
    Ok(())
}

/// The update's record no longer names where the ones before were held (see `Record::held_at`) once nothing held there is
/// left beside the program `exe` or the web client: all put back (by an undo, a failed swap or a start), or none held.
fn held_gone(layout: &Layout, exe: &Path) {
    let record = read_record(layout);
    let Some(moment) = record.held_at else { return };
    let places = [exe.to_owned(), web(layout)].map(|of| beside(&of, &format!(".held-{moment}")));
    if places.iter().any(|place| std::fs::symlink_metadata(place).is_ok()) {
        return;
    }
    if let Err(e) = write_record(layout, &Record { held_at: None, ..record }) {
        tracing::warn!("The update's record could not be written again, nothing held being left: {e}");
    }
}

/// The update's record as the program in place (`exe`) needs it, at a start: if a swap wrote it for a program that is
/// not in place (a stop came after the record reached the disk, before the renames did: see `with_record`), the record
/// it replaced comes back, which is the program in place's, and that is said in the update's log; else what it kept
/// to go back goes, the program in place being on the disk. Answers the program in place.
fn record_follows(layout: &Layout, exe: &Path) -> Option<crate::rollback::Identity> {
    if let Some(folder) = exe.parent()
        && let Err(e) = crate::rollback::sync_dir(folder)
    {
        tracing::warn!("{} could not be written to the disk: {e}", folder.display());
    }
    let in_place = crate::rollback::Identity::of(exe);
    let record = read_record(layout);
    if record.placed.is_none() {
        return in_place;
    }
    let (follows, back) = following(record, in_place);
    if back {
        note(
            &layout.update_log(),
            "Polybius stopped after the update's record for a program it put in place reached the disk, before that \
             program did: the record goes back as it was, the program in place's.",
        );
    }
    if let Err(e) = write_record(layout, &follows) {
        tracing::warn!("The update's record could not be written again for the program in place: {e}");
    }
    in_place
}

/// The update's record `record` as the program in place (`in_place`) needs it (see `record_follows`), and whether that
/// is the record a swap replaced, which comes back. What a swap that stopped before anything went in place held goes
/// with the versions of that record, which comes back naming where (see `Record::held_at`): the swap's, never an older one.
fn following(record: Record, in_place: Option<crate::rollback::Identity>) -> (Record, bool) {
    let Some(placed) = record.placed else { return (record, false) };
    let held = record.held_at;
    match record.was {
        Some(was) if in_place != Some(placed) => (Record { held_at: held.or(was.held_at), ..*was }, true),
        _ => (Record { placed: None, was: None, ..record }, false),
    }
}

/// Puts the version that ran back in place once a restart into another failed: its record (`record`) first, then its
/// program (`exe`, exchanged with the one beside it) and its web client (`web`, if one goes back too), all written to
/// the disk (see `with_record`). Answers why not, if the program could not be put back, or not for good: then its data
/// must stay as the version in place needs (see `Halt::Program`). (A web client that cannot be put back is only said:
/// the next start puts back the one that goes with the program in place, see `web_follows`.)
fn put_back_program(layout: &Layout, exe: &Path, web: Option<&Path>, record: &Record) -> Result<(), String> {
    with_record(layout, record, &beside(exe, ".old"), || {
        exchange(exe)?;
        if let Some(web) = web {
            match exchange(web) {
                Ok(()) => freshen(web),
                Err(e) => tracing::error!("The web client before could not be put back: {e}"),
            }
        }
        Ok(())
    })
    .map_err(|e| format!("{} could not be put back ({e})", exe.display()))?;
    written_to_disk(layout, Some(exe))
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
                // (Opened to read: a file its owner may not write still takes the time it is given.)
                if let Ok(file) = std::fs::File::open(&path) {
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
    /// The commit the build is from (its web client's stamp).
    commit: String,
    /// What was set aside before the staging, beside the program and the web client (see `displaced`, `held`), which
    /// goes once the new version serves (see `set_aside`).
    earlier: Vec<PathBuf>,
    /// Where the program and the web client before (`.old`) are held aside while the build goes in place (`.held-<moment>`,
    /// one moment for both: see `hold_place`), so a swap that fails puts them back.
    held: [PathBuf; 2],
}

impl Staged {
    /// A build staged for the program `exe` and the web client `web` from `commit`, `earlier` set aside before it.
    fn at(exe: &Path, web: &Path, commit: &str, earlier: Vec<PathBuf>) -> Staged {
        let held = hold_place(exe, web);
        Staged { exe: exe.to_owned(), web: web.to_owned(), commit: commit.to_owned(), earlier, held }
    }

    /// What the update sets aside, which goes once the version it installs serves (see `started`), never before (the
    /// restart may fail, and the version that runs come back): what was set aside before its staging, and the program
    /// and the web client before the ones that run, held aside as the build goes in place (from then on, the ones that
    /// go with the programs are the one in place and the one beside it). What the staging set aside stays. (Both places
    /// of the holds, whether or not there is a program or a web client to hold: a name only holds take, see `held`.)
    fn set_aside(&self) -> Vec<PathBuf> {
        self.earlier.iter().chain(&self.held).cloned().collect()
    }

    /// Puts the build in place, the binary then the web client, each keeping what was there as `.old`: each in one
    /// step (see `swap_in`, `swap_in_folder`), so a stop never leaves either missing; one between the two leaves the
    /// web client before in place, which the next start puts right (see `web_follows`). The ones before those (`.old`)
    /// are held aside first, both before anything goes in place (see `held`), never removed here: they go once the new
    /// version serves (see `set_aside`), and a start puts them back beside the ones in place if a stop left none there
    /// (see `held_back`). If anything fails, what runs is as it was, the ones before beside it again, and the copies
    /// go; but for the program before, if it cannot be put back once the web client could not be put in place: the
    /// build is then installed as a stop between the two leaves it (its record kept, the web client that goes with it
    /// put in place at its start), and the restart goes on.
    fn swap_in(self) -> std::io::Result<Installed> {
        let (exe_new, web_new) = (beside(&self.exe, ".new"), beside(&self.web, ".new"));
        let held = hold_aside(&self.exe, &self.held[0])
            .and_then(|()| hold_aside(&self.web, &self.held[1]))
            .and_then(|()| swap_in(&exe_new, &self.exe));
        if let Err(e) = held {
            let _ = remove(&exe_new);
            let _ = remove(&web_new);
            put_back_held(&self.exe, &self.held[0]);
            put_back_held(&self.web, &self.held[1]);
            return Err(e);
        }
        if let Err(e) = swap_in_folder(&web_new, &self.web) {
            if let Err(back) = renamed(&beside(&self.exe, ".old"), &self.exe) {
                tracing::error!(
                    "The web client could not be put in place ({e}), nor the program before back ({back}): the new \
                     version stays in place, the web client that goes with it put in place at its start"
                );
                self.web_left(false);
                return Ok(Installed { exe: self.exe, web: self.web, with_web: false, held: self.held });
            }
            self.web_left(true);
            put_back_held(&self.exe, &self.held[0]);
            put_back_held(&self.web, &self.held[1]);
            return Err(e);
        }
        Ok(Installed { exe: self.exe, web: self.web, with_web: true, held: self.held })
    }

    /// What a web client's swap that failed left at `.new` (see `swap_in_folder`), the program before back in place
    /// (`back`) or not: the build staged, which goes, or stays for the next start to put in place with its program (see
    /// `web_follows`); or the web client before, its exchange with the build not undone (the build in place), which is
    /// never removed (it may be its only copy): back with its program, it is exchanged with the build again, or else
    /// goes beside the one in place and back in place from there, the build going; not back, it goes beside it. If it
    /// cannot, it stays where it is, and the next start puts it back.
    fn web_left(&self, back: bool) {
        let (new, old) = (beside(&self.web, ".new"), beside(&self.web, ".old"));
        if std::fs::symlink_metadata(&new).is_err() {
            return;
        }
        if stamped(&new).as_deref() == Some(self.commit.as_str()) {
            if back {
                let _ = remove(&new);
            }
            return;
        }
        // (Back: the web client before and the build exchanged again at once, if they can be now.)
        if back {
            match exchange_paths(&new, &self.web) {
                Ok(()) => {
                    sync_folder(&self.web);
                    freshen(&self.web);
                    if stamped(&new).as_deref() == Some(self.commit.as_str()) {
                        let _ = remove(&new);
                    }
                    return;
                }
                Err(e) => tracing::warn!("The web client before could not be exchanged back with the build at once: {e}"),
            }
        }
        // (`.old` is free: held aside, see `Staged::held`.)
        let beside_it = remove(&old).and_then(|()| renamed(&new, &old));
        if beside_it.is_ok() && !back {
            sync_folder(&self.web);
            return;
        }
        match beside_it.and_then(|()| exchange(&self.web)) {
            Ok(()) => {
                freshen(&self.web);
                if stamped(&old).as_deref() == Some(self.commit.as_str()) {
                    let _ = remove(&old);
                }
            }
            Err(e) => tracing::error!("The web client before could not be put back ({e}): the next start puts it back"),
        }
    }
}

/// What an install put in place: the server's binary and the web client's folder (`with_web`: the web client that goes
/// with it too, else the next start puts it in place).
struct Installed {
    exe: PathBuf,
    web: PathBuf,
    with_web: bool,
    /// Where the ones before were held aside (see `Staged::held`).
    held: [PathBuf; 2],
}

impl Installed {
    /// Puts back what was there before (the `.old` ones): the binary at once (renamed over the new one), then the web
    /// client (exchanged with the new one, which goes), and the ones before them beside them again (see `put_back_held`).
    /// Answers why not, if the binary could not be put back (a web client that cannot is only said: the next start puts
    /// back the one that goes with the program, see `web_follows`).
    fn undo(&self) -> std::io::Result<()> {
        let old = beside(&self.exe, ".old");
        if std::fs::symlink_metadata(&old).is_ok() {
            renamed(&old, &self.exe)?;
        }
        put_back_held(&self.exe, &self.held[0]);
        let old = beside(&self.web, ".old");
        if std::fs::symlink_metadata(&old).is_ok()
            && let Err(e) = exchange(&self.web).and_then(|()| remove(&old))
        {
            tracing::error!("The web client before could not be put back: {e}");
        }
        put_back_held(&self.web, &self.held[1]);
        freshen(&self.web);
        Ok(())
    }

    /// The record `back` an undo writes (see `undo`), naming where the ones before were held (see `Record::held_at`): the
    /// undo puts them back beside the ones that ran, with which they go, and a start puts back what it left held.
    fn with_held(&self, back: Record) -> Record {
        Record { held_at: Some(moment_of(&self.held[0])), ..back }
    }
}

/// Holds the program or web client beside `current` (`.old`), if one is there, aside at `held` (a free place: see
/// `hold_place`), written to the disk: an update's swap makes room for the one in place there, never removing the one
/// before until the new version serves (see `Staged::set_aside`). A stop after it leaves it there, and the next start
/// puts it back beside the one in place if none is there (see `held_back`, `web_held_back`).
fn hold_aside(current: &Path, held: &Path) -> std::io::Result<()> {
    let old = beside(current, ".old");
    if std::fs::symlink_metadata(&old).is_err() {
        return Ok(());
    }
    if std::fs::symlink_metadata(held).is_ok() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} is there already", held.display())));
    }
    renamed(&old, held)?;
    sync_folder(current);
    Ok(())
}

/// Puts what `hold_aside` held aside at `held` back beside `current` (`.old`), if that place is free; else it stays aside,
/// never removed but with what the update set aside (see `Staged::set_aside`), or by the next update that goes through
/// (see `stage`).
fn put_back_held(current: &Path, held: &Path) {
    let old = beside(current, ".old");
    if std::fs::symlink_metadata(held).is_err() || std::fs::symlink_metadata(&old).is_ok() {
        return;
    }
    match renamed(held, &old) {
        Ok(()) => sync_folder(current),
        Err(e) => tracing::error!("{} could not be put back beside {} ({e}): it stays aside", held.display(), current.display()),
    }
}

/// Free places to hold the program `exe` and the web client `web` before aside (`.held-<moment>` beside each: see
/// `held`), one moment for both: now in milliseconds, or the first after it that neither took.
fn hold_place(exe: &Path, web: &Path) -> [PathBuf; 2] {
    let mut moment = now();
    loop {
        let places = [exe, web].map(|of| beside(of, &format!(".held-{moment}")));
        if places.iter().all(|place| std::fs::symlink_metadata(place).is_err()) {
            return places;
        }
        moment += 1;
    }
}

/// What updates' swaps held aside beside the program or the web client `of` (`.held-<moment>`: see `hold_aside`), the
/// last held first. No other takes that name.
fn holds_beside(of: &Path) -> Vec<PathBuf> {
    let mut found = set_aside(of, &[".held"]);
    found.sort_by_key(|place| std::cmp::Reverse(moment_of(place)));
    found
}

/// The moment in the name of what was set aside (`<name><suffix>-<moment>`: see `set_aside`), 0 if none.
fn moment_of(place: &Path) -> u128 {
    let name = place.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    name.rsplit('-').next().and_then(|moment| moment.parse().ok()).unwrap_or(0)
}

/// Added to the name of what goes (`<name>.going`), renamed so before it is removed: a removal cut short by a stop leaves
/// it under a name no start takes for a web client or a program (see `beside_web`, `set_aside`), and the next start
/// finishes it (see `gone`).
const GOING: &str = ".going";

/// Removes what an update set aside, once the version it installed serves (see `Staged::set_aside`): each renamed
/// first (see `GOING`), written to the disk, so a removal cut short never leaves a web client in part where a start
/// could take it.
fn let_go(set_aside: &[PathBuf]) {
    for place in set_aside {
        if std::fs::symlink_metadata(place).is_err() {
            continue;
        }
        let going = beside(place, GOING);
        let gone = remove(&going).and_then(|()| renamed(place, &going)).and_then(|()| {
            sync_folder(place);
            remove(&going)
        });
        match gone {
            Ok(()) => tracing::info!("{} (set aside by the update) goes, the new version serving", place.display()),
            Err(e) => tracing::warn!("{} (set aside by the update) could not be removed: {e}", place.display()),
        }
    }
}

/// Finishes what a stop cut short as it removed something set aside beside the program or the web client `of` (see
/// `GOING`).
fn gone(of: &Path) {
    let (Some(folder), Some(name)) = (of.parent(), of.file_name()) else { return };
    let prefix = format!("{}.", name.to_string_lossy());
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let found = entry.file_name().to_string_lossy().into_owned();
        if found.starts_with(&prefix) && found.ends_with(GOING) {
            match remove(&entry.path()) {
                Ok(()) => tracing::info!("{} (cut short as it went) goes", entry.path().display()),
                Err(e) => tracing::warn!("{} (cut short as it went) could not be removed: {e}", entry.path().display()),
            }
        }
    }
}

/// Copies a build beside the places it goes to (`.new` beside `exe` and `web`), the web client stamped with the commit
/// it was built from (its `version` file). Nothing that runs changes: the build goes in place at the restart. All of it
/// is written to the disk before the swap may put it in place, the stamp last: a web client stamped is whole on the
/// disk, and a power cut after the swap never leaves a program or a web client in place that is empty or cut short. The
/// web client is copied beside its place first (`.new.part`), and comes to `.new` once it is whole and stamped: so what
/// is at `.new` is always a whole web client, and a staging cut short is only ever at `.new.part`. What an earlier
/// staging left there is its own and goes: a build stamped for a commit that is none of `theirs` (the version that runs
/// and the one before). Anything else at `.new` is a web client a swap left there, the one before, say, which may be
/// the only copy of what it holds: it goes aside (`.displaced-<moment>`), never removed, nor beside the one in place,
/// where the swap would replace it. What was set aside before it, and what the swaps of updates that did not go
/// through held aside (see `holds_beside`), goes only once the new version serves (see `Staged::set_aside`).
fn stage(binary: &Path, site: &Path, exe: &Path, web: &Path, commit: &str, theirs: &[String]) -> std::io::Result<Staged> {
    use std::os::unix::fs::PermissionsExt;
    let (exe_new, web_new, web_part) = (beside(exe, ".new"), beside(web, ".new"), beside(web, ".new.part"));
    // (What was set aside before this staging, which goes once the new version serves: not what it sets aside now. With
    // it, what the swaps of updates that did not go through held aside: the one before is the one beside it now.)
    let earlier: Vec<PathBuf> = displaced(web).into_iter().chain(holds_beside(exe)).chain(holds_beside(web)).collect();
    remove(&exe_new)?;
    remove(&web_part)?;
    if std::fs::symlink_metadata(&web_new).is_ok() {
        let own = stamped(&web_new).is_some_and(|stamp| !theirs.contains(&stamp));
        if own {
            remove(&web_new)?;
        } else {
            let aside = displaced_place(web);
            renamed(&web_new, &aside)?;
            crate::rollback::sync_dir(web.parent().unwrap_or(Path::new(".")))?;
            tracing::warn!("The web client at {} is kept at {}", web_new.display(), aside.display());
        }
    }
    std::fs::copy(binary, &exe_new)?;
    std::fs::set_permissions(&exe_new, std::fs::Permissions::from_mode(0o755))?;
    crate::backups::copy_plain(site, &web_part)?;
    crate::rollback::sync_fs(&exe_new)?;
    crate::rollback::sync_fs(&web_part)?;
    let mut stamp = std::fs::File::create(web_part.join(STAMP))?;
    stamp.write_all(format!("{commit}\n").as_bytes())?;
    stamp.sync_all()?;
    crate::rollback::sync_dir(&web_part)?;
    renamed(&web_part, &web_new)?;
    for folder in [exe.parent(), web.parent()].into_iter().flatten() {
        crate::rollback::sync_dir(folder)?;
    }
    Ok(Staged::at(exe, web, commit, earlier))
}

/// What was set aside beside the web client's folder (`web`; `.displaced-<moment>`): web clients, by a
/// start, to put the one before beside the one in place, or one it found where it has no place to stay (see
/// `web_follows`, `keep_web_client`), and by a staging, one it found where it stages (see `stage`), one installed by
/// hand, say, which may be the only copy of what it holds. No start removes them (see `tidy_aside`); an update does,
/// once the version it installed serves, those set aside before its staging (see `Staged::set_aside`): from then on,
/// the ones that go with the programs are the one in place and the one beside it. (What an update's swap holds aside
/// has a name of its own: see `holds_beside`.)
fn displaced(web: &Path) -> Vec<PathBuf> {
    set_aside(web, &[".displaced"])
}

/// A free place to set a web client aside, beside the web client's folder `web`: `.displaced-<moment>`, the moment now
/// in milliseconds, or the first after it that no other took (see `displaced`).
fn displaced_place(web: &Path) -> PathBuf {
    let mut moment = now();
    loop {
        let place = beside(web, &format!(".displaced-{moment}"));
        if std::fs::symlink_metadata(&place).is_err() {
            return place;
        }
        moment += 1;
    }
}

/// The web clients without a stamp beside the web client's folder `web` where none has a place to stay: where an
/// update stages (`.new`: whole, as a staging is only ever cut short at `.new.part`, which is none), and where
/// exchanges by renames set things aside (`.rollback`, `.new.rollback`, each also with `-<moment>`), which a start
/// tidies once each is where it belongs (see `tidy_aside`); those first. Those with a stamp are known by it (see
/// `web_follows`).
fn homeless(web: &Path) -> Vec<PathBuf> {
    let staged = beside(web, ".new");
    let mut found: Vec<PathBuf> = set_aside(web, &[".new", ".rollback", ".new.rollback"])
        .into_iter()
        .filter(|place| place.is_dir() && stamped(place).is_none())
        .collect();
    // (What an exchange set aside first, the one before, say, which then comes beside the one in place.)
    found.sort_by_key(|place| *place == staged);
    found
}

/// Keeps the web client at `place`, beside the web client's folder `web` where it has no place to stay (`.new`, where
/// the next update stages; or where an exchange by renames sets things aside, which a start tidies): beside the one in
/// place (`.old`) if none is there, where a rollback finds it, else aside (`.displaced-<moment>`: see `displaced`).
/// Never removed.
fn keep_web_client(web: &Path, place: &Path) -> std::io::Result<()> {
    let old = beside(web, ".old");
    let to = if std::fs::symlink_metadata(&old).is_err() { old } else { displaced_place(web) };
    renamed(place, &to)?;
    sync_folder(web);
    tracing::warn!("The web client at {} is kept at {}", place.display(), to.display());
    Ok(())
}

/// What was set aside beside `of` under a name made of its own and one of `suffixes` (`<name><suffix>`), and of a
/// moment too (`<name><suffix>-<digits>`); nothing else.
fn set_aside(of: &Path, suffixes: &[&str]) -> Vec<PathBuf> {
    let Some(name) = of.file_name().map(|name| name.to_string_lossy().into_owned()) else { return Vec::new() };
    let names: Vec<String> = suffixes.iter().map(|suffix| format!("{name}{suffix}")).collect();
    let mut found: Vec<PathBuf> = std::fs::read_dir(of.parent().unwrap_or(Path::new(".")))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|place| {
            let found = place.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            names.iter().any(|name| {
                found.strip_prefix(name.as_str()).is_some_and(|rest| {
                    rest.is_empty()
                        || rest.strip_prefix('-').is_some_and(|moment| !moment.is_empty() && moment.bytes().all(|b| b.is_ascii_digit()))
                })
            })
        })
        .collect();
    found.sort();
    found
}

/// What a restart does with the data once the agents are done and nothing is written: an update backs it up for its
/// rollback, there; a rollback puts the update's backup back (see `rollback`), or, the update having made none, leaves
/// it as it is.
pub(crate) enum Data<'a> {
    BackUp(BackupPlace),
    PutBack(&'a crate::rollback::Plan),
    AsItIs,
}

/// Restarts the server: once the calls and the agent are done (see the top), the drafts committed and nothing being
/// written, it does what `data` says (an update's backup, or a rollback's data put back), `swap` puts the new version in
/// place (given the backup made, for an update; answering what puts the version that runs back in place), and the
/// process is replaced by the program now in place, with the same arguments and environment. What is said of it
/// (`doing`) says once that the restart waits for the agent, who is told that `what` ("An update", "A rollback")
/// waits. Answers only if it could not (what `swap` answered, if it failed; see `Unrestarted`).
async fn restart<Back: FnOnce() -> Result<(), String>>(
    state: &AppState,
    doing: Words,
    what: &str,
    data: Data<'_>,
    swap: impl FnOnce(Option<&Path>) -> Result<Back, String>,
) -> Unrestarted {
    wait_for_calls(state).await;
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
    restart_with(state, &wait, watcher(state, doing), data, swap, || replace_process(&state.layout)).await
}

/// What a restart holds once the agent is done, so nothing is written meanwhile: each workspace's writes and
/// database, and the installation's accounts.
struct Holding<'a> {
    writes: Vec<tokio::sync::MutexGuard<'a, ()>>,
    conns: Vec<tokio::sync::MutexGuard<'a, turso::Connection>>,
    accounts: Option<tokio::sync::MutexGuard<'a, turso::Connection>>,
}

/// Holds `workspaces`' writes and databases, then the accounts, each in turn. A lock not had within a
/// moment lets go of every other and tries again, so a task holding one while it waits for another never meets it.
async fn hold<'a>(state: &'a AppState, workspaces: &'a [AppState]) -> Holding<'a> {
    const PATIENCE: Duration = Duration::from_secs(2);
    loop {
        let mut held = Holding { writes: Vec::new(), conns: Vec::new(), accounts: None };
        let mut whole = true;
        for workspace in workspaces {
            match tokio::time::timeout(PATIENCE, workspace.writes.lock()).await {
                Ok(guard) => held.writes.push(guard),
                Err(_) => whole = false,
            }
            if !whole {
                break;
            }
        }
        if whole {
            for workspace in workspaces {
                match tokio::time::timeout(PATIENCE, workspace.db.conn()).await {
                    Ok(guard) => held.conns.push(guard),
                    Err(_) => whole = false,
                }
                if !whole {
                    break;
                }
            }
        }
        if whole {
            match tokio::time::timeout(PATIENCE, state.accounts.conn()).await {
                Ok(guard) => held.accounts = Some(guard),
                Err(_) => whole = false,
            }
        }
        if whole {
            return held;
        }
        drop(held);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Why a restart did not happen (`problem`), and whether the new version had been put in place (`swapped`: the one
/// that ran is back in place by now, unless `halt` says it could not be); and why this process must stop, if it must
/// (`halt`): then nothing writes in it any more (the databases stay held, as one may be aside where no start looks, and
/// so do the restart's safe point and the backups' turn, in `holding`), and the caller stops it (see `halt`), the next
/// start making the data follow the program in place (see `rollback::recover`).
struct Unrestarted {
    problem: String,
    halt: Option<Halt>,
    swapped: bool,
    holding: Option<(crate::work::Quiet, tokio::sync::MutexGuard<'static, ()>)>,
}

/// Why a restart that did not happen stops Polybius (see `halt`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Halt {
    /// The data a rollback put back could not all be put back as it was: what could not.
    Data(String),
    /// The version that ran could not be put back in place (or not for good) once the restart failed: why. Its data
    /// stays as the version in place needs (a rollback's journal kept, for the next start to finish it).
    Program(String),
}

/// Stops the process (`why`): the data a rollback put back not all put back as it was, or the version that ran not back
/// in place. Nothing may write where the next start would not read it, nor run on data another version needs. That
/// start makes the data follow the program then in place before it opens anything, or says why it cannot and does not
/// start; if a rollback's journal could not be kept on the disk, it cannot tell, which is said. Said in the update's log
/// and for the Updates section first.
fn halt(layout: &Layout, why: &Halt) -> ! {
    let journaled = crate::rollback::journaled(layout.data());
    let said = match why {
        Halt::Data(left) if journaled => words(
            "The rollback could not put the data back as it was ({left}): Polybius stops, so nothing is written where it \
             would be lost, and its next start puts the rest back before it opens anything, or says why it cannot.",
        )
        .with("left", left.as_str()),
        Halt::Data(left) => words(
            "The rollback could not put the data back as it was ({left}), and its journal is not on the disk: Polybius \
             stops, so nothing is written where it would be lost. Its next start cannot tell what is where: put back by \
             hand what is said here before starting it.",
        )
        .with("left", left.as_str()),
        Halt::Program(why) => words(
            "The restart failed, and the version that ran could not be put back in place ({why}): Polybius stops, so \
             that it runs on no data another version needs. Its next start runs the version now in place, the data made \
             to follow it first.",
        )
        .with("why", why.as_str()),
    };
    tracing::error!("{said}");
    note(&layout.update_log(), &said.english());
    remember(layout, &said);
    std::process::exit(1);
}

/// Stops the process if a restart that did not happen must (see `Unrestarted`).
fn halt_if(layout: &Layout, why: Option<Halt>) {
    if let Some(why) = why {
        halt(layout, &why);
    }
}

/// `restart`, waiting for the agent as `wait` says (`told` hears how it goes), doing what `data` says, putting the new
/// version in place with `swap` (and the one that ran back with what it answers, if `exec`, which replaces the process,
/// fails: that answers why not, if it could not be put back, or not for good).
async fn restart_with<Back: FnOnce() -> Result<(), String>>(
    state: &AppState,
    wait: &crate::work::Wait,
    told: impl FnMut(crate::work::Waiting),
    data: Data<'_>,
    swap: impl FnOnce(Option<&Path>) -> Result<Back, String>,
    exec: impl FnOnce() -> std::io::Error,
) -> Unrestarted {
    // (A moment for the answer to whoever asked to reach them.)
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Nothing the agent runs outlives the old process unseen.
    let quiet = crate::work::safe_point(wait, told).await;
    set_step(words("Installing"));
    // Every workspace and the accounts are held from here on, and no backup is made meanwhile (one under way ends
    // first).
    let backups_turn = crate::backups::one_at_a_time().await;
    let workspaces = state.install().all();
    for workspace in &workspaces {
        crate::folders::flush_all_drafts(workspace).await;
    }
    let held = hold(state, &workspaces).await;
    // The messages being written are kept as they are now, the databases held from here on: none changed before is
    // left unwritten.
    for (workspace, conn) in workspaces.iter().zip(&held.conns) {
        crate::drafts::flush_on(workspace, conn).await;
        let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", ()).await;
    }
    let Some(accounts) = held.accounts.as_deref() else {
        return Unrestarted { problem: "the accounts could not be held".into(), halt: None, swapped: false, holding: None };
    };
    let given = crate::backups::Held {
        accounts,
        workspaces: workspaces.iter().zip(&held.conns).map(|(w, conn)| (w.workspace.id, &**conn)).collect(),
    };
    let log = state.layout.update_log();
    let done = match data {
        Data::BackUp(place) => {
            set_step(words("Backing up the data for a rollback"));
            back_up_for_rollback(state, &place, Some(&given))
                .await
                .map(|backup| {
                    note(&log, &format!("Backed up the installation's records for a rollback into {}.", backup.display()));
                    (None, Some(backup))
                })
                .map_err(|problem| crate::rollback::Failed { problem, half: false })
        }
        Data::PutBack(plan) => {
            set_step(words("Setting aside what was written since the update, and putting its backup back"));
            crate::rollback::at_restart(state, plan, &given, |line| note(&log, line)).await.map(|rolled| (Some(rolled), None))
        }
        Data::AsItIs => Ok((None, None)),
    };
    drop(given);
    // The restart does not happen: the data is as it was, the agent works again, the requests that waited go on, and
    // what the wait cut short runs again. Unless the data is not all as it was: then nothing writes again in this
    // process, everything staying held, for the caller to stop it (see `Unrestarted`).
    let unrestarted = |problem: String, halt: Option<Halt>, swapped: bool| {
        let holding = if halt.is_some() {
            std::mem::forget(held);
            Some((quiet, backups_turn))
        } else {
            drop((held, backups_turn, quiet));
            crate::pending::resume_set_aside(state);
            None
        };
        Unrestarted { problem, halt, swapped, holding }
    };
    let (rolled, backup) = match done {
        Ok(done) => done,
        Err(failed) => {
            let halt = failed.half.then(|| Halt::Data(failed.problem.clone()));
            return unrestarted(failed.problem, halt, false);
        }
    };
    // What the restart did with the data is undone if it does not happen: what could not be put back, if anything,
    // said.
    let undo = || -> Option<Halt> {
        let undone = rolled.as_ref().map_or(Ok(Vec::new()), crate::rollback::Rolled::undo);
        if let Some(backup) = &backup {
            let _ = std::fs::remove_dir_all(backup);
        }
        match undone {
            Ok(again) => {
                let aside = rolled.as_ref().map(|r| r.done.aside.clone()).unwrap_or_default();
                if let Some(said) = crate::rollback::made_again_said(&aside, &again) {
                    note(&log, &said);
                }
                None
            }
            Err(left) => Some(Halt::Data(left)),
        }
    };
    // (The data a rollback put back goes back as it was only with the version it was for in place: else it stays as
    // the version in place needs, its journal too, and Polybius stops.)
    let not_back = || -> Option<Halt> {
        let rolled = rolled.as_ref()?;
        (!rolled.done.began_from(state.layout.program().as_deref()))
            .then(|| Halt::Program("the program in place is not the version the data before the rollback is for".into()))
    };
    let back = match swap(backup.as_deref()) {
        Ok(back) => back,
        Err(problem) => {
            let halt = not_back().or_else(undo);
            return unrestarted(problem, halt, false);
        }
    };
    // What the restart did is written to the disk before the process becomes the version now in place: the program and
    // its record; then the journal of the data a rollback put back goes (the data and the program agree). If they
    // cannot be, it stays: the next start, the version before in place, finishes the rollback.
    let written = written_to_disk(&state.layout, state.layout.program().as_deref())
        .inspect_err(|e| tracing::warn!("Before the restart: {e}"))
        .is_ok();
    if let Some(rolled) = &rolled
        && written
    {
        rolled.done.settle();
    }
    set_step(words("Restarting"));
    // The terminals' shells end with this process: the new one keeps them, ended.
    crate::terminal::save();
    tracing::info!("Restarting into the version now in place");
    let error = exec();
    // Still here: the journal of the data put back first, then the version that ran back in place with its record,
    // written to the disk, then its data as it was. A stop anywhere in between leaves a start the journal and the
    // program it needs (see `rollback::recover`). If the journal cannot be written again, or that version cannot be put
    // back (or is not the one in place after all), the data stays as the version in place needs (and so do an
    // update's backup and record): this process stops, and the next start runs the version in place.
    if let Some(Err(why)) = rolled.as_ref().map(|rolled| rolled.done.journal_again()) {
        return unrestarted(error.to_string(), Some(Halt::Program(why)), true);
    }
    if let Err(why) = back() {
        return unrestarted(error.to_string(), Some(Halt::Program(why)), true);
    }
    let halt = not_back().or_else(undo);
    unrestarted(error.to_string(), halt, true)
}

/// A restart ends the calls under way (in every workspace): it waits for them to end first, `CALL_WAIT` at most.
async fn wait_for_calls(state: &AppState) {
    let since = std::time::Instant::now();
    let mut said = false;
    while calls_under_way(state) && since.elapsed() < CALL_WAIT {
        if !said {
            set_step(words("Waiting for the calls under way to end"));
            tracing::info!("The restart waits for the calls under way to end");
            said = true;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Whether a call is under way, in any workspace.
pub(crate) fn calls_under_way(state: &AppState) -> bool {
    state.install().all().iter().any(|workspace| workspace.live.calls(|calls| calls.any()))
}

/// Replaces this process with the server's binary (as it is now), run with the same arguments and environment.
/// Answers only if it could not.
fn replace_process(layout: &Layout) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let Some(exe) = layout.program() else { return std::io::Error::other("the server's binary is not known") };
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec()
}

/// Whether there is a version kept beside the running one, to roll back to.
pub(crate) fn can_roll_back(layout: &Layout) -> bool {
    layout.program().is_some_and(|exe| beside(&exe, ".old").is_file())
}

/// When the data a rollback would put back is from (the update's backup), as people read it, if there is one.
pub(crate) fn rollback_moment(layout: &Layout) -> Option<String> {
    let backup = read_record(layout).backup?;
    crate::backups::about_of(&backup).map(|(at, _)| crate::rollback::moment(at))
}

/// The commit a rollback would put back, if known.
pub(crate) fn previous(layout: &Layout) -> Option<String> {
    read_record(layout).previous.filter(|_| can_roll_back(layout))
}

/// The rollback of the running version: the update's backup to put back (see `rollback`), if that update made one;
/// else why it cannot be put back. Where what is written since goes aside: where backups go, else the workspace's
/// `backups/`.
async fn rollback_plan(state: &AppState, record: &Record) -> ApiResult<Option<crate::rollback::Plan>> {
    let Some(backup) = &record.backup else { return Ok(None) };
    let (set_aside_in, keep) = match crate::backups::folder(state).await.ok().flatten() {
        Some(folder) => (folder, crate::backups::keep_count(state).await),
        None => {
            let copies = copies_folder(&state.layout).map_err(|e| {
                ApiError::BadRequest(words("What was written since cannot be set aside: {e}.").with("e", e))
            })?;
            (copies, KEEP_COPIES)
        }
    };
    crate::rollback::Plan::of(backup, set_aside_in, keep).map(Some).map_err(|e| {
        ApiError::BadRequest(
            words("The update's backup cannot be put back ({e}): nothing was rolled back.").with("e", e),
        )
    })
}

/// Rolls back to the version kept beside the running one, asked by `who`: tries it, and restarts into it (in the
/// background), swapping it in with its web client at the restart, and the data as the update's backup holds it (see
/// `rollback`; what was written since is set aside first, in a backup of its own). An update made by a version that
/// kept no backup for it brings the program back alone, on the data as it is. Answers what it does, for whoever asked
/// (the command line).
pub async fn roll_back(state: &AppState, who: &User) -> ApiResult<String> {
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
    // (Its data is swapped in while this version is in place, for the one before: see `rollback::recover`.)
    let plan = rollback_plan(state, &before)
        .await?
        .map(|plan| plan.between(crate::rollback::Identity::of(&exe), crate::rollback::Identity::of(&old)));
    let counts = match &plan {
        Some(plan) => {
            let mut counts = crate::rollback::Counts::since(state, plan.made_at, None).await;
            counts.instructions = crate::rollback::instructions_back(plan, state.layout.data());
            Some(counts)
        }
        None => None,
    };
    let version = match &back {
        Some(commit) => words("Rolling back to {commit}").with("commit", short(commit)),
        None => words("Rolling back to the version before"),
    };
    let doing = match &plan {
        Some(plan) => words("{doing}, with the data as it was at {time}").with("doing", version).with("time", plan.moment()),
        None => version,
    };
    let (put_back, set_aside) = match (&plan, &counts) {
        (Some(plan), Some(counts)) => (
            format!(
                "The data goes back as the update's backup holds it ({}, made at {}): what was written since is set \
                 aside first, in a backup of its own, and leaves Polybius ({} so far).{}{}",
                plan.backup.display(),
                plan.moment(),
                counts.said().english(),
                counts.instructions_after(),
                plan.gone(state.layout.data()).after()
            ),
            Some(*counts),
        ),
        _ => ("The update made no backup for a rollback: the program goes back alone, on the data as it is.".to_owned(), None),
    };
    match &set_aside {
        Some(counts) if counts.instructions > 0 => remember(
            &state.layout,
            &words(
                "{doing}: what was written since ({what} so far) is set aside first, in a backup of its own, and the \
                 workspace's instructions go back as they were before the update…",
            )
            .with("doing", doing.clone())
            .with("what", counts.said()),
        ),
        Some(counts) => remember(
            &state.layout,
            &words("{doing}: what was written since ({what} so far) is set aside first, in a backup of its own…")
                .with("doing", doing.clone())
                .with("what", counts.said()),
        ),
        None => remember(&state.layout, &words("{doing}…").with("doing", doing.clone())),
    }
    let log = state.layout.update_log();
    note(&log, &format!("\n{} at {}, asked by {}. {put_back}", doing.english(), time_now(), who.username));
    let entry = format!("Started a rollback: {}. {put_back}", lowered(&doing.english()));
    for workspace in state.install().all() {
        let said = crate::logbook::Entry::new(crate::logbook::kind::SERVER, &who.display_name, entry.clone());
        crate::logbook::write_workspace(&workspace, said).await;
    }
    crate::updates::tell_under_way(state).await;
    tell_agents(&format!(
        "{} started a rollback of Polybius at {}: {}. {put_back} Once it is back, the conversations are as they were \
         then: what you wrote or were asked since is in that backup only, your memory's changes since included.",
        who.display_name,
        time_now(),
        lowered(&doing.english())
    ))
    .await;
    tracing::info!("{} rolls back to {}", who.username, back.as_deref().unwrap_or("the version before"));
    let started_at = now();
    let rolling = words("Rolling back");
    set_phase(UpdateState::Running { commit: back.clone(), step: rolling.english(), started_at, said: Some(rolling) });
    let said = format!("{}: Polybius restarts into it once the agents are done. {put_back}", doing.english());
    let (state, who, commit) = (state.clone(), who.clone(), back);
    tokio::spawn(async move {
        let _running = running;
        let web = web(&state.layout);
        // (No backup for a rollback of this rollback: the version it puts back again migrates the data as it is.)
        let restart_for = Record {
            previous: COMMIT.map(str::to_owned),
            backup: None,
            restart: Some(Restart {
                why: Why::Rollback,
                commit: commit.clone(),
                followed: None,
                failed: None,
                by: who.id,
                starts: 0,
                asked_by: None,
                by_itself: false,
                program: None,
            }),
            last: read_record(&state.layout).last,
            placed: None,
            was: None,
            // (The version it leaves is never installed again by itself, until what is followed has another commit.)
            held: COMMIT.map(str::to_owned).or_else(|| read_record(&state.layout).held),
            set_aside: Vec::new(),
            held_at: None,
        };
        // The version before and its web client go back in place together, at the restart (the web client only if one
        // is kept: a version installed by hand may have none); what was put back goes back, should anything fail, and
        // if the restart does not happen, what ran comes back, with its record.
        let layout = &state.layout;
        let swap = |_: Option<&Path>| {
            let with_web = std::fs::symlink_metadata(beside(&web, ".old")).is_ok();
            with_record(layout, &restart_for, &beside(&exe, ".old"), || {
                exchange(&exe)?;
                if with_web && let Err(e) = exchange(&web) {
                    return Err(match exchange(&exe) {
                        Ok(()) => e,
                        Err(back) => std::io::Error::other(format!("{e}, and {} could not be put back ({back})", exe.display())),
                    });
                }
                Ok(())
            })
            .map_err(|e| format!("the earlier version could not be put back ({e})"))?;
            if with_web {
                freshen(&web);
            }
            let (exe, web) = (&exe, &web);
            Ok(move || {
                put_back_program(layout, exe, with_web.then_some(web.as_path()), &Record {
                    last: read_record(layout).last,
                    ..before
                })
            })
        };
        let data = match &plan {
            Some(plan) => Data::PutBack(plan),
            None => Data::AsItIs,
        };
        let Unrestarted { problem, halt, swapped, holding: _holding } =
            restart(&state, doing, "A rollback", data, swap).await;
        // Still here: what ran stays (back in place). If it cannot, or the data is not all as it was, Polybius stops
        // here.
        halt_if(&state.layout, halt);
        let problem = if swapped { format!("the server could not restart into it ({problem})") } else { problem };
        tracing::warn!("The rollback failed: {problem}");
        let said = format!("The rollback failed: {problem}. Polybius runs as before, on its data.");
        note(&state.layout.update_log(), &said);
        for workspace in state.install().all() {
            let entry = crate::logbook::Entry::new(crate::logbook::kind::SERVER, "Polybius", said.clone());
            crate::logbook::write_workspace(&workspace, entry).await;
        }
        set_phase(UpdateState::Failed { commit, problem: problem.clone(), log: String::new(), at: now() });
        let failed = words("The rollback failed: {problem}.").with("problem", crate::ended::perhaps_ours(&problem));
        remember(&state.layout, &failed);
    });
    Ok(said)
}

/// Called as the server starts, before it opens the workspace. First, a rollback the server stopped in the middle of is
/// finished or undone, as the program in place needs (see `recover_data`); if the data cannot be made whole, the server
/// does not start (the answer says why). Then it counts the starts of a version an update just installed. When that
/// version started once already without serving (it failed, and systemd started it again), the version before is put
/// back, with the data as the update's backup holds it (the version that did not start may have migrated it; nothing
/// was written since, as it never served), and the server restarts into it. The data goes back first: if it cannot (the
/// update made no backup, or the backup's disk is not there, say), the version before is not put back, as it may not
/// read the data the version just installed migrated, and that is said in the update's log and record (see `stay`).
/// A version just installed whose data cannot be made whole, a rollback's journal from before its update standing in
/// the way, never opened it: the version before, which served on it, comes back on the data as it is (see `refused`).
pub fn recover(layout: &Layout) -> Result<(), String> {
    recover_with(layout, layout.program().as_deref(), COMMIT, || replace_process(layout))
}

/// A rollback stopped in the middle, in the data folder, finished or undone as the program in place needs (see
/// `rollback::recover`; `by` says who asks), what was done said in the update's log; else why the data could not be
/// made whole (then nothing may open it). Before anything opens the data: the server as it starts, a command on the
/// command line (its own program judged: see `rollback::By`), the programs beside it put right first, as a start
/// does (see `recover_data_at`).
pub fn recover_data(layout: &Layout, by: crate::rollback::By) -> Result<Option<String>, String> {
    recover_data_at(layout, layout.program().as_deref(), by)
}

/// A rollback stopped in the middle left as it stands, by a person's decision (`polybius recover --as-is`: see
/// `rollback::keep_as_is`), said in the update's log; else why nothing was done.
pub fn keep_as_is(layout: &Layout) -> Result<String, String> {
    let said = crate::rollback::keep_as_is(layout.data())?;
    note(&layout.update_log(), &said);
    Ok(said)
}

/// `recover_data`, the program in place being `exe`: the programs beside it put right first (see `not_beside_itself`,
/// `held_back`), as a rollback stopped in the middle is judged by the one in place and the one beside it; and what a
/// stop cut short as it went goes (see `gone`).
fn recover_data_at(layout: &Layout, exe: Option<&Path>, by: crate::rollback::By) -> Result<Option<String>, String> {
    if let Some(exe) = exe {
        gone(exe);
        gone(&web(layout));
        not_beside_itself(layout, exe);
        held_back(layout, exe);
    }
    recover_data_with(layout, exe, by)
}

/// The program before, held aside by an update's swap that stopped before the program in place went beside it, or by
/// one whose undo stopped before it put it back (see `hold_aside`), goes back beside it (`.old`) when none is there:
/// the one held where the record names (see `Record::held_at`). One another update held (one that failed at start, say,
/// which goes with a version the record no longer names) stays where it is, and that is said.
fn held_back(layout: &Layout, exe: &Path) {
    let old = beside(exe, ".old");
    if std::fs::symlink_metadata(&old).is_ok() {
        return;
    }
    // (The record as the start keeps it, which `web_held_back` reads: see `record_follows`.)
    let moment = following(read_record(layout), crate::rollback::Identity::of(exe)).0.held_at;
    let holds: Vec<PathBuf> = holds_beside(exe).into_iter().filter(|place| place.is_file()).collect();
    let Some(hold) = holds.iter().find(|place| Some(moment_of(place)) == moment) else {
        if !holds.is_empty() {
            note(
                &layout.update_log(),
                &format!(
                    "No program is beside the one in place, and the one an earlier update held aside ({}) goes with a \
                     version the update's record does not name: it stays where it is.",
                    holds[0].display()
                ),
            );
        }
        return;
    };
    match renamed(hold, &old) {
        Ok(()) => {
            sync_folder(exe);
            note(&layout.update_log(), "Polybius stopped as an update held the program before aside: it goes back beside the one in place.");
        }
        Err(e) => tracing::error!("{} (the program before, held aside) could not be put back beside the one in place: {e}", hold.display()),
    }
}

/// The web client before, held aside by an update's swap that stopped before the one in place went beside it, or by
/// one whose undo stopped before it put it back (see `hold_aside`), goes back beside the one in place (`.old`) once the
/// start put that one right (see `web_follows`): the one held with the program before, where the record names (see
/// `Record::held_at`), unless its stamp says it goes with another program than the one before (`previous`, if
/// known), or with the one in place (`commit`). It goes there when none is there, and also when the one there is
/// stamped so (an undo that stopped as it exchanged the web clients, say, left there the one of the version that did
/// not serve), which is set aside first (see `displaced`).
fn web_held_back(layout: &Layout, commit: Option<&str>, previous: Option<&str>) {
    let web = web(layout);
    let old = beside(&web, ".old");
    if !web.is_dir() {
        return;
    }
    let previous = previous.filter(|previous| Some(*previous) != commit);
    let not_before = |place: &Path| {
        stamped(place).is_some_and(|stamp| Some(stamp.as_str()) == commit || previous.is_some_and(|previous| previous != stamp))
    };
    let there = std::fs::symlink_metadata(&old).is_ok();
    if there && !not_before(&old) {
        return;
    }
    let moment = read_record(layout).held_at;
    let ours = |place: &PathBuf| place.is_dir() && Some(moment_of(place)) == moment && !not_before(place);
    let Some(hold) = holds_beside(&web).into_iter().find(ours) else { return };
    let aside = displaced_place(&web);
    let back = if there { renamed(&old, &aside).inspect(|()| sync_folder(&web)) } else { Ok(()) };
    match back.and_then(|()| renamed(&hold, &old)) {
        Ok(()) => {
            sync_folder(&web);
            let said = if there {
                format!(
                    "Polybius stopped as an update held the web client before aside: it goes back beside the one in \
                     place, and the one there, which goes with another version, is set aside at {}.",
                    aside.display()
                )
            } else {
                "Polybius stopped as an update held the web client before aside: it goes back beside the one in place."
                    .to_owned()
            };
            note(&layout.update_log(), &said);
        }
        Err(e) => tracing::error!("{} (the web client before, held aside) could not be put back: {e}", hold.display()),
    }
}

/// `recover_data_at`, the programs beside `exe` taken as they are.
fn recover_data_with(layout: &Layout, exe: Option<&Path>, by: crate::rollback::By) -> Result<Option<String>, String> {
    match crate::rollback::recover(layout.data(), exe, by) {
        Ok(said) => {
            if let Some(said) = &said {
                tracing::warn!("{said}");
                note(&layout.update_log(), said);
            }
            Ok(said)
        }
        Err(problem) => {
            note(&layout.update_log(), &problem);
            Err(problem)
        }
    }
}

/// What the record says once a start put the version before back, a version just installed (`restart`, in `record`)
/// having failed to start.
fn recovered(record: &Record, restart: &Restart) -> Record {
    Record {
        previous: restart.commit.clone(),
        backup: None,
        restart: Some(Restart {
            why: Why::Recovery,
            commit: record.previous.clone(),
            followed: restart.followed.clone(),
            failed: restart.commit.clone(),
            by: restart.by,
            starts: 0,
            asked_by: None,
            by_itself: false,
            program: None,
        }),
        last: record.last.clone(),
        placed: None,
        was: None,
        held: restart.commit.clone().or_else(|| record.held.clone()),
        // (What the update set aside stays, as after any update that did not go through: see `displaced`; and what it
        // held, which no start puts back beside a version it does not go with: see `Record::held_at`.)
        set_aside: Vec::new(),
        held_at: None,
    }
}

/// The commit the web client in the folder `web` was built from (its stamp), if it says.
fn stamped(web: &Path) -> Option<String> {
    std::fs::read_to_string(web.join(STAMP)).ok().map(|text| text.trim().to_owned())
}

/// The web client in place follows the program in place, built from `commit`, as a start finds them after a stop in
/// the middle of a swap, each web client known by its stamp. The one that goes with the program comes in place from
/// beside it, what was in place going where it was: from `.new` (an update's swap stopped once the program was in
/// place, before the web client that comes with it was: see `Staged::swap_in`), `.old` (an exchange, a rollback or a
/// start putting the version before back, stopped between the program's and the web client's), or where an exchange by
/// renames set it aside (`.rollback`, `.new.rollback`, on a disk that cannot exchange two folders at once: see
/// `exchange_by_renames`). Then the one before, built from the commit of the program beside the one in place
/// (`previous`), goes beside it as `.old`, from wherever such a stop left it, what was there set aside
/// (`.displaced-<moment>`, which only an update that goes through removes: see `displaced`): a start never removes a
/// web client. Any other stays where it is (a newer build staged and left there, say: the next update's staging replaces
/// it). What was in place, when the one that goes with the program comes from elsewhere than `.old`, has no place to
/// stay where that one was: it goes beside the one in place, or aside if one is there (see `keep_web_client`); so does
/// every web client without a stamp where none has a place to stay (see `homeless`). One stamped for another version
/// in place (the program knowing its commit), or for the one before, none bearing the program's stamp: a stop between
/// the exchange of the programs and of their web clients left it, and one without a stamp, by elimination, takes its
/// place, the program's own installed by hand. When no web client is
/// in place and none bears the stamp of the program in place (one installed by hand, or a program that does not know
/// its commit, a local build), the one left goes in place, by elimination (see `by_elimination`). A web client in
/// place without a stamp is stamped for the program in place, if it knows its commit and the one in place can be no
/// other: none beside it bears that stamp (the build itself, which could not come in place), nor does any bear none
/// (but a staging cut short, at `.new.part`): so the next swap stopped in the middle can tell it. Otherwise it stays
/// unstamped, and what swaps set aside stays with it (see `tidy_aside`).
fn web_follows(layout: &Layout, commit: Option<&str>, previous: Option<&str>) {
    let web = web(layout);
    let old = beside(&web, ".old");
    let log = layout.update_log();
    let found = |stamp: &str, but: &Path| {
        beside_web(&web).into_iter().find(|place| place != but && stamped(place).as_deref() == Some(stamp))
    };
    let missing = std::fs::symlink_metadata(&web).is_err();
    let from = match commit {
        Some(commit) if stamped(&web).as_deref() != Some(commit) => found(commit, &web),
        _ => None,
    };
    // (A web client in place stamped for another version, the program knowing its commit, or for the one before: a
    // stop between the exchange of the programs and of their web clients left it, the program's own installed by hand.)
    let another = stamped(&web).is_some_and(|stamp| match commit {
        Some(commit) => stamp != commit,
        None => Some(stamp.as_str()) == previous,
    });
    // (None stamped for the program in place, and none in place, or one of another: the one no update set beside it,
    // by elimination; in place of another's, only one without a stamp.)
    let from = from.or_else(|| {
        (missing || another)
            .then(|| by_elimination(&web, commit, previous))
            .flatten()
            .filter(|place| missing || stamped(place).is_none())
    });
    if let Some(from) = from {
        let put = if missing { renamed(&from, &web) } else { exchange_paths(&from, &web) };
        match put {
            Ok(()) => {
                sync_folder(&web);
                freshen(&web);
                note(&log, "The web client that goes with the version in place is put in place: a swap stopped before it was.");
                // (What was in place, now where that one was: no place to stay but beside it.)
                if !missing
                    && from != old
                    && let Err(e) = keep_web_client(&web, &from)
                {
                    tracing::error!("The web client that was in place, now at {}, could not be kept beside it: {e}", from.display());
                }
            }
            Err(e) => tracing::error!("The web client that goes with the version in place could not be put in place: {e}"),
        }
    }
    // (Never the web client of a development checkout, served from its sources' build when no other is there; nor
    // while it is not the only one it can be: another beside it bears the stamp, the real build, which could not come
    // in place; or another beside it bears none, which may be the one that goes with the program as well, and which
    // the stamp would leave to a tidying, the one in place passing for it. A staging cut short (`.new.part`: see
    // `stage`) is no web client.)
    let given = std::env::var("POLYBIUS_WEB").is_ok_and(|given| !given.trim().is_empty());
    let staging = beside(&web, ".new.part");
    let alone = || beside_web(&web).iter().all(|place| *place == staging || stamped(place).is_some());
    if let Some(commit) = commit
        && (given || layout.home().join("web").is_dir())
        && web.is_dir()
        && stamped(&web).is_none()
        && found(commit, &web).is_none()
        && alone()
        && let Err(e) = stamp(&web, commit)
    {
        tracing::warn!("The web client in place could not be stamped with the version it goes with: {e}");
    }
    // Web clients without a stamp where they have no place to stay (see `homeless`: one a swap or an exchange stopped
    // in the middle left there, the one before, say, which no stamp tells) are kept beside the one in place, or aside;
    // not while none is in place (one may be the one that goes there, by elimination at a later start).
    if web.is_dir() {
        for place in homeless(&web) {
            if let Err(e) = keep_web_client(&web, &place) {
                tracing::error!("The web client at {} could not be kept beside the one in place: {e}", place.display());
            }
        }
    }
    // Then the one before beside it, never removing anything: what was there is set aside. Not while none is in place
    // (the one beside may be all there is), nor when the one beside is the one in place's.
    let Some(previous) = previous.filter(|previous| Some(*previous) != commit) else { return };
    let beside_it = stamped(&old);
    if !web.is_dir() || beside_it.as_deref() == Some(previous) || (beside_it.is_some() && beside_it.as_deref() == commit) {
        return;
    }
    let Some(from) = found(previous, &old) else { return };
    // (Under a name no start tidies: see `displaced`.)
    let aside = displaced_place(&web);
    let set_aside = || if std::fs::symlink_metadata(&old).is_ok() { renamed(&old, &aside) } else { Ok(()) };
    match set_aside().and_then(|()| renamed(&from, &old)) {
        Ok(()) => {
            sync_folder(&web);
            note(&log, "The web client before is kept beside the one in place: a swap stopped before it was.");
        }
        Err(e) => tracing::error!("The web client before could not be kept beside the one in place: {e}"),
    }
}

/// Where a swap stopped in the middle left the web client that goes with the program in place, when none bears its
/// stamp (`commit`: a web client installed by hand, never by an update, or a program that does not know its commit), by
/// elimination: beside its place `web`, never a staging cut short (`.new.part`), nor a build an update staged (`.new`
/// with a stamp), nor what an exchange by renames of its swap set aside (`.new.rollback`, also with `-<moment>`), nor
/// the one before (stamped `previous`), nor, the program knowing its commit, one stamped for another; `.old` first
/// (where a rollback's exchange stopped half way left it), then `.new` (a web client a swap left there, whole: see
/// `stage`) and what an exchange set aside, then what updates' swaps held aside, the last held first (see `holds_beside`), and
/// last, only while no web client is in place, what was set aside (see `displaced`: it was not in place then). One in
/// place, of another version, never gives way to one set aside so (one installed by hand long before, say).
fn by_elimination(web: &Path, commit: Option<&str>, previous: Option<&str>) -> Option<PathBuf> {
    let missing = std::fs::symlink_metadata(web).is_err();
    let (staged, staging) = (beside(web, ".new"), beside(web, ".new.part"));
    let builds = set_aside(web, &[".new.rollback"]);
    let (held, displaced) = (holds_beside(web), displaced(web));
    let mut left: Vec<PathBuf> = beside_web(web)
        .into_iter()
        .filter(|place| {
            let stamp = stamped(place);
            *place != staging
                && !builds.contains(place)
                && !(*place == staged && stamp.is_some())
                && (missing || !displaced.contains(place))
                && (stamp.is_none() || (commit.is_none() && stamp.as_deref() != previous))
        })
        .collect();
    // (A stable sort: `.old` first, then the order `beside_web` gives, then what was held, the last first, what was set
    // aside last.)
    let old = beside(web, ".old");
    left.sort_by_key(|place| (displaced.contains(place), held.iter().position(|one| one == place), *place != old));
    left.into_iter().next()
}

/// Stamps the web client in the folder `web` with the commit it was built from, written to the disk.
fn stamp(web: &Path, commit: &str) -> std::io::Result<()> {
    let mut file = std::fs::File::create(web.join(STAMP))?;
    file.write_all(format!("{commit}\n").as_bytes())?;
    file.sync_all()?;
    crate::rollback::sync_dir(web)
}

/// What exchanges by renames and swaps stopped in the middle set aside beside the program (`exe`) and its web client
/// (`.rollback`, `.new.rollback`, each also with `-<moment>`, the moment in digits), removed once a start finds no more
/// need of them: the programs in place and beside it there, nothing left aside by an exchange of programs, the web
/// client in place stamped for the program in place (`commit`), a web client beside it, stamped for the one before
/// (`previous`), and no rollback stopped in the middle. When the one before is not known, what was set aside beside
/// the web client stays (it may be the one before's), and a web client without a stamp always does (a start keeps it
/// beside the one in place or aside: see `homeless`). Anything else stays, and what was set aside (see `displaced`)
/// too.
fn tidy_aside(layout: &Layout, exe: &Path, commit: Option<&str>, previous: Option<&str>) {
    let Some(commit) = commit else { return };
    let old = beside(exe, ".old");
    if crate::rollback::journaled(layout.data())
        || !exe.is_file()
        || !old.is_file()
        || std::fs::symlink_metadata(beside(exe, ".swap")).is_ok()
    {
        return;
    }
    let web = web(layout);
    let web_old = beside(&web, ".old");
    let previous = previous.filter(|previous| *previous != commit);
    if stamped(&web).as_deref() != Some(commit)
        || !web_old.is_dir()
        || previous.is_some_and(|previous| stamped(&web_old).as_deref() != Some(previous))
    {
        return;
    }
    let aside = |of: &Path| set_aside(of, &[".rollback", ".new.rollback"]);
    // (The one before not known, the web client beside the one in place cannot be told for its: what was set aside
    // there may be it.)
    // Nor one without a stamp, which no stamp tells for none of theirs (a start keeps those: see `homeless`).
    let web_aside = if previous.is_some() { aside(&web) } else { Vec::new() };
    let web_aside = web_aside.into_iter().filter(|place| !place.is_dir() || stamped(place).is_some());
    let mut gone = 0;
    for place in aside(exe).into_iter().chain(web_aside) {
        match remove(&place) {
            Ok(()) => gone += 1,
            Err(e) => tracing::warn!("{} (set aside by a swap stopped in the middle) could not be removed: {e}", place.display()),
        }
    }
    if gone > 0 {
        sync_folder(exe);
        sync_folder(&web);
        note(&layout.update_log(), "What swaps stopped in the middle set aside beside the program and its web client, needed no more, goes.");
    }
}

/// The folders beside the web client's folder `web` named after it (`.new`, `.old`, `.rollback`, `.new.rollback`…),
/// where a swap or an exchange stopped in the middle may have left one: `.new` first, then `.old`, then the others;
/// never what goes (see `GOING`).
fn beside_web(web: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (web.parent(), web.file_name()) else { return Vec::new() };
    let prefix = format!("{}.", name.to_string_lossy());
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let found = entry.file_name().to_string_lossy().into_owned();
            found.starts_with(&prefix) && !found.ends_with(GOING) && entry.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|entry| entry.path())
        .collect();
    let (new, old) = (beside(web, ".new"), beside(web, ".old"));
    found.sort_by_key(|place| (*place != new, *place != old, place.clone()));
    found
}

/// The programs beside the one in place (`exe`) as a start finds them after a stop in the middle of a swap or an
/// exchange, put right before anything looks at them. A program beside it (`.old`) that is the very program in place
/// (the very file, or a copy of it with its time: see `keep_beside`): an update's swap stopped after it kept the program
/// in place beside it, before it put the new one in its place (see `swap_in`). It is no version before, and goes: a
/// rollback to it would put the update's backup back under the same version. So do copies a stop cut short, of it
/// (`.old.part`) or of the program in place kept aside by an exchange (`.swap.part`: see `exchange_files`). Then what
/// an exchange of programs left at `.swap` (see `exchange_files`): the program in place itself (it stopped before the
/// one beside came in place) goes; else the one that was in place, which goes beside it as `.old` if none is there (it
/// stopped before it went there).
fn not_beside_itself(layout: &Layout, exe: &Path) {
    let log = layout.update_log();
    let old = beside(exe, ".old");
    for part in [beside(&old, ".part"), beside(&beside(exe, ".swap"), ".part")] {
        if std::fs::symlink_metadata(&part).is_ok() {
            match remove(&part) {
                Ok(()) => note(&log, "Polybius stopped as it copied the program in place beside it: the copy, cut short, goes."),
                Err(e) => tracing::error!("{} (a copy cut short) could not be removed: {e}", part.display()),
            }
        }
    }
    if same_program(exe, &old) {
        match std::fs::remove_file(&old) {
            Ok(()) => note(
                &log,
                "Polybius stopped as an update kept the program in place beside it, before it put the new one in its \
                 place: what was kept beside it, the very program in place, goes.",
            ),
            Err(e) => tracing::error!("{} (the program in place itself) could not be removed: {e}", old.display()),
        }
    }
    let swap = beside(exe, ".swap");
    if std::fs::symlink_metadata(&swap).is_err() {
        // (Where a version before this one exchanged the programs by renames: the one that was in place, set aside.)
        let aside = beside(exe, ".rollback");
        if std::fs::symlink_metadata(&old).is_err() && aside.is_file() && renamed(&aside, &old).is_ok() {
            sync_folder(exe);
            note(&log, "Polybius stopped as it exchanged the program in place with the one beside it: the one that was in place goes beside it.");
        }
        return;
    }
    if same_program(exe, &swap) {
        match std::fs::remove_file(&swap) {
            Ok(()) => note(
                &log,
                "Polybius stopped as it exchanged the program in place with the one beside it, before that one came in \
                 place: what it kept aside, the very program in place, goes.",
            ),
            Err(e) => tracing::error!("{} (the program in place itself) could not be removed: {e}", swap.display()),
        }
    } else if std::fs::symlink_metadata(&old).is_err() {
        match renamed(&swap, &old) {
            Ok(()) => {
                sync_folder(exe);
                note(
                    &log,
                    "Polybius stopped as it exchanged the program in place with the one beside it, before the one that \
                     was in place went beside it: it goes there now.",
                );
            }
            Err(e) => tracing::error!("{} could not be put beside the program in place: {e}", swap.display()),
        }
    } else {
        tracing::error!(
            "{} is neither the program in place nor missing beside it: it stays, for a person to look at",
            swap.display()
        );
    }
}

/// `recover`, the program in place being `exe`, built from `commit`, replacing the process with `exec`.
fn recover_with(
    layout: &Layout,
    exe: Option<&Path>,
    commit: Option<&str>,
    exec: impl FnOnce() -> std::io::Error,
) -> Result<(), String> {
    // (The record first, as the program in place needs it: what was held is put back by what it names.)
    let in_place = exe.and_then(|exe| record_follows(layout, exe));
    let data = recover_data_at(layout, exe, crate::rollback::By::Start);
    let previous = read_record(layout).previous;
    web_follows(layout, commit, previous.as_deref());
    web_held_back(layout, commit, previous.as_deref());
    if let Some(exe) = exe {
        held_gone(layout, exe);
    }
    if let Some(exe) = exe
        && data.is_ok()
    {
        tidy_aside(layout, exe, commit, previous.as_deref());
    }
    let Some(exe) = exe else { return data.map(drop) };
    // (Data that cannot be made whole never keeps a version just installed from its rollback by itself.)
    if let Err(problem) = data {
        return refused(layout, exe, in_place, commit, problem, exec);
    }
    let mut record = read_record(layout);
    let Some(counted) = record.restart.as_mut() else { return Ok(()) };
    counted.starts += 1;
    let Some(restart) = record.restart.clone() else { return Ok(()) };
    let (old, web) = (beside(exe, ".old"), web(layout));
    match restart.program {
        // The version before is in place, the one the update installed beside it, the update's record still there:
        // put back by hand, or by a start of an earlier version, which wrote its record after the exchange and stopped
        // in between (the data it put back finished just now, with that version in place). What is left is done.
        Some(installed)
            if restart.why == Why::Update
                && in_place != Some(installed)
                && crate::rollback::Identity::of(&old) == Some(installed) =>
        {
            // (Its web client too, if the start stopped before it put it back and `web_follows` could not tell: the
            // web client in place is the failed version's.)
            if restart.commit.as_deref() == Some(served_in(&web).as_str())
                && std::fs::symlink_metadata(beside(&web, ".old")).is_ok()
            {
                match exchange(&web) {
                    Ok(()) => freshen(&web),
                    Err(e) => tracing::error!("The web client before could not be put back: {e}"),
                }
            }
            tracing::warn!("The version just installed did not start, and the one before is back.");
            let _ = write_record(layout, &recovered(&record, &restart));
            return Ok(());
        }
        // Another program than the one the update installed (put in place by hand, say): not one to roll back.
        Some(installed) if in_place != Some(installed) => {
            let _ = write_record(layout, &record);
            return Ok(());
        }
        // A record from before records named the program (see `refused`): the one installed is the one built from its
        // commit, which only a program that knows its own can tell.
        None if commit.is_none() || restart.commit.as_deref() != commit => {
            let _ = write_record(layout, &record);
            return Ok(());
        }
        _ => {}
    }
    let failed = restart.why == Why::Update && restart.starts > 1 && old.is_file();
    if !failed {
        let _ = write_record(layout, &record);
        return Ok(());
    }
    tracing::error!("The version just installed did not start: putting the one before back.");
    // The data first, for the version before: swapped in while this version is in place (see `rollback::recover`).
    let Some(backup) = record.backup.clone() else {
        stay(
            layout,
            &record,
            "the update that installed it made no backup of the data for a rollback, so the data it may have migrated \
             cannot be put back as the version before reads it",
        );
        return Ok(());
    };
    let plan = crate::rollback::Plan::of(&backup, PathBuf::new(), 0)
        .map(|plan| plan.between(in_place, crate::rollback::Identity::of(&old)))
        .map_err(|problem| crate::rollback::Failed { problem, half: false });
    let done = match plan.and_then(|plan| crate::rollback::put_back(layout.data(), &plan, &crate::backups::stamp(now()), None))
    {
        Ok(done) => done,
        Err(failed) if failed.half => {
            let said = words(
                "The version just installed did not start, and its data could not be put back for the version before, \
                 nor all as it was: {problem}. Polybius does not start; its next start puts the rest back before it \
                 opens anything, or says why it cannot.",
            )
            .with("problem", failed.problem.as_str());
            tell(layout, &record, &said);
            return Err(failed.problem);
        }
        Err(failed) => {
            stay(layout, &record, &format!("its data could not be put back as the update's backup holds it ({})", failed.problem));
            return Ok(());
        }
    };
    // What this start did with the data is undone if the version before does not come back, and Polybius stays on
    // this version; if the data is not all as it was, or this version is not the one in place after all, it does not
    // start.
    let undo = |problem: &str| -> Result<(), String> {
        if !done.began_from(Some(exe)) {
            let said = format!(
                "{problem}, and the version just installed is not in place, so its data was not put back as it was: the \
                 next start runs the version in place, the data made to follow it first"
            );
            note(&layout.update_log(), &said);
            return Err(said);
        }
        let again =
            done.undo().map_err(|left| format!("{problem}, and the data could not all be put back as it was: {left}"))?;
        if let Some(said) = crate::rollback::made_again_said(&done.aside, &again) {
            note(&layout.update_log(), &said);
        }
        stay(layout, &record, problem);
        Ok(())
    };
    // The version before in place, with its web client, its record written first (see `with_record`).
    let with_web = std::fs::symlink_metadata(beside(&web, ".old")).is_ok();
    let placed = with_record(layout, &recovered(&record, &restart), &old, || {
        exchange(exe)?;
        if with_web {
            match exchange(&web) {
                Ok(()) => freshen(&web),
                Err(e) => tracing::error!("The web client before could not be put back: {e}"),
            }
        }
        Ok(())
    });
    if let Err(e) = placed {
        return undo(&format!("it could not be put in place ({e})"));
    }
    tracing::warn!(
        "The data is back as the update's backup holds it ({}); what the version that did not start left of it is in {}.",
        backup.display(),
        done.aside.display()
    );
    // Written to the disk before the process becomes the version before: the program and its record; then the data's
    // journal goes. If they cannot be, it stays: the next start, the version before in place, finishes it.
    match written_to_disk(layout, Some(exe)) {
        Ok(()) => done.settle(),
        Err(e) => tracing::warn!("Before the restart: {e}"),
    }
    let error = exec();
    tracing::error!("Could not restart into the version before: {error}");
    // Still here: the data's journal first, then this version back in place with its record, written to the disk, then
    // the data as it was. A stop anywhere in between leaves the next start the journal and the program it needs. If
    // the journal cannot be written again, or this version cannot be put back, the data stays for the version before,
    // in place: it does not start, and the next start runs that version (the rollback finished first, if need be).
    let problem = |why: &str| {
        let problem = format!("the version just installed did not start, nor could the version before ({error}), and {why}");
        note(&layout.update_log(), &problem);
        problem
    };
    if let Err(why) = done.journal_again() {
        return Err(problem(&format!(
            "{why}: the version before stays in place, on the data put back for it, and the next start runs it"
        )));
    }
    if let Err(why) = put_back_program(layout, exe, with_web.then_some(web.as_path()), &record) {
        return Err(problem(&format!(
            "the version just installed could not be put back in place ({why}): the next start runs the version \
             before, its data put back first"
        )));
    }
    undo(&format!("the server could not restart into it ({error})"))
}

/// A start whose data could not be made whole (`problem`, a rollback's journal standing in the way: see
/// `rollback::recover`), the program in place being `exe` (`in_place`), built from `commit`. When that program is a
/// version an update just installed (the program its record names; or, a record written by a version that named none,
/// the commit it names, this program's), and the journal is older than that update (it names neither this program nor
/// any written since it was put in place), the version before served on the data as it is, which this version never
/// opened: that version comes back, with its web client, on the data as it is, and the server restarts into it (with
/// `exec`), as a version just installed that does not start is rolled back by itself. Otherwise, or if it cannot come
/// back, the start is refused.
fn refused(
    layout: &Layout,
    exe: &Path,
    in_place: Option<crate::rollback::Identity>,
    commit: Option<&str>,
    problem: String,
    exec: impl FnOnce() -> std::io::Error,
) -> Result<(), String> {
    let record = read_record(layout);
    let old = beside(exe, ".old");
    let Some(restart) = record.restart.clone() else { return Err(problem) };
    let installed = match restart.program {
        Some(program) => in_place == Some(program),
        None => commit.is_some() && restart.commit.as_deref() == commit,
    };
    let just_installed = restart.why == Why::Update && in_place.is_some() && installed && old.is_file();
    if !just_installed || crate::rollback::journal_names(layout.data(), in_place) != Some(false) {
        return Err(problem);
    }
    let log = layout.update_log();
    note(
        &log,
        &format!(
            "The version just installed cannot open the data ({problem}), which it never opened: the version before, \
             which served on it as it is, comes back."
        ),
    );
    let web = web(layout);
    let with_web = std::fs::symlink_metadata(beside(&web, ".old")).is_ok();
    let placed = with_record(layout, &recovered(&record, &restart), &old, || {
        exchange(exe)?;
        if with_web {
            match exchange(&web) {
                Ok(()) => freshen(&web),
                Err(e) => tracing::error!("The web client before could not be put back: {e}"),
            }
        }
        Ok(())
    });
    if let Err(e) = placed {
        let said = format!("{problem}; and the version before could not be put back in place ({e})");
        note(&log, &said);
        return Err(said);
    }
    if let Err(e) = written_to_disk(layout, Some(exe)) {
        tracing::warn!("Before the restart: {e}");
    }
    let error = exec();
    tracing::error!("Could not restart into the version before: {error}");
    // Still here: this version back in place, with its record (it refuses the data all the same).
    let said = match put_back_program(layout, exe, with_web.then_some(web.as_path()), &record) {
        Ok(()) => format!("{problem}; and the server could not restart into the version before ({error})"),
        Err(why) => format!(
            "{problem}; and the server could not restart into the version before ({error}), nor could the version \
             just installed be put back in place ({why}): the next start runs the version before"
        ),
    };
    note(&log, &said);
    Err(said)
}

/// A version just installed did not start, and the version before was not put back (`why`): Polybius stays on the
/// version just installed (the one that can read the data), its record kept as it was (with this start counted, so
/// the next start tries again), what happened said in the update's log, for the Updates section and in what
/// `polybius update status` says.
fn stay(layout: &Layout, record: &Record, why: &str) {
    let failed = record.restart.as_ref().and_then(|r| r.commit.clone());
    let said = words(
        "The version just installed did not start, and the version before was not put back: {why}. Polybius stays on \
         the version just installed, the one that can read the data.",
    )
    .with("why", why);
    tell(layout, record, &said);
    set_phase(UpdateState::Failed { commit: failed, problem: said.english(), log: tail(&layout.update_log()), at: now() });
}

/// Says what a start did with a version just installed that did not start (`said`): in the update's log, and in its
/// record (as it was, with this start counted), for the Updates section.
fn tell(layout: &Layout, record: &Record, said: &Words) {
    tracing::error!("{said}");
    note(&layout.update_log(), &said.english());
    let kept = Record { last: Some(UpdateNotice { text: said.english(), at: now(), words: Some(said.clone()) }), ..record.clone() };
    if let Err(e) = write_record(layout, &kept) {
        tracing::warn!("Could not keep what was said about the update: {e}");
    }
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
    if restart.by_itself {
        return format!("{what} by {BY_ITSELF}");
    }
    match user(restart.by).await {
        Some(who) => format!("{what} by {}", by_whom(&who, asker.as_ref())),
        None => what,
    }
}

/// Tidies the folders rollbacks left beside the data (see `rollback::tidy`), each said in the update's log and every
/// workspace's log.
async fn tidy_rollbacks(state: &AppState) {
    let data = state.layout.data().to_owned();
    let tidied = tokio::task::spawn_blocking(move || crate::rollback::tidy(&data)).await.unwrap_or_default();
    let log = state.layout.update_log();
    for done in tidied {
        let said = done.said();
        note(&log, &said);
        for workspace in state.install().all() {
            let entry = crate::logbook::Entry::new(crate::logbook::kind::SERVER, "Polybius", said.clone());
            crate::logbook::write_workspace(&workspace, entry).await;
        }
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

/// Called once the server serves: tidies what a rollback left beside the data, says what the restart brought, if an
/// update or a rollback asked for it, for the Updates section, and wakes the agents.
pub fn started(state: &AppState) {
    // A rollback that serves has succeeded: what it set beside the data and a backup holds goes (see `rollback`). At
    // every start, not only a rollback's: one that brought back a version without this leaves its folder to the next
    // version that has it (and with nothing there, it only lists the data folder).
    let tidying = state.clone();
    tokio::spawn(async move { tidy_rollbacks(&tidying).await });
    let mut record = read_record(&state.layout);
    let Some(restart) = record.restart.take() else {
        // (Restarted on the server, not by an update: the agents carry on what the restart cut short all the same.)
        crate::wakeups::serving("restarted on the server".to_owned());
        return;
    };
    let set_aside = std::mem::take(&mut record.set_aside);
    record.held_at = None;
    if let Err(e) = write_record(&state.layout, &record) {
        tracing::warn!("Could not note that the restart is done: {e}");
    }
    // An update whose version serves went through: what it set aside goes (see `Staged::set_aside`).
    if restart.why == Why::Update {
        let_go(&set_aside);
    }
    let body = outcome(&restart);
    tracing::info!("{body}");
    if restart.why == Why::Update {
        // (What the update's build left behind is cleaned at the next quiet moment.)
        crate::builds::due_now();
        // (And what a release's download left, if anything.)
        crate::releases::clear(&state.layout);
    }
    let state = state.clone();
    let kept = record.backup.clone().filter(|_| restart.why == Why::Update);
    tokio::spawn(async move {
        // The backups earlier updates kept for their rollbacks go into the rotation: only this one's can be put back.
        if let Some(kept) = kept {
            for folder in update_backup_folders(&state).await {
                crate::backups::let_go_of_updates(&folder, &kept);
            }
        }
        // (For whom the agent updated, by their name now.)
        let asker = match restart.asked_by {
            Some(id) => crate::auth::user_by_id(&state.db, id).await.ok().flatten(),
            None => None,
        };
        // What the restart was and who did it, told to each agent carried on after it (see `wakeups::after_restart`).
        let who = crate::auth::user_by_id(&state.db, restart.by).await.ok().flatten();
        let what = body.english();
        let what = match &who {
            _ if restart.by_itself => format!("{} by {BY_ITSELF}", lowered(&what)),
            Some(who) => format!("{} by {}", lowered(&what), by_whom(who, asker.as_ref())),
            None => lowered(&what),
        };
        crate::wakeups::serving(what);
        remember(&state.layout, &asked_by(body, asker.as_ref()));
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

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

    #[test]
    fn what_the_previews_left_is_removed_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("polybius-previews-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (previews, logs) = (root.join("previews"), root.join("logs"));
        for folder in ["a", "b"] {
            std::fs::create_dir_all(previews.join(folder)).unwrap();
            std::fs::write(previews.join(folder).join("index.html"), "<html>").unwrap();
        }
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("preview.log"), "built").unwrap();
        std::fs::write(logs.join("update.log"), "kept").unwrap();
        let ours = root.join("build-previews");
        std::fs::create_dir_all(ours.join(".git")).unwrap();
        std::fs::create_dir_all(ours.join("target/release")).unwrap();
        std::fs::write(ours.join(".git").join(MARK), "").unwrap();
        tidy_previews_in(&previews, &logs.join("preview.log"), Some(&ours));
        assert!(!previews.exists() && !logs.join("preview.log").exists() && !ours.exists());
        assert!(logs.join("update.log").is_file());

        // A folder Polybius did not make, and what is not a built client, stay.
        std::fs::create_dir_all(previews.join("notes")).unwrap();
        std::fs::write(previews.join("notes").join("plan.md"), "mine").unwrap();
        let theirs = root.join("theirs-previews");
        std::fs::create_dir_all(theirs.join("target")).unwrap();
        tidy_previews_in(&previews, &logs.join("preview.log"), Some(&theirs));
        assert!(previews.join("notes/plan.md").is_file() && theirs.join("target").is_dir());
        let _ = std::fs::remove_dir_all(&root);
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
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('bo', 'Bo', 'member', 0, 0), ('cy', 'Cy', 'member', 0, 0),
                        ('claude', 'Claude', 'agent', 1, 0);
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
        assert_eq!(running(&Layout::within("data")), "dev");
        assert_eq!(short(id), "0123456");
        assert_eq!(named(Some("v1"), id), "v1 · 0123456");
        assert_eq!(named(None, id), "0123456");
        assert_eq!(named(Some(""), id), "0123456");
        // A release: named by its tag and commit, or its tag alone.
        assert_eq!(named(Some("v1-alameda.2"), id), "v1-alameda.2 · 0123456");
        assert_eq!(named(Some("v1-alameda.2"), "v1-alameda.2"), "v1-alameda.2");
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
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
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
        // What it copies cannot be written to the disk: staging fails (the update with it), the stamp never written.
        crate::rollback::tests::fail(exe.parent().unwrap(), "", Some("polybius.new"));
        assert!(stage(&build.join("polybius"), &build.join("site"), &exe, &web, commit, &[]).is_err());
        crate::rollback::tests::fail(exe.parent().unwrap(), "", None);
        assert_eq!(stamped(&beside(&web, ".new")), None);
        let staged = stage(&build.join("polybius"), &build.join("site"), &exe, &web, commit, &[]).unwrap();
        assert_eq!(stamped(&beside(&web, ".new")).as_deref(), Some(commit));
        let in_place = || (std::fs::read_to_string(&exe).unwrap(), std::fs::read_to_string(web.join("index.html")).unwrap());
        // The agent is at work in a conversation, with a task in the background.
        let place: polybius_protocol::Id = 9111;
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let focus = crate::jobs::Context::new((9111, None), 7, None);
        // (Spawned bare, no task following it: what Polybius tells it goes in, queued nowhere.)
        let _bare = crate::work::Queued::bare(place);
        resident::spawn_with(place, focus, fake_claude("restart"), sender, QUICK).unwrap();
        resident::send(crate::work::Queued::for_tests(), place, "go on in the background").await.unwrap();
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
        let wait = crate::work::tests::quick_wait(|agent| agent == 9111, Duration::from_secs(20));
        let mut told = Vec::new();
        let mut at_restart = None;
        let writing = polybius_protocol::DraftUpdate { channel_id: 5, body: "Half a thought".into(), ..Default::default() };
        let backed_up = std::sync::Mutex::new(None::<PathBuf>);
        let backup_copy = data.with_extension("update-backup.db");
        let Unrestarted { problem, halt, swapped, .. } = restart_with(
            &state,
            &wait,
            |stage| {
                // Someone writes while it waits.
                state.live.drafts(|d| d.update(1, 1, writing.clone(), Vec::new(), &[1, 2], now()));
                told.push((stage, in_place(), served_in(&web)));
            },
            Data::BackUp(BackupPlace { folder: copies_folder(&state.layout).unwrap(), keep: 10 }),
            |backup| {
                *backed_up.lock().unwrap() = backup.map(Path::to_owned);
                let installed = staged.swap_in().map_err(|e| e.to_string())?;
                Ok(move || installed.undo().map_err(|e| e.to_string()))
            },
            || {
                let agent = (answered.lock().unwrap().clone(), resident::is_live(place), crate::work::paused());
                at_restart = Some((agent, in_place(), served_in(&web)));
                // The backup for a rollback, made at the restart: what was written while it waited is in it.
                if let Some(backup) = backed_up.lock().unwrap().as_ref() {
                    let database = backup.join("polybius/workspaces").join(state.layout.workspace()).join("workspace.db");
                    std::fs::copy(database, &backup_copy).unwrap();
                }
                std::io::Error::other("no restart in a test")
            },
        )
        .await;
        // It restarted only once the session had finished its work (told once that a restart waits) and closed.
        assert_eq!((problem.as_str(), halt, swapped), ("no restart in a test", None, true));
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
        assert_eq!(
            counted_in(&backup_copy, "SELECT COUNT(*) FROM drafts WHERE body = 'Half a thought'").await,
            1,
            "the update's backup holds what was written while the restart waited"
        );
        let backup = backed_up.lock().unwrap().clone().unwrap();
        assert!(!backup.exists(), "the restart failed: its backup goes");
        let _ = std::fs::remove_file(&backup_copy);
        // The restart failed: the agent works again, and what ran is back.
        assert!(!crate::work::paused());
        assert_eq!(in_place(), ("old binary".to_owned(), "old page".to_owned()));
        assert_eq!(served_in(&web), "dev");
        tokio::time::timeout(Duration::from_secs(5), watching).await.unwrap().unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(folder("restart"));
    }

    #[tokio::test]
    async fn a_release_is_downloaded_checked_and_tried_before_anything_else() {
        use crate::releases::{
            TEST_KEYS,
            tests::{Signer, archive, listed, stand_in},
        };
        let _one = one_update_at_a_time().await;
        let (state, data, _) = people("deploy-release").await;
        let ada = Signer::new();
        let commit = "c".repeat(40);
        let (name, bytes) = archive(&data, "v1-bravo.2", &commit);
        let sig = format!("{name}.sig");
        let signature = ada.sign("v1-bravo.2", &name, &bytes);
        let listed = serde_json::json!([listed("v1-bravo.2", &commit, &[&name, &sig])]);
        let repository = stand_in(listed, vec![(name.clone(), bytes), (sig, signature)]).await;
        let releases = crate::releases::list(&crate::releases::api_of(&repository).unwrap()).await.unwrap();
        let target = |release: crate::releases::Release| Target {
            followed: release.tag.clone(),
            commit: release.commit.clone().unwrap_or_else(|| release.tag.clone()),
            by_itself: false,
            origin: Origin::Release(release),
        };
        let keys = |given: Vec<crate::releases::Key>| *TEST_KEYS.lock().unwrap() = given;
        let log = state.layout.update_log();
        // A build that carries no key installs no release: refused before anything is downloaded.
        keys(Vec::new());
        if crate::releases::keys().is_empty() {
            let refused = ready(&state, target(releases[0].clone())).await.err().unwrap();
            assert!(refused.to_string().contains("carries no key"), "{refused}");
        }
        // Signed by the project's key: downloaded, unpacked, and its binary tried (built from the commit it says).
        keys(vec![ada.key()]);
        let ready_now = ready(&state, target(releases[0].clone())).await.unwrap();
        let obtained = obtain(&state, &ready_now, &log, now()).await.unwrap();
        assert_eq!(obtained.commit, commit);
        assert!(obtained.printed.starts_with(&format!("polybius 0.0.0 (commit {commit})")), "{}", obtained.printed);
        assert!(obtained.site.join("index.html").is_file() && obtained.test.is_some());
        obtained.fetched.as_ref().unwrap().remove();
        // A release that says another commit than its binary: refused, and nothing is left.
        let mut other = releases[0].clone();
        other.commit = Some("d".repeat(40));
        let refused = obtain(&state, &ready(&state, target(other)).await.unwrap(), &log, now()).await.unwrap_err();
        assert!(refused.contains("says it was built from ddddddd, but its binary from ccccccc"), "{refused}");
        assert!(!state.layout.cache().join("releases").exists());
        // Signed by another key than the project's: refused.
        keys(vec![Signer::new().key()]);
        let refused = obtain(&state, &ready(&state, target(releases[0].clone())).await.unwrap(), &log, now()).await;
        assert!(refused.unwrap_err().contains("is refused"));
        assert!(!state.layout.cache().join("releases").exists());
        keys(Vec::new());
        set_phase(UpdateState::Idle);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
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
    async fn nothing_is_posted_and_the_updates_section_knows_how_it_goes() {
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
        let posted = || async {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM messages", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        let last = || last_notice(&state.layout).unwrap().text;
        // What an update says of how it goes is kept for the Updates section, once as the restart waits for the agent.
        let id = "0123456789abcdef0123456789abcdef01234567";
        let doing = words("Updating to {version}").with("version", "v1 · 0123456");
        remember(&state.layout, &words("{doing}…").with("doing", doing.clone()));
        assert_eq!(last(), "Updating to v1 · 0123456…");
        let mut told = watcher(&state, doing);
        told(Waiting::Working(2));
        assert_eq!(last(), "Updating to v1 · 0123456: waiting for the agents to finish in 2 conversations…");
        remember(&state.layout, &words("Restarting"));
        for stage in [Waiting::Working(1), Waiting::Working(3), Waiting::LastCall(1), Waiting::Closing] {
            told(stage);
        }
        assert_eq!(last(), "Restarting", "said once, never again");
        // The new server, once it serves, says what the restart brought; the record written by the version before
        // (its `why` as it writes it, with what it kept besides) is read.
        let record = format!(
            r#"{{"previous": null, "restart": {{"why": "deploy", "commit": "{id}", "followed": "v1", "channel": null,
                "by": {ada}, "starts": 1, "notice": null}}}}"#
        );
        std::fs::write(state.layout.update_record(), record).unwrap();
        assert!(read_record(&state.layout).restart.is_some_and(|r| r.why == Why::Update && r.starts == 1));
        started(&state);
        for _ in 0..100 {
            if last_notice(&state.layout).is_some_and(|n| n.text == "Updated to v1 · 0123456") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(last(), "Updated to v1 · 0123456");
        assert!(read_record(&state.layout).restart.is_none());
        // Nothing was ever posted in a conversation.
        assert_eq!(posted().await, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn what_an_update_set_aside_goes_once_the_version_it_installed_serves() {
        // Only at the start of an update's restart that serves: never a rollback's (nor a recovery's, whose record
        // keeps none), what was set aside staying for the next update that goes through.
        let (state, _data, users) = people("set-aside").await;
        let (file, folder) = (state.layout.home().join("polybius.displaced-1"), state.layout.home().join("web.displaced-1"));
        let restart = |why| Restart {
            why,
            commit: Some("89abcdef0123456789abcdef0123456789abcdef".into()),
            followed: None,
            failed: None,
            by: users[0].id,
            starts: 1,
            asked_by: None,
            by_itself: false,
            program: None,
        };
        for why in [Why::Rollback, Why::Update] {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(&file, "a program").unwrap();
            let record = Record { restart: Some(restart(why)), set_aside: vec![file.clone(), folder.clone()], ..Record::default() };
            write_record(&state.layout, &record).unwrap();
            started(&state);
            assert!(read_record(&state.layout).set_aside.is_empty());
            assert_eq!((file.exists(), folder.exists()), (why != Why::Update, why != Why::Update));
        }
        assert!(recovered(&Record { set_aside: vec![file.clone()], ..Record::default() }, &restart(Why::Update)).set_aside.is_empty());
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
            by: users[0].id,
            starts: 1,
            asked_by: None,
            by_itself: false,
            program: None,
        };
        write_record(&state.layout, &Record { previous: Some(gone.to_owned()), backup: None, restart: Some(restart), last: None, ..Record::default() })
            .unwrap();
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

    #[tokio::test]
    async fn every_start_tidies_what_a_rollback_left_beside_the_data() {
        // A rollback brought back a version that did not tidy its folder; this one starts later, after a plain restart
        // on the server (no restart recorded): the folder is tidied all the same.
        let (state, data, _) = people("tidy-at-start").await;
        let set_aside = data.join("set-aside/2026-12-01-000200");
        std::fs::create_dir_all(&set_aside).unwrap();
        std::fs::write(set_aside.join("backup.json"), r#"{"made_at": 5, "version": "0", "size": 0, "scope": "records"}"#)
            .unwrap();
        let folder = state.layout.data().join(".rolled-back-2026-12-01-000300");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("accounts.db"), "accounts then").unwrap();
        let aside = serde_json::json!({ "set_aside": set_aside, "made_since": [] });
        std::fs::write(folder.join("rolled-back.json"), aside.to_string()).unwrap();
        assert!(read_record(&state.layout).restart.is_none());
        started(&state);
        for _ in 0..100 {
            if !folder.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!folder.exists(), "the records it held are in the backup set aside: it goes");
        assert!(std::fs::read_to_string(state.layout.update_log()).unwrap_or_default().contains("and the folder with it"));
        // Started again, with nothing left to tidy, nothing happens.
        started(&state);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(set_aside.join("backup.json").is_file());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A count in a database file, read while nothing else holds it.
    async fn counted_in(path: &Path, sql: &str) -> i64 {
        let db = turso::Builder::new_local(&path.to_string_lossy()).build().await.unwrap();
        let conn = db.connect().unwrap();
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
    }

    #[tokio::test]
    async fn a_rollback_puts_the_update_s_backup_back_and_sets_aside_what_was_written_since() {
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let _update = one_update_at_a_time().await;
        let (state, data, _) = crate::agent_tools::tests::workspace("rollback-data").await;
        let place = data.with_extension("backups");
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        crate::backups::set(&state, Some(&place.to_string_lossy()), None).await.unwrap();
        let ws = state.layout.root().to_owned();
        let general = ws.join("channels").join(crate::layout::channel_folder(1));
        std::fs::create_dir_all(general.join("repository.git")).unwrap();
        std::fs::write(general.join("repository.git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        std::fs::create_dir_all(state.layout.files()).unwrap();
        std::fs::write(state.layout.files().join("1"), "an attachment from before").unwrap();
        let sql = |sql: &'static str| {
            let state = state.clone();
            async move { state.db.conn().await.execute_batch(sql).await.unwrap() }
        };
        let count = |sql: &'static str| {
            let state = state.clone();
            async move {
                let conn = state.db.conn().await;
                let mut rows = conn.query(sql, ()).await.unwrap();
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
            }
        };
        let messages_before = count("SELECT COUNT(*) FROM messages").await;

        // The update: its backup, named in the record as `run` writes it; then the new version migrates, breaking what
        // the version before reads (a column dropped).
        // (As the update's restart makes it, the databases then held.)
        let backup = back_up_for_rollback(&state, &BackupPlace { folder: place.clone(), keep: 14 }, None).await.unwrap();
        assert!(backup.starts_with(&place));
        write_record(&state.layout, &Record { previous: None, backup: Some(backup.clone()), restart: None, last: None, ..Record::default() }).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let versions = crate::db::MIGRATIONS.len();
        state
            .db
            .conn()
            .await
            .execute_batch(format!("ALTER TABLE messages DROP COLUMN sent_from; PRAGMA user_version = {};", versions + 1))
            .await
            .unwrap();
        // Then people write: messages, one edited, a task, a channel with its folder, an attachment.
        let later = now() + 1;
        sql("INSERT INTO messages (channel_id, author_id, body, created_at)
             VALUES (1, 1, 'After the update', 9999999999999), (1, 2, 'Again', 9999999999999);")
        .await;
        state
            .db
            .conn()
            .await
            .execute("UPDATE messages SET body = 'Lunch at noon?', edited_at = ?1 WHERE body = 'Lunch?'", [later])
            .await
            .unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO tasks (channel_id, rank, title, asked_by, added_by, created_at, updated_at) VALUES (1, 1, 'Ship', 1, 1, ?1, ?1)",
                [later],
            )
            .await
            .unwrap();
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'later', 1, ?1)", [later])
            .await
            .unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO attachments (uploader_id, name, mime, size, kind, created_at) VALUES (1, 'b.txt', 'text/plain', 5, 'file', ?1)",
                [later],
            )
            .await
            .unwrap();
        std::fs::write(state.layout.files().join("2"), "after").unwrap();
        let made_since = ws.join("channels").join(crate::layout::channel_folder(5));
        std::fs::create_dir_all(made_since.join("repository.git")).unwrap();
        std::fs::write(made_since.join("repository.git/HEAD"), "made since").unwrap();
        let messages_now = count("SELECT COUNT(*) FROM messages").await;
        assert_eq!(messages_now, messages_before + 2);

        // What goes is said before it goes.
        let plan = rollback_plan(&state, &read_record(&state.layout)).await.unwrap().unwrap();
        let plan = between_programs(plan, &data.with_extension("program-before"), None);
        let counts = crate::rollback::Counts::since(&state, plan.made_at, None).await;
        assert_eq!((counts.messages, counts.edited, counts.tasks, counts.channels, counts.files), (2, 1, 1, 1, 1));

        // The rollback's restart: the program swapped, and at the moment the process would become the version before,
        // the data folder as that version finds it is kept, to start it on.
        let started_on = data.with_extension("restarted");
        let backups_then = data.with_extension("backups-at-restart");
        let _ = std::fs::remove_dir_all(&started_on);
        let _ = std::fs::remove_dir_all(&backups_then);
        let wait = crate::work::tests::quick_wait(|_| false, Duration::from_secs(5));
        let mut put_in_place = false;
        // (Whether the data was as the rollback put it as the version that ran came back: it comes back first.)
        let back_on = std::sync::Mutex::new(None::<bool>);
        let Unrestarted { problem, halt, swapped, .. } = restart_with(
            &state,
            &wait,
            |_| {},
            Data::PutBack(&plan),
            |_| {
                put_in_place = true;
                Ok(|| {
                    *back_on.lock().unwrap() = Some(!state.layout.files().join("2").exists());
                    Ok(())
                })
            },
            || {
                crate::backups::copy_plain(&data, &started_on).unwrap();
                crate::backups::copy_plain(&place, &backups_then).unwrap();
                std::io::Error::other("no restart in a test")
            },
        )
        .await;
        assert_eq!((problem.as_str(), halt, swapped), ("no restart in a test", None, true));
        assert!(put_in_place);
        assert_eq!(*back_on.lock().unwrap(), Some(true), "the version that ran comes back before its data");

        // The version before starts on the data restored: its schema, the rows as they were, nothing made since.
        let restored = crate::layout::Layout::within(&started_on);
        let database = restored.database();
        assert_eq!(counted_in(&database, "PRAGMA user_version").await, i64::try_from(versions).unwrap());
        assert_eq!(counted_in(&database, "SELECT COUNT(*) FROM messages").await, messages_before);
        assert_eq!(counted_in(&database, "SELECT COUNT(sent_from) + COUNT(*) FROM messages").await, messages_before);
        assert_eq!(counted_in(&database, "SELECT COUNT(*) FROM messages WHERE body = 'Lunch?'").await, 1);
        assert_eq!(counted_in(&database, "SELECT COUNT(*) FROM tasks").await, 0);
        assert_eq!(counted_in(&database, "SELECT COUNT(*) FROM channels WHERE name = 'later'").await, 0);
        assert!(restored.files().join("1").is_file() && !restored.files().join("2").exists());
        let general_there = restored.root().join("channels").join(crate::layout::channel_folder(1));
        assert!(general_there.join("repository.git/HEAD").is_file(), "the repositories stay");
        assert!(!restored.root().join("channels").join(crate::layout::channel_folder(5)).exists(), "made since: aside");
        let reopened = crate::open_workspace(restored.clone()).await.unwrap();
        drop(reopened);

        // What was written since is in the backup set aside, whole, kept out of the rotation; and what the rollback
        // replaced, with the folders made since, beside the data.
        let set_aside: Vec<PathBuf> = crate::backups::list(&backups_then)
            .iter()
            .map(|b| backups_then.join(&b.name))
            .filter(|b| b.file_name() != backup.file_name())
            .collect();
        assert_eq!(set_aside.len(), 1, "{set_aside:?}");
        let kept = std::fs::read_to_string(set_aside[0].join("kept.json")).unwrap();
        assert!(kept.contains("set_aside"), "{kept}");
        assert!(std::fs::read_to_string(backup.join("kept.json")).unwrap().contains("update"));
        let aside_db = set_aside[0].join("polybius/workspaces").join(state.layout.workspace()).join("workspace.db");
        let copy = data.with_extension("aside-copy.db");
        std::fs::copy(&aside_db, &copy).unwrap();
        assert_eq!(counted_in(&copy, "SELECT COUNT(*) FROM messages").await, messages_now);
        assert_eq!(counted_in(&copy, "SELECT COUNT(*) FROM tasks").await, 1);
        assert_eq!(counted_in(&copy, "SELECT COUNT(*) FROM messages WHERE body = 'Lunch at noon?'").await, 1);
        let aside_files = set_aside[0].join("polybius/workspaces").join(state.layout.workspace()).join("files");
        assert_eq!(std::fs::read_to_string(aside_files.join("2")).unwrap(), "after");
        let moved: Vec<PathBuf> = std::fs::read_dir(started_on.clone())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(".rolled-back-"))
            .collect();
        assert_eq!(moved.len(), 1);
        let moved_channel = moved[0].join("workspaces").join(state.layout.workspace()).join("channels");
        assert!(moved_channel.join(crate::layout::channel_folder(5)).join("repository.git/HEAD").is_file());
        let log = std::fs::read_to_string(state.layout.update_log()).unwrap();
        assert!(log.contains("Set aside what was written since") && log.contains("2 new messages"), "{log}");

        // The restart failed: the data is as it was before the rollback, the database still in use, and the backup set
        // aside gone with it.
        assert_eq!(count("SELECT COUNT(*) FROM messages").await, messages_now);
        assert_eq!(count("SELECT COUNT(*) FROM tasks").await, 1);
        assert_eq!(std::fs::read_to_string(state.layout.files().join("2")).unwrap(), "after");
        assert!(made_since.join("repository.git/HEAD").is_file());
        assert!(!place.join(set_aside[0].file_name().unwrap()).exists());
        assert!(backup.join("backup.json").is_file(), "the update's backup stays");
        drop(state);
        for gone in [data.clone(), place, started_on, backups_then, copy, data.with_extension("program-before")] {
            let _ = std::fs::remove_dir_all(&gone);
            let _ = std::fs::remove_file(&gone);
        }
    }

    /// An installation as a version an update just installed starts in it (`name` naming its folder): that version in
    /// place and the one before beside it, the update's backup of the data (the accounts as they were), the data
    /// migrated since (with a database's log the backup lacks), and the update's record (naming the backup if
    /// `backup`), as the update wrote it, the version having started once already.
    fn just_installed(name: &str, backup: bool) -> (PathBuf, crate::layout::Layout, PathBuf) {
        let root = std::env::temp_dir().join(format!("polybius-deploy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = crate::layout::Layout::within(root.join("data"));
        let write = |path: &Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let exe = root.join("bin/polybius");
        write(&exe, "new binary");
        write(&beside(&exe, ".old"), "old binary");
        write(&layout.data().join(crate::accounts::FILE), "accounts migrated");
        write(&layout.data().join(format!("{}-wal", crate::accounts::FILE)), "their log");
        let kept = root.join("backup");
        write(&kept.join("backup.json"), r#"{"made_at": 5, "version": "0", "size": 0, "scope": "records"}"#);
        write(&kept.join(crate::backups::FOLDERS), r#"{"workspaces": [], "of": {}}"#);
        write(&kept.join("polybius").join(crate::accounts::FILE), "accounts then");
        std::fs::create_dir_all(layout.update_log().parent().unwrap()).unwrap();
        let record = Record {
            previous: Some("0123456789abcdef0123456789abcdef01234567".into()),
            backup: backup.then_some(kept),
            restart: Some(Restart {
                why: Why::Update,
                commit: Some("89abcdef0123456789abcdef0123456789abcdef".into()),
                followed: None,
                failed: None,
                by: 1,
                starts: 1,
                asked_by: None,
                by_itself: false,
                program: crate::rollback::Identity::of(&exe),
            }),
            last: None,
            placed: None,
            was: None,
            held: None,
            set_aside: Vec::new(),
            held_at: None,
        };
        write_record(&layout, &record).unwrap();
        (root, layout, exe)
    }

    /// `plan` going between this program (the one in place, for a test's layout) and the one it brings back, written
    /// at `other` (or `before` instead of this one, if given: another program put in place meanwhile).
    fn between_programs(plan: crate::rollback::Plan, other: &Path, before: Option<&Path>) -> crate::rollback::Plan {
        std::fs::write(other, "the version before").unwrap();
        let before = before.map_or_else(|| std::env::current_exe().unwrap(), Path::to_owned);
        plan.between(crate::rollback::Identity::of(&before), crate::rollback::Identity::of(other))
    }

    /// What reads at `path`, if anything.
    fn reads(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    #[tokio::test]
    async fn a_version_just_installed_that_does_not_start_is_rolled_back_with_its_data_and_put_back_as_it_was_if_need_be() {
        let _update = one_update_at_a_time().await;
        let (_, layout, exe) = just_installed("recover", true);
        let (accounts, log) = (layout.data().join(crate::accounts::FILE), layout.data().join("accounts.db-wal"));
        // The version before comes in place on the data as the backup holds it, written as a recovery; the restart into
        // it fails, and this version comes back, then its data as it was.
        let mut at_exec = None;
        let done = recover_with(&layout, Some(&exe), None, || {
            let why = read_record(&layout).restart.map(|r| r.why);
            at_exec = Some((reads(&exe), reads(&accounts), reads(&log), why == Some(Why::Recovery)));
            std::io::Error::other("no restart in a test")
        });
        assert_eq!(done, Ok(()));
        let at_exec = at_exec.unwrap();
        assert_eq!(at_exec, (Some("old binary".into()), Some("accounts then".into()), None, true));
        assert_eq!((reads(&exe), reads(&accounts), reads(&log)), (Some("new binary".into()), Some("accounts migrated".into()), Some("their log".into())));
        assert!(!crate::rollback::journaled(layout.data()));
        let said = last_notice(&layout).unwrap().text;
        assert!(said.contains("could not restart into it") && said.contains("stays on the version just installed"), "{said}");
        assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update && r.starts == 2));

        // Likewise, but its data cannot all be put back as it was: this version is back in place first, so the next
        // start, which puts the rest back, finds the journal and the program it needs.
        let (root, layout, exe) = just_installed("recover", true);
        let accounts = layout.data().join(crate::accounts::FILE);
        let done = recover_with(&layout, Some(&exe), None, || {
            crate::rollback::tests::fail(layout.data(), ".rolling-back-", Some(crate::accounts::FILE));
            std::io::Error::other("no restart in a test")
        });
        crate::rollback::tests::fail(layout.data(), "", None);
        assert!(done.unwrap_err().contains("could not all be put back"));
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        assert!(crate::rollback::journaled(layout.data()));
        assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update));
        assert!(recover_data_with(&layout, Some(&exe), crate::rollback::By::Start).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&accounts).as_deref(), Some("accounts migrated"));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_version_before_whose_data_cannot_be_put_back_is_not_put_back_and_that_is_said() {
        let _update = one_update_at_a_time().await;
        let commit = "89abcdef0123456789abcdef0123456789abcdef";
        let never = || -> std::io::Error { panic!("the version before is not put back: no restart") };
        // The data cannot be put back (a rename fails, nothing changed): the version before is not put in place.
        let (root, layout, exe) = just_installed("stay", true);
        crate::rollback::tests::fail(layout.data(), ".rolled-back-", Some(crate::accounts::FILE));
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        crate::rollback::tests::fail(layout.data(), "", None);
        assert_eq!((reads(&exe), reads(&beside(&exe, ".old"))), (Some("new binary".into()), Some("old binary".into())));
        assert_eq!(reads(&layout.data().join(crate::accounts::FILE)).as_deref(), Some("accounts migrated"));
        // The record as it was, this start counted (the next one tries again), and why said: in the record, the log
        // and the update's state.
        let kept = read_record(&layout);
        assert!(kept.backup.is_some());
        assert!(kept.restart.is_some_and(|r| r.why == Why::Update && r.starts == 2));
        let said = last_notice(&layout).unwrap().text;
        assert!(said.contains("the version before was not put back") && said.contains("could not be put back"), "{said}");
        assert!(said.ends_with("Polybius stays on the version just installed, the one that can read the data."), "{said}");
        assert!(std::fs::read_to_string(layout.update_log()).unwrap().contains(&said));
        assert!(matches!(phase(), UpdateState::Failed { commit: Some(c), problem, .. } if c == commit && problem == said));
        // The update made no backup for a rollback: likewise.
        let (_, layout, exe) = just_installed("stay", false);
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        assert!(last_notice(&layout).unwrap().text.contains("made no backup of the data for a rollback"));
        // The data put back only in part, and not all as it was: nothing starts, and that is said.
        let (_, layout, exe) = just_installed("stay", true);
        crate::rollback::tests::fail(layout.data(), ".rolled-back-", Some(crate::accounts::FILE));
        crate::rollback::tests::fail(layout.data(), "", Some("accounts.db-wal"));
        let problem = recover_with(&layout, Some(&exe), None, never).unwrap_err();
        crate::rollback::tests::fail(layout.data(), "", None);
        assert!(problem.contains("could not all be put back"), "{problem}");
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        let said = last_notice(&layout).unwrap().text;
        assert!(said.contains("nor all as it was") && std::fs::read_to_string(layout.update_log()).unwrap().contains(&said));
        assert!(recover_data_with(&layout, Some(&exe), crate::rollback::By::Start).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&layout.data().join("accounts.db-wal")).as_deref(), Some("their log"));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_start_of_another_program_than_the_one_installed_is_not_the_new_version_failing() {
        let never = || -> std::io::Error { panic!("nothing to put back: no restart") };
        // The version before in place, the one installed beside it, the update's record still there (put back by hand,
        // or by a start of an earlier version that wrote its record after the exchange): a recovery, nothing exchanged
        // again.
        let (root, layout, exe) = just_installed("identity", true);
        exchange(&exe).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        assert_eq!(reads(&exe).as_deref(), Some("old binary"));
        let restart = read_record(&layout).restart.unwrap();
        assert!(restart.why == Why::Recovery && restart.failed.as_deref() == Some("89abcdef0123456789abcdef0123456789abcdef"));
        // Another program put in place by hand: not the update's to roll back, its start only counted.
        let (_, layout, exe) = just_installed("identity", true);
        std::fs::remove_file(&exe).unwrap();
        std::fs::write(&exe, "a binary put in place by hand").unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        assert_eq!(reads(&exe).as_deref(), Some("a binary put in place by hand"));
        assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update && r.starts == 2));
        assert_eq!(reads(&layout.data().join(crate::accounts::FILE)).as_deref(), Some("accounts migrated"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A version just installed (see `just_installed`) on data where a rollback from before the update left its journal:
    /// taken to its end between an earlier program and the version before (beside the one in place), which knew no
    /// journal and served on it since, deleting again a picture the rollback had brought back where nothing was, and
    /// writing in the accounts. Answers the root, the layout, the program in place, and the rollback's copies' folder.
    fn under_a_stale_journal(name: &str) -> (PathBuf, crate::layout::Layout, PathBuf, PathBuf) {
        let (root, layout, exe) = just_installed(name, true);
        let kept = root.join("backup");
        std::fs::create_dir_all(kept.join("polybius/avatars")).unwrap();
        std::fs::write(kept.join("polybius/avatars/1.png"), "a picture then").unwrap();
        let earlier = root.join("bin/polybius.earlier");
        std::fs::write(&earlier, "an earlier binary").unwrap();
        let plan = crate::rollback::Plan::of(&kept, root.join("aside"), 14)
            .unwrap()
            .between(crate::rollback::Identity::of(&earlier), crate::rollback::Identity::of(&beside(&exe, ".old")));
        crate::rollback::put_back(layout.data(), &plan, "earlier", None).unwrap();
        std::fs::remove_file(layout.data().join("avatars/1.png")).unwrap();
        std::fs::write(layout.data().join(crate::accounts::FILE), "accounts written since").unwrap();
        let copies = layout.data().join(".rolling-back-earlier");
        (root, layout, exe, copies)
    }

    #[tokio::test]
    async fn a_version_just_installed_is_never_held_back_from_its_rollback_by_itself_by_a_journal_from_before_it() {
        let _update = one_update_at_a_time().await;
        let accounts = |layout: &crate::layout::Layout| reads(&layout.data().join(crate::accounts::FILE));
        // The journal's rollback was taken to its end (the picture gone since counts as put in place): it goes, the
        // data as it is, and the start goes on: the version just installed, having started once already, is rolled
        // back by itself.
        let (_, layout, exe, _) = under_a_stale_journal("stale-journal");
        let mut at_exec = None;
        let done = recover_with(&layout, Some(&exe), None, || {
            at_exec = Some((reads(&exe), accounts(&layout)));
            std::io::Error::other("no restart in a test")
        });
        assert_eq!(done, Ok(()));
        assert_eq!(at_exec, Some((Some("old binary".into()), Some("accounts then".into()))));
        assert_eq!((reads(&exe), accounts(&layout)), (Some("new binary".into()), Some("accounts written since".into())));
        assert!(!crate::rollback::journaled(layout.data()));
        assert!(std::fs::read_to_string(layout.update_log()).unwrap().contains("was out of date"));

        // Not taken to its end (a copy still beside the data): the data cannot be made whole, and this version never
        // opened it. The version before, which served on it as it is, comes back on it, the journal left as it is.
        let (_, layout, exe, copies) = under_a_stale_journal("stale-journal");
        std::fs::rename(layout.data().join(crate::accounts::FILE), copies.join(crate::accounts::FILE)).unwrap();
        let mut at_exec = None;
        let problem = recover_with(&layout, Some(&exe), None, || {
            let why = read_record(&layout).restart.map(|r| r.why);
            at_exec = Some((reads(&exe), crate::rollback::journaled(layout.data()), why == Some(Why::Recovery)));
            std::io::Error::other("no restart in a test")
        })
        .unwrap_err();
        assert_eq!(at_exec, Some((Some("old binary".into()), true, true)));
        // (The restart into it failed: this version back in place, with its record; it refuses the data still.)
        assert!(problem.contains("did not put everything in place") && problem.contains("could not restart"), "{problem}");
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update));
        assert!(std::fs::read_to_string(layout.update_log()).unwrap().contains("cannot open the data"));

        // Likewise, the update made by a version that named no program in its record: the version just installed is
        // known by the commit it names, this program's; a program built from another commit is not it.
        let installed = "89abcdef0123456789abcdef0123456789abcdef";
        let unnamed = |layout: &crate::layout::Layout, copies: &Path| {
            std::fs::rename(layout.data().join(crate::accounts::FILE), copies.join(crate::accounts::FILE)).unwrap();
            let mut record = read_record(layout);
            record.restart.as_mut().unwrap().program = None;
            write_record(layout, &record).unwrap();
        };
        let (_, layout, exe, copies) = under_a_stale_journal("stale-journal");
        unnamed(&layout, &copies);
        let mut at_exec = None;
        let problem = recover_with(&layout, Some(&exe), Some(installed), || {
            let why = read_record(&layout).restart.map(|r| r.why);
            at_exec = Some((reads(&exe), why == Some(Why::Recovery)));
            std::io::Error::other("no restart in a test")
        })
        .unwrap_err();
        assert_eq!(at_exec, Some((Some("old binary".into()), true)));
        assert!(problem.contains("could not restart"), "{problem}");
        let (_, layout, exe, copies) = under_a_stale_journal("stale-journal");
        unnamed(&layout, &copies);
        let never = || -> std::io::Error { panic!("another commit's program is not the one installed: no restart") };
        let problem = recover_with(&layout, Some(&exe), Some("fedcba9876543210fedcba9876543210fedcba98"), never).unwrap_err();
        assert!(!problem.contains("could not restart"), "{problem}");
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        let problem = recover_with(&layout, Some(&exe), None, never).unwrap_err();
        assert_eq!(reads(&exe).as_deref(), Some("new binary"), "{problem}");

        // A journal written since this version was in place (one of its own rollbacks) that cannot be ended: nothing
        // comes back, the start refused.
        let (root, layout, exe) = just_installed("own-journal", true);
        let other = root.join("bin/polybius.other");
        let plan = crate::rollback::Plan::of(&root.join("backup"), root.join("aside"), 14).unwrap();
        let plan = between_programs(plan, &other, Some(&exe));
        crate::rollback::put_back(layout.data(), &plan, "own", None).unwrap();
        let copies = layout.data().join(".rolling-back-own");
        std::fs::copy(layout.data().join(crate::accounts::FILE), copies.join(crate::accounts::FILE)).unwrap();
        let never = || -> std::io::Error { panic!("the version before is not put back: no restart") };
        let problem = recover_with(&layout, Some(&exe), None, never).unwrap_err();
        assert!(problem.contains("could not be undone"), "{problem}");
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The record of the version that ran before the swap in `just_installed`'s layout: no restart under way, the
    /// update's backup kept.
    fn served(layout: &crate::layout::Layout) -> Record {
        let record = Record { restart: None, ..read_record(layout) };
        write_record(layout, &record).unwrap();
        record
    }

    #[tokio::test]
    async fn a_record_on_the_disk_before_the_program_it_came_with_goes_back_at_the_start() {
        let _update = one_update_at_a_time().await;
        let never = || -> std::io::Error { panic!("nothing to put back: no restart") };
        let restart = |why, commit: Option<String>, program| Restart {
            why,
            commit,
            followed: None,
            failed: None,
            by: 1,
            starts: 0,
            asked_by: None,
            by_itself: false,
            program,
        };
        let went_back = |layout: &crate::layout::Layout| {
            std::fs::read_to_string(layout.update_log()).unwrap_or_default().contains("the record goes back as it was")
        };
        // An update: its record on the disk, the program it installs still beside the one in place (`.new`), a stop
        // before the renames reached the disk. The start puts the record back as it was, and says so; nothing else.
        let (_, layout, exe) = just_installed("record-first", true);
        let before = served(&layout);
        std::fs::write(beside(&exe, ".new"), "newer binary").unwrap();
        let update = Record {
            previous: Some("89abcdef0123456789abcdef0123456789abcdef".into()),
            backup: None,
            restart: Some(restart(
                Why::Update,
                Some("fedcba9876543210fedcba9876543210fedcba98".into()),
                crate::rollback::Identity::of(&beside(&exe, ".new")),
            )),
            ..Record::default()
        };
        with_record(&layout, &update, &beside(&exe, ".new"), || Ok(())).unwrap();
        assert!(read_record(&layout).placed.is_some() && read_record(&layout).was.is_some());
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        let record = read_record(&layout);
        assert!(record.restart.is_none() && record.previous == before.previous && record.backup == before.backup);
        assert!(record.placed.is_none() && record.was.is_none() && record.last.is_none());
        assert!(went_back(&layout));
        assert_eq!(reads(&exe).as_deref(), Some("new binary"));

        // A rollback: its record on the disk, the version before still beside the one in place. Likewise: the record
        // of the version in place, its backup kept for a rollback.
        let (_, layout, exe) = just_installed("record-first", true);
        let before = served(&layout);
        let rollback = Record {
            previous: Some("89abcdef0123456789abcdef0123456789abcdef".into()),
            restart: Some(restart(Why::Rollback, before.previous.clone(), None)),
            ..Record::default()
        };
        with_record(&layout, &rollback, &beside(&exe, ".old"), || Ok(())).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        let record = read_record(&layout);
        assert!(record.restart.is_none() && record.backup == before.backup && record.backup.is_some());
        assert!(went_back(&layout));
        // With the exchange on the disk too: the record stays, without its way back.
        let (_, layout, exe) = just_installed("record-first", true);
        served(&layout);
        with_record(&layout, &rollback, &beside(&exe, ".old"), || exchange(&exe)).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), None, never), Ok(()));
        let record = read_record(&layout);
        assert!(record.restart.is_some_and(|r| r.why == Why::Rollback && r.starts == 1));
        assert!(record.placed.is_none() && record.was.is_none() && !went_back(&layout));
        assert_eq!(reads(&exe).as_deref(), Some("old binary"));

        // A start putting the version before back (a recovery): its record on the disk, the version just installed
        // still in place. The update's record comes back, so the start counts it and puts the version before back again.
        let (root, layout, exe) = just_installed("record-first", true);
        let record = read_record(&layout);
        with_record(&layout, &recovered(&record, record.restart.as_ref().unwrap()), &beside(&exe, ".old"), || Ok(())).unwrap();
        let mut at_exec = None;
        let done = recover_with(&layout, Some(&exe), None, || {
            at_exec = Some((reads(&exe), read_record(&layout).restart.is_some_and(|r| r.why == Why::Recovery)));
            std::io::Error::other("no restart in a test")
        });
        assert_eq!(done, Ok(()));
        assert!(went_back(&layout));
        assert_eq!(at_exec, Some((Some("old binary".into()), true)));
        assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update && r.starts == 2));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_exchange_by_renames_that_fails_leaves_both_as_they_were() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-exchange-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (current, old) = (root.join("polybius"), root.join("polybius.old"));
        std::fs::write(&current, "new").unwrap();
        std::fs::write(&old, "old").unwrap();
        let both = || (reads(&current), reads(&old), beside(&current, ".rollback").exists());
        let exchanged = (Some("old".to_owned()), Some("new".to_owned()), false);
        exchange_by_renames(&current, &old).unwrap();
        assert_eq!(both(), exchanged);
        // The third rename fails (what was in place, going beside): the two made are undone.
        crate::rollback::tests::fail_once(&root, "polybius.old");
        assert!(exchange_by_renames(&current, &old).is_err());
        assert_eq!(both(), exchanged);
        // The second (the one beside, coming in place): the first is undone.
        crate::rollback::tests::fail_once(&root, "polybius");
        assert!(exchange_by_renames(&current, &old).is_err());
        assert_eq!(both(), exchanged);
        // Its undo fails too: where each one is, said.
        crate::rollback::tests::fail(&root, "", Some("polybius"));
        let problem = exchange_by_renames(&current, &old).unwrap_err().to_string();
        crate::rollback::tests::fail(&root, "", None);
        assert!(problem.contains(&beside(&current, ".rollback").display().to_string()), "{problem}");
        assert_eq!((reads(&beside(&current, ".rollback")), reads(&old)), (Some("old".into()), Some("new".into())));
        // What such a failure left beside it is kept, never removed, as the next exchange goes.
        std::fs::write(&current, "new").unwrap();
        exchange_by_renames(&current, &old).unwrap();
        assert_eq!((reads(&current), reads(&old)), (Some("new".into()), Some("new".into())));
        let left: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("polybius.rollback-"))
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(reads(&root.join(&left[0])).as_deref(), Some("old"));
        assert!(!beside(&current, ".rollback").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_exchange_of_programs_never_leaves_none_in_place_and_a_start_ends_one_stopped_half_way() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-exchange-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = crate::layout::Layout::within(root.join("data"));
        let (current, old, swap) = (root.join("polybius"), root.join("polybius.old"), root.join("polybius.swap"));
        std::fs::write(&current, "new").unwrap();
        std::fs::write(&old, "old").unwrap();
        let all = || (reads(&current), reads(&old), reads(&swap));
        let (new, was) = (Some("new".to_owned()), Some("old".to_owned()));
        let before = crate::rollback::Identity::of(&current);
        exchange_files(&current, &old).unwrap();
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // The program set beside is the very file that was in place (its identity kept: see `record_follows`).
        assert!(before.is_some() && crate::rollback::Identity::of(&old) == before);
        // The third rename fails (what was in place, going beside): the exchange is undone, nothing left aside.
        crate::rollback::tests::fail_once(&root, "polybius.old");
        assert!(exchange_files(&current, &old).is_err());
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // The second (the one beside, coming in place): the program kept aside goes.
        crate::rollback::tests::fail_once(&root, "polybius");
        assert!(exchange_files(&current, &old).is_err());
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // No second link on this disk: a copy with its time, the same.
        crate::rollback::tests::fail_once(&root, "polybius.swap");
        exchange_files(&current, &old).unwrap();
        assert_eq!(all(), (new.clone(), was.clone(), None));
        // Its undo fails too: the program that was in place is said to be aside, and a start puts it beside.
        crate::rollback::tests::fail(&root, "", Some("polybius.old"));
        let problem = exchange_files(&current, &old).unwrap_err().to_string();
        crate::rollback::tests::fail(&root, "", None);
        assert!(problem.contains(&swap.display().to_string()), "{problem}");
        assert_eq!(all(), (was.clone(), None, new.clone()));
        not_beside_itself(&layout, &current);
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // A stop after the program in place was kept aside, before the one beside came in place: what was kept goes.
        std::fs::hard_link(&current, &swap).unwrap();
        not_beside_itself(&layout, &current);
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // A copy of it, the same.
        copied_with_time(&current, &swap).unwrap();
        not_beside_itself(&layout, &current);
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // Something else aside, the one beside there too: nothing is touched, nor exchanged.
        std::fs::write(&swap, "else").unwrap();
        not_beside_itself(&layout, &current);
        assert!(exchange_files(&current, &old).is_err());
        assert_eq!(all(), (was.clone(), new.clone(), Some("else".to_owned())));
        // A stop at the very end, before the one beside went aside: a start after it finds a left-over the program
        // beside, which the next exchange drops.
        std::fs::remove_file(&swap).unwrap();
        std::fs::hard_link(&old, &swap).unwrap();
        exchange_files(&current, &old).unwrap();
        assert_eq!(all(), (new.clone(), was.clone(), None));
        // A stop as the program in place was copied aside (a disk that links no file twice), after it was kept aside:
        // the copy cut short goes, and what was kept aside too, before a command on the command line opens the data as
        // before a start.
        let part = beside(&swap, ".part");
        std::fs::write(&part, "ne").unwrap();
        std::fs::hard_link(&current, &swap).unwrap();
        assert_eq!(recover_data_at(&layout, Some(&current), crate::rollback::By::Command), Ok(None));
        assert_eq!(all(), (new.clone(), was.clone(), None));
        assert!(!part.exists());
        // The one beside, coming in place, said it failed but was made (a disk over the network, say): what was kept
        // aside, the only one left of the program that was in place, stays, and the next start puts it beside.
        crate::rollback::tests::made_but_fails(&current);
        assert!(exchange_files(&current, &old).is_err());
        assert_eq!(all(), (was.clone(), None, new.clone()));
        not_beside_itself(&layout, &current);
        assert_eq!(all(), (was.clone(), new.clone(), None));
        // The last, the one that was in place going beside, the same: the exchange is done, and nothing is undone (an
        // undo would find the one beside taken, and put the other over it).
        crate::rollback::tests::made_but_fails(&old);
        exchange_files(&current, &old).unwrap();
        assert_eq!(all(), (new.clone(), was.clone(), None));
        not_beside_itself(&layout, &current);
        assert_eq!(all(), (new.clone(), was.clone(), None));
        // A program is never kept over what is there already: neither linked there, nor copied (a disk that links no
        // file twice).
        assert!(keep_beside(&current, &old).is_err());
        crate::rollback::tests::fail(&root, "", Some("polybius.old"));
        assert!(keep_beside(&current, &old).is_err());
        crate::rollback::tests::fail(&root, "", None);
        assert_eq!(all(), (new.clone(), was.clone(), None));
        assert!(!beside(&old, ".part").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_web_client_in_place_follows_the_program_in_place() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-follows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = crate::layout::Layout::within(root.join("data"));
        let (one, two, three) = (
            "0123456789abcdef0123456789abcdef01234567",
            "89abcdef0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210fedcba98",
        );
        let site = layout.home().join("web");
        let stamp = |web: &Path, commit: &str| {
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join(STAMP), format!("{commit}\n")).unwrap();
        };
        stamp(&site, two);
        stamp(&beside(&site, ".old"), one);
        assert_eq!(web(&layout), std::path::absolute(&site).unwrap());
        // A program that does not know its commit, or whose web client is in place: nothing changes.
        web_follows(&layout, None, None);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(served_in(&site), two);
        // A stop between the program's exchange and the web client's: the one that goes with the program comes back.
        web_follows(&layout, Some(one), Some(two));
        assert_eq!((served_in(&site), served_in(&beside(&site, ".old"))), (one.to_owned(), two.to_owned()));
        // Neither goes with it (a local build): nothing changes.
        web_follows(&layout, Some(three), None);
        assert_eq!(served_in(&site), one);
        // An exchange by renames (a disk that cannot exchange two folders at once) stopped in the middle: each web
        // client goes where it belongs, by its stamp, from where it was set aside, and nothing is left aside.
        let (new, aside, new_aside) = (beside(&site, ".new"), beside(&site, ".rollback"), beside(&site, ".new.rollback"));
        let old = beside(&site, ".old");
        let places = || {
            let mut left: Vec<String> = beside_web(&site).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
            left.sort();
            (stamped(&site), stamped(&old), left)
        };
        let after = |commit: &str, previous: &str| (Some(commit.to_owned()), Some(previous.to_owned()), vec!["web.old".to_owned()]);
        let moved = |from: &Path, to: &Path| std::fs::rename(from, to).unwrap();
        // An update's swap, after its first rename (the build aside), then after its second (none in place).
        remove(&old).unwrap();
        stamp(&new_aside, two);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(places(), after(two, one));
        moved(&site, &new_aside);
        moved(&old, &new);
        assert_eq!(web(&layout), std::path::absolute(&site).unwrap(), "none in place, it is still the place");
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(places(), after(two, one));
        // A rollback's, after its first rename (none in place), the one before aside; and the one put back in place
        // before the swap's put it beside, the one before it still aside.
        moved(&site, &aside);
        web_follows(&layout, Some(one), Some(two));
        assert_eq!(places(), after(one, two));
        moved(&old, &aside);
        web_follows(&layout, Some(one), Some(two));
        assert_eq!(places(), after(one, two));
        // The build put in place, the one before aside where an undone exchange left it: beside it.
        moved(&site, &new);
        moved(&old, &aside);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(places(), after(two, one));
        // A rollback's, after its first rename, the web client in place installed by hand (unstamped: no stamp tells
        // whose it is) aside: the start, the program the rollback put back in place, puts that one's in place, and the
        // one by hand beside it, where the next rollback finds it, never left aside.
        let page = |web: &Path| reads(&web.join("index.html"));
        let by_hand = |web: &Path| {
            let _ = std::fs::remove_dir_all(web);
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join("index.html"), "by hand").unwrap();
        };
        remove(&old).unwrap();
        moved(&site, &old);
        by_hand(&aside);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(places(), (Some(two.to_owned()), None, vec!["web.old".to_owned()]));
        assert_eq!(page(&old).as_deref(), Some("by hand"));
        // The same where an exchange set it aside, or with a moment, or an update's swap did.
        for place in [beside(&site, ".rollback-17"), new_aside.clone(), beside(&site, ".new.rollback-17")] {
            remove(&old).unwrap();
            by_hand(&place);
            web_follows(&layout, Some(two), Some(one));
            assert_eq!(places(), (Some(two.to_owned()), None, vec!["web.old".to_owned()]));
            assert_eq!(page(&old).as_deref(), Some("by hand"));
        }
        // An update's web client swap whose last rename failed, and its undo too (by renames, after their first), the
        // program put back: none in place, the build aside, the web client before (installed by hand) where the update
        // staged. The start puts that one in place, the only one it can be, and stamps it.
        remove(&old).unwrap();
        moved(&site, &aside);
        by_hand(&new);
        web_follows(&layout, Some(one), None);
        assert_eq!((page(&site).as_deref(), stamped(&site), stamped(&aside)), (Some("by hand"), Some(one.to_owned()), Some(two.to_owned())));
        assert!(!new.exists());
        // Never a build an update staged there, nor its swap set aside, nor a staging cut short.
        remove(&site).unwrap();
        stamp(&new, three);
        let staging = beside(&site, ".new.part");
        by_hand(&new_aside);
        by_hand(&staging);
        web_follows(&layout, None, Some(two));
        assert!(!site.exists() && new.exists() && new_aside.exists() && staging.exists());
        // Two left without a stamp, none in place: the one beside it (where a rollback's exchange stopped half way left
        // it) goes in place, and the other, where an update stages, beside it.
        for place in [&new, &new_aside, &staging, &aside] {
            remove(place).unwrap();
        }
        let marked = |web: &Path, text: &str| {
            let _ = std::fs::remove_dir_all(web);
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join("index.html"), text).unwrap();
        };
        marked(&old, "beside");
        marked(&new, "staged");
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((page(&site).as_deref(), page(&old).as_deref(), new.exists()), (Some("beside"), Some("staged"), false));
        // One in place: of those without a stamp where none has a place to stay, what an exchange set aside comes
        // beside it first, then what is where an update stages goes aside.
        remove(&old).unwrap();
        marked(&new, "staged");
        marked(&aside, "aside");
        web_follows(&layout, Some(two), Some(one));
        let kept = displaced(&site);
        assert_eq!((page(&old).as_deref(), kept.len(), page(&kept[0]).as_deref()), (Some("aside"), 1, Some("staged")));
        for place in kept.iter().chain([&old, &site]) {
            remove(place).unwrap();
        }
        // A rollback to a version whose web client was installed by hand, stopped between the exchange of the programs
        // and of their web clients: the one in place, stamped for the version rolled back from, gives its place to the
        // one without a stamp, which the start stamps (the only one it can be); and so for a program that does not
        // know its commit, the one in place stamped for the one before.
        stamp(&site, two);
        marked(&old, "by hand");
        web_follows(&layout, Some(one), Some(two));
        assert_eq!((page(&site).as_deref(), stamped(&site), stamped(&old)), (Some("by hand"), Some(one.to_owned()), Some(two.to_owned())));
        remove(&site).unwrap();
        moved(&old, &site);
        marked(&old, "by hand");
        web_follows(&layout, None, Some(two));
        assert_eq!((page(&site).as_deref(), stamped(&site), stamped(&old)), (Some("by hand"), None, Some(two.to_owned())));
        // Never for one stamped for another (the program knowing its commit), nor when none is left without a stamp.
        remove(&site).unwrap();
        moved(&old, &site);
        stamp(&old, three);
        web_follows(&layout, Some(one), Some(two));
        assert_eq!((stamped(&site), stamped(&old)), (Some(two.to_owned()), Some(three.to_owned())));
        // Nor for one set aside long before (installed by hand, say): only for one an update's swap held aside, the last
        // held first.
        remove(&old).unwrap();
        let long_before = beside(&site, ".displaced-17");
        marked(&long_before, "long before");
        web_follows(&layout, Some(one), Some(two));
        assert_eq!((stamped(&site), page(&long_before).as_deref()), (Some(two.to_owned()), Some("long before")));
        assert!(!old.exists());
        let (earlier, later) = (beside(&site, ".held-17"), beside(&site, ".held-18"));
        marked(&earlier, "held earlier");
        marked(&later, "held later");
        web_follows(&layout, Some(one), Some(two));
        assert_eq!((page(&site).as_deref(), stamped(&old)), (Some("held later"), Some(two.to_owned())));
        assert_eq!((page(&earlier).as_deref(), page(&long_before).as_deref()), (Some("held earlier"), Some("long before")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_start_never_removes_a_web_client_and_tidies_what_swaps_left_aside_once_none_is_needed() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = crate::layout::Layout::within(root.join("data"));
        let (one, two, three) = (
            "0123456789abcdef0123456789abcdef01234567",
            "89abcdef0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210fedcba98",
        );
        let site = layout.home().join("web");
        let (old, aside, new) = (beside(&site, ".old"), beside(&site, ".rollback"), beside(&site, ".new"));
        let made = |web: &Path, commit: Option<&str>| {
            let _ = std::fs::remove_dir_all(web);
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join("index.html"), "a page").unwrap();
            if let Some(commit) = commit {
                std::fs::write(web.join(STAMP), format!("{commit}\n")).unwrap();
            }
        };
        let names = || {
            let mut left: Vec<String> = beside_web(&site)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .map(|name| if name.starts_with("web.displaced-") { "web.displaced-".to_owned() } else { name })
                .collect();
            left.sort();
            left
        };
        // The one before set beside the one in place where a third was (installed by hand, unstamped): that one is set
        // aside, never removed.
        made(&site, Some(two));
        made(&old, None);
        made(&aside, Some(one));
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((stamped(&site), stamped(&old)), (Some(two.to_owned()), Some(one.to_owned())));
        assert_eq!(names(), ["web.displaced-", "web.old"]);
        assert_eq!(displaced(&site).len(), 1);
        for place in displaced(&site) {
            assert!(stamped(&place).is_none() && reads(&place.join("index.html")).is_some());
            remove(&place).unwrap();
        }
        // The one beside is the one in place's (a copy): nothing moves.
        made(&old, Some(two));
        made(&aside, Some(one));
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((stamped(&old), stamped(&aside)), (Some(two.to_owned()), Some(one.to_owned())));
        // None in place, none stamped for the program in place (installed by hand), the one before aside: the one left
        // goes in place, by elimination (never a staging cut short), and, the only one it can be (a staging cut short
        // is none), is stamped; the one before goes beside it.
        let staging = beside(&site, ".new.part");
        remove(&site).unwrap();
        made(&old, None);
        made(&staging, None);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((stamped(&site), stamped(&old)), (Some(two.to_owned()), Some(one.to_owned())));
        assert!(stamped(&staging).is_none() && reads(&site.join("index.html")).is_some());
        // Two left unstamped (the one that goes with the program aside, where an exchange by renames left it): one goes
        // in place, and is never stamped while the other is there; the other goes beside it, then aside, the one before
        // coming beside it, so no tidying takes it for a left-over, at this start nor at any after.
        let exe = root.join("bin/polybius");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "new binary").unwrap();
        std::fs::write(beside(&exe, ".old"), "old binary").unwrap();
        write_record(&layout, &Record { previous: Some(one.to_owned()), ..Record::default() }).unwrap();
        remove(&site).unwrap();
        std::fs::rename(&old, beside(&site, ".new.rollback")).unwrap();
        made(&old, None);
        made(&aside, None);
        for _ in 0..2 {
            assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
            assert_eq!((stamped(&site), stamped(&old)), (None, Some(one.to_owned())));
            let other = displaced(&site);
            assert!(!aside.exists() && other.len() == 1);
            assert!(stamped(&other[0]).is_none() && reads(&other[0].join("index.html")).is_some());
        }
        // (Back where the exchange left it, for what follows.)
        std::fs::rename(&displaced(&site)[0], &aside).unwrap();
        // What a start set aside goes in place by elimination last; while it is there, unstamped, nothing is stamped.
        remove(&site).unwrap();
        let set_aside_before = beside(&site, ".displaced-17");
        made(&set_aside_before, None);
        web_follows(&layout, Some(two), Some(one));
        assert!(!aside.exists() && stamped(&site).is_none() && set_aside_before.exists());
        remove(&set_aside_before).unwrap();
        web_follows(&layout, Some(two), Some(one));
        assert_eq!(stamped(&site).as_deref(), Some(two));
        // A web client in place without a stamp (installed by hand), the build of the program in place beside it (a
        // web client's swap that failed kept it): the start cannot put it in place either, and stamps nothing, so the
        // build stays the only one stamped for the program in place, which the next start puts in place, the one by
        // hand set aside (the one before is beside it), never left where the next update stages.
        made(&site, None);
        made(&new, Some(two));
        let folder = site.parent().unwrap().to_owned();
        crate::rollback::tests::fail_once(&folder, "web");
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((stamped(&site), stamped(&new)), (None, Some(two.to_owned())));
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((stamped(&site), stamped(&old)), (Some(two.to_owned()), Some(one.to_owned())));
        assert!(!new.exists());
        let by_hand = displaced(&site);
        assert_eq!(by_hand.len(), 1);
        assert!(stamped(&by_hand[0]).is_none() && reads(&by_hand[0].join("index.html")).is_some());
        remove(&by_hand[0]).unwrap();
        // The same for a program that does not know its commit: the one not stamped for the program before.
        remove(&site).unwrap();
        remove(&new).unwrap();
        std::fs::rename(&old, &aside).unwrap();
        made(&old, Some(three));
        web_follows(&layout, None, Some(one));
        assert_eq!((stamped(&site), stamped(&old)), (Some(three.to_owned()), Some(one.to_owned())));
        assert!(!aside.exists());
        // Nothing for it, the one before beside it all there is: it stays there.
        remove(&site).unwrap();
        web_follows(&layout, Some(two), Some(one));
        assert!(!site.exists() && stamped(&old).as_deref() == Some(one));

        // Once all is where it belongs, what swaps left aside goes; what a staging left stays (the next one replaces it).
        made(&site, Some(two));
        let exe = root.join("bin/polybius");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "new binary").unwrap();
        std::fs::write(beside(&exe, ".old"), "old binary").unwrap();
        let left = [
            beside(&exe, ".rollback"),
            beside(&exe, ".rollback-17"),
            aside.clone(),
            beside(&site, ".rollback-17"),
            beside(&site, ".new.rollback"),
        ];
        let leave = || {
            for place in &left {
                if place.starts_with(exe.parent().unwrap()) {
                    std::fs::write(place, "a program").unwrap();
                } else {
                    made(place, Some(three));
                }
            }
            made(&new, Some(three));
        };
        let there = || left.iter().filter(|place| place.exists()).count();
        // Only those names, alone or with a moment in digits: nothing else named alike.
        let kept = [beside(&exe, ".rollback-keep"), beside(&exe, ".rollback-"), beside(&site, ".rollback-1a"), beside(&site, ".new.rollbacks")];
        for place in &kept {
            if place.starts_with(exe.parent().unwrap()) {
                std::fs::write(place, "a program").unwrap();
            } else {
                made(place, None);
            }
        }
        leave();
        // Not while something may still need them: a program left aside by an exchange, a web client out of place, a
        // program that does not know its commit, a rollback stopped in the middle.
        std::fs::write(beside(&exe, ".swap"), "a program").unwrap();
        tidy_aside(&layout, &exe, Some(two), Some(one));
        std::fs::remove_file(beside(&exe, ".swap")).unwrap();
        tidy_aside(&layout, &exe, Some(two), Some(three));
        tidy_aside(&layout, &exe, Some(one), Some(two));
        tidy_aside(&layout, &exe, None, Some(one));
        // Nor while no web client is beside the one in place, the one before known or not.
        std::fs::rename(&old, root.join("away")).unwrap();
        tidy_aside(&layout, &exe, Some(two), None);
        tidy_aside(&layout, &exe, Some(two), Some(one));
        std::fs::rename(root.join("away"), &old).unwrap();
        std::fs::create_dir_all(layout.data()).unwrap();
        std::fs::write(layout.data().join(".rollback-journal.json"), "{}").unwrap();
        tidy_aside(&layout, &exe, Some(two), Some(one));
        std::fs::remove_file(layout.data().join(".rollback-journal.json")).unwrap();
        assert_eq!(there(), left.len());
        tidy_aside(&layout, &exe, Some(two), Some(one));
        assert_eq!(there(), 0);
        assert!(new.exists() && exe.exists() && beside(&exe, ".old").exists() && old.exists() && site.exists());
        assert!(kept.iter().all(|place| place.exists()));
        // Never a web client without a stamp, though its name is one an exchange sets aside.
        let unstamped = beside(&site, ".rollback-18");
        made(&unstamped, None);
        tidy_aside(&layout, &exe, Some(two), Some(one));
        assert!(unstamped.exists());
        remove(&unstamped).unwrap();
        // The one before not known: the web client beside the one in place cannot be told for its, and what was set
        // aside beside the web client stays (it may be the one before's); beside the program, it goes.
        leave();
        tidy_aside(&layout, &exe, Some(two), None);
        let web_side = |place: &&PathBuf| !place.starts_with(exe.parent().unwrap());
        assert_eq!(there(), left.iter().filter(web_side).count());
        assert!(left.iter().filter(web_side).all(|place| place.exists()));
        // A start does it once the data is whole.
        leave();
        write_record(&layout, &Record { previous: Some(one.to_owned()), ..Record::default() }).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
        assert_eq!(there(), 0);

        // A start that sets a web client aside to put the one before beside the one in place (one installed by hand
        // was there) tidies what swaps left aside, never what it set aside itself, nor does the next start, nor the
        // next update's staging, nor its swap, which fails or goes through: the update removes it once the version it
        // installed serves.
        made(&old, None);
        made(&aside, Some(one));
        std::fs::write(beside(&exe, ".rollback-17"), "a program").unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
        assert_eq!((stamped(&site), stamped(&old)), (Some(two.to_owned()), Some(one.to_owned())));
        assert!(!beside(&exe, ".rollback-17").exists() && !aside.exists());
        let by_hand = displaced(&site);
        assert_eq!(by_hand.len(), 1);
        assert!(stamped(&by_hand[0]).is_none() && reads(&by_hand[0].join("index.html")).is_some());
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
        assert_eq!(displaced(&site), by_hand);
        let build = root.join("build");
        std::fs::create_dir_all(build.join("site")).unwrap();
        std::fs::write(build.join("polybius"), "newer binary").unwrap();
        std::fs::write(build.join("site/index.html"), "a newer page").unwrap();
        let theirs = [two.to_owned(), one.to_owned()];
        let next = || stage(&build.join("polybius"), &build.join("site"), &exe, &site, three, &theirs).unwrap();
        let staged = next();
        assert!(displaced(&site) == by_hand && !staging.exists());
        assert_eq!((stamped(&site), stamped(&old), stamped(&new)), (Some(two.to_owned()), Some(one.to_owned()), Some(three.to_owned())));
        assert!(kept.iter().all(|place| place.exists()));
        let exe_old = beside(&exe, ".old");
        let before = || (reads(&exe), reads(&exe_old), stamped(&site), stamped(&old));
        let as_before = (Some("new binary".to_owned()), Some("old binary".to_owned()), Some(two.to_owned()), Some(one.to_owned()));
        // A swap that fails: all as it was, the ones before beside the ones in place again, never removed.
        let folder = site.parent().unwrap().to_owned();
        crate::rollback::tests::fail_once(&folder, "web.old");
        assert!(staged.swap_in().is_err());
        assert_eq!(before(), as_before);
        assert!(displaced(&site) == by_hand && holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());
        // One whose web client cannot go in place, nor the program before back: the new version stays, and so does
        // what was set aside, the ones before held aside with it; undone, all is as it was.
        crate::rollback::tests::fail_once(&folder, "web.old");
        crate::rollback::tests::fail_after(exe.parent().unwrap(), "polybius", 1);
        let done = next().swap_in().unwrap();
        assert!(!done.with_web && reads(&exe).as_deref() == Some("newer binary"));
        assert!(by_hand.iter().all(|place| place.exists()));
        done.undo().unwrap();
        assert_eq!(before(), as_before);
        assert!(displaced(&site) == by_hand && holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());
        // One that goes through: what was set aside before the staging stays, and the ones before the ones that ran are
        // held aside, until the new version serves (see `started`).
        let staged = next();
        let set_aside = staged.set_aside();
        staged.swap_in().unwrap();
        assert_eq!((reads(&exe), reads(&exe_old), stamped(&site), stamped(&old)), (Some("newer binary".into()), Some("new binary".into()), Some(three.to_owned()), Some(two.to_owned())));
        assert!(!new.exists() && by_hand.iter().all(|place| place.exists() && set_aside.contains(place)));
        let holds = (holds_beside(&exe), holds_beside(&site));
        assert_eq!((holds.0.len(), holds.1.len(), displaced(&site)), (1, 1, by_hand.clone()));
        assert!(reads(&holds.0[0]).as_deref() == Some("old binary") && stamped(&holds.1[0]).as_deref() == Some(one));
        let_go(&set_aside);
        assert!(displaced(&site).is_empty() && holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());
        let left = std::fs::read_dir(&folder).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned());
        assert!(left.into_iter().all(|name| !name.ends_with(GOING)));

        // The places an update's swap holds the ones before at are its own, whether or not there was one to hold: a
        // web client a start sets aside never takes one, and the update that goes through removes only its own.
        remove(&exe_old).unwrap();
        remove(&old).unwrap();
        let staged = next();
        let set_aside = staged.set_aside();
        assert!(set_aside.iter().all(|place| place.file_name().unwrap().to_string_lossy().contains(".held-")));
        staged.swap_in().unwrap();
        assert!(holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::write(aside.join("index.html"), "kept by a start").unwrap();
        keep_web_client(&site, &aside).unwrap();
        let kept = displaced(&site);
        assert_eq!(kept.len(), 1);
        let_go(&set_aside);
        assert_eq!(reads(&kept[0].join("index.html")).as_deref(), Some("kept by a start"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_swap_never_leaves_the_program_or_its_web_client_missing_and_a_start_ends_one_stopped_half_way() {
        let root = std::env::temp_dir().join(format!("polybius-deploy-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = crate::layout::Layout::within(root.join("data"));
        let (one, two, three) = (
            "0123456789abcdef0123456789abcdef01234567",
            "89abcdef0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210fedcba98",
        );
        let stamp = |web: &Path, commit: &str| {
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join(STAMP), format!("{commit}\n")).unwrap();
        };
        let exe = root.join("bin/polybius");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let site = layout.home().join("web");
        let (exe_new, exe_old) = (beside(&exe, ".new"), beside(&exe, ".old"));
        let (site_new, site_old) = (beside(&site, ".new"), beside(&site, ".old"));
        let staged = || {
            std::fs::write(&exe_new, "new binary").unwrap();
            let _ = std::fs::remove_dir_all(&site_new);
            stamp(&site_new, two);
            Staged::at(&exe, &site, two, Vec::new())
        };
        std::fs::write(&exe, "old binary").unwrap();
        stamp(&site, one);
        assert_eq!(web(&layout), site);
        // The program and the web client in place together, each keeping the one before beside it: the program
        // before the very file (its identity kept), the new one the very file staged.
        let before = crate::rollback::Identity::of(&exe);
        let staging = staged();
        let coming = crate::rollback::Identity::of(&exe_new);
        let moment = moment_of(&staging.held[0]);
        let done = staging.swap_in().unwrap();
        // (Its undo's record names where the ones before were held, which it puts back beside the ones that ran.)
        assert_eq!(done.with_held(Record::default()).held_at, Some(moment));
        assert_eq!((reads(&exe), reads(&exe_old)), (Some("new binary".into()), Some("old binary".into())));
        assert_eq!((crate::rollback::Identity::of(&exe), crate::rollback::Identity::of(&exe_old)), (coming, before));
        assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
        assert!(!exe_new.exists() && !site_new.exists());
        // Undone (the restart failed): both as they were.
        done.undo().unwrap();
        assert_eq!((reads(&exe), served_in(&site)), (Some("old binary".into()), one.to_owned()));
        // The program's rename said to have failed, but made all the same (on a disk over the network, say): the swap
        // is done, and the program before, then its only copy, stays beside it, never removed; undone, all is as it was.
        crate::rollback::tests::made_but_fails(&exe);
        let done = staged().swap_in().unwrap();
        assert_eq!((reads(&exe), reads(&exe_old)), (Some("new binary".into()), Some("old binary".into())));
        assert_eq!(crate::rollback::Identity::of(&exe_old), before);
        assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
        done.undo().unwrap();
        assert_eq!((reads(&exe), served_in(&site), exe_old.exists()), (Some("old binary".into()), one.to_owned(), false));
        // The web client's swap fails as the one before goes beside it: its exchange undone, and the program back as
        // it was too, the copies gone.
        let folder = site.parent().unwrap().to_owned();
        crate::rollback::tests::fail(&folder, "", Some("web.old"));
        assert!(staged().swap_in().is_err());
        crate::rollback::tests::fail(&folder, "", None);
        assert_eq!((reads(&exe), served_in(&site)), (Some("old binary".into()), one.to_owned()));
        assert!(!exe_old.exists() && !exe_new.exists() && !site_new.exists());
        // Its exchange cannot be undone either (the build in place, the web client before where it was): the program
        // goes back, and so does the web client before, never removed with the copies, the build going.
        crate::rollback::tests::fail_once(&folder, "web.old");
        crate::rollback::tests::fail_once(&folder, "web.new");
        assert!(staged().swap_in().is_err());
        assert_eq!((reads(&exe), served_in(&site)), (Some("old binary".into()), one.to_owned()));
        assert!(!exe_old.exists() && !exe_new.exists() && !site_new.exists() && !site_old.exists());
        // The same, every rename beside it failing: the web client before and the build are exchanged again at once.
        crate::rollback::tests::fail(&folder, "", Some("web.old"));
        crate::rollback::tests::fail_once(&folder, "web.new");
        assert!(staged().swap_in().is_err());
        crate::rollback::tests::fail(&folder, "", None);
        assert_eq!((reads(&exe), served_in(&site)), (Some("old binary".into()), one.to_owned()));
        assert!(!exe_old.exists() && !exe_new.exists() && !site_new.exists() && !site_old.exists());
        // Nor can it be put back, at once or from beside it: it stays beside the one in place, never removed, for the
        // next start to put back.
        crate::rollback::tests::fail_after(&folder, "web.old", 0);
        crate::rollback::tests::fail_after(&folder, "web.new", 0);
        crate::rollback::tests::fail_after(&folder, "web", 1);
        crate::rollback::tests::fail_after(&folder, "web.old", 1);
        assert!(staged().swap_in().is_err());
        assert_eq!((reads(&exe), served_in(&site), served_in(&site_old)), (Some("old binary".into()), two.to_owned(), one.to_owned()));
        web_follows(&layout, Some(one), None);
        assert_eq!(served_in(&site), one);
        remove(&site_old).unwrap();
        // Nor can the program before be put back: the build stays installed, as a stop between the two leaves it, the
        // web client before beside the one in place, or the build's left for the next start to put in place.
        for undone in [false, true] {
            crate::rollback::tests::fail_once(&folder, "web.old");
            if !undone {
                crate::rollback::tests::fail_once(&folder, "web.new");
            }
            crate::rollback::tests::fail_after(exe.parent().unwrap(), "polybius", 1);
            let done = staged().swap_in().unwrap();
            assert_eq!((reads(&exe), reads(&exe_old)), (Some("new binary".into()), Some("old binary".into())));
            if undone {
                assert_eq!((served_in(&site), served_in(&site_new)), (one.to_owned(), two.to_owned()));
            } else {
                assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
                assert!(!site_new.exists());
            }
            web_follows(&layout, Some(two), Some(one));
            assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
            assert!(!site_new.exists());
            done.undo().unwrap();
            assert_eq!((reads(&exe), served_in(&site)), (Some("old binary".into()), one.to_owned()));
            remove(&site_old).unwrap();
        }
        // The same, the web client before installed by hand (no stamp), its exchange with the build failing at once:
        // the start puts the build in place, and the one before beside it, where a rollback finds it, never where the
        // next update stages (which would have removed it, its only copy).
        let page = |web: &Path| reads(&web.join("index.html"));
        let by_hand = |web: &Path| {
            let _ = std::fs::remove_dir_all(web);
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join("index.html"), "by hand").unwrap();
        };
        by_hand(&site);
        crate::rollback::tests::fail_once(&folder, "web");
        crate::rollback::tests::fail_after(exe.parent().unwrap(), "polybius", 1);
        let done = staged().swap_in().unwrap();
        assert_eq!((reads(&exe), page(&site), served_in(&site_new)), (Some("new binary".into()), Some("by hand".into()), two.to_owned()));
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((served_in(&site), page(&site_old)), (two.to_owned(), Some("by hand".into())));
        assert!(!site_new.exists() && displaced(&site).is_empty());
        done.undo().unwrap();
        assert_eq!((reads(&exe), page(&site)), (Some("old binary".into()), Some("by hand".into())));
        assert!(!site_old.exists());

        // An update's staging never removes a web client it did not stage: at `.new`, one with no stamp, or stamped for
        // the version that runs or the one before (`theirs`), goes beside the one in place, or aside if one is there.
        // A build an earlier staging left there (stamped for another) goes, and so does a staging cut short.
        let build = root.join("build");
        std::fs::create_dir_all(build.join("site")).unwrap();
        std::fs::write(build.join("polybius"), "newer binary").unwrap();
        std::fs::write(build.join("site/index.html"), "a newer page").unwrap();
        let theirs = [one.to_owned(), two.to_owned()];
        let next = || stage(&build.join("polybius"), &build.join("site"), &exe, &site, three, &theirs).unwrap();
        // (Aside, never beside the one in place, where the swap would replace it: it outlives the update.)
        by_hand(&site_new);
        let coming = next();
        let aside = displaced(&site);
        assert_eq!((aside.len(), page(&aside[0]), site_old.exists(), served_in(&site_new)), (1, Some("by hand".into()), false, three.to_owned()));
        let set_aside = coming.set_aside();
        let done = coming.swap_in().unwrap();
        let_go(&set_aside);
        assert_eq!((served_in(&site), page(&site_old), displaced(&site)), (three.to_owned(), Some("by hand".into()), aside.clone()));
        assert_eq!(page(&aside[0]).as_deref(), Some("by hand"));
        done.undo().unwrap();
        assert_eq!((reads(&exe), page(&site), site_old.exists()), (Some("old binary".into()), Some("by hand".into()), false));
        let site_part = beside(&site, ".new.part");
        by_hand(&site_part);
        let _ = next();
        assert_eq!((displaced(&site), served_in(&site_new)), (aside.clone(), three.to_owned()));
        assert!(!site_part.exists() && !site_old.exists());
        by_hand(&site_new);
        let _ = next();
        let aside = displaced(&site);
        assert_eq!(aside.len(), 2);
        assert!(aside.iter().all(|place| page(place).as_deref() == Some("by hand")) && served_in(&site_new) == three);
        // (Nor anything set aside, before it or by it: an update removes what was set aside before its staging only once
        // it went through.)
        remove(&site_new).unwrap();
        stamp(&site_new, one);
        let _ = next();
        let aside = displaced(&site);
        assert_eq!(aside.len(), 3);
        assert_eq!((served_in(&aside[2]), served_in(&site_new)), (one.to_owned(), three.to_owned()));
        for place in aside.iter().chain([&site_old, &site_new]) {
            remove(place).unwrap();
        }
        std::fs::remove_file(&exe_new).unwrap();
        remove(&site).unwrap();
        stamp(&site, one);

        // A stop after the program in place was kept beside itself, before the new one came in its place: the program
        // in place stays, and what is beside it, no version before, goes; a real version before stays.
        std::fs::hard_link(&exe, &exe_old).unwrap();
        not_beside_itself(&layout, &exe);
        assert!(!exe_old.exists() && reads(&exe).as_deref() == Some("old binary"));
        std::fs::copy(&exe, &exe_old).unwrap();
        let modified = std::fs::metadata(&exe).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&exe_old).unwrap().set_modified(modified).unwrap();
        not_beside_itself(&layout, &exe);
        assert!(!exe_old.exists(), "a copy of it, with its time, goes too");
        std::fs::write(&exe_old, "an older binary").unwrap();
        not_beside_itself(&layout, &exe);
        assert_eq!(reads(&exe_old).as_deref(), Some("an older binary"));

        // On a disk that links no file twice, the program in place is copied beside it with its time (its owner may not
        // write it), by way of a copy beside that one, renamed once it is whole; a copy that cannot be finished never
        // becomes the one before, and one a stop cut short goes at the next start.
        use std::os::unix::fs::PermissionsExt;
        let folder = exe.parent().unwrap().to_owned();
        let part = beside(&exe_old, ".part");
        std::fs::remove_file(&exe_old).unwrap();
        let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::open(&exe).unwrap().set_modified(then).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::write(&exe_new, "new binary").unwrap();
        crate::rollback::tests::fail_once(&folder, "polybius.old");
        crate::rollback::tests::fail_once(&folder, "polybius.old");
        assert!(swap_in(&exe_new, &exe).is_err());
        assert_eq!((reads(&exe), exe_old.exists(), part.exists()), (Some("old binary".into()), false, false));
        crate::rollback::tests::fail_once(&folder, "polybius.old");
        swap_in(&exe_new, &exe).unwrap();
        assert_eq!((reads(&exe), reads(&exe_old)), (Some("new binary".into()), Some("old binary".into())));
        assert_eq!(std::fs::metadata(&exe_old).unwrap().modified().unwrap(), then);
        assert_ne!(crate::rollback::Identity::of(&exe), crate::rollback::Identity::of(&exe_old));
        assert!(!part.exists());
        std::fs::write(&part, "old bin").unwrap();
        not_beside_itself(&layout, &exe);
        assert!(!part.exists() && reads(&exe_old).as_deref() == Some("old binary"));
        // A stop after an update's swap held the program before aside, before the program in place went beside it (or
        // once it was there, the very program in place, which goes): the start puts the one before back beside it, if
        // the record names where it was held. One another update held (one that failed at start, say) stays where it is.
        for kept in [false, true] {
            let [held, _] = hold_place(&exe, &site);
            hold_aside(&exe, &held).unwrap();
            assert!(!exe_old.exists() && reads(&held).as_deref() == Some("old binary"));
            if kept {
                std::fs::hard_link(&exe, &exe_old).unwrap();
            }
            not_beside_itself(&layout, &exe);
            let moment = moment_of(&held);
            write_record(&layout, &Record { held_at: Some(moment + 1), ..Record::default() }).unwrap();
            held_back(&layout, &exe);
            assert!(held.exists() && !exe_old.exists(), "held by another update");
            write_record(&layout, &Record { held_at: Some(moment), ..Record::default() }).unwrap();
            held_back(&layout, &exe);
            assert!(!held.exists() && reads(&exe_old).as_deref() == Some("old binary"));
        }
        write_record(&layout, &Record::default()).unwrap();

        // A stop after the program's swap, before the web client's: the start puts the one that comes with the
        // program in place, the one before beside it.
        let _ = staged();
        swap_in(&exe_new, &exe).unwrap();
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
        assert!(!site_new.exists());
        // A stop between the web client's exchange and the one before going beside it: the start puts it beside.
        std::fs::rename(&site_old, &site_new).unwrap();
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((served_in(&site), served_in(&site_old)), (two.to_owned(), one.to_owned()));
        assert!(!site_new.exists());
        // A newer build staged and left there (an update that stopped before its restart): not the one before, it
        // stays where it is (the next update's staging replaces it).
        stamp(&site_new, three);
        web_follows(&layout, Some(two), Some(one));
        assert_eq!((served_in(&site), served_in(&site_old), served_in(&site_new)), (two.to_owned(), one.to_owned(), three.to_owned()));

        // A stop after an update's swap held both the ones before aside, before anything went in place (both are held
        // first), or as its undo put the program before back, not yet the web client before: the start puts each back
        // beside the one in place, the web client before with no stamp too; never one stamped for the one in place, nor,
        // the one before known, for another.
        let marked = |web: &Path, text: &str| {
            let _ = std::fs::remove_dir_all(web);
            std::fs::create_dir_all(web).unwrap();
            std::fs::write(web.join("index.html"), text).unwrap();
        };
        remove(&site_new).unwrap();
        marked(&site_old, "before");
        let [held_exe, held_web] = hold_place(&exe, &site);
        hold_aside(&exe, &held_exe).unwrap();
        hold_aside(&site, &held_web).unwrap();
        assert!(!exe_old.exists() && !site_old.exists());
        write_record(&layout, &Record { held_at: Some(moment_of(&held_exe)), ..Record::default() }).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
        assert!(exe_old.exists() && page(&site_old).as_deref() == Some("before"));
        assert!(holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());
        let cases = [(two, None, false), (three, Some(one), false), (one, Some(one), true), (three, None, true)];
        for (stamped_for, previous, back) in cases {
            marked(&site_old, "before");
            let [_, held_web] = hold_place(&exe, &site);
            hold_aside(&site, &held_web).unwrap();
            stamp(&held_web, stamped_for);
            write_record(&layout, &Record { held_at: Some(moment_of(&held_web)), ..Record::default() }).unwrap();
            web_held_back(&layout, Some(two), previous);
            assert_eq!((site_old.exists(), held_web.exists()), (back, !back), "stamped {stamped_for}, before {previous:?}");
            remove(&site_old).unwrap();
            remove(&held_web).unwrap();
        }
        // A stop after the program's swap, both the ones before held aside first: the web client in place (by hand, no
        // stamp) goes beside the build's, as the program in place went beside the build; the one held stays held,
        // never beside a program it does not go with, until the update goes through.
        by_hand(&site);
        marked(&site_old, "before");
        let staging = staged();
        hold_aside(&exe, &staging.held[0]).unwrap();
        hold_aside(&site, &staging.held[1]).unwrap();
        write_record(&layout, &Record { held_at: Some(moment_of(&staging.held[0])), ..Record::default() }).unwrap();
        swap_in(&exe_new, &exe).unwrap();
        held_back(&layout, &exe);
        web_follows(&layout, Some(two), None);
        web_held_back(&layout, Some(two), None);
        assert_eq!((served_in(&site), page(&site_old)), (two.to_owned(), Some("by hand".into())));
        assert_eq!(page(&staging.held[1]).as_deref(), Some("before"));
        let_go(&staging.set_aside());
        assert!(holds_beside(&exe).is_empty() && holds_beside(&site).is_empty());

        // An undo that stopped as it exchanged the web clients, or whose exchange failed, the program before back beside
        // the one in place (its record written by the undo, naming where the update held them): the web client
        // of the version that did not serve is beside the one in place, or in place, the one before still held. The
        // start puts the one that goes with the program in place, sets the other aside, the one before known, and puts
        // back beside it the one held with the program before; never one another update held, even held later.
        for exchanged in [true, false] {
            let (current, beside_it) = if exchanged { (two, three) } else { (three, two) };
            remove(&site).unwrap();
            stamp(&site, current);
            remove(&site_old).unwrap();
            stamp(&site_old, beside_it);
            let [_, held_web] = hold_place(&exe, &site);
            marked(&held_web, "before");
            let other = beside(&site, &format!(".held-{}", moment_of(&held_web) + 1));
            marked(&other, "another's");
            let update = Record { previous: Some(two.to_owned()), held_at: Some(moment_of(&held_web)), ..Record::default() };
            let undo = Record {
                previous: Some(one.to_owned()),
                placed: crate::rollback::Identity::of(&exe),
                held_at: update.held_at,
                was: Some(Box::new(update)),
                ..Record::default()
            };
            write_record(&layout, &undo).unwrap();
            assert_eq!(recover_with(&layout, Some(&exe), Some(two), || std::io::Error::other("no restart in a test")), Ok(()));
            assert_eq!((served_in(&site), page(&site_old)), (two.to_owned(), Some("before".into())), "exchanged: {exchanged}");
            let aside = displaced(&site);
            assert_eq!((aside.len(), served_in(&aside[0])), (1, three.to_owned()));
            assert!(!held_web.exists() && page(&other).as_deref() == Some("another's"));
            for place in aside.iter().chain([&other, &site_old]) {
                remove(place).unwrap();
            }
        }
        // (The record a start keeps names where the ones before were held only when they go with its versions: what an
        // update that stopped before anything went in place held, the record it replaced coming back; never what one
        // whose version did not start held, once the start put the version before back, with what it did not.)
        let named = |held: Option<u128>, placed, was: Option<u128>| Record {
            previous: Some(one.to_owned()),
            held_at: held,
            placed,
            was: Some(Box::new(Record { previous: Some(two.to_owned()), held_at: was, ..Record::default() })),
            ..Record::default()
        };
        for (record, kept) in [
            (named(Some(5), crate::rollback::Identity::of(&exe_old), None), (Some(5), two)),
            (named(None, crate::rollback::Identity::of(&exe), Some(5)), (None, one)),
            (named(Some(5), crate::rollback::Identity::of(&exe_old), Some(4)), (Some(5), two)),
        ] {
            write_record(&layout, &record).unwrap();
            record_follows(&layout, &exe);
            let record = read_record(&layout);
            assert_eq!((record.held_at, record.previous.as_deref(), record.was.is_none()), (kept.0, Some(kept.1), true));
        }
        write_record(&layout, &Record::default()).unwrap();
        let no_restart = || std::io::Error::other("no restart in a test");
        // An undo that went through left its record naming where it held (an earlier moment, nothing left there), and
        // an update held the ones before at its own, then stopped before anything went in place: the start puts back
        // both the program and the web client the update held, by the update's moment, never the older one (both read
        // the record as the start keeps it), and the record then forgets it.
        marked(&site_old, "before");
        let program_before = reads(&exe_old);
        assert!(program_before.is_some());
        let [held_exe, held_web] = hold_place(&exe, &site);
        hold_aside(&exe, &held_exe).unwrap();
        hold_aside(&site, &held_web).unwrap();
        std::fs::write(&exe_new, "new binary").unwrap();
        let undone = Record { previous: Some(one.to_owned()), held_at: Some(moment_of(&held_exe) - 1), ..Record::default() };
        let update = Record {
            previous: Some(two.to_owned()),
            held_at: Some(moment_of(&held_exe)),
            placed: crate::rollback::Identity::of(&exe_new),
            was: Some(Box::new(undone)),
            ..Record::default()
        };
        write_record(&layout, &update).unwrap();
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), no_restart), Ok(()));
        assert_eq!((reads(&exe_old), page(&site_old)), (program_before.clone(), Some("before".into())));
        let record = read_record(&layout);
        assert_eq!((record.previous.as_deref(), record.held_at), (Some(one), None));
        // A swap that fails, the program before not put back as it fails (its rename failing too): the record written
        // back names where it is held, and the next start puts it back, then forgets it.
        let program = reads(&exe);
        let staging = staged();
        let held_exe = staging.held[0].clone();
        write_record(&layout, &Record { previous: Some(one.to_owned()), ..Record::default() }).unwrap();
        let update = Record { previous: Some(two.to_owned()), held_at: Some(moment_of(&held_exe)), ..Record::default() };
        crate::rollback::tests::fail_once(&folder, "polybius");
        crate::rollback::tests::fail_after(&folder, "polybius.old", 1);
        assert!(with_record(&layout, &update, &exe_new, || staging.swap_in()).is_err());
        assert_eq!((reads(&exe), reads(&held_exe)), (program, program_before.clone()));
        assert!(!exe_old.exists());
        assert_eq!((served_in(&site), page(&site_old)), (two.to_owned(), Some("before".into())));
        let record = read_record(&layout);
        assert_eq!((record.previous.as_deref(), record.held_at), (Some(one), Some(moment_of(&held_exe))));
        assert_eq!(recover_with(&layout, Some(&exe), Some(two), no_restart), Ok(()));
        assert_eq!((reads(&exe_old), read_record(&layout).held_at), (program_before, None));
        assert!(holds_beside(&exe).is_empty());
        write_record(&layout, &Record::default()).unwrap();

        // What goes is renamed first: a removal cut short by a stop leaves it under a name no start takes for a web
        // client, even with none in place, and the next start finishes it; one left there keeps no other from going.
        for place in [&site, &site_old] {
            remove(place).unwrap();
        }
        let going = beside(&beside(&site, ".held-17"), GOING);
        marked(&going, "in part");
        assert!(beside_web(&site).is_empty() && by_elimination(&site, None, None).is_none());
        gone(&site);
        assert!(!going.exists());
        let next = beside(&site, ".held-18");
        marked(&next, "held");
        marked(&beside(&next, GOING), "in part");
        let_go(std::slice::from_ref(&next));
        assert!(!next.exists() && !beside(&next, GOING).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_version_just_installed_that_cannot_be_put_back_leaves_the_data_to_the_version_before() {
        let _update = one_update_at_a_time().await;
        let (root, layout, exe) = just_installed("cannot-back", true);
        let accounts = layout.data().join(crate::accounts::FILE);
        // The version before is in place, its data put back; the restart fails, and the version just installed is gone
        // from beside it, so it cannot come back.
        let problem = recover_with(&layout, Some(&exe), None, || {
            std::fs::remove_file(beside(&exe, ".old")).unwrap();
            std::io::Error::other("no restart in a test")
        })
        .unwrap_err();
        assert!(problem.contains("could not be put back in place"), "{problem}");
        assert!(std::fs::read_to_string(layout.update_log()).unwrap().contains(&problem));
        // The data stays as the version in place needs, its journal kept: the next start, that version's, finishes it.
        assert_eq!((reads(&exe), reads(&accounts)), (Some("old binary".into()), Some("accounts then".into())));
        assert!(crate::rollback::journaled(layout.data()));
        let said = recover_data_with(&layout, Some(&exe), crate::rollback::By::Start).unwrap().unwrap();
        assert!(said.contains("is finished"), "{said}");
        assert!(!crate::rollback::journaled(layout.data()));
        assert_eq!(reads(&accounts).as_deref(), Some("accounts then"));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A workspace (`name` naming it) whose update kept a backup, an attachment added since: what a rollback of it
    /// needs, its plan going between this program and another (see `between_programs`). Answers the state, its data
    /// folder, where its backups go, the attachment and the plan.
    async fn rolled_back_later(name: &str) -> (AppState, PathBuf, PathBuf, PathBuf, crate::rollback::Plan) {
        let (state, data, _) = crate::agent_tools::tests::workspace(name).await;
        let place = data.with_extension("backups");
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        crate::backups::set(&state, Some(&place.to_string_lossy()), None).await.unwrap();
        std::fs::create_dir_all(state.layout.files()).unwrap();
        let backup = back_up_for_rollback(&state, &BackupPlace { folder: place.clone(), keep: 14 }, None).await.unwrap();
        write_record(&state.layout, &Record { previous: None, backup: Some(backup), restart: None, last: None, ..Record::default() }).unwrap();
        let added = state.layout.files().join("2");
        std::fs::write(&added, "after").unwrap();
        let plan = rollback_plan(&state, &read_record(&state.layout)).await.unwrap().unwrap();
        let plan = between_programs(plan, &data.with_extension("program-before"), None);
        (state, data, place, added, plan)
    }

    /// Removes what `rolled_back_later` made.
    fn rolled_back_gone(state: AppState, data: &Path, place: &Path) {
        drop(state);
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(place);
        let _ = std::fs::remove_file(data.with_extension("program-before"));
        let _ = std::fs::remove_file(data.with_extension("program-elsewhere"));
    }

    #[tokio::test]
    async fn a_rollback_whose_version_that_ran_cannot_come_back_keeps_its_data_forward_and_stops() {
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let _update = one_update_at_a_time().await;
        let (state, data, place, added, plan) = rolled_back_later("rollback-unback").await;
        let wait = crate::work::tests::quick_wait(|_| false, Duration::from_secs(5));
        // The restart fails, and the version that ran cannot be put back in place.
        let unrestarted = restart_with(
            &state,
            &wait,
            |_| {},
            Data::PutBack(&plan),
            |_| Ok(|| Err("a failure made for a test".to_owned())),
            || std::io::Error::other("no restart in a test"),
        )
        .await;
        assert!(unrestarted.swapped);
        assert_eq!(unrestarted.halt, Some(Halt::Program("a failure made for a test".into())));
        // The data stays as the version in place needs, nothing writing until the caller stops the process, and the
        // journal stays for the next start.
        assert!(!added.exists());
        assert!(unrestarted.holding.is_some() && crate::work::paused());
        assert!(crate::rollback::journaled(state.layout.data()));
        drop(unrestarted);
        // (The version that ran in place after all, at the next start: the rollback undone.)
        let said = crate::rollback::recover(state.layout.data(), std::env::current_exe().ok().as_deref(), crate::rollback::By::Start);
        assert!(said.unwrap().unwrap().contains("is undone"));
        assert_eq!(std::fs::read_to_string(&added).unwrap(), "after");
        rolled_back_gone(state, &data, &place);
    }

    #[tokio::test]
    async fn a_rollback_whose_swap_fails_under_another_program_keeps_its_data_forward_and_stops() {
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let _update = one_update_at_a_time().await;
        let (state, data, place, added, plan) = rolled_back_later("rollback-elsewhere").await;
        let wait = crate::work::tests::quick_wait(|_| false, Duration::from_secs(5));
        // The swap fails, and the program in place is not the version the rollback began from (another put in place
        // meanwhile): the data stays as it was put back, never undone under a program it is not for.
        let elsewhere = data.with_extension("program-elsewhere");
        std::fs::write(&elsewhere, "another program").unwrap();
        let plan = between_programs(plan, &data.with_extension("program-before"), Some(&elsewhere));
        let unrestarted = restart_with(
            &state,
            &wait,
            |_| {},
            Data::PutBack(&plan),
            |_| Err::<fn() -> Result<(), String>, _>("the swap failed in a test".to_owned()),
            || panic!("no restart: the swap failed"),
        )
        .await;
        assert!(!unrestarted.swapped);
        let Some(Halt::Program(why)) = unrestarted.halt.clone() else { panic!("{:?}", unrestarted.halt) };
        assert!(why.contains("not the version the data before the rollback is for"), "{why}");
        assert!(!added.exists() && crate::rollback::journaled(state.layout.data()));
        drop(unrestarted);
        // (That version's next start undoes it.)
        let said = crate::rollback::recover(state.layout.data(), Some(&elsewhere), crate::rollback::By::Start);
        assert!(said.unwrap().unwrap().contains("is undone"));
        assert_eq!(std::fs::read_to_string(&added).unwrap(), "after");
        rolled_back_gone(state, &data, &place);
    }

    #[tokio::test]
    async fn a_rollback_whose_journal_cannot_be_written_again_keeps_the_version_it_brought_back() {
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let _update = one_update_at_a_time().await;
        let (state, data, place, added, plan) = rolled_back_later("rollback-unjournaled").await;
        let wait = crate::work::tests::quick_wait(|_| false, Duration::from_secs(5));
        // The restart fails, and the journal cannot be written again: the version the rollback brought back stays in
        // place (its data is), the version that ran never comes back over it.
        let came_back = std::cell::Cell::new(false);
        let unrestarted = restart_with(
            &state,
            &wait,
            |_| {},
            Data::PutBack(&plan),
            |_| {
                Ok(|| {
                    came_back.set(true);
                    Ok(())
                })
            },
            || {
                crate::rollback::tests::fail(state.layout.data(), "", Some(".rollback-journal.json"));
                std::io::Error::other("no restart in a test")
            },
        )
        .await;
        crate::rollback::tests::fail(state.layout.data(), "", None);
        assert!(unrestarted.swapped && !came_back.get());
        let Some(Halt::Program(why)) = unrestarted.halt.clone() else { panic!("{:?}", unrestarted.halt) };
        assert!(why.contains("journal could not be written again"), "{why}");
        assert!(!added.exists(), "the data stays as the version in place needs");
        drop(unrestarted);
        rolled_back_gone(state, &data, &place);
    }

    #[tokio::test]
    async fn a_rollback_whose_data_cannot_be_put_back_nor_as_it_was_keeps_everything_held() {
        let _one = crate::work::tests::one_restart_at_a_time().await;
        let _update = one_update_at_a_time().await;
        let (state, data, _) = crate::agent_tools::tests::workspace("rollback-half").await;
        let place = data.with_extension("backups");
        let _ = std::fs::remove_dir_all(&place);
        std::fs::create_dir_all(&place).unwrap();
        crate::backups::set(&state, Some(&place.to_string_lossy()), None).await.unwrap();
        std::fs::create_dir_all(state.layout.files()).unwrap();
        let backup = back_up_for_rollback(&state, &BackupPlace { folder: place.clone(), keep: 14 }, None).await.unwrap();
        write_record(&state.layout, &Record { previous: None, backup: Some(backup), restart: None, last: None, ..Record::default() }).unwrap();
        std::fs::write(state.layout.files().join("2"), "after").unwrap();
        let plan = rollback_plan(&state, &read_record(&state.layout)).await.unwrap().unwrap();
        let plan = between_programs(plan, &data.with_extension("program-before"), None);
        // A rename fails as the data is put back (the attachment added since, going aside), and another as it is put
        // back as it was (the accounts).
        let added = state.layout.files().join("2");
        let added = added.strip_prefix(state.layout.data()).unwrap().to_string_lossy().into_owned();
        crate::rollback::tests::fail(state.layout.data(), ".rolled-back-", Some(&added));
        crate::rollback::tests::fail(state.layout.data(), "", Some(crate::accounts::FILE));
        let wait = crate::work::tests::quick_wait(|_| false, Duration::from_secs(5));
        let mut put_in_place = false;
        let unrestarted = restart_with(
            &state,
            &wait,
            |_| {},
            Data::PutBack(&plan),
            |_| {
                put_in_place = true;
                Ok(|| Ok(()))
            },
            || panic!("no restart: the data could not be put back"),
        )
        .await;
        crate::rollback::tests::fail(state.layout.data(), "", None);
        assert!(!put_in_place && !unrestarted.swapped);
        let Some(Halt::Data(left)) = unrestarted.halt.clone() else { panic!("{:?}", unrestarted.halt) };
        assert!(left.contains("could not all be put back"), "{left}");
        // Nothing writes any more until the caller stops the process: the agent's work stays paused, the databases
        // held; the journal stays for the next start, which puts the rest back.
        assert!(unrestarted.holding.is_some() && crate::work::paused());
        assert!(state.writes.try_lock().is_err());
        assert!(crate::rollback::journaled(state.layout.data()));
        drop(unrestarted);
        assert!(!crate::work::paused());
        assert!(crate::rollback::recover(state.layout.data(), std::env::current_exe().ok().as_deref(), crate::rollback::By::Start).unwrap().unwrap().contains("is undone"));
        assert_eq!(std::fs::read_to_string(state.layout.files().join("2")).unwrap(), "after");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&place);
        let _ = std::fs::remove_file(data.with_extension("program-before"));
    }

    #[test]
    fn a_program_put_back_comes_with_its_record_and_without_it_the_record_stays() {
        let (root, layout, exe) = just_installed("put-back", true);
        let kept = |layout: &crate::layout::Layout| read_record(layout).restart.map(|r| r.why);
        let back = Record { restart: Some(Restart { why: Why::Recovery, ..read_record(&layout).restart.unwrap() }), ..read_record(&layout) };
        // Nothing beside it to exchange with: the program and its record as they were.
        std::fs::rename(beside(&exe, ".old"), root.join("elsewhere")).unwrap();
        assert!(put_back_program(&layout, &exe, None, &back).unwrap_err().contains("could not be put back"));
        assert!(reads(&exe).as_deref() == Some("new binary") && kept(&layout) == Some(Why::Update));
        // Put back: the record first, then the program.
        std::fs::rename(root.join("elsewhere"), beside(&exe, ".old")).unwrap();
        put_back_program(&layout, &exe, None, &back).unwrap();
        assert!(reads(&exe).as_deref() == Some("old binary") && kept(&layout) == Some(Why::Recovery));
        // The record that cannot be written: the program stays.
        let record = layout.update_record();
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir_all(record.join("in the way")).unwrap();
        assert!(put_back_program(&layout, &exe, None, &back).unwrap_err().contains("record could not be written"));
        assert_eq!(reads(&exe).as_deref(), Some("old binary"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_record_naming_no_program_rolls_back_only_the_program_built_from_its_commit() {
        let _update = one_update_at_a_time().await;
        let no_restart = || std::io::Error::other("no restart in a test");
        let unnamed = |layout: &crate::layout::Layout| {
            let mut record = read_record(layout);
            record.restart.as_mut().unwrap().program = None;
            write_record(layout, &record).unwrap();
        };
        // A program that does not know its commit, or knows another: not the one installed, its start only counted.
        for commit in [None, Some("fedcba9876543210fedcba9876543210fedcba98")] {
            let (root, layout, exe) = just_installed("unnamed", true);
            unnamed(&layout);
            assert_eq!(recover_with(&layout, Some(&exe), commit, no_restart), Ok(()));
            assert_eq!(reads(&exe).as_deref(), Some("new binary"));
            assert!(read_record(&layout).restart.is_some_and(|r| r.why == Why::Update && r.starts == 2));
            let _ = std::fs::remove_dir_all(&root);
        }
        // The one built from it: it did not start, and the version before comes back.
        let (root, layout, exe) = just_installed("unnamed", true);
        unnamed(&layout);
        let mut at_exec = None;
        let done = recover_with(&layout, Some(&exe), Some("89abcdef0123456789abcdef0123456789abcdef"), || {
            at_exec = reads(&exe);
            no_restart()
        });
        assert_eq!(done, Ok(()));
        assert_eq!(at_exec.as_deref(), Some("old binary"));
        set_phase(UpdateState::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn restarts_say_what_they_brought() {
        let (one, two) = ("0123456789abcdef0123456789abcdef01234567", "89abcdef0123456789abcdef0123456789abcdef");
        let restart = |why, commit: Option<&str>, failed: Option<&str>, followed: Option<&str>| Restart {
            why,
            commit: commit.map(str::to_owned),
            followed: followed.map(str::to_owned),
            failed: failed.map(str::to_owned),
            by: 1,
            starts: 0,
            asked_by: None,
            by_itself: false,
            program: None,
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
