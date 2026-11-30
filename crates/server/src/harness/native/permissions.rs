//! What the agent may do on its own in each of Polybius's permission modes (see `agents::PERMISSIONS`), as Claude Code
//! does in its own, and what is asked of the people (through the approvals' relay, see `approvals`):
//!
//! - **Every mode:** reading and searching files, the plan's list, and the workspace tools.
//! - **Bypass:** everything else too, nothing asked.
//! - **Auto:** everything else, but what is always asked about outside bypass (`approvals::ASK`: what is hard to undo,
//!   or sends code away).
//! - **Accept edits:** changing files in the working folder, the agent's home and `/tmp`; commands that only read or
//!   search (`harness::shell::read_only`); the rest is asked.
//! - **Plan:** nothing is changed until the plan is approved: changing files and any command but those that read are
//!   refused, with the way to go (the plan, `ExitPlanMode`, which is asked); a page of the web is asked. Approved, the
//!   mode becomes accept edits for the rest of the session, as Claude Code's does.

use std::path::Path;

use serde_json::Value;

use super::tools::{PLAN, workspace};

/// What becomes of one tool use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Asked of the people.
    Ask,
    /// Refused, saying why.
    Deny(String),
}

/// The folders where accept edits lets the agent change files on its own: the working folder, its home, `/tmp`.
fn own_folder(path: &Path, home: &Path) -> bool {
    let path = normal(path);
    [Path::new(crate::work::view::WORKSPACE), home, Path::new("/tmp")].iter().any(|folder| path.starts_with(folder))
}

/// A path with its `.` and `..` taken out (never through the disk: it may not exist yet).
fn normal(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Whether a command is one of those always asked about outside bypass (`approvals::ASK`, Claude Code's `Bash(prefix:*)`
/// rules): any of its commands (split at `;`, `&&`, `||`, `|`, `&`, new lines and `$(`) starting with one's prefix.
pub fn always_asked(command: &str) -> bool {
    let prefixes: Vec<&str> = crate::approvals::ASK
        .iter()
        .filter_map(|rule| rule.strip_prefix("Bash(")?.strip_suffix(')'))
        .map(|rule| rule.strip_suffix(":*").unwrap_or(rule))
        .collect();
    let mut parts = vec![command.to_owned()];
    for separator in ["\n", ";", "&&", "||", "|", "&", "$(", "`", "(", ")"] {
        parts = parts.iter().flat_map(|p| p.split(separator).map(str::to_owned).collect::<Vec<_>>()).collect();
    }
    parts.iter().any(|part| {
        let words: Vec<&str> = part.split_whitespace().collect();
        // (Past a `sudo`, a `nice -n N`, an `env` or variables set first.)
        let mut start = 0;
        while let Some(word) = words.get(start) {
            match *word {
                "sudo" | "env" | "command" | "exec" | "time" => start += 1,
                "nice" => start += if words.get(start + 1) == Some(&"-n") { 3 } else { 1 },
                w if w.contains('=') && !w.starts_with('-') => start += 1,
                _ => break,
            }
        }
        let rest = words[start.min(words.len())..].join(" ");
        prefixes.iter().any(|prefix| rest == *prefix || rest.starts_with(&format!("{prefix} ")))
    })
}

/// What becomes of the tool `tool` used with `input` in the mode `mode`, for an agent whose home is `home`.
pub fn decide(mode: &str, tool: &str, input: &Value, home: &Path) -> Decision {
    if tool.starts_with(&workspace::prefix()) || matches!(tool, "Read" | "Glob" | "Grep" | "TodoWrite" | "KillShell") {
        return Decision::Allow;
    }
    let command = input["command"].as_str().unwrap_or_default();
    let path = Path::new(input["file_path"].as_str().unwrap_or_default());
    if tool == PLAN {
        return if mode == "plan" {
            Decision::Ask
        } else {
            Decision::Deny("You are not in plan mode: go on with the work.".into())
        };
    }
    match mode {
        "bypass" => Decision::Allow,
        "auto" if tool == "Bash" && always_asked(command) => Decision::Ask,
        "auto" => Decision::Allow,
        "accept-edits" => match tool {
            "Edit" | "Write" if own_folder(path, home) => Decision::Allow,
            "Bash" if !always_asked(command) && crate::harness::shell::read_only(command) => Decision::Allow,
            _ => Decision::Ask,
        },
        // Plan, and any mode Polybius does not know (as strict as plan).
        _ => match tool {
            "Bash" if !always_asked(command) && crate::harness::shell::read_only(command) => Decision::Allow,
            "WebFetch" => Decision::Ask,
            _ => Decision::Deny(
                "You are in plan mode: look and plan, but change nothing yet. Put your plan to the people with \
                 ExitPlanMode; once they approve it, you may carry it out."
                    .into(),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_mode_lets_through_what_claude_codes_does() {
        let home = Path::new("/home/claude");
        let bash = |command: &str| json!({ "command": command });
        let file = |path: &str| json!({ "file_path": path });
        let post = format!("{}post", workspace::prefix());
        for mode in ["plan", "accept-edits", "auto", "bypass"] {
            assert_eq!(decide(mode, "Read", &file("/etc/passwd"), home), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, &post, &json!({}), home), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, "Grep", &json!({}), home), Decision::Allow, "{mode}");
        }
        // Bypass: everything.
        assert_eq!(decide("bypass", "Bash", &bash("git push --force"), home), Decision::Allow);
        // Auto: everything but what is hard to undo.
        assert_eq!(decide("auto", "Bash", &bash("cargo test"), home), Decision::Allow);
        assert_eq!(decide("auto", "Bash", &bash("cargo test && git push origin dev"), home), Decision::Ask);
        assert_eq!(decide("auto", "Bash", &bash("cd x; rm -rf target"), home), Decision::Ask);
        assert_eq!(decide("auto", "Bash", &bash("nice -n 19 git reset --hard HEAD~1"), home), Decision::Ask);
        assert_eq!(decide("auto", "Bash", &bash("git pushx"), home), Decision::Allow);
        assert_eq!(decide("auto", "Write", &file("/etc/x"), home), Decision::Allow);
        // Accept edits: files in its folders, reading commands; the rest asked.
        assert_eq!(decide("accept-edits", "Edit", &file("/workspace/polybius/a.rs"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "Write", &file("/home/claude/tmp/n.md"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "Write", &file("/workspace/../etc/x"), home), Decision::Ask);
        assert_eq!(decide("accept-edits", "Bash", &bash("ls -la && grep -r fn src"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "Bash", &bash("cargo build"), home), Decision::Ask);
        assert_eq!(decide("accept-edits", "WebFetch", &json!({ "url": "https://x" }), home), Decision::Ask);
        // Plan: nothing changed until the plan is approved.
        assert!(matches!(decide("plan", "Edit", &file("/workspace/a"), home), Decision::Deny(_)));
        assert!(matches!(decide("plan", "Bash", &bash("cargo build"), home), Decision::Deny(_)));
        assert_eq!(decide("plan", "Bash", &bash("cat Cargo.toml"), home), Decision::Allow);
        assert_eq!(decide("plan", PLAN, &json!({ "plan": "Do it." }), home), Decision::Ask);
        assert!(matches!(decide("auto", PLAN, &json!({}), home), Decision::Deny(_)));
    }
}
