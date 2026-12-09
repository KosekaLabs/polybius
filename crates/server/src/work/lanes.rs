//! An agent's lanes: the local branches it keeps in a copy beside the main one (work it carries on over several
//! sessions, often each in a worktree of its own), which a new copy would lose. A resident session's own copies are
//! cloned with only the main branch and removed when it closes, a shared copy that cannot be made right is made anew,
//! and a copy whose work cannot be brought in is set aside as it is (what it holds that never came in made lanes of
//! its own first, see `keep_aside`): so before a copy goes, every local branch but the main one is kept, as a bundle,
//! with the records of its worktrees (`.git/worktrees`, as an archive), in the agent's own folder (`lanes/<channel>`,
//! outside every copy and outside its container); and a copy made anew gets them back, those it has not already, its
//! session told which.
//!
//! An agent may have several sessions at once (a conversation, its wake-ups), each with its own copy, which close at
//! different times: what one keeps never drops what another kept. A copy notes, as it is made ready, the lanes it began
//! with (`.git/polybius-lanes`); keeping its lanes then drops only those it began with and deleted, and carries over
//! every other kept before (from the earlier bundle and archive). A copy with no such note drops none.
//!
//! A copy that stays (the shared one a piece of work uses, or a session's own one taken up again) gets them too, as it
//! is made ready, and keeps its own once the work in it ends: what another session kept reaches it, and what it made
//! reaches the next. No commit is ever dropped for a name: where a lane points elsewhere in the copy than in what was
//! kept, the newer wins the name, as `fetch` moves a branch on: when one holds the other (the other is one of its
//! commits), the lane is the one that holds it, in the copy as in what is kept, whichever was kept last, and the other,
//! held by it, is dropped. Only two that went different ways keep both: the copy's under the lane's name, the other
//! beside it (`<lane>@<commit>`). A lane kept beside another and since held by it (or holding it) is folded back into
//! it the same way, each time lanes are kept or come back. A lane a worktree has out is moved on only when its files can
//! follow: when they are the newer commit's already (it was made in that worktree, through another session's copy,
//! which every container shows at the same path), only its index is moved (as `git reset --mixed`); when they are the
//! older commit's, untouched, the newer is checked out in it (as `git checkout`); a worktree whose folder is gone has
//! only its index moved. A worktree with changes of its own (or one Polybius cannot see, outside the agent's home, or
//! one with something in the way of the newer commit's files, an untracked file where it puts one) keeps the lane where
//! it is, and the newer commit is kept beside it (`<lane>@<commit>`), its session told: never is a newer commit shown
//! there as undone, for a `git commit -a` to undo it. A lane that fails to move on for any other reason is kept the same
//! way (what was done undone, and logged): what fails never stops a copy's lanes from being kept. A worktree's files are
//! only ever read against indexes of Polybius's own, never its real index, which the agent's own git may hold.
//!
//! The worktrees themselves live where the agent made them (its home, say), which outlives its sessions; their records
//! name them, and the copy, by the paths its container shows, which every session's container shows alike, so they hold
//! again once put back. Everything here runs in the chores' container, as the copies' other git commands do: Polybius
//! never reads a copy's files itself.

use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use polybius_protocol::User;

use super::{Copy, copy_git, in_folder, real_folders, system_program};
use crate::AppState;

/// What each copy made anew got back, by its path, until its session is told (see `told`).
static CAME_BACK: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// Each copy set aside, by its path, until the copy made in its place gets its lanes back (see `keep_aside`, `restore`).
static SET_ASIDE: LazyLock<Mutex<HashMap<PathBuf, Aside>>> = LazyLock::new(Default::default);

/// What each copy made anew in place of one set aside is told of it, by its path, once its lanes came back, until its
/// session is told (see `restore`, `told`).
static ASIDE_SAID: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// A copy set aside: why, and what it held that never came in, each lane made of it with what it holds in words (see
/// `keep_aside`). Noted once the copy is set aside (`set_aside`), its session is told once the copy made in its place
/// has them, or that it has not (see `said_aside`).
pub(super) struct Aside {
    channel: String,
    main: String,
    problem: String,
    /// Each lane made: its full name, its commit, what it holds in words.
    lanes: Vec<(String, String, String)>,
    /// What could not be kept as a lane, in words.
    lost: Vec<String>,
}

impl Aside {
    /// A copy whose folder holds files but no git repository, set aside as it is (see `prepare_in`).
    pub(super) fn no_repository(copy: &Copy) -> Self {
        Self {
            channel: copy.channel.name.clone(),
            main: copy.main.clone(),
            problem: "its folder held no git repository any more".to_owned(),
            lanes: Vec::new(),
            lost: vec!["what its folder held".to_owned()],
        }
    }

    /// A sound copy that could not be put back on its channel's main branch, and whose lanes could not be kept for the
    /// copy made in its place: set aside as it is, all it held with it (see `prepare_in`).
    pub(super) fn unkept(copy: &Copy, problem: &str) -> Self {
        Self {
            channel: copy.channel.name.clone(),
            main: copy.main.clone(),
            problem: format!("it could not be put back on the main branch, nor its other branches kept ({problem})"),
            lanes: Vec::new(),
            lost: vec!["your other local branches and your worktrees' records".to_owned()],
        }
    }

    /// Why it was set aside, in words.
    pub(super) fn problem(&self) -> &str {
        &self.problem
    }

    /// The lanes made of it (full names).
    #[cfg(test)]
    pub(super) fn lanes(&self) -> Vec<String> {
        self.lanes.iter().map(|(lane, _, _)| lane.clone()).collect()
    }

    /// Whether a lane kept for the channel, `head` at `commit`, is one made of this copy, under its own name or the one
    /// beside it (should another copy set aside in the same second have taken its name, see `beside`): said with it
    /// (see `said_aside`), never again as a lane that came back.
    fn made(&self, head: &str, commit: &str) -> bool {
        self.lanes.iter().any(|(lane, made, _)| made == commit && (head == lane || head == beside(lane, made)))
    }
}

/// Notes a copy set aside (its lanes made, see `keep_aside`), for the copy made in its place to tell its session.
pub(super) fn set_aside(copy: &Copy, aside: Aside) {
    SET_ASIDE.lock().unwrap_or_else(PoisonError::into_inner).insert(copy.path.clone(), aside);
}

/// Each folder of kept lanes, held while they are kept or given back: two of the agent's sessions ending at once (a
/// session closing, a piece of work ending) never write over each other's.
static HELD: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

