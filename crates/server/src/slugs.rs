//! A channel's slug follows its name: renamed, a channel takes the slug its new name makes (`Website` makes `website`;
//! a number after it when another channel has it), and everything that names it by its slug follows, so that no one is
//! left with a name that no longer says what the channel is:
//!
//! - the links to its documents (`[[#slug/path]]`, and their addresses written out, `?c=slug`, `?w=<workspace>&c=slug`)
//!   in every message and message box of the workspace (outside code, which shows them as written), and the addresses
//!   naming this workspace in the others';
//! - the agents' memories and the workspace's instructions for agents, which name it as the agents address it
//!   (`#slug`), link to its documents and name its copy and data folder in their containers (`/workspace/<name>`,
//!   `/workspace/<name>.data`, `/workspace/<name>.git`, whole paths only);
//! - every channel's notes (the Markdown and the whiteboards of its repository's `.polybius/` folder) and its
//!   repository's `AGENTS.md`: their links, outside code, and those paths; never its code, nor a Markdown file outside
//!   its notes. A commit on the repository's main branch, by Polybius itself (`repos::Identity::polybius`), its message
//!   naming no channel (a published repository publishes its messages), and a notice of Polybius's in its channel;
//! - its repository's name, and so its copy's and data folder's names in the agents' containers.
//!
//! A channel already in line with its name keeps its slug (`in_line`): the slug its name makes, or that slug with a
//! number after it (`site-3`, given when another had `site`, stays `site-3` once `site` is free). Moves are planned
//! together (`plan`), each channel's final slug at once, then every text is rewritten once, all the moves' pairs
//! together. Archived channels hold their slugs (none takes them), their notes follow other channels' moves as any
//! channel's do, and a channel brought back from the archive is brought in line with its name (`archive::unarchive`).
//! A direct conversation has no slug.
//!
//! **The journal.** A batch of moves is written in `slug_moves` in the same transaction as the new slugs, each channel
//! with its slug and repository's name before and after, why it moved and for whom, then taken through its steps: the
//! links in messages (`links`), the memories, the instructions, each repository's notes, and the channel's log, each
//! marked done in the journal as it is done, and the batch removed once all are. Every step is safe to take again: the
//! messages and the memories change in the transaction that marks them done (in another workspace, guarded by its
//! `slug_links_done`); the instructions and a repository's commit are marked as about to be written before they are,
//! with what they will be, and found written if they are; a log entry already written is not written again. A step
//! that fails stays in the journal, and is taken again at the next start or move, the batches after it leaving what it
//! covers alone meanwhile so texts always follow the moves in order. As the server starts, the batches left unfinished
//! are finished first, then every channel whose slug is not in line with its name is brought in line (`settle`).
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

use polybius_protocol::{Channel, ChannelKind, Event, Id, words::words};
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

/// Whether an address's slug ends where `rest` starts: nothing more of it follows (`&`, `#`, a space, the end).
fn address_end(rest: &str) -> bool {
    !rest.chars().next().is_some_and(|c| c.is_alphanumeric() || "-_%".contains(c))
}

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
    /// How an address names the moves' workspace, up to the channel: `?w=<workspace>&c=`.
    in_workspace: String,
}

/// A rewrite found at a place in a text: how long what it replaces is, what replaces it, and the pair it is of.
type Found = Option<(usize, String, usize)>;

