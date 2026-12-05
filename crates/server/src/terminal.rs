//! A terminal on the server, for the admin alone: shells in pseudo-terminals, opened from the web client and kept while
//! the server runs, whatever the admin opens meanwhile. Off unless `POLYBIUS_TERMINAL=1`: off, every route here answers
//! 404 and the client shows no terminal, and nothing in the interface turns it on (a stolen session of the admin's must
//! not be able to).
//!
//! Each terminal is the service user's login shell (from the system's accounts, `/bin/bash` failing that), started in
//! that user's home, in a session of its own, with a clean environment (never the server's own, which holds its
//! secrets), and it runs as that user directly, outside the agent's container: `sudo` works there as in any terminal.
//! They are the server's, not a page's: each opening, closing or ending is told live to the admin
//! (`Event::TerminalsChanged`), so every device of theirs shows the same ones.
//! At most 8 are open at once. Each keeps the last 256 KiB of what it printed, replayed to whoever opens it (each part
//! at the size the terminal had as it printed it, see `Scrollback::contents`; always one frame, even empty), then
//! streams live to every viewer (`GET /api/terminal/sessions/{id}/ws`: binary frames carry the terminal's bytes both
//! ways; text frames are JSON for the rest, `{"resize":{"cols":…,"rows":…}}` from a viewer, the device in use winning: the
//! last to say its size, and a viewer again as it types; and `{"ended":true}` from the server). Its shell's line editor
//! does not highlight a paste (`INPUTRC`, kept beside the terminals, reads the system's settings and the user's own,
//! then turns readline's "active region" off). Closing one (`DELETE`) hangs up its shell, then kills it after a moment, and it
//! is gone.
//!
//! A shell that ends otherwise (it exits, or the server stops: a restart, an update) ends its terminal, which is kept
//! as it last was, read only, until an admin deletes it (`DELETE` again): listed as ended (never ready), replayed to
//! whoever opens it, then said ended, and readable by the agent's `terminal` tool as an open one is. At most 16 ended
//! ones are kept apart from the 8 open, the oldest ended going first. Each terminal is kept on disk too, in the
//! workspace's `terminals/` folder (`Layout::terminals`, the server user's alone, never in a backup): its scrollback
//! (`<id>.bytes`) and what is known of it (`<id>.json`: its number, when it ended, when it was last used), written
//! when its shell ends, every minute while it prints, and as the server stops; at the next start, every terminal found
//! there is kept as ended. Deleting a terminal deletes its files.
//!
//! Running a command (a code block's Run, `POST …/run`) types it into the terminal and presses Enter: pasted whole
//! (bracketed paste) when the shell asked for that, so a block of several lines runs as one and a password prompt on
//! its first line does not swallow the next. It is typed only once the shell is ready: a terminal just opened waits
//! for its first prompt, one already open for its shell to settle at its prompt. And it never goes over what someone
//! typed and has not run, nor into a program running in the terminal: the shell's line is followed from what it prints
//! (a shell with a line editor asks for bracketed paste exactly while it reads a line) and what is typed into it, and
//! from who is in front of the terminal (its foreground process group). At a prompt whose line is empty, or only
//! spaces (deleted first), the command is typed there; else it runs in a new terminal, and the answer names that one.
//! The list of terminals says the same of each, as it stands when asked (`ready`), and where its shell is (its current
//! folder): a code block's Run offers only the terminals ready for it.
//!
//! Only the admins reach any of it (the terminals are the server's, shared by its admins), each with their session's
//! cookie alone (a live connection whose session ends, or whose person stops being an admin, closes within seconds), and a live connection must come from Polybius's own page (its
//! `Origin`); nothing here is reachable by the contained agent, and the terminals' descriptors are never inherited by
//! anything else the server starts. Opening, closing and running are logged; what a command said never is.
//!
//! The one way the agent sees a terminal is by asking, each time: its `terminal` tool (see `agent_tools`) puts a card
//! to an admin naming the terminal (open or ended) and how many of its last lines, and only if an admin approves it is
//! the agent given one snapshot of them (`Terminals::snapshot`), as plain text (`plain_lines`), read only: never a
//! live stream, never a keystroke. Terminals off, or none kept, it is not even asked.

use polybius_protocol::words::words;
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, OsString},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicI64, Ordering},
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
use polybius_protocol::{
    Event, Id, Kind, Named, RunCommand, TerminalSession,
    access::{self, Act, Standing},
};
use tokio::{
    io::unix::AsyncFd,
    sync::{broadcast, mpsc},
};

use crate::{
    AppState,
    access::Access,
    db::now,
    error::{ApiError, ApiResult},
};

/// How many terminals may be open at once.
const MAX_TERMINALS: usize = 8;
/// How many ended terminals are kept, apart from those open (the oldest ended goes first).
const MAX_ENDED: usize = 16;
/// How often the open terminals that printed since are written to disk (so a server stopped outright loses little).
const SAVE_EVERY: Duration = Duration::from_secs(60);
/// A new terminal's size, until a viewer says its own.
const COLS: u16 = 80;
const ROWS: u16 = 24;

/// How much of what a terminal printed it keeps, to replay to a viewer.
const SCROLLBACK: usize = 256 * 1024;
/// The longest command a Run takes.
const MAX_COMMAND: usize = 64 * 1024;
/// How long a shell hung up has to end before it is killed.
const GRACE: Duration = Duration::from_secs(2);
/// How often a live connection checks that its person is still the signed-in admin.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// How long a terminal just opened is given to ask for bracketed paste before its shell is taken for one that never
/// does (a plain `sh`, read while it is in front of the terminal and quiet).
const READY_WAIT: Duration = Duration::from_secs(3);
/// How long a Run waits for a terminal just opened to show its first prompt (then it types anyway, into a terminal
/// nobody has used yet), and for one already open to settle at its prompt (then it decides as the terminal stands).
const FIRST_PROMPT_WAIT: Duration = Duration::from_secs(10);
const SETTLE_WAIT: Duration = Duration::from_secs(1);
/// How long a shell must have printed nothing, and been typed nothing, to count as settled.
const QUIET: Duration = Duration::from_millis(200);
/// What the Backspace key sends (a Run deletes the spaces typed at a prompt with it).
const DELETE: u8 = 0x7f;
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

/// Whether someone standing as `standing` gets a terminal: an admin, when terminals are on.
pub fn offered(standing: &Standing) -> bool {
    shared().enabled && access::may(standing, Act::UseTerminal, None)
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

/// The line editor's settings for the terminals' shells (`INPUTRC`): the system's and the user's own, then a paste not
/// highlighted (readline shows pasted text in inverse video, its "active region", and it stays so on the screen once
/// the command ran).
const INPUTRC: &str = "# Polybius's terminals: the system's settings and your own, then a paste is not highlighted.
$include /etc/inputrc
$include ~/.inputrc
set enable-active-region off
";

/// Writes the terminals' line editor settings (`INPUTRC`) into `folder`, if they are not there yet. Answers where.
fn inputrc(folder: &FsPath) -> Option<PathBuf> {
    let path = folder.join("inputrc");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(INPUTRC)
        && let Err(e) = private_folder(folder).and_then(|()| write_private(&path, INPUTRC.as_bytes()))
    {
        tracing::warn!("Could not write the terminals' line editor settings ({}): {e}", path.display());
        return None;
    }
    Some(path)
}

/// A shell's environment: only what a terminal needs, never the server's own (which holds its secrets); its line
/// editor's settings from `inputrc`, if given.
fn environment(shell: &Shell, inputrc: Option<&FsPath>) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), shell.home.clone().into()),
        ("USER".into(), shell.user.clone().into()),
        ("LOGNAME".into(), shell.user.clone().into()),
        ("SHELL".into(), shell.program.clone().into()),
        ("PATH".into(), std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into())),
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
    ];
    if let Some(inputrc) = inputrc {
        env.push(("INPUTRC".into(), inputrc.into()));
    }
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

/// The signals a terminal sends what runs in it (Ctrl-C, Ctrl-\, Ctrl-Z, a hang-up, a stop for reading or writing from
/// the background), and the one that asks a program to end: a shell starts with none of them ignored (see `spawn`).
const TERMINAL_SIGNALS: [libc::c_int; 7] =
    [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU];

