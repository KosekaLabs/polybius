//! A channel's slug follows its name: renamed, a channel takes the slug its new name makes (`Website` makes `website`;
//! a number after it when another channel has it), and everything that names it by its slug follows, so that no one is
//! left with a name that no longer says what the channel is:
//!
//! - the links to its documents (`[[#slug/path]]`, and their addresses written out, `?c=slug`, `?w=<workspace>&c=slug`,
//!   their fields in any order) in every message and message box of the workspace (outside code, which shows them as
//!   written), and the addresses naming this workspace in the others';
//! - the agents' memories and the workspace's instructions for agents, which name it as the agents address it
//!   (`#slug`), link to its documents and name its copy and data folder in their containers (`/workspace/<name>`,
//!   `/workspace/<name>.data`, `/workspace/<name>.git`, whole paths only);
//! - every channel's notes (the Markdown and the whiteboards of its repository's `.polybius/` folder) and its
//!   repository's `AGENTS.md`: their links, outside code, and those paths; never its code, nor a Markdown file outside
//!   its notes. A commit on the repository's main branch, by Polybius itself (`repos::Identity::polybius`), its message
//!   naming no channel (a published repository publishes its messages), and a notice of Polybius's in its channel (none
//!   in an archived one). A file the channel publishes (`mirror::publishes`: its `AGENTS.md`, mostly) is left out of
//!   the commit, for a person to decide, and the notice names it;
//! - its repository's name, and so its copy's and data folder's names in the agents' containers.
//!
//! A channel already in line with its name keeps its slug (`in_line`): the slug its name makes, or that slug with a
//! number after it (`site-3`, given when another had `site`, stays `site-3` once `site` is free); renamed, it keeps such
//! a number only while the slug without it is another's (`kept_on_rename`). Moves are planned
//! together (`plan`), each channel's final slug at once, then every text is rewritten once, all the moves' pairs
//! together. Archived channels hold their slugs (none takes them), their notes follow other channels' moves as any
//! channel's do, and a channel brought back from the archive is brought in line with its name (`archive::unarchive`).
//! A direct conversation has no slug.
//!
//! **The journal.** A batch of moves is written in `slug_moves` in the same transaction as the new slugs, with the
//! workspace's writes held, each channel with its slug and repository's name before and after, why it moved and for
//! whom. The rest follows outside the writes, in a round of its own (`Work`), so that a move never holds up anyone
//! posting: the batch is taken through its steps, the links in each workspace's messages (`links`), the memories, the
//! instructions, each repository's notes, what each channel is told of them (`told`), and the channel's log, each
//! marked done in the journal as it is done, and the batch removed once all are. Every step is safe to take again: the
//! messages and the memories change in the transaction that marks them done (in each workspace, guarded by its
//! `slug_links_done`, which keeps how many followed); the instructions and a repository's commit are marked as about to
//! be written before they are, with what they will be, and found written if they are; a log entry already written is
//! not written again. A step that fails is said in the workspace's error log and stays in the journal, tried again
//! once a round, at the next start or move; after `TRIES` tries it is given up and said by Polybius (`failed`). The
//! batches after it leave what it covers alone meanwhile, so texts always follow the moves in order, and go on with the
//! rest. As the server starts, the batches left unfinished are finished first, then every channel whose slug is not in
//! line with its name is brought in line (`settle`).
//!
//! Nothing on disk moves: its folder is named by an identifier that never changes (`layout::channel_folder`). A session
//! started after a move has the channel's copy and data folder under the new names; a session under way, one its
//! keeper held through a restart included, keeps them under the former names until it ends.
//!
//! The migration's rehearsal says what the next start would move in a copy of the real data (`planned`, see
//! `migration_rehearsal`), without changing anything.

use std::{
    collections::{BTreeSet, HashSet},
    ops::Range,
};

use polybius_protocol::{
    Channel, ChannelKind, Event, Id,
    words::{Notice, words},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    AppState,
    db::Db,
    error::{ApiError, ApiResult},
};

// ---------------------------------------------------------------------------------------------------------------------
// The texts.

/// Whether a character may stand in a slug, as a link names one (see the app's `doc_links::is_slug`).
fn slug_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

/// How the app writes a slug in an address (`markdown::encode`): letters, digits and `-_.~` as they are, the rest
/// percent-encoded.
fn encoded(slug: &str) -> String {
    let mut out = String::new();
    for byte in slug.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Where the agents' containers show the channels' copies and data folders (`work::view`).
const ROOT: &str = "/workspace/";

/// Whether a path's name ends where `rest` starts: no letter, digit, `-` or `_` follows, nor a dot before one (a
/// sentence's full stop ends it; `.txt` does not).
fn path_end(rest: &str) -> bool {
    let name_char = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.') => !chars.next().is_some_and(name_char),
        Some(c) => !name_char(c),
    }
}

/// One channel's move as texts name it: its slug, and its repository's name (its copy's and data folder's in the
/// agents' containers), before and after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub from: String,
    pub to: String,
    /// Empty for a channel with no repository.
    pub from_repository: String,
    pub to_repository: String,
}

/// What of a text follows the moves, by what the text is.
#[derive(Clone, Copy, Debug)]
struct Reach {
    /// The links to the channels' documents (`[[#slug/…]]`) and their addresses written out (`?w=<workspace>&c=slug`),
    /// outside code when the text is Markdown.
    links: bool,
    /// The text is in the moves' own workspace: its links, and the addresses naming no workspace (`?c=slug`), are
    /// the moves' too.
    here: bool,
    /// The channels named as the agents address them (`#slug`), code or not.
    names: bool,
    /// The paths of the channels' copies and data folders in the agents' containers, code or not.
    paths: bool,
    /// The text is Markdown: its code (fenced blocks, code spans) shows links as written, and keeps them so.
    markdown: bool,
}

/// A message or a message box (`here`: in the moves' workspace): its links, outside code.
fn message(here: bool) -> Reach {
    Reach { links: true, here, names: false, paths: false, markdown: true }
}

/// A note (Markdown in a repository's notes) or a repository's `AGENTS.md`: its links outside code, and the paths.
const NOTE: Reach = Reach { links: true, here: true, names: false, paths: true, markdown: true };
/// A whiteboard (`.excalidraw`, JSON): its links and the paths.
const DRAWING: Reach = Reach { links: true, here: true, names: false, paths: true, markdown: false };
/// What the agents are told (the workspace's instructions, their memories): the names too.
const TOLD: Reach = Reach { links: true, here: true, names: true, paths: true, markdown: true };

/// The moves of a batch, as texts follow them: every pair at once, in one pass over each text, so a slug one channel
/// gives up and another takes (two that swap theirs) is never mistaken for the other's.
pub struct Rewrite {
    pairs: Vec<Pair>,
    /// Each pair's slugs, as addresses write them.
    encoded: Vec<(String, String)>,
    /// The moves' workspace's slug, as addresses write it (`w=<workspace>`).
    workspace: String,
}

/// A rewrite found at a place in a text: how long what it replaces is, what replaces it, and the pair it is of.
type Found = Option<(usize, String, usize)>;

impl Rewrite {
    /// The moves `pairs`, of the workspace whose slug is `workspace`.
    pub fn new(pairs: Vec<Pair>, workspace: &str) -> Self {
        let addressed = pairs.iter().map(|p| (encoded(&p.from), encoded(&p.to))).collect();
        Rewrite { pairs, encoded: addressed, workspace: encoded(workspace) }
    }

    /// The pairs whose repository's name changes: those whose paths follow.
    fn paths_move(&self) -> impl Iterator<Item = (usize, &Pair)> {
        self.pairs.iter().enumerate().filter(|(_, p)| !p.from_repository.is_empty() && p.from_repository != p.to_repository)
    }

    /// The strings a text has if it may follow the moves as `reach` says (to find them before reading them whole).
    fn needles(&self, reach: Reach) -> Vec<String> {
        let mut needles = Vec::new();
        for (pair, (from, _)) in self.pairs.iter().zip(&self.encoded) {
            if reach.links {
                needles.push(format!("c={from}"));
                if reach.here {
                    needles.push(format!("[[#{}/", pair.from));
                }
            }
            if reach.names {
                needles.push(format!("#{}", pair.from));
            }
        }
        if reach.paths {
            needles.extend(self.paths_move().map(|(_, p)| format!("{ROOT}{}", p.from_repository)));
        }
        needles.sort();
        needles.dedup();
        needles
    }

    /// `text` with what `reach` covers following the moves, and the pairs that changed it; none if nothing did.
    fn apply(&self, text: &str, reach: Reach) -> Option<(String, BTreeSet<usize>)> {
        let code = if reach.markdown && reach.links { code_ranges(text) } else { Vec::new() };
        let bytes = text.as_bytes();
        let (mut out, mut changed) = (String::new(), BTreeSet::new());
        let (mut copied, mut at, mut next_code) = (0, 0, 0);
        while at < bytes.len() {
            while code.get(next_code).is_some_and(|r| r.end <= at) {
                next_code += 1;
            }
            let in_code = code.get(next_code).is_some_and(|r| r.start <= at);
            // (Each starts at an ASCII character, so `at` is at a character's start whenever a text is cut there.)
            let found = match bytes[at] {
                b'[' if reach.links && reach.here && !in_code => self.link(&text[at..]),
                b'?' if reach.links && !in_code => self.address(&text[at..], reach.here),
                b'#' if reach.names => self.name(&text[..at], &text[at..]),
                b'/' if reach.paths => self.path(&text[..at], &text[at..]),
                _ => None,
            };
            match found {
                Some((length, with, pair)) => {
                    out.push_str(&text[copied..at]);
                    out.push_str(&with);
                    at += length;
                    copied = at;
                    changed.insert(pair);
                }
                None => at += 1,
            }
        }
        if changed.is_empty() {
            return None;
        }
        out.push_str(&text[copied..]);
        Some((out, changed))
    }

    /// A link to a channel's document, `[[#slug/…`, at the start of `rest`.
    fn link(&self, rest: &str) -> Found {
        let after = rest.strip_prefix("[[#")?;
        self.pairs.iter().enumerate().find_map(|(k, p)| {
            after.strip_prefix(p.from.as_str())?.starts_with('/').then(|| (p.from.len() + 4, format!("[[#{}/", p.to), k))
        })
    }

    /// A document's address written out, its query starting at the start of `rest` (`?…&c=slug…`): its channel, the
    /// `c` field, when it names the moves' workspace (its `w` field), or names none and the text is in it (`here`).
    /// Found up to the channel's slug, the fields before it kept and those after it left as they are.
    fn address(&self, rest: &str, here: bool) -> Found {
        let end = rest[1..].find(|c: char| c.is_whitespace() || "#)]>\"'`<|".contains(c)).map_or(rest.len(), |e| e + 1);
        // (A field's value as a slug writes it: what follows, a sentence's full stop say, is not of it.)
        let slug = |value: &str| value.find(|c: char| !(c.is_alphanumeric() || "-_%".contains(c))).unwrap_or(value.len());
        let (mut workspace, mut channel, mut at) = (None, None, 1);
        for field in rest[1..end].split('&') {
            if let Some(value) = field.strip_prefix("w=") {
                workspace = Some(&value[..slug(value)]);
            } else if let Some(value) = field.strip_prefix("c=")
                && channel.is_none()
            {
                channel = Some((at + 2, &value[..slug(value)]));
            }
            at += field.len() + 1;
        }
        if !workspace.map_or(here, |w| w == self.workspace) {
            return None;
        }
        let (start, value) = channel?;
        let k = self.encoded.iter().position(|(from, _)| from == value)?;
        Some((start + value.len(), format!("{}{}", &rest[..start], self.encoded[k].1), k))
    }

    /// A channel named as the agents address it, `#slug`, at the start of `rest` (`before` it, what comes before): a
    /// whole name, not the start of a longer one, nor a heading of a page's address, nor a link's (`[[#slug/…`).
    fn name(&self, before: &str, rest: &str) -> Found {
        let previous = before.chars().next_back();
        if previous.is_some_and(|c| c.is_alphanumeric() || "&/#".contains(c)) || before.ends_with("[[") {
            return None;
        }
        let after = &rest[1..];
        self.pairs.iter().enumerate().find_map(|(k, p)| {
            let tail = after.strip_prefix(p.from.as_str())?;
            (!tail.chars().next().is_some_and(slug_char)).then(|| (p.from.len() + 1, format!("#{}", p.to), k))
        })
    }

    /// A channel's copy (`/workspace/<name>`, and what is in it), data folder (`<name>.data`) or repository
    /// (`<name>.git`) in the agents' containers, at the start of `rest`: a whole path, not one inside another.
    fn path(&self, before: &str, rest: &str) -> Found {
        let tail = rest.strip_prefix(ROOT)?;
        if before.chars().next_back().is_some_and(|c| c.is_alphanumeric() || "/.-_~".contains(c)) {
            return None;
        }
        self.paths_move().find_map(|(k, p)| {
            let after = tail.strip_prefix(p.from_repository.as_str())?;
            [".data", ".git", ""].iter().find_map(|end| {
                path_end(after.strip_prefix(end)?).then(|| {
                    (ROOT.len() + p.from_repository.len() + end.len(), format!("{ROOT}{}{end}", p.to_repository), k)
                })
            })
        })
    }
}

