//! What kept a resident session's background commands going through its rollover, when sessions rolled over (they no
//! longer do: an agent's one session goes on, its harness compacting it). Drains begun before then are still followed
//! and shown until they end (`still_running`, `under_way`), and the supervisor still runs each harness. The session's
//! container runs its
//! harness under `polybius session-run -- HARNESS…` (see `work::contained`), a small supervisor that passes the
//! server's input on to the harness, line by line, and becomes the reaper of everything the harness starts (Linux's
//! child subreaper: what the harness leaves behind becomes its own child, rather than the container's first process's).
//!
//! The harness ends as it always did, and the supervisor with it, unless the server drains it: when a session rolls
//! over while commands it started in the background still run, the server writes the drain line (`line`) in place of
//! closing its input. The supervisor then kills the harness at once (its turns end, so the agent's context goes, as a
//! rollover means), and stays, holding the container (its folders, its own `/tmp`) while those commands run on. It
//! follows each one the line names by its output file (Claude Code points each background command's output at
//! `…/tasks/<task>.output`, in the container's `/tmp`): once no process writes it any more, the command has ended, and
//! its output is copied into the drain's folder (`<task>.output`, in the agent's home, which outlives the container),
//! with a mark beside it (`<task>.ended`: its exit code, as the supervisor reaped it, if it did). The server watches for
//! those marks and tells the place's next session of each (see `resident` and `agent_jobs::drained`). Once every one
//! has ended, what is left of the container's processes is ended, and the supervisor exits (`done` written last). At
//! the drain's time limit, what still runs is stopped, and said so in its mark.

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// The type of the drain line, as the supervisor reads it among the harness's input.
const DRAIN: &str = "polybius_drain";
/// How often a drain looks at what still runs.
const LOOK: Duration = Duration::from_secs(2);
/// How long what is left is given to end, once asked, before it is killed.
const GRACE: Duration = Duration::from_secs(3);
/// How much of a command's output is copied, at most: its end.
const COPIED_AT_MOST: u64 = 64 << 20;
/// The folder of the agent's own `tmp` its drains' folders are in: `~/tmp/rolled/<channel>-<thread>-<time>`.
pub const FOLDER: &str = "rolled";
/// What the server notes of a drain in its folder, as it begins (see `Noted`).
pub const NOTED: &str = "drain.json";
/// The mark the supervisor writes last, in the drain's folder, once everything there has ended.
pub const DONE: &str = "done";

/// What the server asks of a supervisor as a session rolls over: the commands to follow (their task ids), where their
/// output and marks go (as the container shows it), and for how long at most.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drain {
    #[serde(rename = "type")]
    kind: String,
    pub folder: PathBuf,
    pub tasks: Vec<String>,
    pub hours: f64,
    /// Where the commands' outputs are looked for: the container's `/tmp` (another folder only in the tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp: Option<PathBuf>,
}

/// What the server notes of a drain, in its folder on the server (`NOTED`), as it begins: the place its session was
/// in, the keeper that holds it on (kept through the server's restarts, see `keeper::sweep`), and when it ends at the
/// latest (in milliseconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub channel: i64,
    pub thread: Option<i64>,
    pub keeper: Option<u32>,
    pub ends_at: i64,
    /// Its commands (their task ids, and what each is), and when it began.
    pub commands: Vec<(String, String)>,
    pub since: i64,
}

/// Notes a drain in its folder on the server. (The server no longer drains a session, its sessions never rolling over:
/// only the drains begun before are followed; this stays for the supervisor's tests.)
#[cfg(test)]
pub fn note(folder: &Path, noted: &Noted) {
    let written = std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(folder.join(NOTED), serde_json::to_vec(noted).unwrap_or_default()));
    if let Err(problem) = written {
        tracing::warn!("A drain could not be noted in {}: {problem}", folder.display());
    }
}

/// The drains still under way among an agent's (`folders`: its drains' folder on the server): noted, not done, and
/// not past their time.
pub fn under_way(folders: &Path, now: i64) -> Vec<Noted> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folders).into_iter().flatten().flatten() {
        let folder = entry.path();
        if folder.join(DONE).exists() {
            continue;
        }
        let Some(noted) = std::fs::read(folder.join(NOTED)).ok().and_then(|b| serde_json::from_slice::<Noted>(&b).ok()) else {
            continue;
        };
        if noted.ends_at > now {
            found.push(noted);
        }
    }
    found
}

