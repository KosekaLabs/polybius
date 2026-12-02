//! `polybius session-run -- HARNESS…`: what runs a resident session's harness in its container (see
//! `work::contained`). A small supervisor: the harness reads the server's input and writes its output as it would
//! alone, and the supervisor becomes the reaper of everything the harness starts (Linux's child subreaper: what the
//! harness leaves behind becomes its own child, rather than the container's first process's). It reaps each as it ends,
//! and once the harness ends, exits with its exit code.

use std::{process::Command, time::Duration};

/// How often the supervisor reaps what has ended.
const LOOK: Duration = Duration::from_millis(200);

/// `polybius session-run -- PROGRAM ARGS…`: see the module's notes.
pub fn main(args: &[String]) -> mabe::Result<()> {
    let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
    let Some((program, rest)) = args.split_first() else { mabe::bail!("Usage: polybius session-run -- PROGRAM ARGS…") };
    // (Everything the harness leaves behind becomes this process's child.)
    // SAFETY: prctl with these arguments only sets a flag of this process.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
    let harness = Command::new(program).args(rest).spawn()?;
    let pid = harness.id() as libc::pid_t;
    loop {
        // What ended below is reaped as it ends, the harness included: what the harness leaves behind (git's and
        // gpg-agent's detached children, a background command's processes) is this process's to reap, and an agent's
        // one session lives for days, so unreaped it would pile up as zombies until the user's processes run out.
        if let Some(code) = ended(pid) {
            std::process::exit(code);
        }
        std::thread::sleep(LOOK);
    }
}

/// Reaps every child that has ended, and answers the harness's exit code if it is among them (1 when a signal ended
/// it), the others let go.
fn ended(harness: libc::pid_t) -> Option<i32> {
    let mut code = None;
    loop {
        let mut status = 0;
        // SAFETY: waitpid with a status to fill, not blocking.
        let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
        if pid <= 0 {
            return code;
        }
        if pid == harness {
            code = Some(if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 1 });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::BufRead,
        process::{Command, Stdio},
        time::Duration,
    };

    use super::*;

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
            .args(["supervisor::tests::supervised_child", "--exact", "--nocapture", "--test-threads=1"])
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
        // Its input closed, the harness ends, and the supervisor with it.
        drop(supervisor.stdin.take());
        let status = supervisor.wait().unwrap();
        assert_eq!(status.code(), Some(5), "the harness's own exit code");
    }
}
