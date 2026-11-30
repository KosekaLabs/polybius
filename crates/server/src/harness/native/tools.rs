//! Polybius's own tools for files, commands and the web (`file_read`, `file_write`, `file_edit`, `file_glob`,
//! `file_grep`, `shell`, `shell_stop`, `web_fetch`, `todo_write`: `files`, `search`, `shell`, `fetch`), run in the
//! agent's container. They are workspace tools like the others, listed with them (`listing`, see
//! `agent_tools::listing`) and so in the one manual every agent is given, whatever its harness; and the same code runs
//! them wherever they are called: in Polybius's own harness, its loop (`run`), and for a harness of a subscription
//! (Claude Code), in the workspace tools' relay that runs in its container (`agent_tools::relay`), beside the
//! harness's own tools. The other workspace tools go to the server, over their socket (`workspace`). What the agent's
//! permission mode does not let through on its own is asked of the people in the conversation, through the approvals'
//! relay and on the same cards as Claude Code's requests (see `permissions`); in the relay, the mode is Polybius's,
//! whatever the harness's own lets through.

pub mod fetch;
pub mod files;
pub mod images;
pub mod search;
pub mod shell;
pub mod workspace;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    conversation::Image,
    model::ToolSpec,
    permissions::{self, Decision},
};
use crate::harness::ToolKind;

/// The key a tool use's input holds when the model wrote it ill (not a JSON object, or cut short): its text as written.
pub const INVALID: &str = "_written";

/// What a tool gave back: its text, whether it failed, and any picture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub is_error: bool,
    pub images: Vec<Image>,
}

impl Outcome {
    pub fn ok(text: impl Into<String>) -> Outcome {
        Outcome { text: text.into(), is_error: false, images: Vec::new() }
    }

    pub fn error(text: impl Into<String>) -> Outcome {
        Outcome { text: text.into(), is_error: true, images: Vec::new() }
    }
}

/// A text a tool's input must hold, trimmed, or why it is missing.
pub fn text_arg(input: &Value, key: &str) -> Result<String, String> {
    match input[key].as_str().map(str::trim) {
        Some(text) if !text.is_empty() => Ok(text.to_owned()),
        _ => Err(format!("`{key}` is missing.")),
    }
}

/// Polybius's own tools, by name.
pub const NAMES: [&str; 9] =
    ["file_read", "file_write", "file_edit", "file_glob", "file_grep", "shell", "shell_stop", "web_fetch", "todo_write"];

/// Whether `name` is one of Polybius's own tools (run in the container), not a workspace tool of the server's.
pub fn is_own(name: &str) -> bool {
    NAMES.contains(&name)
}

/// The tool that puts a plan to the people, in plan mode: Polybius's harness's own, as Claude Code has its own.
pub const PLAN: &str = "ExitPlanMode";

/// The tool that starts a reviewer (see `run`): Polybius's harness's own, by the name Claude Code gives its subagents'
/// tool, so Polybius counts it as one of the agent's subagents (its limit, and the review a task needs before it is
/// closed, see `tasks`).
pub const REVIEW: &str = "Agent";

/// The tools a reviewer is given: those that only read (its commands too: its mode is plan, and nobody is asked).
pub const REVIEWING: [&str; 4] = ["file_read", "file_glob", "file_grep", "shell"];

/// The reviewer's tool, as the model is offered it.
fn review_spec() -> ToolSpec {
    ToolSpec {
        name: REVIEW.into(),
        description: "Starts a reviewer: the same model, with a fresh context (it knows only what you write in \
                      `prompt`) and tools that only read (files, searches, commands that change nothing). It works on \
                      its own until it answers, and its findings come back to you. Run one before you close a task as \
                      done: say what the task asked, what you changed (the commits, the files) and what to check, and it \
                      reads the work and looks for what is wrong. Polybius counts it as one of your subagents."
            .into(),
        schema: json!({
            "type": "object",
            "properties": {
                "description": { "type": "string", "description": "What it reviews, in a few words, as people see it." },
                "prompt": { "type": "string", "description": "All the reviewer needs: the task, the work, what to check." },
            },
            "required": ["description", "prompt"],
        }),
    }
}

