//! The workspace's instructions for agents (`AGENTS.md` at its root), which the agent reads but only proposes to
//! change. They are read only in its container; to change them, it writes the whole new version in its own folder
//! (`proposals/AGENTS.md`). When its work ends, Polybius takes that proposal (moved aside, so it is never proposed
//! twice) and, if it differs from the file, posts a card with the diff in each head's direct conversation with the
//! agent, for every head to decide (see `approvals`). A channel's own `AGENTS.md` (at its repository's root) is
//! proposed the same way (`proposals/<repository>/AGENTS.md`), on a card in that channel for its leads and the heads;
//! approved, it is committed on the channel's main branch. The proposal is kept in the database as the card
//! shows it, with the file as it was then, so what is written is exactly what the head approved. Approved, the new
//! version is written over the old in place (see `write`), so the agent's sessions under way read it at once where
//! their containers show the file, and each is told to read it again (see `changed`); the version before is kept in
//! `instructions-history/` beside the database, out of the agent's reach. A card waits until a head decides it, however
//! long that takes. If the file changed meanwhile, the proposal is merged into it as it is now (see `merge`: the
//! changes made since and the proposal's, line by line, as git merges): where the two touch the same lines, it no longer
//! applies, and nothing is written.
//!
//! A workspace's file may follow Polybius's default rules (see `conduct`): the default part first, kept by Polybius,
//! then the workspace's own. Everything here changes only the own part: a proposal holding the default part has it
//! taken off (`conduct::own_of`), its card shows the change to the own part, and the file is written with the default
//! part as it is. What a proposal changed in the default part is not taken, and the agent is told so (see
//! `default_edits_told`), so its edits there never disappear unsaid.

use std::{fmt::Write as _, io::Write as _, path::Path};

use polybius_protocol::{Channel, Id, User};

use crate::{AppState, layout::Layout, work::INSTRUCTIONS};

/// The most a proposal may hold, in bytes.
pub const MAX_PROPOSAL: usize = 64 * 1024;

/// How many lines around each change the diff shows.
const CONTEXT: usize = 3;

/// The workspace's instructions as they are (none if there is no file).
pub fn current(layout: &Layout) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(layout.instructions()) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The parts of the workspace's instructions `now` (none: no file): the default part, if they follow the default, and
/// the own part (none: no file).
fn parts_of(now: Option<&str>) -> (Option<&str>, Option<&str>) {
    match now.map(crate::conduct::parts) {
        Some(crate::conduct::Parts { default, own }) => (default, Some(own)),
        None => (None, None),
    }
}

/// What the settings show of the workspace's instructions `now` (none: no file): its own part, whether it follows the
/// default, and the default's text as this version ships it.
fn shown(now: Option<&str>) -> polybius_protocol::Instructions {
    let (default, own) = parts_of(now);
    polybius_protocol::Instructions {
        content: own.unwrap_or_default().to_owned(),
        base: None,
        default: Some(crate::conduct::DEFAULT.to_owned()),
        follows_default: Some(default.is_some()),
    }
}

/// `GET /api/space/instructions`: the workspace's `AGENTS.md` as it is (its own part, empty if there is none, and
/// whether it follows Polybius's default rules), for its heads to edit in its settings.
pub async fn get(
    axum::extract::State(state): axum::extract::State<AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
) -> crate::error::ApiResult<axum::Json<polybius_protocol::Instructions>> {
    crate::access::require_role(&me, polybius_protocol::access::Act::EditWorkspace)?;
    let layout = state.layout.clone();
    let now = tokio::task::spawn_blocking(move || current(&layout)).await.map_err(|_| crate::error::ApiError::Internal)?;
    let content = now.map_err(|e| {
        tracing::error!("The workspace's {INSTRUCTIONS} could not be read: {e}");
        crate::error::ApiError::Internal
    })?;
    Ok(axum::Json(shown(content.as_deref())))
}

