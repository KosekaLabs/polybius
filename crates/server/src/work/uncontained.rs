//! Agents run without their containers (`POLYBIUS_AGENTS_UNCONTAINED`), in debug builds only. This is for the browser
//! test, which runs where bubblewrap cannot (a container without user namespaces), and whose agent is a stand-in for
//! its harness (`crates/web/tests/e2e/claude-stand-in.sh`), never a real one.
//!
//! The containers are built as always (`work::contained`, `work::jail`…). This reads a finished bubblewrap command and
//! runs its program directly instead. Every path the container would show is changed for the server's path bound
//! there: in its arguments (the JSON among them, such as Claude Code's `--mcp-config`), its environment and its folder.
//! What a container also does is not done: folders hidden or made empty, read only, a private `/tmp`, no namespace
//! shared. The program sees the whole server, as the server's user. A release build has none of this.

use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use serde_json::Value;

/// The variable that turns it on.
const VARIABLE: &str = "POLYBIUS_AGENTS_UNCONTAINED";

/// Whether agents run uncontained.
pub(crate) fn on() -> bool {
    std::env::var_os(VARIABLE).is_some_and(|v| !v.is_empty())
}

/// How many arguments each of bubblewrap's options takes, for those this reads; `None` for any other, which is refused
/// rather than guessed.
fn arity(option: &str) -> Option<usize> {
    Some(match option {
        "--bind" | "--ro-bind" | "--dev-bind" | "--bind-try" | "--ro-bind-try" | "--dev-bind-try" | "--symlink"
        | "--setenv" => 2,
        "--tmpfs" | "--remount-ro" | "--dev" | "--proc" | "--chdir" | "--unsetenv" | "--dir" | "--mqueue" => 1,
        "--clearenv" | "--unshare-all" | "--share-net" | "--unshare-net" | "--die-with-parent" | "--new-session"
        | "--as-pid-1" => 0,
        _ => return None,
    })
}

/// The container's paths and the server's paths they show.
#[derive(Debug, Default)]
struct Map {
    /// (In the container, on the server), in the order bound: a later bind of a folder over an earlier one.
    binds: Vec<(PathBuf, PathBuf)>,
    /// The links made in the container: (the link, what it points to, as written).
    links: Vec<(PathBuf, PathBuf)>,
}

impl Map {
    /// The server's path for the container's `inside`: through a link made there, else the deepest folder bound over it
    /// (the latest of equals). `None` when nothing of the server is shown there (a folder made empty, say).
    fn host(&self, inside: &Path) -> Option<PathBuf> {
        self.host_within(inside, 0)
    }

    fn host_within(&self, inside: &Path, links_followed: usize) -> Option<PathBuf> {
        if !inside.is_absolute() || links_followed > 8 {
            return None;
        }
        for (link, target) in self.links.iter().rev() {
            if let Ok(rest) = inside.strip_prefix(link) {
                let target = if target.is_absolute() {
                    target.clone()
                } else {
                    link.parent().unwrap_or(Path::new("/")).join(target)
                };
                return self.host_within(&joined(&target, rest), links_followed + 1);
            }
        }
        self.binds
            .iter()
            .enumerate()
            .filter(|(_, (container, _))| inside.starts_with(container))
            .max_by_key(|(i, (container, _))| (container.components().count(), *i))
            .map(|(_, (container, host))| joined(host, inside.strip_prefix(container).unwrap_or(Path::new(""))))
    }

    /// An argument or a value with the container's paths in it changed for the server's: a whole path, each of a list
    /// of them (`PATH`), or each of a JSON value's strings that is one. Anything else as it is.
    fn word(&self, word: &OsStr) -> OsString {
        let Some(text) = word.to_str() else { return word.to_owned() };
        if text.starts_with('/') {
            return text.split(':').map(|part| self.path_text(part)).collect::<Vec<_>>().join(":").into();
        }
        if (text.starts_with('{') || text.starts_with('['))
            && let Ok(mut value) = serde_json::from_str::<Value>(text)
        {
            self.json(&mut value);
            return value.to_string().into();
        }
        word.to_owned()
    }

