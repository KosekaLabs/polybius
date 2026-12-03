//! Where a message's files sit in its text. A file placed in the text as it was written ("look at this [picture] and
//! tell me…") leaves a mark there in the message's body: U+FFFC (the object replacement character), the attachment's
//! id in ASCII digits, and U+FFFC again (`\u{FFFC}42\u{FFFC}`). Markdown gives the character no meaning, nobody types
//! it (the message box drops it from what is typed or pasted), and a mark names its file, so the server checks every
//! mark against the message's own attachments and keeps each one once (a voice message too, where it was recorded:
//! its pill plays there). Clients show a file where its mark is; a message without marks (older ones, and those posted
//! by tools that place nothing) has its files after its text. A U+FFFC that starts no mark is no character of the text.
//!
//! A draft is kept otherwise while it is written: one bare U+FFFC where each file sits, its files in that order
//! (`Draft`); `marks_from_places` turns that into marks.

use crate::OldId;

/// The character that opens and closes a mark (and, in a draft, stands for each file).
pub const OBJECT: char = '\u{FFFC}';

/// The most digits a mark's id has (any `OldId` above zero fits).
const MAX_DIGITS: usize = 18;

/// What a message's body is made of: text, and the marks of the files placed in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    File(OldId),
}

/// The mark of the attachment `id`, as it sits in a message's body.
pub fn mark(id: OldId) -> String {
    format!("{OBJECT}{id}{OBJECT}")
}

/// The mark starting `rest` (which starts with `OBJECT`), if one does: its id and its length in bytes.
fn mark_at(rest: &str) -> Option<(OldId, usize)> {
    let inner = rest.strip_prefix(OBJECT)?;
    let digits = inner.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > MAX_DIGITS || !inner[digits..].starts_with(OBJECT) {
        return None;
    }
    let id: OldId = inner[..digits].parse().ok()?;
    (id > 0).then_some((id, 2 * OBJECT.len_utf8() + digits))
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
pub fn placed(body: &str) -> Vec<OldId> {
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
pub fn replace(body: &str, mut with: impl FnMut(OldId) -> Option<String>) -> String {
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
pub fn clean(body: &str, placeable: impl Fn(OldId) -> bool) -> String {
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
pub fn marks_from_places(text: &str, files: &[Option<OldId>]) -> String {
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

    #[test]
    fn a_file_left_out_keeps_the_words_apart() {
        let text = format!("hello{OBJECT}world, then {OBJECT} and{OBJECT}");
        assert_eq!(marks_from_places(&text, &[None, None, None]), "hello world, then  and");
        assert_eq!(marks_from_places(&text, &[Some(7), None, None]), format!("hello{}world, then  and", mark(7)));
    }

    #[test]
    fn marks_round_trip() {
        let body = format!("Look at {} and tell me.", mark(42));
        assert_eq!(parts(&body), vec![Part::Text("Look at "), Part::File(42), Part::Text(" and tell me.")]);
        assert_eq!(placed(&body), vec![42]);
        assert_eq!(replace(&body, |id| Some(format!("[{id}]"))), "Look at [42] and tell me.");
    }

    #[test]
    fn marks_side_by_side_and_at_the_ends() {
        let body = format!("{}{} two {}", mark(1), mark(22), mark(333));
        assert_eq!(parts(&body), vec![Part::File(1), Part::File(22), Part::Text(" two "), Part::File(333)]);
    }

    #[test]
    fn a_stray_object_character_is_no_text() {
        // Alone, before a mark, without its closing character, empty, with no digits or too many.
        assert_eq!(parts("a\u{FFFC}b"), vec![Part::Text("a"), Part::Text("b")]);
        assert_eq!(parts("\u{FFFC}\u{FFFC}7\u{FFFC}"), vec![Part::File(7)]);
        assert_eq!(parts("\u{FFFC}12 apples"), vec![Part::Text("12 apples")]);
        assert_eq!(replace("\u{FFFC}\u{FFFC}x", |_| None), "x");
        assert_eq!(replace("\u{FFFC}0\u{FFFC}", |_| Some("!".into())), "0");
        let long = format!("\u{FFFC}{}\u{FFFC}", "9".repeat(19));
        assert!(placed(&long).is_empty());
        // Digits after a mark stay text.
        assert_eq!(parts(&format!("{}5", mark(4))), vec![Part::File(4), Part::Text("5")]);
    }

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(parts("Hello"), vec![Part::Text("Hello")]);
        assert_eq!(replace("Hello", |_| None), "Hello");
        assert!(!has_marks("Hello"));
    }

    #[test]
    fn cleaning_keeps_each_placeable_mark_once() {
        let body = format!("{} {} {} {}\u{FFFC}", mark(1), mark(2), mark(1), mark(9));
        assert_eq!(clean(&body, |id| id != 9), format!("{} {}  ", mark(1), mark(2)));
    }

    #[test]
    fn a_drafts_places_become_marks() {
        let text = "Look \u{FFFC} and \u{FFFC}\u{FFFC} or \u{FFFC}";
        let files = [Some(5), None, Some(5), Some(8)];
        assert_eq!(marks_from_places(text, &files), format!("Look {} and  or {}", mark(5), mark(8)));
        // Characters past the files go.
        assert_eq!(marks_from_places("a\u{FFFC}b\u{FFFC}", &[Some(3)]), format!("a{}b", mark(3)));
    }
}
