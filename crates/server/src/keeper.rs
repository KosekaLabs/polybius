//! A session's keeper: a small process of Polybius's own that holds an agent's resident session (its container, its
//! harness and the subagents and background tasks the harness runs) apart from the server, so the session lives on
//! through the server's restarts (an update's, a crash's): the new server takes it back where it was (see
//! `resident::adopt`).
//!
//! `polybius session-keeper SPEC` reads what to run from `SPEC` (a file the server wrote and the keeper removes: the
//! program, its arguments, environment and folder, and the socket to listen on), leaves the server's process group and
//! session (it forks, the first process saying when the second is ready and exiting, so the keeper belongs to no
//! process of the server's), starts the session's process as its own child, and listens on the socket, in the server's
//! private folder, where only the server's own user may connect. It relays what the server writes to the session's
//! input, and what the session writes on its output to the server, line by line, each with its number: the lines the
//! server has not acknowledged yet are kept (64 MiB at most), and sent again, in order, to whoever connects next, so
//! nothing is lost while no server is there. It keeps the end of the session's error output, and once the session's
//! process ends, says how (its code and that end) to the server connected then or next, and ends itself (or after
//! `UNCLAIMED` with no one connected). One server at a time: a new connection replaces the one before.
//!
//! The protocol, one JSON object per line. From the keeper: `{"hello": {"version", "pid"}}` first, then
//! `{"seq": n, "out": line}` for each line of the session's output, and `{"exit": code, "stderr": text}` at its end.
//! From the server: `{"in": base64}` (bytes for the session's input), `{"ack": n}` (every line up to `n` is taken),
//! `{"close_input": true}` (the session is asked to end) and `{"kill": true}`.

use std::{
    collections::VecDeque,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
};

/// The protocol's version: a server meeting a keeper of another one does not take its session back.
pub const VERSION: u64 = 1;
/// The keeper's socket, in the session's own folder of sockets.
pub const SOCKET: &str = "keeper.sock";
/// How long a keeper whose session ended waits for a server to say so to.
const UNCLAIMED: Duration = Duration::from_secs(30 * 60);
/// The most the lines not acknowledged yet may hold, in bytes: past it, the oldest go.
const KEPT_AT_MOST: usize = 64 << 20;
/// How much of the session's error output is kept, its end.
const STDERR_KEPT: usize = 16 * 1024;
/// How long the server waits for a keeper to say it is ready.
const READY_WITHIN: Duration = Duration::from_secs(30);

/// What a keeper runs: as the server built its command.
#[derive(Debug, Serialize, Deserialize)]
pub struct Spec {
    program: String,
    args: Vec<String>,
    /// Each variable set (or, without a value, removed) beside the keeper's own environment.
    envs: Vec<(String, Option<String>)>,
    dir: Option<String>,
    socket: String,
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

impl Spec {
    /// What `command` runs, its socket at `socket`.
    pub fn of(command: &tokio::process::Command, socket: &Path) -> Self {
        let std = command.as_std();
        let text = |s: &std::ffi::OsStr| encode(s.as_bytes());
        Spec {
            program: text(std.get_program()),
            args: std.get_args().map(text).collect(),
            envs: std.get_envs().map(|(k, v)| (text(k), v.map(text))).collect(),
            dir: std.get_current_dir().map(|d| text(d.as_os_str())),
            socket: text(socket.as_os_str()),
        }
    }

    fn os(text: &str) -> OsString {
        OsString::from_vec(decode(text).unwrap_or_default())
    }

