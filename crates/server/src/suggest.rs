//! Word suggestions for the web client's own keyboard (`POST /api/suggest`, its "smart" suggestions): the end of the
//! word being typed, or the next word, worked out here without any model, from the words people write and the order
//! they write them in (an n-gram model: how often each word is written, and which words follow one word, and two, with
//! "stupid backoff" from the longer context to the shorter). Three sources, from the nearest to the widest, blended:
//! the message being written up to the caret, the conversation's latest messages (a thread's, in one), and the latest
//! messages of every conversation the person is in, their own counting more. People's messages only: an agent's long
//! prose and code, Polybius's notices and pushes would crowd out the words people use.
//!
//! Only what the person may read is ever used: the conversation must be one of theirs, and the wider model is made from
//! their own conversations (archived ones aside), kept a few minutes per person. Nothing that is sent is kept, nor
//! written anywhere: what is typed only picks the words, and is forgotten with the answer.
//!
//! Where a language model could answer later: Polybius has no direct access to one today (its agents run through a
//! coding harness), so `Source` has one engine, these words. A model would be another, asked with the same request,
//! and only where an agent may read the person's drafts (the conversation has one, and the person lets agents read
//! them, as `drafts.rs` rules), since the draft would leave Polybius then.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{Json, extract::State};
use polybius_protocol::{
    Id,
    suggest::{MAX_BEFORE, MAX_SUGGESTIONS, SuggestRequest, Suggestions},
};

use crate::{AppState, auth::CurrentUser, error::ApiResult};

/// How many of the latest messages of a person's conversations the wider model learns from, and of the conversation
/// written in.
const WORKSPACE_MESSAGES: i64 = 5_000;
const PLACE_MESSAGES: i64 = 300;
/// How much more each source counts: the message being written, the conversation, the person's own words.
const DRAFT_WEIGHT: u32 = 2;
const PLACE_WEIGHT: u32 = 3;
const OWN_WEIGHT: u32 = 2;
/// How long a model is kept before it is made again from the latest messages, and how many of each are kept.
const WORKSPACE_FOR: Duration = Duration::from_secs(5 * 60);
const PLACE_FOR: Duration = Duration::from_secs(60);
const MAX_KEPT: usize = 64;
/// "Stupid backoff": what a shorter context's evidence weighs against a longer one's.
const BACKOFF: f64 = 0.4;
/// A word longer than this is no word (a hash, a key): left out.
const MAX_WORD: usize = 40;
/// The best suggestion takes the word after it too when that one follows it this often, at least this many times.
const PHRASE_SHARE: f64 = 0.5;
const PHRASE_MIN: u32 = 3;

// ====================================================================================================================
// Words.
// ====================================================================================================================

/// A word as it is counted: in lower case, one apostrophe.
fn key_of(word: &str) -> String {
    word.to_lowercase().replace('’', "'")
}

/// A word as it is compared with what is typed: its key without accents (the common Latin ones).
fn fold(word: &str) -> String {
    key_of(word)
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .collect()
}

fn is_apostrophe(c: char) -> bool {
    c == '\'' || c == '’'
}

/// A text's sentences, each as its words as written: code (in blocks and inline), addresses, mentions and files' marks
/// left out, each of them ending a sentence (the words on each side of it did not follow each other). A sentence ends at
/// `.`, `!`, `?`, `…` and at a line's end; an apostrophe or a hyphen between two letters is part of a word.
fn sentences(text: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut end = |current: &mut Vec<String>| {
        if !current.is_empty() {
            out.push(std::mem::take(current));
        }
    };
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            end(&mut current);
            continue;
        }
        if fenced {
            continue;
        }
        // (Inline code goes: from a backtick to the next on the line.)
        let mut plain = String::with_capacity(line.len());
        let mut in_code = false;
        for c in line.chars() {
            if c == '`' {
                in_code = !in_code;
                plain.push(' ');
            } else if !in_code {
                plain.push(c);
            }
        }
        for token in plain.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("www.")
                || token.starts_with('@')
            {
                end(&mut current);
                continue;
            }
            let chars: Vec<char> = token.chars().collect();
            let mut word = String::new();
            for (i, &c) in chars.iter().enumerate() {
                let inside = |c: char| (is_apostrophe(c) || c == '-') && !word.is_empty();
                let next_is_letter = chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
                if c.is_alphanumeric() || (inside(c) && next_is_letter) {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() {
                    if word.chars().count() <= MAX_WORD {
                        current.push(std::mem::take(&mut word));
                    } else {
                        word.clear();
                    }
                }
                if matches!(c, '.' | '!' | '?' | '…' | '\u{FFFC}') {
                    end(&mut current);
                }
            }
            if !word.is_empty() && word.chars().count() <= MAX_WORD {
                current.push(word);
            }
        }
        end(&mut current);
    }
    end(&mut current);
    out
}

