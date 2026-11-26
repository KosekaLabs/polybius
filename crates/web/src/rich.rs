//! What a note's formatting writes beyond Markdown (the notes' editor, `public/notes/editor.js`, writes and reads it):
//! a span of text with its looks, `[words]{u color=red mark=yellow size=20}` (also `b`, `i` and `s` where Markdown's own
//! `**`, `*` and `~~` cannot stand), and a line's own place, `{align=center indent=1} ` at the start of its words (after a
//! heading's `#`s or a list's marker). Markdown renders them (`markdown.rs`: a span as its tags, a line's place on its
//! paragraph, heading or item) and a note's card shows its words alone (`plain`). Anything else in braces is text.

/// The colours text and its highlight may take: their names, kept in the note, in the palette's order.
pub const COLORS: [&str; 8] = ["red", "orange", "yellow", "green", "blue", "purple", "pink", "grey"];

/// The sizes text may take, in pixels (16 is the text's own).
pub const SIZES: [u32; 8] = [12, 14, 16, 18, 20, 24, 28, 32];

// The characters that stand for the marks while Markdown is parsed (private use: taken out of the source first).
const OPEN: char = '\u{E000}';
const LOOKS: char = '\u{E001}';
const CLOSE: char = '\u{E002}';
const PLACE: char = '\u{E003}';
const PLACED: char = '\u{E004}';

/// A span's looks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Looks {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Option<&'static str>,
    pub mark: Option<&'static str>,
    pub size: Option<u32>,
}

impl Looks {
    /// Reads `u color=red …`; `None` if any word is not a look (then the braces are text).
    pub fn read(words: &str) -> Option<Self> {
        let mut looks = Self::default();
        let mut any = false;
        for word in words.split_whitespace() {
            any = true;
            match word.split_once('=') {
                None => match word {
                    "b" => looks.bold = true,
                    "i" => looks.italic = true,
                    "u" => looks.underline = true,
                    "s" => looks.strike = true,
                    _ => return None,
                },
                Some(("color", name)) => looks.color = Some(*COLORS.iter().find(|c| **c == name)?),
                Some(("mark", name)) => looks.mark = Some(*COLORS.iter().find(|c| **c == name)?),
                Some(("size", px)) => looks.size = Some(*SIZES.iter().find(|s| s.to_string() == px)?),
                _ => return None,
            }
        }
        any.then_some(looks)
    }

    /// As a note writes them.
    pub fn written(&self) -> String {
        let mut words: Vec<String> = [(self.bold, "b"), (self.italic, "i"), (self.underline, "u"), (self.strike, "s")]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, word)| word.to_owned())
            .collect();
        words.extend(self.color.map(|c| format!("color={c}")));
        words.extend(self.mark.map(|c| format!("mark={c}")));
        words.extend(self.size.map(|px| format!("size={px}")));
        words.join(" ")
    }

    /// Its opening tags, and its closing ones.
    fn tags(&self) -> (String, String) {
        let mut open = String::new();
        let mut close = String::new();
        let mut class = Vec::new();
        if let Some(color) = self.color {
            class.push(format!("rich-color-{color}"));
        }
        if let Some(mark) = self.mark {
            class.push(format!("rich-mark-{mark}"));
        }
        let style = self.size.map(|px| format!(r#" style="font-size:{px}px""#)).unwrap_or_default();
        open.push_str(&format!(r#"<span class="rich {}"{style}>"#, class.join(" ")));
        for (on, tag) in [(self.bold, "strong"), (self.italic, "em"), (self.underline, "u"), (self.strike, "s")] {
            if on {
                open.push_str(&format!("<{tag}>"));
                close.insert_str(0, &format!("</{tag}>"));
            }
        }
        close.push_str("</span>");
        (open, close)
    }
}

/// A line's place: how it is aligned, and how far in it stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub align: Option<&'static str>,
    pub indent: u8,
}

impl Place {
    /// Reads `align=center indent=1`; `None` if any word is not part of a place.
    pub fn read(words: &str) -> Option<Self> {
        let mut place = Self::default();
        let mut any = false;
        for word in words.split_whitespace() {
            any = true;
            match word.split_once('=')? {
                ("align", how) => place.align = Some(*["left", "center", "right"].iter().find(|a| **a == how)?),
                ("indent", n) => place.indent = n.parse::<u8>().ok().filter(|n| (1..=8).contains(n))?,
                _ => return None,
            }
        }
        any.then_some(place)
    }

    /// The class it gives its paragraph, heading or item.
    pub fn class(&self) -> String {
        let mut class = Vec::new();
        if let Some(align) = self.align {
            class.push(format!("rich-align-{align}"));
        }
        if self.indent > 0 {
            class.push(format!("rich-indent-{}", self.indent));
        }
        class.join(" ")
    }
}

/// A span found at `at` in `text` (its `[`): its words' range, its looks, and where it ends (after its `}`).
fn span_at(text: &str, at: usize) -> Option<(std::ops::Range<usize>, Looks, usize)> {
    let bytes = text.as_bytes();
    let mut i = at + 1;
    // Its words: to the first `]` not escaped, on its line.
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b']' => break,
            b'\n' | b'[' => return None,
            _ => i += 1,
        }
    }
    if i >= bytes.len() || bytes.get(i + 1) != Some(&b'{') || i == at + 1 {
        return None;
    }
    let end = text[i + 2..].find(['}', '\n']).map(|n| n + i + 2)?;
    if bytes[end] != b'}' {
        return None;
    }
    let looks = Looks::read(&text[i + 2..end])?;
    Some((at + 1..i, looks, end + 1))
}

