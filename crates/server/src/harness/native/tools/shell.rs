//! The shell: `shell` runs a command with bash in the agent's container, and `shell_stop` stops one left running. No
//! command blocks the agent (see `bash_gate`): what is known to take long, or that the agent sends to the background,
//! starts there; anything else runs in the foreground under the agent's ceiling (the heads' setting, asked of the
//! server), and past it goes on in the background by itself. A command's output goes to a file of its own from its
//! start (`/tmp/polybius-agent/<session>/tasks/<id>.output`, where a head's Stop and Polybius's quiet note look for a
//! background command's output), so a command that goes to the background loses nothing. When one ends, the agent is
//! told, in its turn under way or in a turn of its own; the commands running are listed to Polybius as they change
//! (Claude Code's `background_tasks_changed`). The working folder carries from one command to the next.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use super::{Outcome, text_arg};

/// The most of a command's output given back, in bytes (its start and its end, beyond: never more is read of its file).
const MOST_OUTPUT: u64 = 30_000;
/// The most of its end told when a command left in the background ends, in bytes.
const MOST_TAIL: u64 = 2_000;

/// A command running in the background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub id: String,
    pub description: String,
    pub pid: i32,
    pub output: PathBuf,
}

/// What the shell tells the agent's loop as its background commands go: one ended (what the agent is told of it), or
/// the list changed.
#[derive(Debug, PartialEq, Eq)]
pub enum ShellNews {
    Ended(String),
    Changed,
}

/// The session's shell: where its commands' outputs go, the folder they run in, and those running in the background.
pub struct Shell {
    tasks: PathBuf,
    cwd: PathBuf,
    running: Arc<Mutex<Vec<Running>>>,
    news: UnboundedSender<ShellNews>,
}

/// Its quotation for bash (single quotes).
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// A command's output file, read only so far as is given back: whole if it holds at most `most` bytes, else its start
/// and its end (half of `most` each, read by seeking, never the rest), with how much was left out; and whether it was
/// cut.
fn head_and_tail(output: &Path, most: u64) -> (String, bool) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(output) else { return (String::new(), false) };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut read = |from: u64, count: u64| -> Vec<u8> {
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(from)).is_ok() {
            let _ = (&mut file).take(count).read_to_end(&mut bytes);
        }
        bytes
    };
    if len <= most {
        return (String::from_utf8_lossy(&read(0, most)).into_owned(), false);
    }
    let half = most / 2;
    let head = read(0, half);
    let tail = read(len - half, half);
    // (A character cut in two at either edge is left out.)
    let head = String::from_utf8_lossy(&head).trim_end_matches('\u{FFFD}').to_owned();
    let tail = String::from_utf8_lossy(&tail).trim_start_matches('\u{FFFD}').to_owned();
    (format!("{head}\n\n… ({} bytes left out) …\n\n{tail}", len - 2 * half), true)
}

/// The end of an output file (`MOST_TAIL` bytes at most, read by seeking), trimmed.
fn tail_of(output: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(output) else { return String::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(len.saturating_sub(MOST_TAIL))).is_ok() {
        let _ = file.take(MOST_TAIL).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).trim_start_matches('\u{FFFD}').trim().to_owned()
}

/// How a process ended, in words.
fn ended_with(status: Option<std::process::ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Some(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("signal {signal} (stopped)"),
            _ => "an end not known".into(),
        },
        None => "an end not known".into(),
    }
}

impl Shell {
    /// The shell of the session `session`, its commands starting in `cwd`.
    pub fn new(session: &str, tmp: &Path, cwd: PathBuf, news: UnboundedSender<ShellNews>) -> Shell {
        let tasks = tmp.join("polybius-agent").join(session).join("tasks");
        Shell { tasks, cwd, running: Arc::default(), news }
    }

    /// The folder its next command starts in.
    pub fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    /// The list of the commands running in the background, as it changes (for whoever reports it as it does).
    pub fn running_list(&self) -> Arc<Mutex<Vec<Running>>> {
        self.running.clone()
    }