/// Holds a folder of kept lanes (see `HELD`).
async fn hold(folder: &FsPath) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut all = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, lock| Arc::strong_count(lock) > 1);
        all.entry(folder.to_owned()).or_default().clone()
    };
    lock.lock_owned().await
}

/// Where the agent's lanes in `copy`'s channel are kept.
fn folder(state: &AppState, copy: &Copy) -> PathBuf {
    state.layout.agent().join("lanes").join(copy.channel.id.to_string())
}

/// A path as the commands are given it.
fn text(path: &FsPath) -> String {
    path.to_string_lossy().into_owned()
}

/// The local branches of a copy, by their full names.
async fn branches(state: &AppState, copy: &Copy) -> Result<Vec<String>, String> {
    let listed = copy_git(state, &copy.path, None, &["for-each-ref", "--format=%(refname)", "refs/heads"], &[]).await?;
    Ok(listed.lines().map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned).collect())
}

/// Whether a copy has worktrees' records. (Not known, an error: never taken for none, which would lose them.)
async fn has_worktrees(state: &AppState, copy: &Copy) -> Result<bool, String> {
    let sh = system_program("sh");
    let said = in_folder(state, &copy.path, None, &[&sh, "-c", "test -d .git/worktrees && echo yes || true"], &[]).await?;
    Ok(said.trim() == "yes")
}

/// The names of a copy's worktrees' records (`.git/worktrees/<name>`). (Not known, an error, as `has_worktrees`.)
async fn worktree_names(state: &AppState, copy: &Copy) -> Result<Vec<String>, String> {
    let sh = system_program("sh");
    let listed = in_folder(state, &copy.path, None, &[&sh, "-c", "ls -1 .git/worktrees 2>/dev/null || true"], &[]).await?;
    Ok(listed.lines().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect())
}

/// The heads of a bundle of kept lanes: each local branch's full name, with its commit (never the main branch).
async fn bundle_heads(state: &AppState, copy: &Copy, bundle: &str) -> Result<Vec<(String, String)>, String> {
    let main = format!("refs/heads/{}", copy.main);
    let heads = copy_git(state, &copy.path, None, &["bundle", "list-heads", bundle], &[]).await?;
    Ok(heads
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(commit, head)| (head.trim().to_owned(), commit.trim().to_owned()))
        .filter(|(head, _)| *head != main && head.starts_with("refs/heads/"))
        .collect())
}

/// The commit a copy's branch (full name) is at, if it has it.
async fn commit_of(state: &AppState, copy: &Copy, head: &str) -> Option<String> {
    let at = format!("{head}^{{commit}}");
    let said = copy_git(state, &copy.path, None, &["rev-parse", "--verify", "--quiet", &at], &[]).await.ok()?;
    Some(said.trim().to_owned()).filter(|c| !c.is_empty())
}

/// Whether, in a copy, the commit `older` is `newer` or one before it.
async fn holds(state: &AppState, copy: &Copy, newer: &str, older: &str) -> bool {
    copy_git(state, &copy.path, None, &["merge-base", "--is-ancestor", older, newer], &[]).await.is_ok()
}

/// The name a lane's other commit is kept under, beside it: `<lane>@<commit>` (its first eight characters).
fn beside(head: &str, commit: &str) -> String {
    format!("{head}@{}", commit.get(..8).unwrap_or(commit))
}

/// The lane a name kept beside another is for, and its commit's first characters (`<lane>@<commit>`, see `beside`).
fn kept_beside(head: &str) -> Option<(&str, &str)> {
    let (lane, commit) = head.rsplit_once('@')?;
    (lane.len() > "refs/heads/".len() && commit.len() == 8 && commit.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some((lane, commit))
}

/// The names of a copy's worktrees that have the branch `head` (full name) out. (Not known, an error: a lane never
/// moves on under a worktree not seen.)
async fn worktrees_on(state: &AppState, copy: &Copy, head: &str) -> Result<Vec<String>, String> {
    let sh = system_program("sh");
    let script = "for n in $(ls -1 .git/worktrees 2>/dev/null); do \
        [ \"$(cat \".git/worktrees/$n/HEAD\" 2>/dev/null)\" = \"ref: $1\" ] && echo \"$n\"; done; true";
    let said = in_folder(state, &copy.path, None, &[&sh, "-c", script, "sh", head], &[]).await?;
    Ok(said.lines().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect())
}

/// Where a worktree is on the server, from where its record says it is in the agent's containers (`gitdir`, its `.git`
/// there): in the agent's home (`home`, as its containers show it), the only place of the agent's own that outlives its
/// sessions. None elsewhere.
fn worktree_on_server(state: &AppState, home: &FsPath, gitdir: &str) -> Option<PathBuf> {
    let dot_git = FsPath::new(gitdir.trim());
    let shown = dot_git.parent().filter(|_| dot_git.file_name() == Some(".git".as_ref()))?;
    let inside = shown.strip_prefix(home).ok()?;
    let fine = inside.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    fine.then(|| state.layout.agent_home().join(inside))
}

/// How a worktree's files stand, for its lane to move on from `from` to `to` (see `worktree_stands`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stands {
    /// They are `to`'s already: only its index follows.
    AtNewer,
    /// They are `from`'s, untouched: `to` is checked out in it (where it is on the server).
    AtOlder(PathBuf),
    /// Its folder is gone: only its index follows.
    Gone,
    /// It has changes of its own, or cannot be seen: the lane stays.
    Apart,
}

