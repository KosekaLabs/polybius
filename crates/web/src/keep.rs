//! What survives a reload, on this device. Each place's draft is copied into the browser's storage as it changes (its
//! text, its files, when it changed, and whether the server was told it), so what the server never got (written while
//! the connection was down, or in the last instant before a reload) comes back at the start; the server's copy wins when
//! it is newer, or when the server was told this one (it was then sent, or changed, on another device). The bytes of a
//! file still uploading, and the pieces of a voice message being recorded, wait in IndexedDB (`public/ui/keep.js`):
//! after a reload the upload starts again, and the recording becomes a voice message in its place's draft, with the
//! words and files it was being sent with, if it was. A note's text not saved yet is kept the same way, with the
//! version it was written on (`UnsavedNote`), until a save takes it: what a session ending (or a reload) cut off comes
//! back when the note opens again.
//!
//! Everything is kept under its owner (`owner`): the person signed in and the workspace shown, since the browser's
//! storage is the server's, shared by its workspaces, while a channel's id is only its workspace's. What was kept before
//! the workspace was in the keys is taken in once (`take_in_old`), and what was kept before identifiers, naming people,
//! a workspace, a conversation or a thread by their old numbers, takes the names it has now (`name_by_identifiers`).

use std::cell::RefCell;

use polybius_protocol::{Id, Kind, Named};
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use crate::store::{Draft, DraftKey};

const DRAFT_PREFIX: &str = "polybius-draft-";
const RECORDING_PREFIX: &str = "polybius-recording-";
const SENDING_PREFIX: &str = "polybius-sending-";
const NOTE_PREFIX: &str = "polybius-note-";
/// How long a recording's note may go unchanged before it counts as left behind (its page closed without saying so,
/// a phone ending an app in the background). A recording goes on writing it every second.
const STALE_MS: f64 = 5_000.0;

/// Where this device notes, once, the workspace it showed last when what it kept had no workspace in its keys yet: the
/// one those keys are taken into (`take_in_old`).
const OLD_OWNER: &str = "polybius-keep-old-workspace";
/// The kinds of things kept in the browser's storage, each under its prefix, then its owner.
const PREFIXES: [&str; 4] = [DRAFT_PREFIX, RECORDING_PREFIX, SENDING_PREFIX, NOTE_PREFIX];

thread_local! {
    /// Whose drafts these are: the person signed in and the workspace shown (`owner_of`; none yet: empty).
    static OWNER: RefCell<String> = const { RefCell::new(String::new()) };
    /// What IndexedDB is still to move from the keys of before the workspace was in them (`take_in_old`): each prefix,
    /// and the one it becomes. Asked before anything else is asked there once the helper loaded (`ready`).
    static MOVES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The places where this page records now.
    static RECORDING_HERE: RefCell<Vec<DraftKey>> = const { RefCell::new(Vec::new()) };
}

/// The owner of what is kept for `person` in the workspace `workspace` (their identifiers, which never change):
/// `<person>@<workspace>`.
pub(crate) fn owner_of(person: Id, workspace: Id) -> String {
    format!("{person}@{workspace}")
}

/// The person signed in and the workspace shown, whose drafts are kept (a workspace not among the person's, which
/// never happens, keeps nothing: no one's).
pub fn set_owner(person: Id, workspace: Option<Id>) {
    OWNER.with(|owner| *owner.borrow_mut() = workspace.map_or_else(String::new, |workspace| owner_of(person, workspace)));
}

/// Whose things are kept now (the person signed in, in the workspace shown), if anyone's: what a call that ends later
/// compares, so that it never acts for someone else, or in another workspace.
pub fn owner() -> Option<String> {
    Some(me()).filter(|owner| !owner.is_empty())
}

fn me() -> String {
    OWNER.with(|owner| owner.borrow().clone())
}

/// Whether no one is signed in yet.
fn nobody() -> bool {
    OWNER.with(|owner| owner.borrow().is_empty())
}

/// A key, in the browser's storage, kept before the workspace was in the keys (anyone's): its prefix, the person it
/// named by their old number then (digits alone, as people were numbered before identifiers), and what followed.
fn unowned(key: &str) -> Option<(&'static str, &str, &str)> {
    PREFIXES.iter().find_map(|prefix| {
        let (person, rest) = key.strip_prefix(prefix)?.split_once('-')?;
        (!person.is_empty() && person.bytes().all(|b| b.is_ascii_digit())).then_some((*prefix, person, rest))
    })
}

/// The key, in the browser's storage, that something kept before the workspace was in the keys (`key`) takes now, if
/// it is `person`'s (named by the old number their identifier was made from), with that number: the same, with the
/// owner in the person's place (`polybius-draft-5-4-0` → `polybius-draft-<person>@<workspace>-4-0`).
fn renewed_key<'a>(key: &'a str, person: Id, owner: &str) -> Option<(String, &'a str)> {
    let (prefix, number, rest) = unowned(key)?;
    (Named::parse(number)?.id(Kind::User) == person).then(|| (format!("{prefix}{owner}-{rest}"), number))
}

/// Whether a key, in the browser's storage, is one kept before the workspace was in the keys (anyone's).
fn old_key(key: &str) -> bool {
    unowned(key).is_some()
}

fn storage_keys() -> Vec<String> {
    let Some(storage) = storage() else { return Vec::new() };
    (0..storage.length().unwrap_or(0)).filter_map(|index| storage.key(index).ok().flatten()).collect()
}

/// As the page starts, before any workspace shows: if this device keeps things from before the workspace was in their
/// keys, it notes once which workspace it showed last (`remembered`, its slug; none: empty), the one they were most
/// likely written in, and so the one they are taken into.
pub fn note_old_owner(remembered: Option<&str>) {
    let Some(storage) = storage() else { return };
    if storage.get_item(OLD_OWNER).ok().flatten().is_none() && storage_keys().iter().any(|key| old_key(key)) {
        let _ = storage.set_item(OLD_OWNER, remembered.unwrap_or_default());
    }
}

