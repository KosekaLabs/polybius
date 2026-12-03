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
//! Only what was written before a move follows it, never what was written since for the channel that goes by the slug
//! (a new channel that takes a slug given up included): with the batch, the journal keeps what each step stops at (the
//! newest message and memory, the instructions' text, see `journal`, and each repository's main branch's tip, read just
//! before, see `Tips`); a message or memory its author edited since is left as it is, and so is a note's line committed
//! since (by `git blame`: a line re-indented, or moved in its file with enough to it to be recognised, is as old as it
//! was, while a shorter line moved counts as new; a commit made before the move but merged after it counts as new, see
//! `Since`). What Polybius rewrites is its own in the histories (a message's edits, a memory's earlier texts, a commit
//! by Polybius), and stays as old as what it replaced for the moves after: no one reads a message as edited since by
//! it (`message_edits::rewrite`), and a memory keeps its place among the others (`memory::rewrite_by_polybius`).
//!
//! **The journal.** A batch of moves is written in `slug_moves` in the same transaction as the new slugs, with the
//! workspace's writes held, each channel with its slug and repository's name before and after, why it moved and for
//! whom, and what its steps stop at: the newest message in `slug_links_done`, the rest in `slug_marks`. The rest follows
//! outside the writes, in a round of its own (`Work`): the batch is taken through its steps, the links in each
//! workspace's messages (`links`), the memories, the instructions, each repository's notes, what each channel is told
//! of them (`told`), and the channel's log, each marked done in the journal as it is done, and the batch removed once
//! all are. Posting waits for none of it but a short transaction now and then: the messages and the memories are read
//! and changed by parts of `PART`, each in a transaction of its own; the instructions alone are rewritten with the
//! writes held, being one file. Every step is safe to take again: each part of the messages and the memories changes in
//! the transaction that says how far they went (the messages' in each workspace's `slug_links_done`, the memories' in
//! `slug_marks`); the instructions and a repository's commit are marked as about to be written before they are, with
//! what they will be, and found written if they are; a log entry is marked with its second before it is written, and
//! found written if it is. A step that fails is said in the workspace's error log and stays in the journal, tried
//! again at each start and by a round of its own once it is due (`rearm`), a minute after its first failure, then twice
//! as long each time, an hour at most, until it passes: texts naming a channel by its former slug never stay so. After
//! `TRIES` failures, Polybius says so in the channels concerned, once (`failed`), and their logs say the move with what
//! has not followed yet, then again once it has. The batches after a failing step leave what it covers alone
//! meanwhile, so texts always follow the moves in order, and go on with the rest. As the server starts, every channel
//! whose slug is not in line with its name is brought in line, in a batch journaled before it goes on, and a round
//! takes the batches left unfinished, then that one, without the start waiting for it (`settle`).
//!
//! Nothing on disk moves: its folder is named by an identifier that never changes (`layout::channel_folder`). A session
//! started after a move has the channel's copy and data folder under the new names; a session under way, one its
//! keeper held through a restart included, keeps them under the former names until it ends.
//!
//! The migration's rehearsal says what the next start would move in a copy of the real data (`planned`, see
//! `migration_rehearsal`), without changing anything.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
};

use polybius_protocol::{
    Channel, ChannelKind, Event, Id,
    words::{Notice, words},
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    db::{Db, RowIds},
    error::{ApiError, ApiResult},
};

// ---------------------------------------------------------------------------------------------------------------------
// The texts.

/// Whether a character may stand in a slug, as a `#slug` in a text names one: as the app's `doc_links::is_slug`, but
/// without `.`, since a `#slug` in prose often ends a sentence.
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

/// Decodes what a query percent-encodes (`+` a space, as a form writes it), as the app does (`doc_links::decode`).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if bytes.get(i + 1..i + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) => {
                let hex = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(bytes[i + 1]) << 4 | hex(bytes[i + 2]));
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where `text` ends if it starts with the slug `slug` in any case (as the app reads a link's, `doc_links`: in lower
/// case), as many characters as it has.
fn slug_at(text: &str, slug: &str) -> Option<usize> {
    let end = text.char_indices().nth(slug.chars().count()).map_or(text.len(), |(at, _)| at);
    (text[..end].to_lowercase() == slug.to_lowercase()).then_some(end)
}

/// What of `needle`, to be found in any case, a search that lowers ASCII letters alone finds surely (see
/// `Rewrite::needles`): its longest run of ASCII characters but `i`, `k` and a percent-encoded byte, in lower case.
fn findable(needle: &str) -> String {
    let (mut runs, mut run, mut chars) = (Vec::new(), String::new(), needle.chars());
    while let Some(c) = chars.next() {
        if c.is_ascii() && !matches!(c.to_ascii_lowercase(), 'i' | 'k' | '%') {
            run.push(c.to_ascii_lowercase());
            continue;
        }
        runs.push(std::mem::take(&mut run));
        if c == '%' {
            chars.nth(1);
        }
    }
    runs.push(run);
    runs.into_iter().rev().max_by_key(String::len).unwrap_or_default()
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
    /// The moves' workspace's slug (`w=<workspace>` in addresses), in lower case.
    workspace: String,
    /// The slugs it gave up, in lower case, whose addresses have not all followed its new one yet (see
    /// `workspace_moves`): an address naming it so is its too.
    formerly: Vec<String>,
    /// The server's origin (`https://host`), with which its addresses written out in full start.
    origin: String,
}

/// A rewrite found at a place in a text: how long what it replaces is, what replaces it, and the pair it is of.
type Found = Option<(usize, String, usize)>;

impl Rewrite {
    /// The moves `pairs`, of the workspace whose slug is `workspace`, on the server at `origin`.
    pub fn new(pairs: Vec<Pair>, workspace: &str, origin: &str) -> Self {
        let addressed = pairs.iter().map(|p| (encoded(&p.from), encoded(&p.to))).collect();
        let origin = origin.trim_end_matches('/').to_owned();
        Rewrite { pairs, encoded: addressed, workspace: workspace.to_lowercase(), formerly: Vec::new(), origin }
    }

    /// The same, the moves' workspace having gone by the slugs `formerly` too (see `formerly`).
    pub fn formerly(self, formerly: Vec<String>) -> Self {
        Rewrite { formerly: formerly.iter().map(|w| w.to_lowercase()).collect(), ..self }
    }

    /// The pairs whose repository's name changes: those whose paths follow.
    fn paths_move(&self) -> impl Iterator<Item = (usize, &Pair)> {
        self.pairs.iter().enumerate().filter(|(_, p)| !p.from_repository.is_empty() && p.from_repository != p.to_repository)
    }

    /// The strings a text has if it may follow the moves as `reach` says, to find such texts before reading them whole:
    /// as the database's `lower` and `git grep -i` find them, which lower ASCII letters alone, so in lower case and
    /// searched for in the text's. A path matches as it is written: whole. A link, an address or a name matches its slug
    /// in any case (see `link`), which such a search cannot follow beyond ASCII: its longest run that holds no other
    /// character, nor `i` or `k` (which `İ` and the Kelvin sign become), nor a byte an address percent-encodes (which
    /// encodes another case otherwise). A letter or a digit is taken as written, as the app writes it (`encoded`).
    fn needles(&self, reach: Reach) -> Vec<String> {
        let mut needles = Vec::new();
        for (pair, (from, _)) in self.pairs.iter().zip(&self.encoded) {
            if reach.links {
                needles.extend([findable(&format!("c={from}")), findable(&format!("c={}", pair.from))]);
                if reach.here {
                    needles.push(findable(&format!("[[#{}/", pair.from)));
                }
            }
            if reach.names {
                needles.push(findable(&format!("#{}", pair.from)));
            }
        }
        if reach.paths {
            needles.extend(self.paths_move().map(|(_, p)| format!("{ROOT}{}", p.from_repository).to_ascii_lowercase()));
        }
        needles.sort();
        needles.dedup();
        needles
    }

    /// `text` with what `reach` covers following the moves, and the pairs that changed it; none if nothing did.
    fn apply(&self, text: &str, reach: Reach) -> Option<(String, BTreeSet<usize>)> {
        self.apply_where(text, reach, |_| true)
    }

    /// `apply`, only where `allowed` says, by the place (in bytes) where what follows starts.
    fn apply_where(&self, text: &str, reach: Reach, allowed: impl Fn(usize) -> bool) -> Option<(String, BTreeSet<usize>)> {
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
                b'?' if reach.links && !in_code => self.address(&text[..at], &text[at..], reach.here),
                b'#' if reach.names => self.name(&text[..at], &text[at..]),
                b'/' if reach.paths => self.path(&text[..at], &text[at..]),
                _ => None,
            }
            .filter(|_| allowed(at));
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

    /// A link to a channel's document, `[[#slug/…`, at the start of `rest`: its slug in any case, as the app reads it.
    fn link(&self, rest: &str) -> Found {
        let after = rest.strip_prefix("[[#")?;
        self.pairs.iter().enumerate().find_map(|(k, p)| {
            let end = slug_at(after, &p.from).filter(|end| after[*end..].starts_with('/'))?;
            Some((end + 4, format!("[[#{}/", p.to), k))
        })
    }

    /// A document's address written out, its query starting at the start of `rest` (`?…&c=slug…`, `before` it what
    /// comes before), one of Polybius's own (see `own_query`), its channel the last `c` field, in any case. Its channel
    /// follows when the address names the moves' workspace (its last `w` field: its slug now, or one it gave up whose
    /// addresses have not all followed yet, see `formerly`), or names none and the text is in it (`here`). Found up to
    /// the channel's slug, the fields before it kept and those after it left as they are.
    fn address(&self, before: &str, rest: &str, here: bool) -> Found {
        let (_, fields) = own_query(before, rest, &self.origin)?;
        let named = fields.iter().rfind(|f| f.name == "w");
        let workspace = named.map(|f| decode(f.value).to_lowercase()).filter(|w| !w.is_empty());
        if !workspace.map_or(here, |w| w == self.workspace || self.formerly.contains(&w)) {
            return None;
        }
        let channel = fields.iter().rfind(|f| f.name == "c")?;
        let slug = decode(channel.value).to_lowercase();
        let k = self.pairs.iter().position(|p| p.from.to_lowercase() == slug)?;
        Some((channel.start + channel.value.len(), format!("{}{}", &rest[..channel.start], self.encoded[k].1), k))
    }

    /// A channel named as the agents address it, `#slug`, at the start of `rest` (`before` it, what comes before): its
    /// slug in any case, as a link's (see `link`), a whole name, not the start of a longer one, nor a heading of a page's
    /// address, nor a link's (`[[#slug/…`).
    fn name(&self, before: &str, rest: &str) -> Found {
        let previous = before.chars().next_back();
        if previous.is_some_and(|c| c.is_alphanumeric() || "&/#".contains(c)) || before.ends_with("[[") {
            return None;
        }
        let after = &rest[1..];
        self.pairs.iter().enumerate().find_map(|(k, p)| {
            let end = slug_at(after, &p.from).filter(|end| !after[*end..].chars().next().is_some_and(slug_char))?;
            Some((end + 1, format!("#{}", p.to), k))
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

/// A field of an address's query (see `own_query`): its name, where its value starts (in bytes, from the query's
/// `?`), and its value as a slug writes it (what follows, a sentence's full stop say, is not of it).
struct Field<'a> {
    name: &'a str,
    start: usize,
    value: &'a str,
}

/// The query of one of Polybius's own addresses written out, at the start of `rest` (`?…`, `before` it what comes
/// before), read as the app reads one (`doc_links::parse_address`): relative (`/?…`, `?…`) or at the server's own
/// origin (`origin`; none if empty), its fields parted by `&` (or `&amp;`, as HTML writes it), their values
/// percent-encoded. Where it ends (in bytes, from its `?`), and its fields; none for another site's address, or another
/// page's, or one in the middle of a word or of another address.
fn own_query<'a>(before: &str, rest: &'a str, origin: &str) -> Option<(usize, Vec<Field<'a>>)> {
    // (Where an address starts: not in the middle of a word, nor of another address.)
    let starts =
        |before: &str| before.chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || "-._~:/@!$&+,;=%".contains(c)));
    let after = |prefix: &str| before.strip_suffix(prefix).is_some_and(starts);
    let own = !origin.is_empty() && (after(&format!("{origin}/")) || after(origin));
    if !(own || after("/") || starts(before)) {
        return None;
    }
    let end = rest[1..].find(|c: char| c.is_whitespace() || "#)]>\"'`<|".contains(c)).map_or(rest.len(), |e| e + 1);
    let value_of = |value: &'a str| {
        let end = value.find(|c: char| !(c.is_alphanumeric() || "-_.~%+".contains(c))).unwrap_or(value.len());
        &value[..value[..end].trim_end_matches('.').len()]
    };
    let (mut fields, mut at) = (Vec::new(), 1);
    for field in rest[1..end].split('&') {
        let (skip, named) = field.strip_prefix("amp;").map_or((0, field), |named| (4, named));
        if let Some((name, value)) = named.split_once('=') {
            fields.push(Field { name, start: at + skip + name.len() + 1, value: value_of(value) });
        }
        at += field.len() + 1;
    }
    Some((end, fields))
}

/// A workspace's move as texts follow it (see `workspace_moves`): its addresses written out, in Polybius's own links
/// (see `own_query`), whatever their query's other fields and wherever their `w` field is (`?w=old&c=…`,
/// `?c=…&w=old`, `&amp;w=old`, a trailing `?w=old`), name its new slug, outside code (a Markdown text's: fenced blocks,
/// indented blocks and code spans, which show them as written, see `code_ranges`).
pub struct Readdress {
    /// Its slug before, in lower case.
    from: String,
    /// Its slug now, as addresses write it.
    to: String,
    /// The server's origin (`https://host`), with which its addresses written out in full start.
    origin: String,
}

impl Readdress {
    /// The workspace that went by `from` going by `to`, on the server at `origin`.
    pub fn new(from: &str, to: &str, origin: &str) -> Self {
        Readdress { from: from.to_lowercase(), to: encoded(to), origin: origin.trim_end_matches('/').to_owned() }
    }

    /// The strings a text that may follow it has, to find such texts before reading them whole, as `Rewrite::needles`
    /// finds them.
    pub fn needles(&self) -> Vec<String> {
        let mut needles = vec![findable(&format!("w={}", encoded(&self.from))), findable(&format!("w={}", self.from))];
        needles.sort();
        needles.dedup();
        needles
    }

