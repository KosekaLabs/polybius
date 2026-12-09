//! The logs: the workspace's, and each channel's. What happened, one Markdown file a day (UTC), each entry under its
//! time, never in git. The workspace's is in its folder (`logs/2026-11-22.md`); a channel's is in its data folder
//! (`logs/2026-11-22.md` there: its people see it, read only, in its Repo pane, and it is in the backups). Polybius writes
//! in them what an agent would need to trace back what went on: work beginning and ending (whose, where, for whom, how
//! it went), commits coming in, cards decided, updates and restarts, sessions' compactions, wake-ups, voice messages transcribed,
//! people joining, channels made and settings changed, tickets added and closed (see `tickets`), and errors (the workspace's, kind `error`, see `faults`). Agents
//! write a channel's with their `log` tool. A log is read by time, never by line: the `logs` tool takes a place and a
//! span, and Polybius gathers the entries from the day files, oldest first, each with its moment.
//!
//! A day file reads:
//!
//! ```text
//! # #polybius, 2026-11-22 (UTC)
//!
//! ## 12:04:31 UTC · work · Claude · thread k3j9x0aq2m7b
//! Claude began work for Ada.
//! ```
//!
//! The heading says when, what kind, who, and (in the workspace's log, or for a thread) where; the text follows.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use polybius_protocol::{Channel, ChannelKind, Id, Kind, Named};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::AppState;

/// What an entry is about: what Polybius writes, and what people and agents write (`note`).
pub mod kind {
    /// What a person or an agent wrote in the log (the `log` tool).
    pub const NOTE: &str = "note";
    /// A piece of an agent's work beginning or ending, for whom and how it went.
    pub const WORK: &str = "work";
    /// What Polybius said in a conversation of its own (where an agent's changes went, that its work was stopped…).
    pub const NOTICE: &str = "notice";
    /// Commits coming into a channel's repository.
    pub const COMMITS: &str = "commits";
    /// A card decided (a proposal approved or denied, commits let in or not, a terminal read).
    pub const CARD: &str = "card";
    /// Polybius updated, started or stopped.
    pub const SERVER: &str = "server";
    /// An agent's session compacted, or closed.
    pub const SESSION: &str = "session";
    /// An agent woken on its schedule.
    pub const WAKE: &str = "wake-up";
    /// A voice message transcribed, or not.
    pub const VOICE: &str = "voice";
    /// People joining, leaving, or changing roles; channels made, archived, their members.
    pub const PEOPLE: &str = "people";
    /// The workspace's settings, instructions or conduct changed.
    pub const SETTINGS: &str = "settings";
    /// Something that went wrong (the workspace's error log, see `faults`).
    pub const ERROR: &str = "error";
    /// A ticket added, moved, edited, started, waiting, done or dropped (see `tickets`).
    pub const TICKET: &str = "ticket";
    /// A channel's code published or refused, its publication turned on or off or sent elsewhere, and commits found in
    /// a repository it publishes to that Polybius did not push (see `mirror`).
    pub const PUBLISHING: &str = "publishing";
    /// Every kind, as the tools list them.
    pub const ALL: [&str; 14] =
        [NOTE, WORK, NOTICE, COMMITS, CARD, SERVER, SESSION, WAKE, VOICE, PEOPLE, SETTINGS, ERROR, TICKET, PUBLISHING];
}

/// A log: the workspace's, or a channel's (a direct conversation's entries go into the workspace's).
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // (Made for a moment, one at a time.)
pub enum Book {
    Workspace,
    Channel(Channel),
}

impl Book {
    /// The log of a conversation: its channel's, or the workspace's for a direct conversation.
    pub fn of(channel: &Channel) -> Self {
        match channel.kind {
            ChannelKind::Direct => Self::Workspace,
            _ => Self::Channel(channel.clone()),
        }
    }

    /// Its folder of day files.
    pub fn folder(&self, state: &AppState) -> Option<PathBuf> {
        match self {
            Self::Workspace => Some(state.layout.logs()),
            Self::Channel(channel) => state.layout.channel_data(channel).map(|data| data.join(FOLDER)),
        }
    }