/// Starts `shell` in a new pseudo-terminal (`inputrc`: its line editor's settings, see `environment`): its own session,
/// the terminal its controlling one, and no signal of a terminal's ignored, whatever the server was started ignoring (a
/// script that starts it in the background leaves it Ctrl-C and Ctrl-\ ignored, `nohup` a hang-up: a shell gives the
/// programs it starts the signals as it got them, so they would ignore them too, and a Ctrl-C would end none). Answers
/// the terminal's side (non-blocking) and the shell. Both sides are closed on exec, so nothing else the server starts
/// inherits them.
fn spawn(shell: &Shell, inputrc: Option<&FsPath>, cols: u16, rows: u16) -> io::Result<(OwnedFd, tokio::process::Child)> {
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
        .envs(environment(shell, inputrc))
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: between fork and exec the child only makes system calls that are async-signal-safe: the terminal's
    // signals as the system has them, a session of its own, the terminal (its standard input by then) as that
    // session's controlling terminal, and a lower limit of locked memory.
    unsafe {
        command.pre_exec(|| {
            for signal in TERMINAL_SIGNALS {
                libc::signal(signal, libc::SIG_DFL);
            }
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            // (Locking little memory, as every process started for others: `transcribe::lock_little`.)
            crate::transcribe::lock_little();
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok((master, child))
}

/// The end of what a terminal printed, at most `SCROLLBACK` bytes, and the sizes it was printed at.
#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    /// Whether older bytes were dropped (the replay then starts at a new line, not in the middle of one).
    dropped: bool,
    /// How many bytes it was ever given.
    total: u64,
    /// The sizes the terminal took, each from where it took it (in `total`'s count): the one in effect where the bytes
    /// kept begin, and those after.
    sizes: Vec<(u64, u16, u16)>,
}

impl Scrollback {
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let bytes = &bytes[bytes.len().saturating_sub(SCROLLBACK)..];
        let over = (self.bytes.len() + bytes.len()).saturating_sub(SCROLLBACK);
        if over > 0 {
            self.bytes.drain(..over);
            self.dropped = true;
        }
        self.bytes.extend(bytes);
        // (Of the sizes before the bytes kept, only the last still counts.)
        let start = self.start();
        let before = self.sizes.iter().take_while(|(at, ..)| *at <= start).count();
        if before > 1 {
            self.sizes.drain(..before - 1);
        }
    }

    /// Where the bytes kept begin, in `total`'s count.
    fn start(&self) -> u64 {
        self.total - self.bytes.len() as u64
    }

    /// The terminal takes a size from here on (what it prints next is laid out at it).
    fn sized(&mut self, cols: u16, rows: u16) {
        if let Some(last) = self.sizes.last_mut().filter(|(at, ..)| *at == self.total) {
            *last = (self.total, cols, rows);
        } else {
            self.sizes.push((self.total, cols, rows));
        }
    }

    /// What a viewer is shown first: what was kept, from a line on, each part at the size it was printed at, a request
    /// to take that size before it (`CSI 8 ; rows ; cols t`, which the viewer's terminal honours while it replays, then
    /// fits itself to its own size, reflowing the lines). Replayed at another width, a line editor's moves (back to the
    /// start of a line wrapped at the width it was drawn at, up a line, erase to its end) land elsewhere, and leave
    /// pieces of earlier lines on the screen.
    fn contents(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let mut start = self.start();
        if self.dropped
            && let Some(newline) = bytes.iter().take(4096).position(|b| *b == b'\n')
        {
            bytes.drain(..=newline);
            start += newline as u64 + 1;
        }
        let mut shown = Vec::with_capacity(bytes.len() + 16 * self.sizes.len());
        let mut from = 0;
        let in_effect = self.sizes.iter().rposition(|(at, ..)| *at <= start);
        if let Some(first) = in_effect {
            let (_, cols, rows) = self.sizes[first];
            shown.extend(size_request(cols, rows));
        }
        for (at, cols, rows) in self.sizes.iter().skip(in_effect.map_or(0, |i| i + 1)) {
            let to = usize::try_from(at - start).unwrap_or(usize::MAX).min(bytes.len());
            shown.extend_from_slice(&bytes[from..to]);
            shown.extend(size_request(*cols, *rows));
            from = to;
        }
        shown.extend_from_slice(&bytes[from..]);
        shown
    }
}

/// The request to a terminal to take a size (xterm's window manipulation, `CSI 8 ; rows ; cols t`).
fn size_request(cols: u16, rows: u16) -> Vec<u8> {
    format!("\x1b[8;{rows};{cols}t").into_bytes()
}

/// Whether the shell asked for bracketed paste, followed in what it prints (a sequence may be split across reads).
#[derive(Default)]
struct PasteMode {
    on: bool,
    /// The last bytes read, which may begin a sequence the next read ends.
    tail: Vec<u8>,
}

impl PasteMode {
    /// Follows what the shell printed (`bytes`). When this turned bracketed paste on (a line editor starting to read a
    /// new line), where in `bytes` that request ends.
    fn feed(&mut self, bytes: &[u8]) -> Option<usize> {
        let was = self.on;
        let mut seen = std::mem::take(&mut self.tail);
        let held = seen.len();
        seen.extend_from_slice(bytes);
        let last = |sequence: &[u8]| seen.windows(sequence.len()).rposition(|w| w == sequence);
        let mut turned = None;
        match (last(PASTE_ON), last(PASTE_OFF)) {
            (Some(on), Some(off)) => {
                self.on = on > off;
                turned = (on > off).then_some(on);
            }
            (Some(on), None) => {
                self.on = true;
                turned = (!was).then_some(on);
            }
            (None, Some(_)) => self.on = false,
            (None, None) => {}
        }
        // (Shorter than a sequence, so a whole one is never counted twice.)
        self.tail = seen[seen.len().saturating_sub(PASTE_ON.len() - 1)..].to_vec();
        // (A whole sequence never lies in the tail alone.)
        turned.map(|at| (at + PASTE_ON.len()).saturating_sub(held))
    }
}

/// The shell's line, as a Run needs it: where it began in what the terminal printed, and what was typed in it since,
/// followed from what the shell prints and what is typed into the terminal.
struct Line {
    /// How many bytes the terminal printed in all (where things are in what it printed).
    printed: u64,
    /// When it last printed something, or was typed into.
    stirred: Option<Instant>,
    /// Whether the shell has asked for bracketed paste: then it reads a line exactly while it asks for it; else it is
    /// taken to read one while it is in front of the terminal, each Enter starting the next.
    paste_seen: bool,
    /// Where the line being read began (none while none is, or once a Run typed its own in, until the next).
    began: Option<u64>,
    /// Where someone first typed in it: before that, the prompt alone was printed.
    typed_at: Option<u64>,
    /// How many spaces were typed in it, while nothing else was.
    spaces: usize,
    /// Whether anything but spaces was typed in it.
    other: bool,
    /// Whether the terminal was ever used: typed into, run in, or its shell seen reading a line.
    used: bool,
}

impl Default for Line {
    fn default() -> Self {
        // (A shell without a line editor reads its first line from the start.)
        Self {
            printed: 0,
            stirred: None,
            paste_seen: false,
            began: Some(0),
            typed_at: None,
            spaces: 0,
            other: false,
            used: false,
        }
    }
}

impl Line {
    /// The shell starts reading a line, which begins at `at`.
    fn begin(&mut self, at: u64) {
        self.began = Some(at);
        self.typed_at = None;
        self.spaces = 0;
        self.other = false;
    }

    /// The line was taken (Enter, or a Run's command), or the shell stopped reading one: with bracketed paste, the
    /// next begins when the shell asks for it again; without, at once.
    fn end(&mut self) {
        self.began = None;
        self.typed_at = None;
        self.spaces = 0;
        self.other = false;
        if !self.paste_seen {
            self.begin(self.printed);
        }
    }

    /// Takes what the shell printed (`len` bytes), and whether it turned bracketed paste on (`turned`, where in those
    /// bytes) or off.
    fn printed(&mut self, len: usize, turned: Option<usize>, off: bool) {
        let before = self.printed;
        self.printed += len as u64;
        self.stirred = Some(Instant::now());
        if let Some(at) = turned {
            self.paste_seen = true;
            self.used = true;
            self.begin(before + at as u64);
        } else if off {
            self.end();
        }
    }

    /// Takes what was typed into the terminal.
    fn typed(&mut self, bytes: &[u8]) {
        self.stirred = Some(Instant::now());
        self.used = true;
        let mut rest = bytes;
        // An Enter takes the line; what follows it is typed in the next. (A plain shell takes Ctrl-C for a new line
        // too; a line editor asks for bracketed paste again, or the line shows what happened.)
        while let Some(at) = rest.iter().position(|b| *b == b'\r' || *b == b'\n' || (*b == 0x03 && !self.paste_seen)) {
            self.note(&rest[..at]);
            self.end();
            rest = &rest[at + 1..];
        }
        self.note(rest);
    }

    fn note(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.began.is_none() {
            return;
        }
        self.typed_at.get_or_insert(self.printed);
        if !self.other && bytes.iter().all(|b| *b == b' ') {
            self.spaces += bytes.len();
        } else {
            self.other = true;
        }
    }
}

/// Where a Run's command goes, as the terminal stands.
#[derive(Debug, PartialEq, Eq)]
enum Fits {
    /// At the shell's prompt, its line empty but for `spaces` spaces typed (deleted first).
    Here { spaces: usize },
    /// Not there: a program runs in front of the shell, or something is typed at its prompt and not run.
    Elsewhere,
}

/// Whether the line `bytes` show, from where it began, is as it was before anything was typed in it (`before`, from
/// the same start): as plain text, so spaces and erased characters do not count.
fn looks_untyped(bytes: &[u8], before: usize) -> bool {
    before <= bytes.len() && plain_lines(&bytes[..before]).0 == plain_lines(bytes).0
}

/// How many of a terminal's last lines the agent reads when it does not say, and at most.
pub const READ_DEFAULT: usize = 200;
pub const READ_MAX: usize = 2_000;
/// The most text a snapshot gives, in characters (its end).
const READ_TEXT_MAX: usize = 64 * 1024;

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

/// What a terminal printed, whether its shell asked for bracketed paste or ended, and where its line stands.
#[derive(Default)]
struct Screen {
    scrollback: Scrollback,
    paste: PasteMode,
    line: Line,
    ended: bool,
}

impl Screen {
    /// A new terminal's, at its first size.
    fn sized(cols: u16, rows: u16) -> Self {
        let mut screen = Screen::default();
        screen.scrollback.sized(cols, rows);
        screen
    }

    /// Takes what the shell printed: kept, and followed for bracketed paste and the shell's line.
    fn take(&mut self, bytes: &[u8]) {
        self.scrollback.push(bytes);
        let was = self.paste.on;
        let turned = self.paste.feed(bytes);
        let off = was && !self.paste.on;
        self.line.printed(bytes.len(), turned, off);
    }

    /// The bytes printed from `at` on, if they are all still kept.
    fn since(&self, at: u64) -> Option<Vec<u8>> {
        let kept = self.scrollback.bytes.len() as u64;
        let start = at.checked_sub(self.line.printed - kept)?;
        Some(self.scrollback.bytes.iter().skip(usize::try_from(start).ok()?).copied().collect())
    }

    /// Whether the shell reads a line (`in_front`: no program is in front of it), whether it is settled there, and
    /// where a Run's command goes.
    fn standing(&self, in_front: bool, started: Instant) -> (bool, Fits) {
        let line = &self.line;
        let reading = in_front
            && line.began.is_some()
            && if line.paste_seen { self.paste.on } else { line.printed > 0 && started.elapsed() >= READY_WAIT };
        let settled = reading && line.stirred.is_none_or(|t| t.elapsed() >= QUIET);
        let fits = if !reading {
            Fits::Elsewhere
        } else if !line.other {
            Fits::Here { spaces: line.spaces }
        } else {
            // Typed in, and maybe erased again: compared with the prompt alone.
            let erased = line.began.zip(line.typed_at).and_then(|(began, typed)| {
                let bytes = self.since(began)?;
                Some(looks_untyped(&bytes, usize::try_from(typed - began).ok()?))
            });
            if erased == Some(true) { Fits::Here { spaces: 0 } } else { Fits::Elsewhere }
        };
        (settled, fits)
    }

    /// Whether a command would run here now (`in_front`: no program is in front of the shell): the shell reads a line,
    /// and nothing but spaces is typed in it. (Settled or not: a Run waits for that itself.)
    fn ready(&self, in_front: bool, started: Instant) -> bool {
        !self.ended && matches!(self.standing(in_front, started).1, Fits::Here { .. })
    }
}

/// A shell's folder as the terminal list shows it: `~` for its home and what is in it, else the whole path.
fn shown_folder(folder: &FsPath, home: &FsPath) -> String {
    match folder.strip_prefix(home) {
        Ok(rest) if home != FsPath::new("/") && rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) if home != FsPath::new("/") => format!("~/{}", rest.display()),
        _ => folder.display().to_string(),
    }
}

/// One terminal: a shell in a pseudo-terminal, and what it printed.
struct Terminal {
    id: Id,
    /// When it opened: never the same moment for two (see `Terminals::next`), and the order terminals are listed in.
    opened: i64,
    number: usize,
    /// The shell's process, which leads its process group and its session.
    pid: i32,
    master: Arc<AsyncFd<OwnedFd>>,
    /// Keystrokes and commands, written in order by the terminal's writer.
    input: mpsc::Sender<Vec<u8>>,
    output: broadcast::Sender<Output>,
    screen: Mutex<Screen>,
    started: Instant,
    /// The shell's home (its links resolved), shown as `~` in its folder.
    home: PathBuf,
    /// When the admin last used it (opened it, typed or ran something in it, or opened its view): the terminal the
    /// agent reads when it names none.
    used: AtomicI64,
    /// Whether an admin closed it: once its shell ends, it is gone, not kept.
    closing: AtomicBool,
    /// How far it was written to disk: how many bytes it had printed, and when it was last used, then.
    saved: Mutex<Option<(u64, i64)>>,
    /// Its size now (columns, rows), as the shell knows it: the device in use's (see `view`).
    size: Mutex<(u16, u16)>,
}

impl Terminal {
    fn name(&self) -> String {
        format!("Terminal {}", self.number)
    }