/// The commands of the drains under way among an agent's (as `under_way`) that have not ended yet: each with its drain.
pub fn still_running(folders: &Path, now: i64) -> Vec<(Noted, String, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folders).into_iter().flatten().flatten() {
        let folder = entry.path();
        if folder.join(DONE).exists() {
            continue;
        }
        let Some(noted) = std::fs::read(folder.join(NOTED)).ok().and_then(|b| serde_json::from_slice::<Noted>(&b).ok()) else {
            continue;
        };
        if noted.ends_at <= now {
            continue;
        }
        for (id, what) in &noted.commands {
            if !folder.join(format!("{id}.ended")).exists() {
                found.push((noted.clone(), id.clone(), what.clone()));
            }
        }
    }
    found
}

/// The drain line, as the harness's input carries it: the folder as the container shows it. (For the supervisor's
/// tests: the server sends it no more, see `note`.)
#[cfg(test)]
pub fn line(folder: &Path, tasks: &[String], hours: f64) -> String {
    let drain = Drain { kind: DRAIN.to_owned(), folder: folder.to_owned(), tasks: tasks.to_vec(), hours, tmp: None };
    format!("{}\n", serde_json::to_string(&drain).unwrap_or_default())
}

/// The drain a line of input asks for, if it is one.
fn drain_in(line: &str) -> Option<Drain> {
    let line = line.trim();
    if !line.starts_with('{') || !line.contains(DRAIN) {
        return None;
    }
    serde_json::from_str::<Drain>(line).ok().filter(|d| d.kind == DRAIN)
}

/// `polybius session-run -- PROGRAM ARGS…`: see the module's notes.
pub fn main(args: &[String]) -> mabe::Result<()> {
    let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
    let Some((program, rest)) = args.split_first() else { mabe::bail!("Usage: polybius session-run -- PROGRAM ARGS…") };
    // (Everything the harness leaves behind becomes this process's child.)
    // SAFETY: prctl with these arguments only sets a flag of this process.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let mut harness = Command::new(program).args(rest).stdin(Stdio::piped()).spawn()?;
    let pid = harness.id() as libc::pid_t;
    let input = harness.stdin.take();
    let (drains, drained) = mpsc::channel::<Drain>();
    std::thread::spawn(move || relay(input, drains));
    // Until it ends, or a drain comes.
    let drain = loop {
        match drained.recv_timeout(Duration::from_millis(200)) {
            Ok(drain) => break drain,
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {}
        }
        // What ended below is reaped as it ends, the harness included: what the harness leaves behind (git's and
        // gpg-agent's detached children, a background command's processes) is this process's to reap, and an agent's
        // one session lives for days, so unreaped it would pile up as zombies until the user's processes run out.
        if let Some(code) = ended(pid) {
            std::process::exit(code);
        }
    };
    // SAFETY: kill only sends a signal.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let _ = harness.wait();
    // (Nothing more is said to the server: what still runs writes to its own files.)
    quiet_output();
    follow(&drain, std::process::id() as libc::pid_t);
    std::process::exit(0);
}

/// Passes the server's input on to the harness, line by line, until it ends (then the harness's ends too); the drain
/// line is taken out and given to the supervisor.
fn relay(input: Option<std::process::ChildStdin>, drains: mpsc::Sender<Drain>) {
    let Some(mut input) = input else { return };
    let mut lines = std::io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if let Some(drain) = std::str::from_utf8(&line).ok().and_then(drain_in) {
            let _ = drains.send(drain);
            return;
        }
        if input.write_all(&line).and_then(|()| input.flush()).is_err() {
            return;
        }
    }
}

/// Points the supervisor's own output and errors at nothing: the session's link to the server is let go.
fn quiet_output() {
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        use std::os::fd::AsRawFd;
        // SAFETY: dup2 onto the standard descriptors, from a file open for the call.
        unsafe {
            libc::dup2(null.as_raw_fd(), 1);
            libc::dup2(null.as_raw_fd(), 2);
        }
    }
}

