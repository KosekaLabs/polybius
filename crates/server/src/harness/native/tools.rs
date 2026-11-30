//! The harness's tools, run in the agent's container by the agent's own process: those for code (`files`, `search`,
//! `shell`, `fetch`, and the plan, `TodoWrite`), named as Claude Code names its own so a step reads the same whatever
//! the harness (see `harness::claude_code::tool`), and the workspace tools (`workspace`). What its permission mode does
//! not let through on its own is asked of the people in the conversation, through the same relay and the same cards as
//! Claude Code's requests (see `permissions`).

pub mod fetch;
pub mod files;
pub mod search;
pub mod shell;
pub mod workspace;

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{
    conversation::Image,
    model::ToolSpec,
    permissions::{self, Decision},
};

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

/// The session's tools, and what they keep between uses.
pub struct Tools {
    pub seen: files::Seen,
    pub shell: shell::Shell,
    pub workspace: Option<workspace::Workspace>,
    /// The approvals' socket, when what the mode does not allow can be asked about.
    pub approvals: Option<PathBuf>,
    /// The permission mode (see `agents::PERMISSIONS`): plan becomes accept edits once its plan is approved.
    pub mode: String,
    /// The agent's home, where it may change files as its own.
    pub home: PathBuf,
    pub client: reqwest::Client,
}

/// The plan's tool: the agent's list of what it does, as Claude Code's.
const TODO: &str = "TodoWrite";
/// The tool that puts a plan to the people, in plan mode.
pub const PLAN: &str = "ExitPlanMode";

impl Tools {
    /// The tools, as the model is offered them (in plan mode, with the tool to put the plan to the people).
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = files::specs()
            .into_iter()
            .chain(search::specs())
            .chain(shell::specs())
            .chain(fetch::specs())
            .chain([todo_spec()])
            .map(|(name, description, schema)| ToolSpec { name: name.into(), description: description.into(), schema })
            .collect();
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
        if let Some(workspace) = &self.workspace {
            specs.extend(workspace.specs().into_iter().map(|(name, description, schema)| ToolSpec {
                name,
                description,
                schema,
            }));
        }
        specs
    }

    /// Uses the tool `name` with `input`, as its permission mode lets it (asked of the people where it must be): what
    /// it gave back. The plan's tool is the loop's (see `todo`).
    pub async fn run(&mut self, name: &str, input: &Value) -> Outcome {
        if let Some(written) = input.get(INVALID).and_then(Value::as_str) {
            let shown: String = written.chars().take(300).collect();
            return Outcome::error(format!(
                "Your call to {name} was not a whole JSON object (cut short, or ill-formed), so it did not run: {shown}"
            ));
        }
        if !self.specs().iter().any(|spec| spec.name == name) {
            return Outcome::error(format!("There is no tool {name}: use one of those you are given."));
        }
        match permissions::decide(&self.mode, name, input, &self.home) {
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
        let prefix = workspace::prefix();
        match name {
            "Read" => files::read(&mut self.seen, input),
            "Write" => files::write(&mut self.seen, input),
            "Edit" => files::edit(&mut self.seen, input),
            "Glob" => search::glob(input, &self.cwd()),
            "Grep" => search::grep(input, &self.cwd()),
            "Bash" => {
                let ceiling = match &self.workspace {
                    Some(workspace) => workspace.ceiling_ms().await,
                    None => crate::bash_gate::CEILING_MS,
                };
                self.shell.bash(input, ceiling).await
            }
            "KillShell" => self.shell.kill(input).await,
            "WebFetch" => fetch::fetch(&self.client, input).await,
            other => match (other.strip_prefix(&prefix), &self.workspace) {
                (Some(tool), Some(workspace)) => workspace.call(tool, input).await,
                _ => Outcome::error(format!("There is no tool {other}: use one of those you are given.")),
            },
        }
    }

    /// The folder commands run in now, where a search starts by default.
    fn cwd(&self) -> PathBuf {
        self.shell.cwd()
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
        let (name, input) = (name.to_owned(), input.clone());
        let asked = tokio::task::spawn_blocking(move || crate::approvals::ask_over(&socket, &name, &input)).await;
        asked.unwrap_or_else(|e| Err(format!("Polybius could not ask the team ({e}), so it is not allowed.")))
    }
}

/// `TodoWrite`: the agent's plan as a list, each item with its state; what it answers, and the list to keep.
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
    let said =
        if lines.is_empty() { "The list is empty now.".to_owned() } else { format!("The list now:\n{}", lines.join("\n")) };
    (Outcome::ok(said), Some(Value::Array(todos.clone())))
}

fn todo_spec() -> (&'static str, &'static str, Value) {
    (
        TODO,
        "Keeps your list of what to do in this work, whole each time: each item with its `content`, its `status` \
         (pending, in_progress, completed; one in progress at a time) and its `activeForm` (what you are doing, as \
         people see it: \"Running the tests\"). Use it for work of several steps, and keep it current as you go.",
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": { "type": "string" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                            "activeForm": { "type": "string" },
                        },
                        "required": ["content", "status"],
                    },
                },
            },
            "required": ["todos"],
        }),
    )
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
    }
}