impl Rewrite {
    /// The moves `pairs`, of the workspace whose slug is `workspace`.
    pub fn new(pairs: Vec<Pair>, workspace: &str) -> Self {
        let addressed = pairs.iter().map(|p| (encoded(&p.from), encoded(&p.to))).collect();
        Rewrite { pairs, encoded: addressed, in_workspace: format!("?w={}&c=", encoded(workspace)) }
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

    /// A document's address written out, `?w=<workspace>&c=slug` (or `?c=slug` when `here`), at the start of `rest`.
    fn address(&self, rest: &str, here: bool) -> Found {
        let (prefix, tail) = match rest.strip_prefix(self.in_workspace.as_str()) {
            Some(tail) => (self.in_workspace.as_str(), tail),
            None if here => ("?c=", rest.strip_prefix("?c=")?),
            None => return None,
        };
        self.encoded.iter().enumerate().find_map(|(k, (from, to))| {
            address_end(tail.strip_prefix(from.as_str())?).then(|| (prefix.len() + from.len(), format!("{prefix}{to}"), k))
        })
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
/// backticks or tildes or more to the one that closes it, or the end) and its code spans (from a run of backticks to
/// the next run of as many, within a paragraph). Byte ranges, in order.
fn code_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    // (The fence open: its character, its length, where it starts.)
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut paragraph: Option<usize> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let content = line.trim_end_matches(['\n', '\r']);
        let unindented = content.trim_start_matches(' ');
        let indent = content.len() - unindented.len();
        let run_of = |mark: u8| unindented.bytes().take_while(|b| *b == mark).count();
        if let Some((mark, length, from)) = fence {
            let run = run_of(mark);
            if indent <= 3 && run >= length && unindented[run..].trim().is_empty() {
                ranges.push(from..offset);
                fence = None;
            }
            continue;
        }
        if indent <= 3
            && let Some(mark @ (b'`' | b'~')) = unindented.bytes().next()
        {
            let run = run_of(mark);
            // (A backtick fence's words after it hold no backtick: a line that does opens a code span.)
            if run >= 3 && !(mark == b'`' && unindented[run..].contains('`')) {
                if let Some(from) = paragraph.take() {
                    spans(text, from..start, &mut ranges);
                }
                fence = Some((mark, run, start));
                continue;
            }
        }
        if content.trim().is_empty() {
            if let Some(from) = paragraph.take() {
                spans(text, from..start, &mut ranges);
            }
        } else if paragraph.is_none() {
            paragraph = Some(start);
        }
    }
    if let Some((_, _, from)) = fence {
        ranges.push(from..text.len());
    }
    if let Some(from) = paragraph {
        spans(text, from..text.len(), &mut ranges);
    }
    ranges.sort_by_key(|r| r.start);
    ranges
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

/// Which channels a plan looks at: every one (archived ones aside), by its display name, or one, by the name given.
#[derive(Clone, Copy, Debug)]
pub enum Asked<'a> {
    Every,
    One(Id, &'a str),
}

/// The moves that bring the slugs `asked` names in line with their names (see `in_line`), planned together: each one's
/// final slug, never one between. Every channel holds its slug, archived ones too (a direct conversation has none);
/// those that move give theirs up together, so two may take each other's. A move takes the slug its name makes when it
/// is free, the oldest channel first, else that slug with the lowest number after it that is free (`site-2`), and its
/// repository's name follows (`repos::repository_name_among`). A channel with no display name goes by its slug.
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
        let wanted = match asked {
            Asked::Every => (!row.archived && !row.display.is_empty()).then_some(row.display.as_str()),
            Asked::One(id, name) => (row.id == id).then_some(name),
        };
        if let Some(name) = wanted
            && !in_line(&row.slug, name)
        {
            movers.push((at, name.to_owned()));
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
            None if matches!(asked, Asked::One(..)) => {
                return Err(ApiError::Conflict(
                    words("Too many channels are called {display_name}.").with("display_name", name.as_str()),
                ));
            }
            None => tracing::error!("No slug is free for #{}, called {name}: it keeps its own", rows[*at].slug),
        }
    }
    // (The repositories that keep their names, those of the channels that stay where they are among them, hold them.)
    let mut taken: HashSet<String> = rows
        .iter()
        .enumerate()
        .filter(|(at, _)| movers.iter().zip(&slugs).all(|((mover, _), slug)| mover != at || slug.is_none()))
        .filter_map(|(_, r)| r.repository.clone())
        .collect();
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

