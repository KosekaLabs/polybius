//! What Polybius's own tools (see `tools`) let through. An agent works unrestricted in its container, whatever its
//! harness (no permission modes: its container is the limit), so its tools do whatever it asks of them. Only a reviewer
//! (the harness's `Agent` tool, see `run`) is held to reading: files and searches, its list, and of commands only those
//! proven to read (`commands::read_only`); anything else is refused, saying why.

use serde_json::Value;

use super::commands;

/// What becomes of one tool use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Refused, saying why.
    Deny(String),
}

/// Who calls the tools: Polybius's own harness, or a harness of a subscription through the workspace tools' relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    Native,
    Relayed,
}

/// What becomes of the tool `tool` (a workspace tool by its own name) used with `input`: anything, unless the tools
/// only read (`reading`, a reviewer's).
pub fn decide(reading: bool, tool: &str, input: &Value) -> Decision {
    if !reading || !super::tools::is_own(tool) {
        return Decision::Allow;
    }
    match tool {
        "file_read" | "file_glob" | "file_grep" | "todo_write" | "shell_stop" => Decision::Allow,
        "shell" if commands::read_only(input["command"].as_str().unwrap_or_default()) => Decision::Allow,
        _ => Decision::Deny(
            "You only read, as a reviewer: files, searches and commands that change nothing. Say in your findings what \
             should be changed or run."
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_agent_does_anything_and_a_reviewer_only_reads() {
        let bash = |command: &str| json!({ "command": command });
        let file = |path: &str| json!({ "file_path": path });
        // An agent: anything, what was once asked about or refused too.
        for (tool, input) in [
            ("shell", bash("git push --force")),
            ("shell", bash("cd x; rm -rf target")),
            ("file_write", file("/etc/x")),
            ("file_edit", file("/workspace/app/.git/config")),
            ("web_fetch", json!({ "url": "https://example.com" })),
            ("post", json!({})),
        ] {
            assert_eq!(decide(false, tool, &input), Decision::Allow, "{tool} {input}");
        }
        // A reviewer: reading, and commands proven to read.
        assert_eq!(decide(true, "file_read", &file("/etc/passwd")), Decision::Allow);
        assert_eq!(decide(true, "file_grep", &json!({})), Decision::Allow);
        assert_eq!(decide(true, "shell", &bash("ls -la && grep -r fn src")), Decision::Allow);
        assert_eq!(decide(true, "shell", &bash("cat Cargo.toml")), Decision::Allow);
        assert!(matches!(decide(true, "shell", &bash("cargo build")), Decision::Deny(_)));
        assert!(matches!(decide(true, "shell", &bash("sort -o out in")), Decision::Deny(_)));
        assert!(matches!(decide(true, "shell", &bash("git -c core.fsmonitor='touch x' status")), Decision::Deny(_)));
        assert!(matches!(decide(true, "file_write", &file("/workspace/a")), Decision::Deny(_)));
        assert!(matches!(decide(true, "web_fetch", &json!({ "url": "https://example.com" })), Decision::Deny(_)));
    }
}
