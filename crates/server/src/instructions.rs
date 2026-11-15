//! The workspace's instructions for agents (`AGENTS.md` at its root), which the agent reads but only proposes to
//! change. They are read only in its container; to change them, it writes the whole new version in its own folder
//! (`proposals/AGENTS.md`). When its work ends, Polybius takes that proposal (moved aside, so it is never proposed
//! twice) and, if it differs from the file, posts a card with the diff in the conversation, for the admin alone to
//! decide, whatever the approvals setting or the permission mode. The proposal is kept in the database as the card
//! shows it, so what is written is exactly what the admin approved. Approved, the new version is written atomically (a
//! temporary file, then a rename), and the one before is kept in `instructions-history/` beside the database, out of
//! the agent's reach. A card nobody decides expires after a week; one whose file changed meanwhile no longer applies.

use std::{
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use polybius_protocol::{Channel, Id, User};

use crate::{AppState, work::INSTRUCTIONS};

/// The most a proposal may hold, in bytes.
pub const MAX_PROPOSAL: usize = 64 * 1024;

/// How long a proposal's card can be decided.
pub const LIFE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How many lines around each change the diff shows.
const CONTEXT: usize = 3;

/// Where the agent writes its proposal, in its own folder.
pub fn proposal(data: &Path) -> PathBuf {
    crate::work::folder(data).join("proposals").join(INSTRUCTIONS)
}

/// Where the versions replaced are kept, beside the database.
pub fn history(data: &Path) -> PathBuf {
    data.join("instructions-history")
}

/// The workspace's instructions as they are (none if there is no file).
pub fn current(data: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(data.join(INSTRUCTIONS)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Why an approved proposal was not written.
#[derive(Debug, PartialEq, Eq)]
pub enum Unwritten {
    /// The file changed since the card was made: the proposal no longer applies.
    Changed,
    Failed(String),
}

/// Writes `content` as the workspace's instructions in place of `base` (none: there was no file), at `at`: the version
/// before is kept in the history first, then the new one is written to a temporary file and renamed over the old, so
/// the file is never half written. (If the file is a link an admin made, its target is written.)
pub fn write(data: &Path, base: Option<&str>, content: &str, at: i64) -> Result<(), Unwritten> {
    let failed = |what: &str, e: std::io::Error| Unwritten::Failed(format!("{what}: {e}"));
    let before = current(data).map_err(|e| failed("could not read it", e))?;
    if before.as_deref() != base {
        return Err(Unwritten::Changed);
    }
    let path = data.join(INSTRUCTIONS);
    let path = if before.is_some() { std::fs::canonicalize(&path).unwrap_or(path) } else { path };
    let folder = path.parent().map_or_else(|| data.to_owned(), Path::to_owned);
    if let Some(before) = &before {
        let history = history(data);
        std::fs::create_dir_all(&history).map_err(|e| failed("could not make its history", e))?;
        let stamp = crate::backups::stamp(at);
        let mut kept = history.join(format!("{stamp}-{INSTRUCTIONS}"));
        if kept.exists() {
            kept = history.join(format!("{stamp}-{at}-{INSTRUCTIONS}"));
        }
        let mut file = std::fs::File::create_new(&kept).map_err(|e| failed("could not keep the version before", e))?;
        file.write_all(before.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| failed("could not keep the version before", e))?;
    }
    let temporary = folder.join(format!(".{INSTRUCTIONS}.{at}.tmp"));
    let written = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(content.as_bytes())?;
        if let Ok(old) = std::fs::metadata(&path) {
            file.set_permissions(old.permissions())?;
        }
        file.sync_all()?;
        std::fs::rename(&temporary, &path)?;
        // (The rename itself lasts once the folder is written.)
        std::fs::File::open(&folder).and_then(|f| f.sync_all())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(failed("could not write it", e));
    }
    Ok(())
}

/// A diff of two texts, line by line: its hunks (`@@ -1,4 +1,5 @@`, then each line marked ` `, `-` or `+`), and how
/// many lines it adds and removes.
#[derive(Debug, PartialEq, Eq)]
pub struct Diff {
    pub text: String,
    pub added: usize,
    pub removed: usize,
}

/// What becomes of a line from one text to the other.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    Same,
    Gone,
    New,
}

/// The lines of two texts as one goes to the other: what they share at both ends, and in between the longest common
/// run of lines (or, for very long texts, the one replaced by the other).
fn script<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Line, &'a str)> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (a, b) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let mut lines: Vec<(Line, &str)> = old[..start].iter().map(|l| (Line::Same, *l)).collect();
    if a.len().saturating_mul(b.len()) <= 4_000_000 {
        // The length of the longest common run of lines from each pair of places on.
        let width = b.len() + 1;
        let mut common = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                common[i * width + j] = if a[i] == b[j] {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                lines.push((Line::Same, a[i]));
                (i, j) = (i + 1, j + 1);
            } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
                lines.push((Line::Gone, a[i]));
                i += 1;
            } else {
                lines.push((Line::New, b[j]));
                j += 1;
            }
        }
        lines.extend(a[i..].iter().map(|l| (Line::Gone, *l)));
        lines.extend(b[j..].iter().map(|l| (Line::New, *l)));
    } else {
        lines.extend(a.iter().map(|l| (Line::Gone, *l)));
        lines.extend(b.iter().map(|l| (Line::New, *l)));
    }
    lines.extend(old[old.len() - end..].iter().map(|l| (Line::Same, *l)));
    lines
}