/// Whether the things kept before the workspace was in their keys go to the workspace `slug` (one of `slugs`, the
/// person's): the one the device showed last then (`noted`), or any, when that one is not the person's (or none was
/// noted), or the person is in only one.
fn takes_old(noted: &str, slug: &str, slugs: &[&str]) -> bool {
    noted == slug || slugs.len() <= 1 || !slugs.contains(&noted)
}

/// Takes in, once, what this device kept for `person` before the workspace was in the keys, as the workspace `slug`
/// shows (one of the person's `slugs`), if it is theirs (`takes_old`): it is kept under the owner now, as if written
/// here. Nothing kept is lost: what goes to no workspace now waits for the one it goes to.
pub fn take_in_old(person: Id, slug: &str, slugs: &[&str]) {
    take_in_unowned(person, slug, slugs);
    name_by_identifiers();
}

/// What `take_in_old` takes in: what was kept before the workspace was in the keys.
fn take_in_unowned(person: Id, slug: &str, slugs: &[&str]) {
    let Some(storage) = storage() else { return };
    let Some(noted) = storage.get_item(OLD_OWNER).ok().flatten() else { return };
    if nobody() || !takes_old(&noted, slug, slugs) {
        return;
    }
    let owner = me();
    // The old number the person's keys named them by, if any is kept: IndexedDB names their things by it too.
    let mut number = None;
    for key in storage_keys() {
        let Some((renewed, named)) = renewed_key(&key, person, &owner) else { continue };
        number.get_or_insert_with(|| named.to_owned());
        if let Ok(Some(value)) = storage.get_item(&key)
            && storage.set_item(&renewed, &value).is_ok()
        {
            let _ = storage.remove_item(&key);
        }
    }
    // (The bytes of files uploading and the pieces of recordings, in IndexedDB: before anything else is asked there.)
    if let Some(number) = number {
        MOVES.with(|moves| {
            moves.borrow_mut().extend(["up", "rec"].map(|kind| (format!("{number}:{kind}:"), format!("{owner}:{kind}:"))));
        });
    }
    if helper().is_some() {
        ask_moves();
    }
    if !storage_keys().iter().any(|key| old_key(key)) {
        let _ = storage.remove_item(OLD_OWNER);
    }
}

/// What follows the owner in a key kept under `prefix`, as it is named now, when it was kept before identifiers and
/// named a conversation or a thread by its old number then: a draft's or a recording's place (`4-12`), a note's
/// address (`/api/channels/4/note?path=a.md`).
fn renamed_rest(prefix: &str, rest: &str) -> Option<String> {
    let renamed = match prefix {
        DRAFT_PREFIX | RECORDING_PREFIX => place_name(parse_place(rest)?),
        NOTE_PREFIX => {
            let (channel, after) = rest.strip_prefix("/api/channels/")?.split_once('/')?;
            format!("/api/channels/{}/{after}", parse_channel(channel)?)
        }
        _ => return None,
    };
    (renamed != rest).then_some(renamed)
}

/// An owner kept before identifiers (`5@2`: the person's and the workspace's old numbers), as it is named now: by the
/// identifiers made from those numbers (`owner_of`). None when it is named so already, or is no owner.
fn renamed_owner(owner: &str) -> Option<String> {
    let (person, workspace) = owner.split_once('@')?;
    let now = owner_of(Named::parse(person)?.id(Kind::User), Named::parse(workspace)?.id(Kind::Workspace));
    (now != owner).then_some(now)
}

/// Whether an owner as a key kept names it (`whose`) is `owner`: named by identifiers, or kept before them, by the old
/// numbers they were made from.
pub fn names_owner(whose: &str, owner: &str) -> bool {
    whose == owner || renamed_owner(whose).as_deref() == Some(owner)
}

/// A key kept under an owner before identifiers, and the name it has now.
#[derive(Debug, PartialEq, Eq)]
struct RenamedKey<'a> {
    prefix: &'static str,
    /// Its owner then (`5@2`), and now (`renamed_owner`; the same if it was named so already).
    owner: &'a str,
    owner_now: String,
    /// What followed the owner then (`4-12`), and now (`renamed_rest`; the same if it was named so already).
    rest: &'a str,
    rest_now: String,
}

impl RenamedKey<'_> {
    /// The key it has now.
    fn now(&self) -> String {
        format!("{}{}-{}", self.prefix, self.owner_now, self.rest_now)
    }
}

/// A key kept under an owner before identifiers, its owner or what follows it naming people, a workspace, a
/// conversation or a thread by their old numbers then, as it is named now (`renamed_owner`, `renamed_rest`).
fn renamed_key(key: &str) -> Option<RenamedKey<'_>> {
    PREFIXES.iter().find_map(|prefix| {
        let (owner, rest) = key.strip_prefix(prefix)?.split_once('-')?;
        if !owner.contains('@') {
            return None;
        }
        let (owner_now, rest_now) = match (renamed_owner(owner), renamed_rest(prefix, rest)) {
            (None, None) => return None,
            (owner_now, rest_now) => {
                (owner_now.unwrap_or_else(|| owner.to_owned()), rest_now.unwrap_or_else(|| rest.to_owned()))
            }
        };
        Some(RenamedKey { prefix, owner, owner_now, rest, rest_now })
    })
}

