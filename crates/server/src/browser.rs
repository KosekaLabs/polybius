//! The agents' browser: one headless browser on the server (Chrome for Testing's `chrome-headless-shell`, downloaded on
//! first use beside the models, or the one `POLYBIUS_BROWSER` names), contained (see `work::browser`), driven over the
//! DevTools protocol through a pipe (no port anyone else could reach). Each agent browses in a profile of its own (a
//! browser context: its cookies and logins apart from every other agent's), in tabs of its own, as people have
//! terminals: it lists them (only its own, and those shared with it), names them, closes them, and shares one with
//! another agent, the very tab, as it is (its page, its logins, where it is in it). A page reaches the agent as the text
//! people see on it, each element one can act on given an id (`page.js`); the agent clicks, types, presses a key,
//! scrolls, goes back or forward, and looks at the page (a screenshot) or at one image by its id, loaded only when
//! asked so its context stays light.
//!
//! The tabs are kept, each workspace's apart (`Layout::browser_tabs`): the browser stops when no agent used it for a while, and
//! with a restart; a tab kept is opened again at its address the next time it is used (what was typed in it, and the
//! logins, are gone with the browser).

use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use polybius_protocol::{BrowserAction, BrowserActionKind, BrowserWatch, Id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use crate::layout::Layout;

pub mod watching;

/// Where Chrome for Testing says which version is the latest good one, with where to download it.
const VERSIONS: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

/// The browser's program, inside the folder its archive unpacks to.
const PROGRAM: &str = "chrome-headless-shell-linux64/chrome-headless-shell";

/// The most tabs an agent keeps open of its own.
pub const MOST_TABS: usize = 12;

/// How long the browser runs unused before it stops (its tabs kept, to open again).
const IDLE: Duration = Duration::from_secs(15 * 60);

/// The size of a tab's window.
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;

/// The most characters of a page's text given at once (the agent asks for the rest from where it stopped).
pub const PAGE_CHARS: usize = 12_000;

/// How long a page may take to load before what is there is read all the same.
const LOAD_WAIT: Duration = Duration::from_secs(20);

/// How long the browser may take to answer one command.
const ANSWER_WAIT: Duration = Duration::from_secs(40);

/// The script that reads a page (see its own words).
const PAGE_SCRIPT: &str = include_str!("browser/page.js");

/// A tab, as kept: whose it is, its name if its agent gave it one, where it was last, and the agents it is shared with.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tab {
    pub id: u32,
    pub owner: Id,
    #[serde(default)]
    pub name: Option<String>,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub shared: Vec<Id>,
    /// When it was opened and last used (Unix milliseconds).
    #[serde(default)]
    pub opened: i64,
    #[serde(default)]
    pub used: i64,
    /// The person the agent opened it for (whose request it was working on): they may watch it, as the heads may.
    #[serde(default)]
    pub opened_for: Option<Id>,
    /// The browser's target and session for it while it is open there, in which run of the browser.
    #[serde(skip)]
    live: Option<Live>,
}

#[derive(Clone, Debug, PartialEq)]
struct Live {
    run: u64,
    target: String,
    session: String,
}

impl Tab {
    /// Whether `agent` may use it: its own, or shared with it.
    pub fn reaches(&self, agent: Id) -> bool {
        self.owner == agent || self.shared.contains(&agent)
    }

    /// The tab as people watching it see it.
    pub fn shown(&self) -> polybius_protocol::BrowserTab {
        polybius_protocol::BrowserTab {
            id: self.id,
            agent: self.owner,
            name: self.shown_name().to_owned(),
            title: self.title.clone(),
            url: self.url.clone(),
            used: self.used,
            shared_with: self.shared.clone(),
            opened_for: self.opened_for,
        }
    }

    /// Its name as the agent reads it: the one given, else the page's title, else its address.
    pub fn shown_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.is_empty())
            .or(Some(self.title.as_str()).filter(|t| !t.is_empty()))
            .unwrap_or(&self.url)
    }
}

/// The tabs, kept between runs of the browser (and restarts).
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    next: u32,
    tabs: Vec<Tab>,
}

/// The browser's state: the browser itself while it runs (one for the whole server), each agent's profile in it, the
/// tabs of each workspace (by its root: agents' ids are each workspace's own), and what people watching a tab are sent.
#[derive(Default)]
struct Browser {
    engine: Option<Arc<Engine>>,
    /// Each agent's browser context in the running browser, by its workspace and its id.
    contexts: HashMap<(PathBuf, Id), String>,
    kept: HashMap<PathBuf, Kept>,
    used: Option<Instant>,
    watches: HashMap<(PathBuf, u32), Watch>,
}

/// What people watching a tab are sent: its latest actions (kept whether anyone watches or not), and the live
/// connections' channel; how many watch, and whether the browser draws it for them.
struct Watch {
    actions: VecDeque<BrowserAction>,
    sender: broadcast::Sender<Arc<str>>,
    watchers: usize,
    /// The latest drawing of the tab started for them (see `draw`).
    casting: u64,
}

impl Default for Watch {
    fn default() -> Self {
        Self { actions: VecDeque::new(), sender: broadcast::channel(64).0, watchers: 0, casting: 0 }
    }
}

impl Watch {
    fn send(&self, said: &BrowserWatch) {
        if let Ok(text) = serde_json::to_string(said) {
            let _ = self.sender.send(text.into());
        }
    }
}

/// How many of a tab's latest actions are kept for whoever starts watching it.
const ACTIONS_KEPT: usize = 40;

static BROWSER: LazyLock<tokio::sync::Mutex<Browser>> = LazyLock::new(Default::default);

/// One download of the browser at a time.
static DOWNLOADING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

/// Each run of the browser, numbered.
static RUNS: AtomicU64 = AtomicU64::new(1);

/// The commands sent to the browser, by id, each with where its answer goes.
type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// The running browser: the pipe Polybius writes its commands to, the answers awaited, the events it tells.
struct Engine {
    run: u64,
    _child: tokio::process::Child,
    to: Mutex<std::fs::File>,
    waiting: Waiting,
    next: AtomicU64,
    events: broadcast::Sender<Value>,
    alive: Arc<AtomicBool>,
}

impl Engine {
    /// Sends a command (to a tab's session, if given) and waits for its answer.
    async fn send(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("the browser stopped".into());
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        held(&self.waiting).insert(id, tx);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        if let Err(e) = held(&self.to).write_all(&bytes) {
            held(&self.waiting).remove(&id);
            return Err(format!("the browser could not be reached ({e})"));
        }
        match tokio::time::timeout(ANSWER_WAIT, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("the browser stopped".into()),
            Err(_) => {
                held(&self.waiting).remove(&id);
                Err(format!("the browser did not answer {method} in time"))
            }
        }
    }
}

fn held<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A pipe's two ends (read, write), closed on exec.
fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is two ints for the call to fill; each end is owned once made.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(format!("no pipe ({})", std::io::Error::last_os_error()));
    }
    // SAFETY: both were just opened, and nothing else owns them.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// A file descriptor moved to a number above the three standard ones and the two the browser reads its pipe on, so