/// A command followed through a drain: its output file, the processes last seen writing it, and how its first of them
/// ended (reaped).
#[derive(Default)]
struct Followed {
    output: Option<PathBuf>,
    writers: HashSet<libc::pid_t>,
    exit: Option<String>,
    ended: bool,
    /// Its writers were gone at one look without a status reaped: a writer that has just ended is a zombie, its files
    /// closed, until the next look reaps it, so the mark waits one look for its status.
    waited: bool,
}

/// Follows a drain's commands until each has ended (or its time is up), marking each as it ends; then ends what is
/// left of the container's processes and marks the drain done. `me`: the supervisor's own process.
fn follow(drain: &Drain, me: libc::pid_t) {
    let folder = &drain.folder;
    let _ = std::fs::create_dir_all(folder);
    let until = Instant::now() + Duration::from_secs_f64(drain.hours.clamp(0.0, 7.0 * 24.0) * 3600.0);
    let mut followed: HashMap<String, Followed> = drain.tasks.iter().map(|t| (t.clone(), Followed::default())).collect();
    loop {
        let reaped = reap();
        let processes = descendants(me);
        for (task, one) in followed.iter_mut().filter(|(_, f)| !f.ended) {
            if one.output.is_none() {
                one.output = output_of(drain.tmp.as_deref().unwrap_or(Path::new("/tmp")), task);
            }
            if let Some((_, status)) = reaped.iter().find(|(pid, _)| one.writers.contains(pid)) {
                one.exit.get_or_insert_with(|| status.clone());
            }
            let writers: HashSet<libc::pid_t> = match &one.output {
                Some(output) => processes.iter().copied().filter(|pid| writes(*pid, output)).collect(),
                None => HashSet::new(),
            };
            if writers.is_empty() {
                if one.exit.is_none() && !one.writers.is_empty() && !one.waited {
                    one.waited = true;
                } else {
                    mark(folder, task, one, None);
                }
            } else {
                one.writers.extend(writers);
            }
        }
        if followed.values().all(|f| f.ended) {
            break;
        }
        if Instant::now() >= until {
            end_all(me);
            for (task, one) in followed.iter_mut().filter(|(_, f)| !f.ended) {
                mark(folder, task, one, Some("stopped: the drain's time was up"));
            }
            break;
        }
        std::thread::sleep(LOOK);
    }
    end_all(me);
    let _ = std::fs::write(folder.join(DONE), "done\n");
}

/// Marks a command ended: its output copied, then its mark (written whole, then named).
fn mark(folder: &Path, task: &str, one: &mut Followed, why: Option<&str>) {
    one.ended = true;
    if let Some(output) = &one.output {
        copy_end(output, &folder.join(format!("{task}.output")));
    }
    let said = match (why, &one.exit) {
        (Some(why), _) => why.to_owned(),
        (None, Some(exit)) => exit.clone(),
        (None, None) if one.output.is_none() => "ended: its output was not found".to_owned(),
        (None, None) => "ended".to_owned(),
    };
    let partial = folder.join(format!("{task}.ended.part"));
    if std::fs::write(&partial, format!("{said}\n")).is_ok() {
        let _ = std::fs::rename(&partial, folder.join(format!("{task}.ended")));
    }
}

/// Copies a file, or its end past `COPIED_AT_MOST`.
fn copy_end(from: &Path, to: &Path) {
    let Ok(mut file) = std::fs::File::open(from) else { return };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    if size > COPIED_AT_MOST {
        let _ = file.seek(SeekFrom::Start(size - COPIED_AT_MOST));
    }
    if let Ok(mut out) = std::fs::File::create(to) {
        let _ = std::io::copy(&mut file.take(COPIED_AT_MOST), &mut out);
    }
}

/// Where a command's output is, by its task id: `<task>.output` in a `tasks` folder in the container's `/tmp`.
fn output_of(tmp: &Path, task: &str) -> Option<PathBuf> {
    let name = format!("{task}.output");
    let mut folders = vec![(tmp.to_owned(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() && depth < 6 {
                folders.push((path, depth + 1));
            } else if kind.is_file() && entry.file_name() == name.as_str() && folder.file_name().is_some_and(|f| f == "tasks") {
                return Some(path);
            }
        }
    }
    None
}

/// Reaps every child that has ended, and answers the harness's exit code if it is among them (1 when a signal ended
/// it), the others let go.
fn ended(harness: libc::pid_t) -> Option<i32> {
    let mut code = None;
    for (pid, status) in reaped() {
        if pid == harness {
            code = Some(if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 1 });
        }
    }
    code
}