/// What is typed before the caret: the word under way (empty after a space or a mark) and the two words before it in
/// its sentence (keys; the nearer last, `None` where there is none).
fn context_of(before: &str) -> (String, Option<String>, Option<String>) {
    let chars: Vec<char> = before.chars().collect();
    let mut start = chars.len();
    while start > 0 && (chars[start - 1].is_alphanumeric() || is_apostrophe(chars[start - 1]) || chars[start - 1] == '-') {
        start -= 1;
    }
    while start < chars.len() && !chars[start].is_alphanumeric() {
        start += 1;
    }
    let partial: String = chars[start..].iter().collect();
    let prior: String = chars[..start].iter().collect();
    // (Only the words of the sentence under way; a sentence ending right before the word leaves none.)
    let last = sentences(&prior).pop().filter(|_| {
        let tail = prior.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '"' | '(' | ')'));
        !tail.ends_with(['.', '!', '?', '…', '\n']) && !prior.trim_end_matches([' ', '\t']).ends_with('\n')
    });
    let mut words = last.unwrap_or_default().into_iter().map(|w| key_of(&w));
    let (mut first, mut second) = (None, None);
    for word in words.by_ref() {
        first = second.take();
        second = Some(word);
    }
    (partial, first, second)
}

// ====================================================================================================================
// A model: how often each word is written, how it is written, and which follow which.
// ====================================================================================================================

#[derive(Default)]
struct Word {
    count: u32,
    folded: String,
    /// How it is written, and how often (at a sentence's start aside: a capital is due there).
    forms: HashMap<String, u32>,
}

/// The words that follow a context, with how often, and how often anything does.
#[derive(Default)]
struct Follow {
    total: u32,
    next: HashMap<String, u32>,
}

#[derive(Default)]
struct Model {
    words: HashMap<String, Word>,
    total: u32,
    after_one: HashMap<String, Follow>,
    after_two: HashMap<(String, String), Follow>,
}

impl Model {
    /// Counts a text's words, each `weight` times.
    fn add(&mut self, text: &str, weight: u32) {
        for sentence in sentences(text) {
            let keys: Vec<String> = sentence.iter().map(|w| key_of(w)).collect();
            for (i, (surface, key)) in sentence.iter().zip(&keys).enumerate() {
                let word = self.words.entry(key.clone()).or_insert_with(|| Word { folded: fold(key), ..Word::default() });
                word.count += weight;
                if i > 0 {
                    *word.forms.entry(surface.clone()).or_default() += weight;
                }
                self.total += weight;
                if i >= 1 {
                    let follow = self.after_one.entry(keys[i - 1].clone()).or_default();
                    follow.total += weight;
                    *follow.next.entry(key.clone()).or_default() += weight;
                }
                if i >= 2 {
                    let follow = self.after_two.entry((keys[i - 2].clone(), keys[i - 1].clone())).or_default();
                    follow.total += weight;
                    *follow.next.entry(key.clone()).or_default() += weight;
                }
            }
        }
    }

    fn of(texts: impl IntoIterator<Item = (String, u32)>) -> Self {
        let mut model = Self::default();
        for (text, weight) in texts {
            model.add(&text, weight);
        }
        model
    }
}

/// Several models asked as one, each counting `weight` times.
struct Blend<'a>(Vec<(&'a Model, u32)>);

