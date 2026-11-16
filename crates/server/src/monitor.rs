//! A live view of the server's resources, for the admins and the parties let watch the server (`may monitor`, a grant:
//! made by an admin, `polybius monitor allow|deny USERNAME` included, or passed on by a head an admin let watch it; see
//! `access.rs`). Every route here checks that right, and a live connection checks it again every few seconds: one taken
//! back closes it.
//!
//! One sampler, for every viewer: it reads Linux's `/proc` and `/sys` directly (the processors, the memory, the
//! filesystems mounted on disks, the disks' and network interfaces' throughput, the temperatures, the processes), and
//! NVIDIA's `nvidia-smi` when there is one (each card's use, memory, temperature and power, and the processes on it). It
//! samples every 2 seconds while someone watches and every 15 seconds otherwise, keeps the last 10 minutes of the
//! figures the charts draw in memory, and sends each sample to the viewers' live connections (`GET
//! /api/monitor/live`: the history and the latest sample first, then each new one, as JSON text). Without `nvidia-smi`,
//! or without a card, there is simply no card (asked again every few minutes); on a system without `/proc`, the monitor
//! says it is not available.
//!
//! Processes are shown by name only, never with their arguments (which may hold secrets). Polybius itself is counted
//! alone and with everything it runs (the agent's sessions, their builds and commands), beside its database, its data
//! folder (measured every 10 minutes while someone watches, outside the sampler) and the agent's work.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::{CStr, CString},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path as FsPath, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message as WsMessage, Utf8Bytes, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{
    Id, Role, User,
    access::{self, Act},
    monitor::{
        AgentLoad, Cpu, DiskIo, Filesystem, Gpu, GpuProcess, HISTORY_MS, Interface, Machine, Memory, MonitorFrame,
        MonitorGrant, Own, Point, Process, Sample, Sensor,
    },
};
use tokio::sync::{Notify, broadcast};

use crate::{
    AppState,
    access::Access,
    auth::CurrentUser,
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
};

/// The setting that listed the parties the admin let watch the server (their ids, separated by commas), before grants
/// were kept as grants (`access::settle` makes them grants).
pub const GRANTS_KEY: &str = "monitor_parties";
/// How often the sampler samples while someone watches, and otherwise.
const WATCHED_EVERY: Duration = Duration::from_secs(2);
const IDLE_EVERY: Duration = Duration::from_secs(15);
/// The shortest time between two samples (a viewer arriving asks for one at once).
const MIN_GAP: Duration = Duration::from_secs(1);
/// How often a live connection checks that its person may still watch.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// How long `nvidia-smi` may take, and how long until it is asked again when it is not there, or failed.
const GPU_TIMEOUT: Duration = Duration::from_secs(5);
const GPU_ABSENT_RETRY: Duration = Duration::from_secs(600);
const GPU_FAILED_RETRY: Duration = Duration::from_secs(60);
/// How often the data folder is measured, while someone watches.
const DATA_EVERY: Duration = Duration::from_secs(600);
/// How many processes each list shows.
const TOP: usize = 6;
/// How many temperatures are shown at most.
const SENSORS: usize = 12;
/// What the monitor says on a system without what it reads.
const UNAVAILABLE: &str = "Not available on this system: the monitor reads Linux's /proc and /sys.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------------------------------
// Who may watch.

/// The parties granted to watch the server (never the admins, who always may).
pub async fn granted(db: &Db) -> ApiResult<Vec<Id>> {
    Ok(crate::access::monitor_holders(db).await?.iter().map(|h| h.user_id).collect())
}

/// Whether a party may watch the server: an admin always, anyone else once let.
pub async fn may_monitor(db: &Db, user: &User) -> bool {
    crate::access::powers(db, user).await.is_ok_and(|p| p.may_monitor)
}

async fn watchers_only(db: &Db, me: &User) -> ApiResult<()> {
    crate::access::require(&crate::access::standing(db, me).await?, Act::WatchServer)
}

/// Lets a party (a member or an agent) watch the server, or no longer, as `by` decides (none: the server's command
/// line, as an admin). An admin grants it to anyone who is not an admin, and takes back any grant; a head an admin let
/// watch the server passes it on to a member or an agent, and takes back only what they passed on. Answers the party,
/// and those who may now; tells everyone.
pub async fn grant(state: &AppState, by: Option<&Access>, user_id: Id, on: bool) -> ApiResult<(User, Vec<Id>)> {
    let user = crate::auth::user_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    if crate::access::powers(&state.db, &user).await?.admin {
        return Err(ApiError::BadRequest("An admin always may watch the server.".into()));
    }
    {
        let _writing = state.writes.lock().await;
        match by {
            Some(by) if !by.standing.powers.admin => {
                if access::workspace_role(&user) == Role::Head {
                    return Err(ApiError::BadRequest("A head is let watch the server by an admin.".into()));
                }
                if !on {
                    let theirs = crate::access::grants(&state.db).await?.iter().any(|g| {
                        g.user_id == user_id && g.power == crate::access::MONITOR_PASSED && g.granted_by == Some(by.me.id)
                    });
                    if !theirs {
                        return Err(ApiError::Forbidden("Only an admin, or the head who let them, takes this back.".into()));
                    }
                }
                crate::access::set_grant(&state.db, user_id, crate::access::MONITOR_PASSED, on, Some(by.me.id)).await?;
            }
            _ => {
                let by = by.map(|b| b.me.id);
                crate::access::set_grant(&state.db, user_id, crate::access::MONITOR, on, by).await?;
                if !on {
                    crate::access::set_grant(&state.db, user_id, crate::access::MONITOR_PASSED, false, None).await?;
                }
            }
        }
    }
    tracing::info!("@{} {} watch the server", user.username, if on { "may now" } else { "may no longer" });
    crate::access::tell_powers(state).await;
    Ok((user, granted(&state.db).await?))
}

/// `PUT /api/monitor/grants/{id}`: lets a party watch the server, or no longer (an admin; a head an admin let watch it,
/// for the members and agents). Answers those who may.
pub async fn set_grant(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<MonitorGrant>,
) -> ApiResult<Json<Vec<Id>>> {
    access.require(Act::GrantMonitor)?;
    to_completion(async move { Ok(Json(grant(&state, Some(&access), id, form.may_monitor).await?.1)) }).await
}