/// Gives what this device kept before identifiers (anyone's), naming people, a workspace, a conversation or a thread by
/// their old numbers, the name it has now (`renamed_key`), once: so that it is found, changed and forgotten under that
/// name, as what is kept now is. A recording's pieces, in IndexedDB, follow its note, and the bytes of files uploading
/// follow their owner.
fn name_by_identifiers() {
    let Some(storage) = storage() else { return };
    let mut moved = false;
    // The owners renamed, then and now, each once.
    let mut owners: Vec<(String, String)> = Vec::new();
    for key in storage_keys() {
        let Some(renamed) = renamed_key(&key) else { continue };
        let Ok(Some(value)) = storage.get_item(&key) else { continue };
        // (Kept under both names, the one it has now was written last: it stays.)
        let now = renamed.now();
        let taken = storage.get_item(&now).ok().flatten().is_some() || storage.set_item(&now, &value).is_ok();
        if taken {
            let _ = storage.remove_item(&key);
        }
        let RenamedKey { prefix, owner, owner_now, rest, rest_now } = renamed;
        if prefix == RECORDING_PREFIX {
            let pieces = (format!("{owner}:rec:{rest}:"), format!("{owner_now}:rec:{rest_now}:"));
            MOVES.with(|moves| moves.borrow_mut().push(pieces));
            moved = true;
        }
        if owner != owner_now && !owners.iter().any(|(then, _)| then == owner) {
            owners.push((owner.to_owned(), owner_now));
        }
    }
    for (then, now) in owners {
        MOVES.with(|moves| moves.borrow_mut().push((format!("{then}:up:"), format!("{now}:up:"))));
        moved = true;
    }
    if moved && helper().is_some() {
        ask_moves();
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// A conversation as something kept on this device names it: by its identifier, or, kept before identifiers, by its
/// old number, which names the identifier made from it (`Id::of_number`).
pub fn parse_channel(text: &str) -> Option<Id> {
    Named::parse(text).map(|named| named.id(Kind::Channel))
}

/// What this device kept before identifiers names a conversation, a message or a file (`kind`) by the number it had
/// then: it names the identifier made from that number (`Id::of_number`) from now on.
pub fn upgrade_id(value: &mut serde_json::Value, kind: Kind) {
    if let Some(n) = value.as_i64() {
        *value = serde_json::Value::String(Id::of_number(kind, n).to_string());
    }
}

/// A draft kept before identifiers: its uploaded files by their old numbers.
fn upgrade_draft(draft: Option<&mut serde_json::Value>) {
    let files = draft.and_then(|d| d.get_mut("files")).and_then(serde_json::Value::as_array_mut);
    for file in files.into_iter().flatten() {
        if let Some(id) = file.get_mut("Uploaded").and_then(|a| a.get_mut("id")) {
            upgrade_id(id, Kind::Attachment);
        }
    }
}

/// What this device kept, as JSON, read as it is now: `upgrade` first brings what was kept before identifiers up to
/// date.
fn read_kept<T: serde::de::DeserializeOwned>(text: &str, upgrade: impl FnOnce(&mut serde_json::Value)) -> Option<T> {
    let mut kept: serde_json::Value = serde_json::from_str(text).ok()?;
    upgrade(&mut kept);
    serde_json::from_value(kept).ok()
}

/// A place's draft as kept (`Backup`), read.
fn read_backup(text: &str) -> Option<Backup> {
    read_kept(text, |kept| upgrade_draft(kept.get_mut("draft")))
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// A place as its keys name it: the conversation, then the thread (its first message's identifier; 0 for none).
fn place_name(key: DraftKey) -> String {
    match key.1 {
        Some(thread) => format!("{}-{thread}", key.0),
        None => format!("{}-0", key.0),
    }
}

/// A place from its name in a key; one kept before identifiers names its conversation and its thread by their old
/// numbers, which name the identifiers made from them (`Id::of_number`).
fn parse_place(name: &str) -> Option<DraftKey> {
    let (channel, thread) = name.split_once('-')?;
    let thread = match Named::parse(thread)? {
        Named::Number(0) => None,
        named => Some(named.id(Kind::Message)),
    };
    Some((parse_channel(channel)?, thread))
}

/// The browser storage's items whose key starts with `prefix`: what follows the prefix, and the value.
fn stored_under(prefix: &str) -> Vec<(String, String)> {
    let Some(storage) = storage() else { return Vec::new() };
    let mut found = Vec::new();
    for index in 0..storage.length().unwrap_or(0) {
        if let Ok(Some(key)) = storage.key(index)
            && let Some(rest) = key.strip_prefix(prefix)
            && let Ok(Some(value)) = storage.get_item(&key)
        {
            found.push((rest.to_owned(), value));
        }
    }
    found
}

/// A place's draft as this device keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub draft: Draft,
    /// When it last changed, by this device's clock (milliseconds).
    pub at: f64,
    /// Whether the server was told it (its text and its uploaded files) over an open connection.
    pub told: bool,
}

/// Which copy of a place's draft comes back at the start.
#[derive(Debug, PartialEq, Eq)]
pub enum Winner {
    /// This device's: the same as the server's (perhaps with files still uploading), or newer and never told.
    Local,
    /// The server's (or none, if it has none): this device's copy was told it, or is older.
    Server,
}

/// The server's copy of a place's draft, as `winner` compares it: its text, its files' ids, when it last changed (by
/// the server's clock, in milliseconds).
pub type ServerCopy<'a> = (&'a str, &'a [Id], i64);

/// Which copy of a place's draft comes back: this device's, if the server has the same, or if the server was never
/// told it and has nothing newer.
pub fn winner(local: &Backup, server: Option<ServerCopy>) -> Winner {
    let (body, files) = local.draft.uploaded();
    let ids: Vec<Id> = files.iter().map(|a| a.id).collect();
    let same = match server {
        Some((text, files, _)) => text == body && files == ids.as_slice(),
        None => body.is_empty() && ids.is_empty(),
    };
    if same {
        return Winner::Local;
    }
    if local.told {
        return Winner::Server;
    }
    match server {
        #[allow(clippy::cast_precision_loss)]
        Some((_, _, updated_at)) if updated_at as f64 > local.at => Winner::Server,
        _ => Winner::Local,
    }
}

/// What a backup becomes after a change: told only if it was and what the server keeps did not change.
fn next_backup(before: Option<Backup>, draft: &Draft, at: f64) -> Backup {
    let told = before.is_some_and(|b| b.told && b.draft.uploaded() == draft.uploaded());
    Backup { draft: draft.clone(), at, told }
}

/// The key of `owner`'s draft of a place, in the browser's storage.
fn draft_item_of(owner: &str, key: DraftKey) -> String {
    format!("{DRAFT_PREFIX}{owner}-{}", place_name(key))
}

fn draft_item(key: DraftKey) -> String {
    draft_item_of(&me(), key)
}

fn read_of(owner: &str, key: DraftKey) -> Option<Backup> {
    storage()?.get_item(&draft_item_of(owner, key)).ok().flatten().and_then(|text| read_backup(&text))
}

fn read(key: DraftKey) -> Option<Backup> {
    read_of(&me(), key)
}

fn write_of(owner: &str, key: DraftKey, backup: &Backup) {
    if let (Some(storage), Ok(text)) = (storage(), serde_json::to_string(backup)) {
        let _ = storage.set_item(&draft_item_of(owner, key), &text);
    }
}

fn write(key: DraftKey, backup: &Backup) {
    write_of(&me(), key, backup);
}

/// What could not be sent (`sent`), put back before what was written in its place since (`later`): its words, then a
/// line and theirs; its files, then theirs.
pub fn put_before(sent: Draft, later: Draft) -> Draft {
    let text = if later.text.is_empty() { sent.text } else { format!("{}\n{}", sent.text, later.text) };
    let mut files = sent.files;
    files.extend(later.files);
    Draft { text, files }
}

/// Keeps what `owner` could not send in a place (`sent`) for them on this device, when whoever is signed in now is
/// someone else, or the same person in another workspace: before their draft of the place as this device keeps it,
/// and not told to the server, so it comes back into that draft when Polybius next opens for them there.
pub fn keep_for(owner: &str, key: DraftKey, sent: &Draft) {
    if owner.is_empty() || sent.is_empty() {
        return;
    }
    let later = read_of(owner, key).map(|backup| backup.draft).unwrap_or_default();
    write_of(owner, key, &Backup { draft: put_before(sent.clone(), later), at: now(), told: false });
}

/// Keeps a place's draft as it is now (an empty one is forgotten).
pub fn save(key: DraftKey, draft: &Draft) {
    if nobody() {
        return;
    }
    if draft.is_empty() {
        forget(key);
        return;
    }
    write(key, &next_backup(read(key), draft, now()));
}

/// Keeps the server's copy of a place's draft, taken in: the server knows it.
pub fn save_told(key: DraftKey, draft: &Draft) {
    if nobody() {
        return;
    }
    if draft.is_empty() {
        forget(key);
        return;
    }
    write(key, &Backup { draft: draft.clone(), at: now(), told: true });
}

/// Forgets a place's draft (it was sent, or emptied).
pub fn forget(key: DraftKey) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&draft_item(key));
    }
}

