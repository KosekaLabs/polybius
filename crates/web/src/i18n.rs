//! The interface's words in the person's language. The words are written in English in the code, and each English
//! sentence is its own key (as gettext does): `tr("Save the profile")` gives it in the language shown, and English needs
//! no file. Every other language is one file, `locales/<code>.json`, a flat map from each English sentence to its
//! translation, built into the client; `locales/README.md` says how to add a sentence or a language, and lists the words
//! each translation keeps to.
//!
//! The language is the one the person chose in the settings (kept on their account, so it follows them from device to
//! device, and on each device for the first paint), else the browser's. It is set once, as the page starts and before
//! anything shows; choosing another reloads the page (`settings.rs`), which loses nothing (what is being written is
//! kept as for any reload), rather than rebuild every view in place.
//!
//! Sentences with something in them name it in braces (`trf("Idle for {time}", &[("time", &span)])`); counts take the
//! sentence for one and the sentence for several (`plural(n, "{n} file", "{n} files")`), the language deciding which
//! (French says "0 fichier"). The JavaScript islands read the same map (`window.polybiusStrings`, set here) through a
//! `tr` of their own.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::Display,
};

/// Where a device keeps the language chosen (the account's choice, as last heard), for the first paint: a code, or
/// `auto` for the browser's.
const LANGUAGE_KEY: &str = "polybius-language";
/// Where a page that reloads for a new language asks the next one to open the settings again.
const REOPEN_KEY: &str = "polybius-reopen-settings";

/// A language the interface is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    French,
}

impl Language {
    /// Every language, in the order the settings offer them.
    pub const ALL: [Language; 2] = [Language::English, Language::French];

    /// Its code, as the account and `<html lang>` keep it.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::French => "fr",
        }
    }

    /// Its name in itself, as a person looking for their own language reads it.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::French => "Français",
        }
    }

    /// The language a code or a browser's language tag means (`fr`, `fr-CA`, `en_GB`), if the interface has it.
    pub fn from_code(code: &str) -> Option<Language> {
        let primary = code.trim().split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
        Language::ALL.into_iter().find(|l| l.code() == primary)
    }

    /// Its file, as written (none for English, the code's own).
    fn source(self) -> Option<&'static str> {
        FILES.iter().find(|(language, _)| *language == self).map(|(_, source)| *source)
    }

    /// Its translations, from English (none for English itself), read from its file the first time.
    fn table(self) -> Option<&'static HashMap<&'static str, &'static str>> {
        let source = self.source()?;
        Some(TABLES.with(|tables| *tables.borrow_mut().entry(self).or_insert_with(|| read_table(source))))
    }

    /// The mark between a number's whole part and its decimals: a point in English, a comma in French.
    fn decimal_mark(self) -> char {
        match self {
            Language::English => '.',
            Language::French => ',',
        }
    }

    /// Whether a count takes the sentence for one: 1 in English; 0 and 1 in French.
    fn singular(self, count: u64) -> bool {
        match self {
            Language::English => count == 1,
            Language::French => count <= 1,
        }
    }
}

/// Each language's file but English's, as written (also handed to the JavaScript islands).
const FILES: [(Language, &str); 1] = [(Language::French, include_str!("../locales/fr.json"))];

/// A translation file read into a map. The map lives as long as the page, so a translation is a `&'static str` like
/// the English it replaces.
fn read_table(source: &str) -> Table {
    let entries: HashMap<String, String> = serde_json::from_str(source).unwrap_or_default();
    let table = entries
        .into_iter()
        .map(|(english, translated)| (&*english.leak(), &*translated.leak()))
        .collect::<HashMap<&'static str, &'static str>>();
    Box::leak(Box::new(table))
}

type Table = &'static HashMap<&'static str, &'static str>;

thread_local! {
    static CURRENT: Cell<Language> = const { Cell::new(Language::English) };
    /// The current language's translations (none for English).
    static TABLE: Cell<Option<Table>> = const { Cell::new(None) };
    /// Each language's translations, once read.
    static TABLES: RefCell<HashMap<Language, Table>> = RefCell::new(HashMap::new());
    /// The locale dates, times and numbers are written in (`Intl`): the browser's own when it is in the language shown
    /// (keeping its region: `en-GB`, `fr-CA`), else the language's code.
    static LOCALE: RefCell<String> = RefCell::new("en".to_owned());
}