/// Every child that has ended, reaped now, each with its wait status.
fn reaped() -> Vec<(libc::pid_t, libc::c_int)> {
    let mut reaped = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: waitpid with a status to fill, not blocking.
        let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
        if pid <= 0 {
            return reaped;
        }
        reaped.push((pid, status));
    }
}

/// The children the supervisor has to reap now, each with how it ended (`exit N`, or the signal that ended it).
fn reap() -> Vec<(libc::pid_t, String)> {
    let mut reaped_now = Vec::new();
    for (pid, status) in reaped() {
        let how = if libc::WIFEXITED(status) {
            format!("exit {}", libc::WEXITSTATUS(status))
        } else if libc::WIFSIGNALED(status) {
            format!("killed by signal {}", libc::WTERMSIG(status))
        } else {
            continue;
        };
        reaped_now.push((pid, how));
    }
    reaped_now
}

/// Every process below `me` (its children, theirs…), as `/proc` lists them.
fn descendants(me: libc::pid_t) -> Vec<libc::pid_t> {
    let mut parents: HashMap<libc::pid_t, libc::pid_t> = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<libc::pid_t>().ok()) else { continue };
        if let Some(parent) = parent_of(pid) {
            parents.insert(pid, parent);
        }
    }
    let below = |mut pid: libc::pid_t| {
        for _ in 0..64 {
            match parents.get(&pid) {
                Some(&parent) if parent == me => return true,
                Some(&parent) if parent > 1 => pid = parent,
                _ => return false,
            }
        }
        false
    };
    parents.keys().copied().filter(|&pid| pid != me && below(pid)).collect()
}

/// A process's parent, from `/proc/<pid>/stat` (its fourth field, after the name in brackets).
fn parent_of(pid: libc::pid_t) -> Option<libc::pid_t> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// Whether a process has a file open.
fn writes(pid: libc::pid_t, file: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return false };
    entries.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|target| target == file))
}

