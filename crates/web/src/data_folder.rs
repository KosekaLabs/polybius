//! A channel's data folder, read only: the place for its large, changing files that do not belong in git (training
//! runs, model binaries, logs, datasets), outside its repository. Its settings say what it holds (and, to the admin,
//! where it is on the server); its Repo pane shows it as a Data section under the documents, closed at first, its folders
//! opened one by one (and open again as this device left them, `open_folders`), its files downloaded with a click.
//! Nothing is changed from here: the agent writes there for those who may change the channel, and the server's own
//! programs at its path.

use std::collections::{HashMap, HashSet};

use polybius_protocol::{ChannelKind, DataEntry, DataFolder, DataListing, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::size_text,
    i18n::{pluralf, tr, trf},
    markdown,
    store::{Pane, Store},
    ui::icon,
};

/// What a data folder holds, in words.
fn held(folder: &DataFolder) -> String {
    let size = size_text(i64::try_from(folder.size).unwrap_or(i64::MAX));
    match folder.files {
        0 => tr("Nothing in it yet.").to_owned(),
        n => pluralf(n, "{size} in {n} file.", "{size} in {n} files.", &[("size", &size)]),
    }
}

/// A path in the data folder, one name further down.
fn joined(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

/// The entries to show, in order, with their paths and depths: those of each folder open, under it, from the top.
fn visible(listings: &HashMap<String, DataListing>, opened: &HashSet<String>) -> Vec<(String, usize, DataEntry)> {
    fn walk(
        at: &str,
        depth: usize,
        listings: &HashMap<String, DataListing>,
        opened: &HashSet<String>,
        out: &mut Vec<(String, usize, DataEntry)>,
    ) {
        let Some(listing) = listings.get(at) else { return };
        for entry in &listing.entries {
            let path = joined(at, &entry.name);
            out.push((path.clone(), depth, entry.clone()));
            if entry.folder && opened.contains(&path) {
                walk(&path, depth + 1, listings, opened, out);
            }
        }
    }
    let mut out = Vec::new();
    walk("", 0, listings, opened, &mut out);
    out
}

/// The folders open under `at` that its listing no longer holds (deleted, renamed, moved), with those inside them. A
/// listing that leaves some out says nothing of them.
fn gone_under(opened: &HashSet<String>, at: &str, listing: &DataListing) -> Vec<String> {
    if listing.left_out > 0 {
        return Vec::new();
    }
    let held: HashSet<&str> = listing.entries.iter().filter(|e| e.folder).map(|e| e.name.as_str()).collect();
    opened
        .iter()
        .filter(|path| {
            let below =
                if at.is_empty() { Some(path.as_str()) } else { path.strip_prefix(at).and_then(|r| r.strip_prefix('/')) };
            below.is_some_and(|below| !held.contains(below.split('/').next().unwrap_or(below)))
        })
        .cloned()
        .collect()
}

/// The folders right under `at` that are open but not listed yet: listed in turn, so that what was left open shows.
fn open_unlisted(
    opened: &HashSet<String>,
    at: &str,
    listing: &DataListing,
    listings: &HashMap<String, DataListing>,
) -> Vec<String> {
    listing
        .entries
        .iter()
        .filter(|e| e.folder)
        .map(|e| joined(at, &e.name))
        .filter(|path| opened.contains(path) && !listings.contains_key(path))
        .collect()
}

/// Asks what a folder of the data folder holds, and keeps it: the folders open in it that it no longer holds are
/// forgotten, and those still there and not listed yet are asked for in turn.
fn list(
    store: Store,
    channel_id: Id,
    listings: Signal<HashMap<String, DataListing>>,
    opened: Signal<HashSet<String>>,
    path: String,
) {
    spawn_local(async move {
        let url = format!("/api/channels/{channel_id}/data/list?path={}", markdown::encode(&path));
        match api::get::<DataListing>(&url).await {
            Ok(listing) if listings.is_alive() => {
                // (Read first, written after: a signal is never written inside another's reading.)
                let gone = opened.with_untracked(|o| gone_under(o, &path, &listing));
                // (Forgotten on this device alone: each finds it gone itself.)
                if !gone.is_empty() {
                    let retained: HashSet<String> =
                        opened.with_untracked(|o| o.iter().filter(|p| !gone.contains(*p)).cloned().collect());
                    crate::open_folders::quietly(|| crate::open_folders::keep_data_folders(channel_id, &retained));
                    opened.set(retained);
                }
                let next = opened.with_untracked(|o| listings.with_untracked(|all| open_unlisted(o, &path, &listing, all)));
                listings.update(|all| {
                    all.insert(path, listing);
                });
                for folder in next {
                    list(store, channel_id, listings, opened, folder);
                }
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

/// Asks what a channel's data folder holds.
fn ask(store: Store, channel_id: Id, then: impl FnOnce(DataFolder) + 'static) {
    spawn_local(async move {
        match api::get::<DataFolder>(&format!("/api/channels/{channel_id}/data")).await {
            Ok(folder) => then(folder),
            Err(e) => store.fail(e),
        }
    });
}

/// The Data card of a channel's settings: what its data folder holds, where it is (for the admin), and a way to its
/// Files, where it shows.
pub fn settings_row(store: Store, channel_id: Id) -> View {
    let folder = create_signal(None::<DataFolder>);
    ask(store, channel_id, move |got| {
        if folder.is_alive() {
            folder.set(Some(got));
        }
    });
    let line = move || folder.with(|f| f.as_ref().map_or_else(|| "…".to_owned(), held));
    let path = create_selector(move || folder.with(|f| f.as_ref().map(|f| f.path.clone()).unwrap_or_default()));
    view! {
        div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
            span(class="channel-badge h-9 w-9") { (icon("database", "h-[18px] w-[18px]")) }
            div(class="min-w-0 flex-1") {
                p(class="text-sm font-medium") { (tr("Data")) }
                p(class="text-xs text-muted") { (tr("Large files kept outside git: runs, models, logs, datasets.")) " " (line) }
                (if path.with(String::is_empty) {
                    view! {}
                } else {
                    view! { p(class="truncate font-mono text-xs text-faint", title=path.get_clone()) { (path.get_clone()) } }
                })
            }
            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| crate::ui::cross_fade(move || store.pane.set(Pane::Folder))) { (tr("Open")) }
        }
    }
}

/// The Data section of a channel's Repo pane: shown once its data folder holds anything, closed at first. (A direct
/// conversation has none.)
pub fn section(store: Store, channel_id: Id) -> View {
    if !store.channel(channel_id).is_some_and(|c| c.kind == ChannelKind::Channel) {
        return view! {};
    }
    let folder = create_signal(None::<DataFolder>);
    // Open, and its folders open, as this device left them in this channel (closed the first time).
    let (was_open, was_opened) = crate::open_folders::data(channel_id);
    let open = create_signal(was_open);
    let listings = create_signal(HashMap::<String, DataListing>::new());
    let opened = create_signal(was_opened);
    // What a folder holds, asked each time it opens (the agent may have written there meanwhile).
    let load = move |path: String| list(store, channel_id, listings, opened, path);
    ask(store, channel_id, move |got| {
        if !folder.is_alive() {
            return;
        }
        // Left open: what it holds shows again, once it is known to hold anything.
        if open.get_untracked() && got.exists && got.files > 0 {
            load(String::new());
        }
        folder.set(Some(got));
    });
    create_effect(move || {
        let now_open = open.get();
        let folders = opened.get_clone();
        crate::open_folders::keep_data(channel_id, now_open, &folders);
    });
    // What another of the person's devices opened or closed here shows here too (what it holds asked again, open).
    create_effect(move || {
        store.open_folders_taken.track();
        let (now_open, now_opened) = crate::open_folders::data(channel_id);
        if open.get_untracked() == now_open && opened.with_untracked(|o| *o == now_opened) {
            return;
        }
        // (Both at once: the folders and whether it is open are kept together, never one without the other.)
        batch(|| {
            opened.set(now_opened);
            open.set(now_open);
        });
        if now_open {
            load(String::new());
        }
    });
    let toggle = move |_| {
        let now = !open.get_untracked();
        open.set(now);
        if now {
            load(String::new());
            ask(store, channel_id, move |got| {
                if folder.is_alive() {
                    folder.set(Some(got));
                }
            });
        }
    };
    let shown = create_selector(move || folder.with(|f| f.as_ref().is_some_and(|f| f.exists && f.files > 0)));
    let size =
        move || folder.with(|f| f.as_ref().map(|f| size_text(i64::try_from(f.size).unwrap_or(i64::MAX))).unwrap_or_default());
    let rows = move || {
        if !open.get() {
            return Vec::new();
        }
        let all = listings.get_clone();
        let wide_open = opened.get_clone();
        visible(&all, &wide_open)
    };
    let left_out = move || {
        let count = listings.with(|all| all.get("").map_or(0, |l| l.left_out));
        if !open.get() || count == 0 {
            return view! {};
        }
        view! { p(class="px-1 py-1/3 text-xs text-faint") { (trf("And {count} more, not listed.", &[("count", &count)])) } }
    };
    let row = move |(path, depth, entry): (String, usize, DataEntry)| {
        let indent = format!("padding-left: {}rem", 1.65 + depth as f64 * 0.9);
        let name = entry.name.clone();
        if entry.folder {
            let is_open = {
                let path = path.clone();
                create_selector(move || opened.with(|o| o.contains(&path)))
            };
            let click = {
                let path = path.clone();
                move |_| {
                    let now = !is_open.get_untracked();
                    opened.update(|o| {
                        if now {
                            o.insert(path.clone());
                        } else {
                            o.remove(&path);
                        }
                    });
                    if now {
                        load(path.clone());
                    }
                }
            };
            let chevron = move || if is_open.get() { "folder-chevron open" } else { "folder-chevron" };
            let glyph = move || icon(if is_open.get() { "folder-open" } else { "folder" }, "h-4 w-4 shrink-0 opacity-80");
            view! {
                div(class="row-pill h-8 gap-0 p-0 pr-1/3") {
                    button(r#type="button", class="flex min-w-0 flex-1 items-center gap-1/2 py-1/3 text-left text-sm", style=indent, aria-expanded=move || is_open.get().to_string(), on:click=click) {
                        span(class=chevron, aria-hidden="true") { (icon("alt-arrow-right", "h-3 w-3")) }
                        (glyph)
                        span(class="min-w-0 truncate") { (name) }
                    }
                }
            }
        } else {
            let url = format!("/api/channels/{channel_id}/data/file?path={}", markdown::encode(&path));
            let size = size_text(i64::try_from(entry.size).unwrap_or(i64::MAX));
            let tip = trf(
                "Download {name} · {size} · {when}",
                &[("name", &name), ("size", &size), ("when", &crate::code::when(entry.modified))],
            );
            let file_name = name.clone();
            view! {
                div(class="row-pill h-8 gap-0 p-0 pr-1") {
                    a(class="flex min-w-0 flex-1 items-center gap-1/2 py-1/3 text-left text-sm", style=indent, href=url, download=file_name, title=tip) {
                        span(class="w-3 shrink-0")
                        (icon("file", "h-4 w-4 shrink-0 opacity-80"))
                        span(class="min-w-0 flex-1 truncate text-muted") { (name) }
                        span(class="shrink-0 pl-1/2 text-xs text-faint tabular-nums") { (size) }
                    }
                }
            }
        }
    };
    view! {
        (if shown.get() {
            view! {
                div(class="space-y-1/5 pt-1") {
                    div(class="row-pill h-8 gap-0 p-0 pr-1") {
                        button(r#type="button", class="flex min-w-0 flex-1 items-center gap-1/2 py-1/3 pl-[0.75rem] text-left text-sm", aria-expanded=move || open.get().to_string(), title=tr("Large files kept outside git, read only"), on:click=toggle) {
                            span(class=move || if open.get() { "folder-chevron open" } else { "folder-chevron" }, aria-hidden="true") { (icon("alt-arrow-right", "h-3 w-3")) }
                            (icon("database", "h-4 w-4 shrink-0 opacity-80"))
                            span(class="min-w-0 flex-1 truncate font-medium") { (tr("Data")) }
                            span(class="shrink-0 pl-1/2 text-xs text-faint tabular-nums") { (size) }
                        }
                    }
                    Keyed(list=rows, view=row, key=|(path, _, entry)| (path.clone(), entry.folder, entry.size, entry.modified))
                    (left_out)
                }
            }
        } else {
            view! {}
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, folder: bool) -> DataEntry {
        DataEntry { name: name.into(), folder, size: if folder { 0 } else { 10 }, modified: 0 }
    }

    #[test]
    fn open_folders_show_what_they_hold_under_them() {
        let mut listings = HashMap::new();
        listings.insert(String::new(), DataListing { entries: vec![entry("runs", true), entry("a.bin", false)], left_out: 0 });
        listings.insert("runs".into(), DataListing { entries: vec![entry("b3", true), entry("x.log", false)], left_out: 0 });
        listings.insert("runs/b3".into(), DataListing { entries: vec![entry("loss.log", false)], left_out: 0 });
        let shown = |opened: &[&str]| -> Vec<(String, usize)> {
            let opened: HashSet<String> = opened.iter().map(|o| (*o).to_owned()).collect();
            visible(&listings, &opened).into_iter().map(|(path, depth, _)| (path, depth)).collect()
        };
        assert_eq!(shown(&[]), [("runs".into(), 0), ("a.bin".into(), 0)]);
        assert_eq!(
            shown(&["runs"]),
            [("runs".into(), 0), ("runs/b3".into(), 1), ("runs/x.log".into(), 1), ("a.bin".into(), 0)]
        );
        // (A folder inside one closed stays hidden, even if opened before.)
        assert_eq!(shown(&["runs/b3"]), [("runs".into(), 0), ("a.bin".into(), 0)]);
        assert_eq!(shown(&["runs", "runs/b3"]).len(), 5);
    }

    #[test]
    fn folders_left_open_are_listed_again_or_forgotten() {
        let set = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<HashSet<_>>();
        let root = DataListing { entries: vec![entry("runs", true), entry("logs", true), entry("a.bin", false)], left_out: 0 };
        let opened = set(&["runs", "runs/b3", "old", "old/x", "a.bin", "logs"]);
        // At the top: "old" is gone, with what was open in it ("a.bin" is a file now: gone too).
        let mut gone = gone_under(&opened, "", &root);
        gone.sort();
        assert_eq!(gone, ["a.bin", "old", "old/x"]);
        // Under "runs": "b3" is gone, the rest is not its business.
        let runs = DataListing { entries: vec![entry("b4", true)], left_out: 0 };
        assert_eq!(gone_under(&opened, "runs", &runs), ["runs/b3"]);
        assert!(gone_under(&set(&["runsx/b3"]), "runs", &runs).is_empty());
        // A listing that leaves some out forgets nothing.
        assert!(gone_under(&opened, "", &DataListing { entries: vec![], left_out: 3 }).is_empty());
        // The open folders not listed yet are asked for, the others not.
        let mut listings = HashMap::new();
        listings.insert("logs".to_owned(), DataListing { entries: vec![], left_out: 0 });
        assert_eq!(open_unlisted(&opened, "", &root, &listings), ["runs"]);
        let runs = DataListing { entries: vec![entry("b3", true), entry("b4", true)], left_out: 0 };
        assert_eq!(open_unlisted(&opened, "runs", &runs, &listings), ["runs/b3"]);
    }

    #[test]
    fn what_it_holds_in_words() {
        let folder = |size, files| DataFolder { path: String::new(), exists: true, size, files };
        assert_eq!(held(&folder(0, 0)), "Nothing in it yet.");
        assert_eq!(held(&folder(2048, 1)), "2 KB in 1 file.");
        assert_eq!(held(&folder(3 * 1024 * 1024 * 1024, 40)), "3.0 GB in 40 files.");
    }
}