/// `GET /api/monitor`: the machine, the history kept and the latest sample (those who may watch).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<MonitorFrame>> {
    watchers_only(&state.db, &me).await?;
    Ok(Json(shared().opening()))
}

/// `GET /api/monitor/live`: the same, then each new sample, on a WebSocket (those who may watch).
pub async fn live(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Err(refused) = watchers_only(&state.db, &me).await {
        return refused.into_response();
    }
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(refused) => return refused.into_response(),
    };
    let session = crate::auth::session_hash(&headers).unwrap_or_default();
    upgrade.on_upgrade(move |socket| watch(socket, state.db, session))
}

/// The monitor's routes.
pub fn routes() -> Router<AppState> {
    Router::new().route("/monitor", get(view)).route("/monitor/live", get(live)).route("/monitor/grants/{id}", put(set_grant))
}

/// Whether the session (by its token's hash) is still open, and its person may still watch.
async fn still_watching(db: &Db, session: &str) -> bool {
    let condition = format!("id = (SELECT user_id FROM sessions WHERE token_hash = ?1 AND expires_at > {})", now());
    match crate::auth::user_where(db, &condition, session).await {
        Ok(Some((user, _))) => may_monitor(db, &user).await,
        _ => false,
    }
}

/// Shows the server to one viewer: what was kept, then each sample, until they leave or may no longer watch.
async fn watch(socket: WebSocket, db: Db, session: String) {
    let monitor = shared();
    let mut frames = monitor.frames.subscribe();
    let _watching = monitor.watch();
    let (mut outgoing, mut incoming) = socket.split();
    let Ok(opening) = serde_json::to_string(&monitor.opening()) else { return };
    if outgoing.send(WsMessage::Text(opening.into())).await.is_err() || !monitor.available {
        let _ = outgoing.close().await;
        return;
    }
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.tick().await; // the first tick is immediate; the right was just checked
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !still_watching(&db, &session).await {
                    break;
                }
            },
            frame = frames.recv() => match frame {
                Ok(text) => {
                    if outgoing.send(WsMessage::Text(text)).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            message = incoming.next() => match message {
                Some(Ok(WsMessage::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = outgoing.close().await;
}

// ---------------------------------------------------------------------------------------------------------------------
// The sampler.

/// The one monitor of the server: what it kept, and its viewers.
pub struct Monitor {
    /// Whether the system gives what the monitor reads.
    available: bool,
    machine: Machine,
    kept: Mutex<Kept>,
    /// Each sample, as the JSON frame the viewers are sent.
    frames: broadcast::Sender<Utf8Bytes>,
    watchers: AtomicUsize,
    /// Rung when the first viewer arrives, for a sample at once.
    wake: Notify,
    started: AtomicBool,
    /// The data folder's size, and when it was measured; and whether it is being measured.
    data_size: Mutex<Option<(u64, Instant)>>,
    measuring: AtomicBool,
}

#[derive(Default)]
struct Kept {
    history: VecDeque<Point>,
    latest: Option<Box<Sample>>,
}

/// The server's monitor.
fn shared() -> &'static Monitor {
    static SHARED: LazyLock<Monitor> = LazyLock::new(Monitor::new);
    &SHARED
}

/// A viewer, counted while it watches.
struct Watching(&'static Monitor);

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.watchers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Monitor {
    fn new() -> Self {
        let available = cfg!(target_os = "linux") && FsPath::new("/proc/stat").is_file();
        Self {
            available,
            machine: if available { read_machine() } else { Machine::default() },
            kept: Mutex::default(),
            frames: broadcast::channel(16).0,
            watchers: AtomicUsize::new(0),
            wake: Notify::new(),
            started: AtomicBool::new(false),
            data_size: Mutex::new(None),
            measuring: AtomicBool::new(false),
        }
    }

    /// What a viewer is told first.
    fn opening(&self) -> MonitorFrame {
        if !self.available {
            return MonitorFrame::Unavailable { reason: UNAVAILABLE.into() };
        }
        let kept = lock(&self.kept);
        MonitorFrame::Start {
            machine: self.machine.clone(),
            history: kept.history.iter().cloned().collect(),
            latest: kept.latest.clone(),
        }
    }

    /// Keeps a sample (its figures in the history, which reaches back `HISTORY_MS`), and sends it to the viewers.
    fn keep(&self, sample: Sample) {
        {
            let mut kept = lock(&self.kept);
            kept.history.push_back(Point::of(&sample));
            while kept.history.front().is_some_and(|p| p.at < sample.at - HISTORY_MS) {
                kept.history.pop_front();
            }
            kept.latest = Some(Box::new(sample.clone()));
        }
        if self.frames.receiver_count() > 0
            && let Ok(text) = serde_json::to_string(&MonitorFrame::Sample { sample: Box::new(sample) })
        {
            let _ = self.frames.send(text.into());
        }
    }

    fn watch(&'static self) -> Watching {
        if self.watchers.fetch_add(1, Ordering::SeqCst) == 0 {
            self.wake.notify_one();
        }
        Watching(self)
    }

    fn watched(&self) -> bool {
        self.watchers.load(Ordering::SeqCst) > 0
    }

    /// The data folder's size, as last measured.
    fn data_size(&self) -> Option<u64> {
        lock(&self.data_size).map(|(size, _)| size)
    }

    /// Measures the data folder again in the background, if it was not measured for `DATA_EVERY`.
    fn measure_data(&'static self, data: &FsPath) {
        let fresh = lock(&self.data_size).is_some_and(|(_, at)| at.elapsed() < DATA_EVERY);
        if fresh || self.measuring.swap(true, Ordering::SeqCst) {
            return;
        }
        let data = data.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let size = folder_size(&data);
            *lock(&self.data_size) = Some((size, Instant::now()));
            self.measuring.store(false, Ordering::SeqCst);
        });
    }
}

/// Starts the sampler, once, when the server starts (nothing on a system without `/proc`).
pub fn start(state: &AppState) {
    let monitor = shared();
    if !monitor.available || monitor.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let layout = state.layout.clone();
    tokio::spawn(async move {
        let reader = Arc::new(Mutex::new(Reader::new(layout.clone())));
        let mut gpus = Gpus::default();
        // A first reading, which the next one is measured against.
        let _ = read_now(&reader, Vec::new(), None).await;
        tokio::time::sleep(MIN_GAP).await;
        loop {
            let began = Instant::now();
            if monitor.watched() {
                monitor.measure_data(layout.root());
            }
            let cards = gpus.read().await;
            if let Some(sample) = read_now(&reader, cards, monitor.data_size()).await {
                monitor.keep(sample);
            }
            let pause = if monitor.watched() { WATCHED_EVERY } else { IDLE_EVERY };
            tokio::select! {
                () = tokio::time::sleep(pause.saturating_sub(began.elapsed())) => {}
                () = monitor.wake.notified() => tokio::time::sleep(MIN_GAP.saturating_sub(began.elapsed())).await,
            }
        }
    });
}

/// Reads a sample, off the async threads (it reads many small files).
async fn read_now(reader: &Arc<Mutex<Reader>>, gpus: Vec<Gpu>, data: Option<u64>) -> Option<Sample> {
    let reader = Arc::clone(reader);
    tokio::task::spawn_blocking(move || lock(&reader).read(gpus, data)).await.ok().flatten()
}

/// What the sampler remembers between two readings, to measure what happened in between.
struct Reader {
    layout: Layout,
    ticks_per_second: f64,
    page: u64,
    own: u32,
    /// When the last reading was, and the system's uptime then (in clock ticks).
    at: Option<(Instant, f64)>,
    cpu: Vec<CpuTimes>,
    disks: HashMap<String, (u64, u64)>,
    interfaces: HashMap<String, (u64, u64)>,
    /// Each process's start (in clock ticks since the system started) and processor time (in clock ticks).
    processes: HashMap<u32, (u64, u64)>,
    users: HashMap<u32, String>,
}

impl Reader {
    fn new(layout: Layout) -> Self {
        // SAFETY: sysconf only reads the system's configuration.
        let (ticks, page) = unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::sysconf(libc::_SC_PAGESIZE)) };
        #[allow(clippy::cast_precision_loss)]
        let ticks_per_second = if ticks > 0 { ticks as f64 } else { 100.0 };
        Self {
            layout,
            ticks_per_second,
            page: u64::try_from(page).ok().filter(|p| *p > 0).unwrap_or(4096),
            own: std::process::id(),
            at: None,
            cpu: Vec::new(),
            disks: HashMap::new(),
            interfaces: HashMap::new(),
            processes: HashMap::new(),
            users: HashMap::new(),
        }
    }

    /// The user named by a number, from the system's accounts (the number itself failing that).
    fn user(&mut self, uid: u32) -> String {
        self.users.entry(uid).or_insert_with(|| account_name(uid).unwrap_or_else(|| uid.to_string())).clone()
    }

    /// The user a process runs as.
    fn owner(&mut self, pid: u32) -> String {
        match std::fs::metadata(format!("/proc/{pid}")) {
            Ok(meta) => self.user(meta.uid()),
            Err(_) => String::new(),
        }
    }

    /// Reads a sample: what happened since the last reading (the first one has nothing to compare to: its shares and
    /// rates are 0).
    fn read(&mut self, mut gpus: Vec<Gpu>, data: Option<u64>) -> Option<Sample> {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let instant = Instant::now();
        let uptime = uptime_in(&read("/proc/uptime"));
        let elapsed = self.at.map(|(at, _)| instant.duration_since(at).as_secs_f64().max(0.001));
        let since_ticks = self.at.map(|(_, ticks)| ticks);
        self.at = Some((instant, uptime * self.ticks_per_second));

        let times = cpu_times(&stat);
        let shares: Vec<f32> = times.iter().enumerate().map(|(i, now)| busy_share(self.cpu.get(i), now)).collect();
        self.cpu = times;
        let cpu = Cpu {
            total: shares.first().copied().unwrap_or(0.0),
            cores: shares.get(1..).unwrap_or_default().to_vec(),
            load: load_in(&read("/proc/loadavg")),
        };
        let memory = memory_in(&read("/proc/meminfo"));

        let rate = |now: u64, before: Option<u64>| match (elapsed, before) {
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (Some(seconds), Some(before)) => (now.saturating_sub(before) as f64 / seconds) as u64,
            _ => 0,
        };
        let counted = disk_counts(&read("/proc/diskstats"), whole_disk);
        let disks = counted
            .iter()
            .map(|(name, sectors_read, sectors_written)| {
                let before = self.disks.get(name);
                DiskIo {
                    name: name.clone(),
                    read: rate(sectors_read * 512, before.map(|b| b.0 * 512)),
                    written: rate(sectors_written * 512, before.map(|b| b.1 * 512)),
                }
            })
            .collect();
        self.disks = counted.into_iter().map(|(name, r, w)| (name, (r, w))).collect();
        let counted: Vec<(String, u64, u64)> = interface_counts(&read("/proc/net/dev"))
            .into_iter()
            .filter(|(name, rx, tx)| shown_interface(name, *rx, *tx))
            .collect();
        let interfaces = counted
            .iter()
            .map(|(name, received, sent)| {
                let before = self.interfaces.get(name);
                Interface {
                    name: name.clone(),
                    received: rate(*received, before.map(|b| b.0)),
                    sent: rate(*sent, before.map(|b| b.1)),
                }
            })
            .collect();
        self.interfaces = counted.into_iter().map(|(name, rx, tx)| (name, (rx, tx))).collect();

        let (by_cpu, by_memory, mut polybius) = self.processes(elapsed, since_ticks);
        polybius.database = [self.layout.database(), self.layout.database_log()]
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|m| m.len())
            .sum();
        polybius.data = data;
        polybius.agent = agent_load(&self.layout);
        for gpu in &mut gpus {
            for process in &mut gpu.processes {
                process.user = self.owner(process.pid);
            }
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let uptime = uptime as u64;
        Some(Sample {
            at: now(),
            uptime,
            cpu,
            memory,
            filesystems: filesystems(&read("/proc/self/mounts")),
            disks,
            interfaces,
            gpus,
            sensors: sensors(),
            by_cpu,
            by_memory,
            polybius,
        })
    }

    /// Every process's share of a core since the last reading and its memory: those using the processors most, those
    /// using the most memory, and Polybius (itself, and with everything it runs).
    fn processes(&mut self, elapsed: Option<f64>, since_ticks: Option<f64>) -> (Vec<Process>, Vec<Process>, Own) {
        let mut found: Vec<(u32, ProcessStat, f32)> = Vec::new();
        let mut seen = HashMap::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let Some(stat) = std::fs::read_to_string(entry.path().join("stat")).ok().and_then(|t| process_stat(&t)) else {
                continue;
            };
            let before = self.processes.get(&pid).filter(|(start, _)| *start == stat.start).map(|(_, ticks)| *ticks);
            // A process started since the last reading spent all its time since then.
            #[allow(clippy::cast_precision_loss)]
            let born = since_ticks.is_some_and(|since| stat.start as f64 > since);
            let spent = match (before, born) {
                (Some(before), _) => stat.ticks.saturating_sub(before),
                (None, true) => stat.ticks,
                (None, false) => 0,
            };
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let share = elapsed.map_or(0.0, |seconds| (spent as f64 / self.ticks_per_second / seconds * 100.0) as f32);
            seen.insert(pid, (stat.start, stat.ticks));
            found.push((pid, stat, share));
        }
        self.processes = seen;
        let parents: HashMap<u32, u32> = found.iter().map(|(pid, stat, _)| (*pid, stat.parent)).collect();
        let mut known: HashMap<u32, bool> = HashMap::new();
        let mut own = Own::default();
        for (pid, stat, share) in &found {
            let memory = stat.resident * self.page;
            if *pid == self.own {
                own.cpu = *share;
                own.memory = memory;
            }
            if descends(*pid, self.own, &parents, &mut known) {
                own.tree_cpu += share;
                own.tree_memory += memory;
                own.children += u32::from(*pid != self.own);
            }
        }
        let process = |(pid, stat, share): &(u32, ProcessStat, f32)| Process {
            pid: *pid,
            name: stat.name.clone(),
            user: String::new(),
            cpu: *share,
            memory: stat.resident * self.page,
        };
        let mut busy: Vec<&(u32, ProcessStat, f32)> = found.iter().filter(|(_, _, share)| *share >= 0.1).collect();
        busy.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        let mut by_cpu: Vec<Process> = busy.into_iter().take(TOP).map(process).collect();
        let mut heavy: Vec<&(u32, ProcessStat, f32)> = found.iter().filter(|(_, stat, _)| stat.resident > 0).collect();
        heavy.sort_by(|a, b| b.1.resident.cmp(&a.1.resident).then(a.0.cmp(&b.0)));
        let mut by_memory: Vec<Process> = heavy.into_iter().take(TOP).map(process).collect();
        for p in by_cpu.iter_mut().chain(by_memory.iter_mut()) {
            p.user = self.owner(p.pid);
        }
        (by_cpu, by_memory, own)
    }
}

