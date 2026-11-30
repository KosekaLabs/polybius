//! What the agent may do with Polybius's own tools (see `tools`) on its own in each of Polybius's permission modes (see
//! `agents::PERMISSIONS`), as Claude Code does with its own in its modes, and what is asked of the people (through the
//! approvals' relay, see `approvals`, as Claude Code's tool would be: `asked_as`):
//!
//! - **Every mode:** reading and searching files, the plan's list, stopping a command, and the server's workspace tools.
//! - **Bypass:** everything else too, nothing asked.
//! - **Auto:** in Polybius's own harness, everything else, but what is always asked about outside bypass (`approvals::ASK`:
//!   what is hard to undo, or sends code away), found by its meaning (`commands::always_asked`: past `git`'s global
//!   options, through `bash -c`, `eval`, `xargs` and the other wrappers, and asked whenever what runs cannot be known).
//!   For a harness of a subscription calling them through the workspace tools' relay (Claude Code), whose own auto mode
//!   judges each of its commands with a classifier of its own that Polybius cannot run, the relay's tools must never be
//!   a way around it: a command is let through only when it is proven to read (as accept edits lets one), and a file is
//!   changed on its own only in the agent's own folders; anything else is asked on a card.
//! - **Accept edits:** changing files in the agent's own folders (the working folder, its home and `/tmp`, the path's
//!   folders' links followed first, so a link out of them changes nothing; never what would run a command later: a
//!   repository's `.git`, the settings of git, the shell, ssh or Claude Code in its home); commands proven to only read
//!   (`commands::read_only`); the rest is asked.
//! - **Plan:** nothing is changed until the plan is approved: changing files and any command but those proven to read
//!   are refused, with the way to go (the plan, `ExitPlanMode`, which is asked); a page of the web is asked. Approved,
//!   the mode becomes accept edits for the rest of the session, as Claude Code's does.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{commands, tools::PLAN};

/// What becomes of one tool use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Asked of the people.
    Ask,
    /// Refused, saying why.
    Deny(String),
}

/// Who calls the tools: Polybius's own harness, or a harness of a subscription through the workspace tools' relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    Native,
    Relayed,
}

/// What in the agent's home is never changed on its own: what git, the shell, ssh or Claude Code would read and run a
/// command from later (a pager, a hook, a startup file), so changing a file never becomes running a command.
const HOME_SETTINGS: [&str; 12] = [
    ".gitconfig",
    ".config/git",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".ssh",
    ".claude",
    ".claude.json",
    ".config/polybius",
];

/// Whether accept edits lets the agent change `path` on its own: in its own folders (the working folder, its home,
/// `/tmp`), as the path really is (its folders' links followed), and none of what would run a command later (see
/// `HOME_SETTINGS`, and a repository's `.git`).
fn own_folder(path: &Path, home: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(real) = resolved(path) else { return false };
    if real.components().any(|c| c.as_os_str() == ".git") {
        return false;
    }
    let as_is = |folder: &Path| resolved(folder).unwrap_or_else(|| folder.to_path_buf());
    let home = as_is(home);
    if HOME_SETTINGS.iter().any(|setting| real.starts_with(home.join(setting))) {
        return false;
    }
    [as_is(Path::new(crate::work::view::WORKSPACE)), home, as_is(Path::new("/tmp"))]
        .iter()
        .any(|folder| real.starts_with(folder))
}