    /// The command it runs, its input and outputs piped to the keeper.
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(Self::os(&self.program));
        command.args(self.args.iter().map(|a| Self::os(a)));
        for (key, value) in &self.envs {
            match value {
                Some(value) => command.env(Self::os(key), Self::os(value)),
                None => command.env_remove(Self::os(key)),
            };
        }
        if let Some(dir) = &self.dir {
            command.current_dir(Self::os(dir));
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn socket(&self) -> PathBuf {
        PathBuf::from(Self::os(&self.socket))
    }
}

// The keeper.

/// `polybius session-keeper SPEC`: see the module's notes. Answers once the keeper is ready (in a process of its own),
/// or says why it is not.
pub fn main(spec: Option<&String>) -> mabe::Result<()> {
    let Some(path) = spec else { mabe::bail!("Usage: polybius session-keeper SPEC") };
    let text = std::fs::read_to_string(path)?;
    let _ = std::fs::remove_file(path);
    let spec: Spec = serde_json::from_str(&text)?;
    let (read_end, write_end) = ready_pipe()?;
    // (Before any thread: the second process runs on, its own session's leader, apart from whoever started the
    // first.)
    // SAFETY: no thread runs yet in this process; the child goes on with its own runtime.
    match unsafe { libc::fork() } {
        -1 => mabe::bail!("The keeper could not start: {}", std::io::Error::last_os_error()),
        0 => {
            // SAFETY: the pipe's end this process does not use.
            unsafe { libc::close(read_end) };
            // SAFETY: setsid has no preconditions; a new session leaves the starter's process group and terminal.
            unsafe { libc::setsid() };
            quiet_stdio();
            // SAFETY: the pipe's write end, owned from here on.
            let ready = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(write_end) };
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            runtime.block_on(keep(spec, ready));
            std::process::exit(0);
        }
        _ => {
            // SAFETY: the pipe's end this process does not use.
            unsafe { libc::close(write_end) };
            // SAFETY: the pipe's read end, owned from here on.
            let mut said = String::new();
            let mut ready = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(read_end) };
            let _ = std::io::Read::read_to_string(&mut ready, &mut said);
            let said = said.trim();
            if said.starts_with("ready ") {
                println!("{said}");
                Ok(())
            } else {
                mabe::bail!("The keeper did not start: {}", if said.is_empty() { "it said nothing" } else { said })
            }
        }
    }
}

