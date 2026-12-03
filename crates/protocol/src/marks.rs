//! Where a message's files sit in its text. A file placed in the text as it was written ("look at this [picture] and
//! tell me…") leaves a mark there in the message's body: U+FFFC (the object replacement character), the attachment's
//! identifier, and U+FFFC again (`\u{FFFC}k3j9x0aq2m7b\u{FFFC}`). Markdown gives the character no meaning, nobody types
//! it (the message box drops it from what is typed or pasted), and a mark names its file, so the server checks every
//! mark against the message's own attachments and keeps each one once (a voice message too, where it was recorded:
//! its pill plays there). Clients show a file where its mark is; a message without marks (older ones, and those posted
//! by tools that place nothing) has its files after its text. A U+FFFC that starts no mark is no character of the text.
//!
//! A draft is kept otherwise while it is written: one bare U+FFFC where each file sits, its files in that order
//! (`Draft`); `marks_from_places` turns that into marks.

use crate::Id;

/// The character that opens and closes a mark (and, in a draft, stands for each file).
pub const OBJECT: char = '\u{FFFC}';

/// What a message's body is made of: text, and the marks of the files placed in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    File(Id),
}

/// The mark of the attachment `id`, as it sits in a message's body.
pub fn mark(id: Id) -> String {
    format!("{OBJECT}{id}{OBJECT}")
}

/// The mark starting `rest` (which starts with `OBJECT`), if one does: its identifier and its length in bytes.
fn mark_at(rest: &str) -> Option<(Id, usize)> {
    let inner = rest.strip_prefix(OBJECT)?;
    let named = inner.get(..Id::LENGTH)?;
    if !inner[Id::LENGTH..].starts_with(OBJECT) {
        return None;
    }
    let id = Id::parse(named).filter(|id| id.as_str() == named)?;
    Some((id, 2 * OBJECT.len_utf8() + Id::LENGTH))
}

/// A body cut into its text and its marks, in order. A U+FFFC that starts no mark is left out.
pub fn parts(body: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(OBJECT) {
        if at > 0 {
            parts.push(Part::Text(&rest[..at]));
        }
        match mark_at(&rest[at..]) {
            Some((id, len)) => {
                parts.push(Part::File(id));
                rest = &rest[at + len..];
            }
            None => rest = &rest[at + OBJECT.len_utf8()..],
        }
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest));
    }
    parts
}

/// The attachments a body places, in order (each as often as it is marked).
pub fn placed(body: &str) -> Vec<Id> {
    parts(body)
        .into_iter()
        .filter_map(|part| match part {
            Part::File(id) => Some(id),
            Part::Text(_) => None,
        })
        .collect()
}

/// Whether a body holds a mark, or any U+FFFC at all.
pub fn has_marks(body: &str) -> bool {
    body.contains(OBJECT)
}

/// A body with each mark written as `with` says (nothing, for `None`), and no stray U+FFFC.
pub fn replace(body: &str, mut with: impl FnMut(Id) -> Option<String>) -> String {
    if !has_marks(body) {
        return body.to_owned();
    }
    let mut out = String::with_capacity(body.len());
    for part in parts(body) {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::File(id) => {
                if let Some(shown) = with(id) {
                    out.push_str(&shown);
                }
            }
        }
    }
    out
}

/// A body as it is kept: the marks of the attachments `placeable` accepts, each once (the first), and nothing else of
/// U+FFFC.
pub fn clean(body: &str, placeable: impl Fn(Id) -> bool) -> String {
    let mut seen = Vec::new();
    replace(body, |id| {
        if placeable(id) && !seen.contains(&id) {
            seen.push(id);
            Some(mark(id))
        } else {
            None
        }
    })
}