/// `PUT /api/space/instructions`: a head writes the workspace's `AGENTS.md` from its settings (its own part, and whether
/// it follows Polybius's default rules), as an approved proposal is written (`apply`: the version before kept, a change
/// made since the editing began merged in, or refused if the two clash), and every session of its agents under way is
/// told to read it again.
pub async fn put(
    axum::extract::State(state): axum::extract::State<AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
    axum::Json(form): axum::Json<polybius_protocol::Instructions>,
) -> crate::error::ApiResult<axum::Json<polybius_protocol::Instructions>> {
    use crate::error::ApiError;
    crate::access::require_role(&me, polybius_protocol::access::Act::EditWorkspace)?;
    if form.content.len() > MAX_PROPOSAL {
        return Err(ApiError::BadRequest(polybius_protocol::words::words("{file} is too long.").with("file", INSTRUCTIONS)));
    }
    let layout = state.layout.clone();
    let base = form.base.clone();
    let content = form.content.clone();
    let follows = form.follows_default;
    let applied = {
        let _one = crate::approvals::PROPOSALS.lock().await;
        let written = tokio::task::spawn_blocking(move || apply(&layout, base.as_deref(), &content, follows, crate::db::now()))
            .await
            .map_err(|_| ApiError::Internal)?;
        match written {
            Ok(applied) => applied,
            Err(Unwritten::Changed) => {
                return Err(ApiError::Conflict(
                    polybius_protocol::words::words("{file} changed meanwhile, in the same lines: open it again to see it as it is.")
                        .with("file", INSTRUCTIONS),
                ));
            }
            Err(Unwritten::Failed(problem)) => {
                tracing::error!("The workspace's {INSTRUCTIONS} could not be written: {problem}");
                return Err(ApiError::Internal);
            }
        }
    };
    tracing::info!("{} wrote the workspace's {INSTRUCTIONS} from its settings", me.username);
    let reached =
        crate::work::tell_workspace_sessions(state.workspace.id, &changed(&me.display_name, applied == Applied::Made)).await;
    tracing::info!("{reached} session(s) of the agent told that {INSTRUCTIONS} changed");
    let layout = state.layout.clone();
    let now = tokio::task::spawn_blocking(move || current(&layout)).await.map_err(|_| ApiError::Internal)?;
    Ok(axum::Json(shown(now.ok().flatten().as_deref())))
}

/// Why an approved proposal was not written.
#[derive(Debug, PartialEq, Eq)]
pub enum Unwritten {
    /// The file changed since the card was made, and the change clashes with the proposal: it no longer applies.
    Changed,
    Failed(String),
}

/// How an approved proposal was written: the file made (there was none), written over the version it was made on, or
/// merged with the changes made since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    Made,
    Written,
    Merged,
}

/// Writes an approved proposal (`content`, the workspace's own part, made on `base`, the own part as it was then; none:
/// there was no file) at `at`: as it is, if the own part is still `base`; else merged with the changes made since (see
/// `merge`), unless the two clash. The file follows the default as it does, unless `follows` says otherwise: then the
/// default part (as Polybius keeps it) comes first, and anything of it in `content` is taken off.
pub fn apply(layout: &Layout, base: Option<&str>, content: &str, follows: Option<bool>, at: i64) -> Result<Applied, Unwritten> {
    let now = current(layout).map_err(|e| Unwritten::Failed(format!("could not read it: {e}")))?;
    let (default, own_now) = parts_of(now.as_deref());
    let follows = follows.unwrap_or(default.is_some());
    let content = match follows {
        true => crate::conduct::own_of(content, Some(default.unwrap_or(crate::conduct::DEFAULT))).to_owned(),
        false => crate::conduct::without_mark(content),
    };
    let (applied, own) = resolve(own_now, base, &content)?;
    let own = own.as_deref().or(own_now).unwrap_or_default();
    let text = if follows { crate::conduct::compose(own) } else { own.to_owned() };
    if now.as_deref() != Some(text.as_str()) {
        write(layout, now.as_deref(), &text, at)?;
    }
    Ok(applied)
}

/// What an approved proposal (`content`, made on `base`) makes of an `AGENTS.md` that is `now` (none: there is none):
/// how it is written, and the text to write (none: nothing to write, the same change was made meanwhile). As it is, if
/// the file is still `base`; else merged with the changes made since (see `merge`), unless the two clash or the file
/// is gone.
pub fn resolve(now: Option<&str>, base: Option<&str>, content: &str) -> Result<(Applied, Option<String>), Unwritten> {
    // (No file, and an empty one, are one to whoever writes it.)
    let base = match (now, base) {
        (Some(""), None) => Some(""),
        (None, Some("")) => None,
        _ => base,
    };
    if now == base {
        let applied = if base.is_none() { Applied::Made } else { Applied::Written };
        return Ok((applied, Some(content.to_owned())));
    }
    // (Gone since: nothing to merge into.)
    let Some(now) = now else { return Err(Unwritten::Changed) };
    let merged = merge(base.unwrap_or_default(), now, content).ok_or(Unwritten::Changed)?;
    // (The same change was made meanwhile: nothing to write.)
    Ok((Applied::Merged, (merged != now).then_some(merged)))
}

/// A three-way merge, line by line: the changes from `base` to `ours` and those from `base` to `theirs`, together, as
/// git merges a file. None if they clash: both change the same lines (or lines next to each other) differently.
pub fn merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
    merged(base, ours, theirs, false).map(|(text, _)| text)
}

/// A three-way merge as `merge` makes it, where `theirs` stands wherever the two clash: the merged text, and whether
/// they clashed anywhere. (A newer proposal carrying an older one: each of the older one's changes that does not clash
/// is kept.)
pub fn merge_preferring_theirs(base: &str, ours: &str, theirs: &str) -> (String, bool) {
    merged(base, ours, theirs, true).unwrap_or_else(|| (theirs.to_owned(), true))
}

