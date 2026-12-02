//! What goes on for an agent between its turns, and tells it when something happens, so it never has to poll: its jobs
//! and its watches.
//!
//! - A job (`job`) is a long command the agent starts from a session: it runs in the same container as that session's
//!   work (its view, its rights, the graphics cards if it has them; see `work::job_jail`), at the lowest priority, held by a
//!   keeper of its own apart from the server (see `keeper`), so it lives on when the session's process ends or is cut,
//!   and through the server's restarts. Its output goes to a log in the agent's own files (`~/tmp/jobs/<id>.log`). When
//!   it ends, the agent's session is told (its exit code and the log's last lines), as in the place it was started
//!   from, woken if it is idle. It runs 24 hours at most unless the agent says otherwise (7 days
//!   at most), and the agent stops it (`jobs`), or the admin does, with all of the agent's work.
//! - A watch (`watch`) waits for a path its container shows to appear, change, disappear or contain a text; when it
//!   does, the session in the place it was set from is told, as for a job. It is looked at every few seconds by the
//!   server (the path as the server has it, never through a link out of the folder bound), fires once, and ends unfired
//!   after its time (24 hours unless the agent says otherwise), its session woken to be told so.
//!
//! Both are kept in the workspace's database (`agent_jobs`, migration 42), so the server back from a restart takes them
//! again: a job's keeper says how it ended if it did meanwhile.
//!
//! When the agent no longer works in a channel (taken out of it, or the channel archived or deleted), its jobs and
//! watches set there end, and so do those working in the channel's folders wherever they were set (see `stop_in`): a
//! job by the folder it was started in, a watch by the path it looks at. A known limit: a job started in another folder
//! whose command goes into the channel's (`cd` into it) is not told by its folder; what its container shows of the
//! channel is taken away all the same (see `withdraw`), and only what it already holds open there stays in its reach
//! until it ends.

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use polybius_protocol::{Id, User};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{AppState, agent_tools::Caller, jobs::Place};

/// The script a job's container runs: in its folder (`$1`), its output to its log (`$2`), its command (`$3`) through
/// bash if there is one, at the lowest priority.
const SCRIPT: &str = "cd -- \"$1\" || exit 126\nexec >>\"$2\" 2>&1 </dev/null\nif command -v bash >/dev/null 2>&1; then exec nice -n 19 bash -c \"$3\"; fi\nexec nice -n 19 sh -c \"$3\"\n";
/// The jobs' program's arguments (`sh` runs them), before the folder, the log and the command.
pub const SCRIPT_ARGS: [&str; 3] = ["-c", SCRIPT, "polybius-job"];

/// How long a job runs, or a watch waits, unless the agent says: 24 hours; and 7 days at most.
const HOURS_DEFAULT: f64 = 24.0;
const HOURS_MAX: f64 = 7.0 * 24.0;
/// How many jobs an agent runs at once, and how many watches it sets, at most.
const JOBS_AT_MOST: usize = 8;
const WATCHES_AT_MOST: usize = 32;
/// How often the watches are looked at.
const POLL: Duration = Duration::from_secs(5);
/// How much of a job's log its end tells: its last lines, and characters, at most.
const LOG_LINES: usize = 20;
const LOG_CHARS: usize = 3000;
/// How much of a file's end a watch for a text reads.
const CONTAINS_TAIL: u64 = 1 << 20;
/// How long ended jobs and watches are still listed.
const LISTED_FOR: i64 = 24 * 3600 * 1000;
/// The longest command and text kept.
const COMMAND_AT_MOST: usize = 8000;
const TEXT_AT_MOST: usize = 500;

/// What runs the agent's jobs from a piece of work, and what its container shows (see `work::job_jail`): kept with its
/// session's tools, through restarts too.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jail {
    program: String,
    args: Vec<String>,
    /// Each folder or file bound: where the container shows it, and where it is on the server.
    binds: Vec<(PathBuf, PathBuf)>,
    /// What is hidden in the server folders bound.
    masks: Vec<PathBuf>,
    /// The agent's home there.
    home: PathBuf,
    /// What is never watched there: Claude Code's own folder.
    hidden: Vec<PathBuf>,
}

impl Jail {
    /// What `command` runs (the container's, running the jobs' script), as `view` shows the agent's folders. None if any
    /// of it is not text.
    pub fn of(command: &tokio::process::Command, view: &crate::work::view::View) -> Option<Jail> {
        let std = command.as_std();
        let program = std.get_program().to_str()?.to_owned();
        let args = std.get_args().map(|a| a.to_str().map(str::to_owned)).collect::<Option<Vec<_>>>()?;
        Some(Jail {
            program,
            args,
            binds: view.binds().iter().map(|b| (b.container.clone(), b.host.clone())).collect(),
            masks: view.masks().to_vec(),
            home: view.home().to_owned(),
            hidden: vec![view.config().to_owned()],
        })
    }

    /// What it binds, as the server has it.
    pub fn hosts(&self) -> impl Iterator<Item = &PathBuf> {
        self.binds.iter().map(|(_, host)| host)
    }

    /// The jail without what it binds from `folders` on the server, or from within them: what a channel the agent no
    /// longer works in showed (its folder, see `withdraw::of_channel`), whatever the container names it, so a job
    /// started from now on never has it, nor may a watch look there.
    pub fn without(&self, folders: &[PathBuf]) -> Jail {
        const BINDS: [&str; 5] = ["--bind", "--ro-bind", "--dev-bind", "--bind-try", "--ro-bind-try"];
        let mut args = Vec::with_capacity(self.args.len());
        let mut rest = self.args.iter();
        while let Some(arg) = rest.next() {
            if BINDS.contains(&arg.as_str()) {
                let (host, container) = (rest.next(), rest.next());
                if host.is_some_and(|h| crate::withdraw::among(Path::new(h), folders)) {
                    continue;
                }
                args.extend([Some(arg), host, container].into_iter().flatten().cloned());
            } else {
                args.push(arg.clone());
            }
        }
        let binds = self.binds.iter().filter(|(_, host)| !crate::withdraw::among(host, folders)).cloned().collect();
        Jail { args, binds, ..self.clone() }
    }

    /// A path the agent names, as its container shows it: absolute, from its working folder, or from `~`; no `..`.
    fn shown(&self, given: &str) -> Result<PathBuf, String> {
        let given = given.trim();
        if given.is_empty() {
            return Err("Name a path.".into());
        }
        let full = match given.strip_prefix("~/") {
            _ if given == "~" => self.home.clone(),
            Some(rest) => self.home.join(rest),
            None => Path::new(crate::work::view::WORKSPACE).join(given),
        };
        let mut path = PathBuf::new();
        for part in full.components() {
            match part {
                Component::RootDir | Component::Normal(_) => path.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::Prefix(_) => return Err("Name the path without `..`.".into()),
            }
        }
        Ok(path)
    }

    /// Where a path its container shows is on the server, with the folder (or file) bound it lies in there: none outside
    /// what it shows, in what is hidden, or in Claude Code's own folder.
    fn host_of(&self, shown: &Path) -> Option<(PathBuf, PathBuf)> {
        if self.masks.iter().chain(&self.hidden).any(|hidden| shown.starts_with(hidden)) {
            return None;
        }
        let (container, host) =
            self.binds.iter().filter(|(c, _)| shown.starts_with(c)).max_by_key(|(c, _)| c.components().count())?;
        let rest = shown.strip_prefix(container).ok()?;
        let path = if rest.as_os_str().is_empty() { host.clone() } else { host.join(rest) };
        Some((path, host.clone()))
    }

    /// The command that runs `command` in the container, in `folder`, its output to `log` (both as it shows them).
    fn command(&self, folder: &Path, log: &Path, command: &str) -> tokio::process::Command {
        let mut run = tokio::process::Command::new(&self.program);
        run.args(&self.args).arg(folder).arg(log).arg(command);
        run
    }
}

/// What a watch waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Until {
    Appears,
    Changes,
    Disappears,
    Contains,
}