impl Blend<'_> {
    fn sum(&self, count: impl Fn(&Model) -> u32) -> f64 {
        self.0.iter().map(|(model, weight)| f64::from(count(model)) * f64::from(*weight)).sum()
    }

    fn count(&self, key: &str) -> f64 {
        self.sum(|m| m.words.get(key).map_or(0, |w| w.count))
    }

    /// How likely `key` comes next after `first`, `second` (the nearer), with stupid backoff: what follows both words if
    /// they were ever followed by it, else, less, what follows the nearer, else, less again, how common it is.
    fn score(&self, first: Option<&str>, second: Option<&str>, key: &str) -> f64 {
        if let (Some(a), Some(b)) = (first, second) {
            let pair = (a.to_owned(), b.to_owned());
            let total = self.sum(|m| m.after_two.get(&pair).map_or(0, |f| f.total));
            let hits = self.sum(|m| m.after_two.get(&pair).and_then(|f| f.next.get(key).copied()).unwrap_or(0));
            if hits > 0.0 {
                return hits / total;
            }
        }
        if let Some(b) = second {
            let total = self.sum(|m| m.after_one.get(b).map_or(0, |f| f.total));
            let hits = self.sum(|m| m.after_one.get(b).and_then(|f| f.next.get(key).copied()).unwrap_or(0));
            if hits > 0.0 {
                return BACKOFF * hits / total;
            }
        }
        let total = self.sum(|m| m.total);
        if total > 0.0 { BACKOFF * BACKOFF * self.count(key) / total } else { 0.0 }
    }

    /// How a word is usually written: its most common form, else its key.
    fn form(&self, key: &str) -> String {
        let mut forms: HashMap<&str, u64> = HashMap::new();
        for (model, weight) in &self.0 {
            for (form, count) in model.words.get(key).map(|w| &w.forms).into_iter().flatten() {
                *forms.entry(form.as_str()).or_default() += u64::from(*count) * u64::from(*weight);
            }
        }
        forms
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
            .map_or_else(|| key.to_owned(), |(form, _)| form.to_owned())
    }

    /// The word that most often follows `key` (after `before` too, if it was ever so), if it does at least
    /// `PHRASE_SHARE` of the time and `PHRASE_MIN` times.
    fn strongly_next(&self, before: Option<&str>, key: &str) -> Option<String> {
        let mut follows: Vec<&Follow> = Vec::new();
        if let Some(b) = before {
            let pair = (b.to_owned(), key.to_owned());
            follows.extend(self.0.iter().filter_map(|(m, _)| m.after_two.get(&pair)));
        }
        if follows.is_empty() {
            follows.extend(self.0.iter().filter_map(|(m, _)| m.after_one.get(key)));
        }
        let total: u32 = follows.iter().map(|f| f.total).sum();
        let mut counts: HashMap<&str, u32> = HashMap::new();
        for follow in &follows {
            for (next, count) in &follow.next {
                *counts.entry(next.as_str()).or_default() += count;
            }
        }
        let (next, count) = counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))?;
        (count >= PHRASE_MIN && f64::from(count) >= PHRASE_SHARE * f64::from(total)).then(|| next.to_owned())
    }
}

/// The best suggestions for what is typed before the caret: words that start with the word under way (accents and case
/// aside), else the words that come after the one before; the likeliest first (`Blend::score`), the first taking the
/// word after it too when that one nearly always follows. Each as it is usually written.
fn suggest(blend: &Blend, before: &str) -> Vec<String> {
    let (partial, first, second) = context_of(before);
    let prefix = fold(&partial);
    let typed = key_of(&partial);
    let mut candidates: HashSet<&str> = HashSet::new();
    if partial.is_empty() {
        let Some(b) = second.as_deref() else { return Vec::new() };
        for (model, _) in &blend.0 {
            if let Some(a) = first.as_deref()
                && let Some(follow) = model.after_two.get(&(a.to_owned(), b.to_owned()))
            {
                candidates.extend(follow.next.keys().map(String::as_str));
            }
            if let Some(follow) = model.after_one.get(b) {
                candidates.extend(follow.next.keys().map(String::as_str));
            }
        }
    } else {
        for (model, _) in &blend.0 {
            for (key, word) in &model.words {
                if key.chars().count() >= 2 && word.folded.starts_with(&prefix) && *key != typed {
                    candidates.insert(key.as_str());
                }
            }
        }
        // (The word as typed but written otherwise, with its accents or its capital: a suggestion all the same.)
        if blend.0.iter().any(|(m, _)| m.words.contains_key(&typed))
            && blend.form(&typed).to_lowercase() != partial.to_lowercase()
        {
            candidates.insert(typed.as_str());
        }
    }
    let mut ranked: Vec<(f64, f64, &str)> = candidates
        .into_iter()
        .map(|key| (blend.score(first.as_deref(), second.as_deref(), key), blend.count(key), key))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)).then(a.2.chars().count().cmp(&b.2.chars().count())).then(a.2.cmp(b.2))
    });
    let mut out: Vec<String> = Vec::new();
    for (rank, (_, _, key)) in ranked.into_iter().take(MAX_SUGGESTIONS).enumerate() {
        let mut words = blend.form(key);
        if rank == 0
            && let Some(next) = blend.strongly_next(second.as_deref().filter(|_| partial.is_empty()), key)
        {
            words = format!("{words} {}", blend.form(&next));
        }
        out.push(words);
    }
    out
}

