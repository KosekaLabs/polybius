//! The delta of an edit: what changed from one version of a message's text to the next, kept instead of the new text
//! whole, and turned back into it exactly.
//!
//! A delta is a JSON array of steps over the version before, from its start: a positive number keeps that many of its
//! characters, a negative one drops that many, and a string puts itself in (characters are Unicode scalar values, as
//! Rust's `char`). `[6,-5,"there",1]` turns "Hello world!" into "Hello there!". Its steps cover the whole version
//! before (what is kept and what is dropped add up to its length), so a delta applied to another text is refused, never
//! misread. The changes are found word by word, as `git diff --word-diff` finds them: a word (letters, digits, `_`), a
//! run of spaces and line breaks, a file's mark (see `marks`), or any other character alone. So a delta says whole
//! words, and never cuts a file's mark.

use polybius_protocol::{Id, marks::OBJECT};
use serde_json::Value;

/// How many words changed, at most, are looked for one by one. Past that (a message written anew), what differs is
/// dropped and the new put in whole, between what both versions share at their start and their end.
const MOST_CHANGES: usize = 1_000;
/// How much unchanged text `shown` keeps around a change, in characters, about.
const CONTEXT: usize = 30;

/// One step of a delta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keeps that many characters of the version before.
    Keep(usize),
    /// Drops that many.
    Drop(usize),
    /// Puts this text in.
    Put(String),
}

/// What changed from one version to the next: steps over the version before, from its start.
pub type Delta = Vec<Step>;

/// The delta that turns `before` into `after`.
pub fn between(before: &str, after: &str) -> Delta {
    let (a, b) = (words(before), words(after));
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (a_middle, b_middle) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut delta = Builder::default();
    delta.keep(length(&a[..start]));
    match differences(a_middle, b_middle) {
        Some(found) => {
            for difference in found {
                match difference {
                    Difference::Same(word) => delta.keep(word.chars().count()),
                    Difference::Gone(word) => delta.drop(word.chars().count()),
                    Difference::New(word) => delta.put(word),
                }
            }
        }
        None => {
            delta.drop(length(a_middle));
            delta.put(&b_middle.concat());
        }
    }
    delta.keep(length(&a[a.len() - end..]));
    delta.finish()
}

/// The version a delta makes of `before`; an error if the delta does not fit it (another text, a damaged delta).
pub fn apply(before: &str, delta: &[Step]) -> Result<String, String> {
    let mut rest = before.chars();
    let mut after = String::with_capacity(before.len());
    let short = || "The delta goes past the end of the version before it.".to_owned();
    for step in delta {
        match step {
            Step::Keep(n) => {
                for _ in 0..*n {
                    after.push(rest.next().ok_or_else(short)?);
                }
            }
            Step::Drop(n) => {
                for _ in 0..*n {
                    rest.next().ok_or_else(short)?;
                }
            }
            Step::Put(text) => after.push_str(text),
        }
    }
    if rest.next().is_some() {
        return Err("The delta leaves part of the version before it unsaid.".into());
    }
    Ok(after)
}

/// A delta as it is kept: its JSON array (see the module's doc).
pub fn to_json(delta: &[Step]) -> String {
    let steps: Vec<Value> = delta
        .iter()
        .map(|step| match step {
            Step::Keep(n) => Value::from(*n as i64),
            Step::Drop(n) => Value::from(-(*n as i64)),
            Step::Put(text) => Value::from(text.as_str()),
        })
        .collect();
    Value::Array(steps).to_string()
}

/// A delta as kept, read back.
pub fn from_json(text: &str) -> Result<Delta, String> {
    let damaged = || "A kept edit cannot be read.".to_owned();
    let Ok(Value::Array(steps)) = serde_json::from_str::<Value>(text) else { return Err(damaged()) };
    steps
        .into_iter()
        .map(|step| match step {
            Value::String(text) => Ok(Step::Put(text)),
            Value::Number(n) => match n.as_i64() {
                Some(n) if n > 0 => Ok(Step::Keep(n as usize)),
                Some(n) if n < 0 => Ok(Step::Drop(n.unsigned_abs() as usize)),
                _ => Err(damaged()),
            },
            _ => Err(damaged()),
        })
        .collect()
}

