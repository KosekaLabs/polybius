//! Suggestions in the message box: as someone writes, up to three words in pills above the box say what their next word
//! may be, or how the word under way may end, the likeliest first, taken with a tap (or Tab, the likeliest). No model
//! writes them: they are counted from the person's own words, on the server, and the same words always give the same
//! suggestions. They are on for everyone; each person may turn them off for themselves (their settings, Suggestions),
//! and every device of theirs follows at once (`Event::SuggestionsChanged`). An agent has none.
//!
//! - **What they learn from:** what the person wrote themselves: their messages, with their voice messages'
//!   transcripts, never an agent's, nor one an agent wrote in their name, nor a card (a push, a pull request, a notice
//!   of Polybius's); their newest drafts not sent yet (`MAX_DRAFTS`), in every place; and what the box holds. Of a
//!   text, its words: code, links and quoted lines are not, and break the run of words where they stand; a number is
//!   counted as one (it is never suggested), and so is a long run of letters and digits mixed (a hash, an id).
//! - **How:** the person's words are counted in runs of one, two and three (n-grams), in each place (a conversation,
//!   its threads with it) and everywhere. The next word is the one that most often followed the last two written,
//!   else the last one; a word under way is finished as the words it begins most often went on, then as the most
//!   frequent of them. At each length the place comes first, then everywhere the person wrote; equal counts go to the
//!   first in alphabetical order. The other words suggested come after the likeliest in the same order, each run and
//!   place adding those the ones before did not find (`SUGGESTED` in all). A word written whole (it is the likeliest)
//!   is followed by the next ones, after a space. A word shows as the person writes it most: its capitals, at a
//!   sentence's start and elsewhere; a word begun in capitals is finished in capitals. Words are compared as Unicode
//!   composes them (NFC), in lowercase, with every apostrophe as one.
//! - **Kept:** in memory, for the whole installation (`Learned`; each workspace's `Live` reaches its own people's
//!   through `Words`). A person's counts are learned from the database when first needed (their newest messages,
//!   `LEARN_TOKENS` words at most), then kept current from every message posted, edited or deleted that `Live` sends
//!   (`Words::heard`): what is heard while they are being learned waits, and is taken in once they are. They are a
//!   sliding window: past `LEARN_TOKENS` words, their oldest messages are let go. The drafts and the box are read as
//!   they are at each request. The counts held for all the workspaces stay under `HELD_GRAMS`: those not used for a
//!   while (`IN_USE`) are let go first, and learned again when needed; when every one is in use, a newcomer's are not
//!   held (no suggestion for them this time, tried again after `RETRY`), so that no one's are learned over and over.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Bound,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    EditSuggestions, Event, Id, Message, SUGGESTED, SuggestFor, SuggestedWord, Suggestion, Suggestions, Timestamp, words::words,
};
use unicode_normalization::{IsNormalized, UnicodeNormalization, char::is_combining_mark, is_nfc_quick};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, set_setting, setting},
    error::{ApiError, ApiResult},
    live::Live,
};

/// The setting that says someone turned them off for themselves.
fn off_key(user: Id) -> String {
    format!("suggestions_off:{user}")
}

/// The longest text taken from the box, in characters (its end).
const MAX_TEXT: usize = 4000;
/// How much of each draft is read, in characters (its end).
const MAX_DRAFT: usize = 4000;
/// How many of the person's drafts are read at a request, at most: the newest.
const MAX_DRAFTS: usize = 20;
/// How many of a person's words are learned from their messages at most: the newest.
const LEARN_TOKENS: usize = 200_000;
/// How many counts the people's suggestions hold in memory together, in every workspace, at most (each a few tens of
/// bytes).
const HELD_GRAMS: usize = 1_500_000;
/// How many messages are read at a time while learning.
const BATCH: usize = 2_000;
/// How long a person's counts are in use after they were last asked for: they are not let go to make room meanwhile.
const IN_USE: Duration = Duration::from_secs(5 * 60);
/// How long after a person's counts found no room they are tried again.
const RETRY: Duration = Duration::from_secs(60);

/// Whether the person `user` turned them off for themselves.
async fn off_for(db: &Db, user: Id) -> bool {
    setting(db, &off_key(user)).await.ok().flatten().as_deref() == Some("1")
}

/// `GET /api/suggestions`: whether the person asking turned them off.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Suggestions>> {
    Ok(Json(Suggestions { off_for_me: off_for(&state.db, me.id).await }))
}

/// `PUT /api/suggestions`: the person turns them off for themselves, or on again; each of their devices hears it.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditSuggestions>,
) -> ApiResult<Json<Suggestions>> {
    if me.is_agent {
        return Err(ApiError::Forbidden(words("An agent has no suggestions.")));
    }
    if let Some(off) = form.off_for_me {
        set_setting(&state.db, &off_key(me.id), off.then_some("1")).await?;
        if off {
            // (Nothing more is asked for them: their counts need not be held.)
            state.live.words(|w| w.let_go(me.id));
        }
    }
    let suggestions = Suggestions { off_for_me: off_for(&state.db, me.id).await };
    if form.off_for_me.is_some() {
        state.live.send(Some(vec![me.id]), Event::SuggestionsChanged(suggestions.clone()));
    }
    Ok(Json(suggestions))
}

/// `POST /api/channels/{id}/suggest`: how what the person is writing there may go on (empty: nothing to suggest).
pub async fn suggest(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<SuggestFor>,
) -> ApiResult<Json<Suggestion>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let nothing = || Ok(Json(Suggestion::default()));
    if me.is_agent {
        return nothing();
    }
    let channel = crate::chat::accessible_channel(&state.db, id, &me).await?;
    if !has_suggestible_text(&form.text) {
        return nothing();
    }
    if off_for(&state.db, me.id).await {
        return nothing();
    }
    ready(&state, me.id).await?;
    // The drafts, the newest first: those of this conversation (its other threads) count as the place's, the others
    // as elsewhere; the one being written here is the box.
    let mut here = Vec::new();
    let mut elsewhere = Vec::new();
    for ((_, channel_id, thread_root), body) in state.live.drafts(|d| d.written_by(me.id, MAX_DRAFTS + 1)) {
        if channel_id == channel.id && thread_root == form.thread_root {
            continue;
        }
        if here.len() + elsewhere.len() == MAX_DRAFTS {
            break;
        }
        let body = tail(&body, MAX_DRAFT);
        if channel_id == channel.id { here.push(body) } else { elsewhere.push(body) }
    }
    let text = tail(&form.text, MAX_TEXT);
    // (Read into words before the counts are reached: every workspace's requests wait on them.)
    let Some(asked) = Asked::new(&text, &here, &elsewhere) else { return nothing() };
    let choices = state.live.words(|w| w.suggest(me.id, channel.id, &asked));
    Ok(Json(Suggestion { choices }))
}