    /// `text` (Markdown) with every address naming the workspace by its slug before naming it by its slug now; none if
    /// it has none.
    pub fn apply(&self, text: &str) -> Option<String> {
        let code = code_ranges(text);
        let (mut out, mut copied, mut at, mut next_code) = (String::new(), 0, 0, 0);
        while let Some(found) = text[at..].find('?') {
            at += found;
            while code.get(next_code).is_some_and(|r| r.end <= at) {
                next_code += 1;
            }
            if code.get(next_code).is_some_and(|r| r.start <= at) {
                at += 1;
                continue;
            }
            let Some((end, fields)) = own_query(&text[..at], &text[at..], &self.origin) else {
                at += 1;
                continue;
            };
            for field in fields.iter().filter(|f| f.name == "w" && decode(f.value).to_lowercase() == self.from) {
                out.push_str(&text[copied..at + field.start]);
                out.push_str(&self.to);
                copied = at + field.start + field.value.len();
            }
            at += end;
        }
        if copied == 0 {
            return None;
        }
        out.push_str(&text[copied..]);
        Some(out)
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
             LEFT JOIN repositories r ON r.channel_id = c.id WHERE c.kind = 'channel' ORDER BY c.created_at, c.id",
            (),
        )
        .await?;
    while let Some(row) = found.next().await? {
        let archived: i64 = row.get(3)?;
        rows.push(Row {
            id: row.id(0)?,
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
    batch: Id,
    channel: Id,
    pair: Pair,
    name: String,
    why: Why,
    by: String,
    steps: Vec<String>,
    messages: i64,
    memories: i64,
    repositories: i64,
    /// When the batch was written: what was written after it does not follow it (see `journal`).
    created_at: i64,
}

impl Journaled {
    fn done(&self, step: &str) -> bool {
        self.steps.iter().any(|s| s == step)
    }

    /// How many times the step `unit` failed, and when it last did (see `failed`), if it did.
    fn failures(&self, unit: &str) -> Option<(usize, i64)> {
        self.steps.iter().find_map(|s| {
            let (count, at, failed) = failure(s)?;
            (failed == unit).then_some((count, at))
        })
    }

    /// The steps that failed and are not done.
    fn failing(&self) -> BTreeSet<String> {
        let failed = self.steps.iter().filter_map(|s| Some(failure(s)?.2.to_owned()));
        failed.filter(|unit| !self.done(unit)).collect()
    }

    /// When the step `unit`, which failed, is to be tried again (outside a start): `BACKOFF` after its last failure,
    /// doubled for each failure before it, `PATIENCE` at most. None if it never failed.
    fn due(&self, unit: &str) -> Option<i64> {
        let (count, last) = self.failures(unit)?;
        let doublings = count.clamp(1, 32) as u32 - 1;
        Some(last + BACKOFF.saturating_mul(1 << doublings).min(PATIENCE))
    }

    /// Whether Polybius said the step `unit` could not follow yet (see `failed`).
    fn announced(&self, unit: &str) -> bool {
        self.done(&format!("announced {unit}"))
    }

    /// What its channel's log says of it (`late`: what has not followed yet, which Polybius keeps trying).
    fn said(&self, late: Option<Late>) -> String {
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
        match late {
            None => said,
            Some(Late::Texts) => format!(
                "{said} Some texts have not followed yet and still name it #{}: Polybius keeps trying (see the error log).",
                self.pair.from
            ),
            Some(Late::Notices) => format!(
                "{said} Polybius has not yet told every channel whose notes followed: it keeps trying (see the error log)."
            ),
        }
    }

    /// What its channel's log says once what was late (`late`, see `said`) followed too.
    fn caught_up(&self, late: Late) -> String {
        let (from, to) = (&self.pair.from, &self.pair.to);
        match late {
            Late::Texts => format!("The texts that still named #{from} by its former short name follow #{to} now."),
            Late::Notices => format!("Every channel whose notes followed the move of #{from} to #{to} is told now."),
        }
    }
}

/// What has not followed a batch yet, once nothing is left but what Polybius said cannot follow yet (see `take`):
/// texts, or only the notices that tell channels what their notes did (`told`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Late {
    Texts,
    Notices,
}

impl Late {
    /// The step that marks its channel's log written while it was late (see `log_once`).
    fn step(self) -> &'static str {
        match self {
            Late::Texts => "logged early",
            Late::Notices => "logged early notices",
        }
    }
}

/// A step's failures as the journal keeps them, one line for each step that failed (`failed <count> <at> <unit>`: how
/// many times, when last, which step; see `failed`).
fn failure(step: &str) -> Option<(usize, i64, &str)> {
    let mut fields = step.strip_prefix("failed ")?.splitn(3, ' ');
    let (count, at, unit) = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?, fields.next()?);
    Some((count, at, unit))
}

/// Every move in the journal, batch by batch, oldest first.
async fn journaled(conn: &turso::Connection) -> ApiResult<Vec<Journaled>> {
    let mut rows = conn
        .query(
            "SELECT batch, channel_id, from_slug, to_slug, from_repository, to_repository, display_name, why, by_name, steps,
                    messages, memories, repositories, created_at
             FROM slug_moves ORDER BY created_at, batch, channel_id",
            (),
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let steps: String = row.get(9)?;
        found.push(Journaled {
            batch: row.id(0)?,
            channel: row.id(1)?,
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

/// What the notes of a batch stop at (see `journal`): each channel's repository's main branch's tip (`notes <channel>`:
/// empty if it has no commit yet, `UNKNOWN` if it could not be read), read before the batch is written, outside the
/// workspace's writes, so that no one posting waits for git meanwhile. A commit that lands between the two counts as
/// made after the batch, and its lines stay as they are: nothing written after a move is ever taken for older than it.
pub struct Tips(Vec<(String, String)>);

/// The mark of a repository whose tip could not be read as the batch was written: its notes' lines are as old as
/// their commits say (see `Since`).
const UNKNOWN: &str = "unknown";

/// Reads the tips a batch written next stops at (see `Tips`). A repository's that cannot be read is marked unknown,
/// so that no other channel's move waits on it.
async fn tips(state: &AppState) -> ApiResult<Tips> {
    use futures_util::StreamExt;
    let tip = |channel: Channel| async move {
        let repo = state.git.path_of(channel.id);
        if !repo.is_dir() {
            return None;
        }
        let tip = match main_tip(state, &repo).await {
            Ok(tip) => tip.map(|(_, tip)| tip).unwrap_or_default(),
            Err(e) => {
                tracing::warn!("The tip of {}'s repository could not be read as its slug moves: {e:?}", channel.name);
                UNKNOWN.to_owned()
            }
        };
        Some((format!("notes {}", channel.id), tip))
    };
    let channels = every_channel(state).await?;
    let read: Vec<(String, String)> =
        futures_util::stream::iter(channels).map(tip).buffer_unordered(4).filter_map(std::future::ready).collect().await;
    Ok(Tips(read))
}

/// The tips a move of the channel `channel` to go by the name `name` (`why`) stops at, read now, before the workspace's
/// writes are taken for it (see `Tips`, `follow`), if it would move as things are.
pub async fn tips_for(state: &AppState, channel: &Channel, name: &str, why: Why) -> ApiResult<Option<Tips>> {
    if channel.kind != ChannelKind::Channel {
        return Ok(None);
    }
    let moves = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::One { channel: channel.id, name, why }).await?
    };
    Ok(if moves.is_empty() { None } else { Some(tips(state).await?) })
}

/// The mark of the step `unit` of the batch `batch` (see `journal`), if it has one.
async fn mark_of(state: &AppState, batch: Id, unit: &str) -> ApiResult<Option<String>> {
    let conn = state.db.conn().await;
    let mut rows = conn.query("SELECT mark FROM slug_marks WHERE batch = ?1 AND unit = ?2", (batch, unit)).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// Writes the moves `moves` in the journal as one batch (`why` they move, `by` whom, as the log names them), in the
/// same transaction as their new slugs, the names they follow and their repositories' names, with the workspace's
/// writes held. With it, what each step stops at, so that only what was written before the batch follows it, never
/// what was written for the channels that go by the slugs since (a new channel that takes a slug given up included):
/// the newest message (`slug_links_done`) and memory, the instructions' text (`slug_marks`, none if there are none, or
/// they cannot be read, and then nothing in them follows), and each repository's main branch's tip, read before
/// (`tips`). Answers the batch.
async fn journal(state: &AppState, moves: &[Move], why: Why, by: &str, tips: Tips) -> ApiResult<Id> {
    let mut marks = tips.0;
    match crate::instructions::current(&state.layout) {
        Ok(Some(text)) => marks.push(("instructions".to_owned(), text)),
        Ok(None) => {}
        Err(e) => tracing::warn!("Could not read the workspace's instructions for agents: {e}"),
    }
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        let newest = async |sql: &str| -> turso::Result<i64> {
            let mut rows = conn.query(sql, ()).await?;
            Ok(match rows.next().await? {
                Some(row) => row.get(0)?,
                None => 0,
            })
        };
        let batch = crate::ids::new();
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
        // (Each batch's moment its own, after the one before's: batches are taken in the order they were written.)
        let at = crate::db::now().max(newest("SELECT COALESCE(MAX(created_at), 0) + 1 FROM slug_moves").await?);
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
        let messages = newest("SELECT COALESCE(MAX(created_at), 0) FROM messages").await?;
        conn.execute(
            "INSERT INTO slug_links_done (origin, batch, upto, cursor) VALUES (?1, ?2, ?3, ?4)",
            (state.workspace.id, batch, messages, crate::chat::BEFORE_EVERY),
        )
        .await?;
        let memories = newest("SELECT COALESCE(MAX(created_at), 0) FROM memories").await?;
        conn.execute("INSERT INTO slug_marks (batch, unit, upto) VALUES (?1, 'memories', ?2)", (batch, memories)).await?;
        for (unit, mark) in &marks {
            let sql = "INSERT INTO slug_marks (batch, unit, mark) VALUES (?1, ?2, ?3)";
            conn.execute(sql, (batch, unit.as_str(), mark.as_str())).await?;
        }
        Ok::<_, turso::Error>(batch)
    }
    .await;
    finish(&conn, done).await
}

/// Marks the step `step` done for the batch `batch` (only for the channel `channel`, if given), on `conn`.
async fn mark_on(conn: &turso::Connection, batch: Id, channel: Option<Id>, step: &str) -> turso::Result<()> {
    conn.execute(
        "UPDATE slug_moves SET steps = steps || ?3 WHERE batch = ?1 AND (?2 = '' OR channel_id = ?2)",
        (batch, crate::db::key_of(channel), format!("{step}\n")),
    )
    .await?;
    Ok(())
}

async fn mark(state: &AppState, batch: Id, channel: Option<Id>, step: &str) -> ApiResult<()> {
    Ok(mark_on(&*state.db.conn().await, batch, channel, step).await?)
}

/// Marks the step `step` for the batch `batch` in place of those of its steps `replaced` says it replaces, so that a
/// step kept again and again (a failure, a commit made anew) holds one line, whatever the times.
async fn replace(state: &AppState, batch: Id, replaced: impl Fn(&str) -> bool, step: &str) -> ApiResult<()> {
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        let mut rows = conn.query("SELECT channel_id, steps FROM slug_moves WHERE batch = ?1", [batch]).await?;
        let mut found: Vec<(Id, String)> = Vec::new();
        while let Some(row) = rows.next().await? {
            found.push((row.id(0)?, row.get(1)?));
        }
        drop(rows);
        for (channel, steps) in found {
            let mut kept: String = steps.lines().filter(|s| !replaced(s)).map(|s| format!("{s}\n")).collect();
            kept.push_str(&format!("{step}\n"));
            let sql = "UPDATE slug_moves SET steps = ?1 WHERE batch = ?2 AND channel_id = ?3";
            conn.execute(sql, (kept.as_str(), batch, channel)).await?;
        }
        Ok(())
    }
    .await;
    finish(&conn, done).await
}

/// Adds what a step moved to each move of the batch `batch` (`counts`, by the order of its moves, `moves`), in the
/// column `column`, on `conn`.
async fn add_on(conn: &turso::Connection, moves: &[Journaled], column: &str, counts: &[i64]) -> turso::Result<()> {
    for (m, n) in moves.iter().zip(counts).filter(|(_, n)| **n > 0) {
        let sql = format!("UPDATE slug_moves SET {column} = {column} + ?1 WHERE batch = ?2 AND channel_id = ?3");
        conn.execute(&sql, (*n, m.batch, m.channel)).await?;
    }
    Ok(())
}

/// Adds what a step moved (see `add_on`) and marks the step done, at once.
async fn tally(state: &AppState, moves: &[Journaled], column: &str, counts: &[i64], step: &str) -> ApiResult<()> {
    let conn = state.db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        add_on(&conn, moves, column, counts).await?;
        mark_on(&conn, moves[0].batch, None, step).await
    }
    .await;
    finish(&conn, done).await
}