    /// The log's title, as its files and the server's own log say it.
    pub fn title(&self) -> String {
        match self {
            Self::Workspace => "The workspace".to_owned(),
            Self::Channel(channel) => format!("#{}", channel.name),
        }
    }
}

/// The logs' folder, in the workspace's folder and in each channel's data folder.
pub const FOLDER: &str = "logs";

/// One entry of a log.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    /// When, in milliseconds since 1970 (UTC; the files keep the second).
    #[serde(skip)]
    pub at: i64,
    pub kind: String,
    /// Who did it, or whom it is about (a person's or an agent's name; Polybius for its own).
    pub who: String,
    /// The conversation it happened in, if not the log's own channel: its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<Id>,
    /// The thread in it, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<Id>,
    /// Where, in words (`#polybius`, `a direct conversation`), in the workspace's log.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub place: String,
    pub text: String,
}

impl Entry {
    /// An entry of `kind` by (or about) `who`, now.
    pub fn new(kind: &str, who: &str, text: impl Into<String>) -> Self {
        Self {
            at: crate::db::now(),
            kind: kind.to_owned(),
            who: who.to_owned(),
            channel: None,
            thread: None,
            place: String::new(),
            text: text.into(),
        }
    }

    /// The same, in a conversation (and a thread in it).
    pub fn in_place(mut self, channel: &Channel, thread: Option<Id>) -> Self {
        self.channel = Some(channel.id);
        self.thread = thread;
        self.place = match channel.kind {
            ChannelKind::Direct => "a direct conversation".to_owned(),
            _ => format!("#{}", channel.name),
        };
        self
    }

    /// Its heading in its day file, after the `## `: `12:04:31 UTC · work · Claude · #polybius (channel 12), thread k3j9x0aq2m7b`.
    fn heading(&self, book: &Book) -> String {
        let clock = crate::db::utc(self.at).split_once(' ').map(|(_, c)| c.to_owned()).unwrap_or_default();
        let who = self.who.replace(['\n', '·'], " ");
        let own = matches!(book, Book::Channel(c) if Some(c.id) == self.channel);
        let place = match (self.channel, own) {
            (Some(id), false) => format!(" · {} (channel {id})", self.place.replace(['\n', '·'], " ")),
            _ => String::new(),
        };
        let thread = match (self.thread, place.is_empty()) {
            (Some(t), true) => format!(" · thread {t}"),
            (Some(t), false) => format!(", thread {t}"),
            (None, _) => String::new(),
        };
        format!("{clock} UTC · {} · {who}{place}{thread}", self.kind)
    }

    /// As the tools give it: its moment in words first.
    pub fn shown(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        value["at"] = format!("{} UTC", crate::db::utc(self.at)).into();
        value
    }
}

/// One writer at a time per process: entries never interleave in a day file.
static WRITING: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);

/// Writes `entry` into `book`, in the file of its day. A log that cannot be written is said in the server's own log,
/// and nothing else fails for it (`try_write` says it to the caller).
pub async fn write(state: &AppState, book: &Book, entry: Entry) {
    if let Err(e) = try_write(state, book, entry).await {
        tracing::warn!("Could not write to {}'s log: {e}", book.title());
    }
}

/// Writes `entry` into `book`, in the file of its day, and says whether it could: for what is marked written only once
/// it is. A book with no folder of its own has nothing written.
pub async fn try_write(state: &AppState, book: &Book, entry: Entry) -> std::io::Result<()> {
    let Some(folder) = book.folder(state) else { return Ok(()) };
    append(&folder, &book.title(), &[(entry.heading(book), entry.at, entry.text)]).await
}

/// Writes in the log of a conversation (its channel's, or the workspace's for a direct conversation).
pub async fn write_in(state: &AppState, channel: &Channel, thread: Option<Id>, entry: Entry) {
    write(state, &Book::of(channel), entry.in_place(channel, thread)).await;
}

/// Writes in the workspace's log.
pub async fn write_workspace(state: &AppState, entry: Entry) {
    write(state, &Book::Workspace, entry).await;
}