/// putting those in place cannot overwrite it.
fn above_pipe(fd: OwnedFd) -> Result<OwnedFd, String> {
    // SAFETY: duplicating an open descriptor; the new one is owned once made.
    let moved = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if moved < 0 {
        return Err(format!("no descriptor ({})", std::io::Error::last_os_error()));
    }
    // SAFETY: just made.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

/// The browser's program: `POLYBIUS_BROWSER`, else Chrome for Testing's headless shell, downloaded on first use.
pub(crate) async fn program(layout: &Layout) -> Result<PathBuf, String> {
    if let Some(configured) = std::env::var_os("POLYBIUS_BROWSER").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(configured));
    }
    let folder = layout.browser().join("engine");
    let program = folder.join(PROGRAM);
    if program.is_file() {
        return Ok(program);
    }
    let _one = DOWNLOADING.lock().await;
    if program.is_file() {
        return Ok(program);
    }
    if !(cfg!(target_os = "linux") && cfg!(target_arch = "x86_64")) {
        return Err("there is no headless browser to download for this server's system: name one with POLYBIUS_BROWSER".into());
    }
    tracing::info!("Downloading the agents' browser");
    let client = reqwest::Client::new();
    let versions: Value = client
        .get(VERSIONS)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let url = versions["channels"]["Stable"]["downloads"]["chrome-headless-shell"]
        .as_array()
        .and_then(|all| all.iter().find(|d| d["platform"] == "linux64"))
        .and_then(|d| d["url"].as_str())
        .ok_or("Chrome for Testing names no headless browser for Linux")?
        .to_owned();
    tokio::fs::create_dir_all(&folder).await.map_err(|e| format!("could not make {}: {e}", folder.display()))?;
    let archive = folder.join("download.zip.part");
    let mut response = client.get(&url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
    let mut file = tokio::fs::File::create(&archive).await.map_err(|e| e.to_string())?;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| e.to_string())?;
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
    drop(file);
    // Unpacked aside, then put in place whole.
    let (unpacking, into) = (folder.join("unpacking"), folder.clone());
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let _ = std::fs::remove_dir_all(&unpacking);
        let zip = std::fs::File::open(&archive).map_err(|e| e.to_string())?;
        zip::ZipArchive::new(zip).and_then(|mut zip| zip.extract(&unpacking)).map_err(|e| e.to_string())?;
        for entry in std::fs::read_dir(&unpacking).map_err(|e| e.to_string())?.flatten() {
            let target = into.join(entry.file_name());
            let _ = std::fs::remove_dir_all(&target);
            std::fs::rename(entry.path(), target).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_dir_all(&unpacking);
        let _ = std::fs::remove_file(&archive);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    if !program.is_file() {
        return Err("the browser's archive held no program where it should".into());
    }
    tracing::info!("The agents' browser is downloaded");
    Ok(program)
}

/// Starts the browser, contained (it needs bubblewrap; `POLYBIUS_BROWSER_UNCONTAINED` runs it without, on a computer
/// for trying Polybius, its own sandbox off: never on a server).
async fn launch(layout: &Layout) -> Result<Engine, String> {
    let program = program(layout).await?;
    let profile = layout.browser().join("profile");
    let _ = tokio::fs::remove_dir_all(&profile).await;
    tokio::fs::create_dir_all(&profile).await.map_err(|e| format!("could not make {}: {e}", profile.display()))?;
    let uncontained = std::env::var_os("POLYBIUS_BROWSER_UNCONTAINED").is_some_and(|v| !v.is_empty());
    let mut command = if uncontained {
        let mut command = tokio::process::Command::new(&program);
        command.kill_on_drop(true);
        command
    } else {
        crate::work::browser(&program, &profile).map_err(|e| format!("the browser cannot run contained: {e}"))?
    };
    command.args([
        "--headless",
        "--remote-debugging-pipe",
        "--no-sandbox",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        "--disable-component-update",
        "--mute-audio",
        "--hide-scrollbars",
        "--lang=en-US",
    ]);
    command.arg(format!("--window-size={WIDTH},{HEIGHT}"));
    command.arg(format!("--user-data-dir={}", profile.display()));
    command.arg("about:blank");
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // The browser reads its commands on descriptor 3 and writes its answers on 4.
    let (theirs_in, ours_out) = pipe()?;
    let (ours_in, theirs_out) = pipe()?;
    let (theirs_in, theirs_out) = (above_pipe(theirs_in)?, above_pipe(theirs_out)?);
    let (read_fd, write_fd) = (theirs_in.as_raw_fd(), theirs_out.as_raw_fd());
    // SAFETY: only async-signal-safe calls (dup2, prctl) between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_fd, 3) < 0 || libc::dup2(write_fd, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // (It ends with Polybius.)
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let child = command.spawn().map_err(|e| format!("the browser could not start ({e})"))?;
    drop((theirs_in, theirs_out));
    let run = RUNS.fetch_add(1, Ordering::SeqCst);
    let (events, _) = broadcast::channel(256);
    let waiting: Waiting = Arc::default();
    let alive = Arc::new(AtomicBool::new(true));
    {
        let (waiting, events, alive) = (waiting.clone(), events.clone(), alive.clone());
        let mut from = std::fs::File::from(ours_in);
        std::thread::Builder::new()
            .name("browser".into())
            .spawn(move || {
                let mut buffer = Vec::new();
                let mut chunk = vec![0; 64 * 1024];
                loop {
                    let n = match from.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buffer.extend_from_slice(&chunk[..n]);
                    while let Some(end) = buffer.iter().position(|b| *b == 0) {
                        let message: Vec<u8> = buffer.drain(..=end).collect();
                        let Ok(message) = serde_json::from_slice::<Value>(&message[..end]) else { continue };
                        match message["id"].as_u64() {
                            Some(id) => {
                                if let Some(waiter) = held(&waiting).remove(&id) {
                                    let answer = match message.get("error") {
                                        Some(error) => {
                                            Err(error["message"].as_str().unwrap_or("the browser refused").to_owned())
                                        }
                                        None => Ok(message["result"].clone()),
                                    };
                                    let _ = waiter.send(answer);
                                }
                            }
                            None => {
                                let _ = events.send(message);
                            }
                        }
                    }
                }
                alive.store(false, Ordering::SeqCst);
                held(&waiting).clear();
            })
            .map_err(|e| e.to_string())?;
    }
    let engine = Engine {
        run,
        _child: child,
        to: Mutex::new(std::fs::File::from(ours_out)),
        waiting,
        next: AtomicU64::new(1),
        events,
        alive,
    };
    engine.send(None, "Browser.getVersion", json!({})).await.map_err(|e| format!("the browser did not start: {e}"))?;
    tracing::info!("The agents' browser started");
    Ok(engine)
}

/// Stops the browser once no agent used it for a while (checked every minute while it runs).
fn watch_idle() {
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut browser = BROWSER.lock().await;
            let running = browser.engine.as_ref().is_some_and(|e| e.alive.load(Ordering::SeqCst));
            if !running {
                browser.engine = None;
                browser.contexts.clear();
                return;
            }
            let watched = browser.watches.values().any(|w| w.watchers > 0);
            if !watched && browser.used.is_some_and(|used| used.elapsed() >= IDLE) {
                tracing::info!("The agents' browser stops, unused");
                browser.engine = None;
                browser.contexts.clear();
                return;
            }
        }
    });
}