    /// What the list says of it: its name, whether a command would run there now, and where its shell is.
    fn summary(&self) -> TerminalSession {
        TerminalSession {
            id: self.id,
            name: self.name(),
            ready: self.ready(),
            folder: self.folder(),
            ended: false,
            ended_at: None,
        }
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Whether a command would run there now: its shell at its prompt, nothing typed there but spaces, and no program
    /// running in front of it.
    fn ready(&self) -> bool {
        let in_front = self.shell_in_front();
        lock(&self.screen).ready(in_front, self.started)
    }

    /// The shell's current folder, from the system (Linux's `/proc`; none elsewhere, or once it ended).
    fn folder(&self) -> Option<String> {
        let folder = std::fs::read_link(format!("/proc/{}/cwd", self.pid)).ok()?;
        Some(shown_folder(&folder, &self.home))
    }

    fn touch(&self) {
        self.used.fetch_max(now(), Ordering::Relaxed);
    }

    fn ended(&self) -> bool {
        lock(&self.screen).ended
    }

    /// Takes what the shell printed: kept, followed for bracketed paste and the shell's line, and sent to the viewers.
    fn printed(&self, bytes: &[u8]) {
        let mut screen = lock(&self.screen);
        screen.take(bytes);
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

    /// Gives the terminal a size, if it is not its size already (a change tells the shell, which draws its line
    /// anew). Answers whether it changed.
    fn resize(&self, cols: u16, rows: u16) -> bool {
        let size = (cols.clamp(2, 1000), rows.clamp(1, 1000));
        let mut now = lock(&self.size);
        if *now == size {
            return false;
        }
        // (What it prints from now on is laid out at that size: a replay takes it there too.)
        lock(&self.screen).scrollback.sized(size.0, size.1);
        set_size(self.master.as_raw_fd(), size.0, size.1);
        *now = size;
        true
    }

    /// Types what a viewer typed (dropped if the terminal takes nothing in for a long while).
    fn type_in(&self, bytes: Vec<u8>) {
        self.touch();
        lock(&self.screen).line.typed(&bytes);
        let _ = self.input.try_send(bytes);
    }

    /// Whether the shell is in front of its terminal: no program it started runs there (unknown: taken as so).
    fn shell_in_front(&self) -> bool {
        // SAFETY: this only reads the descriptor.
        let front = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        front <= 0 || front == self.pid
    }

    /// Runs a command, typed in whole, once the shell is ready, at its prompt: true. False, typing nothing, if a
    /// program runs in front of the shell, or something is typed at its prompt and not run (it is then run elsewhere).
    async fn run(&self, command: &str) -> ApiResult<bool> {
        let fresh = !lock(&self.screen).line.used;
        let deadline = Instant::now() + if fresh { FIRST_PROMPT_WAIT } else { SETTLE_WAIT };
        let fits = loop {
            if self.ended() {
                return Err(ended());
            }
            let in_front = self.shell_in_front();
            let (settled, fits) = lock(&self.screen).standing(in_front, self.started);
            if settled {
                break fits;
            }
            if Instant::now() >= deadline {
                // A terminal nobody has used yet, whose shell never said it was ready: typed in anyway.
                break if fresh { Fits::Here { spaces: 0 } } else { fits };
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let Fits::Here { spaces } = fits else { return Ok(false) };
        let mut bytes = vec![DELETE; spaces];
        {
            let mut screen = lock(&self.screen);
            bytes.extend(typed(command, screen.paste.on));
            screen.line.stirred = Some(Instant::now());
            screen.line.used = true;
            screen.line.end();
        }
        self.touch();
        self.input.send(bytes).await.map_err(|_| ended())?;
        Ok(true)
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

/// A terminal whose shell ended (it exited, or the server stopped), kept as it last was, read only, until an admin
/// deletes it.
struct Ended {
    id: Id,
    /// When it opened (see `Terminal::opened`).
    opened: i64,
    number: usize,
    /// What it printed last, from a line on (as a viewer is shown it).
    bytes: Vec<u8>,
    ended_at: i64,
    /// When the admin last used it, while it was open (viewing it since does not count).
    used: i64,
    /// Whether it is written to disk.
    saved: AtomicBool,
}

impl Ended {
    /// `terminal` as it is now, ended at `at`.
    fn of(terminal: &Terminal, at: i64) -> Self {
        Self {
            id: terminal.id,
            opened: terminal.opened,
            number: terminal.number,
            bytes: lock(&terminal.screen).scrollback.contents(),
            ended_at: at,
            used: terminal.used.load(Ordering::Relaxed),
            saved: AtomicBool::new(false),
        }
    }

    fn name(&self) -> String {
        format!("Terminal {}", self.number)
    }

    /// What the list says of it: its name, ended (never ready), and when.
    fn summary(&self) -> TerminalSession {
        TerminalSession {
            id: self.id,
            name: self.name(),
            ready: false,
            folder: None,
            ended: true,
            ended_at: Some(self.ended_at),
        }
    }

    /// What is written of it on disk, beside its scrollback.
    fn on_disk(&self) -> Saved {
        Saved {
            id: self.id,
            opened: self.opened,
            number: self.number,
            ended_at: Some(self.ended_at),
            saved_at: now(),
            used: self.used,
        }
    }
}

/// A terminal kept: open, or ended.
enum Kept {
    Open(Arc<Terminal>),
    Ended(Arc<Ended>),
}

/// What is known of a terminal kept on disk (`<id>.json`, beside its scrollback in `<id>.bytes`). One kept before
/// terminals had identifiers is named by its number, the moment it opened (see `read_terminals`).
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Saved {
    #[serde(deserialize_with = "polybius_protocol::id::terminal_as_kept")]
    id: Id,
    /// When it opened (see `Terminal::opened`): its number, for one kept before identifiers.
    #[serde(default)]
    opened: i64,
    number: usize,
    /// When it ended, if it had when it was written (else it was open, and ended with the server that wrote it, at
    /// the latest when it wrote it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at: Option<i64>,
    saved_at: i64,
    used: i64,
}

/// The files a terminal is kept in, in `folder`: what is known of it, and its scrollback.
fn files(folder: &FsPath, id: Id) -> (PathBuf, PathBuf) {
    (folder.join(format!("{id}.json")), folder.join(format!("{id}.bytes")))
}

/// Makes the folder terminals are kept in, if need be, the server user's alone.
fn private_folder(folder: &FsPath) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(folder)?;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
}

/// Writes `bytes` to `path` whole, readable by the server's user alone: into a file beside it, then renamed over it.
fn write_private(path: &FsPath, bytes: &[u8]) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let _ = std::fs::remove_file(&part);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
    file.write_all(bytes)?;
    file.sync_data()?;
    std::fs::rename(&part, path)
}

/// Writes a terminal into `folder`: its scrollback first, then what is known of it, so a terminal found there is whole.
fn write_terminal(folder: &FsPath, saved: &Saved, bytes: &[u8]) -> io::Result<()> {
    private_folder(folder)?;
    let (about, scrollback) = files(folder, saved.id);
    write_private(&scrollback, bytes)?;
    write_private(&about, &serde_json::to_vec(saved).map_err(io::Error::other)?)
}

/// The terminals kept in `folder`, in the order they opened, each with its scrollback. What is there and is no whole
/// terminal's (a file half-written, a scrollback alone, what cannot be read) is removed. One kept before terminals
/// had identifiers (`<number>.json`, its number the moment it opened) is named by the identifier its number gives it,
/// its files renamed.
fn read_terminals(folder: &FsPath) -> Vec<(Saved, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut found = Vec::new();
    let mut scrollbacks = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") {
            let _ = std::fs::remove_file(&path);
        } else if let Some(named) = name.strip_suffix(".bytes").and_then(Named::parse) {
            scrollbacks.push((named.id(Kind::Terminal), path));
        } else if let Some(named) = name.strip_suffix(".json").and_then(Named::parse) {
            let id = named.id(Kind::Terminal);
            let scrollback = folder.join(name.replace(".json", ".bytes"));
            let saved = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()).filter(|s| s.id == id);
            match (saved, std::fs::read(&scrollback)) {
                (Some(mut saved), Ok(bytes)) => {
                    if let Named::Number(opened) = named {
                        saved.opened = opened;
                        let renamed = write_terminal(folder, &saved, &bytes);
                        if let Err(e) = renamed {
                            tracing::error!("Could not name a kept terminal ({}) by its identifier: {e}", path.display());
                            continue;
                        }
                        let _ = std::fs::remove_file(&path);
                        let _ = std::fs::remove_file(&scrollback);
                    }
                    found.push((saved, bytes));
                }
                _ => {
                    tracing::warn!("A kept terminal could not be read ({}): removed.", path.display());
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&scrollback);
                }
            }
        }
    }
    for (id, path) in scrollbacks {
        if !found.iter().any(|(saved, _)| saved.id == id) {
            let _ = std::fs::remove_file(path);
        }
    }
    found.sort_by_key(|(saved, _)| saved.opened);
    found
}

/// Drops the oldest ended terminals beyond `MAX_ENDED` (by when they ended): answers their ids.
fn trim(ended: &mut HashMap<Id, Arc<Ended>>) -> Vec<Id> {
    let mut dropped = Vec::new();
    while ended.len() > MAX_ENDED {
        let Some(oldest) = ended.values().min_by_key(|e| (e.ended_at, e.opened)).map(|e| e.id) else { break };
        ended.remove(&oldest);
        dropped.push(oldest);
    }
    dropped
}

/// The smallest terminal number neither an open terminal nor an ended one has (so no two kept share a name).
fn free_number(open: &HashMap<Id, Arc<Terminal>>, ended: &HashMap<Id, Arc<Ended>>) -> usize {
    let taken = |n: usize| open.values().any(|t| t.number == n) || ended.values().any(|e| e.number == n);
    (1..).find(|n| !taken(*n)).unwrap_or(1)
}

/// The terminals: those open, and those ended and kept.
pub struct Terminals {
    enabled: bool,
    shell: Shell,
    open: Mutex<HashMap<Id, Arc<Terminal>>>,
    /// The terminals whose shell ended, kept until an admin deletes them. (When both are locked, `open` is first.)
    ended: Mutex<HashMap<Id, Arc<Ended>>>,
    /// Where they are kept on disk, once the server says (none: nothing is written).
    folder: OnceLock<PathBuf>,
    /// Held while a terminal's files are written or removed, one at a time (before either list is locked).
    disk: Mutex<()>,
    /// The moment the next terminal opens at (see `Terminal::opened`).
    next: AtomicI64,
    /// Says that one opened, or closed or ended (`forward` tells the admin).
    changes: broadcast::Sender<()>,
}

impl Terminals {
    fn new(enabled: bool, shell: Shell) -> Self {
        // (Moments count from the time, so a terminal never opens before one kept from before a restart.)
        Self {
            enabled,
            shell,
            open: Mutex::default(),
            ended: Mutex::default(),
            folder: OnceLock::new(),
            disk: Mutex::default(),
            next: AtomicI64::new(now()),
            changes: broadcast::channel(16).0,
        }
    }

    /// Says that the terminals changed (no one listening is not an error).
    fn changed(&self) {
        let _ = self.changes.send(());
    }

    /// The terminal `id`: open (unless an admin is closing it), or ended and kept.
    fn find(&self, id: Id) -> Option<Kept> {
        let open = lock(&self.open);
        if let Some(terminal) = open.get(&id).filter(|t| !t.closing()) {
            return Some(Kept::Open(Arc::clone(terminal)));
        }
        lock(&self.ended).get(&id).map(|e| Kept::Ended(Arc::clone(e)))
    }

    /// The open terminal `id`.
    fn get(&self, id: Id) -> ApiResult<Arc<Terminal>> {
        match self.find(id) {
            Some(Kept::Open(terminal)) => Ok(terminal),
            Some(Kept::Ended(_)) => Err(ended()),
            None => Err(ApiError::NotFound("This terminal is not open.".into())),
        }
    }

    /// Every terminal kept, open or ended, in the order they opened.
    fn list(&self) -> Vec<TerminalSession> {
        let open = lock(&self.open);
        let ended = lock(&self.ended);
        let mut all: Vec<(i64, TerminalSession)> = open
            .values()
            .filter(|t| !t.closing())
            .map(|t| (t.opened, t.summary()))
            .chain(ended.values().filter(|e| !open.contains_key(&e.id)).map(|e| (e.opened, e.summary())))
            .collect();
        all.sort_by_key(|(opened, _)| *opened);
        all.into_iter().map(|(_, session)| session).collect()
    }

    /// Opens a terminal, for `by` (named in the log).
    fn open(self: &Arc<Self>, by: &str) -> ApiResult<Arc<Terminal>> {
        let mut open = lock(&self.open);
        if open.len() >= MAX_TERMINALS {
            return Err(ApiError::Conflict(
                words("At most {max} terminals are open at once: close one first.").with("max", MAX_TERMINALS),
            ));
        }
        let number = free_number(&open, &lock(&self.ended));
        let inputrc = self.folder.get().and_then(|folder| inputrc(folder));
        let (master, child) = spawn(&self.shell, inputrc.as_deref(), COLS, ROWS).map_err(|e| {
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
            id: crate::ids::new(),
            opened: self.next.fetch_add(1, Ordering::Relaxed),
            number,
            pid,
            master: Arc::clone(&master),
            input,
            output: broadcast::channel(1024).0,
            screen: Mutex::new(Screen::sized(COLS, ROWS)),
            started: Instant::now(),
            home: std::fs::canonicalize(&self.shell.home).unwrap_or_else(|_| self.shell.home.clone()),
            used: AtomicI64::new(now()),
            closing: AtomicBool::new(false),
            saved: Mutex::new(None),
            size: Mutex::new((COLS, ROWS)),
        });
        open.insert(terminal.id, Arc::clone(&terminal));
        drop(open);
        self.changed();
        tracing::info!("{} opened (terminal {}, for @{by}).", terminal.name(), terminal.id);
        tokio::spawn(write_input(master, typed));
        tokio::spawn(supervise(Arc::clone(self), Arc::clone(&terminal), child));
        Ok(terminal)
    }

    /// Its shell ended: the terminal is kept as it last was, ended, and written to disk, unless an admin closed it
    /// (then it is gone, files and all); the oldest ended beyond `MAX_ENDED` go. Answers whether it is kept.
    fn retire(&self, terminal: &Terminal) -> bool {
        let (kept, dropped) = {
            let mut open = lock(&self.open);
            let mut ended = lock(&self.ended);
            open.remove(&terminal.id);
            // (Whether an admin closed it is read with the list held, as closing sets it: one or the other is first.)
            let kept = (!terminal.closing()).then(|| Arc::new(Ended::of(terminal, now())));
            if let Some(kept) = &kept {
                ended.insert(kept.id, Arc::clone(kept));
            }
            (kept, trim(&mut ended))
        };
        match &kept {
            Some(kept) => self.write_ended(kept),
            None => self.unsave(terminal.id),
        }
        for id in dropped {
            self.unsave(id);
        }
        kept.is_some()
    }