/// Where a Markdown text has code, which shows what it holds as written: its fenced blocks (from a fence of three
/// backticks or tildes or more to the one that closes it, or the end; a list item's too, its fence after its marker or
/// indented under it), its indented blocks (lines indented four columns past where the text or the list item they are in
/// starts, after a blank line) and its code spans (from a run of backticks to the next run of as many, within a
/// paragraph). Byte ranges, in order.
fn code_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    // (The fence open: its character, its length, its indent, where it starts.)
    let mut fence: Option<(u8, usize, usize, usize)> = None;
    // (The indented block open: where it starts, where its last line that is not blank ends.)
    let mut indented: Option<(usize, usize)> = None;
    let mut paragraph: Option<usize> = None;
    // (The column the list item last begun holds its content at, while the list goes on.)
    let mut list: Option<usize> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let content = line.trim_end_matches(['\n', '\r']);
        let (indent, skipped) = indent_of(content);
        let rest = &content[skipped..];
        let blank = rest.trim().is_empty();
        if let Some((mark, length, opened_at, from)) = fence {
            let run = rest.bytes().take_while(|b| *b == mark).count();
            if indent <= opened_at + 3 && run >= length && rest[run..].trim().is_empty() {
                ranges.push(from..offset);
                fence = None;
            }
            continue;
        }
        // (Where what this line holds starts: in the list item it is under, or the text's own start.)
        let base = list.filter(|column| indent >= *column).unwrap_or(0);
        if let Some((from, last)) = indented {
            if blank || indent >= base + 4 {
                indented = Some((from, if blank { last } else { offset }));
                continue;
            }
            ranges.push(from..last);
            indented = None;
        }
        if blank {
            if let Some(from) = paragraph.take() {
                spans(text, from..start, &mut ranges);
            }
            continue;
        }
        if paragraph.is_none() && indent >= base + 4 {
            indented = Some((start, offset));
            continue;
        }
        // A list item: what it holds starts after its marker (and a fence may stand there).
        let (column, body) = match list_marker(rest) {
            Some(width) => {
                if let Some(from) = paragraph.take() {
                    spans(text, from..start, &mut ranges);
                }
                list = Some(indent + width);
                (indent + width, &rest[width..])
            }
            None => {
                if paragraph.is_none() && list.is_some_and(|column| indent < column) {
                    list = None;
                }
                (indent, rest)
            }
        };
        let fenced_at = list.filter(|c| column >= *c).unwrap_or(0);
        if column <= fenced_at + 3
            && let Some(mark @ (b'`' | b'~')) = body.bytes().next()
        {
            let run = body.bytes().take_while(|b| *b == mark).count();
            // (A backtick fence's words after it hold no backtick: a line that does opens a code span.)
            if run >= 3 && !(mark == b'`' && body[run..].contains('`')) {
                if let Some(from) = paragraph.take() {
                    spans(text, from..start, &mut ranges);
                }
                fence = Some((mark, run, column, start));
                continue;
            }
        }
        if paragraph.is_none() {
            paragraph = Some(start);
        }
    }
    if let Some((_, _, _, from)) = fence {
        ranges.push(from..text.len());
    }
    if let Some((from, last)) = indented {
        ranges.push(from..last);
    }
    if let Some(from) = paragraph {
        spans(text, from..text.len(), &mut ranges);
    }
    ranges.sort_by_key(|r| r.start);
    ranges
}

/// How far a line is indented, in columns (a tab to the next multiple of four), and the bytes that indent it.
fn indent_of(line: &str) -> (usize, usize) {
    let (mut columns, mut bytes) = (0, 0);
    for b in line.bytes() {
        match b {
            b' ' => columns += 1,
            b'\t' => columns += 4 - columns % 4,
            _ => break,
        }
        bytes += 1;
    }
    (columns, bytes)
}

/// The width of the list item's marker at the start of `rest` (`-`, `*`, `+`, `1.`, `1)`) with the spaces after it, if
/// it begins one.
fn list_marker(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let digits = bytes.iter().take(9).take_while(|b| b.is_ascii_digit()).count();
    let marker = match bytes.first()? {
        b'-' | b'*' | b'+' => 1,
        _ if digits > 0 && matches!(bytes.get(digits), Some(b'.' | b')')) => digits + 1,
        _ => return None,
    };
    let spaces = bytes[marker..].iter().take_while(|b| **b == b' ').count();
    match bytes.get(marker) {
        None => Some(marker),
        Some(b' ' | b'\t') => Some(marker + if spaces > 4 { 1 } else { spaces.max(1) }),
        _ => None,
    }
}

/// The code spans of the paragraph of `text` at `within`, added to `ranges`. A backtick after a backslash is not one.
fn spans(text: &str, within: Range<usize>, ranges: &mut Vec<Range<usize>>) {
    let bytes = text.as_bytes();
    let run_at = |at: usize| bytes[at..within.end].iter().take_while(|b| **b == b'`').count();
    let mut at = within.start;
    while at < within.end {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => {
                let run = run_at(at);
                let mut next = at + run;
                let mut closed = None;
                while next < within.end {
                    if bytes[next] == b'`' {
                        let other = run_at(next);
                        if other == run {
                            closed = Some(next + other);
                            break;
                        }
                        next += other;
                    } else {
                        next += 1;
                    }
                }
                match closed {
                    Some(end) => {
                        ranges.push(at..end);
                        at = end;
                    }
                    None => at += run,
                }
            }
            _ => at += 1,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Planning.

/// Whether the slug `slug` is in line with the name `name`: the slug the name makes, or that slug with a number after
/// it (`site-3` for Site), as a channel given a number when another had the slug keeps it.
pub fn in_line(slug: &str, name: &str) -> bool {
    let plain = crate::chat::slug_of(name);
    let slug = slug.to_lowercase();
    slug == plain
        || slug.strip_prefix(plain.as_str()).and_then(|rest| rest.strip_prefix('-')).is_some_and(|n| {
            let digits = !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit());
            digits && n.parse::<u32>().is_ok_and(|n| (2..1000).contains(&n))
        })
}

/// Why channels move: renamed by someone, or brought in line with their names by Polybius (as the server starts, as
/// one is brought back from the archive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Renamed,
    Aligned,
}

impl Why {
    fn id(self) -> &'static str {
        match self {
            Why::Renamed => "renamed",
            Why::Aligned => "aligned",
        }
    }

    fn from_id(id: &str) -> Self {
        if id == "renamed" { Why::Renamed } else { Why::Aligned }
    }
}

/// A channel's move, planned: the channel, the name its slug follows, its slug and its repository's name before and
/// after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub channel: Id,
    pub name: String,
    pub pair: Pair,
}

/// Which channels a plan looks at: every one (archived ones aside), by its display name, or one, by the name given and
/// why it is given.
#[derive(Clone, Copy, Debug)]
pub enum Asked<'a> {
    Every,
    One { channel: Id, name: &'a str, why: Why },
}

/// Whether a channel renamed `name` keeps its slug `slug`: the slug the name makes, or that slug with a number after it
/// while another channel holds the slug itself (`held`), so a rename never keeps a number it no longer needs, nor takes
/// another it does not.
fn kept_on_rename(slug: &str, name: &str, held: bool) -> bool {
    slug.eq_ignore_ascii_case(&crate::chat::slug_of(name)) || (held && in_line(slug, name))
}

/// The moves that bring the slugs `asked` names in line with their names (see `in_line`; a channel renamed, see
/// `kept_on_rename`), planned together: each one's final slug, never one between. Every channel holds its slug,
/// archived ones too (a direct conversation has none); those that move give theirs up together, so two may take each
/// other's. A move takes the slug its name makes when it is free, the oldest channel first, else that slug with the
/// lowest number after it that is free (`site-2`), and its repository's name follows (`repos::repository_name_among`),
/// among the names every other repository holds. A channel with no display name goes by its slug.
pub async fn plan(conn: &turso::Connection, asked: Asked<'_>) -> ApiResult<Vec<Move>> {
    struct Row {
        id: Id,
        slug: String,
        display: String,
        archived: bool,
        repository: Option<String>,
    }
    let mut rows = Vec::new();
    let mut found = conn
        .query(
            "SELECT c.id, c.name, c.display_name, c.archived_at IS NOT NULL, r.name FROM channels c
             LEFT JOIN repositories r ON r.channel_id = c.id WHERE c.kind = 'channel' ORDER BY c.id",
            (),
        )
        .await?;
    while let Some(row) = found.next().await? {
        let archived: i64 = row.get(3)?;
        rows.push(Row {
            id: row.get(0)?,
            slug: row.get(1)?,
            display: row.get(2)?,
            archived: archived != 0,
            repository: row.get(4)?,
        });
    }
    drop(found);
    let mut movers: Vec<(usize, String)> = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let (name, kept) = match asked {
            Asked::Every if !row.archived && !row.display.is_empty() => (row.display.clone(), in_line(&row.slug, &row.display)),
            Asked::One { channel, name, why } if row.id == channel => {
                let kept = if why == Why::Renamed && name != row.display {
                    let plain = crate::chat::slug_of(name);
                    let held = rows.iter().any(|other| other.id != row.id && other.slug.eq_ignore_ascii_case(&plain));
                    kept_on_rename(&row.slug, name, held)
                } else {
                    in_line(&row.slug, name)
                };
                (name.to_owned(), kept)
            }
            _ => continue,
        };
        if !kept {
            movers.push((at, name));
        }
    }
    if movers.is_empty() {
        return Ok(Vec::new());
    }
    let moving: HashSet<usize> = movers.iter().map(|(at, _)| *at).collect();
    let mut held: HashSet<String> =
        rows.iter().enumerate().filter(|(at, _)| !moving.contains(at)).map(|(_, r)| r.slug.to_lowercase()).collect();
    let mut slugs: Vec<Option<String>> = vec![None; movers.len()];
    for (k, (_, name)) in movers.iter().enumerate() {
        let plain = crate::chat::slug_of(name);
        if held.insert(plain.clone()) {
            slugs[k] = Some(plain);
        }
    }
    for (k, (at, name)) in movers.iter().enumerate() {
        if slugs[k].is_some() {
            continue;
        }
        let plain = crate::chat::slug_of(name);
        match (2..1000).map(|n| format!("{plain}-{n}")).find(|candidate| !held.contains(candidate)) {
            Some(slug) => {
                held.insert(slug.clone());
                slugs[k] = Some(slug);
            }
            None if matches!(asked, Asked::One { .. }) => {
                return Err(ApiError::Conflict(
                    words("Too many channels are called {display_name}.").with("display_name", name.as_str()),
                ));
            }
            None => tracing::error!("No slug is free for #{}, called {name}: it keeps its own", rows[*at].slug),
        }
    }
    // (Every repository's name is held, a direct conversation's or one no channel has included, but those of the
    // channels that move, given up together.)
    let mut taken: HashSet<String> = HashSet::new();
    let mut names = conn.query("SELECT name FROM repositories WHERE name IS NOT NULL", ()).await?;
    while let Some(row) = names.next().await? {
        taken.insert(row.get(0)?);
    }
    drop(names);
    for ((at, _), slug) in movers.iter().zip(&slugs) {
        if slug.is_some()
            && let Some(name) = &rows[*at].repository
        {
            taken.remove(name);
        }
    }
    let mut moves = Vec::new();
    for ((at, name), slug) in movers.into_iter().zip(slugs) {
        let Some(to) = slug else { continue };
        let row = &rows[at];
        let (from_repository, to_repository) = match &row.repository {
            Some(old) => {
                let new = crate::repos::repository_name_among(&to, ChannelKind::Channel, row.id, &taken)
                    .unwrap_or_else(|| old.clone());
                taken.insert(new.clone());
                (old.clone(), new)
            }
            None => (String::new(), String::new()),
        };
        moves.push(Move { channel: row.id, name, pair: Pair { from: row.slug.clone(), to, from_repository, to_repository } });
    }
    Ok(moves)
}

// ---------------------------------------------------------------------------------------------------------------------
// The journal.

/// A move in the journal, with the steps done and what they moved so far.
#[derive(Clone, Debug)]
struct Journaled {
    batch: i64,
    channel: Id,
    pair: Pair,
    name: String,
    why: Why,
    by: String,
    steps: Vec<String>,
    messages: i64,
    memories: i64,
    repositories: i64,
    created_at: i64,
}

impl Journaled {
    fn done(&self, step: &str) -> bool {
        self.steps.iter().any(|s| s == step)
    }

    /// Whether the step `unit` is done, or was given up (see `failed`).
    fn settled(&self, unit: &str) -> bool {
        self.done(unit) || self.done(&format!("given-up {unit}"))
    }

    /// How many times the step `unit` failed.
    fn failures(&self, unit: &str) -> usize {
        let failed = format!("failed {unit}");
        self.steps.iter().filter(|s| **s == failed).count()
    }