/// Appends entries (their heading, moment and text) to their days' files in `folder`.
async fn append(folder: &Path, title: &str, entries: &[(String, i64, String)]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let _one = WRITING.lock().await;
    tokio::fs::create_dir_all(folder).await?;
    let mut by_day: Vec<(String, String)> = Vec::new();
    for (heading, at, text) in entries {
        let day = crate::db::utc(*at).chars().take(10).collect::<String>();
        let block = format!("## {heading}\n{}\n\n", body(text));
        match by_day.last_mut() {
            Some((last, blocks)) if *last == day => blocks.push_str(&block),
            _ => by_day.push((day, block)),
        }
    }
    for (day, blocks) in by_day {
        let path = folder.join(format!("{day}.md"));
        let fresh = !tokio::fs::try_exists(&path).await.unwrap_or(false);
        let mut out = tokio::fs::OpenOptions::new().create(true).append(true).open(&path).await?;
        if fresh {
            out.write_all(format!("# {title}, {day} (UTC)\n\n").as_bytes()).await?;
        }
        out.write_all(blocks.as_bytes()).await?;
        out.flush().await?;
    }
    Ok(())
}

/// An entry's text as its file keeps it: trimmed, and no line of it taken for an entry's heading.
fn body(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| if heading_of(line).is_some() { format!("\\{line}") } else { line.to_owned() })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A line that begins an entry: `## 12:04:31 UTC · kind · who…`, read as its clock (seconds into the day) and the rest.
fn heading_of(line: &str) -> Option<(i64, &str)> {
    let rest = line.strip_prefix("## ")?;
    let clock = rest.get(..8)?;
    let after = rest.get(8..)?.strip_prefix(" UTC · ")?;
    let mut parts = clock.split(':').map(str::parse::<i64>);
    let (h, m, s) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
    (clock.as_bytes()[2] == b':' && h < 24 && m < 60 && s < 60).then_some((h * 3600 + m * 60 + s, after))
}

/// The entries of a day file (`day` its date, `2026-11-22`), in the file's order.
fn parse(day: &str, text: &str) -> Vec<Entry> {
    let Some(midnight) = crate::db::parse_utc(day) else { return Vec::new() };
    let mut entries: Vec<Entry> = Vec::new();
    for line in text.lines() {
        if let Some((seconds, rest)) = heading_of(line) {
            let mut fields = rest.splitn(3, " · ");
            // Entries written before tasks were renamed tickets keep `task` on disk: surface them as `ticket`.
            let kind = match fields.next().unwrap_or_default() {
                "task" => kind::TICKET.to_owned(),
                other => other.to_owned(),
            };
            let who = fields.next().unwrap_or_default().to_owned();
            let place = fields.next().unwrap_or_default();
            let (channel, thread, place) = where_of(place);
            entries.push(Entry { at: midnight + seconds * 1000, kind, who, channel, thread, place, text: String::new() });
        } else if let Some(entry) = entries.last_mut() {
            let line = line.strip_prefix('\\').filter(|l| heading_of(l).is_some()).unwrap_or(line);
            entry.text.push_str(line);
            entry.text.push('\n');
        }
    }
    for entry in &mut entries {
        entry.text = entry.text.trim().to_owned();
    }
    entries
}

/// A heading's place: `#polybius (channel 12), thread k3j9x0aq2m7b`, or `thread k3j9x0aq2m7b` alone. A heading written
/// before identifiers names its thread by its old number (`thread 9`), which names the identifier made from it.
fn where_of(place: &str) -> (Option<Id>, Option<Id>, String) {
    let named = |after: &str| after.split(|c: char| !c.is_ascii_alphanumeric()).next().and_then(Named::parse);
    let channel = place.split_once("(channel ").and_then(|(_, after)| named(after)).map(|n| n.id(Kind::Channel));
    let thread = place.split_once("thread ").and_then(|(_, after)| named(after)).map(|n| n.id(Kind::Message));
    let words = place.split_once(" (channel ").map_or("", |(words, _)| words).to_owned();
    (channel, thread, words)
}

