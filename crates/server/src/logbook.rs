//! The logs: the workspace's, and each channel's. What happened, one Markdown file a day (UTC), each entry under its
//! time, never in git. The workspace's is in its folder (`logs/2026-11-22.md`); a channel's is in its data folder
//! (`logs/2026-11-22.md` there: its people see it, read only, in its Files, and it is in the backups). Polybius writes
//! in them what an agent would need to trace back what went on: work beginning and ending (whose, where, for whom, how
//! it went), commits coming in, cards decided, updates and restarts, rollovers, wake-ups, voice messages transcribed,
//! people joining, channels made and settings changed, and errors (the workspace's, kind `error`, see `faults`). Agents
//! write a channel's with their `log` tool. A log is read by time, never by line: the `logs` tool takes a place and a
//! span, and Polybius gathers the entries from the day files, oldest first, each with its moment.
//!
//! A day file reads:
//!
//! ```text
//! # #polybius, 2026-11-22 (UTC)
//!
//! ## 12:04:31 UTC · work · Monday · thread 3301
//! Claude began work for Ada.
//! ```
//!
//! The heading says when, what kind, who, and (in the workspace's log, or for a thread) where; the text follows.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use polybius_protocol::{Channel, ChannelKind, Id};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::AppState;

/// What an entry is about: what Polybius writes, and what people and agents write (`note`).
pub mod kind {
    /// What a person or an agent wrote in the log (the `log` tool), and what came from a project's former `Log.md`.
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
    /// An agent's session rolled over, or closed.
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
    /// Every kind, as the tools list them.
    pub const ALL: [&str; 12] = [NOTE, WORK, NOTICE, COMMITS, CARD, SERVER, SESSION, WAKE, VOICE, PEOPLE, SETTINGS, ERROR];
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