/// The workspace's tabs kept, read from the disk the first time.
fn kept<'a>(browser: &'a mut Browser, layout: &Layout) -> &'a mut Kept {
    browser.kept.entry(layout.root().to_path_buf()).or_insert_with(|| {
        std::fs::read(layout.browser_tabs()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    })
}

/// What people watching a tab are sent (made if need be).
fn watch_of<'a>(browser: &'a mut Browser, layout: &Layout, id: u32) -> &'a mut Watch {
    browser.watches.entry((layout.root().to_path_buf(), id)).or_default()
}

/// Notes what an agent did in a tab, for whoever watches it.
async fn record(layout: &Layout, id: u32, kind: BrowserActionKind, at: Option<(f64, f64)>, text: impl Into<String>) {
    let action = BrowserAction { at: now_ms(), kind, x: at.map(|a| a.0), y: at.map(|a| a.1), text: text.into() };
    let mut browser = BROWSER.lock().await;
    let watch = watch_of(&mut browser, layout, id);
    watch.send(&BrowserWatch::Action { action: action.clone() });
    watch.actions.push_back(action);
    while watch.actions.len() > ACTIONS_KEPT {
        watch.actions.pop_front();
    }
}

/// Writes the tabs kept (to a file aside, then in place).
fn save(browser: &Browser, layout: &Layout) {
    let Some(kept) = browser.kept.get(layout.root()) else { return };
    let file = layout.browser_tabs();
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let part = file.with_extension("json.part");
    if let Ok(bytes) = serde_json::to_vec_pretty(kept)
        && std::fs::write(&part, bytes).is_ok()
    {
        let _ = std::fs::rename(part, file);
    }
}

fn now_ms() -> i64 {
    crate::db::now()
}

/// What an agent may do to a tab: its own, or one shared with it.
pub enum Reach {
    Own,
    Shared,
}

/// A tab the agent reaches, made live in the browser (started if need be): the browser, and the tab's session in it.
async fn live_tab(layout: &Layout, agent: Id, id: u32) -> Result<(Arc<Engine>, String, Tab), String> {
    live_tab_for(layout, Some(agent), id).await
}

/// A tab made live (see `live_tab`): one the agent reaches, or (no agent) any of the workspace's, for people watching.
async fn live_tab_for(layout: &Layout, agent: Option<Id>, id: u32) -> Result<(Arc<Engine>, String, Tab), String> {
    let mut browser = BROWSER.lock().await;
    let tab = kept(&mut browser, layout).tabs.iter().find(|t| t.id == id && agent.is_none_or(|a| t.reaches(a))).cloned();
    let Some(tab) = tab else {
        return Err(format!("You have no tab {id}: `browser_tabs` lists yours."));
    };
    let engine = engine(&mut browser, layout).await?;
    browser.used = Some(Instant::now());
    if let Some(live) = tab.live.as_ref().filter(|l| l.run == engine.run) {
        return Ok((engine.clone(), live.session.clone(), tab.clone()));
    }
    // Opened again where it was, in its owner's profile.
    let context = context(&mut browser, &engine, layout, tab.owner).await?;
    let live = open_target(&engine, &context, &tab.url).await?;
    let session = live.session.clone();
    if let Some(kept) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id) {
        kept.live = Some(live);
    }
    drop(browser);
    wait_loaded(&engine, &session, None).await;
    Ok((engine, session, tab))
}

/// The running browser, started if it is not.
async fn engine(browser: &mut Browser, layout: &Layout) -> Result<Arc<Engine>, String> {
    if let Some(engine) = browser.engine.as_ref().filter(|e| e.alive.load(Ordering::SeqCst)) {
        return Ok(engine.clone());
    }
    browser.contexts.clear();
    let engine = Arc::new(launch(layout).await?);
    browser.engine = Some(engine.clone());
    browser.used = Some(Instant::now());
    watch_idle();
    Ok(engine)
}

/// The agent's profile in the running browser, made if need be.
async fn context(browser: &mut Browser, engine: &Engine, layout: &Layout, agent: Id) -> Result<String, String> {
    let key = (layout.root().to_path_buf(), agent);
    if let Some(context) = browser.contexts.get(&key) {
        return Ok(context.clone());
    }
    let made = engine.send(None, "Target.createBrowserContext", json!({ "disposeOnDetach": false })).await?;
    let context = made["browserContextId"].as_str().ok_or("the browser made no profile")?.to_owned();
    browser.contexts.insert(key, context.clone());
    Ok(context)
}

/// A new page in a profile, at `url`, with its session (its events on).
async fn open_target(engine: &Engine, context: &str, url: &str) -> Result<Live, String> {
    let made = engine
        .send(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": context, "width": WIDTH, "height": HEIGHT }),
        )
        .await?;
    let target = made["targetId"].as_str().ok_or("the browser opened no tab")?.to_owned();
    let attached = engine.send(None, "Target.attachToTarget", json!({ "targetId": target, "flatten": true })).await?;
    let session = attached["sessionId"].as_str().ok_or("the browser gave no session")?.to_owned();
    engine.send(Some(&session), "Page.enable", json!({})).await?;
    engine
        .send(
            Some(&session),
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": WIDTH, "height": HEIGHT, "deviceScaleFactor": 1, "mobile": false }),
        )
        .await?;
    if !url.is_empty() && url != "about:blank" {
        let mut events = engine.events.subscribe();
        let went = engine.send(Some(&session), "Page.navigate", json!({ "url": url })).await?;
        if let Some(problem) = went["errorText"].as_str().filter(|p| !p.is_empty()) {
            return Err(format!("{url} could not be opened ({problem})"));
        }
        wait_for(&mut events, &session, "Page.loadEventFired", LOAD_WAIT).await;
    }
    Ok(Live { run: engine.run, target, session })
}

/// Waits (at most `wait`) for an event of a tab's session.
async fn wait_for(events: &mut broadcast::Receiver<Value>, session: &str, method: &str, wait: Duration) -> bool {
    let until = tokio::time::Instant::now() + wait;
    loop {
        match tokio::time::timeout_at(until, events.recv()).await {
            Ok(Ok(event)) if event["sessionId"] == session && event["method"] == method => return true,
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            _ => return false,
        }
    }
}