/// Whether `pid` is `root` or runs under it (its parent, or its parent's, and so on), remembering what it learns.
fn descends(pid: u32, root: u32, parents: &HashMap<u32, u32>, known: &mut HashMap<u32, bool>) -> bool {
    let mut path = Vec::new();
    let mut at = pid;
    let answer = loop {
        if at == root {
            break true;
        }
        if let Some(answer) = known.get(&at) {
            break *answer;
        }
        match parents.get(&at) {
            Some(parent) if *parent != 0 && *parent != at && path.len() < 4096 => {
                path.push(at);
                at = *parent;
            }
            _ => break false,
        }
    };
    known.insert(pid, answer);
    for step in path {
        known.insert(step, answer);
    }
    answer
}

/// The agent's work, when it has one.
fn agent_load(layout: &Layout) -> Option<AgentLoad> {
    crate::agents::configured()?;
    let work = crate::jobs::snapshot();
    let sessions = crate::resident::activity();
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Some(AgentLoad {
        work: count(work.len()),
        waiting: count(work.iter().filter(|j| j.waiting).count()),
        sessions: count(sessions.len()),
        sessions_at_work: count(sessions.iter().filter(|(_, busy, _, _)| *busy).count()),
        subagents: count(crate::subagents::at_work()),
        building: build_slot_taken(&layout.build_lock()),
    })
}

