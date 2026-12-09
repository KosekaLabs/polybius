//! A conversation's project folder: its tree of notes, whiteboards and files beside the note or the whiteboard open, and
//! under them its data folder, read only (`data_folder`).
//! Notes are Markdown, shown rendered and edited in place (saved as you type); whiteboards are Excalidraw, loaded the
//! first time one opens (`/whiteboard/excalidraw.js`, built from `crates/web/whiteboard`).

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gloo_timers::callback::Timeout;
use js_sys::{Array, Function, Promise, Reflect};
use polybius_protocol::{Entry, EntryKind, Id, MoveEntry, NewFolder, NoteContent, SaveNote, SetIcon};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::{plural, tr, trf},
    keep,
    markdown::{self, NoteContext},
    menu::Choice,
    store::{CodeView, Store},
};

const OPEN_NOTE_EVENT: &str = "polybius-open-note";

/// Follows a link clicked in rendered Markdown: a note link opens the note, a web link opens in a new tab.
pub fn follow_link(e: web_sys::MouseEvent) {
    let Some(anchor) =
        e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).and_then(|el| el.closest("a").ok().flatten())
    else {
        return;
    };
    // A file's chip in a message opens its file itself, or shows its preview (`attachments::listen_for_chips`).
    if anchor.class_list().contains("file-chip") {
        return;
    }
    let href = anchor.get_attribute("href").unwrap_or_default();
    let Some(window) = web_sys::window() else { return };
    e.prevent_default();
    // A channel's document (its chip in a message, a link to it) opens here, in its channel's files.
    if crate::doc_links::follow(&href, &e) {
        return;
    }
    // A message (a link to it, `/?m=<id>`) shows in its conversation, however far back.
    if crate::doc_links::follow_message(&href, &e) {
        return;
    }
    // A ticket (a link to it, `/?t=<id>`) shows in Tickets, open or closed.
    if crate::doc_links::follow_ticket(&href, &e) {
        return;
    }
    if let Some(path) = href.strip_prefix("#note:") {
        let decoded = js_sys::decode_uri_component(path).map(String::from).unwrap_or_else(|_| path.to_owned());
        let init = web_sys::CustomEventInit::new();
        init.set_detail(&JsValue::from_str(&decoded));
        if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict(OPEN_NOTE_EVENT, &init) {
            let _ = window.dispatch_event(&event);
        }
    } else if !href.is_empty() && href != "#" {
        let _ = window.open_with_url_and_target_and_features(&href, "_blank", "noopener");
    }
}

/// A note or board open, and what its saves share, so that what is not saved yet goes before the page is hidden or
/// closed.
struct OpenFile {
    url: String,
    saving: Rc<Saving>,
    after: Rc<dyn Fn()>,
    /// For a board: the library and the element, to flush the change Excalidraw holds back.
    board: Option<(JsValue, web_sys::Element)>,
}

/// A file's address, its saves and what runs after each.
type Pending = (String, Rc<Saving>, Rc<dyn Fn()>);

thread_local! {
    static OPEN_FILES: RefCell<Vec<OpenFile>> = const { RefCell::new(Vec::new()) };
}

fn register_open(file: OpenFile) {
    OPEN_FILES.with_borrow_mut(|files| files.push(file));
}

fn unregister_open(saving: &Rc<Saving>) {
    OPEN_FILES.with_borrow_mut(|files| files.retain(|f| !Rc::ptr_eq(&f.saving, saving)));
}

/// The page is hidden (a phone app sent to the background, a tab switched): what is not saved yet is saved now.
fn save_open_files(store: Store) {
    let boards: Vec<(JsValue, web_sys::Element)> =
        OPEN_FILES.with_borrow(|files| files.iter().filter_map(|f| f.board.clone()).collect());
    for (library, element) in boards {
        let _ = call(&library, "flush", &[JsValue::from(element)]);
    }
    let pending: Vec<Pending> = OPEN_FILES
        .with_borrow(|files| files.iter().map(|f| (f.url.clone(), Rc::clone(&f.saving), Rc::clone(&f.after))).collect());
    for (url, saving, after) in pending {
        if saving.unsaved.borrow().is_some() {
            save_soon(store, url, saving, after);
        }
    }
}

/// Whether a note or board open has a change not saved yet, or a save still on its way (after flushing the boards).
fn pending_on_leave() -> bool {
    OPEN_FILES.with_borrow(|files| {
        for file in files {
            if let Some((library, element)) = &file.board {
                let _ = call(library, "flush", &[JsValue::from(element.clone())]);
            }
        }
        files.iter().any(|f| !f.saving.blocked.get() && (f.saving.in_flight.get() || f.saving.unsaved.borrow().is_some()))
    })
}

/// The page is closing: what is not saved yet goes in requests that outlive it (`keepalive`).
fn send_open_files_on_close() {
    OPEN_FILES.with_borrow(|files| {
        for file in files {
            if let Some((library, element)) = &file.board {
                let _ = call(library, "flush", &[JsValue::from(element.clone())]);
            }
        }
        for file in files {
            let Some(content) = file.saving.unsaved.borrow().clone() else { continue };
            if file.saving.blocked.get() {
                continue;
            }
            // A keepalive request carries at most 64 KB, and one sent while a save is on its way would go on a stale
            // base: in those cases the page has already asked the person before leaving (see `pending_on_leave`).
            if content.len() > 60_000 || file.saving.in_flight.get() {
                continue;
            }
            let form = SaveNote { content, base_version: file.saving.version(), create: false };
            let (Some(window), Ok(body), Ok(headers)) =
                (web_sys::window(), serde_json::to_string(&form), web_sys::Headers::new())
            else {
                continue;
            };
            let _ = headers.set("content-type", "application/json");
            let _ = headers.set(api::FROM_POLYBIUS.0, api::FROM_POLYBIUS.1);
            let init = web_sys::RequestInit::new();
            init.set_method("PUT");
            // web-sys has no setter for it: RequestInit is a plain object, so the field is set directly.
            let _ = Reflect::set(&init, &JsValue::from_str("keepalive"), &JsValue::TRUE);
            init.set_headers(&headers);
            init.set_body(&JsValue::from_str(&body));
            let _ = window.fetch_with_str_and_init(&file.url, &init);
        }
    });
}

/// Opens notes asked for by note links (in notes and in messages) in the conversation open, and saves what is open
/// when the page is hidden or closed.
pub fn listen_for_note_links(store: Store) {
    let Some(window) = web_sys::window() else { return };
    let on_hidden = Closure::<dyn FnMut()>::new(move || {
        let hidden = web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Hidden);
        if hidden {
            save_open_files(store);
        }
    });
    if let Some(document) = window.document() {
        let _ = document.add_event_listener_with_callback("visibilitychange", on_hidden.as_ref().unchecked_ref());
    }
    on_hidden.forget(); // lives as long as the page
    let on_close = Closure::<dyn FnMut()>::new(send_open_files_on_close);
    let _ = window.add_event_listener_with_callback("pagehide", on_close.as_ref().unchecked_ref());
    on_close.forget(); // lives as long as the page
    // Leaving while a change is not saved yet (or still on its way): the browser asks first.
    let on_leave = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        if pending_on_leave() {
            e.prevent_default();
            let _ = Reflect::set(&e, &JsValue::from_str("returnValue"), &JsValue::from_str(""));
        }
    });
    let _ = window.add_event_listener_with_callback("beforeunload", on_leave.as_ref().unchecked_ref());
    on_leave.forget(); // lives as long as the page
    let on_open = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |e: web_sys::CustomEvent| {
        if let Some(path) = e.detail().as_string() {
            store.open_path.set(Some(path));
            store.pane.set(crate::store::Pane::Folder);
        }
    });
    let _ = window.add_event_listener_with_callback(OPEN_NOTE_EVENT, on_open.as_ref().unchecked_ref());
    on_open.forget(); // lives as long as the page
}

fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Opens a file of the open conversation's folder in its Files pane, as its row in the tree does: a note, a board, a
/// page, a PDF or a picture as Polybius shows it, any other file in the repository's view, on the main branch.
pub(crate) fn open_in_files(store: Store, path: &str) {
    if entry_kind_of(path) == EntryKind::File && !is_image(path) {
        store.code_rev.set(None);
        store.code.set(CodeView::File { path: path.to_owned() });
        crate::code::show_in_files(store);
    } else {
        store.files_repo.set(false);
        store.open_path.set(Some(path.to_owned()));
        store.pane.set(crate::store::Pane::Folder);
    }
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn depth(path: &str) -> usize {
    path.matches('/').count()
}

/// The folders holding a path, outermost first (`a/b/c.md`: `a`, then `a/b`).
fn folders_above(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(move |(at, _)| &path[..at])
}

/// Whether a path is the folder's own or under it.
fn within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Where a path goes when `from` moves to `to`: the path moved, or one under the folder moved.
fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    let rest = path.strip_prefix(from)?;
    if rest.is_empty() { Some(to.to_owned()) } else { rest.strip_prefix('/').map(|rest| format!("{to}/{rest}")) }
}

/// Whether an entry shows in the tree: every folder holding it is open (what is at the top always shows).
fn in_open_folders(path: &str, opened: &std::collections::HashSet<String>) -> bool {
    folders_above(path).all(|folder| opened.contains(folder))
}

/// Whether every folder holding `path` is open but the notes' folder itself (the top, among the notes alone).
fn in_open_folders_below_notes(path: &str, opened: &std::collections::HashSet<String>) -> bool {
    in_notes(path) && folders_above(path).filter(|folder| *folder != NOTES).all(|folder| opened.contains(folder))
}

/// The folders of a conversation's tree, by their paths; none while the tree is empty (not loaded yet).
fn existing_folders(entries: &[Entry]) -> Option<std::collections::HashSet<String>> {
    if entries.is_empty() {
        return None;
    }
    Some(entries.iter().filter(|e| e.kind == EntryKind::Folder).map(|e| e.path.clone()).collect())
}

/// Opens the folders holding a path, so that it shows in the tree.
fn open_folders_of(opened: Signal<std::collections::HashSet<String>>, path: &str) {
    // (Read first, written after: a signal is never written inside another's reading.)
    let closed: Vec<String> =
        opened.with_untracked(|o| folders_above(path).filter(|f| !o.contains(*f)).map(str::to_owned).collect());
    if !closed.is_empty() {
        opened.update(|o| o.extend(closed));
    }
}

fn is_image(path: &str) -> bool {
    let lower = path.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif"].iter().any(|ext| lower.ends_with(ext))
}

/// A file's name as Polybius shows it anywhere (the tree, a chip, the Files view): its name, without the ending of a
/// note, a canvas or a page.
pub(crate) fn shown_name_of(path: &str) -> &str {
    shown_name(name_of(path))
}

/// The icon a file shows by its name anywhere (the tree, a chip, the Files view), when it has none of its own.
pub(crate) fn icon_of(path: &str) -> &'static str {
    default_icon(entry_kind_of(path))
}

