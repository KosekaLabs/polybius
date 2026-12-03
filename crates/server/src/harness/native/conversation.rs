//! The conversation of a session of Polybius's harness: its messages in a form of its own, whatever API its model
//! speaks (see `model`), so a session goes on when its model or its provider changes. Kept as it grows, one JSON line
//! for each message (and for each change of its plan, see `tools::todo`, and of a model's window learnt, see `run`), in
//! the session's own folder outside the agent's home (`harness::native`, bound into the container): a process killed mid-step (a Stop, a restart) leaves the conversation as it was after its last
//! whole line, and a resumed session loads it, mended (`Conversation::load`: a torn last line cut off, every tool use
//! left unanswered answered as interrupted).
//!
//! The file is only ever added to, never written anew: what changes the conversation otherwise is a line of its own,
//! which `load` replays in order. A compaction (see `compact`) is a line holding the summary and where the newest
//! messages kept as they were begin (`Compaction`): from it on, the conversation is the summary, then those; a
//! conversation mended (`Mended`) says from which message on it is as the line holds it. So nothing the agent said or
//! was told is ever lost to the people who look into the file, and a process killed while it compacts leaves the
//! conversation whole, the one before or the one after. The lines that matter so are written through to the disk
//! (`sync_all`) before the conversation goes on.
//! The file is the agent's own, as Claude Code's transcripts are its own: it is the conversation the agent had, read and
//! written by its harness in its container, never by Polybius, which keeps what it needs of a session apart. A session
//! running holds a lock on its file, so that another's harness pruning the folder never takes it (`prune`).

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::providers::Api;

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
        Message { role: Role::User, content: vec![Block::text(text)] }
    }

    /// Its text, its blocks of text joined.
    pub fn text(&self) -> String {
        let texts: Vec<&str> = self
            .content
            .iter()
            .filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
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
                Block::ToolUse { id, name, input, .. } => Some((id.as_str(), name.as_str(), input)),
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
        /// Gemini's seal on the part it came in, when it had one (see `Seal`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seal: Option<Seal>,
    },
    /// What the model thought, as its API gave it: Anthropic's with its signature (given back as it came), OpenAI's
    /// Responses' and Gemini's with their seal (see `Seal`), others' with neither (an OpenAI-compatible model's
    /// `reasoning_content`).
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seal: Option<Seal>,
    },
    /// What the model thought that its API gave back sealed (Anthropic's `redacted_thinking`).
    Redacted {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        /// Gemini's seal on the part it came in, when it had one (see `Seal`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seal: Option<Seal>,
        /// The model that named its id, when that model's API gives its own ids back to it alone (Gemini's, see
        /// `model::gemini_body`); none when the harness named it, or its API takes any id back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        named_by: Option<String>,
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

impl Block {
    /// A text as the harness or most APIs give it: no seal (see `Block::Text`).
    pub fn text(text: impl Into<String>) -> Block {
        Block::Text { text: text.into(), seal: None }
    }

    /// A tool use as the harness or most APIs name it: no seal, and an id any model takes back (see `Block::ToolUse`).
    pub fn tool_use(id: impl Into<String>, name: impl Into<String>, input: Value) -> Block {
        Block::ToolUse { id: id.into(), name: name.into(), input, seal: None, named_by: None }
    }
}

/// What a model sealed a part of its answer with, through its API, to be given back with it, to that model alone
/// (another, even of the same API, could not check it): OpenAI's Responses' reasoning (`encrypted_content`, its
/// thoughts sealed) and Gemini's `thoughtSignature` (on the part it came in), which models that think between tool
/// calls need back. A seal kept before seals named their model names none, and is given back to none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seal {
    pub api: Api,
    #[serde(default)]
    pub model: String,
    pub data: String,
}