/// The pipe the keeper says it is ready on (its read end, its write end), both closed on exec: the session the keeper
/// starts must not hold the write end, or the first process, which reads until it closes, would wait as long as the
/// session lives (and the server give up on the keeper, leaving it behind).
fn ready_pipe() -> mabe::Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` holds two descriptors for `pipe2` to fill.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        mabe::bail!("The keeper could not open a pipe: {}", std::io::Error::last_os_error());
    }
    Ok((fds[0], fds[1]))
}

/// The keeper's standard input and outputs go nowhere: it belongs to no terminal and no one reads them.
fn quiet_stdio() {
    if let Ok(null) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/null") {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&null);
        for target in 0..3 {
            // SAFETY: both descriptors are open; dup2 replaces the target.
            unsafe { libc::dup2(fd, target) };
        }
    }
}

/// Starts the session's process, says it is ready (or why not) on `ready`, and keeps it.
async fn keep(spec: Spec, mut ready: std::fs::File) {
    use std::io::Write;
    let socket = spec.socket();
    let _ = std::fs::remove_file(&socket);
    let listener = match bind(&socket) {
        Ok(listener) => listener,
        Err(e) => {
            let _ = writeln!(ready, "could not listen on {}: {e}", socket.display());
            return;
        }
    };
    let child = match spec.command().spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = writeln!(ready, "could not start the session: {e}");
            let _ = std::fs::remove_file(&socket);
            return;
        }
    };
    let _ = writeln!(ready, "ready {}", child.id().unwrap_or(0));
    drop(ready);
    let own = socket_id(&socket);
    serve(listener, child).await;
    // (Only its own: a session drained as it rolled over goes on after the next one there took the socket's name, see
    // `drain`.)
    if own.is_some() && socket_id(&socket) == own {
        let _ = std::fs::remove_file(&socket);
    }
}

/// Which file a socket's name is now (its device and inode), if it is there.
fn socket_id(socket: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(socket).ok().map(|m| (m.dev(), m.ino()))
}

/// Listens on `socket`, which only the server's own user may reach.
fn bind(socket: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// What the keeper hears while it keeps a session.
enum Heard {
    Line(String),
    Exited(Option<i32>),
    Client(UnixStream),
    Said(u64, Option<Value>),
}

/// Keeps `child`, relaying for whoever connects on `listener`, until it has ended and that was said (see the module's
/// notes).
pub async fn serve(listener: UnixListener, mut child: tokio::process::Child) {
    let pid = child.id().unwrap_or(0);
    let mut stdin = child.stdin.take();
    let (tx, mut rx) = mpsc::unbounded_channel::<Heard>();
    let stderr = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(Heard::Line(line)).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(mut stream) = child.stderr.take() {
        let stderr = stderr.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stream.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let mut kept = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                kept.extend_from_slice(&buffer[..n]);
                if kept.len() > STDERR_KEPT {
                    let excess = kept.len() - STDERR_KEPT / 2;
                    kept.drain(..excess);
                }
            }
        });
    }
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        if crate::approvals::ours(&stream) && tx.send(Heard::Client(stream)).is_err() {
                            break;
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        });
    }
    // The child's end, watched beside (its handle stays here, to be killed).
    let (killer, mut kill) = mpsc::unbounded_channel::<()>();
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                _ = kill.recv() => {
                    let _ = child.start_kill();
                    child.wait().await.ok().and_then(|s| s.code())
                }
            };
            let _ = tx.send(Heard::Exited(code));
        });
    }
    let mut kept: VecDeque<(u64, String)> = VecDeque::new();
    let mut kept_bytes = 0usize;
    let mut next = 1u64;
    let mut client: Option<(u64, OwnedWriteHalf)> = None;
    let mut clients = 0u64;
    let mut exited: Option<Option<i32>> = None;
    let mut exit_told = false;
    loop {
        let heard = if exited.is_some() && client.is_none() {
            match tokio::time::timeout(UNCLAIMED, rx.recv()).await {
                Ok(heard) => heard,
                Err(_) => return,
            }
        } else {
            rx.recv().await
        };
        let Some(heard) = heard else { return };
        match heard {
            Heard::Line(line) => {
                kept_bytes += line.len();
                kept.push_back((next, line.clone()));
                while kept_bytes > KEPT_AT_MOST
                    && let Some((_, old)) = kept.pop_front()
                {
                    kept_bytes -= old.len();
                }
                if let Some((_, writer)) = client.as_mut()
                    && send(writer, &json!({ "seq": next, "out": line })).await.is_err()
                {
                    client = None;
                }
                next += 1;
            }
            Heard::Exited(code) => {
                exited = Some(code);
                if let Some((_, writer)) = client.as_mut() {
                    exit_told = send(writer, &exit_said(code, &stderr)).await.is_ok();
                }
            }
            Heard::Client(stream) => {
                clients += 1;
                let (reader, mut writer) = stream.into_split();
                let mut ok = send(&mut writer, &json!({ "hello": { "version": VERSION, "pid": pid } })).await.is_ok();
                for (seq, line) in &kept {
                    ok = ok && send(&mut writer, &json!({ "seq": seq, "out": line })).await.is_ok();
                }
                if let Some(code) = exited {
                    exit_told = ok && send(&mut writer, &exit_said(code, &stderr)).await.is_ok();
                }
                if ok {
                    let (tx, id) = (tx.clone(), clients);
                    tokio::spawn(read_client(reader, tx, id));
                    client = Some((clients, writer));
                }
            }
            Heard::Said(id, said) => {
                if client.as_ref().is_none_or(|(current, _)| *current != id) {
                    continue;
                }
                let Some(said) = said else {
                    client = None;
                    continue;
                };
                if let Some(acked) = said["ack"].as_u64() {
                    while kept.front().is_some_and(|(seq, _)| *seq <= acked) {
                        if let Some((_, old)) = kept.pop_front() {
                            kept_bytes -= old.len();
                        }
                    }
                } else if let Some(bytes) = said["in"].as_str().and_then(decode) {
                    let written = match stdin.as_mut() {
                        Some(pipe) => pipe.write_all(&bytes).await.and(pipe.flush().await).is_ok(),
                        None => false,
                    };
                    if !written {
                        stdin = None;
                    }
                } else if said["close_input"] == true {
                    stdin = None;
                } else if said["kill"] == true {
                    stdin = None;
                    let _ = killer.send(());
                }
            }
        }
        // Its session ended, said, and every line taken: the keeper's work is done.
        if exited.is_some() && exit_told && kept.is_empty() {
            return;
        }
    }
}

/// How the session's process ended, as said to the server.
fn exit_said(code: Option<i32>, stderr: &std::sync::Mutex<Vec<u8>>) -> Value {
    let tail = String::from_utf8_lossy(&stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned();
    json!({ "exit": code, "stderr": tail })
}

/// Reads what a server says, line by line, until it goes (`None` then).
async fn read_client(reader: OwnedReadHalf, tx: mpsc::UnboundedSender<Heard>, id: u64) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let said = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
        if tx.send(Heard::Said(id, Some(said))).is_err() {
            return;
        }
    }
    let _ = tx.send(Heard::Said(id, None));
}

async fn send(writer: &mut OwnedWriteHalf, said: &Value) -> std::io::Result<()> {
    let mut line = said.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

// The server's side.

/// What a keeper says to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    /// A line of the session's output, with its number.
    Out(u64, String),
    /// The session's process ended: its code, and the end of its error output.
    Exit(Option<i32>, String),
}

/// The server's way to a keeper: what it says, and the way to it (`Input`).
pub struct Link {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    input: Input,
}

/// The way to a keeper, shared: what goes to the session's input, and the server's word on what it took.
#[derive(Clone)]
pub struct Input {
    writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    /// The keeper's process, as its socket says, held from then on (see `peer`).
    process: Option<crate::processes::Held>,
}

impl Input {
    async fn say(&self, said: &Value) -> std::io::Result<()> {
        let mut writer = self.writer.lock().await;
        send(&mut writer, said).await
    }

    /// The keeper's process (none if its socket did not say).
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(crate::processes::Held::pid)
    }

    /// The keeper's process, held by a pidfd (none if its socket did not say): what its containers run under.
    pub fn process(&self) -> Option<crate::processes::Held> {
        self.process.clone()
    }

    /// Writes `bytes` to the session's input.
    pub async fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        self.say(&json!({ "in": encode(bytes) })).await
    }

    /// Every line up to `seq` is taken.
    pub async fn ack(&self, seq: u64) -> std::io::Result<()> {
        self.say(&json!({ "ack": seq })).await
    }

    /// Asks the session to end: its input closes.
    pub async fn close(&self) -> std::io::Result<()> {
        self.say(&json!({ "close_input": true })).await
    }

    /// Kills the session's process.
    pub async fn kill(&self) -> std::io::Result<()> {
        self.say(&json!({ "kill": true })).await
    }
}

/// The process at the other end of `stream`, held by a pidfd: the one the kernel gives of the process that connected
/// (`SO_PEERPIDFD`), or, from a kernel that has none, one opened on the number it says (`SO_PEERCRED`), then taken
/// only while the socket is still open at its end (the keeper's socket is its own: once it ends, its end is closed,
/// whatever it wrote before is still to be read).
fn peer(stream: &UnixStream) -> Option<crate::processes::Held> {
    let pid = stream.peer_cred().ok()?.pid().and_then(|pid| u32::try_from(pid).ok())?;
    let socket = std::os::fd::AsRawFd::as_raw_fd(stream);
    if let Some(fd) = peer_pidfd(socket) {
        return Some(crate::processes::Held::of(pid, fd));
    }
    let held = crate::processes::Held::open(pid)?;
    let mut asked = libc::pollfd { fd: socket, events: libc::POLLRDHUP, revents: 0 };
    // SAFETY: `poll` reads and writes the one `pollfd` given, and waits for nothing.
    let polled = unsafe { libc::poll(&raw mut asked, 1, 0) };
    let closed = asked.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0;
    (polled >= 0 && !closed && held.alive()).then_some(held)
}

/// The pidfd the kernel gives of the process that connected to `socket` (`SO_PEERPIDFD`, Linux 6.5 on). None from an
/// older kernel, or on an architecture whose number for it is not the generic one.
fn peer_pidfd(socket: std::os::fd::RawFd) -> Option<std::os::fd::OwnedFd> {
    /// `SO_PEERPIDFD`, as the kernel's generic socket options number it (`libc` does not name it yet): the
    /// architectures that number their options their own way (Alpha, MIPS, PA-RISC, SPARC) go without it.
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "riscv32",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x"
    ))]
    const SO_PEERPIDFD: Option<libc::c_int> = Some(77);
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "riscv32",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x"
    )))]
    const SO_PEERPIDFD: Option<libc::c_int> = None;
    let size = std::mem::size_of::<libc::c_int>();
    let (mut fd, mut len): (libc::c_int, libc::socklen_t) = (-1, libc::socklen_t::try_from(size).ok()?);
    // SAFETY: `getsockopt` writes at most `len` bytes into `fd`, which is that long; the socket is open.
    let got = unsafe { libc::getsockopt(socket, libc::SOL_SOCKET, SO_PEERPIDFD?, (&raw mut fd).cast(), &raw mut len) };
    // (Anything but a whole number written is not a file descriptor given: never taken, so never closed as one.)
    if got != 0 || fd < 0 || usize::try_from(len).ok() != Some(size) {
        return None;
    }
    // SAFETY: the kernel just gave this file descriptor, ours alone.
    Some(unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

impl Link {
    /// Connects to the keeper listening on `socket`: answers the link once it said hello, with the version of its
    /// protocol it speaks (the caller takes only `VERSION`).
    pub async fn connect(socket: &Path) -> std::io::Result<(Link, u64)> {
        let stream = UnixStream::connect(socket).await?;
        let process = peer(&stream);
        let (reader, writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let hello = tokio::time::timeout(READY_WITHIN, lines.next_line())
            .await
            .map_err(|_| std::io::Error::other("the keeper said nothing"))??
            .ok_or_else(|| std::io::Error::other("the keeper closed at once"))?;
        let hello: Value = serde_json::from_str(&hello).map_err(std::io::Error::other)?;
        let version = hello["hello"]["version"].as_u64().ok_or_else(|| std::io::Error::other("the keeper said no hello"))?;
        let input = Input { writer: Arc::new(tokio::sync::Mutex::new(writer)), process };
        Ok((Link { lines, input }, version))
    }

    /// The way to the keeper, to share.
    pub fn input(&self) -> Input {
        self.input.clone()
    }

    /// What the keeper says next: none once it is gone (the server then knows nothing more of the session).
    pub async fn next(&mut self) -> std::io::Result<Option<From>> {
        loop {
            let Some(line) = self.lines.next_line().await? else { return Ok(None) };
            let said: Value = match serde_json::from_str(&line) {
                Ok(said) => said,
                Err(_) => continue,
            };
            if let (Some(seq), Some(out)) = (said["seq"].as_u64(), said["out"].as_str()) {
                return Ok(Some(From::Out(seq, out.to_owned())));
            }
            if said.get("exit").is_some() {
                let code = said["exit"].as_i64().and_then(|c| i32::try_from(c).ok());
                return Ok(Some(From::Exit(code, said["stderr"].as_str().unwrap_or_default().to_owned())));
            }
        }
    }
}

/// Starts a keeper for `command` (the session's sandboxed harness, as the server built it), listening on `socket`
/// (in the session's own folder of sockets, see `Layout::session_sockets`), apart from the server's process (see the
/// module's notes; in a scope of its own under the user's systemd when there is one, so stopping the server's service
/// leaves it). Answers once it is ready.
pub async fn launch(command: &tokio::process::Command, socket: &Path) -> Result<(), String> {
    let spec = Spec::of(command, socket);
    let folder = socket.parent().ok_or("the keeper's socket has no folder")?;
    let spec_path = folder.join("keeper.json");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let json = serde_json::to_vec(&spec).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&spec_path);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&spec_path)
            .map_err(|e| format!("could not write what the keeper runs: {e}"))?;
        std::io::Write::write_all(&mut file, &json).map_err(|e| format!("could not write what the keeper runs: {e}"))?;
    }
    let program = crate::approvals::own_program()?;
    let mut started = match scope_program() {
        Some(systemd_run) => {
            let mut command = tokio::process::Command::new(systemd_run);
            command.args(["--user", "--scope", "--quiet", "--collect"]).arg(&program);
            command
        }
        None => tokio::process::Command::new(&program),
    };
    started.arg("session-keeper").arg(&spec_path);
    started.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let output = tokio::time::timeout(READY_WITHIN, started.output()).await;
    let _ = std::fs::remove_file(&spec_path);
    let problem = match output {
        Err(_) => "the keeper did not say it was ready in time".to_owned(),
        Ok(Err(e)) => format!("the keeper could not start: {e}"),
        Ok(Ok(output)) => {
            let said = String::from_utf8_lossy(&output.stdout);
            if output.status.success() && said.trim().starts_with("ready ") {
                return Ok(());
            }
            let problem = String::from_utf8_lossy(&output.stderr);
            format!("the keeper did not start: {}", problem.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no word"))
        }
    };
    // (A keeper that started all the same, and the session it holds, are not left behind: the server runs the
    // session itself instead.)
    end_at(socket).await;
    Err(problem)
}

/// A keeper for `command` in this process, on `socket` (for tests, whose program is not Polybius's).
#[cfg(test)]
pub fn keep_here(command: &tokio::process::Command, socket: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(socket);
    let listener = bind(socket).map_err(|e| e.to_string())?;
    let child = Spec::of(command, socket).command().spawn().map_err(|e| e.to_string())?;
    tokio::spawn(serve(listener, child));
    Ok(())
}

/// Ends the keeper listening on `socket`, if one does, and the session it holds. Answers whether one did.
pub(crate) async fn end_at(socket: &Path) -> bool {
    let Ok(Ok((mut link, _))) = tokio::time::timeout(Duration::from_secs(5), Link::connect(socket)).await else {
        return false;
    };
    let _ = link.input().kill().await;
    // (Its session's end heard, the keeper ends too, rather than wait for a server to tell it to.)
    let draining = async {
        while let Ok(Some(said)) = link.next().await {
            if let From::Out(seq, _) = said {
                let _ = link.input().ack(seq).await;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), draining).await;
    true
}

/// Why the last keeper the server started did not hold its session (none since this server started, or the last one
/// did): said with the sessions that run as the server's own child instead (see `sessions`).
static LAST_PROBLEM: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Notes how the last keeper went: `None` when it holds its session, else why not.
pub fn note(problem: Option<&str>) {
    *LAST_PROBLEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = problem.map(str::to_owned);
}

/// Why the last keeper started did not hold its session, if it did not.
pub fn last_problem() -> Option<String> {
    LAST_PROBLEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Whether resident sessions are kept apart from the server (on unless `POLYBIUS_SESSION_KEEPERS` is `0`).
pub fn enabled() -> bool {
    std::env::var("POLYBIUS_SESSION_KEEPERS").map_or(true, |v| v.trim() != "0")
}

/// Ends the sessions keepers still hold in `sockets` (the folder of the sessions' sockets, see
/// `Layout::request_sockets`, which every workspace of the installation shares) for the agents `agents`, and no other's,
/// which no server took back: their work is carried on anew (see `under_way`). Answers how many there were.
pub async fn end_left(sockets: &Path, agents: &std::collections::HashSet<polybius_protocol::Id>) -> usize {
    let Ok(entries) = std::fs::read_dir(sockets) else { return 0 };
    let mut ended = 0;
    for entry in entries.flatten() {
        let socket = entry.path().join(SOCKET);
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((agent, place)) = name.strip_prefix("session-").and_then(agent_named) else { continue };
        if !agents.contains(&agent) {
            continue;
        }
        // (A session the server took back is its own again. One a place's own session held before the agent had one
        // session never is.)
        if !socket.exists() || (place.is_none() && crate::resident::is_live(agent)) {
            continue;
        }
        if end_at(&socket).await {
            ended += 1;
        } else {
            let _ = std::fs::remove_file(&socket);
        }
    }
    ended
}

/// Ends the keepers of this server's sessions for the agents `agents` (those started for a socket in `sockets`, the
/// folder of the sessions' sockets, in a session's folder named after one of them: never another workspace's agent's)
/// that hold none of its live sessions (`keep`: the processes of the keepers that do, see `resident::keepers`): one a
/// server gave up on while it started, whose socket a later keeper of the same place took, is reached by no one else.
/// Run once the sessions kept through a restart are taken back, before any other starts. Answers how many it ended.
pub fn sweep(
    sockets: &Path,
    agents: &std::collections::HashSet<polybius_protocol::Id>,
    keep: &std::collections::HashSet<u32>,
) -> usize {
    let Ok(entries) = std::fs::read_dir("/proc") else { return 0 };
    let own = std::process::id();
    let mut ended = 0;
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid == own || keep.contains(&pid) {
            continue;
        }
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else { continue };
        if !keeper_of(&cmdline, sockets).is_some_and(|agent| agents.contains(&agent)) {
            continue;
        }
        let Ok(target) = i32::try_from(pid) else { continue };
        // SAFETY: kill has no memory preconditions; the process is one of this server's keepers (its session ends with
        // it, its container dying with its parent).
        if unsafe { libc::kill(target, libc::SIGTERM) } == 0 {
            ended += 1;
        }
    }
    ended
}

/// The agent whose session a process holds, if its command line (`cmdline`, as `/proc` gives it) is a keeper's for a
/// session's folder in `sockets` (`session-<agent>`, see `agent_named`).
fn keeper_of(cmdline: &[u8], sockets: &Path) -> Option<polybius_protocol::Id> {
    let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
    args.windows(2).filter(|pair| pair[0] == b"session-keeper").find_map(|pair| {
        let spec = Path::new(std::ffi::OsStr::from_bytes(pair[1])).strip_prefix(sockets).ok()?;
        let folder = spec.components().next()?.as_os_str().to_str()?;
        folder.strip_prefix("session-").and_then(agent_named).map(|(agent, _)| agent)
    })
}

/// Whether a process's command line (`cmdline`, as `/proc` gives it) is a keeper's for a socket in `sockets`.
#[cfg(test)]
fn keeps_for(cmdline: &[u8], sockets: &Path) -> bool {
    let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
    args.windows(2)
        .any(|pair| pair[0] == b"session-keeper" && Path::new(std::ffi::OsStr::from_bytes(pair[1])).starts_with(sockets))
}

/// The agent a session's folder of sockets is named after (`<agent>`, see `Layout::session_sockets`), with the place
/// for one a place's own session had before the agent had one session (`<agent>-<channel>-<thread or 0>`).
fn agent_named(name: &str) -> Option<(polybius_protocol::Id, Option<crate::jobs::Place>)> {
    let numbers: Vec<polybius_protocol::Id> = name.split('-').map(str::parse).collect::<Result<_, _>>().ok()?;
    match numbers[..] {
        [agent] => Some((agent, None)),
        [agent, channel, thread] => Some((agent, Some((channel, (thread != 0).then_some(thread))))),
        _ => None,
    }
}

/// `systemd-run`, when the server runs under the user's systemd (its `XDG_RUNTIME_DIR` holds the user manager's bus):
/// a keeper started through it is in a scope of its own, which the server's service stopping leaves running. Not when
/// `POLYBIUS_KEEPER_SCOPE` is `none`.
fn scope_program() -> Option<PathBuf> {
    if std::env::var("POLYBIUS_KEEPER_SCOPE").is_ok_and(|v| v.trim() == "none") {
        return None;
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    if !Path::new(&runtime).join("bus").exists() {
        return None;
    }
    crate::work::which("systemd-run")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_sockets_names_its_agent() {
        assert_eq!(agent_named("7"), Some((7, None)));
        // (A place's own session's, from before an agent had one session.)
        assert_eq!(agent_named("7-120-0"), Some((7, Some((120, None)))));
        assert_eq!(agent_named("7-120-45"), Some((7, Some((120, Some(45))))));
        for other in ["", "120-45", "a-120-0", "1-2-3-4", "7-120-"] {
            assert_eq!(agent_named(other), None, "{other:?}");
        }
        let layout = crate::layout::Layout::within("/data");
        let sockets = layout.session_sockets(7);
        let name = sockets.file_name().unwrap().to_str().unwrap();
        assert_eq!(agent_named(name.strip_prefix("session-").unwrap()), Some((7, None)));
    }

    /// A keeper for `script` (a shell's), in this process, on a socket in `folder`.
    fn kept(folder: &Path, script: &str) -> PathBuf {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::create_dir_all(folder).unwrap();
        let socket = folder.join(SOCKET);
        let listener = bind(&socket).unwrap();
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", script]).env("GREETING", "hello");
        let spec = Spec::of(&command, &socket);
        assert_eq!(spec.socket(), socket);
        let child = spec.command().spawn().unwrap();
        tokio::spawn(serve(listener, child));
        socket
    }

    #[tokio::test]
    async fn a_session_kept_apart_loses_nothing_while_no_server_is_there() {
        let folder = std::env::temp_dir().join(format!("polybius-keeper-{}", std::process::id()));
        // It echoes each line it reads, after its greeting, and ends when its input closes.
        let socket = kept(&folder, "echo \"$GREETING\"; while read -r line; do echo \"got $line\"; done; echo bye >&2; exit 3");
        let (mut link, version) = Link::connect(&socket).await.unwrap();
        assert_eq!(version, VERSION);
        // (Its keeper is this process here: the socket says so.)
        assert_eq!(link.input().pid(), Some(std::process::id()));
        assert_eq!(link.next().await.unwrap(), Some(From::Out(1, "hello".into())));
        link.input().write(b"one\n").await.unwrap();
        assert_eq!(link.next().await.unwrap(), Some(From::Out(2, "got one".into())));
        link.input().ack(1).await.unwrap();
        // The server goes (a restart): what the session says meanwhile is kept, and what was not taken is said again.
        link.input().write(b"two\n").await.unwrap();
        drop(link);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (mut link, _) = Link::connect(&socket).await.unwrap();
        assert_eq!(link.next().await.unwrap(), Some(From::Out(2, "got one".into())));
        assert_eq!(link.next().await.unwrap(), Some(From::Out(3, "got two".into())));
        link.input().ack(3).await.unwrap();
        // Asked to end, it ends, and the keeper says how.
        link.input().close().await.unwrap();
        assert_eq!(link.next().await.unwrap(), Some(From::Exit(Some(3), "bye\n".into())));
        // Said and taken: the keeper is done.
        assert_eq!(link.next().await.unwrap(), None);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_kept_session_can_be_killed() {
        let folder = std::env::temp_dir().join(format!("polybius-keeper-kill-{}", std::process::id()));
        let socket = kept(&folder, "echo up; sleep 600");
        let (mut link, _) = Link::connect(&socket).await.unwrap();
        assert_eq!(link.next().await.unwrap(), Some(From::Out(1, "up".into())));
        link.input().ack(1).await.unwrap();
        link.input().kill().await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), link.next()).await.unwrap().unwrap();
        assert!(matches!(ended, Some(From::Exit(None, _))), "{ended:?}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_session_does_not_hold_the_pipe_its_keeper_says_ready_on() {
        let (read_end, write_end) = ready_pipe().unwrap();
        for fd in [read_end, write_end] {
            // SAFETY: both descriptors are open, `ready_pipe`'s own.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "{fd} would be inherited");
            // SAFETY: as above, closed once.
            unsafe { libc::close(fd) };
        }
    }

    #[test]
    fn the_keepers_that_hold_no_live_session_are_ended_and_no_other() {
        let folder = std::env::temp_dir().join(format!("polybius-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let (sockets, elsewhere) = (folder.join("agent"), folder.join("other"));
        // Processes that look like keepers: of this folder (one held, one not), and of another.
        let keeper = |sockets: &Path, agent: u8| {
            let spec = sockets.join(format!("session-{agent}")).join("keeper.json");
            // (A shell that waits on its input, never written: it forks nothing, so no child of it ever shows this
            // command line for a moment, as one forked to sleep did, and was counted twice.)
            std::process::Command::new("sh")
                .args(["-c", "read line", "session-keeper"])
                .arg(&spec)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        // (And one of another workspace's agent, in the same folder.)
        let (mut left, mut held, mut other) = (keeper(&sockets, 1), keeper(&sockets, 1), keeper(&elsewhere, 1));
        let mut theirs = keeper(&sockets, 2);
        // (Once their command lines show.)
        let shown = |child: &std::process::Child| {
            std::fs::read(format!("/proc/{}/cmdline", child.id())).is_ok_and(|c| keeps_for(&c, &folder))
        };
        let since = std::time::Instant::now();
        while !(shown(&left) && shown(&held) && shown(&other) && shown(&theirs)) && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let keep = std::collections::HashSet::from([held.id()]);
        assert_eq!(keeper_of(&std::fs::read(format!("/proc/{}/cmdline", theirs.id())).unwrap(), &sockets), Some(2));
        assert_eq!(sweep(&sockets, &std::collections::HashSet::from([1]), &keep), 1);
        let since = std::time::Instant::now();
        let ended = loop {
            if let Some(status) = left.try_wait().unwrap() {
                break Some(status);
            }
            if since.elapsed() > Duration::from_secs(5) {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(ended.is_some_and(|status| !status.success()), "the keeper no server holds still runs");
        assert!(held.try_wait().unwrap().is_none() && other.try_wait().unwrap().is_none());
        assert!(theirs.try_wait().unwrap().is_none(), "another workspace's agent's keeper is left alone");
        for mut child in [held, other, theirs] {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(!keeps_for(b"polybius\0serve\0", &sockets));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