/// How the worktree `name` of a copy, which has a lane out, stands for that lane to move on from `from` to `to`. Its
/// files are read against indexes of Polybius's own (one read from `to`, then a copy of the worktree's), never its real
/// index, which the agent's own git may hold at that moment (`index.lock`).
async fn worktree_stands(state: &AppState, copy: &Copy, home: &FsPath, name: &str, from: &str, to: &str) -> Stands {
    let sh = system_program("sh");
    let gitdir = in_folder(state, &copy.path, None, &[&sh, "-c", "cat \".git/worktrees/$1/gitdir\"", "sh", name], &[]).await;
    let Some(tree) = gitdir.ok().and_then(|g| worktree_on_server(state, home, &g)) else { return Stands::Apart };
    // (Its files against an index read from `to`, then against a copy of its own index, which must be `from`'s.)
    let script = r#"git="$1"; dir="$2"; tree="$3"; from="$4"; to="$5"
[ -d "$tree" ] || { echo gone; exit 0; }
g() { "$git" -c core.hooksPath=/dev/null -c core.fsmonitor=false -c maintenance.auto=false -c gc.auto=0 --git-dir="$dir" --work-tree="$tree" "$@"; }
GIT_INDEX_FILE="$PWD/$dir/polybius-index.$$"; export GIT_INDEX_FILE
trap 'rm -f "$GIT_INDEX_FILE"' EXIT
g read-tree "$to" && { g update-index -q --refresh >/dev/null 2>&1; g diff-files --quiet; } && { echo newer; exit 0; }
cp "$dir/index" "$GIT_INDEX_FILE" 2>/dev/null || { echo apart; exit 0; }
g update-index -q --refresh >/dev/null 2>&1
g diff-index --cached --quiet "$from" -- && g diff-files --quiet && { echo older; exit 0; }
echo apart"#;
    let (git, dir, shown) = (system_program("git"), format!(".git/worktrees/{name}"), text(&tree));
    let said = in_folder(state, &copy.path, None, &[&sh, "-c", script, "sh", &git, &dir, &shown, from, to], &[]).await;
    match said.as_deref().map(str::trim) {
        Ok("newer") => Stands::AtNewer,
        Ok("older") => Stands::AtOlder(tree),
        Ok("gone") => Stands::Gone,
        _ => Stands::Apart,
    }
}

/// Moves the worktree `name` of a copy, which has a lane out, from the commit `from` to `to` as it stands (see
/// `Stands`): `to` checked out in it, or only its index moved. (`dry`: only tried, nothing changed.)
async fn follow(state: &AppState, copy: &Copy, name: &str, stands: &Stands, from: &str, to: &str, dry: bool) -> Result<(), String> {
    let git_dir = format!(".git/worktrees/{name}");
    let mut args = vec!["--git-dir", git_dir.as_str()];
    let tree;
    if let Stands::AtOlder(at) = stands {
        tree = text(at);
        args.extend(["--work-tree", tree.as_str(), "read-tree", "-m", "-u"]);
        if dry {
            args.push("-n");
        }
        args.extend([from, to]);
    } else if dry {
        return Ok(());
    } else {
        args.extend(["read-tree", to]);
    }
    copy_git(state, &copy.path, None, &args, &[]).await.map(|_| ())
}

/// Moves a copy's lane `head` (full name) on from `from` to `to`, a commit after it the copy has, with each worktree that
/// has it out, if their files can follow (see the module's words; `home`: the agent's home in its containers). Answers
/// whether it moved: not when such a worktree has changes of its own, cannot be seen, or has something in the way of
/// the newer commit's files (an untracked file where it puts one, say), nor when a step fails (logged, and what was done
/// undone): the lane then stays where it is, and the caller keeps the newer commit beside it. Never does it stop the
/// keeping of the lanes.
async fn move_on(state: &AppState, copy: &Copy, home: &FsPath, head: &str, to: &str, from: &str) -> bool {
    match try_move_on(state, copy, home, head, to, from).await {
        Ok(moved) => moved,
        Err(problem) => {
            tracing::warn!("The agent's lane {head} in channel {} could not move on: {problem}", copy.channel.id);
            false
        }
    }
}

async fn try_move_on(state: &AppState, copy: &Copy, home: &FsPath, head: &str, to: &str, from: &str) -> Result<bool, String> {
    let mut worktrees = Vec::new();
    for name in worktrees_on(state, copy, head).await? {
        let stands = worktree_stands(state, copy, home, &name, from, to).await;
        if stands == Stands::Apart {
            return Ok(false);
        }
        worktrees.push((name, stands));
    }
    // Each checkout tried first, changing nothing: what would stop one keeps the lane where it is.
    for (name, stands) in &worktrees {
        if follow(state, copy, name, stands, from, to, true).await.is_err() {
            return Ok(false);
        }
    }
    // The lane first (only from `from`: not if it moved meanwhile), then its worktrees: never is a worktree at `to`
    // while its lane is still at `from`. Should a worktree fail to follow, those moved go back, and the lane with them.
    let message = "polybius: the lane's newer commit";
    copy_git(state, &copy.path, None, &["update-ref", "-m", message, head, to, from], &[]).await?;
    for (at, (name, stands)) in worktrees.iter().enumerate() {
        let Err(problem) = follow(state, copy, name, stands, from, to, false).await else { continue };
        for (name, stands) in worktrees[..at].iter().rev() {
            if let Err(again) = follow(state, copy, name, stands, to, from, false).await {
                tracing::warn!("The agent's worktree {name} in channel {} could not go back to {from}: {again}", copy.channel.id);
            }
        }
        let back = "polybius: the lane back, its worktree not moved";
        if let Err(again) = copy_git(state, &copy.path, None, &["update-ref", "-m", back, head, from, to], &[]).await {
            tracing::warn!("The agent's lane {head} in channel {} could not go back to {from}: {again}", copy.channel.id);
        }
        return Err(format!("its worktree {name} could not follow: {problem}"));
    }
    Ok(true)
}

/// Folds each lane kept beside another (`<lane>@<commit>`) back into it once one holds the other: dropped if the lane
/// holds it, else the lane moved on to it, then dropped (see `move_on`); two that went different ways stay apart, and so
/// does one a worktree keeps from moving on. What fails stays apart too (logged): folding never stops the keeping.
/// Answers what it folded, as `<lane> (moved on to <commit>)` for a lane moved on.
async fn fold_beside(state: &AppState, copy: &Copy, home: &FsPath) -> Vec<String> {
    let mut moved = Vec::new();
    let heads = match branches(state, copy).await {
        Ok(heads) => heads,
        Err(problem) => {
            tracing::warn!("The agent's lanes in channel {} could not be folded: {problem}", copy.channel.id);
            return moved;
        }
    };
    for head in heads {
        let Some((lane, _)) = kept_beside(&head) else { continue };
        let (Some(other), Some(here)) = (commit_of(state, copy, &head).await, commit_of(state, copy, lane).await) else {
            continue;
        };
        if !holds(state, copy, &here, &other).await {
            if !holds(state, copy, &other, &here).await || !move_on(state, copy, home, lane, &other, &here).await {
                continue;
            }
            let name = lane.trim_start_matches("refs/heads/");
            moved.push(format!("{name} (moved on to {})", other.get(..8).unwrap_or(&other)));
        }
        if let Err(problem) = copy_git(state, &copy.path, None, &["update-ref", "-d", &head, &other], &[]).await {
            tracing::warn!("The agent's lane {head} in channel {} could not be folded: {problem}", copy.channel.id);
        }
    }
    moved
}