    fn path_text(&self, text: &str) -> String {
        self.host(Path::new(text)).map_or_else(|| text.to_owned(), |host| host.to_string_lossy().into_owned())
    }

    fn json(&self, value: &mut Value) {
        match value {
            Value::String(text) if text.starts_with('/') => *text = self.word(OsStr::new(text)).to_string_lossy().into_owned(),
            Value::Array(items) => items.iter_mut().for_each(|item| self.json(item)),
            Value::Object(fields) => fields.values_mut().for_each(|field| self.json(field)),
            _ => {}
        }
    }
}

/// `base` with `rest` under it (`base` itself when `rest` is empty, never with a slash added).
fn joined(base: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { base.to_path_buf() } else { base.join(rest) }
}

/// The command a bubblewrap command (`nice -n N bwrap …` or `bwrap …`) runs, run directly: its program and arguments,
/// the environment the container would give it (`env -i`, so that a session kept through a restart, whose keeper
/// copies a command's program, arguments and folder, keeps it too) and its folder, each path changed for the server's
/// (see `Map`). Its input and outputs as a container's (`work::jail`): no input, the outputs piped, ended with it.
pub(crate) fn interpret(command: &tokio::process::Command) -> Result<tokio::process::Command, String> {
    let std = command.as_std();
    let mut words: Vec<OsString> =
        std::iter::once(std.get_program().to_owned()).chain(std.get_args().map(OsStr::to_owned)).collect();
    let nice = (Path::new(&words[0]).file_name() == Some(OsStr::new("nice")) && words.len() > 3 && words[1] == "-n")
        .then(|| words.drain(..3).nth(2))
        .flatten();
    // The container's environment, in bubblewrap's order: the server's own (as the command has it) unless cleared, and
    // what is set in it, whose paths are the container's.
    let mut env: Vec<(OsString, OsString, bool)> = std::env::vars_os().map(|(k, v)| (k, v, false)).collect();
    for (key, value) in std.get_envs() {
        env.retain(|(k, ..)| k != key);
        if let Some(value) = value {
            env.push((key.to_owned(), value.to_owned(), false));
        }
    }
    let mut map = Map::default();
    let mut folder = None;
    let mut at = 1;
    loop {
        let Some(option) = words.get(at).and_then(|w| w.to_str()).filter(|w| w.starts_with("--")) else { break };
        let count = arity(option).ok_or_else(|| format!("bubblewrap's option {option} is not read uncontained"))?;
        let given = words.get(at + 1..at + 1 + count).ok_or_else(|| format!("bubblewrap's {option} lacks its arguments"))?;
        match option {
            "--bind" | "--ro-bind" | "--dev-bind" | "--bind-try" | "--ro-bind-try" | "--dev-bind-try" => {
                map.binds.push((PathBuf::from(&given[1]), PathBuf::from(&given[0])));
            }
            "--symlink" => map.links.push((PathBuf::from(&given[1]), PathBuf::from(&given[0]))),
            "--setenv" => {
                env.retain(|(k, ..)| *k != given[0]);
                env.push((given[0].clone(), given[1].clone(), true));
            }
            "--unsetenv" => env.retain(|(k, ..)| *k != given[0]),
            "--clearenv" => env.clear(),
            "--chdir" => folder = Some(PathBuf::from(&given[0])),
            _ => {}
        }
        at += 1 + count;
    }
    let program = words.get(at).ok_or("the bubblewrap command runs no program")?;
    let mut run = tokio::process::Command::new(super::system_program("env"));
    run.arg("-i");
    for (key, value, inside) in &env {
        let value = if *inside { map.word(value) } else { value.clone() };
        let mut pair = key.clone();
        pair.push("=");
        pair.push(value);
        // (A key `env` would take for its own option, or one with `=` in it, cannot be given so: none is ever set.)
        if !key.as_bytes().contains(&b'=') && !key.as_bytes().starts_with(b"-") {
            run.arg(pair);
        }
    }
    if let Some(level) = nice {
        run.arg(super::system_program("nice")).arg("-n").arg(level);
    }
    run.arg(map.word(program)).args(words[at + 1..].iter().map(|w| map.word(w)));
    let folder = folder.and_then(|f| map.host(&f)).filter(|f| f.is_dir()).unwrap_or_else(std::env::temp_dir);
    run.current_dir(folder);
    run.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    crate::processes::hold_to_little(&mut run);
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(command: &tokio::process::Command) -> Vec<String> {
        command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// A session's container read back: its program, its arguments (the JSON among them), its environment and its
    /// folder on the server's paths, through binds (the deepest, the latest of equals) and a relative link.
    #[test]
    fn a_container_is_run_on_the_servers_paths() {
        let folder = std::env::temp_dir();
        let mut command = tokio::process::Command::new("nice");
        command.args(["-n", "10", "/usr/bin/bwrap", "--ro-bind", "/usr", "/usr", "--tmpfs", "/workspace"]);
        command.args(["--bind", "/srv/w/copies/site", "/workspace/site", "--remount-ro", "/workspace"]);
        command.args(["--bind", "/srv/w/old", "/home/ada", "--bind", "/srv/w/home", "/home/ada"]);
        command.args(["--ro-bind", "/srv/bin/polybius", "/opt/polybius/polybius"]);
        command.args(["--bind", "/srv/w/sockets", "/run/polybius/sockets"]);
        command.args(["--symlink", "sockets/s1.sock", "/run/polybius/workspace.sock"]);
        command.arg("--chdir").arg(&folder);
        command.arg("--bind").arg(&folder).arg(&folder);
        command.args(["--unshare-all", "--share-net", "--die-with-parent", "--new-session", "--clearenv"]);
        command.args(["--setenv", "HOME", "/home/ada", "--setenv", "PATH", "/opt/polybius/x:/usr/bin"]);
        command.args(["--setenv", "LANG", "C.UTF-8", "/opt/polybius/polybius", "session-run", "--", "claude"]);
        command.arg(r#"{"mcpServers":{"w":{"command":"/opt/polybius/polybius","args":["mcp-workspace","/run/polybius/workspace.sock"]}}}"#);
        command.args(["--add-dir", "/workspace/site/src", "/elsewhere"]);
        let run = interpret(&command).unwrap();
        assert_eq!(run.as_std().get_program().to_string_lossy(), super::super::system_program("env"));
        let said = words(&run);
        let env: Vec<&str> = said.iter().take_while(|w| *w != &super::super::system_program("nice")).map(String::as_str).collect();
        assert_eq!(env, ["-i", "HOME=/srv/w/home", "PATH=/opt/polybius/x:/usr/bin", "LANG=C.UTF-8"]);
        let after: Vec<&str> = said[env.len()..].iter().map(String::as_str).collect();
        assert_eq!(after[1..3], ["-n", "10"]);
        assert_eq!(after[3..7], ["/srv/bin/polybius", "session-run", "--", "claude"]);
        let mcp: Value = serde_json::from_str(after[7]).unwrap();
        assert_eq!(mcp["mcpServers"]["w"]["command"], "/srv/bin/polybius");
        assert_eq!(mcp["mcpServers"]["w"]["args"][1], "/srv/w/sockets/s1.sock");
        assert_eq!(after[8..], ["--add-dir", "/srv/w/copies/site/src", "/elsewhere"]);
        assert_eq!(run.as_std().get_current_dir(), Some(folder.as_path()));
    }

    /// An option it does not know, or a command that runs nothing, is refused rather than guessed; a folder that shows
    /// nothing of the server's runs it in the system's temporary folder.
    #[test]
    fn what_it_cannot_read_is_refused() {
        let mut unknown = tokio::process::Command::new("/usr/bin/bwrap");
        unknown.args(["--cap-add", "ALL", "/bin/true"]);
        assert!(interpret(&unknown).unwrap_err().contains("--cap-add"));
        let mut nothing = tokio::process::Command::new("/usr/bin/bwrap");
        nothing.args(["--bind", "/a", "/b"]);
        assert!(interpret(&nothing).is_err());
        let mut empty = tokio::process::Command::new("/usr/bin/bwrap");
        empty.args(["--tmpfs", "/workspace", "--chdir", "/workspace", "/bin/true"]);
        assert_eq!(interpret(&empty).unwrap().as_std().get_current_dir(), Some(std::env::temp_dir().as_path()));
    }
}