/// A draft's text (one bare U+FFFC where each file sits) with marks instead: the n-th character becomes the mark of
/// the n-th file when it has an id to place (`None`: a file not uploaded), else it goes. Each file
/// is placed once.
pub fn marks_from_places(text: &str, files: &[Option<Id>]) -> String {
    let mut files = files.iter();
    let mut seen = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != OBJECT {
            out.push(c);
        } else if let Some(Some(id)) = files.next()
            && !seen.contains(id)
        {
            seen.push(*id);
            out.push_str(&mark(*id));
        } else if !out.is_empty()
            && !out.ends_with(char::is_whitespace)
            && chars.peek().is_some_and(|next| !next.is_whitespace() && *next != OBJECT)
        {
            // (A file left out keeps the words on either side of it apart: no space stood for it in the text.)
            out.push(' ');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    /// The attachment numbered `n` once, as a test names one.
    fn f(n: i64) -> Id {
        Id::of_number(Kind::Attachment, n)
    }

    #[test]
    fn a_file_left_out_keeps_the_words_apart() {
        let text = format!("hello{OBJECT}world, then {OBJECT} and{OBJECT}");
        assert_eq!(marks_from_places(&text, &[None, None, None]), "hello world, then  and");
        assert_eq!(marks_from_places(&text, &[Some(f(7)), None, None]), format!("hello{}world, then  and", mark(f(7))));
    }

    #[test]
    fn marks_round_trip() {
        let body = format!("Look at {} and tell me.", mark(f(42)));
        assert_eq!(parts(&body), vec![Part::Text("Look at "), Part::File(f(42)), Part::Text(" and tell me.")]);
        assert_eq!(placed(&body), vec![f(42)]);
        assert_eq!(replace(&body, |id| Some(format!("[{id}]"))), format!("Look at [{}] and tell me.", f(42)));
    }

    #[test]
    fn marks_side_by_side_and_at_the_ends() {
        let body = format!("{}{} two {}", mark(f(1)), mark(f(22)), mark(f(333)));
        assert_eq!(parts(&body), vec![Part::File(f(1)), Part::File(f(22)), Part::Text(" two "), Part::File(f(333))]);
    }

    #[test]
    fn a_stray_object_character_is_no_text() {
        // Alone, before a mark, without its closing character, empty, a number (marks before identifiers), uppercase,
        // or too long.
        let seven = mark(f(7));
        assert_eq!(parts("a\u{FFFC}b"), vec![Part::Text("a"), Part::Text("b")]);
        assert_eq!(parts(&format!("\u{FFFC}{seven}")), vec![Part::File(f(7))]);
        assert_eq!(parts("\u{FFFC}12 apples"), vec![Part::Text("12 apples")]);
        assert_eq!(replace("\u{FFFC}\u{FFFC}x", |_| None), "x");
        assert_eq!(replace("\u{FFFC}0\u{FFFC}", |_| Some("!".into())), "0");
        assert_eq!(replace("\u{FFFC}42\u{FFFC}", |_| Some("!".into())), "42");
        assert!(placed(&seven.to_uppercase()).is_empty());
        let long = format!("\u{FFFC}{}a\u{FFFC}", f(7));
        assert!(placed(&long).is_empty());
        // What follows a mark stays text.
        assert_eq!(parts(&format!("{}5", mark(f(4)))), vec![Part::File(f(4)), Part::Text("5")]);
    }

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(parts("Hello"), vec![Part::Text("Hello")]);
        assert_eq!(replace("Hello", |_| None), "Hello");
        assert!(!has_marks("Hello"));
    }

    #[test]
    fn cleaning_keeps_each_placeable_mark_once() {
        let body = format!("{} {} {} {}\u{FFFC}", mark(f(1)), mark(f(2)), mark(f(1)), mark(f(9)));
        assert_eq!(clean(&body, |id| id != f(9)), format!("{} {}  ", mark(f(1)), mark(f(2))));
    }

    #[test]
    fn a_drafts_places_become_marks() {
        let text = "Look \u{FFFC} and \u{FFFC}\u{FFFC} or \u{FFFC}";
        let files = [Some(f(5)), None, Some(f(5)), Some(f(8))];
        assert_eq!(marks_from_places(text, &files), format!("Look {} and  or {}", mark(f(5)), mark(f(8))));
        // Characters past the files go.
        assert_eq!(marks_from_places("a\u{FFFC}b\u{FFFC}", &[Some(f(3))]), format!("a{}b", mark(f(3))));
    }
}