/// The language the interface shows.
pub fn current() -> Language {
    CURRENT.with(Cell::get)
}

/// The locale for `Intl` and `toLocale…String`: dates, times and numbers as the language shown writes them (24-hour
/// in French).
pub fn locale() -> String {
    LOCALE.with(|l| l.borrow().clone())
}

/// An English sentence of the interface, in the language shown.
pub fn tr(english: &'static str) -> &'static str {
    TABLE.with(Cell::get).and_then(|t| t.get(english).copied()).unwrap_or(english)
}

/// A short word that means another thing elsewhere (the state "Open" of a pull request, and the button "Open"), which
/// another language says each its own way: its key names what it is said of before a `|` (`tr("pull request|Open")`),
/// so each has its own translation, and this gives the word alone (`in_context(tr("pull request|Open"))`: "Open" in
/// English, "Ouverte" in French).
pub fn in_context(words: &'static str) -> &'static str {
    words.split_once('|').map_or(words, |(_, word)| word)
}

/// A sentence with something in it, in the language shown: each `{name}` is replaced by its value.
pub fn trf(english: &'static str, values: &[(&str, &dyn Display)]) -> String {
    fill(tr(english), values)
}

/// A count of something, in the language shown: the sentence for one or the one for several, as the language counts,
/// with `{n}` the count.
pub fn plural<N: TryInto<u64> + Display + Copy>(count: N, one: &'static str, other: &'static str) -> String {
    pluralf(count, one, other, &[])
}

/// A count with something else in its sentence: as `plural`, each other `{name}` replaced by its value.
pub fn pluralf<N: TryInto<u64> + Display + Copy>(
    count: N,
    one: &'static str,
    other: &'static str,
    values: &[(&str, &dyn Display)],
) -> String {
    let language = current();
    let singular = count.try_into().ok().is_some_and(|n| language.singular(n));
    let words = if singular { tr(one) } else { tr(other) };
    let mut all: Vec<(&str, &dyn Display)> = vec![("n", &count)];
    all.extend_from_slice(values);
    fill(words, &all)
}

/// A number with `places` decimals, written with the language's decimal mark: `1.5` in English, `1,5` in French (for
/// sizes, rates, temperatures; counts need no decimals).
pub fn decimal(value: f64, places: usize) -> String {
    let written = format!("{value:.places$}");
    match current().decimal_mark() {
        '.' => written,
        mark => written.replace('.', &mark.to_string()),
    }
}

/// A large count, short: `850`, `1.2K`, `34K`, `200K`, `1M`, `1.5M` in English; `1,2 k`, `200 k`, `1 M` in French
/// (`locales/README.md`). One decimal below ten thousands or ten millions where it is not whole, none above.
pub fn compact(n: u64) -> String {
    // (Rounded to a tenth first, so 999,960 says 1M, not 1000K.)
    let short = |value: f64| {
        let tenths = (value * 10.0).round() / 10.0;
        if tenths >= 10.0 || tenths.fract() == 0.0 { decimal(tenths.round(), 0) } else { decimal(tenths, 1) }
    };
    let thousands = n as f64 / 1_000.0;
    match n {
        n if n < 1_000 => n.to_string(),
        _ if (thousands * 10.0).round() / 10.0 < 1_000.0 && thousands.round() < 1_000.0 => {
            trf("{n}K", &[("n", &short(thousands))])
        }
        n => trf("{n}M", &[("n", &short(n as f64 / 1_000_000.0))]),
    }
}

/// How the language shown says Polybius's own sentences, those the server sends (see `polybius_protocol::words`): each
/// found by its English, as `tr` finds the interface's.
struct Shown;

impl polybius_protocol::words::Language for Shown {
    fn translate<'a>(&self, english: &'a str) -> &'a str {
        TABLE.with(Cell::get).and_then(|t| t.get(english).copied()).unwrap_or(english)
    }

    fn singular(&self, n: i64) -> bool {
        u64::try_from(n).is_ok_and(|n| current().singular(n))
    }
}

/// A sentence of Polybius's the server sent with its values (a notice's, a problem's), in the language shown.
pub fn said(words: &polybius_protocol::words::Words) -> String {
    words.render(&Shown)
}

/// A notice of Polybius's (a message's), in the language shown.
pub fn notice(notice: &polybius_protocol::words::Notice) -> String {
    notice.render(&Shown)
}