impl Seal {
    /// Its data, if the model `model` sealed it through `api`.
    pub fn of<'a>(seal: Option<&'a Seal>, api: Api, model: &str) -> Option<&'a str> {
        seal.filter(|s| s.api == api && !s.model.is_empty() && s.model == model).map(|s| s.data.as_str())
    }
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
    /// The conversation was compacted (see `Compaction`).
    Compacted {
        compacted: Compaction,
    },
    /// The conversation was mended (see `Mended`).
    Mended {
        mended: Mended,
    },
    /// A model's window, as its provider said it (see `Conversation::windows`).
    Window {
        window: Window,
    },
    /// The lines of the file (numbered from 1) found that could not be read, once they were told (see
    /// `Conversation::unread`): loaded again, they are not told again.
    Unread {
        unread: Vec<usize>,
    },
}

/// A compaction of a conversation, as its line keeps it: when (in milliseconds since the epoch), how many of its
/// messages were replaced by their summary, about how many tokens the conversation held before, the summary's message
/// (as the model reads it, see `compact::summary_message`), and the messages kept as they were after it: the messages
/// that opened the turn under way (`opening`, kept here whole, as they come before the cut) and the conversation's own
/// from `from` on (an index into its messages as they were when it was compacted).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compaction {
    pub at: i64,
    pub replaced: usize,
    pub before_tokens: u64,
    pub summary: String,
    pub from: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opening: Vec<Message>,
}

impl Compaction {
    /// The conversation `messages` after it: the summary, the opening messages, then those from `from` on.
    fn apply(&self, messages: &mut Vec<Message>) {
        let tail = messages.split_off(self.from.min(messages.len()));
        *messages = std::iter::once(Message::user(self.summary.clone())).chain(self.opening.iter().cloned()).chain(tail).collect();
    }
}

/// A conversation mended (see `mended`, `model::mend`): its messages from `from` on are `messages`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mended {
    pub from: usize,
    pub messages: Vec<Message>,
}

/// A model's window, in tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub model: String,
    pub tokens: u64,
}