/// Makes sure the person's counts are held, learning them if they are not (unless another request is learning them
/// meanwhile, or they found no room a moment ago: nothing is suggested until they are held).
async fn ready(state: &AppState, user: Id) -> ApiResult<()> {
    let Some(limits) = state.live.words(|w| w.begin(user)) else { return Ok(()) };
    let state = state.clone();
    // (In a task of its own: a request given up meanwhile leaves no one learning them for ever.)
    let learned = tokio::spawn(async move {
        let learning = Learning { live: state.live.clone(), user, held: false };
        let (written, newest, handles) = learn(&state.db, user, limits).await?;
        let counts = tokio::task::spawn_blocking(move || Counts::of(written, newest, limits.tokens))
            .await
            .map_err(|_| ApiError::Internal)?;
        learning.hold(counts, handles);
        Ok(())
    });
    learned.await.unwrap_or(Err(ApiError::Internal))
}

/// A person's counts being learned: held once learned (`hold`); dropped before, the learning is given up, whatever
/// ended it (an error, a panic), so that another request learns them again.
struct Learning {
    live: Live,
    user: Id,
    held: bool,
}

impl Learning {
    fn hold(mut self, counts: Counts, handles: HashMap<Id, String>) {
        self.held = true;
        self.live.words(|w| w.hold(self.user, counts, &handles));
    }
}

impl Drop for Learning {
    fn drop(&mut self) {
        if !self.held {
            self.live.words(|w| w.given_up(self.user));
        }
    }
}

/// Whether a message box holds at least one real visible character (never empty, whitespace-only, stray zero-width
/// anchors, or file placeholders alone) so suggestions never appear in an empty or space-only box.
fn has_suggestible_text(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && !matches!(c, '\u{fffc}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'))
}

/// The end of `text`, `max` characters at most.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// What is learned from.

/// A message the person wrote, as learned: its id, its moment (its position among messages), its place, its thread,
/// and its words.
struct Written {
    id: Id,
    at: Timestamp,
    channel_id: Id,
    thread_root: Option<Id>,
    text: String,
}

/// Whether a message is its author's own words: not one an agent wrote in their name, nor a card or a notice.
fn own_words(message: &Message) -> bool {
    message.via.is_none()
        && message.push.is_none()
        && message.pull.is_none()
        && message.permission.is_none()
        && !message.by_polybius
        && message.notice.is_none()
}

/// What of a message is learned: its text, then each voice message's transcript (each a text of its own: the order
/// changes nothing).
fn said<'a>(body: &str, transcripts: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = body.to_owned();
    for transcript in transcripts {
        out.push('\n');
        // (Its words alone, without the times of its blocks.)
        out.push_str(&crate::transcribe::plain(transcript));
    }
    out
}

/// How much is learned of a person: their words at most (past them, the oldest messages are let go), and how many
/// messages are read from the database at a time. The same for everyone but in tests, which lower them.
#[derive(Clone, Copy, Debug)]
struct Limits {
    tokens: usize,
    batch: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { tokens: LEARN_TOKENS, batch: BATCH }
    }
}

/// The person's own messages, newest first, up to `limits.tokens` words, as `Live` would tell them (mentions shown,
/// with the handles they were shown with, which are given too). Answers whether they are the newest only (the person
/// wrote more).
async fn learn(db: &Db, user: Id, limits: Limits) -> ApiResult<(Vec<Written>, bool, HashMap<Id, String>)> {
    let handles = crate::mentions::handles(db).await;
    let batch_size = i64::try_from(limits.batch).unwrap_or(i64::MAX);
    let mut written = Vec::new();
    let mut words = 0;
    let mut before = Timestamp::MAX;
    loop {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                "SELECT m.id, m.created_at, m.channel_id, m.thread_root, m.body FROM messages m
                 WHERE m.author_id = ?1 AND m.created_at < ?2 AND m.push IS NULL AND m.via_agent IS NULL
                   AND NOT EXISTS (SELECT 1 FROM pull_requests p WHERE p.message_id = m.id)
                 ORDER BY m.created_at DESC LIMIT ?3",
                (user, before, batch_size),
            )
            .await?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await? {
            batch.push(Written {
                id: row.id(0)?,
                at: row.get(1)?,
                channel_id: row.id(2)?,
                thread_root: row.id_if_any(3)?,
                text: row.get(4)?,
            });
        }
        drop(rows);
        let Some(last) = batch.last().map(|w| w.at) else { break };
        let mut transcripts: HashMap<Id, Vec<String>> = HashMap::new();
        let mut rows = conn
            .query(
                "SELECT a.message_id, a.transcript FROM attachments a JOIN messages m ON m.id = a.message_id
                 WHERE m.author_id = ?1 AND m.created_at < ?2 AND m.created_at >= ?3 AND a.transcript IS NOT NULL",
                (user, before, last),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            transcripts.entry(row.id(0)?).or_default().push(row.get(1)?);
        }
        drop(rows);
        drop(conn);
        let full = batch.len() == limits.batch;
        for mut message in batch {
            if message.text.contains("<@") {
                message.text = crate::mentions::shown(&message.text, &handles);
            }
            let heard = transcripts.remove(&message.id).unwrap_or_default();
            message.text = said(&message.text, heard.iter().map(String::as_str));
            // (Roughly: the counts let go of the oldest past their limit, counted exactly.)
            words += message.text.split_whitespace().count();
            written.push(message);
            if words >= limits.tokens {
                return Ok((written, true, handles));
            }
        }
        if !full {
            break;
        }
        before = last;
    }
    Ok((written, false, handles))
}

// ---------------------------------------------------------------------------------------------------------------------
// Words.

/// What a text is made of, as counted: a sentence's start; a break (code, a link: the words on either side are not
/// counted as following each other, but the word after it does not start a sentence either); a number; or a word (as
/// written).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Start,
    Break,
    Number,
    Word(&'a str),
}