/// After an action: if the page begins loading soon after (a link followed, a form sent), waits for it to load, then a
/// moment more for what it fetches.
async fn wait_loaded(engine: &Engine, session: &str, events: Option<broadcast::Receiver<Value>>) {
    let mut events = events.unwrap_or_else(|| engine.events.subscribe());
    if wait_for(&mut events, session, "Page.frameStartedLoading", Duration::from_millis(800)).await {
        wait_for(&mut events, session, "Page.loadEventFired", LOAD_WAIT).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Runs a script in a tab's page: its value.
async fn evaluate(engine: &Engine, session: &str, expression: &str) -> Result<Value, String> {
    let answer = engine
        .send(
            Some(session),
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
        )
        .await?;
    if let Some(problem) = answer.get("exceptionDetails") {
        let said = problem["exception"]["description"].as_str().or(problem["text"].as_str()).unwrap_or("it failed");
        return Err(format!("the page refused the script ({said})"));
    }
    Ok(answer["result"]["value"].clone())
}

/// Notes where a tab is now (its address and title), as the page says it.
async fn note(layout: &Layout, id: u32, page: &Value) {
    let mut browser = BROWSER.lock().await;
    let mut moved = None;
    if let Some(tab) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id) {
        let before = (tab.url.clone(), tab.title.clone());
        if let Some(url) = page["url"].as_str() {
            tab.url = url.to_owned();
        }
        if let Some(title) = page["title"].as_str() {
            tab.title = title.to_owned();
        }
        tab.used = now_ms();
        if before != (tab.url.clone(), tab.title.clone()) {
            moved = Some(tab.clone());
        }
    }
    if let Some(tab) = moved {
        watch_of(&mut browser, layout, id).send(&BrowserWatch::Tab { tab: tab.shown() });
    }
    save(&browser, layout);
}

/// The page in a tab as text (from character `from`), with where it is.
async fn page_of(layout: &Layout, engine: &Engine, session: &str, id: u32, from: usize) -> Result<Value, String> {
    let page = evaluate(engine, session, &format!("{PAGE_SCRIPT}({from}, {PAGE_CHARS})")).await?;
    note(layout, id, &page).await;
    let mut shown = json!({
        "tab": id,
        "title": page["title"],
        "url": page["url"],
        "text": page["text"],
    });
    let (length, given) = (page["length"].as_u64().unwrap_or(0), page["text"].as_str().map_or(0, |t| t.chars().count()));
    let next = from as u64 + given as u64;
    if next < length {
        shown["more"] = json!(format!(
            "The page's text goes on: {} more characters (call `browser_read` with `from` {next}).",
            length - next
        ));
    }
    Ok(shown)
}

/// The agent's tabs and those shared with it, newest used first, each with its id, name, title, address, and who it
/// is shared with or by (`name_of` names a party).
pub async fn tabs(layout: &Layout, agent: Id) -> Vec<Tab> {
    let mut browser = BROWSER.lock().await;
    let mut tabs: Vec<Tab> = kept(&mut browser, layout).tabs.iter().filter(|t| t.reaches(agent)).cloned().collect();
    tabs.sort_by_key(|t| std::cmp::Reverse(t.used));
    tabs
}

/// Opens a page: in a new tab of the agent's (named `name` if given), or in one it reaches. The page as text.
/// `opened_for`: the person whose request the agent works on, who may watch the new tab.
pub async fn open(
    layout: &Layout,
    agent: Id,
    opened_for: Option<Id>,
    url: &str,
    tab: Option<u32>,
    name: Option<String>,
) -> Result<Value, String> {
    let url = address(url)?;
    if let Some(id) = tab {
        let (engine, session, _) = live_tab(layout, agent, id).await?;
        record(layout, id, BrowserActionKind::Opened, None, url.clone()).await;
        let mut events = engine.events.subscribe();
        let went = engine.send(Some(&session), "Page.navigate", json!({ "url": url })).await?;
        if let Some(problem) = went["errorText"].as_str().filter(|p| !p.is_empty()) {
            return Err(format!("{url} could not be opened ({problem})."));
        }
        wait_for(&mut events, &session, "Page.loadEventFired", LOAD_WAIT).await;
        return page_of(layout, &engine, &session, id, 0).await;
    }
    let (engine, context, id) = {
        let mut browser = BROWSER.lock().await;
        let own = kept(&mut browser, layout).tabs.iter().filter(|t| t.owner == agent).count();
        if own >= MOST_TABS {
            return Err(format!(
                "You have {own} tabs open, the most you may: close one first (`browser_close`), or open the page in one of yours (`tab`)."
            ));
        }
        let engine = engine(&mut browser, layout).await?;
        browser.used = Some(Instant::now());
        let context = context(&mut browser, &engine, layout, agent).await?;
        let kept = kept(&mut browser, layout);
        kept.next = kept.next.max(1);
        let id = kept.next;
        kept.next += 1;
        let at = now_ms();
        kept.tabs.push(Tab {
            id,
            owner: agent,
            name,
            url: url.clone(),
            title: String::new(),
            shared: vec![],
            opened: at,
            used: at,
            opened_for,
            live: None,
        });
        save(&browser, layout);
        (engine, context, id)
    };
    let live = match open_target(&engine, &context, &url).await {
        Ok(live) => live,
        Err(e) => {
            close_kept(layout, id).await;
            return Err(e);
        }
    };
    let session = live.session.clone();
    record(layout, id, BrowserActionKind::Opened, None, url.clone()).await;
    {
        let mut browser = BROWSER.lock().await;
        if let Some(tab) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id) {
            tab.live = Some(live);
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    page_of(layout, &engine, &session, id, 0).await
}

/// An address to open: as given if it has a scheme the browser should open (`http`, `https`; `about:blank`), else
/// taken as a web address (`example.com` → `https://example.com`).
fn address(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Give the address to open (`url`).".into());
    }
    if url == "about:blank" || url.starts_with("http://") || url.starts_with("https://") {
        return Ok(url.to_owned());
    }
    if let Some((scheme, _)) = url.split_once("://").or_else(|| url.split_once(':').filter(|(s, _)| !s.contains('.')))
        && !scheme.chars().all(|c| c.is_ascii_digit())
    {
        return Err(format!("The browser opens only web pages (http, https), not {scheme}: addresses."));
    }
    Ok(format!("https://{url}"))
}

/// The page in a tab as text, from character `from`.
pub async fn read(layout: &Layout, agent: Id, id: u32, from: usize) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    record(layout, id, BrowserActionKind::Read, None, String::new()).await;
    page_of(layout, &engine, &session, id, from).await
}

/// An element of the page, found and brought into view.
struct Located {
    /// Its middle, in the window: none if it shows nothing there (no size).
    at: Option<(f64, f64)>,
    /// What it says (its text, label or value, shortened), for people watching.
    label: String,
    /// Whether it is a password's field.
    password: bool,
}

/// Where an element is, brought into view (focused, if `focus`): none if the page has no element of that id.
async fn locate(engine: &Engine, session: &str, element: u32, focus: bool) -> Result<Option<Located>, String> {
    let script = format!(
        "(() => {{ const el = document.querySelector('[data-polybius=\"{element}\"]'); if (!el) return null; \
         el.scrollIntoView({{ block: 'center', inline: 'center' }}); if ({focus}) el.focus(); \
         const r = el.getBoundingClientRect(); \
         const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.alt || el.title || \
           el.getAttribute('placeholder') || '').replace(/\\s+/g, ' ').trim().slice(0, 80); \
         return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height, label, \
           password: el.type === 'password' }}; }})()"
    );
    let found = evaluate(engine, session, &script).await?;
    if found.is_null() {
        return Ok(None);
    }
    let (w, h) = (found["w"].as_f64().unwrap_or(0.0), found["h"].as_f64().unwrap_or(0.0));
    let at = (w > 0.0 && h > 0.0).then(|| (found["x"].as_f64().unwrap_or(0.0), found["y"].as_f64().unwrap_or(0.0)));
    Ok(Some(Located { at, label: found["label"].as_str().unwrap_or_default().to_owned(), password: found["password"] == true }))
}