/// The server was told a place's draft (its text, and its uploaded files' ids): if it is the one kept, it is told.
pub fn told(key: DraftKey, body: &str, ids: &[Id]) {
    let Some(mut backup) = read(key).filter(|b| !b.told) else { return };
    let (text, files) = backup.draft.uploaded();
    if text == body && files.iter().map(|a| a.id).eq(ids.iter().copied()) {
        backup.told = true;
        write(key, &backup);
    }
}

/// Every place's draft this device keeps for the person signed in.
pub fn backups() -> Vec<(DraftKey, Backup)> {
    if nobody() {
        return Vec::new();
    }
    stored_under(&format!("{DRAFT_PREFIX}{}-", me()))
        .into_iter()
        .filter_map(|(place, text)| Some((parse_place(&place)?, read_backup(&text)?)))
        .collect()
}

fn sending_item(id: &str) -> String {
    format!("{SENDING_PREFIX}{}-{id}", me())
}

/// Keeps a message on its way (`sending.rs`) until the server has it: it left its place's draft as it went.
pub fn keep_sending(id: &str, key: DraftKey, draft: &Draft) {
    if nobody() {
        return;
    }
    if let (Some(storage), Ok(text)) = (storage(), serde_json::to_string(&(key, draft))) {
        let _ = storage.set_item(&sending_item(id), &text);
    }
}

/// A message is no longer on its way.
pub fn forget_sending(id: &str) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&sending_item(id));
    }
}

/// The messages that were on their way when the page went (once, at the start), each forgotten here: they go back to
/// their drafts.
pub fn left_sending() -> Vec<(DraftKey, Draft)> {
    if nobody() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (id, text) in stored_under(&format!("{SENDING_PREFIX}{}-", me())) {
        forget_sending(&id);
        if let Some(left) = read_sending(&text) {
            found.push(left);
        }
    }
    found
}

/// A message on its way as kept (`keep_sending`), read; one kept before identifiers names its place's conversation and
/// thread, and its files, by their old numbers.
fn read_sending(text: &str) -> Option<(DraftKey, Draft)> {
    read_kept(text, |kept| {
        if let Some(key) = kept.get_mut(0) {
            for (part, kind) in [(0, Kind::Channel), (1, Kind::Message)] {
                if let Some(id) = key.get_mut(part) {
                    upgrade_id(id, kind);
                }
            }
        }
        upgrade_draft(kept.get_mut(1));
    })
}

/// A note's text not saved yet, and the version of the note it was written on (none for a note not loaded yet).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsavedNote {
    pub base: Option<String>,
    pub text: String,
}

/// What becomes of a note's kept text when the note opens.
#[derive(Debug, PartialEq, Eq)]
pub enum NoteComesBack {
    /// Nothing kept, or the note says the same now: nothing to do (and what was kept is forgotten).
    Nothing,
    /// Written on the version there now: it is shown and saved.
    Resume(String),
    /// The note changed since: it is shown, and waits for the person's choice, as when someone else saves meanwhile.
    Conflict(String),
}

/// What becomes of a note's kept text (`kept`) when the note opens at `version`, saying `text`.
pub fn coming_back(kept: Option<UnsavedNote>, version: &str, text: &str) -> NoteComesBack {
    match kept {
        Some(kept) if kept.text != text => {
            if kept.base.as_deref() == Some(version) {
                NoteComesBack::Resume(kept.text)
            } else {
                NoteComesBack::Conflict(kept.text)
            }
        }
        _ => NoteComesBack::Nothing,
    }
}

fn note_item(url: &str) -> String {
    format!("{NOTE_PREFIX}{}-{url}", me())
}

/// Keeps a note's text not saved yet (`url` is the note's address), written on version `base`.
pub fn keep_note(url: &str, base: Option<String>, text: &str) {
    if nobody() {
        return;
    }
    let note = UnsavedNote { base, text: text.to_owned() };
    if let (Some(storage), Ok(json)) = (storage(), serde_json::to_string(&note)) {
        let _ = storage.set_item(&note_item(url), &json);
    }
}