/// What a delta changed in `before`, in words, as `git diff --word-diff` shows it, shortened: what went out between
/// `[-` and `-]`, what came in between `{+` and `+}`, a little of the unchanged text around each change, and `…` for
/// the rest. ("Can you [-check-]{+fix+} the build?")
pub fn shown(before: &str, delta: &[Step]) -> String {
    let mut rest = before.chars();
    let mut pieces: Vec<Piece> = Vec::new();
    for step in delta {
        match step {
            Step::Keep(n) => pieces.push(Piece::Same(rest.by_ref().take(*n).collect())),
            Step::Drop(n) => {
                let gone: String = rest.by_ref().take(*n).collect();
                match pieces.last_mut() {
                    Some(Piece::Changed(out, _)) => out.push_str(&gone),
                    _ => pieces.push(Piece::Changed(gone, String::new())),
                }
            }
            Step::Put(text) => match pieces.last_mut() {
                Some(Piece::Changed(_, came)) => came.push_str(text),
                _ => pieces.push(Piece::Changed(String::new(), text.clone())),
            },
        }
    }
    if !pieces.iter().any(|p| matches!(p, Piece::Changed(..))) {
        return "(nothing changed)".into();
    }
    // Two changes with only spaces between them read as one ("[-right here-]{+over there+}").
    let mut joined: Vec<Piece> = Vec::new();
    for piece in pieces {
        let joins = matches!(piece, Piece::Changed(..))
            && matches!(joined.as_slice(), [.., Piece::Changed(..), Piece::Same(space)] if space.chars().all(char::is_whitespace));
        if joins
            && let Some(Piece::Same(space)) = joined.pop()
            && let (Some(Piece::Changed(gone, came)), Piece::Changed(more_gone, more_came)) = (joined.last_mut(), &piece)
        {
            gone.push_str(&space);
            gone.push_str(more_gone);
            came.push_str(&space);
            came.push_str(more_came);
            continue;
        }
        joined.push(piece);
    }
    let pieces = joined;
    let last = pieces.len() - 1;
    let mut said = String::new();
    for (at, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Changed(gone, came) => {
                if !gone.is_empty() {
                    said.push_str(&format!("[-{gone}-]"));
                }
                if !came.is_empty() {
                    said.push_str(&format!("{{+{came}+}}"));
                }
            }
            Piece::Same(text) if at == 0 => said.push_str(&tail(text)),
            Piece::Same(text) if at == last => said.push_str(&head(text)),
            Piece::Same(text) if text.chars().count() <= 3 * CONTEXT => said.push_str(text),
            Piece::Same(text) => {
                let (start, end) = (head(text), tail(text));
                said.push_str(start.trim_end_matches('…'));
                said.push('…');
                said.push_str(end.trim_start_matches('…'));
            }
        }
    }
    said
}

/// A part of what `shown` says: unchanged text, or what went out and what came in at one place.
enum Piece {
    Same(String),
    Changed(String, String),
}

/// The start of an unchanged text before a change, as `shown` keeps it: about `CONTEXT` characters, from a word's
/// start, with `…` for what is left out.
fn tail(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= CONTEXT {
        return text.to_owned();
    }
    let kept = &chars[chars.len() - CONTEXT..];
    // (From the start of a word, unless the word is all there is.)
    let from = kept.iter().position(|c| c.is_whitespace()).filter(|at| at + 1 < kept.len()).map_or(0, |at| at + 1);
    format!("…{}", kept[from..].iter().collect::<String>())
}

/// The end of an unchanged text after a change, as `shown` keeps it: about `CONTEXT` characters, to a word's end, with
/// `…` for what is left out.
fn head(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= CONTEXT {
        return text.to_owned();
    }
    let kept = &chars[..CONTEXT];
    let to = kept.iter().rposition(|c| c.is_whitespace()).filter(|at| *at > 0).unwrap_or(kept.len());
    format!("{}…", kept[..to].iter().collect::<String>())
}

/// Builds a delta step by step: what is kept merged, and each change (between two kept stretches) said as one drop and
/// one put.
#[derive(Default)]
struct Builder {
    steps: Delta,
    dropped: usize,
    put: String,
}

impl Builder {
    fn keep(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.close_change();
        match self.steps.last_mut() {
            Some(Step::Keep(kept)) => *kept += n,
            _ => self.steps.push(Step::Keep(n)),
        }
    }

    fn drop(&mut self, n: usize) {
        self.dropped += n;
    }

    fn put(&mut self, text: &str) {
        self.put.push_str(text);
    }

    fn close_change(&mut self) {
        if self.dropped > 0 {
            self.steps.push(Step::Drop(std::mem::take(&mut self.dropped)));
        }
        if !self.put.is_empty() {
            self.steps.push(Step::Put(std::mem::take(&mut self.put)));
        }
    }

