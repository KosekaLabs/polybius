//! The folders open in each conversation's Files, the same on each of the person's devices: those of the tree of files
//! (`notes.rs`), and the Data section with the folders open in it (`data_folder.rs`). This device keeps them (in the
//! browser's storage, one item for the person and the workspace signed in, each conversation under its id), so that they
//! are open again at once when the Files show after another conversation, or after a reload. Each change the person
//! makes is told to the server (`PUT /api/me/open-folders/{conversation}`), which orders the changes as they reach it,
//! gives each the person's next revision, and tells every page of theirs (`Event::OpenFolders`, `take`); a page takes a
//! revision newer than its own, unless a change of its own is still on its way (`pending`), which comes after. As the
//! live connection opens, what the server keeps is taken in and what this device changed meanwhile is told (`sync`).
//! Folders start closed the first time. A folder that is no longer there (deleted, renamed, moved) is forgotten as the
//! Files find it gone, on this device alone (`quietly`: each device finds it gone itself), and so is a conversation whose
//! Files have not shown for a long time; the whole stays small (`prune`). A conversation kept before identifiers, under
//! its old number, is read under the identifier made from it (`parse`); what was kept before the person and the
//! workspace were in the item's name is taken in once (`ITEM_BEFORE`).

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, btree_map::Entry},
};

use polybius_protocol::{Id, OpenFolders};
use serde::{Deserialize, Serialize};
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store};

/// The browser storage's item holding them all, for each person and workspace (`keep::owner`) after its name.
const ITEM: &str = "polybius-open-folders-";
/// The item they were all in before the person and the workspace were in its name.
const ITEM_BEFORE: &str = "polybius-open-folders";
/// How long a conversation's folders are kept once its Files stop showing: 90 days.
const FORGET_AFTER_MS: f64 = 90.0 * 24.0 * 3600.0 * 1000.0;
/// At most this many conversations, the ones whose Files showed last.
const MAX_CONVERSATIONS: usize = 100;
/// The item's size at most, in bytes: the conversations whose Files showed last fill it first. (One conversation at
/// its fullest fits, so the one in front of the person is always kept.)
const MAX_BYTES: usize = 64 * 1024;

