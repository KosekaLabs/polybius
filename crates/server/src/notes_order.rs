//! The order of the notes: inside a repository's `.polybius` folder (its notes, canvases and pages), each folder's
//! entries come in the order people put them in by dragging, the same for everyone, never sorted by name or kind. A new
//! entry comes last in its folder. Kept beside the repository, as its icons are (`polybius/order.json` in its folder,
//! not in its history): each folder's path, and its entries' names in order.
//!
//! The order keeps itself: an entry no folder lists yet (made here, or by an agent's commit) is put last as the tree is
//! next read, and one that is no longer there leaves its list.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path as FsPath, PathBuf},
};

use polybius_protocol::{Entry, EntryKind};

/// The folder holding a repository's notes.
pub const NOTES: &str = ".polybius";

/// Each folder's entries, by name, in order.
pub type Order = BTreeMap<String, Vec<String>>;

fn file(repo: &FsPath) -> PathBuf {
    repo.join("polybius").join("order.json")
}

pub async fn read(repo: &FsPath) -> Order {
    match tokio::fs::read(file(repo)).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Order::new(),
    }
}

pub async fn write(repo: &FsPath, order: &Order) -> std::io::Result<()> {
    let file = file(repo);
    let folder = file.parent().unwrap_or(repo);
    tokio::fs::create_dir_all(folder).await?;
    let temporary = folder.join(crate::files::temporary_name("order"));
    tokio::fs::write(&temporary, serde_json::to_vec_pretty(order).unwrap_or_default()).await?;
    tokio::fs::rename(&temporary, &file).await
}

/// Whether `path` is inside the notes' folder (not the folder itself).
pub fn in_notes(path: &str) -> bool {
    path.strip_prefix(NOTES).is_some_and(|rest| rest.starts_with('/'))
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Puts the entries inside the notes' folder in their order (each folder's entries as listed, those not listed yet
/// last, as they came), the rest as they were, depth first; and brings `order` up to date (an entry not listed yet
/// added last, one gone taken out). Answers whether `order` changed.
pub fn arrange(entries: &mut Vec<Entry>, order: &mut Order) -> bool {
    let before = order.clone();
    // Each folder's entries, in the order they came (folders first, then files, by name: the tree's own order).
    let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, entry) in entries.iter().enumerate() {
        children.entry(parent_of(&entry.path)).or_default().push(at);
    }
    let folders: Vec<&str> = std::iter::once(NOTES)
        .chain(entries.iter().filter(|e| e.kind == EntryKind::Folder && in_notes(&e.path)).map(|e| e.path.as_str()))
        .collect();
    let mut ranked: HashMap<usize, usize> = HashMap::new();
    for folder in &folders {
        let here = children.get(folder).cloned().unwrap_or_default();
        let names: Vec<&str> = here.iter().map(|at| name_of(&entries[*at].path)).collect();
        let list = order.entry((*folder).to_owned()).or_default();
        list.retain(|name| names.contains(&name.as_str()));
        for name in &names {
            if !list.iter().any(|n| n == name) {
                list.push((*name).to_owned());
            }
        }
        for at in here {
            let name = name_of(&entries[at].path);
            ranked.insert(at, list.iter().position(|n| n == name).unwrap_or(usize::MAX));
        }
    }
    order.retain(|folder, list| folders.contains(&folder.as_str()) && !list.is_empty());
    // Depth first again: each folder followed by what it holds, in order.
    let mut by_parent: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, entry) in entries.iter().enumerate() {
        by_parent.entry(parent_of(&entry.path).to_owned()).or_default().push(at);
    }
    for list in by_parent.values_mut() {
        list.sort_by_key(|at| ranked.get(at).copied().unwrap_or(0));
    }
    let mut out = Vec::with_capacity(entries.len());
    fn walk(folder: &str, by_parent: &HashMap<String, Vec<usize>>, entries: &[Entry], out: &mut Vec<usize>) {
        for at in by_parent.get(folder).into_iter().flatten() {
            out.push(*at);
            if entries[*at].kind == EntryKind::Folder {
                walk(&entries[*at].path, by_parent, entries, out);
            }
        }
    }
    walk("", &by_parent, entries, &mut out);
    let mut taken: Vec<Option<Entry>> = std::mem::take(entries).into_iter().map(Some).collect();
    *entries = out.into_iter().filter_map(|at| taken[at].take()).collect();
    *order != before
}

/// `order` once `path` is put before the entry named `before` beside it, or last in its folder.
pub fn place(order: &mut Order, path: &str, before: Option<&str>) {
    let name = name_of(path);
    let list = order.entry(parent_of(path).to_owned()).or_default();
    list.retain(|n| n != name);
    let at = before.and_then(|b| list.iter().position(|n| n == b)).unwrap_or(list.len());
    list.insert(at, name.to_owned());
}