/// A line's place at its words' start (`{align=… indent=…} `): the place, and how many bytes it takes.
fn place_at(words: &str) -> Option<(Place, usize)> {
    let rest = words.strip_prefix('{')?;
    let end = rest.find(['}', '\n'])?;
    if !rest[end..].starts_with('}') {
        return None;
    }
    let place = Place::read(&rest[..end])?;
    let taken = 1 + end + 1 + usize::from(rest[end + 1..].starts_with(' '));
    Some((place, taken))
}

/// Where a line's words start: after its indent, a heading's `#`s or a list's marker (and a task's box).
fn words_start(line: &str) -> usize {
    let trimmed = line.trim_start_matches(' ');
    let mut at = line.len() - trimmed.len();
    let rest = &line[at..];
    let hashes = rest.len() - rest.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) && rest[hashes..].starts_with(' ') {
        return at + hashes + 1;
    }
    let marker = if rest.starts_with("- ") || rest.starts_with("* ") || rest.starts_with("+ ") {
        2
    } else {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if (1..=9).contains(&digits) && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(") ")) {
            digits + 2
        } else {
            0
        }
    };
    at += marker;
    if marker > 0 {
        let after = &line[at..];
        if after.starts_with("[ ] ") || after.starts_with("[x] ") || after.starts_with("[X] ") {
            at += 4;
        }
    }
    at
}

/// Walks a note's lines outside code (fenced blocks and code spans), handing each piece of text to `text` and code
/// as it is to `code`.
fn walk(
    source: &str,
    mut line_start: impl FnMut(&str) -> Option<(String, usize)>,
    mut text: impl FnMut(&str, &mut String),
) -> String {
    let mut out = String::with_capacity(source.len());
    let mut fence: Option<String> = None;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let marker: String = trimmed.chars().take_while(|c| *c == '`' || *c == '~').collect();
        if let Some(open) = &fence {
            if marker.len() >= open.len() && marker.starts_with(&open[..1]) && trimmed[marker.len()..].trim().is_empty() {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        if marker.len() >= 3 && marker.chars().all(|c| c == marker.chars().next().unwrap_or('`')) {
            fence = Some(marker);
            out.push_str(line);
            continue;
        }
        // The line's start (its marker, then its place), then its words, code spans kept as they are.
        let start = words_start(line);
        out.push_str(&line[..start]);
        let mut rest = &line[start..];
        if let Some((written, taken)) = line_start(rest) {
            out.push_str(&written);
            rest = &rest[taken..];
        }
        let mut chunk = String::new();
        let mut parts = rest.split('`');
        let mut in_code = false;
        let mut first = true;
        for part in parts.by_ref() {
            if !first {
                out.push('`');
            }
            first = false;
            if in_code {
                out.push_str(part);
            } else {
                chunk.clear();
                text(part, &mut chunk);
                out.push_str(&chunk);
            }
            in_code = !in_code;
        }
    }
    out
}

/// Every span in `text`, written by `write(words, looks)`; the rest as it is.
fn spans(text: &str, out: &mut String, write: &mut impl FnMut(&str, &Looks, &mut String)) {
    let mut at = 0;
    while let Some(found) = text[at..].find('[').map(|n| n + at) {
        // (An escaped bracket is text.)
        if found > 0 && text.as_bytes()[found - 1] == b'\\' {
            out.push_str(&text[at..=found]);
            at = found + 1;
            continue;
        }
        match span_at(text, found) {
            Some((words, looks, end)) => {
                out.push_str(&text[at..found]);
                write(&text[words], &looks, out);
                at = end;
            }
            None => {
                out.push_str(&text[at..=found]);
                at = found + 1;
            }
        }
    }
    out.push_str(&text[at..]);
}

/// A note's Markdown with its marks put in characters of their own, for `markdown.rs` to read as it renders: a span's
/// looks and a line's place, written as they were (words Markdown leaves alone), between those characters.
pub fn for_rendering(source: &str) -> String {
    let source: String = source.chars().filter(|c| !(OPEN..=PLACED).contains(c)).collect();
    walk(
        &source,
        |words| {
            let (_, taken) = place_at(words)?;
            let inside = words[1..taken].trim_end().trim_end_matches('}');
            Some((format!("{PLACE}{inside}{PLACED}"), taken))
        },
        |text, out| {
            spans(text, out, &mut |words, looks, out| {
                out.push(OPEN);
                out.push_str(&looks.written());
                out.push(LOOKS);
                out.push_str(words);
                out.push(CLOSE);
            })
        },
    )
}

/// A note's words without its marks (a card shows them so).
pub fn plain(source: &str) -> String {
    walk(
        &source.replace(['\u{E000}', '\u{E001}', '\u{E002}', '\u{E003}', '\u{E004}'], ""),
        |words| place_at(words).map(|(_, taken)| (String::new(), taken)),
        |text, out| spans(text, out, &mut |words, _, out| out.push_str(words)),
    )
}

/// A piece of rendered text, split where the marks are.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Words(&'a str),
    /// A span opens, with these looks: its tags, and the ones that close it.
    Open(String, String),
    /// The span opened last closes.
    Close,
    /// A line's place: the class its paragraph, heading or item takes.
    Place(String),
}