/// Ends the transaction under way on `conn`: committed if what it did (`done`) went well, else rolled back.
pub(crate) async fn finish<T>(conn: &turso::Connection, done: turso::Result<T>) -> ApiResult<T> {
    match done {
        Ok(value) => {
            conn.execute("COMMIT", ()).await?;
            Ok(value)
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// A text's SHA-256, in hexadecimal.
fn fingerprint(text: &str) -> String {
    crate::ids::sha256_hex(text)
}

/// Where each line of `text` starts (lines as `split_inclusive('\n')` cuts them), and the line a place in it is in.
fn line_starts(text: &str) -> Vec<usize> {
    let mut at = 0;
    text.split_inclusive('\n')
        .map(|line| {
            at += line.len();
            at - line.len()
        })
        .collect()
}

fn line_at(starts: &[usize], at: usize) -> usize {
    starts.partition_point(|start| *start <= at).saturating_sub(1)
}

// ---------------------------------------------------------------------------------------------------------------------
// The steps.

/// How long a step that failed waits before it is tried again (but at a start, which tries every step once): doubled
/// after each failure, up to `PATIENCE`, so that a failure that passes is soon over and one that lasts is tried about
/// once an hour, until it passes.
const BACKOFF: i64 = 60_000;
const PATIENCE: i64 = 3_600_000;

/// After so many failures, a step that still fails is said by Polybius in the channels it concerns (see `failed`). It
/// is tried still.
const TRIES: usize = 4;

/// How many times the notes of a repository whose branch moved meanwhile are tried again at once (see `notes`).
const ATTEMPTS: usize = 3;

/// How many messages or memories, in their order (a message's position, a memory's id), a part of their step reads,
/// each part in a transaction of its own: what waits for the database meanwhile (posting) waits for a part at most.
/// (Two in tests, which so go through several.)
pub(crate) const PART: i64 = if cfg!(test) { 2 } else { 2000 };

/// Where the part of the rows of `table` (`messages` or `memories`) after `cursor` ends (see `PART`): at its `PART`th
/// row, or at `upto` before it. Both are walked by their moments, no two the same (their places in the order they were
/// written in: see `chat::insert_message`, `memory::insert`).
pub(crate) async fn part_end(conn: &turso::Connection, table: &str, cursor: i64, upto: i64) -> turso::Result<i64> {
    let sql = format!(
        "SELECT created_at FROM {table} WHERE created_at > ?1 AND created_at <= ?2 ORDER BY created_at LIMIT 1 OFFSET {}",
        PART - 1
    );
    let mut rows = conn.query(&sql, (cursor, upto)).await?;
    Ok(match rows.next().await? {
        Some(row) => row.get(0)?,
        None => upto,
    })
}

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

/// What a round found so far (see `work`): the steps the batches taken left undone (`blocked`, by `Unit::key`), which
/// the batches after them leave alone (`true` for one Polybius said cannot follow yet, see `failed`), and whether a
/// failure could not be kept in the journal (`unkept`), so that the round is tried again anyway (see `rearm`).
#[derive(Default)]
struct Round {
    blocked: HashMap<String, bool>,
    unkept: bool,
}

/// Takes every batch in the journal through the steps it has left, oldest first: at a start (`start`) every one, else
/// those not waiting after a failure (see `Journaled::due`). A step that fails stays in the journal, tried again later
/// (see `failed`, `rearm`); what it covers (a workspace's messages, the memories, the instructions, a repository's
/// notes) is left alone by the batches after it meanwhile, so texts follow the moves in their order, while they go on
/// with the rest. Answers whether the round went through: one that cannot read what it needs stops there, so that no
/// batch ever runs ahead of one before it, and one that could not keep a failure did not go through either.
async fn work(state: &AppState, start: bool) -> bool {
    let all = match journaled(&*state.db.conn().await).await {
        Ok(all) => all,
        Err(e) => {
            tracing::error!("Could not read the slugs' moves under way: {e:?}");
            return false;
        }
    };
    let mut batches: Vec<Vec<Journaled>> = Vec::new();
    for m in all {
        match batches.last_mut() {
            Some(batch) if batch[0].batch == m.batch => batch.push(m),
            _ => batches.push(vec![m]),
        }
    }
    let mut round = Round::default();
    for moves in batches {
        if !take(state, &moves, &mut round, start).await {
            return false;
        }
    }
    !round.unkept
}

/// Takes the batch `moves` through the steps it has left (see `work`), each at most once: those of the workspaces and
/// channels there are now (one gone has nothing left to follow). Once nothing is left but what cannot follow yet (see
/// `failed`), each channel's log says so; once everything followed, the batch goes. Answers whether the round goes on.
async fn take(state: &AppState, moves: &[Journaled], round: &mut Round, start: bool) -> bool {
    let batch = moves[0].batch;
    let first = &moves[0];
    let formerly = crate::workspace_moves::formerly(&state.install().accounts, state.workspace.id).await;
    let pairs = moves.iter().map(|m| m.pair.clone()).collect();
    // (The installation's public address as it is now: its port may have changed since the workspace opened.)
    let origin = match crate::address::origin_in(&state.accounts).await {
        Ok(origin) => origin,
        Err(e) => {
            tracing::error!("Could not read the installation's address, for the links that follow the new slugs: {e:?}");
            return false;
        }
    };
    let rewrite = Rewrite::new(pairs, &state.workspace.slug(), &origin).formerly(formerly);
    let channels = match every_channel(state).await {
        Ok(channels) => channels,
        Err(e) => {
            tracing::error!("Could not list the channels whose notes follow the new slugs: {e:?}");
            return false;
        }
    };
    let mut units: Vec<Unit> = workspaces(state).into_iter().map(|other| Unit::Links(Box::new(other))).collect();
    units.extend([Unit::Memories, Unit::Instructions]);
    for channel in channels {
        units.extend([Unit::Notes(channel.clone()), Unit::Told(channel)]);
    }
    let now = crate::db::now();
    // (For each step left undone, whether Polybius said it cannot follow yet, or it waits for one that cannot, and
    // whether it is what a channel is told.)
    let mut left: Vec<(bool, bool)> = Vec::new();
    for unit in &units {
        let key = unit.key();
        if first.done(&key) {
            continue;
        }
        let tells = matches!(unit, Unit::Told(_));
        // (What a channel is told waits for its notes.)
        let waits = match unit {
            Unit::Told(channel) => round.blocked.get(&Unit::Notes(channel.clone()).key()).copied(),
            _ => None,
        };
        if let Some(said) = waits.or_else(|| round.blocked.get(&key).copied()) {
            left.push((said, tells));
            continue;
        }
        if !start && first.due(&key).is_some_and(|due| now < due) {
            let said = first.announced(&key);
            round.blocked.insert(key, said);
            left.push((said, tells));
            continue;
        }
        let outcome = match unit {
            Unit::Links(other) => links(state, moves, &rewrite, other).await,
            Unit::Memories => memories(state, moves, &rewrite).await,
            Unit::Instructions => instructions(state, moves, &rewrite).await,
            Unit::Notes(channel) => notes(state, moves, &rewrite, channel).await,
            Unit::Told(channel) => told(state, batch, channel).await,
        };
        if let Err(e) = outcome {
            let said = failed(state, moves, unit, &e).await.unwrap_or_else(|| {
                round.unkept = true;
                first.announced(&key)
            });
            round.blocked.insert(key, said);
            left.push((said, tells));
        }
    }
    if !left.iter().all(|(said, _)| *said) {
        return true;
    }
    let fresh = match batch_of(state, batch).await {
        Ok(fresh) => fresh,
        Err(e) => {
            tracing::error!("Could not read the slugs' moves under way: {e:?}");
            return false;
        }
    };
    let late = (!left.is_empty()).then(|| if left.iter().all(|(_, tells)| *tells) { Late::Notices } else { Late::Texts });
    for m in &fresh {
        if m.done("logged") {
            continue;
        }
        let outcome = match ([Late::Texts, Late::Notices].into_iter().find(|l| m.done(l.step())), late) {
            (None, Some(late)) => log_once(state, m, late.step(), m.said(Some(late))).await,
            (None, None) => log_once(state, m, "logged", m.said(None)).await,
            (Some(_), Some(_)) => continue,
            (Some(early), None) => log_once(state, m, "logged", m.caught_up(early)).await,
        };
        if let Err(e) = outcome {
            tracing::error!("Could not write in #{}'s log that its slug moved: {e:?}", m.pair.to);
            return false;
        }
    }
    if late.is_none() && let Err(e) = done(state, batch).await {
        tracing::error!("Could not clear the slugs' moves done: {e:?}");
    }
    true
}

/// The moves of the batch `batch`, as the journal holds them now.
async fn batch_of(state: &AppState, batch: Id) -> ApiResult<Vec<Journaled>> {
    Ok(journaled(&*state.db.conn().await).await?.into_iter().filter(|m| m.batch == batch).collect())
}

/// The step `unit` of the batch `moves` failed (`e`): marked, with when, to be tried again once it is due (see
/// `Journaled::due`, `rearm`) or at the next start, and said in the workspace's error log, as Polybius. Failed `TRIES`
/// times, it is said by Polybius too, once: in the channel whose notes it is, else in the channels that moved (none
/// archived), by a notice; it is tried still, its failures said in the server's log from then on, and the batches after
/// it leave what it covers alone as long as it fails, so that texts follow every move in order, however late. The
/// journal keeps one line for its failures, how many and when the last was (`failure`). Answers whether Polybius said
/// it; none if the failure could not be kept (the round is then tried again after `BACKOFF`, see `rearm`).
async fn failed(state: &AppState, moves: &[Journaled], unit: &Unit, e: &ApiError) -> Option<bool> {
    let (key, what) = (unit.key(), unit.what());
    let (first, batch) = (&moves[0], moves[0].batch);
    let tries = first.failures(&key).map_or(0, |(count, _)| count) + 1;
    let step = format!("failed {tries} {} {key}", crate::db::now());
    if let Err(e) = replace(state, batch, |s| failure(s).is_some_and(|(_, _, unit)| unit == key), &step).await {
        tracing::error!("Could not keep that a step of the slugs' moves failed: {e:?}");
        return None;
    }
    if first.announced(&key) {
        tracing::warn!("Could not bring {what} in line with the channels' new short names ({e}), tried {tries} times so far");
        return Some(true);
    }
    let former: Vec<String> = moves.iter().map(|m| format!("#{}", m.pair.from)).collect();
    let said = tries >= TRIES;
    let text = if said {
        format!(
            "Could not bring {what} in line with the channels' new short names ({e}), tried {tries} times: it may still name \
             {} by their former short names. Polybius keeps trying, at each start and at least once an hour.",
            former.join(", ")
        )
    } else {
        format!(
            "Could not bring {what} in line with the channels' new short names ({e}): tried again later, and at the next \
             start."
        )
    };
    tracing::error!("{text}");
    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, "Polybius", text);
    let entry = match unit {
        Unit::Notes(channel) | Unit::Told(channel) => entry.in_place(channel, None),
        _ => entry,
    };
    crate::logbook::write_workspace(state, entry).await;
    if !said {
        return Some(false);
    }
    if let Err(e) = mark(state, batch, None, &format!("announced {key}")).await {
        tracing::error!("Could not keep that Polybius said a step of the slugs' moves could not follow yet: {e:?}");
        return Some(false);
    }
    let (told, notice): (Vec<Id>, Notice) = match unit {
        Unit::Notes(channel) => (
            vec![channel.id],
            words(
                "Polybius could not bring this channel's notes in line with renamed channels yet: they may still name \
                 {channels} by their former short names. It keeps trying (the error log says why).",
            )
            .with("channels", former.join(", "))
            .into(),
        ),
        Unit::Told(_) => (Vec::new(), Notice::default()),
        _ => (
            moves.iter().map(|m| m.channel).collect(),
            words(
                "Polybius could not bring everything that named this channel by its former short name in line with its new \
                 one yet: some texts may still name it so. It keeps trying (the error log says which).",
            )
            .into(),
        ),
    };
    for id in told {
        if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, id).await
            && channel.archived_at.is_none()
            && let Err(e) = crate::chat::post_own_notice(state, &channel, channel.created_by, &notice).await
        {
            tracing::warn!("Could not say in #{} that its slug's texts could not all follow yet: {e}", channel.name);
        }
    }
    Some(true)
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

/// SQL that holds when one of the needles, from the parameter `?{from}` on (`count` of them), is in the lower case of
/// one of `columns`.
fn having(columns: &[&str], from: usize, count: usize) -> String {
    let each = |k: usize| columns.iter().map(move |column| format!("instr(lower({column}), ?{}) > 0", from + k));
    (0..count).flat_map(each).collect::<Vec<_>>().join(" OR ")
}

/// The links in the messages and message boxes of the workspace `other` follow the moves (see `links_in`), and what
/// followed is counted.
async fn links(state: &AppState, moves: &[Journaled], rewrite: &Rewrite, other: &AppState) -> ApiResult<()> {
    let here = other.workspace.id == state.workspace.id;
    let (origin, batch, before) = (state.workspace.id, moves[0].batch, moves[0].created_at);
    let counts = links_in(other, origin, batch, rewrite, here, before).await?;
    tally(state, moves, "messages", &counts, &Unit::Links(Box::new(other.clone())).key()).await
}

/// In the workspace `other` (`here`: the moves' own), the messages and message boxes linking to the moved channels'
/// documents follow (each message's people told of it), those written before the batch of the workspace `origin`
/// (`before`: when it was written; edited by their authors or saved since, they are left as they are) unless they did
/// already: the messages up to the newest there was then (in the moves' own workspace, as the batch says it, see
/// `journal`; in another, the newest as they begin), by parts of `PART`, each in a transaction of its own that says how
/// far they went and how many changed (`slug_links_done`), then the message boxes, which are few, in the one that says
/// they are done (those the server keeps follow then too, their writers' pages told, see `drafts::rewritten`). A
/// message's edit is Polybius's, in its history (`message_edits`), which leaves it as old as its
/// author's text for the batches after this one. Answers how many changed, by pair, then or before.
async fn links_in(other: &AppState, origin: Id, batch: Id, rewrite: &Rewrite, here: bool, before: i64) -> ApiResult<Vec<i64>> {
    let reach = message(here);
    let needles: Vec<turso::Value> = rewrite.needles(reach).into_iter().map(turso::Value::from).collect();
    loop {
        let (mut told, mut drafted) = (Vec::new(), Vec::new());
        let conn = other.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let sql = "SELECT upto, cursor, messages, done FROM slug_links_done WHERE origin = ?1 AND batch = ?2";
            let mut rows = conn.query(sql, (origin, batch)).await?;
            let found = match rows.next().await? {
                Some(row) => Some((row.get::<i64>(0)?, row.get::<i64>(1)?, row.get::<String>(2)?, row.get::<i64>(3)? != 0)),
                None => None,
            };
            drop(rows);
            let (upto, cursor, kept, finished) = match found {
                Some(found) => found,
                None => {
                    let mut rows = conn.query("SELECT COALESCE(MAX(created_at), 0) FROM messages", ()).await?;
                    let upto: i64 = match rows.next().await? {
                        Some(row) => row.get(0)?,
                        None => 0,
                    };
                    drop(rows);
                    let sql = "INSERT INTO slug_links_done (origin, batch, upto, cursor) VALUES (?1, ?2, ?3, ?4)";
                    conn.execute(sql, (origin, batch, upto, crate::chat::BEFORE_EVERY)).await?;
                    (upto, crate::chat::BEFORE_EVERY, String::new(), false)
                }
            };
            let mut counts = vec![0_i64; rewrite.pairs.len()];
            for (count, n) in counts.iter_mut().zip(kept.split(',')) {
                *count = n.parse().unwrap_or(0);
            }
            if finished {
                return Ok((counts, true));
            }
            let end = part_end(&conn, "messages", cursor, upto).await?;
            if cursor < end {
                // (Written before the batch: in its own workspace, the messages up to its newest; in another, when. Last
                // edited by their authors before it too: Polybius's edits are apart, see `message_edits::rewrite`.)
                let sql = format!(
                    "SELECT id, body FROM messages
                     WHERE created_at > ?1 AND created_at <= ?2 AND (?3 = 1 OR created_at <= ?4)
                     AND (edited_at IS NULL OR edited_at < ?4)
                     AND ({})",
                    having(&["body"], 5, needles.len())
                );
                let mut values: Vec<turso::Value> = vec![cursor.into(), end.into(), i64::from(here).into(), before.into()];
                values.extend(needles.iter().cloned());
                let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                let mut found: Vec<(Id, String)> = Vec::new();
                while let Some(row) = rows.next().await? {
                    found.push((row.id(0)?, row.get(1)?));
                }
                drop(rows);
                let at = crate::db::now();
                for (id, body) in found {
                    let Some((after, pairs)) = rewrite.apply(&body, reach) else { continue };
                    crate::message_edits::rewrite(&conn, id, &after, at).await?;
                    pairs.iter().for_each(|k| counts[*k] += 1);
                    told.push(id);
                }
            }
            let finished = end >= upto;
            if finished {
                let sql = format!(
                    "SELECT user_id, channel_id, thread_root, body FROM drafts WHERE updated_at < ?1 AND ({})",
                    having(&["body"], 2, needles.len())
                );
                let mut values: Vec<turso::Value> = vec![before.into()];
                values.extend(needles.iter().cloned());
                let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                let mut drafts: Vec<(Id, Id, Option<Id>, String)> = Vec::new();
                while let Some(row) = rows.next().await? {
                    drafts.push((row.id(0)?, row.id(1)?, row.id_if_any(2)?, row.get(3)?));
                }
                drop(rows);
                for (user, channel, thread, body) in drafts {
                    let Some((body, pairs)) = rewrite.apply(&body, reach) else { continue };
                    conn.execute(
                        "UPDATE drafts SET body = ?1 WHERE user_id = ?2 AND channel_id = ?3 AND thread_root = ?4",
                        (body.as_str(), user, channel, crate::db::key_of(thread)),
                    )
                    .await?;
                    pairs.iter().for_each(|k| counts[*k] += 1);
                    drafted.push((user, channel, thread));
                }
            }
            let kept = counts.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            conn.execute(
                "UPDATE slug_links_done SET cursor = ?3, messages = ?4, done = ?5 WHERE origin = ?1 AND batch = ?2",
                (origin, batch, end, kept.as_str(), i64::from(finished)),
            )
            .await?;
            Ok((counts, finished))
        }
        .await;
        let (counts, finished) = finish(&conn, done).await?;
        drop(conn);
        for id in told {
            let _ = crate::chat::retell(other, id).await;
        }
        // (The drafts the server keeps take the same rewrite, and their pages are told: else the server's copy, or a
        // page's, would put the link of before back.)
        crate::drafts::rewritten(other, &drafted, before, |body| rewrite.apply(body, reach).map(|(body, _)| body));
        if finished {
            return Ok(counts);
        }
    }
}

/// The agents' memories (those kept now) naming the moved channels, linking to their documents or naming their paths
/// follow: those written before the batch (up to the newest then, and not changed since but by Polybius), by parts of
/// `PART`, each in a transaction of its own that counts what followed and says how far they went (`slug_marks`), the
/// last marking the step done. Each one's text so written is Polybius's (`by_polybius`), its text before kept in its
/// history, as a correction's is; and a text Polybius wrote is as old as the one it replaced, written before an earlier
/// batch, so older than the batches after it.
async fn memories(state: &AppState, moves: &[Journaled], rewrite: &Rewrite) -> ApiResult<()> {
    let needles: Vec<turso::Value> = rewrite.needles(TOLD).into_iter().map(turso::Value::from).collect();
    let (batch, before) = (moves[0].batch, moves[0].created_at);
    loop {
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let sql = "SELECT upto, cursor FROM slug_marks WHERE batch = ?1 AND unit = 'memories'";
            let mut rows = conn.query(sql, [batch]).await?;
            let (upto, cursor): (i64, i64) = match rows.next().await? {
                Some(row) => (row.get(0)?, row.get(1)?),
                None => (0, 0),
            };
            drop(rows);
            let end = part_end(&conn, "memories", cursor, upto).await?;
            if cursor < end {
                let sql = format!(
                    "SELECT id, text, COALESCE(summary, '') FROM memories
                     WHERE created_at > ?1 AND created_at <= ?2 AND updated_at < ?3 AND status != 'forgotten' AND ({})",
                    having(&["text", "COALESCE(summary, '')"], 4, needles.len())
                );
                let mut values: Vec<turso::Value> = vec![cursor.into(), end.into(), before.into()];
                values.extend(needles.iter().cloned());
                let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                let mut found: Vec<(Id, String, String)> = Vec::new();
                while let Some(row) = rows.next().await? {
                    found.push((row.id(0)?, row.get(1)?, row.get(2)?));
                }
                drop(rows);
                let mut counts = vec![0_i64; moves.len()];
                let at = crate::db::now();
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
                    let why = "Its links and paths followed renamed channels.";
                    crate::memory::rewrite_by_polybius(&conn, id, &text, &summary, at, why).await?;
                    pairs.iter().for_each(|k| counts[*k] += 1);
                }
                add_on(&conn, moves, "memories", &counts).await?;
                conn.execute("UPDATE slug_marks SET cursor = ?2 WHERE batch = ?1 AND unit = 'memories'", (batch, end)).await?;
            }
            let finished = end >= upto;
            if finished {
                mark_on(&conn, batch, None, "memories").await?;
            }
            Ok(finished)
        }
        .await;
        if finish(&conn, done).await? {
            return Ok(());
        }
    }
}

