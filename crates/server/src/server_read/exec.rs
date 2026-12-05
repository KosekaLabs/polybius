//! Running one of `server_run`'s programs: directly (no shell), in its own process group, with a clean environment,
//! nothing on its input, at the lowest priority, for a limited time and up to a limited output. Past either limit the
//! whole group is killed and what came so far is kept, with a word that it was cut.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::io::AsyncReadExt;

/// What a program did: its exit code (none if it was killed), what it wrote (cut to the limit, in its own words), and
/// whether it was cut short by the time limit or the output's.
#[derive(Debug, Default)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub cut: bool,
}

/// What to run: the program's path, its arguments, its environment (whole: nothing else is passed on) and how long and
/// how much it may take.
pub struct Run<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(String, OsString)],
    pub time: Duration,
    pub cap: usize,
}

/// The system's folders a program is found in (never a folder of the home, or one an agent may write).
const SYSTEM_PATH: [&str; 7] = ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin", "/snap/bin"];

/// The system's folders for programs, as a `PATH`.
pub fn system_path() -> String {
    SYSTEM_PATH.join(":")
}

/// Where the program `name` is, in the system's folders.
pub fn find_program(name: &str) -> Option<PathBuf> {
    SYSTEM_PATH.iter().map(|dir| Path::new(dir).join(name)).find(|p| p.is_file())
}

/// Kills the process group `group`.
fn kill_group(group: Option<u32>) {
    if let Some(group) = group.and_then(|g| i32::try_from(g).ok()) {
        // SAFETY: killpg only sends a signal to the process group the program was started as the leader of.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
}

/// Runs `run` (see the module's notes).
pub async fn execute(run: Run<'_>) -> Result<Ran, String> {
    let mut command = tokio::process::Command::new(run.program);
    // (Run for agents, outside the jail: held to locking little memory, as the jail is.)
    crate::processes::hold_to_little(&mut command);
    command
        .args(run.args)
        .env_clear()
        .envs(run.env.iter().map(|(k, v)| (k, v)))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| format!("{} could not be started: {e}", run.program.display()))?;
    let group = child.id();
    if let Some(group) = group {
        // SAFETY: setpriority only lowers the priority of the group just started (its leader's id is the group's).
        unsafe { libc::setpriority(libc::PRIO_PGRP, group, 19) };
    }
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        kill_group(group);
        return Err("The program's output could not be read.".into());
    };
    let mut ran = Ran::default();
    let deadline = tokio::time::Instant::now() + run.time;
    let (mut out_done, mut err_done) = (false, false);
    let (mut out_buf, mut err_buf) = ([0u8; 8192], [0u8; 8192]);
    while !(out_done && err_done) {
        tokio::select! {
            read = out.read(&mut out_buf), if !out_done => match read {
                Ok(0) | Err(_) => out_done = true,
                Ok(n) => ran.stdout.extend_from_slice(&out_buf[..n]),
            },
            read = err.read(&mut err_buf), if !err_done => match read {
                Ok(0) | Err(_) => err_done = true,
                Ok(n) => ran.stderr.extend_from_slice(&err_buf[..n]),
            },
            () = tokio::time::sleep_until(deadline) => {
                ran.timed_out = true;
                break;
            }
        }
        if ran.stdout.len() + ran.stderr.len() > run.cap {
            ran.cut = true;
            break;
        }
    }
    if ran.timed_out || ran.cut {
        kill_group(group);
    }
    // What it wrote to its errors comes first in the limit's count, then its output.
    if ran.stdout.len() + ran.stderr.len() > run.cap {
        ran.cut = true;
        ran.stderr.truncate(run.cap / 4);
        ran.stdout.truncate(run.cap.saturating_sub(ran.stderr.len()));
    }
    // (It ends now, or soon after its group was killed.)
    match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) => ran.code = if ran.timed_out || ran.cut { None } else { status.code() },
        _ => {
            kill_group(group);
            let _ = child.kill().await;
        }
    }
    Ok(ran)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Vec<(String, OsString)> {
        vec![("PATH".to_owned(), system_path().into())]
    }

    #[tokio::test]
    async fn a_program_runs_with_only_what_it_is_given() {
        let printenv = find_program("printenv").expect("printenv");
        let args = [OsString::from("HOME")];
        let ran = execute(Run { program: &printenv, args: &args, env: &env(), time: Duration::from_secs(10), cap: 1000 })
            .await
            .unwrap();
        // Nothing of the server's own environment reaches it.
        assert_eq!(ran.code, Some(1));
        assert!(ran.stdout.is_empty());
        let ls = find_program("ls").unwrap();
        let args = [OsString::from("/definitely/not/here")];
        let ran =
            execute(Run { program: &ls, args: &args, env: &env(), time: Duration::from_secs(10), cap: 1000 }).await.unwrap();
        assert_ne!(ran.code, Some(0));
        assert!(String::from_utf8_lossy(&ran.stderr).contains("not/here"));
        assert!(find_program("no-such-program-here").is_none());
    }

    #[tokio::test]
    async fn a_program_is_stopped_at_its_time_limit() {
        let sleep = find_program("sleep").unwrap();
        let args = [OsString::from("30")];
        let started = std::time::Instant::now();
        let ran = execute(Run { program: &sleep, args: &args, env: &env(), time: Duration::from_millis(300), cap: 1000 })
            .await
            .unwrap();
        assert!(ran.timed_out && ran.code.is_none());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn its_output_is_cut_at_the_limit() {
        let yes = find_program("yes").unwrap();
        let started = std::time::Instant::now();
        let ran =
            execute(Run { program: &yes, args: &[], env: &env(), time: Duration::from_secs(20), cap: 10_000 }).await.unwrap();
        assert!(ran.cut && !ran.timed_out && ran.code.is_none());
        assert!(ran.stdout.len() + ran.stderr.len() <= 10_000, "{}", ran.stdout.len());
        assert!(ran.stdout.starts_with(b"y\ny\n"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