/// Polybius's own tools, as the workspace tools' relay lists them (MCP's `tools/list`: a name, a description, an
/// input's schema).
pub fn listing() -> Vec<Value> {
    let text = |description: &str| json!({ "type": "string", "description": description });
    let number = |description: &str| json!({ "type": "integer", "description": description });
    let flag = |description: &str| json!({ "type": "boolean", "description": description });
    vec![
        json!({
            "name": "file_read",
            "description": "Reads a file of your container by its absolute path: its lines, numbered (as `cat -n`), up \
                to 2000 at a time; a picture (PNG, JPEG, GIF, WebP) as a picture. Read a file before you change it.",
            "inputSchema": { "type": "object", "properties": {
                "file_path": text("The file's absolute path."),
                "offset": number("The first line to read, counted from 1."),
                "limit": number("How many lines to read (2000 at most)."),
            }, "required": ["file_path"] },
        }),
        json!({
            "name": "file_write",
            "description": "Writes a file whole, by its absolute path (its folders are made). A file that exists must \
                have been read first, and not changed since. To change part of a file, use file_edit.",
            "inputSchema": { "type": "object", "properties": {
                "file_path": text("The file's absolute path."),
                "content": text("All the file is to hold."),
            }, "required": ["file_path", "content"] },
        }),
        json!({
            "name": "file_edit",
            "description": "Replaces an exact text of a file by another: `old_string` found once in the file, exactly \
                as it is (its indentation included, never the line numbers file_read shows), unless `replace_all`. \
                The file must have been read first, and not changed since.",
            "inputSchema": { "type": "object", "properties": {
                "file_path": text("The file's absolute path."),
                "old_string": text("The exact text to replace."),
                "new_string": text("What replaces it."),
                "replace_all": flag("Replace it everywhere it is found."),
            }, "required": ["file_path", "old_string", "new_string"] },
        }),
        json!({
            "name": "file_glob",
            "description": "Finds files by name with a glob (`**/*.rs`, `src/**/mod.{rs,toml}`; one without `/` \
                matches a name at any depth), the latest changed first. `.git`, `node_modules` and `target` are left \
                out.",
            "inputSchema": { "type": "object", "properties": {
                "pattern": text("The glob the files' paths match."),
                "path": text("The folder to search, absolute (the working folder by default)."),
            }, "required": ["pattern"] },
        }),
        json!({
            "name": "file_grep",
            "description": "Searches files for a regular expression (Rust's syntax): the files holding it, their \
                lines with their numbers, or how many there are. `.git`, `node_modules` and `target` are left out.",
            "inputSchema": { "type": "object", "properties": {
                "pattern": text("The regular expression to find."),
                "path": text("A folder or a file to search, absolute (the working folder by default)."),
                "glob": text("Only the files whose names match this glob (`*.rs`)."),
                "output_mode": {
                    "type": "string",
                    "enum": ["files_with_matches", "content", "count"],
                    "description": "What to give: the files (the default), their lines, or how many in each.",
                },
                "-i": flag("Case aside."),
                "-A": number("With `content`: how many lines after each match."),
                "-B": number("With `content`: how many lines before each match."),
                "-C": number("With `content`: how many lines around each match."),
                "head_limit": number("The most lines (or files) given, 250 unless set."),
            }, "required": ["pattern"] },
        }),
        json!({
            "name": "shell",
            "description": "Runs a command with bash in your container; the working folder carries from one command \
                to the next. What takes long goes to the background, with a task id and an output file, and you are \
                told when it ends; nothing blocks you.",
            "inputSchema": { "type": "object", "properties": {
                "command": text("The command, as bash reads it."),
                "description": text("What it does, in a few words, as people see it."),
                "timeout": number("The longest to wait for it in the foreground, in milliseconds."),
                "run_in_background": flag("Start it in the background at once."),
            }, "required": ["command"] },
        }),
        json!({
            "name": "shell_stop",
            "description": "Stops a command that `shell` runs in the background, by its task id (its whole process \
                group: what it started stops with it).",
            "inputSchema": { "type": "object", "properties": {
                "shell_id": text("The task's id, as `shell` gave it (b…)."),
            }, "required": ["shell_id"] },
        }),
        json!({
            "name": "web_fetch",
            "description": "Reads a page on the web (http or https) straight from your container, as text: its HTML \
                turned into text, its links as [text](address); 100 000 characters at a time.",
            "inputSchema": { "type": "object", "properties": {
                "url": text("The page's address, http or https."),
                "start": number("The first character to give, to read on in a long page."),
            }, "required": ["url"] },
        }),
        json!({
            "name": "todo_write",
            "description": "Keeps your list of what to do in this work, given whole each time: each item with its \
                state, one in progress at a time. For work of several steps; people see the step in progress.",
            "inputSchema": { "type": "object", "properties": {
                "todos": {
                    "type": "array",
                    "description": "The whole list, in order.",
                    "items": { "type": "object", "properties": {
                        "content": text("What the step is."),
                        "status": {
                            "type": "string",
                            "enum": ["pending", "in_progress", "completed"],
                            "description": "Where the step is.",
                        },
                        "activeForm": text("What you are doing, as people see it (\"Running the tests\")."),
                    }, "required": ["content", "status"] },
                },
            }, "required": ["todos"] },
        }),
    ]
}