/// The text kept for a note, not saved yet, if any.
pub fn unsaved_note(url: &str) -> Option<UnsavedNote> {
    if nobody() {
        return None;
    }
    storage()?.get_item(&note_item(url)).ok().flatten().and_then(|json| serde_json::from_str(&json).ok())
}

/// Forgets a note's kept text: it was saved, or dropped.
pub fn forget_note(url: &str) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&note_item(url));
    }
}

// ---- IndexedDB, through `public/ui/keep.js` ----------------------------------------------------------------------

fn helper() -> Option<JsValue> {
    web_sys::window().and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusKeep")).ok()).filter(JsValue::is_object)
}

/// Asks the helper the moves still to make (`MOVES`), in order: what is asked after them runs after them.
fn ask_moves() {
    for (from, to) in MOVES.with(|moves| std::mem::take(&mut *moves.borrow_mut())) {
        let _ = ask("move", &[JsValue::from_str(&from), JsValue::from_str(&to)]);
    }
}

/// Waits for the helper to load (it loads beside the app), five seconds at most; the moves still to make go first.
async fn ready() -> bool {
    for _ in 0..100 {
        if helper().is_some() {
            ask_moves();
            return true;
        }
        gloo_timers::future::TimeoutFuture::new(50).await;
    }
    false
}

/// Asks the helper something now (so what is asked runs in that order), and gives its promise.
fn ask(name: &str, args: &[JsValue]) -> Option<js_sys::Promise> {
    let helper = helper()?;
    let function = js_sys::Reflect::get(&helper, &JsValue::from_str(name)).ok()?.dyn_into::<js_sys::Function>().ok()?;
    let args: js_sys::Array = args.iter().collect();
    function.apply(&helper, &args).ok()?.dyn_into::<js_sys::Promise>().ok()
}

async fn answer(promise: Option<js_sys::Promise>) -> JsValue {
    match promise {
        Some(promise) => JsFuture::from(promise).await.unwrap_or(JsValue::UNDEFINED),
        None => JsValue::UNDEFINED,
    }
}

fn upload_item_of(owner: &str, key: &str) -> String {
    format!("{owner}:up:{key}")
}

fn upload_item(key: &str) -> String {
    upload_item_of(&me(), key)
}

/// Keeps the bytes of a file being uploaded until it is in.
pub fn keep_upload(key: &str, blob: &web_sys::Blob) {
    let _ = ask("put", &[JsValue::from_str(&upload_item(key)), blob.into()]);
}

/// Keeps the bytes of a file for `owner` (not the one signed in now), to upload when Polybius next opens for them, as
/// their draft says (`keep_for`).
pub fn keep_upload_for(owner: &str, key: &str, blob: &web_sys::Blob) {
    let _ = ask("put", &[JsValue::from_str(&upload_item_of(owner, key)), blob.into()]);
}

/// The bytes kept of a file that was uploading, if any.
pub async fn upload_bytes(key: &str) -> Option<web_sys::Blob> {
    if !ready().await {
        return None;
    }
    answer(ask("get", &[JsValue::from_str(&upload_item(key))])).await.dyn_into::<web_sys::Blob>().ok()
}

/// Forgets the bytes of a file that is in (or given up on).
pub fn forget_upload(key: &str) {
    let _ = ask("remove", &[JsValue::from_str(&upload_item(key))]);
}

/// Forgets the bytes of every file that was uploading, but those still wanted (once, at the start).
pub async fn clean_uploads(wanted: Vec<String>) {
    if !ready().await {
        return;
    }
    let keep: js_sys::Array = wanted.iter().map(|key| JsValue::from_str(&upload_item(key))).collect();
    answer(ask("clean", &[JsValue::from_str(&format!("{}:up:", me())), keep.into()])).await;
}

/// What is noted of a recording under way in a place: which one, its type, its length so far, when it was last noted,
/// whether its page has gone, and once it is being sent with words or files, those (they left the draft as it went).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RecordingNote {
    id: u64,
    mime: String,
    ms: i64,
    at: f64,
    #[serde(default)]
    left: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    with: Option<Draft>,
}

fn recording_item_of(owner: &str, key: DraftKey) -> String {
    format!("{RECORDING_PREFIX}{owner}-{}", place_name(key))
}

fn recording_item(key: DraftKey) -> String {
    recording_item_of(&me(), key)
}

fn pieces_prefix_of(owner: &str, key: DraftKey, id: u64) -> String {
    format!("{owner}:rec:{}:{id}:", place_name(key))
}

fn pieces_prefix(key: DraftKey, id: u64) -> String {
    pieces_prefix_of(&me(), key, id)
}

fn read_note_of(owner: &str, key: DraftKey) -> Option<RecordingNote> {
    storage()?.get_item(&recording_item_of(owner, key)).ok().flatten().and_then(|text| read_recording_note(&text))
}

/// A recording's note as kept, read (the draft it goes with, kept before identifiers, brought up to date).
fn read_recording_note(text: &str) -> Option<RecordingNote> {
    read_kept(text, |kept| upgrade_draft(kept.get_mut("with")))
}

fn read_note(key: DraftKey) -> Option<RecordingNote> {
    read_note_of(&me(), key)
}

fn write_note(key: DraftKey, note: &RecordingNote) {
    if let (Some(storage), Ok(text)) = (storage(), serde_json::to_string(note)) {
        let _ = storage.set_item(&recording_item(key), &text);
    }
}

/// Keeps the next piece of a recording under way (`seq`: its number), with its type and its length so far.
pub fn keep_piece(key: DraftKey, id: u64, seq: u32, mime: &str, ms: i64, piece: &web_sys::Blob) {
    if nobody() {
        return;
    }
    let _ = ask("put", &[JsValue::from_str(&format!("{}{seq:06}", pieces_prefix(key, id))), piece.into()]);
    let with = read_note(key).filter(|n| n.id == id).and_then(|n| n.with);
    write_note(key, &RecordingNote { id, mime: mime.to_owned(), ms, at: now(), left: false, with });
    recording_here(key);
}