// ====================================================================================================================
// Where the words come from, and the models kept.
// ====================================================================================================================

/// Where suggestions come from: these words, today (see the module's notes for a model, later).
enum Source {
    Words,
}

struct Kept {
    made: Instant,
    model: Arc<Model>,
}

type Shelf<K> = LazyLock<Mutex<HashMap<K, Kept>>>;

/// The wider models, by workspace (its database's path) and person; the conversations', by workspace, person,
/// conversation and thread (0 outside threads).
static WORKSPACE_MODELS: Shelf<(PathBuf, Id)> = LazyLock::new(Mutex::default);
static PLACE_MODELS: Shelf<(PathBuf, Id, Id, Id)> = LazyLock::new(Mutex::default);

/// The model kept under `key` if it is younger than `fresh_for`, else one made anew by `make` (and kept, the oldest
/// going past `MAX_KEPT`).
async fn kept<K, F>(shelf: &'static Shelf<K>, key: K, fresh_for: Duration, make: F) -> ApiResult<Arc<Model>>
where
    K: std::hash::Hash + Eq + Clone,
    F: std::future::Future<Output = ApiResult<Vec<(String, u32)>>>,
{
    if let Some(found) = shelf.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key)
        && found.made.elapsed() < fresh_for
    {
        return Ok(found.model.clone());
    }
    let texts = make.await?;
    let model = Arc::new(tokio::task::spawn_blocking(move || Model::of(texts)).await.unwrap_or_default());
    let mut shelf = shelf.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if shelf.len() >= MAX_KEPT
        && let Some(oldest) = shelf.iter().min_by_key(|(_, kept)| kept.made).map(|(key, _)| key.clone())
    {
        shelf.remove(&oldest);
    }
    shelf.insert(key, Kept { made: Instant::now(), model: model.clone() });
    Ok(model)
}

/// The latest messages of people (no agent's, no notice of Polybius's, no push) in the conversations `me` is in,
/// archived ones aside, each with its weight (one's own count more).
async fn readable_texts(state: &AppState, me: Id) -> ApiResult<Vec<(String, u32)>> {
    let conn = state.db.conn().await;
    let mut rows = conn
        .query(
            "SELECT m.body, m.author_id FROM messages m
             JOIN members mb ON mb.channel_id = m.channel_id AND mb.user_id = ?1
             JOIN channels c ON c.id = m.channel_id
             JOIN users u ON u.id = m.author_id
             WHERE c.archived_at IS NULL AND u.is_agent = 0 AND m.push IS NULL
             ORDER BY m.id DESC LIMIT ?2",
            (me, WORKSPACE_MESSAGES),
        )
        .await?;
    let mut texts = Vec::new();
    while let Some(row) = rows.next().await? {
        let author: Id = row.get(1)?;
        texts.push((row.get::<String>(0)?, if author == me { OWN_WEIGHT } else { 1 }));
    }
    Ok(texts)
}

/// The latest messages of people in a conversation (outside threads), or in a thread of it (its first message and its
/// replies), one's own counting more.
async fn place_texts(state: &AppState, me: Id, channel_id: Id, thread_root: Option<Id>) -> ApiResult<Vec<(String, u32)>> {
    let conn = state.db.conn().await;
    let mut rows = conn
        .query(
            "SELECT m.body, m.author_id FROM messages m JOIN users u ON u.id = m.author_id
             WHERE m.channel_id = ?1
               AND ((?2 = 0 AND m.thread_root IS NULL) OR (?2 <> 0 AND (m.id = ?2 OR m.thread_root = ?2)))
               AND u.is_agent = 0 AND m.push IS NULL
             ORDER BY m.id DESC LIMIT ?3",
            (channel_id, thread_root.unwrap_or(0), PLACE_MESSAGES),
        )
        .await?;
    let mut texts = Vec::new();
    while let Some(row) = rows.next().await? {
        let author: Id = row.get(1)?;
        texts.push((row.get::<String>(0)?, if author == me { OWN_WEIGHT } else { 1 }));
    }
    Ok(texts)
}