impl Until {
    fn named(name: &str) -> Option<Until> {
        Some(match name {
            "appears" => Until::Appears,
            "changes" => Until::Changes,
            "disappears" => Until::Disappears,
            "contains" => Until::Contains,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Until::Appears => "appears",
            Until::Changes => "changes",
            Until::Disappears => "disappears",
            Until::Contains => "contains",
        }
    }
}

/// A path's state as a watch compares it: whether it is a folder, its length and when it was last changed (a folder's
/// changes when what it holds does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    dir: bool,
    len: u64,
    secs: i64,
    nanos: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JobSpec {
    command: String,
    /// What it is for, in the agent's words.
    purpose: String,
    /// Its folder and its log, as the container shows them, and the log on the server.
    folder: PathBuf,
    /// Its folder on the server, where the container binds it (see `stop_in`). None where it binds none, or for a job
    /// set before this was kept.
    #[serde(default)]
    folder_host: Option<PathBuf>,
    log: PathBuf,
    log_host: PathBuf,
    /// The folder bound the log lies in, on the server.
    log_root: PathBuf,
    /// Its keeper's socket.
    socket: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WatchSpec {
    /// The path as the container shows it, on the server, and the folder (or file) bound it lies in there.
    path: PathBuf,
    host: PathBuf,
    root: PathBuf,
    until: Until,
    text: Option<String>,
    /// What it is for, in the agent's words, given back when it fires.
    note: Option<String>,
    /// Its state when the watch was set (none: not there).
    baseline: Option<Stamp>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Spec {
    Job(JobSpec),
    Watch(WatchSpec),
}

impl Spec {
    fn kind(&self) -> &'static str {
        match self {
            Spec::Job(_) => "job",
            Spec::Watch(_) => "watch",
        }
    }

    fn read(kind: &str, json: &str) -> Option<Spec> {
        match kind {
            "job" => serde_json::from_str(json).ok().map(Spec::Job),
            "watch" => serde_json::from_str(json).ok().map(Spec::Watch),
            _ => None,
        }
    }
}

/// A job or a watch, as kept.
#[derive(Clone, Debug)]
struct Standing {
    id: i64,
    agent: Id,
    place: Place,
    asker: Id,
    /// The request it was set for (its message), if a request was named or open: the turn its end begins follows it
    /// up (see `agent_tools::for_request`).
    request: Option<Id>,
    spec: Spec,
    started_at: i64,
    ends_at: i64,
    ended_at: Option<i64>,
    outcome: Option<String>,
}

impl Standing {
    /// Whether it works in `folders` (on the server): a job's folder, or what a watch looks at. A job set before its
    /// folder on the server was kept has it worked out through `jail` (its session's, as its container shows its
    /// folders), and with none is told only by where it was set.
    fn lies_in(&self, folders: &[PathBuf], jail: Option<&Jail>) -> bool {
        match &self.spec {
            Spec::Job(job) => {
                let host = job.folder_host.clone().or_else(|| Some(jail?.host_of(&job.folder)?.0));
                host.is_some_and(|host| crate::withdraw::among(&host, folders))
            }
            Spec::Watch(watch) => crate::withdraw::among(&watch.host, folders),
        }
    }
}

/// The processes the agent `agent`'s jobs going on in this server run their containers under (their keepers'): what is
/// bound into them may be taken away at once (see `withdraw`).
pub fn containers_of(agent: Id) -> Vec<crate::processes::Held> {
    let mut held = Vec::new();
    for ((_, id), job) in live().iter().filter(|((of, _), _)| *of == agent) {
        let Some(input) = &job.input else { continue };
        match input.process() {
            Some(process) => held.push(process),
            None => tracing::warn!("Agent {agent}'s job {id} has no keeper held: nothing can be taken from its container"),
        }
    }
    held
}

/// Takes `folders` away from the containers of the agent `agent`'s jobs at once (see `withdraw`): a job whose container
/// they cannot be taken from (its keeper not held, or the withdraw failed) is stopped (`why`), never left with them.
/// Answers how many were stopped. (As the server starts, once the jobs open then are taken back, none missed: see
/// `taken_back`.)
pub async fn withdraw_from_jobs(agent: Id, folders: &[PathBuf], why: &str) -> usize {
    taken_back().await;
    let jobs: Vec<(i64, Option<crate::processes::Held>)> = live()
        .iter()
        .filter(|((of, _), _)| *of == agent)
        .filter_map(|((_, id), job)| Some((*id, job.input.as_ref()?.process())))
        .collect();
    let mut failed = Vec::new();
    for (id, held) in jobs {
        let problem = match held {
            None => "its keeper is not held".to_owned(),
            Some(held) => match crate::withdraw::withdraw(held, folders.to_vec()).await {
                Ok(_) => continue,
                Err(problem) => problem,
            },
        };
        tracing::error!("Agent {agent}'s job {id} is stopped: what was taken from it could not be ({problem})");
        failed.push(id);
    }
    if failed.is_empty() {
        return 0;
    }
    stop_where(agent, |standing| failed.contains(&standing.id), why)
}

/// A job or a watch going on in this server, by its agent and its id.
struct Live {
    state: AppState,
    standing: Standing,
    /// A job's way to its keeper.
    input: Option<crate::keeper::Input>,
    /// Why a job is being stopped (it is said when it ends), and whether the agent is to be woken for it.
    stopping: Option<(String, bool)>,
    /// A watch's path as last looked at (for a text: the file read then).
    seen: Option<Option<Stamp>>,
}

static LIVE: LazyLock<Mutex<HashMap<(Id, i64), Live>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many workspaces' jobs, open as the server started, are still being taken back (see `start`).
static TAKING_BACK: LazyLock<tokio::sync::watch::Sender<usize>> = LazyLock::new(|| tokio::sync::watch::Sender::new(0));

/// One workspace's jobs being taken back as the server starts, until it is dropped (its task ended, however it did).
struct TakingBack;

impl TakingBack {
    fn begin() -> TakingBack {
        TAKING_BACK.send_modify(|taking| *taking += 1);
        TakingBack
    }
}

impl Drop for TakingBack {
    fn drop(&mut self) {
        TAKING_BACK.send_modify(|taking| *taking = taking.saturating_sub(1));
    }
}

/// Once every job open as the server started is live again (its keeper reached), or known lost: what is taken from an
/// agent's jobs then reaches them all (see `withdraw_from_jobs`). Never endless: each keeper is waited for at most
/// `REACH`, all at once.
pub async fn taken_back() {
    let _ = TAKING_BACK.subscribe().wait_for(|taking| *taking == 0).await;
}

/// How long a job's keeper is waited for, as the job is followed (see `join_job`).
const REACH: Duration = Duration::from_secs(10);

fn live() -> MutexGuard<'static, HashMap<(Id, i64), Live>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

// Kept in the database.

async fn insert(state: &AppState, caller: &Caller, place: Place, spec: &Spec, ends_at: i64) -> Result<i64, String> {
    let json = serde_json::to_string(spec).map_err(|e| e.to_string())?;
    let conn = state.db.conn().await;
    let (agent, asker, request) = (caller.agent.id, caller.asker.id, caller.request);
    conn.execute(
        "INSERT INTO agent_jobs (agent_id, channel_id, thread_root, asker_id, kind, spec, started_at, ends_at, request_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        (agent, place.0, place.1.unwrap_or(0), asker, spec.kind(), json.as_str(), crate::db::now(), ends_at, request),
    )
    .await
    .map_err(|e| format!("Polybius could not keep it ({e})."))?;
    Ok(conn.last_insert_rowid())
}

async fn rewrite(state: &AppState, id: i64, spec: &Spec) {
    let Ok(json) = serde_json::to_string(spec) else { return };
    let conn = state.db.conn().await;
    if let Err(e) = conn.execute("UPDATE agent_jobs SET spec = ?1 WHERE id = ?2", (json.as_str(), id)).await {
        tracing::warn!("Could not keep job {id}: {e}");
    }
}

async fn end_row(state: &AppState, id: i64, outcome: &str) {
    let conn = state.db.conn().await;
    let ended =
        conn.execute("UPDATE agent_jobs SET ended_at = ?1, outcome = ?2 WHERE id = ?3", (crate::db::now(), outcome, id)).await;
    if let Err(e) = ended {
        tracing::warn!("Could not mark job {id} ended: {e}");
    }
}

/// The rows `filter` (a condition, its parameter the agent's id, or none) gives.
async fn rows(state: &AppState, filter: &str, agent: Option<Id>) -> Vec<Standing> {
    let conn = state.db.conn().await;
    let sql = format!(
        "SELECT id, agent_id, channel_id, thread_root, asker_id, kind, spec, started_at, ends_at, ended_at, outcome,
         request_id FROM agent_jobs WHERE {filter} ORDER BY id"
    );
    let read = async {
        let mut found = Vec::new();
        let mut rows = match agent {
            Some(agent) => conn.query(&sql, [agent]).await?,
            None => conn.query(&sql, ()).await?,
        };
        while let Some(row) = rows.next().await? {
            let kind: String = row.get(5)?;
            let spec: String = row.get(6)?;
            let Some(spec) = Spec::read(&kind, &spec) else { continue };
            let thread: Id = row.get(3)?;
            found.push(Standing {
                id: row.get(0)?,
                agent: row.get(1)?,
                place: (row.get(2)?, (thread != 0).then_some(thread)),
                asker: row.get(4)?,
                request: row.get(11)?,
                spec,
                started_at: row.get(7)?,
                ends_at: row.get(8)?,
                ended_at: row.get(9)?,
                outcome: row.get(10)?,
            });
        }
        Ok::<_, turso::Error>(found)
    };
    read.await.unwrap_or_else(|e| {
        tracing::warn!("The agents' jobs could not be read: {e}");
        Vec::new()
    })
}

// Paths, as the server reads them.

/// Whether `host` lies in `root` (a folder bound into the container) on the disk: the deepest folder of it that is
/// there, links followed, is in `root`'s real place. (So a link the agent made never leads a watch, or a log read, out
/// of what its container shows.)
fn within(host: &Path, root: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else { return false };
    if host == root {
        return true;
    }
    let mut at = host.parent();
    while let Some(folder) = at {
        if let Ok(real) = std::fs::canonicalize(folder) {
            return real.starts_with(&root);
        }
        at = folder.parent();
    }
    false
}

/// A path's state, never through a link at its end; none when it is not there (or lies out of `root`).
fn stamp(host: &Path, root: &Path) -> Option<Stamp> {
    if !within(host, root) {
        return None;
    }
    let meta = std::fs::symlink_metadata(host).ok()?;
    use std::os::unix::fs::MetadataExt;
    Some(Stamp {
        dir: meta.is_dir(),
        len: meta.len(),
        secs: meta.mtime(),
        nanos: u32::try_from(meta.mtime_nsec()).unwrap_or(0),
    })
}

/// The end of a file (`at_most` bytes), never through a link, nor from anything but a file; none if it cannot be read.
fn tail(host: &Path, root: &Path, at_most: u64) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    if !within(host, root) {
        return None;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(host)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let from = meta.len().saturating_sub(at_most);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(at_most).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// A log's last lines, as a job's end tells them.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(LOG_LINES)..].join("\n");
    let count = kept.chars().count();
    if count > LOG_CHARS { kept.chars().skip(count - LOG_CHARS).collect() } else { kept }
}

/// A length of time, as the agent is told (`1 h 12 min`, `40 s`).
fn lasted(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        s => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    }
}

/// How many hours the agent asked for (`hours`), within the limits.
fn hours_in(arguments: &Value) -> Result<f64, String> {
    match arguments.get("hours").filter(|h| !h.is_null()) {
        None => Ok(HOURS_DEFAULT),
        Some(hours) => match hours.as_f64() {
            Some(h) if h > 0.0 && h <= HOURS_MAX => Ok(h),
            _ => Err(format!("`hours` is a number of hours, more than 0 and {HOURS_MAX} at most.")),
        },
    }
}

fn hours_ms(hours: f64) -> i64 {
    // (Within the limits: 7 days at most.)
    #[allow(clippy::cast_possible_truncation)]
    let ms = (hours * 3_600_000.0) as i64;
    ms
}

fn jail_of(calls: &crate::agent_tools::Calls) -> Result<std::sync::Arc<Jail>, String> {
    calls.jail().ok_or_else(|| "Jobs and watches need a session working in its container: this one has none.".into())
}

/// What `jail` (read as a job or a watch was being set) bound of the channels' folders (`channels`, see
/// `layout::channels`), on the server, that what runs the agent's jobs now (`calls`) no longer does: a channel taken
/// from it meanwhile (see `work::withdraw_channel`, which narrows what runs the jobs before it looks at their
/// containers). Its other binds (its session's own folders, what it masks) may differ in a container made anew, and are
/// never counted. Read once the job or watch is in `live()`: so whichever comes first, the one that comes second sees
/// the other, and nothing set while a channel is taken away keeps it.
fn taken_since(jail: &std::sync::Arc<Jail>, calls: &crate::agent_tools::Calls, channels: &[PathBuf]) -> Vec<PathBuf> {
    let Some(now) = calls.jail() else { return Vec::new() };
    if std::sync::Arc::ptr_eq(jail, &now) {
        return Vec::new();
    }
    let kept = |host: &PathBuf| now.hosts().any(|bound| bound == host);
    jail.hosts().filter(|host| crate::withdraw::among(host, channels) && !kept(host)).cloned().collect()
}

/// Where the channels' folders lie on the server (see `taken_since`): as the layout names them, and as the disk has
/// them, when that differs.
fn channels_on(state: &AppState) -> Vec<PathBuf> {
    let named = state.layout.channels();
    match std::fs::canonicalize(&named) {
        Ok(real) if real != named => vec![named, real],
        _ => vec![named],
    }
}

/// A job just begun (its id `id`) whose jail lost `taken` meanwhile (see `taken_since`): stopped if it works in what
/// was taken, else what was taken is taken from its container too; and stopped as well if that cannot be done (its
/// keeper not held, or the withdraw failed), never left with it. Stopped, it is an error for the agent.
async fn settle_job(agent: Id, id: i64, taken: &[PathBuf]) -> Result<(), String> {
    if taken.is_empty() {
        return Ok(());
    }
    let why = "the folder it was started in was taken from your container as it began";
    if stop_where(agent, |standing| standing.id == id && standing.lies_in(taken, None), why) > 0 {
        return Err(format!("The job could not start: {why}."));
    }
    let held = live().get(&(agent, id)).and_then(|job| job.input.as_ref()?.process());
    let problem = match held {
        None => "its keeper is not held".to_owned(),
        Some(held) => match crate::withdraw::withdraw(held, taken.to_vec()).await {
            Ok(_) => return Ok(()),
            Err(problem) => problem,
        },
    };
    tracing::error!("Agent {agent}'s job {id} is stopped: what was taken from it as it began could not be ({problem})");
    let why = "a folder taken from your container as it began could not be taken from the job's";
    stop_where(agent, |standing| standing.id == id, why);
    Err(format!("The job could not start: {why}."))
}

/// Whether a job of `agent` started from `place` still runs: that session's own copies stay while one does, as its
/// container shows them (removed, its folder would be pulled from under it; see `Session::close`).
pub fn runs_from(agent: Id, place: Place) -> bool {
    live().values().any(|l| l.standing.agent == agent && l.standing.place == place && l.standing.spec.kind() == "job")
}

fn running_of(agent: Id, kind: &str) -> usize {
    live().values().filter(|l| l.standing.agent == agent && l.standing.spec.kind() == kind).count()
}

// The tools.

/// `job`: starts a command in the agent's container, held apart from its session (see the module's notes).
pub(crate) async fn job(
    state: &AppState,
    caller: &Caller,
    calls: &crate::agent_tools::Calls,
    arguments: &Value,
) -> Result<Value, String> {
    let jail = jail_of(calls)?;
    let place = caller.place.ok_or("A job reports to the place it is started from: this work has none.")?;
    crate::agent_tools::working_in(state, caller.agent.id, place.0).await?;
    let command = arguments["command"].as_str().unwrap_or_default().trim();
    if command.is_empty() {
        return Err("Say what to run in `command`.".into());
    }
    if command.len() > COMMAND_AT_MOST {
        return Err(format!("A command holds {COMMAND_AT_MOST} bytes at most: put a long one in a script."));
    }
    let purpose = purpose_in(arguments);
    if purpose.is_empty() {
        return Err("Say in `purpose` what the job is for, in a few words.".into());
    }
    let hours = hours_in(arguments)?;
    let folder = match arguments["folder"].as_str().filter(|f| !f.trim().is_empty()) {
        None => PathBuf::from(crate::work::view::WORKSPACE),
        Some(given) => {
            let shown = jail.shown(given)?;
            let real = jail.host_of(&shown).filter(|(host, root)| within(host, root) && host.is_dir());
            if real.is_none() && shown != Path::new(crate::work::view::WORKSPACE) {
                return Err(format!("{given} is not a folder your container shows."));
            }
            shown
        }
    };
    let folder_host = jail.host_of(&folder).map(|(host, _)| host);
    if running_of(caller.agent.id, "job") >= JOBS_AT_MOST {
        return Err(format!("{JOBS_AT_MOST} jobs of yours run already: wait for one to end, or stop one (`jobs`)."));
    }
    let ends_at = crate::db::now() + hours_ms(hours);
    let mut spec = JobSpec {
        command: command.to_owned(),
        purpose,
        folder,
        folder_host,
        log: PathBuf::new(),
        log_host: PathBuf::new(),
        log_root: PathBuf::new(),
        socket: PathBuf::new(),
    };
    let id = insert(state, caller, place, &Spec::Job(spec.clone()), ends_at).await?;
    let started = start_job(state, &jail, caller.agent.id, id, &mut spec).await;
    rewrite(state, id, &Spec::Job(spec.clone())).await;
    if let Err(problem) = started {
        end_row(state, id, &format!("could not start: {problem}")).await;
        return Err(format!("The job could not start: {problem}."));
    }
    let standing = Standing {
        id,
        agent: caller.agent.id,
        place,
        asker: caller.asker.id,
        request: caller.request,
        spec: Spec::Job(spec.clone()),
        started_at: crate::db::now(),
        ends_at,
        ended_at: None,
        outcome: None,
    };
    follow_job(state, standing).await;
    settle_job(caller.agent.id, id, &taken_since(&jail, calls, &channels_on(state))).await?;
    tracing::info!("{} started job {id} in channel {}", caller.agent.username, place.0);
    Ok(json!({
        "job": id,
        "log": spec.log,
        "stops_at": crate::agent_tools::time(ends_at, false),
        "note": "It runs apart from this session, and lives on if the session's process ends. When it ends, Polybius \
            tells your session (its exit code and its log's last lines), in the place you started it from, waking it. `jobs` lists your jobs, \
            and stops one.",
    }))
}

/// Starts job `id`'s keeper, its log's folder made: `spec` gets its log and socket.
async fn start_job(state: &AppState, jail: &Jail, agent: Id, id: i64, spec: &mut JobSpec) -> Result<(), String> {
    let log = jail.home.join("tmp").join("jobs").join(format!("{id}.log"));
    let (log_host, log_root) = jail.host_of(&log).ok_or("your files are not in your container")?;
    let logs = log_host.parent().ok_or("no folder for its log")?;
    if !within(logs, &log_root) {
        return Err("~/tmp/jobs leads out of your files".into());
    }
    std::fs::create_dir_all(logs).map_err(|e| format!("its log's folder could not be made ({e})"))?;
    spec.log = log.clone();
    spec.log_host = log_host;
    spec.log_root = log_root;
    let folder = state.layout.job_sockets().join(format!("job-{agent}-{id}"));
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&folder).map_err(|e| format!("its socket's folder could not be made ({e})"))?;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("its socket's folder could not be made private ({e})"))?;
    }
    spec.socket = folder.join(crate::keeper::SOCKET);
    let command = jail.command(&spec.folder, &log, &spec.command);
    // (A test's program is not Polybius's: its keeper runs in the test.)
    #[cfg(test)]
    return crate::keeper::keep_here(&command, &spec.socket);
    #[cfg(not(test))]
    crate::keeper::launch(&command, &spec.socket).await
}