/// Whether a build holds the build slot's lock (none if it could not be told): a shared lock is tried, and let go at
/// once if it was free.
fn build_slot_taken(lock_file: &FsPath) -> Option<bool> {
    let file = std::fs::File::open(lock_file).ok()?;
    // SAFETY: flock only uses the descriptor, which `file` keeps open meanwhile.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        // SAFETY: as above.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        return Some(false);
    }
    (std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)).then_some(true)
}

/// What a folder holds on disk (each file once, however many links it has; links not followed).
fn folder_size(root: &FsPath) -> u64 {
    let mut total = 0;
    let mut seen = HashSet::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                folders.push(entry.path());
            } else if !meta.file_type().is_symlink() && (meta.nlink() <= 1 || seen.insert((meta.dev(), meta.ino()))) {
                total += meta.blocks() * 512;
            }
        }
    }
    total
}

/// A user's name, from the system's accounts.
fn account_name(uid: u32) -> Option<String> {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes the entry into `entry`, its strings into `buffer` (both outlive their reading below),
    // and points `found` at `entry` if it found one.
    let code = unsafe { libc::getpwuid_r(uid, entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found) };
    if code != 0 || found.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so the entry is filled in, and its name is a NUL-terminated string in `buffer`.
    let name = unsafe { entry.assume_init().pw_name };
    // SAFETY: as above.
    (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------------------------------------------------
// What the system's files say.

/// The machine, as the system describes it.
fn read_machine() -> Machine {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let system = read("/etc/os-release")
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim().trim_matches('"').to_owned())
        .unwrap_or_else(|| "Linux".to_owned());
    let processor = read("/proc/cpuinfo")
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            matches!(key.trim(), "model name" | "Model" | "Hardware").then(|| value.trim().to_owned())
        })
        .unwrap_or_default();
    Machine {
        host: read("/proc/sys/kernel/hostname").trim().to_owned(),
        system,
        kernel: read("/proc/sys/kernel/osrelease").trim().to_owned(),
        processor,
        cores: u32::try_from(cpu_times(&read("/proc/stat")).len().saturating_sub(1)).unwrap_or(0),
    }
}

/// The processors' time (in clock ticks): all of it, and the idle part (waiting for disks included). The first is all
/// the processors together, then each core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuTimes {
    all: u64,
    idle: u64,
}

/// The processors' time, from `/proc/stat`.
fn cpu_times(stat: &str) -> Vec<CpuTimes> {
    stat.lines()
        .filter(|line| line.starts_with("cpu"))
        .map(|line| {
            let values: Vec<u64> = line.split_whitespace().skip(1).take(8).map(|v| v.parse().unwrap_or(0)).collect();
            let at = |i: usize| values.get(i).copied().unwrap_or(0);
            CpuTimes { all: values.iter().sum(), idle: at(3) + at(4) }
        })
        .collect()
}