/// The end of `text`, `MAX_BEFORE` characters at most.
fn tail(text: &str) -> &str {
    match text.char_indices().rev().nth(MAX_BEFORE.saturating_sub(1)) {
        Some((at, _)) if text.chars().count() > MAX_BEFORE => &text[at..],
        _ => text,
    }
}

/// `POST /api/suggest`: up to three words to write next, or to end the word under way, in a conversation of the
/// person's (a thread of it, if asked), from what they typed up to the caret. Nothing of it is kept.
pub async fn suggest_words(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(request): Json<SuggestRequest>,
) -> ApiResult<Json<Suggestions>> {
    crate::chat::accessible_channel(&state.db, request.channel_id, &me).await?;
    let before = tail(&request.before).to_owned();
    match Source::Words {
        Source::Words => {
            let workspace = state.layout.database();
            let wide =
                kept(&WORKSPACE_MODELS, (workspace.clone(), me.id), WORKSPACE_FOR, readable_texts(&state, me.id)).await?;
            let place_key = (workspace, me.id, request.channel_id, request.thread_root.unwrap_or(0));
            let place =
                kept(&PLACE_MODELS, place_key, PLACE_FOR, place_texts(&state, me.id, request.channel_id, request.thread_root))
                    .await?;
            // (The message being written: its words before the one under way.)
            let (partial, _, _) = context_of(&before);
            let draft = Model::of([(before[..before.len() - partial.len()].to_owned(), 1)]);
            let blend = Blend(vec![(&draft, DRAFT_WEIGHT), (&*place, PLACE_WEIGHT), (&*wide, 1)]);
            Ok(Json(Suggestions { words: suggest(&blend, &before) }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(texts: &[&str]) -> Model {
        Model::of(texts.iter().map(|t| ((*t).to_owned(), 1)))
    }

    #[test]
    fn sentences_hold_words_without_code_addresses_or_mentions() {
        let words = sentences(
            "Run `cargo test` now. See https://example.com and ask @ada!\n```\nfn main() {}\n```\nC'est peut-être fini… OK",
        );
        let words: Vec<Vec<&str>> = words.iter().map(|s| s.iter().map(String::as_str).collect()).collect();
        assert_eq!(
            words,
            [vec!["Run", "now"], vec!["See"], vec!["and", "ask"], vec!["C'est", "peut-être", "fini"], vec!["OK"]]
        );
        // A file's mark ends a sentence; a word too long to be one is left out.
        let marked = sentences(&format!("Look \u{FFFC} here {}", "x".repeat(50)));
        assert_eq!(marked, [vec!["Look".to_owned()], vec!["here".to_owned()]]);
        // An apostrophe or a hyphen at a word's edge is not part of it.
        assert_eq!(sentences("'quoted' - well-known"), [vec!["quoted", "well-known"]]);
    }

    #[test]
    fn what_is_typed_before_the_caret() {
        assert_eq!(context_of("See you to"), ("to".into(), Some("see".into()), Some("you".into())));
        assert_eq!(context_of("See you "), (String::new(), Some("see".into()), Some("you".into())));
        assert_eq!(context_of("Done. Aujourd’h"), ("Aujourd’h".into(), None, None));
        assert_eq!(context_of("Done. "), (String::new(), None, None));
        assert_eq!(context_of("line\n"), (String::new(), None, None));
        assert_eq!(context_of("Bien, d"), ("d".into(), None, Some("bien".into())));
        assert_eq!(context_of(""), (String::new(), None, None));
    }

    #[test]
    fn suggestions_follow_the_words_before() {
        let wide = model(&[
            "See you tomorrow. See you soon. See you tomorrow morning.",
            "I will see you tomorrow at the office",
            "We ship Polybius today. Polybius ships soon.",
            "On se voit demain. C'est déjà fait.",
        ]);
        let blend = Blend(vec![(&wide, 1)]);
        // Two words back first: "see you" is followed by "tomorrow" three times, "soon" once; then the most common,
        // then the shorter.
        assert_eq!(suggest(&blend, "Ok see you t"), ["tomorrow", "the", "today"]);
        assert_eq!(suggest(&blend, "Ok see you s")[0], "soon");
        // No word under way: what comes after.
        assert_eq!(suggest(&blend, "see you "), ["tomorrow", "soon"]);
        // A name keeps its capital; accents aside, "deja" finds "déjà".
        assert_eq!(suggest(&blend, "we ship p"), ["Polybius"]);
        assert_eq!(suggest(&blend, "c'est deja"), ["déjà"]);
        // Nothing to go by: nothing.
        assert!(suggest(&blend, "").is_empty());
        assert!(suggest(&blend, "Done. ").is_empty());
        assert!(suggest(&blend, "qq").is_empty());
    }

    #[test]
    fn the_best_takes_the_word_that_nearly_always_follows_it() {
        let wide = model(&["Pull request merged. Pull request open. Pull request closed. A pull is fine."]);
        let blend = Blend(vec![(&wide, 1)]);
        assert_eq!(suggest(&blend, "the pu"), ["pull request"]);
        // (Not when what follows varies.)
        let mixed = model(&["We merged it. We shipped it. We tried. We merged that."]);
        assert_eq!(suggest(&Blend(vec![(&mixed, 1)]), "w")[0], "we");
    }

    #[test]
    fn the_conversation_counts_more_than_the_workspace() {
        let wide = model(&["Let's meet at noon. Let's meet at noon. Let's meet at noon. Let's meet at noon."]);
        assert_eq!(suggest(&Blend(vec![(&wide, 1)]), "let's meet at n"), ["noon"]);
        // Weighed three times, one message of the conversation still loses to four of the workspace's; two win.
        let once = model(&["Let's meet at night."]);
        let twice = model(&["Let's meet at night. Let's meet at night."]);
        assert_eq!(suggest(&Blend(vec![(&once, PLACE_WEIGHT), (&wide, 1)]), "let's meet at n"), ["noon", "night"]);
        assert_eq!(suggest(&Blend(vec![(&twice, PLACE_WEIGHT), (&wide, 1)]), "let's meet at n"), ["night", "noon"]);
    }

    #[test]
    fn only_the_end_of_what_is_typed_is_read() {
        let long = format!("{}end", "é".repeat(MAX_BEFORE));
        assert_eq!(tail(&long).chars().count(), MAX_BEFORE);
        assert!(tail(&long).ends_with("end"));
        assert_eq!(tail("short"), "short");
    }

    #[tokio::test]
    async fn suggestions_come_only_from_what_the_person_may_read() {
        let (state, data, users) = crate::agent_tools::tests::workspace("suggest").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        // #general (Ada, Bo, the agent), #design (Cy alone), #team (Bo, Cy, the agent), a direct one of Bo and Cy.
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO messages (channel_id, author_id, thread_root, body, created_at)
                 VALUES (1, 1, NULL, 'The roadmap is ready', 0), (1, 1, NULL, 'The roadmap is ready', 0),
                        (2, 3, NULL, 'The secretplan is ready', 0), (2, 3, NULL, 'The secretplan is ready', 0),
                        (1, 4, NULL, 'The robotics agent words', 0);",
            )
            .await
            .unwrap();
        let ask = |who: &polybius_protocol::User, channel_id: Id, before: &str| {
            suggest_words(
                State(state.clone()),
                CurrentUser(who.clone()),
                Json(SuggestRequest { channel_id, thread_root: None, before: before.to_owned() }),
            )
        };
        // Ada, in #general: its words, not #design's, nor the agent's.
        // (The best takes the word that always follows it.)
        let words = ask(ada, 1, "The r").await.unwrap().0.words;
        assert_eq!(words, ["roadmap is", "ready"]);
        assert!(!ask(ada, 1, "The s").await.unwrap().0.words.iter().any(|w| w.contains("secretplan")));
        // Bo, in the direct conversation he has with Cy, sees #general's words (he is in it), never #design's.
        let words = ask(bo, 4, "the ").await.unwrap().0.words;
        assert!(words.iter().any(|w| w.starts_with("roadmap")) && !words.iter().any(|w| w.contains("secretplan")), "{words:?}");
        // Cy may not ask in #general, which is not one of hers.
        assert!(ask(cy, 1, "The r").await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