/// The workspace's instructions for agents follow the moves (the version before kept in their history, as an approved
/// proposal's is), with the workspace's writes held (so they never change meanwhile): the lines they had as the batch
/// was written (its mark, see `journal`), wherever they are now, never one written or changed since. What they will be
/// is marked first (`instructions <fingerprint>`): found so, they were written already.
async fn instructions(state: &AppState, moves: &[Journaled], rewrite: &Rewrite) -> ApiResult<()> {
    let _gate = state.writes.lock().await;
    let (first, batch) = (&moves[0], moves[0].batch);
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
    let Some(then) = mark_of(state, batch, "instructions").await? else {
        return mark(state, batch, None, "instructions").await;
    };
    let lines: Vec<&str> = now.split_inclusive('\n').collect();
    let mut old = vec![false; lines.len()];
    for line in crate::instructions::matched(&then.split_inclusive('\n').collect::<Vec<_>>(), &lines).into_iter().flatten() {
        old[line] = true;
    }
    let starts = line_starts(&now);
    let Some((after, _)) = rewrite.apply_where(&now, TOLD, |at| old[line_at(&starts, at)]) else {
        return mark(state, batch, None, "instructions").await;
    };
    {
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            mark_on(&conn, batch, None, &format!("instructions {}", fingerprint(&after))).await?;
            carry(&conn, batch, &now, &after).await
        }
        .await;
        finish(&conn, done).await?;
    }
    crate::instructions::write(&state.layout, Some(&now), &after, crate::db::now())
        .map_err(|e| failed(format!("could not be written: {e:?}")))?;
    mark(state, batch, None, "instructions").await
}

/// The marks of the instructions of the batches after the batch `batch` (see `journal`), as they become once the text
/// `now` is written as `after` (by a rewrite, which keeps every line in its place): a line of theirs `now` still has
/// becomes what the rewrite made of it, so that what a batch rewrites stays as old as it was for the batches after it.
async fn carry(conn: &turso::Connection, batch: Id, now: &str, after: &str) -> turso::Result<()> {
    let (now, after): (Vec<&str>, Vec<&str>) = (now.split_inclusive('\n').collect(), after.split_inclusive('\n').collect());
    let mut later = Vec::new();
    let sql = "SELECT batch, mark FROM slug_marks WHERE unit = 'instructions' AND batch IN
                   (SELECT batch FROM slug_moves WHERE created_at > (SELECT MAX(created_at) FROM slug_moves WHERE batch = ?1))";
    let mut rows = conn.query(sql, [batch]).await?;
    while let Some(row) = rows.next().await? {
        later.push((row.id(0)?, row.get::<String>(1)?));
    }
    drop(rows);
    for (later, then) in later {
        let lines: Vec<&str> = then.split_inclusive('\n').collect();
        let carried: String = crate::instructions::matched(&lines, &now)
            .into_iter()
            .zip(&lines)
            .map(|(kept, line)| kept.and_then(|j| after.get(j)).copied().unwrap_or(line))
            .collect();
        if carried != then {
            let sql = "UPDATE slug_marks SET mark = ?2 WHERE batch = ?1 AND unit = 'instructions'";
            conn.execute(sql, (later, carried.as_str())).await?;
        }
    }
    Ok(())
}

