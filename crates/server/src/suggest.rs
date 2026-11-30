//! Suggestions in the message box: as someone writes, grey words after the caret say what their next word may be, or
//! the rest of the word under way, taken with Tab (or →), or a tap on them. No model writes them: they are counted from
//! the person's own words, on the server, and the same words always give the same suggestion. They are on for everyone;
//! each person may turn them off for themselves (their settings, Suggestions). An agent has none.
//!
//! - **What they learn from:** what the person wrote themselves: their messages, with their voice messages'
//!   transcripts, never an agent's, nor one an agent wrote in their name, nor a card (a push, a pull request, a notice
//!   of Polybius's); their drafts not sent yet, in every place; and what the box holds. Of a text, its words: code,
//!   links and quoted lines are not, and a number is counted as one (it is never suggested).
//! - **How:** the person's words are counted in runs of one, two and three (n-grams), in each place (a conversation,
//!   its threads with it) and everywhere. The next word is the one that most often followed the last two written,
//!   else the last one; a word under way is finished as the words it begins most often went on, then as the most
//!   frequent of them. At each length the place comes first, then everywhere the person wrote; equal counts go to the
//!   first in alphabetical order. A word written whole (it is the likeliest) is followed by the next one, after a
//!   space. A word shows as the person writes it most: its capitals, at a sentence's start and elsewhere.
//! - **Kept:** in memory (`Learned`, which `Live` holds), each person's counts learned from the database when first
//!   needed (their newest messages, `LEARN_TOKENS` words at most), then kept current from every message posted, edited
//!   or deleted that `Live` sends (`Learned::heard`); the drafts and the box are read as they are at each request. The
//!   counts held for all stay under `HELD_GRAMS`: those used least lately are let go, and learned again when needed.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Bound,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{EditSuggestions, Event, Id, Message, SuggestFor, Suggestion, Suggestions, words::words};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, set_setting, setting},
    error::{ApiError, ApiResult},
};

/// The setting that says someone turned them off for themselves.
fn off_key(user: Id) -> String {
    format!("suggestions_off:{user}")
}

/// The longest text taken from the box, in characters (its end).
const MAX_TEXT: usize = 4000;
/// How much of each draft is read, in characters (its end).
const MAX_DRAFT: usize = 4000;
/// How many of a person's words are learned from their messages at most: the newest.
const LEARN_TOKENS: usize = 200_000;
/// How many counts the people's suggestions hold in memory together, at most (each a few tens of bytes).
const HELD_GRAMS: usize = 1_500_000;
/// How many messages are read at a time while learning.
const BATCH: i64 = 2_000;

/// Whether the person `user` turned them off for themselves.
async fn off_for(db: &Db, user: Id) -> bool {
    setting(db, &off_key(user)).await.ok().flatten().as_deref() == Some("1")
}

/// `GET /api/suggestions`: whether the person asking turned them off.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Suggestions>> {
    Ok(Json(Suggestions { off_for_me: off_for(&state.db, me.id).await }))
}

/// `PUT /api/suggestions`: the person turns them off for themselves, or on again.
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
    Ok(Json(Suggestions { off_for_me: off_for(&state.db, me.id).await }))
}

/// `POST /api/channels/{id}/suggest`: how what the person is writing there may go on (empty: nothing to suggest).
pub async fn suggest(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<SuggestFor>,
) -> ApiResult<Json<Suggestion>> {
    let nothing = || Ok(Json(Suggestion::default()));
    if me.is_agent {
        return nothing();
    }
    let channel = crate::chat::accessible_channel(&state.db, id, &me).await?;
    if off_for(&state.db, me.id).await {
        return nothing();
    }
    ready(&state, me.id).await?;
    // The drafts: those of this conversation (its other threads) count as the place's, the others as elsewhere; the
    // one being written here is the box.
    let mut here = Vec::new();
    let mut elsewhere = Vec::new();
    for ((_, channel_id, thread_root), body) in state.live.drafts(|d| d.written_by(me.id)) {
        if channel_id == channel.id && thread_root == form.thread_root {
            continue;
        }
        let body = tail(&body, MAX_DRAFT);
        if channel_id == channel.id { here.push(body) } else { elsewhere.push(body) }
    }
    let text = tail(&form.text, MAX_TEXT);
    let text = state.live.words(|w| w.suggest(me.id, channel.id, &text, &here, &elsewhere));
    Ok(Json(Suggestion { text }))
}