/// A lane's commit from a bundle into a copy, under the name `to` (`git fetch`: it moves an existing branch only on to
/// a commit after it, and never one a worktree has out).
async fn take(state: &AppState, copy: &Copy, bundle: &str, head: &str, to: &str) -> Result<String, String> {
    let spec = format!("{head}:{to}");
    copy_git(state, &copy.path, None, &["fetch", "--quiet", "--no-tags", bundle, &spec], &[]).await
}

/// A lane's commits from a bundle into a copy, under no name (to compare them with its own).
async fn objects(state: &AppState, copy: &Copy, bundle: &str, head: &str) -> Result<String, String> {
    copy_git(state, &copy.path, None, &["fetch", "--quiet", "--no-tags", bundle, head], &[]).await
}

/// The worktrees' records an archive of them holds that a copy has not: their names.
async fn records_missing(state: &AppState, copy: &Copy, records: &FsPath, began: &[String]) -> Result<Vec<String>, String> {
    let tar = system_program("tar");
    let listed = in_folder(state, &copy.path, None, &[&tar, "-tf", &text(records)], &[]).await?;
    let here = worktree_names(state, copy).await?;
    let mut missing: Vec<String> = Vec::new();
    for name in listed.lines().filter_map(|l| l.strip_prefix("worktrees/")).filter_map(|l| l.split('/').next()) {
        let deleted = began.iter().any(|b| b.strip_prefix("worktree ") == Some(name));
        if name.is_empty() || deleted || here.iter().any(|n| n == name) || missing.iter().any(|n| n == name) {
            continue;
        }
        missing.push(name.to_owned());
    }
    Ok(missing)
}

/// Puts the records `names` from an archive of them into a copy.
async fn put_records(state: &AppState, copy: &Copy, records: &FsPath, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let (tar, records) = (system_program("tar"), text(records));
    let mut args = vec![tar.as_str(), "-C", ".git", "-xf", records.as_str()];
    let entries: Vec<String> = names.iter().map(|n| format!("worktrees/{n}")).collect();
    args.extend(entries.iter().map(String::as_str));
    in_folder(state, &copy.path, None, &args, &[]).await.map(|_| ())
}

/// Where a copy's worktrees named `names` are, as their records say.
async fn worktree_paths(state: &AppState, copy: &Copy, names: &[String]) -> Vec<String> {
    let mut args =
        vec![system_program("sh"), "-c".into(), "for n; do cat \".git/worktrees/$n/gitdir\" 2>/dev/null; done".into()];
    args.push("sh".into());
    args.extend(names.iter().cloned());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let said = in_folder(state, &copy.path, None, &args, &[]).await.unwrap_or_default();
    said.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| l.trim_end_matches("/.git").to_owned()).collect()
}

/// Where a copy notes the lanes it began with (see `began`).
const BEGAN: &str = ".git/polybius-lanes";

/// Notes the lanes `copy` begins with, as it is made ready (those that came back included): those it no longer has once
/// it goes were deleted in it, and are kept no more (see `keep`). Lines `branch <ref> <commit>` and `worktree <name>`.
pub(super) async fn began(state: &AppState, copy: &Copy) {
    if !copy.writable {
        return;
    }
    let main = format!("refs/heads/{}", copy.main);
    let format = "--format=%(refname) %(objectname)";
    let branches = match copy_git(state, &copy.path, None, &["for-each-ref", format, "refs/heads"], &[]).await {
        Ok(branches) => branches,
        Err(problem) => {
            // (No note rather than an old one, which would be taken for this copy's: with none, nothing is dropped.)
            tracing::warn!("The agent's lanes in channel {} could not be noted: {problem}", copy.channel.id);
            let _ = in_folder(state, &copy.path, None, &[&system_program("rm"), "-f", "--", BEGAN], &[]).await;
            return;
        }
    };
    // (Worktrees not known are noted as none it began with: their records are then never taken for deleted.)
    let worktrees = worktree_names(state, copy).await.unwrap_or_else(|problem| {
        tracing::warn!("The agent's worktrees in channel {} could not be noted: {problem}", copy.channel.id);
        Vec::new()
    });
    let branches = branches.lines().map(str::trim).filter(|l| !l.is_empty() && l.split(' ').next() != Some(main.as_str()));
    let lines = branches.map(|l| format!("branch {l}")).chain(worktrees.into_iter().map(|n| format!("worktree {n}")));
    let mut args = vec![system_program("sh"), "-c".into(), format!("printf '%s\\n' \"$@\" > {BEGAN}"), "sh".into()];
    args.extend(lines);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(problem) = in_folder(state, &copy.path, None, &args, &[]).await {
        tracing::warn!("The agent's lanes in channel {} could not be noted: {problem}", copy.channel.id);
    }
}

/// What a copy noted it began with (see `began`): none if it noted nothing.
async fn began_with(state: &AppState, copy: &Copy) -> Option<Vec<String>> {
    let sh = system_program("sh");
    let script = format!("test -f {BEGAN} && echo noted && cat {BEGAN} || true");
    let said = in_folder(state, &copy.path, None, &[&sh, "-c", &script], &[]).await.ok()?;
    let mut lines = said.lines();
    (lines.next() == Some("noted")).then(|| lines.map(str::to_owned).collect())
}

/// Keeps the lanes of `copy`, which is about to go (its session closes, or it is made anew): its local branches but the
/// main one, and its worktrees' records, in place of those kept before. With none, nothing is kept.
pub(super) async fn keep(state: &AppState, me: &User, copy: &Copy) -> Result<(), String> {
    if !copy.writable {
        return Ok(());
    }
    let home = super::view::home(&state.layout, &me.username);
    try_keep(state, copy, &home).await
}