    /// Closes the terminal `id` for good: an open one is hung up, and gone once its shell ends; an ended one is gone
    /// now, files and all. Answers its name, and whether it was open; none if there is no such terminal.
    fn close(&self, id: Id) -> Option<(String, bool)> {
        let open = lock(&self.open);
        if let Some(terminal) = open.get(&id).filter(|t| !t.closing()).map(Arc::clone) {
            terminal.closing.store(true, Ordering::Relaxed);
            drop(open);
            terminal.hang_up();
            self.changed();
            return Some((terminal.name(), true));
        }
        let gone = lock(&self.ended).remove(&id);
        drop(open);
        let gone = gone?;
        self.unsave(id);
        self.changed();
        Some((gone.name(), false))
    }

    /// Keeps the terminals on disk in `folder` from now on, and takes those found there as ended: their shells ended
    /// with the server that wrote them (an open one then, when it last wrote it at the latest).
    pub fn keep_in(&self, folder: PathBuf) {
        if self.folder.set(folder.clone()).is_err() {
            return;
        }
        if let Err(e) = private_folder(&folder) {
            tracing::error!("Could not make the terminals' folder {}: {e}", folder.display());
        }
        let found = {
            let _disk = lock(&self.disk);
            read_terminals(&folder)
        };
        let dropped = {
            let open = lock(&self.open);
            let mut ended = lock(&self.ended);
            for (saved, mut bytes) in found {
                if open.contains_key(&saved.id) || ended.contains_key(&saved.id) {
                    continue;
                }
                let taken = |n: usize| open.values().any(|t| t.number == n) || ended.values().any(|e| e.number == n);
                let number = if saved.number > 0 && !taken(saved.number) { saved.number } else { free_number(&open, &ended) };
                bytes.drain(..bytes.len().saturating_sub(SCROLLBACK));
                self.next.fetch_max(saved.opened + 1, Ordering::Relaxed);
                let terminal = Ended {
                    id: saved.id,
                    opened: saved.opened,
                    number,
                    bytes,
                    ended_at: saved.ended_at.unwrap_or(saved.saved_at),
                    used: saved.used,
                    // (Renumbered: written again with its new name.)
                    saved: AtomicBool::new(number == saved.number),
                };
                ended.insert(saved.id, Arc::new(terminal));
            }
            trim(&mut ended)
        };
        for id in dropped {
            self.unsave(id);
        }
        let kept = lock(&self.ended).len();
        if kept > 0 {
            tracing::info!("{kept} ended terminals kept from before, read only until an admin deletes them.");
        }
        self.save();
    }

    /// Writes to disk each terminal not written as it is now: those open that printed or were used since they last
    /// were, and those ended not yet written.
    pub fn save(&self) {
        if self.folder.get().is_none() {
            return;
        }
        let open: Vec<Arc<Terminal>> = lock(&self.open).values().filter(|t| !t.closing()).cloned().collect();
        for terminal in open {
            let used = terminal.used.load(Ordering::Relaxed);
            let (now_at, bytes) = {
                let screen = lock(&terminal.screen);
                let at = (screen.line.printed, used);
                if *lock(&terminal.saved) == Some(at) {
                    continue;
                }
                (at, screen.scrollback.contents())
            };
            let saved = Saved {
                id: terminal.id,
                opened: terminal.opened,
                number: terminal.number,
                ended_at: None,
                saved_at: now(),
                used,
            };
            if self.write(&saved, &bytes) {
                *lock(&terminal.saved) = Some(now_at);
            }
        }
        let ended: Vec<Arc<Ended>> = lock(&self.ended).values().filter(|e| !e.saved.load(Ordering::Relaxed)).cloned().collect();
        for terminal in ended {
            self.write_ended(&terminal);
        }
    }

    fn write_ended(&self, terminal: &Ended) {
        if self.write(&terminal.on_disk(), &terminal.bytes) {
            terminal.saved.store(true, Ordering::Relaxed);
        }
    }

    /// Writes a terminal to disk, unless it is no longer kept (closed or deleted meanwhile: never written back).
    /// Answers whether it was written.
    fn write(&self, saved: &Saved, bytes: &[u8]) -> bool {
        let Some(folder) = self.folder.get() else { return false };
        let _disk = lock(&self.disk);
        if self.find(saved.id).is_none() {
            return false;
        }
        match write_terminal(folder, saved, bytes) {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("Could not keep Terminal {} on disk (terminal {}): {e}", saved.number, saved.id);
                false
            }
        }
    }

    /// Removes a terminal's files, if it has any.
    fn unsave(&self, id: Id) {
        let Some(folder) = self.folder.get() else { return };
        let _disk = lock(&self.disk);
        let (about, scrollback) = files(folder, id);
        // (What is known of it first: a scrollback alone is no terminal.)
        for path in [about, scrollback] {
            if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != io::ErrorKind::NotFound
            {
                tracing::error!("Could not remove {}: {e}", path.display());
            }
        }
    }
}

/// Writes the server's terminals to disk as it stops, so that the next start keeps them, ended (see `Terminals::save`).
pub fn save() {
    let terminals = shared();
    if terminals.enabled {
        terminals.save();
    }
}

/// Why the agent's terminal cannot be found.
#[derive(Debug, PartialEq, Eq)]
pub enum Unpicked {
    /// No terminal is kept: none is open, none ended and kept.
    NoneKept,
    /// None is called that: the names of those kept (an ended one's says so).
    NoSuch(Vec<String>),
}

/// The terminal the agent reads: its id, its name, and when it ended, if it did.
#[derive(Debug, PartialEq, Eq)]
pub struct Picked {
    pub id: Id,
    pub name: String,
    pub ended_at: Option<i64>,
}

/// A terminal as the agent picks it.
struct Row {
    id: Id,
    opened: i64,
    number: usize,
    used: i64,
    ended_at: Option<i64>,
}

impl Row {
    fn name(&self) -> String {
        format!("Terminal {}", self.number)
    }

    /// Its name, saying whether it ended.
    fn shown(&self) -> String {
        if self.ended_at.is_some() { format!("{} (ended)", self.name()) } else { self.name() }
    }
}

/// A read-only snapshot of a terminal's last lines, for the agent: the terminal's name, its text (see `plain_lines`),
/// how many lines it holds, whether older text was left out to keep it within `READ_TEXT_MAX`, whether a full-screen
/// program (an editor, a pager, `top`) is open in it now, or was when it ended (its screen is not in the text), when it
/// was taken, and when the terminal ended, if it did.
#[derive(Debug)]
pub struct Snapshot {
    pub name: String,
    pub text: String,
    pub lines: usize,
    pub cut: bool,
    pub full_screen: bool,
    pub at: i64,
    pub ended_at: Option<i64>,
}

impl Terminals {
    /// Whether terminals are switched on.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Every terminal kept, open or ended, in the order they opened, as the agent picks them.
    fn rows(&self) -> Vec<Row> {
        let open = lock(&self.open);
        let ended = lock(&self.ended);
        let mut rows: Vec<Row> = open
            .values()
            .filter(|t| !t.closing())
            .map(|t| Row { id: t.id, opened: t.opened, number: t.number, used: t.used.load(Ordering::Relaxed), ended_at: None })
            .chain(ended.values().filter(|e| !open.contains_key(&e.id)).map(|e| Row {
                id: e.id,
                opened: e.opened,
                number: e.number,
                used: e.used,
                ended_at: Some(e.ended_at),
            }))
            .collect();
        rows.sort_by_key(|r| r.opened);
        rows
    }

    /// The terminal the agent names (`named`), open or ended: by its id, its name (`Terminal 2`, in any case, maybe
    /// followed by `(ended)` as the agent was told it) or its number (`2`); naming none, the one the admin used last.
    pub fn pick(&self, named: Option<&str>) -> Result<Picked, Unpicked> {
        let rows = self.rows();
        if rows.is_empty() {
            return Err(Unpicked::NoneKept);
        }
        let named = named.map(str::trim).filter(|n| !n.is_empty());
        let found = match named {
            None => rows.iter().max_by_key(|r| (r.used, r.opened)),
            Some(named) => {
                let named = named.strip_suffix("(ended)").map_or(named, str::trim_end);
                let number = named.parse::<i64>().ok();
                // (By its identifier, or by the number that named it before identifiers.)
                let id = Named::parse(named).map(|named| named.id(Kind::Terminal));
                rows.iter()
                    .find(|r| Some(r.id) == id)
                    .or_else(|| rows.iter().find(|r| r.name().eq_ignore_ascii_case(named)))
                    .or_else(|| rows.iter().find(|r| number.is_some_and(|n| usize::try_from(n).ok() == Some(r.number))))
            }
        };
        found
            .map(|r| Picked { id: r.id, name: r.name(), ended_at: r.ended_at })
            .ok_or_else(|| Unpicked::NoSuch(rows.iter().map(Row::shown).collect()))
    }

    /// The last `lines` lines of the terminal `id` as they are now (an ended one's, as it ended), as plain text: none
    /// if it is no longer kept.
    pub fn snapshot(&self, id: Id, lines: usize) -> Option<Snapshot> {
        let (name, bytes, ended_at) = match self.find(id)? {
            Kept::Open(terminal) => {
                let bytes = lock(&terminal.screen).scrollback.contents();
                (terminal.name(), bytes, terminal.ended().then(now))
            }
            Kept::Ended(terminal) => (terminal.name(), terminal.bytes.clone(), Some(terminal.ended_at)),
        };
        let (mut all, full_screen) = plain_lines(&bytes);
        all.drain(..all.len().saturating_sub(lines.clamp(1, READ_MAX)));
        // Within its size: the end, from a line on (or the end of one line, if one alone is longer).
        let mut cut = false;
        let mut size: usize = all.iter().map(|l| l.chars().count() + 1).sum();
        while size > READ_TEXT_MAX && all.len() > 1 {
            size -= all.remove(0).chars().count() + 1;
            cut = true;
        }
        if let Some(line) = all.first_mut().filter(|l| l.chars().count() > READ_TEXT_MAX) {
            *line = line.chars().skip(line.chars().count() - READ_TEXT_MAX).collect();
            cut = true;
        }
        Some(Snapshot { name, lines: all.len(), text: all.join("\n"), cut, full_screen, at: now(), ended_at })
    }
}

/// A page of text as a terminal draws it, character by character: its lines, and where the cursor is.
#[derive(Default)]
struct Page {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    saved: (usize, usize),
}

impl Page {
    fn line(&mut self) -> &mut Vec<char> {
        if self.lines.len() <= self.row {
            self.lines.resize_with(self.row + 1, Vec::new);
        }
        &mut self.lines[self.row]
    }

    /// Writes a character where the cursor is, over what was there.
    fn put(&mut self, c: char) {
        let col = self.col;
        let line = self.line();
        if line.len() < col {
            line.resize(col, ' ');
        }
        if col < line.len() {
            line[col] = c;
        } else {
            line.push(c);
        }
        self.col += 1;
    }

    fn down(&mut self, n: usize) {
        self.row += n;
        self.line();
    }

    /// The cursor on a line of its own, after everything written (where a program drawing anywhere on the screen
    /// starts, so it writes over nothing).
    fn fresh_line(&mut self) {
        while self.lines.last().is_some_and(Vec::is_empty) {
            self.lines.pop();
        }
        self.row = self.lines.len();
        self.col = 0;
    }

    /// Erases in the cursor's line (`how`: 0 to its end, 1 from its start, 2 all of it).
    fn erase_line(&mut self, how: usize) {
        let col = self.col;
        let line = self.line();
        match how {
            0 => line.truncate(col),
            1 => line.iter_mut().take(col + 1).for_each(|c| *c = ' '),
            _ => line.clear(),
        }
    }

    /// Erases on the screen (`how`: 0 from the cursor to the end; 2 all of it, which goes on below, as a terminal's
    /// history keeps it; 3 the history too).
    fn erase(&mut self, how: usize) {
        match how {
            0 => {
                self.erase_line(0);
                self.lines.truncate(self.row + 1);
            }
            2 => self.fresh_line(),
            3 => *self = Page::default(),
            _ => {}
        }
    }
}

