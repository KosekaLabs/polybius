//! The agent's shared branches, kept beside its main branch: a design branch (`design/<name>`) holds another version of
//! a project (a new look, a new feature) for the team to try or review before it is merged; a candidate branch
//! (`candidate/<name>`) holds a change on its way to going live, for its checks (a project's CI, on the published copy)
//! to run on before it is merged. The agent makes one in its copy as a local branch (from the main branch as it came
//! in), commits there, and goes back to the main branch; as its work comes in, each such branch comes into the
//! channel's repository onto the branch of the same name: made there the first time, then moved forward only (never
//! forced: a branch that moved elsewhere meanwhile is left as it is, and the agent told so). Its commits are checked and
//! signed as those that come onto the main branch are (see `authorship` and `signed`); commits held for a head's
//! decision wait on a branch of their own, as any. The main branch never takes a shared branch's commits but through a
//! merge someone asks for (a pull request), or the agent makes once a candidate's checks passed.

use std::path::Path as FsPath;

use polybius_protocol::{
    User,
    words::{Words, counted, words},
};

use super::{Copy, Landing, SOMEONE_EARLIER, authorship, copy_git, in_folder, signed, system_program};
use crate::{
    AppState,
    repos::{Identity, is_object_id},
};

/// What a shared branch's name starts with: a design branch's, a candidate branch's.
pub(super) const PREFIXES: [&str; 2] = ["design/", "candidate/"];
/// The longest name a shared branch may have, after its prefix.
const LONGEST: usize = 48;

/// Whether `name` (after the prefix) may name a shared branch that comes in: letters, digits, `-`, `_` and `.` (never
/// first, never two in a row), not too long. A branch whose name is not one stays in the copy.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= LONGEST
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The shared branches in a copy, with the commit each is at: `design/<name>` or `candidate/<name>`, its name a valid
/// one.
async fn designs_in(state: &AppState, copy: &Copy) -> Vec<(String, String)> {
    let mut args = vec!["for-each-ref".to_owned(), "--format=%(refname:strip=2) %(objectname)".to_owned()];
    args.extend(PREFIXES.iter().map(|prefix| format!("refs/heads/{prefix}")));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let listed = copy_git(state, &copy.path, None, &args, &[]).await.unwrap_or_default();
    branches_in(&listed)
}

/// The shared branches `git for-each-ref` listed (`design/<name> <commit>` a line), those with a valid name.
fn branches_in(listed: &str) -> Vec<(String, String)> {
    listed
        .lines()
        .filter_map(|line| {
            let (branch, commit) = line.trim().split_once(' ')?;
            let name = PREFIXES.iter().find_map(|prefix| branch.strip_prefix(prefix))?;
            (valid_name(name) && is_object_id(commit)).then(|| (branch.to_owned(), commit.to_owned()))
        })
        .collect()
}

/// Whether the copy has a shared branch checked out (`HEAD` names a `design/` or a `candidate/` branch): then its main
/// branch's commits are its main branch's, not `HEAD`'s.
pub(super) async fn on_a_design(state: &AppState, copy: &Copy) -> bool {
    copy_git(state, &copy.path, None, &["symbolic-ref", "--quiet", "HEAD"], &[]).await.is_ok_and(|head| {
        head.trim().strip_prefix("refs/heads/").is_some_and(|branch| PREFIXES.iter().any(|p| branch.starts_with(p)))
    })
}

/// Brings each shared branch of the copy in (see the top): what it said of each that came in or could not.
pub(super) async fn bring_in(state: &AppState, copy: &Copy, me: &User, asker: Option<&User>) -> Vec<Words> {
    let mut said = Vec::new();
    for (branch, tip) in designs_in(state, copy).await {
        match bring_in_one(state, copy, me, asker, &branch, &tip).await {
            Ok(Some(words)) => said.push(words),
            Ok(None) => {}
            Err(problem) => {
                tracing::warn!("The agent's {branch} in channel {} could not come in: {problem}", copy.channel.id);
                said.push(
                    words("{agent}'s {branch} could not come into #{channel} ({problem}).")
                        .with("agent", &me.display_name)
                        .with("branch", &branch)
                        .with("channel", &copy.channel.name)
                        .with("problem", problem),
                );
            }
        }
    }
    said
}