/// Keeps the main branch's own commits of a copy about to be put back on its channel's main branch (see `prepare_in`)
/// when they never came in, which happens only when what it had out was another branch: on a branch of their own in
/// the copy, `<main>-kept-<when>`, its session told (see `told`), unless another of its branches holds them already.
/// What could not be kept, or told, leaves the copy as it is: an error.
pub(super) async fn keep_main(state: &AppState, copy: &Copy, repo: &FsPath, at: i64) -> Result<(), String> {
    // (A copy whose work never comes in has nothing of its own to keep: its lanes are not kept either, see `keep`.)
    if !copy.writable {
        return Ok(());
    }
    let main = format!("refs/heads/{}", copy.main);
    let Some(tip) = commit_of(state, copy, &main).await else { return Ok(()) };
    if super::in_channel(state, copy, repo, &tip).await? {
        return Ok(());
    }
    let format = "--format=%(refname)";
    let holding = copy_git(state, &copy.path, None, &["for-each-ref", format, "--contains", &tip, "refs/heads"], &[]).await?;
    if holding.lines().map(str::trim).any(|name| !name.is_empty() && name != main) {
        return Ok(());
    }
    let when = crate::db::utc(at).replace(':', "").replace(' ', "-");
    let wanted = format!("{main}-kept-{when}");
    let mut lane = wanted.clone();
    for n in 2..100 {
        if commit_of(state, copy, &lane).await.is_none() {
            break;
        }
        lane = format!("{wanted}-{n}");
    }
    let message = "polybius: the main branch's own commits, kept";
    copy_git(state, &copy.path, None, &["update-ref", "-m", message, &lane, &tip, ""], &[]).await?;
    let short = lane.trim_start_matches("refs/heads/");
    let said = format!(
        "Your commits on {main_name} in #{channel} had not come in (you had another branch out), so before your copy was \
         put back on the channel's {main_name}, they were kept on the branch {short}: merge it into {main_name} or carry \
         on from it.",
        main_name = copy.main,
        channel = copy.channel.name
    );
    tracing::info!("The agent's own commits on the main branch of channel {} were kept on {short}", copy.channel.id);
    let mut all = ASIDE_SAID.lock().unwrap_or_else(PoisonError::into_inner);
    all.entry(copy.path.clone()).and_modify(|before| *before = format!("{before}\n{said}")).or_insert(said);
    Ok(())
}

/// Keeps the lanes of a copy being set aside (see `keep`): what could not be kept is said with it (see `said_aside`).
pub(super) async fn keep_with(state: &AppState, me: &User, copy: &Copy, aside: &mut Aside) {
    if !copy.writable {
        return;
    }
    let home = super::view::home(&state.layout, &me.username);
    if let Err(problem) = try_keep(state, copy, &home).await {
        tracing::warn!("The lanes of the agent's copy of channel {} set aside could not be kept: {problem}", copy.channel.id);
        aside.lost.push("your other local branches and your worktrees' records".to_owned());
    }
}

async fn try_keep(state: &AppState, copy: &Copy, home: &FsPath) -> Result<(), String> {
    let main = format!("refs/heads/{}", copy.main);
    let folder = folder(state, copy);
    let _held = hold(&folder).await;
    let (bundle, records) = (folder.join("lanes.bundle"), folder.join("worktrees.tar"));
    // What was kept before, from the agent's other sessions too, is carried over: all but what this copy began with and
    // no longer has (deleted in it), and what it has (its own wins; another commit of the same lane is kept beside it,
    // unless its own holds it).
    let began = began_with(state, copy).await.unwrap_or_default();
    let mut lanes: Vec<String> = branches(state, copy).await?.into_iter().filter(|b| *b != main).collect();
    if bundle.is_file() {
        let bundle_text = text(&bundle);
        for (head, commit) in bundle_heads(state, copy, &bundle_text).await? {
            // (Deleted only as it began with it: a later commit of it another session kept stays.)
            let deleted = began.iter().any(|b| *b == format!("branch {head} {commit}"));
            if deleted {
                continue;
            }
            let Some(here) = commit_of(state, copy, &head).await else {
                take(state, copy, &bundle_text, &head, &head).await?;
                lanes.push(head);
                continue;
            };
            if here == commit {
                continue;
            }
            objects(state, copy, &bundle_text, &head).await?;
            if holds(state, copy, &here, &commit).await {
                continue;
            }
            // What was kept came after the copy's (made in another session): the newer wins the name, unless a worktree
            // that has it out keeps it (then the newer is kept beside it).
            if holds(state, copy, &commit, &here).await && move_on(state, copy, home, &head, &commit, &here).await {
                continue;
            }
            let other = beside(&head, &commit);
            if commit_of(state, copy, &other).await.is_some() {
                continue;
            }
            take(state, copy, &bundle_text, &head, &other).await?;
            tracing::info!("The agent's lane {head} in channel {} went elsewhere in two sessions: both kept", copy.channel.id);
            lanes.push(other);
        }
    }
    if records.is_file() {
        let carried = records_missing(state, copy, &records, &began).await?;
        put_records(state, copy, &records, &carried).await?;
    }
    // (What is folded is no longer kept apart: the lanes are read again after it.)
    fold_beside(state, copy, home).await;
    let lanes: Vec<String> = branches(state, copy).await?.into_iter().filter(|b| *b != main).collect();
    let worktrees = has_worktrees(state, copy).await?;
    if lanes.is_empty() && !worktrees {
        if folder.exists() {
            std::fs::remove_dir_all(&folder).map_err(|e| format!("could not empty {}: {e}", folder.display()))?;
        }
        return Ok(());
    }
    real_folders(state.layout.root(), &folder)?;
    let rm = system_program("rm");
    in_folder(state, &copy.path, None, &[&rm, "-f", "--", &text(&bundle), &text(&records)], &[]).await?;
    if !lanes.is_empty() {
        let bundle_text = text(&bundle);
        let mut args = vec!["bundle", "create", "--quiet", bundle_text.as_str()];
        args.extend(lanes.iter().map(String::as_str));
        copy_git(state, &copy.path, None, &args, &[]).await?;
    }
    if worktrees {
        let tar = system_program("tar");
        in_folder(state, &copy.path, None, &[&tar, "-C", ".git", "-cf", &text(&records), "worktrees"], &[]).await?;
    }
    tracing::info!("The agent's {} lane(s) in channel {} are kept", lanes.len(), copy.channel.id);
    Ok(())
}