/// The share of time a processor was busy between two readings, in percent.
fn busy_share(before: Option<&CpuTimes>, now: &CpuTimes) -> f32 {
    let Some(before) = before else { return 0.0 };
    let all = now.all.saturating_sub(before.all);
    let idle = now.idle.saturating_sub(before.idle).min(all);
    if all == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let share = (all - idle) as f32 / all as f32 * 100.0;
    share
}

/// The load averages, from `/proc/loadavg`.
fn load_in(text: &str) -> [f32; 3] {
    let mut values = text.split_whitespace().map(|v| v.parse().unwrap_or(0.0));
    [values.next().unwrap_or(0.0), values.next().unwrap_or(0.0), values.next().unwrap_or(0.0)]
}

/// The seconds since the system started, from `/proc/uptime`.
fn uptime_in(text: &str) -> f64 {
    text.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// The memory, from `/proc/meminfo`, counted as `free` counts it.
fn memory_in(text: &str) -> Memory {
    let values: HashMap<&str, u64> = text
        .lines()
        .filter_map(|line| {
            let (key, rest) = line.split_once(':')?;
            Some((key.trim(), rest.split_whitespace().next()?.parse::<u64>().ok()? * 1024))
        })
        .collect();
    let at = |key: &str| values.get(key).copied().unwrap_or(0);
    let total = at("MemTotal");
    let free = at("MemFree");
    let available = values.get("MemAvailable").copied().unwrap_or(free).min(total);
    Memory {
        total,
        used: total - available,
        cached: at("Buffers") + at("Cached") + at("SReclaimable"),
        free,
        available,
        swap_total: at("SwapTotal"),
        swap_used: at("SwapTotal").saturating_sub(at("SwapFree")),
    }
}

/// A path as `/proc/mounts` writes it, its spaces and other characters as octal escapes (`\040`).
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes.get(i + 1..i + 4).filter(|digits| digits.iter().all(|d| (b'0'..=b'7').contains(d)));
        if bytes[i] == b'\\'
            && let Some(digits) = octal
            && let Ok(code) = u8::from_str_radix(&String::from_utf8_lossy(digits), 8)
        {
            out.push(code);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The filesystems on disks, from `/proc/self/mounts`: device, mount point and type, each device once (at its shortest
/// mount point), in the order of their mount points. Not the system's own (in memory, the kernel's), not loop devices
/// (packages mounted as images), not network filesystems (one that stops answering would hold the sampler).
fn disk_mounts(mounts: &str) -> Vec<(String, String, String)> {
    let mut by_device: HashMap<String, (String, String)> = HashMap::new();
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let (Some(device), Some(mount), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let on_disk = (device.starts_with("/dev/") && !device.starts_with("/dev/loop")) || kind == "zfs";
        if !on_disk || matches!(kind, "squashfs" | "iso9660" | "udf" | "tmpfs" | "devtmpfs" | "overlay") {
            continue;
        }
        let (device, mount) = (unescape(device), unescape(mount));
        match by_device.get(&device) {
            Some((kept, _)) if kept.len() <= mount.len() => {}
            _ => {
                by_device.insert(device, (mount, kind.to_owned()));
            }
        }
    }
    let mut found: Vec<(String, String, String)> =
        by_device.into_iter().map(|(device, (mount, kind))| (device, mount, kind)).collect();
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
}

/// Each filesystem on a disk, and how full it is.
fn filesystems(mounts: &str) -> Vec<Filesystem> {
    disk_mounts(mounts)
        .into_iter()
        .filter_map(|(device, mount, kind)| {
            let path = CString::new(mount.as_str()).ok()?;
            let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
            // SAFETY: statvfs writes into `stats`, read only once it succeeded.
            if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
                return None;
            }
            // SAFETY: statvfs succeeded.
            let stats = unsafe { stats.assume_init() };
            #[allow(clippy::unnecessary_cast)]
            let (blocks, free, available, size) =
                (stats.f_blocks as u64, stats.f_bfree as u64, stats.f_bavail as u64, stats.f_frsize as u64);
            let total = blocks * size;
            (total > 0).then(|| Filesystem {
                mount,
                device,
                kind,
                total,
                used: blocks.saturating_sub(free) * size,
                available: available * size,
            })
        })
        .collect()
}

/// Whether a block device is a whole disk (not a partition, nor a device made over disks, nor one in memory).
fn whole_disk(name: &str) -> bool {
    !["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"].iter().any(|kind| name.starts_with(kind))
        && FsPath::new("/sys/block").join(name.replace('/', "!")).exists()
}

/// Each disk's sectors read and written (of 512 bytes), from `/proc/diskstats`.
fn disk_counts(text: &str, disk: impl Fn(&str) -> bool) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let name = *fields.get(2)?;
            if !disk(name) {
                return None;
            }
            Some((name.to_owned(), fields.get(5)?.parse().ok()?, fields.get(9)?.parse().ok()?))
        })
        .collect()
}

/// Each network interface's bytes received and sent, from `/proc/net/dev`.
fn interface_counts(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let values: Vec<u64> = rest.split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
            Some((name.trim().to_owned(), *values.first()?, *values.get(8)?))
        })
        .collect()
}

/// Whether an interface is shown: not the loopback, not one that is down, not one that never carried anything.
fn shown_interface(name: &str, received: u64, sent: u64) -> bool {
    let state = std::fs::read_to_string(format!("/sys/class/net/{name}/operstate")).unwrap_or_default();
    name != "lo" && state.trim() != "down" && received + sent > 0
}

/// What `/proc/PID/stat` says of a process.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessStat {
    name: String,
    parent: u32,
    /// Processor time spent, in clock ticks (user and system).
    ticks: u64,
    /// When it started, in clock ticks since the system started.
    start: u64,
    /// Its resident memory, in pages.
    resident: u64,
}

/// A process's `/proc/PID/stat` (its name is between the first `(` and the last `)`: it may hold spaces and
/// brackets).
fn process_stat(text: &str) -> Option<ProcessStat> {
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let name = text.get(open + 1..close)?.to_owned();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    let number = |i: usize| rest.get(i).and_then(|v| v.parse::<u64>().ok());
    Some(ProcessStat {
        name,
        parent: u32::try_from(number(1)?).ok()?,
        ticks: number(11)? + number(12)?,
        start: number(19)?,
        resident: rest.get(21).and_then(|v| v.parse::<i64>().ok()).map_or(0, |pages| u64::try_from(pages).unwrap_or(0)),
    })
}

