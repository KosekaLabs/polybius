//! The folders open in each conversation's Files, remembered on this device (in the browser's storage, one item for
//! all conversations, each under its id), so that they are open again when the Files show after another conversation,
//! or after a reload: those of the tree of files (`notes.rs`), and the Data section with the folders open in it
//! (`data_folder.rs`). Folders start closed the first time. A folder that is no longer there (deleted, renamed, moved)
//! is forgotten as the Files find it gone, and so is a conversation whose Files have not shown for a long time; the
//! whole stays small (`prune`). A conversation kept before identifiers, under its old number, is read under the
//! identifier made from it (`parse`).

use std::collections::{BTreeMap, HashSet, btree_map::Entry};

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};

/// The browser storage's item holding them all.
const ITEM: &str = "polybius-open-folders";
/// How long a conversation's folders are kept once its Files stop showing: 90 days.
const FORGET_AFTER_MS: f64 = 90.0 * 24.0 * 3600.0 * 1000.0;
/// At most this many conversations, the ones whose Files showed last.
const MAX_CONVERSATIONS: usize = 100;
/// At most this many folders in each list, the ones nearest the top (deeper ones show only inside them anyway).
const MAX_FOLDERS: usize = 100;
/// A longer path is not kept.
const MAX_PATH: usize = 256;
/// The item's size at most, in bytes: the conversations whose Files showed last fill it first. (One conversation at
/// its fullest fits, so the one in front of the person is always kept.)
const MAX_BYTES: usize = 64 * 1024;

/// What is open in one conversation's Files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Opened {
    /// When its Files last showed, or something in them opened or closed, by this device's clock (milliseconds).
    #[serde(default)]
    seen: f64,
    /// The folders open in its tree of files, by their paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tree: Vec<String>,
    /// Whether its Data section is open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    data_open: bool,
    /// The folders open in its Data section, by their paths in the data folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    data: Vec<String>,
}

impl Opened {
    fn is_empty(&self) -> bool {
        self.tree.is_empty() && !self.data_open && self.data.is_empty()
    }
}

/// Every conversation's, by its key.
type Book = BTreeMap<String, Opened>;

/// A conversation's key in the item: its id.
fn key_of(conversation: Id) -> String {
    conversation.to_string()
}

/// The item's text as a book: nothing, if it is missing or unreadable (written by another version, or tampered with).
/// A conversation kept under its old number is under its identifier now (`keep::parse_channel`); kept under both,
/// what showed last wins.
fn parse(text: Option<&str>) -> Book {
    let read: Book = text.and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default();
    let mut book = Book::new();
    for (key, opened) in read {
        let key = crate::keep::parse_channel(&key).map_or(key, key_of);
        match book.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(opened);
            }
            Entry::Occupied(mut entry) if entry.get().seen < opened.seen => {
                entry.insert(opened);
            }
            Entry::Occupied(_) => {}
        }
    }
    book
}

/// A list of folders as it is kept: each once, in order, none empty or too long, at most `MAX_FOLDERS`, the ones
/// nearest the top first.
fn tidy(folders: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut kept: Vec<String> = folders.into_iter().filter(|f| !f.is_empty() && f.len() <= MAX_PATH).collect();
    kept.sort_by(|a, b| a.matches('/').count().cmp(&b.matches('/').count()).then_with(|| a.cmp(b)));
    kept.dedup();
    kept.truncate(MAX_FOLDERS);
    kept.sort();
    kept
}

