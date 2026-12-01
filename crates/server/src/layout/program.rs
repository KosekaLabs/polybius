//! The installation: where Polybius keeps each kind of thing on the machine, from one record, the mark in its program's
//! folder (`polybius-home`).
//!
//! Installed by `polybius install`, the mark says where each of six roots is (`Install`, as JSON): the program (its
//! binary in `bin/`, its web client in `web/`, the build slot's programs in `build-slot/`, the tools in `tools/`), its
//! settings (the environment file `env`, which the binary reads itself for what its environment does not set), the
//! data (its keys in `keys/`, the admins' terminals in `terminals/` and the update's record beside the workspaces),
//! the caches (where it builds its updates, `build/`, its models and its browser), the logs and the sockets (with the
//! build slot's lock). Every path comes from it, so an installation under a prefix of its own (`/tmp/pfx/opt/polybius`
//! and so on) works as the real one does.
//!
//! A program folder whose mark is empty (as one made before the mark said more is) keeps all six in itself: its
//! settings, keys, terminals, update record and caches in it, its logs in `logs/`, its sockets in `run/` (see
//! `Roots::single`).
//!
//! Which folder is the program's: `POLYBIUS_HOME`; else, for a binary in `<folder>/bin/` beside that mark, `<folder>`;
//! else none (a program not installed there, a development checkout's: the layout then keeps it all in the data folder,
//! in `.polybius`, so neither development nor the tests ever touch an installed one's).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The environment file's name in the settings' folder.
pub const ENV: &str = "env";
/// The file that marks a folder as Polybius's program folder, and says where the installation's other roots are.
pub const MARK: &str = "polybius-home";
/// The program folder's name in the home folder, once installed.
pub const FOLDER: &str = ".polybius";
/// The data folder's name in the home folder, once installed.
pub const DATA: &str = "polybius";

/// Where an installation keeps each kind of thing (its mark, as JSON): six roots and the user it runs as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    /// The program: `bin/`, `web/`, `build-slot/`, `tools/`, and this mark (`/opt/polybius`).
    pub program: PathBuf,
    /// The settings: `env` (`/etc/polybius`).
    pub config: PathBuf,
    /// The data: the workspaces, the accounts, the keys, the terminals, the update's record (`/var/lib/polybius`).
    pub data: PathBuf,
    /// The caches: the updates' builds, the models, the browser (`/var/cache/polybius`).
    pub cache: PathBuf,
    /// The logs: the last update's (`/var/log/polybius`).
    pub logs: PathBuf,
    /// The sockets and the build slot's lock (`/run/polybius`).
    pub run: PathBuf,
    /// The user the server runs as, if the installation names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// Where the program's things are, in the folders that hold them (see the module's notes): the installation's roots,
/// as the layout uses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// The program's folder.
    pub program: PathBuf,
    /// The settings' folder (`env`).
    pub config: PathBuf,
    /// Whether these are an installation's six roots (its own state, `keys/`, `terminals/` and `update.json`, then in
    /// its data folder), not one folder's that keeps everything (that state in the program's folder).
    pub installed: bool,
    /// The caches' folder (`build/`, `models/`, `browser/`).
    pub cache: PathBuf,
    /// The logs' folder (`update.log`).
    pub logs: PathBuf,
    /// The sockets' folder (`polybius.sock`, `agent/`, `jobs/`, `build.lock`).
    pub run: PathBuf,
}

impl Roots {
    /// The roots of a program's folder that keeps them all (an empty mark's, a development checkout's): settings, state
    /// and caches in it, logs in `logs/`, sockets in `run/`.
    pub fn single(program: impl Into<PathBuf>) -> Self {
        let program = program.into();
        Roots {
            config: program.clone(),
            installed: false,
            cache: program.clone(),
            logs: program.join("logs"),
            run: program.join("run"),
            program,
        }
    }

    /// The roots an installation's mark gives (its state in its data folder).
    pub fn of(install: &Install) -> Self {
        Roots {
            program: install.program.clone(),
            config: install.config.clone(),
            installed: true,
            cache: install.cache.clone(),
            logs: install.logs.clone(),
            run: install.run.clone(),
        }
    }

    /// The roots of the program's folder `program`, as its mark says: six of their own if it says so, else all in it.
    pub fn at(program: &Path) -> Self {
        match read_mark(program) {
            Some(install) => Roots::of(&install),
            None => Roots::single(program),
        }
    }
}