/// The temperatures the system reports: one per sensor chip (its first reading, usually the package's or the whole
/// device's), else one per thermal zone.
fn sensors() -> Vec<Sensor> {
    let read = |path: &FsPath| std::fs::read_to_string(path).ok().map(|t| t.trim().to_owned());
    let celsius = |path: &FsPath| {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        read(path)
            .and_then(|t| t.parse::<i64>().ok())
            .map(|milli| (milli as f64 / 1000.0) as f32)
            .filter(|c| (-40.0..=150.0).contains(c))
    };
    let mut chips: Vec<PathBuf> =
        std::fs::read_dir("/sys/class/hwmon").into_iter().flatten().flatten().map(|e| e.path()).collect();
    chips.sort();
    let mut found = Vec::new();
    for chip in chips {
        let first = std::fs::read_dir(&chip)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                name.strip_prefix("temp")?.strip_suffix("_input")?.parse::<u32>().ok()
            })
            .min();
        let Some(index) = first else { continue };
        let Some(value) = celsius(&chip.join(format!("temp{index}_input"))) else { continue };
        let chip_name = read(&chip.join("name")).unwrap_or_else(|| "sensor".to_owned());
        let name = match read(&chip.join(format!("temp{index}_label"))) {
            Some(label) if !label.is_empty() && label != chip_name => format!("{chip_name} · {label}"),
            _ => chip_name,
        };
        found.push(Sensor { name, celsius: value });
    }
    if found.is_empty() {
        let mut zones: Vec<PathBuf> = std::fs::read_dir("/sys/class/thermal")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("thermal_zone")))
            .collect();
        zones.sort();
        for zone in zones {
            if let Some(value) = celsius(&zone.join("temp")) {
                found.push(Sensor { name: read(&zone.join("type")).unwrap_or_else(|| "zone".to_owned()), celsius: value });
            }
        }
    }
    found.truncate(SENSORS);
    found
}

// ---------------------------------------------------------------------------------------------------------------------
// The graphics cards.

/// The graphics cards, through `nvidia-smi`: asked again only after a while when it is not there, or failed.
#[derive(Default)]
struct Gpus {
    retry_at: Option<Instant>,
}

/// Why `nvidia-smi` said nothing.
enum Silent {
    Absent,
    Failed,
}

impl Gpus {
    async fn read(&mut self) -> Vec<Gpu> {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return Vec::new();
        }
        let query = "--query-gpu=index,uuid,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,\
                     power.limit";
        let cards = match nvidia_smi(&[query, "--format=csv,noheader,nounits"]).await {
            Ok(text) => gpus_in(&text),
            Err(silent) => {
                let wait = if matches!(silent, Silent::Absent) { GPU_ABSENT_RETRY } else { GPU_FAILED_RETRY };
                self.retry_at = Some(Instant::now() + wait);
                return Vec::new();
            }
        };
        if cards.is_empty() {
            self.retry_at = Some(Instant::now() + GPU_FAILED_RETRY);
            return Vec::new();
        }
        let apps = nvidia_smi(&["--query-compute-apps=gpu_uuid,pid,process_name,used_memory", "--format=csv,noheader,nounits"])
            .await
            .map(|text| gpu_processes_in(&text))
            .unwrap_or_default();
        cards
            .into_iter()
            .map(|(uuid, mut gpu)| {
                gpu.processes = apps.iter().filter(|(on, _)| *on == uuid).map(|(_, p)| p.clone()).collect();
                gpu
            })
            .collect()
    }
}

/// What `nvidia-smi` prints when asked `args`, within `GPU_TIMEOUT`.
async fn nvidia_smi(args: &[&str]) -> Result<String, Silent> {
    let child = tokio::process::Command::new("nvidia-smi")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Silent::Absent } else { Silent::Failed })?;
    match tokio::time::timeout(GPU_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        _ => Err(Silent::Failed),
    }
}

/// A figure `nvidia-smi` printed, unless it said it has none (`[N/A]`, `[Not Supported]`).
fn figure(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// MiB, as `nvidia-smi` counts memory, in bytes.
fn mebibytes(text: &str) -> Option<u64> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    figure(text).filter(|v| *v >= 0.0).map(|v| (f64::from(v) * 1_048_576.0) as u64)
}

/// The cards, each with its UUID (which its processes name), from `--query-gpu=index,uuid,name,utilization.gpu,
/// memory.used,memory.total,temperature.gpu,power.draw,power.limit --format=csv,noheader,nounits`.
fn gpus_in(text: &str) -> Vec<(String, Gpu)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            if fields.len() < 9 {
                return None;
            }
            let gpu = Gpu {
                index: fields[0].parse().ok()?,
                name: fields[2].to_owned(),
                utilisation: figure(fields[3]),
                memory_used: mebibytes(fields[4]),
                memory_total: mebibytes(fields[5]),
                temperature: figure(fields[6]),
                power: figure(fields[7]),
                power_limit: figure(fields[8]),
                processes: Vec::new(),
            };
            Some((fields[1].to_owned(), gpu))
        })
        .collect()
}

