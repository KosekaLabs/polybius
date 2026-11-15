//! A terminal on the server, for the admin alone: shells in pseudo-terminals, opened from the web client and kept while
//! the server runs, whatever the admin opens meanwhile. Off unless `POLYBIUS_TERMINAL=1`: off, every route here answers
//! 404 and the client shows no terminal, and nothing in the interface turns it on (a stolen session of the admin's must
//! not be able to).
//!
//! Each terminal is the service user's login shell (from the system's accounts, `/bin/bash` failing that), started in
//! that user's home, in a session of its own, with a clean environment (never the server's own, which holds its
//! secrets), and it runs as that user directly, outside the agent's container: `sudo` works there as in any terminal.
//! At most 8 are open at once. Each keeps the last 256 KiB of what it printed, replayed to whoever opens it, then
//! streams live to every viewer (`GET /api/terminal/sessions/{id}/ws`: binary frames carry the terminal's bytes both
//! ways; text frames are JSON for the rest, `{"resize":{"cols":…,"rows":…}}` from a viewer, the last one winning, and
//! `{"ended":true}` from the server). A shell that exits ends its terminal; closing one hangs up its shell, then kills
//! it after a moment. They end with the server (a restart, an update).
//!
//! Running a command (a code block's Run, `POST …/run`) types it into the terminal and presses Enter: pasted whole
//! (bracketed paste) when the shell asked for that, so a block of several lines runs as one and a password prompt on
//! its first line does not swallow the next.
//!
//! Only the admin reaches any of it, with their session's cookie alone (a live connection whose session ends, or whose
//! person stops being the admin, closes within seconds), and a live connection must come from Polybius's own page (its
//! `Origin`); nothing here is reachable by the contained agent, and the terminals' descriptors are never inherited by
//! anything else the server starts. Opening, closing and running are logged; what a command said never is.

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::{CStr, OsString},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post},
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{Id, RunCommand, TerminalSession, User};
use tokio::{
    io::unix::AsyncFd,
    sync::{broadcast, mpsc},
};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now},
    error::{ApiError, ApiResult},
};

/// How many terminals may be open at once.
const MAX_TERMINALS: usize = 8;
/// How much of what a terminal printed it keeps, to replay to a viewer.
const SCROLLBACK: usize = 256 * 1024;
/// The longest command a Run takes.
const MAX_COMMAND: usize = 64 * 1024;
/// How long a shell hung up has to end before it is killed.
const GRACE: Duration = Duration::from_secs(2);
/// How often a live connection checks that its person is still the signed-in admin.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// How long a command run in a terminal just opened waits for its shell to be ready (to ask for bracketed paste).
const READY_WAIT: Duration = Duration::from_secs(3);
/// What a shell prints to ask for bracketed paste, and to stop.
const PASTE_ON: &[u8] = b"\x1b[?2004h";
const PASTE_OFF: &[u8] = b"\x1b[?2004l";
/// What a terminal sends around pasted text.
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// Whether terminals are switched on (`POLYBIUS_TERMINAL=1`).
fn switched_on() -> bool {
    std::env::var("POLYBIUS_TERMINAL").is_ok_and(|v| v.trim() == "1")
}

/// The server's terminals, switched on or off with `POLYBIUS_TERMINAL` when it starts.
pub fn shared() -> Arc<Terminals> {
    static SHARED: LazyLock<Arc<Terminals>> =
        LazyLock::new(|| Arc::new(Terminals::new(switched_on(), Shell::of_service_user())));
    Arc::clone(&SHARED)
}

/// Whether `person` gets a terminal: the admin, when terminals are on.
pub fn offered(person: &User) -> bool {
    shared().enabled && is_admin(person)
}

fn is_admin(person: &User) -> bool {
    person.is_admin && !person.is_agent
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a terminal's shell starts.
#[derive(Clone, Debug)]
struct Shell {
    program: PathBuf,
    args: Vec<String>,
    /// Where it starts, and its `HOME`.
    home: PathBuf,
    user: String,
}

impl Shell {
    /// The service user's login shell, in their home: as the system's accounts have them, else from the server's
    /// environment, else `/bin/bash` (or `/bin/sh`) in `/`.
    fn of_service_user() -> Self {
        let (user, home, program) = account().unwrap_or_default();
        let user = Some(user)
            .filter(|u| !u.is_empty())
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| unsafe { libc::getuid() }.to_string());
        let home = Some(home)
            .filter(|h| h.is_dir())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_dir()))
            .unwrap_or_else(|| PathBuf::from("/"));
        let refuses = |p: &FsPath| p.file_name().is_some_and(|n| n == "nologin" || n == "false");
        let program = Some(program).filter(|p| p.is_file() && !refuses(p.as_path())).unwrap_or_else(|| {
            if FsPath::new("/bin/bash").is_file() { PathBuf::from("/bin/bash") } else { PathBuf::from("/bin/sh") }
        });
        Self { program, args: vec!["-l".into()], home, user }
    }
}