/// What a use of one of Polybius's own tools is, for the steps people see (see `harness::ToolKind`).
pub fn kind(tool: &str, input: &Value) -> Option<ToolKind> {
    let text = |key: &str| input[key].as_str().unwrap_or_default().trim().to_owned();
    Some(match tool {
        "file_read" => ToolKind::Read { path: text("file_path") },
        "file_write" => ToolKind::Write { path: text("file_path") },
        "file_edit" => ToolKind::Edit { path: text("file_path") },
        "file_glob" => ToolKind::Find { pattern: text("pattern") },
        "file_grep" => ToolKind::Search { pattern: text("pattern") },
        "shell" => ToolKind::Shell { command: text("command") },
        "shell_stop" => ToolKind::StopCommand,
        "web_fetch" => ToolKind::Fetch { url: text("url") },
        "todo_write" => ToolKind::Plan {
            doing: input["todos"]
                .as_array()
                .and_then(|todos| todos.iter().find(|t| t["status"] == "in_progress"))
                .and_then(|todo| todo["activeForm"].as_str().or_else(|| todo["content"].as_str()))
                .map(str::to_owned),
        },
        _ => return None,
    })
}

/// The tools of a session, and what they keep between uses.
pub struct Tools {
    pub seen: files::Seen,
    pub shell: shell::Shell,
    /// The workspace tools' socket: the server's tools, and what the server says (the agent's ceiling, its model).
    pub workspace: Option<workspace::Workspace>,
    /// The approvals' socket, when what the mode does not allow can be asked about.
    pub approvals: Option<PathBuf>,
    /// The permission mode (see `agents::PERMISSIONS`): plan becomes accept edits once its plan is approved.
    pub mode: String,
    /// Who calls them: Polybius's own harness, or a harness of a subscription through the relay (see `permissions`).
    pub caller: permissions::Caller,
    /// The agent's home, where it may change files as its own.
    pub home: PathBuf,
    /// The agent's list, as `todo_write` last set it.
    pub todos: Value,
    /// Where an answer too long to give whole is kept (see `MOST_ANSWER`).
    spill: PathBuf,
}

/// The most of a tool's answer given at once, in bytes (about 25 000 tokens): a longer one is kept whole in a file of
/// the agent's (`spill`), and its start and end given with where it is.
pub const MOST_ANSWER: usize = 100_000;

impl Tools {
    /// The tools of the session `session` (its background commands' outputs under `tmp`), for an agent whose home is
    /// `home`, in the permission mode `mode`, called by `caller`; and the news of its shell (a background command that
    /// ended).
    pub fn new(
        session: &str,
        tmp: &Path,
        home: PathBuf,
        mode: &str,
        caller: permissions::Caller,
        approvals: Option<PathBuf>,
        workspace: Option<workspace::Workspace>,
    ) -> (Tools, UnboundedReceiver<shell::ShellNews>) {
        let (news, heard) = tokio::sync::mpsc::unbounded_channel();
        let tools = Tools {
            seen: files::Seen::default(),
            shell: shell::Shell::new(session, tmp, crate::work::view::WORKSPACE.into(), news),
            workspace,
            approvals,
            mode: mode.to_owned(),
            caller,
            home,
            todos: Value::Array(Vec::new()),
            spill: tmp.join("polybius-agent").join(session).join("results"),
        };
        (tools, heard)
    }