/// What the mark in the program's folder `program` says, if it says more than that the folder is the program's (an
/// empty mark, or one from before, says nothing more): the installation's roots.
pub fn read_mark(program: &Path) -> Option<Install> {
    let bytes = std::fs::read(program.join(MARK)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes the mark in the installation's program folder (a temporary file beside it first, then renamed over it).
#[cfg(test)]
pub fn write_mark(install: &Install) -> std::io::Result<()> {
    let part = install.program.join(format!(".{MARK}.part"));
    std::fs::write(&part, serde_json::to_vec_pretty(install).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, install.program.join(MARK))
}

/// The home folder of the user Polybius runs as, if it has one. Run as root (`sudo polybius admin grant`), the one
/// holding the program's folder (`~/.polybius`), not root's.
pub fn user_home() -> Option<PathBuf> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if !cfg!(test)
        && unsafe { libc::geteuid() } == 0
        && installation().is_none()
        && let Some(home) = home_given().and_then(|folder| folder.parent().map(Path::to_path_buf))
    {
        return Some(home);
    }
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The program's folder, if one is given: `POLYBIUS_HOME`, else the folder holding the binary's `bin/` when it is marked
/// as the program's folder (see the module's notes).
pub fn home_given() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    if let Some(given) = std::env::var_os("POLYBIUS_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(given));
    }
    let exe = std::env::current_exe().ok()?;
    home_of_binary(&exe)
}

/// The installation's roots, if the program's folder is given (see `home_given`): as its mark says.
pub fn roots_given() -> Option<Roots> {
    home_given().map(|program| Roots::at(&program))
}

/// The installation, if the program's folder is given and its mark says where its six roots are.
pub fn installation() -> Option<Install> {
    home_given().and_then(|program| read_mark(&program))
}

/// The program's folder a binary at `exe` is in: `<folder>` for `<folder>/bin/<binary>`, when `<folder>` is marked as
/// one.
pub fn home_of_binary(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let folder = bin.parent()?;
    (bin.file_name()? == "bin" && folder.join(MARK).is_file()).then(|| folder.to_owned())
}

/// The data folder when none is given: the installation's (its mark says where), else `~/polybius` for a program's
/// folder whose mark says nothing more, else `./data`.
pub fn default_data() -> PathBuf {
    if let Some(install) = installation() {
        return install.data;
    }
    match (home_given(), user_home()) {
        (Some(_), Some(home)) => home.join(DATA),
        _ => PathBuf::from(super::DEFAULT_DATA),
    }
}

/// Reads an environment file (systemd's `EnvironmentFile=`: `NAME=value` lines, `#` and `;` comment lines, a value in
/// quotes taken without them), each variable with its value, in order.
pub fn read_env(path: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path).map(|text| parse_env(&text)).unwrap_or_default()
}

/// The variables of an environment file's text (see `read_env`).
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(env_line).collect()
}

/// One line of an environment file, if it sets a variable.
fn env_line(line: &str) -> Option<(String, String)> {
    let line = line.trim_start();
    if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let value = value.trim();
    let unquoted = [('"', '"'), ('\'', '\'')]
        .iter()
        .find_map(|(open, close)| value.strip_prefix(*open)?.strip_suffix(*close))
        .unwrap_or(value);
    Some((name.to_owned(), unquoted.to_owned()))
}

/// Gives the process the variables of the installation's environment file (in its settings' folder) that its
/// environment does not set already (a command typed in a terminal, say, which has none of the service's), before
/// anything reads them. Only for an installed program (its folder given, see `home_given`).
pub fn load_env() {
    let Some(roots) = roots_given() else { return };
    for (name, value) in read_env(&roots.config.join(ENV)) {
        if std::env::var_os(&name).is_none() {
            // SAFETY: called at the very start of `main`, before any other thread exists, so nothing reads the
            // environment meanwhile.
            unsafe { std::env::set_var(&name, &value) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_files_are_read_as_systemd_reads_them() {
        let text = "# Polybius\nPOLYBIUS_DATA=/home/ada/polybius-data\n; old\n  POLYBIUS_TERMINAL=1 # on\n\
                    POLYBIUS_URL=\"https://example.net\"\nBAD NAME=x\nnot a line\nPOLYBIUS_EMPTY=\n";
        assert_eq!(
            parse_env(text),
            vec![
                ("POLYBIUS_DATA".to_owned(), "/home/ada/polybius-data".to_owned()),
                ("POLYBIUS_TERMINAL".to_owned(), "1 # on".to_owned()),
                ("POLYBIUS_URL".to_owned(), "https://example.net".to_owned()),
                ("POLYBIUS_EMPTY".to_owned(), String::new()),
            ]
        );
    }

    #[test]
    fn a_binary_in_a_marked_folder_names_it() {
        let root = std::env::temp_dir().join(format!("polybius-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        assert_eq!(home_of_binary(&root.join("bin/polybius")), None, "not marked");
        std::fs::write(root.join(MARK), b"").unwrap();
        assert_eq!(home_of_binary(&root.join("bin/polybius")), Some(root.clone()));
        assert_eq!(home_of_binary(&root.join("polybius")), None, "not in bin");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_mark_says_where_the_roots_are() {
        let root = std::env::temp_dir().join(format!("polybius-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let program = root.join("opt/polybius");
        std::fs::create_dir_all(&program).unwrap();
        // No mark, or an empty one (as made before it said more): everything in the program's folder.
        let single = Roots::single(&program);
        assert_eq!(Roots::at(&program), single);
        std::fs::write(program.join(MARK), b"").unwrap();
        assert_eq!(Roots::at(&program), single);
        assert_eq!(
            (single.config.as_path(), single.cache.as_path(), single.logs.clone(), single.run.clone()),
            (program.as_path(), program.as_path(), program.join("logs"), program.join("run"))
        );
        assert!(!single.installed && read_mark(&program).is_none());
        // A JSON mark: six roots of their own, under any prefix, its state in its data folder.
        let install = Install {
            program: program.clone(),
            config: root.join("etc/polybius"),
            data: root.join("var/lib/polybius"),
            cache: root.join("var/cache/polybius"),
            logs: root.join("var/log/polybius"),
            run: root.join("run/polybius"),
            user: Some("polybius".into()),
        };
        write_mark(&install).unwrap();
        assert_eq!(read_mark(&program), Some(install.clone()));
        let roots = Roots::at(&program);
        assert!(roots.installed);
        assert_eq!((roots.config, roots.cache, roots.logs, roots.run), (install.config, install.cache, install.logs, install.run));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