fn recording_here(key: DraftKey) {
    RECORDING_HERE.with(|here| {
        let mut here = here.borrow_mut();
        if !here.contains(&key) {
            here.push(key);
        }
    });
}

/// A recording is being sent with words or files (`draft`, which left its place's draft as it went): they are kept
/// with its pieces, so a reload before it is sent brings them back with it, into the draft.
pub fn send_with_recording(key: DraftKey, id: u64, draft: &Draft) {
    if nobody() || draft.is_empty() {
        return;
    }
    let mut note = read_note(key).filter(|n| n.id == id).unwrap_or(RecordingNote {
        id,
        mime: String::new(),
        ms: 0,
        at: now(),
        left: false,
        with: None,
    });
    note.with = Some(draft.clone());
    write_note(key, &note);
    recording_here(key);
}

/// Forgets a recording's pieces: it was sent, kept in its draft, or thrown away.
pub fn forget_recording(key: DraftKey, id: u64) {
    forget_recording_of(&me(), key, id);
}

/// Forgets the pieces of `owner`'s recording (the one signed in as it was recorded): it was sent, or kept in their
/// draft.
pub fn forget_recording_of(owner: &str, key: DraftKey, id: u64) {
    let _ = ask("clean", &[JsValue::from_str(&pieces_prefix_of(owner, key, id)), js_sys::Array::new().into()]);
    if read_note_of(owner, key).is_some_and(|n| n.id == id)
        && let Some(storage) = storage()
    {
        let _ = storage.remove_item(&recording_item_of(owner, key));
    }
    RECORDING_HERE.with(|here| here.borrow_mut().retain(|k| *k != key));
}

/// The page is going: its recordings under way are left behind, for the next start to take in.
pub fn leaving() {
    for key in RECORDING_HERE.with(|here| here.borrow().clone()) {
        if let Some(mut note) = read_note(key) {
            note.left = true;
            write_note(key, &note);
        }
    }
}

/// Whether a recording's note says it was left behind: its page said so, or it stopped being noted a while ago.
fn left_behind(left: bool, at: f64, now: f64) -> bool {
    left || now - at > STALE_MS
}

/// A recording left behind by a page that went: its place, which one, its length, its pieces as one file (none if it
/// had none yet), and the words and files it was being sent with, if any.
pub struct LeftRecording {
    pub key: DraftKey,
    pub id: u64,
    pub ms: i64,
    pub blob: Option<web_sys::Blob>,
    pub with: Option<Draft>,
}