    /// The commands running in the background.
    pub fn running(&self) -> Vec<Running> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// `shell`, its command run under `ceiling_ms` in the foreground (as `bash_gate::judge` says, from what it asks).
    /// Runs a command (`input`'s), in the foreground up to `ceiling_ms`. `unasked` says it runs only because it was
    /// judged to read and change nothing (in a mode that asks for the rest): git then reads no configuration from a
    /// bare repository it was not pointed at (`safe.bareRepository=explicit`), as one the agent wrote where it may
    /// write (in `/tmp`, say) could otherwise make a reading command run a program of its choosing (`core.fsmonitor`,
    /// a pager, a diff driver). A channel's own bare repository is still read with `--git-dir`.
    pub async fn bash(&mut self, input: &Value, ceiling_ms: u64, unasked: bool) -> Outcome {
        let command = match text_arg(input, "command") {
            Ok(command) => command,
            Err(e) => return Outcome::error(e),
        };
        let verdict = crate::bash_gate::judge(input, ceiling_ms);
        if let Err(e) = std::fs::create_dir_all(&self.tasks) {
            return Outcome::error(format!("The command's output has nowhere to go ({e})."));
        }
        let id = task_id();
        let output = self.tasks.join(format!("{id}.output"));
        let cwd_file = self.tasks.join(format!("{id}.cwd"));
        // (Where it ends up is kept for the next command, through a file its shell writes as it exits.)
        let script = format!(
            "trap 'pwd > \"$POLYBIUS_CWD_FILE\"' EXIT\ncd -- {} 2>/dev/null || cd {}\n{command}",
            quoted(&self.cwd),
            crate::work::view::WORKSPACE
        );
        let file = match std::fs::File::create(&output) {
            Ok(file) => file,
            Err(e) => return Outcome::error(format!("The command's output has nowhere to go ({e}).")),
        };
        let errors = match file.try_clone() {
            Ok(errors) => errors,
            Err(e) => return Outcome::error(format!("The command's output has nowhere to go ({e}).")),
        };
        let mut child = match tokio::process::Command::new("bash")
            .arg("-c")
            .arg(script)
            .env("POLYBIUS_CWD_FILE", &cwd_file)
            .envs(unasked.then(|| ("GIT_CONFIG_PARAMETERS", guarded_git_config())))
            .stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::from(errors))
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => return Outcome::error(format!("bash could not be started: {e}.")),
        };
        let pid = child.id().and_then(|p| i32::try_from(p).ok()).unwrap_or(0);
        let description = input["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).unwrap_or(&command);
        let description: String = description.chars().take(200).collect();
        let wait = match verdict {
            crate::bash_gate::Verdict::Ceiling(ms) => Some(Duration::from_millis(ms)),
            _ => None,
        };
        if let Some(wait) = wait
            && let Ok(status) = tokio::time::timeout(wait, child.wait()).await
        {
            let (said, cut) = head_and_tail(&output, MOST_OUTPUT);
            if let Some(cwd) = std::fs::read_to_string(&cwd_file).ok().map(|c| PathBuf::from(c.trim())).filter(|c| c.is_dir()) {
                self.cwd = cwd;
            }
            // (An output cut short is kept whole in its file, for the agent to read the rest.)
            let said = if cut {
                format!(
                    "{}\n\n(Its whole output is in {}: read it by parts with file_read, or search it with file_grep.)",
                    said.trim_end(),
                    output.display()
                )
            } else {
                let _ = std::fs::remove_file(&output);
                said.trim_end().to_owned()
            };
            let _ = std::fs::remove_file(&cwd_file);
            let status = status.ok();
            let failed = !status.is_some_and(|s| s.success());
            let text = match (said.is_empty(), failed) {
                (true, false) => "(It printed nothing.)".to_owned(),
                (true, true) => format!("(It printed nothing.) It ended with {}.", ended_with(status)),
                (false, false) => said,
                (false, true) => format!("{said}\n\nIt ended with {}.", ended_with(status)),
            };
            return Outcome { text, is_error: failed, images: Vec::new() };
        }
        // To the background: followed until it ends.
        let _ = std::fs::remove_file(&cwd_file);
        let running = Running { id: id.clone(), description: description.clone(), pid, output: output.clone() };
        self.running.lock().unwrap_or_else(PoisonError::into_inner).push(running);
        let _ = self.news.send(ShellNews::Changed);
        let (list, news) = (self.running.clone(), self.news.clone());
        let (followed, path) = (id.clone(), output.clone());
        tokio::spawn(async move {
            let status = child.wait().await.ok();
            list.lock().unwrap_or_else(PoisonError::into_inner).retain(|r| r.id != followed);
            let tail = tail_of(&path);
            let tail = if tail.is_empty() { "It printed nothing.".to_owned() } else { format!("Its last lines:\n{tail}") };
            let said = format!(
                "The command you left running in the background, task {followed} ({description}), ended with {}. Its \
                 output is in {}. {tail}",
                ended_with(status),
                path.display()
            );
            let _ = news.send(ShellNews::Ended(said));
            let _ = news.send(ShellNews::Changed);
        });
        let why = match verdict {
            crate::bash_gate::Verdict::Background(what) => format!("Polybius runs it in the background ({what})"),
            crate::bash_gate::Verdict::Pass => "It runs in the background, as you asked".to_owned(),
            crate::bash_gate::Verdict::Ceiling(ms) => {
                format!("It still ran after {} s, so it goes on in the background", ms.div_ceil(1000))
            }
        };
        Outcome::ok(format!(
            "{why}: task {id}. Its output is in {} as it comes. You are told when it ends: meanwhile, carry on and \
             answer whoever writes to you (stop it with shell_stop).",
            output.display()
        ))
    }

    /// `shell_stop`: stops a command running in the background, by its task's id (its whole process group).
    pub async fn kill(&self, input: &Value) -> Outcome {
        let id = match text_arg(input, "shell_id") {
            Ok(id) => id,
            Err(e) => return Outcome::error(e),
        };
        let Some(running) = self.running().into_iter().find(|r| r.id == id) else {
            return Outcome::error(format!("No command runs in the background as {id}."));
        };
        if running.pid <= 0 {
            return Outcome::error(format!("Task {id}'s process is not known."));
        }
        // SAFETY: kill has no preconditions; a negative pid names the command's own process group.
        unsafe { libc::kill(-running.pid, libc::SIGTERM) };
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !self.running().iter().any(|r| r.id == id) {
                return Outcome::ok(format!("Task {id} is stopped."));
            }
        }
        // SAFETY: as above.
        unsafe { libc::kill(-running.pid, libc::SIGKILL) };
        Outcome::ok(format!("Task {id} is stopped (killed)."))
    }
}