/// The diff from `old` to `new`.
pub fn diff(old: &str, new: &str) -> Diff {
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let lines = script(&old_lines, &new_lines);
    // Each line's place in either text, counted before it.
    let mut places = Vec::with_capacity(lines.len() + 1);
    let (mut x, mut y) = (0, 0);
    for (line, _) in &lines {
        places.push((x, y));
        match line {
            Line::Same => (x, y) = (x + 1, y + 1),
            Line::Gone => x += 1,
            Line::New => y += 1,
        }
    }
    places.push((x, y));
    let range = |from: usize, count: usize| match count {
        0 => format!("{from},0"),
        1 => format!("{}", from + 1),
        _ => format!("{},{count}", from + 1),
    };
    let changed: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].0 != Line::Same).collect();
    let mut text = String::new();
    let mut k = 0;
    while k < changed.len() {
        // Changes close enough to share their context make one hunk.
        let (first, mut last) = (changed[k], changed[k]);
        while k + 1 < changed.len() && changed[k + 1] - last <= 2 * CONTEXT + 1 {
            k += 1;
            last = changed[k];
        }
        k += 1;
        let (from, to) = (first.saturating_sub(CONTEXT), (last + CONTEXT + 1).min(lines.len()));
        let ((x0, y0), (x1, y1)) = (places[from], places[to]);
        let _ = writeln!(text, "@@ -{} +{} @@", range(x0, x1 - x0), range(y0, y1 - y0));
        for (line, said) in &lines[from..to] {
            let mark = match line {
                Line::Same => ' ',
                Line::Gone => '-',
                Line::New => '+',
            };
            let _ = writeln!(text, "{mark}{said}");
        }
    }
    let count = |kind: Line| lines.iter().filter(|(line, _)| *line == kind).count();
    Diff { text, added: count(Line::New), removed: count(Line::Gone) }
}

/// When a piece of work ends: the agent's proposal, if it left one that differs from the file, goes to the admin as a
/// card where the work was asked (`channel`, in the thread `thread_root`, by `asker`).
pub async fn offer(state: &AppState, channel: &Channel, thread_root: Option<Id>, asker: &User, agent: &User) {
    let taken = match crate::work::take_proposal(state, MAX_PROPOSAL).await {
        Ok(Some(taken)) => taken,
        Ok(None) => return,
        Err(problem) => {
            tracing::warn!("The agent's proposal for {INSTRUCTIONS} could not be taken: {problem}");
            return;
        }
    };
    let content = match String::from_utf8(taken) {
        Ok(text) if text.len() > MAX_PROPOSAL => Err("it is larger than 64 KB"),
        Ok(text) if text.trim().is_empty() => Err("it is empty"),
        Ok(text) => Ok(text),
        Err(_) => Err("it is not text (UTF-8)"),
    };
    let content = match content {
        Ok(content) => content,
        Err(why) => {
            let body =
                format!("{} proposed a new {INSTRUCTIONS}, but {why}, so it was not put to the admin.", agent.display_name);
            crate::ended::notice(state, channel, agent, thread_root, &body).await;
            return;
        }
    };
    let base = match current(&state.data) {
        Ok(base) => base,
        Err(e) => {
            tracing::error!("The workspace's {INSTRUCTIONS} could not be read: {e}");
            return;
        }
    };
    if base.as_deref() == Some(content.as_str()) {
        return;
    }
    let diff = diff(base.as_deref().unwrap_or_default(), &content);
    let place = crate::approvals::Place { channel: channel.clone(), thread_root, asker: asker.clone(), agent: agent.clone() };
    match crate::approvals::propose(state, &place, &diff, base.as_deref(), &content).await {
        Ok(id) => tracing::info!("The agent proposed a new {INSTRUCTIONS} (request {id})"),
        Err(e) => tracing::error!("The agent's proposal for {INSTRUCTIONS} could not be posted: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_show_what_changes() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
        let new = "a\nb\nC\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\n";
        let diff = diff(old, new);
        assert_eq!((diff.added, diff.removed), (2, 1));
        assert_eq!(diff.text, "@@ -1,6 +1,6 @@\n a\n b\n-c\n+C\n d\n e\n f\n@@ -10,3 +10,4 @@\n j\n k\n l\n+m\n");
        // A new file, and one emptied.
        assert_eq!(super::diff("", "x\ny\n").text, "@@ -0,0 +1,2 @@\n+x\n+y\n");
        assert_eq!(super::diff("x\n", "").text, "@@ -1 +0,0 @@\n-x\n");
        assert_eq!(super::diff("same\n", "same\n").text, "");
    }

    #[test]
    fn the_new_version_replaces_the_old_and_the_old_is_kept() {
        let data = std::env::temp_dir().join(format!("polybius-instructions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let file = data.join(INSTRUCTIONS);
        // No file yet: it is made, and there is nothing to keep.
        write(&data, None, "one\n", 1_000).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        assert!(!history(&data).exists());
        // Replaced: the version before goes into the history, and no temporary file is left.
        write(&data, Some("one\n"), "two\n", 1_784_000_000_000).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
        let kept: Vec<String> =
            std::fs::read_dir(history(&data)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(kept, [format!("{}-{INSTRUCTIONS}", crate::backups::stamp(1_784_000_000_000))]);
        assert_eq!(std::fs::read_to_string(history(&data).join(&kept[0])).unwrap(), "one\n");
        assert!(std::fs::read_dir(&data).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        // The same second again: kept under another name, never over the first.
        write(&data, Some("two\n"), "three\n", 1_784_000_000_500).unwrap();
        assert_eq!(std::fs::read_dir(history(&data)).unwrap().count(), 2);
        // Proposed on a version that is no longer there: nothing is written.
        assert_eq!(write(&data, Some("two\n"), "four\n", 1_784_000_001_000), Err(Unwritten::Changed));
        assert_eq!(write(&data, None, "four\n", 1_784_000_001_000), Err(Unwritten::Changed));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three\n");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