/// What a terminal shows of what it printed (`bytes`), line by line, as plain text: escape sequences (colours, titles,
/// cursor moves) and control characters taken out, and what they did done (a carriage return or a backspace writes
/// over, an erased line is gone, a cleared history is gone, a full-screen program's screen is left out, as a
/// terminal's history leaves it out), each line whole as it was printed (never cut at the terminal's width), with no
/// spaces at the ends of lines nor empty lines at the end. And whether a full-screen program is open in it now.
pub fn plain_lines(bytes: &[u8]) -> (Vec<String>, bool) {
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars().peekable();
    let mut main = Page::default();
    // A full-screen program's own screen, while it is open.
    let mut other: Option<Page> = None;
    while let Some(c) = chars.next() {
        let page = other.as_mut().unwrap_or(&mut main);
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    // A control sequence: its parameters, then its last character.
                    let mut params = String::new();
                    let mut last = None;
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            last = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    let private = params.starts_with('?');
                    let numbers: Vec<usize> =
                        params.trim_start_matches(['?', '>', '=', '<']).split(';').map(|n| n.parse().unwrap_or(0)).collect();
                    let n = numbers.first().copied().unwrap_or(0);
                    let count = n.max(1);
                    match last {
                        Some('h' | 'l') if private && numbers.iter().any(|n| [47, 1047, 1049].contains(n)) => {
                            other = (last == Some('h')).then(Page::default);
                        }
                        Some('K') => page.erase_line(n),
                        Some('J') => page.erase(n),
                        Some('A') => page.row = page.row.saturating_sub(count),
                        Some('B' | 'e') => page.down(count),
                        Some('C' | 'a') => page.col += count,
                        Some('D') => page.col = page.col.saturating_sub(count),
                        Some('E') => {
                            page.down(count);
                            page.col = 0;
                        }
                        Some('F') => {
                            page.row = page.row.saturating_sub(count);
                            page.col = 0;
                        }
                        Some('G' | '`') => page.col = count - 1,
                        Some('H' | 'f') => {
                            page.fresh_line();
                            page.col = numbers.get(1).copied().unwrap_or(1).max(1) - 1;
                        }
                        Some('P') => {
                            let col = page.col;
                            let line = page.line();
                            if col < line.len() {
                                line.drain(col..(col + count).min(line.len()));
                            }
                        }
                        Some('@') => {
                            let col = page.col;
                            let line = page.line();
                            if col < line.len() {
                                line.splice(col..col, std::iter::repeat_n(' ', count));
                            }
                        }
                        Some('X') => {
                            let col = page.col;
                            let line = page.line();
                            let end = (col + count).min(line.len());
                            line.iter_mut().take(end).skip(col).for_each(|c| *c = ' ');
                        }
                        Some('s') if params.is_empty() => page.saved = (page.row, page.col),
                        Some('u') if params.is_empty() => (page.row, page.col) = page.saved,
                        _ => {}
                    }
                }
                // A string (a title, a link, a device's): up to its end, a bell or `ESC \`.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            let _ = chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some('7') => page.saved = (page.row, page.col),
                Some('8') => (page.row, page.col) = page.saved,
                Some('M') => page.row = page.row.saturating_sub(1),
                Some('D') => page.down(1),
                Some('E') => {
                    page.down(1);
                    page.col = 0;
                }
                Some('c') => *page = Page::default(),
                // A character set chosen: one more character.
                Some('(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' | '%') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' | '\x0b' | '\x0c' => {
                page.down(1);
                page.col = 0;
            }
            '\r' => page.col = 0,
            '\x08' => page.col = page.col.saturating_sub(1),
            '\t' => page.col = (page.col / 8 + 1) * 8,
            c if c.is_control() => {}
            c => page.put(c),
        }
    }
    let mut lines: Vec<String> =
        main.lines.into_iter().map(|l| l.into_iter().collect::<String>().trim_end().to_owned()).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    (lines, other.is_some())
}

#[cfg(test)]
impl Terminals {
    /// Terminals of `/bin/sh` in the temporary folder, on or off, for tests elsewhere.
    pub(crate) fn for_tests(enabled: bool) -> Arc<Self> {
        let shell = Shell { program: "/bin/sh".into(), args: Vec::new(), home: std::env::temp_dir(), user: "polybius".into() };
        Arc::new(Self::new(enabled, shell))
    }