    /// What its channel's log says of it.
    fn said(&self) -> String {
        let followed = format!(
            "the links to its documents followed in {} messages, {} repositories' notes and {} agents' memories",
            self.messages, self.repositories, self.memories
        );
        match self.why {
            Why::Renamed => format!("Renamed #{} to #{} ({}): {followed}.", self.pair.from, self.pair.to, self.name),
            Why::Aligned => format!(
                "Brought #{} in line with its name, {}: it is #{} now, and {followed}.",
                self.pair.from, self.name, self.pair.to
            ),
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

/// Takes every batch in the journal through the steps it has left, oldest first. A step that fails stays in the
/// journal, to be taken again at the next start or move; what it covers (`blocked`: the messages, the memories, the
/// instructions, a repository's notes) is left alone by the batches after it meanwhile, so texts follow the moves in
/// their order.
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

/// Takes the batch `moves` through the steps it has left (see `work`).
async fn take(state: &AppState, moves: &[Journaled], blocked: &mut HashSet<String>) {
    let batch = moves[0].batch;
    let first = &moves[0];
    let rewrite = Rewrite::new(moves.iter().map(|m| m.pair.clone()).collect(), &state.workspace.slug());
    let mut complete = true;
    let failed = |unit: &str, outcome: ApiResult<()>, blocked: &mut HashSet<String>| match outcome {
        Ok(()) => false,
        Err(e) => {
            tracing::error!("Could not bring {unit} in line with the channels' new slugs (it is tried again later): {e:?}");
            blocked.insert(unit.to_owned());
            true
        }
    };
    for unit in ["links", "memories", "instructions"] {
        if first.done(unit) {
            continue;
        }
        if blocked.contains(unit) {
            complete = false;
            continue;
        }
        let outcome = match unit {
            "links" => links(state, moves, &rewrite).await,
            "memories" => memories(state, moves, &rewrite).await,
            _ => instructions(state, first, &rewrite).await,
        };
        if failed(unit, outcome, blocked) {
            complete = false;
        }
    }
    let channels = match every_channel(state).await {
        Ok(channels) => channels,
        Err(e) => {
            tracing::error!("Could not list the channels whose notes follow the new slugs: {e:?}");
            return;
        }
    };
    for channel in channels {
        let unit = format!("notes {}", channel.id);
        if first.done(&unit) {
            continue;
        }
        if blocked.contains(&unit) {
            complete = false;
            continue;
        }
        let outcome = notes(state, moves, &rewrite, &channel).await;
        if failed(&unit, outcome, blocked) {
            complete = false;
        }
    }
    if !complete {
        return;
    }
    // Each channel's log says it, once every step is done; then the batch goes.
    let fresh = match journaled(&*state.db.conn().await).await {
        Ok(all) => all.into_iter().filter(|m| m.batch == batch).collect::<Vec<_>>(),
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

/// The links in every workspace's messages and message boxes follow the moves (see `links_in`).
async fn links(state: &AppState, moves: &[Journaled], rewrite: &Rewrite) -> ApiResult<()> {
    let mut counts = vec![0; moves.len()];
    for other in workspaces(state) {
        let here = other.workspace.id == state.workspace.id;
        let found = links_in(&other, state.workspace.id, moves[0].batch, rewrite, here).await?;
        for (count, n) in counts.iter_mut().zip(found) {
            *count += n;
        }
    }
    tally(state, moves, "messages", &counts, "links").await
}

/// In the workspace `other` (`here`: the moves' own), the messages and message boxes linking to the moved channels'
/// documents follow (each message's people told of it), unless they did already for this batch of the workspace
/// `origin`: they change in the transaction that says so. Answers how many changed, by pair.
async fn links_in(other: &AppState, origin: Id, batch: i64, rewrite: &Rewrite, here: bool) -> ApiResult<Vec<i64>> {
    let reach = message(here);
    let needles: Vec<turso::Value> = rewrite.needles(reach).into_iter().map(turso::Value::from).collect();
    let mut counts = vec![0_i64; rewrite.pairs.len()];
    let mut told = Vec::new();
    {
        let conn = other.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let mut rows = conn.query("SELECT 1 FROM slug_links_done WHERE origin = ?1 AND batch = ?2", (origin, batch)).await?;
            if rows.next().await?.is_some() {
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
            conn.execute("INSERT INTO slug_links_done (origin, batch) VALUES (?1, ?2)", (origin, batch)).await?;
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
/// proposal's is). What they will be is marked first (`instructions <fingerprint>`): found so, they were written
/// already.
async fn instructions(state: &AppState, first: &Journaled, rewrite: &Rewrite) -> ApiResult<()> {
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

/// In the repository of `channel`, the notes (the Markdown and the whiteboards of its `.polybius/` folder) and its
/// `AGENTS.md` follow the moves: one commit on its main branch, by Polybius, said in the channel by a notice of
/// Polybius's (unless it is archived). The commit is marked first (`notes-pending <channel> <commit> <moves>`): found
/// on the branch, it was made already.
async fn notes(state: &AppState, moves: &[Journaled], rewrite: &Rewrite, channel: &Channel) -> ApiResult<()> {
    let (batch, unit) = (moves[0].batch, format!("notes {}", channel.id));
    let repo = state.git.path_of(channel.id);
    let git = &state.git;
    let pending = format!("notes-pending {} ", channel.id);
    // (Each commit marked, with the moves it follows: `<commit> <k>,<k>…`, by their order in the batch.)
    let made: Vec<(&str, Vec<usize>)> = moves[0]
        .steps
        .iter()
        .filter_map(|s| s.strip_prefix(pending.as_str()))
        .filter_map(|s| s.split_once(' '))
        .map(|(commit, pairs)| (commit, pairs.split(',').filter_map(|k| k.parse().ok()).collect()))
        .collect();
    let mut counts = vec![0_i64; moves.len()];
    for _attempt in 0..3 {
        let Some((branch, tip)) = main_tip(state, &repo).await? else { return mark(state, batch, None, &unit).await };
        for (commit, pairs) in &made {
            if *commit == tip || git.is_ancestor(&repo, commit, &tip).await {
                once_each(&mut counts, pairs);
                return tally(state, moves, "repositories", &counts, &unit).await;
            }
        }
        let (files, pairs) = rewritten_notes(state, &repo, &tip, rewrite).await?;
        if files.is_empty() {
            return mark(state, batch, None, &unit).await;
        }
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let message = "docs: links and paths follow the channels' new slugs";
        let commit = crate::edits::texts_commit(git, &repo, &tip, &files, message, &identity).await?;
        let followed = pairs.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
        mark(state, batch, None, &format!("{pending}{commit} {followed}")).await?;
        let full = format!("refs/heads/{branch}");
        let args = ["update-ref", "-m", "commit", &full, &commit, &tip];
        let moved = git.run_as(&repo, &args, None, 1024, Some(&identity)).await?;
        if !moved.ok {
            // (Its branch moved meanwhile: again, from where it is now.)
            continue;
        }
        once_each(&mut counts, &pairs);
        tally(state, moves, "repositories", &counts, &unit).await?;
        if channel.archived_at.is_none() {
            let short: String = commit.chars().take(7).collect();
            let notice =
                words("Polybius brought this channel's notes in line with renamed channels (commit {commit}).")
                    .with("commit", short);
            if let Err(e) = crate::chat::post_own_notice(state, channel, channel.created_by, &notice.into()).await {
                tracing::warn!("Could not say in #{} that its notes followed the new slugs: {e}", channel.name);
            }
        }
        crate::mirror::moved(state, channel.id, &[branch]).await;
        return Ok(());
    }
    Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", channel.name.as_str())))
}

/// Counts one repository for each move of `pairs` (by its order in the batch).
fn once_each<'a>(counts: &mut [i64], pairs: impl IntoIterator<Item = &'a usize>) {
    for k in pairs {
        if let Some(n) = counts.get_mut(*k) {
            *n = 1;
        }
    }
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

/// The notes of the repository at `repo`, at the commit `tip`, that follow the moves (see `reach_of`), as they become,
/// and the pairs that changed them.
async fn rewritten_notes(
    state: &AppState,
    repo: &std::path::Path,
    tip: &str,
    rewrite: &Rewrite,
) -> ApiResult<(Vec<(String, String)>, BTreeSet<usize>)> {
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
    let (mut files, mut pairs) = (Vec::new(), BTreeSet::new());
    for path in paths {
        let Some(reach) = reach_of(&path) else { continue };
        let shown = git.run(repo, &["cat-file", "blob", &format!("{tip}:{path}")], None, crate::repos::MAX_BLOB).await?;
        if !shown.ok || shown.truncated {
            continue;
        }
        let Ok(text) = String::from_utf8(shown.stdout) else { continue };
        if let Some((text, changed)) = rewrite.apply(&text, reach) {
            files.push((path, text));
            pairs.extend(changed);
        }
    }
    Ok((files, pairs))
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

/// The channel `channel` is to go by the name `name` (`why`: renamed by `by`, or brought in line with its name by
/// Polybius): it takes the slug that name makes, unless its slug is in line with it already (see `in_line`), the name
/// kept with it, and everything that goes by its slug follows (see the module's notes), after what the journal holds
/// unfinished. Called with the workspace's writes held. Answers its new slug, if it moved.
pub async fn follow(state: &AppState, channel: &Channel, name: &str, why: Why, by: &str) -> ApiResult<Option<String>> {
    if channel.kind != ChannelKind::Channel {
        return Ok(None);
    }
    let moves = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::One(channel.id, name)).await?
    };
    let Some(to) = moves.first().map(|m| m.pair.to.clone()) else { return Ok(None) };
    journal(state, &moves, why, by).await?;
    tracing::info!("#{} is #{to} now", channel.name);
    work(state, &mut HashSet::new()).await;
    Ok(Some(to))
}

/// As the server starts: finishes the moves the journal holds unfinished, then brings every channel's slug in line with
/// its name (see `plan`), all in one batch: everything that goes by their slugs follows, and each one's log says so, by
/// Polybius. A channel in line already is left as it is, so running it again moves nothing. Answers how many moved.
pub async fn settle(state: &AppState) -> usize {
    let _gate = state.writes.lock().await;
    let mut blocked = HashSet::new();
    work(state, &mut blocked).await;
    let planned = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::Every).await
    };
    let moves = match planned {
        Ok(moves) => moves,
        Err(e) => {
            tracing::error!("Could not plan the channels' slugs in line with their names: {e:?}");
            return 0;
        }
    };
    if moves.is_empty() {
        return 0;
    }
    if let Err(e) = journal(state, &moves, Why::Aligned, "Polybius").await {
        tracing::error!("Could not bring the channels' slugs in line with their names: {e:?}");
        return 0;
    }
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
        assert_eq!(slug(&state, kept.id).await, "fixture-kept");
        state.db.conn().await.execute("UPDATE channels SET name = 'fixture-gone' WHERE id = ?1", [kept.id]).await.unwrap();
        crate::archive::archive(&state, ada, kept.id).await.unwrap();
        assert_eq!(settle(&state).await, 0, "an archived channel is not brought in line");
        let newer = make(&state, ada, "Fixture kept").await;
        assert_eq!(slug(&state, newer.id).await, "fixture-kept");
        crate::archive::unarchive(&state, ada, kept.id, &[]).await.unwrap();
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
        let polybius = format!("Polybius <polybius@{}>", crate::repos::host_of(&state.public_origin));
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
        links(&state, &rows, &rewrite).await.unwrap();
        let after = applied(&rewrite, "Web is #fixture-doc.\n", TOLD).unwrap();
        mark(&state, batch, None, &format!("instructions {}", fingerprint(&after))).await.unwrap();
        crate::instructions::write(&state.layout, Some("Web is #fixture-doc.\n"), &after, 2).unwrap();
        let repo = state.git.path_of(shelf.id);
        let parent = tip(&state, shelf.id).await;
        let (files, _) = rewritten_notes(&state, &repo, &parent, &rewrite).await.unwrap();
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let made = crate::edits::texts_commit(&state.git, &repo, &parent, &files, "docs: fixture", &identity).await.unwrap();
        mark(&state, batch, None, &format!("notes-pending {} {made} 0,1", shelf.id)).await.unwrap();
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
}