/// The user the server runs as: their name, home and shell, from the system's accounts.
fn account() -> Option<(String, PathBuf, PathBuf)> {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes the entry into `entry`, its strings into `buffer` (both outlive their reading below),
    // and points `found` at `entry` if it found one.
    let code = unsafe { libc::getpwuid_r(libc::getuid(), entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found) };
    if code != 0 || found.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so the entry is filled in.
    let entry = unsafe { entry.assume_init() };
    let text = |pointer: *const libc::c_char| {
        // SAFETY: a non-null string of the entry is NUL-terminated, in `buffer`.
        (!pointer.is_null()).then(|| unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned())
    };
    Some((text(entry.pw_name)?, PathBuf::from(text(entry.pw_dir)?), PathBuf::from(text(entry.pw_shell).unwrap_or_default())))
}

/// A shell's environment: only what a terminal needs, never the server's own (which holds its secrets).
fn environment(shell: &Shell) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), shell.home.clone().into()),
        ("USER".into(), shell.user.clone().into()),
        ("LOGNAME".into(), shell.user.clone().into()),
        ("SHELL".into(), shell.program.clone().into()),
        ("PATH".into(), std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into())),
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
    ];
    // The language, and where the user's services are (`systemctl --user`).
    for (key, value) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name == "LANG" || name == "LANGUAGE" || name.starts_with("LC_") || name == "XDG_RUNTIME_DIR" {
            env.push((key, value));
        }
    }
    env
}

/// Sets a terminal's size (the kernel tells what runs in it).
fn set_size(fd: RawFd, cols: u16, rows: u16) {
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCSWINSZ only reads the size given.
    unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, std::ptr::from_ref(&size)) };
}

/// Starts `shell` in a new pseudo-terminal: its own session, the terminal its controlling one. Answers the terminal's
/// side (non-blocking) and the shell. Both sides are closed on exec, so nothing else the server starts inherits them.
fn spawn(shell: &Shell, cols: u16, rows: u16) -> io::Result<(OwnedFd, tokio::process::Child)> {
    // SAFETY: open answers a new descriptor (or -1), owned from here on.
    let master = unsafe { libc::open(c"/dev/ptmx".as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `master` is a descriptor just opened, owned by nothing else.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let fd = master.as_raw_fd();
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: these only use the descriptor, and ptsname_r writes at most `name.len()` bytes into `name`.
    if unsafe { libc::grantpt(fd) } != 0
        || unsafe { libc::unlockpt(fd) } != 0
        || unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ptsname_r wrote a NUL-terminated path into `name`.
    let slave = unsafe { libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if slave < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `slave` is a descriptor just opened, owned by nothing else.
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    set_size(fd, cols, rows);
    // SAFETY: fcntl only changes the descriptor's flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut command = tokio::process::Command::new(&shell.program);
    command
        .args(&shell.args)
        .current_dir(&shell.home)
        .env_clear()
        .envs(environment(shell))
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: between fork and exec the child only makes two system calls, both async-signal-safe: a session of its
    // own, and the terminal (its standard input by then) as that session's controlling terminal.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok((master, child))
}

/// The end of what a terminal printed, at most `SCROLLBACK` bytes.
#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    /// Whether older bytes were dropped (the replay then starts at a new line, not in the middle of one).
    dropped: bool,
}

impl Scrollback {
    fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(SCROLLBACK)..];
        let over = (self.bytes.len() + bytes.len()).saturating_sub(SCROLLBACK);
        if over > 0 {
            self.bytes.drain(..over);
            self.dropped = true;
        }
        self.bytes.extend(bytes);
    }

    /// What a viewer is shown first.
    fn contents(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = self.bytes.iter().copied().collect();
        if self.dropped
            && let Some(newline) = bytes.iter().take(4096).position(|b| *b == b'\n')
        {
            bytes.drain(..=newline);
        }
        bytes
    }
}

/// Whether the shell asked for bracketed paste, followed in what it prints (a sequence may be split across reads).
#[derive(Default)]
struct PasteMode {
    on: bool,
    /// The last bytes read, which may begin a sequence the next read ends.
    tail: Vec<u8>,
}

impl PasteMode {
    fn feed(&mut self, bytes: &[u8]) {
        let mut seen = std::mem::take(&mut self.tail);
        seen.extend_from_slice(bytes);
        let last = |sequence: &[u8]| seen.windows(sequence.len()).rposition(|w| w == sequence);
        match (last(PASTE_ON), last(PASTE_OFF)) {
            (Some(on), Some(off)) => self.on = on > off,
            (Some(_), None) => self.on = true,
            (None, Some(_)) => self.on = false,
            (None, None) => {}
        }
        // (Shorter than a sequence, so a whole one is never counted twice.)
        self.tail = seen[seen.len().saturating_sub(PASTE_ON.len() - 1)..].to_vec();
    }
}