/// The processes on the cards, each with its card's UUID, from `--query-compute-apps=gpu_uuid,pid,process_name,
/// used_memory --format=csv,noheader,nounits` (the program's name only, not its folder).
fn gpu_processes_in(text: &str) -> Vec<(String, GpuProcess)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            if fields.len() < 4 {
                return None;
            }
            let name = fields[2].rsplit('/').next().unwrap_or(fields[2]).to_owned();
            let process = GpuProcess { pid: fields[1].parse().ok()?, name, user: String::new(), memory: mebibytes(fields[3]) };
            Some((fields[0].to_owned(), process))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::Event;

    #[test]
    fn the_processors_are_read() {
        let before = "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\ncpu1 50 0 50 400 0 0 0 0 0 0\nintr 1\n";
        let after = "cpu  200 0 200 1400 200 0 0 0 0 0\ncpu0 150 0 150 500 0 0 0 0 0 0\ncpu1 50 0 50 900 200 0 0 0 0 0\n";
        let (before, after) = (cpu_times(before), cpu_times(after));
        assert_eq!(before.len(), 3);
        assert_eq!(after[0], CpuTimes { all: 2000, idle: 1600 });
        assert!((busy_share(Some(&before[0]), &after[0]) - 20.0).abs() < 0.01);
        assert!((busy_share(Some(&before[1]), &after[1]) - 66.666).abs() < 0.01);
        // Waiting for a disk is idle time.
        assert!(busy_share(Some(&before[2]), &after[2]).abs() < 0.01);
        assert!(busy_share(None, &after[0]).abs() < 0.01);
        assert!(busy_share(Some(&after[0]), &after[0]).abs() < 0.01);
        assert_eq!(load_in("0.52 1.10 2.00 3/900 12345\n"), [0.52, 1.10, 2.00]);
        assert!((uptime_in("12345.67 40000.00\n") - 12345.67).abs() < 0.001);
    }

    #[test]
    fn the_memory_is_counted_as_free_counts_it() {
        let text = "MemTotal:       16000000 kB\nMemFree:         2000000 kB\nMemAvailable:    9000000 kB\n\
                    Buffers:          500000 kB\nCached:          6000000 kB\nSReclaimable:     400000 kB\n\
                    SwapTotal:       4000000 kB\nSwapFree:        3000000 kB\n";
        let memory = memory_in(text);
        assert_eq!(memory.total, 16_000_000 * 1024);
        assert_eq!(memory.used, 7_000_000 * 1024);
        assert_eq!(memory.cached, 6_900_000 * 1024);
        assert_eq!(memory.free, 2_000_000 * 1024);
        assert_eq!(memory.available, 9_000_000 * 1024);
        assert_eq!((memory.swap_total, memory.swap_used), (4_000_000 * 1024, 1_000_000 * 1024));
        assert_eq!(memory_in(""), Memory::default());
    }

    #[test]
    fn only_filesystems_on_disks_count_each_once() {
        let mounts = "sysfs /sys sysfs rw 0 0\nproc /proc proc rw 0 0\n/dev/nvme0n1p2 / ext4 rw 0 0\n\
                      tmpfs /run tmpfs rw 0 0\n/dev/nvme0n1p1 /boot/efi vfat rw 0 0\n\
                      /dev/loop3 /snap/core/1 squashfs ro 0 0\n/dev/nvme0n1p2 /var/lib/bound ext4 rw 0 0\n\
                      /dev/sda1 /mnt/my\\040disk btrfs rw 0 0\ntank/data /tank/data zfs rw 0 0\n\
                      server:/export /mnt/nfs nfs4 rw 0 0\noverlay /var/lib/docker/x overlay rw 0 0\n";
        let found = disk_mounts(mounts);
        let mounts: Vec<&str> = found.iter().map(|(_, mount, _)| mount.as_str()).collect();
        assert_eq!(mounts, ["/", "/boot/efi", "/mnt/my disk", "/tank/data"]);
        assert_eq!(found[2], ("/dev/sda1".to_owned(), "/mnt/my disk".to_owned(), "btrfs".to_owned()));
        assert_eq!(unescape("a\\040b\\011c\\"), "a b\tc\\");
    }

    #[test]
    fn disks_and_interfaces_are_counted() {
        let stats = "   8       0 sda 100 0 2048 10 50 0 4096 20 0 0 0\n   8       1 sda1 90 0 2000 10 40 0 4000 20 0 0 0\n\
                     7       0 loop0 1 0 8 0 0 0 0 0 0 0 0\n";
        assert_eq!(disk_counts(stats, |name| name == "sda"), [("sda".to_owned(), 2048, 4096)]);
        let net = "Inter-|   Receive                            |  Transmit\n face |bytes    packets errs drop fifo frame \
                   compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 500 5 0 0 0 0 0 0 \
                   500 5 0 0 0 0 0 0\n  eth0: 123456 100 0 0 0 0 0 0 654321 90 0 0 0 0 0 0\n";
        assert_eq!(interface_counts(net), [("lo".to_owned(), 500, 500), ("eth0".to_owned(), 123_456, 654_321)]);
        assert!(!shown_interface("lo", 500, 500));
        assert!(!shown_interface("unused0", 0, 0));
    }

    #[test]
    fn a_process_is_read_whatever_its_name() {
        let text = "4242 (tmux: server) (1)) S 1 4242 4242 0 -1 4194560 300 0 0 0 150 50 0 0 20 0 1 0 98765 \
                    123456789 2500 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";
        let stat = process_stat(text).unwrap();
        assert_eq!(
            stat,
            ProcessStat { name: "tmux: server) (1)".to_owned(), parent: 1, ticks: 200, start: 98_765, resident: 2500 }
        );
        assert!(process_stat("12 (short) S 1").is_none());
        let parents = HashMap::from([(10, 1), (11, 10), (12, 11), (13, 1), (1, 0)]);
        let mut known = HashMap::new();
        assert!(descends(12, 10, &parents, &mut known));
        assert!(descends(10, 10, &parents, &mut known));
        assert!(!descends(13, 10, &parents, &mut known));
        assert!(!descends(99, 10, &parents, &mut known));
        assert_eq!(known.get(&11), Some(&true));
    }

    #[test]
    fn the_graphics_cards_are_read() {
        let cards = "0, GPU-aaaa, NVIDIA GeForce RTX 4090, 87, 20480, 24564, 71, 312.45, 450.00\n\
                     1, GPU-bbbb, NVIDIA T4, [N/A], 0, 15360, 40, [Not Supported], [N/A]\n";
        let found = gpus_in(cards);
        assert_eq!(found.len(), 2);
        let (uuid, gpu) = &found[0];
        assert_eq!(uuid, "GPU-aaaa");
        assert_eq!((gpu.index, gpu.name.as_str()), (0, "NVIDIA GeForce RTX 4090"));
        assert_eq!(gpu.utilisation, Some(87.0));
        assert_eq!((gpu.memory_used, gpu.memory_total), (Some(20_480 * 1_048_576), Some(24_564 * 1_048_576)));
        assert_eq!((gpu.temperature, gpu.power, gpu.power_limit), (Some(71.0), Some(312.45), Some(450.0)));
        assert_eq!((found[1].1.utilisation, found[1].1.power, found[1].1.power_limit), (None, None, None));
        let apps = gpu_processes_in("GPU-aaaa, 777, /usr/bin/python3, 20000\nGPU-bbbb, 778, train, [N/A]\nbad line\n");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].0, "GPU-aaaa");
        assert_eq!(
            apps[0].1,
            GpuProcess { pid: 777, name: "python3".into(), user: String::new(), memory: Some(20_000 * 1_048_576) }
        );
        assert_eq!(apps[1].1.memory, None);
        assert!(gpus_in("NVIDIA-SMI has failed\n").is_empty());
    }

    #[tokio::test]
    async fn this_system_is_sampled() {
        if !FsPath::new("/proc/stat").is_file() {
            return;
        }
        let data = std::env::temp_dir().join(format!("polybius-monitor-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("polybius.db"), vec![0; 4096]).unwrap();
        let mut reader = Reader::new(Layout::legacy(&data));
        let first = reader.read(Vec::new(), None).unwrap();
        assert!(first.cpu.total.abs() < f32::EPSILON, "the first reading has nothing to compare to");
        // Some work, for the second reading to see.
        let spun = Instant::now();
        let mut x = 0_u64;
        while spun.elapsed() < Duration::from_millis(150) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let second = reader.read(Vec::new(), Some(12_345)).unwrap();
        assert!((0.0..=100.0).contains(&second.cpu.total));
        assert!(second.cpu.cores.iter().all(|c| (0.0..=100.0).contains(c)));
        assert!(second.memory.total > 0 && second.memory.used <= second.memory.total);
        assert!(second.polybius.memory > 0, "the process itself is found");
        assert!(second.polybius.tree_memory >= second.polybius.memory);
        assert!(second.polybius.cpu > 0.0, "it was busy");
        assert_eq!((second.polybius.database, second.polybius.data), (4096, Some(12_345)));
        assert!(second.by_memory.len() <= TOP && second.by_cpu.len() <= TOP);
        assert!(second.by_memory.windows(2).all(|w| w[0].memory >= w[1].memory));
        assert!(folder_size(&data) >= 4096);
        let machine = read_machine();
        assert!(machine.cores >= 1);
        assert_eq!(usize::try_from(machine.cores).unwrap(), second.cpu.cores.len());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_history_reaches_back_ten_minutes() {
        let monitor = Monitor::new();
        for at in [0, 60_000, HISTORY_MS, HISTORY_MS + 90_000] {
            monitor.keep(Sample { at, ..Sample::default() });
        }
        let MonitorFrame::Start { history, latest, .. } = monitor.opening() else {
            assert!(!monitor.available);
            return;
        };
        let kept: Vec<i64> = history.iter().map(|p| p.at).collect();
        assert_eq!(kept, [HISTORY_MS, HISTORY_MS + 90_000]);
        assert_eq!(latest.map(|s| s.at), Some(HISTORY_MS + 90_000));
    }

    #[tokio::test]
    async fn admins_decide_who_watches_the_server_and_heads_pass_it_on() {
        let (state, data, users) = crate::deploy::tests::people("monitor").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        assert!(may_monitor(&state.db, ada).await);
        assert!(!may_monitor(&state.db, bo).await && !may_monitor(&state.db, claude).await);
        let refused = view(State(state.clone()), CurrentUser(bo.clone())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(view(State(state.clone()), CurrentUser(ada.clone())).await.is_ok());
        let put = |by: User, id: Id, on: bool| {
            let state = state.clone();
            async move {
                let access = crate::access::tests::as_access(&state, &by).await;
                set_grant(State(state.clone()), access, Path(id), Json(MonitorGrant { may_monitor: on })).await.map(|j| j.0)
            }
        };
        // A member may not let anyone, even themselves.
        assert!(matches!(put(bo.clone(), bo.id, true).await, Err(ApiError::Forbidden(_))));
        let mut heard = state.live.listen();
        assert_eq!(put(ada.clone(), bo.id, true).await.unwrap(), [bo.id]);
        let heard = heard.drain();
        let holders = vec![polybius_protocol::MonitorHolder { user_id: bo.id, granted_by: Some(ada.id) }];
        assert!(heard.iter().any(|(to, e)| to.is_none() && *e == Event::MonitorHolders(holders.clone())));
        assert!(heard.iter().any(|(to, e)| *to == Some(vec![bo.id]) && matches!(e, Event::PowersChanged(p) if p.may_monitor)));
        assert!(may_monitor(&state.db, bo).await && !may_monitor(&state.db, cy).await);
        assert!(view(State(state.clone()), CurrentUser(bo.clone())).await.is_ok());
        assert_eq!(put(ada.clone(), claude.id, true).await.unwrap(), [bo.id, claude.id]);
        assert_eq!(put(ada.clone(), bo.id, false).await.unwrap(), [claude.id]);
        assert!(!may_monitor(&state.db, bo).await);
        assert!(matches!(put(ada.clone(), ada.id, false).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(put(ada.clone(), 999, true).await, Err(ApiError::NotFound(_))));
        assert!(put(ada.clone(), claude.id, false).await.unwrap().is_empty());

        // A head passes it on to members and agents once an admin let them watch, and takes back only what they passed on.
        state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE id = ?1", [bo.id]).await.unwrap();
        assert!(matches!(put(bo.clone(), cy.id, true).await, Err(ApiError::Forbidden(_))));
        assert_eq!(put(ada.clone(), bo.id, true).await.unwrap(), [bo.id]);
        assert_eq!(put(bo.clone(), cy.id, true).await.unwrap(), [bo.id, cy.id]);
        assert_eq!(put(bo.clone(), claude.id, true).await.unwrap(), [bo.id, cy.id, claude.id]);
        assert!(may_monitor(&state.db, cy).await && may_monitor(&state.db, claude).await);
        // (Never to an admin, and one level only: a member passes nothing on.)
        assert!(matches!(put(bo.clone(), ada.id, true).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(put(cy.clone(), claude.id, false).await, Err(ApiError::Forbidden(_))));
        assert_eq!(put(bo.clone(), claude.id, false).await.unwrap(), [bo.id, cy.id]);
        assert_eq!(put(ada.clone(), claude.id, true).await.unwrap(), [bo.id, cy.id, claude.id]);
        assert!(matches!(put(bo.clone(), claude.id, false).await, Err(ApiError::Forbidden(_))));
        // The head's own grant taken back, what they passed on lapses; what an admin granted stays.
        assert_eq!(put(ada.clone(), bo.id, false).await.unwrap(), [claude.id]);
        assert!(!may_monitor(&state.db, cy).await && may_monitor(&state.db, claude).await);
        assert_eq!(crate::db::setting(&state.db, GRANTS_KEY).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
