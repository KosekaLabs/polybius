//! Polybius's own sentences, kept so that each person reads them in their language: the notices it posts in
//! conversations, the problems the server answers with, the notifications it sends. A sentence is kept as its English
//! words, each `{name}` in them a place for a value (that English is the key a translation is found by, as the web
//! client's `tr` keys are, see its `locales/README.md`), with the values put in its places: names, branches and commits
//! as they are, and words of Polybius's own (a step, a reason) as sentences of their own, translated too. A count
//! chooses between the sentence for one and the one for several, as the reader's language counts. Words the same in
//! English for one and several but not elsewhere take what they are said of before a `|` (`several|{n}-hour`, as the
//! web client's `in_context` keys do), which English leaves out.
//!
//! English is the words as written: the server keeps it beside the structure (a message's `body`, a problem's `error`)
//! for the agents, which read English, and for any client that does not know the structure.
//!
//! The server writes its sentences with `words("…")` and `counted(n, "…", "…")`, always literals, so that the web
//! client's test finds each one and fails while it lacks a translation.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

/// A sentence of Polybius's: its English words with their places, and what goes in them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Words {
    /// The English sentence, each `{name}` a place for a value (for a count, the sentence for one).
    pub key: String,
    /// For a count: how many, as `{n}`, and the sentence for several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<Count>,
    /// What goes in each place, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Value>,
}

/// A sentence's count: how many, and the sentence for several (`Words::key` is the one for one).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Count {
    pub n: i64,
    pub other: String,
}

/// What goes in a place of a sentence: a text shown as it is (a name, a branch, a commit, a number), or words of
/// Polybius's own, in the reader's language too.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Text(String),
    Words(Box<Words>),
}

/// A sentence (`english`, a literal: see the module's note), its values to be given with `with`.
pub fn words(english: &str) -> Words {
    Words { key: english.to_owned(), ..Words::default() }
}

/// A count of something: the sentence for one (`one`) or the one for several (`other`), as the reader's language
/// counts, with `{n}` the count.
pub fn counted(n: impl TryInto<i64>, one: &str, other: &str) -> Words {
    let n = n.try_into().unwrap_or(i64::MAX);
    Words { key: one.to_owned(), count: Some(Count { n, other: other.to_owned() }), values: BTreeMap::new() }
}

/// An English phrase of Polybius's sent as it is (the name of a choice, say), which a client says in its language by
/// finding its translation by its English: a literal, so that the web client's test finds it, as for `words`.
pub const fn phrase(english: &'static str) -> &'static str {
    english
}

impl Words {
    /// The sentence with `value` in its place `name`.
    pub fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.values.insert(name.to_owned(), value.into());
        self
    }

    /// Whether it is only its words, with nothing to put in them.
    pub fn is_plain(&self) -> bool {
        self.count.is_none() && self.values.is_empty()
    }

    /// The sentence as `language` says it.
    pub fn render(&self, language: &impl Language) -> String {
        let english = match &self.count {
            Some(count) if !language.singular(count.n) => count.other.as_str(),
            _ => self.key.as_str(),
        };
        let mut filled = String::with_capacity(english.len() + 16);
        let mut rest = without_context(language.translate(english));
        while let Some(start) = rest.find('{') {
            filled.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let named = after.find('}').map(|end| (&after[..end], end));
            match named {
                Some(("n", end)) if self.count.is_some() => {
                    filled.push_str(&self.count.as_ref().map_or(0, |c| c.n).to_string());
                    rest = &after[end + 1..];
                }
                Some((name, end)) if self.values.contains_key(name) => {
                    match &self.values[name] {
                        Value::Text(text) => filled.push_str(text),
                        Value::Words(words) => filled.push_str(&words.render(language)),
                    }
                    rest = &after[end + 1..];
                }
                _ => {
                    filled.push('{');
                    rest = after;
                }
            }
        }
        filled.push_str(rest);
        filled
    }

    /// The sentence in English, as written.
    pub fn english(&self) -> String {
        self.render(&English)
    }
}

/// Words without what they are said of (`several|{n}-hour`: `{n}-hour`): a few lowercase words before a `|`.
fn without_context(text: &str) -> &str {
    match text.split_once('|') {
        Some((context, rest))
            if !context.is_empty()
                && !context.starts_with(' ')
                && !context.ends_with(' ')
                && !rest.starts_with(' ')
                && context.chars().all(|c| c.is_ascii_lowercase() || c == ' ') =>
        {
            rest
        }
        _ => text,
    }
}

/// In English, as written.
impl fmt::Display for Words {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.english())
    }
}

/// Words are equal to a text when they say it in English.
impl PartialEq<str> for Words {
    fn eq(&self, text: &str) -> bool {
        self.english() == text
    }
}

impl PartialEq<&str> for Words {
    fn eq(&self, text: &&str) -> bool {
        self.english() == *text
    }
}

/// A text as it is: it has no translation, unless it is one of Polybius's sentences word for word.
impl From<&str> for Words {
    fn from(text: &str) -> Self {
        words(text)
    }
}

impl From<String> for Words {
    fn from(text: String) -> Self {
        Words { key: text, ..Words::default() }
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Value::Text(text.to_owned())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Value::Text(text)
    }
}

impl From<&String> for Value {
    fn from(text: &String) -> Self {
        Value::Text(text.clone())
    }
}

impl From<crate::Id> for Value {
    fn from(id: crate::Id) -> Self {
        Value::Text(id.to_string())
    }
}

impl From<Words> for Value {
    fn from(words: Words) -> Self {
        Value::Words(Box::new(words))
    }
}