/// Follows a job's keeper from now on, until the job ends (its keeper reached, else the job is told as lost).
async fn follow_job(state: &AppState, standing: Standing) {
    if let Some(lost) = join_job(state, standing).await {
        finish(lost, Ending::Lost).await;
    }
}

/// Makes a job live, its keeper followed from now on until the job ends, within `REACH`: answers the job's key when its
/// keeper could not be reached (it is live, without a way to its keeper, to be told as lost: see `finish`).
async fn join_job(state: &AppState, standing: Standing) -> Option<(Id, i64)> {
    let Spec::Job(spec) = &standing.spec else { return None };
    let key = (standing.agent, standing.id);
    let link = tokio::time::timeout(REACH, crate::keeper::Link::connect(&spec.socket)).await;
    let mut link = match link {
        Ok(Ok((link, _))) => link,
        _ => {
            live().insert(key, Live { state: state.clone(), standing, input: None, stopping: None, seen: None });
            return Some(key);
        }
    };
    let input = link.input();
    let ends_at = standing.ends_at;
    live().insert(key, Live { state: state.clone(), standing, input: Some(input.clone()), stopping: None, seen: None });
    tokio::spawn(async move {
        let wait = u64::try_from(ends_at - crate::db::now()).unwrap_or(0);
        let deadline = tokio::time::sleep(Duration::from_millis(wait));
        tokio::pin!(deadline);
        let mut timed_out = false;
        loop {
            tokio::select! {
                said = link.next() => match said {
                    Ok(Some(crate::keeper::From::Out(seq, _))) => {
                        let _ = input.ack(seq).await;
                    }
                    Ok(Some(crate::keeper::From::Exit(code, stderr))) => {
                        finish(key, Ending::Exit(code, stderr)).await;
                        return;
                    }
                    _ => {
                        finish(key, Ending::Lost).await;
                        return;
                    }
                },
                () = &mut deadline, if !timed_out => {
                    timed_out = true;
                    if let Some(live) = live().get_mut(&key) {
                        live.stopping.get_or_insert(("it reached its time limit".into(), true));
                    }
                    let _ = input.kill().await;
                }
            }
        }
    });
    None
}