/// Ends every process below the supervisor: asked first, then killed.
fn end_all(me: libc::pid_t) {
    let signal = |sig: libc::c_int| {
        let left = descendants(me);
        for &pid in &left {
            // SAFETY: kill only sends a signal.
            unsafe { libc::kill(pid, sig) };
        }
        !left.is_empty()
    };
    if signal(libc::SIGTERM) {
        let until = Instant::now() + GRACE;
        while Instant::now() < until && !descendants(me).is_empty() {
            reap();
            std::thread::sleep(Duration::from_millis(100));
        }
        signal(libc::SIGKILL);
    }
    reap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drain_line_is_read_back_and_nothing_else_is() {
        let said = line(Path::new("/home/claude/tmp/rolled/3-0-1"), &["b1".into(), "b2".into()], 24.0);
        assert!(said.ends_with('\n'));
        let drain = drain_in(&said).unwrap();
        assert_eq!(drain.folder, Path::new("/home/claude/tmp/rolled/3-0-1"));
        assert_eq!(drain.tasks, ["b1", "b2"]);
        assert!(drain_in(r#"{"type":"user","message":{"content":"polybius_drain"}}"#).is_none());
        assert!(drain_in("polybius_drain").is_none());
    }

    #[test]
    fn a_drain_is_under_way_until_done_or_past_its_time() {
        let folders = std::env::temp_dir().join(format!("polybius-drains-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folders);
        let noted = |name: &str, ends_at: i64| {
            let noted = Noted { channel: 3, thread: None, keeper: Some(42), ends_at, commands: Vec::new(), since: 0 };
            note(&folders.join(name), &noted);
            noted
        };
        let running = noted("3-0-1", 2_000);
        noted("3-0-2", 500);
        noted("3-0-3", 2_000);
        std::fs::write(folders.join("3-0-3").join(DONE), "done\n").unwrap();
        assert_eq!(under_way(&folders, 1_000), vec![running]);
        let _ = std::fs::remove_dir_all(&folders);
    }

    #[test]
    fn a_process_s_parent_is_read_from_its_stat() {
        let me = std::process::id() as libc::pid_t;
        // SAFETY: getppid only reads.
        assert_eq!(parent_of(me), Some(unsafe { libc::getppid() }));
    }

    /// The supervisor itself, as the test program runs it (this test, named, in a process of its own).
    #[test]
    fn supervised_child() {
        let Ok(args) = std::env::var("POLYBIUS_TEST_SUPERVISE") else { return };
        let args: Vec<String> = serde_json::from_str(&args).unwrap();
        let _ = main(&args);
    }

    /// The zombies among `parent`'s children, as `/proc` lists them.
    fn zombies_of(parent: libc::pid_t) -> Vec<libc::pid_t> {
        let mut zombies = Vec::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<libc::pid_t>().ok()) else { continue };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
            // (After the command's name, in parentheses: its state, then its parent.)
            let Some((_, after)) = stat.rsplit_once(')') else { continue };
            let mut fields = after.split_whitespace();
            if fields.next() == Some("Z") && fields.next().and_then(|p| p.parse().ok()) == Some(parent) {
                zombies.push(pid);
            }
        }
        zombies
    }

    #[test]
    fn what_the_harness_leaves_behind_is_reaped_as_it_ends_and_its_exit_code_passed_on() {
        // A stand-in harness that leaves orphans behind (each ends at once, a child of the supervisor then), then
        // reads its input and exits with a code of its own.
        let harness = "for i in 1 2 3 4 5; do (sh -c 'exit 0' &); done; echo started; cat > /dev/null; exit 5";
        let args = serde_json::to_string(&["--", "sh", "-c", harness]).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut supervisor = Command::new(exe)
            .args(["drain::tests::supervised_child", "--exact", "--nocapture", "--test-threads=1"])
            .env("POLYBIUS_TEST_SUPERVISE", args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(supervisor.stdout.take().unwrap());
        let mut first = String::new();
        while !first.contains("started") {
            first.clear();
            if out.read_line(&mut first).unwrap() == 0 {
                break;
            }
        }
        assert!(first.contains("started"), "{first}");
        let me = supervisor.id() as libc::pid_t;
        // (Long enough for the orphans to end, and for the supervisor to look a few times.)
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(zombies_of(me), Vec::<libc::pid_t>::new(), "the orphans were reaped while the harness runs");
        drop(supervisor.stdin.take());
        let status = supervisor.wait().unwrap();
        assert_eq!(status.code(), Some(5), "the harness's own exit code");
    }

    #[test]
    fn a_drained_session_s_background_command_runs_on_and_is_marked_as_it_ends() {
        let tmp = std::env::temp_dir().join(format!("polybius-drain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // (Its output where Claude Code puts it: in a `tasks` folder in /tmp.)
        let tasks = tmp.join("claude/session/tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        let task = format!("t{}", std::process::id());
        let output = tasks.join(format!("{task}.output"));
        let folder = tmp.join("rolled");
        // A stand-in harness: it starts a command in the background, its output to that file, then reads its input.
        let harness = format!("(sleep 2; echo finished; exit 3) > '{}' 2>&1 & echo started; cat > /dev/null", output.display());
        let args = serde_json::to_string(&["--", "sh", "-c", &harness]).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut supervisor = Command::new(exe)
            .args(["drain::tests::supervised_child", "--exact", "--nocapture", "--test-threads=1"])
            .env("POLYBIUS_TEST_SUPERVISE", args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(supervisor.stdout.take().unwrap());
        let mut first = String::new();
        while !first.contains("started") {
            first.clear();
            if out.read_line(&mut first).unwrap() == 0 {
                break;
            }
        }
        assert!(first.contains("started"), "{first}");
        // The session rolls over: drained, the harness goes, the command runs on.
        let mut input = supervisor.stdin.take().unwrap();
        let drain =
            Drain { kind: DRAIN.into(), folder: folder.clone(), tasks: vec![task.clone()], hours: 1.0, tmp: Some(tmp.clone()) };
        input.write_all(format!("{}\n", serde_json::to_string(&drain).unwrap()).as_bytes()).unwrap();
        input.flush().unwrap();
        let started = Instant::now();
        let status = supervisor.wait().unwrap();
        assert!(status.success());
        assert!(started.elapsed() >= Duration::from_millis(800), "it waited for the command");
        assert_eq!(std::fs::read_to_string(folder.join(format!("{task}.output"))).unwrap(), "finished\n");
        assert_eq!(std::fs::read_to_string(folder.join(format!("{task}.ended"))).unwrap(), "exit 3\n");
        assert!(folder.join(DONE).is_file());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
