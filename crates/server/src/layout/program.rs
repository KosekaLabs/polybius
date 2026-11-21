//! The program's folder in the new layout (`~/.polybius`): the binary in `bin/`, its web client in `web/`, its
//! environment file `env` (which the binary reads itself, for what its environment does not set), its keys in `keys/`,
//! its logs in `logs/`, where it builds its updates in `build/`, its sockets and the build slot's lock in `run/`, the
//! build slot's programs in `build-slot/`, the admins' terminals in `terminals/`, and the file that marks it as one,
//! `polybius-home`.
//!
//! Which folder it is: `POLYBIUS_HOME`; else, for a binary in `<folder>/bin/` beside that mark, `<folder>`; else none (a
//! program not installed there, a development checkout's: the new layout then keeps it in the data folder, in
//! `.polybius`, so neither development nor the tests ever touch an installed one's).

use std::path::{Path, PathBuf};

/// The environment file's name in the program's folder.
pub const ENV: &str = "env";
/// The file that marks a folder as Polybius's program folder.
pub const MARK: &str = "polybius-home";
/// The program folder's name in the home folder, once installed.
pub const FOLDER: &str = ".polybius";
/// The data folder's name in the home folder, once installed.
pub const DATA: &str = "polybius";

/// The home folder of the user Polybius runs as, if it has one. Run as root (`sudo polybius admin grant`), the one
/// holding the program's folder (`~/.polybius`), not root's.
pub fn user_home() -> Option<PathBuf> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if !cfg!(test)
        && unsafe { libc::geteuid() } == 0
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

/// The program's folder a binary at `exe` is in: `<folder>` for `<folder>/bin/<binary>`, when `<folder>` is marked as
/// one.
pub fn home_of_binary(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let folder = bin.parent()?;
    (bin.file_name()? == "bin" && folder.join(MARK).is_file()).then(|| folder.to_owned())
}

/// The data folder when none is given: `~/polybius` once installed (a program's folder is given), else `./data`.
pub fn default_data() -> PathBuf {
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

/// Gives the process the variables of the program folder's environment file that its environment does not set already
/// (a command typed in a terminal, say, which has none of the service's), before anything reads them. Only for an
/// installed program (its folder given, see `home_given`).
pub fn load_env() {
    let Some(home) = home_given() else { return };
    for (name, value) in read_env(&home.join(ENV)) {
        if std::env::var_os(&name).is_none() {
            // SAFETY: called at the very start of `main`, before any other thread exists, so nothing reads the
            // environment meanwhile.
            unsafe { std::env::set_var(&name, &value) };
        }
    }
}

/// An environment file's text with some variables changed (`set`: each name with its new value, or none to remove it),
/// every other line kept as it is; a variable set that was not there is added at the end.
pub fn rewrite_env(text: &str, set: &[(&str, Option<String>)]) -> String {
    let mut out = String::new();
    let mut done: Vec<&str> = Vec::new();
    for line in text.lines() {
        let changed = env_line(line).and_then(|(name, _)| set.iter().find(|(n, _)| *n == name));
        match changed {
            Some((name, Some(value))) => {
                if !done.contains(name) {
                    out.push_str(&format!("{name}={value}\n"));
                    done.push(name);
                }
            }
            Some((_, None)) => {}
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (name, value) in set {
        if let Some(value) = value
            && !done.contains(name)
        {
            out.push_str(&format!("{name}={value}\n"));
        }
    }
    out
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
    fn environment_files_are_rewritten_line_by_line() {
        let text = "# Polybius\nPOLYBIUS_DATA=/old\nPOLYBIUS_WEB=/old/web\nPOLYBIUS_TERMINAL=1\n";
        let rewritten = rewrite_env(
            text,
            &[("POLYBIUS_DATA", Some("/new".into())), ("POLYBIUS_WEB", None), ("POLYBIUS_HOME", Some("/home".into()))],
        );
        assert_eq!(rewritten, "# Polybius\nPOLYBIUS_DATA=/new\nPOLYBIUS_TERMINAL=1\nPOLYBIUS_HOME=/home\n");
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
}