/// The three-way merge `merge` and `merge_preferring_theirs` make: on a clash, none, or (`theirs_stand`) theirs.
fn merged(base: &str, ours: &str, theirs: &str, theirs_stand: bool) -> Option<(String, bool)> {
    let (base, ours, theirs): (Vec<&str>, Vec<&str>, Vec<&str>) =
        (base.split_inclusive('\n').collect(), ours.split_inclusive('\n').collect(), theirs.split_inclusive('\n').collect());
    let (to_ours, to_theirs) = (matched(&base, &ours), matched(&base, &theirs));
    let mut merged = String::new();
    let mut clashed = false;
    let (mut b, mut o, mut t) = (0, 0, 0);
    loop {
        // The next line of the base that both kept, and what each has before it.
        let next = (b..base.len()).find_map(|i| Some((i, to_ours[i]?, to_theirs[i]?)));
        let (b_end, o_end, t_end) = next.unwrap_or((base.len(), ours.len(), theirs.len()));
        let (was, our, their) = (&base[b..b_end], &ours[o..o_end], &theirs[t..t_end]);
        let kept = if our == was || our == their {
            their
        } else if their == was {
            our
        } else if theirs_stand {
            clashed = true;
            their
        } else {
            return None;
        };
        merged.extend(kept.iter().copied());
        let Some((i, j, k)) = next else { break };
        merged.push_str(base[i]);
        (b, o, t) = (i + 1, j + 1, k + 1);
    }
    Some((merged, clashed))
}

/// For each line of `old`, the line of `new` it stays as, if it does (the longest common run of lines, see `script`).
pub(crate) fn matched(old: &[&str], new: &[&str]) -> Vec<Option<usize>> {
    let mut stays = vec![None; old.len()];
    let (mut i, mut j) = (0, 0);
    for (line, _) in script(old, new) {
        match line {
            Line::Same => {
                stays[i] = Some(j);
                (i, j) = (i + 1, j + 1);
            }
            Line::Gone => i += 1,
            Line::New => j += 1,
        }
    }
    stays
}

/// The new text beside the file while it is written over the old (see `write`): there whole, or not at all.
fn pending_name() -> String {
    format!(".{INSTRUCTIONS}.pending")
}

/// Writes `content` as the workspace's instructions in place of `base` (none: there was no file), at `at`. The version
/// before is kept in the history first.
///
/// A file there already is written over in place, the same file (its inode) holding the new text, never a new file
/// renamed over it: each agent's container shows the very file that was there when its session began (a file can be
/// shown in a container only so, since the folder that holds it is the workspace's own and is never shown), so a
/// session under way reads the new text at once, where a renamed file would leave it the old one until its next
/// session. Written in place, but never left half written: the new text goes first, whole and synced, to a file beside
/// it (written as a temporary file, then renamed), then over the old, synced, and only then is the copy beside it
/// removed. Should writing fail, the old text is put back; should the server stop halfway, its next start finishes the
/// change from that copy (see `recover`).
///
/// A new file is written to a temporary file and renamed into place: no container shows it yet. (If the file is a
/// link an admin made, its target is written.)
pub fn write(layout: &Layout, base: Option<&str>, content: &str, at: i64) -> Result<(), Unwritten> {
    let failed = |what: &str, e: std::io::Error| Unwritten::Failed(format!("{what}: {e}"));
    let before = current(layout).map_err(|e| failed("could not read it", e))?;
    if before.as_deref() != base {
        return Err(Unwritten::Changed);
    }
    let path = layout.instructions();
    let path = if before.is_some() { std::fs::canonicalize(&path).unwrap_or(path) } else { path };
    let folder = path.parent().map_or_else(|| layout.root().to_owned(), Path::to_owned);
    let temporary = folder.join(format!(".{INSTRUCTIONS}.{at}.tmp"));
    let Some(before) = before else {
        let written = whole(&temporary, content).and_then(|()| std::fs::rename(&temporary, &path)).and_then(|()| sync(&folder));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temporary);
            return Err(failed("could not write it", e));
        }
        return Ok(());
    };
    let history = layout.instructions_history();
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
    // The new text, whole, beside the file.
    let pending = folder.join(pending_name());
    let beside = whole(&temporary, content).and_then(|()| std::fs::rename(&temporary, &pending)).and_then(|()| sync(&folder));
    if let Err(e) = beside {
        let _ = std::fs::remove_file(&temporary);
        let _ = std::fs::remove_file(&pending);
        return Err(failed("could not write it", e));
    }
    // Then over the old, in place.
    if let Err(e) = overwrite(&path, content) {
        return match overwrite(&path, &before) {
            Ok(()) => {
                let _ = std::fs::remove_file(&pending);
                Err(failed("could not write it, so the version before was put back", e))
            }
            // (The new text stays beside it, whole: the next start writes it.)
            Err(again) => Err(failed(
                "could not write it, nor put the version before back",
                std::io::Error::other(format!("{e}; {again}")),
            )),
        };
    }
    // (Written: a copy left beside it only holds the same text, written again at the next start.)
    if let Err(e) = std::fs::remove_file(&pending).and_then(|()| sync(&folder)) {
        tracing::warn!("The new {INSTRUCTIONS} is written, but its copy beside it could not be removed: {e}");
    }
    Ok(())
}