/// A new task's id.
pub fn task_id() -> String {
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    format!("b{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The git configuration a command run unasked is given (see `Shell::bash`), on top of any its environment holds.
fn guarded_git_config() -> String {
    let guard = "'safe.bareRepository'='explicit'";
    match std::env::var("GIT_CONFIG_PARAMETERS") {
        Ok(given) if !given.trim().is_empty() => format!("{given} {guard}"),
        _ => guard.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A command run only because it was judged to read alone finds no bare repository it was not pointed at, so a
    /// configuration planted in one (a program for git to run) is never read; one the agent was allowed or asked for
    /// runs as it is.
    #[tokio::test]
    async fn a_command_run_unasked_reads_no_planted_bare_repository() {
        let tmp = std::env::temp_dir().join(format!("polybius-native-bare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("work")).unwrap();
        let made = std::process::Command::new("git").args(["init", "--quiet", "--bare"]).arg(tmp.join("work/planted")).status();
        assert!(made.unwrap().success());
        let (news, _heard) = tokio::sync::mpsc::unbounded_channel();
        let mut shell = Shell::new("s2", &tmp, tmp.join("work/planted"), news);
        let found = json!({ "command": "git rev-parse --is-bare-repository" });
        let unasked = shell.bash(&found, 10_000, true).await;
        assert!(unasked.is_error || !unasked.text.contains("true"), "{}", unasked.text);
        let asked = shell.bash(&found, 10_000, false).await;
        assert!(asked.text.contains("true"), "{}", asked.text);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn commands_run_in_the_foreground_carry_their_folder_and_go_to_the_background_past_the_ceiling() {
        let tmp = std::env::temp_dir().join(format!("polybius-native-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("work/sub")).unwrap();
        let (news, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let mut shell = Shell::new("s1", &tmp, tmp.join("work"), news);
        let ran = shell.bash(&json!({ "command": "echo hi; cd sub" }), 10_000, false).await;
        assert_eq!((ran.text.as_str(), ran.is_error), ("hi", false));
        let here = shell.bash(&json!({ "command": "pwd" }), 10_000, false).await;
        assert_eq!(here.text, tmp.join("work/sub").display().to_string(), "the folder carries");
        let failed = shell.bash(&json!({ "command": "echo no >&2; exit 3" }), 10_000, false).await;
        assert!(failed.is_error && failed.text == "no\n\nIt ended with exit code 3.", "{}", failed.text);
        // Past the ceiling: in the background, told when it ends.
        let long = shell.bash(&json!({ "command": "sleep 0.3 && echo done", "timeout": 50 }), 10_000, false).await;
        assert!(long.text.contains("goes on in the background: task b"), "{}", long.text);
        assert_eq!(heard.recv().await, Some(ShellNews::Changed));
        assert_eq!(shell.running().len(), 1);
        let Some(ShellNews::Ended(said)) = heard.recv().await else { panic!() };
        assert!(said.contains("exit code 0") && said.contains("done"), "{said}");
        assert_eq!(heard.recv().await, Some(ShellNews::Changed));
        assert!(shell.running().is_empty());
        // Asked to the background, then stopped.
        let asked = shell.bash(&json!({ "command": "sleep 30", "run_in_background": true }), 10_000, false).await;
        assert!(asked.text.contains("as you asked"), "{}", asked.text);
        let id = shell.running()[0].id.clone();
        let output = shell.running()[0].output.clone();
        assert!(output.starts_with(tmp.join("polybius-agent/s1/tasks")));
        let killed = shell.kill(&json!({ "shell_id": id })).await;
        assert!(killed.text.contains("stopped"), "{}", killed.text);
        assert!(shell.kill(&json!({ "shell_id": "b0" })).await.is_error);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn long_outputs_keep_their_start_and_end_read_by_seeking() {
        let file = std::env::temp_dir().join(format!("polybius-native-output-{}", std::process::id()));
        std::fs::write(&file, format!("{}{}", "a".repeat(20_000), "b".repeat(20_000))).unwrap();
        let (kept, cut) = head_and_tail(&file, MOST_OUTPUT);
        assert!(cut && kept.starts_with("aaa") && kept.ends_with("bbb") && kept.contains("10000 bytes left out"));
        assert_eq!(tail_of(&file), "b".repeat(2000));
        std::fs::write(&file, "short").unwrap();
        assert_eq!(head_and_tail(&file, MOST_OUTPUT), ("short".to_owned(), false));
        let _ = std::fs::remove_file(&file);
    }
}
