//! The conversation of a session of Polybius's harness: its messages in a form of its own, whatever API its model
//! speaks (see `model`), so a session goes on when its model or its provider changes. Kept as it grows, one JSON line
//! for each message (and for each change of its plan, see `tools::todo`), in the place's own folder outside the agent's
//! (`harness::native`, bound into the container): a line is written whole or not at all, so a process killed mid-step
//! (a Stop, a restart) leaves the conversation as it was after its last step, and a resumed session loads it.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who wrote a message: the people (and the tools' results, and Polybius's notes), or the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One message of the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
}

impl Message {
    /// A message of the people's, of one text.
    pub fn user(text: impl Into<String>) -> Message {
        Message { role: Role::User, content: vec![Block::Text { text: text.into() }] }
    }

    /// Its text, its blocks of text joined.
    pub fn text(&self) -> String {
        let texts: Vec<&str> = self
            .content
            .iter()
            .filter_map(|b| match b {
                Block::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        texts.join("\n\n")
    }

    /// The tool uses it asks for.
    pub fn tool_uses(&self) -> Vec<(&str, &str, &Value)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                Block::ToolUse { id, name, input } => Some((id.as_str(), name.as_str(), input)),
                _ => None,
            })
            .collect()
    }
}

/// A picture, as a tool gave it: its type (`image/png`), and its bytes in base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub media_type: String,
    pub data: String,
}

/// A part of a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    /// What the model thought, as its API gave it: Anthropic's with its signature (given back as it came), others'
    /// without (an OpenAI-compatible model's `reasoning_content`).
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// What the model thought that its API gave back sealed (Anthropic's `redacted_thinking`).
    Redacted {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        text: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
}

/// One line of a conversation's file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Message { message: Message },
    Todos { todos: Value },
}

/// A session's conversation, kept in its file.
pub struct Conversation {
    path: PathBuf,
    pub messages: Vec<Message>,
    /// The agent's plan, as its todo tool last set it.
    pub todos: Value,
}

/// What a tool use left without its result is answered, when a session goes on after its process was stopped mid-step.
pub const INTERRUPTED: &str = "This tool's use was interrupted: the session stopped before it ended. Look at what it may \
                               have done before you do it again.";

impl Conversation {
    /// The file of the session `session`, in `folder`.
    pub fn file(folder: &Path, session: &str) -> PathBuf {
        folder.join(format!("{session}.jsonl"))
    }

    /// A new conversation, in `path` (any file there is set aside: a session id is used once).
    pub fn new(path: PathBuf) -> Conversation {
        if path.exists() {
            let _ = std::fs::rename(&path, path.with_extension("jsonl.before"));
        }
        Conversation { path, messages: Vec::new(), todos: Value::Array(Vec::new()) }
    }

    /// The conversation kept in `path`, if there is one: its lines read (a last line cut short is left out), and the
    /// tool uses left without their results answered as interrupted.
    pub fn load(path: PathBuf) -> Option<Conversation> {
        let file = std::fs::File::open(&path).ok()?;
        let mut conversation = Conversation { path, messages: Vec::new(), todos: Value::Array(Vec::new()) };
        for line in std::io::BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<Line>(&line) {
                Ok(Line::Message { message }) => conversation.messages.push(message),
                Ok(Line::Todos { todos }) => conversation.todos = todos,
                Err(_) => {}
            }
        }
        let unanswered = conversation.unanswered();
        if !unanswered.is_empty() {
            let results = unanswered
                .into_iter()
                .map(|id| Block::ToolResult { id, text: INTERRUPTED.into(), is_error: true, images: Vec::new() })
                .collect();
            conversation.push(Message { role: Role::User, content: results });
        }
        Some(conversation)
    }

    /// The ids of the last message's tool uses, if it is the model's and no result followed.
    fn unanswered(&self) -> Vec<String> {
        match self.messages.last() {
            Some(last) if last.role == Role::Assistant => last.tool_uses().iter().map(|(id, ..)| (*id).to_owned()).collect(),
            _ => Vec::new(),
        }
    }

    /// Adds a message, and keeps it.
    pub fn push(&mut self, message: Message) {
        self.keep(&Line::Message { message: message.clone() });
        self.messages.push(message);
    }

    /// Sets the agent's plan, and keeps it.
    pub fn set_todos(&mut self, todos: Value) {
        self.keep(&Line::Todos { todos: todos.clone() });
        self.todos = todos;
    }

    /// Writes one line at the file's end, whole (a failure is said on the error output: the conversation goes on in
    /// memory).
    fn keep(&self, line: &Line) {
        let Ok(mut text) = serde_json::to_string(line) else { return };
        text.push('\n');
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(text.as_bytes()));
        if let Err(e) = written {
            eprintln!("The conversation could not be kept in {}: {e}", self.path.display());
        }
    }
}

/// Removes the conversations in `folder` but the `kept` newest (and `current`), each with what was set aside of it.
pub fn prune(folder: &Path, current: &Path, kept: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p != current)
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    found.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
    for (_, path) in found.into_iter().skip(kept) {
        let _ = std::fs::remove_file(path.with_extension("jsonl.before"));
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_conversation_is_kept_line_by_line_and_loaded_whole() {
        let folder = std::env::temp_dir().join(format!("polybius-conversation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = Conversation::file(&folder, "s1");
        let mut conversation = Conversation::new(path.clone());
        conversation.push(Message::user("List the files."));
        let asked = Message {
            role: Role::Assistant,
            content: vec![
                Block::Thinking { text: "Glob it.".into(), signature: Some("sig".into()) },
                Block::ToolUse { id: "t1".into(), name: "Glob".into(), input: json!({ "pattern": "*" }) },
            ],
        };
        conversation.push(asked.clone());
        conversation.set_todos(json!([{ "content": "List", "status": "in_progress" }]));
        // (A line cut short by a kill is left out.)
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"message\":{\"role\":").unwrap();
        let loaded = Conversation::load(path.clone()).unwrap();
        assert_eq!(loaded.messages.len(), 3, "the tool use left unanswered is answered");
        assert_eq!(loaded.messages[1], asked);
        assert_eq!(loaded.todos[0]["status"], "in_progress");
        let Block::ToolResult { id, is_error, .. } = &loaded.messages[2].content[0] else { panic!() };
        assert_eq!((id.as_str(), *is_error), ("t1", true));
        // Loaded again, nothing more is added: the answer was kept.
        assert_eq!(Conversation::load(path.clone()).unwrap().messages.len(), 3);
        assert!(Conversation::load(folder.join("none.jsonl")).is_none());
        // A new one with the same id sets the old one aside.
        let fresh = Conversation::new(path.clone());
        assert!(fresh.messages.is_empty() && path.with_extension("jsonl.before").exists());
        // Only the newest are kept.
        for n in 0..4 {
            std::fs::write(folder.join(format!("old{n}.jsonl")), "").unwrap();
        }
        prune(&folder, &path, 2);
        let left = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
            .count();
        assert_eq!(left, 2, "two kept besides the current one, which has no file yet");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