    /// Opens a terminal and runs `command` in it, until it printed `wanted`: its id.
    pub(crate) async fn open_running(self: &Arc<Self>, command: &str, wanted: &str) -> Id {
        let terminal = self.open("ada").unwrap();
        assert!(terminal.run(command).await.unwrap());
        let deadline = Instant::now() + Duration::from_secs(15);
        while !String::from_utf8_lossy(&lock(&terminal.screen).scrollback.contents()).contains(wanted) {
            assert!(Instant::now() < deadline, "timed out waiting for {wanted}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        terminal.id
    }

    /// Closes a terminal for good (as an admin does), and waits until it is gone.
    pub(crate) async fn close_for_tests(&self, id: Id) {
        self.close(id);
        while self.find(id).is_some() || lock(&self.open).contains_key(&id) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the terminal `id` ended and is kept.
    pub(crate) async fn ended_for_tests(&self, id: Id) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !matches!(self.find(id), Some(Kept::Ended(_))) {
            assert!(Instant::now() < deadline, "timed out waiting for terminal {id} to end");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Waits for a terminal's shell to exit, then ends the terminal: kept, read only, unless an admin closed it.
async fn supervise(terminals: Arc<Terminals>, terminal: Arc<Terminal>, mut child: tokio::process::Child) {
    let mut reader = tokio::spawn(read_output(Arc::clone(&terminal)));
    let status = child.wait().await;
    // What the shell printed last is still on its way (unless something it left running holds the terminal open).
    if tokio::time::timeout(Duration::from_millis(500), &mut reader).await.is_err() {
        reader.abort();
    }
    terminal.end();
    let retiring = (Arc::clone(&terminals), Arc::clone(&terminal));
    let kept = tokio::task::spawn_blocking(move || retiring.0.retire(&retiring.1)).await.unwrap_or(false);
    terminals.changed();
    let kept = if kept { ", kept until an admin deletes it" } else { "" };
    match status {
        Ok(status) => tracing::info!("{} ended (terminal {}, {status}){kept}.", terminal.name(), terminal.id),
        Err(e) => tracing::warn!("{} ended (terminal {}): {e}{kept}.", terminal.name(), terminal.id),
    }
}

/// Keeps the terminals on disk (those from before the start come back ended), writes those open that printed every
/// minute, and tells the admin, live, each time the terminals change, so all their devices show the same ones (when
/// they are on).
pub fn start(state: &AppState) {
    let terminals = shared();
    if terminals.enabled {
        terminals.keep_in(state.layout.terminals());
        let saving = Arc::clone(&terminals);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(SAVE_EVERY);
            every.tick().await;
            loop {
                every.tick().await;
                let terminals = Arc::clone(&saving);
                let _ = tokio::task::spawn_blocking(move || terminals.save()).await;
            }
        });
    }
    forward(terminals, state.clone());
}

/// Tells the admins each change of `terminals`, as `Event::TerminalsChanged` (several close together, once).
fn forward(terminals: Arc<Terminals>, state: AppState) {
    if !terminals.enabled {
        return;
    }
    let mut changes = terminals.changes.subscribe();
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
            while changes.try_recv().is_ok() {}
            // (The admins of every workspace: the terminals are the server's.)
            for workspace in state.install().all() {
                if let Ok(admins) = crate::access::admins(&workspace.db).await {
                    workspace.live.send(Some(admins.iter().map(|a| a.id).collect()), Event::TerminalsChanged);
                }
            }
        }
    });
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

fn admin_only(access: &Access) -> ApiResult<()> {
    access.require(Act::UseTerminal)
}

/// `GET /api/terminal/sessions`: the terminals, open or ended.
async fn list(Extension(terminals): Extension<Arc<Terminals>>, access: Access) -> ApiResult<Json<Vec<TerminalSession>>> {
    admin_only(&access)?;
    Ok(Json(terminals.list()))
}

/// `POST /api/terminal/sessions`: opens a terminal.
async fn create(
    Extension(terminals): Extension<Arc<Terminals>>,
    access: Access,
) -> ApiResult<(StatusCode, Json<TerminalSession>)> {
    admin_only(&access)?;
    let me = &access.me;
    let terminal = terminals.open(&me.username)?;
    Ok((StatusCode::CREATED, Json(terminal.summary())))
}

/// `DELETE /api/terminal/sessions/{id}`: closes a terminal, or deletes an ended one: gone for the admins and the agent.
async fn close(Extension(terminals): Extension<Arc<Terminals>>, access: Access, Path(id): Path<Id>) -> ApiResult<StatusCode> {
    admin_only(&access)?;
    let me = &access.me;
    match terminals.close(id) {
        Some((name, true)) => tracing::info!("{name} closed by @{} (terminal {id}).", me.username),
        Some((name, false)) => tracing::info!("{name}, ended, deleted by @{} (terminal {id}).", me.username),
        None => return Err(ApiError::NotFound("This terminal is no longer there.".into())),
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/terminal/sessions/{id}/run`: runs a command in a terminal.
async fn run(
    Extension(terminals): Extension<Arc<Terminals>>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<RunCommand>,
) -> ApiResult<Json<TerminalSession>> {
    admin_only(&access)?;
    let me = &access.me;
    let terminal = terminals.get(id)?;
    if form.command.len() > MAX_COMMAND {
        return Err(ApiError::BadRequest("This command is too long to run.".into()));
    }
    if form.command.trim().is_empty() {
        return Err(ApiError::BadRequest("There is nothing to run.".into()));
    }
    let terminal = if terminal.run(&form.command).await? {
        terminal
    } else {
        // Something typed at its prompt and not run, or a program running in it: never typed over nor into. A new one.
        tracing::info!("{} was in use (terminal {id}): the command goes to a new one.", terminal.name());
        let other = terminals.open(&me.username)?;
        other.run(&form.command).await?;
        other
    };
    // (Never what it said: it may hold a secret.)
    tracing::info!("@{} ran a command in {} (terminal {}).", me.username, terminal.name(), terminal.id);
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
    access: Access,
    Path(id): Path<Id>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Err(refused) = admin_only(&access) {
        return refused.into_response();
    }
    if !from_polybius(&headers, &state.public_origin) {
        return ApiError::Forbidden("This request did not come from Polybius itself.".into()).into_response();
    }
    let kept = match terminals.find(id) {
        Some(kept) => kept,
        None => return ApiError::NotFound("This terminal is no longer there.".into()).into_response(),
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(refused) => return refused.into_response(),
    };
    match kept {
        Kept::Open(terminal) => {
            let session = crate::auth::session_hash(&state.install(), &headers).unwrap_or_default();
            terminal.touch();
            upgrade.on_upgrade(move |socket| view(socket, terminal, state, session))
        }
        // (Read, not used: the terminal the agent reads by default stays the one last worked in.)
        Kept::Ended(terminal) => upgrade.on_upgrade(move |socket| show_ended(socket, terminal.bytes.clone())),
    }
}

/// Whether the session (by its token's hash) is still open, and its person still an admin.
async fn still_admin(state: &AppState, session: &str) -> bool {
    match crate::auth::session_person(state, session).await {
        Ok(Some(user)) => crate::access::powers(&state.db, &user).await.is_ok_and(|p| p.admin),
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

/// Shows an ended terminal to one viewer: what it printed last (`replay`), then that it ended.
async fn show_ended(mut socket: WebSocket, replay: Vec<u8>) {
    // (Always one frame, even empty: the viewer takes its first as the replay.)
    if socket.send(WsMessage::Binary(replay.into())).await.is_err() {
        return;
    }
    let _ = socket.send(WsMessage::Text(ENDED_NOTICE.into())).await;
    let _ = socket.close().await;
}

/// Shows a terminal to one viewer: what it kept, then what it prints, and takes what the viewer types. The terminal
/// takes the size of the device in use: of the viewer that last said its size, and again of a viewer as it types (the
/// same terminal open on a phone and a computer, the shell would otherwise wrap the lines typed on one at the other's
/// width, and its line editor draw them over each other).
async fn view(socket: WebSocket, terminal: Arc<Terminal>, state: AppState, session: String) {
    let (replay, ended, mut output) = terminal.watch();
    if ended {
        return show_ended(socket, replay).await;
    }
    let (mut outgoing, mut incoming) = socket.split();
    // (Always one frame, even empty: the viewer takes its first as the replay, then fits itself and says its size.)
    if outgoing.send(WsMessage::Binary(replay.into())).await.is_err() {
        return;
    }
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.tick().await; // the first tick is immediate; the session was just checked
    let mut mine: Option<(u16, u16)> = None;
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !still_admin(&state, &session).await {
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
                Some(Ok(WsMessage::Binary(bytes))) => {
                    if let Some((cols, rows)) = mine {
                        terminal.resize(cols, rows);
                    }
                    terminal.type_in(bytes.to_vec());
                }
                Some(Ok(WsMessage::Text(text))) => {
                    if let Ok(Control { resize: Some(size) }) = serde_json::from_str::<Control>(text.as_str()) {
                        mine = Some((size.cols, size.rows));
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

    /// Whether the program `name` itself runs in front of the terminal's shell. (Its group is in front a moment before
    /// it does: the shell's copy that becomes it, which still takes a Ctrl-C as the shell does, and the program then
    /// never gets it.)
    fn runs_in_front(terminal: &Terminal, name: &str) -> bool {
        // SAFETY: this only reads the descriptor.
        let front = unsafe { libc::tcgetpgrp(terminal.master.as_raw_fd()) };
        let running = std::fs::read_to_string(format!("/proc/{front}/comm")).unwrap_or_default();
        front != terminal.pid && running.trim_end() == name
    }

    #[test]
    fn the_shells_line_editor_reads_its_settings_and_highlights_no_paste() {
        let folder = std::env::temp_dir().join(format!("polybius-inputrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = inputrc(&folder).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("$include /etc/inputrc\n$include ~/.inputrc\nset enable-active-region off\n"));
        // (Written again only if it changed.)
        assert_eq!(inputrc(&folder), Some(path.clone()));
        let env = environment(&sh(&folder), Some(&path));
        assert!(env.iter().any(|(k, v)| k == "INPUTRC" && *v == *path.as_os_str()));
        assert!(!environment(&sh(&folder), None).iter().any(|(k, _)| k == "INPUTRC"));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_terminal_takes_a_size_only_when_it_changes() {
        let home = std::env::temp_dir();
        let terminals = Arc::new(Terminals::new(true, sh(&home)));
        let terminal = terminals.open("ada").unwrap();
        assert_eq!(*lock(&terminal.size), (COLS, ROWS));
        assert!(!terminal.resize(COLS, ROWS));
        assert!(terminal.resize(120, 40));
        assert!(!terminal.resize(120, 40));
        // (What the kernel tells the shell.)
        terminal.run("stty size").await.unwrap();
        until("the size", || printed(&terminal).contains("40 120")).await;
        terminal.hang_up();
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
        // A shell that exits ends its terminal, which is kept, ended, read only: listed so, never ready.
        terminal.run("exit").await.unwrap();
        until("the end", || terminal.ended()).await;
        terminals.ended_for_tests(terminal.id).await;
        assert!(matches!(output.recv().await, Ok(Output::Ended | Output::Bytes(_))));
        assert!(matches!(terminals.get(terminal.id), Err(ApiError::Conflict(_))));
        let listed = terminals.list();
        let shown: Vec<_> = listed.iter().map(|t| (t.name.as_str(), t.ended, t.ready)).collect();
        assert_eq!(shown, [("Terminal 1", true, false), ("Terminal 2", false, listed[1].ready)]);
        assert!(listed[0].ended_at.is_some() && listed[1].ended_at.is_none());
        // Shown to a viewer as it last was, then said ended.
        let (replay, ended, _) = terminal.watch();
        assert!(String::from_utf8_lossy(&replay).contains("typed-42") && ended);
        // A terminal hung up (its shell ended otherwise) is kept too; the next takes the first name no kept one has.
        let second = terminals.get(listed[1].id).unwrap();
        second.hang_up();
        terminals.ended_for_tests(second.id).await;
        let mut many: Vec<_> = (0..MAX_TERMINALS).map(|_| terminals.open("ada").unwrap()).collect();
        assert_eq!(many[0].name(), "Terminal 3");
        // Ended ones count apart from the open ones.
        assert!(matches!(terminals.open("ada"), Err(ApiError::Conflict(_))));
        for terminal in many.drain(..) {
            terminals.close_for_tests(terminal.id).await;
        }
        // Deleted, an ended one is gone, and its name free again.
        assert_eq!(terminals.close(terminal.id), Some(("Terminal 1".to_owned(), false)));
        assert!(terminals.find(terminal.id).is_none() && terminals.close(terminal.id).is_none());
        let again = terminals.open("ada").unwrap();
        assert_eq!(again.name(), "Terminal 1");
        terminals.close_for_tests(again.id).await;
        assert_eq!(terminals.list().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Terminal 2"]);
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
    fn a_shells_line_is_followed() {
        let long_ago = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        let fits = |screen: &Screen| screen.standing(true, long_ago).1;
        // A line editor: a line begins when it asks for bracketed paste, and ends when it stops.
        let mut screen = Screen::default();
        screen.take(b"motd\r\n\x1b[?2004h$ ");
        assert_eq!(fits(&screen), Fits::Here { spaces: 0 });
        // Spaces alone leave it empty (to delete first).
        screen.line.typed(b"  ");
        screen.take(b"  ");
        assert_eq!(fits(&screen), Fits::Here { spaces: 2 });
        // Anything else typed, and not run: not there.
        screen.line.typed(b"l");
        screen.take(b"l");
        assert_eq!(fits(&screen), Fits::Elsewhere);
        // Erased again (as the line shows it), the line is empty.
        screen.line.typed(&[DELETE]);
        screen.take(b"\x08 \x08");
        assert_eq!(fits(&screen), Fits::Here { spaces: 0 });
        // A program in front of the shell: not there.
        assert_eq!(screen.standing(false, long_ago).1, Fits::Elsewhere);
        // Ready, as the list says: the same, settled or not.
        assert!(screen.ready(true, long_ago) && !screen.ready(false, long_ago));
        screen.line.typed(b"x");
        screen.take(b"x");
        assert!(!screen.ready(true, long_ago));
        screen.line.typed(&[DELETE]);
        screen.take(b"\x08 \x08");
        // Enter takes the line; the shell stops reading one while the command runs, then reads the next.
        screen.line.typed(b"\r");
        screen.take(b"\r\n\x1b[?2004l\rrunning\r\n");
        assert_eq!(fits(&screen), Fits::Elsewhere);
        screen.take(b"done\r\n\x1b[?2004h$ ");
        assert_eq!(fits(&screen), Fits::Here { spaces: 0 });
        // A line that begins and is taken in one read, then the next.
        screen.line.typed(b"\r");
        screen.take(b"\r\n\x1b[?2004l\r\x1b[?2004h$ ");
        assert_eq!(fits(&screen), Fits::Here { spaces: 0 });
        // Not settled while it prints, or was just typed into.
        assert!(!screen.standing(true, long_ago).0);

        // A plain shell: read while it is in front, each Enter starting the next line.
        let mut plain = Screen::default();
        assert_eq!(fits(&plain), Fits::Elsewhere);
        plain.take(b"$ ");
        assert_eq!(fits(&plain), Fits::Here { spaces: 0 });
        // (Not before it had its moment to ask for bracketed paste.)
        assert_eq!(plain.standing(true, Instant::now()).1, Fits::Elsewhere);
        plain.line.typed(b"ec");
        plain.take(b"ec");
        assert_eq!(fits(&plain), Fits::Elsewhere);
        plain.line.typed(b"ho hi\r");
        plain.take(b"ho hi\r\nhi\r\n$ ");
        assert_eq!(fits(&plain), Fits::Here { spaces: 0 });
        // Ctrl-C drops the line too.
        plain.line.typed(b"oops\x03");
        plain.take(b"oops^C\r\n$ ");
        assert_eq!(fits(&plain), Fits::Here { spaces: 0 });
    }

    #[tokio::test]
    async fn a_run_waits_its_turn_and_never_goes_over_a_typed_line_nor_into_a_program() {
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
        let reading = |terminal: &Terminal| {
            let screen = lock(&terminal.screen);
            screen.line.began.is_some() && (screen.paste.on || !screen.line.paste_seen)
        };
        // Typed once the shell is ready, at its prompt.
        assert!(terminal.run("echo first-$((1 + 1))").await.unwrap());
        until("the first", || printed(&terminal).contains("first-2")).await;
        until("the prompt", || reading(&terminal)).await;
        // Half a line typed and not run: left as it is.
        terminal.type_in(b"echo half".to_vec());
        until("its echo", || printed(&terminal).contains("echo half")).await;
        assert!(!terminal.run("echo second").await.unwrap());
        // Erased again: the line is empty, and the command runs there.
        terminal.type_in(vec![DELETE; 9]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(terminal.run("echo third-$((1 + 2))").await.unwrap());
        until("the third", || printed(&terminal).contains("third-3")).await;
        until("the prompt", || reading(&terminal)).await;
        // Spaces only: deleted, then the command.
        terminal.type_in(b"   ".to_vec());
        assert!(terminal.run("echo fourth-$((2 + 2))").await.unwrap());
        until("the fourth", || printed(&terminal).contains("fourth-4")).await;
        // A program running in front of the shell: never typed into.
        assert!(terminal.run("sleep 30").await.unwrap());
        until("the sleep in front", || !terminal.shell_in_front()).await;
        assert!(!terminal.run("echo fifth").await.unwrap());
        assert!(!printed(&terminal).contains("fifth"));
        terminal.hang_up();
        until("the hang-up", || terminal.ended()).await;
    }

    #[tokio::test]
    async fn the_list_says_which_terminals_are_ready_and_where() {
        if !FsPath::new("/bin/bash").is_file() {
            return;
        }
        let home = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let shell = Shell {
            program: "/bin/bash".into(),
            args: vec!["--noprofile".into(), "--norc".into(), "-i".into()],
            home: home.clone(),
            user: "polybius".into(),
        };
        let terminals = Arc::new(Terminals::new(true, shell));
        let terminal = terminals.open("ada").unwrap();
        let listed = |terminals: &Terminals| terminals.list().into_iter().find(|t| t.id == terminal.id).unwrap();
        // At its first prompt, in its home: ready.
        until("the first prompt", || listed(&terminals).ready).await;
        assert_eq!(listed(&terminals).folder.as_deref(), Some("~"));
        // Half a line typed: not ready; erased again, or spaces alone: ready.
        terminal.type_in(b"echo half".to_vec());
        until("its echo", || printed(&terminal).contains("echo half")).await;
        assert!(!listed(&terminals).ready);
        terminal.type_in(vec![DELETE; 9]);
        until("the line erased", || listed(&terminals).ready).await;
        terminal.type_in(b"  ".to_vec());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(listed(&terminals).ready);
        // Elsewhere, its folder follows.
        assert!(terminal.run("cd / && echo moved-$((1 + 1))").await.unwrap());
        until("the move", || printed(&terminal).contains("moved-2")).await;
        until("the prompt again", || listed(&terminals).ready).await;
        assert_eq!(listed(&terminals).folder.as_deref(), Some("/"));
        // A program running in front of the shell: not ready, until it ends.
        assert!(terminal.run("sleep 30").await.unwrap());
        until("the sleep in front", || runs_in_front(&terminal, "sleep")).await;
        assert!(!listed(&terminals).ready);
        terminal.type_in(vec![0x03]);
        until("the prompt after it", || listed(&terminals).ready).await;
        terminal.hang_up();
        until("the hang-up", || terminal.ended()).await;
        assert!(!terminal.ready());
    }

    #[tokio::test]
    async fn a_terminals_programs_ignore_no_signal_the_server_was_started_ignoring() {
        // What a program the shell starts ignores, as the system says it.
        let args = vec!["-c".into(), "grep SigIgn: /proc/self/status".into()];
        let shell = Shell { program: "/bin/sh".into(), args, home: std::env::temp_dir(), user: "polybius".into() };
        let terminals = Arc::new(Terminals::new(true, shell));
        // The server ignores a Ctrl-C, as one started in the background by a script does (for as long as the shell takes
        // to start: the tests' own process is the server here).
        // SAFETY: these only change what the process does at an interrupt, and put it back.
        let was = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        let terminal = terminals.open("ada");
        unsafe { libc::signal(libc::SIGINT, was) };
        let terminal = terminal.unwrap();
        until("what it ignores", || printed(&terminal).contains("SigIgn:")).await;
        let said = printed(&terminal);
        let ignored = said.split("SigIgn:").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap();
        let ignored = u64::from_str_radix(ignored, 16).unwrap();
        for signal in TERMINAL_SIGNALS {
            assert_eq!(ignored & (1 << (signal - 1)), 0, "signal {signal} is ignored ({said})");
        }
        until("its end", || terminal.ended()).await;
    }

    #[test]
    fn a_folder_shows_from_home() {
        let home = FsPath::new("/home/ada");
        assert_eq!(shown_folder(FsPath::new("/home/ada"), home), "~");
        assert_eq!(shown_folder(FsPath::new("/home/ada/polybius-data/channels"), home), "~/polybius-data/channels");
        assert_eq!(shown_folder(FsPath::new("/home/adam"), home), "/home/adam");
        assert_eq!(shown_folder(FsPath::new("/etc"), home), "/etc");
        // A home at the root is no shortcut.
        assert_eq!(shown_folder(FsPath::new("/etc"), FsPath::new("/")), "/etc");
        assert_eq!(shown_folder(FsPath::new("/"), FsPath::new("/")), "/");
    }

    #[test]
    fn a_terminal_reads_as_plain_text() {
        let plain = |bytes: &[u8]| plain_lines(bytes).0;
        // Colours, titles and links go; the text stays.
        assert_eq!(
            plain(b"\x1b]0;ada@host: ~\x07ada@host:~$ ls\r\n\x1b[01;34mdocs\x1b[0m  \x1b[32mrun.sh\x1b[m\r\n"),
            ["ada@host:~$ ls", "docs  run.sh"]
        );
        assert_eq!(plain(b"see \x1b]8;;https://example.com\x1b\\the site\x1b]8;;\x1b\\.\r\n"), ["see the site."]);
        // A carriage return writes over (a progress bar shows its last state); a backspace steps back.
        assert_eq!(plain(b"Downloading 10%\rDownloading 55%\rDownloading 100%\r\ndone\r\n"), ["Downloading 100%", "done"]);
        assert_eq!(plain(b"abc\x08\x08X\r\n"), ["aXc"]);
        // Erased: the end of a line, or all of it; a line edited in place (a shell's line editing).
        assert_eq!(plain(b"a long line\r\x1b[Kshort\r\n"), ["short"]);
        assert_eq!(plain(b"keep this\x1b[2K\rgone\r\n"), ["gone"]);
        assert_eq!(plain(b"$ abc\x1b[D\x1b[D\x1b[P\r\n"), ["$ ac"]);
        assert_eq!(plain(b"$ ac\x1b[D\x1b[@b\r\n"), ["$ abc"]);
        // Lines rewritten from below (several progress bars at once).
        assert_eq!(plain(b"one 1%\r\ntwo 1%\r\n\x1b[2A\rone 99%\r\n\x1b[Ktwo 99%\r\n"), ["one 99%", "two 99%"]);
        // Tabs, other control characters, and spaces at the ends of lines and empty lines at the end.
        assert_eq!(plain(b"a\tb\x07  \r\n\r\n\r\n"), ["a       b"]);
        // A screen cleared with its history: what came before is gone, as in the terminal.
        assert_eq!(plain(b"old secret\r\n\x1b[H\x1b[2J\x1b[3Jada@host:~$ "), ["ada@host:~$"]);
        // Cleared without its history: what came before stays, and what comes after goes below it.
        assert_eq!(plain(b"before\r\n\x1b[H\x1b[2Jafter\r\n"), ["before", "after"]);
        // A full-screen program's screen is left out, as a terminal's history leaves it, and said while it is open.
        let (lines, open) = plain_lines(b"$ less notes\r\n\x1b[?1049h\x1b[H\x1b[2Jpage one\x1b[?1049l$ done\r\n");
        assert_eq!((lines, open), (vec!["$ less notes".to_owned(), "$ done".to_owned()], false));
        let (lines, open) = plain_lines(b"$ top\r\n\x1b[?1049h\x1b[Hload 0.5");
        assert_eq!((lines, open), (vec!["$ top".to_owned()], true));
        // Lines are kept whole (never cut at the terminal's width), and nothing is lost to a broken sequence.
        let long = "x".repeat(500);
        assert_eq!(plain(format!("{long}\r\n").as_bytes()), [long.as_str()]);
        assert_eq!(plain(b"text \x1b["), ["text"]);
        assert_eq!(plain(b"\xffbroken\r\n"), ["\u{FFFD}broken"]);
    }

    #[tokio::test]
    async fn the_agent_picks_a_terminal_and_reads_its_end() {
        let terminals = Terminals::for_tests(true);
        assert_eq!(terminals.pick(None), Err(Unpicked::NoneKept));
        let first = terminals.open_running("printf '\\033[1mone-%s\\033[0m\\n' $((0 + 1))", "one-1").await;
        let second = terminals.open_running("i=0; while [ $i -lt 30 ]; do i=$((i + 1)); echo line-$i; done", "line-30").await;
        // Naming none: the one used last. By name (any case), number or id.
        assert_eq!(terminals.pick(None), Ok(Picked { id: second, name: "Terminal 2".to_owned(), ended_at: None }));
        tokio::time::sleep(Duration::from_millis(5)).await;
        terminals.get(first).unwrap().type_in(b"echo again-$((1 + 1))\r".to_vec());
        assert_eq!(terminals.pick(None).unwrap().id, first);
        assert_eq!(terminals.pick(Some("terminal 2")).unwrap().id, second);
        assert_eq!(terminals.pick(Some("2")).unwrap().id, second);
        assert_eq!(terminals.pick(Some(&first.to_string())).unwrap().id, first);
        assert_eq!(
            terminals.pick(Some("Terminal 7")),
            Err(Unpicked::NoSuch(vec!["Terminal 1".to_owned(), "Terminal 2".to_owned()]))
        );
        // Its last lines, as plain text: no escape sequence, no carriage return.
        let deadline = Instant::now() + Duration::from_secs(15);
        let snapshot = loop {
            let snapshot = terminals.snapshot(first, 200).unwrap();
            if snapshot.text.contains("again-2") {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "timed out waiting for the echo");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(snapshot.name, "Terminal 1");
        assert!(snapshot.text.lines().any(|l| l == "one-1"), "{:?}", snapshot.text);
        assert!(!snapshot.text.contains(['\x1b', '\r']) && !snapshot.cut && !snapshot.full_screen);
        assert_eq!(snapshot.ended_at, None);
        let end = terminals.snapshot(second, 3).unwrap();
        assert_eq!(end.lines, 3);
        assert!(end.text.contains("line-30") && !end.text.contains("line-27"), "{:?}", end.text);
        // Closed, there is nothing to read.
        terminals.close_for_tests(first).await;
        assert!(terminals.snapshot(first, 10).is_none());
        assert_eq!(terminals.pick(None).unwrap().id, second);
        terminals.close_for_tests(second).await;
        assert_eq!(terminals.pick(Some("2")), Err(Unpicked::NoneKept));
    }

    #[tokio::test]
    async fn the_agent_reads_an_ended_terminal_and_picks_the_last_used_open_or_ended() {
        let terminals = Terminals::for_tests(true);
        let open = terminals.open_running("echo open-$((1 + 1))", "open-2").await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        // Used last, then its shell exits: kept, and still the one read when none is named.
        let gone = terminals.open_running("echo gone-$((2 + 2)); exit", "gone-4").await;
        terminals.ended_for_tests(gone).await;
        let picked = terminals.pick(None).unwrap();
        assert_eq!((picked.id, picked.name.as_str()), (gone, "Terminal 2"));
        let ended_at = picked.ended_at.unwrap();
        // Named, as it was told (with "(ended)"), or not.
        assert_eq!(terminals.pick(Some("Terminal 2 (ended)")).unwrap().id, gone);
        assert_eq!(terminals.pick(Some("terminal 2")).unwrap().id, gone);
        assert_eq!(
            terminals.pick(Some("Terminal 9")),
            Err(Unpicked::NoSuch(vec!["Terminal 1".to_owned(), "Terminal 2 (ended)".to_owned()]))
        );
        // Read as an open one is, saying when it ended.
        let snapshot = terminals.snapshot(gone, 200).unwrap();
        assert!(snapshot.text.lines().any(|l| l == "gone-4"), "{:?}", snapshot.text);
        assert_eq!((snapshot.name.as_str(), snapshot.ended_at), ("Terminal 2", Some(ended_at)));
        // Used since, the open one is read again by default.
        tokio::time::sleep(Duration::from_millis(5)).await;
        terminals.get(open).unwrap().type_in(b"echo back\r".to_vec());
        assert_eq!(terminals.pick(None).unwrap().id, open);
        // Deleted, it is gone for the agent too.
        terminals.close_for_tests(gone).await;
        assert!(terminals.snapshot(gone, 10).is_none());
        assert!(matches!(terminals.pick(Some("Terminal 2")), Err(Unpicked::NoSuch(_))));
        terminals.close_for_tests(open).await;
    }

    /// An ended terminal, as kept: the `n`th opened (`crate::ids::terminal(n)`, opened at `n`), number `n`, ended at
    /// `at`.
    fn ended_terminal(n: usize, at: i64) -> Arc<Ended> {
        let opened = i64::try_from(n).unwrap();
        Arc::new(Ended {
            id: crate::ids::terminal(opened),
            opened,
            number: n,
            bytes: format!("output of {n}\r\n").into_bytes(),
            ended_at: at,
            used: at,
            saved: AtomicBool::new(false),
        })
    }

    #[test]
    fn at_most_so_many_ended_terminals_are_kept_the_oldest_ended_going_first() {
        let mut ended = HashMap::new();
        // (Ended in another order than they opened.)
        for n in 1..=MAX_ENDED + 3 {
            let terminal = ended_terminal(n, if n == 1 { 10_000 } else { 100 + i64::try_from(n).unwrap() });
            ended.insert(terminal.id, terminal);
            let dropped = trim(&mut ended);
            assert!(ended.len() <= MAX_ENDED);
            if n <= MAX_ENDED {
                assert!(dropped.is_empty());
            }
        }
        // Opened first, but ended last: kept. The three that ended first went.
        assert_eq!(ended.len(), MAX_ENDED);
        let kept = |n| ended.contains_key(&crate::ids::terminal(n));
        assert!(kept(1) && !kept(2) && !kept(4) && kept(5));
    }

    /// A folder of its own for a test.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("polybius-terminals-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    fn mode(path: &FsPath) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[tokio::test]
    async fn terminals_are_kept_on_disk_and_come_back_ended_after_a_restart() {
        let kept = folder("restart");
        let terminals = Terminals::for_tests(true);
        terminals.keep_in(kept.clone());
        let open = terminals.open_running("echo still-$((3 + 4))", "still-7").await;
        // (Its prompt printed too.)
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Its shell exits: written at once, ended, the server user's alone.
        let gone = terminals.open_running("echo bye-$((4 + 4)); exit", "bye-8").await;
        terminals.ended_for_tests(gone).await;
        let (about, scrollback) = files(&kept, gone);
        assert!(String::from_utf8_lossy(&std::fs::read(&scrollback).unwrap()).contains("bye-8"));
        let saved: Saved = serde_json::from_slice(&std::fs::read(&about).unwrap()).unwrap();
        assert_eq!((saved.id, saved.number), (gone, 2));
        assert!(saved.ended_at.is_some());
        assert_eq!((mode(&kept), mode(&about), mode(&scrollback)), (0o700, 0o600, 0o600));
        // The open one is written as the server stops (and only if it changed since).
        assert!(!files(&kept, open).0.exists());
        terminals.save();
        let saved: Saved = serde_json::from_slice(&std::fs::read(files(&kept, open).0).unwrap()).unwrap();
        assert_eq!((saved.number, saved.ended_at), (1, None));
        let written = std::fs::metadata(files(&kept, open).1).unwrap().modified().unwrap();
        terminals.save();
        assert_eq!(std::fs::metadata(files(&kept, open).1).unwrap().modified().unwrap(), written);

        // The server restarts (its shells end with it): what was written there comes back, ended, as it was.
        let after = folder("restart-after");
        std::fs::create_dir_all(&after).unwrap();
        for entry in std::fs::read_dir(&kept).unwrap().flatten() {
            std::fs::copy(entry.path(), after.join(entry.file_name())).unwrap();
        }
        std::fs::write(after.join("77.json.part"), b"{").unwrap();
        std::fs::write(after.join("78.bytes"), b"a scrollback alone").unwrap();
        let restarted = Terminals::for_tests(true);
        restarted.keep_in(after.clone());
        let listed = restarted.list();
        let shown: Vec<_> = listed.iter().map(|t| (t.id, t.name.as_str(), t.ended, t.ready)).collect();
        assert_eq!(shown, [(open, "Terminal 1", true, false), (gone, "Terminal 2", true, false)]);
        assert_eq!(listed[0].ended_at, Some(saved.saved_at));
        assert!(!after.join("77.json.part").exists() && !after.join("78.bytes").exists());
        // Readable as before, by the agent too; the one used last is the one it reads by default.
        assert!(restarted.snapshot(open, 50).unwrap().text.lines().any(|l| l == "still-7"));
        assert!(restarted.snapshot(gone, 50).unwrap().text.lines().any(|l| l == "bye-8"));
        assert_eq!(restarted.pick(None).unwrap().id, gone);
        // A new one takes a new id and a name none kept has.
        let new = restarted.open("ada").unwrap();
        let before = restarted.rows().iter().filter(|r| r.id != new.id).map(|r| r.opened).max().unwrap();
        assert!(new.id != gone && new.opened > before);
        assert_eq!(new.name(), "Terminal 3");
        restarted.close_for_tests(new.id).await;
        // Deleted, its files go too.
        assert_eq!(restarted.close(open), Some(("Terminal 1".to_owned(), false)));
        assert!(!files(&after, open).0.exists() && !files(&after, open).1.exists());
        assert!(files(&after, gone).0.exists());

        terminals.close_for_tests(open).await;
        terminals.close_for_tests(gone).await;
        // (The shells' line editor settings stay, the terminals' own.)
        let left: Vec<_> = std::fs::read_dir(&kept).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.iter().all(|name| name == "inputrc"), "every file of a deleted terminal goes: {left:?}");
        let _ = std::fs::remove_dir_all(&kept);
        let _ = std::fs::remove_dir_all(&after);
    }

    #[test]
    fn a_restart_keeps_at_most_so_many_ended_terminals() {
        let kept = folder("cap");
        let before = Terminals::for_tests(true);
        before.keep_in(kept.clone());
        let count = MAX_ENDED + 2;
        {
            let mut ended = lock(&before.ended);
            for n in 1..=count {
                let terminal = ended_terminal(n, 1_000 + i64::try_from(n).unwrap());
                ended.insert(terminal.id, terminal);
            }
        }
        before.save();
        assert_eq!(std::fs::read_dir(&kept).unwrap().count(), count * 2);
        let after = Terminals::for_tests(true);
        after.keep_in(kept.clone());
        let names: Vec<String> = after.list().into_iter().map(|t| t.name).collect();
        assert_eq!(names.len(), MAX_ENDED);
        assert_eq!((names[0].as_str(), names[MAX_ENDED - 1].as_str()), ("Terminal 3", "Terminal 18"));
        // The two that ended first went, files and all.
        assert_eq!(std::fs::read_dir(&kept).unwrap().count(), MAX_ENDED * 2);
        let file = |n: i64| files(&kept, crate::ids::terminal(n));
        assert!(!file(1).0.exists() && !file(2).1.exists() && file(3).0.exists());
        let _ = std::fs::remove_dir_all(&kept);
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

    #[test]
    fn the_replay_takes_each_size_the_terminal_had_where_it_took_it() {
        let mut scrollback = Scrollback::default();
        scrollback.sized(80, 24);
        scrollback.push(b"one\n");
        scrollback.sized(40, 10);
        // (Two sizes at once: the last counts.)
        scrollback.sized(50, 12);
        scrollback.push(b"two\n");
        let contents = String::from_utf8(scrollback.contents()).unwrap();
        assert_eq!(contents, "\x1b[8;24;80tone\n\x1b[8;12;50ttwo\n");
        // Its plain lines leave the requests out.
        assert_eq!(plain_lines(contents.as_bytes()).0, ["one", "two"]);
        // Once the bytes printed at the first size are dropped, only the size in effect where the kept ones begin.
        let line = [b'x'; 1023].iter().copied().chain(*b"\n").collect::<Vec<u8>>();
        for _ in 0..300 {
            scrollback.push(&line);
        }
        scrollback.sized(100, 30);
        scrollback.push(b"last");
        assert_eq!(scrollback.sizes.len(), 2);
        let contents = scrollback.contents();
        assert!(contents.starts_with(b"\x1b[8;12;50t"));
        assert!(contents.ends_with(b"\n\x1b[8;30;100tlast"));
        assert_eq!(contents.windows(4).filter(|w| *w == b"8;12").count(), 1);
    }

    /// A workspace with an admin (`ada`), a member (`bo`) and an agent (`claude`), each signed in (`tok-<name>`).
    async fn workspace(name: &str) -> (AppState, PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-terminal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        let far = now() + 60_000_000;
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'claude', 'Claude', 'agent', 1, 3);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';",
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
                u3 = crate::ids::u(3),
            ))
            .await
            .unwrap();
        crate::accounts::take_in(&state).await.unwrap();
        // (The sessions are the installation's.)
        state
            .accounts
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
                 VALUES ('{}', '{u1}', 0, {far}), ('{}', '{u2}', 0, {far}), ('{}', '{u3}', 0, {far});",
                crate::auth::token_hash("tok-ada"),
                crate::auth::token_hash("tok-bo"),
                crate::auth::token_hash("tok-claude"),
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
                u3 = crate::ids::u(3),
            ))
            .await
            .unwrap();
        (state, data)
    }

    #[tokio::test]
    async fn the_admin_is_told_as_terminals_open_and_end() {
        let (state, data) = workspace("told").await;
        let admin = crate::access::admins(&state.db).await.unwrap()[0].id;
        let mut heard = state.live.listen();
        let mut told = 0;
        let mut count = |heard: &mut Vec<(Option<Vec<Id>>, Event)>| {
            told += heard.drain(..).filter(|(to, e)| *to == Some(vec![admin]) && *e == Event::TerminalsChanged).count();
            told
        };
        // Off: nothing to tell.
        let off = Arc::new(Terminals::new(false, sh(&std::env::temp_dir())));
        forward(Arc::clone(&off), state.clone());
        off.changed();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(count(&mut heard.drain()), 0);
        // On: the admin hears each opening, and each ending (a shell that exits, or one closed).
        let terminals = Arc::new(Terminals::new(true, sh(&std::env::temp_dir())));
        forward(Arc::clone(&terminals), state.clone());
        let terminal = terminals.open("ada").unwrap();
        until("told it opened", || count(&mut heard.drain()) >= 1).await;
        terminal.hang_up();
        until("told it ended", || count(&mut heard.drain()) >= 2).await;
        until("the terminal ended", || terminals.get(terminal.id).is_err()).await;
        // And as an ended one is deleted.
        assert!(terminals.close(terminal.id).is_some());
        until("told it was deleted", || count(&mut heard.drain()) >= 3).await;
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn an_ended_terminal_is_listed_shown_and_deleted_over_the_routes() {
        let (state, data) = workspace("ended-routes").await;
        let on = Terminals::for_tests(true);
        let id = on.open_running("echo kept-$((5 + 5)); exit", "kept-10").await;
        on.ended_for_tests(id).await;
        let app_on = app(&state, &on);
        // Listed, ended, never ready.
        let (status, body) = call(&app_on, "GET", "/api/terminal/sessions", Some("ada"), None).await;
        assert_eq!(status, StatusCode::OK);
        let listed: Vec<TerminalSession> = serde_json::from_str(&body).unwrap();
        assert_eq!(
            listed.iter().map(|t| (t.id, t.name.as_str(), t.ended, t.ready)).collect::<Vec<_>>(),
            [(id, "Terminal 1", true, false)]
        );
        assert!(listed[0].ended_at.is_some());
        // Nothing runs in it.
        let run = format!("/api/terminal/sessions/{id}/run");
        let command = Some(r#"{"command":"echo no"}"#);
        assert_eq!(call(&app_on, "POST", &run, Some("ada"), command).await.0, StatusCode::CONFLICT);
        // Shown live as it last was, then said ended, to the admin alone.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app(&state, &on).router).into_future());
        let ws = format!("/api/terminal/sessions/{id}/ws");
        let own = format!("http://{address}");
        assert!(handshake(&app_on, address, &ws, "bo", &own).await.0.starts_with("HTTP/1.1 403"));
        let (head, mut stream) = handshake(&app_on, address, &ws, "ada", &own).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        let shown = read_frames(&mut stream, ENDED_NOTICE).await;
        assert!(shown.contains("kept-10"), "{shown}");
        // Deleted by the admin alone: gone for everyone.
        let close = format!("/api/terminal/sessions/{id}");
        assert_eq!(call(&app_on, "DELETE", &close, Some("bo"), None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&app_on, "DELETE", &close, Some("ada"), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&app_on, "GET", "/api/terminal/sessions", Some("ada"), None).await.1, "[]");
        assert_eq!(call(&app_on, "DELETE", &close, Some("ada"), None).await.0, StatusCode::NOT_FOUND);
        assert!(handshake(&app_on, address, &ws, "ada", &own).await.0.starts_with("HTTP/1.1 404"));
        server.abort();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The terminal's routes as the server has them (under `/api`, behind the same-origin check), and the name of the
    /// session cookie they read.
    struct Routes {
        router: Router,
        cookie: String,
    }

    fn app(state: &AppState, terminals: &Arc<Terminals>) -> Routes {
        let router = Router::new()
            .nest("/api", routes(Arc::clone(terminals)))
            .layer(axum::middleware::from_fn_with_state(state.clone(), crate::same_origin))
            .with_state(state.clone());
        Routes { router, cookie: state.install().session_cookie() }
    }

    async fn call(app: &Routes, method: &str, uri: &str, who: Option<&str>, body: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::builder().method(method).uri(uri).header("x-polybius", "1");
        if let Some(who) = who {
            request = request.header(header::COOKIE, format!("{}=tok-{who}", app.cookie));
        }
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request.body(body.map_or_else(Body::empty, |b| Body::from(b.to_owned()))).unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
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
        // A head is no admin: refused too.
        state.db.conn().await.execute("UPDATE users SET role = 'head' WHERE username = 'bo'", ()).await.unwrap();
        assert_eq!(call(&app_on, "POST", "/api/terminal/sessions", Some("bo"), None).await.0, StatusCode::FORBIDDEN);
        assert!(on.list().is_empty());
        // The admin opens one, runs a command in it, and closes it.
        let (status, body) = call(&app_on, "POST", "/api/terminal/sessions", Some("ada"), None).await;
        assert_eq!(status, StatusCode::CREATED);
        let opened: TerminalSession = serde_json::from_str(&body).unwrap();
        assert_eq!(opened.name, "Terminal 1");
        let (status, body) = call(&app_on, "GET", "/api/terminal/sessions", Some("ada"), None).await;
        assert_eq!(status, StatusCode::OK);
        let listed: Vec<TerminalSession> = serde_json::from_str(&body).unwrap();
        assert_eq!(listed.iter().map(|t| (t.id, t.name.as_str())).collect::<Vec<_>>(), [(opened.id, "Terminal 1")]);
        // Each says whether a command would run there now, and where its shell is.
        assert!(body.contains("\"ready\":"), "{body}");
        assert_eq!(listed[0].folder.as_deref(), Some("~"));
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
            .header(header::COOKIE, format!("{}=tok-ada", app_on.cookie))
            .body(Body::empty())
            .unwrap();
        assert_eq!(app_on.router.clone().oneshot(request).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(on.list().len(), 1);

        // Live, over a real connection: only the admin, and only from Polybius's own page.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, app(&state, &on).router).into_future());
        let ws = format!("/api/terminal/sessions/{}/ws", opened.id);
        let own = format!("http://{address}");
        assert!(handshake(&app_on, address, &ws, "ada", "https://evil.example").await.0.starts_with("HTTP/1.1 403"));
        let localhost = format!("http://localhost:{}", address.port());
        assert!(handshake(&app_on, address, &ws, "ada", &localhost).await.0.starts_with("HTTP/1.1 403"));
        assert!(handshake(&app_on, address, &ws, "bo", &own).await.0.starts_with("HTTP/1.1 403"));
        let (head, mut stream) = handshake(&app_on, address, &ws, "ada", &own).await;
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
    async fn handshake(
        app: &Routes,
        address: std::net::SocketAddr,
        path: &str,
        who: &str,
        origin: &str,
    ) -> (String, tokio::net::TcpStream) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\n\
             Cookie: {cookie}=tok-{who}\r\n\r\n",
            cookie = app.cookie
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