/// What joins two parts of a word when it stands between letters or digits (`don't`, `l‘été`, `e-mail`, `v1.2`). (The
/// modifier letter apostrophe, `ʼ`, is a letter: it is part of a word wherever it stands.)
const JOINERS: [char; 6] = ['\'', '’', '‘', '-', '_', '.'];
/// The apostrophes a word's key writes as `'`.
const APOSTROPHES: [char; 3] = ['’', '‘', 'ʼ'];
/// What ends a sentence.
const ENDS: [char; 7] = ['.', '!', '?', '…', '。', '！', '？'];
/// What a word may follow with no space before it.
const OPENERS: [char; 10] = ['(', '[', '{', '"', '\'', '«', '“', '‘', '¿', '¡'];
/// How long a run of letters and digits mixed is when it is taken as a number (a hash, an id, a part of a UUID).
const MIXED_NUMBER: usize = 7;

/// Whether `c` is part of a word: a letter or a digit, or a mark combined with the one before (an accent written apart,
/// a vowel sign).
fn in_word(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c)
}

/// Whether `text` begins with `prefix` (ASCII), whatever the case, reading no further.
fn begins_with(text: &str, prefix: &str) -> bool {
    text.as_bytes().get(..prefix.len()).is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// A text's words, each sentence begun by a start (a text begins with one). A line's end ends a sentence; code
/// (between backticks) and links are not words, and break the run of words where they stand; quoted lines (`>`) are
/// not words either, to the line's end.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map_or(text.len(), |(at, _)| *at);
    let word_at = |i: usize| chars.get(i).is_some_and(|(_, c)| c.is_alphanumeric());
    let mut out = vec![Token::Start];
    // (A start takes the place of a break just before it; a break after a start keeps the start's run apart from the
    // words after it, which do not begin the sentence.)
    let start = |out: &mut Vec<Token<'_>>| {
        if out.last() == Some(&Token::Break) {
            out.pop();
        }
        if out.last() != Some(&Token::Start) {
            out.push(Token::Start);
        }
    };
    let cut = |out: &mut Vec<Token<'_>>| {
        if out.last() != Some(&Token::Break) {
            out.push(Token::Break);
        }
    };
    let mut line_start = true;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        if c == '\n' {
            start(&mut out);
            line_start = true;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let rest = &text[at(i)..];
        if line_start && c == '>' {
            // (A quote: someone else's words, to the line's end.)
            while i < chars.len() && chars[i].1 != '\n' {
                i += 1;
            }
            continue;
        }
        line_start = false;
        if c == '`' {
            // Code: a block to its closing fence, a span to its closing backtick on its line.
            let fence = rest.starts_with("```");
            let open = if fence { 3 } else { 1 };
            let closing = if fence { rest[3..].find("```") } else { rest[1..].find(['`', '\n']).filter(|e| rest[1 + e..].starts_with('`')) };
            // (A backtick left open is passed over.)
            if closing.is_none() && !fence {
                i += 1;
                continue;
            }
            let end = at(i) + closing.map_or(rest.len(), |e| open + e + open);
            while i < chars.len() && at(i) < end {
                i += 1;
            }
            cut(&mut out);
            continue;
        }
        if c.is_alphanumeric() || (c == '@' && word_at(i + 1)) {
            let link = begins_with(rest, "http://") || begins_with(rest, "https://") || begins_with(rest, "www.");
            let mut j = i + 1;
            while j < chars.len() {
                let d = chars[j].1;
                if in_word(d) {
                    j += 1;
                } else if JOINERS.contains(&d) && word_at(j + 1) {
                    j += 2;
                } else {
                    break;
                }
            }
            if link || text[at(j)..].starts_with("://") {
                while i < chars.len() && !chars[i].1.is_whitespace() {
                    i += 1;
                }
                cut(&mut out);
                continue;
            }
            let word = &text[at(i)..at(j)];
            out.push(if is_number(word) { Token::Number } else { Token::Word(word) });
            i = j;
            continue;
        }
        if ENDS.contains(&c) {
            start(&mut out);
        }
        i += 1;
    }
    out
}

/// Whether a run of letters and digits is a number: it has no letter, or it mixes letters and digits and is long (a
/// hash, an id).
fn is_number(word: &str) -> bool {
    let letters = word.chars().any(char::is_alphabetic);
    !letters || (word.chars().any(char::is_numeric) && word.chars().count() >= MIXED_NUMBER)
}

/// `text` as Unicode composes it (NFC), copied only if it is not already.
fn composed(text: &str) -> Cow<'_, str> {
    if text.is_ascii() || is_nfc_quick(text.chars()) == IsNormalized::Yes {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.nfc().collect())
    }
}

/// A word's key: in lowercase, with one apostrophe, as Unicode composes it.
fn key_of(word: &str) -> String {
    // (Most words are ASCII: lowered as they are, already composed.)
    if word.is_ascii() {
        return word.to_ascii_lowercase();
    }
    let key: String = word.chars().flat_map(char::to_lowercase).map(|c| if APOSTROPHES.contains(&c) { '\'' } else { c }).collect();
    if is_nfc_quick(key.chars()) == IsNormalized::Yes { key } else { key.nfc().collect() }
}

/// The keys of a sentence's start, a break and a number (no word has `<` in it).
const START_KEY: &str = "<s>";
const BREAK_KEY: &str = "<b>";
const NUMBER_KEY: &str = "<n>";

