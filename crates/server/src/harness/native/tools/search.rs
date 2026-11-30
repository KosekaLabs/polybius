//! Finding files: `Glob` (by name) and `Grep` (by what they hold, a regular expression). Both walk a folder without
//! following links, and leave out what is never worth searching (`.git`, `node_modules`, `target`) unless they start
//! in it.

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use super::{Outcome, text_arg};

/// The folders left out of a walk.
const SKIPPED: [&str; 3] = [".git", "node_modules", "target"];
/// The most entries a walk looks at, and the most files Glob gives.
const MOST_SEEN: usize = 200_000;
const MOST_FOUND: usize = 200;
/// The largest file Grep reads.
const LARGEST: u64 = 10 * 1024 * 1024;
/// How many lines (or files) Grep gives unless asked for another number.
const HEAD: usize = 250;

/// A glob as a regular expression on a path relative to where the search starts: `**/` any folders (none too), `**`
/// anything, `*` and `?` within a name, `{a,b}` either, `[…]` a class. A pattern without `/` matches a name at any
/// depth.
pub fn glob_regex(pattern: &str) -> Result<Regex, String> {
    let anywhere = !pattern.contains('/');
    let mut out = String::from(if anywhere { "^(?:.*/)?" } else { "^" });
    let chars: Vec<char> = pattern.trim_start_matches("./").chars().collect();
    let mut i = 0;
    let mut braces = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    out.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '{' => {
                braces += 1;
                out.push_str("(?:");
            }
            '}' if braces > 0 => {
                braces -= 1;
                out.push(')');
            }
            ',' if braces > 0 => out.push('|'),
            '[' => {
                let end = chars[i..].iter().position(|c| *c == ']').map(|p| p + i);
                match end {
                    Some(end) => {
                        let class: String = chars[i + 1..end].iter().collect();
                        let class = class.strip_prefix('!').map_or(class.clone(), |rest| format!("^{rest}"));
                        out.push('[');
                        out.push_str(&class.replace('\\', "\\\\"));
                        out.push(']');
                        i = end + 1;
                        continue;
                    }
                    None => out.push_str("\\["),
                }
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    out.push('$');
    Regex::new(&out).map_err(|e| format!("The pattern {pattern} is not a glob it can read: {e}"))
}

/// The files under `base` (or `base` itself, a file), each with its path relative to `base`, without following links
/// and leaving out `SKIPPED`; and whether the walk stopped at its most.
fn walk(base: &Path) -> (Vec<(PathBuf, String)>, bool) {
    if base.is_file() {
        let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return (vec![(base.to_path_buf(), name)], false);
    }
    let mut found = Vec::new();
    let mut folders = vec![base.to_path_buf()];
    let mut seen = 0;
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            seen += 1;
            if seen > MOST_SEEN {
                return (found, true);
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                if !SKIPPED.contains(&entry.file_name().to_string_lossy().as_ref()) {
                    folders.push(path);
                }
            } else if kind.is_file() {
                let relative = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().into_owned();
                found.push((path, relative));
            }
        }
    }
    (found, false)
}

/// Where a search starts: `path` (absolute), else the working folder.
fn base_of(input: &Value, cwd: &Path) -> Result<PathBuf, String> {
    let given = input["path"].as_str().map(str::trim).filter(|p| !p.is_empty());
    let base = given.map_or_else(|| cwd.to_path_buf(), PathBuf::from);
    if !base.is_absolute() {
        return Err(format!("The path must be absolute (it was {}).", base.display()));
    }
    if !base.exists() {
        return Err(format!("{} does not exist.", base.display()));
    }
    Ok(base)
}

/// `Glob`: the files matching a pattern, the latest changed first.
pub fn glob(input: &Value, cwd: &Path) -> Outcome {
    let pattern = match text_arg(input, "pattern") {
        Ok(p) => p,
        Err(e) => return Outcome::error(e),
    };
    let (regex, base) = match (glob_regex(&pattern), base_of(input, cwd)) {
        (Ok(regex), Ok(base)) => (regex, base),
        (Err(e), _) | (_, Err(e)) => return Outcome::error(e),
    };
    let (files, stopped) = walk(&base);
    let mut matched: Vec<(SystemTime, PathBuf)> = files
        .into_iter()
        .filter(|(_, relative)| regex.is_match(relative))
        .map(|(path, _)| (std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), path))
        .collect();
    if matched.is_empty() {
        return Outcome::ok(format!("No file under {} matches {pattern}.", base.display()));
    }
    matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total = matched.len();
    let mut out: Vec<String> = matched.into_iter().take(MOST_FOUND).map(|(_, p)| p.display().to_string()).collect();
    if total > MOST_FOUND {
        out.push(format!("({total} files match: the {MOST_FOUND} latest changed are shown; narrow the pattern.)"));
    }
    if stopped {
        out.push("(The folder is too large to search whole: start from a folder within it.)".into());
    }
    Outcome::ok(out.join("\n"))
}