/// A sentence the server sent as it is (an update's step, a problem, the name of a choice): in the language shown when
/// it is one of Polybius's sentences word for word, else as it came.
pub fn server(text: &str) -> String {
    use polybius_protocol::words::Language;
    Shown.translate(text).to_owned()
}

/// What a message says, as it shows: a notice in the language shown, else its text as written.
pub fn body_of(message: &polybius_protocol::Message) -> String {
    message.notice.as_ref().map_or_else(|| message.body.clone(), notice)
}

/// `words` with each `{name}` replaced by its value (an unknown name stays as written).
fn fill(words: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut filled = String::with_capacity(words.len() + 16);
    let mut rest = words;
    while let Some(start) = rest.find('{') {
        filled.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let named = after.find('}').and_then(|end| {
            let name = &after[..end];
            values.iter().find(|(n, _)| *n == name).map(|(_, value)| (value, end))
        });
        match named {
            Some((value, end)) => {
                filled.push_str(&value.to_string());
                rest = &after[end + 1..];
            }
            None => {
                filled.push('{');
                rest = after;
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// What a person chose: a language, or the browser's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Automatic,
    Chosen(Language),
}

impl Choice {
    /// The choice as the account keeps it: a code, or empty for the browser's.
    pub fn code(self) -> &'static str {
        match self {
            Choice::Automatic => "",
            Choice::Chosen(language) => language.code(),
        }
    }

    /// The choice an account's code means. A language this page does not have (chosen on a newer one) counts as the
    /// browser's.
    pub fn from_account(code: Option<&str>) -> Choice {
        code.and_then(Language::from_code).map_or(Choice::Automatic, Choice::Chosen)
    }

    /// The language shown for this choice.
    pub fn language(self) -> Language {
        match self {
            Choice::Chosen(language) => language,
            Choice::Automatic => browser_language(),
        }
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// The languages the browser asks for, most wanted first.
fn browser_tags() -> Vec<String> {
    let Some(navigator) = web_sys::window().map(|w| w.navigator()) else { return Vec::new() };
    let mut tags: Vec<String> = navigator.languages().iter().filter_map(|tag| tag.as_string()).collect();
    if tags.is_empty()
        && let Some(tag) = navigator.language()
    {
        tags.push(tag);
    }
    tags
}

/// The language of the browser's that the interface has (the first it asks for), else English.
pub fn browser_language() -> Language {
    browser_tags().iter().find_map(|tag| Language::from_code(tag)).unwrap_or(Language::English)
}

/// The choice kept on this device (the account's, as last heard), the browser's if none.
pub fn chosen() -> Choice {
    let kept = storage().and_then(|s| s.get_item(LANGUAGE_KEY).ok().flatten());
    match kept.as_deref() {
        None | Some("auto") => Choice::Automatic,
        Some(code) => Choice::from_account(Some(code)),
    }
}

/// Keeps a choice on this device, for the first paint of the next page.
pub fn keep(choice: Choice) {
    if let Some(s) = storage() {
        let code = match choice {
            Choice::Automatic => "auto",
            Choice::Chosen(language) => language.code(),
        };
        let _ = s.set_item(LANGUAGE_KEY, code);
    }
}

/// Shows the interface in `language` from now on: the words made from here on, the page's `lang`, the locale of dates
/// and times, and the islands' words. Set before anything shows (the views made earlier keep their words).
fn show(language: Language) {
    CURRENT.with(|c| c.set(language));
    TABLE.with(|t| t.set(language.table()));
    let tags = browser_tags();
    let locale = tags
        .iter()
        .find(|tag| Language::from_code(tag) == Some(language))
        .cloned()
        .unwrap_or_else(|| language.code().to_owned());
    LOCALE.with(|l| *l.borrow_mut() = locale);
    let Some(window) = web_sys::window() else { return };
    if let Some(root) = window.document().and_then(|d| d.document_element()) {
        let _ = root.set_attribute("lang", language.code());
    }
    let strings =
        language.source().and_then(|source| js_sys::JSON::parse(source).ok()).unwrap_or_else(|| js_sys::Object::new().into());
    let _ = js_sys::Reflect::set(&window, &"polybiusStrings".into(), &strings);
    let _ = js_sys::Reflect::set(&window, &"polybiusLanguage".into(), &language.code().into());
}

/// As the page starts, before anything shows: the language this device knows the person chose, else the browser's.
pub fn start() {
    show(chosen().language());
}

/// Takes in the account's choice as the workspace loads. At the start, before the workspace shows, its language is
/// shown at once (chosen on another device, it is this device's from now on); later (a reconnection), it is kept for
/// the next page.
pub fn adopt(code: Option<&str>, initial: bool) {
    let choice = Choice::from_account(code);
    if choice != chosen() {
        keep(choice);
    }
    if initial && choice.language() != current() {
        show(choice.language());
    }
}

/// Reloads the page for a new language, asking the next page to open the settings again, where the choice was made.
pub fn reload_for_language() {
    let Some(window) = web_sys::window() else { return };
    if let Ok(Some(session)) = window.session_storage() {
        let _ = session.set_item(REOPEN_KEY, "1");
    }
    let _ = window.location().reload();
}

/// Whether the page was reloaded for a new language and should open the settings (asked once).
pub fn reopen_settings() -> bool {
    let Some(session) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) else { return false };
    let asked = session.get_item(REOPEN_KEY).ok().flatten().is_some();
    if asked {
        let _ = session.remove_item(REOPEN_KEY);
    }
    asked
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, path::Path};

    use super::*;

    /// Each language's file, read as the client reads it.
    fn files() -> Vec<(Language, HashMap<String, String>)> {
        FILES
            .iter()
            .map(|(language, source)| {
                let table = serde_json::from_str(source)
                    .unwrap_or_else(|e| panic!("locales/{}.json is not a flat JSON map of strings: {e}", language.code()));
                (*language, table)
            })
            .collect()
    }

    /// No language's file gives one string twice: the reader keeps the last, and the other is lost unseen.
    #[test]
    fn no_string_is_translated_twice() {
        for (language, source) in FILES {
            let mut seen = BTreeSet::new();
            for line in source.lines() {
                let Some((key, rest)) = literal(line.trim_start()) else { continue };
                if rest.trim_start().starts_with(':') {
                    assert!(seen.insert(key.clone()), "locales/{}.json gives {key:?} twice", language.code());
                }
            }
        }
    }

    fn with_language<T>(language: Language, f: impl FnOnce() -> T) -> T {
        let before = current();
        CURRENT.with(|c| c.set(language));
        TABLE.with(|t| t.set(language.table()));
        let result = f();
        CURRENT.with(|c| c.set(before));
        TABLE.with(|t| t.set(before.table()));
        result
    }

    /// A string literal at the start of `text` (Rust's `"…"` with its escapes, or JavaScript's `"…"`), read as the
    /// program reads it, with what follows it.
    fn literal(text: &str) -> Option<(String, &str)> {
        let body = text.strip_prefix('"')?;
        let mut value = String::new();
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Some((value, &body[i + 1..])),
                '\\' => {
                    let (_, escaped) = chars.next()?;
                    match escaped {
                        'n' => value.push('\n'),
                        't' => value.push('\t'),
                        'r' => value.push('\r'),
                        '0' => value.push('\0'),
                        '\\' | '"' | '\'' => value.push(escaped),
                        // A line's end after a backslash: the next line's leading blanks are skipped.
                        '\n' => {
                            let rest = &body[i + 2..];
                            let skipped = rest.len() - rest.trim_start().len();
                            for _ in 0..skipped {
                                chars.next();
                            }
                        }
                        'u' => {
                            let rest = &body[i + 2..];
                            let (digits, length) = if let Some(braced) = rest.strip_prefix('{') {
                                let end = braced.find('}')?;
                                (&braced[..end], end + 2)
                            } else {
                                (rest.get(..4)?, 4)
                            };
                            value.push(char::from_u32(u32::from_str_radix(digits, 16).ok()?)?);
                            for _ in 0..length {
                                chars.next();
                            }
                        }
                        other => value.push(other),
                    }
                }
                _ => value.push(c),
            }
        }
        None
    }

    /// The sentences a source file asks to translate: the literal given to each `tr(` and `trf(`, the two given to each
    /// `plural(` and `pluralf(` (after the count), and the one a JavaScript island marks with `toSay(` to say later.
    fn keys_in(source: &str) -> Vec<String> {
        keys_of(source, &[("tr(", 1), ("trf(", 1), ("plural(", 2), ("pluralf(", 2), ("toSay(", 1)])
    }

    /// The sentences the server and the protocol send for the client to say in the language shown (see
    /// `polybius_protocol::words`): the literal given to each `words(` and `phrase(`, the two given to each `counted(`
    /// (after the count), and the sentence of each refusal written as a literal (`ApiError::Forbidden("…"`), outside
    /// tests and comments.
    fn server_keys_in(source: &str) -> Vec<String> {
        let code = without_tests(source);
        let code: String = code.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        let calls = [
            ("words(", 1),
            ("counted(", 2),
            ("phrase(", 1),
            ("ApiError::Forbidden(", 1),
            ("ApiError::NotFound(", 1),
            ("ApiError::BadRequest(", 1),
            ("ApiError::Conflict(", 1),
        ];
        keys_of(&code, &calls)
    }

    /// `source` without what is only for its tests: each item, statement or block after a `#[cfg(test)]` attribute
    /// (the test module, as any helper the tests alone use, wherever it is in the file), so that what follows it is
    /// still read.
    fn without_tests(source: &str) -> String {
        const ATTRIBUTE: &str = "#[cfg(test)]";
        let mut kept = String::with_capacity(source.len());
        let mut rest = source;
        while let Some(at) = rest.find(ATTRIBUTE) {
            kept.push_str(&rest[..at]);
            let item = &rest[at + ATTRIBUTE.len()..];
            rest = &item[item_length(item)..];
        }
        kept.push_str(rest);
        kept
    }

    /// How long the item at the start of `code` is, in bytes: up to its `;` or the `}` of its body (its other
    /// attributes, strings, characters and comments read as Rust reads them, so a brace or a quote in them counts for
    /// nothing), or up to the end of the block holding it, if that comes first.
    fn item_length(code: &str) -> usize {
        let bytes = code.as_bytes();
        let mut depth = 0usize;
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i = code[i..].find('\n').map_or(bytes.len(), |end| i + end);
                    continue;
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i = code[i + 2..].find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
                    continue;
                }
                b'"' => {
                    i = string_end(bytes, i + 1, 0);
                    continue;
                }
                // A raw string (`r"…"`, `r#"…"#`, `br"…"`), not a word ending in r.
                b'r' if starts_word(bytes, i) || (i > 0 && bytes[i - 1] == b'b' && starts_word(bytes, i - 1)) => {
                    let hashes = bytes[i + 1..].iter().take_while(|c| **c == b'#').count();
                    if bytes.get(i + 1 + hashes) == Some(&b'"') {
                        i = string_end(bytes, i + 2 + hashes, hashes);
                        continue;
                    }
                }
                // A character (`'{'`, `'\''`, `'é'`), not a lifetime (`'a`).
                b'\'' => {
                    let after = &code[i + 1..];
                    let mut chars = after.char_indices();
                    let length = match chars.next() {
                        Some((_, '\\')) => after.get(2..).and_then(|escaped| escaped.find('\'')).map(|end| end + 3),
                        Some((_, c)) => chars.next().filter(|(_, n)| *n == '\'').map(|_| c.len_utf8() + 1),
                        None => None,
                    };
                    i += 1 + length.unwrap_or(0);
                    continue;
                }
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => return i,
                b')' | b']' => depth -= 1,
                b'}' => {
                    depth -= 1;
                    // A body's end ends the item, unless the statement goes on after it (`}.unwrap();`, `} else {`).
                    let next = code[i + 1..].trim_start();
                    if depth == 0 && ![".", "?", ";", "else"].iter().any(|goes_on| next.starts_with(goes_on)) {
                        return i + 1;
                    }
                }
                b';' if depth == 0 => return i + 1,
                _ => {}
            }
            i += 1;
        }
        bytes.len()
    }

    /// Whether the byte at `i` starts a word (none of a word's characters before it).
    fn starts_word(bytes: &[u8], i: usize) -> bool {
        !bytes[..i].last().is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
    }

    /// Where the string whose text starts at `from` ends, just after its closing quote (and `hashes` `#`, for a raw
    /// string, whose backslashes escape nothing).
    fn string_end(bytes: &[u8], from: usize, hashes: usize) -> usize {
        let mut i = from;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if hashes == 0 => i += 1,
                b'"' if bytes[i + 1..].iter().take(hashes).filter(|c| **c == b'#').count() == hashes => {
                    return i + 1 + hashes;
                }
                _ => {}
            }
            i += 1;
        }
        bytes.len()
    }

    /// The literals given to each of `calls` (a call, and how many literals it takes: one right after the
    /// parenthesis, or two after a first argument).
    fn keys_of(source: &str, calls: &[(&str, usize)]) -> Vec<String> {
        let mut keys = Vec::new();
        for &(call, literals) in calls {
            let mut from = 0;
            while let Some(found) = source[from..].find(call) {
                let at = from + found;
                from = at + call.len();
                let before = source[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') || source[..at].ends_with("fn ") {
                    continue;
                }
                let mut rest = &source[from..];
                for n in 0..literals {
                    // The first literal right after the parenthesis; a plural's after its count.
                    let start = if n == 0 && literals == 1 {
                        let trimmed = rest.trim_start();
                        if !trimmed.starts_with('"') {
                            break;
                        }
                        rest.len() - trimmed.len()
                    } else {
                        match rest.find('"') {
                            Some(start) => start,
                            None => break,
                        }
                    };
                    let Some((key, after)) = literal(&rest[start..]) else { break };
                    keys.push(key);
                    rest = after;
                }
            }
        }
        keys
    }

    /// The Rust sources of the server and the protocol, whose sentences the client says (see `server_keys_in`).
    fn server_sources() -> Vec<(String, String)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = Vec::new();
        for dir in ["server/src", "protocol/src"] {
            let mut stack = vec![root.join(dir)];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for path in entries.flatten().map(|e| e.path()) {
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|e| e == "rs") {
                        found.push((path.display().to_string(), std::fs::read_to_string(&path).unwrap_or_default()));
                    }
                }
            }
        }
        assert!(found.len() > 10, "the server's sources are not beside the client's");
        found
    }

    /// Every file of the client whose words are translated: the Rust sources and the JavaScript islands (not the
    /// libraries vendored, nor the whiteboard's bundle).
    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &Path, found: &mut Vec<(String, String)>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
                if path.is_dir() {
                    if !matches!(name.as_str(), "vendor" | "whiteboard" | "icons" | "fonts") {
                        walk(&path, found);
                    }
                } else if name.ends_with(".rs") || name.ends_with(".js") {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    found.push((path.display().to_string(), text));
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut found = Vec::new();
        walk(&root.join("src"), &mut found);
        walk(&root.join("public"), &mut found);
        found
    }

    fn placeholders(words: &str) -> BTreeSet<&str> {
        let mut names = BTreeSet::new();
        let mut rest = words;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else { break };
            names.insert(&after[..end]);
            rest = &after[end + 1..];
        }
        names
    }

    #[test]
    fn every_sentence_has_its_translations() {
        let mut used: HashMap<String, String> = HashMap::new();
        // (This file's own sentences, which its scan leaves aside with its tests' examples: `compact`'s units.)
        for key in ["{n}K", "{n}M"] {
            used.insert(key.to_owned(), "i18n.rs".to_owned());
        }
        for (path, source) in sources() {
            if path.ends_with("i18n.rs") {
                continue;
            }
            for key in keys_in(&source) {
                let file = path.rsplit('/').next().unwrap_or_default().to_owned();
                used.entry(key).or_insert(file);
            }
        }
        // The server's sentences, which the client says too.
        for (path, source) in server_sources() {
            for key in server_keys_in(&source) {
                let file = format!("server: {}", path.rsplit('/').next().unwrap_or_default());
                used.entry(key).or_insert(file);
            }
        }
        for (language, table) in files() {
            let missing: BTreeSet<String> = used
                .iter()
                .filter(|(key, _)| !table.contains_key(*key))
                .map(|(key, file)| format!("{key:?} ({file})"))
                .collect();
            assert!(missing.is_empty(), "sentences without a translation in locales/{}.json:\n{}", language.code(), {
                missing.into_iter().collect::<Vec<_>>().join("\n")
            });
            // An entry no code asks for any more fails too (CI passes with no warning, and a test's warning is never
            // seen): it goes, and comes back with the code that says it again.
            let unused: BTreeSet<&String> = table.keys().filter(|k| !used.contains_key(*k)).collect();
            assert!(unused.is_empty(), "entries of locales/{}.json no code uses ({}):\n{}", language.code(), unused.len(), {
                unused.iter().map(|key| format!("  {key:?}")).collect::<Vec<_>>().join("\n")
            });
        }
    }

    #[test]
    fn translations_keep_each_placeholder_and_the_typography() {
        for (language, table) in files() {
            for (english, translated) in table {
                assert!(!translated.trim().is_empty(), "{english:?} has an empty translation");
                assert_eq!(placeholders(&english), placeholders(&translated), "{english:?} → {translated:?}");
                assert!(english.ends_with('…') == translated.ends_with('…'), "{english:?} → {translated:?}: the ellipsis");
                assert!(!translated.contains("..."), "{translated:?}: … is one character");
                if language == Language::French {
                    french_typography(&translated);
                }
            }
        }
    }

    /// French typography: a non-breaking space before `:`, `;`, `?` and `!` (never a plain one, never none after a
    /// word, but inside a word: an address, a time).
    fn french_typography(translated: &str) {
        let chars: Vec<char> = translated.chars().collect();
        for (i, c) in chars.iter().enumerate() {
            if matches!(c, ':' | ';' | '?' | '!') && i > 0 {
                let before = chars[i - 1];
                let in_word = chars.get(i + 1).is_some_and(|a| a.is_alphanumeric() || *a == '/');
                assert!(
                    before != ' ' && (in_word || !before.is_alphanumeric()),
                    "{translated:?}: a non-breaking space goes before {c:?}"
                );
            }
        }
    }

    #[test]
    fn sentences_are_found_in_the_sources() {
        let source = r#"
            view! { (tr("Save")) }
            let a = trf("Idle for {time}", &[("time", &span)]);
            let b = plural(files.len(), "{n} file", "{n} files");
            let c = crate::i18n::tr(
                "Line one \
                 and two \"quoted\"\u{a0}!",
            );
            fn tr(english: &'static str) {}
            let d = attr("not this");
            const t = tr("From JavaScript")
        "#;
        assert_eq!(
            keys_in(source),
            ["Save", "Line one and two \"quoted\"\u{a0}!", "From JavaScript", "Idle for {time}", "{n} file", "{n} files",]
        );
    }

    #[test]
    fn the_servers_sentences_are_found_in_its_sources() {
        let source = r#"
            let a = words("{who} stopped {agent}.").with("who", who);
            let b = counted(n, "{n} commit", "{n} commits");
            // words("Not in a comment.")
            let c = in_words(&files);
            let d = polybius_protocol::words::words("Said {where}.");
            Err(ApiError::Forbidden("Only its author can edit it.".into()))
            Err(ApiError::NotFound(
                "There is no such \
                 channel.".into(),
            ))
            let e = ApiError::Conflict(format!("{x} moved."));
            #[cfg(test)]
            let e = words("Only in a test.");
            #[cfg(test)]
            pub fn helper<'a>(x: &'a str) -> Words {
                let (brace, quote) = ('}', '\'');
                words("Only for the tests, \"}\" {x}.") // a brace in a comment: }
            }
            let f = words("After a helper for the tests.");
            #[cfg(test)]
            mod tests {
                fn t() { let _ = words("In the test module."); }
            }
        "#;
        assert_eq!(
            server_keys_in(source),
            [
                "{who} stopped {agent}.",
                "Said {where}.",
                "After a helper for the tests.",
                "{n} commit",
                "{n} commits",
                "Only its author can edit it.",
                "There is no such channel.",
            ]
        );
    }

    #[test]
    fn polybiuss_sentences_are_said_in_the_language_shown() {
        use polybius_protocol::words::{Notice, counted, words};
        let stopped = words("{who} stopped {agent} before it finished.").with("who", "Ada").with("agent", "Claude");
        let commits = |n: i64| counted(n, "{n} conversation", "{n} conversations");
        let both = Notice::from(stopped.clone()).paragraph(commits(0));
        with_language(Language::English, || {
            assert_eq!(said(&stopped), "Ada stopped Claude before it finished.");
            assert_eq!(notice(&both), "Ada stopped Claude before it finished.\n\n0 conversations");
            assert_eq!(server("Building the server"), "Building the server");
        });
        with_language(Language::French, || {
            assert_eq!(said(&stopped), "Ada a arrêté Claude avant la fin.");
            // French counts 0 as one.
            assert_eq!(notice(&both), "Ada a arrêté Claude avant la fin.\n\n0 conversation");
            assert_eq!(server("Building the server"), "Construction du serveur");
            assert_eq!(server("Something no one translated."), "Something no one translated.");
        });
    }

    #[test]
    fn the_servers_refusals_are_said_in_the_language_shown() {
        use polybius_protocol::{Problem, words::words};
        // A refusal without values is found by its English; one with values by its words.
        let plain = Problem::new("forbidden", "This invite is not valid: it was used, or it expired.".into());
        let valued = Problem::new("not_found", words("{path} does not exist.").with("path", "notes/a.md"));
        let refused = Problem::new("forbidden", polybius_protocol::access::refusal(polybius_protocol::access::Act::Invite));
        let unknown = Problem::new("bad_request", "Port 80 is taken.".to_owned().into());
        assert!(plain.words.is_none() && valued.words.is_some() && plain.code == "forbidden");
        with_language(Language::English, || {
            assert_eq!(crate::api::problem_said(&valued), "notes/a.md does not exist.");
            assert_eq!(crate::api::problem_said(&refused), "Only a head can invite people.");
        });
        with_language(Language::French, || {
            assert_eq!(
                crate::api::problem_said(&plain),
                "Cette invitation n’est pas valide : elle a été utilisée, ou elle a expiré."
            );
            assert_eq!(crate::api::problem_said(&valued), "notes/a.md n’existe pas.");
            assert_eq!(crate::api::problem_said(&refused), "Seul un responsable peut inviter des personnes.");
            assert_eq!(crate::api::problem_said(&unknown), "Port 80 is taken.");
        });
    }

    #[test]
    fn words_fill_and_count_by_the_language() {
        assert_eq!(fill("Idle for {time}", &[("time", &"5 min")]), "Idle for 5 min");
        assert_eq!(fill("{a} and {b}, {unknown}", &[("a", &1), ("b", &"two")]), "1 and two, {unknown}");
        assert_eq!(fill("{ not a name", &[]), "{ not a name");
        with_language(Language::English, || {
            assert_eq!(plural(0, "{n} file", "{n} files"), "0 files");
            assert_eq!(plural(1_usize, "{n} file", "{n} files"), "1 file");
            assert_eq!(plural(2_i64, "{n} file", "{n} files"), "2 files");
            assert_eq!(tr("Save"), "Save");
            assert_eq!(in_context("pull request|Open"), "Open");
            assert_eq!(in_context("Open"), "Open");
            assert_eq!(decimal(1.25, 1), "1.2");
            assert_eq!(decimal(7.0, 0), "7");
            assert_eq!(compact(850), "850");
            assert_eq!(compact(1_000), "1K");
            assert_eq!(compact(1_234), "1.2K");
            assert_eq!(compact(34_567), "35K");
            assert_eq!(compact(200_000), "200K");
            assert_eq!(compact(999_960), "1M");
            assert_eq!(compact(1_000_000), "1M");
            assert_eq!(compact(1_500_000), "1.5M");
            assert_eq!(compact(12_400_000), "12M");
        });
        with_language(Language::French, || {
            // French counts 0 and 1 as one.
            assert!(Language::French.singular(0) && Language::French.singular(1) && !Language::French.singular(2));
            assert_eq!(pluralf(-1, "{n} {what}", "{n} {what}s", &[("what", &"x")]), "-1 xs");
            assert_eq!(decimal(1.5, 1), "1,5");
            assert_eq!(decimal(-0.04, 2), "-0,04");
            assert_eq!(compact(200_000), "200\u{202F}k");
            assert_eq!(compact(1_500_000), "1,5\u{202F}M");
        });
    }

    #[test]
    fn languages_are_known_by_their_codes() {
        assert_eq!(Language::from_code("fr"), Some(Language::French));
        assert_eq!(Language::from_code("fr-CA"), Some(Language::French));
        assert_eq!(Language::from_code("EN_gb"), Some(Language::English));
        assert_eq!(Language::from_code("de"), None);
        assert_eq!(Choice::from_account(Some("fr")), Choice::Chosen(Language::French));
        assert_eq!(Choice::from_account(Some("xx")), Choice::Automatic);
        assert_eq!(Choice::from_account(None), Choice::Automatic);
        for language in Language::ALL {
            assert_eq!(Language::from_code(language.code()), Some(language));
            assert_eq!(Choice::Chosen(language).code(), language.code());
        }
    }
}