macro_rules! numbers_are_text {
    ($($t:ty),*) => {$(
        impl From<$t> for Value {
            fn from(n: $t) -> Self {
                Value::Text(n.to_string())
            }
        }
    )*};
}
numbers_are_text!(u8, u16, i32, i64, u32, u64, usize);

/// How a language says Polybius's sentences.
pub trait Language {
    /// An English sentence (with its places) in this language: as it is, when it has no translation.
    fn translate<'a>(&self, english: &'a str) -> &'a str;
    /// Whether a count takes the sentence for one.
    fn singular(&self, n: i64) -> bool;
}

/// English, the language Polybius's sentences are written in.
pub struct English;

impl Language for English {
    fn translate<'a>(&self, english: &'a str) -> &'a str {
        english
    }

    fn singular(&self, n: i64) -> bool {
        n == 1
    }
}

/// A notice of Polybius's own, as a message holds it: its paragraphs, each its sentences, one after the other.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub paragraphs: Vec<Vec<Words>>,
}

impl Notice {
    /// The notice with `words` after its last sentence, in the same paragraph.
    pub fn then(mut self, words: Words) -> Self {
        match self.paragraphs.last_mut() {
            Some(last) => last.push(words),
            None => self.paragraphs.push(vec![words]),
        }
        self
    }

    /// The notice with `words` opening a new paragraph.
    pub fn paragraph(mut self, words: Words) -> Self {
        self.paragraphs.push(vec![words]);
        self
    }

    /// Whether it says nothing.
    pub fn is_empty(&self) -> bool {
        self.paragraphs.iter().all(Vec::is_empty)
    }

    /// The notice as `language` says it: its paragraphs apart (Markdown), its sentences on one line.
    pub fn render(&self, language: &impl Language) -> String {
        self.paragraphs
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| p.iter().map(|w| w.render(language)).collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The notice in English, as written: what the agents read.
    pub fn english(&self) -> String {
        self.render(&English)
    }
}

impl From<Words> for Notice {
    fn from(words: Words) -> Self {
        Notice { paragraphs: vec![vec![words]] }
    }
}

/// In English, as written.
impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.english())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A language for the tests: a few sentences, and French's count (0 and 1 take the sentence for one).
    struct Pretend;

    impl Language for Pretend {
        fn translate<'a>(&self, english: &'a str) -> &'a str {
            match english {
                "{who} stopped {agent}." => "{agent} arrêté par {who}.",
                "the last step" => "la dernière étape",
                "Its {what} went onto {branch}." => "Son {what} est sur {branch}.",
                "{n} commit" => "{n} commit",
                "{n} commits" => "{n} commits",
                _ => english,
            }
        }

        fn singular(&self, n: i64) -> bool {
            n <= 1
        }
    }

    #[test]
    fn a_sentence_is_said_in_english_and_in_another_language() {
        let said = words("{who} stopped {agent}.").with("who", "Ada").with("agent", "Claude");
        assert_eq!(said.english(), "Ada stopped Claude.");
        assert_eq!(said.render(&Pretend), "Claude arrêté par Ada.");
        assert_eq!(said.to_string(), "Ada stopped Claude.");
        assert!(said == "Ada stopped Claude." && said != *"Claude stopped Ada.");
        // A place without a value stays as written; a brace alone is a brace.
        assert_eq!(words("{a} and {b} {").with("a", 1_i64).english(), "1 and {b} {");
        // A sentence without a translation is its English.
        assert_eq!(words("Nothing to see.").render(&Pretend), "Nothing to see.");
    }

    #[test]
    fn counts_and_sentences_in_sentences_are_said_by_the_language() {
        let what = |n: i64| counted(n, "{n} commit", "{n} commits");
        let said = |n: i64| words("Its {what} went onto {branch}.").with("what", what(n)).with("branch", "dev");
        assert_eq!(said(1).english(), "Its 1 commit went onto dev.");
        assert_eq!(said(0).english(), "Its 0 commits went onto dev.");
        assert_eq!(said(0).render(&Pretend), "Son 0 commit est sur dev.");
        assert_eq!(said(3).render(&Pretend), "Son 3 commits est sur dev.");
        assert_eq!(words("{x}").with("x", words("the last step")).render(&Pretend), "la dernière étape");
        // What a word is said of is left out; a bar in other words stays.
        assert_eq!(counted(3, "{n}-hour", "several|{n}-hour").english(), "3-hour");
        assert_eq!(words("ls | wc").english(), "ls | wc");
        assert_eq!(words("A|B").english(), "A|B");
    }

    #[test]
    fn a_notice_keeps_its_paragraphs_and_travels_as_json() {
        let notice = Notice::from(words("{who} stopped {agent}.").with("who", "Ada").with("agent", "Claude"))
            .then(words("Nothing to see."))
            .paragraph(counted(2, "{n} commit", "{n} commits"));
        assert_eq!(notice.english(), "Ada stopped Claude. Nothing to see.\n\n2 commits");
        assert_eq!(notice.render(&Pretend), "Claude arrêté par Ada. Nothing to see.\n\n2 commits");
        let json = serde_json::to_string(&notice).unwrap();
        assert_eq!(serde_json::from_str::<Notice>(&json).unwrap(), notice);
        // Only what a sentence holds is written.
        assert_eq!(serde_json::to_string(&words("Hi.")).unwrap(), r#"{"key":"Hi."}"#);
        assert!(Notice::default().is_empty() && !notice.is_empty());
    }
}