/// Splits a text event of `for_rendering`'s output into its words and its marks.
pub fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(at) = rest.find([OPEN, CLOSE, PLACE]) else {
            out.push(Piece::Words(rest));
            break;
        };
        if at > 0 {
            out.push(Piece::Words(&rest[..at]));
        }
        let mark = rest[at..].chars().next().unwrap_or(OPEN);
        let after = &rest[at + mark.len_utf8()..];
        let upto = |end: char| after.find(end).map_or((after, ""), |n| (&after[..n], &after[n + end.len_utf8()..]));
        match mark {
            OPEN => {
                let (words, next) = upto(LOOKS);
                let (open, close) = Looks::read(words).unwrap_or_default().tags();
                out.push(Piece::Open(open, close));
                rest = next;
            }
            PLACE => {
                let (words, next) = upto(PLACED);
                out.push(Piece::Place(Place::read(words).unwrap_or_default().class()));
                rest = next;
            }
            _ => {
                out.push(Piece::Close);
                rest = after;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_and_places_are_read_only_when_every_word_is_known() {
        let looks = Looks::read("u color=red mark=yellow size=20 b").unwrap();
        assert!(looks.underline && looks.bold && !looks.italic);
        assert_eq!((looks.color, looks.mark, looks.size), (Some("red"), Some("yellow"), Some(20)));
        assert_eq!(Looks::read("u colour=red"), None);
        assert_eq!(Looks::read("size=19"), None);
        assert_eq!(Looks::read(""), None);
        assert_eq!(Place::read("align=center indent=2").unwrap().class(), "rich-align-center rich-indent-2");
        assert_eq!(Place::read("align=middle"), None);
    }

    #[test]
    fn a_card_shows_the_words_alone() {
        let note = "{align=center} [Hello]{u color=red} world\n- [ ] {indent=1} [buy]{mark=yellow} milk\n`[x]{u}` stays";
        assert_eq!(plain(note), "Hello world\n- [ ] buy milk\n`[x]{u}` stays");
        // Braces that are not marks are text.
        assert_eq!(plain("a [link](x) and [x]{y} and {align=up}"), "a [link](x) and [x]{y} and {align=up}");
        assert_eq!(plain("```\n[x]{u}\n```\n[x]{u}"), "```\n[x]{u}\n```\nx");
    }

    #[test]
    fn rendering_marks_split_into_words_and_tags() {
        let marked = for_rendering("# {align=right} Title\n[a\\]b]{u size=20} c");
        let lines: Vec<&str> = marked.lines().collect();
        assert_eq!(
            pieces(lines[0].trim_start_matches("# ")),
            vec![Piece::Place("rich-align-right".into()), Piece::Words("Title")]
        );
        assert_eq!(
            pieces(lines[1]),
            vec![
                Piece::Open(r#"<span class="rich " style="font-size:20px"><u>"#.into(), "</u></span>".into()),
                Piece::Words("a\\]b"),
                Piece::Close,
                Piece::Words(" c"),
            ]
        );
    }
}