    /// Every tool, as Polybius's harness offers them to its model: the workspace tools (Polybius's own among them, see
    /// `listing`) by the name Claude Code gives them (`mcp__polybius-workspace__<tool>`), the reviewer's (`REVIEW`), and
    /// in plan mode the tool to put the plan to the people.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let listed = match &self.workspace {
            Some(workspace) => workspace.listing(),
            None => listing(),
        };
        let prefix = workspace::prefix();
        let mut specs: Vec<ToolSpec> = listed
            .into_iter()
            .filter_map(|tool| {
                let name = tool["name"].as_str()?;
                Some(ToolSpec {
                    name: format!("{prefix}{name}"),
                    description: tool["description"].as_str().unwrap_or_default().to_owned(),
                    schema: tool.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object" })),
                })
            })
            .collect();
        if self.caller == permissions::Caller::Native {
            specs.push(review_spec());
        }
        if self.mode == "plan" {
            specs.push(ToolSpec {
                name: PLAN.into(),
                description: "Puts your plan to the people (you are in plan mode: you look and plan, but change \
                              nothing yet). Once they approve it, you may change files to carry it out."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": { "plan": { "type": "string", "description": "The plan, in Markdown." } },
                    "required": ["plan"],
                }),
            });
        }
        specs
    }

    /// Uses the tool `name` (a workspace tool by its own name, or the plan's tool) with `input`, as the permission
    /// mode lets it (asked of the people where it must be): what it gave back, bounded (its text to `MOST_ANSWER`, the
    /// rest kept in a file; its pictures made to fit, see `images`). Polybius's own tools run here, in the container;
    /// the others go to the server.
    pub async fn run(&mut self, name: &str, input: &Value) -> Outcome {
        let outcome = self.run_unbounded(name, input).await;
        self.bounded(name, outcome)
    }

    /// An answer as it is given back: its text to `MOST_ANSWER` (a longer one kept whole in a file of the agent's, with
    /// its start and its end given, and where it is), its pictures made to fit (one that cannot be is said instead).
    fn bounded(&self, name: &str, mut outcome: Outcome) -> Outcome {
        let mut fitted = Vec::new();
        for image in std::mem::take(&mut outcome.images) {
            match images::fit(image) {
                Ok(image) => fitted.push(image),
                Err(why) => {
                    outcome.text.push_str("\n\n");
                    outcome.text.push_str(&why);
                }
            }
        }
        outcome.images = fitted;
        if outcome.text.len() <= MOST_ANSWER {
            return outcome;
        }
        let total = outcome.text.len();
        let kept = std::fs::create_dir_all(&self.spill).ok().and_then(|()| {
            let path = self.spill.join(format!("{name}-{}.txt", shell::task_id()));
            std::fs::write(&path, &outcome.text).ok().map(|()| path)
        });
        let edge = |at: usize, back: bool| {
            let mut at = at.min(total);
            while !outcome.text.is_char_boundary(at) {
                at = if back { at - 1 } else { at + 1 };
            }
            at
        };
        let (head_end, tail_start) = (edge(MOST_ANSWER * 4 / 5, true), edge(total - MOST_ANSWER / 5, false));
        let whole = match &kept {
            Some(path) => format!("its whole text ({total} bytes) is in {}: read it by parts with file_read, or search it with file_grep", path.display()),
            None => format!("its whole text was {total} bytes, and could not be kept in a file"),
        };
        outcome.text = format!(
            "{}\n\n… (This answer is too long to give whole: {whole}.) …\n\n{}",
            &outcome.text[..head_end],
            &outcome.text[tail_start..]
        );
        outcome
    }

    /// `run`, its answer as the tool gave it.
    async fn run_unbounded(&mut self, name: &str, input: &Value) -> Outcome {
        if let Some(written) = input.get(INVALID).and_then(Value::as_str) {
            let shown: String = written.chars().take(300).collect();
            return Outcome::error(format!(
                "Your call to {name} was not a whole JSON object (cut short, or ill-formed), so it did not run: {shown}"
            ));
        }
        if !self.offers(name) {
            return Outcome::error(format!("There is no tool {name}: use one of those you are given."));
        }
        let decided = permissions::decide(&self.mode, name, input, &self.home, self.caller);
        // (Allowed without asking in a mode that asks for the rest: only because it was judged to read alone.)
        let unasked = matches!(decided, Decision::Allow)
            && !(self.mode == "bypass" || (self.mode == "auto" && self.caller == permissions::Caller::Native));
        match decided {
            Decision::Allow => {}
            Decision::Deny(why) => return Outcome::error(why),
            Decision::Ask => {
                if let Err(why) = self.ask(name, input).await {
                    return Outcome::error(why);
                }
                if name == PLAN {
                    self.mode = "accept-edits".into();
                    return Outcome::ok(
                        "Your plan is approved: carry it out now. You may change files on your own; anything else your \
                         mode does not allow is still asked.",
                    );
                }
            }
        }
        match name {
            "file_read" => files::read(&mut self.seen, input),
            "file_write" => files::write(&mut self.seen, input),
            "file_edit" => files::edit(&mut self.seen, input),
            "file_glob" => search::glob(input, &self.shell.cwd()),
            "file_grep" => search::grep(input, &self.shell.cwd()),
            "shell" => {
                let ceiling = match &self.workspace {
                    Some(workspace) => workspace.ceiling_ms().await,
                    None => crate::bash_gate::CEILING_MS,
                };
                self.shell.bash(input, ceiling, unasked).await
            }
            "shell_stop" => self.shell.kill(input).await,
            "web_fetch" => fetch::fetch(input).await,
            "todo_write" => {
                let (outcome, todos) = todo(input);
                if let Some(todos) = todos {
                    self.todos = todos;
                }
                outcome
            }
            other => match &self.workspace {
                Some(workspace) => workspace.call(other, input).await,
                None => Outcome::error(format!("There is no tool {other}: use one of those you are given.")),
            },
        }
    }

    /// Whether the tool `name` (a workspace tool by its own name, or the plan's tool) is one the agent is offered now
    /// (see `specs`): a workspace tool its flags do not list, or the plan's tool outside plan mode, is not.
    fn offers(&self, name: &str) -> bool {
        let prefixed = format!("{}{name}", workspace::prefix());
        self.specs().iter().any(|spec| spec.name == prefixed || (name == PLAN && spec.name == PLAN))
    }

    /// Asks the people whether `name` may be used with `input` (through the approvals' relay): allowed, or why not.
    async fn ask(&self, name: &str, input: &Value) -> Result<(), String> {
        let Some(socket) = self.approvals.clone() else {
            return Err(format!(
                "Your permission mode ({}) does not let you do this on your own, and nobody can be asked here, so it is \
                 not allowed: go on without it, or say what you need.",
                self.mode
            ));
        };
        // (Asked as Claude Code would ask it, so its card reads the same: see `approvals::describe`.)
        let (asked, input) = (permissions::asked_as(name).to_owned(), input.clone());
        let decided = tokio::task::spawn_blocking(move || crate::approvals::ask_over(&socket, &asked, &input)).await;
        decided.unwrap_or_else(|e| Err(format!("Polybius could not ask the team ({e}), so it is not allowed.")))
    }
}