/// Gives a copy the lanes kept for its channel, as it is made ready (made anew, or one that stays): each branch it has
/// not (never the main one), each worktree's records it has not, and another commit of a lane it has, moved on to or
/// kept beside it. What came back is kept for its session to be told (see `told`).
pub(super) async fn restore(state: &AppState, me: &User, copy: &Copy) {
    // (The lanes of a copy set aside in its place are said with it, once: see `said_aside`.)
    let aside = SET_ASIDE.lock().unwrap_or_else(PoisonError::into_inner).remove(&copy.path);
    if !copy.writable {
        return;
    }
    let home = super::view::home(&state.layout, &me.username);
    let restored = match try_restore(state, copy, &home, aside.as_ref()).await {
        Ok(Some(said)) => {
            CAME_BACK.lock().unwrap_or_else(PoisonError::into_inner).insert(copy.path.clone(), said);
            true
        }
        Ok(None) => true,
        Err(problem) => {
            tracing::warn!("The agent's lanes in channel {} could not come back: {problem}", copy.channel.id);
            false
        }
    };
    // (Said only now, of the lanes it has: what did not come back is said so.)
    if let Some(aside) = aside {
        let said = said_aside(state, copy, aside, restored).await;
        // (Beside what an earlier setting aside of it said, should its session not have been told yet.)
        let mut all = ASIDE_SAID.lock().unwrap_or_else(PoisonError::into_inner);
        all.entry(copy.path.clone()).and_modify(|before| *before = format!("{before}\n{said}")).or_insert(said);
    }
}

async fn try_restore(state: &AppState, copy: &Copy, home: &FsPath, aside: Option<&Aside>) -> Result<Option<String>, String> {
    let folder = folder(state, copy);
    let _held = hold(&folder).await;
    let (bundle, records) = (folder.join("lanes.bundle"), folder.join("worktrees.tar"));
    let (has_bundle, has_records) = (bundle.is_file(), records.is_file());
    if !has_bundle && !has_records {
        return Ok(None);
    }
    let mut came = Vec::new();
    if has_bundle {
        let bundle_text = text(&bundle);
        for (head, commit) in bundle_heads(state, copy, &bundle_text).await? {
            let name = head.trim_start_matches("refs/heads/").to_owned();
            let Some(here) = commit_of(state, copy, &head).await else {
                take(state, copy, &bundle_text, &head, &head).await?;
                if !aside.is_some_and(|aside| aside.made(&head, &commit)) {
                    came.push(name);
                }
                continue;
            };
            if here == commit {
                continue;
            }
            objects(state, copy, &bundle_text, &head).await?;
            if holds(state, copy, &here, &commit).await {
                continue;
            }
            // Moved on to what was kept, if that came after it here and a worktree that has it out lets it; else kept
            // beside it.
            let newer = holds(state, copy, &commit, &here).await;
            if newer && move_on(state, copy, home, &head, &commit, &here).await {
                came.push(format!("{name} (moved on to {})", commit.get(..8).unwrap_or(&commit)));
                continue;
            }
            let other = beside(&head, &commit);
            if commit_of(state, copy, &other).await.is_none() {
                take(state, copy, &bundle_text, &head, &other).await?;
                if aside.is_some_and(|aside| aside.made(&head, &commit)) {
                    continue;
                }
                let other = other.trim_start_matches("refs/heads/");
                came.push(if newer {
                    format!("{other} (a newer commit of {name}, which stays where it is: a worktree of yours has it out, and its files could not follow: changes of its own, or a file in the way)")
                } else {
                    format!("{other} (where {name} is in another of your sessions)")
                });
            }
        }
    }
    let mut worktrees = Vec::new();
    if has_records {
        let missing = records_missing(state, copy, &records, &[]).await?;
        put_records(state, copy, &records, &missing).await?;
        worktrees = worktree_paths(state, copy, &missing).await;
    }
    // (After the worktrees' records, so that a lane moved on moves the index of the worktree that has it out.)
    // What was folded is said once, as moved on, and a name kept beside that was folded away is not said at all.
    let moved = fold_beside(state, copy, home).await;
    let left = branches(state, copy).await?;
    came.retain(|said| {
        let name = said.split(' ').next().unwrap_or(said);
        let head = format!("refs/heads/{name}");
        let folded_away = kept_beside(&head).is_some() && !left.contains(&head);
        let said_again = moved.iter().any(|m| m.split(' ').next() == Some(name));
        !folded_away && !said_again
    });
    came.extend(moved);
    if came.is_empty() && worktrees.is_empty() {
        return Ok(None);
    }
    let mut said = format!("Your lanes in #{} came back from your earlier sessions:", copy.channel.name);
    if !came.is_empty() {
        said.push_str(&format!(" the branches {}", came.join(", ")));
    }
    if !worktrees.is_empty() {
        if !came.is_empty() {
            said.push(';');
        }
        said.push_str(&format!(" the records of the worktrees {}", worktrees.join(", ")));
    }
    said.push_str(". (Polybius keeps every local branch of your copies, and their worktrees' records, for your next session.)");
    tracing::info!("{} lane(s) of the agent's came back in channel {}", came.len(), copy.channel.id);
    Ok(Some(said))
}

/// Keeps what a copy about to be set aside holds that its channel has not, as lanes of its own, so that it comes back
/// into the copy made in its place (see `keep`, `restore`): its main branch, when it has commits that never came in,
/// under `<main>-set-aside-<when>`, with what it left uncommitted committed on top when the main branch is checked out
/// (else on the commit it has out, under `set-aside-<when>`). What it left uncommitted is committed through an index of
/// Polybius's own, so the copy set aside keeps its own index and files as they were. A commit already on such a lane is
/// not kept again (a copy set aside again, its first setting aside cut short). What fails is logged, and never stops
/// the copy from being set aside, nor what else it holds from being kept; the new copy's session is told where its
/// work went, and what could not be kept, once the copy is set aside (see `set_aside`, `restore`, `told`).
pub(super) async fn keep_aside(state: &AppState, me: &User, copy: &Copy, repo: &FsPath, at: i64, problem: &str) -> Aside {
    let aside = |lanes, lost| Aside {
        channel: copy.channel.name.clone(),
        main: copy.main.clone(),
        problem: problem.to_owned(),
        lanes,
        lost,
    };
    if !copy.writable {
        return aside(Vec::new(), Vec::new());
    }
    let (lanes, lost) = match try_keep_aside(state, me, copy, repo, at).await {
        Ok(kept) => kept,
        Err(trouble) => {
            tracing::warn!("What the agent's copy of channel {} held could not be kept as a lane: {trouble}", copy.channel.id);
            (Vec::new(), vec!["what your copy held that never came in".to_owned()])
        }
    };
    aside(lanes, lost)
}

