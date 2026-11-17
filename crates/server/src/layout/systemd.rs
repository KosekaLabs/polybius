//! The server's systemd user unit, rewritten once by the move to the new layout (see `migrate`): its `ExecStart=` runs
//! the program from its folder (`%h/.polybius/bin/polybius serve`), its `EnvironmentFile=` is the program folder's `env`,
//! and the other old paths it names (in `ReadWritePaths=`, `WorkingDirectory=`…) are the new ones. The original is
//! kept beside it as `<unit>.before-layout`, and systemd reloads its units.

use std::path::{Path, PathBuf};

/// The folder of the user's own systemd units: `$XDG_CONFIG_HOME/systemd/user`, else `~/.config/systemd/user`.
pub fn units_folder(home: &Path) -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").filter(|c| !c.is_empty()).map(PathBuf::from);
    config.unwrap_or_else(|| home.join(".config")).join("systemd").join("user")
}

/// A unit's path as written there, with `%h` (the user's home) put in.
fn expanded(value: &str, home: &Path) -> PathBuf {
    let value = value.trim().trim_start_matches(['-', '@', ':', '+', '!']);
    let first = value.split_whitespace().next().unwrap_or_default();
    PathBuf::from(first.replace("%h", &home.to_string_lossy()))
}

/// The service in `folder` that runs Polybius from `program` (its `ExecStart=` names it, or a link to it), or reads the
/// environment file `environment` (its `EnvironmentFile=`), if there is one; the first by name if several do.
pub fn find(folder: &Path, home: &Path, program: Option<&Path>, environment: &Path) -> Option<PathBuf> {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let program = program.map(real);
    let environment = real(environment);
    let mut units: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "service") && p.is_file())
        .collect();
    units.sort();
    units.into_iter().find(|unit| {
        let text = std::fs::read_to_string(unit).unwrap_or_default();
        text.lines().filter_map(|line| line.trim().split_once('=')).any(|(key, value)| match key.trim() {
            "ExecStart" => program.as_ref().is_some_and(|p| real(&expanded(value, home)) == *p),
            "EnvironmentFile" => real(&expanded(value, home)) == environment,
            _ => false,
        })
    })
}

/// How a path is written in a unit: from `%h` when it is in the user's home.
pub fn written(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(inside) => format!("%h/{}", inside.display()),
        Err(_) => path.display().to_string(),
    }
}

/// A unit's text rewritten for the new layout: `ExecStart=` is `exec`, an `EnvironmentFile=` naming the old one
/// (`old_environment`) names `environment` (an optional one stays optional), and each old path in the other lines (each
/// pair of `moved`, the old written from `%h` or in full) is the new one. The rest is kept as it is.
pub fn rewrite(
    text: &str,
    home: &Path,
    exec: &str,
    old_environment: &Path,
    environment: &str,
    moved: &[(PathBuf, PathBuf)],
) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let rewritten = if trimmed.starts_with("ExecStart=") {
            format!("ExecStart={exec}")
        } else if let Some(value) = trimmed.strip_prefix("EnvironmentFile=")
            && expanded(value, home) == old_environment
        {
            let optional = if value.trim_start().starts_with('-') { "-" } else { "" };
            format!("EnvironmentFile={optional}{environment}")
        } else {
            let mut line = line.to_owned();
            // (Longest first, so a path inside another is put in before the one holding it.)
            let mut moved: Vec<&(PathBuf, PathBuf)> = moved.iter().collect();
            moved.sort_by_key(|(old, _)| std::cmp::Reverse(old.as_os_str().len()));
            for (old, new) in moved {
                for (from, to) in
                    [(written(old, home), written(new, home)), (old.display().to_string(), new.display().to_string())]
                {
                    line = replace_path(&line, &from, &to);
                }
            }
            line
        };
        out.push_str(&rewritten);
        out.push('\n');
    }
    out
}

/// `text` with the path `from` put as `to` wherever it stands whole (followed by nothing, a separator or a slash).
fn replace_path(text: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(from) {
        let after = &rest[at + from.len()..];
        let whole = after.chars().next().is_none_or(|c| c == '/' || c.is_whitespace() || c == ':' || c == '"');
        out.push_str(&rest[..at]);
        out.push_str(if whole { to } else { from });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// What in a unit may keep the program from writing in its new folders (its home protected, writes allowed only in
/// some paths), as a note for the admin, if anything.
pub fn sandboxed(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| ["ProtectHome=", "ReadWritePaths=", "ProtectSystem=strict"].iter().any(|k| l.starts_with(k)))
        .collect();
    (!lines.is_empty()).then(|| lines.join(", "))
}

/// Tells systemd to read its user units again (`systemctl --user daemon-reload`).
pub fn reload() -> Result<(), String> {
    let output = std::process::Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("systemctl could not run: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("systemctl --user daemon-reload failed: {}", String::from_utf8_lossy(&output.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_program_from_its_folder() {
        let home = Path::new("/home/ada");
        let unit = "[Unit]\nDescription=Polybius\n\n[Service]\nExecStart=%h/polybius-release/polybius\n\
                    EnvironmentFile=%h/polybius-data/env\nWorkingDirectory=/home/ada/polybius-data\n\
                    ReadWritePaths=%h/polybius-data %h/polybius-data-old %h/polybius-build\nRestart=on-failure\n";
        let moved = [
            (PathBuf::from("/home/ada/polybius-data"), PathBuf::from("/home/ada/polybius")),
            (PathBuf::from("/home/ada/polybius-build"), PathBuf::from("/home/ada/.polybius/build")),
        ];
        let rewritten = rewrite(
            unit,
            home,
            "%h/.polybius/bin/polybius serve",
            Path::new("/home/ada/polybius-data/env"),
            "%h/.polybius/env",
            &moved,
        );
        assert_eq!(
            rewritten,
            "[Unit]\nDescription=Polybius\n\n[Service]\nExecStart=%h/.polybius/bin/polybius serve\n\
             EnvironmentFile=%h/.polybius/env\nWorkingDirectory=/home/ada/polybius\n\
             ReadWritePaths=%h/polybius %h/polybius-data-old %h/.polybius/build\nRestart=on-failure\n"
        );
        assert!(sandboxed(unit).unwrap().contains("ReadWritePaths="));
        assert_eq!(sandboxed("[Service]\nExecStart=x\n"), None);
    }

    #[test]
    fn the_unit_that_runs_polybius_is_found() {
        let root = std::env::temp_dir().join(format!("polybius-systemd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, folder) = (root.join("home"), root.join("home/.config/systemd/user"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(home.join("polybius-release")).unwrap();
        std::fs::write(home.join("polybius-release/polybius"), b"").unwrap();
        std::fs::write(folder.join("other.service"), "[Service]\nExecStart=/usr/bin/true\n").unwrap();
        std::fs::write(folder.join("polybius.service"), "[Service]\nExecStart=%h/polybius-release/polybius\n").unwrap();
        let program = home.join("polybius-release/polybius");
        let environment = home.join("polybius-data/env");
        assert_eq!(find(&folder, &home, Some(&program), &environment), Some(folder.join("polybius.service")));
        assert_eq!(find(&folder, &home, Some(&home.join("elsewhere")), &environment), None);
        std::fs::write(folder.join("polybius.service"), "[Service]\nEnvironmentFile=-%h/polybius-data/env\n").unwrap();
        assert_eq!(find(&folder, &home, None, &environment), Some(folder.join("polybius.service")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