fn no_element(element: u32) -> String {
    format!("The page has no element {element} now (it may have changed): read it again with `browser_read`.")
}

/// Clicks an element of the page, as a person would: the page as text after.
pub async fn click(layout: &Layout, agent: Id, id: u32, element: u32) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let Some(found) = locate(&engine, &session, element, false).await? else {
        return Err(no_element(element));
    };
    record(layout, id, BrowserActionKind::Clicked, found.at, found.label).await;
    let events = engine.events.subscribe();
    if let Some((x, y)) = found.at {
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            engine
                .send(
                    Some(&session),
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
                )
                .await?;
        }
    } else {
        // (Nothing to aim at on the screen: clicked by the page itself.)
        evaluate(&engine, &session, &format!("document.querySelector('[data-polybius=\"{element}\"]').click()")).await?;
    }
    wait_loaded(&engine, &session, Some(events)).await;
    page_of(layout, &engine, &session, id, 0).await
}

/// Types into a field of the page (what was in it replaced, unless `keep`), then presses Enter if `submit`. The page
/// as text after.
pub async fn type_in(
    layout: &Layout,
    agent: Id,
    id: u32,
    element: u32,
    text: &str,
    keep: bool,
    submit: bool,
) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let Some(found) = locate(&engine, &session, element, true).await? else {
        return Err(no_element(element));
    };
    // (A password typed shows to people watching as dots.)
    let shown = if found.password { "•".repeat(text.chars().count()) } else { text.to_owned() };
    record(layout, id, BrowserActionKind::Typed, found.at, shown).await;
    let script = format!(
        "(() => {{ const el = document.querySelector('[data-polybius=\"{element}\"]'); if (!el) return false; \
         el.focus(); \
         if ({clear}) {{ if (typeof el.select === 'function') el.select(); else document.execCommand('selectAll'); }} \
         else if (typeof el.setSelectionRange === 'function') {{ try {{ el.setSelectionRange(el.value.length, el.value.length); }} catch (_) {{}} }} \
         return true; }})()",
        clear = !keep
    );
    if evaluate(&engine, &session, &script).await? != json!(true) {
        return Err(no_element(element));
    }
    engine.send(Some(&session), "Input.insertText", json!({ "text": text })).await?;
    if submit {
        let events = engine.events.subscribe();
        press_key(&engine, &session, "Enter").await?;
        wait_loaded(&engine, &session, Some(events)).await;
    } else {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    page_of(layout, &engine, &session, id, 0).await
}

/// The keys an agent may press, as the browser names them: its key, code, and key code.
const KEYS: [(&str, &str, i64); 14] = [
    ("Enter", "Enter", 13),
    ("Escape", "Escape", 27),
    ("Tab", "Tab", 9),
    ("Backspace", "Backspace", 8),
    ("Delete", "Delete", 46),
    ("ArrowUp", "ArrowUp", 38),
    ("ArrowDown", "ArrowDown", 40),
    ("ArrowLeft", "ArrowLeft", 37),
    ("ArrowRight", "ArrowRight", 39),
    ("PageUp", "PageUp", 33),
    ("PageDown", "PageDown", 34),
    ("Home", "Home", 36),
    ("End", "End", 35),
    (" ", "Space", 32),
];

/// The names of the keys an agent may press.
pub fn key_names() -> Vec<&'static str> {
    KEYS.iter().map(|(key, code, _)| if *key == " " { *code } else { *key }).collect()
}

async fn press_key(engine: &Engine, session: &str, key: &str) -> Result<(), String> {
    let found = KEYS.iter().find(|(k, code, _)| k.eq_ignore_ascii_case(key) || code.eq_ignore_ascii_case(key));
    let Some(&(key, code, number)) = found else {
        return Err(format!("There is no key {key} to press: {}.", key_names().join(", ")));
    };
    let text = match key {
        "Enter" => Some("\r"),
        " " => Some(" "),
        _ => None,
    };
    let mut down = json!({ "type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": number });
    if let Some(text) = text {
        down["text"] = json!(text);
    }
    engine.send(Some(session), "Input.dispatchKeyEvent", down).await?;
    engine
        .send(
            Some(session),
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": number }),
        )
        .await?;
    Ok(())
}

/// Presses a key in the page (in the field it is in, if any). The page as text after.
pub async fn press(layout: &Layout, agent: Id, id: u32, key: &str) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let events = engine.events.subscribe();
    press_key(&engine, &session, key).await?;
    record(layout, id, BrowserActionKind::Pressed, None, key).await;
    wait_loaded(&engine, &session, Some(events)).await;
    page_of(layout, &engine, &session, id, 0).await
}

/// Scrolls the page (`down`, `up`, `top`, `bottom`: a window's height at a time) or brings an element into view.
/// Where it is after.
pub async fn scroll(layout: &Layout, agent: Id, id: u32, to: &str, element: Option<u32>) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let action = match (element, to) {
        (Some(element), _) => format!(
            "(() => {{ const el = document.querySelector('[data-polybius=\"{element}\"]'); if (!el) return false; \
             el.scrollIntoView({{ block: 'center' }}); return true; }})()"
        ),
        (None, "down") => "(scrollBy(0, innerHeight * 0.85), true)".to_owned(),
        (None, "up") => "(scrollBy(0, -innerHeight * 0.85), true)".to_owned(),
        (None, "top") => "(scrollTo(0, 0), true)".to_owned(),
        (None, "bottom") => "(scrollTo(0, document.documentElement.scrollHeight), true)".to_owned(),
        (None, other) => return Err(format!("Scroll `down`, `up`, `top` or `bottom`, or to an `element`, not {other}.")),
    };
    if evaluate(&engine, &session, &action).await? != json!(true) {
        return Err(no_element(element.unwrap_or_default()));
    }
    let said = element.map_or_else(|| to.to_owned(), |e| format!("element {e}"));
    record(layout, id, BrowserActionKind::Scrolled, None, said).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let at = evaluate(
        &engine,
        &session,
        "({ y: Math.round(scrollY), height: document.documentElement.scrollHeight, view: innerHeight })",
    )
    .await?;
    Ok(json!({
        "tab": id,
        "scrolled": format!("{} to {} of {} pixels", at["y"], at["y"].as_i64().unwrap_or(0) + at["view"].as_i64().unwrap_or(0), at["height"]),
    }))
}