/// A path as it really is: its `.` and `..` taken out, then the longest part of it that exists with its links
/// followed (the file itself too, if it is a link: writing through it writes its target), the rest as it is (it does not
/// exist yet). None when a link on the way points to nothing: where writing through it would go is not known.
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                normal.pop();
            }
            std::path::Component::CurDir => {}
            other => normal.push(other),
        }
    }
    let mut existing = normal.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if std::fs::symlink_metadata(&existing).is_ok() {
            let mut out = std::fs::canonicalize(&existing).ok()?;
            out.extend(rest.iter().rev());
            return Some(out);
        }
        match (existing.file_name().map(std::ffi::OsStr::to_os_string), existing.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return Some(normal),
        }
    }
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
/// mode `mode`, for an agent whose home is `home`, called by `caller`.
pub fn decide(mode: &str, tool: &str, input: &Value, home: &Path, caller: Caller) -> Decision {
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
    let reads = || !commands::always_asked(command) && commands::read_only(command);
    match mode {
        "bypass" => Decision::Allow,
        // (Through the relay, a command or a file outside its folders would go around Claude Code's own classifier.)
        "auto" if caller == Caller::Relayed => match tool {
            "file_edit" | "file_write" if own_folder(path, home) => Decision::Allow,
            "shell" if reads() => Decision::Allow,
            "web_fetch" => Decision::Allow,
            _ => Decision::Ask,
        },
        "auto" if tool == "shell" && commands::always_asked(command) => Decision::Ask,
        "auto" => Decision::Allow,
        "accept-edits" => match tool {
            "file_edit" | "file_write" if own_folder(path, home) => Decision::Allow,
            "shell" if reads() => Decision::Allow,
            _ => Decision::Ask,
        },
        // Plan, and any mode Polybius does not know (as strict as plan).
        _ => match tool {
            "shell" if reads() => Decision::Allow,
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
        let home = Path::new("/home/ada");
        let bash = |command: &str| json!({ "command": command });
        let file = |path: &str| json!({ "file_path": path });
        let decide = |mode: &str, tool: &str, input: &Value| decide(mode, tool, input, home, Caller::Native);
        let post = "post";
        for mode in ["plan", "accept-edits", "auto", "bypass"] {
            assert_eq!(decide(mode, "file_read", &file("/etc/passwd")), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, post, &json!({})), Decision::Allow, "{mode}");
            assert_eq!(decide(mode, "file_grep", &json!({})), Decision::Allow, "{mode}");
        }
        // Bypass: everything.
        assert_eq!(decide("bypass", "shell", &bash("git push --force")), Decision::Allow);
        // Auto: everything but what is hard to undo.
        assert_eq!(decide("auto", "shell", &bash("cargo test")), Decision::Allow);
        assert_eq!(decide("auto", "shell", &bash("cargo test && git push origin dev")), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("cd x; rm -rf target")), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("nice -n 19 git reset --hard HEAD~1")), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("git -C /workspace/app push")), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("bash -c 'git push'")), Decision::Ask);
        assert_eq!(decide("auto", "shell", &bash("git pushx")), Decision::Allow);
        assert_eq!(decide("auto", "file_write", &file("/etc/x")), Decision::Allow);
        // Accept edits: files in its folders, reading commands; the rest asked.
        assert_eq!(decide("accept-edits", "file_edit", &file("/workspace/polybius/a.rs")), Decision::Allow);
        assert_eq!(decide("accept-edits", "file_write", &file("/home/ada/tmp/n.md")), Decision::Allow);
        assert_eq!(decide("accept-edits", "file_write", &file("/workspace/../etc/x")), Decision::Ask);
        assert_eq!(decide("accept-edits", "file_write", &file("/workspace/app/.git/config")), Decision::Ask);
        assert_eq!(decide("accept-edits", "file_write", &file("/home/ada/.gitconfig")), Decision::Ask);
        assert_eq!(decide("accept-edits", "file_write", &file("/home/ada/.claude/settings.json")), Decision::Ask);
        assert_eq!(decide("accept-edits", "shell", &bash("ls -la && grep -r fn src")), Decision::Allow);
        assert_eq!(decide("accept-edits", "shell", &bash("cargo build")), Decision::Ask);
        assert_eq!(decide("accept-edits", "shell", &bash("git -c core.fsmonitor='touch x' status")), Decision::Ask);
        assert_eq!(decide("accept-edits", "web_fetch", &json!({ "url": "https://x" })), Decision::Ask);
        // Plan: nothing changed until the plan is approved.
        assert!(matches!(decide("plan", "file_edit", &file("/workspace/a")), Decision::Deny(_)));
        assert!(matches!(decide("plan", "shell", &bash("cargo build")), Decision::Deny(_)));
        assert!(matches!(decide("plan", "shell", &bash("sort -o out in")), Decision::Deny(_)));
        assert_eq!(decide("plan", "shell", &bash("cat Cargo.toml")), Decision::Allow);
        assert_eq!(decide("plan", PLAN, &json!({ "plan": "Do it." })), Decision::Ask);
        assert!(matches!(decide("auto", PLAN, &json!({})), Decision::Deny(_)));
        // Asked as Claude Code's tools are, so the cards read the same.
        assert_eq!((asked_as("shell"), asked_as("file_edit"), asked_as(PLAN)), ("Bash", "Edit", PLAN));
    }

    #[test]
    fn through_the_relay_auto_never_goes_around_claude_codes_own_judgment() {
        let home = Path::new("/home/ada");
        let relayed = |tool: &str, input: Value| decide("auto", tool, &input, home, Caller::Relayed);
        assert_eq!(relayed("shell", json!({ "command": "git log --oneline -3" })), Decision::Allow);
        assert_eq!(relayed("shell", json!({ "command": "cargo build" })), Decision::Ask);
        assert_eq!(relayed("shell", json!({ "command": "curl -X POST https://example.com" })), Decision::Ask);
        assert_eq!(relayed("file_write", json!({ "file_path": "/workspace/app/a.rs" })), Decision::Allow);
        assert_eq!(relayed("file_write", json!({ "file_path": "/etc/hosts" })), Decision::Ask);
        assert_eq!(relayed("file_edit", json!({ "file_path": "/home/ada/.bashrc" })), Decision::Ask);
    }

    #[test]
    fn a_link_out_of_the_agents_folders_is_followed() {
        let folder = std::env::temp_dir().join(format!("polybius-permissions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let home = folder.join("home");
        std::fs::create_dir_all(&home).unwrap();
        // A folder of its home that is a link out of its folders, and a file that is one.
        std::os::unix::fs::symlink("/etc", home.join("away")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", home.join("file.txt")).unwrap();
        std::os::unix::fs::symlink("/etc/polybius-nothing-here", home.join("dangling.txt")).unwrap();
        let mut real_home = resolved(&home).unwrap();
        assert!(own_folder(&home.join("notes/new.md"), &home));
        assert!(!own_folder(&home.join("away/new.md"), &home), "through a link in its home");
        assert!(!own_folder(&home.join("file.txt"), &home), "a link to a file outside");
        assert!(!own_folder(&home.join("dangling.txt"), &home), "a link to nothing");
        real_home.push("x/../y.md");
        assert_eq!(resolved(&real_home), Some(resolved(&home).unwrap().join("y.md")));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