/// How a job ended.
enum Ending {
    /// Its process ended: its code (none: killed by a signal), and what its container said on its error output.
    Exit(Option<i32>, String),
    /// Its keeper is gone, saying nothing.
    Lost,
}

/// Job `key` ended: it is marked so, and its session told.
async fn finish(key: (Id, i64), ending: Ending) {
    let Some(live) = live().remove(&key) else { return };
    let Live { state, standing, stopping, .. } = live;
    let Spec::Job(spec) = &standing.spec else { return };
    let now = crate::db::now();
    let how = match (&ending, &stopping) {
        (_, Some((why, _))) => format!("was stopped: {why}"),
        (Ending::Exit(Some(code), _), None) => format!("ended with exit code {code}"),
        (Ending::Exit(None, _), None) => "was killed by a signal".to_owned(),
        (Ending::Lost, None) => {
            "ended while Polybius could not follow it (its keeper is gone): its exit code is unknown".to_owned()
        }
    };
    end_row(&state, standing.id, &how).await;
    if let Some(folder) = spec.socket.parent() {
        let _ = std::fs::remove_dir_all(folder);
    }
    let short = format!(
        "A note from Polybius: your job {} ({}) {how}, at {}, after {}.",
        standing.id,
        spec.purpose,
        crate::agent_tools::time(now, false),
        lasted(now - standing.started_at)
    );
    let mut text = short.clone();
    if let Ending::Exit(_, said) = &ending
        && !said.trim().is_empty()
    {
        text.push_str(&format!(" Its container said:\n```\n{}\n```", last_lines(said)));
    }
    match tail(&spec.log_host, &spec.log_root, 64 * 1024) {
        Some(log) if !log.trim().is_empty() => {
            text.push_str(&format!("\nIts log, {}, ends with:\n```\n{}\n```", spec.log.display(), last_lines(&log)));
        }
        _ => text.push_str(&format!("\nIts log, {}, is empty.", spec.log.display())),
    }
    let wake = stopping.is_none_or(|(_, wake)| wake);
    tracing::info!("Agent {}'s job {} {how}", standing.agent, standing.id);
    tell(&state, &standing, Told { text, short }, "job", wake).await;
}

/// What a job's or a watch's end says (`text`), and what of it is said when it was set in a channel the agent no longer
/// works in (`short`: only that it ended, nothing of what it did or saw there, see `tell`).
struct Told {
    text: String,
    short: String,
}

/// Tells the agent's session where a job or watch was set (`standing`) of its end (`told`), naming the request it was
/// set for while that request is still followed up (see `as_told`): waking it (or starting one there) if `wake` and the
/// agent still works there (see `work::works_in`), the turn it begins following that request up; kept to be given again
/// if whether it works there cannot be told; else into its turn under way or with its next input, which never wakes it.
/// Set in a channel the agent no longer works in (taken out of it, or the channel archived or gone), only its short
/// words are told, as the agent's own notice (see `left_behind`).
async fn tell(state: &AppState, standing: &Standing, told: Told, kind: &'static str, wake: bool) {
    let Told { text, short } = told;
    let Some(agent) = crate::auth::user_by_id(&state.db, standing.agent).await.ok().flatten() else { return };
    if crate::work::membership(state, agent.id, standing.place.0).await == crate::work::Membership::Out {
        return left_behind(state, standing, &agent, &short).await;
    }
    let (asker, request, text) = as_told(state, &agent, standing, text).await;
    let standing = &Standing { asker: asker.id, request, ..standing.clone() };
    // (Whether the agent still works there is read once, as it is woken: kept to be given again when that cannot be
    // told, it is not given some other way meanwhile, or it would hear it twice.)
    let channel = crate::chat::channel_by_id(&state.db, standing.place.0).await.ok().flatten();
    if wake && let Some(channel) = channel {
        let (thread, request) = (standing.place.1, standing.request);
        let woken = crate::agent_tools::wake_for(state, &agent, &asker, request, &channel, thread, text.clone(), kind);
        match woken.await {
            Ok(_) => return,
            Err(not) if not.kept => {
                tracing::info!("{} is told its {kind} later: {not}", agent.username);
                return;
            }
            Err(not) => tracing::info!("{} could not be woken for its {kind}: {not}", agent.username),
        }
        // (Taken out of it meanwhile: as above.)
        if crate::work::membership(state, agent.id, standing.place.0).await == crate::work::Membership::Out {
            return left_behind(state, standing, &agent, &short).await;
        }
    }
    crate::work::note_for(state, standing.place, agent.id, asker.id, &text).await;
}

/// Tells the agent of its job's or watch's end (`standing`'s, in its `short` words) set in a channel it no longer works
/// in: as its own notice, following no one's request up, saying nothing of what it did or saw there (its log, its
/// output, what changed there are the channel's, no longer in its reach), into its turn under way or with its next input.
async fn left_behind(state: &AppState, standing: &Standing, agent: &User, short: &str) {
    let named = match crate::chat::channel_by_id(&state.db, standing.place.0).await.ok().flatten() {
        Some(channel) => crate::agent_tools::named_place(&channel),
        None => "a channel that is gone".to_owned(),
    };
    let (who, id) = (&agent.username, standing.id);
    tracing::info!("{who} is told of its job or watch {id} set in {named}, which it no longer works in");
    let text =
        format!("{short} It was set in {named}, which you no longer work in: nothing of what it did or saw there is told.");
    crate::work::note_for(state, standing.place, agent.id, agent.id, &text).await;
}

/// How a job's or a watch's end (`standing`'s, saying `text`) is told to the agent `agent`: for whom (the asker, or the
/// agent itself), following up which request, and in which words (see `told::told_for`: a follow-up lasts as long as
/// the request it was set for, and its asker's place in the channel).
async fn as_told(state: &AppState, agent: &User, standing: &Standing, text: String) -> (User, Option<Id>, String) {
    let (asker, request, why) = crate::told::told_for(state, agent, standing.asker, standing.request, standing.place.0).await;
    let text = match why {
        Some(why) => format!("{text}\n{why}"),
        None => text,
    };
    (asker, request, text)
}

/// `watch`: waits for a path the container shows to appear, change, disappear or contain a text (see the module's
/// notes).
pub(crate) async fn watch(
    state: &AppState,
    caller: &Caller,
    calls: &crate::agent_tools::Calls,
    arguments: &Value,
) -> Result<Value, String> {
    let jail = jail_of(calls)?;
    let place = caller.place.ok_or("A watch reports to the place it is set from: this work has none.")?;
    crate::agent_tools::working_in(state, caller.agent.id, place.0).await?;
    let given = arguments["path"].as_str().unwrap_or_default();
    let path = jail.shown(given)?;
    let (host, root) = jail.host_of(&path).ok_or_else(|| format!("{given} is not something your container shows."))?;
    let text = arguments["text"].as_str().filter(|t| !t.is_empty()).map(|t| t.chars().take(TEXT_AT_MOST).collect::<String>());
    let baseline = stamp(&host, &root);
    let until = match arguments["until"].as_str().filter(|u| !u.is_empty()) {
        Some(name) => Until::named(name).ok_or("`until` is `appears`, `changes`, `disappears` or `contains`.")?,
        None if text.is_some() => Until::Contains,
        None if baseline.is_some() => Until::Changes,
        None => Until::Appears,
    };
    if until == Until::Contains && text.is_none() {
        return Err("Say in `text` what it is to contain.".into());
    }
    let note: Option<String> =
        arguments["note"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(|n| n.chars().take(TEXT_AT_MOST).collect());
    let hours = hours_in(arguments)?;
    let spec = WatchSpec { path: path.clone(), host, root, until, text, note, baseline };
    // (What already holds is said at once: nothing to wait for.)
    if until != Until::Changes
        && let Some(happened) = fired(&spec, None)
    {
        return Ok(json!({ "already": format!("{} {happened}", path.display()), "watching": false }));
    }
    if running_of(caller.agent.id, "watch") >= WATCHES_AT_MOST {
        return Err(format!("You have {WATCHES_AT_MOST} watches already: stop one (`watches`)."));
    }
    let ends_at = crate::db::now() + hours_ms(hours);
    let spec = Spec::Watch(spec);
    let id = insert(state, caller, place, &spec, ends_at).await?;
    let standing = Standing {
        id,
        agent: caller.agent.id,
        place,
        asker: caller.asker.id,
        request: caller.request,
        spec,
        started_at: crate::db::now(),
        ends_at,
        ended_at: None,
        outcome: None,
    };
    live().insert((caller.agent.id, id), Live { state: state.clone(), standing, input: None, stopping: None, seen: None });
    // (What it looks at taken from its container as it was set: it ends at once.)
    let taken = taken_since(&jail, calls, &channels_on(state));
    let why = "what it looks at was taken from your container as it was set";
    if !taken.is_empty()
        && stop_where(caller.agent.id, |standing| standing.id == id && standing.lies_in(&taken, None), why) > 0
    {
        return Err(format!("The watch could not be set: {why}."));
    }
    poll_watches();
    Ok(json!({
        "watch": id,
        "path": path,
        "until": until.name(),
        "ends_at": crate::agent_tools::time(ends_at, false),
        "note": "Polybius looks every few seconds, and tells your session once it happens, in the place you set it from \
            (waking it); it fires once. `watches` lists your watches, and stops one.",
    }))
}

/// What happened to a watch's path, if what it waits for did (`seen`: the path as last looked at, for a text, so a
/// file not changed since is not read again): its words.
fn fired(spec: &WatchSpec, seen: Option<Option<Stamp>>) -> Option<String> {
    let now = stamp(&spec.host, &spec.root);
    match spec.until {
        Until::Appears => now.is_some().then(|| "appeared".to_owned()),
        Until::Disappears => now.is_none().then(|| "is gone".to_owned()),
        Until::Changes => match (spec.baseline, now) {
            (None, Some(_)) => Some("appeared".to_owned()),
            (Some(_), None) => Some("is gone".to_owned()),
            (Some(before), Some(now)) if before != now => Some("changed".to_owned()),
            _ => None,
        },
        Until::Contains => {
            let text = spec.text.as_deref()?;
            if now.is_none() || seen == Some(now) {
                return None;
            }
            let tail = tail(&spec.host, &spec.root, CONTAINS_TAIL)?;
            tail.contains(text).then(|| format!("contains “{text}”"))
        }
    }
}

/// The watches' loop, started once: every few seconds, each watch is looked at, fires, or ends at its time.
fn poll_watches() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        tokio::spawn(async {
            loop {
                tokio::time::sleep(POLL).await;
                look_at_watches().await;
            }
        });
    });
}

