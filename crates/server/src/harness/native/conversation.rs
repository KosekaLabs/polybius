//! The conversation of a session of Polybius's harness: its messages in a form of its own, whatever API its model
//! speaks (see `model`), so a session goes on when its model or its provider changes. Kept as it grows, one JSON line
//! for each message (and for each change of its plan, see `tools::todo`, and of its permission mode, its plan approved),
//! in the place's own folder outside the agent's (`harness::native`, bound into the container): a process killed
//! mid-step (a Stop, a restart) leaves the conversation as it was after its last whole line, and a resumed session loads
//! it, mended (`Conversation::load`: a torn last line cut off, every tool use left unanswered answered as interrupted).
//! When the conversation grows too long for its model's window, the harness compacts it (see `compact`): the file is
//! written anew, whole, its older messages replaced by their summary (`Conversation::compacted`), the file before kept
//! beside it as `<session>.<n>.jsonl`, so nothing the agent said or was told is lost to the people who look into it.
//! The file is the agent's own, as Claude Code's transcripts are its own: it is the conversation the agent had, read and
//! written by its harness in its container, never by Polybius, which keeps what it needs of a session apart.

use std::{
    io::Write,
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
    Message {
        message: Message,
    },
    Todos {
        todos: Value,
    },
    /// The permission mode it switched to (plan approved: accept edits).
    Mode {
        mode: String,
    },
    /// The conversation was compacted: the first line of the file written anew (see `Conversation::compacted`).
    Compacted {
        compacted: Compaction,
    },
}

/// A compaction of a conversation, as its file's first line keeps it: when (in milliseconds since the epoch), how many
/// of its messages were replaced by their summary, and about how many tokens the conversation held before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compaction {
    pub at: i64,
    pub replaced: usize,
    pub before_tokens: u64,
}