/// What a channel's notes did with a batch, as the journal keeps it (`notes-made <channel> <JSON>`), marked before its
/// commit is on the branch: found there, the commit was made already. One for each channel, the last made in place of
/// those before (whose commits never reached the branch: each was marked only once the one before was refused); what
/// its channel is told comes from it (`told`), marked with no commit when there was nothing left to commit.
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
    fn prefix(channel: Id) -> String {
        format!("notes-made {channel} ")
    }

    /// Keeps it for the channel `channel` in the journal of the batch `batch`, in place of the one before.
    async fn keep(&self, state: &AppState, batch: Id, channel: Id) -> ApiResult<()> {
        let prefix = Made::prefix(channel);
        let step = format!("{prefix}{}", serde_json::to_string(self).unwrap_or_default());
        replace(state, batch, |s| s.starts_with(&prefix), &step).await
    }

    /// What the journal keeps of the channel's notes for this batch, if anything.
    fn of(first: &Journaled, channel: Id) -> Option<Made> {
        let prefix = Made::prefix(channel);
        first.steps.iter().rev().find_map(|s| serde_json::from_str(s.strip_prefix(&prefix)?).ok())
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
/// `AGENTS.md` follow the moves, as far as they are older than the batch (see `Since`): one commit on its main branch,
/// by Polybius. A file the channel publishes (its `AGENTS.md`, mostly: notes never are) is left as it is, for a person
/// to decide, a commit's message being published along with it; its channel is told (`told`). Its branch moved
/// meanwhile, it is tried again from where it is, a few times. The commit kept last is made again only if its branch
/// moved since, or what the channel publishes changed (`same_split`): on the same tip, the notes would be the same.
async fn notes(state: &AppState, moves: &[Journaled], rewrite: &Rewrite, channel: &Channel) -> ApiResult<()> {
    let (batch, unit) = (moves[0].batch, format!("notes {}", channel.id));
    let repo = state.git.path_of(channel.id);
    let git = &state.git;
    let mut made = Made::of(&moves[0], channel.id);
    // (A repository made since the batch, or with no commit then, has nothing older than it.)
    let since = match mark_of(state, batch, &unit).await? {
        Some(commit) if commit == UNKNOWN => Since { commit: None, at: moves[0].created_at },
        Some(commit) if !commit.is_empty() => Since { commit: Some(commit), at: moves[0].created_at },
        _ => return mark(state, batch, None, &unit).await,
    };
    let identity = crate::repos::Identity::polybius(&state.public_origin);
    for _attempt in 0..ATTEMPTS {
        let Some((branch, tip)) = main_tip(state, &repo).await? else { return mark(state, batch, None, &unit).await };
        let kept = made.as_ref().and_then(|record| Some((record, record.commit.as_deref()?)));
        if let Some((record, commit)) = kept
            && (commit == tip || git.is_ancestor(&repo, commit, &tip).await?)
        {
            return tally(state, moves, "repositories", &record.counts(moves.len()), &unit).await;
        }
        // (Made on this very tip, the files it publishes the same, the commit kept is the one to make.)
        let on_tip = match kept {
            Some((record, commit)) if record.branch == branch => {
                let parent = format!("{commit}^1");
                let ran = git.run(&repo, &["rev-parse", "--verify", "-q", &parent], None, 4096).await?;
                ran.ok && ran.text().trim() == tip && same_split(state, channel.id, &tip, record, commit).await?
            }
            _ => false,
        };
        let record = match made.take() {
            Some(record) if on_tip => record,
            _ => {
                let rewritten = rewritten_notes(state, &repo, &tip, rewrite, &since).await?;
                if rewritten.is_empty() {
                    // (Nothing left: a commit kept before, which never reached the branch, is not the one to tell of.)
                    Made { branch, ..Made::default() }.keep(state, batch, channel.id).await?;
                    return mark(state, batch, None, &unit).await;
                }
                let publishes = crate::mirror::publishes(state, channel.id, &tip).await;
                let (held, files): (Vec<_>, Vec<_>) = rewritten.into_iter().partition(|(path, _, _)| publishes(path));
                let pairs: BTreeSet<usize> = files.iter().flat_map(|(_, _, pairs)| pairs.iter().copied()).collect();
                let mut record = Made {
                    branch: branch.clone(),
                    commit: None,
                    pairs: pairs.into_iter().collect(),
                    held: held.into_iter().map(|(path, _, pairs)| Held { path, pairs: pairs.into_iter().collect() }).collect(),
                };
                if files.is_empty() {
                    record.keep(state, batch, channel.id).await?;
                    return mark(state, batch, None, &unit).await;
                }
                let texts: Vec<(String, String)> = files.into_iter().map(|(path, text, _)| (path, text)).collect();
                let message = "docs: links and paths follow the channels' new short names";
                record.commit = Some(crate::edits::texts_commit(git, &repo, &tip, &texts, message, &identity).await?);
                record.keep(state, batch, channel.id).await?;
                record
            }
        };
        let commit = record.commit.clone().unwrap_or_default();
        #[cfg(test)]
        tests::meanwhile(state, &repo, &branch, &tip).await;
        let full = format!("refs/heads/{branch}");
        let args = ["update-ref", "-m", "commit", &full, &commit, &tip];
        if git.run_as(&repo, &args, None, 1024, Some(&identity)).await?.ok {
            return tally(state, moves, "repositories", &record.counts(moves.len()), &unit).await;
        }
        // (Its branch moved meanwhile: again, from where it is now.)
        made = Some(record);
    }
    Err(ApiError::Conflict(words("{target} moved meanwhile: try again.").with("target", channel.name.as_str())))
}

/// Whether the commit `commit` kept for `record`, made on `tip`, still leaves the files the channel `channel` publishes
/// as they are (see `notes`): it changes none of them, and those it held are all still published. Its publication
/// changed since, the commit is made anew.
async fn same_split(state: &AppState, channel: Id, tip: &str, record: &Made, commit: &str) -> ApiResult<bool> {
    let repo = state.git.path_of(channel);
    let args = ["diff-tree", "--no-commit-id", "--name-only", "-r", "-z", tip, commit];
    let changed = state.git.run(&repo, &args, None, 16 * 1024 * 1024).await?;
    if !changed.ok || changed.truncated {
        tracing::error!("git diff-tree could not list what a commit of the notes changed: {}", changed.stderr.trim());
        return Err(ApiError::Internal);
    }
    let publishes = crate::mirror::publishes(state, channel, tip).await;
    let text = changed.text();
    Ok(!text.split('\0').any(|path| !path.is_empty() && publishes(path)) && record.held.iter().all(|h| publishes(&h.path)))
}

/// What the channel `channel` is told of what its notes did with the batch `batch`, once they did it (see `notes`): the
/// commit made, if it is on its branch, and the published files left naming the former slugs, by a notice of
/// Polybius's (none in an archived channel); its publication is told its branch moved.
async fn told(state: &AppState, batch: Id, channel: &Channel) -> ApiResult<()> {
    let step = format!("told {}", channel.id);
    let moves = batch_of(state, batch).await?;
    let Some(first) = moves.first() else { return Ok(()) };
    let record = if first.done(&format!("notes {}", channel.id)) { Made::of(first, channel.id) } else { None };
    let Some(record) = record else { return mark(state, batch, None, &step).await };
    let mut notice = Notice::default();
    let repo = state.git.path_of(channel.id);
    let full = format!("refs/heads/{}", record.branch);
    if let Some(commit) = &record.commit
        && state.git.is_ancestor(&repo, commit, &full).await?
    {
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
        let names: Vec<String> = pairs.iter().filter_map(|k| moves.get(*k)).map(|m| format!("#{}", m.pair.from)).collect();
        notice = notice.then(
            words(
                "{files} still name renamed channels by their former short names ({names}): this channel publishes them, \
                 so Polybius left them for you to change.",
            )
            .with("files", files.join(", "))
            .with("names", names.join(", ")),
        );
    }
    if !notice.is_empty() && channel.archived_at.is_none() {
        crate::chat::post_own_notice(state, channel, channel.created_by, &notice).await?;
    }
    mark(state, batch, None, &step).await
}

/// The main branch of the repository at `repo` and its tip, if it has one. An error if git cannot say.
async fn main_tip(state: &AppState, repo: &std::path::Path) -> ApiResult<Option<(String, String)>> {
    if !repo.is_dir() {
        return Ok(None);
    }
    let git = &state.git;
    // (Git's answer 1 is no branch, or no commit on it; any other failure, that it cannot say.)
    let unreadable = |ran: &crate::repos::Ran| {
        tracing::error!("git could not read a repository's main branch: {}", ran.stderr.trim());
        ApiError::Internal
    };
    let head = git.run(repo, &["symbolic-ref", "-q", "--short", "HEAD"], None, 4096).await?;
    let branch = head.text().trim().to_owned();
    match head.code {
        Some(0) if !branch.is_empty() => {}
        Some(0 | 1) => return Ok(None),
        _ => return Err(unreadable(&head)),
    }
    let tip = git.run(repo, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}^{{commit}}")], None, 4096).await?;
    match tip.code {
        Some(0) => Ok(Some((branch, tip.text().trim().to_owned())).filter(|(_, tip)| !tip.is_empty())),
        Some(1) => Ok(None),
        _ => Err(unreadable(&tip)),
    }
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

/// What of a repository's notes is older than a batch, and so follows it: the lines its main branch had at the batch's
/// mark (`commit`, see `journal`), wherever `git blame` finds them now (re-indented since, or moved in the file with at
/// least 20 letters and digits to them, `-M`'s least: a shorter line moved counts as new), and those Polybius wrote
/// since (as the notes followed other batches: the lines it changed were older too). A commit made before the batch but
/// merged after it is newer: it was not on the branch at the mark. Should the repository no longer have the mark among
/// its tip's commits (its history rewritten), or its tip be unknown as the batch was written, a line is as old as its
/// commit says (`at`: when the batch was written).
struct Since {
    /// None if it is unknown (the branch's tip could not be read as the batch was written, see `tips`).
    commit: Option<String>,
    at: i64,
}

/// The notes of the repository at `repo`, at the commit `tip`, that follow the moves (see `reach_of`), as far as they
/// are older than the batch (`since`): each one's path, its text as it becomes, and the moves that changed it.
async fn rewritten_notes(
    state: &AppState,
    repo: &std::path::Path,
    tip: &str,
    rewrite: &Rewrite,
    since: &Since,
) -> ApiResult<Vec<(String, String, BTreeSet<usize>)>> {
    let git = &state.git;
    let needles = rewrite.needles(NOTE);
    let mut args = vec!["grep", "-I", "-i", "-l", "-z", "-F"];
    for needle in &needles {
        args.extend(["-e", needle.as_str()]);
    }
    args.extend([tip, "--", crate::notes_order::NOTES, "AGENTS.md"]);
    let listed = git.run(repo, &args, None, 16 * 1024 * 1024).await?;
    // (Nothing found is git's answer 1; a list cut short would leave notes out.)
    if listed.truncated || !matches!(listed.code, Some(0 | 1)) {
        tracing::error!("git grep could not list the notes naming the moved channels: {}", listed.stderr.trim());
        return Err(ApiError::Internal);
    }
    let prefix = format!("{tip}:");
    let paths: Vec<String> = listed
        .text()
        .split('\0')
        .filter_map(|p| p.strip_prefix(&prefix))
        .filter(|p| reach_of(p).is_some())
        .map(str::to_owned)
        .collect();
    // (Whether the tip still has the mark, read once, if any file needs it.)
    let mut marked: Option<bool> = None;
    let mut files = Vec::new();
    for path in paths {
        let Some(reach) = reach_of(&path) else { continue };
        let shown = git.run(repo, &["cat-file", "blob", &format!("{tip}:{path}")], None, crate::repos::MAX_BLOB).await?;
        if !shown.ok || shown.truncated {
            continue;
        }
        let Ok(text) = String::from_utf8(shown.stdout) else { continue };
        let Some(whole) = rewrite.apply(&text, reach) else { continue };
        let rewritten = if since.commit.as_deref() == Some(tip) {
            Some(whole)
        } else {
            let has_mark = match (marked, &since.commit) {
                (Some(has_mark), _) => has_mark,
                (None, None) => false,
                (None, Some(commit)) => *marked.insert(git.is_ancestor(repo, commit, tip).await?),
            };
            let starts = line_starts(&text);
            let old = old_lines(state, repo, tip, &path, starts.len(), since, has_mark).await?;
            rewrite.apply_where(&text, reach, |at| old[line_at(&starts, at)])
        };
        if let Some((text, changed)) = rewritten {
            files.push((path, text, changed));
        }
    }
    Ok(files)
}

/// Which lines of the file `path` at the commit `tip` (`lines` of them) are older than the batch (see `Since`), by `git
/// blame`, a line re-indented, or moved in the file with 20 letters and digits at least, taken back to where it came
/// from (`-w`, `-M`): with the mark (`has_mark`), blamed from it on (`<mark>..<tip>`, which bounds the history it
/// reads), those it finds there or before (its `boundary`); without it, those of a commit made before the batch; and
/// those Polybius wrote. An error if blame
/// fails, or does not account for every line, so that the step is tried again. What blame says is read whole: it names
/// each run of lines and each commit once (`--incremental`), never the text, so it is as long as the file at most.
async fn old_lines(
    state: &AppState,
    repo: &std::path::Path,
    tip: &str,
    path: &str,
    lines: usize,
    since: &Since,
    has_mark: bool,
) -> ApiResult<Vec<bool>> {
    let range = since.commit.as_ref().filter(|_| has_mark).map(|commit| format!("{commit}..{tip}"));
    let from = range.as_deref().unwrap_or(tip);
    let args = ["blame", "--incremental", "-w", "-M", "--root", from, "--", path];
    let limit = lines.saturating_mul(512 + 8 * path.len()).saturating_add(64 << 20);
    let ran = state.git.run(repo, &args, None, limit).await?;
    let unreadable = |why: &str| {
        tracing::error!("git blame could not say which lines of {path} are older than the move: {why}");
        ApiError::Internal
    };
    if !ran.ok || ran.truncated {
        return Err(unreadable(if ran.truncated { "it said too much" } else { ran.stderr.trim() }));
    }
    let polybius = format!("<{}>", crate::repos::Identity::polybius(&state.public_origin).address);
    let mut old: Vec<Option<bool>> = vec![None; lines];
    // (Each commit's author, time and whether blame stopped at it, said the first time blame names it; the run of lines
    // read, its commit, where it starts and how long it is.)
    let mut commits: HashMap<String, (String, i64, bool)> = HashMap::new();
    let mut run: Option<(String, usize, usize)> = None;
    for line in String::from_utf8_lossy(&ran.stdout).lines() {
        let Some((commit, start, count)) = run.as_ref() else {
            let fields: Vec<&str> = line.split(' ').collect();
            let (Some(commit), Some(Ok(start)), Some(Ok(count))) =
                (fields.first(), fields.get(2).map(|f| f.parse()), fields.get(3).map(|f| f.parse()))
            else {
                return Err(unreadable("a run of lines it could not read"));
            };
            run = Some(((*commit).to_owned(), start, count));
            continue;
        };
        if line == "boundary" {
            commits.entry(commit.clone()).or_default().2 = true;
        } else if let Some(mail) = line.strip_prefix("author-mail ") {
            commits.entry(commit.clone()).or_default().0 = mail.to_owned();
        } else if let Some(time) = line.strip_prefix("committer-time ") {
            commits.entry(commit.clone()).or_default().1 = time.parse().unwrap_or(i64::MAX);
        } else if line.starts_with("filename ") {
            let found = commits.get(commit.as_str());
            let (mail, time, boundary) = found.ok_or_else(|| unreadable("a commit it never described"))?;
            let older = if has_mark { *boundary } else { time.saturating_mul(1000) < since.at };
            let lines = start.checked_sub(1).and_then(|first| old.get_mut(first..first + *count));
            lines.ok_or_else(|| unreadable("lines that are not the file's"))?.fill(Some(older || *mail == polybius));
            run = None;
        }
    }
    if run.is_some() || old.contains(&None) {
        return Err(unreadable("not every line"));
    }
    Ok(old.into_iter().map(|line| line.unwrap_or(false)).collect())
}

/// Whether the channel's log has an entry with the text `text` at the second `at`.
async fn in_log(state: &AppState, book: &crate::logbook::Book, at: i64, text: &str) -> bool {
    let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
    let span = crate::logbook::Span { from: at, to: at, kinds: &kinds, last: usize::MAX };
    crate::logbook::read(state, book, &span, |_| true).await.iter().any(|e| e.text == text)
}

/// Writes `text` in the log of the channel of the move `m`, once, and marks it written (`name`). When it is to be
/// written, and what, is marked first (`writing <at> <name>: <text>`), at a second at which the log has no entry with
/// the same text, so that one found there after a stop is this one, whatever other batches write.
async fn log_once(state: &AppState, m: &Journaled, name: &str, text: String) -> ApiResult<()> {
    let Some(channel) = crate::chat::channel_by_id(&state.db, m.channel).await? else {
        return mark(state, m.batch, Some(m.channel), name).await;
    };
    let book = crate::logbook::Book::of(&channel);
    let marked = m.steps.iter().find_map(|s| {
        let (at, rest) = s.strip_prefix("writing ")?.split_once(' ')?;
        let (step, text) = rest.split_once(": ")?;
        (step == name).then(|| Some((at.parse::<i64>().ok()?, text.to_owned()))).flatten()
    });
    let (at, text) = match marked {
        Some((at, text)) if in_log(state, &book, at, &text).await => return mark(state, m.batch, Some(m.channel), name).await,
        Some(marked) => marked,
        None => {
            // (A step is a line.)
            let text = text.replace('\n', " ");
            let mut at = crate::db::now() / 1000 * 1000;
            while in_log(state, &book, at, &text).await {
                at += 1000;
            }
            mark(state, m.batch, Some(m.channel), &format!("writing {at} {name}: {text}")).await?;
            (at, text)
        }
    };
    let mut entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, &m.by, text);
    entry.at = at;
    crate::logbook::write_in(state, &channel, None, entry).await;
    mark(state, m.batch, Some(m.channel), name).await
}

/// The batch `batch` is done: it leaves the journal, and every workspace forgets its links followed it.
async fn done(state: &AppState, batch: Id) -> ApiResult<()> {
    for other in workspaces(state) {
        other
            .db
            .conn()
            .await
            .execute("DELETE FROM slug_links_done WHERE origin = ?1 AND batch = ?2", (state.workspace.id, batch))
            .await?;
    }
    let conn = state.db.conn().await;
    conn.execute("DELETE FROM slug_marks WHERE batch = ?1", [batch]).await?;
    conn.execute("DELETE FROM slug_moves WHERE batch = ?1", [batch]).await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// Moving.

/// What follows the moves, taken outside the workspace's writes, so that a move never holds up anyone posting: one
/// round at a time (`gate`), each through every batch the journal holds (see `work`); `pending` counts the rounds asked
/// for and not over, and `timer` is the round to come for the steps that wait after failing (see `rearm`).
pub struct Work {
    gate: tokio::sync::Mutex<()>,
    pending: tokio::sync::watch::Sender<usize>,
    timer: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

impl Default for Work {
    fn default() -> Self {
        Work {
            gate: tokio::sync::Mutex::default(),
            pending: tokio::sync::watch::channel(0).0,
            timer: std::sync::Mutex::default(),
        }
    }
}

/// Starts a round of what follows the moves (see `Work`), after the rounds under way: at a start (`start`), one that
/// tries every step, whatever its failures before (see `work`).
fn spawn_work(state: &AppState, start: bool) {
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
        let through = work(&state, start).await;
        rearm(&state, through).await;
    });
}

/// Sets the round to come for the steps that wait after failing: when the first of them is due (see `Journaled::due`),
/// each counted in the first batch that has it undone (those after it wait for it), or, if the round just over did not
/// go through (`through`: it stopped, or could not keep a failure), after `BACKOFF`. None when nothing waits.
async fn rearm(state: &AppState, through: bool) {
    let now = crate::db::now();
    let mut next = (!through).then_some(now + BACKOFF);
    match journaled(&*state.db.conn().await).await {
        Ok(all) => {
            let (mut batches, mut seen) = (HashSet::new(), HashSet::new());
            for first in all.iter().filter(|m| batches.insert(m.batch)) {
                for unit in first.failing() {
                    if let Some(due) = first.due(&unit).filter(|_| seen.insert(unit.clone())) {
                        next = Some(next.map_or(due, |next| next.min(due)));
                    }
                }
            }
        }
        Err(e) => {
            tracing::error!("Could not read the slugs' moves under way: {e:?}");
            next = Some(now + BACKOFF);
        }
    }
    let mut timer = state.slugs.timer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(before) = timer.take() {
        before.abort();
    }
    let Some(next) = next else { return };
    // (A second at least: a step due already, one a round could not reach, is never tried in a loop.)
    let wait = std::time::Duration::from_millis((next - now).max(1000).unsigned_abs());
    let state = state.clone();
    let round = tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        spawn_work(&state, false);
    });
    *timer = Some(round.abort_handle());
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
/// unfinished, in a round of its own (see `Work`). Called with the workspace's writes held, `tips` read before them
/// (`tips_for`; read now if there are none, the channel moving after all). Answers its new slug, if it moved.
pub async fn follow(
    state: &AppState,
    channel: &Channel,
    name: &str,
    why: Why,
    by: &str,
    tips: Option<Tips>,
) -> ApiResult<Option<String>> {
    if channel.kind != ChannelKind::Channel {
        return Ok(None);
    }
    let moves = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::One { channel: channel.id, name, why }).await?
    };
    let Some(to) = moves.first().map(|m| m.pair.to.clone()) else { return Ok(None) };
    let tips = match tips {
        Some(tips) => tips,
        None => self::tips(state).await?,
    };
    journal(state, &moves, why, by, tips).await?;
    tracing::info!("#{} is #{to} now", channel.name);
    spawn_work(state, false);
    Ok(Some(to))
}

/// As the server starts: brings every channel's slug in line with its name (see `plan`), all in one batch, written in
/// the journal before it goes on (the sessions that start next have the channels' copies and data folders under their
/// repositories' new names), then starts a round (see `Work`) that takes every batch the journal holds through its
/// steps, those left unfinished first, each step tried once whatever its failures before: everything that goes by the
/// slugs follows, and each one's log says so, by Polybius. The start waits for no round. A channel in line already is
/// left as it is, so running it again moves nothing. Answers how many moved.
pub async fn settle(state: &AppState) -> usize {
    let moves = align(state).await.unwrap_or_else(|e| {
        tracing::error!("Could not bring the channels' slugs in line with their names: {e:?}");
        Vec::new()
    });
    for m in &moves {
        tracing::info!("#{} is #{} now, in line with its name", m.pair.from, m.pair.to);
        if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, m.channel).await {
            state.live.send(crate::chat::audience(&channel), Event::ChannelUpdated(channel.clone()));
        }
    }
    spawn_work(state, true);
    moves.len()
}