/// The icon an entry shows when it has none of its own.
fn default_icon(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Folder => "folder",
        EntryKind::Note => "document-text",
        EntryKind::Drawing => "pen-new-square",
        EntryKind::Pdf => "file-text",
        EntryKind::Page => "window-frame",
        EntryKind::File => "file",
    }
}

/// What a path is, by its name (as the server tells it).
fn entry_kind_of(path: &str) -> EntryKind {
    match path.rsplit_once('.').map(|(_, ext)| ext.to_lowercase()).as_deref() {
        Some("md") => EntryKind::Note,
        Some("excalidraw") => EntryKind::Drawing,
        Some("pdf") => EntryKind::Pdf,
        Some("html" | "htm") => EntryKind::Page,
        _ => EntryKind::File,
    }
}

/// Whether a path is a page's (`.html`, `.htm`).
fn is_page(path: &str) -> bool {
    entry_kind_of(path) == EntryKind::Page
}

/// A file's name as the tree and its view show it: a note's, a page's and a board's without their ending.
pub(crate) fn shown_name(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    [".md", ".excalidraw", ".html", ".htm"]
        .iter()
        .find(|ending| lower.ends_with(*ending) && lower.len() > ending.len())
        .map_or(name, |ending| &name[..name.len() - ending.len()])
}

/// The folder at a repository's top that holds its notes, canvases and pages.
pub const NOTES: &str = ".polybius";

/// Whether `path` is in the notes' folder (not the folder itself).
fn in_notes(path: &str) -> bool {
    path.strip_prefix(NOTES).is_some_and(|rest| rest.starts_with('/'))
}

/// The paths shown: the whole repository, or what the notes' folder holds.
fn shown_entries(entries: &[Entry], everything: bool) -> std::collections::HashSet<&str> {
    entries.iter().filter(|e| everything || in_notes(&e.path)).map(|e| e.path.as_str()).collect()
}

/// Where an entry dragged over a row of the notes would go: before it, after it, or into it (a folder's middle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Before,
    After,
    Into,
}

/// The name of the entry after `path` in its folder, `skip` aside (none if it is the last): where an entry dropped
/// after `path` goes before.
fn next_beside<'a>(entries: &'a [Entry], path: &str, skip: &str) -> Option<&'a str> {
    let folder = parent_of(path);
    let mut beside = entries.iter().filter(|e| parent_of(&e.path) == folder && e.path != skip).map(|e| e.path.as_str());
    beside.position(|p| p == path)?;
    beside.next().map(name_of)
}

/// What a row's ⋯ menu does.
#[derive(Clone)]
enum RowAction {
    TogglePin,
    Download,
    Rename,
    Icon,
    Archive,
    Delete,
    MoveInto(String),
}

/// Downloads a file of the tree, or a folder as a ZIP, as a link would.
fn download(channel_id: Option<Id>, path: &str, folder: bool) {
    let Some(channel_id) = channel_id else { return };
    let url = if folder {
        format!("/api/channels/{channel_id}/archive?path={}", markdown::encode(path))
    } else {
        format!("/api/channels/{channel_id}/raw?path={}&download=true", markdown::encode(path))
    };
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Ok(link) = document.create_element("a") else { return };
    let _ = link.set_attribute("href", &url);
    let _ = link.set_attribute("download", "");
    if let Ok(link) = link.dyn_into::<web_sys::HtmlElement>() {
        link.click();
    }
}

/// Whether `path` may move into `folder` ("" for the top): not into itself or what it holds, nor where it is already.
fn can_move_into(path: &str, folder: &str) -> bool {
    parent_of(path) != folder && !within(folder, path)
}

/// Whether what is dragged over carries files (from the computer).
fn carries_files(e: &web_sys::DragEvent) -> bool {
    e.data_transfer().is_some_and(|data| data.types().iter().any(|t| t.as_string().as_deref() == Some("Files")))
}