/// What to read of a log.
pub struct Span<'a> {
    /// From when, and until when, in milliseconds (both included).
    pub from: i64,
    pub to: i64,
    /// Only these kinds (none: every kind).
    pub kinds: &'a [String],
    /// At most so many entries: the newest of the span.
    pub last: usize,
}

/// A log's days that have a file, oldest first.
pub async fn days(state: &AppState, book: &Book) -> Vec<String> {
    let mut days = Vec::new();
    let Some(folder) = book.folder(state) else { return days };
    if let Ok(mut entries) = tokio::fs::read_dir(folder).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Some(day) = entry.file_name().to_str().and_then(|n| n.strip_suffix(".md")).filter(|d| valid_day(d)) {
                days.push(day.to_owned());
            }
        }
    }
    days.sort_unstable();
    days
}

/// A date as the day files are named: `2026-11-22`.
pub fn valid_day(day: &str) -> bool {
    day.len() == 10 && day.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() })
}

/// The entries of `book` in `span`, oldest first, those about a conversation `visible` refuses left out.
pub async fn read(state: &AppState, book: &Book, span: &Span<'_>, visible: impl Fn(Id) -> bool) -> Vec<Entry> {
    let Some(folder) = book.folder(state) else { return Vec::new() };
    let (first, last) = (day_of(span.from), day_of(span.to));
    let mut found: Vec<Entry> = Vec::new();
    for day in days(state, book).await.into_iter().filter(|d| *d >= first && *d <= last) {
        let text = tokio::fs::read_to_string(folder.join(format!("{day}.md"))).await.unwrap_or_default();
        found.extend(parse(&day, &text).into_iter().filter(|e| {
            e.at >= span.from
                && e.at <= span.to
                && (span.kinds.is_empty() || span.kinds.contains(&e.kind))
                && e.channel.is_none_or(&visible)
        }));
    }
    found.sort_by_key(|e| e.at);
    let skip = found.len().saturating_sub(span.last.max(1));
    found.split_off(skip)
}

fn day_of(at: i64) -> String {
    crate::db::utc(at).chars().take(10).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_file_reads_back_its_entries() {
        let text = "# #polybius, 2026-11-22 (UTC)\n\n## 12:04:31 UTC · work · Claude · thread 9\nIt began.\n\\## 01:02:03 UTC · \
                    not · a heading\n\n## 13:00:00 UTC · error · Claude · a direct conversation (channel 7), thread 3\nIt \
                    failed.\n\n## 14:00:00 UTC · work · Claude · thread k3j9x0aq2m7b\nIt ended.\n";
        let entries = parse("2026-11-22", text);
        assert_eq!(entries.len(), 3);
        let midnight = crate::db::parse_utc("2026-11-22").unwrap();
        assert_eq!(entries[0].at, midnight + (12 * 3600 + 4 * 60 + 31) * 1000);
        assert_eq!((entries[0].kind.as_str(), entries[0].who.as_str()), ("work", "Claude"));
        // (Written before identifiers, a thread by its old number: the identifier made from it.)
        assert_eq!((entries[0].channel, entries[0].thread), (None, Some(crate::ids::m(9))));
        assert_eq!(entries[0].text, "It began.\n## 01:02:03 UTC · not · a heading");
        assert_eq!((entries[1].channel, entries[1].thread, entries[1].place.as_str()), (Some(crate::ids::c(7)), Some(crate::ids::m(3)), "a direct conversation"));
        assert_eq!(entries[2].thread, Id::parse("k3j9x0aq2m7b"));
        // Written back, a line that looks like a heading stays text.
        assert_eq!(body("a\n## 01:02:03 UTC · x · y"), "a\n\\## 01:02:03 UTC · x · y");
        // Historical entries written before the rename from `task` to `ticket` read back as `ticket`.
        let legacy = parse("2026-11-22", "## 15:00:00 UTC · task · Claude\nTicket added.\n");
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].kind, kind::TICKET);
        assert!(valid_day("2026-11-22") && !valid_day("2026-11-2") && !valid_day("../secret.md"));
    }
}