/// Makes sure the person's counts are held, learning them if they are not (unless another request is learning them
/// meanwhile: nothing is suggested until they are).
async fn ready(state: &AppState, user: Id) -> ApiResult<()> {
    let Some(ticket) = state.live.words(|w| w.ticket(user)) else { return Ok(()) };
    let state = state.clone();
    // (In a task of its own: a request given up meanwhile leaves no one learning them for ever.)
    let learned = tokio::spawn(async move {
        let learned = match learn(&state.db, user).await {
            Ok((written, newest)) => {
                tokio::task::spawn_blocking(move || Model::of(written, newest)).await.map_err(|_| ApiError::Internal)
            }
            Err(e) => Err(e),
        };
        state.live.words(|w| match learned {
            Ok(model) => {
                w.hold(user, model, ticket);
                Ok(())
            }
            Err(e) => {
                w.given_up(user);
                Err(e)
            }
        })
    });
    learned.await.unwrap_or(Err(ApiError::Internal))
}

/// The end of `text`, `max` characters at most.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// What is learned from.

/// A message the person wrote, as learned: its id, its place, its thread, and its words.
pub struct Written {
    id: Id,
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
        out.push_str(transcript);
    }
    out
}

/// The person's own messages, newest first, up to `LEARN_TOKENS` words, as `Live` would tell them (mentions shown).
/// Answers whether they are the newest only (the person wrote more).
async fn learn(db: &Db, user: Id) -> ApiResult<(Vec<Written>, bool)> {
    let handles = crate::mentions::handles(db).await;
    let mut written = Vec::new();
    let mut words = 0;
    let mut before = Id::MAX;
    loop {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                "SELECT m.id, m.channel_id, m.thread_root, m.body FROM messages m
                 WHERE m.author_id = ?1 AND m.id < ?2 AND m.push IS NULL AND m.via_agent IS NULL
                   AND NOT EXISTS (SELECT 1 FROM pull_requests p WHERE p.message_id = m.id)
                 ORDER BY m.id DESC LIMIT ?3",
                (user, before, BATCH),
            )
            .await?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().await? {
            batch.push(Written { id: row.get(0)?, channel_id: row.get(1)?, thread_root: row.get(2)?, text: row.get(3)? });
        }
        drop(rows);
        let Some(last) = batch.last().map(|w| w.id) else { break };
        let mut transcripts: HashMap<Id, Vec<String>> = HashMap::new();
        let mut rows = conn
            .query(
                "SELECT a.message_id, a.transcript FROM attachments a JOIN messages m ON m.id = a.message_id
                 WHERE m.author_id = ?1 AND m.id < ?2 AND m.id >= ?3 AND a.transcript IS NOT NULL",
                (user, before, last),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            transcripts.entry(row.get(0)?).or_default().push(row.get(1)?);
        }
        drop(rows);
        drop(conn);
        let full = batch.len() == usize::try_from(BATCH).unwrap_or(usize::MAX);
        for mut message in batch {
            if message.text.contains("<@") {
                message.text = crate::mentions::shown(&message.text, &handles);
            }
            let heard = transcripts.remove(&message.id).unwrap_or_default();
            message.text = said(&message.text, heard.iter().map(String::as_str));
            words += message.text.split_whitespace().count();
            written.push(message);
            if words >= LEARN_TOKENS {
                return Ok((written, true));
            }
        }
        if !full {
            break;
        }
        before = last;
    }
    Ok((written, false))
}

// ---------------------------------------------------------------------------------------------------------------------
// Words.

/// What a text is made of, as counted: a sentence's start, a number, or a word (as written).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Start,
    Number,
    Word(&'a str),
}

/// What joins two parts of a word when it stands between letters or digits (`don't`, `e-mail`, `v1.2`).
const JOINERS: [char; 5] = ['\'', '’', '-', '_', '.'];
/// What ends a sentence.
const ENDS: [char; 7] = ['.', '!', '?', '…', '。', '！', '？'];
/// What a word may follow with no space before it.
const OPENERS: [char; 10] = ['(', '[', '{', '"', '\'', '«', '“', '‘', '¿', '¡'];