/// Brings one shared branch in, at `tip` in the copy. Answers what it said, if anything came in.
async fn bring_in_one(
    state: &AppState,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    branch: &str,
    tip: &str,
) -> Result<Option<Words>, String> {
    let channel = &copy.channel;
    let repo = state.git.path_of(channel.id);
    let full = format!("refs/heads/{branch}");
    // Nothing new when the channel's branch has it already (as it came in, signed).
    let came_in = signed::translate(state, channel.id, tip).await;
    let theirs = state.git.refs(&repo).await.map_err(|e| e.to_string())?.get(&full).map(|(_, commit)| commit.clone());
    if let Some(theirs) = &theirs
        && (*theirs == came_in || state.git.contains(&repo, &came_in, theirs).await == Some(true))
    {
        if *theirs == came_in {
            level(state, copy, &repo, branch, tip, theirs).await;
        }
        return Ok(None);
    }
    // Its commits leave the container as a bundle, as the main branch's do (see `bring_in_as`).
    static BUNDLES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
    let outgoing = state.layout.outgoing(BUNDLES.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let outgoing_text = outgoing.to_string_lossy().into_owned();
    in_folder(state, &copy.path, None, &[&system_program("rm"), "-f", "--", &outgoing_text], &[]).await?;
    let not_base = format!("^{}", copy.base);
    let bundled =
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, &full, &not_base], &[]).await;
    if bundled.is_err() {
        copy_git(state, &copy.path, None, &["bundle", "create", "--quiet", &outgoing_text, &full], &[]).await?;
    }
    if !std::fs::symlink_metadata(&outgoing).is_ok_and(|m| m.is_file()) {
        return Err("the bundle of the commits is not where it should be".into());
    }
    let lock = state.git.push_lock(channel.id);
    let _held = lock.lock().await;
    let before = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
    let theirs = before.get(&full).map(|(_, commit)| commit.clone());
    let incoming = "refs/polybius/agent-incoming-shared";
    let fetched = state
        .git
        .run(&repo, &["fetch", "--quiet", "--no-tags", &outgoing_text, &format!("+{full}:{incoming}")], None, 4096)
        .await
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&outgoing);
    let result = match fetched {
        Ok(ran) if ran.ok => land(state, &repo, copy, me, asker, branch, tip, theirs.as_deref()).await,
        Ok(ran) => Err(format!("git fetch failed: {}", ran.stderr.trim())),
        Err(problem) => Err(problem),
    };
    let _ = state.git.run(&repo, &["update-ref", "-d", incoming], None, 1024).await;
    let (said, now) = result?;
    if let Some(now) = &now {
        crate::announce::said_in_channel(state, me, channel.id, &channel.name, &repo, &before).await;
        level(state, copy, &repo, branch, tip, now).await;
    }
    Ok(Some(said))
}