/// A session's conversation, kept in its file.
pub struct Conversation {
    path: PathBuf,
    pub messages: Vec<Message>,
    /// The agent's plan, as its todo tool last set it.
    pub todos: Value,
    /// The windows its models' providers said they have, by model, when they said it (an overflow's words, see
    /// `model::stated_window`): kept for the session, as the catalog may not say it, or say it wrong.
    pub windows: BTreeMap<String, u64>,
    /// The whole lines of its file (numbered from 1) that could not be read as it loaded, and were not told before:
    /// what they held is not in the conversation, and the session is to say so (see `told_unread`).
    pub unread: Vec<usize>,
    /// Its file, opened and locked while the session runs (see `prune`).
    _lock: Option<std::fs::File>,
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
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(&path);
        Conversation::empty(path)
    }

    /// A conversation with nothing in it yet, kept in `path` (its file locked, when it can be opened).
    fn empty(path: PathBuf) -> Conversation {
        let lock = std::fs::File::open(&path).ok().filter(|file| file.try_lock_shared().is_ok());
        Conversation {
            path,
            messages: Vec::new(),
            todos: Value::Array(Vec::new()),
            windows: BTreeMap::new(),
            unread: Vec::new(),
            _lock: lock,
        }
    }

    /// The conversation kept in `path`, if there is one: its lines replayed in order (a compaction, a mending, each
    /// from where it says), and made whole for a model to read it again. A last line cut short (the process killed as
    /// it wrote it) is cut off the file, so what is written next starts a line of its own; and every tool use left
    /// without its result, wherever it is (the session stopped mid-step, then went on), is answered as interrupted
    /// right after it, as the four APIs ask (a result with no use before it goes), the mending kept as a line of its
    /// own. A whole line that cannot be read is left out, and noted (`unread`) for the session to say, never passed over
    /// in silence.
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
        let (mut unread, mut told) = (Vec::new(), Vec::new());
        for (number, line) in bytes[..whole].split(|b| *b == b'\n').enumerate() {
            // (An empty line holds nothing: the piece after the last line's end, say.)
            if line.trim_ascii().is_empty() {
                continue;
            }
            match serde_json::from_slice::<Line>(line) {
                Ok(Line::Message { message }) => conversation.messages.push(message),
                Ok(Line::Todos { todos }) => conversation.todos = todos,
                Ok(Line::Compacted { compacted }) => compacted.apply(&mut conversation.messages),
                Ok(Line::Mended { mended }) => {
                    conversation.messages.truncate(mended.from);
                    conversation.messages.extend(mended.messages);
                }
                Ok(Line::Window { window }) => {
                    conversation.windows.insert(window.model, window.tokens);
                }
                Ok(Line::Unread { unread }) => told.extend(unread),
                Err(_) => unread.push(number + 1),
            }
        }
        conversation.unread = unread.into_iter().filter(|n| !told.contains(n)).collect();
        let before = conversation.messages.clone();
        if mended(&mut conversation.messages) {
            conversation.mended_from(&before);
        }
        Some(conversation)
    }

    /// Notes that the lines found unread as it loaded were told (see `unread`), so that they are not told again.
    pub fn told_unread(&mut self) {
        let unread = std::mem::take(&mut self.unread);
        if !unread.is_empty() {
            self.keep_synced(&Line::Unread { unread });
        }
    }

    /// Keeps the conversation as it is now, mended from what it was (`before`): a line that says from which message
    /// on it differs, and what it holds from there.
    pub fn mended_from(&self, before: &[Message]) {
        let from = before.iter().zip(&self.messages).take_while(|(was, is)| was == is).count();
        let mended = Mended { from, messages: self.messages[from..].to_vec() };
        self.keep_synced(&Line::Mended { mended });
    }

    /// The conversation compacted (see `compact`): `compaction` says what replaces what, and its line is added to the
    /// file, written through to the disk, before the conversation in memory changes. Why it could not be kept, if it
    /// could not (the conversation is then as it was, in the file and in memory).
    pub fn compacted(&mut self, compaction: Compaction) -> Result<(), String> {
        self.write(&Line::Compacted { compacted: compaction.clone() }, true)
            .map_err(|e| format!("the compacted conversation could not be kept in {}: {e}", self.path.display()))?;
        compaction.apply(&mut self.messages);
        Ok(())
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

    /// Keeps the window `model`'s provider said it has.
    pub fn set_window(&mut self, model: &str, tokens: u64) {
        if self.windows.get(model) != Some(&tokens) {
            self.keep(&Line::Window { window: Window { model: model.to_owned(), tokens } });
            self.windows.insert(model.to_owned(), tokens);
        }
    }

    /// Writes one line at the file's end, whole (a failure is said on the error output: the conversation goes on in
    /// memory).
    fn keep(&self, line: &Line) {
        if let Err(e) = self.write(line, false) {
            eprintln!("The conversation could not be kept in {}: {e}", self.path.display());
        }
    }

    /// The same, written through to the disk.
    fn keep_synced(&self, line: &Line) {
        if let Err(e) = self.write(line, true) {
            eprintln!("The conversation could not be kept in {}: {e}", self.path.display());
        }
    }

    /// Writes one line at the file's end, whole, and through to the disk when `synced`.
    fn write(&self, line: &Line, synced: bool) -> std::io::Result<()> {
        let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
        text.push('\n');
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        file.write_all(text.as_bytes())?;
        if synced {
            file.sync_all()?;
        }
        Ok(())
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

/// How long a conversation's file is kept at least since it last changed, whatever else: a session kept for later (not
/// running, so not locked) goes on from it.
const PRUNED_AFTER: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 60 * 60);

/// Removes the conversations in `folder` but the `kept` newest (and `current`), each with what was set aside of it
/// (`.jsonl.before`). Never one that a session running holds (the folder is the place's, and several agents may work
/// there, each its own sessions: a running one holds a lock on its file, see `Conversation::empty`), nor one changed in
/// the last `PRUNED_AFTER`.
pub fn prune(folder: &Path, current: &Path, kept: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p != current)
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    found.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
    for (changed, path) in found.into_iter().skip(kept) {
        if changed.elapsed().is_ok_and(|age| age < PRUNED_AFTER) {
            continue;
        }
        let free = std::fs::File::open(&path).is_ok_and(|file| file.try_lock().is_ok());
        if !free {
            continue;
        }
        let _ = std::fs::remove_file(path.with_extension("jsonl.before"));
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("polybius-conversation-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_line_that_cannot_be_read_is_told_once_never_passed_over() {
        let folder = folder("unread");
        let path = Conversation::file(&folder, "s1");
        let mut conversation = Conversation::new(path.clone());
        conversation.push(Message::user("One."));
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"message\":{\"role\":7}}\n").unwrap();
        conversation.push(Message { role: Role::Assistant, content: vec![Block::text("Two.")] });
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"not json\n").unwrap();
        let mut loaded = Conversation::load(path.clone()).unwrap();
        assert_eq!(loaded.messages.len(), 2, "what can be read is loaded");
        assert_eq!(loaded.unread, [2, 4], "the others are noted, the last whole line too");
        loaded.told_unread();
        assert!(loaded.unread.is_empty());
        // Told once: loaded again, they are not told again; a new one is.
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"todos\"\n").unwrap();
        let again = Conversation::load(path.clone()).unwrap();
        assert_eq!(again.unread, [6]);
        assert_eq!(again.messages.len(), 2);
    }

    #[test]
    fn a_conversation_is_kept_line_by_line_and_loaded_whole() {
        let folder = folder("lines");
        let path = Conversation::file(&folder, "s1");
        let mut conversation = Conversation::new(path.clone());
        conversation.push(Message::user("List the files."));
        let asked = Message {
            role: Role::Assistant,
            content: vec![
                Block::Thinking { text: "Glob it.".into(), signature: Some("sig".into()), seal: None },
                Block::tool_use("t1", "Glob", json!({ "pattern": "*" })),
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
        assert_eq!(Conversation::load(path.clone()).unwrap().messages, loaded.messages);
        // What is added after a torn line starts a line of its own.
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"todos\":[").unwrap();
        let mut again = Conversation::load(path.clone()).unwrap();
        again.push(Message::user("Go on."));
        assert_eq!(Conversation::load(path.clone()).unwrap().messages.len(), 4);
        assert!(Conversation::load(folder.join("none.jsonl")).is_none());
        // A tool use left unanswered in the middle of the history is answered right after it; a result that answers
        // nothing goes. The mending is a line of its own: every line before it stays.
        let middle = Conversation::file(&folder, "s2");
        let mut broken = Conversation::new(middle.clone());
        broken.push(Message::user("A."));
        broken.push(asked.clone());
        broken.push(Message::user("Meanwhile."));
        broken.push(Message { role: Role::Assistant, content: vec![Block::text("Ok.")] });
        broken.push(Message {
            role: Role::User,
            content: vec![Block::ToolResult { id: "stray".into(), text: "x".into(), is_error: false, images: Vec::new() }],
        });
        broken.push(Message::user("B."));
        let lines = std::fs::read_to_string(&middle).unwrap().lines().count();
        let mended = Conversation::load(middle.clone()).unwrap();
        let Block::ToolResult { id, text, .. } = &mended.messages[2].content[0] else { panic!("{:?}", mended.messages) };
        assert_eq!((id.as_str(), text.as_str()), ("t1", INTERRUPTED));
        assert_eq!(mended.messages[2].content[1], Block::text("Meanwhile."));
        assert_eq!(mended.messages.len(), 5, "the stray result's message is gone");
        let text = std::fs::read_to_string(&middle).unwrap();
        assert_eq!(text.lines().count(), lines + 1);
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(last["mended"]["from"], 2);
        assert_eq!(Conversation::load(middle).unwrap().messages, mended.messages, "nothing more to mend");
        // A window learnt is kept.
        let mut switched = Conversation::load(path.clone()).unwrap();
        switched.set_window("kimi-k3.1-pro", 131_072);
        let reloaded = Conversation::load(path.clone()).unwrap();
        assert!(reloaded.unread.is_empty());
        assert_eq!(reloaded.windows.get("kimi-k3.1-pro"), Some(&131_072));
        // A new one with the same id sets the old one aside.
        drop((loaded, again, switched, reloaded));
        let fresh = Conversation::new(path.clone());
        assert!(fresh.messages.is_empty() && path.with_extension("jsonl.before").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_compaction_is_a_line_added_and_nothing_before_it_is_lost() {
        let folder = folder("compacted");
        let path = Conversation::file(&folder, "s1");
        let mut conversation = Conversation::new(path.clone());
        for n in 0..4 {
            conversation.push(Message::user(format!("Request {n}.")));
            let done = Block::text(format!("Done {n}."));
            conversation.push(Message { role: Role::Assistant, content: vec![done] });
        }
        conversation.set_todos(json!([{ "content": "Ship", "status": "pending" }]));
        let before = conversation.messages.clone();
        let written = std::fs::read_to_string(&path).unwrap();
        // The turn under way opened with request 3, kept after the summary; the newest from its answer on.
        let compaction = Compaction {
            at: 1_700_000_000_000,
            replaced: 6,
            before_tokens: 90_000,
            summary: "<summary>Requests 0 to 2, done.</summary>".into(),
            from: 7,
            opening: vec![before[6].clone()],
        };
        conversation.compacted(compaction.clone()).unwrap();
        let expected = vec![Message::user(compaction.summary.clone()), before[6].clone(), before[7].clone()];
        assert_eq!(conversation.messages, expected);
        // The file is what it was, and one line more: nothing before is lost.
        let now = std::fs::read_to_string(&path).unwrap();
        assert!(now.starts_with(&written));
        let last: Value = serde_json::from_str(now.lines().last().unwrap()).unwrap();
        assert_eq!(last["compacted"]["from"], 7);
        assert_eq!(last["compacted"]["summary"], "<summary>Requests 0 to 2, done.</summary>");
        // Loaded, it is rebuilt from that line; what came after goes on from there; the plan stays.
        let mut loaded = Conversation::load(path.clone()).unwrap();
        assert_eq!(loaded.messages, expected);
        assert_eq!(loaded.todos[0]["content"].as_str(), Some("Ship"));
        loaded.push(Message::user("Request 4."));
        // Compacted again: from the last such line on.
        let again = Compaction { summary: "<summary>All of it.</summary>".into(), from: 3, opening: Vec::new(), ..compaction };
        loaded.compacted(again).unwrap();
        let loaded = Conversation::load(path.clone()).unwrap();
        assert_eq!(loaded.messages, vec![Message::user("<summary>All of it.</summary>"), Message::user("Request 4.")]);
        // A torn line after it is cut off, and the compacted conversation loads as it was.
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"compacted\":{\"at\":").unwrap();
        assert_eq!(Conversation::load(path.clone()).unwrap().messages, loaded.messages);
        // Every message ever said is still in the file.
        let text = std::fs::read_to_string(&path).unwrap();
        for n in 0..5 {
            assert!(text.contains(&format!("Request {n}.")), "{n}");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn prune_keeps_the_newest_and_never_a_running_sessions_file() {
        let folder = folder("prune");
        let current = Conversation::file(&folder, "now");
        let _now = Conversation::new(current.clone());
        let old = std::time::SystemTime::now() - PRUNED_AFTER - std::time::Duration::from_secs(3600);
        let aged = |name: &str, back: u64| {
            let path = folder.join(format!("{name}.jsonl"));
            std::fs::write(&path, "").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old - std::time::Duration::from_secs(back)).unwrap();
            path
        };
        let paths: Vec<PathBuf> = (0..4).map(|n| aged(&format!("old{n}"), n)).collect();
        // Another agent's session runs on the oldest: it holds it.
        let running = Conversation::load(paths[3].clone()).unwrap();
        // One changed lately is kept, however many are newer.
        let recent = folder.join("recent.jsonl");
        std::fs::write(&recent, "").unwrap();
        prune(&folder, &current, 2);
        let left: Vec<bool> = paths.iter().map(|p| p.exists()).collect();
        assert_eq!(left, [true, false, false, true], "the newest kept, the running one kept");
        assert!(recent.exists() && current.exists());
        drop(running);
        prune(&folder, &current, 2);
        assert!(!paths[3].exists(), "once it no longer runs, it goes");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