fn token_key(token: Token<'_>) -> Cow<'static, str> {
    match token {
        Token::Start => Cow::Borrowed(START_KEY),
        Token::Break => Cow::Borrowed(BREAK_KEY),
        Token::Number => Cow::Borrowed(NUMBER_KEY),
        Token::Word(word) => Cow::Owned(key_of(word)),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// One person's counts.

/// A word's number in a person's counts.
type Key = u32;
const START: Key = 0;
const BREAK: Key = 1;
const NUMBER: Key = 2;
/// The first number a word may have (those before are the start's, the break's and the number's).
const FIRST_WORD: Key = 3;
/// No word: a shorter run.
const NONE: Key = u32::MAX;
/// A count's place (0: everywhere; else a conversation's number in the counts), the two words before (`NONE` for a
/// shorter run), and the word.
type Gram = (u32, Key, Key, Key);

/// One way a word is written (as Unicode composes it), and how often, at a sentence's start and elsewhere.
#[derive(Clone, Debug, Default)]
struct Form {
    text: Box<str>,
    at_start: u32,
    elsewhere: u32,
}

/// What was learned of one message: its moment, its place, its thread, and its words (each a word and the form it
/// had).
struct Learnt {
    at: Timestamp,
    place: u32,
    thread: Option<Id>,
    words: Box<[(Key, u16)]>,
}

/// A change heard while a person's counts were being learned, taken in once they are (each may already be in them:
/// taken in again, it changes nothing).
enum Change {
    /// A message of theirs, posted or edited, to count as it is now.
    Learn(Written),
    /// A message of theirs that is not their own words (any more).
    Unlearn(Id),
    /// A message deleted, whoever wrote it, with its thread.
    Forget(Id),
    /// A conversation deleted.
    ForgetPlace(Id),
    /// A party's handle now (lowercase).
    Renamed { user: Id, handle: Box<str> },
}

/// One person's counts.
struct Counts {
    /// Each word's number, by its key, in order (for the words a beginning starts).
    keys: BTreeMap<Box<str>, Key>,
    /// The same, to look one up quickly.
    ids: HashMap<Box<str>, Key>,
    /// Each word's key, and the forms it was written in, by its number (an empty key: a number free for a new word).
    names: Vec<Box<str>>,
    forms: Vec<Vec<Form>>,
    /// The numbers of the words no message learned has any more, given again to new words.
    free: Vec<Key>,
    grams: BTreeMap<Gram, u32>,
    /// While it is first learned: the runs counted, gathered before they go into `grams` all at once.
    gathered: Option<Vec<Gram>>,
    /// Each conversation's number in `grams`.
    places: HashMap<Id, u32>,
    /// The messages learned, by id.
    learned: HashMap<Id, Learnt>,
    /// The same, by their moments: the oldest first.
    order: BTreeMap<Timestamp, Id>,
    /// The replies learned, by the first message of their thread.
    replies: HashMap<Id, HashSet<Id>>,
    /// How many words were learned.
    tokens: usize,
    /// How many words it learns at most: past them, the oldest messages are let go.
    limit: usize,
    /// The messages posted before this moment are not learned (the oldest were let go, or never read); 0: all are.
    oldest: Timestamp,
    /// How the person begins a sentence: with a capital, or not.
    starts: (u32, u32),
}

impl Counts {
    /// No counts yet, learning `limit` words at most.
    fn new(limit: usize) -> Self {
        let mut counts = Self {
            keys: BTreeMap::new(),
            ids: HashMap::new(),
            names: Vec::new(),
            forms: Vec::new(),
            free: Vec::new(),
            grams: BTreeMap::new(),
            gathered: None,
            places: HashMap::new(),
            learned: HashMap::new(),
            order: BTreeMap::new(),
            replies: HashMap::new(),
            tokens: 0,
            limit,
            oldest: 0,
            starts: (0, 0),
        };
        for special in [START_KEY, BREAK_KEY, NUMBER_KEY] {
            counts.intern(special, special);
        }
        counts
    }

    /// The counts of the messages `written` (each once, newest first, as `learn` reads them), the newest only if
    /// `newest` (the person wrote more), `limit` words at most.
    fn of(written: Vec<Written>, newest: bool, limit: usize) -> Self {
        let mut counts = Self { gathered: Some(Vec::new()), ..Self::new(limit) };
        let mut last = None;
        for message in written {
            counts.learn(&message);
            last = Some(message.at);
        }
        // (Sorted, then counted in one pass: much quicker than one by one into the tree.)
        let mut gathered = counts.gathered.take().unwrap_or_default();
        gathered.sort_unstable();
        let mut runs: Vec<(Gram, u32)> = Vec::new();
        for gram in gathered {
            match runs.last_mut() {
                Some((last, n)) if *last == gram => *n += 1,
                _ => runs.push((gram, 1)),
            }
        }
        counts.grams = runs.into_iter().collect();
        if newest {
            counts.oldest = last.unwrap_or(0);
        }
        counts.trim();
        counts
    }

    /// How much it holds, in counts: its runs counted, its words learned (a quarter of one each), and the words it
    /// knows (two each: a key kept thrice, and its forms).
    fn size(&self) -> usize {
        self.grams.len() + self.tokens / 4 + (self.names.len() - self.free.len()) * 2
    }

    /// Whether it knows the word of key `key`.
    fn knows(&self, key: &str) -> bool {
        self.ids.contains_key(key)
    }

    /// A word's number and its form's, made if new.
    fn intern(&mut self, key: &str, form: &str) -> (Key, u16) {
        let id = match self.ids.get(key) {
            Some(id) => *id,
            None => {
                let id = match self.free.pop() {
                    Some(id) => {
                        self.names[id as usize] = key.into();
                        id
                    }
                    None => {
                        self.names.push(key.into());
                        self.forms.push(Vec::new());
                        Key::try_from(self.names.len() - 1).unwrap_or(NONE - 1)
                    }
                };
                self.keys.insert(key.into(), id);
                self.ids.insert(key.into(), id);
                id
            }
        };
        let form = composed(form);
        let forms = &mut self.forms[id as usize];
        let index = match forms.iter().position(|f| *f.text == *form) {
            Some(index) => index,
            None if forms.len() < usize::from(u16::MAX) => {
                forms.push(Form { text: form.into(), ..Form::default() });
                forms.len() - 1
            }
            None => 0,
        };
        (id, u16::try_from(index).unwrap_or(0))
    }

    /// Lets go of the word `id`, which no message learned has any more: its number is free for a new word.
    fn free_word(&mut self, id: Key) {
        let name = std::mem::take(&mut self.names[id as usize]);
        self.keys.remove(&name);
        self.ids.remove(&name);
        self.forms[id as usize] = Vec::new();
        self.free.push(id);
    }

    fn place(&mut self, channel_id: Id) -> u32 {
        let next = u32::try_from(self.places.len() + 1).unwrap_or(u32::MAX);
        *self.places.entry(channel_id).or_insert(next)
    }

    /// Counts the message `message` (or counts it anew, as it is now), then lets go of the oldest past the limit.
    fn learn(&mut self, message: &Written) {
        let &Written { id, at, channel_id, thread_root: thread, ref text } = message;
        if at < self.oldest {
            return;
        }
        self.unlearn(id);
        let place = self.place(channel_id);
        let words: Box<[(Key, u16)]> = tokens(text)
            .into_iter()
            .map(|t| match t {
                Token::Start => (START, 0),
                Token::Break => (BREAK, 0),
                Token::Number => (NUMBER, 0),
                Token::Word(word) => self.intern(&key_of(word), word),
            })
            .collect();
        self.count(place, &words, true);
        self.tokens += words.len();
        if let Some(root) = thread {
            self.replies.entry(root).or_default().insert(id);
        }
        self.learned.insert(id, Learnt { at, place, thread, words });
        self.order.insert(at, id);
        // (While first learned, all at once at the end: the runs are not counted yet.)
        if self.gathered.is_none() {
            self.trim();
        }
    }

    /// Lets go of the oldest messages while the words learned are past the limit: the messages before the last let go
    /// are not learned from then on.
    fn trim(&mut self) {
        while self.tokens > self.limit {
            let Some((at, id)) = self.order.pop_first() else { break };
            if let Some(learnt) = self.learned.remove(&id) {
                self.uncount(id, learnt);
            }
            self.oldest = self.oldest.max(at + 1);
        }
    }

    /// Takes the message `id` out of the counts, and its thread's replies with it (a thread goes with its first
    /// message).
    fn forget(&mut self, id: Id) {
        self.unlearn(id);
        for reply in self.replies.remove(&id).unwrap_or_default() {
            self.unlearn(reply);
        }
    }

    /// Takes the message `id` alone out of the counts.
    fn unlearn(&mut self, id: Id) {
        if let Some(learnt) = self.learned.remove(&id) {
            self.order.remove(&learnt.at);
            self.uncount(id, learnt);
        }
    }

    /// Takes out of the counts the message `id`, just taken out of those learned.
    fn uncount(&mut self, id: Id, learnt: Learnt) {
        self.count(learnt.place, &learnt.words, false);
        self.tokens -= learnt.words.len();
        if let Some(root) = learnt.thread
            && let Some(replies) = self.replies.get_mut(&root)
        {
            replies.remove(&id);
            if replies.is_empty() {
                self.replies.remove(&root);
            }
        }
    }

    /// Takes every message of the conversation `channel_id` out of the counts (its threads' replies are in it too).
    fn forget_place(&mut self, channel_id: Id) {
        let Some(place) = self.places.get(&channel_id).copied() else { return };
        let gone: Vec<Id> = self.learned.iter().filter(|(_, l)| l.place == place).map(|(id, _)| *id).collect();
        for id in gone {
            self.unlearn(id);
        }
    }

    /// Takes in a change heard while it was learned.
    fn apply(&mut self, change: Change) {
        match change {
            Change::Learn(message) => self.learn(&message),
            Change::Unlearn(id) => self.unlearn(id),
            Change::Forget(id) => self.forget(id),
            Change::ForgetPlace(channel_id) => self.forget_place(channel_id),
            // (Seen by `Words::hold`, which knows the handles it was learned with.)
            Change::Renamed { .. } => {}
        }
    }

    /// Adds one to the run `gram`'s count, or takes one out; answers whether that took its count to nothing.
    fn change(&mut self, gram: Gram, add: bool) -> bool {
        if let Some(gathered) = &mut self.gathered {
            // (Each message is learned once then: nothing is taken out.)
            if add {
                gathered.push(gram);
            }
            return false;
        }
        if add {
            *self.grams.entry(gram).or_insert(0) += 1;
            return false;
        }
        let Some(n) = self.grams.get_mut(&gram) else { return false };
        *n -= 1;
        if *n == 0 {
            self.grams.remove(&gram);
            return true;
        }
        false
    }

    /// Adds (or takes out) the runs of `words`, learned in `place`; taken out, the words no message learned has any
    /// more are let go.
    fn count(&mut self, place: u32, words: &[(Key, u16)], add: bool) {
        let step = |n: &mut u32| if add { *n += 1 } else { *n = n.saturating_sub(1) };
        let mut emptied = Vec::new();
        for i in 1..words.len() {
            let (word, form) = words[i];
            if word == START || word == BREAK {
                continue;
            }
            // (No run reaches across a break.)
            let before = words[i - 1].0;
            let further = if i >= 2 && before != START && before != BREAK && words[i - 2].0 != BREAK { words[i - 2].0 } else { NONE };
            for at in [0, place] {
                // (Every word is counted alone everywhere: once that count is gone, no message learned has it.)
                if self.change((at, NONE, NONE, word), add) && at == 0 {
                    emptied.push(word);
                }
                if before != BREAK {
                    self.change((at, NONE, before, word), add);
                }
                if further != NONE {
                    self.change((at, further, before, word), add);
                }
            }
            if word == NUMBER {
                continue;
            }
            let Some(form) = self.forms[word as usize].get_mut(usize::from(form)) else { continue };
            if before == START {
                step(&mut form.at_start);
                match form.text.chars().next() {
                    Some(c) if c.is_uppercase() => step(&mut self.starts.0),
                    Some(c) if c.is_lowercase() => step(&mut self.starts.1),
                    _ => {}
                }
            } else {
                step(&mut form.elsewhere);
            }
        }
        for word in emptied {
            if word >= FIRST_WORD {
                self.free_word(word);
            }
        }
    }

    /// The words that followed `before` (the two words before, `NONE` for a shorter run) in `place`, starting with
    /// `beginning`, with their counts.
    fn followers<'a>(&'a self, place: u32, before: (Key, Key), beginning: &str, found: &mut HashMap<&'a str, u32>) {
        let mut take = |word: Key, n: u32| {
            if word >= FIRST_WORD {
                *found.entry(&*self.names[word as usize]).or_insert(0) += n;
            }
        };
        if before == (NONE, NONE) {
            // (Every word: those the beginning starts, found in order.)
            let from = Bound::Included(beginning);
            for (key, word) in self.keys.range::<str, _>((from, Bound::Unbounded)) {
                if !key.starts_with(beginning) {
                    break;
                }
                if let Some(n) = self.grams.get(&(place, NONE, NONE, *word)) {
                    take(*word, *n);
                }
            }
            return;
        }
        let range = (place, before.0, before.1, 0)..=(place, before.0, before.1, NONE);
        for ((_, _, _, word), n) in self.grams.range(range) {
            if self.names[*word as usize].starts_with(beginning) {
                take(*word, *n);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The next word.

/// A text read at a request, as words, with each one's key (made once).
struct Read<'a> {
    tokens: Vec<Token<'a>>,
    keys: Vec<Cow<'static, str>>,
}

impl<'a> Read<'a> {
    fn of(text: &'a str) -> Self {
        let tokens = tokens(text);
        let keys = tokens.iter().map(|t| token_key(*t)).collect();
        Self { tokens, keys }
    }
}

/// What a request asks, read into words before the counts are reached: what the box holds (without the word under
/// way), the word under way as typed (empty: none), whether a word after the text needs a space before it, and the
/// person's other drafts in the place and elsewhere.
struct Asked<'a> {
    written: Read<'a>,
    beginning: String,
    space: bool,
    here: Vec<Read<'a>>,
    elsewhere: Vec<Read<'a>>,
}

impl<'a> Asked<'a> {
    /// What is asked after `text`, with the drafts `here` and `elsewhere`; none when nothing can be suggested (a number
    /// under way).
    fn new(text: &'a str, here: &'a [String], elsewhere: &'a [String]) -> Option<Self> {
        let mut written = Read::of(text);
        // The word under way: the last, when the text ends in it (or in what joins it to more, or an `@` begun).
        let last_end = match written.tokens.last() {
            Some(Token::Word(w)) => Some((w.as_ptr() as usize - text.as_ptr() as usize + w.len(), *w)),
            _ => None,
        };
        let beginning = match (last_end, text.chars().last()) {
            (Some((end, word)), _) if end == text.len() => Some(word.to_owned()),
            (Some((end, word)), Some(c)) if end + c.len_utf8() == text.len() && JOINERS.contains(&c) && c != '.' => {
                Some(format!("{word}{c}"))
            }
            (_, Some('@')) if text[..text.len() - 1].chars().last().is_none_or(|c| !c.is_alphanumeric()) => {
                return Some(Self::with(written, "@".to_owned(), false, here, elsewhere));
            }
            // (A number under way: nothing.)
            (_, Some(c)) if in_word(c) => return None,
            _ => None,
        };
        if let Some(beginning) = beginning {
            written.tokens.pop();
            written.keys.pop();
            return Some(Self::with(written, beginning, false, here, elsewhere));
        }
        let space = text.chars().last().is_some_and(|c| !c.is_whitespace() && !OPENERS.contains(&c));
        Some(Self::with(written, String::new(), space, here, elsewhere))
    }

    fn with(written: Read<'a>, beginning: String, space: bool, here: &'a [String], elsewhere: &'a [String]) -> Self {
        Self {
            written,
            beginning,
            space,
            here: here.iter().map(|d| Read::of(d)).collect(),
            elsewhere: elsewhere.iter().map(|d| Read::of(d)).collect(),
        }
    }

    /// The texts counted at `level`: the box and the place's drafts, and everywhere the others too.
    fn texts(&self, level: Level) -> impl Iterator<Item = &Read<'a>> {
        let others = if level == Level::Everywhere { &self.elsewhere[..] } else { &[] };
        std::iter::once(&self.written).chain(&self.here).chain(others)
    }
}

/// Where a word is looked for: in the place, or everywhere.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Here,
    Everywhere,
}

/// The two words before, as keys (none for a shorter run, or none known: after a break).
type Before<'a> = (Option<&'a str>, Option<&'a str>);

/// What is suggested for `asked`, written in the conversation `channel_id`, from `counts`: the likeliest words first,
/// `SUGGESTED` at most (none: nothing).
fn answer(counts: &Counts, channel_id: Id, asked: &Asked<'_>) -> Vec<SuggestedWord> {
    let place = counts.places.get(&channel_id).copied();
    let keys = &asked.written.keys;
    let before = keys.last().map_or(START_KEY, |k| &**k);
    let further = keys.len().checked_sub(2).map(|i| &*keys[i]).filter(|f| *f != BREAK_KEY && before != START_KEY);
    // (After a break, nothing written before counts.)
    let around: Before<'_> = if before == BREAK_KEY { (None, None) } else { (further, Some(before)) };
    let typed = key_of(&asked.beginning);
    // (One more than shown when a word is under way: the word typed whole, if it is among them, is none of them.)
    let words = ranked(counts, place, asked, around, &typed, if typed.is_empty() { SUGGESTED } else { SUGGESTED + 1 });
    let Some(first) = words.first() else { return Vec::new() };
    if !typed.is_empty() && *first == typed {
        // The word is written whole: the next ones, after a space.
        let further = around.1.filter(|b| *b != START_KEY);
        return ranked(counts, place, asked, (further, Some(first.as_str())), "", SUGGESTED)
            .into_iter()
            .map(|next| {
                let word = form_of(counts, asked, &next, false);
                SuggestedWord { rest: format!(" {word}"), word }
            })
            .collect();
    }
    let at_start = before == START_KEY;
    if typed.is_empty() {
        return words
            .into_iter()
            .map(|key| {
                let word = form_of(counts, asked, &key, at_start);
                SuggestedWord { rest: if asked.space { format!(" {word}") } else { word.clone() }, word }
            })
            .collect();
    }
    // (The rest of each word, after what is typed as typed; in capitals if it is begun in capitals. The word typed whole
    // is no choice: it is there already.)
    let typed_chars = composed(&asked.beginning).chars().count();
    let shout = shouted(&asked.beginning);
    words
        .into_iter()
        .filter(|key| *key != typed)
        .take(SUGGESTED)
        .map(|key| {
            let form = form_of(counts, asked, &key, at_start);
            let rest: String = form.chars().skip(typed_chars).collect();
            let rest = if shout { rest.to_uppercase() } else { rest };
            SuggestedWord { word: format!("{}{rest}", asked.beginning), rest }
        })
        .collect()
}

/// Whether a word is begun in capitals: two letters or more, every one a capital.
fn shouted(word: &str) -> bool {
    let mut letters = 0;
    for c in word.chars().filter(|c| c.is_alphabetic()) {
        if !c.is_uppercase() {
            return false;
        }
        letters += 1;
    }
    letters >= 2
}

/// The likeliest words after `before` starting with `beginning` (keys), `most` at most: the longest run first, the place
/// before everywhere at each length, a word alone only when something of it is typed; each run and place adds the words
/// the ones before did not find, the most counted first (of equal counts, the first in alphabetical order).
fn ranked(
    counts: &Counts,
    place: Option<u32>,
    asked: &Asked<'_>,
    before: Before<'_>,
    beginning: &str,
    most: usize,
) -> Vec<String> {
    let runs: [Option<Before<'_>>; 3] = [
        before.0.is_some().then_some(before),
        before.1.is_some().then_some((None, before.1)),
        (!beginning.is_empty()).then_some((None, None)),
    ];
    let mut words: Vec<String> = Vec::new();
    for run in runs.into_iter().flatten() {
        for level in [Level::Here, Level::Everywhere] {
            if words.len() == most {
                return words;
            }
            let mut found = HashMap::new();
            let at = match level {
                Level::Here => place,
                Level::Everywhere => Some(0),
            };
            if let Some(at) = at
                && let Some(ids) = ids_of(counts, run)
            {
                counts.followers(at, ids, beginning, &mut found);
            }
            for read in asked.texts(level) {
                followers_in(read, run, beginning, &mut found);
            }
            let mut found: Vec<(&str, u32)> =
                found.into_iter().filter(|(w, _)| !words.iter().any(|k| k.as_str() == *w)).collect();
            // Only the few wanted are put in order: with one letter typed, thousands may match.
            let order = |a: &(&str, u32), b: &(&str, u32)| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0));
            let wanted = most - words.len();
            if found.len() > wanted {
                found.select_nth_unstable_by(wanted, order);
                found.truncate(wanted);
            }
            found.sort_unstable_by(order);
            words.extend(found.into_iter().map(|(word, _)| word.to_owned()));
        }
    }
    words
}