/// Goes back, forward, or loads the page again. The page as text after.
pub async fn go(layout: &Layout, agent: Id, id: u32, way: &str) -> Result<Value, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let mut events = engine.events.subscribe();
    match way {
        "reload" => {
            engine.send(Some(&session), "Page.reload", json!({})).await?;
        }
        "back" | "forward" => {
            let history = engine.send(Some(&session), "Page.getNavigationHistory", json!({})).await?;
            let at = history["currentIndex"].as_i64().unwrap_or(0);
            let to = if way == "back" { at - 1 } else { at + 1 };
            let entry = usize::try_from(to).ok().and_then(|to| history["entries"].get(to)).cloned();
            let Some(entry) = entry else {
                return Err(format!("There is no page to go {way} to in this tab."));
            };
            engine.send(Some(&session), "Page.navigateToHistoryEntry", json!({ "entryId": entry["id"] })).await?;
        }
        other => return Err(format!("Go `back`, `forward` or `reload`, not {other}.")),
    }
    record(layout, id, BrowserActionKind::Went, None, way).await;
    wait_for(&mut events, &session, "Page.loadEventFired", LOAD_WAIT).await;
    page_of(layout, &engine, &session, id, 0).await
}

/// A picture, as a tool gives it: JPEG, in Base64.
pub struct Picture {
    pub data: String,
    pub width: u32,
    pub height: u32,
    /// What of the page the picture leaves out, said plainly (never silently cut): none when it shows all of it.
    pub cut: Option<String>,
}

/// The highest picture of a whole page, in pixels.
const TALLEST: u32 = 4000;

/// What a picture `shown` (width, height) of a page `page` (its full width and height) leaves out, if anything.
fn left_out(shown: (u32, u32), page: (u32, u32), whole: bool) -> Option<String> {
    let (wider, taller) = (page.0 > shown.0, page.1 > shown.1);
    if !wider && !taller {
        return None;
    }
    let how = if whole {
        format!("the page is {}×{} px, more than a picture holds ({} wide, {TALLEST} high)", page.0, page.1, WIDTH)
    } else {
        format!("this is the window only, and the page is {}×{} px (`whole` takes all of it)", page.0, page.1)
    };
    // (The window shows wherever the page is scrolled to: what it leaves out is all around it.)
    let side = match (whole, wider, taller) {
        (false, ..) => "the rest",
        (true, true, true) => "its right and its bottom",
        (true, true, false) => "its right",
        _ => "its bottom",
    };
    Some(format!(
        "Cut: {how}; the picture shows {}×{} px of it, without {side}. Scroll (`browser_scroll`) and take another for the \
         rest, or a part with `browser_image`.",
        shown.0, shown.1
    ))
}

/// A picture of the tab: the whole page if `whole` (as wide as the window, up to 4,000 pixels high), else its window.
/// Whatever it leaves out of the page is said (`cut`), never silently dropped.
pub async fn screenshot(layout: &Layout, agent: Id, id: u32, whole: bool) -> Result<Picture, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let mut params = json!({ "format": "jpeg", "quality": 70 });
    let size = evaluate(
        &engine,
        &session,
        "({ w: Math.max(document.documentElement.scrollWidth, document.body ? document.body.scrollWidth : 0), \
            h: Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0) })",
    )
    .await?;
    let page = (
        (size["w"].as_u64().unwrap_or(WIDTH as u64) as u32).max(1),
        (size["h"].as_u64().unwrap_or(HEIGHT as u64) as u32).max(1),
    );
    let (mut width, mut height) = (WIDTH, HEIGHT);
    if whole {
        width = page.0.min(WIDTH);
        height = page.1.min(TALLEST);
        params["clip"] = json!({ "x": 0, "y": 0, "width": width, "height": height, "scale": 1 });
        params["captureBeyondViewport"] = json!(true);
    }
    let shot = engine.send(Some(&session), "Page.captureScreenshot", params).await?;
    record(layout, id, BrowserActionKind::Looked, None, if whole { "the whole page" } else { "the page" }).await;
    let data = shot["data"].as_str().ok_or("the browser gave no picture")?.to_owned();
    let cut = left_out((width, height), page, whole);
    Ok(Picture { data, width, height, cut })
}

/// One element of the page (an image, by its id) as a picture, as it shows on the page.
pub async fn image(layout: &Layout, agent: Id, id: u32, element: u32) -> Result<Picture, String> {
    let (engine, session, _) = live_tab(layout, agent, id).await?;
    let script = format!(
        "(() => {{ const el = document.querySelector('[data-polybius=\"{element}\"]'); if (!el) return null; \
         el.scrollIntoView({{ block: 'center' }}); const r = el.getBoundingClientRect(); \
         return {{ x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height }}; }})()"
    );
    let at = evaluate(&engine, &session, &script).await?;
    if at.is_null() {
        return Err(no_element(element));
    }
    let (w, h) = (at["w"].as_f64().unwrap_or(0.0).min(4000.0), at["h"].as_f64().unwrap_or(0.0).min(4000.0));
    if w < 1.0 || h < 1.0 {
        return Err(format!("Element {element} shows nothing on the page (it has no size)."));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    record(layout, id, BrowserActionKind::Looked, None, format!("element {element}")).await;
    let clip = json!({ "x": at["x"], "y": at["y"], "width": w, "height": h, "scale": 1 });
    let shot = engine
        .send(
            Some(&session),
            "Page.captureScreenshot",
            json!({ "format": "jpeg", "quality": 80, "clip": clip, "captureBeyondViewport": true }),
        )
        .await?;
    let data = shot["data"].as_str().ok_or("the browser gave no picture")?.to_owned();
    Ok(Picture { data, width: w as u32, height: h as u32, cut: None })
}

/// Renames a tab the agent reaches (no name: its page's title again).
pub async fn rename(layout: &Layout, agent: Id, id: u32, name: Option<String>) -> Result<Tab, String> {
    let mut browser = BROWSER.lock().await;
    let Some(tab) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id && t.reaches(agent)) else {
        return Err(format!("You have no tab {id}: `browser_tabs` lists yours."));
    };
    tab.name = name.map(|n| n.trim().chars().take(80).collect::<String>()).filter(|n| !n.is_empty());
    let tab = tab.clone();
    watch_of(&mut browser, layout, id).send(&BrowserWatch::Tab { tab: tab.shown() });
    save(&browser, layout);
    Ok(tab)
}

/// Closes a tab: the agent's own, for everyone it was shared with too; one shared with it, for it alone (its owner
/// keeps it). Whether it was the agent's own.
pub async fn close(layout: &Layout, agent: Id, id: u32) -> Result<Reach, String> {
    let reach = {
        let mut browser = BROWSER.lock().await;
        let Some(tab) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id && t.reaches(agent)) else {
            return Err(format!("You have no tab {id}: `browser_tabs` lists yours."));
        };
        if tab.owner != agent {
            tab.shared.retain(|a| *a != agent);
            save(&browser, layout);
            return Ok(Reach::Shared);
        }
        Reach::Own
    };
    close_kept(layout, id).await;
    Ok(reach)
}

/// Closes a tab in the browser (if it is open there) and forgets it.
async fn close_kept(layout: &Layout, id: u32) {
    let mut browser = BROWSER.lock().await;
    let kept = kept(&mut browser, layout);
    let Some(at) = kept.tabs.iter().position(|t| t.id == id) else { return };
    let tab = kept.tabs.remove(at);
    if let Some(watch) = browser.watches.remove(&(layout.root().to_path_buf(), id)) {
        watch.send(&BrowserWatch::Closed);
    }
    if let (Some(engine), Some(live)) = (browser.engine.clone(), tab.live)
        && live.run == engine.run
    {
        let _ = engine.send(None, "Target.closeTarget", json!({ "targetId": live.target })).await;
    }
    save(&browser, layout);
}