/// A watch as the loop looks at it: its key, its spec, its path as last looked at, and when it ends.
type Looked = ((Id, i64), WatchSpec, Option<Option<Stamp>>, i64);

async fn look_at_watches() {
    let watches: Vec<Looked> = live()
        .iter()
        .filter_map(|(key, l)| match &l.standing.spec {
            Spec::Watch(spec) => Some((*key, spec.clone(), l.seen, l.standing.ends_at)),
            Spec::Job(_) => None,
        })
        .collect();
    let now = crate::db::now();
    for (key, spec, seen, ends_at) in watches {
        let happened = tokio::task::spawn_blocking({
            let spec = spec.clone();
            move || (fired(&spec, seen), stamp(&spec.host, &spec.root))
        })
        .await;
        let Ok((happened, stamp_now)) = happened else { continue };
        if let Some(happened) = happened {
            let Some(Live { state, standing, .. }) = live().remove(&key) else { continue };
            end_row(&state, standing.id, &format!("fired: {happened}")).await;
            let mut text = format!(
                "A note from Polybius: your watch {} fired at {}: {} {happened}.",
                standing.id,
                crate::agent_tools::time(now, false),
                spec.path.display()
            );
            if let Some(note) = &spec.note {
                text.push_str(&format!(" Your note: {note}"));
            }
            let short = format!("A note from Polybius: your watch {} on {} ended.", standing.id, spec.path.display());
            tell(&state, &standing, Told { text, short }, "watch", true).await;
        } else if now >= ends_at {
            let Some(Live { state, standing, .. }) = live().remove(&key) else { continue };
            end_row(&state, standing.id, "ended at its time, unfired").await;
            let text = format!(
                "A note from Polybius: your watch {} on {} ({}) ended at its time, after {}, without firing.",
                standing.id,
                spec.path.display(),
                spec.until.name(),
                lasted(now - standing.started_at)
            );
            // (What it waited for never came: worth a turn, so nothing waits on it unseen.)
            let short = format!("A note from Polybius: your watch {} on {} ended.", standing.id, spec.path.display());
            tell(&state, &standing, Told { text, short }, "watch", true).await;
        } else if let Some(live) = live().get_mut(&key) {
            live.seen = Some(stamp_now);
        }
    }
}

/// `jobs`: the agent's jobs, running and those ended in the last day; or stops one (`stop`).
pub(crate) async fn jobs(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let agent = caller.agent.id;
    if let Some(id) = arguments.get("stop").filter(|s| !s.is_null()) {
        let id = id.as_i64().ok_or("`stop` is a job's number.")?;
        let input = {
            let mut live = live();
            let job = live.get_mut(&(agent, id)).filter(|l| matches!(l.standing.spec, Spec::Job(_)));
            let job = job.ok_or_else(|| format!("No job {id} of yours runs."))?;
            job.stopping.get_or_insert(("you stopped it".into(), false));
            job.input.clone()
        };
        if let Some(input) = input {
            let _ = input.kill().await;
        }
        return Ok(json!({ "stopping": id, "note": "It is being stopped: its end is told here quietly, with its log." }));
    }
    let since = crate::db::now() - LISTED_FOR;
    let listed: Vec<Value> = rows(state, "agent_id = ?1 AND kind = 'job'", Some(agent))
        .await
        .into_iter()
        .filter(|s| s.ended_at.is_none_or(|at| at >= since))
        .filter_map(|s| {
            let Spec::Job(spec) = &s.spec else { return None };
            let mut shown = json!({
                "job": s.id,
                "purpose": spec.purpose,
                "command": spec.command.chars().take(300).collect::<String>(),
                "folder": spec.folder,
                "log": spec.log,
                "started": crate::agent_tools::time(s.started_at, false),
            });
            match s.ended_at {
                None => {
                    shown["state"] = json!("running");
                    shown["stops_at"] = json!(crate::agent_tools::time(s.ends_at, false));
                }
                Some(at) => {
                    shown["state"] = json!(s.outcome.clone().unwrap_or_else(|| "ended".into()));
                    shown["ended"] = json!(crate::agent_tools::time(at, false));
                }
            }
            Some(shown)
        })
        .collect();
    Ok(json!({ "jobs": listed }))
}

/// `watches`: the agent's watches, waiting and those ended in the last day; or stops one (`stop`).
pub(crate) async fn watches(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let agent = caller.agent.id;
    if let Some(id) = arguments.get("stop").filter(|s| !s.is_null()) {
        let id = id.as_i64().ok_or("`stop` is a watch's number.")?;
        let removed = {
            let mut live = live();
            match live.get(&(agent, id)) {
                Some(l) if matches!(l.standing.spec, Spec::Watch(_)) => live.remove(&(agent, id)),
                _ => None,
            }
        };
        let Some(removed) = removed else { return Err(format!("No watch {id} of yours waits.")) };
        end_row(&removed.state, id, "stopped by you").await;
        return Ok(json!({ "stopped": id }));
    }
    let since = crate::db::now() - LISTED_FOR;
    let listed: Vec<Value> = rows(state, "agent_id = ?1 AND kind = 'watch'", Some(agent))
        .await
        .into_iter()
        .filter(|s| s.ended_at.is_none_or(|at| at >= since))
        .filter_map(|s| {
            let Spec::Watch(spec) = &s.spec else { return None };
            let mut shown = json!({
                "watch": s.id,
                "path": spec.path,
                "until": spec.until.name(),
                "set": crate::agent_tools::time(s.started_at, false),
            });
            if let Some(text) = &spec.text {
                shown["text"] = json!(text);
            }
            if let Some(note) = &spec.note {
                shown["note"] = json!(note);
            }
            match s.ended_at {
                None => {
                    shown["state"] = json!("waiting");
                    shown["ends_at"] = json!(crate::agent_tools::time(s.ends_at, false));
                }
                Some(at) => {
                    shown["state"] = json!(s.outcome.clone().unwrap_or_else(|| "ended".into()));
                    shown["ended"] = json!(crate::agent_tools::time(at, false));
                }
            }
            Some(shown)
        })
        .collect();
    Ok(json!({ "watches": listed }))
}

/// `agent`'s jobs running now, for a head's view of what it runs (see `running`): each one's number, what it is for
/// (its command when it said nothing), where it was started and when.
pub fn running_jobs(agent: Id) -> Vec<(i64, String, Place, i64)> {
    live()
        .values()
        .filter(|l| l.standing.agent == agent)
        .filter_map(|l| match &l.standing.spec {
            Spec::Job(spec) => {
                let what = if spec.purpose.trim().is_empty() {
                    spec.command.chars().take(120).collect()
                } else {
                    spec.purpose.clone()
                };
                Some((l.standing.id, what, l.standing.place, l.standing.started_at))
            }
            Spec::Watch(_) => None,
        })
        .collect()
}

/// What each agent's jobs running now are doing, for its status between its turns (`presence`): building when one of
/// them builds, checks or tests something (`builds`), else running.
pub fn background(workspace: Id) -> HashMap<Id, polybius_protocol::ToolUse> {
    use polybius_protocol::ToolUse;
    let mut doing: HashMap<Id, ToolUse> = HashMap::new();
    for live in live().values().filter(|live| live.state.workspace.id == workspace) {
        let Spec::Job(spec) = &live.standing.spec else { continue };
        let kind = if builds(&spec.command) { ToolUse::Building } else { ToolUse::Running };
        let shown = doing.entry(live.standing.agent).or_insert(kind);
        if kind == ToolUse::Building {
            *shown = kind;
        }
    }
    doing
}

/// Whether a command builds, checks or tests something: a build tool's own name, or a package manager's or a compiler
/// driver's build, check or test, anywhere in it (after `nice`, `cd …;`, `&&` and the like).
pub fn builds(command: &str) -> bool {
    const TOOLS: [&str; 16] = [
        "trunk",
        "make",
        "cmake",
        "ninja",
        "meson",
        "rustc",
        "gcc",
        "g++",
        "clang",
        "clang++",
        "nvcc",
        "tsc",
        "webpack",
        "bazel",
        "obuild",
        "wasm-pack",
    ];
    const DRIVERS: [&str; 11] = ["cargo", "npm", "pnpm", "yarn", "bun", "go", "docker", "vite", "gradle", "mvn", "dotnet"];
    const VERBS: [&str; 10] = ["build", "check", "clippy", "test", "nextest", "bench", "doc", "install", "ci", "compile"];
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '"' | '\''))
        .filter(|w| !w.is_empty())
        .map(|w| w.rsplit('/').next().unwrap_or(w))
        .collect();
    words.iter().enumerate().any(|(i, word)| {
        TOOLS.contains(word)
            || (DRIVERS.contains(word)
                && words[i + 1..].iter().take(3).any(|next| VERBS.contains(next) || next.starts_with("build")))
    })
}

/// A head (`who`) stops `agent`'s job `id`: its end is told to the agent quietly, as when it stops one itself. Whether
/// it ran.
pub async fn stop_job(agent: Id, id: i64, who: &str) -> bool {
    let input = {
        let mut live = live();
        let Some(job) = live.get_mut(&(agent, id)).filter(|l| matches!(l.standing.spec, Spec::Job(_))) else { return false };
        job.stopping.get_or_insert((format!("{who} stopped it from the settings"), false));
        job.input.clone()
    };
    if let Some(input) = input {
        let _ = input.kill().await;
    }
    true
}