/// The numbers of the words before, as the counts know them (none if one of them is unknown there).
fn ids_of(counts: &Counts, before: Before<'_>) -> Option<(Key, Key)> {
    let id = |word: Option<&str>| match word {
        None => Some(NONE),
        Some(word) => counts.ids.get(word).copied(),
    };
    Some((id(before.0)?, id(before.1)?))
}

/// Counts, in `read`, the words that followed `before` starting with `beginning`.
fn followers_in<'a>(read: &'a Read<'_>, before: Before<'_>, beginning: &str, found: &mut HashMap<&'a str, u32>) {
    let keys = &read.keys;
    for i in 1..keys.len() {
        if !matches!(read.tokens[i], Token::Word(_)) || !keys[i].starts_with(beginning) {
            continue;
        }
        let matches = match before {
            (None, None) => true,
            (None, Some(b)) => keys[i - 1] == b,
            (Some(f), Some(b)) => keys[i - 1] == b && b != START_KEY && i >= 2 && keys[i - 2] == f,
            (Some(_), None) => false,
        };
        if matches {
            *found.entry(&*keys[i]).or_insert(0) += 1;
        }
    }
}

/// How the word `key` is written, at a sentence's start or elsewhere: its form written there most (of equal counts,
/// the first in alphabetical order). One never written there takes the capital a start has, as this person begins
/// sentences; or, written with one only at a start, loses it, if the person writes it in lowercase somewhere (a single
/// capital, `I`, and a name, never written in lowercase, keep theirs).
fn form_of(counts: &Counts, asked: &Asked<'_>, key: &str, at_start: bool) -> String {
    let mut forms: BTreeMap<Cow<'_, str>, (u32, u32)> = BTreeMap::new();
    let mut starts = counts.starts;
    if let Some(id) = counts.ids.get(key) {
        for form in &counts.forms[*id as usize] {
            let counted = forms.entry(Cow::Borrowed(&*form.text)).or_default();
            counted.0 += form.at_start;
            counted.1 += form.elsewhere;
        }
    }
    for read in asked.texts(Level::Everywhere) {
        for i in 1..read.tokens.len() {
            let Token::Word(word) = read.tokens[i] else { continue };
            let first = read.tokens[i - 1] == Token::Start;
            if first {
                match word.chars().next() {
                    Some(c) if c.is_uppercase() => starts.0 += 1,
                    Some(c) if c.is_lowercase() => starts.1 += 1,
                    _ => {}
                }
            }
            if read.keys[i] == key {
                let counted = forms.entry(composed(word)).or_default();
                if first { counted.0 += 1 } else { counted.1 += 1 }
            }
        }
    }
    // A form's count where the word stands (a sentence's start, or within it), then elsewhere.
    type Count = fn(&(u32, u32)) -> u32;
    let pick = |there: Count| {
        forms.iter().filter(|(_, n)| there(n) > 0).max_by(|a, b| there(a.1).cmp(&there(b.1)).then_with(|| b.0.cmp(a.0)))
    };
    let (here, other): (Count, Count) = if at_start { (|n| n.0, |n| n.1) } else { (|n| n.1, |n| n.0) };
    if let Some((form, _)) = pick(here) {
        return form.to_string();
    }
    let Some((form, _)) = pick(other) else { return key.to_owned() };
    let mut chars = form.chars();
    let Some(first) = chars.next() else { return form.to_string() };
    let rest = chars.as_str();
    let lowercase_somewhere = forms.keys().any(|f| f.chars().next().is_some_and(char::is_lowercase));
    if at_start && first.is_lowercase() && starts.0 > starts.1 {
        format!("{}{rest}", first.to_uppercase())
    } else if !at_start && first.is_uppercase() && !rest.is_empty() && !rest.chars().any(char::is_uppercase) && lowercase_somewhere {
        format!("{}{rest}", first.to_lowercase())
    } else {
        form.to_string()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Everyone's counts, in memory.

/// A person's counts held, and when they were last asked for.
struct Held {
    counts: Counts,
    used: Instant,
}

/// One workspace's people's counts: those held, those being learned (with the changes heard meanwhile), those that
/// found no room lately (and when), each party's handle as last known (lowercase), and how much is learned.
#[derive(Default)]
struct Space {
    held: HashMap<Id, Held>,
    learning: HashMap<Id, Vec<Change>>,
    refused: HashMap<Id, Instant>,
    handles: HashMap<Id, Box<str>>,
    limits: Limits,
}

/// The counts held in memory for every workspace of the installation (see the module), under one budget: `HELD_GRAMS`
/// counts together.
struct Learned {
    /// Each workspace's, by its `Live`'s number.
    spaces: HashMap<u64, Space>,
    budget: usize,
}

/// The installation's counts.
static LEARNED: LazyLock<Mutex<Learned>> = LazyLock::new(|| Mutex::new(Learned::new(HELD_GRAMS)));

/// Reads or changes the counts of the workspace whose `Live` is numbered `space`.
pub fn reach<T>(space: u64, change: impl FnOnce(&mut Words<'_>) -> T) -> T {
    let mut learned = LEARNED.lock().unwrap_or_else(PoisonError::into_inner);
    change(&mut learned.space(space))
}

impl Learned {
    /// No counts yet, `budget` at most.
    fn new(budget: usize) -> Self {
        Self { spaces: HashMap::new(), budget }
    }

    /// The counts of the workspace numbered `space`.
    fn space(&mut self, space: u64) -> Words<'_> {
        self.spaces.entry(space).or_default();
        Words { learned: self, space }
    }

    /// How many counts are held, in every workspace.
    fn total(&self) -> usize {
        self.spaces.values().flat_map(|s| s.held.values()).map(|h| h.counts.size()).sum()
    }

    /// Makes room for `needed` more counts, letting go of those not in use, the least lately used first; answers
    /// whether there is room now (never by letting go of counts in use).
    fn make_room(&mut self, needed: usize) -> bool {
        let mut total = self.total();
        while total + needed > self.budget {
            let idle = self
                .spaces
                .iter()
                .flat_map(|(space, s)| s.held.iter().map(move |(user, h)| (*space, *user, h.used)))
                .filter(|(_, _, used)| used.elapsed() >= IN_USE)
                .min_by_key(|(_, _, used)| *used);
            let Some((space, user, _)) = idle else { return false };
            if let Some(gone) = self.spaces.get_mut(&space).and_then(|s| s.held.remove(&user)) {
                total -= gone.counts.size();
            }
        }
        true
    }
}

/// One workspace's people's counts, as its `Live` reaches them (`Live::words`).
pub struct Words<'a> {
    learned: &'a mut Learned,
    space: u64,
}

impl Words<'_> {
    fn here(&mut self) -> &mut Space {
        self.learned.spaces.entry(self.space).or_default()
    }

    /// Whether `user`'s counts are to be learned by the request asking: not if they are held, being learned, or found
    /// no room a moment ago (nothing is suggested then). If they are, they count as being learned from now on, and
    /// the limits to learn them with are given.
    fn begin(&mut self, user: Id) -> Option<Limits> {
        let space = self.here();
        if space.held.contains_key(&user) || space.learning.contains_key(&user) {
            return None;
        }
        if space.refused.get(&user).is_some_and(|at| at.elapsed() < RETRY) {
            return None;
        }
        space.refused.remove(&user);
        space.learning.insert(user, Vec::new());
        Some(space.limits)
    }

    /// Holds `user`'s counts, just learned with the parties' `handles` of then, once the changes heard meanwhile are
    /// taken in; if there is no room for them, they are not held (tried again after `RETRY`).
    fn hold(&mut self, user: Id, mut counts: Counts, handles: &HashMap<Id, String>) {
        let space = self.here();
        // (Let go meanwhile, as the person turned them off: not held.)
        let Some(changes) = space.learning.remove(&user) else { return };
        for (id, handle) in handles {
            space.handles.entry(*id).or_insert_with(|| handle.to_lowercase().into());
        }
        for change in changes {
            if let Change::Renamed { user: renamed, handle } = &change
                && let Some(old) = handles.get(renamed).map(|h| h.to_lowercase())
                && *old != **handle
                && counts.knows(&format!("@{old}"))
            {
                // (A party renamed while they were learned, whom they mention: learned again at the next request.)
                return;
            }
            counts.apply(change);
        }
        let size = counts.size();
        if !self.learned.make_room(size) {
            self.here().refused.insert(user, Instant::now());
            return;
        }
        self.here().held.insert(user, Held { counts, used: Instant::now() });
    }

    /// Learning `user`'s counts ended before they were held: another request will try again.
    fn given_up(&mut self, user: Id) {
        self.here().learning.remove(&user);
    }

    /// Lets go of `user`'s counts, and of those being learned.
    pub fn let_go(&mut self, user: Id) {
        let space = self.here();
        space.held.remove(&user);
        space.learning.remove(&user);
        space.refused.remove(&user);
    }

    /// Takes in a change `Live` sends: a message posted, edited or deleted, a party joining or changed.
    pub fn heard(&mut self, event: &Event) {
        match event {
            Event::MessagePosted { message, .. } | Event::MessageEdited(message) => {
                let user = message.author_id;
                let change = if own_words(message) {
                    let text = said(&message.body, message.attachments.iter().filter_map(|a| a.transcript.as_deref()));
                    Change::Learn(Written {
                        id: message.id,
                        at: message.created_at,
                        channel_id: message.channel_id,
                        thread_root: message.thread_root,
                        text,
                    })
                } else {
                    Change::Unlearn(message.id)
                };
                let space = self.here();
                if let Some(changes) = space.learning.get_mut(&user) {
                    changes.push(change);
                    return;
                }
                let Some(held) = space.held.get_mut(&user) else { return };
                held.counts.apply(change);
                // (Grown past the budget, with no counts out of use to let go: these go, and are tried again later.)
                if !self.learned.make_room(0) {
                    self.here().held.remove(&user);
                }
            }
            Event::MessageDeleted { id, .. } => {
                let space = self.here();
                for changes in space.learning.values_mut() {
                    changes.push(Change::Forget(*id));
                }
                for held in space.held.values_mut() {
                    held.counts.forget(*id);
                }
            }
            Event::UserJoined(user) => {
                self.here().handles.insert(user.id, user.username.to_lowercase().into());
            }
            Event::UserUpdated(user) => {
                let handle: Box<str> = user.username.to_lowercase().into();
                let space = self.here();
                for changes in space.learning.values_mut() {
                    changes.push(Change::Renamed { user: user.id, handle: handle.clone() });
                }
                // The counts that mention the party by the handle it had: let go, and learned again with the one it
                // has now at the next request.
                if let Some(old) = space.handles.insert(user.id, handle.clone())
                    && old != handle
                {
                    let mention = format!("@{old}");
                    space.held.retain(|_, held| !held.counts.knows(&mention));
                }
            }
            _ => {}
        }
    }

    /// The conversation `channel_id` was deleted, with its messages.
    pub fn forget_place(&mut self, channel_id: Id) {
        let space = self.here();
        for changes in space.learning.values_mut() {
            changes.push(Change::ForgetPlace(channel_id));
        }
        for held in space.held.values_mut() {
            held.counts.forget_place(channel_id);
        }
    }

    /// What is suggested to `user` for `asked`, in the conversation `channel_id`, the likeliest first (none: nothing).
    fn suggest(&mut self, user: Id, channel_id: Id, asked: &Asked<'_>) -> Vec<SuggestedWord> {
        let Some(held) = self.here().held.get_mut(&user) else { return Vec::new() };
        held.used = Instant::now();
        answer(&held.counts, channel_id, asked)
    }

    /// Lowers how much is learned of each person in this workspace (for tests).
    #[cfg(test)]
    fn set_limits(&mut self, limits: Limits) {
        self.here().limits = limits;
    }
}

#[cfg(test)]
mod tests;