/// What a Run types into a terminal: the command, pasted whole when the shell asked for bracketed paste (without any
/// paste marker of its own, which could end the paste early), then Enter.
fn typed(command: &str, bracketed: bool) -> Vec<u8> {
    let mut text = command.replace("\r\n", "\n");
    while text.contains(PASTE_START) || text.contains(PASTE_END) {
        text = text.replace(PASTE_START, "").replace(PASTE_END, "");
    }
    let text = text.trim_end_matches(['\n', '\r']);
    let mut out = Vec::with_capacity(text.len() + 16);
    if bracketed {
        out.extend_from_slice(PASTE_START.as_bytes());
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(PASTE_END.as_bytes());
    } else {
        out.extend_from_slice(text.replace('\n', "\r").as_bytes());
    }
    out.push(b'\r');
    out
}

/// What a terminal sends its viewers.
#[derive(Clone)]
enum Output {
    Bytes(Bytes),
    Ended,
}

/// What a terminal printed, and whether its shell asked for bracketed paste or ended.
#[derive(Default)]
struct Screen {
    scrollback: Scrollback,
    paste: PasteMode,
    ended: bool,
}

/// One terminal: a shell in a pseudo-terminal, and what it printed.
struct Terminal {
    id: Id,
    number: usize,
    /// The shell's process, which leads its process group and its session.
    pid: i32,
    master: Arc<AsyncFd<OwnedFd>>,
    /// Keystrokes and commands, written in order by the terminal's writer.
    input: mpsc::Sender<Vec<u8>>,
    output: broadcast::Sender<Output>,
    screen: Mutex<Screen>,
    started: Instant,
}

impl Terminal {
    fn name(&self) -> String {
        format!("Terminal {}", self.number)
    }

    fn summary(&self) -> TerminalSession {
        TerminalSession { id: self.id, name: self.name() }
    }

    fn ended(&self) -> bool {
        lock(&self.screen).ended
    }

    /// Takes what the shell printed: kept, followed for bracketed paste, and sent to the viewers.
    fn printed(&self, bytes: &[u8]) {
        let mut screen = lock(&self.screen);
        screen.scrollback.push(bytes);
        screen.paste.feed(bytes);
        let _ = self.output.send(Output::Bytes(Bytes::copy_from_slice(bytes)));
    }

    /// What a new viewer is shown first, whether the terminal ended, and what comes next (taken together, so nothing is
    /// missed or shown twice).
    fn watch(&self) -> (Vec<u8>, bool, broadcast::Receiver<Output>) {
        let screen = lock(&self.screen);
        (screen.scrollback.contents(), screen.ended, self.output.subscribe())
    }

    fn end(&self) {
        let mut screen = lock(&self.screen);
        if !screen.ended {
            screen.ended = true;
            let _ = self.output.send(Output::Ended);
        }
    }

    /// Sends `signal` to the shell's process group, and to the job in front of it (a group of its own).
    fn signal(&self, signal: libc::c_int) {
        if self.ended() {
            return;
        }
        // SAFETY: these only read the descriptor and send a signal.
        let front = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        unsafe { libc::killpg(self.pid, signal) };
        if front > 0 && front != self.pid {
            unsafe { libc::killpg(front, signal) };
        }
    }

    /// Closes the terminal: its shell is hung up (it passes it on to its jobs), then killed if it is still there.
    fn hang_up(self: &Arc<Self>) {
        self.signal(libc::SIGHUP);
        let terminal = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(GRACE).await;
            terminal.signal(libc::SIGKILL);
        });
    }

    fn resize(&self, cols: u16, rows: u16) {
        set_size(self.master.as_raw_fd(), cols.clamp(2, 1000), rows.clamp(1, 1000));
    }

    /// Types what a viewer typed (dropped if the terminal takes nothing in for a long while).
    fn type_in(&self, bytes: Vec<u8>) {
        let _ = self.input.try_send(bytes);
    }

    /// Runs a command, typed in whole.
    async fn run(&self, command: &str) -> ApiResult<()> {
        // A terminal just opened gives its shell a moment to start and ask for bracketed paste.
        while self.started.elapsed() < READY_WAIT && !lock(&self.screen).paste.on && !self.ended() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let bracketed = lock(&self.screen).paste.on;
        self.input.send(typed(command, bracketed)).await.map_err(|_| ended())
    }
}

fn ended() -> ApiError {
    ApiError::Conflict("This terminal has ended.".into())
}

/// Reads what the shell prints, until nothing holds the terminal open any more.
async fn read_output(terminal: Arc<Terminal>) {
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let Ok(mut ready) = terminal.master.readable().await else { break };
        let read = ready.try_io(|fd| {
            // SAFETY: read writes at most `buffer.len()` bytes into `buffer`.
            let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            usize::try_from(n).map_err(|_| io::Error::last_os_error())
        });
        match read {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => terminal.printed(&buffer[..n]),
            Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
            // EIO: the shell and everything it started have closed the terminal.
            Ok(Err(_)) => break,
            Err(_would_block) => {}
        }
    }
}