/// Forgets what is not worth keeping: the conversations with nothing open, those whose Files have not shown for
/// `FORGET_AFTER_MS`, then, from the one shown longest ago, those past `MAX_CONVERSATIONS` or `MAX_BYTES`.
fn prune(book: &mut Book, now: f64) {
    for opened in book.values_mut() {
        opened.tree = tidy(std::mem::take(&mut opened.tree));
        opened.data = tidy(std::mem::take(&mut opened.data));
    }
    book.retain(|_, opened| !opened.is_empty() && now - opened.seen <= FORGET_AFTER_MS);
    let mut by_recency: Vec<(String, f64)> = book.iter().map(|(key, opened)| (key.clone(), opened.seen)).collect();
    by_recency.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    // The braces, then each entry with its key, its colon and its comma.
    let mut bytes: usize = 2;
    for (at, (key, _)) in by_recency.iter().enumerate() {
        let size = serde_json::to_string(&book[key]).map_or(usize::MAX, |text| text.len()) + key.len() + 4;
        bytes = bytes.saturating_add(size);
        if at >= MAX_CONVERSATIONS || (at > 0 && bytes > MAX_BYTES) {
            book.remove(key);
        }
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn read() -> Book {
    let text = storage().and_then(|s| s.get_item(ITEM).ok().flatten());
    parse(text.as_deref())
}

fn read_one(conversation: Id) -> Opened {
    read().remove(&key_of(conversation)).unwrap_or_default()
}

/// Changes a conversation's entry (marking it seen now), forgets what is not worth keeping, and writes the item back.
fn change(conversation: Id, edit: impl FnOnce(&mut Opened)) {
    let Some(storage) = storage() else { return };
    let now = js_sys::Date::now();
    let mut book = parse(storage.get_item(ITEM).ok().flatten().as_deref());
    let opened = book.entry(key_of(conversation)).or_default();
    edit(opened);
    opened.seen = now;
    prune(&mut book, now);
    if book.is_empty() {
        let _ = storage.remove_item(ITEM);
    } else if let Ok(text) = serde_json::to_string(&book) {
        // (Storage full: what was kept before stays.)
        let _ = storage.set_item(ITEM, &text);
    }
}

/// The folders open in a conversation's tree of files, as this device left them.
pub fn tree(conversation: Id) -> HashSet<String> {
    read_one(conversation).tree.into_iter().collect()
}

/// Remembers the folders open in a conversation's tree of files.
pub fn keep_tree(conversation: Id, folders: &HashSet<String>) {
    change(conversation, |opened| opened.tree = tidy(folders.iter().cloned()));
}

/// Whether a conversation's Data section is open, and the folders open in it, as this device left them.
pub fn data(conversation: Id) -> (bool, HashSet<String>) {
    let opened = read_one(conversation);
    (opened.data_open, opened.data.into_iter().collect())
}

/// Remembers whether a conversation's Data section is open, and the folders open in it.
pub fn keep_data(conversation: Id, open: bool, folders: &HashSet<String>) {
    change(conversation, |opened| {
        opened.data_open = open;
        opened.data = tidy(folders.iter().cloned());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::testing::c;

    const DAY: f64 = 24.0 * 3600.0 * 1000.0;

    fn opened(seen: f64, tree: &[&str]) -> Opened {
        Opened { seen, tree: tree.iter().map(|f| (*f).to_owned()).collect(), ..Opened::default() }
    }

    #[test]
    fn each_conversation_is_kept_under_its_id() {
        let id = Id::parse("q8w2e4r6t0yu").unwrap();
        assert_eq!(key_of(id), "q8w2e4r6t0yu");
        let mut book = Book::new();
        book.insert(key_of(id), Opened { seen: 1.0, tree: vec!["docs".into()], data_open: true, data: vec!["runs".into()] });
        let text = serde_json::to_string(&book).unwrap();
        assert_eq!(text, r#"{"q8w2e4r6t0yu":{"seen":1.0,"tree":["docs"],"data_open":true,"data":["runs"]}}"#);
        assert_eq!(parse(Some(&text)), book);
    }

    // What a device kept before identifiers, each conversation under its old number, comes back under the identifier
    // made from it; kept under both, what showed last wins.
    #[test]
    fn what_was_kept_before_identifiers_comes_back() {
        let text = format!(r#"{{"7":{{"seen":1.0,"tree":["docs"]}},"8":{{"seen":3.0,"tree":["old"]}},"{}":{{"seen":2.0,"tree":["new"]}}}}"#, c(8));
        let book = parse(Some(&text));
        assert_eq!(book.len(), 2);
        assert_eq!(book.get(&key_of(c(7))), Some(&opened(1.0, &["docs"])));
        assert_eq!(book.get(&key_of(c(8))), Some(&opened(3.0, &["old"])));
    }

    #[test]
    fn an_unreadable_item_is_nothing() {
        assert!(parse(None).is_empty());
        assert!(parse(Some("")).is_empty());
        assert!(parse(Some("[1, 2]")).is_empty());
        assert!(parse(Some("{not json")).is_empty());
        // A field it does not know (a later version's) is no reason to lose the rest.
        let book = parse(Some(r#"{"q8w2e4r6t0yu":{"seen":5.0,"tree":["a"],"later":true}}"#));
        assert_eq!(book.get("q8w2e4r6t0yu"), Some(&opened(5.0, &["a"])));
    }

    #[test]
    fn lists_are_tidied() {
        let long = "x".repeat(MAX_PATH + 1);
        assert_eq!(tidy(["b".into(), String::new(), "a/c".into(), "b".into(), long, "a".into()]), ["a", "a/c", "b"]);
        // Too many: the ones nearest the top stay.
        let many = (0..MAX_FOLDERS).map(|i| format!("deep/{i:03}")).chain(["top".to_owned(), "deep".to_owned()]);
        let kept = tidy(many);
        assert_eq!(kept.len(), MAX_FOLDERS);
        assert!(kept.contains(&"top".to_owned()) && kept.contains(&"deep".to_owned()));
        assert!(!kept.contains(&format!("deep/{:03}", MAX_FOLDERS - 1)));
    }

    #[test]
    fn nothing_open_and_old_conversations_are_forgotten() {
        let now = 1000.0 * DAY;
        let mut book = Book::new();
        book.insert("1".into(), opened(now, &["docs"]));
        book.insert("2".into(), opened(now, &[]));
        book.insert("3".into(), opened(now - 89.0 * DAY, &["docs"]));
        book.insert("4".into(), opened(now - 91.0 * DAY, &["docs"]));
        book.insert("5".into(), Opened { seen: now, data_open: true, ..Opened::default() });
        prune(&mut book, now);
        assert_eq!(book.keys().map(String::as_str).collect::<Vec<_>>(), ["1", "3", "5"]);
    }

    #[test]
    fn the_size_is_capped_from_the_oldest() {
        let now = 1000.0 * DAY;
        // Too many conversations: those shown last stay.
        let mut book: Book = (0..MAX_CONVERSATIONS + 20).map(|i| (i.to_string(), opened(now - i as f64, &["docs"]))).collect();
        prune(&mut book, now);
        assert_eq!(book.len(), MAX_CONVERSATIONS);
        assert!(book.contains_key("0") && !book.contains_key(&MAX_CONVERSATIONS.to_string()));
        // Too many bytes: the same.
        let full = |seen: f64| Opened {
            seen,
            tree: (0..MAX_FOLDERS).map(|i| format!("{i:03}{}", "t".repeat(MAX_PATH - 3))).collect(),
            data_open: true,
            data: (0..MAX_FOLDERS).map(|i| format!("{i:03}{}", "d".repeat(MAX_PATH - 3))).collect(),
        };
        let mut book: Book = (0..5).map(|i| (i.to_string(), full(now - f64::from(i)))).collect();
        prune(&mut book, now);
        assert_eq!(book.keys().map(String::as_str).collect::<Vec<_>>(), ["0"]);
        assert!(serde_json::to_string(&book).unwrap().len() <= MAX_BYTES, "one conversation at its fullest fits");
        // Small ones all fit.
        let mut book: Book = (0..50).map(|i| (i.to_string(), opened(now, &["docs", "docs/old", "notes"]))).collect();
        prune(&mut book, now);
        assert_eq!(book.len(), 50);
        assert!(serde_json::to_string(&book).unwrap().len() <= MAX_BYTES);
    }
}