    /// What its channel's log says of it.
    fn said(&self) -> String {
        let followed = format!(
            "the links to its documents followed in {} messages, {} repositories' notes and {} agents' memories",
            self.messages, self.repositories, self.memories
        );
        let said = match self.why {
            Why::Renamed => format!("Renamed #{} to #{} ({}): {followed}.", self.pair.from, self.pair.to, self.name),
            Why::Aligned => format!(
                "Brought #{} in line with its name, {}: it is #{} now, and {followed}.",
                self.pair.from, self.name, self.pair.to
            ),
        };
        if self.steps.iter().any(|s| s.starts_with("given-up ")) {
            format!("{said} Some texts could not follow and still name it #{} (see the error log).", self.pair.from)
        } else {
            said
        }
    }
}

/// Every move in the journal, batch by batch, oldest first.
async fn journaled(conn: &turso::Connection) -> ApiResult<Vec<Journaled>> {
    let mut rows = conn
        .query(
            "SELECT batch, channel_id, from_slug, to_slug, from_repository, to_repository, display_name, why, by_name, steps,
                    messages, memories, repositories, created_at
             FROM slug_moves ORDER BY batch, channel_id",
            (),
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let steps: String = row.get(9)?;
        found.push(Journaled {
            batch: row.get(0)?,
            channel: row.get(1)?,
            pair: Pair { from: row.get(2)?, to: row.get(3)?, from_repository: row.get(4)?, to_repository: row.get(5)? },
            name: row.get(6)?,
            why: Why::from_id(&row.get::<String>(7)?),
            by: row.get(8)?,
            steps: steps.lines().map(str::to_owned).collect(),
            messages: row.get(10)?,
            memories: row.get(11)?,
            repositories: row.get(12)?,
            created_at: row.get(13)?,
        });
    }
    Ok(found)
}