    fn finish(mut self) -> Delta {
        self.close_change();
        self.steps
    }
}

/// How many characters words hold.
fn length(words: &[&str]) -> usize {
    words.iter().map(|w| w.chars().count()).sum()
}

/// What kind of character a word is made of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Space,
    Other,
}

fn kind(c: char) -> Kind {
    if c.is_alphanumeric() || c == '_' {
        Kind::Word
    } else if c.is_whitespace() {
        Kind::Space
    } else {
        Kind::Other
    }
}

/// The length in bytes of the file's mark starting `rest`, if one does (as `marks` reads them: an attachment's
/// identifier between two `OBJECT`s).
fn mark_length(rest: &str) -> Option<usize> {
    let inner = rest.strip_prefix(OBJECT)?;
    let named = inner.get(..Id::LENGTH)?;
    let id = Id::parse(named).filter(|id| id.as_str() == named);
    (id.is_some() && inner[Id::LENGTH..].starts_with(OBJECT)).then(|| 2 * OBJECT.len_utf8() + Id::LENGTH)
}

/// A text cut into the words a delta is found by (see the module's doc); they make the text again, end to end.
fn words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let end = match mark_length(&text[at..]) {
            Some(length) => {
                while chars.next_if(|(i, _)| *i < at + length).is_some() {}
                at + length
            }
            None => {
                let mut end = at + c.len_utf8();
                let same = kind(c);
                if same != Kind::Other {
                    while let Some((i, next)) = chars.next_if(|(_, next)| kind(*next) == same) {
                        end = i + next.len_utf8();
                    }
                }
                end
            }
        };
        words.push(&text[at..end]);
    }
    words
}