/// The recordings left behind (once, at the start): those this page does not record, whose page went.
pub async fn left_recordings() -> Vec<LeftRecording> {
    if nobody() || !ready().await {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (place, text) in stored_under(&format!("{RECORDING_PREFIX}{}-", me())) {
        let (Some(key), Some(note)) = (parse_place(&place), read_recording_note(&text)) else { continue };
        if !left_behind(note.left, note.at, now()) || RECORDING_HERE.with(|here| here.borrow().contains(&key)) {
            continue;
        }
        let pieces = answer(ask("list", &[JsValue::from_str(&pieces_prefix(key, note.id))])).await;
        let pieces: js_sys::Array = pieces.dyn_into().unwrap_or_default();
        let blob = if pieces.length() == 0 {
            None
        } else {
            let options = web_sys::BlobPropertyBag::new();
            options.set_type(&note.mime);
            web_sys::Blob::new_with_blob_sequence_and_options(&pieces, &options).ok()
        };
        if blob.is_none() && note.with.is_none() {
            forget_recording(key, note.id);
            continue;
        }
        found.push(LeftRecording { key, id: note.id, ms: note.ms, blob, with: note.with });
    }
    found
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Attachment, AttachmentKind};

    use super::*;
    use crate::store::{DraftFile, Upload};
    use crate::test_ids::{c, m, u, w};

    /// The file once numbered `n`, by the identifier made from that number.
    fn file(n: i64) -> DraftFile {
        DraftFile::Uploaded(Attachment {
            id: crate::test_ids::f(n),
            name: format!("{n}.png"),
            mime: "image/png".into(),
            size: 1,
            kind: AttachmentKind::Image,
            duration_ms: None,
            transcript: None,
        })
    }

    fn uploading(key: &str) -> DraftFile {
        DraftFile::Uploading(Upload { key: key.into(), name: "big.pdf".into(), mime: "".into(), size: 9, voice_ms: None, live: None })
    }

    fn backup(text: &str, files: Vec<DraftFile>, at: f64, told: bool) -> Backup {
        Backup { draft: Draft { text: text.into(), files }, at, told }
    }

    #[test]
    fn the_same_copy_comes_back_with_its_uploads() {
        let local = backup("Look \u{FFFC} and \u{FFFC}", vec![file(7), uploading("u1")], 1_000.0, true);
        // The server keeps the uploaded file only, and its place.
        assert_eq!(winner(&local, Some(("Look \u{FFFC} and ", &[crate::test_ids::f(7)], 5_000))), Winner::Local);
        // A draft of files still uploading only: the server has nothing of it.
        assert_eq!(winner(&backup("\u{FFFC}", vec![uploading("u1")], 1_000.0, true), None), Winner::Local);
    }

    #[test]
    fn what_the_server_never_got_comes_back() {
        // Written while the connection was down, or just before a reload.
        let local = backup("Hello world", Vec::new(), 2_000.0, false);
        assert_eq!(winner(&local, Some(("Hello", &[], 1_500))), Winner::Local);
        assert_eq!(winner(&local, None), Winner::Local);
        // Unless the server's is newer: written on another device afterwards.
        assert_eq!(winner(&local, Some(("Hello there", &[], 9_000))), Winner::Server);
    }

    #[test]
    fn what_the_server_was_told_follows_the_server() {
        // Sent from another device: the server has nothing, and the message must not come back as a draft.
        let local = backup("Hello", Vec::new(), 2_000.0, true);
        assert_eq!(winner(&local, None), Winner::Server);
        // Changed on another device, even by a clock behind this one's.
        assert_eq!(winner(&local, Some(("Hello again", &[], 1_000))), Winner::Server);
    }

    #[test]
    fn a_change_is_told_again_only_if_what_the_server_keeps_changed() {
        let told = backup("Hi", Vec::new(), 1.0, true);
        // A file starts uploading: the server keeps the same.
        let more = Draft { text: "Hi\u{FFFC}".into(), files: vec![uploading("u1")] };
        assert!(next_backup(Some(told.clone()), &more, 2.0).told);
        // The words change: not told yet.
        let other = Draft { text: "Hi!".into(), files: Vec::new() };
        assert!(!next_backup(Some(told), &other, 2.0).told);
        assert!(!next_backup(None, &other, 2.0).told);
    }

    /// What is kept is its owner's: the person and the workspace, since a channel's id is only its workspace's. What was
    /// kept before the workspace was in the keys takes it once, in the workspace the device showed last.
    #[test]
    fn what_is_kept_is_the_persons_in_one_workspace() {
        let owner = owner_of(u(5), w(2));
        assert_eq!(owner, format!("{}@{}", u(5), w(2)));
        // Kept before, it named the person by their old number.
        let renewed = |key: &str| renewed_key(key, u(5), &owner).map(|(key, number)| (key, number.to_owned()));
        let took = |prefix: &str, rest: &str| Some((format!("{prefix}{owner}-{rest}"), "5".to_owned()));
        assert_eq!(renewed("polybius-draft-5-4-0"), took("polybius-draft-", "4-0"));
        assert_eq!(renewed("polybius-recording-5-4-12"), took("polybius-recording-", "4-12"));
        assert_eq!(renewed("polybius-sending-5-abc"), took("polybius-sending-", "abc"));
        assert_eq!(
            renewed("polybius-note-5-/api/channels/4/note?path=a.md"),
            took("polybius-note-", "/api/channels/4/note?path=a.md")
        );
        // Another person's, one taken in already, or something else: left as it is.
        let taken = format!("polybius-draft-{owner}-4-0");
        for key in ["polybius-draft-55-4-0", "polybius-draft-6-4-0", "polybius-draft-5@2-4-0", &taken, "polybius-workspace"] {
            assert_eq!(renewed(key), None, "{key}");
        }
        assert!(old_key("polybius-draft-5-4-0") && old_key("polybius-note-12-/api/channels/4/note?path=a.md"));
        for key in ["polybius-draft-5@2-4-0", &taken, "polybius-workspace", "polybius-keep-old-workspace"] {
            assert!(!old_key(key), "{key}");
        }
        // Taken into the workspace shown last, else into any, when that one is not the person's or they have one only.
        assert!(takes_old("atlas", "atlas", &["atlas", "beta"]));
        assert!(!takes_old("atlas", "beta", &["atlas", "beta"]));
        assert!(takes_old("gone", "beta", &["atlas", "beta"]));
        assert!(takes_old("", "beta", &["atlas", "beta"]));
        assert!(takes_old("atlas", "beta", &["beta"]));
    }

    /// What one could not send goes back before what was written in its place since, and under its owner's keys,
    /// never another's (another person's, or the same person's in another workspace).
    #[test]
    fn what_could_not_be_sent_goes_back_to_its_owner() {
        let sent = Draft { text: "See \u{FFFC}".into(), files: vec![file(3)] };
        assert_eq!(put_before(sent.clone(), Draft::default()), sent);
        let later = Draft { text: "Also \u{FFFC}".into(), files: vec![file(4)] };
        assert_eq!(
            put_before(sent, later),
            Draft { text: "See \u{FFFC}\nAlso \u{FFFC}".into(), files: vec![file(3), file(4)] }
        );
        let (ada_here, ada_there, bo_here) = (owner_of(u(5), w(2)), owner_of(u(5), w(3)), owner_of(u(6), w(2)));
        assert_eq!(draft_item_of(&ada_here, (c(4), None)), format!("polybius-draft-{ada_here}-{}-0", c(4)));
        assert_ne!(draft_item_of(&ada_here, (c(4), None)), draft_item_of(&ada_there, (c(4), None)));
        assert_ne!(draft_item_of(&ada_here, (c(4), None)), draft_item_of(&bo_here, (c(4), None)));
        assert_eq!(upload_item_of(&ada_here, "u1"), format!("{ada_here}:up:u1"));
        assert_eq!(
            recording_item_of(&ada_here, (c(4), Some(m(12)))),
            format!("polybius-recording-{ada_here}-{}-{}", c(4), m(12))
        );
        assert_eq!(pieces_prefix_of(&ada_here, (c(4), None), 9), format!("{ada_here}:rec:{}-0:9:", c(4)));
    }

    #[test]
    fn places_are_named_and_read_back() {
        let channel = Id::parse("q8w2e4r6t0yu").unwrap();
        let thread = Id::parse("k3j9x0aq2m7b").unwrap();
        assert_eq!(place_name((channel, None)), "q8w2e4r6t0yu-0");
        assert_eq!(place_name((channel, Some(thread))), "q8w2e4r6t0yu-k3j9x0aq2m7b");
        assert_eq!(parse_place("q8w2e4r6t0yu-0"), Some((channel, None)));
        assert_eq!(parse_place("q8w2e4r6t0yu-k3j9x0aq2m7b"), Some((channel, Some(thread))));
        // One kept before identifiers: its conversation's and its thread's old numbers name the identifiers made from
        // them.
        assert_eq!(parse_place("4-0"), Some((c(4), None)));
        assert_eq!(parse_place("4-12"), Some((c(4), Some(m(12)))));
        assert_eq!(parse_place("4-k3j9x0aq2m7b"), Some((c(4), Some(thread))));
        assert_eq!(parse_place("4"), None);
        assert_eq!(parse_place("x-1"), None);
        assert_eq!(parse_place("4-nope"), None);
    }

    #[test]
    fn a_recording_is_left_behind_when_its_page_said_so_or_went_quiet() {
        assert!(left_behind(true, 10_000.0, 10_100.0));
        assert!(!left_behind(false, 10_000.0, 12_000.0));
        assert!(left_behind(false, 10_000.0, 16_000.0));
    }

    #[test]
    fn a_recording_keeps_what_it_is_sent_with() {
        // A recording sent alone: nothing with it.
        let old: RecordingNote = serde_json::from_str(r#"{"id":7,"mime":"audio/webm","ms":1200,"at":5.0}"#).unwrap();
        assert!(!old.left && old.with.is_none());
        assert!(!serde_json::to_string(&old).unwrap().contains("with"));
        // Sent with words and a file: they come back with it.
        let with = Draft { text: "See \u{FFFC}".into(), files: vec![file(3)] };
        let note = RecordingNote { with: Some(with.clone()), ..old };
        let read: RecordingNote = serde_json::from_str(&serde_json::to_string(&note).unwrap()).unwrap();
        assert_eq!(read.with, Some(with));
    }

    // What a device kept before identifiers (its files, and a thread, by their old numbers) still comes back, naming
    // the identifiers made from those numbers.
    #[test]
    fn what_was_kept_before_identifiers_comes_back() {
        let old = r#"{"draft":{"text":"Look \ufffc","files":[{"Uploaded":{"id":7,"name":"7.png","mime":"image/png",
            "size":1,"kind":"image","duration_ms":null,"transcript":null}},{"Uploading":{"key":"u1","name":"big.pdf",
            "mime":"","size":9,"voice_ms":null,"live":null}}]},"at":1000.0,"told":true}"#;
        let read = read_backup(old).unwrap();
        assert_eq!(read, backup("Look \u{FFFC}", vec![file(7), uploading("u1")], 1_000.0, true));
        // As it is kept now, it reads back as it is.
        assert_eq!(read_backup(&serde_json::to_string(&read).unwrap()), Some(read));
        let note = r#"{"id":3,"mime":"audio/webm","ms":1200,"at":5.0,"with":{"text":"","files":[{"Uploaded":{"id":7,
            "name":"7.png","mime":"image/png","size":1,"kind":"image","duration_ms":null,"transcript":null}}]}}"#;
        assert_eq!(read_recording_note(note).and_then(|n| n.with).map(|d| d.files), Some(vec![file(7)]));
        // A message on its way, in the thread 12 of the conversation 4.
        let sending = r#"[[4,12],{"text":"Hi \ufffc","files":[{"Uploaded":{"id":7,"name":"7.png","mime":"image/png",
            "size":1,"kind":"image","duration_ms":null,"transcript":null}}]}]"#;
        let left = Draft { text: "Hi \u{FFFC}".into(), files: vec![file(7)] };
        assert_eq!(read_sending(sending), Some(((c(4), Some(m(12))), left.clone())));
        let now = serde_json::to_string(&((c(4), Some(m(12))), &left)).unwrap();
        assert_eq!(read_sending(&now), Some(((c(4), Some(m(12))), left)));
        // The keys that named their owner, a conversation or a thread by old numbers take the names they have now,
        // once; the keys of before the workspace was in them wait for `take_in_old`, and what has its name now stays.
        let ada = owner_of(u(5), w(2));
        let renamed = |key: &str| renamed_key(key).map(|renamed| renamed.now());
        assert_eq!(renamed("polybius-draft-5@2-4-0"), Some(format!("polybius-draft-{ada}-{}-0", c(4))));
        assert_eq!(renamed(&format!("polybius-draft-{ada}-4-0")), Some(format!("polybius-draft-{ada}-{}-0", c(4))));
        assert_eq!(renamed(&format!("polybius-draft-5@2-{}-0", c(4))), Some(format!("polybius-draft-{ada}-{}-0", c(4))));
        assert_eq!(renamed("polybius-recording-5@2-4-12"), Some(format!("polybius-recording-{ada}-{}-{}", c(4), m(12))));
        assert_eq!(
            renamed("polybius-note-5@2-/api/channels/4/note?path=a-b.md"),
            Some(format!("polybius-note-{ada}-/api/channels/{}/note?path=a-b.md", c(4)))
        );
        // What follows the owner but names no place keeps its words.
        assert_eq!(renamed("polybius-sending-5@2-4-0"), Some(format!("polybius-sending-{ada}-4-0")));
        let then = renamed_key("polybius-recording-5@2-4-12").map(|renamed| (renamed.owner, renamed.rest));
        assert_eq!(then, Some(("5@2", "4-12")));
        let kept_now = [
            format!("polybius-draft-{ada}-{}-0", c(4)),
            format!("polybius-note-{ada}-/api/channels/{}/note?path=a.md", c(4)),
            format!("polybius-sending-{ada}-4-0"),
            "polybius-draft-5-4-0".to_owned(),
            "polybius-workspace".to_owned(),
        ];
        for key in kept_now {
            assert_eq!(renamed(&key), None, "{key}");
        }
    }

    #[test]
    fn a_notes_unsaved_text_comes_back_on_the_version_it_was_written_on() {
        let kept = |base: Option<&str>, text: &str| Some(UnsavedNote { base: base.map(str::to_owned), text: text.into() });
        // Nothing kept, or saved after all: nothing comes back.
        assert_eq!(coming_back(None, "v1", "# A"), NoteComesBack::Nothing);
        assert_eq!(coming_back(kept(Some("v1"), "# A\nmore"), "v2", "# A\nmore"), NoteComesBack::Nothing);
        // Written on the version there now: saved again.
        assert_eq!(coming_back(kept(Some("v1"), "# A\nmore"), "v1", "# A"), NoteComesBack::Resume("# A\nmore".into()));
        // The note changed since (or the base was never known): the person chooses.
        assert_eq!(coming_back(kept(Some("v1"), "# A\nmore"), "v2", "# B"), NoteComesBack::Conflict("# A\nmore".into()));
        assert_eq!(coming_back(kept(None, "# A\nmore"), "v1", "# A"), NoteComesBack::Conflict("# A\nmore".into()));
        // It is kept as it was written.
        let note = UnsavedNote { base: Some("v1".into()), text: "é\n".into() };
        let read: UnsavedNote = serde_json::from_str(&serde_json::to_string(&note).unwrap()).unwrap();
        assert_eq!(read, note);
    }
}