/// A text's words, each sentence begun by a start (a text begins with one). A line's end ends a sentence; code
/// (between backticks), links and quoted lines (`>`) are not words, and break the sentence where they stand.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map_or(text.len(), |(at, _)| *at);
    let alnum = |i: usize| chars.get(i).is_some_and(|(_, c)| c.is_alphanumeric());
    let mut out = vec![Token::Start];
    let start = |out: &mut Vec<Token<'_>>| {
        if out.last() != Some(&Token::Start) {
            out.push(Token::Start);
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
            start(&mut out);
            continue;
        }
        if c.is_alphanumeric() || (c == '@' && alnum(i + 1)) {
            let lower = rest.get(..8).unwrap_or(rest).to_lowercase();
            let link = lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.");
            let mut j = i + 1;
            while j < chars.len() {
                let d = chars[j].1;
                if d.is_alphanumeric() {
                    j += 1;
                } else if JOINERS.contains(&d) && alnum(j + 1) {
                    j += 2;
                } else {
                    break;
                }
            }
            if link || text[at(j)..].starts_with("://") {
                while i < chars.len() && !chars[i].1.is_whitespace() {
                    i += 1;
                }
                start(&mut out);
                continue;
            }
            let word = &text[at(i)..at(j)];
            out.push(if word.chars().any(char::is_alphabetic) { Token::Word(word) } else { Token::Number });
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

/// A word's key: in lowercase, with one apostrophe.
fn key_of(word: &str) -> String {
    word.to_lowercase().replace('’', "'")
}

/// The keys of a sentence's start and of a number (no word has `<` in it).
const START_KEY: &str = "<s>";
const NUMBER_KEY: &str = "<n>";

fn token_key(token: Token<'_>) -> String {
    match token {
        Token::Start => START_KEY.to_owned(),
        Token::Number => NUMBER_KEY.to_owned(),
        Token::Word(word) => key_of(word),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// One person's counts.

/// A word's number in a person's counts.
type Key = u32;
const START: Key = 0;
const NUMBER: Key = 1;
/// No word: a shorter run.
const NONE: Key = u32::MAX;
/// A count's place (0: everywhere; else a conversation's number in the counts), the two words before (`NONE` for a
/// shorter run), and the word.
type Gram = (u32, Key, Key, Key);

/// One way a word is written, and how often, at a sentence's start and elsewhere.
#[derive(Clone, Debug, Default)]
struct Form {
    text: Box<str>,
    at_start: u32,
    elsewhere: u32,
}

/// What was learned of one message: its place, its thread, and its words (each a word and the form it had).
struct Learnt {
    place: u32,
    thread: Option<Id>,
    words: Box<[(Key, u16)]>,
}

/// One person's counts.
pub struct Model {
    /// Each word's number, by its key, in order (for the words a beginning starts).
    keys: BTreeMap<Box<str>, Key>,
    /// The same, to look one up quickly.
    ids: HashMap<Box<str>, Key>,
    /// Each word's key, and the forms it was written in, by its number.
    names: Vec<Box<str>>,
    forms: Vec<Vec<Form>>,
    grams: BTreeMap<Gram, u32>,
    /// While it is first learned: the runs counted, gathered before they go into `grams` all at once.
    gathered: Option<Vec<Gram>>,
    /// Each conversation's number in `grams`.
    places: HashMap<Id, u32>,
    learned: HashMap<Id, Learnt>,
    /// How many words were learned.
    tokens: usize,
    /// The oldest message learned, when the newest only were (0: all were).
    oldest: Id,
    /// How the person begins a sentence: with a capital, or not.
    starts: (u32, u32),
}

impl Default for Model {
    fn default() -> Self {
        let mut model = Self {
            keys: BTreeMap::new(),
            ids: HashMap::new(),
            names: Vec::new(),
            forms: Vec::new(),
            grams: BTreeMap::new(),
            gathered: None,
            places: HashMap::new(),
            learned: HashMap::new(),
            tokens: 0,
            oldest: 0,
            starts: (0, 0),
        };
        for special in [START_KEY, NUMBER_KEY] {
            model.intern(special, special);
        }
        model
    }
}

impl Model {
    /// The counts of the messages `written` (each once, newest first, as `learn` reads them), the newest only if
    /// `newest` (the person wrote more).
    fn of(written: Vec<Written>, newest: bool) -> Self {
        let mut model = Self { gathered: Some(Vec::new()), ..Self::default() };
        let mut last = None;
        for message in written {
            model.learn(message.id, message.channel_id, message.thread_root, &message.text);
            last = Some(message.id);
        }
        // (Sorted, then counted in one pass: much quicker than one by one into the tree.)
        let mut gathered = model.gathered.take().unwrap_or_default();
        gathered.sort_unstable();
        let mut runs: Vec<(Gram, u32)> = Vec::new();
        for gram in gathered {
            match runs.last_mut() {
                Some((last, n)) if *last == gram => *n += 1,
                _ => runs.push((gram, 1)),
            }
        }
        model.grams = runs.into_iter().collect();
        if newest {
            model.oldest = last.unwrap_or(0);
        }
        model
    }

    /// How much it holds, in counts (its words learned weigh a quarter of one each).
    fn size(&self) -> usize {
        self.grams.len() + self.tokens / 4
    }

    /// A word's number and its form's, made if new.
    fn intern(&mut self, key: &str, form: &str) -> (Key, u16) {
        let id = match self.ids.get(key) {
            Some(id) => *id,
            None => {
                let id = Key::try_from(self.names.len()).unwrap_or(NONE - 1);
                self.keys.insert(key.into(), id);
                self.ids.insert(key.into(), id);
                self.names.push(key.into());
                self.forms.push(Vec::new());
                id
            }
        };
        let forms = &mut self.forms[id as usize];
        let index = match forms.iter().position(|f| &*f.text == form) {
            Some(index) => index,
            None if forms.len() < usize::from(u16::MAX) => {
                forms.push(Form { text: form.into(), ..Form::default() });
                forms.len() - 1
            }
            None => 0,
        };
        (id, u16::try_from(index).unwrap_or(0))
    }

    fn place(&mut self, channel_id: Id) -> u32 {
        let next = u32::try_from(self.places.len() + 1).unwrap_or(u32::MAX);
        *self.places.entry(channel_id).or_insert(next)
    }

    /// Counts the message `id` (or counts it anew, as it is now).
    fn learn(&mut self, id: Id, channel_id: Id, thread: Option<Id>, text: &str) {
        if self.oldest != 0 && id < self.oldest {
            return;
        }
        self.unlearn(id);
        let place = self.place(channel_id);
        let words: Box<[(Key, u16)]> = tokens(text)
            .into_iter()
            .map(|t| match t {
                Token::Start => (START, 0),
                Token::Number => (NUMBER, 0),
                Token::Word(word) => self.intern(&key_of(word), word),
            })
            .collect();
        self.count(place, &words, true);
        self.tokens += words.len();
        self.learned.insert(id, Learnt { place, thread, words });
    }

    /// Takes the message `id` out of the counts, and its thread's replies with it (a thread goes with its first
    /// message).
    fn forget(&mut self, id: Id) {
        let replies: Vec<Id> = self.learned.iter().filter(|(_, l)| l.thread == Some(id)).map(|(id, _)| *id).collect();
        for gone in std::iter::once(id).chain(replies) {
            self.unlearn(gone);
        }
    }

    /// Takes the message `id` alone out of the counts.
    fn unlearn(&mut self, id: Id) {
        if let Some(learnt) = self.learned.remove(&id) {
            self.count(learnt.place, &learnt.words, false);
            self.tokens -= learnt.words.len();
        }
    }

    /// Takes every message of the conversation `channel_id` out of the counts.
    fn forget_place(&mut self, channel_id: Id) {
        let Some(place) = self.places.get(&channel_id).copied() else { return };
        let gone: Vec<Id> = self.learned.iter().filter(|(_, l)| l.place == place).map(|(id, _)| *id).collect();
        for id in gone {
            self.forget(id);
        }
    }

    /// Adds (or takes out) the runs of `words`, learned in `place`.
    fn count(&mut self, place: u32, words: &[(Key, u16)], add: bool) {
        let change = |grams: &mut BTreeMap<Gram, u32>, gathered: &mut Option<Vec<Gram>>, gram: Gram| {
            if let Some(gathered) = gathered {
                // (Each message is learned once then: nothing is taken out.)
                if add {
                    gathered.push(gram);
                }
            } else if add {
                *grams.entry(gram).or_insert(0) += 1;
            } else if let Some(n) = grams.get_mut(&gram) {
                *n -= 1;
                if *n == 0 {
                    grams.remove(&gram);
                }
            }
        };
        let step = |n: &mut u32| if add { *n += 1 } else { *n = n.saturating_sub(1) };
        for i in 1..words.len() {
            let (word, form) = words[i];
            if word == START {
                continue;
            }
            let before = words[i - 1].0;
            let further = if i >= 2 && before != START { words[i - 2].0 } else { NONE };
            for at in [0, place] {
                change(&mut self.grams, &mut self.gathered, (at, NONE, NONE, word));
                change(&mut self.grams, &mut self.gathered, (at, NONE, before, word));
                if further != NONE {
                    change(&mut self.grams, &mut self.gathered, (at, further, before, word));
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
    }

    /// The words that followed `before` (the two words before, `NONE` for a shorter run) in `place`, starting with
    /// `beginning`, with their counts.
    fn followers(&self, place: u32, before: (Key, Key), beginning: &str, found: &mut HashMap<String, u32>) {
        let mut take = |word: Key, n: u32| {
            if word != START && word != NUMBER {
                *found.entry(self.names[word as usize].to_string()).or_insert(0) += n;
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

/// What is read at a request besides the counts, as words: what the box holds (without the word under way), the
/// person's other drafts in the place, and their drafts elsewhere.
struct Around<'a> {
    written: &'a [Token<'a>],
    here: &'a [Vec<Token<'a>>],
    elsewhere: &'a [Vec<Token<'a>>],
}

impl<'a> Around<'a> {
    /// The texts counted at `level`: the box and the place's drafts, and everywhere the others too.
    fn texts(&self, level: Level) -> impl Iterator<Item = &'a [Token<'a>]> + use<'a> {
        let others = if level == Level::Everywhere { self.elsewhere } else { &[] };
        std::iter::once(self.written).chain(self.here.iter().map(Vec::as_slice)).chain(others.iter().map(Vec::as_slice))
    }
}

/// Where a word is looked for: in the place, or everywhere.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Here,
    Everywhere,
}

/// The two words before, as keys (none for a shorter run).
type Before<'a> = (Option<&'a str>, Option<&'a str>);

/// What is suggested after `text`, written in the conversation `channel_id`, from `model`, and the person's drafts in
/// the place (`here`) and elsewhere.
fn next_words(model: &Model, channel_id: Id, text: &str, here: &[Vec<Token<'_>>], elsewhere: &[Vec<Token<'_>>]) -> String {
    let place = model.places.get(&channel_id).copied();
    let all = tokens(text);
    // The word under way: the last, when the text ends in it (or in what joins it to more, or an `@` begun).
    let last_end = match all.last() {
        Some(Token::Word(w)) => Some((w.as_ptr() as usize - text.as_ptr() as usize + w.len(), *w)),
        _ => None,
    };
    let (written, beginning): (&[Token<'_>], String) = match (last_end, text.chars().last()) {
        (Some((end, word)), _) if end == text.len() => (&all[..all.len() - 1], word.to_owned()),
        (Some((end, word)), Some(c)) if end + c.len_utf8() == text.len() && JOINERS[..4].contains(&c) => {
            (&all[..all.len() - 1], format!("{word}{c}"))
        }
        (_, Some('@')) if text[..text.len() - 1].chars().last().is_none_or(|c| !c.is_alphanumeric()) => (&all[..], "@".to_owned()),
        // (A number under way: nothing.)
        (_, Some(c)) if c.is_alphanumeric() => return String::new(),
        _ => (&all[..], String::new()),
    };
    let around = &Around { written, here, elsewhere };
    let keys: Vec<String> = written.iter().rev().take(2).map(|t| token_key(*t)).collect();
    let before = keys.first().map(String::as_str).unwrap_or(START_KEY);
    let further = keys.get(1).map(String::as_str).filter(|_| before != START_KEY);
    let typed = key_of(&beginning);
    let Some(word) = best(model, place, around, (further, Some(before)), &typed) else { return String::new() };
    if !typed.is_empty() && word == typed {
        // The word is written whole: the next one, after a space.
        let further = Some(before).filter(|b| *b != START_KEY);
        let Some(next) = best(model, place, around, (further, Some(&word)), "") else { return String::new() };
        return format!(" {}", form_of(model, around, &next, false));
    }
    let form = form_of(model, around, &word, before == START_KEY);
    if typed.is_empty() {
        let space = text.chars().last().is_some_and(|c| !c.is_whitespace() && !OPENERS.contains(&c));
        return if space { format!(" {form}") } else { form };
    }
    // (The rest of the word, after what is typed as typed.)
    let typed_chars = beginning.chars().count();
    if form.chars().count() <= typed_chars {
        return String::new();
    }
    form.chars().skip(typed_chars).collect()
}

/// The likeliest word after `before` starting with `beginning` (lowercase): the longest run first, the place before
/// everywhere at each length, a word alone only when something of it is typed.
fn best(model: &Model, place: Option<u32>, around: &Around<'_>, before: Before<'_>, beginning: &str) -> Option<String> {
    let runs: [Option<Before<'_>>; 3] = [
        before.0.is_some().then_some(before),
        Some((None, before.1)),
        (!beginning.is_empty()).then_some((None, None)),
    ];
    for run in runs.into_iter().flatten() {
        for level in [Level::Here, Level::Everywhere] {
            let mut found = HashMap::new();
            let at = match level {
                Level::Here => place,
                Level::Everywhere => Some(0),
            };
            if let Some(at) = at
                && let Some(ids) = ids_of(model, run)
            {
                model.followers(at, ids, beginning, &mut found);
            }
            for words in around.texts(level) {
                followers_in(words, run, beginning, &mut found);
            }
            // (The most counted; of equal counts, the first in alphabetical order.)
            if let Some((word, _)) = found.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))) {
                return Some(word);
            }
        }
    }
    None
}

/// The numbers of the words before, as the counts know them (none if one of them is unknown there).
fn ids_of(model: &Model, before: Before<'_>) -> Option<(Key, Key)> {
    let id = |word: Option<&str>| match word {
        None => Some(NONE),
        Some(word) => model.ids.get(word).copied(),
    };
    Some((id(before.0)?, id(before.1)?))
}

/// Counts, in `words`, the words that followed `before` starting with `beginning`.
fn followers_in(words: &[Token<'_>], before: Before<'_>, beginning: &str, found: &mut HashMap<String, u32>) {
    for i in 1..words.len() {
        let Token::Word(word) = words[i] else { continue };
        let previous = token_key(words[i - 1]);
        let matches = match before {
            (None, None) => true,
            (None, Some(b)) => previous == b,
            (Some(f), Some(b)) => previous == b && b != START_KEY && i >= 2 && token_key(words[i - 2]) == f,
            (Some(_), None) => false,
        };
        let key = key_of(word);
        if matches && key.starts_with(beginning) {
            *found.entry(key).or_insert(0) += 1;
        }
    }
}

/// How the word `key` is written, at a sentence's start or elsewhere: its form written there most (of equal counts,
/// the first in alphabetical order); one never written there takes the capital a start has, or loses the one it had
/// only there.
fn form_of(model: &Model, around: &Around<'_>, key: &str, at_start: bool) -> String {
    let mut forms: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut starts = model.starts;
    if let Some(id) = model.ids.get(key) {
        for form in &model.forms[*id as usize] {
            let counted = forms.entry(form.text.to_string()).or_default();
            counted.0 += form.at_start;
            counted.1 += form.elsewhere;
        }
    }
    for words in around.texts(Level::Everywhere) {
        for i in 1..words.len() {
            let Token::Word(word) = words[i] else { continue };
            let first = words[i - 1] == Token::Start;
            if first {
                match word.chars().next() {
                    Some(c) if c.is_uppercase() => starts.0 += 1,
                    Some(c) if c.is_lowercase() => starts.1 += 1,
                    _ => {}
                }
            }
            if key_of(word) == key {
                let counted = forms.entry(word.to_owned()).or_default();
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
        return form.clone();
    }
    let Some((form, _)) = pick(other) else { return key.to_owned() };
    let mut chars = form.chars();
    let Some(first) = chars.next() else { return form.clone() };
    let rest = chars.as_str();
    if at_start && first.is_lowercase() && starts.0 > starts.1 {
        format!("{}{rest}", first.to_uppercase())
    } else if !at_start && first.is_uppercase() && !rest.chars().any(char::is_uppercase) {
        format!("{}{rest}", first.to_lowercase())
    } else {
        form.clone()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Everyone's counts, in memory.

/// What a person's counts were learned after: the changes to their messages, and the deletions, heard by then (a
/// change heard while they were learned may be missing from them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    changes: u64,
    deletions: u64,
}

struct Held {
    model: Model,
    /// When it was last used (`Learned::clock`).
    used: u64,
    /// A change was heard while it was learned: it is learned again at the next request.
    stale: bool,
}

/// The people's counts held in memory (see the module), with what keeps them current.
pub struct Learned {
    held: HashMap<Id, Held>,
    /// How many counts it holds at most (`HELD_GRAMS`).
    budget: usize,
    /// The changes heard to each person's messages, and the deletions heard (whose author a deletion does not say).
    changes: HashMap<Id, u64>,
    deletions: u64,
    /// The people whose counts are being learned.
    learning: HashSet<Id>,
    clock: u64,
}

impl Default for Learned {
    fn default() -> Self {
        Self {
            held: HashMap::new(),
            budget: HELD_GRAMS,
            changes: HashMap::new(),
            deletions: 0,
            learning: HashSet::new(),
            clock: 0,
        }
    }
}

impl Learned {
    /// What a request needs before `user`'s counts can be used: none if they are held and current; else, if no other
    /// request is learning them, the ticket to learn them with (`hold`). One learning them meanwhile: they are not
    /// ready yet, and nothing is suggested.
    pub fn ticket(&mut self, user: Id) -> Option<Ticket> {
        if self.held.get(&user).is_some_and(|h| !h.stale) || !self.learning.insert(user) {
            return None;
        }
        Some(Ticket { changes: self.changes.get(&user).copied().unwrap_or(0), deletions: self.deletions })
    }

    /// Holds `user`'s counts, just learned with `ticket`, letting go of those used least lately past its budget.
    pub fn hold(&mut self, user: Id, model: Model, ticket: Ticket) {
        self.learning.remove(&user);
        let stale = ticket != Ticket { changes: self.changes.get(&user).copied().unwrap_or(0), deletions: self.deletions };
        self.clock += 1;
        self.held.insert(user, Held { model, used: self.clock, stale });
        let mut total: usize = self.held.values().map(|h| h.model.size()).sum();
        while total > self.budget {
            let Some((&oldest, _)) = self.held.iter().filter(|(id, _)| **id != user).min_by_key(|(_, h)| h.used) else { break };
            if let Some(gone) = self.held.remove(&oldest) {
                total -= gone.model.size();
            }
        }
    }

    /// Learning `user`'s counts failed: another request will try again.
    pub fn given_up(&mut self, user: Id) {
        self.learning.remove(&user);
    }

    /// Lets go of `user`'s counts.
    pub fn let_go(&mut self, user: Id) {
        self.held.remove(&user);
    }

    /// Takes in a change `Live` sends: a message posted, edited or deleted.
    pub fn heard(&mut self, event: &Event) {
        match event {
            Event::MessagePosted { message, .. } | Event::MessageEdited(message) => {
                *self.changes.entry(message.author_id).or_insert(0) += 1;
                let Some(held) = self.held.get_mut(&message.author_id) else { return };
                if own_words(message) {
                    let text = said(&message.body, message.attachments.iter().filter_map(|a| a.transcript.as_deref()));
                    held.model.learn(message.id, message.channel_id, message.thread_root, &text);
                    // (Grown well past what is learned at most: learned again, the newest words only.)
                    if held.model.tokens > LEARN_TOKENS + LEARN_TOKENS / 4 {
                        held.stale = true;
                    }
                } else {
                    held.model.unlearn(message.id);
                }
            }
            Event::MessageDeleted { id, .. } => {
                self.deletions += 1;
                for held in self.held.values_mut() {
                    held.model.forget(*id);
                }
            }
            _ => {}
        }
    }

    /// The conversation `channel_id` was deleted, with its messages.
    pub fn forget_place(&mut self, channel_id: Id) {
        self.deletions += 1;
        for held in self.held.values_mut() {
            held.model.forget_place(channel_id);
        }
    }

    /// What is suggested to `user` after `text` in the conversation `channel_id`, with their drafts there (`here`, its
    /// other threads') and elsewhere (empty: nothing).
    pub fn suggest(&mut self, user: Id, channel_id: Id, text: &str, here: &[String], elsewhere: &[String]) -> String {
        self.clock += 1;
        let clock = self.clock;
        let Some(held) = self.held.get_mut(&user) else { return String::new() };
        held.used = clock;
        let here: Vec<_> = here.iter().map(|d| tokens(d)).collect();
        let elsewhere: Vec<_> = elsewhere.iter().map(|d| tokens(d)).collect();
        next_words(&held.model, channel_id, text, &here, &elsewhere)
    }
}

#[cfg(test)]
mod tests;