/// Stops all of `agent`'s jobs, and ends its watches, as `who` (a head stopped all its work, or it is being removed).
/// Answers how many there were.
pub fn stop_all(agent: Id, who: &str) -> usize {
    stop_where(agent, |_| true, &format!("{who} stopped all your work"))
}

/// Stops `agent`'s jobs set in the channel `channel`, or working in its `folders` (on the server, see
/// `withdraw::of_channel`) wherever they were set, and ends its watches set there or looking there, saying `why` (the
/// agent taken out of it, or the channel archived or deleted): what they hold open there would keep it in reach once
/// the container no longer shows it (see `withdraw`). A job set before its folder on the server was kept has it worked
/// out through `jail`, its session's as it was before the channel was taken from it (see `Standing::lies_in`). Their
/// ends are told to it quietly, never waking it (see `tell`). Answers how many there were.
pub fn stop_in(agent: Id, channel: Id, folders: &[PathBuf], jail: Option<&Jail>, why: &str) -> usize {
    stop_where(agent, |standing| standing.place.0 == channel || standing.lies_in(folders, jail), why)
}

/// Stops `agent`'s jobs, and ends its watches, that `which` picks, saying `why`. Answers how many there were.
fn stop_where(agent: Id, which: impl Fn(&Standing) -> bool, why: &str) -> usize {
    let mut stopped = 0;
    let mut ended = Vec::new();
    {
        let mut live = live();
        let keys: Vec<(Id, i64)> =
            live.iter().filter(|((a, _), l)| *a == agent && which(&l.standing)).map(|(key, _)| *key).collect();
        for key in keys {
            let Some(l) = live.get_mut(&key) else { continue };
            match &l.standing.spec {
                Spec::Job(_) => {
                    l.stopping = Some((why.to_owned(), false));
                    if let Some(input) = l.input.clone() {
                        tokio::spawn(async move {
                            let _ = input.kill().await;
                        });
                    }
                }
                Spec::Watch(_) => {
                    if let Some(l) = live.remove(&key) {
                        ended.push(l);
                    }
                }
            }
            stopped += 1;
        }
    }
    let why = why.to_owned();
    tokio::spawn(async move {
        for l in ended {
            end_row(&l.state, l.standing.id, &format!("ended: {why}")).await;
        }
    });
    stopped
}

/// Takes the workspace's jobs and watches going on again as the server starts: each job's keeper reached, all at once (it
/// says how the job ended if it did meanwhile; a job whose keeper is gone is told as lost), each watch looked at again.
/// Until each job is live again or known lost, what is taken from the agents' jobs waits (see `taken_back`).
pub fn start(state: &AppState) {
    let state = state.clone();
    let taking = TakingBack::begin();
    tokio::spawn(async move {
        let open = rows(&state, "ended_at IS NULL", None).await;
        let mut watching = false;
        let mut jobs = Vec::new();
        for standing in open {
            match &standing.spec {
                Spec::Job(_) => jobs.push(join_job(&state, standing)),
                Spec::Watch(_) => {
                    let key = (standing.agent, standing.id);
                    live().insert(key, Live { state: state.clone(), standing, input: None, stopping: None, seen: None });
                    watching = true;
                }
            }
        }
        let lost = futures_util::future::join_all(jobs).await;
        drop(taking);
        for key in lost.into_iter().flatten() {
            finish(key, Ending::Lost).await;
        }
        if watching {
            poll_watches();
        }
    });
}