/// What is open in one conversation's Files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Opened {
    /// When its Files last showed, or something in them opened or closed, by this device's clock (milliseconds).
    #[serde(default)]
    seen: f64,
    /// The server's revision of it this device holds (none: never told or heard).
    #[serde(default, skip_serializing_if = "is_zero")]
    revision: u64,
    /// Whether a change the person made here is not known to have reached the server yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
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

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Opened {
    /// What it says is open, as the server keeps it.
    fn shared(&self) -> OpenFolders {
        OpenFolders { revision: self.revision, tree: self.tree.clone(), data_open: self.data_open, data: self.data.clone() }
    }

    /// Whether it is worth keeping: something is open, or it says nothing is to the other devices (told or heard).
    fn worth_keeping(&self) -> bool {
        !self.shared().is_empty() || self.revision > 0 || self.pending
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

/// Forgets what is not worth keeping: the conversations with nothing to say, those whose Files have not shown for
/// `FORGET_AFTER_MS`, then, from the one shown longest ago, those past `MAX_CONVERSATIONS` or `MAX_BYTES`.
fn prune(book: &mut Book, now: f64) {
    for opened in book.values_mut() {
        opened.tree = OpenFolders::tidy(std::mem::take(&mut opened.tree));
        opened.data = OpenFolders::tidy(std::mem::take(&mut opened.data));
    }
    book.retain(|_, opened| opened.worth_keeping() && now - opened.seen <= FORGET_AFTER_MS);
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

/// The item's name for the person and the workspace signed in (none before the sign-in is known).
fn item() -> Option<String> {
    crate::keep::owner().map(|owner| format!("{ITEM}{owner}"))
}

/// The book kept on this device for the person and the workspace signed in (what was kept before they were in the
/// item's name, the first time, migrated into the new item before removing the old one).
fn read_from(storage: &web_sys::Storage) -> Book {
    let Some(item) = item() else { return Book::new() };
    if let Some(text) = storage.get_item(&item).ok().flatten() {
        return parse(Some(&text));
    }
    let before = storage.get_item(ITEM_BEFORE).ok().flatten();
    let book = parse(before.as_deref());
    if before.is_some() && write(storage, &book) {
        let _ = storage.remove_item(ITEM_BEFORE);
    }
    book
}

fn read() -> Book {
    storage().map(|s| read_from(&s)).unwrap_or_default()
}

fn read_one(conversation: Id) -> Opened {
    read().remove(&key_of(conversation)).unwrap_or_default()
}

fn write(storage: &web_sys::Storage, book: &Book) -> bool {
    let Some(item) = item() else { return false };
    if book.is_empty() {
        storage.remove_item(&item).is_ok()
    } else if let Ok(text) = serde_json::to_string(book) {
        // (Storage full: what was kept before stays.)
        storage.set_item(&item, &text).is_ok()
    } else {
        false
    }
}

/// Changes a book's entry with `edit` (on a book of the device's storage), forgets what is not worth keeping, and
/// writes it back.
fn changing<T>(edit: impl FnOnce(&mut Book) -> T) -> Option<T> {
    let storage = storage()?;
    let mut book = read_from(&storage);
    let done = edit(&mut book);
    prune(&mut book, js_sys::Date::now());
    write(&storage, &book);
    Some(done)
}

thread_local! {
    /// Whether the change under way is the page's own doing (a folder found gone), not the person's.
    static QUIET: Cell<bool> = const { Cell::new(false) };
    /// Conversations that currently have an in-flight PUT loop, so concurrent toggles serialize cleanly.
    static SENDING: RefCell<HashSet<Id>> = RefCell::new(HashSet::new());
}

/// Does `f`, whose changes of what is open are kept on this device alone: the page's own doing (a folder found gone,
/// which each device finds itself), never told to the person's other devices.
pub fn quietly<T>(f: impl FnOnce() -> T) -> T {
    let was = QUIET.with(|quiet| quiet.replace(true));
    let done = f();
    QUIET.with(|quiet| quiet.set(was));
    done
}

/// Changes a conversation's entry (marking it seen now); a change of what is open the person made is told to the
/// server, for their other devices.
fn change(conversation: Id, edit: impl FnOnce(&mut Opened)) {
    let now = js_sys::Date::now();
    let should_tell = changing(|book| {
        let opened = book.entry(key_of(conversation)).or_default();
        let before = opened.shared();
        edit(opened);
        opened.seen = now;
        let moved = !opened.shared().same_as(&before);
        if moved && !QUIET.with(Cell::get) {
            opened.pending = true;
            true
        } else {
            false
        }
    });
    if should_tell == Some(true) {
        tell(conversation);
    }
}

/// Tells the server what is open in a conversation's Files now, serialized per conversation (at most one PUT in flight
/// at a time per conversation, looping if the person toggled again while the request was in flight), and takes its
/// answer: the revision it was given, no longer pending unless it changed here meanwhile. (Unheard, it is told again as
/// the live connection opens next, `sync`; refused, the conversation being one the person is no longer in, it is
/// forgotten.)
fn tell(conversation: Id) {
    let newly = SENDING.with(|set| set.borrow_mut().insert(conversation));
    if !newly {
        return;
    }
    spawn_local(async move {
        loop {
            let next = read().get(&key_of(conversation)).filter(|o| o.pending).map(Opened::shared);
            let Some(opened) = next else { break };
            let answer = api::put::<OpenFolders>(&format!("/api/me/open-folders/{conversation}"), &opened).await;
            let mut keep_going = false;
            changing(|book| {
                let key = key_of(conversation);
                match answer {
                    Ok(kept) => {
                        if let Some(here) = book.get_mut(&key) {
                            answered(here, &opened, &kept);
                            keep_going = here.pending;
                        }
                    }
                    Err(e) if (400..500).contains(&e.status) && e.status != 401 && e.status != 429 => {
                        book.remove(&key);
                    }
                    Err(_) => {}
                }
            });
            if !keep_going {
                break;
            }
        }
        SENDING.with(|set| set.borrow_mut().remove(&conversation));
    });
}

/// Takes the server's answer to a change told (`sent`): its revision, and no longer pending if nothing changed here since.
fn answered(here: &mut Opened, sent: &OpenFolders, kept: &OpenFolders) {
    here.revision = here.revision.max(kept.revision);
    if here.shared().same_as(sent) {
        here.pending = false;
    }
}

/// Takes in what is open in a conversation's Files as the server keeps it, if it is newer than what is here and no
/// change of this device's is on its way (which comes after it); answers whether what is open here changed.
fn take_in(book: &mut Book, conversation: Id, there: &OpenFolders, now: f64) -> bool {
    let here = book.entry(key_of(conversation)).or_default();
    if here.pending || here.revision >= there.revision {
        return false;
    }
    let moved = !here.shared().same_as(there);
    here.revision = there.revision;
    here.tree = OpenFolders::tidy(there.tree.clone());
    here.data_open = there.data_open;
    here.data = OpenFolders::tidy(there.data.clone());
    here.seen = here.seen.max(now);
    moved
}

/// What is open in a conversation's Files, as one of the person's pages changed it (`Event::OpenFolders`): the Files
/// showing it follow (`Store::open_folders_taken`), on every page of this browser too (they share its storage).
pub fn take(store: Store, conversation: Id, opened: &OpenFolders) {
    changing(|book| take_in(book, conversation, opened, js_sys::Date::now()));
    store.open_folders_taken.update(|n| *n = n.wrapping_add(1));
}

/// As the live connection opens: takes in what the server keeps, newer than what is here, and tells it what this
/// device changed while it could not (still pending).
pub fn sync(store: Store) {
    spawn_local(async move {
        let Ok(kept) = api::get::<HashMap<Id, OpenFolders>>("/api/me/open-folders").await else { return };
        let pending = changing(|book| {
            let now = js_sys::Date::now();
            for (conversation, there) in &kept {
                take_in(book, *conversation, there, now);
            }
            pending_in(book)
        });
        store.open_folders_taken.update(|n| *n = n.wrapping_add(1));
        for (conversation, _) in pending.unwrap_or_default() {
            tell(conversation);
        }
    });
}

/// The changes made here not known to have reached the server.
fn pending_in(book: &Book) -> Vec<(Id, OpenFolders)> {
    book.iter().filter(|(_, o)| o.pending).filter_map(|(key, o)| Some((Id::parse(key)?, o.shared()))).collect()
}

/// The folders open in a conversation's tree of files, as the person left them (here or on another device).
pub fn tree(conversation: Id) -> HashSet<String> {
    read_one(conversation).tree.into_iter().collect()
}

/// Remembers the folders open in a conversation's tree of files.
pub fn keep_tree(conversation: Id, folders: &HashSet<String>) {
    change(conversation, |opened| opened.tree = OpenFolders::tidy(folders.iter().cloned()));
}

/// Whether a conversation's Data section is open, and the folders open in it, as the person left them (here or on
/// another device).
pub fn data(conversation: Id) -> (bool, HashSet<String>) {
    let opened = read_one(conversation);
    (opened.data_open, opened.data.into_iter().collect())
}

/// Remembers whether a conversation's Data section is open, and the folders open in it.
pub fn keep_data(conversation: Id, open: bool, folders: &HashSet<String>) {
    change(conversation, |opened| {
        opened.data_open = open;
        opened.data = OpenFolders::tidy(folders.iter().cloned());
    });
}

/// Remembers only the folders open in a conversation's Data section, leaving whether the section is open unchanged.
pub fn keep_data_folders(conversation: Id, folders: &HashSet<String>) {
    change(conversation, |opened| {
        opened.data = OpenFolders::tidy(folders.iter().cloned());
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
        book.insert(key_of(id), Opened { seen: 1.0, revision: 0, pending: false, tree: vec!["docs".into()], data_open: true, data: vec!["runs".into()] });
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
        let long = "x".repeat(OpenFolders::MAX_PATH + 1);
        assert_eq!(OpenFolders::tidy(["b".into(), String::new(), "a/c".into(), "b".into(), long, "a".into()]), ["a", "a/c", "b"]);
        // Too many: the ones nearest the top stay.
        let many = (0..OpenFolders::MAX_FOLDERS).map(|i| format!("deep/{i:03}")).chain(["top".to_owned(), "deep".to_owned()]);
        let kept = OpenFolders::tidy(many);
        assert_eq!(kept.len(), OpenFolders::MAX_FOLDERS);
        assert!(kept.contains(&"top".to_owned()) && kept.contains(&"deep".to_owned()));
        assert!(!kept.contains(&format!("deep/{:03}", OpenFolders::MAX_FOLDERS - 1)));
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
            tree: (0..OpenFolders::MAX_FOLDERS).map(|i| format!("{i:03}{}", "t".repeat(OpenFolders::MAX_PATH - 3))).collect(),
            data_open: true,
            data: (0..OpenFolders::MAX_FOLDERS).map(|i| format!("{i:03}{}", "d".repeat(OpenFolders::MAX_PATH - 3))).collect(),
            ..Opened::default()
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

    // The server's order decides: a revision newer than the one here is taken in, unless a change made here is on its
    // way (which the server puts after it); the server's answer to it ends its waiting, unless it changed again.
    #[test]
    fn the_server_orders_the_changes_of_every_device() {
        let id = c(3);
        let mut book = Book::new();
        book.insert(key_of(id), opened(50.0, &["old"]));
        let there = OpenFolders { revision: 4, tree: vec!["docs".into()], ..OpenFolders::default() };
        assert!(take_in(&mut book, id, &there, 60.0), "never told or heard here");
        assert_eq!(read_tree(&book, id), ["docs"]);
        assert!(!take_in(&mut book, id, &there, 61.0), "the same revision again");
        // A change made here, on its way: what comes meanwhile waits behind it.
        let mine = book.get_mut(&key_of(id)).unwrap();
        mine.tree = vec!["mine".into()];
        mine.pending = true;
        let sent = mine.shared();
        let later = OpenFolders { revision: 5, ..OpenFolders::default() };
        assert!(!take_in(&mut book, id, &later, 62.0));
        assert_eq!(pending_in(&book), [(id, sent.clone())]);
        // Its answer: the revision given, no longer pending.
        answered(book.get_mut(&key_of(id)).unwrap(), &sent, &OpenFolders { revision: 6, ..sent.clone() });
        assert_eq!((book[&key_of(id)].revision, book[&key_of(id)].pending), (6, false));
        assert!(pending_in(&book).is_empty());
        // Everything closed elsewhere later: closed here too, and kept to say so.
        let closed = OpenFolders { revision: 7, ..OpenFolders::default() };
        assert!(take_in(&mut book, id, &closed, 63.0));
        prune(&mut book, 63.0);
        assert!(book.contains_key(&key_of(id)) && read_tree(&book, id).is_empty());
    }

    // An answer to a change made here, which changed again meanwhile: still pending, to be told again.
    #[test]
    fn a_change_made_again_meanwhile_stays_pending() {
        let mut here = opened(1.0, &["a"]);
        here.pending = true;
        let sent = here.shared();
        here.tree = vec!["b".into()];
        answered(&mut here, &sent, &OpenFolders { revision: 2, ..sent.clone() });
        assert!(here.pending && here.revision == 2);
    }

    fn read_tree(book: &Book, id: Id) -> Vec<String> {
        book[&key_of(id)].tree.clone()
    }
}