/// Writes the moves `moves` in the journal as one batch (`why` they move, `by` whom, as the log names them), in the
/// same transaction as their new slugs, the names they follow and their repositories' names. Answers the batch.
async fn journal(state: &AppState, moves: &[Move], why: Why, by: &str) -> ApiResult<i64> {
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        let mut rows = conn.query("SELECT COALESCE(MAX(batch), 0) + 1 FROM slug_moves", ()).await?;
        let next: i64 = match rows.next().await? {
            Some(row) => row.get(0)?,
            None => 1,
        };
        drop(rows);
        // (Never the number of a batch before, even one done and gone: the other workspaces may keep it in their
        // `slug_links_done` a while.)
        let batch = next.max(crate::db::now());
        for m in moves {
            let (to, name) = (m.pair.to.as_str(), m.name.as_str());
            conn.execute("UPDATE channels SET name = ?1, display_name = ?2 WHERE id = ?3", (to, name, m.channel)).await?;
        }
        // (Every name given up first: two repositories that take each other's never clash.)
        let with_repository = || moves.iter().filter(|m| !m.pair.from_repository.is_empty());
        for m in with_repository() {
            conn.execute("UPDATE repositories SET name = NULL WHERE channel_id = ?1", [m.channel]).await?;
        }
        for m in with_repository() {
            conn.execute("UPDATE repositories SET name = ?1 WHERE channel_id = ?2", (m.pair.to_repository.as_str(), m.channel))
                .await?;
        }
        let at = crate::db::now();
        for m in moves {
            let values: Vec<turso::Value> = vec![
                batch.into(),
                m.channel.into(),
                m.pair.from.clone().into(),
                m.pair.to.clone().into(),
                m.pair.from_repository.clone().into(),
                m.pair.to_repository.clone().into(),
                m.name.clone().into(),
                why.id().to_owned().into(),
                by.to_owned().into(),
                at.into(),
            ];
            conn.execute(
                "INSERT INTO slug_moves (batch, channel_id, from_slug, to_slug, from_repository, to_repository, display_name,
                                         why, by_name, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                turso::params_from_iter(values),
            )
            .await?;
        }
        Ok::<_, turso::Error>(batch)
    }
    .await;
    match done {
        Ok(batch) => {
            conn.execute("COMMIT", ()).await?;
            Ok(batch)
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// Marks the step `step` done for the batch `batch` (only for the channel `channel`, if given), on `conn`.
async fn mark_on(conn: &turso::Connection, batch: i64, channel: Option<Id>, step: &str) -> turso::Result<()> {
    conn.execute(
        "UPDATE slug_moves SET steps = steps || ?3 WHERE batch = ?1 AND (?2 = 0 OR channel_id = ?2)",
        (batch, channel.unwrap_or(0), format!("{step}\n")),
    )
    .await?;
    Ok(())
}

async fn mark(state: &AppState, batch: i64, channel: Option<Id>, step: &str) -> ApiResult<()> {
    Ok(mark_on(&*state.db.conn().await, batch, channel, step).await?)
}

/// Adds what a step moved to each move of the batch `batch` (`counts`, by the order of its moves, `moves`), in the
/// column `column`, and marks the step done, at once.
async fn tally(state: &AppState, moves: &[Journaled], column: &str, counts: &[i64], step: &str) -> ApiResult<()> {
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        for (m, n) in moves.iter().zip(counts).filter(|(_, n)| **n > 0) {
            let sql = format!("UPDATE slug_moves SET {column} = {column} + ?1 WHERE batch = ?2 AND channel_id = ?3");
            conn.execute(&sql, (*n, m.batch, m.channel)).await?;
        }
        mark_on(&conn, moves[0].batch, None, step).await
    }
    .await;
    finish(&conn, done).await
}

async fn finish(conn: &turso::Connection, done: turso::Result<()>) -> ApiResult<()> {
    match done {
        Ok(()) => {
            conn.execute("COMMIT", ()).await?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// A text's SHA-256, in hexadecimal.
fn fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// The steps.

/// How many times a step is tried, once each time the journal is taken through (at a start or a move), before it is
/// given up (see `failed`).
const TRIES: usize = 3;

/// A step of a batch: what it brings in line with the moves.
enum Unit {
    /// The messages and message boxes of a workspace (this one, or another).
    Links(Box<AppState>),
    Memories,
    Instructions,
    /// A channel's notes and its repository's `AGENTS.md`.
    Notes(Channel),
    /// What its channel is told of its notes' commit (after `Notes`).
    Told(Channel),
}

impl Unit {
    /// How the journal names it.
    fn key(&self) -> String {
        match self {
            Unit::Links(other) => format!("links {}", other.workspace.id),
            Unit::Memories => "memories".to_owned(),
            Unit::Instructions => "instructions".to_owned(),
            Unit::Notes(channel) => format!("notes {}", channel.id),
            Unit::Told(channel) => format!("told {}", channel.id),
        }
    }

    /// What it is, as the error log says it.
    fn what(&self) -> String {
        match self {
            Unit::Links(other) => format!("the messages of the workspace {}", other.workspace.slug()),
            Unit::Memories => "the agents' memories".to_owned(),
            Unit::Instructions => "the workspace's instructions for agents".to_owned(),
            Unit::Notes(channel) => format!("the notes of #{}", channel.name),
            Unit::Told(channel) => format!("what #{} is told of its notes", channel.name),
        }
    }
}

/// Takes every batch in the journal through the steps it has left, oldest first. A step that fails stays in the
/// journal, to be taken again at the next start or move (see `failed`); what it covers (`blocked`: a workspace's
/// messages, the memories, the instructions, a repository's notes) is left alone by the batches after it meanwhile, so
/// texts follow the moves in their order, while they go on with the rest.
async fn work(state: &AppState, blocked: &mut HashSet<String>) {
    let all = match journaled(&*state.db.conn().await).await {
        Ok(all) => all,
        Err(e) => {
            tracing::error!("Could not read the slugs' moves under way: {e:?}");
            return;
        }
    };
    let mut batches: Vec<Vec<Journaled>> = Vec::new();
    for m in all {
        match batches.last_mut() {
            Some(batch) if batch[0].batch == m.batch => batch.push(m),
            _ => batches.push(vec![m]),
        }
    }
    for moves in batches {
        take(state, &moves, blocked).await;
    }
}

/// Takes the batch `moves` through the steps it has left (see `work`), each at most once: those of the workspaces and
/// channels there are now (one gone has nothing left to follow).
async fn take(state: &AppState, moves: &[Journaled], blocked: &mut HashSet<String>) {
    let batch = moves[0].batch;
    let first = &moves[0];
    let rewrite = Rewrite::new(moves.iter().map(|m| m.pair.clone()).collect(), &state.workspace.slug());
    let channels = match every_channel(state).await {
        Ok(channels) => channels,
        Err(e) => {
            tracing::error!("Could not list the channels whose notes follow the new slugs: {e:?}");
            return;
        }
    };
    let mut units: Vec<Unit> = workspaces(state).into_iter().map(|other| Unit::Links(Box::new(other))).collect();
    units.extend([Unit::Memories, Unit::Instructions]);
    for channel in channels {
        units.extend([Unit::Notes(channel.clone()), Unit::Told(channel)]);
    }
    let mut complete = true;
    for unit in &units {
        let key = unit.key();
        if first.settled(&key) {
            continue;
        }
        // (What a channel is told waits for its notes.)
        let waits = match unit {
            Unit::Told(channel) => blocked.contains(&Unit::Notes(channel.clone()).key()),
            _ => false,
        };
        if waits || blocked.contains(&key) {
            complete = false;
            continue;
        }
        let outcome = match unit {
            Unit::Links(other) => links(state, moves, &rewrite, other).await,
            Unit::Memories => memories(state, moves, &rewrite).await,
            Unit::Instructions => instructions(state, first, &rewrite).await,
            Unit::Notes(channel) => notes(state, moves, &rewrite, channel).await,
            Unit::Told(channel) => told(state, batch, channel).await,
        };
        if let Err(e) = outcome
            && !failed(state, moves, unit, &e).await
        {
            blocked.insert(key);
            complete = false;
        }
    }
    if !complete {
        return;
    }
    // Each channel's log says it, once every step is done; then the batch goes.
    let fresh = match batch_of(state, batch).await {
        Ok(fresh) => fresh,
        Err(e) => {
            tracing::error!("Could not read the slugs' moves under way: {e:?}");
            return;
        }
    };
    for m in &fresh {
        if m.done("logged") {
            continue;
        }
        if let Err(e) = logged(state, m).await {
            tracing::error!("Could not write in #{}'s log that its slug moved: {e:?}", m.pair.to);
            return;
        }
    }
    if let Err(e) = done(state, batch).await {
        tracing::error!("Could not clear the slugs' moves done: {e:?}");
    }
}

/// The moves of the batch `batch`, as the journal holds them now.
async fn batch_of(state: &AppState, batch: i64) -> ApiResult<Vec<Journaled>> {
    Ok(journaled(&*state.db.conn().await).await?.into_iter().filter(|m| m.batch == batch).collect())
}

/// The step `unit` of the batch `moves` failed (`e`): said in the workspace's error log, as Polybius, and marked. Tried
/// `TRIES` times, it is given up, which is said too: in the channel whose notes it was, else in the channels that
/// moved (none archived), by a notice of Polybius's; the batch then goes on without it, and later batches with what it
/// covers. Answers whether it was given up.
async fn failed(state: &AppState, moves: &[Journaled], unit: &Unit, e: &ApiError) -> bool {
    let (key, what) = (unit.key(), unit.what());
    let tries = moves[0].failures(&key) + 1;
    let given_up = tries >= TRIES;
    let former: Vec<String> = moves.iter().map(|m| format!("#{}", m.pair.from)).collect();
    let text = if given_up {
        format!(
            "Could not bring {what} in line with the channels' new slugs ({e}), tried {tries} times: given up, it may still \
             name {} by their former slugs.",
            former.join(", ")
        )
    } else {
        format!("Could not bring {what} in line with the channels' new slugs ({e}); tried again at the next start or move.")
    };
    tracing::error!("{text}");
    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, "Polybius", text);
    let entry = match unit {
        Unit::Notes(channel) | Unit::Told(channel) => entry.in_place(channel, None),
        _ => entry,
    };
    crate::logbook::write_workspace(state, entry).await;
    let batch = moves[0].batch;
    if let Err(e) = mark(state, batch, None, &format!("failed {key}")).await {
        tracing::error!("Could not keep that a step of the slugs' moves failed: {e:?}");
        return false;
    }
    if !given_up {
        return false;
    }
    if let Err(e) = mark(state, batch, None, &format!("given-up {key}")).await {
        tracing::error!("Could not keep that a step of the slugs' moves was given up: {e:?}");
        return false;
    }
    let (told, notice): (Vec<Id>, Notice) = match unit {
        Unit::Notes(channel) => (
            vec![channel.id],
            words(
                "Polybius could not bring this channel's notes in line with renamed channels and gave up: they may still name \
                 {channels} by their former slugs (the error log says why).",
            )
            .with("channels", former.join(", "))
            .into(),
        ),
        Unit::Told(_) => (Vec::new(), Notice::default()),
        _ => (
            moves.iter().map(|m| m.channel).collect(),
            words(
                "Polybius could not bring everything that named this channel by its former slug in line with its new one and \
                 gave up: some texts may still name it so (the error log says which).",
            )
            .into(),
        ),
    };
    for id in told {
        if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await
            && channel.archived_at.is_none()
            && let Err(e) = crate::chat::post_own_notice(state, &channel, channel.created_by, &notice).await
        {
            tracing::warn!("Could not say in #{} that its slug's texts could not all follow: {e}", channel.name);
        }
    }
    true
}

/// Every channel of the workspace, archived ones too (their notes follow as any channel's do).
async fn every_channel(state: &AppState) -> ApiResult<Vec<Channel>> {
    let mut channels = crate::chat::all_channels(&state.db).await?;
    channels.extend(crate::chat::archived_channels(&state.db).await?);
    Ok(channels)
}

/// Every workspace served, `state`'s own among them (even one not served yet, as it opens).
fn workspaces(state: &AppState) -> Vec<AppState> {
    let mut all = state.install().all();
    if !all.iter().any(|other| other.workspace.id == state.workspace.id) {
        all.insert(0, state.clone());
    }
    all
}

/// The links in the messages and message boxes of the workspace `other` follow the moves (see `links_in`), and what
/// followed is counted.
async fn links(state: &AppState, moves: &[Journaled], rewrite: &Rewrite, other: &AppState) -> ApiResult<()> {
    let here = other.workspace.id == state.workspace.id;
    let counts = links_in(other, state.workspace.id, moves[0].batch, rewrite, here).await?;
    tally(state, moves, "messages", &counts, &Unit::Links(Box::new(other.clone())).key()).await
}

/// In the workspace `other` (`here`: the moves' own), the messages and message boxes linking to the moved channels'
/// documents follow (each message's people told of it), unless they did already for this batch of the workspace
/// `origin`: they change in the transaction that says so (`slug_links_done`), with how many changed. Answers how many
/// changed, by pair, then or before.
async fn links_in(other: &AppState, origin: Id, batch: i64, rewrite: &Rewrite, here: bool) -> ApiResult<Vec<i64>> {
    let reach = message(here);
    let needles: Vec<turso::Value> = rewrite.needles(reach).into_iter().map(turso::Value::from).collect();
    let mut counts = vec![0_i64; rewrite.pairs.len()];
    let mut told = Vec::new();
    {
        let conn = other.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let sql = "SELECT messages FROM slug_links_done WHERE origin = ?1 AND batch = ?2";
            let mut rows = conn.query(sql, (origin, batch)).await?;
            if let Some(row) = rows.next().await? {
                let kept: String = row.get(0)?;
                for (count, n) in counts.iter_mut().zip(kept.split(',')) {
                    *count = n.parse().unwrap_or(0);
                }
                return Ok(());
            }
            drop(rows);
            let having = (1..=needles.len()).map(|k| format!("instr(body, ?{k}) > 0")).collect::<Vec<_>>().join(" OR ");
            let mut found: Vec<(Id, String)> = Vec::new();
            let sql = format!("SELECT id, body FROM messages WHERE {having}");
            let mut rows = conn.query(sql, turso::params_from_iter(needles.clone())).await?;
            while let Some(row) = rows.next().await? {
                found.push((row.get(0)?, row.get(1)?));
            }
            drop(rows);
            let mut drafts: Vec<(Id, Id, Id, String)> = Vec::new();
            let sql = format!("SELECT user_id, channel_id, thread_root, body FROM drafts WHERE {having}");
            let mut rows = conn.query(sql, turso::params_from_iter(needles.clone())).await?;
            while let Some(row) = rows.next().await? {
                drafts.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
            }
            drop(rows);
            for (id, body) in found {
                let Some((body, pairs)) = rewrite.apply(&body, reach) else { continue };
                conn.execute("UPDATE messages SET body = ?1 WHERE id = ?2", (body.as_str(), id)).await?;
                pairs.iter().for_each(|k| counts[*k] += 1);
                told.push(id);
            }
            for (user, channel, thread, body) in drafts {
                let Some((body, pairs)) = rewrite.apply(&body, reach) else { continue };
                conn.execute(
                    "UPDATE drafts SET body = ?1 WHERE user_id = ?2 AND channel_id = ?3 AND thread_root = ?4",
                    (body.as_str(), user, channel, thread),
                )
                .await?;
                pairs.iter().for_each(|k| counts[*k] += 1);
            }
            let kept = counts.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            conn.execute(
                "INSERT INTO slug_links_done (origin, batch, messages) VALUES (?1, ?2, ?3)",
                (origin, batch, kept.as_str()),
            )
            .await?;
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
    }
    for id in told {
        let _ = crate::chat::retell(other, id).await;
    }
    Ok(counts)
}

/// The agents' memories (those kept now) naming the moved channels, linking to their documents or naming their paths
/// follow, in the transaction that marks it done.
async fn memories(state: &AppState, moves: &[Journaled], rewrite: &Rewrite) -> ApiResult<()> {
    let needles: Vec<turso::Value> = rewrite.needles(TOLD).into_iter().map(turso::Value::from).collect();
    let having = (1..=needles.len())
        .map(|k| format!("instr(text, ?{k}) > 0 OR instr(COALESCE(summary, ''), ?{k}) > 0"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut counts = vec![0_i64; moves.len()];
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        let sql = format!("SELECT id, text, COALESCE(summary, '') FROM memories WHERE status != 'forgotten' AND ({having})");
        let mut rows = conn.query(sql, turso::params_from_iter(needles)).await?;
        let mut found: Vec<(Id, String, String)> = Vec::new();
        while let Some(row) = rows.next().await? {
            found.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
        drop(rows);
        for (id, text, summary) in found {
            let (new_text, new_summary) = (rewrite.apply(&text, TOLD), rewrite.apply(&summary, TOLD));
            if new_text.is_none() && new_summary.is_none() {
                continue;
            }
            let mut pairs = BTreeSet::new();
            let text = new_text.map_or(text, |(t, p)| {
                pairs.extend(p);
                t
            });
            let summary = new_summary.map_or(summary, |(s, p)| {
                pairs.extend(p);
                s
            });
            conn.execute(
                "UPDATE memories SET text = ?1, summary = NULLIF(?2, '') WHERE id = ?3",
                (text.as_str(), summary.as_str(), id),
            )
            .await?;
            pairs.iter().for_each(|k| counts[*k] += 1);
        }
        for (m, n) in moves.iter().zip(&counts).filter(|(_, n)| **n > 0) {
            conn.execute(
                "UPDATE slug_moves SET memories = memories + ?1 WHERE batch = ?2 AND channel_id = ?3",
                (*n, m.batch, m.channel),
            )
            .await?;
        }
        mark_on(&conn, moves[0].batch, None, "memories").await
    }
    .await;
    finish(&conn, done).await
}

/// The workspace's instructions for agents follow the moves (the version before kept in their history, as an approved
/// proposal's is), with the workspace's writes held (so they never change meanwhile). What they will be is marked first
/// (`instructions <fingerprint>`): found so, they were written already.
async fn instructions(state: &AppState, first: &Journaled, rewrite: &Rewrite) -> ApiResult<()> {
    let _gate = state.writes.lock().await;
    let batch = first.batch;
    let failed = |what: String| {
        tracing::error!("The workspace's instructions for agents {what}");
        ApiError::Internal
    };
    let now = crate::instructions::current(&state.layout).map_err(|e| failed(format!("could not be read: {e}")))?;
    let Some(now) = now else { return mark(state, batch, None, "instructions").await };
    let written = first.steps.iter().filter_map(|s| s.strip_prefix("instructions ")).any(|f| f == fingerprint(&now));
    if written {
        return mark(state, batch, None, "instructions").await;
    }
    let Some((after, _)) = rewrite.apply(&now, TOLD) else { return mark(state, batch, None, "instructions").await };
    mark(state, batch, None, &format!("instructions {}", fingerprint(&after))).await?;
    crate::instructions::write(&state.layout, Some(&now), &after, crate::db::now())
        .map_err(|e| failed(format!("could not be written: {e:?}")))?;
    mark(state, batch, None, "instructions").await
}

/// What a channel's notes did with a batch, as the journal keeps it (`notes-made <channel> <JSON>`), marked before its
/// commit is on the branch: found there, the commit was made already. What its channel is told comes from it (`told`).
#[derive(Debug, Default, Deserialize, Serialize)]
struct Made {
    /// The branch, and the commit made on it, if any.
    branch: String,
    commit: Option<String>,
    /// The moves (by their order in the batch) the commit follows.
    pairs: Vec<usize>,
    /// The files the commit leaves as they were, since the channel publishes them (see `notes`).
    held: Vec<Held>,
}

/// A file a channel publishes that still names moved channels by their former slugs.
#[derive(Debug, Deserialize, Serialize)]
struct Held {
    path: String,
    /// The moves it names (by their order in the batch).
    pairs: Vec<usize>,
}

impl Made {
    fn step(&self, channel: Id) -> String {
        format!("notes-made {channel} {}", serde_json::to_string(self).unwrap_or_default())
    }

    /// What the journal keeps of the channel's notes for this batch, oldest first.
    fn of(first: &Journaled, channel: Id) -> Vec<Made> {
        let prefix = format!("notes-made {channel} ");
        first.steps.iter().filter_map(|s| serde_json::from_str(s.strip_prefix(&prefix)?).ok()).collect()
    }

    /// One repository for each move it follows, by their order in the batch (`n` moves).
    fn counts(&self, n: usize) -> Vec<i64> {
        let mut counts = vec![0_i64; n];
        for k in &self.pairs {
            if let Some(count) = counts.get_mut(*k) {
                *count = 1;
            }
        }
        counts
    }
}

/// In the repository of `channel`, the notes (the Markdown and the whiteboards of its `.polybius/` folder) and its
/// `AGENTS.md` follow the moves: one commit on its main branch, by Polybius. A file the channel publishes (its
/// `AGENTS.md`, mostly: notes never are) is left as it is, for a person to decide, a commit's message being published
/// along with it; its channel is told (`told`). Its branch moved meanwhile, it is tried again from where it is, a few
/// times.
async fn notes(state: &AppState, moves: &[Journaled], rewrite: &Rewrite, channel: &Channel) -> ApiResult<()> {
    let (batch, unit) = (moves[0].batch, format!("notes {}", channel.id));
    let repo = state.git.path_of(channel.id);
    let git = &state.git;
    let made = Made::of(&moves[0], channel.id);
    for _attempt in 0..TRIES {
        let Some((branch, tip)) = main_tip(state, &repo).await? else { return mark(state, batch, None, &unit).await };
        for record in &made {
            if let Some(commit) = &record.commit
                && (*commit == tip || git.is_ancestor(&repo, commit, &tip).await)
            {
                return tally(state, moves, "repositories", &record.counts(moves.len()), &unit).await;
            }
        }
        let rewritten = rewritten_notes(state, &repo, &tip, rewrite).await?;
        if rewritten.is_empty() {
            return mark(state, batch, None, &unit).await;
        }
        let publishes = crate::mirror::publishes(state, channel.id, &branch, &tip).await;
        let (held, files): (Vec<_>, Vec<_>) = rewritten.into_iter().partition(|(path, _, _)| publishes(path));
        let mut record = Made {
            branch: branch.clone(),
            commit: None,
            pairs: files.iter().flat_map(|(_, _, pairs)| pairs.iter().copied()).collect::<BTreeSet<_>>().into_iter().collect(),
            held: held.into_iter().map(|(path, _, pairs)| Held { path, pairs: pairs.into_iter().collect() }).collect(),
        };
        if files.is_empty() {
            mark(state, batch, None, &record.step(channel.id)).await?;
            return mark(state, batch, None, &unit).await;
        }
        let texts: Vec<(String, String)> = files.into_iter().map(|(path, text, _)| (path, text)).collect();
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let message = "docs: links and paths follow the channels' new slugs";
        let commit = crate::edits::texts_commit(git, &repo, &tip, &texts, message, &identity).await?;
        record.commit = Some(commit.clone());
        mark(state, batch, None, &record.step(channel.id)).await?;
        #[cfg(test)]
        tests::meanwhile(state, &repo, &branch, &tip).await;
        let full = format!("refs/heads/{branch}");
        let args = ["update-ref", "-m", "commit", &full, &commit, &tip];
        if git.run_as(&repo, &args, None, 1024, Some(&identity)).await?.ok {
            return tally(state, moves, "repositories", &record.counts(moves.len()), &unit).await;
        }
        // (Its branch moved meanwhile: again, from where it is now.)
    }
    Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", channel.name.as_str())))
}

/// What the channel `channel` is told of what its notes did with the batch `batch`, once they did it (see `notes`): the
/// commit made, and the published files left naming the former slugs, by a notice of Polybius's (none in an archived
/// channel); its publication is told its branch moved.
async fn told(state: &AppState, batch: i64, channel: &Channel) -> ApiResult<()> {
    let step = format!("told {}", channel.id);
    let moves = batch_of(state, batch).await?;
    let Some(first) = moves.first() else { return Ok(()) };
    let record = if first.done(&format!("notes {}", channel.id)) { Made::of(first, channel.id).pop() } else { None };
    let Some(record) = record else { return mark(state, batch, None, &step).await };
    let mut notice = Notice::default();
    if let Some(commit) = &record.commit {
        crate::mirror::moved(state, channel.id, std::slice::from_ref(&record.branch)).await;
        let short: String = commit.chars().take(7).collect();
        notice = notice.then(
            words("Polybius brought this channel's notes in line with renamed channels (commit {commit}).")
                .with("commit", short),
        );
    }
    if !record.held.is_empty() {
        let files: Vec<&str> = record.held.iter().map(|h| h.path.as_str()).collect();
        let pairs: BTreeSet<usize> = record.held.iter().flat_map(|h| h.pairs.iter().copied()).collect();
        let slugs: Vec<String> = pairs.iter().filter_map(|k| moves.get(*k)).map(|m| format!("#{}", m.pair.from)).collect();
        notice = notice.then(
            words(
                "{files} still name renamed channels by their former slugs ({slugs}): this channel publishes them, so \
                 Polybius left them for you to change.",
            )
            .with("files", files.join(", "))
            .with("slugs", slugs.join(", ")),
        );
    }
    if !notice.is_empty() && channel.archived_at.is_none() {
        crate::chat::post_own_notice(state, channel, channel.created_by, &notice).await?;
    }
    mark(state, batch, None, &step).await
}

/// The main branch of the repository at `repo` and its tip, if it has one.
async fn main_tip(state: &AppState, repo: &std::path::Path) -> ApiResult<Option<(String, String)>> {
    if !repo.is_dir() {
        return Ok(None);
    }
    let git = &state.git;
    let head = git.run(repo, &["symbolic-ref", "--short", "HEAD"], None, 4096).await?;
    let branch = head.text().trim().to_owned();
    if !head.ok || branch.is_empty() {
        return Ok(None);
    }
    let tip = git.run(repo, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}^{{commit}}")], None, 4096).await?;
    let tip = tip.text().trim().to_owned();
    Ok((!tip.is_empty()).then_some((branch, tip)))
}

/// Whether the path `path` of a repository is one whose links and paths follow the moves, and how: a note or a
/// whiteboard of its notes (its `.polybius/` folder), or its `AGENTS.md`. Its code, and Markdown elsewhere, never.
fn reach_of(path: &str) -> Option<Reach> {
    let lower = path.to_lowercase();
    if path == "AGENTS.md" {
        return Some(NOTE);
    }
    if !crate::notes_order::in_notes(path) {
        return None;
    }
    if lower.ends_with(".md") {
        Some(NOTE)
    } else if lower.ends_with(".excalidraw") {
        Some(DRAWING)
    } else {
        None
    }
}

/// The notes of the repository at `repo`, at the commit `tip`, that follow the moves (see `reach_of`): each one's path,
/// its text as it becomes, and the moves that changed it.
async fn rewritten_notes(
    state: &AppState,
    repo: &std::path::Path,
    tip: &str,
    rewrite: &Rewrite,
) -> ApiResult<Vec<(String, String, BTreeSet<usize>)>> {
    let git = &state.git;
    let needles = rewrite.needles(NOTE);
    let mut args = vec!["grep", "-I", "-l", "-z", "-F"];
    for needle in &needles {
        args.extend(["-e", needle.as_str()]);
    }
    args.extend([tip, "--", crate::notes_order::NOTES, "AGENTS.md"]);
    let listed = git.run(repo, &args, None, 16 * 1024 * 1024).await?;
    let prefix = format!("{tip}:");
    let paths: Vec<String> = listed
        .text()
        .split('\0')
        .filter_map(|p| p.strip_prefix(&prefix))
        .filter(|p| reach_of(p).is_some())
        .map(str::to_owned)
        .collect();
    let mut files = Vec::new();
    for path in paths {
        let Some(reach) = reach_of(&path) else { continue };
        let shown = git.run(repo, &["cat-file", "blob", &format!("{tip}:{path}")], None, crate::repos::MAX_BLOB).await?;
        if !shown.ok || shown.truncated {
            continue;
        }
        let Ok(text) = String::from_utf8(shown.stdout) else { continue };
        if let Some((text, changed)) = rewrite.apply(&text, reach) {
            files.push((path, text, changed.into_iter().collect()));
        }
    }
    Ok(files)
}

/// Writes in the channel's log that its slug moved, as the journal says (unless it is written there already: a stop
/// between writing it and marking it), and marks it done.
async fn logged(state: &AppState, m: &Journaled) -> ApiResult<()> {
    if let Some(channel) = crate::chat::channel_by_id(&state.db, m.channel).await? {
        let text = m.said();
        let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
        // (The log keeps the second.)
        let span = crate::logbook::Span { from: m.created_at - 1000, to: i64::MAX, kinds: &kinds, last: usize::MAX };
        let book = crate::logbook::Book::of(&channel);
        let there = crate::logbook::read(state, &book, &span, |_| true).await.iter().any(|e| e.text == text);
        if !there {
            let entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &m.by, text);
            crate::logbook::write_in(state, &channel, None, entry).await;
        }
    }
    mark(state, m.batch, Some(m.channel), "logged").await
}

/// The batch `batch` is done: it leaves the journal, and every workspace forgets its links followed it.
async fn done(state: &AppState, batch: i64) -> ApiResult<()> {
    for other in workspaces(state) {
        other
            .db
            .conn()
            .await
            .execute("DELETE FROM slug_links_done WHERE origin = ?1 AND batch = ?2", (state.workspace.id, batch))
            .await?;
    }
    state.db.conn().await.execute("DELETE FROM slug_moves WHERE batch = ?1", [batch]).await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// Moving.

/// What follows the moves, taken outside the workspace's writes, so that a move never holds up anyone posting: one
/// round at a time (`gate`), each through every batch the journal holds (see `work`); `pending` counts the rounds asked
/// for and not over.
pub struct Work {
    gate: tokio::sync::Mutex<()>,
    pending: tokio::sync::watch::Sender<usize>,
}

impl Default for Work {
    fn default() -> Self {
        Work { gate: tokio::sync::Mutex::default(), pending: tokio::sync::watch::channel(0).0 }
    }
}

/// Starts a round of what follows the moves (see `Work`), after the rounds under way.
fn spawn_work(state: &AppState) {
    /// A round asked for, counted until it is over (or dropped).
    struct Pending(std::sync::Arc<Work>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.pending.send_modify(|n| *n = n.saturating_sub(1));
        }
    }
    state.slugs.pending.send_modify(|n| *n += 1);
    let pending = Pending(state.slugs.clone());
    let state = state.clone();
    tokio::spawn(async move {
        let _pending = pending;
        let _one = state.slugs.gate.lock().await;
        work(&state, &mut HashSet::new()).await;
    });
}

/// Waits until no round of what follows the moves is asked for or under way.
#[cfg(test)]
pub async fn idle(state: &AppState) {
    let mut pending = state.slugs.pending.subscribe();
    let _ = pending.wait_for(|n| *n == 0).await;
}

/// The channel `channel` is to go by the name `name` (`why`: renamed by `by`, or brought in line with its name by
/// Polybius): it takes the slug that name makes, unless its slug is in line with it already (see `plan`), the name kept
/// with it, and everything that goes by its slug follows (see the module's notes), after what the journal holds
/// unfinished, in a round of its own (see `Work`). Called with the workspace's writes held. Answers its new slug, if it
/// moved.
pub async fn follow(state: &AppState, channel: &Channel, name: &str, why: Why, by: &str) -> ApiResult<Option<String>> {
    if channel.kind != ChannelKind::Channel {
        return Ok(None);
    }
    let moves = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::One { channel: channel.id, name, why }).await?
    };
    let Some(to) = moves.first().map(|m| m.pair.to.clone()) else { return Ok(None) };
    journal(state, &moves, why, by).await?;
    tracing::info!("#{} is #{to} now", channel.name);
    spawn_work(state);
    Ok(Some(to))
}

/// As the server starts: finishes the moves the journal holds unfinished, then brings every channel's slug in line with
/// its name (see `plan`), all in one batch: everything that goes by their slugs follows, and each one's log says so, by
/// Polybius. A channel in line already is left as it is, so running it again moves nothing. The rounds of moves made
/// meanwhile (see `follow`) wait for it. Answers how many moved.
pub async fn settle(state: &AppState) -> usize {
    let _one = state.slugs.gate.lock().await;
    let mut blocked = HashSet::new();
    work(state, &mut blocked).await;
    let journaled = {
        let _gate = state.writes.lock().await;
        let planned = {
            let conn = state.db.conn().await;
            plan(&conn, Asked::Every).await
        };
        match planned {
            Ok(moves) if moves.is_empty() => return 0,
            Ok(moves) => journal(state, &moves, Why::Aligned, "Polybius").await.map(|_| moves),
            Err(e) => Err(e),
        }
    };
    let moves = match journaled {
        Ok(moves) => moves,
        Err(e) => {
            tracing::error!("Could not bring the channels' slugs in line with their names: {e:?}");
            return 0;
        }
    };
    for m in &moves {
        tracing::info!("#{} is #{} now, in line with its name", m.pair.from, m.pair.to);
        if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, m.channel).await {
            state.live.send(crate::chat::audience(&channel), Event::ChannelUpdated(channel.clone()));
        }
    }
    work(state, &mut blocked).await;
    moves.len()
}

/// What the next start would do with the slugs of the workspace whose database is `db`, changing nothing: the moves
/// the journal holds unfinished (finished first), then those it would plan. A line each; none when nothing would move.
/// The migration's rehearsal says it of a copy of the real data (see `migration_rehearsal`).
pub async fn planned(db: &Db) -> ApiResult<Vec<String>> {
    let conn = db.conn().await;
    let mut said = Vec::new();
    for m in journaled(&conn).await? {
        said.push(format!("#{} to #{} (left unfinished)", m.pair.from, m.pair.to));
    }
    for m in plan(&conn, Asked::Every).await? {
        said.push(format!("#{} to #{}", m.pair.from, m.pair.to));
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{NewMessage, User};

    use super::*;

    fn pair(from: &str, to: &str, from_repository: &str, to_repository: &str) -> Pair {
        Pair { from: from.into(), to: to.into(), from_repository: from_repository.into(), to_repository: to_repository.into() }
    }

    /// A rewrite of the fixture workspace `fixture-ws`: `fixture-web` and `fixture-doc` swap their slugs, and their
    /// repositories their names.
    fn swap() -> Rewrite {
        let pairs = vec![
            pair("fixture-web", "fixture-doc", "fixture-web", "fixture-doc"),
            pair("fixture-doc", "fixture-web", "fixture-doc", "fixture-web"),
        ];
        Rewrite::new(pairs, "fixture-ws")
    }

    fn applied(rewrite: &Rewrite, text: &str, reach: Reach) -> Option<String> {
        rewrite.apply(text, reach).map(|(text, _)| text)
    }

    #[test]
    fn links_follow_every_move_at_once_outside_code() {
        let rewrite = swap();
        // Links and addresses, two channels that swap included, each moved once; an address with nothing after it.
        let text = "[[#fixture-web/Base.md]] [[#fixture-doc/a.md#B|it]] /?w=fixture-ws&c=fixture-web&file=x /?c=fixture-doc";
        assert_eq!(
            applied(&rewrite, text, message(true)).as_deref(),
            Some("[[#fixture-doc/Base.md]] [[#fixture-web/a.md#B|it]] /?w=fixture-ws&c=fixture-doc&file=x /?c=fixture-web")
        );
        // A longer slug, another workspace's address, a name, a path: not in a message.
        let text = "[[#fixture-webs/x]] [[#fixture-web-2/x]] /?w=other&c=fixture-web /?c=fixture-webs #fixture-web \
                    /workspace/fixture-web";
        assert_eq!(applied(&rewrite, text, message(true)), None);
        // From another workspace, only the addresses naming this one.
        assert_eq!(
            applied(&rewrite, "[[#fixture-web/x]] /?c=fixture-web /?w=fixture-ws&c=fixture-web#top", message(false)).as_deref(),
            Some("[[#fixture-web/x]] /?c=fixture-web /?w=fixture-ws&c=fixture-doc#top")
        );
        // Code shows links as written, and keeps them so: code spans, fenced blocks (open to the end, too).
        let text = "See [[#fixture-web/a]], not `[[#fixture-web/a]]` nor ``a ` [[#fixture-web/a]]``, \
                    \\`[[#fixture-web/a]]\\`.\n\
                    \n```\n[[#fixture-web/a]]\n```\n~~~~ md\n/?c=fixture-web\n~~~~\nAfter [[#fixture-web/b]]\n\n\
                    ```\n[[#fixture-web/c]]";
        assert_eq!(
            applied(&rewrite, text, message(true)).as_deref(),
            Some(
                "See [[#fixture-doc/a]], not `[[#fixture-web/a]]` nor ``a ` [[#fixture-web/a]]``, \
                 \\`[[#fixture-doc/a]]\\`.\n\
                 \n```\n[[#fixture-web/a]]\n```\n~~~~ md\n/?c=fixture-web\n~~~~\nAfter [[#fixture-doc/b]]\n\n\
                 ```\n[[#fixture-web/c]]"
            )
        );
        // A backtick that opens nothing leaves what follows it as it is.
        assert_eq!(applied(&rewrite, "a ` [[#fixture-web/a]]", message(true)).as_deref(), Some("a ` [[#fixture-doc/a]]"));
        // A slug with letters of its own is written as the app writes it in addresses.
        let accented = Rewrite::new(vec![pair("fixture-café", "fixture-bar", "", "")], "fixture-ws");
        let address = applied(&accented, "/?c=fixture-caf%C3%A9&file=x", message(true));
        assert_eq!(address.as_deref(), Some("/?c=fixture-bar&file=x"));
    }

    #[test]
    fn names_and_paths_follow_in_what_agents_are_told() {
        let rewrite = swap();
        // Names: whole ones, not a longer one, nor a page's heading, nor a link's (which the links cover).
        assert_eq!(
            applied(&rewrite, "#fixture-web, (#fixture-doc) #fixture-web. #fixture-web-2 page#fixture-web `#fixture-web`", TOLD)
                .as_deref(),
            Some("#fixture-doc, (#fixture-web) #fixture-doc. #fixture-web-2 page#fixture-web `#fixture-doc`")
        );
        // Paths: whole ones, code or not; its data folder and repository; what is in it; never inside another path.
        let text = "`/workspace/fixture-web`, /workspace/fixture-web.data/runs /workspace/fixture-doc.git and \
                    /workspace/fixture-web/src/main.rs. Not /workspace/fixture-website, /workspace/fixture-web-2, \
                    /workspace/fixture-web.txt, /home/workspace/fixture-web, ~/workspace/fixture-web.";
        assert_eq!(
            applied(&rewrite, text, NOTE).as_deref(),
            Some(
                "`/workspace/fixture-doc`, /workspace/fixture-doc.data/runs /workspace/fixture-web.git and \
                 /workspace/fixture-doc/src/main.rs. Not /workspace/fixture-website, /workspace/fixture-web-2, \
                 /workspace/fixture-web.txt, /home/workspace/fixture-web, ~/workspace/fixture-web."
            )
        );
        // Notes leave names alone (`#fixture-web` may be a heading's address there); a whiteboard's JSON has no code.
        assert_eq!(applied(&rewrite, "#fixture-web", NOTE), None);
        assert_eq!(
            applied(&rewrite, r#"{"text":"`[[#fixture-web/a]]`"}"#, DRAWING).as_deref(),
            Some(r#"{"text":"`[[#fixture-doc/a]]`"}"#)
        );
        // The instructions' example of a link, in code, stays whichever channel is called so.
        let example = Rewrite::new(vec![pair("channel", "fixture-x", "channel", "fixture-x")], "fixture-ws");
        assert_eq!(applied(&example, include_str!("conduct/default.md"), TOLD), None);
        // A repository whose name stays: its paths stay too.
        let kept = Rewrite::new(vec![pair("fixture-a", "fixture-b", "fixture-r", "fixture-r")], "fixture-ws");
        assert_eq!(applied(&kept, "/workspace/fixture-r", TOLD), None);
    }

    #[test]
    fn only_notes_and_the_instructions_follow_in_a_repository() {
        assert!(reach_of(".polybius/Base.md").is_some_and(|r| r.markdown));
        assert!(reach_of(".polybius/deep/Board.excalidraw").is_some_and(|r| !r.markdown));
        assert!(reach_of("AGENTS.md").is_some());
        for path in ["README.md", "docs/AGENTS.md", "src/lib.rs", ".polybius/Page.html", ".polybius", "conduct/default.md"] {
            assert!(reach_of(path).is_none(), "{path}");
        }
    }

    #[test]
    fn a_numbered_slug_is_in_line_with_its_name() {
        assert!(in_line("fixture-site", "Fixture site"));
        assert!(in_line("fixture-site-3", "Fixture site"));
        assert!(in_line("Fixture-Site-999", "fixture site"));
        let out = ["fixture-site-1", "fixture-site-03", "fixture-site-1000", "fixture-site-x", "fixture-sites", "fixture-"];
        for slug in out {
            assert!(!in_line(slug, "Fixture site"), "{slug}");
        }
        // (A name with a number of its own.)
        assert!(in_line("fixture-2", "Fixture 2") && in_line("fixture-2-2", "Fixture 2"));
        assert!(!in_line("fixture-2-1", "Fixture 2"));
    }

    // -----------------------------------------------------------------------------------------------------------------

    async fn make(state: &AppState, ada: &User, name: &str) -> Channel {
        crate::chat::make_channel(state, ada, name, "", None, Vec::new()).await.unwrap()
    }

    /// Sets a channel's slug and its repository's name as if they had been left behind by its name.
    async fn stale(state: &AppState, id: Id, slug: &str, repository: Option<&str>) {
        let conn = state.db.conn().await;
        conn.execute("UPDATE channels SET name = ?1 WHERE id = ?2", (slug, id)).await.unwrap();
        if let Some(repository) = repository {
            conn.execute("UPDATE repositories SET name = ?1 WHERE channel_id = ?2", (repository, id)).await.unwrap();
        }
    }

    /// Takes the channels' repositories' names away (for them to take each other's).
    async fn unname_repositories(state: &AppState, ids: &[Id]) {
        for id in ids {
            state.db.conn().await.execute("UPDATE repositories SET name = NULL WHERE channel_id = ?1", [*id]).await.unwrap();
        }
    }

    /// Writes the workspace's instructions for agents, whatever they were.
    fn write_instructions(state: &AppState, text: &str) {
        let before = crate::instructions::current(&state.layout).unwrap();
        crate::instructions::write(&state.layout, before.as_deref(), text, crate::db::now()).unwrap();
    }

    async fn slug(state: &AppState, id: Id) -> String {
        crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap().name
    }

    async fn repository(state: &AppState, id: Id) -> Option<String> {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT name FROM repositories WHERE channel_id = ?1", [id]).await.unwrap();
        rows.next().await.unwrap().and_then(|row| row.get(0).ok())
    }

    /// What a channel's log says of its settings (its slug's moves among them).
    async fn logged(state: &AppState, id: Id) -> Vec<String> {
        let channel = crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap();
        let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 100 };
        let book = crate::logbook::Book::of(&channel);
        crate::logbook::read(state, &book, &span, |_| true).await.into_iter().map(|e| e.text).collect()
    }

    async fn post(state: &AppState, channel: Id, who: &User, body: &str) -> Id {
        let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        crate::chat::post_as(state, channel, who, form).await.unwrap().0.id
    }

    async fn body(state: &AppState, id: Id) -> String {
        crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap().body
    }

    async fn remember(state: &AppState, agent: Id, key: &str, text: &str) {
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO memories (agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?1, 'fact', ?2, ?3, 'agent', 'active', 0, 0)",
                (agent, key, text),
            )
            .await
            .unwrap();
    }

    async fn memory(state: &AppState, key: &str) -> String {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT text FROM memories WHERE key = ?1", [key]).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// The tip of the channel's main branch.
    async fn tip(state: &AppState, id: Id) -> String {
        let repo = state.git.path_of(id);
        state.git.run(&repo, &["rev-parse", "refs/heads/dev"], None, 100).await.unwrap().text().trim().to_owned()
    }

    /// Commits `files` on the channel's main branch, as `who`.
    async fn commit(state: &AppState, id: Id, who: &User, files: &[(&str, &str)]) {
        let repo = state.git.path_of(id);
        let files: Vec<(String, String)> = files.iter().map(|(p, t)| ((*p).to_owned(), (*t).to_owned())).collect();
        let identity = crate::repos::Identity::of(who, &state.public_origin);
        let parent = tip(state, id).await;
        crate::edits::commit_texts(&state.git, &repo, "dev", &parent, &files, "docs: fixture", &identity).await.unwrap();
    }

    async fn show(state: &AppState, id: Id, what: &str) -> String {
        state.git.run(&state.git.path_of(id), &["show", "-s", what], None, 1 << 20).await.unwrap().text()
    }

    async fn file(state: &AppState, id: Id, path: &str) -> String {
        state.git.run(&state.git.path_of(id), &["show", &format!("dev:{path}")], None, 1 << 20).await.unwrap().text()
    }

    /// What Polybius said in a channel, of its own.
    async fn notices(state: &AppState, channel: Id) -> Vec<String> {
        let ids: Vec<Id> = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT id FROM messages WHERE channel_id = ?1 ORDER BY id", [channel]).await.unwrap();
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                ids.push(row.get(0).unwrap());
            }
            ids
        };
        let mut said = Vec::new();
        for id in ids {
            let message = crate::chat::message_by_id(&state.db, id).await.unwrap().unwrap();
            if message.by_polybius {
                said.push(message.body);
            }
        }
        said
    }

    async fn journal_empty(state: &AppState) -> bool {
        journaled(&*state.db.conn().await).await.unwrap().is_empty()
    }

    #[tokio::test]
    async fn at_start_every_channel_s_slug_is_brought_in_line_with_its_name() {
        let (state, data, users) = crate::deploy::tests::people("slugs-settle").await;
        let (ada, claude) = (&users[0], &users[3]);
        // Fixture alpha kept the slug of a name it had before; Fixture design's is right.
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let design = make(&state, ada, "Fixture design").await;
        let linking = post(&state, design.id, ada, "See [[#fixture-old/Base.md]] and #fixture-old.").await;
        remember(&state, claude.id, "fixture", "Alpha is #fixture-old.").await;
        // Two whose names make the same slug, one of which has it; two that have each other's; and one whose slug is
        // another's that moves too.
        let site = make(&state, ada, "Fixture site").await;
        let other_site = make(&state, ada, "Fixture site").await;
        stale(&state, other_site.id, "fixture-older", None).await;
        let brand = make(&state, ada, "Fixture brand").await;
        let web = make(&state, ada, "Fixture web").await;
        stale(&state, brand.id, "fixture-web", None).await;
        stale(&state, web.id, "fixture-brand", None).await;
        let notes = make(&state, ada, "Fixture notes").await;
        let ideas = make(&state, ada, "Fixture ideas").await;
        stale(&state, notes.id, "fixture-old-notes", None).await;
        stale(&state, ideas.id, "fixture-notes", None).await;

        // Each moves once, to its final slug.
        assert_eq!(settle(&state).await, 6);
        assert_eq!(slug(&state, alpha.id).await, "fixture-alpha");
        assert_eq!(body(&state, linking).await, "See [[#fixture-alpha/Base.md]] and #fixture-old.");
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-alpha.");
        let said = logged(&state, alpha.id).await;
        assert_eq!(
            said,
            ["Brought #fixture-old in line with its name, Fixture alpha: it is #fixture-alpha now, and the links to its \
              documents followed in 1 messages, 0 repositories' notes and 1 agents' memories."]
        );
        // The one that had it keeps it; the other takes a number after it.
        assert_eq!(slug(&state, site.id).await, "fixture-site");
        assert_eq!(slug(&state, other_site.id).await, "fixture-site-2");
        // Each takes the slug the other gave up, at once.
        assert_eq!((slug(&state, brand.id).await, slug(&state, web.id).await), ("fixture-brand".into(), "fixture-web".into()));
        assert_eq!(logged(&state, brand.id).await.len(), 1);
        assert_eq!(slug(&state, notes.id).await, "fixture-notes");
        assert_eq!(slug(&state, ideas.id).await, "fixture-ideas");
        // One already right is left as it is, with nothing in its log.
        assert_eq!(slug(&state, design.id).await, "fixture-design");
        assert!(logged(&state, design.id).await.is_empty() && logged(&state, site.id).await.is_empty());
        assert!(journal_empty(&state).await);
        // Again, nothing moves.
        assert_eq!(settle(&state).await, 0);
        assert_eq!(logged(&state, alpha.id).await.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A restart moves no channel whose slug is in line with its name, a number after it included: a gap left by
    /// another is never filled. An archived channel holds its slug; a direct conversation has none.
    #[tokio::test]
    async fn restarts_leave_slugs_in_line_alone() {
        let (state, data, users) = crate::deploy::tests::people("slugs-in-line").await;
        let (ada, bo) = (&users[0], &users[1]);
        let first = make(&state, ada, "Fixture site").await;
        let second = make(&state, ada, "Fixture site").await;
        let third = make(&state, ada, "Fixture site").await;
        assert_eq!(slug(&state, third.id).await, "fixture-site-3");
        // The second goes: the third keeps its number.
        crate::archive::archive(&state, ada, second.id).await.unwrap();
        crate::archive::delete(&state, ada, second.id).await.unwrap();
        // An archived channel holds its slug: a channel whose name makes it takes a number.
        let kept = make(&state, ada, "Fixture kept").await;
        crate::archive::archive(&state, ada, kept.id).await.unwrap();
        let other = make(&state, ada, "Fixture other").await;
        stale(&state, other.id, "fixture-stale", None).await;
        let named = "UPDATE channels SET display_name = 'Fixture kept' WHERE id = ?1";
        state.db.conn().await.execute(named, [other.id]).await.unwrap();
        // A direct conversation is left out, whatever its row says.
        let (direct, _) = crate::chat::direct_between(&state, ada.id, bo.id).await.unwrap();
        let direct_name = slug(&state, direct.id).await;

        assert_eq!(settle(&state).await, 1);
        assert_eq!(slug(&state, first.id).await, "fixture-site");
        assert_eq!(slug(&state, third.id).await, "fixture-site-3");
        assert_eq!(slug(&state, kept.id).await, "fixture-kept");
        assert_eq!(slug(&state, other.id).await, "fixture-kept-2");
        assert_eq!(slug(&state, direct.id).await, direct_name);
        assert_eq!(settle(&state).await, 0);

        // Brought back from the archive, a channel is brought in line with its name: taken by another meanwhile, the
        // name it makes is the other's, and it keeps its own.
        crate::archive::unarchive(&state, ada, kept.id, &[]).await.unwrap();
        idle(&state).await;
        assert_eq!(slug(&state, kept.id).await, "fixture-kept");
        state.db.conn().await.execute("UPDATE channels SET name = 'fixture-gone' WHERE id = ?1", [kept.id]).await.unwrap();
        crate::archive::archive(&state, ada, kept.id).await.unwrap();
        assert_eq!(settle(&state).await, 0, "an archived channel is not brought in line");
        let newer = make(&state, ada, "Fixture kept").await;
        assert_eq!(slug(&state, newer.id).await, "fixture-kept");
        crate::archive::unarchive(&state, ada, kept.id, &[]).await.unwrap();
        idle(&state).await;
        assert_eq!(slug(&state, kept.id).await, "fixture-kept-3");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Every channel's notes follow, archived ones' too, by Polybius, its code and its other files never; its
    /// `AGENTS.md`, the workspace's instructions and the memories follow paths too; repositories take each other's
    /// names.
    #[tokio::test]
    async fn notes_and_paths_follow_and_code_stays() {
        let (state, data, users) = crate::deploy::tests::people("slugs-notes").await;
        let (ada, claude) = (&users[0], &users[3]);
        let web = make(&state, ada, "Fixture web").await;
        let doc = make(&state, ada, "Fixture doc").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        // Web and Doc have each other's slugs and repositories' names.
        unname_repositories(&state, &[web.id, doc.id]).await;
        stale(&state, web.id, "fixture-doc", Some("fixture-doc")).await;
        stale(&state, doc.id, "fixture-web", Some("fixture-web")).await;
        let note = "# Plan\n\nSee [[#fixture-doc/Base.md]] and [[#fixture-web/Base.md]], in /workspace/fixture-doc.data.\n\n\
                    ```\n[[#fixture-doc/Base.md]]\n```\n";
        let code = "// See [[#fixture-doc/Base.md]] in /workspace/fixture-doc\n";
        let board = r#"{"elements":[{"text":"[[#fixture-doc/Base.md]]"}]}"#;
        let agents = "Work in `/workspace/fixture-doc`, not /workspace/fixture-docs; read [[#fixture-web/Base.md]].\n";
        let files = [
            (".polybius/Plan.md", note),
            (".polybius/Board.excalidraw", board),
            (".polybius/Page.html", code),
            ("AGENTS.md", agents),
            ("README.md", note),
            ("src/main.rs", code),
        ];
        commit(&state, shelf.id, ada, &files).await;
        crate::archive::archive(&state, ada, shelf.id).await.unwrap();
        let before = tip(&state, shelf.id).await;
        let remembered = "Web is #fixture-doc, at /workspace/fixture-doc; Doc at /workspace/fixture-web.";
        remember(&state, claude.id, "fixture", remembered).await;
        let told = "Web: #fixture-doc (`/workspace/fixture-doc`). Doc: #fixture-web.\n";
        write_instructions(&state, told);

        assert_eq!(settle(&state).await, 2);
        assert_eq!((slug(&state, web.id).await, slug(&state, doc.id).await), ("fixture-web".into(), "fixture-doc".into()));
        assert_eq!(repository(&state, web.id).await.as_deref(), Some("fixture-web"));
        assert_eq!(repository(&state, doc.id).await.as_deref(), Some("fixture-doc"));
        // One commit, by Polybius, its message naming no channel.
        assert_eq!(show(&state, shelf.id, "--format=%P").await.trim(), before);
        let polybius = format!("Polybius <polybius+notes@{}>", crate::repos::host_of(&state.public_origin));
        assert_eq!(show(&state, shelf.id, "--format=%an <%ae>|%cn <%ce>").await.trim(), format!("{polybius}|{polybius}"));
        let message = show(&state, shelf.id, "--format=%B").await;
        assert!(!message.contains("fixture"), "{message}");
        assert_eq!(
            file(&state, shelf.id, ".polybius/Plan.md").await,
            "# Plan\n\nSee [[#fixture-web/Base.md]] and [[#fixture-doc/Base.md]], in /workspace/fixture-web.data.\n\n\
             ```\n[[#fixture-doc/Base.md]]\n```\n"
        );
        let board = r#"{"elements":[{"text":"[[#fixture-web/Base.md]]"}]}"#;
        assert_eq!(file(&state, shelf.id, ".polybius/Board.excalidraw").await, board);
        assert_eq!(
            file(&state, shelf.id, "AGENTS.md").await,
            "Work in `/workspace/fixture-web`, not /workspace/fixture-docs; read [[#fixture-doc/Base.md]].\n"
        );
        for path in [".polybius/Page.html", "src/main.rs"] {
            assert_eq!(file(&state, shelf.id, path).await, code, "{path}");
        }
        assert_eq!(file(&state, shelf.id, "README.md").await, note);
        assert_eq!(
            memory(&state, "fixture").await,
            "Web is #fixture-web, at /workspace/fixture-web; Doc at /workspace/fixture-doc."
        );
        assert_eq!(
            crate::instructions::current(&state.layout).unwrap().as_deref(),
            Some("Web: #fixture-web (`/workspace/fixture-web`). Doc: #fixture-doc.\n")
        );
        // Each log counts the notes that followed it. (The archived channel's notes follow, but nothing is said there.)
        let said = logged(&state, web.id).await;
        assert!(said[0].contains("1 repositories' notes and 1 agents' memories"), "{said:?}");
        assert!(notices(&state, shelf.id).await.iter().all(|said| !said.starts_with("Polybius brought")));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A channel's notes changed, its channel is told by a notice of Polybius's.
    #[tokio::test]
    async fn a_channel_is_told_its_notes_followed() {
        let (state, data, users) = crate::deploy::tests::people("slugs-notice").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-alpha/Base.md]]\n")]).await;
        let edit = polybius_protocol::EditChannel { display_name: Some("Fixture beta".into()), ..Default::default() };
        let renamed = crate::chat::edit_channel(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser(ada.clone()),
            axum::extract::Path(alpha.id),
            axum::Json(edit),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(renamed.name, "fixture-beta");
        idle(&state).await;
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-beta/Base.md]]\n");
        let said: Vec<String> =
            notices(&state, shelf.id).await.into_iter().filter(|said| said.starts_with("Polybius brought")).collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("Polybius brought this channel's notes in line with renamed channels (commit "));
        // Renamed by Ada, its log says so in her name.
        assert_eq!(
            logged(&state, alpha.id).await,
            ["Renamed #fixture-alpha to #fixture-beta (Fixture beta): the links to its documents followed in 0 messages, \
              1 repositories' notes and 0 agents' memories."]
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Stopped halfway, a batch is finished at the next start, each step once: the slugs swapped in the journal, the
    /// messages already followed, the instructions written and the notes committed, but nothing else marked.
    #[tokio::test]
    async fn moves_left_unfinished_are_finished_once_at_start() {
        let (state, data, users) = crate::deploy::tests::people("slugs-resume").await;
        let (ada, claude) = (&users[0], &users[3]);
        let web = make(&state, ada, "Fixture web").await;
        let doc = make(&state, ada, "Fixture doc").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        unname_repositories(&state, &[web.id, doc.id]).await;
        stale(&state, web.id, "fixture-doc", Some("fixture-doc")).await;
        stale(&state, doc.id, "fixture-web", Some("fixture-web")).await;
        let linking = post(&state, shelf.id, ada, "[[#fixture-doc/a]] [[#fixture-web/b]]").await;
        remember(&state, claude.id, "fixture", "Web is #fixture-doc.").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-doc/a]] [[#fixture-web/b]]\n")]).await;
        write_instructions(&state, "Web is #fixture-doc.\n");

        // The batch, journaled with the new slugs; then its steps taken, up to a stop.
        let moves = plan(&*state.db.conn().await, Asked::Every).await.unwrap();
        assert_eq!(moves.len(), 2);
        let batch = journal(&state, &moves, Why::Aligned, "Polybius").await.unwrap();
        let rows = journaled(&*state.db.conn().await).await.unwrap();
        let rewrite = Rewrite::new(rows.iter().map(|m| m.pair.clone()).collect(), &state.workspace.slug());
        links(&state, &rows, &rewrite, &state).await.unwrap();
        let after = applied(&rewrite, "Web is #fixture-doc.\n", TOLD).unwrap();
        mark(&state, batch, None, &format!("instructions {}", fingerprint(&after))).await.unwrap();
        crate::instructions::write(&state.layout, Some("Web is #fixture-doc.\n"), &after, 2).unwrap();
        let repo = state.git.path_of(shelf.id);
        let parent = tip(&state, shelf.id).await;
        let files: Vec<(String, String)> =
            rewritten_notes(&state, &repo, &parent, &rewrite).await.unwrap().into_iter().map(|(p, t, _)| (p, t)).collect();
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let made = crate::edits::texts_commit(&state.git, &repo, &parent, &files, "docs: fixture", &identity).await.unwrap();
        let record = Made { branch: "dev".into(), commit: Some(made.clone()), pairs: vec![0, 1], held: Vec::new() };
        mark(&state, batch, None, &record.step(shelf.id)).await.unwrap();
        let moved = ["update-ref", "refs/heads/dev", made.as_str(), parent.as_str()];
        assert!(state.git.run_as(&repo, &moved, None, 100, Some(&identity)).await.unwrap().ok);
        assert!(!journal_empty(&state).await);

        // At start, the batch is finished first: each text follows the swap once, never twice (back).
        assert_eq!(settle(&state).await, 0);
        assert!(journal_empty(&state).await);
        assert_eq!(body(&state, linking).await, "[[#fixture-web/a]] [[#fixture-doc/b]]");
        assert_eq!(memory(&state, "fixture").await, "Web is #fixture-web.");
        assert_eq!(crate::instructions::current(&state.layout).unwrap().as_deref(), Some("Web is #fixture-web.\n"));
        assert_eq!(tip(&state, shelf.id).await, made);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-web/a]] [[#fixture-doc/b]]\n");
        assert_eq!(logged(&state, web.id).await.len(), 1);
        let said = logged(&state, web.id).await;
        assert!(said[0].contains("followed in 1 messages, 1 repositories' notes and 1 agents' memories"), "{said:?}");
        // Stopped before it was told, its channel is told now, once.
        let told: Vec<String> =
            notices(&state, shelf.id).await.into_iter().filter(|said| said.starts_with("Polybius brought")).collect();
        let commit = &made[..7];
        assert_eq!(told, [format!("Polybius brought this channel's notes in line with renamed channels (commit {commit}).")]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A step that fails stays in the journal, and is taken again later; the log waits for it.
    #[tokio::test]
    async fn a_failed_step_is_taken_again() {
        let (state, data, users) = crate::deploy::tests::people("slugs-retry").await;
        let (ada, claude) = (&users[0], &users[3]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        remember(&state, claude.id, "fixture", "Alpha is #fixture-old.").await;
        // The instructions cannot be read: a folder stands where they are.
        let instructions = state.layout.instructions();
        let _ = std::fs::remove_file(&instructions);
        std::fs::create_dir_all(&instructions).unwrap();
        assert_eq!(settle(&state).await, 1);
        assert_eq!(slug(&state, alpha.id).await, "fixture-alpha");
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-alpha.");
        assert!(!journal_empty(&state).await && logged(&state, alpha.id).await.is_empty());
        // Once they can, the step is taken again, and the log written.
        std::fs::remove_dir(&instructions).unwrap();
        write_instructions(&state, "Alpha is #fixture-old.\n");
        assert_eq!(settle(&state).await, 0);
        assert_eq!(crate::instructions::current(&state.layout).unwrap().as_deref(), Some("Alpha is #fixture-alpha.\n"));
        assert!(journal_empty(&state).await);
        assert_eq!(logged(&state, alpha.id).await.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The dry run says what a start would move, and moves nothing.
    #[tokio::test]
    async fn the_dry_run_moves_nothing() {
        let (state, data, users) = crate::deploy::tests::people("slugs-dry").await;
        let alpha = make(&state, &users[0], "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        assert_eq!(planned(&state.db).await.unwrap(), ["#fixture-old to #fixture-alpha"]);
        assert_eq!(slug(&state, alpha.id).await, "fixture-old");
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The repositories whose main branch moves, as by someone's commit, just before Polybius would move it there (see
    /// `notes`): once each time one is listed.
    static MEANWHILE: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

    pub(super) async fn meanwhile(state: &AppState, repo: &std::path::Path, branch: &str, tip: &str) {
        let due = {
            let mut listed = MEANWHILE.lock().unwrap();
            listed.iter().position(|p| p == repo).map(|k| listed.remove(k)).is_some()
        };
        if due {
            let files = [(format!("meanwhile-{}.md", crate::db::now()), "Meanwhile.\n".to_owned())];
            let identity = crate::repos::Identity::polybius(&state.public_origin);
            crate::edits::commit_texts(&state.git, repo, branch, tip, &files, "docs: meanwhile", &identity).await.unwrap();
        }
    }

    fn move_meanwhile(state: &AppState, id: Id, times: usize) {
        MEANWHILE.lock().unwrap().extend(std::iter::repeat_n(state.git.path_of(id), times));
    }

    #[test]
    fn addresses_follow_by_their_fields_in_their_own_workspace() {
        let rewrite = swap();
        // In the workspace: its channel's field wherever it is, the workspace's named or not; another's stays.
        let text = "/?file=Plan.md&c=fixture-web /?c=fixture-web&w=other /?c=fixture-web&w=fixture-ws&file=a.";
        assert_eq!(
            applied(&rewrite, text, message(true)).as_deref(),
            Some("/?file=Plan.md&c=fixture-doc /?c=fixture-web&w=other /?c=fixture-doc&w=fixture-ws&file=a.")
        );
        // Elsewhere: only an address naming the workspace; links are the other workspace's own.
        let text = "/?c=fixture-web /?file=a&c=fixture-web&w=fixture-ws [[#fixture-web/a.md]] /?w=other&c=fixture-web";
        assert_eq!(
            applied(&rewrite, text, message(false)).as_deref(),
            Some("/?c=fixture-web /?file=a&c=fixture-doc&w=fixture-ws [[#fixture-web/a.md]] /?w=other&c=fixture-web")
        );
    }

    #[test]
    fn indented_code_and_a_list_item_s_fences_show_links_as_written() {
        let rewrite = swap();
        let text = "Text\n\n    [[#fixture-web/a]]\n\n- An item\n\n  ```\n  [[#fixture-web/b]]\n  ```\n\n1. A step\n   \
                    ~~~~\n   [[#fixture-web/c]]\n   ~~~~\n\n[[#fixture-web/d]]\n    \
                    [[#fixture-web/e]]\n\n\t[[#fixture-web/f]]\n";
        let followed = "Text\n\n    [[#fixture-web/a]]\n\n- An item\n\n  ```\n  [[#fixture-web/b]]\n  ```\n\n1. A step\n   \
                        ~~~~\n   [[#fixture-web/c]]\n   ~~~~\n\n[[#fixture-doc/d]]\n    \
                        [[#fixture-doc/e]]\n\n\t[[#fixture-web/f]]\n";
        assert_eq!(applied(&rewrite, text, NOTE).as_deref(), Some(followed));
    }

    /// Renamed, a channel keeps a numbered slug only while the slug its name makes is another's.
    #[tokio::test]
    async fn a_rename_takes_the_plain_slug_when_it_is_free() {
        let (state, data, users) = crate::deploy::tests::people("slugs-plain").await;
        let ada = &users[0];
        let sprint = make(&state, ada, "Fixture sprint 3").await;
        assert_eq!(sprint.name, "fixture-sprint-3");
        let moved = follow(&state, &sprint, "Fixture sprint", Why::Renamed, "Ada").await.unwrap();
        assert_eq!(moved.as_deref(), Some("fixture-sprint"));
        idle(&state).await;
        // Its plain slug another's, a numbered one stays as it is, through a change of case.
        let site = make(&state, ada, "Fixture site").await;
        let other = make(&state, ada, "Fixture site").await;
        assert_eq!(other.name, "fixture-site-2");
        assert_eq!(follow(&state, &other, "Fixture Site", Why::Renamed, "Ada").await.unwrap(), None);
        // Once it is free, the same rename takes it.
        crate::archive::archive(&state, ada, site.id).await.unwrap();
        crate::archive::delete(&state, ada, site.id).await.unwrap();
        let other = crate::chat::channel_by_id(&state.db, other.id).await.unwrap().unwrap();
        let moved = follow(&state, &other, "Fixture SITE", Why::Renamed, "Ada").await.unwrap();
        assert_eq!(moved.as_deref(), Some("fixture-site"));
        idle(&state).await;
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Every repository's name is taken, a row no channel would have (a direct conversation's, left by older data)
    /// included: a move never takes it.
    #[tokio::test]
    async fn no_repository_s_name_is_taken_twice() {
        let (state, data, users) = crate::deploy::tests::people("slugs-taken").await;
        let (ada, bo) = (&users[0], &users[1]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", Some("fixture-old")).await;
        let (direct, _) = crate::chat::direct_between(&state, ada.id, bo.id).await.unwrap();
        {
            let conn = state.db.conn().await;
            conn.execute("DELETE FROM repositories WHERE channel_id = ?1", [direct.id]).await.unwrap();
            let sql = "INSERT INTO repositories (channel_id, name, created_by, created_at) VALUES (?1, 'fixture-alpha', ?2, 0)";
            conn.execute(sql, (direct.id, ada.id)).await.unwrap();
        }
        assert_eq!(settle(&state).await, 1);
        assert_eq!(slug(&state, alpha.id).await, "fixture-alpha");
        let name = repository(&state, alpha.id).await.unwrap();
        assert!(name != "fixture-alpha" && name.starts_with("fixture-alpha-"), "{name}");
        assert_eq!(repository(&state, direct.id).await.as_deref(), Some("fixture-alpha"));
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Another workspace's messages follow only the addresses naming the moves' workspace, once: stopped after they
    /// followed, before that was marked or counted, they are not rewritten again, and what followed is still counted.
    #[tokio::test]
    async fn another_workspace_s_addresses_follow_once() {
        let two = crate::workspaces::tests::two("slugs-elsewhere").await;
        let (first, second) = (&two.first, &two.second);
        let web = make(second, &two.ada, "Fixture web").await;
        let doc = make(second, &two.ada, "Fixture doc").await;
        unname_repositories(second, &[web.id, doc.id]).await;
        stale(second, web.id, "fixture-doc", Some("fixture-doc")).await;
        stale(second, doc.id, "fixture-web", Some("fixture-web")).await;
        let named = second.workspace.slug();
        let written = format!("/?w={named}&c=fixture-doc /?c=fixture-doc&w=first [[#fixture-doc/a]] /?c=fixture-doc");
        let id = crate::chat::insert_record(&first.db, 1, two.ada.id, &written, None).await.unwrap();

        let moves = plan(&*second.db.conn().await, Asked::Every).await.unwrap();
        let batch = journal(second, &moves, Why::Aligned, "Polybius").await.unwrap();
        let rows = journaled(&*second.db.conn().await).await.unwrap();
        let rewrite = Rewrite::new(rows.iter().map(|m| m.pair.clone()).collect(), &named);
        assert_eq!(links_in(first, second.workspace.id, batch, &rewrite, false).await.unwrap(), [1, 0]);
        let followed = format!("/?w={named}&c=fixture-web /?c=fixture-doc&w=first [[#fixture-doc/a]] /?c=fixture-doc");
        assert_eq!(body(first, id).await, followed);

        assert_eq!(settle(second).await, 0);
        assert_eq!(body(first, id).await, followed);
        assert!(journal_empty(second).await);
        let said = logged(second, web.id).await;
        assert!(said[0].contains("followed in 1 messages"), "{said:?}");
        let said = logged(second, doc.id).await;
        assert!(said[0].contains("followed in 0 messages"), "{said:?}");
        // (Done, the batch is forgotten everywhere.)
        let conn = first.db.conn().await;
        let mut rows = conn.query("SELECT COUNT(*) FROM slug_links_done", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0);
    }

    /// A repository's branch moved as its notes were committed, they are committed again on top of it.
    #[tokio::test]
    async fn notes_follow_on_top_of_a_branch_that_moved() {
        let (state, data, users) = crate::deploy::tests::people("slugs-moved").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]]\n")]).await;
        move_meanwhile(&state, shelf.id, 1);
        assert_eq!(settle(&state).await, 1);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]]\n");
        let parent = show(&state, shelf.id, "--format=%s").await;
        assert_eq!(parent.trim(), "docs: links and paths follow the channels' new slugs");
        let before = state.git.run(&state.git.path_of(shelf.id), &["log", "-1", "--format=%s", "dev~1"], None, 4096).await;
        assert_eq!(before.unwrap().text().trim(), "docs: meanwhile");
        assert!(logged(&state, alpha.id).await[0].contains("1 repositories' notes"));
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A step that always fails is tried once a round, a few times, then given up: said in the error log each time,
    /// and in the channel by Polybius once given up. Meanwhile, the batches after it go on with the rest.
    #[tokio::test]
    async fn a_step_that_always_fails_is_given_up_and_said() {
        let (state, data, users) = crate::deploy::tests::people("slugs-give-up").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let beta = make(&state, ada, "Fixture beta").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]] [[#fixture-beta/b]]\n")]).await;
        let linking = post(&state, shelf.id, ada, "[[#fixture-beta/b]]").await;
        // The shelf's branch moves whenever Polybius would move it, for the first batch's every try.
        move_meanwhile(&state, shelf.id, TRIES * TRIES);
        assert_eq!(settle(&state).await, 1);
        assert!(!journal_empty(&state).await && logged(&state, alpha.id).await.is_empty());

        // A later move goes on with what it can: its messages follow; the shelf's notes wait for the first batch's.
        let moved = follow(&state, &beta, "Fixture gamma", Why::Renamed, "Ada").await.unwrap();
        assert_eq!(moved.as_deref(), Some("fixture-gamma"));
        idle(&state).await;
        assert_eq!(body(&state, linking).await, "[[#fixture-gamma/b]]");
        assert!(file(&state, shelf.id, ".polybius/Base.md").await.starts_with("[[#fixture-old/a]] [[#fixture-beta/b]]"));

        // A third try, and it is given up: the later batch then takes the shelf's notes, and both are done.
        assert_eq!(settle(&state).await, 0);
        assert!(journal_empty(&state).await);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-old/a]] [[#fixture-gamma/b]]\n");
        let said = notices(&state, shelf.id).await;
        let gave_up = "Polybius could not bring this channel's notes in line with renamed channels and gave up: they may \
                       still name #fixture-old by their former slugs (the error log says why).";
        assert_eq!(said.iter().filter(|s| *s == gave_up).count(), 1, "{said:?}");
        assert_eq!(said.iter().filter(|s| s.starts_with("Polybius brought")).count(), 1, "{said:?}");
        let logged_alpha = logged(&state, alpha.id).await;
        assert!(logged_alpha[0].ends_with("Some texts could not follow and still name it #fixture-old (see the error log)."));
        let kinds = [crate::logbook::kind::ERROR.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 100 };
        let errors = crate::logbook::read(&state, &crate::logbook::Book::Workspace, &span, |_| true).await;
        let about: Vec<&str> =
            errors.iter().map(|e| e.text.as_str()).filter(|t| t.contains("the notes of #fixture-shelf")).collect();
        assert_eq!(about.len(), TRIES, "{about:?}");
        assert!(about[TRIES - 1].contains("given up"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A file a channel publishes (its `AGENTS.md`) is left as it is, for a person to change, and its channel is told;
    /// its notes, never published, follow.
    #[tokio::test]
    async fn published_files_are_left_to_people() {
        let (state, data, users) = crate::deploy::tests::people("slugs-published").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        let files = [(".polybius/Base.md", "[[#fixture-old/a]]\n"), ("AGENTS.md", "Read [[#fixture-old/a]].\n")];
        commit(&state, shelf.id, ada, &files).await;
        let mut settings = crate::mirror::settings_of(&state, shelf.id).await;
        settings.on = true;
        let key = format!("mirror:{}", shelf.id);
        crate::db::set_setting(&state.db, &key, Some(&serde_json::to_string(&settings).unwrap())).await.unwrap();

        assert_eq!(settle(&state).await, 1);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]]\n");
        assert_eq!(file(&state, shelf.id, "AGENTS.md").await, "Read [[#fixture-old/a]].\n");
        let said: Vec<String> =
            notices(&state, shelf.id).await.into_iter().filter(|s| s.starts_with("Polybius brought")).collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].ends_with(
                "AGENTS.md still name renamed channels by their former slugs (#fixture-old): this channel publishes them, so \
                 Polybius left them for you to change."
            ),
            "{said:?}"
        );
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