/// The lanes to make of a copy about to be set aside, made, each with what it holds in words, and what could not be
/// kept, in words (see `keep_aside`).
async fn try_keep_aside(
    state: &AppState,
    me: &User,
    copy: &Copy,
    repo: &FsPath,
    at: i64,
) -> Result<(Vec<(String, String, String)>, Vec<String>), String> {
    let main = format!("refs/heads/{}", copy.main);
    let when = crate::db::utc(at).replace(':', "").replace(' ', "-");
    // (None on a branch with no commit yet: then nothing left uncommitted can be committed on it, and its main branch
    // is kept all the same.)
    let head = copy_git(state, &copy.path, None, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], &[]).await;
    let head = head.ok().map(|head| head.trim().to_owned()).filter(|head| !head.is_empty());
    let checked_out = copy_git(state, &copy.path, None, &["symbolic-ref", "--quiet", "HEAD"], &[]).await.ok();
    let checked_out = checked_out.as_deref().map(str::trim);
    let (on_main, on_a_branch) = (checked_out == Some(main.as_str()), checked_out.is_some());
    let main_at = commit_of(state, copy, &main).await;
    let mut lost = Vec::new();
    // What was left uncommitted, committed on the commit the copy has out (an index of Polybius's own, its own
    // untouched). If it cannot be, it stays only in the copy set aside, and the rest is kept all the same.
    let out = match &head {
        Some(head) => match commit_left(state, me, copy, head).await {
            Ok(out) => out,
            Err(trouble) => {
                tracing::warn!(
                    "What the agent left uncommitted in its copy of channel {} could not be committed: {trouble}",
                    copy.channel.id
                );
                lost.push(trouble.what);
                None
            }
        },
        None => {
            let status = copy_git(state, &copy.path, None, &["status", "--porcelain"], &[]).await;
            if !status.is_ok_and(|status| status.trim().is_empty()) {
                lost.push("what you had left uncommitted, on a branch with no commit yet".to_owned());
            }
            None
        }
    };
    let left = out.is_some();
    let out = out.or_else(|| head.clone());
    let came_in = async |commit: &str| super::in_channel(state, copy, repo, commit).await.unwrap_or(false);
    // Its main branch, when it holds commits that never came in (as they came in, signed, if they did), or what was left
    // uncommitted on it.
    let mut wanted: Vec<(String, String, String)> = Vec::new();
    let main_lane = format!("{main}-set-aside-{when}");
    if on_main && let Some(head) = &head {
        let new_commits = !came_in(head).await;
        let what = match (new_commits, left) {
            (true, true) => Some(format!(
                "your commits on {} that had not come in, with what you had left uncommitted on top",
                copy.main
            )),
            (true, false) => Some(format!("your commits on {} that had not come in", copy.main)),
            (false, true) => Some(format!("what you had left uncommitted, on {}", copy.main)),
            (false, false) => None,
        };
        if let Some((what, out)) = what.zip(out.clone()) {
            wanted.push((main_lane, out, what));
        }
    } else if !on_main
        && let Some(tip) = main_at.clone()
        && !came_in(&tip).await
    {
        wanted.push((main_lane, tip, format!("your commits on {} that had not come in", copy.main)));
    }
    // The commit it had out, if not its main branch nor another of its branches (those are lanes already), or with what
    // it left uncommitted on top. (Its main branch's very commit, out on no branch, is that lane already.)
    if !on_main
        && let Some(out) = out
        && (left || !on_a_branch)
        && (left || main_at.as_deref() != Some(out.as_str()))
        && !came_in(&out).await
    {
        let what = if left {
            "what you had left uncommitted, on the commit you had out".to_owned()
        } else {
            "the commit you had out, on no branch".to_owned()
        };
        wanted.push((format!("refs/heads/set-aside-{when}"), out, what));
    }
    // (What a lane of this kind holds already is not kept again: the same commit, or the same files on the same commit,
    // what was left uncommitted committed again.)
    // (Each as its name, its commit, then its files and parents: none for a root commit, two or more for a merge.)
    let format = "--format=%(refname) %(objectname) %(tree) %(parent)";
    let listed = copy_git(state, &copy.path, None, &["for-each-ref", format, "refs/heads"], &[]).await?;
    let ours = |name: &str| name.starts_with("refs/heads/set-aside-") || name.starts_with(&format!("{main}-set-aside-"));
    let kept: Vec<(&str, &str, &str)> = listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, ' ');
            let (name, commit, shape) = (fields.next()?, fields.next()?, fields.next()?.trim());
            ours(name).then_some((name, commit, shape))
        })
        .collect();
    let mut made = Vec::new();
    for (lane, tip, what) in wanted {
        let shape = copy_git(state, &copy.path, None, &["log", "-1", "--format=%T %P", &tip], &[]).await;
        let shape = shape.map(|shape| shape.trim().to_owned()).unwrap_or_default();
        let same = |(_, commit, kept): &&(&str, &str, &str)| *commit == tip || (!shape.is_empty() && *kept == shape);
        if let Some((there, commit, _)) = kept.iter().find(same) {
            made.push(((*there).to_owned(), (*commit).to_owned(), what));
            continue;
        }
        // (A name of its own, should a copy set aside in the same second have taken it; made only if no such branch is
        // there: never one moved.)
        let mut name = lane.clone();
        for n in 2..100 {
            if commit_of(state, copy, &name).await.is_none() {
                break;
            }
            name = format!("{lane}-{n}");
        }
        let lane = name;
        let message = "polybius: what a copy set aside held";
        match copy_git(state, &copy.path, None, &["update-ref", "-m", message, &lane, &tip, ""], &[]).await {
            Ok(_) => made.push((lane, tip, what)),
            Err(trouble) => {
                let channel = copy.channel.id;
                tracing::warn!("A lane of the agent's copy of channel {channel} set aside could not be made: {trouble}");
                lost.push(what);
            }
        }
    }
    Ok((made, lost))
}

/// Why what a copy left uncommitted could not be kept, and what was lost, in words.
struct NotLeft {
    what: String,
    why: String,
}