/// Writes in the journal the batch that brings every channel's slug in line with its name (see `settle`), if any, the
/// tips read before the workspace's writes are taken (see `Tips`), and answers its moves.
async fn align(state: &AppState) -> ApiResult<Vec<Move>> {
    let planned = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::Every).await?
    };
    if planned.is_empty() {
        return Ok(planned);
    }
    let tips = tips(state).await?;
    let _gate = state.writes.lock().await;
    let moves = {
        let conn = state.db.conn().await;
        plan(&conn, Asked::Every).await?
    };
    if !moves.is_empty() {
        journal(state, &moves, Why::Aligned, "Polybius", tips).await?;
    }
    Ok(moves)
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

    /// The fixture workspace's address.
    const ORIGIN: &str = "https://polybius.example";

    /// A rewrite of the fixture workspace `fixture-ws`: `fixture-web` and `fixture-doc` swap their slugs, and their
    /// repositories their names.
    fn swap() -> Rewrite {
        let pairs = vec![
            pair("fixture-web", "fixture-doc", "fixture-web", "fixture-doc"),
            pair("fixture-doc", "fixture-web", "fixture-doc", "fixture-web"),
        ];
        Rewrite::new(pairs, "fixture-ws", ORIGIN)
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
        let accented = Rewrite::new(vec![pair("fixture-café", "fixture-bar", "", "")], "fixture-ws", ORIGIN);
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
        let example = Rewrite::new(vec![pair("channel", "fixture-x", "channel", "fixture-x")], "fixture-ws", ORIGIN);
        assert_eq!(applied(&example, include_str!("conduct/default.md"), TOLD), None);
        // A repository whose name stays: its paths stay too.
        let kept = Rewrite::new(vec![pair("fixture-a", "fixture-b", "fixture-r", "fixture-r")], "fixture-ws", ORIGIN);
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
                // (Each its own moment, as `memory::insert` gives it.)
                "INSERT INTO memories (id, agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?4, ?1, 'fact', ?2, ?3, 'agent', 'active',
                         COALESCE((SELECT MAX(created_at) FROM memories), 0) + 1, 0)",
                (agent, key, text, crate::ids::new()),
            )
            .await
            .unwrap();
    }

    /// When the memory `key` was written, and last changed.
    async fn memory_times(state: &AppState, key: &str) -> (i64, i64) {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT created_at, updated_at FROM memories WHERE key = ?1", [key]).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        (row.get(0).unwrap(), row.get(1).unwrap())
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
            let sql = "SELECT id FROM messages WHERE channel_id = ?1 ORDER BY created_at";
            let mut rows = conn.query(sql, [channel]).await.unwrap();
            let mut ids = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                ids.push(row.id(0).unwrap());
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

    /// Brings the slugs in line as a start does (see `settle`), and waits for the round it starts.
    async fn settled(state: &AppState) -> usize {
        let moved = settle(state).await;
        idle(state).await;
        moved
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
        assert_eq!(settled(&state).await, 6);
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
        assert_eq!(settled(&state).await, 0);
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

        assert_eq!(settled(&state).await, 1);
        assert_eq!(slug(&state, first.id).await, "fixture-site");
        assert_eq!(slug(&state, third.id).await, "fixture-site-3");
        assert_eq!(slug(&state, kept.id).await, "fixture-kept");
        assert_eq!(slug(&state, other.id).await, "fixture-kept-2");
        assert_eq!(slug(&state, direct.id).await, direct_name);
        assert_eq!(settled(&state).await, 0);

        // Brought back from the archive, a channel is brought in line with its name: taken by another meanwhile, the
        // name it makes is the other's, and it keeps its own.
        crate::archive::unarchive(&state, ada, kept.id, &[]).await.unwrap();
        idle(&state).await;
        assert_eq!(slug(&state, kept.id).await, "fixture-kept");
        state.db.conn().await.execute("UPDATE channels SET name = 'fixture-gone' WHERE id = ?1", [kept.id]).await.unwrap();
        crate::archive::archive(&state, ada, kept.id).await.unwrap();
        assert_eq!(settled(&state).await, 0, "an archived channel is not brought in line");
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

        assert_eq!(settled(&state).await, 2);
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
            axum::extract::Path(polybius_protocol::Named::Id(alpha.id)),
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
        let batch = journal(&state, &moves, Why::Aligned, "Polybius", tips(&state).await.unwrap()).await.unwrap();
        let rows = journaled(&*state.db.conn().await).await.unwrap();
        let pairs = rows.iter().map(|m| m.pair.clone()).collect();
        let rewrite = Rewrite::new(pairs, &state.workspace.slug(), &state.public_origin);
        links(&state, &rows, &rewrite, &state).await.unwrap();
        let after = applied(&rewrite, "Web is #fixture-doc.\n", TOLD).unwrap();
        mark(&state, batch, None, &format!("instructions {}", fingerprint(&after))).await.unwrap();
        crate::instructions::write(&state.layout, Some("Web is #fixture-doc.\n"), &after, 2).unwrap();
        let repo = state.git.path_of(shelf.id);
        let parent = tip(&state, shelf.id).await;
        let since = Since { commit: mark_of(&state, batch, &format!("notes {}", shelf.id)).await.unwrap(), at: 0 };
        assert_eq!(since.commit.as_deref(), Some(parent.as_str()));
        let rewritten = rewritten_notes(&state, &repo, &parent, &rewrite, &since).await.unwrap();
        let files: Vec<(String, String)> = rewritten.into_iter().map(|(p, t, _)| (p, t)).collect();
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let made = crate::edits::texts_commit(&state.git, &repo, &parent, &files, "docs: fixture", &identity).await.unwrap();
        let record = Made { branch: "dev".into(), commit: Some(made.clone()), pairs: vec![0, 1], held: Vec::new() };
        record.keep(&state, batch, shelf.id).await.unwrap();
        let moved = ["update-ref", "refs/heads/dev", made.as_str(), parent.as_str()];
        assert!(state.git.run_as(&repo, &moved, None, 100, Some(&identity)).await.unwrap().ok);
        assert!(!journal_empty(&state).await);

        // At start, the batch is finished first: each text follows the swap once, never twice (back).
        assert_eq!(settled(&state).await, 0);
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

    /// A step that fails stays in the journal, and is taken again at the next start; the log waits for it.
    #[tokio::test]
    async fn a_failed_step_is_taken_again() {
        let (state, data, users) = crate::deploy::tests::people("slugs-retry").await;
        let (ada, claude) = (&users[0], &users[3]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        remember(&state, claude.id, "fixture", "Alpha is #fixture-old.").await;
        write_instructions(&state, "Alpha is #fixture-old.\n");
        let moves = plan(&*state.db.conn().await, Asked::Every).await.unwrap();
        journal(&state, &moves, Why::Aligned, "Polybius", tips(&state).await.unwrap()).await.unwrap();
        // Then the instructions cannot be read: a folder stands where they are.
        let instructions = state.layout.instructions();
        std::fs::remove_file(&instructions).unwrap();
        std::fs::create_dir_all(&instructions).unwrap();
        assert_eq!(settled(&state).await, 0);
        assert_eq!(slug(&state, alpha.id).await, "fixture-alpha");
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-alpha.");
        assert!(!journal_empty(&state).await && logged(&state, alpha.id).await.is_empty());
        // Once they can, the step is taken again, and the log written.
        std::fs::remove_dir(&instructions).unwrap();
        write_instructions(&state, "Alpha is #fixture-old.\n");
        assert_eq!(settled(&state).await, 0);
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

    /// What happens to a repository just before Polybius would move its main branch to its notes' commit (see
    /// `notes`), once each time it is listed: a commit of these files (a file of its own if none), or a rename of a
    /// channel, by Ada.
    enum Meanwhile {
        Commit(Vec<(String, String)>),
        Rename(Id, String),
    }

    static MEANWHILE: std::sync::Mutex<Vec<(std::path::PathBuf, Meanwhile)>> = std::sync::Mutex::new(Vec::new());

    pub(super) async fn meanwhile(state: &AppState, repo: &std::path::Path, branch: &str, tip: &str) {
        let due = {
            let mut listed = MEANWHILE.lock().unwrap();
            listed.iter().position(|(p, _)| p == repo).map(|k| listed.remove(k).1)
        };
        match due {
            None => {}
            Some(Meanwhile::Commit(mut files)) => {
                if files.is_empty() {
                    files.push((format!("meanwhile-{}.md", crate::db::now()), "Meanwhile.\n".to_owned()));
                }
                let identity = crate::repos::Identity::polybius(&state.public_origin);
                crate::edits::commit_texts(&state.git, repo, branch, tip, &files, "docs: meanwhile", &identity).await.unwrap();
            }
            Some(Meanwhile::Rename(id, name)) => {
                let _gate = state.writes.lock().await;
                let channel = crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap();
                follow(state, &channel, &name, Why::Renamed, "Ada", None).await.unwrap();
            }
        }
    }

    fn list_meanwhile(state: &AppState, id: Id, what: Meanwhile) {
        MEANWHILE.lock().unwrap().push((state.git.path_of(id), what));
    }

    fn move_meanwhile(state: &AppState, id: Id, times: usize) {
        for _ in 0..times {
            list_meanwhile(state, id, Meanwhile::Commit(Vec::new()));
        }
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
        // The workspace renamed, its addresses not all following yet: those naming it by its slug before are its too.
        let renamed = swap().formerly(vec!["Fixture-Old".to_owned()]);
        let text = "/?w=fixture-old&c=fixture-web /?w=fixture-older&c=fixture-web";
        assert_eq!(
            applied(&renamed, text, message(false)).as_deref(),
            Some("/?w=fixture-old&c=fixture-doc /?w=fixture-older&c=fixture-web")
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
        let moved = follow(&state, &sprint, "Fixture sprint", Why::Renamed, "Ada", None).await.unwrap();
        assert_eq!(moved.as_deref(), Some("fixture-sprint"));
        idle(&state).await;
        // Its plain slug another's, a numbered one stays as it is, through a change of case.
        let site = make(&state, ada, "Fixture site").await;
        let other = make(&state, ada, "Fixture site").await;
        assert_eq!(other.name, "fixture-site-2");
        assert_eq!(follow(&state, &other, "Fixture Site", Why::Renamed, "Ada", None).await.unwrap(), None);
        // Once it is free, the same rename takes it.
        crate::archive::archive(&state, ada, site.id).await.unwrap();
        crate::archive::delete(&state, ada, site.id).await.unwrap();
        let other = crate::chat::channel_by_id(&state.db, other.id).await.unwrap().unwrap();
        let moved = follow(&state, &other, "Fixture SITE", Why::Renamed, "Ada", None).await.unwrap();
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
        assert_eq!(settled(&state).await, 1);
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
        let id = crate::chat::insert_record(&first.db, crate::ids::c(1), two.ada.id, &written, None).await.unwrap();

        let moves = plan(&*second.db.conn().await, Asked::Every).await.unwrap();
        let batch = journal(second, &moves, Why::Aligned, "Polybius", tips(second).await.unwrap()).await.unwrap();
        let rows = journaled(&*second.db.conn().await).await.unwrap();
        let rewrite = Rewrite::new(rows.iter().map(|m| m.pair.clone()).collect(), &named, &second.public_origin);
        let before = rows[0].created_at;
        // (One address followed, by Fixture web's move, wherever it is in the batch.)
        let web_first = rows[0].channel == web.id;
        let counted = if web_first { [1, 0] } else { [0, 1] };
        assert_eq!(links_in(first, second.workspace.id, batch, &rewrite, false, before).await.unwrap(), counted);
        let followed = format!("/?w={named}&c=fixture-web /?c=fixture-doc&w=first [[#fixture-doc/a]] /?c=fixture-doc");
        assert_eq!(body(first, id).await, followed);

        assert_eq!(settled(second).await, 0);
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
        assert_eq!(settled(&state).await, 1);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]]\n");
        let parent = show(&state, shelf.id, "--format=%s").await;
        assert_eq!(parent.trim(), "docs: links and paths follow the channels' new short names");
        let before = state.git.run(&state.git.path_of(shelf.id), &["log", "-1", "--format=%s", "dev~1"], None, 4096).await;
        assert_eq!(before.unwrap().text().trim(), "docs: meanwhile");
        assert!(logged(&state, alpha.id).await[0].contains("1 repositories' notes"));
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The failures of the steps of the journal, as if they had been that long ago (`by`, in milliseconds).
    async fn age_failures(state: &AppState, by: i64) {
        let conn = state.db.conn().await;
        for m in journaled(&conn).await.unwrap() {
            let aged = |step: &String| match failure(step) {
                Some((count, at, unit)) => format!("failed {count} {} {unit}\n", at - by),
                None => format!("{step}\n"),
            };
            let steps: String = m.steps.iter().map(aged).collect();
            let sql = "UPDATE slug_moves SET steps = ?1 WHERE batch = ?2 AND channel_id = ?3";
            conn.execute(sql, (steps.as_str(), m.batch, m.channel)).await.unwrap();
        }
    }

    /// What the workspace's error log says of the step `what`.
    async fn errors_about(state: &AppState, what: &str) -> Vec<String> {
        let kinds = [crate::logbook::kind::ERROR.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 100 };
        let errors = crate::logbook::read(state, &crate::logbook::Book::Workspace, &span, |_| true).await;
        errors.into_iter().map(|e| e.text).filter(|t| t.contains(what)).collect()
    }

    /// A step that always fails is tried at each start, and outside them once it is due, never given up: said in the
    /// error log each time, then in the channel by Polybius once, after `TRIES` failures, its channels' logs saying the
    /// move with what has not followed yet. Meanwhile, the batches after it go on with the rest. Once it passes, every
    /// text follows, and the logs say so.
    #[tokio::test]
    async fn a_step_that_always_fails_is_tried_until_it_passes() {
        let (state, data, users) = crate::deploy::tests::people("slugs-give-up").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let beta = make(&state, ada, "Fixture beta").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]] [[#fixture-beta/b]]\n")]).await;
        let linking = post(&state, shelf.id, ada, "[[#fixture-beta/b]]").await;
        // The shelf's branch moves whenever Polybius would move it, for the first batch's first `TRIES` tries.
        move_meanwhile(&state, shelf.id, TRIES * ATTEMPTS);
        assert_eq!(settled(&state).await, 1);
        assert!(!journal_empty(&state).await && logged(&state, alpha.id).await.is_empty());
        assert_eq!(errors_about(&state, "the notes of #fixture-shelf").await.len(), 1);

        // A later move goes on with what it can: its messages follow; the shelf's notes wait for the first batch's,
        // which is not tried again before it is due.
        let moved = follow(&state, &beta, "Fixture gamma", Why::Renamed, "Ada", None).await.unwrap();
        assert_eq!(moved.as_deref(), Some("fixture-gamma"));
        idle(&state).await;
        assert_eq!(body(&state, linking).await, "[[#fixture-gamma/b]]");
        assert!(file(&state, shelf.id, ".polybius/Base.md").await.starts_with("[[#fixture-old/a]] [[#fixture-beta/b]]"));
        assert_eq!(errors_about(&state, "the notes of #fixture-shelf").await.len(), 1);

        // At each start, it is tried again; after `TRIES` failures, Polybius says so, once, and the logs say the moves
        // with what has not followed yet.
        for _ in 1..TRIES {
            assert_eq!(settled(&state).await, 0);
        }
        assert!(!journal_empty(&state).await);
        let said = notices(&state, shelf.id).await;
        let yet = "Polybius could not bring this channel's notes in line with renamed channels yet: they may still name \
                   #fixture-old by their former short names. It keeps trying (the error log says why).";
        assert_eq!(said.iter().filter(|s| *s == yet).count(), 1, "{said:?}");
        // The journal keeps one line of its failures, with their count, and one record of its notes' last commit.
        let first = journaled(&*state.db.conn().await).await.unwrap().remove(0);
        let failures: Vec<&String> = first.steps.iter().filter(|s| s.starts_with("failed ")).collect();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(first.failures(&format!("notes {}", shelf.id)).map(|(count, _)| count), Some(TRIES));
        let records = first.steps.iter().filter(|s| s.starts_with(&Made::prefix(shelf.id))).count();
        assert_eq!(records, 1, "{:?}", first.steps);
        let early = logged(&state, alpha.id).await;
        assert_eq!(early.len(), 1, "{early:?}");
        let late = "Some texts have not followed yet and still name it #fixture-old: Polybius keeps trying (see the error \
                    log).";
        assert!(early[0].ends_with(late), "{early:?}");
        assert_eq!(logged(&state, beta.id).await.len(), 1);

        // Once it is due, a round of its own takes it again: it passes, and everything follows.
        age_failures(&state, 2 * PATIENCE).await;
        rearm(&state, true).await;
        let waited = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !journal_empty(&state).await {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        });
        assert!(waited.await.is_ok(), "the step is tried again once due");
        idle(&state).await;
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]] [[#fixture-gamma/b]]\n");
        let said = notices(&state, shelf.id).await;
        assert_eq!(said.iter().filter(|s| s.starts_with("Polybius brought")).count(), 2, "{said:?}");
        assert_eq!(said.iter().filter(|s| *s == yet).count(), 1, "{said:?}");
        let alpha_said = logged(&state, alpha.id).await;
        assert_eq!(alpha_said.len(), 2, "{alpha_said:?}");
        let followed = "The texts that still named #fixture-old by its former short name follow #fixture-alpha now.";
        assert_eq!(alpha_said[1], followed);
        assert_eq!(logged(&state, beta.id).await.len(), 2);
        let about = errors_about(&state, "the notes of #fixture-shelf").await;
        assert_eq!(about.len(), TRIES, "{about:?}");
        assert!(about[TRIES - 1].contains(&format!("tried {TRIES} times")), "{about:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Two renames before a round takes the first (`A` to `B` to `C`, and `D` to `E` to `D`): what was written before
    /// the first follows both, what was written for `B` between them follows the second, and what was written after
    /// each, naming a slug no channel had then, stays as written.
    #[tokio::test]
    async fn two_renames_before_a_round_follow_in_order() {
        let (state, data, users) = crate::deploy::tests::people("slugs-twice").await;
        let (ada, claude) = (&users[0], &users[3]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        let delta = make(&state, ada, "Fixture delta").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        let first = post(&state, shelf.id, ada, "[[#fixture-alpha/a]] [[#fixture-delta/a]]").await;
        remember(&state, claude.id, "first", "Alpha is #fixture-alpha.").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-alpha/a]]\n")]).await;
        write_instructions(&state, "Alpha is #fixture-alpha.\n");
        let written = memory_times(&state, "first").await;
        let rename = async |id: Id, name: &str| {
            let _writes = state.writes.lock().await;
            let channel = crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap();
            follow(&state, &channel, name, Why::Renamed, "Ada", None).await.unwrap().unwrap()
        };

        let round = state.slugs.gate.lock().await;
        assert_eq!(rename(alpha.id, "Fixture beta").await, "fixture-beta");
        assert_eq!(rename(delta.id, "Fixture epsilon").await, "fixture-epsilon");
        let between = post(&state, shelf.id, ada, "[[#fixture-beta/b]] [[#fixture-epsilon/b]] [[#fixture-alpha/b]]").await;
        remember(&state, claude.id, "between", "Beta is #fixture-beta.").await;
        let base = "[[#fixture-alpha/a]]\n[[#fixture-beta/b]]\n";
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", base)]).await;
        write_instructions(&state, "Alpha is #fixture-alpha.\nBeta is #fixture-beta.\n");
        assert_eq!(rename(alpha.id, "Fixture gamma").await, "fixture-gamma");
        assert_eq!(rename(delta.id, "Fixture delta").await, "fixture-delta");
        let after = post(&state, shelf.id, ada, "[[#fixture-beta/c]] [[#fixture-epsilon/c]]").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", &format!("{base}[[#fixture-beta/c]]\n"))]).await;
        write_instructions(&state, "Alpha is #fixture-alpha.\nBeta is #fixture-beta.\nAfter, #fixture-beta.\n");
        drop(round);
        idle(&state).await;

        assert!(journal_empty(&state).await);
        assert_eq!(body(&state, first).await, "[[#fixture-gamma/a]] [[#fixture-delta/a]]");
        assert_eq!(body(&state, between).await, "[[#fixture-gamma/b]] [[#fixture-delta/b]] [[#fixture-alpha/b]]");
        assert_eq!(body(&state, after).await, "[[#fixture-beta/c]] [[#fixture-epsilon/c]]");
        assert_eq!(memory(&state, "first").await, "Alpha is #fixture-gamma.");
        assert_eq!(memory(&state, "between").await, "Beta is #fixture-gamma.");
        // What Polybius rewrote is its own in the histories, and as old as what it replaced for the move after.
        let message = crate::chat::message_by_id(&state.db, first).await.unwrap().unwrap();
        let versions = crate::message_edits::history(&state.db, &message).await.unwrap().versions().unwrap();
        let kept: Vec<(&str, bool)> = versions.iter().map(|v| (v.text.as_str(), v.by_polybius)).collect();
        assert_eq!(
            kept,
            [
                ("[[#fixture-alpha/a]] [[#fixture-delta/a]]", false),
                ("[[#fixture-beta/a]] [[#fixture-delta/a]]", true),
                ("[[#fixture-beta/a]] [[#fixture-epsilon/a]]", true),
                ("[[#fixture-gamma/a]] [[#fixture-epsilon/a]]", true),
                ("[[#fixture-gamma/a]] [[#fixture-delta/a]]", true),
            ]
        );
        // (Its author's edits only are said as edits since: Polybius's are apart.)
        assert_eq!((message.edited_at, message.rewritten_at), (None, Some(versions[4].at)));
        assert_eq!(crate::message_edits::count_since(&state.db, first, 0).await.unwrap(), 0);
        let position = crate::chat::position_of(&state.db, first).await.unwrap().unwrap();
        assert!(crate::chat::edited_after(&state.db, shelf.id, None, position, 0).await.unwrap().is_empty());
        let id: Id = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT id, revision, by_polybius FROM memories WHERE key = 'first'", ()).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert_eq!((row.get::<i64>(1).unwrap(), row.get::<i64>(2).unwrap()), (3, 1));
            row.id(0).unwrap()
        };
        let revisions = crate::memory::history(&state.db, id).await.unwrap();
        let kept: Vec<(&str, bool)> = revisions.iter().map(|r| (r.text.as_str(), r.by_polybius)).collect();
        assert_eq!(kept, [("Alpha is #fixture-beta.", true), ("Alpha is #fixture-alpha.", false)]);
        // The memory stays where it was among the others, as old as its author's text; Polybius's is dated by when it
        // wrote it.
        assert_eq!(memory_times(&state, "first").await, written);
        assert_eq!((revisions[1].written_at, revisions[0].written_at), (written.1, revisions[1].replaced_at));
        assert_eq!(
            file(&state, shelf.id, ".polybius/Base.md").await,
            "[[#fixture-gamma/a]]\n[[#fixture-gamma/b]]\n[[#fixture-beta/c]]\n"
        );
        assert_eq!(
            crate::instructions::current(&state.layout).unwrap().as_deref(),
            Some("Alpha is #fixture-gamma.\nBeta is #fixture-gamma.\nAfter, #fixture-beta.\n")
        );
        assert_eq!(logged(&state, alpha.id).await.len(), 2);
        assert_eq!(logged(&state, delta.id).await.len(), 2);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Only what was written before a move follows it: a channel that takes the slug given up is left what was written
    /// for it since, as are the messages and memories changed since, the notes' lines committed since and the
    /// instructions' lines written since.
    #[tokio::test]
    async fn only_what_was_written_before_a_move_follows_it() {
        let (state, data, users) = crate::deploy::tests::people("slugs-mark").await;
        let (ada, claude) = (&users[0], &users[3]);
        let design = make(&state, ada, "Fixture design").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        let old = post(&state, shelf.id, ada, "[[#fixture-design/old]]").await;
        let edited = post(&state, shelf.id, ada, "[[#fixture-design/e]]").await;
        remember(&state, claude.id, "old", "Design is #fixture-design.").await;
        remember(&state, claude.id, "changed", "Design is #fixture-design.").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-design/a]]\n")]).await;
        write_instructions(&state, "Design: #fixture-design\n");

        let round = state.slugs.gate.lock().await;
        {
            let _writes = state.writes.lock().await;
            follow(&state, &design, "Fixture design old", Why::Renamed, "Ada", None).await.unwrap();
        }
        let newer = make(&state, ada, "Fixture design").await;
        assert_eq!(newer.name, "fixture-design");
        let new = post(&state, shelf.id, ada, "[[#fixture-design/new]]").await;
        let now = crate::db::now();
        {
            let conn = state.db.conn().await;
            let sql = "UPDATE messages SET body = '[[#fixture-design/e2]]', edited_at = ?1 WHERE id = ?2";
            conn.execute(sql, (now, edited)).await.unwrap();
            let sql = "UPDATE memories SET text = 'The new design is #fixture-design.', updated_at = ?1 WHERE key = 'changed'";
            conn.execute(sql, [now]).await.unwrap();
        }
        remember(&state, claude.id, "new", "Design is #fixture-design.").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-design/a]]\n[[#fixture-design/b]]\n")]).await;
        write_instructions(&state, "Design: #fixture-design\nNew: #fixture-design\n");
        drop(round);
        idle(&state).await;

        assert!(journal_empty(&state).await);
        assert_eq!(body(&state, old).await, "[[#fixture-design-old/old]]");
        assert_eq!(body(&state, edited).await, "[[#fixture-design/e2]]");
        assert_eq!(body(&state, new).await, "[[#fixture-design/new]]");
        assert_eq!(memory(&state, "old").await, "Design is #fixture-design-old.");
        assert_eq!(memory(&state, "changed").await, "The new design is #fixture-design.");
        assert_eq!(memory(&state, "new").await, "Design is #fixture-design.");
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-design-old/a]]\n[[#fixture-design/b]]\n");
        assert_eq!(
            crate::instructions::current(&state.layout).unwrap().as_deref(),
            Some("Design: #fixture-design-old\nNew: #fixture-design\n")
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A channel renamed while a round takes its previous move: the next round takes the new move after it, over what
    /// the first wrote (the notes' commit, by Polybius, included).
    #[tokio::test]
    async fn a_rename_during_a_round_follows_after_it() {
        let (state, data, users) = crate::deploy::tests::people("slugs-during").await;
        let (ada, claude) = (&users[0], &users[3]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        let linking = post(&state, shelf.id, ada, "[[#fixture-old/a]]").await;
        remember(&state, claude.id, "fixture", "Alpha is #fixture-old.").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]]\n")]).await;
        list_meanwhile(&state, shelf.id, Meanwhile::Rename(alpha.id, "Fixture beta".into()));
        assert_eq!(settled(&state).await, 1);
        assert_eq!(slug(&state, alpha.id).await, "fixture-beta");
        assert!(journal_empty(&state).await);
        assert_eq!(body(&state, linking).await, "[[#fixture-beta/a]]");
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-beta.");
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-beta/a]]\n");
        let said = notices(&state, shelf.id).await;
        assert_eq!(said.iter().filter(|s| s.starts_with("Polybius brought")).count(), 2, "{said:?}");
        assert_eq!(logged(&state, alpha.id).await.len(), 2);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Someone brought the notes in line meanwhile, Polybius's commit never landed: nothing is said of it.
    #[tokio::test]
    async fn a_commit_that_never_landed_is_not_told() {
        let (state, data, users) = crate::deploy::tests::people("slugs-stale").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]]\n")]).await;
        let fixed = vec![(".polybius/Base.md".to_owned(), "[[#fixture-alpha/a]]\n".to_owned())];
        list_meanwhile(&state, shelf.id, Meanwhile::Commit(fixed));
        assert_eq!(settled(&state).await, 1);
        assert!(journal_empty(&state).await);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]]\n");
        assert_eq!(show(&state, shelf.id, "--format=%s").await.trim(), "docs: meanwhile");
        let said = notices(&state, shelf.id).await;
        assert!(said.iter().all(|s| !s.starts_with("Polybius brought")), "{said:?}");
        assert!(logged(&state, alpha.id).await[0].contains("0 repositories' notes"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The branch Polybius committed the notes on is gone before its channel is told: nothing is said of the commit,
    /// the step is done all the same, and the batch leaves the journal.
    #[tokio::test]
    async fn a_branch_gone_before_its_channel_is_told_holds_up_nothing() {
        let (state, data, users) = crate::deploy::tests::people("slugs-gone-branch").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-alpha/a]]\n")]).await;
        let round = state.slugs.gate.lock().await;
        {
            let _writes = state.writes.lock().await;
            follow(&state, &alpha, "Fixture beta", Why::Renamed, "Ada", None).await.unwrap();
        }
        let moves = journaled(&*state.db.conn().await).await.unwrap();
        let batch = moves[0].batch;
        let pairs = moves.iter().map(|m| m.pair.clone()).collect();
        let rewrite = Rewrite::new(pairs, &state.workspace.slug(), &state.public_origin);
        notes(&state, &moves, &rewrite, &shelf).await.unwrap();
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-beta/a]]\n");
        let repo = state.git.path_of(shelf.id);
        let deleted = state.git.run(&repo, &["update-ref", "-d", "refs/heads/dev"], None, 4096).await.unwrap();
        assert!(deleted.ok, "{}", deleted.stderr);
        told(&state, batch, &shelf).await.unwrap();
        assert!(batch_of(&state, batch).await.unwrap()[0].done(&format!("told {}", shelf.id)));
        let said = notices(&state, shelf.id).await;
        assert!(said.iter().all(|s| !s.starts_with("Polybius brought")), "{said:?}");
        drop(round);
        idle(&state).await;
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Addresses follow as the app reads them: relative, or at the server's own origin; their fields split by `&` or
    /// `&amp;`; their values decoded whatever the case of their escapes; the channel's whatever its case.
    #[test]
    fn addresses_follow_as_the_app_reads_them() {
        let rewrite = swap();
        let text = format!("{ORIGIN}/?c=fixture-web&amp;file=a {ORIGIN}?file=a&amp;c=fixture-web");
        let followed = format!("{ORIGIN}/?c=fixture-doc&amp;file=a {ORIGIN}?file=a&amp;c=fixture-doc");
        assert_eq!(applied(&rewrite, &text, message(true)), Some(followed));
        let text = "/?c=FIXTURE-WEB [[#Fixture-Web/a]]".to_owned();
        let followed = "/?c=fixture-doc [[#fixture-doc/a]]".to_owned();
        assert_eq!(applied(&rewrite, &text, message(true)), Some(followed));
        let accented = Rewrite::new(vec![pair("fixture-café", "fixture-bar", "", "")], "fixture-ws", ORIGIN);
        assert_eq!(applied(&accented, "?c=fixture-caf%c3%a9", message(true)).as_deref(), Some("?c=fixture-bar"));
        // Another site's, or another page's, are not the app's.
        let text = "https://example.com/?c=fixture-web x/?c=fixture-web /files?c=fixture-web \
                    https://polybius.example.org/?c=fixture-web";
        assert_eq!(applied(&rewrite, text, message(true)), None);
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

        assert_eq!(settled(&state).await, 1);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-alpha/a]]\n");
        assert_eq!(file(&state, shelf.id, "AGENTS.md").await, "Read [[#fixture-old/a]].\n");
        let said: Vec<String> =
            notices(&state, shelf.id).await.into_iter().filter(|s| s.starts_with("Polybius brought")).collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].ends_with(
                "AGENTS.md still name renamed channels by their former short names (#fixture-old): this channel publishes \
                 them, so Polybius left them for you to change."
            ),
            "{said:?}"
        );
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A name matches its slug in any case, as a link does; and what finds texts before they are read finds every case
    /// of a slug, beyond ASCII too.
    #[test]
    fn slugs_match_in_any_case() {
        let rewrite = swap();
        assert_eq!(
            applied(&rewrite, "#Fixture-Web and [[#FIXTURE-WEB/a]]", TOLD).as_deref(),
            Some("#fixture-doc and [[#fixture-doc/a]]")
        );
        assert_eq!(findable("[[#fixture-café/"), "xture-caf");
        assert_eq!(findable("c=fixture-caf%C3%A9"), "xture-caf");
        assert_eq!(findable("#kelvin-ink"), "elv");
        // (`É` stays as it is in a search that lowers ASCII alone; the Kelvin sign is the app's `k`.)
        for (slug, written) in [("fixture-café", "[[#FIXTURE-CAFÉ/a]]"), ("fixture-kiwi", "[[#FIXTURE-\u{212A}IWI/a]]")] {
            let needle = findable(&format!("[[#{slug}/"));
            assert!(written.to_ascii_lowercase().contains(&needle), "{slug}: {needle}");
            let moved = Rewrite::new(vec![pair(slug, "fixture-new", "", "")], "fixture-ws", ORIGIN);
            assert_eq!(applied(&moved, written, message(true)).as_deref(), Some("[[#fixture-new/a]]"), "{slug}");
            assert!(moved.needles(message(true)).contains(&needle));
        }
    }

    /// What a moved channel's log says while something has not followed, and once it has.
    #[test]
    fn the_log_says_what_has_not_followed_yet() {
        let m = Journaled {
            batch: crate::ids::new(),
            channel: crate::ids::c(1),
            pair: pair("fixture-old", "fixture-new", "", ""),
            name: "Fixture new".into(),
            why: Why::Renamed,
            by: "Ada".into(),
            steps: vec!["failed 3 1000 notes 7".into(), "notes 8".into()],
            messages: 1,
            memories: 0,
            repositories: 1,
            created_at: 0,
        };
        let said = "Renamed #fixture-old to #fixture-new (Fixture new): the links to its documents followed in 1 messages, 1 \
                    repositories' notes and 0 agents' memories.";
        assert_eq!(m.said(None), said);
        let texts = format!(
            "{said} Some texts have not followed yet and still name it #fixture-old: Polybius keeps trying (see the error log)."
        );
        assert_eq!(m.said(Some(Late::Texts)), texts);
        let notices = format!(
            "{said} Polybius has not yet told every channel whose notes followed: it keeps trying (see the error log)."
        );
        assert_eq!(m.said(Some(Late::Notices)), notices);
        let caught_up = "Every channel whose notes followed the move of #fixture-old to #fixture-new is told now.";
        assert_eq!(m.caught_up(Late::Notices), caught_up);
        // Its failures: how many, when last, and when it is due.
        assert_eq!(m.failures("notes 7"), Some((3, 1000)));
        assert_eq!(m.failing().into_iter().collect::<Vec<_>>(), ["notes 7"]);
        assert_eq!(m.due("notes 7"), Some(1000 + 4 * BACKOFF));
        assert_eq!(m.due("notes 8"), None);
    }

    /// The start waits for no round: the batch that brings the slugs in line is journaled, and a round takes it after.
    #[tokio::test]
    async fn the_start_waits_for_no_round() {
        let (state, data, users) = crate::deploy::tests::people("slugs-no-wait").await;
        let (ada, claude) = (&users[0], &users[3]);
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", Some("fixture-old")).await;
        remember(&state, claude.id, "fixture", "Alpha is #fixture-old.").await;
        let round = state.slugs.gate.lock().await;
        let started = tokio::time::timeout(std::time::Duration::from_secs(10), settle(&state)).await;
        assert_eq!(started.ok(), Some(1), "the start waits for no round");
        assert_eq!(slug(&state, alpha.id).await, "fixture-alpha");
        assert_eq!(repository(&state, alpha.id).await.as_deref(), Some("fixture-alpha"));
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-old.");
        assert!(!journal_empty(&state).await);
        drop(round);
        idle(&state).await;
        assert_eq!(memory(&state, "fixture").await, "Alpha is #fixture-alpha.");
        assert!(journal_empty(&state).await);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Blame that fails, or leaves lines out, is an error, so that the notes' step is tried again, never taken as done.
    #[tokio::test]
    async fn a_blame_that_fails_or_falls_short_is_an_error() {
        let (state, data, users) = crate::deploy::tests::people("slugs-blame-error").await;
        let ada = &users[0];
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "a\nb\n")]).await;
        let since = Since { commit: Some(tip(&state, shelf.id).await), at: crate::db::now() };
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "a\nb\nc\n")]).await;
        let (repo, at) = (state.git.path_of(shelf.id), tip(&state, shelf.id).await);
        let path = ".polybius/Base.md";
        assert_eq!(old_lines(&state, &repo, &at, path, 3, &since, true).await.unwrap(), [true, true, false]);
        // (Without the mark, by the commits' times.)
        let never = Since { commit: since.commit.clone(), at: 0 };
        let ever = Since { commit: since.commit.clone(), at: i64::MAX };
        assert_eq!(old_lines(&state, &repo, &at, path, 3, &never, false).await.unwrap(), [false; 3]);
        assert_eq!(old_lines(&state, &repo, &at, path, 3, &ever, false).await.unwrap(), [true; 3]);
        // (A mark unknown, the same.)
        let unknown = Since { commit: None, at: i64::MAX };
        assert_eq!(old_lines(&state, &repo, &at, path, 3, &unknown, false).await.unwrap(), [true; 3]);
        assert!(old_lines(&state, &repo, &at, path, 4, &since, true).await.is_err(), "a line left out");
        assert!(old_lines(&state, &repo, &at, path, 2, &since, true).await.is_err(), "a line too many");
        assert!(old_lines(&state, &repo, &at, ".polybius/Gone.md", 1, &since, true).await.is_err(), "no such file");
        // Whether the tip has the mark: not if the repository no longer has either, and an error when git cannot say.
        let mark = since.commit.as_deref().unwrap();
        assert!(!state.git.is_ancestor(&repo, &"0".repeat(40), &at).await.unwrap());
        assert!(state.git.is_ancestor(&repo, mark, &at).await.unwrap());
        assert!(!state.git.is_ancestor(&repo, &at, mark).await.unwrap());
        assert!(!state.git.is_ancestor(&repo, mark, "refs/heads/no-such-branch").await.unwrap());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A repository whose main branch cannot be read as a batch is written holds up no move: its mark is unknown, and
    /// its notes' lines are as old as their commits say.
    #[tokio::test]
    async fn a_tip_that_cannot_be_read_holds_up_no_move() {
        let (state, data, users) = crate::deploy::tests::people("slugs-unknown-tip").await;
        let ada = &users[0];
        let design = make(&state, ada, "Fixture design").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-design/a]]\n")]).await;
        // (A HEAD git cannot read makes the repository unreadable to anyone, root too, whatever its permissions.)
        let head = state.git.path_of(shelf.id).join("HEAD");
        let readable = std::fs::read(&head).unwrap();
        let round = state.slugs.gate.lock().await;
        std::fs::write(&head, "not a reference\n").unwrap();
        let renamed = {
            let _writes = state.writes.lock().await;
            follow(&state, &design, "Fixture design old", Why::Renamed, "Ada", None).await
        };
        std::fs::write(&head, readable).unwrap();
        assert_eq!(renamed.unwrap().as_deref(), Some("fixture-design-old"));
        let batch = journaled(&*state.db.conn().await).await.unwrap()[0].batch;
        assert_eq!(mark_of(&state, batch, &format!("notes {}", shelf.id)).await.unwrap().as_deref(), Some(UNKNOWN));
        drop(round);
        idle(&state).await;
        assert!(journal_empty(&state).await);
        assert_eq!(file(&state, shelf.id, ".polybius/Base.md").await, "[[#fixture-design-old/a]]\n");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A note's line re-indented since a move, or moved with enough to it for blame to find where it came from, is as
    /// old as it was, and follows it (a short line moved is new); a commit made before the move but merged after it is
    /// newer, and its lines stay as written.
    #[tokio::test]
    async fn moved_lines_follow_and_lines_merged_after_stay() {
        let (state, data, users) = crate::deploy::tests::people("slugs-blame").await;
        let ada = &users[0];
        let design = make(&state, ada, "Fixture design").await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        let moved = "See [[#fixture-design/Plan.md]] for the whole plan of the work.";
        let indented = "- Read [[#fixture-design/Base.md]] first.";
        // (Too short for blame to find where it came from: fewer than 20 letters and digits.)
        let short = "[[#fixture-design/x]]";
        let before = format!("{short}\n{moved}\nIntro.\nMiddle.\n{indented}\n");
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", &before)]).await;
        let repo = state.git.path_of(shelf.id);
        let identity = crate::repos::Identity::of(ada, &state.public_origin);
        let side = vec![(".polybius/Side.md".to_owned(), "[[#fixture-design/s]]\n".to_owned())];
        let base = tip(&state, shelf.id).await;
        let side = crate::edits::texts_commit(&state.git, &repo, &base, &side, "docs: side", &identity).await.unwrap();

        let round = state.slugs.gate.lock().await;
        {
            let _writes = state.writes.lock().await;
            follow(&state, &design, "Fixture design old", Why::Renamed, "Ada", None).await.unwrap();
        }
        let after = format!("Intro.\n{short}\nMiddle.\n  {indented}\n{moved}\n");
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", &after)]).await;
        let dev = tip(&state, shelf.id).await;
        let tree = state.git.run(&repo, &["merge-tree", "--write-tree", &dev, &side], None, 4096).await.unwrap();
        assert!(tree.ok, "{}", tree.stderr);
        let tree = tree.text().lines().next().unwrap().to_owned();
        let merge = ["commit-tree", tree.as_str(), "-p", dev.as_str(), "-p", side.as_str(), "-m", "Merge side"];
        let merge = state.git.run_as(&repo, &merge, None, 4096, Some(&identity)).await.unwrap().text().trim().to_owned();
        let moved_to = ["update-ref", "refs/heads/dev", merge.as_str(), dev.as_str()];
        assert!(state.git.run_as(&repo, &moved_to, None, 100, Some(&identity)).await.unwrap().ok);
        drop(round);
        idle(&state).await;

        assert!(journal_empty(&state).await);
        assert_eq!(
            file(&state, shelf.id, ".polybius/Base.md").await,
            "Intro.\n[[#fixture-design/x]]\nMiddle.\n  - Read [[#fixture-design-old/Base.md]] first.\n\
             See [[#fixture-design-old/Plan.md]] for the whole plan of the work.\n"
        );
        assert_eq!(file(&state, shelf.id, ".polybius/Side.md").await, "[[#fixture-design/s]]\n");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Stopped once its notes' commit was made, before its branch moved to it, a batch puts that very commit on the
    /// branch it was made on at the next start, rather than making another.
    #[tokio::test]
    async fn a_notes_commit_made_before_a_stop_is_the_one_that_lands() {
        let (state, data, users) = crate::deploy::tests::people("slugs-reuse").await;
        let ada = &users[0];
        let alpha = make(&state, ada, "Fixture alpha").await;
        stale(&state, alpha.id, "fixture-old", None).await;
        let shelf = make(&state, ada, "Fixture shelf").await;
        commit(&state, shelf.id, ada, &[(".polybius/Base.md", "[[#fixture-old/a]]\n")]).await;
        let moves = plan(&*state.db.conn().await, Asked::Every).await.unwrap();
        let batch = journal(&state, &moves, Why::Aligned, "Polybius", tips(&state).await.unwrap()).await.unwrap();
        let (repo, parent) = (state.git.path_of(shelf.id), tip(&state, shelf.id).await);
        let files = vec![(".polybius/Base.md".to_owned(), "[[#fixture-alpha/a]]\n".to_owned())];
        let identity = crate::repos::Identity::polybius(&state.public_origin);
        let message = "docs: made before the stop";
        let made = crate::edits::texts_commit(&state.git, &repo, &parent, &files, message, &identity).await.unwrap();
        let record = Made { branch: "dev".into(), commit: Some(made.clone()), pairs: vec![0], held: Vec::new() };
        record.keep(&state, batch, shelf.id).await.unwrap();

        assert_eq!(settled(&state).await, 0);
        assert!(journal_empty(&state).await);
        assert_eq!(tip(&state, shelf.id).await, made);
        let said = notices(&state, shelf.id).await;
        assert_eq!(said.iter().filter(|s| s.starts_with("Polybius brought")).count(), 1, "{said:?}");
        assert!(logged(&state, alpha.id).await[0].contains("1 repositories' notes"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