    fn title(&self) -> String {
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

    /// Its heading in its day file, after the `## `: `12:04:31 UTC · work · Monday · #polybius (channel 12), thread 9`.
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
/// and nothing else fails for it.
pub async fn write(state: &AppState, book: &Book, entry: Entry) {
    let Some(folder) = book.folder(state) else { return };
    if let Err(e) = append(&folder, &book.title(), &[(entry.heading(book), entry.at, entry.text)]).await {
        tracing::warn!("Could not write to {}'s log: {e}", book.title());
    }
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
            let kind = fields.next().unwrap_or_default().to_owned();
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

/// A heading's place: `#polybius (channel 12), thread 9`, or `thread 9` alone.
fn where_of(place: &str) -> (Option<Id>, Option<Id>, String) {
    let number = |after: &str| after.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
    let channel = place.split_once("(channel ").and_then(|(_, after)| number(after));
    let thread = place.split_once("thread ").and_then(|(_, after)| number(after));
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

/// Imports a channel's former `.polybius/Log.md` into its log, once: each of its dated sections (`## 2026-11-10 —
/// What happened`, or `## 2026-11-01 00:17 UTC — …`) becomes an entry of kind `note` on its day, at its time if the
/// heading says it, else when git says its heading was written (if that was the same day; else in the file's order,
/// from midnight). From the main branch's file, or, once it is gone from it, from its last version. A marker in the
/// log's folder (`.imported`) says it was done.
pub async fn import_former_log(state: &AppState, channel: &Channel) {
    let book = Book::Channel(channel.clone());
    let Some(folder) = book.folder(state) else { return };
    let marker = folder.join(".imported");
    if tokio::fs::try_exists(&marker).await.unwrap_or(true) {
        return;
    }
    let repo = state.git.path_of(channel.id);
    if !repo.exists() {
        return;
    }
    let Some(rev) = former_log_version(state, &repo).await else {
        // Nothing to bring: noted all the same, so that it is not looked for again.
        let _ = tokio::fs::create_dir_all(&folder).await;
        let _ = tokio::fs::write(&marker, "No .polybius/Log.md to import.\n").await;
        return;
    };
    let shown = state.git.run(&repo, &["show", &format!("{rev}:{FORMER}")], None, 64 << 20).await;
    let blamed = state.git.run(&repo, &["blame", "--porcelain", &rev, "--", FORMER], None, 256 << 20).await;
    let (Ok(shown), Ok(blamed)) = (shown, blamed) else { return };
    if !shown.ok {
        return;
    }
    let written = if blamed.ok { blame(&blamed.text()) } else { HashMap::new() };
    let sections = sections(&shown.text(), &written);
    let entries: Vec<(String, i64, String)> = sections
        .into_iter()
        .map(|s| {
            let entry = Entry::new(kind::NOTE, &s.who, s.text);
            let entry = Entry { at: s.at, ..entry };
            (entry.heading(&book), entry.at, entry.text)
        })
        .collect();
    let count = entries.len();
    if let Err(e) = append(&folder, &book.title(), &entries).await {
        tracing::warn!("Could not import #{}'s Log.md into its log: {e}", channel.name);
        return;
    }
    let note = format!("{count} entries imported from {FORMER} at {rev}, {} UTC.\n", crate::db::utc(crate::db::now()));
    let _ = tokio::fs::write(&marker, note).await;
    tracing::info!("#{}'s Log.md: {count} entries brought into its log.", channel.name);
}

/// Where a project kept its log before the logs: in its repository, appended to.
const FORMER: &str = ".polybius/Log.md";

/// The commit whose `.polybius/Log.md` to import: the main branch's, or the last one before it was deleted from it.
async fn former_log_version(state: &AppState, repo: &Path) -> Option<String> {
    let here = state.git.run(repo, &["cat-file", "-e", &format!("HEAD:{FORMER}")], None, 1024).await.ok()?;
    if here.ok {
        let head = state.git.run(repo, &["rev-parse", "HEAD"], None, 1024).await.ok()?;
        return Some(head.text().trim().to_owned()).filter(|h| !h.is_empty());
    }
    let gone =
        state.git.run(repo, &["log", "-1", "--format=%H", "--diff-filter=D", "HEAD", "--", FORMER], None, 4096).await.ok()?;
    let deleted = gone.text().trim().to_owned();
    (!deleted.is_empty()).then(|| format!("{deleted}^"))
}

/// From `git blame --porcelain`: for each line (from 1), who wrote it and when (milliseconds).
fn blame(porcelain: &str) -> HashMap<usize, (String, i64)> {
    let mut commits: HashMap<String, (String, i64)> = HashMap::new();
    let mut lines = HashMap::new();
    let (mut current, mut line_no) = (String::new(), 0usize);
    for line in porcelain.lines() {
        if line.starts_with('\t') {
            if let Some(found) = commits.get(&current) {
                lines.insert(line_no, found.clone());
            }
            continue;
        }
        let mut fields = line.split(' ');
        let first = fields.next().unwrap_or_default();
        if first.len() >= 40 && first.chars().all(|c| c.is_ascii_hexdigit()) {
            current = first.to_owned();
            line_no = fields.nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
            commits.entry(current.clone()).or_default();
        } else if let Some(name) = line.strip_prefix("author ") {
            commits.entry(current.clone()).or_default().0 = name.to_owned();
        } else if let Some(time) = line.strip_prefix("author-time ") {
            commits.entry(current.clone()).or_default().1 = time.trim().parse::<i64>().unwrap_or(0) * 1000;
        }
    }
    lines
}

/// One dated section of a former `Log.md`.
#[derive(Debug, PartialEq)]
struct Section {
    at: i64,
    who: String,
    text: String,
}

/// The dated sections of a former `Log.md` (`written`: who wrote each line, and when).
fn sections(text: &str, written: &HashMap<usize, (String, i64)>) -> Vec<Section> {
    let mut found: Vec<Section> = Vec::new();
    let mut bodies: Vec<String> = Vec::new();
    let mut last_at = i64::MIN;
    for (index, line) in text.lines().enumerate() {
        if let Some((day, clock, title)) = dated(line) {
            let midnight = crate::db::parse_utc(day).unwrap_or(0);
            let author = written.get(&(index + 1));
            let at = match clock {
                Some(seconds) => midnight + seconds * 1000,
                None => match author {
                    Some((_, when)) if day_of(*when) == day => *when,
                    _ => midnight,
                },
            };
            // In the file's order within a day: never before the section above it on the same day.
            let at = if day_of(last_at.max(0)) == day && at <= last_at { last_at + 1000 } else { at };
            last_at = at;
            let who = author.map(|(name, _)| name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Log.md".into());
            // (Its title for now; its body, trimmed, follows once read.)
            found.push(Section { at, who, text: title.to_owned() });
            bodies.push(String::new());
        } else if let Some(body) = bodies.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    for (section, body) in found.iter_mut().zip(bodies) {
        let body = body.trim();
        section.text = match (section.text.is_empty(), body.is_empty()) {
            (true, _) => body.to_owned(),
            (false, true) => format!("**{}**", section.text),
            (false, false) => format!("**{}**\n\n{body}", section.text),
        };
    }
    found
}

/// A dated heading of a former `Log.md`: its day, its time if given (seconds into the day), and its title.
fn dated(line: &str) -> Option<(&str, Option<i64>, &str)> {
    let rest = line.strip_prefix("## ")?.trim();
    let day = rest.get(..10).filter(|d| valid_day(d))?;
    let mut rest = rest[10..].trim_start();
    let mut clock = None;
    if let Some(time) = rest.get(..5).filter(|t| t.as_bytes()[2] == b':') {
        let (h, m) = time.split_once(':')?;
        if let (Ok(h), Ok(m)) = (h.parse::<i64>(), m.parse::<i64>()) {
            clock = Some(h * 3600 + m * 60);
            rest = rest[5..].trim_start();
            rest = rest.strip_prefix("UTC").unwrap_or(rest).trim_start();
        }
    }
    let title = rest.trim_start_matches(['—', '–', '-', ':', '·']).trim();
    Some((day, clock, title))
}

/// Brings every channel's former `Log.md` into its log, once (at the server's start).
pub async fn import_all(state: &AppState) {
    let Ok(channels) = crate::chat::all_channels(&state.db).await else { return };
    for channel in channels.iter().filter(|c| c.kind != ChannelKind::Direct) {
        import_former_log(state, channel).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_file_reads_back_its_entries() {
        let text = "# #polybius, 2026-11-22 (UTC)\n\n## 12:04:31 UTC · work · Monday · thread 9\nIt began.\n\\## 01:02:03 UTC · \
                    not · a heading\n\n## 13:00:00 UTC · error · Claude · a direct conversation (channel 7), thread 3\nIt \
                    failed.\n\n";
        let entries = parse("2026-11-22", text);
        assert_eq!(entries.len(), 2);
        let midnight = crate::db::parse_utc("2026-11-22").unwrap();
        assert_eq!(entries[0].at, midnight + (12 * 3600 + 4 * 60 + 31) * 1000);
        assert_eq!((entries[0].kind.as_str(), entries[0].who.as_str()), ("work", "Monday"));
        assert_eq!((entries[0].channel, entries[0].thread), (None, Some(9)));
        assert_eq!(entries[0].text, "It began.\n## 01:02:03 UTC · not · a heading");
        assert_eq!((entries[1].channel, entries[1].thread, entries[1].place.as_str()), (Some(7), Some(3), "a direct conversation"));
        // Written back, a line that looks like a heading stays text.
        assert_eq!(body("a\n## 01:02:03 UTC · x · y"), "a\n\\## 01:02:03 UTC · x · y");
        assert!(valid_day("2026-11-22") && !valid_day("2026-11-2") && !valid_day("../secret.md"));
    }

    #[test]
    fn a_former_log_becomes_dated_entries() {
        let text = "---\ntitle: Log\n---\n\n# Log\n\nNewest last.\n\n## 2026-11-10 — The project is founded\n\n- It \
                    began.\n\n## 2026-11-10 — Phase 2\n\nMore.\n\n## 2026-11-12 09:30 UTC — Timed\n\nAt its time.\n";
        let founded = crate::db::parse_utc("2026-11-10 14:00").unwrap();
        let written = HashMap::from([(9, ("Ada".to_owned(), founded)), (13, ("Bo".to_owned(), founded))]);
        let found = sections(text, &written);
        assert_eq!(found.len(), 3);
        assert_eq!((found[0].at, found[0].who.as_str()), (founded, "Ada"));
        assert_eq!(found[0].text, "**The project is founded**\n\n- It began.");
        assert_eq!(found[1].at, founded + 1000, "after the one above it, the same day");
        assert_eq!(found[2].at, crate::db::parse_utc("2026-11-12 09:30").unwrap());
        assert_eq!(found[2].who, "Log.md");
        assert_eq!(dated("## 2026-11-01 00:17 UTC — Loop tick"), Some(("2026-11-01", Some(17 * 60), "Loop tick")));
        assert_eq!(dated("## Not a day"), None);
    }

    #[test]
    fn blame_says_who_wrote_each_line() {
        let porcelain = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1 1 2\nauthor Ada\nauthor-time 1700000000\n\tline one\n\
                         aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 2 2\n\tline two\n";
        let lines = blame(porcelain);
        assert_eq!(lines[&1], ("Ada".to_owned(), 1_700_000_000_000));
        assert_eq!(lines[&2], ("Ada".to_owned(), 1_700_000_000_000));
    }
}