/// Shares one of the agent's own tabs with another agent (or stops sharing it, if `stop`): the very tab, as it is.
pub async fn share(layout: &Layout, agent: Id, id: u32, with: Id, stop: bool) -> Result<Tab, String> {
    let mut browser = BROWSER.lock().await;
    let Some(tab) = kept(&mut browser, layout).tabs.iter_mut().find(|t| t.id == id && t.reaches(agent)) else {
        return Err(format!("You have no tab {id}: `browser_tabs` lists yours."));
    };
    if tab.owner != agent {
        return Err(format!("Tab {id} was shared with you: only its owner shares it."));
    }
    if stop {
        tab.shared.retain(|a| *a != with);
    } else if !tab.shared.contains(&with) {
        tab.shared.push(with);
    }
    let tab = tab.clone();
    watch_of(&mut browser, layout, id).send(&BrowserWatch::Tab { tab: tab.shown() });
    save(&browser, layout);
    Ok(tab)
}

/// The workspace's tabs (an agent's, if given), as people watching see them, most recently used first.
pub async fn all_tabs(layout: &Layout, agent: Option<Id>) -> Vec<Tab> {
    let mut browser = BROWSER.lock().await;
    let mut tabs: Vec<Tab> =
        kept(&mut browser, layout).tabs.iter().filter(|t| agent.is_none_or(|a| t.owner == a)).cloned().collect();
    tabs.sort_by_key(|t| std::cmp::Reverse(t.used));
    tabs
}

/// One of the workspace's tabs, if it is open.
pub async fn tab(layout: &Layout, id: u32) -> Option<Tab> {
    let mut browser = BROWSER.lock().await;
    kept(&mut browser, layout).tabs.iter().find(|t| t.id == id).cloned()
}

/// Someone watching a tab: what they are sent first (the tab and its latest actions, then a picture of its page as it
/// is), then all the rest as it comes. Let go, the browser stops drawing the tab once no one else watches it.
pub struct Watching {
    pub opening: Vec<BrowserWatch>,
    pub said: broadcast::Receiver<Arc<str>>,
    key: (PathBuf, u32),
}

impl Drop for Watching {
    fn drop(&mut self) {
        let key = self.key.clone();
        tokio::spawn(async move {
            let mut browser = BROWSER.lock().await;
            if let Some(watch) = browser.watches.get_mut(&key) {
                watch.watchers = watch.watchers.saturating_sub(1);
            }
        });
    }
}

/// Starts watching a tab, made live in the browser (started if need be), which draws it from then on.
pub async fn watch(layout: &Layout, id: u32) -> Result<Watching, String> {
    let (engine, session, tab) = live_tab_for(layout, None, id).await?;
    let key = (layout.root().to_path_buf(), id);
    let (said, actions, cast) = {
        let mut browser = BROWSER.lock().await;
        browser.used = Some(Instant::now());
        let watch = watch_of(&mut browser, layout, id);
        watch.watchers += 1;
        let cast = (watch.watchers == 1).then(|| {
            watch.casting += 1;
            watch.casting
        });
        (watch.sender.subscribe(), watch.actions.iter().cloned().collect(), cast)
    };
    let watching = Watching { opening: vec![BrowserWatch::Opening { tab: tab.shown(), actions }], said, key: key.clone() };
    let mut watching = watching;
    // A picture of the page now, for this one (the browser draws again only as the page changes).
    let shot = engine.send(Some(&session), "Page.captureScreenshot", json!({ "format": "jpeg", "quality": 60 })).await;
    if let Some(data) = shot.ok().and_then(|s| s["data"].as_str().map(str::to_owned)) {
        watching.opening.push(BrowserWatch::Frame { data, width: WIDTH, height: HEIGHT });
    }
    if let Some(cast) = cast {
        draw(key, cast, engine, session);
    }
    Ok(watching)
}

/// Has the browser draw a tab for the people watching it, each picture sent to them, until no one watches it (or
/// another drawing took over, `cast` being no longer the latest), or the browser stopped.
fn draw(key: (PathBuf, u32), cast: u64, engine: Arc<Engine>, session: String) {
    tokio::spawn(async move {
        let mut events = engine.events.subscribe();
        let started = engine
            .send(
                Some(&session),
                "Page.startScreencast",
                json!({ "format": "jpeg", "quality": 60, "maxWidth": WIDTH, "maxHeight": HEIGHT, "everyNthFrame": 1 }),
            )
            .await;
        if started.is_err() {
            return;
        }
        let mut stop = true;
        loop {
            let event = match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
                Ok(Ok(event)) => Some(event),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) | Err(_) => None,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
            };
            let sender = {
                let browser = BROWSER.lock().await;
                match browser.watches.get(&key) {
                    Some(watch) if watch.casting != cast => {
                        stop = false;
                        break;
                    }
                    Some(watch) if watch.watchers > 0 => watch.sender.clone(),
                    _ => break,
                }
            };
            if !engine.alive.load(Ordering::SeqCst) {
                break;
            }
            let Some(event) = event.filter(|e| e["method"] == "Page.screencastFrame" && e["sessionId"] == session.as_str())
            else {
                continue;
            };
            let params = &event["params"];
            let _ = engine.send(Some(&session), "Page.screencastFrameAck", json!({ "sessionId": params["sessionId"] })).await;
            let Some(data) = params["data"].as_str() else { continue };
            let size = |key: &str, or: u32| params["metadata"][key].as_f64().map_or(or, |v| v.round() as u32);
            let frame = BrowserWatch::Frame {
                data: data.to_owned(),
                width: size("deviceWidth", WIDTH),
                height: size("deviceHeight", HEIGHT),
            };
            if let Ok(text) = serde_json::to_string(&frame) {
                let _ = sender.send(text.into());
            }
        }
        if stop {
            let _ = engine.send(Some(&session), "Page.stopScreencast", json!({})).await;
        }
    });
}