/// Moves the channel's branch to the agent's commits (fetched), once their authorship is checked and they are signed:
/// made, or moved forward from `theirs`. Answers what it said, and the branch's commit if it moved.
#[allow(clippy::too_many_arguments)]
async fn land(
    state: &AppState,
    repo: &FsPath,
    copy: &Copy,
    me: &User,
    asker: Option<&User>,
    branch: &str,
    tip: &str,
    theirs: Option<&str>,
) -> Result<(Words, Option<String>), String> {
    let identity = Identity::of(me, &state.public_origin);
    let asked_by = asker.map_or_else(|| SOMEONE_EARLIER.to_owned(), |a| a.display_name.clone());
    if let Some(hold) = authorship::check(state, repo, copy, me, tip).await? {
        let held = authorship::hold(state, repo, copy, me, &asked_by, &identity, tip, Landing::Branch("kept"), hold).await?;
        return Ok((held.said, None));
    }
    let mut people = if copy.in_their_name { copy.askers.clone() } else { Vec::new() };
    people.extend(copy.asked_for.as_ref().map(|u| u.id));
    let signed_tip = match signed::signer(state, me, people).await {
        Some(signer) => signed::sign_new(state, repo, copy.channel.id, &signer, tip).await.unwrap_or_else(|problem| {
            tracing::error!("The agent's {branch} in channel {} comes in unsigned: {problem}", copy.channel.id);
            tip.to_owned()
        }),
        None => tip.to_owned(),
    };
    let place = format!("#{}", copy.channel.name);
    // Forward only: from where the channel's branch is (or made, if it is not there).
    if let Some(theirs) = theirs
        && state.git.contains(repo, theirs, &signed_tip).await != Some(true)
    {
        return Ok((
            words("{agent}'s {branch} did not come into {place}: the branch there moved meanwhile, elsewhere. Make {branch} build on it, and it comes in.")
                .with("agent", &me.display_name)
                .with("branch", branch)
                .with("place", &place),
            None,
        ));
    }
    let zero = "0".repeat(signed_tip.len());
    let full = format!("refs/heads/{branch}");
    let moved = state
        .git
        .run_as(repo, &["update-ref", &full, &signed_tip, theirs.unwrap_or(&zero)], None, 1024, Some(&identity))
        .await
        .map_err(|e| e.to_string())?;
    if !moved.ok {
        return Err(format!("{branch} moved meanwhile: {}", moved.stderr.trim()));
    }
    let range = match theirs {
        Some(theirs) => format!("{theirs}..{signed_tip}"),
        None => format!("{}..{signed_tip}", signed::translate(state, copy.channel.id, &copy.base).await),
    };
    let commits = state
        .git
        .run(repo, &["rev-list", "--count", &range], None, 64)
        .await
        .ok()
        .and_then(|r| r.text().trim().parse::<u64>().ok())
        .unwrap_or(0);
    let said = counted(
        commits,
        "{agent}'s {n} commit went onto {branch} in {place}.",
        "{agent}'s {n} commits went onto {branch} in {place}.",
    )
    .with("agent", &me.display_name)
    .with("branch", branch)
    .with("place", &place);
    Ok((said, Some(signed_tip)))
}

/// Brings the copy's shared branch level with what it became in the channel (`now`, the same files, signed): the
/// copy takes it, and its branch moves there if it is still at `was`.
async fn level(state: &AppState, copy: &Copy, repo: &FsPath, branch: &str, was: &str, now: &str) {
    if was == now {
        return;
    }
    let fetched =
        copy_git(state, &copy.path, Some(repo), &["fetch", "--quiet", "--no-tags", &repo.to_string_lossy(), now], &[]).await;
    let moved = match fetched {
        Ok(_) => {
            copy_git(state, &copy.path, None, &["update-ref", &format!("refs/heads/{branch}"), now, was], &[]).await.map(|_| ())
        }
        Err(problem) => Err(problem),
    };
    if let Err(problem) = moved {
        tracing::debug!("The agent's {branch} in channel {} stays where it was: {problem}", copy.channel.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_are_design_branches() {
        for name in ["sidebar", "floating-sidebar", "v2_look", "a.b", "X1"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", ".hidden", "a..b", "a/b", "a b", "é", "x\"", &"a".repeat(LONGEST + 1)] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn only_design_branches_with_a_plain_name_come_in() {
        let a = "a".repeat(40);
        let listed = format!("design/sidebar {a}\ndesign/a b {a}\ndesign/.x {a}\ndesign/ok nothing\n");
        assert_eq!(branches_in(&listed), [("design/sidebar".to_owned(), a.clone())]);
        assert!(branches_in("").is_empty());
    }

    #[test]
    fn candidate_branches_come_in_as_design_branches_do() {
        let a = "a".repeat(40);
        let listed = format!("candidate/round-7 {a}\ncandidate/a/b {a}\nwip/x {a}\ndesign/look {a}\n");
        assert_eq!(
            branches_in(&listed),
            [("candidate/round-7".to_owned(), a.clone()), ("design/look".to_owned(), a.clone())]
        );
    }
}