/// A word of the versions compared: in both, only in the one before, or only in the next.
#[derive(Debug, PartialEq, Eq)]
enum Difference<'a> {
    Same(&'a str),
    Gone(&'a str),
    New(&'a str),
}

/// The shortest way from the words `a` to the words `b` (Myers' algorithm), in order; none if it takes more than
/// `MOST_CHANGES` words dropped and put.
fn differences<'a>(a: &[&'a str], b: &[&'a str]) -> Option<Vec<Difference<'a>>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let most = (n + m) as usize;
    // `v[offset + k]`: how far along `a` the furthest path on diagonal k (x - y) has come.
    let offset = most as isize + 1;
    let mut v = vec![0isize; 2 * most + 3];
    // Each round's `v` as it began (diagonals -d to d), to find the path back.
    let mut rounds: Vec<Vec<isize>> = Vec::new();
    let at = |v: &[isize], k: isize| v[(offset + k) as usize];
    let mut last = None;
    'rounds: for d in 0..=most as isize {
        if d as usize > MOST_CHANGES {
            return None;
        }
        rounds.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let mut x = if k == -d || (k != d && at(&v, k - 1) < at(&v, k + 1)) { at(&v, k + 1) } else { at(&v, k - 1) + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(offset + k) as usize] = x;
            if x >= n && y >= m {
                last = Some(d);
                break 'rounds;
            }
        }
    }
    let last = last?;
    let mut found = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=last).rev() {
        let round = &rounds[d as usize];
        let was = |k: isize| round[(k + d) as usize];
        let k = x - y;
        let from = if k == -d || (k != d && was(k - 1) < was(k + 1)) { k + 1 } else { k - 1 };
        let (from_x, from_y) = (was(from), was(from) - from);
        while x > from_x && y > from_y {
            x -= 1;
            y -= 1;
            found.push(Difference::Same(a[x as usize]));
        }
        if x == from_x {
            y -= 1;
            found.push(Difference::New(b[y as usize]));
        } else {
            x -= 1;
            found.push(Difference::Gone(a[x as usize]));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        found.push(Difference::Same(a[x as usize]));
    }
    found.reverse();
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The delta between two texts, checked to turn the first into the second, and to read back as kept.
    fn checked(before: &str, after: &str) -> Delta {
        let delta = between(before, after);
        assert_eq!(apply(before, &delta).unwrap(), after, "{before:?} → {after:?}: {delta:?}");
        assert_eq!(from_json(&to_json(&delta)).unwrap(), delta);
        delta
    }

    #[test]
    fn words_make_the_text_again() {
        let mark = polybius_protocol::marks::mark(crate::ids::f(12));
        let text = format!("Hello, world!  It's 3 o'clock\n\n— see {mark}and \u{FFFC}x snake_case");
        let cut = words(&text);
        assert_eq!(cut.concat(), text);
        assert!(cut.contains(&mark.as_str()) && cut.contains(&"snake_case") && cut.contains(&"\n\n"));
        assert!(cut.contains(&"\u{FFFC}"), "a lone object character is a character of its own: {cut:?}");
        assert!(words("").is_empty());
    }

    #[test]
    fn deltas_say_what_changed_compactly() {
        assert_eq!(
            checked("Hello world!", "Hello there!"),
            vec![Step::Keep(6), Step::Drop(5), Step::Put("there".into()), Step::Keep(1)]
        );
        assert_eq!(to_json(&between("Hello world!", "Hello there!")), r#"[6,-5,"there",1]"#);
        assert_eq!(checked("", "New."), vec![Step::Put("New.".into())]);
        assert_eq!(checked("Gone.", ""), vec![Step::Drop(5)]);
        assert_eq!(checked("Same.", "Same."), vec![Step::Keep(5)]);
        assert!(checked("", "").is_empty());
        // Whole words, and one change where words change side by side.
        assert_eq!(
            checked("can you check the build", "can you fix the tests"),
            vec![
                Step::Keep(8),
                Step::Drop(5),
                Step::Put("fix".into()),
                Step::Keep(5),
                Step::Drop(5),
                Step::Put("tests".into()),
            ]
        );
        // Characters, not bytes; a file's mark is never cut.
        assert_eq!(
            checked("Café ☕ ok", "Café 🍵 ok"),
            vec![Step::Keep(5), Step::Drop(1), Step::Put("🍵".into()), Step::Keep(3)]
        );
        let mark = |n| polybius_protocol::marks::mark(crate::ids::f(n));
        let delta = checked(&format!("see {} here", mark(12)), &format!("see {} here", mark(13)));
        assert_eq!(delta[1], Step::Drop(14));
    }

    #[test]
    fn every_kind_of_edit_comes_back_exactly() {
        let texts = [
            "",
            "A",
            "Can you check the build on dev?",
            "Can you fix the build on dev, please?",
            "Please fix the tests on dev.",
            "Line one\nLine two\n\nLine four",
            "Line one\nLine 2\nLine three\n\nLine four\n",
            "  spaced   out  ",
            "émojis 🎉🎉 and ünïcödé ✓",
            "a b c d e f g h i j k l m n o p",
            "p o n m l k j i h g f e d c b a",
            "\u{FFFC}k3j9x0aq2m7b\u{FFFC} the file, then \u{FFFC}a8b8c8d8e8f8\u{FFFC}",
        ];
        for before in texts {
            for after in texts {
                checked(before, after);
            }
        }
        // A message written anew, past the words looked for one by one: still exact.
        let long_before: String = (0..3_000).map(|i| format!("w{i} ")).collect();
        let long_after: String = (0..3_000).map(|i| format!("x{i} ")).collect();
        checked(&long_before, &long_after);
        checked(&long_before, &format!("{long_before}and one more"));
    }

    #[test]
    fn deltas_that_do_not_fit_are_refused() {
        let delta = between("Hello world!", "Hello there!");
        assert!(apply("Hello!", &delta).is_err());
        assert!(apply("Hello world! And more.", &delta).is_err());
        for damaged in ["", "{}", "[0]", "[1.5]", "[true]", "[[1]]"] {
            assert!(from_json(damaged).is_err(), "{damaged:?} was read");
        }
    }

    #[test]
    fn changes_shown_in_words_with_a_little_around() {
        let show = |before: &str, after: &str| shown(before, &between(before, after));
        assert_eq!(show("Can you check the build?", "Can you fix the build?"), "Can you [-check-]{+fix+} the build?");
        assert_eq!(show("Hello", "Hello there"), "Hello{+ there+}");
        assert_eq!(show("Same", "Same"), "(nothing changed)");
        let before = "This is a rather long message that goes on and on, with the one word to change right here, and \
                      then a long tail after it that nobody needs to see again.";
        let after = before.replace("right here", "over there");
        let said = show(before, &after);
        assert_eq!(said, "…with the one word to change [-right here-]{+over there+}, and then a long tail after…");
        // Two changes far apart: the long stretch between them is cut in its middle.
        let after = before.replace("rather", "very").replace("nobody", "no one");
        let said = show(before, &after);
        assert!(said.starts_with("This is a [-rather-]{+very+} long message") && said.contains("…"), "{said}");
        assert!(said.contains("[-nobody-]{+no one+} needs to see again."), "{said}");
    }
}