/// Writes what is typed into the terminal, in order, until the terminal is gone.
async fn write_input(master: Arc<AsyncFd<OwnedFd>>, mut input: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = input.recv().await {
        let mut written = 0;
        while written < bytes.len() {
            let Ok(mut ready) = master.writable().await else { return };
            let wrote = ready.try_io(|fd| {
                let rest = &bytes[written..];
                // SAFETY: write reads at most `rest.len()` bytes from `rest`.
                let n = unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
                usize::try_from(n).map_err(|_| io::Error::last_os_error())
            });
            match wrote {
                Ok(Ok(n)) => written += n,
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(Err(_)) => return,
                Err(_would_block) => {}
            }
        }
    }
}

/// The open terminals.
pub struct Terminals {
    enabled: bool,
    shell: Shell,
    open: Mutex<BTreeMap<Id, Arc<Terminal>>>,
    next: AtomicI64,
}

impl Terminals {
    fn new(enabled: bool, shell: Shell) -> Self {
        // Ids count from the time, so a terminal's id is never one from before a restart (a page still showing that one
        // would take the new one for it).
        Self { enabled, shell, open: Mutex::default(), next: AtomicI64::new(now()) }
    }

    fn get(&self, id: Id) -> ApiResult<Arc<Terminal>> {
        lock(&self.open).get(&id).cloned().ok_or_else(|| ApiError::NotFound("This terminal is not open.".into()))
    }

    fn list(&self) -> Vec<TerminalSession> {
        lock(&self.open).values().map(|t| t.summary()).collect()
    }

    /// Opens a terminal, for `by` (named in the log).
    fn open(self: &Arc<Self>, by: &str) -> ApiResult<Arc<Terminal>> {
        let mut open = lock(&self.open);
        if open.len() >= MAX_TERMINALS {
            return Err(ApiError::Conflict(format!("At most {MAX_TERMINALS} terminals are open at once: close one first.")));
        }
        let number = (1..=MAX_TERMINALS).find(|n| !open.values().any(|t| t.number == *n)).unwrap_or(open.len() + 1);
        let (master, child) = spawn(&self.shell, 80, 24).map_err(|e| {
            tracing::error!("Could not start a terminal's shell ({}): {e}", self.shell.program.display());
            ApiError::Internal
        })?;
        let pid = child.id().and_then(|pid| i32::try_from(pid).ok()).ok_or(ApiError::Internal)?;
        // SAFETY: the `OwnedFd` keeps its descriptor open, and always the same, for as long as the `AsyncFd` holds it.
        let master = Arc::new(unsafe { AsyncFd::register(master) }.map_err(|e| {
            tracing::error!("Could not watch a terminal: {e}");
            ApiError::Internal
        })?);
        let (input, typed) = mpsc::channel(1024);
        let terminal = Arc::new(Terminal {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            number,
            pid,
            master: Arc::clone(&master),
            input,
            output: broadcast::channel(1024).0,
            screen: Mutex::default(),
            started: Instant::now(),
        });
        open.insert(terminal.id, Arc::clone(&terminal));
        drop(open);
        tracing::info!("{} opened (terminal {}, for @{by}).", terminal.name(), terminal.id);
        tokio::spawn(write_input(master, typed));
        tokio::spawn(supervise(Arc::clone(self), Arc::clone(&terminal), child));
        Ok(terminal)
    }
}

/// Waits for a terminal's shell to exit, then ends the terminal and forgets it.
async fn supervise(terminals: Arc<Terminals>, terminal: Arc<Terminal>, mut child: tokio::process::Child) {
    let mut reader = tokio::spawn(read_output(Arc::clone(&terminal)));
    let status = child.wait().await;
    // What the shell printed last is still on its way (unless something it left running holds the terminal open).
    if tokio::time::timeout(Duration::from_millis(500), &mut reader).await.is_err() {
        reader.abort();
    }
    terminal.end();
    lock(&terminals.open).remove(&terminal.id);
    match status {
        Ok(status) => tracing::info!("{} ended (terminal {}, {status}).", terminal.name(), terminal.id),
        Err(e) => tracing::warn!("{} ended (terminal {}): {e}", terminal.name(), terminal.id),
    }
}

/// The terminal's routes, under `/api`: when terminals are off, all of them answer 404.
pub fn routes(terminals: Arc<Terminals>) -> Router<AppState> {
    if !terminals.enabled {
        return Router::new().route("/terminal", any(switched_off)).route("/terminal/{*rest}", any(switched_off));
    }
    tracing::info!("Terminals are on, for the admin (POLYBIUS_TERMINAL=1).");
    Router::new()
        .route("/terminal/sessions", get(list).post(create))
        .route("/terminal/sessions/{id}", delete(close))
        .route("/terminal/sessions/{id}/run", post(run))
        .route("/terminal/sessions/{id}/ws", get(attach))
        .layer(Extension(terminals))
}

async fn switched_off() -> ApiError {
    ApiError::NotFound("There is no terminal on this server.".into())
}

fn admin_only(me: &User) -> ApiResult<()> {
    if is_admin(me) { Ok(()) } else { Err(ApiError::Forbidden("Only the admin has a terminal.".into())) }
}