/// Finishes, at start-up, a change of the workspace's instructions the server stopped in the middle of (see `write`):
/// the new text, whole beside the file, goes over it in place, then the copy beside it goes; a temporary file left
/// half written goes too. Nothing to do otherwise.
pub fn recover(layout: &Layout) {
    let path = layout.instructions();
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let folder = path.parent().map_or_else(|| layout.root().to_owned(), Path::to_owned);
    let pending = folder.join(pending_name());
    match std::fs::read_to_string(&pending) {
        Ok(content) => match overwrite(&path, &content).and_then(|()| std::fs::remove_file(&pending)) {
            Ok(()) => {
                tracing::info!("The change of the workspace's {INSTRUCTIONS} the server stopped in the middle of is finished")
            }
            Err(e) => tracing::error!("The change of the workspace's {INSTRUCTIONS} could not be finished: {e}"),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::error!("The new {INSTRUCTIONS} waiting beside it could not be read: {e}"),
    }
    let prefix = format!(".{INSTRUCTIONS}.");
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Writes `content` to a new file at `path`, whole and synced.
fn whole(path: &Path, content: &str) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

/// Writes `content` over the file at `path`, in place: from its start, then cut where it ends, then synced. (Never
/// emptied first, so whoever reads it meanwhile never finds it empty.)
fn overwrite(path: &Path, content: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(content.as_bytes())?;
    file.set_len(content.len() as u64)?;
    file.sync_all()
}

/// Makes what a folder holds last (a rename in it, a file made or removed).
fn sync(folder: &Path) -> std::io::Result<()> {
    std::fs::File::open(folder).and_then(|f| f.sync_all())
}

/// What the agent's session is told once the workspace's instructions changed, approved by `approver`: to read the
/// file again, which its container shows changed already; or, when there was no file before (`new`), that it applies
/// once its session's process starts again, the first whose container shows it.
pub fn changed(approver: &str, new: bool) -> String {
    let shown = Path::new(crate::work::view::WORKSPACE).join(INSTRUCTIONS);
    if new {
        format!(
            "The workspace has an {INSTRUCTIONS} now (approved by {approver}): it applies once your session's process starts again, at {}.",
            shown.display()
        )
    } else {
        format!("The workspace's {INSTRUCTIONS} changed (approved by {approver}): read {} again.", shown.display())
    }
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

/// When a piece of work ends: the agent's proposals, each if it differs from the file, go on their cards (see
/// `approvals`): one for the workspace's `AGENTS.md` to every head, each in their direct conversation with the agent
/// (for its own part: a file that follows the default has the default part taken off the proposal);
/// one for a channel's (`proposals/<repository>/AGENTS.md`) to that channel's leads and the heads, in the channel. The
/// work was asked in `channel` (in the thread `thread_root`, by `asker`): a proposal that cannot be put is said there.
pub async fn offer(state: &AppState, channel: &Channel, thread_root: Option<Id>, asker: &User, agent: &User) {
    let place = crate::approvals::Place { channel: channel.clone(), thread_root, asker: asker.clone(), agent: agent.clone() };
    if let Some(content) = taken(state, &place, crate::work::take_proposal(state, MAX_PROPOSAL).await, INSTRUCTIONS).await {
        offer_workspaces(state, &place, &content).await;
    }
    for name in crate::work::channel_proposals(&state.layout) {
        let file = format!("{name}/{INSTRUCTIONS}");
        let Some(content) = taken(state, &place, crate::work::take_channel_proposal(state, &name, MAX_PROPOSAL).await, &file).await
        else {
            continue;
        };
        let Some(target) = channel_of_repository(state, &name).await else {
            let body = polybius_protocol::words::words(
                "{agent} proposed a new {file}, but no channel's repository is called {name}, so it was not put to anyone.",
            )
            .with("agent", &agent.display_name)
            .with("file", INSTRUCTIONS)
            .with("name", &name);
            crate::ended::notice(state, channel, agent, thread_root, &body.into()).await;
            continue;
        };
        let one = crate::approvals::PROPOSALS.lock().await;
        let base = match crate::folders::committed_text(state, target.id, INSTRUCTIONS).await {
            Ok(base) => base,
            Err(e) => {
                tracing::error!("#{}'s {INSTRUCTIONS} could not be read: {e}", target.name);
                continue;
            }
        };
        if base.as_deref() == Some(content.as_str()) {
            continue;
        }
        match crate::approvals::propose_for_channel_locked(state, &place, &target, base.as_deref(), &content, &one).await {
            Ok(id) => tracing::info!("The agent proposed a new {INSTRUCTIONS} for #{} (request {id})", target.name),
            Err(e) => tracing::error!("The agent's proposal for #{}'s {INSTRUCTIONS} could not be posted: {e}", target.name),
        }
    }
}

/// The agent's proposal for the workspace's `AGENTS.md` (`content`, made in `place`), taken: its own part (see
/// `conduct::own_of`) goes on a card to every head, if it differs from the file's. When it changed the default part too,
/// which is Polybius's and never taken, the agent is told so (see `default_edits_told`), whether anything was put to the
/// heads or not: else its edits there would only disappear.
async fn offer_workspaces(state: &AppState, place: &crate::approvals::Place, content: &str) {
    let told = {
        let one = crate::approvals::PROPOSALS.lock().await;
        let now = match current(&state.layout) {
            Ok(now) => now,
            Err(e) => {
                tracing::error!("The workspace's {INSTRUCTIONS} could not be read: {e}");
                return;
            }
        };
        let (default, base) = parts_of(now.as_deref());
        let own = crate::conduct::own_of(content, default);
        let put = base != Some(own);
        if put {
            match crate::approvals::propose_locked(state, place, base, own, &one).await {
                Ok(id) => tracing::info!("The agent proposed a new {INSTRUCTIONS} (request {id})"),
                Err(e) => tracing::error!("The agent's proposal for {INSTRUCTIONS} could not be posted: {e}"),
            }
        }
        default_edits_told(content, default, put)
    };
    if let Some(told) = told {
        let at = (place.channel.id, place.thread_root);
        crate::work::note_for(state, at, place.agent.id, place.asker.id, &told).await;
    }
}

/// What the agent is told of its proposal `proposed` for the workspace's `AGENTS.md`, whose default part is `default`
/// (none: it follows no default), when the proposal changed that part, which Polybius keeps and never takes from a
/// proposal; `put`: whether its own part went to the heads all the same. None when it left the default part as it is.
pub fn default_edits_told(proposed: &str, default: Option<&str>, put: bool) -> Option<String> {
    if !crate::conduct::edits_default(proposed, default) {
        return None;
    }
    let shown = Path::new(crate::work::view::WORKSPACE).join(INSTRUCTIONS);
    let own = "Only the workspace's own part, below the line, is yours to propose: a rule of the default the workspace \
               wants otherwise is changed by a rule of its own that says so.";
    Some(if put {
        format!(
            "Your proposal for the workspace's {INSTRUCTIONS} changed Polybius's default rules too (above the line in {}): \
             edits to them are not taken, so only your changes to the workspace's own part were put to the heads. {own}",
            shown.display()
        )
    } else {
        format!(
            "Your proposal for the workspace's {INSTRUCTIONS} changed only Polybius's default rules (above the line in \
             {}): edits to them are not taken, so nothing was put to the heads. {own}",
            shown.display()
        )
    })
}

/// A proposal taken (`taken`, from the agent's file `file`), as text: none if there was none, or it could not be read
/// (then logged), or it is no proposal (too large, empty, not text: then said where the work was asked, `place`).
async fn taken(
    state: &AppState,
    place: &crate::approvals::Place,
    taken: Result<Option<Vec<u8>>, String>,
    file: &str,
) -> Option<String> {
    use polybius_protocol::words::words;
    let taken = match taken {
        Ok(taken) => taken?,
        Err(problem) => {
            tracing::warn!("The agent's proposal {file} could not be taken: {problem}");
            return None;
        }
    };
    let content = match String::from_utf8(taken) {
        Ok(text) if text.len() > MAX_PROPOSAL => Err(words("it is larger than 64 KB")),
        Ok(text) if text.trim().is_empty() => Err(words("it is empty")),
        Ok(text) => Ok(text),
        Err(_) => Err(words("it is not text (UTF-8)")),
    };
    match content {
        Ok(content) => Some(content),
        Err(why) => {
            let body = words("{agent} proposed a new {file}, but {why}, so it was not put to anyone.")
                .with("agent", &place.agent.display_name)
                .with("file", INSTRUCTIONS)
                .with("why", why);
            crate::ended::notice(state, &place.channel, &place.agent, place.thread_root, &body.into()).await;
            None
        }
    }
}

/// The channel whose repository is called `name`, if it is a channel (not a direct conversation) still there.
async fn channel_of_repository(state: &AppState, name: &str) -> Option<Channel> {
    let id = {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT channel_id FROM repositories WHERE name = ?1", [name]).await.ok()?;
        crate::db::RowIds::id(&rows.next().await.ok()??, 0).ok()?
    };
    let channel = crate::chat::channel_by_id(&state.db, id).await.ok()??;
    (channel.kind == polybius_protocol::ChannelKind::Channel && channel.archived_at.is_none()).then_some(channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    #[test]
    fn a_channels_proposal_is_found_by_its_repositorys_folder() {
        let data = std::env::temp_dir().join(format!("polybius-channel-proposals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let layout = Layout::within(&data);
        let proposals = layout.proposals();
        for folder in ["engine", "web-app", "sent", "Odd_Name", "elsewhere"] {
            std::fs::create_dir_all(proposals.join(folder)).unwrap();
        }
        std::fs::write(proposals.join("engine").join(INSTRUCTIONS), "Be kind.\n").unwrap();
        std::fs::write(proposals.join(INSTRUCTIONS), "Be brief.\n").unwrap();
        // (A link the agent made, to a folder of its own or anywhere, is never followed.)
        std::os::unix::fs::symlink(proposals.join("elsewhere"), proposals.join("linked")).unwrap();
        assert_eq!(crate::work::channel_proposals(&layout), ["elsewhere", "engine", "web-app"]);
        let _ = std::fs::remove_dir_all(&data);
        assert!(crate::work::channel_proposals(&layout).is_empty());
    }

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
        let layout = Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let history = || layout.instructions_history();
        let file = layout.instructions();
        // No file yet: it is made, and there is nothing to keep.
        write(&layout, None, "one\n", 1_000).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        assert!(!history().exists());
        // Replaced: the version before goes into the history, and no temporary file is left. The file is the same one
        // (as a container that shows it sees it: here, through a second name for it), with its permissions.
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let shown = data.join("shown-AGENTS.md");
        std::fs::hard_link(&file, &shown).unwrap();
        let inode = std::fs::metadata(&file).unwrap().ino();
        write(&layout, Some("one\n"), "two\n", 1_784_000_000_000).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(&shown).unwrap(), "two\n");
        assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::remove_file(&shown).unwrap();
        let kept: Vec<String> =
            std::fs::read_dir(history()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(kept, [format!("{}-{INSTRUCTIONS}", crate::backups::stamp(1_784_000_000_000))]);
        assert_eq!(std::fs::read_to_string(history().join(&kept[0])).unwrap(), "one\n");
        let left = || -> Vec<String> {
            let names = std::fs::read_dir(&data).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
            names.filter(|name| name.starts_with('.')).collect()
        };
        assert_eq!(left(), Vec::<String>::new(), "nothing is left beside it");
        // The same second again: kept under another name, never over the first. A shorter text leaves nothing of the
        // longer one.
        write(&layout, Some("two\n"), "three, longer\n", 1_784_000_000_500).unwrap();
        write(&layout, Some("three, longer\n"), "three\n", 1_784_000_000_600).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three\n");
        assert_eq!(std::fs::read_dir(history()).unwrap().count(), 3);
        assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode);
        assert_eq!(left(), Vec::<String>::new());
        // Proposed on a version that is no longer there: nothing is written.
        assert_eq!(write(&layout, Some("two\n"), "four\n", 1_784_000_001_000), Err(Unwritten::Changed));
        assert_eq!(write(&layout, None, "four\n", 1_784_000_001_000), Err(Unwritten::Changed));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three\n");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn changes_made_meanwhile_merge_with_a_proposal_unless_they_clash() {
        let base = "a\nb\nc\nd\ne\nf\n";
        // Apart: both kept.
        assert_eq!(merge(base, "a\nB\nc\nd\ne\nf\n", "a\nb\nc\nd\ne\nF\n").as_deref(), Some("a\nB\nc\nd\ne\nF\n"));
        assert_eq!(merge(base, "a\nb\nc\nd\ne\nf\ng\n", "z\na\nb\nc\nd\ne\nf\n").as_deref(), Some("z\na\nb\nc\nd\ne\nf\ng\n"));
        assert_eq!(merge(base, "a\nc\nd\ne\nf\n", "a\nb\nc\nd\ne\nf\nx\n").as_deref(), Some("a\nc\nd\ne\nf\nx\n"));
        // The same change on both sides, or none on one.
        assert_eq!(merge(base, "a\nB\nc\nd\ne\nf\n", "a\nB\nc\nd\ne\nf\n").as_deref(), Some("a\nB\nc\nd\ne\nf\n"));
        assert_eq!(merge(base, base, "x\n").as_deref(), Some("x\n"));
        assert_eq!(merge(base, "x\n", base).as_deref(), Some("x\n"));
        // The same lines, or lines next to each other, changed differently: they clash.
        assert_eq!(merge(base, "a\nX\nc\nd\ne\nf\n", "a\nY\nc\nd\ne\nf\n"), None);
        assert_eq!(merge(base, "a\nX\nc\nd\ne\nf\n", "a\nb\nY\nd\ne\nf\n"), None);
        // From no file: only if one side stays empty.
        assert_eq!(merge("", "x\n", "y\n"), None);
        assert_eq!(merge("", "", "y\n").as_deref(), Some("y\n"));
        // Theirs standing where they clash: ours kept everywhere else.
        assert_eq!(
            merge_preferring_theirs(base, "a\nX\nc\nd\ne\nF\n", "a\nY\nc\nd\ne\nf\n"),
            ("a\nY\nc\nd\ne\nF\n".to_owned(), true)
        );
        assert_eq!(merge_preferring_theirs(base, "a\nB\nc\nd\ne\nf\n", base), ("a\nB\nc\nd\ne\nf\n".to_owned(), false));
        // No file and an empty one are one to whoever writes it.
        assert!(matches!(resolve(None, Some(""), "x\n"), Ok((Applied::Made, Some(t))) if t == "x\n"));
        assert!(matches!(resolve(Some(""), None, "x\n"), Ok((Applied::Written, Some(t))) if t == "x\n"));
    }

    #[test]
    fn an_approved_proposal_is_written_or_merged_or_no_longer_applies() {
        let data = std::env::temp_dir().join(format!("polybius-instructions-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let layout = Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let file = layout.instructions();
        let read = || std::fs::read_to_string(&file).unwrap();
        assert_eq!(apply(&layout, None, "one\ntwo\nthree\n", None, 1_000), Ok(Applied::Made));
        assert_eq!(apply(&layout, Some("one\ntwo\nthree\n"), "one\n2\nthree\n", None, 2_000), Ok(Applied::Written));
        // Proposed on the version before: merged with what changed since.
        assert_eq!(apply(&layout, Some("one\ntwo\nthree\n"), "zero\none\ntwo\nthree\n", None, 3_000), Ok(Applied::Merged));
        assert_eq!(read(), "zero\none\n2\nthree\n");
        assert_eq!(std::fs::read_dir(layout.instructions_history()).unwrap().count(), 2);
        // The same change made meanwhile: nothing more to write.
        assert_eq!(apply(&layout, Some("one\ntwo\nthree\n"), "one\n2\nthree\n", None, 4_000), Ok(Applied::Merged));
        assert_eq!(std::fs::read_dir(layout.instructions_history()).unwrap().count(), 2);
        // Clashing with what changed since: nothing is written.
        assert_eq!(apply(&layout, Some("one\ntwo\nthree\n"), "one\nTWO\nthree\n", None, 5_000), Err(Unwritten::Changed));
        assert_eq!(read(), "zero\none\n2\nthree\n");
        // Gone since: nothing to merge into.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(apply(&layout, Some("one\n"), "one\ntwo\n", None, 6_000), Err(Unwritten::Changed));
        assert!(!file.exists());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn only_the_own_part_changes_and_the_default_part_stays_polybiuss() {
        use crate::conduct::{DEFAULT, MARK, compose};
        let data = std::env::temp_dir().join(format!("polybius-instructions-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let layout = Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let read = || current(&layout).unwrap();
        // Following the default, from no file: the default, then the own part.
        assert_eq!(apply(&layout, None, "# Ours\n", Some(true), 1_000), Ok(Applied::Made));
        assert_eq!(read().as_deref(), Some(compose("# Ours\n").as_str()));
        // A change of the own part, made on the own part as it was; the whole file proposed comes to the same.
        assert_eq!(apply(&layout, Some("# Ours\n"), "# Ours\n\nBe brief.\n", None, 2_000), Ok(Applied::Written));
        assert_eq!(read().as_deref(), Some(compose("# Ours\n\nBe brief.\n").as_str()));
        let whole = compose("# Ours\n\nBe brief.\nBe kind.\n");
        assert_eq!(apply(&layout, Some("# Ours\n\nBe brief.\n"), &whole, None, 3_000), Ok(Applied::Written));
        assert_eq!(read().as_deref(), Some(whole.as_str()));
        // Merged with a change of the own part made since.
        assert_eq!(apply(&layout, Some("# Ours\n\nBe brief.\n"), "# Rules\n\nBe brief.\n", None, 4_000), Ok(Applied::Merged));
        assert_eq!(read().as_deref(), Some(compose("# Rules\n\nBe brief.\nBe kind.\n").as_str()));
        // No longer following: the own part alone.
        let own = "# Rules\n\nBe brief.\nBe kind.\n";
        assert_eq!(apply(&layout, Some(own), own, Some(false), 5_000), Ok(Applied::Written));
        assert_eq!(read().as_deref(), Some(own));
        // A head who writes the default's text as its own (the settings no longer copy it there): it stays, as its own,
        // and the line never.
        let kept = format!("{DEFAULT}\n{MARK}\n{own}");
        assert_eq!(apply(&layout, Some(own), &kept, Some(false), 6_000), Ok(Applied::Written));
        assert_eq!(read().as_deref(), Some(format!("{DEFAULT}\n{own}").as_str()));
        // Following again, with no own part: an empty own part and no file are one.
        std::fs::remove_file(layout.instructions()).unwrap();
        assert_eq!(apply(&layout, Some(""), "", Some(true), 7_000), Ok(Applied::Made));
        assert_eq!(read().as_deref(), Some(compose("").as_str()));
        assert_eq!(apply(&layout, None, "Ours.\n", None, 8_000), Ok(Applied::Written));
        assert_eq!(read().as_deref(), Some(compose("Ours.\n").as_str()));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[tokio::test]
    async fn edits_to_the_default_part_are_not_taken_and_the_agent_is_told() {
        use crate::conduct::{DEFAULT, MARK, compose};
        let _cards = crate::approvals::CARDS_IN_TESTS.lock().await;
        let (state, data, users) = crate::agent_tools::tests::workspace("instructions-default-edits").await;
        let (ada, agent) = (users[0].clone(), users[3].clone());
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let place = crate::approvals::Place { channel: general, thread_root: None, asker: ada, agent: agent.clone() };
        std::fs::write(state.layout.instructions(), compose("# Ours\n")).unwrap();
        let cards = || async {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM agent_requests", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        let told = || async {
            let logged = crate::told::logged(&state, agent.id, None, None, 10).await;
            logged.into_iter().map(|notice| notice.words).collect::<Vec<_>>()
        };
        let edited = DEFAULT.replacen("Short sentences", "Long sentences", 1);
        assert_ne!(edited, DEFAULT);
        // The default part alone edited: nothing is put to the heads, and the agent is told why.
        offer_workspaces(&state, &place, &format!("{edited}\n{MARK}\n\n# Ours\n")).await;
        assert_eq!(cards().await, 0);
        let said = told().await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("changed only Polybius's default rules") && said[0].contains("nothing was put to the heads"));
        assert!(said[0].contains("edits to them are not taken"), "{}", said[0]);
        // The own part changed too: that goes to the heads, and the agent is told the rest was not taken.
        offer_workspaces(&state, &place, &format!("{edited}\n{MARK}\n\n# Ours\n\nBe brief.\n")).await;
        assert_eq!(cards().await, 1);
        let said = told().await;
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[1].contains("changed Polybius's default rules too") && said[1].contains("were put to the heads"));
        // The default part as it is (or none at all): a card if the own part changed, and nothing said.
        let before = cards().await;
        offer_workspaces(&state, &place, &compose("# Ours\n\nBe kind.\n")).await;
        offer_workspaces(&state, &place, "# Ours\n\nBe calm.\n").await;
        assert!(cards().await > before);
        assert_eq!(told().await.len(), 2);
        // A file that follows no default: a line in it is its own business, never an edit of a default part.
        assert_eq!(default_edits_told(&format!("{edited}\n{MARK}\n"), None, true), None);
        assert!(default_edits_told(&format!("{edited}\n{MARK}\n"), Some(DEFAULT), false).is_some());
        assert_eq!(default_edits_told(&format!("{}\n\n{MARK}\n# Ours\n", DEFAULT.trim()), Some(DEFAULT), true), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_change_the_server_stopped_in_the_middle_of_is_finished_at_its_next_start() {
        use std::os::unix::fs::MetadataExt as _;
        let data = std::env::temp_dir().join(format!("polybius-instructions-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let layout = Layout::within(&data);
        std::fs::create_dir_all(layout.root()).unwrap();
        let file = layout.instructions();
        // Nothing to finish: nothing changes.
        std::fs::write(&file, "the old text, long\n").unwrap();
        let inode = std::fs::metadata(&file).unwrap().ino();
        recover(&layout);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the old text, long\n");
        // Stopped while writing over the old: the new text, whole beside it, is written, in the same file.
        std::fs::write(layout.root().join(pending_name()), "new\n").unwrap();
        std::fs::write(layout.root().join(format!(".{INSTRUCTIONS}.1784000000000.tmp")), "ne").unwrap();
        std::fs::OpenOptions::new().write(true).open(&file).unwrap().write_all(b"ne").unwrap();
        recover(&layout);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\n");
        assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode);
        let left: Vec<_> = std::fs::read_dir(layout.root()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, [std::ffi::OsString::from(INSTRUCTIONS)]);
        // And with no file at all, nothing happens.
        std::fs::remove_file(&file).unwrap();
        recover(&layout);
        assert!(!file.exists());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn sessions_are_told_to_read_it_again() {
        assert_eq!(
            changed("Ada", false),
            "The workspace's AGENTS.md changed (approved by Ada): read /workspace/AGENTS.md again."
        );
        assert_eq!(
            changed("Ada", true),
            "The workspace has an AGENTS.md now (approved by Ada): it applies once your session's process starts \
             again, at /workspace/AGENTS.md."
        );
    }
}