/// What a job is for, as its `purpose` says (cut to `TEXT_AT_MOST`). A session that lived through the update to this
/// version still has the tool as it was, where `for` said it in words: such a `for` is taken as its purpose (a number
/// there names a request, as it does in every tool).
fn purpose_in(arguments: &Value) -> String {
    let said = arguments["purpose"].as_str().filter(|p| !p.trim().is_empty()).or_else(|| arguments["for"].as_str());
    said.unwrap_or_default().trim().chars().take(TEXT_AT_MOST).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_for_what_its_purpose_says_or_an_older_tool_s_for() {
        assert_eq!(purpose_in(&json!({ "purpose": " the tests ", "for": 12 })), "the tests");
        assert_eq!(purpose_in(&json!({ "for": "the tests" })), "the tests", "as a session kept through the update says it");
        assert_eq!(purpose_in(&json!({ "purpose": " ", "for": "the tests" })), "the tests");
        assert_eq!(purpose_in(&json!({ "for": 12 })), "", "a number names a request, not a purpose");
        assert_eq!(purpose_in(&json!({ "purpose": "x".repeat(TEXT_AT_MOST + 5) })).len(), TEXT_AT_MOST);
    }

    #[tokio::test]
    async fn a_jobs_end_follows_its_request_up_only_while_that_request_is_followed_up() {
        let data = std::env::temp_dir().join(format!("polybius-jobs-told-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, role, is_agent, created_at)
                 VALUES ('ada', 'Ada', 'head', 0, 0), ('kit', 'Kit', 'agent', 1, 0);
                 INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0), (1, 2, 0);",
            )
            .await
            .unwrap();
        let user = async |id: Id| crate::auth::user_by_id(&state.db, id).await.unwrap().unwrap();
        let (ada, kit) = (user(1).await, user(2).await);
        assert_eq!((ada.username.as_str(), kit.username.as_str()), ("ada", "kit"));
        let place = (1, Some(40));
        let standing = |request| Standing {
            id: 1,
            agent: kit.id,
            place,
            asker: ada.id,
            request,
            spec: Spec::Watch(WatchSpec {
                path: PathBuf::from("/x/out.json"),
                host: PathBuf::from("/srv/out.json"),
                root: PathBuf::from("/srv"),
                until: Until::Appears,
                text: None,
                note: None,
                baseline: None,
            }),
            started_at: 0,
            ends_at: 0,
            ended_at: None,
            outcome: None,
        };
        let told = async |request| as_told(&state, &kit, &standing(request), "It ended.".into()).await;

        // Set for no request: told for its asker, as it was.
        let (asker, request, text) = told(None).await;
        assert_eq!((asker.id, request, text.as_str()), (ada.id, None, "It ended."));
        // Set for a request still open: it follows it up, for its asker.
        crate::pending::accept(&state.db, 41, place, ada.id, kit.id).await;
        let (asker, request, text) = told(Some(41)).await;
        assert_eq!((asker.id, request), (ada.id, Some(41)));
        assert!(text.contains("names it with `for` (41)"), "{text}");
        // Answered within the day: still.
        crate::pending::answered(&state.db, kit.id, &[41]).await;
        assert!(crate::pending::followed_up(&state.db, kit.id, 41).await);
        let (asker, request, _) = told(Some(41)).await;
        assert_eq!((asker.id, request), (ada.id, Some(41)));
        // Answered more than a day ago: a plain notice, the agent's own (`told_ask` makes it a note), its request named
        // only as what it was set for.
        crate::pending::backdate(&state.db, kit.id, 41, 25 * 3_600_000).await;
        assert!(!crate::pending::followed_up(&state.db, kit.id, 41).await);
        let (asker, request, text) = told(Some(41)).await;
        assert_eq!((asker.id, request), (kit.id, None));
        assert!(text.contains("no longer open nor answered in the last day"), "{text}");
        assert!(!text.contains("names it with `for`"), "{text}");
        // A request never kept (forgotten with its channel): the same.
        assert!(!crate::pending::followed_up(&state.db, kit.id, 99).await);
        assert_eq!(told(Some(99)).await.1, None);
        // Its asker gone: the agent's own too.
        let gone = Standing { asker: 99, ..standing(None) };
        let (asker, request, text) = as_told(&state, &kit, &gone, "It ended.".into()).await;
        assert_eq!((asker.id, request), (kit.id, None));
        assert!(text.contains("no longer in the workspace"), "{text}");
        // Its asker taken out of the channel it was set in: the agent's own.
        let out = "DELETE FROM members WHERE channel_id = 1 AND user_id = ?1";
        state.db.conn().await.execute(out, [ada.id]).await.unwrap();
        let (asker, request, text) = told(None).await;
        assert_eq!((asker.id, request), (kit.id, None));
        assert!(text.contains("no longer in #general"), "{text}");
        // The agent taken out of it: only its short words, as its own notice, nothing of what it did or saw there.
        state.db.conn().await.execute(out, [kit.id]).await.unwrap();
        let ended = Told { text: "It ended. Its log ends with: what the channel holds".into(), short: "It ended.".into() };
        tell(&state, &standing(Some(41)), ended, "watch", true).await;
        let notice = crate::told::logged(&state, kit.id, None, None, 1).await.pop().unwrap();
        assert_eq!((notice.asker, notice.place, notice.kind.as_str()), (kit.id, place, "told"));
        assert!(notice.words.starts_with("It ended. It was set in #general, which you no longer work in"), "{}", notice.words);
        assert!(!notice.words.contains("what the channel holds"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_job_that_builds_shows_building() {
        for command in [
            "cd /workspace/polybius && CARGO_BUILD_JOBS=2 nice -n 19 cargo test -p polybius-server 2>&1 | tail",
            "nice -n 19 cargo clippy --all-targets",
            "trunk build --release",
            "/usr/bin/make -j2",
            "npm run build",
            "bash ~/tmp/check.sh; go test ./...",
        ] {
            assert!(builds(command), "{command}");
        }
        for command in ["python3 train.py --steps 1000", "sleep 600", "npm run dev", "echo cargo", "ls build"] {
            assert!(!builds(command), "{command}");
        }
    }

    fn jail(root: &Path) -> Jail {
        Jail {
            program: "nice".into(),
            args: Vec::new(),
            binds: vec![
                (PathBuf::from("/workspace/garden.data"), root.join("data")),
                (PathBuf::from("/home/ada"), root.join("home")),
                (PathBuf::from("/home/ada/tmp"), root.join("tmp")),
            ],
            masks: vec![PathBuf::from("/workspace/garden.data/secret")],
            home: PathBuf::from("/home/ada"),
            hidden: vec![PathBuf::from("/home/ada/.claude")],
        }
    }

    /// Without a channel the agent no longer works in, a jail binds none of it into the jobs it starts, nor lets a watch
    /// look there; the rest stays as it was.
    #[test]
    fn a_jail_without_a_channel_binds_none_of_it() {
        let mut jail = jail(Path::new("/srv"));
        jail.binds[0].1 = PathBuf::from("/srv/garden/data");
        let words = |w: &[&str]| w.iter().map(|a| (*a).to_owned()).collect::<Vec<String>>();
        jail.args = words(&[
            "-n",
            "10",
            "/usr/bin/bwrap",
            "--tmpfs",
            "/workspace",
            "--bind",
            "/srv/garden/copies/ada@garden-1",
            "/workspace/garden",
            "--bind",
            "/srv/garden/copies/ada@cache",
            "/workspace/garden/target",
            "--ro-bind",
            "/srv/garden/repository.git",
            "/workspace/garden.git",
            "--bind",
            "/srv/garden/data",
            "/workspace/garden.data",
            "--bind",
            "/srv/gardening/copies/ada@gardening-1",
            "/workspace/gardening",
            "--remount-ro",
            "/workspace",
            "--bind",
            "/srv/home",
            "/home/ada",
            "/bin/sh",
        ]);
        // (Told by its folder on the server, whatever the container names it: renamed since, it goes all the same.)
        let without = jail.without(&[PathBuf::from("/srv/garden")]);
        assert_eq!(
            without.args,
            words(&[
                "-n",
                "10",
                "/usr/bin/bwrap",
                "--tmpfs",
                "/workspace",
                "--bind",
                "/srv/gardening/copies/ada@gardening-1",
                "/workspace/gardening",
                "--remount-ro",
                "/workspace",
                "--bind",
                "/srv/home",
                "/home/ada",
                "/bin/sh",
            ])
        );
        assert!(without.host_of(Path::new("/workspace/garden.data/out.json")).is_none(), "no watch there");
        assert!(without.host_of(Path::new("/home/ada/tmp/x")).is_some());
        assert_eq!((without.program.as_str(), &without.home, &without.masks), ("nice", &jail.home, &jail.masks));
    }

    #[test]
    fn a_path_named_is_found_where_the_server_has_it() {
        let jail = jail(Path::new("/srv"));
        assert_eq!(jail.shown("~/tmp/x").unwrap(), PathBuf::from("/home/ada/tmp/x"));
        assert_eq!(jail.shown("garden.data/a").unwrap(), PathBuf::from("/workspace/garden.data/a"));
        assert!(jail.shown("/home/ada/../bo").is_err());
        let (host, root) = jail.host_of(Path::new("/home/ada/tmp/jobs/3.log")).unwrap();
        assert_eq!((host, root), (PathBuf::from("/srv/tmp/jobs/3.log"), PathBuf::from("/srv/tmp")));
        assert_eq!(jail.host_of(Path::new("/home/ada")).unwrap().0, PathBuf::from("/srv/home"));
        // Nothing hidden, nothing outside.
        assert!(jail.host_of(Path::new("/home/ada/.claude/settings.json")).is_none());
        assert!(jail.host_of(Path::new("/workspace/garden.data/secret/key")).is_none());
        assert!(jail.host_of(Path::new("/etc/passwd")).is_none());
    }

    #[test]
    fn a_watch_fires_when_what_it_waits_for_happens() {
        let root = std::env::temp_dir().join(format!("polybius-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("out.json");
        let spec = |until, text: Option<&str>| WatchSpec {
            path: PathBuf::from("/x/out.json"),
            host: file.clone(),
            root: root.clone(),
            until,
            text: text.map(str::to_owned),
            note: None,
            baseline: stamp(&file, &root),
        };
        let appears = spec(Until::Appears, None);
        let gone = spec(Until::Disappears, None);
        assert_eq!(fired(&appears, None), None);
        assert_eq!(fired(&gone, None).as_deref(), Some("is gone"));
        std::fs::write(&file, "step 1\n").unwrap();
        assert_eq!(fired(&appears, None).as_deref(), Some("appeared"));
        let changes = spec(Until::Changes, None);
        let done = spec(Until::Contains, Some("DONE"));
        assert_eq!(fired(&changes, None), None);
        assert_eq!(fired(&done, None), None);
        std::fs::write(&file, "step 1\nstep 2\nDONE\n").unwrap();
        assert_eq!(fired(&changes, None).as_deref(), Some("changed"));
        assert_eq!(fired(&done, None).as_deref(), Some("contains “DONE”"));
        // (A file not changed since it was last read is not read again.)
        assert_eq!(fired(&done, Some(stamp(&file, &root))), None);
        // Never through a link out of the folder bound.
        let outside = std::env::temp_dir().join(format!("polybius-watch-out-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("f"), "DONE").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert_eq!(stamp(&root.join("link/f"), &root), None);
        assert_eq!(tail(&root.join("link/f"), &root, 100), None);
        std::os::unix::fs::symlink(outside.join("f"), root.join("f.log")).unwrap();
        assert_eq!(tail(&root.join("f.log"), &root, 100), None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// A jail with no container: its paths are the server's own, under `root`, and it runs the script with `sh`.
    fn bare(root: &Path) -> Jail {
        Jail {
            program: "/bin/sh".into(),
            args: SCRIPT_ARGS.iter().map(|a| (*a).to_owned()).collect(),
            binds: vec![(root.to_owned(), root.to_owned())],
            masks: Vec::new(),
            home: root.join("home"),
            hidden: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_job_runs_apart_and_its_end_is_kept_and_told() {
        use crate::agent_tools::{
            Calls, call,
            tests::{caller, workspace},
        };
        let (state, data, users) = workspace("agent-jobs").await;
        // (Set for a request of Ada's: its end follows it up.)
        let here = Caller { place: Some((1, None)), request: Some(77), ..caller(&users, 0) };
        let calls = Calls::default();
        let run = async |calls: &Calls, tool: &str, arguments: Value| call(&state, &here, calls, tool, &arguments).await;
        // No container, no jobs.
        let none = run(&calls, "job", json!({ "command": "true", "purpose": "x" })).await.unwrap_err();
        assert!(none.contains("need a session working in its container"), "{none}");
        let root = data.join("jail");
        std::fs::create_dir_all(root.join("home")).unwrap();
        calls.set_jail(Some(bare(&root)));
        assert!(run(&calls, "job", json!({ "command": "true" })).await.unwrap_err().contains("`purpose`"));
        assert!(run(&calls, "job", json!({ "command": "true", "purpose": "x", "folder": "/etc" })).await.is_err());
        let started = run(&calls, "job", json!({ "command": "pwd; echo done; exit 4", "purpose": "a test", "folder": root })).await;
        let started = started.unwrap();
        let id = started["job"].as_i64().unwrap();
        assert_eq!(started["log"], json!(root.join(format!("home/tmp/jobs/{id}.log"))));
        let ended = async |id: i64| {
            for _ in 0..100 {
                let listed = run(&calls, "jobs", json!({})).await.unwrap();
                let job = listed["jobs"].as_array().unwrap().iter().find(|j| j["job"] == id).cloned().unwrap();
                if job["state"] != "running" {
                    return job;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("job {id} did not end");
        };
        let job = ended(id).await;
        assert_eq!(job["state"], "ended with exit code 4", "{job}");
        let kept = rows(&state, "id = ?1", Some(id)).await;
        assert_eq!(kept.iter().map(|s| s.request).collect::<Vec<_>>(), [Some(77)]);
        let log = std::fs::read_to_string(root.join(format!("home/tmp/jobs/{id}.log"))).unwrap();
        assert_eq!(log, format!("{}\ndone\n", root.display()));
        // One stopped: it says so; and its keeper's folder is gone.
        let long = run(&calls, "job", json!({ "command": "sleep 600", "purpose": "a long one" })).await;
        let long = long.unwrap()["job"].as_i64().unwrap();
        assert!(runs_from(here.agent.id, (1, None)), "a job runs from here");
        assert!(!runs_from(here.agent.id, (2, None)) && !runs_from(users[0].id, (1, None)));
        assert!(run(&calls, "jobs", json!({ "stop": 999 })).await.is_err());
        run(&calls, "jobs", json!({ "stop": long })).await.unwrap();
        assert_eq!(ended(long).await["state"], "was stopped: you stopped it");
        assert!(!runs_from(here.agent.id, (1, None)), "no job runs from here any more");
        assert!(!state.layout.job_sockets().join(format!("job-{}-{long}", users[3].id)).exists());
        // Taken out of a channel: a job working in its folder stops, wherever it was set; one elsewhere goes on.
        let channel = root.join("channel");
        std::fs::create_dir_all(&channel).unwrap();
        let inside = run(&calls, "job", json!({ "command": "sleep 600", "purpose": "in it", "folder": channel })).await;
        let inside = inside.unwrap()["job"].as_i64().unwrap();
        let elsewhere = json!({ "command": "sleep 600", "purpose": "elsewhere", "folder": root.join("home") });
        let outside = run(&calls, "job", elsewhere).await;
        let outside = outside.unwrap()["job"].as_i64().unwrap();
        assert_eq!(stop_in(here.agent.id, 99, std::slice::from_ref(&channel), None, "Ada took you out of #garden"), 1);
        assert_eq!(ended(inside).await["state"], "was stopped: Ada took you out of #garden");
        // One set before its folder on the server was kept: worked out through its session's jail.
        let before = run(&calls, "job", json!({ "command": "sleep 600", "purpose": "from before", "folder": channel })).await;
        let before = before.unwrap()["job"].as_i64().unwrap();
        if let Some(Live { standing: Standing { spec: Spec::Job(job), .. }, .. }) = live().get_mut(&(here.agent.id, before)) {
            job.folder_host = None;
        }
        let (folders, why) = (std::slice::from_ref(&channel), "Ada took you out of #garden");
        assert_eq!(stop_in(here.agent.id, 99, folders, None, why), 0, "no jail: told only by where it was set");
        assert_eq!(stop_in(here.agent.id, 99, folders, Some(&bare(&root)), why), 1);
        assert_eq!(ended(before).await["state"], "was stopped: Ada took you out of #garden");
        calls.set_jail(Some(bare(&root)));
        let listed = run(&calls, "jobs", json!({})).await.unwrap();
        let other = listed["jobs"].as_array().unwrap().iter().find(|j| j["job"] == outside).cloned().unwrap();
        assert_eq!(other["state"], "running", "the other goes on");
        run(&calls, "jobs", json!({ "stop": outside })).await.unwrap();
        ended(outside).await;
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn what_is_taken_from_a_job_is_taken_from_its_container_or_it_stops() {
        use crate::agent_tools::{
            Calls, call,
            tests::{caller, workspace},
        };
        // (Apart from the test above, which this one would overflow the stack of: its jobs numbered apart too.)
        let (state, data, users) = workspace("agent-jobs-taken").await;
        let apart = "INSERT INTO sqlite_sequence (name, seq) VALUES ('agent_jobs', 2000)";
        state.db.conn().await.execute(apart, ()).await.unwrap();
        // (From #team, for Bo: the test above tells whether a job runs from #general.)
        let here = Caller { place: Some((3, None)), ..caller(&users, 1) };
        let calls = Calls::default();
        let run = async |calls: &Calls, tool: &str, arguments: Value| call(&state, &here, calls, tool, &arguments).await;
        let ended = async |id: i64| {
            for _ in 0..100 {
                let listed = run(&calls, "jobs", json!({})).await.unwrap();
                let job = listed["jobs"].as_array().unwrap().iter().find(|j| j["job"] == id).cloned().unwrap();
                if job["state"] != "running" {
                    return job;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("job {id} did not end");
        };
        let root = data.join("jail");
        let channel = root.join("channel");
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(&channel).unwrap();
        // The channel taken as a job begins (what runs the jobs narrowed between its being read and the job being live):
        // a job working in it is stopped at once, with an error; one elsewhere goes on, what was taken taken from it.
        let mut wide = bare(&root);
        wide.binds.push((channel.clone(), channel.clone()));
        calls.set_jail(Some(wide));
        let read = calls.jail().unwrap();
        let channels = [root.clone()];
        assert!(taken_since(&read, &calls, &channels).is_empty(), "nothing taken meanwhile");
        calls.narrow_jail(std::slice::from_ref(&channel));
        assert_eq!(taken_since(&read, &calls, &channels), std::slice::from_ref(&channel));
        assert!(taken_since(&read, &calls, &[data.join("channels")]).is_empty(), "only what lies in a channel's folder");
        let caught = run(&calls, "job", json!({ "command": "sleep 600", "purpose": "as it is taken", "folder": channel })).await;
        let caught = caught.unwrap()["job"].as_i64().unwrap();
        let refused = settle_job(here.agent.id, caught, std::slice::from_ref(&channel)).await.unwrap_err();
        assert!(refused.contains("taken from your container as it began"), "{refused}");
        assert!(ended(caught).await["state"].as_str().unwrap().contains("taken from your container as it began"));
        let spared = json!({ "command": "sleep 600", "purpose": "beside it", "folder": root.join("home") });
        let spared = run(&calls, "job", spared).await.unwrap()["job"].as_i64().unwrap();
        assert_eq!(settle_job(here.agent.id, spared, std::slice::from_ref(&channel)).await, Ok(()));
        run(&calls, "jobs", json!({ "stop": spared })).await.unwrap();
        ended(spared).await;
        // One whose container what was taken cannot be taken from (its keeper not held): stopped, never left with it.
        let unheld = json!({ "command": "sleep 600", "purpose": "unheld", "folder": root.join("home") });
        let unheld = run(&calls, "job", unheld).await.unwrap()["job"].as_i64().unwrap();
        if let Some(job) = live().get_mut(&(here.agent.id, unheld)) {
            job.input = job.input.as_ref().map(crate::keeper::Input::unheld);
        }
        let refused = settle_job(here.agent.id, unheld, std::slice::from_ref(&channel)).await.unwrap_err();
        assert!(refused.contains("could not be taken from the job's"), "{refused}");
        assert!(ended(unheld).await["state"].as_str().unwrap().contains("could not be taken from the job's"));
        // Taken from all its jobs' containers at once (a session taken back after a restart): one whose keeper is not
        // held is stopped, the others go on.
        let held = json!({ "command": "sleep 600", "purpose": "held", "folder": root.join("home") });
        let held = run(&calls, "job", held).await.unwrap()["job"].as_i64().unwrap();
        let lost = json!({ "command": "sleep 600", "purpose": "lost", "folder": root.join("home") });
        let lost = run(&calls, "job", lost).await.unwrap()["job"].as_i64().unwrap();
        if let Some(job) = live().get_mut(&(here.agent.id, lost)) {
            job.input = job.input.as_ref().map(crate::keeper::Input::unheld);
        }
        assert_eq!(withdraw_from_jobs(here.agent.id, std::slice::from_ref(&channel), "it could not lose #garden").await, 1);
        assert_eq!(ended(lost).await["state"], "was stopped: it could not lose #garden");
        assert!(running_jobs(here.agent.id).iter().any(|(id, ..)| *id == held), "the other goes on");
        run(&calls, "jobs", json!({ "stop": held })).await.unwrap();
        ended(held).await;
        // As the server starts: what is taken from the jobs waits until every job open then is taken back, and reaches
        // one taken back meanwhile (here, one whose keeper is not held, stopped).
        let late = json!({ "command": "sleep 600", "purpose": "taken back late", "folder": root.join("home") });
        let late = run(&calls, "job", late).await.unwrap()["job"].as_i64().unwrap();
        let away = live().remove(&(here.agent.id, late)).unwrap();
        let taking = TakingBack::begin();
        let agent = here.agent.id;
        let folders = vec![channel.clone()];
        let mut waiting = tokio::spawn(async move { withdraw_from_jobs(agent, &folders, "it could not lose #garden").await });
        assert!(tokio::time::timeout(Duration::from_millis(300), &mut waiting).await.is_err(), "it waits for the jobs");
        let input = away.input.as_ref().map(crate::keeper::Input::unheld);
        live().insert((agent, late), Live { input, ..away });
        drop(taking);
        let stopped = tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("not once they are back");
        assert_eq!(stopped.unwrap(), 1);
        assert_eq!(ended(late).await["state"], "was stopped: it could not lose #garden");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_watch_is_set_listed_and_stopped() {
        use crate::agent_tools::{
            Calls, call,
            tests::{caller, workspace},
        };
        let (state, data, users) = workspace("agent-watches").await;
        // (What goes on is known by its agent and its number, server-wide, and two test workspaces number both alike:
        // this one's watches are numbered apart from the jobs of the test above.)
        let apart = "INSERT INTO sqlite_sequence (name, seq) VALUES ('agent_jobs', 1000)";
        state.db.conn().await.execute(apart, ()).await.unwrap();
        let here = Caller { place: Some((1, None)), ..caller(&users, 0) };
        let calls = Calls::default();
        let root = data.join("jail");
        std::fs::create_dir_all(root.join("home")).unwrap();
        calls.set_jail(Some(bare(&root)));
        let run = async |tool: &str, arguments: Value| call(&state, &here, &calls, tool, &arguments).await;
        let out = root.join("out.json");
        assert!(run("watch", json!({ "path": "/etc/passwd" })).await.unwrap_err().contains("not something your container"));
        assert!(run("watch", json!({ "path": out, "until": "contains" })).await.unwrap_err().contains("`text`"));
        // What already holds is said at once.
        let gone = run("watch", json!({ "path": out, "until": "disappears" })).await.unwrap();
        assert_eq!(gone["watching"], false, "{gone}");
        let set = run("watch", json!({ "path": out, "note": "the runner's answer" })).await.unwrap();
        assert_eq!(set["until"], "appears", "{set}");
        let id = set["watch"].as_i64().unwrap();
        let listed = run("watches", json!({})).await.unwrap();
        let watch = &listed["watches"][0];
        assert_eq!((watch["watch"].as_i64(), watch["state"].as_str()), (Some(id), Some("waiting")), "{listed}");
        assert_eq!(watch["note"], "the runner's answer");
        run("watches", json!({ "stop": id })).await.unwrap();
        assert!(run("watches", json!({ "stop": id })).await.is_err());
        assert_eq!(run("watches", json!({})).await.unwrap()["watches"][0]["state"], "stopped by you");
        // Taken out of a channel: a watch looking in its folder ends, wherever it was set; one elsewhere goes on.
        let channel = root.join("channel");
        std::fs::create_dir_all(&channel).unwrap();
        let inside = run("watch", json!({ "path": channel.join("out.json") })).await.unwrap()["watch"].as_i64().unwrap();
        let outside = run("watch", json!({ "path": root.join("kept.json") })).await.unwrap()["watch"].as_i64().unwrap();
        assert_eq!(stop_in(here.agent.id, 99, std::slice::from_ref(&channel), None, "Ada took you out of #garden"), 1);
        let state_of = async |id: i64| {
            for _ in 0..100 {
                let listed = run("watches", json!({})).await.unwrap();
                let watch = listed["watches"].as_array().unwrap().iter().find(|w| w["watch"] == id).cloned().unwrap();
                if watch["state"] != "waiting" || id == outside {
                    return watch["state"].as_str().unwrap().to_owned();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("watch {id} did not end");
        };
        assert_eq!(state_of(inside).await, "ended: Ada took you out of #garden");
        assert_eq!(state_of(outside).await, "waiting");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_log_ends_with_its_last_lines() {
        let log: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let last = last_lines(&log);
        assert!(last.starts_with("line 31\n") && last.ends_with("line 50"), "{last}");
        assert_eq!(lasted(40_000), "40 s");
        assert_eq!(lasted(4_320_000), "1 h 12 min");
        assert_eq!(lasted(90_000_000), "1 d 1 h");
    }

    #[test]
    fn the_script_runs_a_command_in_its_folder_into_its_log() {
        let root = std::env::temp_dir().join(format!("polybius-job-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("1.log");
        let status = std::process::Command::new("/bin/sh")
            .args(SCRIPT_ARGS)
            .arg(&root)
            .arg(&log)
            .arg("pwd; echo oops >&2; exit 3")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(3));
        let written = std::fs::read_to_string(&log).unwrap();
        assert!(written.contains(root.to_str().unwrap()) && written.contains("oops"), "{written}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