/// A session's conversation, kept in its file.
pub struct Conversation {
    path: PathBuf,
    pub messages: Vec<Message>,
    /// The agent's plan, as its todo tool last set it.
    pub todos: Value,
    /// The permission mode it switched to in the session, if it did (its plan approved).
    pub mode: Option<String>,
    /// Its last compaction, if it was compacted, and how many its file tells of (its first line's, as each file written
    /// anew starts with the one that made it).
    pub compacted: Option<Compaction>,
    pub compactions: usize,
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
        Conversation::empty(path)
    }

    /// A conversation with nothing in it yet, kept in `path`.
    fn empty(path: PathBuf) -> Conversation {
        Conversation {
            path,
            messages: Vec::new(),
            todos: Value::Array(Vec::new()),
            mode: None,
            compacted: None,
            compactions: 0,
        }
    }

    /// The conversation kept in `path`, if there is one: its lines read, and made whole for a model to read it again.
    /// A last line cut short (the process killed as it wrote it) is cut off the file, so what is written next starts a
    /// line of its own; and every tool use left without its result, wherever it is (the session stopped mid-step, then
    /// went on), is answered as interrupted right after it, as both APIs ask (a result with no use before it goes), the
    /// file written anew when anything was mended.
    pub fn load(path: PathBuf) -> Option<Conversation> {
        let bytes = std::fs::read(&path).ok()?;
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |end| end + 1);
        if whole < bytes.len() {
            let cut = std::fs::OpenOptions::new().write(true).open(&path).and_then(|file| file.set_len(whole as u64));
            if let Err(e) = cut {
                eprintln!("The line cut short at the end of {} could not be taken off: {e}", path.display());
            }
        }
        let mut conversation = Conversation::empty(path);
        for line in bytes[..whole].split(|b| *b == b'\n') {
            match serde_json::from_slice::<Line>(line) {
                Ok(Line::Message { message }) => conversation.messages.push(message),
                Ok(Line::Todos { todos }) => conversation.todos = todos,
                Ok(Line::Mode { mode }) => conversation.mode = Some(mode),
                Ok(Line::Compacted { compacted }) => {
                    conversation.compacted = Some(compacted);
                    conversation.compactions += 1;
                }
                Err(_) => {}
            }
        }
        if mended(&mut conversation.messages) {
            conversation.rewrite();
        }
        Some(conversation)
    }

    /// Writes the file anew, whole, from what it holds (then names it, so a failure leaves the one before): after its
    /// messages were mended.
    pub fn rewrite(&self) {
        let partial = self.written_aside(&self.messages, self.compacted.as_ref());
        if let Err(e) = partial.and_then(|partial| std::fs::rename(&partial, &self.path)) {
            eprintln!("The conversation could not be written anew in {}: {e}", self.path.display());
        }
    }

    /// The conversation compacted: its messages are `messages` from now on (the summary of those before, then the
    /// newest as they were, see `compact`), and its file is written anew with them, whole, its first line saying so
    /// (`compaction`), its plan and its mode after them as before. The file before is kept beside it, as
    /// `<session>.<n>.jsonl` (`n` one more than the last kept so, see `prune` for how many are kept), by a second name
    /// given to it before the new one takes its place, so that at every moment the session's file is whole, the one
    /// before or the one after. Where the file before was kept, or why the conversation could not be written anew (it
    /// is then left as it was, in the file and in memory).
    pub fn compacted(&mut self, messages: Vec<Message>, compaction: Compaction) -> Result<PathBuf, String> {
        let partial = self
            .written_aside(&messages, Some(&compaction))
            .map_err(|e| format!("the compacted conversation could not be written in {}: {e}", self.path.display()))?;
        let kept = self.next_kept();
        // (A second name for the file before; where the folder takes none, a copy.)
        let set_aside = std::fs::hard_link(&self.path, &kept).or_else(|_| std::fs::copy(&self.path, &kept).map(|_| ()));
        if let Err(e) = set_aside
            && self.path.exists()
        {
            let _ = std::fs::remove_file(&partial);
            return Err(format!("the conversation before could not be kept as {}: {e}", kept.display()));
        }
        if let Err(e) = std::fs::rename(&partial, &self.path) {
            let _ = std::fs::remove_file(&partial);
            return Err(format!("the compacted conversation could not take the place of {}: {e}", self.path.display()));
        }
        self.messages = messages;
        self.compacted = Some(compaction);
        self.compactions += 1;
        Ok(kept)
    }

    /// The name the file is kept by as it is compacted: `<session>.<n>.jsonl`, `n` one more than the largest kept so.
    fn next_kept(&self) -> PathBuf {
        let folder = self.path.parent().unwrap_or(Path::new("."));
        let session = self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let prefix = format!("{session}.");
        let last = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.strip_prefix(&prefix)?.strip_suffix(".jsonl")?.parse::<u64>().ok()
            })
            .max()
            .unwrap_or(0);
        folder.join(format!("{session}.{}.jsonl", last + 1))
    }

    /// The file as it would be with `messages` (after the line of its last compaction, if any), written whole beside
    /// it (`<session>.jsonl.part`), for it to be named in its place: where it was written.
    fn written_aside(&self, messages: &[Message], compaction: Option<&Compaction>) -> std::io::Result<PathBuf> {
        let mut lines: Vec<Line> = compaction.map(|c| Line::Compacted { compacted: c.clone() }).into_iter().collect();
        lines.extend(messages.iter().map(|m| Line::Message { message: m.clone() }));
        if self.todos.as_array().is_none_or(|t| !t.is_empty()) {
            lines.push(Line::Todos { todos: self.todos.clone() });
        }
        if let Some(mode) = &self.mode {
            lines.push(Line::Mode { mode: mode.clone() });
        }
        let mut text = String::new();
        for line in &lines {
            if let Ok(json) = serde_json::to_string(line) {
                text.push_str(&json);
                text.push('\n');
            }
        }
        let partial = self.path.with_extension("jsonl.part");
        std::fs::write(&partial, text)?;
        Ok(partial)
    }

    /// The file it is kept in.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Adds a message, and keeps it.
    pub fn push(&mut self, message: Message) {
        self.keep(&Line::Message { message: message.clone() });
        self.messages.push(message);
    }

    /// Keeps the permission mode it switched to.
    pub fn set_mode(&mut self, mode: &str) {
        self.keep(&Line::Mode { mode: mode.to_owned() });
        self.mode = Some(mode.to_owned());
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

/// Mends a conversation for a model to read it (see `Conversation::load`): each of the model's tool uses answered in
/// the people's message right after it (an interrupted result put in for any that is not), and every result that
/// answers no use right before it taken out. Whether anything changed.
fn mended(messages: &mut Vec<Message>) -> bool {
    let mut changed = false;
    let mut i = 0;
    while i < messages.len() {
        if messages[i].role != Role::Assistant {
            let asked: Vec<String> = match i.checked_sub(1).map(|p| &messages[p]) {
                Some(before) if before.role == Role::Assistant => {
                    before.tool_uses().iter().map(|(id, ..)| (*id).to_owned()).collect()
                }
                _ => Vec::new(),
            };
            let kept = messages[i].content.len();
            messages[i].content.retain(|b| !matches!(b, Block::ToolResult { id, .. } if !asked.contains(id)));
            changed |= messages[i].content.len() != kept;
            if messages[i].content.is_empty() {
                messages.remove(i);
                continue;
            }
            i += 1;
            continue;
        }
        let asked: Vec<String> = messages[i].tool_uses().iter().map(|(id, ..)| (*id).to_owned()).collect();
        let answered: Vec<String> = messages
            .get(i + 1)
            .filter(|next| next.role == Role::User)
            .map(|next| {
                next.content
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolResult { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let missing: Vec<Block> = asked
            .iter()
            .filter(|id| !answered.contains(id))
            .map(|id| Block::ToolResult { id: id.clone(), text: INTERRUPTED.into(), is_error: true, images: Vec::new() })
            .collect();
        if !missing.is_empty() {
            changed = true;
            match messages.get_mut(i + 1).filter(|next| next.role == Role::User) {
                Some(next) => {
                    let rest = std::mem::take(&mut next.content);
                    next.content = missing.into_iter().chain(rest).collect();
                }
                None => messages.insert(i + 1, Message { role: Role::User, content: missing }),
            }
        }
        i += 1;
    }
    changed
}

/// Removes the conversations in `folder` but the `kept` newest (and `current`), each with what was set aside of it: the
/// files a compacted conversation was kept by before (`<session>.<n>.jsonl`) count among them, so a session that goes
/// on for long keeps its latest few.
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
        // The torn line is cut off the file, and the answer kept: loaded again, nothing more is added.
        assert!(std::fs::read(&path).unwrap().ends_with(b"\n"));
        assert_eq!(Conversation::load(path.clone()).unwrap().messages.len(), 3);
        // What is added after a torn line starts a line of its own.
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"todos\":[").unwrap();
        let mut again = Conversation::load(path.clone()).unwrap();
        again.push(Message::user("Go on."));
        assert_eq!(Conversation::load(path.clone()).unwrap().messages.len(), 4);
        assert!(Conversation::load(folder.join("none.jsonl")).is_none());
        // A tool use left unanswered in the middle of the history is answered right after it; a result that answers
        // nothing goes.
        let middle = Conversation::file(&folder, "s2");
        let mut broken = Conversation::new(middle.clone());
        broken.push(Message::user("A."));
        broken.push(asked.clone());
        broken.push(Message::user("Meanwhile."));
        broken.push(Message { role: Role::Assistant, content: vec![Block::Text { text: "Ok.".into() }] });
        broken.push(Message {
            role: Role::User,
            content: vec![Block::ToolResult { id: "stray".into(), text: "x".into(), is_error: false, images: Vec::new() }],
        });
        broken.push(Message::user("B."));
        let mended = Conversation::load(middle.clone()).unwrap();
        let Block::ToolResult { id, text, .. } = &mended.messages[2].content[0] else { panic!("{:?}", mended.messages) };
        assert_eq!((id.as_str(), text.as_str()), ("t1", INTERRUPTED));
        assert_eq!(mended.messages[2].content[1], Block::Text { text: "Meanwhile.".into() });
        assert_eq!(mended.messages.len(), 5, "the stray result's message is gone");
        assert_eq!(Conversation::load(middle).unwrap().messages, mended.messages, "written anew, whole");
        // The mode it switched to is kept.
        let mut switched = Conversation::load(path.clone()).unwrap();
        switched.set_mode("accept-edits");
        assert_eq!(Conversation::load(path.clone()).unwrap().mode.as_deref(), Some("accept-edits"));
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
        assert_eq!(left, 2, "two kept besides the current one");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_compacted_conversation_is_written_anew_the_one_before_kept() {
        let folder = std::env::temp_dir().join(format!("polybius-compacted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = Conversation::file(&folder, "s1");
        let mut conversation = Conversation::new(path.clone());
        for n in 0..4 {
            conversation.push(Message::user(format!("Request {n}.")));
            conversation.push(Message { role: Role::Assistant, content: vec![Block::Text { text: format!("Done {n}.") }] });
        }
        conversation.set_todos(json!([{ "content": "Ship", "status": "pending" }]));
        conversation.set_mode("accept-edits");
        let before = conversation.messages.clone();
        let summary = Message::user("<summary>Requests 0 to 2, done.</summary>");
        let compacted: Vec<Message> = std::iter::once(summary.clone()).chain(before[6..].iter().cloned()).collect();
        let compaction = Compaction { at: 1_700_000_000_000, replaced: 6, before_tokens: 90_000 };
        let kept = conversation.compacted(compacted.clone(), compaction.clone()).unwrap();
        assert_eq!(kept, folder.join("s1.1.jsonl"));
        assert_eq!((conversation.messages.clone(), conversation.compactions), (compacted.clone(), 1));
        // The file begins with its compaction, then its messages, its plan and its mode as before.
        let text = std::fs::read_to_string(&path).unwrap();
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first, json!({ "compacted": { "at": 1_700_000_000_000_i64, "replaced": 6, "before_tokens": 90_000 } }));
        let loaded = Conversation::load(path.clone()).unwrap();
        assert_eq!(loaded.messages, compacted);
        assert_eq!((loaded.compacted.as_ref(), loaded.compactions), (Some(&compaction), 1));
        assert_eq!((loaded.todos[0]["content"].as_str(), loaded.mode.as_deref()), (Some("Ship"), Some("accept-edits")));
        // The one before is kept whole, beside it.
        assert_eq!(Conversation::load(kept.clone()).unwrap().messages, before);
        // Written anew (mended), its compaction stays; compacted again, the next one before is kept by the next number.
        loaded.rewrite();
        let mut again = Conversation::load(path.clone()).unwrap();
        assert_eq!(again.compacted, Some(compaction.clone()));
        again.push(Message::user("Request 4."));
        let second = again.compacted(vec![Message::user("<summary>All of it.</summary>")], compaction).unwrap();
        assert_eq!(second, folder.join("s1.2.jsonl"));
        assert_eq!(Conversation::load(second).unwrap().messages.len(), compacted.len() + 1);
        assert_eq!(Conversation::load(path).unwrap().messages.len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