/// `GET /api/terminal/sessions`: the terminals open.
async fn list(
    Extension(terminals): Extension<Arc<Terminals>>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<Json<Vec<TerminalSession>>> {
    admin_only(&me)?;
    Ok(Json(terminals.list()))
}

/// `POST /api/terminal/sessions`: opens a terminal.
async fn create(
    Extension(terminals): Extension<Arc<Terminals>>,
    CurrentUser(me): CurrentUser,
) -> ApiResult<(StatusCode, Json<TerminalSession>)> {
    admin_only(&me)?;
    let terminal = terminals.open(&me.username)?;
    Ok((StatusCode::CREATED, Json(terminal.summary())))
}

/// `DELETE /api/terminal/sessions/{id}`: closes a terminal.
async fn close(
    Extension(terminals): Extension<Arc<Terminals>>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<StatusCode> {
    admin_only(&me)?;
    let terminal = terminals.get(id)?;
    tracing::info!("{} closed by @{} (terminal {id}).", terminal.name(), me.username);
    terminal.hang_up();
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/terminal/sessions/{id}/run`: runs a command in a terminal.
async fn run(
    Extension(terminals): Extension<Arc<Terminals>>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<RunCommand>,
) -> ApiResult<Json<TerminalSession>> {
    admin_only(&me)?;
    let terminal = terminals.get(id)?;
    if form.command.len() > MAX_COMMAND {
        return Err(ApiError::BadRequest("This command is too long to run.".into()));
    }
    if form.command.trim().is_empty() {
        return Err(ApiError::BadRequest("There is nothing to run.".into()));
    }
    terminal.run(&form.command).await?;
    // (Never what it said: it may hold a secret.)
    tracing::info!("@{} ran a command in {} (terminal {id}).", me.username, terminal.name());
    Ok(Json(terminal.summary()))
}

/// Whether a request comes from Polybius's own page: its `Origin` names the host it was sent to, or the address people
/// open (as the server's same-origin check has it, but required here: a live terminal takes nothing without it).
fn from_polybius(headers: &HeaderMap, public_origin: &str) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return false };
    let origin = origin.trim_end_matches('/').to_ascii_lowercase();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    origin.split_once("://").is_some_and(|(_, rest)| !host.is_empty() && rest == host) || origin == public_origin
}

/// `GET /api/terminal/sessions/{id}/ws`: a terminal, live.
async fn attach(
    State(state): State<AppState>,
    Extension(terminals): Extension<Arc<Terminals>>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Err(refused) = admin_only(&me) {
        return refused.into_response();
    }
    if !from_polybius(&headers, &state.public_origin) {
        return ApiError::Forbidden("This request did not come from Polybius itself.".into()).into_response();
    }
    let terminal = match terminals.get(id) {
        Ok(terminal) => terminal,
        Err(gone) => return gone.into_response(),
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(refused) => return refused.into_response(),
    };
    let session = crate::auth::session_hash(&headers).unwrap_or_default();
    upgrade.on_upgrade(move |socket| view(socket, terminal, state.db, session))
}

/// Whether the session (by its token's hash) is still open, and its person still the admin.
async fn still_admin(db: &Db, session: &str) -> bool {
    let conn = db.conn().await;
    let query = "SELECT is_admin, is_agent FROM users
                 WHERE id = (SELECT user_id FROM sessions WHERE token_hash = ?1 AND expires_at > ?2)";
    let Ok(mut rows) = conn.query(query, (session, now())).await else { return false };
    match rows.next().await {
        Ok(Some(row)) => row.get::<bool>(0).unwrap_or(false) && !row.get::<bool>(1).unwrap_or(true),
        _ => false,
    }
}

/// What a viewer sends besides keystrokes.
#[derive(serde::Deserialize)]
struct Control {
    resize: Option<Size>,
}

#[derive(serde::Deserialize)]
struct Size {
    cols: u16,
    rows: u16,
}

const ENDED_NOTICE: &str = r#"{"ended":true}"#;

/// Shows a terminal to one viewer: what it kept, then what it prints, and takes what the viewer types.
async fn view(socket: WebSocket, terminal: Arc<Terminal>, db: Db, session: String) {
    let (mut outgoing, mut incoming) = socket.split();
    let (replay, ended, mut output) = terminal.watch();
    if !replay.is_empty() && outgoing.send(WsMessage::Binary(replay.into())).await.is_err() {
        return;
    }
    if ended {
        let _ = outgoing.send(WsMessage::Text(ENDED_NOTICE.into())).await;
        let _ = outgoing.close().await;
        return;
    }
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.tick().await; // the first tick is immediate; the session was just checked
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !still_admin(&db, &session).await {
                    break;
                }
            },
            printed = output.recv() => match printed {
                Ok(Output::Bytes(bytes)) => {
                    if outgoing.send(WsMessage::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                Ok(Output::Ended) | Err(broadcast::error::RecvError::Closed) => {
                    let _ = outgoing.send(WsMessage::Text(ENDED_NOTICE.into())).await;
                    break;
                }
                // Too far behind: the viewer reconnects, and is shown what was kept.
                Err(broadcast::error::RecvError::Lagged(_)) => break,
            },
            message = incoming.next() => match message {
                Some(Ok(WsMessage::Binary(bytes))) => terminal.type_in(bytes.to_vec()),
                Some(Ok(WsMessage::Text(text))) => {
                    if let Ok(Control { resize: Some(size) }) = serde_json::from_str::<Control>(text.as_str()) {
                        terminal.resize(size.cols, size.rows);
                    }
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = outgoing.close().await;
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    use super::*;

    /// `/bin/sh`, not a login shell, in `home`.
    fn sh(home: &FsPath) -> Shell {
        Shell { program: "/bin/sh".into(), args: Vec::new(), home: home.to_path_buf(), user: "polybius".into() }
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn printed(terminal: &Terminal) -> String {
        String::from_utf8_lossy(&lock(&terminal.screen).scrollback.contents()).into_owned()
    }

    #[tokio::test]
    async fn a_shell_runs_in_a_terminal() {
        let home = std::env::temp_dir();
        let terminals = Arc::new(Terminals::new(true, sh(&home)));
        let terminal = terminals.open("ada").unwrap();
        assert_eq!(terminal.name(), "Terminal 1");
        assert_eq!(terminals.open("ada").unwrap().name(), "Terminal 2");
        terminal.run("echo polybius-$((40 + 2))").await.unwrap();
        until("the echo", || printed(&terminal).contains("polybius-42")).await;
        // A clean environment: a terminal's own variables, none of the server's.
        terminal.run("echo \"term=$TERM home=$HOME cargo=[$CARGO_MANIFEST_DIR]\"").await.unwrap();
        let expected = format!("term=xterm-256color home={} cargo=[]", home.display());
        until("the environment", || printed(&terminal).contains(&expected)).await;
        // Several lines, typed in as they are (`/bin/sh` asks for no bracketed paste).
        terminal.run("A=4\necho multi-$((A * 2))\n").await.unwrap();
        until("both lines", || printed(&terminal).contains("multi-8")).await;
        // A viewer is shown what was printed, then what comes, and takes keystrokes.
        let (replay, ended, mut output) = terminal.watch();
        assert!(String::from_utf8_lossy(&replay).contains("polybius-42") && !ended);
        terminal.type_in(b"echo typed-$((6 * 7))\r".to_vec());
        let mut live = String::new();
        while !live.contains("typed-42") {
            match tokio::time::timeout(Duration::from_secs(15), output.recv()).await.unwrap().unwrap() {
                Output::Bytes(bytes) => live.push_str(&String::from_utf8_lossy(&bytes)),
                Output::Ended => panic!("the terminal ended"),
            }
        }
        // A shell that exits ends its terminal, and it is forgotten.
        terminal.run("exit").await.unwrap();
        until("the end", || terminal.ended()).await;
        until("the terminal forgotten", || terminals.get(terminal.id).is_err()).await;
        assert!(matches!(output.recv().await, Ok(Output::Ended | Output::Bytes(_))));
        assert_eq!(terminals.list().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Terminal 2"]);
        // Closing one hangs it up; the next takes the first name free.
        let second = terminals.get(terminal.id + 1).unwrap();
        second.hang_up();
        until("the hang-up", || second.ended()).await;
        let mut many: Vec<_> = (0..MAX_TERMINALS).map(|_| terminals.open("ada").unwrap()).collect();
        assert_eq!(many[0].name(), "Terminal 1");
        assert!(matches!(terminals.open("ada"), Err(ApiError::Conflict(_))));
        for terminal in many.drain(..) {
            terminal.hang_up();
            until("every hang-up", || terminal.ended()).await;
        }
    }

    #[tokio::test]
    async fn bash_takes_a_pasted_block_whole() {
        if !FsPath::new("/bin/bash").is_file() {
            return;
        }
        let shell = Shell {
            program: "/bin/bash".into(),
            args: vec!["--noprofile".into(), "--norc".into(), "-i".into()],
            home: std::env::temp_dir(),
            user: "polybius".into(),
        };
        let terminals = Arc::new(Terminals::new(true, shell));
        let terminal = terminals.open("ada").unwrap();
        // Typed line by line, the prompt on the first line would take the second as its answer; pasted whole, it waits
        // for its own, and the second line runs after.
        terminal.run("read -r -p \"ans$((2 + 3))? \" A\necho \"got-$A-$((1 + 1))\"\n").await.unwrap();
        until("the prompt", || printed(&terminal).contains("ans5? ")).await;
        terminal.type_in(b"yes\r".to_vec());
        until("the second line", || printed(&terminal).contains("got-yes-2")).await;
        terminal.hang_up();
        until("the hang-up", || terminal.ended()).await;
    }

    #[test]
    fn bracketed_paste_is_followed() {
        let mut paste = PasteMode::default();
        paste.feed(b"$ \x1b[?2004h");
        assert!(paste.on);
        // A sequence split across two reads.
        paste.feed(b"ls\r\n\x1b[?20");
        assert!(paste.on);
        paste.feed(b"04lfile\r\n");
        assert!(!paste.on);
        paste.feed(b"\x1b");
        paste.feed(b"[?2004h");
        assert!(paste.on);
        // The last of the two in a read decides.
        paste.feed(b"\x1b[?2004h prompt \x1b[?2004l");
        assert!(!paste.on);
        paste.feed(b"no sequence here");
        assert!(!paste.on);

        // Pasted whole, without paste markers of its own, then Enter.
        assert_eq!(
            typed("sudo apt update\nsudo apt upgrade\n", true),
            b"\x1b[200~sudo apt update\nsudo apt upgrade\x1b[201~\r"
        );
        assert_eq!(typed("a\x1b[201~b\x1b[20\x1b[201~1~c", true), b"\x1b[200~abc\x1b[201~\r");
        // Without bracketed paste: each line typed, then Enter.
        assert_eq!(typed("a\r\nb\n\n", false), b"a\rb\r");
    }

    #[test]
    fn the_scrollback_keeps_the_end() {
        let mut scrollback = Scrollback::default();
        scrollback.push(b"one\ntwo\n");
        assert_eq!(scrollback.contents(), b"one\ntwo\n");
        let line = [b'x'; 1023].iter().copied().chain(*b"\n").collect::<Vec<u8>>();
        for _ in 0..300 {
            scrollback.push(&line);
        }
        scrollback.push(b"last");
        let contents = scrollback.contents();
        assert!(scrollback.bytes.len() == SCROLLBACK && contents.len() < SCROLLBACK);
        // It starts at a line, not in the middle of one, and ends with what came last.
        assert!(contents.starts_with(&line) && contents.ends_with(b"\nlast"));
        // More than it holds at once: only the end.
        scrollback.push(&vec![b'y'; SCROLLBACK + 10]);
        assert_eq!(scrollback.bytes.len(), SCROLLBACK);
        assert!(scrollback.bytes.iter().all(|b| *b == b'y'));
    }

    /// A workspace with an admin (`ada`), a member (`bo`) and an agent (`claude`), each signed in (`tok-<name>`).
    async fn workspace(name: &str) -> (AppState, PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-terminal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(data.clone()).await.unwrap();
        let far = now() + 60_000_000;
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 1, 0, 0), ('bo', 'Bo', '!', 0, 0, 0), ('claude', 'Claude', '!', 0, 1, 0);
                 INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
                 VALUES ('{}', 1, 0, {far}), ('{}', 2, 0, {far}), ('{}', 3, 0, {far});",
                crate::auth::token_hash("tok-ada"),
                crate::auth::token_hash("tok-bo"),
                crate::auth::token_hash("tok-claude"),
            ))
            .await
            .unwrap();
        (state, data)
    }

    /// The terminal's routes as the server has them: under `/api`, behind the same-origin check.
    fn app(state: &AppState, terminals: &Arc<Terminals>) -> Router {
        Router::new()
            .nest("/api", routes(Arc::clone(terminals)))
            .layer(axum::middleware::from_fn_with_state(state.clone(), crate::same_origin))
            .with_state(state.clone())
    }

    async fn call(app: &Router, method: &str, uri: &str, who: Option<&str>, body: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::builder().method(method).uri(uri).header("x-polybius", "1");
        if let Some(who) = who {
            request = request.header(header::COOKIE, format!("polybius_session=tok-{who}"));
        }
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request.body(body.map_or_else(Body::empty, |b| Body::from(b.to_owned()))).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn only_the_admin_reaches_terminals() {
        let (state, data) = workspace("routes").await;
        let home = std::env::temp_dir();

        // Off: every route answers 404, to everyone.
        let off = Arc::new(Terminals::new(false, sh(&home)));
        let app_off = app(&state, &off);
        for (method, uri, who) in [
            ("GET", "/api/terminal/sessions", None),
            ("GET", "/api/terminal/sessions", Some("ada")),
            ("POST", "/api/terminal/sessions", Some("ada")),
            ("DELETE", "/api/terminal/sessions/1", Some("ada")),
            ("POST", "/api/terminal/sessions/1/run", Some("ada")),
            ("GET", "/api/terminal/sessions/1/ws", Some("ada")),
        ] {
            assert_eq!(call(&app_off, method, uri, who, None).await.0, StatusCode::NOT_FOUND, "{method} {uri}");
        }

        // On: no one signed in, a member or an agent is refused.
        let on = Arc::new(Terminals::new(true, sh(&home)));
        let app_on = app(&state, &on);
        assert_eq!(call(&app_on, "GET", "/api/terminal/sessions", None, None).await.0, StatusCode::UNAUTHORIZED);
        for who in ["bo", "claude"] {
            assert_eq!(call(&app_on, "GET", "/api/terminal/sessions", Some(who), None).await.0, StatusCode::FORBIDDEN);
            assert_eq!(call(&app_on, "POST", "/api/terminal/sessions", Some(who), None).await.0, StatusCode::FORBIDDEN);
        }
        assert!(on.list().is_empty());
        // The admin opens one, runs a command in it, and closes it.
        let (status, body) = call(&app_on, "POST", "/api/terminal/sessions", Some("ada"), None).await;
        assert_eq!(status, StatusCode::CREATED);
        let opened: TerminalSession = serde_json::from_str(&body).unwrap();
        assert_eq!(opened.name, "Terminal 1");
        let (status, body) = call(&app_on, "GET", "/api/terminal/sessions", Some("ada"), None).await;
        assert_eq!(
            (status, serde_json::from_str::<Vec<TerminalSession>>(&body).unwrap()),
            (StatusCode::OK, vec![opened.clone()])
        );
        let run = format!("/api/terminal/sessions/{}/run", opened.id);
        let command = r#"{"command":"echo routed-$((20 + 1))"}"#;
        for who in ["bo", "claude"] {
            assert_eq!(call(&app_on, "POST", &run, Some(who), Some(command)).await.0, StatusCode::FORBIDDEN);
            let close = format!("/api/terminal/sessions/{}", opened.id);
            assert_eq!(call(&app_on, "DELETE", &close, Some(who), None).await.0, StatusCode::FORBIDDEN);
        }
        assert_eq!(call(&app_on, "POST", &run, Some("ada"), Some(r#"{"command":"  \n"}"#)).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&app_on, "POST", &run, Some("ada"), Some(command)).await.0, StatusCode::OK);
        let terminal = on.get(opened.id).unwrap();
        until("the command", || printed(&terminal).contains("routed-21")).await;
        // A change without Polybius's header (another site's form) is refused before it reaches a terminal.
        let request = Request::builder()
            .method("POST")
            .uri("/api/terminal/sessions")
            .header(header::COOKIE, "polybius_session=tok-ada")
            .body(Body::empty())
            .unwrap();
        assert_eq!(app_on.clone().oneshot(request).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(on.list().len(), 1);

        // Live, over a real connection: only the admin, and only from Polybius's own page.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app(&state, &on)).into_future());
        let ws = format!("/api/terminal/sessions/{}/ws", opened.id);
        let own = format!("http://{address}");
        assert!(handshake(address, &ws, "ada", "https://evil.example").await.0.starts_with("HTTP/1.1 403"));
        assert!(
            handshake(address, &ws, "ada", &format!("http://localhost:{}", address.port())).await.0.starts_with("HTTP/1.1 403")
        );
        assert!(handshake(address, &ws, "bo", &own).await.0.starts_with("HTTP/1.1 403"));
        let (head, mut stream) = handshake(address, &ws, "ada", &own).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        // The viewer is shown what was printed, then types and sees the answer.
        read_frames(&mut stream, "routed-21").await;
        send_frame(&mut stream, 0x2, b"echo live-$((30 + 3))\r").await;
        send_frame(&mut stream, 0x1, br#"{"resize":{"cols":100,"rows":30}}"#).await;
        read_frames(&mut stream, "live-33").await;
        // Closed, the viewer is told it ended.
        let close = format!("/api/terminal/sessions/{}", opened.id);
        assert_eq!(call(&app_on, "DELETE", &close, Some("ada"), None).await.0, StatusCode::NO_CONTENT);
        read_frames(&mut stream, ENDED_NOTICE).await;
        until("the terminal closed", || on.list().is_empty()).await;
        server.abort();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Opens a WebSocket by hand: the answer's head, and the connection.
    async fn handshake(address: std::net::SocketAddr, path: &str, who: &str, origin: &str) -> (String, tokio::net::TcpStream) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\n\
             Cookie: polybius_session=tok-{who}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            if stream.read(&mut byte).await.unwrap() == 0 {
                break;
            }
            head.push(byte[0]);
        }
        (String::from_utf8_lossy(&head).into_owned(), stream)
    }

    /// Reads the server's frames until their text holds `wanted`.
    async fn read_frames(stream: &mut tokio::net::TcpStream, wanted: &str) -> String {
        use tokio::io::AsyncReadExt;
        let mut text = String::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !text.contains(wanted) {
            let left = deadline.saturating_duration_since(Instant::now());
            let read = async {
                let mut head = [0u8; 2];
                stream.read_exact(&mut head).await?;
                let length = match head[1] & 0x7f {
                    126 => u64::from(stream.read_u16().await?),
                    127 => stream.read_u64().await?,
                    n => u64::from(n),
                };
                let mut payload = vec![0u8; usize::try_from(length).unwrap()];
                stream.read_exact(&mut payload).await?;
                io::Result::Ok(payload)
            };
            let payload = tokio::time::timeout(left, read).await.expect("timed out reading frames").unwrap();
            text.push_str(&String::from_utf8_lossy(&payload));
        }
        text
    }

    /// Sends a client's frame (masked, as clients must).
    async fn send_frame(stream: &mut tokio::net::TcpStream, opcode: u8, payload: &[u8]) {
        use tokio::io::AsyncWriteExt;
        let mask = [7u8, 11, 13, 17];
        let mut frame = vec![0x80 | opcode, 0x80 | u8::try_from(payload.len()).unwrap()];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        stream.write_all(&frame).await.unwrap();
    }
}