/// `Grep`: the files holding a regular expression (`files_with_matches`, the default), their lines (`content`, with
/// their numbers and `-A`, `-B` or `-C` lines around), or how many (`count`); `glob` narrows the files, `-i` ignores
/// case, `head_limit` caps what is given.
pub fn grep(input: &Value, cwd: &Path) -> Outcome {
    let pattern = match text_arg(input, "pattern") {
        Ok(p) => p,
        Err(e) => return Outcome::error(e),
    };
    let regex = match RegexBuilder::new(&pattern).case_insensitive(input["-i"].as_bool() == Some(true)).build() {
        Ok(regex) => regex,
        Err(e) => return Outcome::error(format!("The pattern is not a regular expression it can read: {e}")),
    };
    let base = match base_of(input, cwd) {
        Ok(base) => base,
        Err(e) => return Outcome::error(e),
    };
    let only = match input["glob"].as_str().filter(|g| !g.trim().is_empty()) {
        Some(glob) => match glob_regex(glob.trim()) {
            Ok(regex) => Some(regex),
            Err(e) => return Outcome::error(e),
        },
        None => None,
    };
    let mode = input["output_mode"].as_str().unwrap_or("files_with_matches");
    let head = input["head_limit"].as_u64().map_or(HEAD, |h| usize::try_from(h).unwrap_or(HEAD)).max(1);
    let around = |key: &str| input[key].as_u64().or_else(|| input["-C"].as_u64()).map_or(0, |n| n.min(20) as usize);
    let (before, after) = (around("-B"), around("-A"));
    let (files, stopped) = walk(&base);
    let mut out: Vec<String> = Vec::new();
    for (path, relative) in files {
        if only.as_ref().is_some_and(|only| !only.is_match(&relative)) {
            continue;
        }
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(u64::MAX) > LARGEST {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if bytes.iter().take(8000).any(|b| *b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let hits: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| regex.is_match(l)).map(|(n, _)| n).collect();
        if hits.is_empty() {
            continue;
        }
        let shown = path.display().to_string();
        match mode {
            "count" => out.push(format!("{shown}:{}", hits.len())),
            "content" => {
                let mut last: Option<usize> = None;
                for &hit in &hits {
                    let from = hit.saturating_sub(before);
                    let to = (hit + after).min(lines.len().saturating_sub(1));
                    if last.is_some_and(|l| from > l + 1) {
                        out.push("--".into());
                    }
                    let first = from.max(last.map_or(0, |l| l + 1));
                    for (n, text) in lines.iter().enumerate().take(to + 1).skip(first) {
                        let mark = if hits.binary_search(&n).is_ok() { ':' } else { '-' };
                        let line: String = text.chars().take(500).collect();
                        out.push(format!("{shown}{mark}{}{mark}{line}", n + 1));
                    }
                    last = Some(to);
                }
            }
            _ => out.push(shown),
        }
        if out.len() > head {
            break;
        }
    }
    if out.is_empty() {
        return Outcome::ok(format!("Nothing under {} matches {pattern}.", base.display()));
    }
    if out.len() > head {
        out.truncate(head);
        out.push(format!("(Cut at {head}: narrow the search, or raise `head_limit`.)"));
    }
    if stopped {
        out.push("(The folder is too large to search whole: start from a folder within it.)".into());
    }
    Outcome::ok(out.join("\n"))
}

/// The tools' descriptions and inputs.
pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "Glob",
            "Finds files by name with a glob (`**/*.rs`, `src/**/mod.{rs,toml}`; a pattern without `/` matches a name \
             at any depth), under `path` (absolute; the working folder by default), the latest changed first. \
             `.git`, `node_modules` and `target` are left out.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "The glob." },
                    "path": { "type": "string", "description": "The folder to search, absolute." },
                },
                "required": ["pattern"],
            }),
        ),
        (
            "Grep",
            "Searches files for a regular expression (Rust's syntax), under `path` (a folder or a file, absolute; the \
             working folder by default). `output_mode`: `files_with_matches` (the default), `content` (the lines, \
             numbered, with `-A`/`-B`/`-C` lines around), or `count`. `glob` narrows the files (`*.rs`), `-i` ignores \
             case, `head_limit` caps what is given (250).",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "output_mode": { "type": "string", "enum": ["files_with_matches", "content", "count"] },
                    "-i": { "type": "boolean" },
                    "-A": { "type": "integer" },
                    "-B": { "type": "integer" },
                    "-C": { "type": "integer" },
                    "head_limit": { "type": "integer" },
                },
                "required": ["pattern"],
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_as_regular_expressions() {
        let m = |pattern: &str, path: &str| glob_regex(pattern).unwrap().is_match(path);
        assert!(m("**/*.rs", "src/main.rs") && m("**/*.rs", "main.rs"));
        assert!(m("*.rs", "src/deep/main.rs"), "a name at any depth");
        assert!(!m("src/*.rs", "src/deep/main.rs") && m("src/*.rs", "src/main.rs"));
        assert!(m("src/**/mod.{rs,toml}", "src/a/b/mod.toml") && !m("src/**/mod.{rs,toml}", "src/a/mod.md"));
        assert!(m("file?.txt", "file1.txt") && !m("file?.txt", "file10.txt"));
        assert!(m("[ab].c", "a.c") && !m("[!ab].c", "a.c"));
        assert!(m("./Cargo.toml", "Cargo.toml"));
    }

    #[test]
    fn files_are_found_by_name_and_by_content() {
        let folder = std::env::temp_dir().join(format!("polybius-native-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        for dir in ["src/a", "target/debug", ".git"] {
            std::fs::create_dir_all(folder.join(dir)).unwrap();
        }
        std::fs::write(folder.join("src/main.rs"), "fn main() {\n    run();\n}\n").unwrap();
        std::fs::write(folder.join("src/a/lib.rs"), "pub fn run() {}\n// TODO: more\n").unwrap();
        std::fs::write(folder.join("target/debug/x.rs"), "fn main() {}\n").unwrap();
        std::fs::write(folder.join(".git/HEAD.rs"), "fn main() {}\n").unwrap();
        std::fs::write(folder.join("README.md"), "Run it.\n").unwrap();
        let found = glob(&json!({ "pattern": "**/*.rs" }), &folder);
        let mut lines: Vec<&str> = found.text.lines().collect();
        lines.sort_unstable();
        let at = |p: &str| folder.join(p).display().to_string();
        assert_eq!(lines, [at("src/a/lib.rs"), at("src/main.rs")], "what is never searched is left out");
        assert!(glob(&json!({ "pattern": "*.py" }), &folder).text.starts_with("No file"));
        assert!(glob(&json!({ "pattern": "*", "path": "rel" }), &folder).is_error);
        // By content.
        let files = grep(&json!({ "pattern": "fn \\w+\\(", "glob": "*.rs" }), &folder);
        assert_eq!(files.text.lines().count(), 2, "{}", files.text);
        let content = grep(&json!({ "pattern": "run", "output_mode": "content", "-i": true, "path": at("src") }), &folder);
        assert!(content.text.contains(&format!("{}:2:    run();", at("src/main.rs"))), "{}", content.text);
        let around =
            grep(&json!({ "pattern": "TODO", "output_mode": "content", "-B": 1, "path": at("src/a/lib.rs") }), &folder);
        assert_eq!(around.text, format!("{0}-1-pub fn run() {{}}\n{0}:2:// TODO: more", at("src/a/lib.rs")));
        let counted = grep(&json!({ "pattern": "fn", "output_mode": "count", "path": at("src/a") }), &folder);
        assert_eq!(counted.text, format!("{}:1", at("src/a/lib.rs")));
        assert!(grep(&json!({ "pattern": "(" }), &folder).is_error);
        let capped = grep(&json!({ "pattern": ".", "output_mode": "content", "head_limit": 1 }), &folder);
        assert!(capped.text.contains("Cut at 1"), "{}", capped.text);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