/// `todo_write`: the agent's list, each item with its state; what it answers, and the list to keep.
pub fn todo(input: &Value) -> (Outcome, Option<Value>) {
    let Some(todos) = input["todos"].as_array() else { return (Outcome::error("`todos` is missing (a list)."), None) };
    let mut lines = Vec::new();
    for todo in todos {
        let content = todo["content"].as_str().unwrap_or_default().trim();
        let mark = match todo["status"].as_str() {
            Some("completed") => "[x]",
            Some("in_progress") => "[>]",
            Some("pending") | None => "[ ]",
            Some(other) => return (Outcome::error(format!("`{other}` is no state: pending, in_progress or completed.")), None),
        };
        if content.is_empty() {
            return (Outcome::error("Each item needs its `content`."), None);
        }
        lines.push(format!("{mark} {content}"));
    }
    let said = if lines.is_empty() { "The list is empty now.".to_owned() } else { format!("The list now:\n{}", lines.join("\n")) };
    (Outcome::ok(said), Some(Value::Array(todos.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_is_kept_as_a_list() {
        let todos = json!({ "todos": [
            { "content": "Read", "status": "completed" },
            { "content": "Fix", "status": "in_progress", "activeForm": "Fixing" },
            { "content": "Test", "status": "pending" },
        ] });
        let (said, kept) = todo(&todos);
        assert_eq!(said.text, "The list now:\n[x] Read\n[>] Fix\n[ ] Test");
        assert_eq!(kept.unwrap()[1]["activeForm"], "Fixing");
        assert!(todo(&json!({ "todos": [{ "content": "x", "status": "done" }] })).0.is_error);
        assert!(todo(&json!({})).0.is_error);
        assert_eq!(kind("todo_write", &todos), Some(ToolKind::Plan { doing: Some("Fixing".into()) }));
    }

    #[test]
    fn every_own_tool_is_listed_and_read_as_a_step() {
        let listed: Vec<String> = listing().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(listed, NAMES);
        for name in NAMES {
            assert!(kind(name, &json!({})).is_some(), "{name}");
        }
        assert_eq!(kind("shell", &json!({ "command": " ls " })), Some(ToolKind::Shell { command: "ls".into() }));
        assert_eq!(kind("read", &json!({})), None, "a workspace tool of the server's");
    }

    #[tokio::test]
    async fn a_tool_runs_as_its_mode_lets_it() {
        let folder = std::env::temp_dir().join(format!("polybius-native-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (mut tools, _news) = Tools::new("t1", &folder, folder.clone(), "plan", permissions::Caller::Native, None, None);
        let file = folder.join("a.txt");
        let path = file.to_str().unwrap();
        // In plan mode, nothing is written; reading goes.
        let refused = tools.run("file_write", &json!({ "file_path": path, "content": "x" })).await;
        assert!(refused.is_error && refused.text.contains("plan mode") && !file.exists());
        std::fs::write(&file, "hello\n").unwrap();
        assert_eq!(tools.run("file_read", &json!({ "file_path": path })).await.text, "     1\thello\n");
        // Its plan put to the people: nobody to ask here, so it stays in plan mode.
        assert!(tools.run(PLAN, &json!({ "plan": "Do it." })).await.is_error);
        assert_eq!(tools.mode, "plan");
        // In bypass, it writes; a tool it does not have says so; its list is kept.
        tools.mode = "bypass".into();
        assert!(!tools.run("file_edit", &json!({ "file_path": path, "old_string": "hello", "new_string": "bye" })).await.is_error);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "bye\n");
        assert!(tools.run("parties", &json!({})).await.is_error, "no workspace socket here");
        tools.run("todo_write", &json!({ "todos": [{ "content": "A", "status": "pending" }] })).await;
        assert_eq!(tools.todos[0]["content"], "A");
        let ill = tools.run("shell", &json!({ INVALID: "{\"comm" })).await;
        assert!(ill.is_error && ill.text.contains("not a whole JSON object"));
        // An answer too long is kept whole in a file, its start and its end given.
        let long = tools.run("shell", &json!({ "command": "head -c 300000 /dev/zero | tr '\\0' a; echo; echo end" })).await;
        assert!(long.text.len() < MOST_ANSWER + 1000 && long.text.contains("whole output is in"), "{}", long.text.len());
        let spilled = tools.bounded("x", Outcome::ok("é".repeat(80_000)));
        assert!(spilled.text.contains("too long to give whole") && spilled.text.len() < MOST_ANSWER + 1000);
        let path = spilled.text.split(" is in ").nth(1).unwrap().split(':').next().unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "é".repeat(80_000));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