/// The tab ids kept as a name for a path in tests.
#[cfg(test)]
fn reset_for_tests(browser: &mut Browser) {
    *browser = Browser::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_never_leaves_part_of_the_page_out_silently() {
        assert_eq!(left_out((1280, 900), (1280, 900), true), None);
        assert_eq!(left_out((1280, 800), (900, 600), false), None);
        let tall = left_out((1280, TALLEST), (1280, 6000), true).unwrap();
        assert!(tall.contains("1280×6000") && tall.contains("its bottom"), "{tall}");
        let wide = left_out((1280, 700), (2000, 700), true).unwrap();
        assert!(wide.contains("its right") && !wide.contains("bottom"), "{wide}");
        let window = left_out((1280, 800), (1280, 2400), false).unwrap();
        assert!(window.contains("window only") && window.contains("`whole`"), "{window}");
    }

    #[test]
    fn addresses_are_web_pages() {
        assert_eq!(address("https://example.com/a").unwrap(), "https://example.com/a");
        assert_eq!(address(" example.com ").unwrap(), "https://example.com");
        assert_eq!(address("example.com:8080/x").unwrap(), "https://example.com:8080/x");
        assert_eq!(address("about:blank").unwrap(), "about:blank");
        assert!(address("file:///etc/passwd").unwrap_err().contains("file:"));
        assert!(address("chrome://settings").is_err());
        assert!(address("javascript:alert(1)").is_err());
        assert!(address("").is_err());
    }

    #[test]
    fn a_tab_reads_by_its_name_else_its_title_else_its_address() {
        let mut tab = Tab { id: 1, owner: 7, url: "https://example.com".into(), ..Tab::default() };
        assert_eq!(tab.shown_name(), "https://example.com");
        tab.title = "Example".into();
        assert_eq!(tab.shown_name(), "Example");
        tab.name = Some("Docs".into());
        assert_eq!(tab.shown_name(), "Docs");
        assert!(tab.reaches(7) && !tab.reaches(8));
        tab.shared.push(8);
        assert!(tab.reaches(8));
    }

    #[test]
    fn every_key_can_be_named() {
        assert_eq!(key_names().len(), KEYS.len());
        assert!(key_names().contains(&"Space") && key_names().contains(&"Enter"));
    }

    /// A real page off the web, printed as an agent reads it (run by hand, with `POLYBIUS_BROWSER` and
    /// `POLYBIUS_BROWSER_PAGE`).
    #[tokio::test]
    #[ignore]
    async fn a_page_off_the_web() {
        let url = std::env::var("POLYBIUS_BROWSER_PAGE").unwrap_or_else(|_| "https://example.com".into());
        let data = std::env::temp_dir().join(format!("polybius-browser-web-{}", std::process::id()));
        let layout = Layout::within(data.clone());
        let page = open(&layout, 1, None, &url, None, None).await.unwrap();
        println!("{}", serde_json::to_string_pretty(&page).unwrap());
        let shot = screenshot(&layout, 1, page["tab"].as_u64().unwrap() as u32, false).await.unwrap();
        std::fs::write(
            std::env::temp_dir().join("polybius-browser-shot.jpg"),
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, shot.data).unwrap(),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The browser itself, when `POLYBIUS_BROWSER` names one (with `POLYBIUS_BROWSER_UNCONTAINED` where the test runs
    /// without bubblewrap): a page opened, read, typed in, clicked, looked at, a tab named, shared and closed.
    #[tokio::test]
    async fn an_agent_browses() {
        if std::env::var_os("POLYBIUS_BROWSER").is_none() {
            return;
        }
        let data = std::env::temp_dir().join(format!("polybius-browser-{}", std::process::id()));
        let layout = Layout::within(data.clone());
        reset_for_tests(&mut *BROWSER.lock().await);
        let page = "data:text/html,<title>Form</title><h1>Hello</h1><form action='https://example.invalid/'>\
            <label>Name <input name=n></label><button type=button onclick=\"document.title='clicked '+document.querySelector('input').value\">Go</button></form>\
            <img alt='a dot' width=40 height=40 src='data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=='>";
        // (A `data:` address is no web page: opened through the browser directly for the test.)
        let opened = open(&layout, 1, Some(9), "about:blank", None, Some("Test".into())).await.unwrap();
        let id = opened["tab"].as_u64().unwrap() as u32;
        let (engine, session, _) = live_tab(&layout, 1, id).await.unwrap();
        let mut events = engine.events.subscribe();
        engine.send(Some(&session), "Page.navigate", json!({ "url": page })).await.unwrap();
        wait_for(&mut events, &session, "Page.loadEventFired", LOAD_WAIT).await;
        let read = read(&layout, 1, id, 0).await.unwrap();
        let text = read["text"].as_str().unwrap().to_owned();
        assert!(text.contains("# Hello"), "{text}");
        assert!(text.contains("[1 field (text) \"Name\": ]"), "{text}");
        assert!(text.contains("[2 button: Go]"), "{text}");
        assert!(text.contains("[image 3: a dot]"), "{text}");
        let typed = type_in(&layout, 1, id, 1, "Ada", false, false).await.unwrap();
        assert!(typed["text"].as_str().unwrap().contains("Name\": Ada]"), "{typed}");
        let clicked = click(&layout, 1, id, 2).await.unwrap();
        assert_eq!(clicked["title"], "clicked Ada");
        let shot = screenshot(&layout, 1, id, false).await.unwrap();
        assert!(shot.data.len() > 1000 && (shot.width, shot.height) == (WIDTH, HEIGHT));
        assert!(image(&layout, 1, id, 3).await.is_ok());
        assert!(click(&layout, 1, id, 99).await.unwrap_err().contains("no element 99"));
        // Watched: the tab, its latest actions and a picture first, then each action (and picture) as it comes.
        let mut watching = watch(&layout, id).await.unwrap();
        match &watching.opening[0] {
            BrowserWatch::Opening { tab, actions } => {
                assert_eq!((tab.opened_for, tab.name.as_str()), (Some(9), "Test"));
                assert!(actions.iter().any(|a| a.kind == BrowserActionKind::Typed && a.text == "Ada" && a.x.is_some()));
            }
            other => panic!("{other:?}"),
        }
        assert!(watching.opening.iter().any(|w| matches!(w, BrowserWatch::Frame { .. })));
        press(&layout, 1, id, "Tab").await.unwrap();
        let mut heard = String::new();
        while let Ok(Ok(said)) = tokio::time::timeout(Duration::from_secs(3), watching.said.recv()).await {
            heard.push_str(&said);
            if heard.contains("\"kind\":\"pressed\"") && heard.contains("\"type\":\"frame\"") {
                break;
            }
        }
        assert!(heard.contains("\"kind\":\"pressed\""), "{heard}");
        assert!(heard.contains("\"type\":\"frame\""), "no picture drawn");
        drop(watching);
        // Its own, named; shared with another agent, who sees it, and closes it for itself only.
        assert_eq!(tabs(&layout, 1).await[0].shown_name(), "Test");
        assert!(tabs(&layout, 2).await.is_empty());
        share(&layout, 1, id, 2, false).await.unwrap();
        assert_eq!(tabs(&layout, 2).await.len(), 1);
        assert!(share(&layout, 2, id, 3, false).await.is_err());
        assert!(matches!(close(&layout, 2, id).await, Ok(Reach::Shared)));
        assert!(tabs(&layout, 2).await.is_empty() && tabs(&layout, 1).await.len() == 1);
        rename(&layout, 1, id, None).await.unwrap();
        assert_eq!(tabs(&layout, 1).await[0].shown_name(), "clicked Ada");
        // Kept on the disk, with no trace of the browser's run.
        let kept: Value = serde_json::from_slice(&std::fs::read(layout.browser_tabs()).unwrap()).unwrap();
        assert_eq!(kept["tabs"][0]["title"], "clicked Ada");
        assert!(matches!(close(&layout, 1, id).await, Ok(Reach::Own)));
        assert!(tabs(&layout, 1).await.is_empty());
        reset_for_tests(&mut *BROWSER.lock().await);
        let _ = std::fs::remove_dir_all(&data);
    }
}