/// `order` once `from` is moved to `to` (renamed in its folder: in its place; into another folder: last there).
pub fn moved(order: &mut Order, from: &str, to: &str) {
    let (old_folder, new_folder) = (parent_of(from), parent_of(to));
    if old_folder == new_folder {
        if let Some(list) = order.get_mut(old_folder)
            && let Some(at) = list.iter().position(|n| n == name_of(from))
        {
            list[at] = name_of(to).to_owned();
        }
    } else {
        if let Some(list) = order.get_mut(old_folder) {
            list.retain(|n| n != name_of(from));
        }
        if in_notes(to) || new_folder == NOTES {
            let list = order.entry(new_folder.to_owned()).or_default();
            list.retain(|n| n != name_of(to));
            list.push(name_of(to).to_owned());
        }
    }
    // What a moved folder held keeps its order, under its new path.
    let under = format!("{from}/");
    let inside: Vec<String> = order.keys().filter(|k| *k == from || k.starts_with(&under)).cloned().collect();
    for key in inside {
        if let Some(list) = order.remove(&key) {
            order.insert(format!("{to}{}", &key[from.len()..]), list);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry { path: path.into(), kind, size: 0, icon: None }
    }

    fn paths(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn the_notes_keep_the_order_given_and_new_ones_come_last() {
        use EntryKind::*;
        let tree = || {
            vec![
                entry(".polybius", Folder),
                entry(".polybius/Ideas", Folder),
                entry(".polybius/Ideas/One.md", Note),
                entry(".polybius/Ideas/Two.md", Note),
                entry(".polybius/Base.md", Note),
                entry(".polybius/Log.md", Note),
                entry("src", Folder),
                entry("src/main.rs", File),
                entry("README.md", Note),
            ]
        };
        let mut order = Order::new();
        order.insert(".polybius".into(), vec!["Log.md".into(), "Ideas".into()]);
        order.insert(".polybius/Ideas".into(), vec!["Two.md".into(), "Gone.md".into()]);
        let mut entries = tree();
        assert!(arrange(&mut entries, &mut order));
        assert_eq!(
            paths(&entries),
            [
                ".polybius",
                ".polybius/Log.md",
                ".polybius/Ideas",
                ".polybius/Ideas/Two.md",
                ".polybius/Ideas/One.md",
                ".polybius/Base.md",
                "src",
                "src/main.rs",
                "README.md"
            ]
        );
        assert_eq!(order[".polybius"], ["Log.md", "Ideas", "Base.md"]);
        assert_eq!(order[".polybius/Ideas"], ["Two.md", "One.md"]);
        // Read again, nothing changes.
        let mut again = tree();
        assert!(!arrange(&mut again, &mut order));
        assert_eq!(paths(&again), paths(&entries));
    }

    #[test]
    fn an_entry_is_put_where_it_is_dropped() {
        let mut order = Order::new();
        order.insert(".polybius".into(), vec!["A.md".into(), "B.md".into(), "C.md".into()]);
        place(&mut order, ".polybius/C.md", Some("A.md"));
        assert_eq!(order[".polybius"], ["C.md", "A.md", "B.md"]);
        place(&mut order, ".polybius/C.md", None);
        assert_eq!(order[".polybius"], ["A.md", "B.md", "C.md"]);
        place(&mut order, ".polybius/A.md", Some("Gone.md"));
        assert_eq!(order[".polybius"], ["B.md", "C.md", "A.md"]);
    }

    #[test]
    fn a_move_keeps_the_order() {
        let mut order = Order::new();
        order.insert(".polybius".into(), vec!["A.md".into(), "B.md".into(), "Ideas".into()]);
        order.insert(".polybius/Ideas".into(), vec!["X.md".into()]);
        moved(&mut order, ".polybius/A.md", ".polybius/Z.md");
        assert_eq!(order[".polybius"], ["Z.md", "B.md", "Ideas"]);
        moved(&mut order, ".polybius/B.md", ".polybius/Ideas/B.md");
        assert_eq!(order[".polybius"], ["Z.md", "Ideas"]);
        assert_eq!(order[".polybius/Ideas"], ["X.md", "B.md"]);
        moved(&mut order, ".polybius/Ideas", ".polybius/Thoughts");
        assert_eq!(order[".polybius"], ["Z.md", "Thoughts"]);
        assert_eq!(order[".polybius/Thoughts"], ["X.md", "B.md"]);
        assert!(!order.contains_key(".polybius/Ideas"));
    }
}
