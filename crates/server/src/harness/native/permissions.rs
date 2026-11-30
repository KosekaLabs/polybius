//! What the agent may do with Polybius's own tools (see `tools`) on its own in each of Polybius's permission modes (see
//! `agents::PERMISSIONS`), as Claude Code does with its own in its modes, and what is asked of the people (through the
//! approvals' relay, see `approvals`, as Claude Code's tool would be: `asked_as`):
//!
//! - **Every mode:** reading and searching files, the plan's list, stopping a command, and the server's workspace tools.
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

use super::tools::PLAN;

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

/// The name Claude Code gives the tool `tool` (one of Polybius's own), as the approvals' cards read it (see
/// `approvals::describe`): its input's fields are the same.
pub fn asked_as(tool: &str) -> &str {
    match tool {
        "file_read" => "Read",
        "file_write" => "Write",
        "file_edit" => "Edit",
        "file_glob" => "Glob",
        "file_grep" => "Grep",
        "shell" => "Bash",
        "web_fetch" => "WebFetch",
        other => other,
    }
}

/// What becomes of the tool `tool` (a workspace tool by its own name, or the plan's tool) used with `input` in the
/// mode `mode`, for an agent whose home is `home`.
pub fn decide(mode: &str, tool: &str, input: &Value, home: &Path) -> Decision {
    let own = super::tools::is_own(tool);
    if (!own && tool != PLAN) || matches!(tool, "file_read" | "file_glob" | "file_grep" | "todo_write" | "shell_stop") {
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
        "auto" if tool == "shell" && always_asked(command) => Decision::Ask,
        "auto" => Decision::Allow,
        "accept-edits" => match tool {
            "file_edit" | "file_write" if own_folder(path, home) => Decision::Allow,
            "shell" if !always_asked(command) && crate::harness::shell::read_only(command) => Decision::Allow,
            _ => Decision::Ask,
        },
        // Plan, and any mode Polybius does not know (as strict as plan).
        _ => match tool {
            "shell" if !always_asked(command) && crate::harness::shell::read_only(command) => Decision::Allow,
            "web_fetch" => Decision::Ask,
            _ => Decision::Deny(
                "You are in plan mode: look and plan, but change nothing yet. Put your plan to the people (ExitPlanMode, \
                 or your harness's own way); once they approve it, you may carry it out."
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
        let post = "post";
        for mode in ["plan", "accept-edits", "auto", "bypass"] {
            assert_eq!(decide(mode, "file_read", &file("/etc/passwd"), home), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, post, &json!({}), home), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, "file_grep", &json!({}), home), Decision::Allow, "{mode}");
        }
        // Bypass: everything.
        assert_eq!(decide("bypass", "shell", &bash("git push --force"), home), Decision::Allow);
        // Auto: everything but what is hard to undo.
        assert_eq!(decide("auto", "shell", &bash("cargo test"), home), Decision::Allow);
        assert_eq!(decide("auto", "shell", &bash("cargo test && git push origin dev"), home), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("cd x; rm -rf target"), home), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("nice -n 19 git reset --hard HEAD~1"), home), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("git pushx"), home), Decision::Allow);
        assert_eq!(decide("auto", "file_write", &file("/etc/x"), home), Decision::Allow);
        // Accept edits: files in its folders, reading commands; the rest asked.
        assert_eq!(decide("accept-edits", "file_edit", &file("/workspace/polybius/a.rs"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "file_write", &file("/home/claude/tmp/n.md"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "file_write", &file("/workspace/../etc/x"), home), Decision::Ask);
        assert_eq!(decide("accept-edits", "shell", &bash("ls -la && grep -r fn src"), home), Decision::Allow);
        assert_eq!(decide("accept-edits", "shell", &bash("cargo build"), home), Decision::Ask);
        assert_eq!(decide("accept-edits", "web_fetch", &json!({ "url": "https://x" }), home), Decision::Ask);
        // Plan: nothing changed until the plan is approved.
        assert!(matches!(decide("plan", "file_edit", &file("/workspace/a"), home), Decision::Deny(_)));
        assert!(matches!(decide("plan", "shell", &bash("cargo build"), home), Decision::Deny(_)));
        assert_eq!(decide("plan", "shell", &bash("cat Cargo.toml"), home), Decision::Allow);
        assert_eq!(decide("plan", PLAN, &json!({ "plan": "Do it." }), home), Decision::Ask);
        assert!(matches!(decide("auto", PLAN, &json!({}), home), Decision::Deny(_)));
        // Asked as Claude Code's tools are, so the cards read the same.
        assert_eq!((asked_as("shell"), asked_as("file_edit"), asked_as(PLAN)), ("Bash", "Edit", PLAN));
    }
}