fn prompt(message: &str, default: &str) -> Option<String> {
    web_sys::window()?
        .prompt_with_message_and_default(message, default)
        .ok()
        .flatten()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Reloads the tree of the conversation open. A direct conversation has none: the pane stays made while one is open
/// (it went back to the chat), and asks for nothing.
fn load_tree(store: Store, channel_id: Id) {
    if store.channel(channel_id).is_some_and(|c| c.kind == polybius_protocol::ChannelKind::Direct) {
        return;
    }
    spawn_local(async move {
        match api::get::<Vec<Entry>>(&format!("/api/channels/{channel_id}/tree")).await {
            Ok(entries) if store.current.get_untracked() == Some(channel_id) => {
                if store.tree.with_untracked(|tree| *tree != entries) {
                    store.tree.set(entries);
                }
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

#[component]
pub fn Folder() -> View {
    let store = use_context::<Store>();
    let current = create_selector(move || store.current.get());
    // The folders opened, by their paths: those this device left open in this conversation, or none the first time.
    // (The pane is made again for each conversation, so nothing opened in one stays open in another; each one's are
    // remembered as they change, `open_folders`.)
    let made_for = store.current.get_untracked();
    let opened = create_signal(made_for.map(crate::open_folders::tree).unwrap_or_default());
    // Only the notes' folder shows at first (`.polybius`: notes, canvases, pages, in the order people gave them); the
    // whole repository is there for whoever asks.
    let show_all = create_signal(false);
    // The row whose ⋯ menu is open, and its button (the menu hangs from it).
    let menu_for = create_signal(None::<(String, web_sys::Element)>);
    // What is being dragged in the tree (its path), and the folder it would go into ("" for the top), lit meanwhile.
    let dragged = create_signal(None::<String>);
    let drop_into = create_signal(None::<String>);
    // Among the notes, the row it would go beside (or into), and on which side, lit meanwhile.
    let drop_at = create_signal(None::<(String, Side)>);
    // How many files are on their way in.
    let uploading = create_signal(0usize);
    let picker = create_node_ref();

    create_effect(move || {
        if let Some(id) = current.get() {
            load_tree(store, id);
        }
    });
    // A change said since the pane opened (not one said before: the first load reads it), and a commit from elsewhere
    // (the Code pane, a merge, the agent), which changes the files too.
    let seen_change = Cell::new(store.folder_changed.get_clone_untracked());
    create_effect(move || {
        let change = store.folder_changed.get_clone();
        if change == seen_change.replace(change.clone()) {
            return;
        }
        if let Some((channel_id, _)) = change
            && current.get_untracked() == Some(channel_id)
        {
            load_tree(store, channel_id);
        }
    });
    let seen_version = Cell::new(store.code_version.get_untracked());
    create_effect(move || {
        let version = store.code_version.get();
        if version == seen_version.replace(version) {
            return;
        }
        if let Some(id) = current.get_untracked() {
            load_tree(store, id);
        }
    });
    // What is open shows in the tree: the note, board or file open, or the code file shown, opens the folders holding it.
    let open_item = create_selector(move || {
        store.open_path.get_clone().or_else(|| {
            if !store.files_repo.get() {
                return None;
            }
            store.code.with(|c| match c {
                CodeView::File { path } => Some(path.clone()),
                _ => None,
            })
        })
    });
    create_effect(move || {
        if let Some(path) = open_item.get_clone() {
            open_folders_of(opened, &path);
        }
    });
    create_effect(move || {
        let folders = opened.get_clone();
        if let Some(id) = made_for {
            crate::open_folders::keep_tree(id, &folders);
        }
    });
    // What another of the person's devices opened or closed here shows here too.
    create_effect(move || {
        store.open_folders_taken.track();
        if let Some(id) = made_for {
            let now = crate::open_folders::tree(id);
            if opened.with_untracked(|o| *o != now) {
                opened.set(now);
            }
        }
    });
    // A folder no longer there (deleted, renamed, moved, here or elsewhere) is forgotten once the tree says so, on this
    // device alone (each finds it gone itself). (Read first, written after; and an empty tree is one not loaded yet, as
    // when another conversation opens.)
    create_effect(move || {
        let Some(folders) = store.tree.with(|entries| existing_folders(entries)) else { return };
        let gone = opened.with_untracked(|o| o.iter().any(|path| !folders.contains(path)));
        if gone {
            let retained: std::collections::HashSet<String> =
                opened.with_untracked(|o| o.iter().filter(|path| folders.contains(*path)).cloned().collect());
            if let Some(id) = made_for {
                crate::open_folders::quietly(|| crate::open_folders::keep_tree(id, &retained));
            }
            opened.set(retained);
        }
    });

    // The top of what shows: the notes' folder, or the repository's.
    let base = move || if show_all.get_untracked() { String::new() } else { NOTES.to_owned() };
    // Where new entries go: the folder of what is open (if it shows), or the top of what shows (last there).
    let target_folder = move || {
        let open = store.open_path.get_clone_untracked().filter(|p| show_all.get_untracked() || in_notes(p));
        open.map_or_else(base, |p| parent_of(&p).to_owned())
    };
    let joined = move |folder: &str, name: &str| if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") };

    let new_file = move |kind: EntryKind| {
        let Some(channel_id) = current.get() else { return };
        let (question, ext) = match kind {
            EntryKind::Drawing => (tr("Name of the new canvas"), ".excalidraw"),
            EntryKind::Page => (tr("Name of the new page"), ".html"),
            _ => (tr("Name of the new note"), ".md"),
        };
        let Some(name) = prompt(question, "") else { return };
        let name = name.trim_end_matches(ext).to_owned();
        let path = joined(&target_folder(), &format!("{name}{ext}"));
        let content = match kind {
            EntryKind::Drawing => String::new(),
            EntryKind::Page => crate::page::starter(&name),
            _ => format!("# {name}\n\n"),
        };
        spawn_local(async move {
            // Create-only: an existing note or board of that name is never written over.
            let form = SaveNote { content, base_version: None, create: true };
            let url = format!("/api/channels/{channel_id}/note?path={}", markdown::encode(&path));
            match api::put::<NoteContent>(&url, &form).await {
                Ok(note) => {
                    store.open_path.set(Some(note.path));
                    load_tree(store, channel_id);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let new_folder = move || {
        let Some(channel_id) = current.get() else { return };
        let Some(name) = prompt(tr("Name of the new folder"), "") else { return };
        let path = joined(&target_folder(), &name);
        spawn_local(async move {
            match api::post::<()>(&format!("/api/channels/{channel_id}/folders"), &NewFolder { path: path.clone() }).await {
                Ok(()) => {
                    // The new folder shows: the folders holding it open.
                    if opened.is_alive() {
                        open_folders_of(opened, &path);
                    }
                    load_tree(store, channel_id);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // Files put into a folder ("" for the top), each its own upload; the tree says how many are on their way.
    let upload_files = move |files: web_sys::FileList, folder: String| {
        let Some(channel_id) = current.get_untracked() else { return };
        for index in 0..files.length() {
            let Some(file) = files.get(index) else { continue };
            let path = joined(&folder, &file.name());
            open_folders_of(opened, &path);
            uploading.update(|n| *n += 1);
            spawn_local(async move {
                let done = api::upload_to_folder(channel_id, &path, &file).await;
                if uploading.is_alive() {
                    uploading.update(|n| *n = n.saturating_sub(1));
                }
                match done {
                    Ok(()) => load_tree(store, channel_id),
                    Err(e) => store.fail(e),
                }
            });
        }
    };
    let on_upload = move |e: web_sys::Event| {
        let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        let Some(files) = input.files() else { return };
        upload_files(files, target_folder());
        input.set_value("");
    };

    // The note open, or the folder holding it, is not moved or deleted while it has changes on their way.
    let busy_with = move |path: &str| {
        store.note_dirty.get_untracked()
            && store.open_path.with_untracked(|open| open.as_deref().is_some_and(|open| within(open, path)))
    };
    // Moves (or renames) an entry, among the notes before the one named `before` beside it there (or last); the note
    // open and the folders opened follow it.
    let move_entry = move |path: String, to: String, before: Option<String>| {
        let Some(channel_id) = current.get_untracked() else { return };
        if busy_with(&path) {
            store.notice.set(Some(tr("The note open is still saving. Try again in a moment.").into()));
            return;
        }
        spawn_local(async move {
            let form = MoveEntry { from: path.clone(), to: to.clone(), before };
            match api::post::<()>(&format!("/api/channels/{channel_id}/move"), &form).await {
                Ok(()) => {
                    // The note open follows its own move, or its folder's.
                    let open = store.open_path.get_clone_untracked();
                    if let Some(open) = open.and_then(|open| moved(&open, &path, &to)) {
                        store.open_path.set(Some(open));
                    }
                    // So do the folders opened in it, and what moved shows where it went.
                    if opened.is_alive() {
                        opened.update(|o| *o = o.drain().map(|p| moved(&p, &path, &to).unwrap_or(p)).collect());
                        open_folders_of(opened, &to);
                    }
                    load_tree(store, channel_id);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let rename = move |path: String| {
        let Some(name) = prompt(tr("New name"), name_of(&path)) else { return };
        let to = joined(parent_of(&path), &name);
        if to != path {
            move_entry(path, to, None);
        }
    };
    // Into a folder ("" for the top): never into itself or what it holds, and not where it already is.
    let move_into = move |path: String, folder: String| {
        if can_move_into(&path, &folder) {
            move_entry(path.clone(), joined(&folder, name_of(&path)), None);
        }
    };
    // Beside a row of the notes (before or after it), in its folder: its place there changes, and its folder if
    // another.
    let move_beside = move |path: String, row: String, side: Side| {
        let folder = parent_of(&row).to_owned();
        if path == row || !(parent_of(&path) == folder || can_move_into(&path, &folder)) {
            return;
        }
        let before = match side {
            Side::Before => Some(name_of(&row).to_owned()),
            _ => store.tree.with_untracked(|entries| next_beside(entries, &row, &path).map(str::to_owned)),
        };
        let to = joined(&folder, name_of(&path));
        move_entry(path, to, before);
    };
    let delete = move |path: String| {
        let Some(channel_id) = current.get() else { return };
        if busy_with(&path) {
            store.notice.set(Some(tr("The note open is still saving. Try again in a moment.").into()));
            return;
        }
        if !crate::ui::confirm(&trf("Delete {path}? This cannot be undone.", &[("path", &path)])) {
            return;
        }
        spawn_local(async move {
            let url = format!("/api/channels/{channel_id}/entry?path={}", markdown::encode(&path));
            match api::delete::<()>(&url).await {
                Ok(()) => {
                    if store.open_path.get_clone().as_deref() == Some(path.as_str()) {
                        store.open_path.set(None);
                    }
                    if opened.is_alive() {
                        opened.update(|o| o.retain(|p| !within(p, &path)));
                    }
                    load_tree(store, channel_id);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // Archived: copied into the server's archive, then taken out of the repository (its history keeps it too).
    let archive = move |path: String| {
        let Some(channel_id) = current.get() else { return };
        if busy_with(&path) {
            store.notice.set(Some(tr("The note open is still saving. Try again in a moment.").into()));
            return;
        }
        if !crate::ui::confirm(&trf("Archive {path}? It leaves the repository and is kept in the server's archive.", &[("path", &path)])) {
            return;
        }
        spawn_local(async move {
            let url = format!("/api/channels/{channel_id}/entry/archive?path={}", markdown::encode(&path));
            match api::post::<polybius_protocol::Archived>(&url, &()).await {
                Ok(_) => {
                    if store.open_path.get_clone().as_deref().is_some_and(|open| within(open, &path)) {
                        store.open_path.set(None);
                    }
                    if opened.is_alive() {
                        opened.update(|o| o.retain(|p| !within(p, &path)));
                    }
                    store.notice.set(Some(trf("{path} is archived.", &[("path", &path)])));
                    load_tree(store, channel_id);
                }
                Err(e) => store.fail(e),
            }
        });
    };

    let visible = move || {
        let open = opened.get_clone();
        let everything = show_all.get();
        store.tree.with(|entries| {
            let shown = shown_entries(entries, everything);
            entries
                .iter()
                .filter(|e| shown.contains(e.path.as_str()))
                // (Among the notes alone, their folder is the top, open whether or not it was opened in the whole
                // repository's view.)
                .filter(|e| in_open_folders(&e.path, &open) || (!everything && in_open_folders_below_notes(&e.path, &open)))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let choose_icon = move |path: String| {
        let Some(channel_id) = current.get_untracked() else { return };
        store.icon_target.set(Some(path));
        store.dialog.set(Some(crate::store::Dialog::EntryIcon(channel_id)));
    };
    let row = move |entry: Entry| {
        let path = entry.path.clone();
        let name = name_of(&entry.path).to_owned();
        // (Among the notes alone, their folder is the top.)
        let indent = {
            let at = depth(&entry.path);
            move || {
                let shown_depth = if show_all.get() { at } else { at.saturating_sub(1) };
                format!("padding-left: {}rem", 0.75 + shown_depth as f64 * 0.9)
            }
        };
        let kind = entry.kind;
        let is_open = {
            let path = path.clone();
            move || store.open_path.with(|p| p.as_deref() == Some(path.as_str()))
        };
        let click = {
            let path = path.clone();
            move |_| match kind {
                EntryKind::Folder => opened.update(|o| {
                    if !o.remove(&path) {
                        o.insert(path.clone());
                    }
                }),
                // A code file (any file Polybius does not open itself) shows in the repository's view, on the main branch.
                EntryKind::File if !is_image(&path) => {
                    store.code_rev.set(None);
                    store.code.set(CodeView::File { path: path.clone() });
                    crate::code::show_in_files(store);
                }
                _ => {
                    store.files_repo.set(false);
                    store.open_path.set(Some(path.clone()));
                }
            }
        };
        let glyph = {
            let (path, chosen) = (path.clone(), entry.icon.clone());
            move || {
                let name = match (&chosen, kind) {
                    (Some(chosen), _) => chosen.clone(),
                    (None, EntryKind::Folder) if opened.with(|o| o.contains(&path)) => "folder-open".into(),
                    (None, EntryKind::Folder) => "folder".into(),
                    (None, kind) => default_icon(kind).into(),
                };
                crate::ui::icon(name, "h-4 w-4 shrink-0 opacity-80")
            }
        };
        let label = match kind {
            EntryKind::Note | EntryKind::Drawing | EntryKind::Page => shown_name(&name).to_owned(),
            _ => name.clone(),
        };
        let label_class = if kind == EntryKind::File { "min-w-0 truncate text-muted" } else { "min-w-0 truncate" };
        let expanded = {
            let path = path.clone();
            move || (kind == EntryKind::Folder).then(|| opened.with(|o| o.contains(&path)).to_string())
        };
        let chevron = {
            let path = path.clone();
            move || {
                if kind != EntryKind::Folder {
                    return view! { span(class="w-3 shrink-0") };
                }
                let class = if opened.with(|o| o.contains(&path)) { "folder-chevron open" } else { "folder-chevron" };
                view! { span(class=class, aria-hidden="true") { (crate::ui::icon("alt-arrow-right", "h-3 w-3")) } }
            }
        };
        let named = trf("Actions on {name}", &[("name", &name)]);
        let titled = named.clone();
        // One ⋯ button opens the row's actions: shown on hover with a mouse, always on a touch screen.
        let menu_open = {
            let path = path.clone();
            create_selector(move || menu_for.with(|m| m.as_ref().is_some_and(|(p, _)| *p == path)))
        };
        let open_menu = {
            let path = path.clone();
            move |e: web_sys::MouseEvent| {
                let Some(button) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
                menu_for.set(if menu_open.get_untracked() { None } else { Some((path.clone(), button)) });
            }
        };
        // Dragged onto another folder (or onto a file, into its folder), it moves there; files from the computer
        // dropped on it are uploaded there.
        let into = if kind == EntryKind::Folder { path.clone() } else { parent_of(&path).to_owned() };
        let drag_start = {
            let path = path.clone();
            move |e: web_sys::DragEvent| {
                if let Some(data) = e.data_transfer() {
                    let _ = data.set_data("text/plain", &path);
                    data.set_effect_allowed("move");
                }
                menu_for.set(None);
                dragged.set(Some(path.clone()));
            }
        };
        let drag_over = {
            let (into, path) = (into.clone(), path.clone());
            move |e: web_sys::DragEvent| {
                // Among the notes, an entry dragged goes where it is dropped: before or after a row (into a folder's
                // middle).
                if let Some(from) = dragged.get_clone_untracked()
                    && in_notes(&path)
                    && from != path
                    && in_notes(&from)
                {
                    let row = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
                    let Some(row) = row else { return };
                    let rect = row.get_bounding_client_rect();
                    let at = (f64::from(e.client_y()) - rect.top()) / rect.height().max(1.0);
                    let side = match kind {
                        EntryKind::Folder if (0.25..0.75).contains(&at) => Side::Into,
                        _ if at < 0.5 => Side::Before,
                        _ => Side::After,
                    };
                    let folder = if side == Side::Into { path.clone() } else { parent_of(&path).to_owned() };
                    e.stop_propagation();
                    if within(&folder, &from) {
                        drop_at.set(None);
                        return;
                    }
                    e.prevent_default();
                    if drop_into.with_untracked(Option::is_some) {
                        drop_into.set(None);
                    }
                    if drop_at.with_untracked(|d| d.as_ref() != Some(&(path.clone(), side))) {
                        drop_at.set(Some((path.clone(), side)));
                    }
                    return;
                }
                let welcome = match dragged.get_clone_untracked() {
                    Some(from) => can_move_into(&from, &into),
                    None => carries_files(&e),
                };
                e.stop_propagation();
                if !welcome {
                    if drop_into.with_untracked(Option::is_some) {
                        drop_into.set(None);
                    }
                    return;
                }
                e.prevent_default();
                if drop_into.with_untracked(|d| d.as_deref() != Some(into.as_str())) {
                    drop_into.set(Some(into.clone()));
                }
            }
        };
        let dropped = {
            let into = into.clone();
            move |e: web_sys::DragEvent| {
                e.prevent_default();
                e.stop_propagation();
                drop_into.set(None);
                if let Some((row, side)) = drop_at.get_clone_untracked()
                    && let Some(from) = dragged.get_clone_untracked()
                {
                    drop_at.set(None);
                    dragged.set(None);
                    match side {
                        Side::Into => move_into(from, row),
                        side => move_beside(from, row, side),
                    }
                    return;
                }
                match dragged.get_clone_untracked() {
                    Some(from) => {
                        dragged.set(None);
                        move_into(from, into.clone());
                    }
                    None => {
                        if let Some(files) = e.data_transfer().and_then(|d| d.files()) {
                            upload_files(files, into.clone());
                        }
                    }
                }
            }
        };
        let row_class = {
            let path = path.clone();
            move || {
                let side = drop_at.with(|d| d.as_ref().filter(|(p, _)| *p == path).map(|(_, side)| *side));
                let lit = side == Some(Side::Into)
                    || kind == EntryKind::Folder && drop_into.with(|d| d.as_deref() == Some(path.as_str()));
                match (is_open(), lit, side) {
                    (_, true, _) => "row-pill drop-target group h-8 gap-0 p-0 pr-1/3",
                    (_, _, Some(Side::Before)) => "row-pill drop-before group h-8 gap-0 p-0 pr-1/3",
                    (_, _, Some(Side::After)) => "row-pill drop-after group h-8 gap-0 p-0 pr-1/3",
                    (true, _, _) => "row-pill active group h-8 gap-0 p-0 pr-1/3",
                    (false, _, _) => "row-pill group h-8 gap-0 p-0 pr-1/3",
                }
            }
        };
        view! {
            div(
                class=row_class,
                draggable="true",
                on:dragstart=drag_start,
                on:dragend=move |_| { dragged.set(None); drop_into.set(None); drop_at.set(None); },
                on:dragover=drag_over,
                on:drop=dropped,
            ) {
                button(r#type="button", class="flex min-w-0 flex-1 items-center gap-1/2 py-1/3 text-left text-sm", style=indent, aria-expanded=expanded, on:click=click) {
                    (chevron) (glyph) span(class=label_class) { (label) }
                }
                button(
                    r#type="button",
                    class="btn btn-icon btn-small row-menu h-7 w-7",
                    aria-label=named,
                    title=titled,
                    aria-haspopup="menu",
                    aria-expanded=move || menu_open.get().to_string(),
                    on:click=open_menu,
                ) { (crate::ui::icon("menu-dots", "h-4 w-4")) }
            }
        }
    };
    // The ⋯ menu of the row it was opened from: download, rename, change the icon, archive, delete, or move into another
    // folder.
    let row_menu = move || {
        let Some((path, anchor)) = menu_for.get_clone() else { return view! {} };
        let everything = show_all.get_untracked();
        let folders: Vec<String> = store.tree.with_untracked(|entries| {
            entries
                .iter()
                .filter(|e| e.kind == EntryKind::Folder && (everything || in_notes(&e.path)))
                .map(|e| e.path.clone())
                .collect()
        });
        let is_folder =
            store.tree.with_untracked(|entries| entries.iter().any(|e| e.path == path && e.kind == EntryKind::Folder));
        let mut choices = vec![
            Choice::new(RowAction::Download, tr("Download")).with_icon("download-minimalistic"),
            Choice::new(RowAction::Rename, tr("Rename")).with_icon("pen"),
            Choice::new(RowAction::Icon, tr("Change the icon")).with_icon("palette"),
            Choice::new(RowAction::Delete, tr("Delete")).with_icon("trash-bin-minimalistic"),
        ];
        if !is_folder
            && let Some(channel_id) = current.get_untracked()
        {
            let pinned = crate::pinned_files::is_pinned(store, channel_id, &path);
            let (label, glyph) = if pinned { (tr("Unpin file"), "bold/pin") } else { (tr("Pin file"), "pin") };
            choices.insert(0, Choice::new(RowAction::TogglePin, label).with_icon(glyph));
        }
        // (Only once the server has an archive.)
        if store.space.with_untracked(|space| space.archive) {
            let at = if choices.len() > 4 { 4 } else { 3 };
            choices.insert(at, Choice::new(RowAction::Archive, tr("Archive")).with_icon("archive"));
        }
        let top = base();
        let places = std::iter::once(top.clone()).chain(folders).filter(|folder| can_move_into(&path, folder));
        // (The top is no folder: said as a place, with an icon no folder has, so no folder's name can pass for it.)
        let top_label = if everything { tr("To the top of the repository") } else { tr("To the top of the notes") };
        choices.extend(places.map(|folder| {
            if folder == top {
                Choice::new(RowAction::MoveInto(folder), top_label)
                    .with_icon("arrow-up-to-line")
                    .with_detail(tr("Out of every folder"))
                    .under(tr("Move to…"))
            } else {
                let label = folder.strip_prefix(&format!("{top}/")).unwrap_or(&folder).to_owned();
                Choice::new(RowAction::MoveInto(folder), label).with_icon("folder").under(tr("Move to…"))
            }
        }));
        let pick = move |action: RowAction| match action {
            RowAction::TogglePin => {
                if let Some(channel_id) = current.get_untracked() {
                    if crate::pinned_files::is_pinned(store, channel_id, &path) {
                        crate::pinned_files::unpin(store, channel_id, path.clone());
                    } else {
                        crate::pinned_files::pin(store, channel_id, path.clone());
                    }
                }
            }
            RowAction::Download => download(current.get_untracked(), &path, is_folder),
            RowAction::Rename => rename(path.clone()),
            RowAction::Icon => choose_icon(path.clone()),
            RowAction::Delete => delete(path.clone()),
            RowAction::Archive => archive(path.clone()),
            RowAction::MoveInto(folder) => move_into(path.clone(), folder),
        };
        crate::menu::anchored(anchor, tr("Actions on the file"), choices, 0, pick, move || menu_for.set(None))
    };
    // Dropped on the tree but on no row: to the top of what shows (the notes' folder, or the repository's), last there.
    let list_drag_over = move |e: web_sys::DragEvent| {
        if drop_at.with_untracked(Option::is_some) {
            drop_at.set(None);
        }
        let welcome = match dragged.get_clone_untracked() {
            Some(from) => can_move_into(&from, &base()) || (!show_all.get_untracked() && parent_of(&from) == NOTES),
            None => carries_files(&e),
        };
        if welcome {
            e.prevent_default();
            if drop_into.with_untracked(|d| d.as_deref() != Some("")) {
                drop_into.set(Some(String::new()));
            }
        } else if drop_into.with_untracked(Option::is_some) {
            drop_into.set(None);
        }
    };
    let list_drop = move |e: web_sys::DragEvent| {
        e.prevent_default();
        drop_into.set(None);
        match dragged.get_clone_untracked() {
            // (Among the notes, one already at the top goes last there.)
            Some(from) if !show_all.get_untracked() && parent_of(&from) == NOTES => {
                dragged.set(None);
                move_entry(from.clone(), from, None);
            }
            Some(from) => {
                dragged.set(None);
                move_into(from, base());
            }
            None => {
                if let Some(files) = e.data_transfer().and_then(|d| d.files()) {
                    upload_files(files, base());
                }
            }
        }
    };
    let list_drag_leave = move |e: web_sys::DragEvent| {
        // Only out of the list itself, not from one row onto another.
        let list = e.current_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
        let to = e.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
        if list.is_some_and(|list| !list.contains(to.as_ref())) {
            drop_into.set(None);
            drop_at.set(None);
        }
    };
    let on_way = move || match uploading.get() {
        0 => view! {},
        n => view! { p(class="px-1 py-1/3 text-sm text-muted", aria-live="polite") { (plural(n, "Uploading {n} file…", "Uploading {n} files…")) } },
    };
    // The pane's tools, one line of icons named by their tooltips: what makes a file or a folder, then (at the end) how
    // the files show: the other files beside the documents, and the repository's history and branches.
    let tool = |name: &'static str, glyph: &'static str, act: Box<dyn Fn()>| {
        view! {
            button(r#type="button", class="btn btn-icon btn-small", title=name, aria-label=name, on:click=move |_| act()) {
                (crate::ui::icon(glyph, "h-[18px] w-[18px]"))
            }
        }
    };
    let pressed = |on: bool| if on { "btn btn-icon btn-small bg-[var(--hover)] text-text" } else { "btn btn-icon btn-small" };
    let others_name = move || if show_all.get() { tr("Show only the notes") } else { tr("Show the whole repository") };
    let upload = move || {
        if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            input.click();
        }
    };

    let widened = create_selector(move || {
        store.repo_widened.get() && (store.open_path.with(Option::is_some) || store.files_repo.get())
    });

    view! {
        div(class="panes-row absolute inset-0 flex min-h-0 min-w-0 gap-[var(--space)] pt-[calc(var(--header-height,64px)+var(--space-1-3))] pb-[calc(var(--space)+var(--safe-bottom))]") {
            aside(class=move || if widened.get() {
                "hidden"
            } else if store.open_path.with(Option::is_some) || store.files_repo.get() {
                "glass pane layered relative hidden w-64 shrink-0 flex-col overflow-hidden md:flex"
            } else {
                "glass pane layered relative flex w-full shrink-0 flex-col overflow-hidden md:w-64"
            }) {
                // The files scroll under the tools, at the pane's foot, through their blur.
                div(
                    class=move || if drop_into.with(|d| d.as_deref() == Some("")) {
                        "under-bars to-bottom drop-top absolute inset-0 space-y-1/5 overflow-y-auto overflow-x-hidden overscroll-contain px-1 pt-1"
                    } else {
                        "under-bars to-bottom absolute inset-0 space-y-1/5 overflow-y-auto overflow-x-hidden overscroll-contain px-1 pt-1"
                    },
                    data-scroll-edges="fade",
                    on:dragover=list_drag_over,
                    on:drop=list_drop,
                    on:dragleave=list_drag_leave,
                ) {
                    (on_way)
                    (move || (!show_all.get() && store.tree.with(|entries| !entries.iter().any(|e| in_notes(&e.path)))).then(|| view! {
                        p(class="px-1 py-1/3 text-sm text-muted") { (tr("No notes yet: make one with the tools below, or see the whole repository with the eye.")) }
                    }))
                    Keyed(list=visible, view=row, key=|e| (e.path.clone(), e.kind, e.icon.clone()))
                    // The channel's data folder, read only, under the whole repository (not among the notes alone). (Made
                    // again only for another conversation or view, never when the list of channels changes, so it stays
                    // as it was left.)
                    (move || if show_all.get() { current.get().map(|id| untrack(|| crate::data_folder::section(store, id))) } else { None })
                }
                div(class="pane-bar bottom flex items-center gap-1/5 px-1 pt-1/3 pb-1", data-size-var="--bar-bottom") {
                    (tool(tr("New note"), "document-add", Box::new(move || new_file(EntryKind::Note))))
                    (tool(tr("New canvas"), "palette-2", Box::new(move || new_file(EntryKind::Drawing))))
                    (tool(tr("New page"), "window-frame", Box::new(move || new_file(EntryKind::Page))))
                    (tool(tr("Upload files"), "upload-minimalistic", Box::new(upload)))
                    (tool(tr("New folder"), "add-folder", Box::new(new_folder)))
                    input(r#ref=picker, r#type="file", multiple=true, class="hidden", on:change=on_upload)
                    span(class="flex-1")
                    button(
                        r#type="button",
                        class=move || pressed(show_all.get()),
                        title=others_name,
                        aria-label=others_name,
                        aria-pressed=move || show_all.get().to_string(),
                        on:click=move |_| show_all.set(!show_all.get_untracked()),
                    ) {
                        (move || crate::ui::icon(if show_all.get() { "eye-closed" } else { "eye" }, "h-[18px] w-[18px]"))
                    }
                    button(
                        r#type="button",
                        class=move || pressed(store.files_repo.get()),
                        title=tr("History and branches"),
                        aria-label=tr("History and branches"),
                        aria-pressed=move || store.files_repo.get().to_string(),
                        on:click=move |_| {
                            store.code.set(CodeView::History);
                            crate::code::show_in_files(store);
                        },
                    ) {
                        (crate::ui::icon("history", "h-[18px] w-[18px]"))
                    }
                }
                div(class="pane-blur lower", data-blur="to bottom", aria-hidden="true")
                (row_menu)
            }
            (viewer(store))
        }
    }
}

/// The icon of a file or a folder (`store.icon_target`), chosen by describing it.
pub fn entry_icon(store: Store, channel_id: Id) -> View {
    let Some(path) = store.icon_target.get_clone_untracked() else { return view! {} };
    let current = store.tree.with_untracked(|t| t.iter().find(|e| e.path == path).and_then(|e| e.icon.clone()));
    let had = current.is_some();
    let chosen = create_signal(current);
    let busy = create_signal(false);
    let send = {
        let path = path.clone();
        move |icon: Option<String>| {
            busy.set(true);
            let form = SetIcon { path: path.clone(), icon };
            spawn_local(async move {
                let done = api::put::<()>(&format!("/api/channels/{channel_id}/icon"), &form).await;
                if busy.is_alive() {
                    busy.set(false);
                }
                match done {
                    Ok(()) => {
                        load_tree(store, channel_id);
                        store.dialog.set(None);
                    }
                    Err(e) => store.fail(e),
                }
            });
        }
    };
    // Suggested from its name, as people write it ("Roadmap.md" suggests maps).
    let hint = crate::icons::name_hint(name_of(&path));
    let picker = crate::icons::icon_picker(chosen, false, hint);
    let shown_path = path.clone();
    let use_it = send.clone();
    let remove = if had {
        view! { button(r#type="button", class="btn btn-small", disabled=move || busy.get(), on:click=move |_| send(None)) { (tr("No icon")) } }
    } else {
        view! {}
    };
    view! {
        div(class="space-y-2") {
            p(class="break-all font-mono text-xs text-muted") { (shown_path) }
            (picker)
            div(class="flex justify-end gap-1") {
                (remove)
                button(r#type="button", class="btn btn-small btn-primary", disabled=move || busy.get() || chosen.with(Option::is_none), on:click=move |_| use_it(chosen.get_clone())) {
                    (tr("Use this icon"))
                }
            }
        }
    }
}

/// Widen/Shrink toggle button for the Repo file viewer: hides the files/folders tree pane and makes the viewer the
/// shared full-stage window beneath the header (`ui::stage_window_class`).
pub(crate) fn widen_button(store: Store) -> View {
    let widened = create_selector(move || store.repo_widened.get());
    let label = move || if widened.get() { tr("Shrink") } else { tr("Widen") };
    view! {
        button(
            r#type="button",
            class=move || if widened.get() {
                "btn btn-small btn-icon btn-primary hidden md:inline-flex"
            } else {
                "btn btn-small btn-icon btn-glass hidden md:inline-flex"
            },
            aria-label=label,
            title=label,
            aria-pressed=move || widened.get().to_string(),
            on:click=move |_| store.repo_widened.set(!widened.get_untracked()),
        ) {
            (move || crate::ui::icon(if widened.get() { "minimize" } else { "maximize" }, "h-4 w-4"))
        }
    }
}

/// Renders any repository file standalone (used by the sidebar Files pill's full-stage viewer overlay).
pub(crate) fn render_standalone_file(store: Store, channel_id: Id, path: String) -> View {
    let lower = path.to_lowercase();
    if lower.ends_with(".md") {
        note_view(store, channel_id, path, false)
    } else if is_page(&path) {
        page_view(store, channel_id, path, false)
    } else if lower.ends_with(".excalidraw") {
        whiteboard(store, channel_id, path, false)
    } else if is_image(&path) || lower.ends_with(".pdf") {
        file_view(store, channel_id, path, false)
    } else {
        crate::code::standalone_file(store, channel_id, path)
    }
}

/// The note, whiteboard or file open, or the repository; rebuilt only when another one opens.
fn viewer(store: Store) -> View {
    let open = create_selector(move || (store.current.get(), store.open_path.get_clone()));
    let showing_repo = create_selector(move || store.files_repo.get());
    let widened = create_selector(move || {
        store.repo_widened.get() && (store.open_path.with(Option::is_some) || store.files_repo.get())
    });
    let pane = move || {
        if showing_repo.get() {
            return untrack(|| crate::code::repository(store));
        }
        let (Some(channel_id), Some(path)) = open.get_clone() else {
            return view! { div(class="m-auto p-3 text-center text-sm text-muted") { (tr("Pick a note, a canvas or a page, or make one.")) } };
        };
        untrack(move || {
            if path.to_lowercase().ends_with(".md") {
                note_view(store, channel_id, path, true)
            } else if is_page(&path) {
                page_view(store, channel_id, path, true)
            } else if path.to_lowercase().ends_with(".excalidraw") {
                whiteboard(store, channel_id, path, true)
            } else {
                file_view(store, channel_id, path, true)
            }
        })
    };
    // On a phone, the file shows only once one is open (the tree takes the whole width until then). When widened on
    // desktop, it becomes the shared full-stage window beneath the header (`ui::stage_window`), as the same element.
    let class = move || {
        if widened.get() {
            crate::ui::stage_window_class("repo-window")
        } else if store.open_path.with(Option::is_some) || store.files_repo.get() {
            "glass pane layered relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden".to_owned()
        } else {
            "glass pane layered relative hidden min-h-0 min-w-0 flex-1 flex-col overflow-hidden md:flex".to_owned()
        }
    };
    view! { section(class=class) { (pane()) } }
}

fn file_view(store: Store, channel_id: Id, path: String, in_repo: bool) -> View {
    crate::pinned_files::record_recent(store, channel_id, path.clone());
    let url = format!("/api/channels/{channel_id}/raw?path={}", markdown::encode(&path));
    let download = format!("{url}&download=true");
    let name = name_of(&path).to_owned();
    let alt = name.clone();
    let pin_btn = if in_repo { crate::pinned_files::pin_button(store, channel_id, path.clone()) } else { view! {} };
    let widen_btn = if in_repo { widen_button(store) } else { view! {} };
    let save = view! { a(href=download, download="", class="btn btn-glass w-fit") { (crate::ui::icon("download-minimalistic", "h-[18px] w-[18px]")) (tr("Download")) } };
    let body = if is_image(&path) {
        view! {
            img(src=url, alt=alt, class="max-w-full rounded shadow-[var(--glass-lift)]")
            div(class="flex flex-wrap gap-1") { (save) }
        }
    } else if path.to_lowercase().ends_with(".pdf") {
        // Shown by the browser's own viewer, in a tab of its own.
        view! {
            div(class="flex flex-wrap gap-1") {
                a(href=url, target="_blank", rel="noopener", class="btn btn-primary w-fit") { (crate::ui::icon("eye", "h-[18px] w-[18px]")) (tr("Open")) }
                (save)
            }
        }
    } else {
        view! {
            p(class="text-sm text-muted") { (tr("Polybius does not show this kind of file.")) }
            div(class="flex flex-wrap gap-1") { (save) }
        }
    };
    view! {
        div(class="space-y-2 overflow-y-auto p-2") {
            div(class="flex items-center gap-1") {
                (if in_repo {
                    view! { button(r#type="button", class="btn btn-small md:hidden", on:click=move |_| store.open_path.set(None)) { (crate::ui::icon("alt-arrow-left", "h-4 w-4")) (tr("Files")) } }
                } else {
                    view! {}
                })
                h2(class="min-w-0 flex-1 truncate text-lg font-semibold tracking-tight") { (name) }
                (pin_btn)
                (widen_btn)
            }
            (body)
        }
    }
}

/// What a note's or a board's saves share. It lives outside signals, so that a save finishing after the view is closed
/// (or the last one, sent as it closes) can still use it.
#[derive(Default)]
struct Saving {
    /// The file's version (git's id of its content) after our last load or save: the base of the next save.
    version: RefCell<Option<String>>,
    /// Whether a save is on its way.
    in_flight: Cell<bool>,
    /// How many saves were started: a reading begun before one is older than it.
    started: Cell<u32>,
    /// The latest content not saved yet.
    unsaved: RefCell<Option<String>>,
    /// Set when someone else changed the file: saving stops rather than write over their version.
    blocked: Cell<bool>,
    /// The text as last loaded or typed, and whether it was typed since its title was last followed (a note takes its
    /// title as its name once one is done editing it: `follow_title`).
    text: RefCell<String>,
    edited: Cell<bool>,
    /// Whether what is not saved yet is kept on this device until a save takes it (`keep::keep_note`): for a note or
    /// a page, so that what a session ending or a reload cut off comes back when it opens again.
    keep: bool,
    /// Set once its view is gone (closed, or the workspace's screen left as the session ended): the text kept on this
    /// device is then the note's next view's to save, not this one's.
    closed: Cell<bool>,
}

impl Saving {
    fn version(&self) -> Option<String> {
        self.version.borrow().clone()
    }

    fn set_version(&self, version: String) {
        *self.version.borrow_mut() = Some(version);
    }
}

/// A note's title is its name (`polybius_protocol::titles`): once one is done editing a note whose `#` title no longer
/// says its name, the note is renamed to it (the server keeps the title as it moves it), and follows if it is still
/// open. Nothing when the save was refused, or the title cannot name a file (a `/` in it, say).
fn follow_title(store: Store, channel_id: Id, path: &str, saving: &Saving) {
    use polybius_protocol::titles;
    saving.edited.set(false);
    if saving.blocked.get() || !in_notes(path) {
        return;
    }
    let Some(name) = name_of(path).strip_suffix(".md") else { return };
    let text = saving.text.borrow().clone();
    let Some(title) = titles::title(&text).filter(|t| *t != name && titles::names_a_file(t)) else { return };
    let parent = parent_of(path);
    let to = if parent.is_empty() { format!("{title}.md") } else { format!("{parent}/{title}.md") };
    let from = path.to_owned();
    spawn_local(async move {
        let form = MoveEntry { from: from.clone(), to: to.clone(), before: None };
        match api::post::<()>(&format!("/api/channels/{channel_id}/move"), &form).await {
            Ok(()) => {
                if store.open_path.with_untracked(|open| open.as_deref() == Some(from.as_str())) {
                    store.open_path.set(Some(to));
                }
                load_tree(store, channel_id);
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Saves the latest unsaved content, one save at a time: while one is on its way, the content typed meanwhile waits
/// and goes next, on the new base, so our own saves never conflict with each other. `after` runs after each save.
fn save_soon(store: Store, url: String, saving: Rc<Saving>, after: Rc<dyn Fn()>) {
    if saving.in_flight.get() || saving.blocked.get() {
        return;
    }
    saving.in_flight.set(true);
    spawn_local(async move {
        loop {
            let Some(content) = saving.unsaved.borrow().clone() else { break };
            saving.started.set(saving.started.get().wrapping_add(1));
            let form = SaveNote { content: content.clone(), base_version: saving.version(), create: false };
            // (Whose save it is: the person, in the workspace, signed in as it goes.)
            let owner = keep::owner();
            match api::put::<NoteContent>(&url, &form).await {
                Ok(note) => {
                    saving.set_version(note.version.clone());
                    let mut unsaved = saving.unsaved.borrow_mut();
                    if unsaved.as_deref() == Some(content.as_str()) {
                        *unsaved = None;
                    }
                    if saving.keep {
                        match unsaved.as_deref() {
                            Some(more) => keep::keep_note(&url, Some(note.version), more),
                            None => keep::forget_note(&url),
                        }
                    }
                }
                // Refused for a session that has ended since, and was signed into again: it goes again, if the same person
                // is signed in, in the same workspace, and its view still shows. Otherwise it stops there, quietly: what
                // was typed stays kept on this device for its owner, and the note's next view saves it (two saving it
                // at once would take each other's save for someone else's change).
                Err(e) if e.status == 401 && !e.ends_session() => {
                    if owner.is_none() || owner != keep::owner() || (saving.keep && saving.closed.get()) {
                        break;
                    }
                }
                Err(e) => {
                    if e.status == 409 {
                        saving.blocked.set(true);
                    }
                    // The note is gone, or no longer the person's to change: what was kept of it is forgotten, so that
                    // it does not come back, and fail again, each time it opens (it stays shown while its view does).
                    if saving.keep && matches!(e.status, 403 | 404) {
                        keep::forget_note(&url);
                    }
                    store.fail(e);
                    break;
                }
            }
        }
        saving.in_flight.set(false);
        after();
    });
}

/// A note or a page open as text: loaded, read again when it changes elsewhere, and saved a second after the last
/// keystroke. Closing it (another file, the chat, another conversation) sends what is not saved yet.
#[derive(Clone)]
struct TextFile {
    content: Signal<String>,
    loaded: Signal<bool>,
    dirty: Signal<bool>,
    /// Someone else changed the file since it was loaded: our changes wait for the person's choice.
    conflict: Signal<bool>,
    url: String,
    saving: Rc<Saving>,
    timer: Rc<RefCell<Option<Timeout>>>,
    after: Rc<dyn Fn()>,
    load: Rc<dyn Fn()>,
    channel_id: Id,
    path: String,
}

impl TextFile {
    fn open(store: Store, channel_id: Id, path: &str) -> Self {
        let content = create_signal(String::new());
        let loaded = create_signal(false);
        let dirty = create_signal(false);
        let conflict = create_signal(false);
        let saving = Rc::new(Saving { keep: true, ..Saving::default() });
        let timer: Rc<RefCell<Option<Timeout>>> = Rc::default();
        let url = format!("/api/channels/{channel_id}/note?path={}", markdown::encode(path));

        // After a save: still dirty only if more was typed meanwhile, in conflict if it was refused (the view may be
        // gone).
        let after: Rc<dyn Fn()> = {
            let saving = Rc::clone(&saving);
            Rc::new(move || {
                if dirty.is_alive() {
                    let still = saving.unsaved.borrow().is_some();
                    dirty.set(still);
                    store.note_dirty.set(still);
                    conflict.set(saving.blocked.get());
                }
            })
        };
        let load: Rc<dyn Fn()> = {
            let (url, saving, after) = (url.clone(), Rc::clone(&saving), Rc::clone(&after));
            Rc::new(move || {
                let (url, saving, after) = (url.clone(), Rc::clone(&saving), Rc::clone(&after));
                let saves_before = saving.started.get();
                spawn_local(async move {
                    match api::get::<NoteContent>(&url).await {
                        Ok(note) => {
                            // Gone; or changes are on their way, or were sent while this was read; or this is our own
                            // save coming back: keep what is shown.
                            if !content.is_alive()
                                || saving.unsaved.borrow().is_some()
                                || saving.in_flight.get()
                                || saving.started.get() != saves_before
                                || (loaded.get_untracked() && saving.version().as_deref() == Some(note.version.as_str()))
                            {
                                return;
                            }
                            saving.set_version(note.version.clone());
                            saving.blocked.set(false);
                            if loaded.get_untracked() {
                                saving.text.replace(note.content.clone());
                                content.set(note.content);
                                return;
                            }
                            // Opened: what this device kept of it, not saved yet, comes back.
                            let kept = keep::unsaved_note(&url);
                            let (text, conflicted) = match keep::coming_back(kept, &note.version, &note.content) {
                                keep::NoteComesBack::Nothing => {
                                    keep::forget_note(&url);
                                    (note.content, None)
                                }
                                keep::NoteComesBack::Resume(text) => (text, Some(false)),
                                keep::NoteComesBack::Conflict(text) => (text, Some(true)),
                            };
                            saving.text.replace(text.clone());
                            content.set(text.clone());
                            loaded.set(true);
                            if let Some(conflicted) = conflicted {
                                *saving.unsaved.borrow_mut() = Some(text);
                                saving.blocked.set(conflicted);
                                dirty.set(true);
                                store.note_dirty.set(true);
                                conflict.set(conflicted);
                                save_soon(store, url, saving, after);
                            }
                        }
                        Err(e) => {
                            // The note is gone (or no longer the person's to read): what was kept of it goes too.
                            if matches!(e.status, 403 | 404) {
                                keep::forget_note(&url);
                            }
                            store.fail(e);
                        }
                    }
                });
            })
        };
        load();
        {
            let (path, load) = (path.to_owned(), Rc::clone(&load));
            let seen_version = Cell::new(store.code_version.get_untracked());
            create_effect(move || {
                // A commit from elsewhere (the Code pane, a merge, the agent) may have changed it too.
                let version = store.code_version.get();
                let committed = version != seen_version.replace(version);
                let here =
                    |c: &Option<(Id, String)>| c.as_ref().is_some_and(|(id, changed)| *id == channel_id && *changed == path);
                let saved_here = store.folder_changed.with(here) || store.note_saved.with(here);
                if committed || saved_here {
                    load();
                }
            });
        }
        register_open(OpenFile { url: url.clone(), saving: Rc::clone(&saving), after: Rc::clone(&after), board: None });
        {
            let (url, saving, timer, path) = (url.clone(), Rc::clone(&saving), Rc::clone(&timer), path.to_owned());
            on_cleanup(move || {
                // Closing within a second of the last keystroke: what was typed still goes, and a title changed then
                // renames the note.
                timer.borrow_mut().take();
                store.note_dirty.set(false);
                unregister_open(&saving);
                saving.closed.set(true);
                let renames = saving.edited.get();
                let followed = Rc::clone(&saving);
                let then: Rc<dyn Fn()> =
                    if renames { Rc::new(move || follow_title(store, channel_id, &path, &followed)) } else { Rc::new(|| {}) };
                save_soon(store, url, saving, then);
            });
        }
        Self { content, loaded, dirty, conflict, url, saving, timer, after, load, channel_id, path: path.to_owned() }
    }

    /// What was typed: saved a second after the last keystroke.
    fn typed(&self, store: Store, e: web_sys::Event) {
        let Some(area) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) else { return };
        let text = area.value();
        self.saving.text.replace(text.clone());
        self.saving.edited.set(true);
        keep::keep_note(&self.url, self.saving.version(), &text);
        *self.saving.unsaved.borrow_mut() = Some(text);
        self.dirty.set(true);
        store.note_dirty.set(true);
        let (url, saving, after) = (self.url.clone(), Rc::clone(&self.saving), Rc::clone(&self.after));
        *self.timer.borrow_mut() = Some(Timeout::new(1_000, move || save_soon(store, url, saving, after)));
    }

    /// Done editing: what is not saved yet is saved, then a note whose title changed takes it as its name
    /// (`follow_title`), after any save on its way.
    fn finish(&self, store: Store) {
        self.timer.borrow_mut().take();
        let (url, saving, after) = (self.url.clone(), Rc::clone(&self.saving), Rc::clone(&self.after));
        let (channel_id, path) = (self.channel_id, self.path.clone());
        spawn_local(async move {
            while saving.in_flight.get() {
                gloo_timers::future::TimeoutFuture::new(100).await;
            }
            let followed = Rc::clone(&saving);
            let then: Rc<dyn Fn()> = Rc::new(move || {
                after();
                follow_title(store, channel_id, &path, &followed);
            });
            save_soon(store, url, saving, then);
        });
    }

    /// "Keep mine": our text replaces theirs. It goes on top of the version there now (read first), so later saves are
    /// checked against it as usual.
    fn keep_mine(&self, store: Store) {
        let (url, saving, after, conflict) = (self.url.clone(), Rc::clone(&self.saving), Rc::clone(&self.after), self.conflict);
        spawn_local(async move {
            match api::get::<NoteContent>(&url).await {
                Ok(current) => {
                    saving.set_version(current.version.clone());
                    saving.blocked.set(false);
                    if conflict.is_alive() {
                        conflict.set(false);
                    }
                    save_soon(store, url, saving, after);
                }
                Err(e) => store.fail(e),
            }
        });
    }

    /// "Take theirs": our unsaved text is dropped and theirs loads.
    fn take_theirs(&self, store: Store) {
        *self.saving.unsaved.borrow_mut() = None;
        keep::forget_note(&self.url);
        self.saving.blocked.set(false);
        self.conflict.set(false);
        self.dirty.set(false);
        store.note_dirty.set(false);
        (self.load)();
    }

    /// How its saving goes, in a word.
    fn status(&self) -> View {
        let (conflict, dirty) = (self.conflict, self.dirty);
        view! {
            span(class="text-xs text-faint") { (if conflict.get() { tr("Not saved") } else if dirty.get() { tr("Saving…") } else { "" }) }
        }
    }

    /// The warning of a conflict (`warning`, which says what the file is), with the person's two choices.
    fn conflict_banner(&self, store: Store, warning: &'static str) -> View {
        let file = self.clone();
        let conflict = self.conflict;
        view! {
            (if conflict.get() {
                let (mine, theirs) = (file.clone(), file.clone());
                view! {
                    div(class="mx-1 mt-1 flex flex-wrap items-center gap-1 rounded bg-[var(--hover)] py-1 pr-1 pl-2 text-sm text-text") {
                        span(class="flex-1") { (warning) }
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| theirs.take_theirs(store)) { (tr("Take theirs")) }
                        button(r#type="button", class="btn btn-small btn-primary", on:click=move |_| mine.keep_mine(store)) { (tr("Keep mine")) }
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// A note: rendered, or edited in place and saved a second after the last keystroke.
fn note_view(store: Store, channel_id: Id, path: String, in_repo: bool) -> View {
    crate::pinned_files::record_recent(store, channel_id, path.clone());
    let file = TextFile::open(store, channel_id, &path);
    let (content, loaded) = (file.content, file.loaded);
    let editing = create_signal(false);
    let usernames: Vec<String> = store.users.with_untracked(|u| u.iter().map(|u| u.username.clone()).collect());
    let rendered = {
        let path = path.clone();
        move || {
            let context = NoteContext { channel_id, path: &path };
            content.with(|c| markdown::render(c, &usernames, Some(&context)))
        }
    };
    let (typing, done) = (file.clone(), file.clone());
    let (status, warning) = (
        file.status(),
        file.conflict_banner(store, tr("Someone else changed this note since you opened it. Your changes are not saved yet.")),
    );
    let pin_btn = if in_repo { crate::pinned_files::pin_button(store, channel_id, path.clone()) } else { view! {} };
    let widen_btn = if in_repo { widen_button(store) } else { view! {} };

    // As a page: no header over it, so no blur; only its status and its switch to editing float over its top corner
    // (with the warning of a conflict under them), and its title is its own (the `#` at its top, which is its name).
    // On a phone, it is put away by pulling it down from the pane's top (`pull_to_close`), as a page is.
    let (pulled, grabber) = pull_to_close(store, editing);
    view! {
        div(class="page-sheet absolute inset-0", style=move || pulled.get_clone()) {
            header(class="pane-bar top over-page pb-1", data-size-var="--bar-top") {
                div(class="flex items-center gap-1 px-2 pt-1") {
                    span(class="flex-1")
                    (status)
                    (pin_btn)
                    (widen_btn)
                    (if editing.get() {
                        let done = done.clone();
                        view! { button(r#type="button", class="btn btn-small btn-primary", on:click=move |_| { done.finish(store); editing.set(false); }) { (tr("Done")) } }
                    } else {
                        view! { button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| editing.set(true)) { (crate::ui::icon("pen", "h-4 w-4")) (tr("Edit")) } }
                    })
                }
                (warning)
            }
            (grabber)
            (if !loaded.get() {
                view! { p(class="px-2 pt-1 pb-2 text-sm text-faint") { (tr("Loading…")) } }
            } else if editing.get() {
                let typing = typing.clone();
                view! {
                    textarea(
                        class="absolute inset-0 resize-none bg-transparent px-2 pt-12 pb-2 font-mono text-sm leading-relaxed text-[var(--prompt-text)] focus:outline-none",
                        bind:value=content,
                        on:input=move |e| typing.typed(store, e),
                    )
                }
            } else {
                let html = rendered();
                view! {
                    div(class="absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain") {
                        div(class="note-body mx-auto max-w-3xl px-2 pt-12 pb-2 text-[15px] leading-relaxed text-text", dangerously_set_inner_html=html, on:click=follow_link)
                    }
                }
            })
        }
    }
}

/// A page (an HTML file): shown in a frame of its own (`page.rs`: sandboxed, following the theme, reading its channel's
/// data folder through this page), filling the whole pane. Its code is never shown: agents make and change pages, and
/// people use them (or download them, from the tree's menu). A change made elsewhere shows at once.
fn page_view(store: Store, channel_id: Id, path: String, in_repo: bool) -> View {
    crate::pinned_files::record_recent(store, channel_id, path.clone());
    let file = TextFile::open(store, channel_id, &path);
    let (content, loaded) = (file.content, file.loaded);
    let code = create_signal(false);
    // The code the frame was given.
    let given = create_signal(None::<String>);
    create_effect(move || {
        if !loaded.get() || code.get() {
            return;
        }
        let latest = content.get_clone();
        if given.with_untracked(|g| g.as_deref() != Some(latest.as_str())) {
            given.set(Some(latest));
        }
    });
    // The page's frame reads its channel's data folder through this page, its requests marked with `token`.
    let token = crate::page::token();
    let frame = create_node_ref();
    crate::page::follow_theme(frame);
    crate::page::serve_data(frame, channel_id, token.clone());
    let srcdoc = move || given.with(|g| g.as_deref().map(|html| crate::page::srcdoc(html, &token))).unwrap_or_default();
    let title = shown_name(name_of(&path)).to_owned();
    let frame_title = title.clone();
    let (status, warning) = (
        file.status(),
        file.conflict_banner(store, tr("Someone else changed this page since you opened it. Your changes are not saved yet.")),
    );
    // On a phone, the page is put away by pulling it down from the pane's top (`pull_to_close`).
    let (pulled, grabber) = pull_to_close(store, code);

    let pin_btn = if in_repo { crate::pinned_files::pin_button(store, channel_id, path.clone()) } else { view! {} };
    let widen_btn = if in_repo { widen_button(store) } else { view! {} };

    // The page fills the whole pane, with no header: only its status floats over its top corner (and the warning of
    // a conflict under it).
    view! {
        div(class="page-sheet absolute inset-0", style=move || pulled.get_clone()) {
            header(class=move || if code.get() { "pane-bar top pb-1" } else { "pane-bar top over-page pb-1" }, data-size-var="--bar-top") {
                div(class="flex items-center gap-1 px-2 pt-1") {
                    (if in_repo {
                        view! { button(r#type="button", class=move || if code.get() { "btn btn-small md:hidden" } else { "hidden" }, on:click=move |_| store.open_path.set(None)) { (crate::ui::icon("alt-arrow-left", "h-4 w-4")) (tr("Files")) } }
                    } else {
                        view! {}
                    })
                    h2(class=move || if code.get() { "min-w-0 flex-1 truncate text-base font-semibold" } else { "min-w-0 flex-1 truncate text-base font-semibold invisible" }, aria-hidden=move || (!code.get()).to_string()) { (title) }
                    (status)
                    (pin_btn)
                    (widen_btn)
                }
                (warning)
            }
            div(class=move || if code.get() { "pane-blur upper" } else { "hidden" }, data-blur="to top", aria-hidden="true")
            (grabber)
            (if loaded.get() { view! {} } else { view! { p(class="under-bars from-top px-2 pb-2 text-sm text-faint") { (tr("Loading…")) } } })
            // A frame of its own for each code it is given, made with it: a frame given another page in place would add a
            // step to the browser's history, which a phone's edge swipe goes back through.
            (if given.with(Option::is_some) {
                let (frame_title, html) = (frame_title.clone(), srcdoc());
                view! {
                    iframe(
                        r#ref=frame,
                        class=move || if code.get() || !loaded.get() { "hidden" } else { "absolute inset-0 h-full w-full" },
                        title=frame_title,
                        // (Popups only for its web links, opened apart from it: see `page.rs`.)
                        "sandbox"="allow-scripts allow-popups allow-popups-to-escape-sandbox",
                        referrerpolicy="no-referrer",
                        srcdoc=html,
                    )
                }
            } else {
                view! {}
            })
        }
    }
}

/// How far the pane has been pulled down so far, as its style, and the grabber pulling it (a phone only: a bar at
/// the pane's top, over the page, which a page's frame could not tell of, since a frame keeps its touches). Let go
/// past a fifth of the pane's height (or a quick flick down), the pane slides away and the file closes; short of it,
/// it slides back. Shown only while the page or the note shows, not a page's `code` nor a note being edited.
fn pull_to_close(store: Store, code: Signal<bool>) -> (Signal<String>, View) {
    let style = create_signal(String::new());
    // Where the finger went down, and when and where it last moved (for the flick's speed).
    let start = create_signal(None::<(f64, f64)>);
    let last = create_signal((0.0_f64, 0.0_f64));
    let height = |e: &web_sys::PointerEvent| {
        e.current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest(".page-sheet").ok().flatten())
            .map_or(600.0, |sheet| f64::from(sheet.client_height()))
    };
    let down = move |e: web_sys::PointerEvent| {
        if let Some(target) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = target.set_pointer_capture(e.pointer_id());
        }
        let now = js_sys::Date::now();
        start.set(Some((f64::from(e.client_y()), now)));
        last.set((0.0, now));
    };
    let moved = move |e: web_sys::PointerEvent| {
        let Some((y0, _)) = start.get_untracked() else { return };
        let dy = (f64::from(e.client_y()) - y0).max(0.0);
        last.set((dy, js_sys::Date::now()));
        style.set(format!("transform: translateY({dy}px); transition: none"));
    };
    let up = move |e: web_sys::PointerEvent| {
        let Some((y0, _)) = start.get_untracked() else { return };
        start.set(None);
        let dy = (f64::from(e.client_y()) - y0).max(0.0);
        let (before, at) = last.get_untracked();
        let speed = (dy - before) / (js_sys::Date::now() - at).max(1.0);
        if dy > height(&e) / 5.0 || (dy > 24.0 && speed > 0.6) {
            style.set("transform: translateY(100%); opacity: 0".to_owned());
            Timeout::new(240, move || store.open_path.set(None)).forget();
        } else {
            style.set(String::new());
        }
    };
    let cancel = move |_: web_sys::PointerEvent| {
        start.set(None);
        style.set(String::new());
    };
    let grabber = view! {
        div(
            class=move || if code.get() { "hidden" } else { "page-grabber md:hidden" },
            role="button",
            aria-label=tr("Pull down to close"),
            title=tr("Pull down to close"),
            on:pointerdown=down,
            on:pointermove=moved,
            on:pointerup=up,
            on:pointercancel=cancel,
        ) {
            span(class="page-grabber-bar", aria-hidden="true")
        }
    };
    (style, grabber)
}

thread_local! {
    /// Whether the whiteboard library is being loaded (a second board opening meanwhile waits for it).
    static LIBRARY_LOADING: Cell<bool> = const { Cell::new(false) };
}

/// Loads the whiteboard library the first time it is needed (once, however many boards ask at the same time).
async fn whiteboard_library() -> Result<JsValue, JsValue> {
    let window = web_sys::window().ok_or(JsValue::NULL)?;
    let get = || Reflect::get(&window, &JsValue::from_str("polybiusWhiteboard"));
    if !get()?.is_undefined() {
        return get();
    }
    if LIBRARY_LOADING.get() {
        for _ in 0..1200 {
            gloo_timers::future::TimeoutFuture::new(100).await;
            if !get()?.is_undefined() {
                return get();
            }
            if !LIBRARY_LOADING.get() {
                break;
            }
        }
        return Err(JsValue::NULL);
    }
    LIBRARY_LOADING.set(true);
    let loaded = async {
        let document = window.document().ok_or(JsValue::NULL)?;
        let head = document.head().ok_or(JsValue::NULL)?;
        let style = document.create_element("link")?;
        style.set_attribute("rel", "stylesheet")?;
        style.set_attribute("href", "/whiteboard/excalidraw.css")?;
        head.append_child(&style)?;
        let script: web_sys::HtmlScriptElement = document.create_element("script")?.dyn_into()?;
        script.set_src("/whiteboard/excalidraw.js");
        let done = Promise::new(&mut |resolve, reject| {
            script.set_onload(Some(&resolve));
            script.set_onerror(Some(&reject));
        });
        head.append_child(&script)?;
        JsFuture::from(done).await
    }
    .await;
    LIBRARY_LOADING.set(false);
    loaded?;
    get()
}

fn call(library: &JsValue, name: &str, args: &[JsValue]) -> Result<JsValue, JsValue> {
    let function: Function = Reflect::get(library, &JsValue::from_str(name))?.dyn_into()?;
    function.apply(library, &args.iter().collect::<Array>())
}

fn dark_mode() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
        .and_then(|e| e.get_attribute("data-mode"))
        .is_some_and(|m| m == "dark")
}

/// A mounted whiteboard: the library, the element, and the callback Excalidraw calls on each change.
type Mounted = Option<(JsValue, web_sys::Element, Closure<dyn FnMut(String)>)>;

/// A whiteboard: Excalidraw mounted in the page. Each change is saved a second later on the version it was drawn on;
/// when someone else saved the board meanwhile, it reloads with their version (if nothing is unsaved here), and a save
/// that would overwrite theirs is refused and said.
fn whiteboard(store: Store, channel_id: Id, path: String, in_repo: bool) -> View {
    crate::pinned_files::record_recent(store, channel_id, path.clone());
    let host = create_node_ref();
    let status = create_signal(tr("Loading…"));
    let mounted: Rc<RefCell<Mounted>> = Rc::default();
    let saving: Rc<Saving> = Rc::default();
    let url = format!("/api/channels/{channel_id}/note?path={}", markdown::encode(&path));

    {
        let (mounted, saving, url) = (Rc::clone(&mounted), Rc::clone(&saving), url.clone());
        on_mount(move || {
            let Some(element) = host.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
            spawn_local(async move {
                let library = whiteboard_library().await;
                // The board may have been closed while the library or the scene loaded: then nothing is mounted.
                if !status.is_alive() {
                    return;
                }
                let Ok(library) = library else {
                    status.set(tr("The canvas could not load. Reload the page to try again."));
                    return;
                };
                let note = match api::get::<NoteContent>(&url).await {
                    Ok(note) => note,
                    Err(e) => {
                        store.fail(e);
                        return;
                    }
                };
                if !status.is_alive() {
                    return;
                }
                saving.set_version(note.version.clone());
                let on_change = {
                    let (saving, url) = (Rc::clone(&saving), url.clone());
                    // After a refused save, the board says so until it is reopened (with the other person's version).
                    let after: Rc<dyn Fn()> = {
                        let saving = Rc::clone(&saving);
                        Rc::new(move || {
                            if saving.blocked.get() && status.is_alive() {
                                status.set(tr("Not saved: someone else changed this canvas. Reopen it to see their version."));
                            }
                        })
                    };
                    Closure::<dyn FnMut(String)>::new(move |json: String| {
                        *saving.unsaved.borrow_mut() = Some(json);
                        save_soon(store, url.clone(), Rc::clone(&saving), Rc::clone(&after));
                    })
                };
                let args = [
                    JsValue::from(element.clone()),
                    JsValue::from_str(&note.content),
                    JsValue::from_bool(dark_mode()),
                    on_change.as_ref().clone(),
                ];
                match call(&library, "mount", &args) {
                    Ok(_) => {
                        status.set("");
                        register_open(OpenFile {
                            url: url.clone(),
                            saving: Rc::clone(&saving),
                            after: Rc::new(|| {}),
                            board: Some((library.clone(), element.clone())),
                        });
                        *mounted.borrow_mut() = Some((library, element, on_change));
                    }
                    Err(_) => status.set(tr("This canvas's file is damaged, so it was not opened (nothing was changed).")),
                }
            });
        });
    }
    // Someone else saved this board: show their version, unless a change of ours is unsaved or on its way.
    {
        let (mounted, saving, url, path) = (Rc::clone(&mounted), Rc::clone(&saving), url.clone(), path.clone());
        let seen_version = Cell::new(store.code_version.get_untracked());
        create_effect(move || {
            // Saved by someone in the Files pane, or perhaps changed by a commit from elsewhere.
            let version = store.code_version.get();
            let committed = version != seen_version.replace(version);
            let here = |c: &Option<(Id, String)>| c.as_ref().is_some_and(|(id, changed)| *id == channel_id && *changed == path);
            let saved_here = store.folder_changed.with(here) || store.note_saved.with(here);
            if !(committed || saved_here) || mounted.borrow().is_none() {
                return;
            }
            let (mounted, saving, url) = (Rc::clone(&mounted), Rc::clone(&saving), url.clone());
            spawn_local(async move {
                let Ok(note) = api::get::<NoteContent>(&url).await else { return };
                if saving.in_flight.get()
                    || saving.unsaved.borrow().is_some()
                    || saving.version().as_deref() == Some(note.version.as_str())
                {
                    return;
                }
                let mounted = mounted.borrow();
                let Some((library, element, on_change)) = mounted.as_ref() else { return };
                // A change drawn in the last second may still wait in the board: send it first. It then goes on the
                // version it was drawn on (refused if that is no longer the current one), never on top of theirs.
                let _ = call(library, "flush", &[JsValue::from(element.clone())]);
                if saving.in_flight.get() || saving.unsaved.borrow().is_some() {
                    return;
                }
                saving.set_version(note.version.clone());
                saving.blocked.set(false);
                let args = [
                    JsValue::from(element.clone()),
                    JsValue::from_str(&note.content),
                    JsValue::from_bool(dark_mode()),
                    on_change.as_ref().clone(),
                ];
                let _ = call(library, "mount", &args);
            });
        });
    }
    let board_saving = Rc::clone(&saving);
    on_cleanup(move || {
        unregister_open(&board_saving);
        if let Some((library, element, on_change)) = mounted.borrow_mut().take() {
            // Unmounting sends the last change (through on_change, to the saves), so the closure lives until it returns.
            let _ = call(&library, "unmount", &[JsValue::from(element)]);
            drop(on_change);
        }
    });

    let title = name_of(&path).trim_end_matches(".excalidraw").to_owned();
    let pin_btn = if in_repo { crate::pinned_files::pin_button(store, channel_id, path.clone()) } else { view! {} };
    let widen_btn = if in_repo { widen_button(store) } else { view! {} };
    view! {
        header(class="flex items-center gap-1 px-2 pt-1 pb-1") {
            (if in_repo {
                view! { button(r#type="button", class="btn btn-small md:hidden", on:click=move |_| store.open_path.set(None)) { (crate::ui::icon("alt-arrow-left", "h-4 w-4")) (tr("Files")) } }
            } else {
                view! {}
            })
            h2(class="min-w-0 flex-1 truncate text-base font-semibold") { (title) }
            span(class="text-xs text-faint") { (status.get()) }
            (pin_btn)
            (widen_btn)
        }
        div(class="relative min-h-0 flex-1") {
            div(r#ref=host, class="absolute inset-0")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn folders_start_closed() {
        let mut opened = HashSet::new();
        assert!(in_open_folders("Base.md", &opened));
        assert!(in_open_folders("docs", &opened));
        assert!(!in_open_folders("docs/Plan.md", &opened));
        opened.insert("docs".to_owned());
        assert!(in_open_folders("docs/Plan.md", &opened));
        assert!(!in_open_folders("docs/old/Plan.md", &opened));
        // A folder open inside a closed one stays hidden with it.
        opened.remove("docs");
        opened.insert("docs/old".to_owned());
        assert!(!in_open_folders("docs/old/Plan.md", &opened));
        // Among the notes alone, their folder is open even if it never was in the whole repository's view.
        assert!(in_open_folders_below_notes(".polybius/Base.md", &opened));
        assert!(!in_open_folders_below_notes(".polybius/docs/Plan.md", &opened));
        assert!(!in_open_folders_below_notes("README.md", &opened));
    }

    #[test]
    fn folders_remembered_are_checked_against_the_tree() {
        let entry = |path: &str, kind| Entry { path: path.into(), kind, size: 0, icon: None };
        assert_eq!(existing_folders(&[]), None);
        let entries =
            [entry("docs", EntryKind::Folder), entry("docs/old", EntryKind::Folder), entry("docs/Plan.md", EntryKind::Note)];
        let folders = existing_folders(&entries).unwrap();
        assert_eq!(folders, HashSet::from(["docs".to_owned(), "docs/old".to_owned()]));
        // A tree with files but no folder left: every folder remembered is gone.
        assert_eq!(existing_folders(&[entry("Base.md", EntryKind::Note)]), Some(HashSet::new()));
    }

    #[test]
    fn folders_holding_a_path() {
        assert_eq!(folders_above("a/b/c.md").collect::<Vec<_>>(), ["a", "a/b"]);
        assert_eq!(folders_above("c.md").count(), 0);
    }

    #[test]
    fn paths_follow_a_move() {
        assert_eq!(moved("docs", "docs", "notes").as_deref(), Some("notes"));
        assert_eq!(moved("docs/old", "docs", "notes").as_deref(), Some("notes/old"));
        assert_eq!(moved("docs2", "docs", "notes"), None);
        assert_eq!(moved("other", "docs", "notes"), None);
        assert!(within("docs/a.md", "docs") && within("docs", "docs"));
        assert!(!within("docs2/a.md", "docs"));
    }
}