impl std::fmt::Display for NotLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// What a copy left uncommitted, committed on `head` through an index of Polybius's own (the copy's own untouched), if
/// it left anything.
async fn commit_left(state: &AppState, me: &User, copy: &Copy, head: &str) -> Result<Option<String>, NotLeft> {
    let status = copy_git(state, &copy.path, None, &["status", "--porcelain"], &[]).await;
    let status = status.map_err(|why| NotLeft { what: "anything you had left uncommitted".to_owned(), why })?;
    if status.is_empty() {
        return Ok(None);
    }
    let lost = |why: String| NotLeft { what: "what you had left uncommitted".to_owned(), why };
    let identity = super::Identity::of(me, &state.public_origin);
    let message = format!("chore: what {} left uncommitted in a copy set aside", me.display_name);
    let script = r#"git="$1"; tip="$2"; message="$3"
g() { "$git" -c core.hooksPath=/dev/null -c core.fsmonitor=false -c maintenance.auto=false -c gc.auto=0 "$@"; }
GIT_INDEX_FILE="$PWD/.git/polybius-aside-index.$$"; export GIT_INDEX_FILE
trap 'rm -f "$GIT_INDEX_FILE"' EXIT
cp .git/index "$GIT_INDEX_FILE" 2>/dev/null || g read-tree "$tip" || exit 1
g add --all >/dev/null || exit 1
tree=$(g write-tree) || exit 1
g commit-tree "$tree" -p "$tip" -m "$message""#;
    let (sh, git) = (system_program("sh"), system_program("git"));
    let args = [sh.as_str(), "-c", script, "sh", git.as_str(), head, message.as_str()];
    let made = in_folder(state, &copy.path, None, &args, &identity.making(&identity)).await.map_err(lost)?;
    let made = made.trim().to_owned();
    if !super::is_object_id(&made) {
        return Err(lost(format!("what was left uncommitted could not be committed: {made}")));
    }
    Ok(Some(made))
}

/// What the session of the copy made in place of one set aside is told of it: where its work went, the lanes the copy
/// has (see `restore`), and what could not be kept.
async fn said_aside(state: &AppState, copy: &Copy, aside: Aside, restored: bool) -> String {
    let Aside { channel, main, problem, lanes, mut lost } = aside;
    let (mut held, mut later) = (Vec::new(), Vec::new());
    for (lane, commit, what) in lanes {
        // (The branch that holds that commit, as it is or moved on from it: the lane, or, should another copy set aside
        // in the same second have taken its name in the lanes kept, the name it came back under beside it, see `beside`.)
        let mut holding = None;
        for name in [lane.clone(), beside(&lane, &commit)] {
            if let Some(tip) = commit_of(state, copy, &name).await
                && holds(state, copy, &tip, &commit).await
            {
                holding = Some(name);
                break;
            }
        }
        if let Some(name) = holding {
            held.push(format!("the branch {} holds {what}", name.trim_start_matches("refs/heads/")));
        } else if restored {
            lost.push(what);
        } else {
            // (Kept with its lanes, it comes back with them, the next time this copy is made ready.)
            later.push(format!("the branch {} with {what}", lane.trim_start_matches("refs/heads/")));
        }
    }
    let mut said = format!(
        "Your copy of #{channel} held work that could not be brought in ({problem}), so it was set aside, as it was, and \
         a new copy made in its place."
    );
    if !held.is_empty() {
        let them = if held.len() > 1 { "them" } else { "it" };
        said.push_str(&format!(" In your new copy, {}: merge {them} into {main} or carry on from {them}.", held.join("; ")));
    }
    if !later.is_empty() {
        let (it, them) = if later.len() > 1 { ("they", "them") } else { ("it", "it") };
        said.push_str(&format!(
            " {} could not be given back to your new copy yet: kept with your lanes, {it} come{} back with {them} the next \
             time your copy is made ready.",
            capitalized(&later.join(" and ")),
            if later.len() > 1 { "" } else { "s" }
        ));
    }
    if !lost.is_empty() {
        let (are, them) = if lost.len() > 1 { ("they are", "them") } else { ("it is", "it") };
        said.push_str(&format!(
            " {} could not be kept for your new copy: {are} only in the copy set aside, on the server, where an admin can reach \
             {them}.",
            capitalized(&lost.join(" and "))
        ));
    }
    if held.is_empty() && later.is_empty() && lost.is_empty() {
        said.push_str(" Its main branch held nothing that had not come in already, and nothing was left uncommitted.");
    }
    said
}

/// Words with their first letter a capital.
fn capitalized(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// What the session working in `copies` is told of them, if anything: a copy set aside in their place (see
/// `keep_aside`), and the lanes that came back into them (taken: told once).
#[cfg(test)]
pub(super) fn told(copies: &[Copy]) -> Option<String> {
    let mut telling = telling(copies);
    let words = telling.words();
    telling.given();
    words
}

/// What a session is to be told of its copies' lanes (see `told`), taken from what is kept for it until it is given
/// (`given`): dropped before, as when its process could not start, it is kept again, to be told the next time.
pub(super) struct Telling {
    /// What is said of each copy, by its path: what was said of it set aside, then what came back into it.
    said: Vec<(PathBuf, Option<String>, Option<String>)>,
    given: bool,
}

impl Telling {
    /// What it says, in words, if anything.
    pub(super) fn words(&self) -> Option<String> {
        let said: Vec<&str> = self.said.iter().flat_map(|(_, aside, came)| [aside, came]).flatten().map(String::as_str).collect();
        (!said.is_empty()).then(|| said.join("\n"))
    }

    /// It was given to the session: it is kept no more.
    pub(super) fn given(&mut self) {
        self.given = true;
    }
}

impl Drop for Telling {
    fn drop(&mut self) {
        if self.given {
            return;
        }
        let mut aside = ASIDE_SAID.lock().unwrap_or_else(PoisonError::into_inner);
        let mut came = CAME_BACK.lock().unwrap_or_else(PoisonError::into_inner);
        for (path, was_aside, was_came) in self.said.drain(..) {
            // (Before what was kept of it since.)
            if let Some(said) = was_aside {
                aside.entry(path.clone()).and_modify(|since| *since = format!("{said}\n{since}")).or_insert(said);
            }
            if let Some(said) = was_came {
                came.entry(path).and_modify(|since| *since = format!("{said}\n{since}")).or_insert(said);
            }
        }
    }
}

/// Takes what a session is to be told of its copies' lanes (see `Telling`).
pub(super) fn telling(copies: &[Copy]) -> Telling {
    let mut aside = ASIDE_SAID.lock().unwrap_or_else(PoisonError::into_inner);
    let mut came = CAME_BACK.lock().unwrap_or_else(PoisonError::into_inner);
    let said = copies.iter().map(|c| (c.path.clone(), aside.remove(&c.path), came.remove(&c.path))).collect();
    Telling { said, given: false }
}
