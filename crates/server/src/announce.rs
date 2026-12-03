//! What a change to a hosted repository says in its channel: the branches and tags it moved, and the commits it
//! brought. These commit notices are posted as from the party who wrote the commits (told by the address on them, as
//! the profile's calendar tells it), each author's commits in a notice of their own, in order; a change with no
//! commit, or commits by no party of the conversation, is said as from whoever made it (a commit from the web, a
//! merge, a resolution, the agent's work). The agents read them as text.

use std::path::Path as FsPath;

use polybius_protocol::{CommitSummary, Id, Push, RefUpdate, User};

use crate::{AppState, contributions::Authors, repos::Refs};

/// How many branches and tags one message names (the rest are counted).
const MAX_REFS: usize = 50;

/// Says in the channel what a change to the repository moved (its refs as they were `before`), as whoever made it, points
/// the repository's `HEAD` at a branch that exists, marks merged the pull requests the change merged, and tells each
/// agent whose branch the change took onto the main branch, or deleted (see `work::unmerged::after_change`).
pub async fn said_in_channel(state: &AppState, user: &User, channel_id: Id, name: &str, path: &FsPath, before: &Refs) {
    let Ok(after) = state.git.refs(path).await else { return };
    // A channel's repository is the channel: it goes by the name people see (the one given, if it cannot be read).
    let channel_name =
        crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten().map(|c| c.shown_name().to_owned());
    let name = channel_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(name);
    let mut changed: Vec<&String> =
        before.keys().chain(after.keys()).filter(|r| before.get(*r).map(|v| &v.0) != after.get(*r).map(|v| &v.0)).collect();
    changed.sort_by_key(|r| (r.starts_with("refs/tags/"), (*r).clone()));
    changed.dedup();
    if changed.is_empty() {
        return;
    }
    let more = changed.len().saturating_sub(MAX_REFS);
    changed.truncate(MAX_REFS);
    let mut known: Vec<String> = before.values().map(|(_, commit)| commit.clone()).collect();
    known.sort();
    known.dedup();
    let authors = Authors::load(state).await;
    let mut refs = Vec::new();
    for full in changed {
        let tag = full.starts_with("refs/tags/");
        let short = full.strip_prefix("refs/heads/").or_else(|| full.strip_prefix("refs/tags/")).unwrap_or(full);
        let was = before.get(full).map(|(_, commit)| commit.clone());
        let now = after.get(full).map(|(_, commit)| commit.clone());
        let (mut commits, total) = match &now {
            Some(tip) if !tag => {
                let (listed, total) = state.git.new_commits(path, tip, &known).await;
                (authors.name(listed), total)
            }
            _ => (Vec::new(), 0),
        };
        // What an agent brings in it made, for whom it names: committed by them when Polybius signed it for them (see
        // `signing`), it is said as made with the agent all the same.
        if user.is_agent {
            for commit in commits.iter_mut().filter(|c| c.committer.is_none() && c.author_id != Some(user.id)) {
                commit.committer = Some(user.display_name.clone());
                commit.committer_id = Some(user.id);
            }
        }
        let forced = match (&was, &now) {
            // (Not said to be forced when git cannot tell.)
            (Some(was), Some(now)) if !tag => state.git.is_ancestor(path, was, now).await.is_ok_and(|ancestor| !ancestor),
            _ => false,
        };
        refs.push(RefUpdate { name: short.to_owned(), tag, before: was, after: now, forced, commits, total });
    }
    let more = i64::try_from(more).unwrap_or(i64::MAX);
    let push = Push { repository: name.to_owned(), refs, more, merged: None, made_by: Some(user.id) };
    post(state, channel_id, user, push).await;
    state.git.settle_head(path, &after).await;
    crate::pulls::settle_after_push(state, user, channel_id, path, before, &after).await;
    crate::work::unmerged::after_change(state, channel_id, user).await;
}

/// Says a change in its channel: each author's commits in a notice of their own, in order, as from them when they are
/// a party of the conversation, else as from `made_by` (who made the change), as is all that holds no commit. Each
/// notice keeps who made the change: told as from someone else (the agent's work in their name), it is new to them
/// too (`Message::is_own`).
pub async fn post(state: &AppState, channel_id: Id, made_by: &User, push: Push) {
    let push = Push { made_by: Some(made_by.id), ..push };
    // (A branch the channel publishes moved: its publication follows, once changes settle.)
    let moved: Vec<String> = push.refs.iter().filter(|u| !u.tag && u.after.is_some()).map(|u| u.name.clone()).collect();
    crate::mirror::moved(state, channel_id, &moved).await;
    let channel_found = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
    let members = channel_found.as_ref().map(|c| c.members.clone()).unwrap_or_default();
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let poster = |commit: &CommitSummary| commit.author_id.filter(|id| members.contains(id)).unwrap_or(made_by.id);
    for (by, push) in by_author(push, made_by.id, poster) {
        let who = users.iter().find(|u| u.id == by).unwrap_or(made_by);
        if let Some(channel) = &channel_found {
            let entry = crate::logbook::Entry::new(crate::logbook::kind::COMMITS, &who.display_name, describe(&push));
            crate::logbook::write(state, &crate::logbook::Book::of(channel), entry).await;
        }
        if let Err(e) = crate::chat::post_push(state, channel_id, who, &describe(&push), &push).await {
            tracing::warn!("A change to {} could not be said in its channel: {e}", push.repository);
        }
    }
}

/// A change split into its notices, each with whom it is posted as (`poster` of each commit; `made_by` for a change
/// holding none). Each branch's commits are split, oldest first, into runs by one poster, each run told as the branch
/// moving from where the run before left it; branches and tags without commits go with the notice of the one poster
/// of all the commits when there is one, else as from `made_by`; neighbouring parts by one poster make one notice.
fn by_author(push: Push, made_by: Id, poster: impl Fn(&CommitSummary) -> Id) -> Vec<(Id, Push)> {
    let Push { repository, refs, more, merged, made_by: changed_by } = push;
    let mut posters: Vec<Id> = refs.iter().flat_map(|u| u.commits.iter().map(&poster)).collect();
    crate::ids::each_once(&mut posters);
    let alone = match posters[..] {
        [one] => one,
        _ => made_by,
    };
    let mut parts: Vec<(Id, RefUpdate)> = Vec::new();
    for update in refs {
        if update.commits.is_empty() {
            parts.push((alone, update));
            continue;
        }
        // Oldest first: the commits listed are the newest; any older ones only counted go with the first run.
        let mut runs: Vec<(Id, Vec<CommitSummary>)> = Vec::new();
        for commit in update.commits.iter().rev() {
            let by = poster(commit);
            match runs.last_mut() {
                Some((last, run)) if *last == by => run.push(commit.clone()),
                _ => runs.push((by, vec![commit.clone()])),
            }
        }
        let unlisted = (update.total - update.commits.len() as i64).max(0);
        let count = runs.len();
        let mut from = update.before.clone();
        for (index, (by, mut run)) in runs.into_iter().enumerate() {
            let last = index + 1 == count;
            let tip = run.last().map(|c| c.id.clone());
            let total = run.len() as i64 + if index == 0 { unlisted } else { 0 };
            run.reverse();
            parts.push((
                by,
                RefUpdate {
                    name: update.name.clone(),
                    tag: update.tag,
                    before: from.clone(),
                    after: if last { update.after.clone() } else { tip.clone() },
                    forced: update.forced && index == 0,
                    commits: run,
                    total,
                },
            ));
            from = tip;
        }
    }
    let notice = |refs: Vec<RefUpdate>| Push {
        repository: repository.clone(),
        refs,
        more: 0,
        merged: merged.clone(),
        made_by: changed_by,
    };
    let mut notices: Vec<(Id, Push)> = Vec::new();
    for (by, update) in parts {
        match notices.last_mut() {
            Some((last, push)) if *last == by => push.refs.push(update),
            _ => notices.push((by, notice(vec![update]))),
        }
    }
    if notices.is_empty() {
        notices.push((made_by, notice(Vec::new())));
    }
    if let Some((_, push)) = notices.last_mut() {
        push.more = more;
    }
    notices
}

fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// Who a commit is by, in words: its author, and its committer when another (`Ada, with Claude`: the agent's work,
/// for whoever asked).
fn by(commit: &CommitSummary) -> String {
    match &commit.committer {
        Some(committer) => format!("{}, with {committer}", commit.author),
        None => commit.author.clone(),
    }
}

/// A push in words, as the message's text (what the agents read).
pub fn describe(push: &Push) -> String {
    let mut lines = Vec::new();
    for update in &push.refs {
        let commits = |n: i64| {
            if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") }
        };
        if let Some(pull) = &push.merged {
            lines.push(format!(
                "Merged pull request #{}: {} into {} in {}:",
                pull.number, pull.title, update.name, push.repository
            ));
            for commit in &update.commits {
                lines.push(format!("- {} {} ({})", short(&commit.id), commit.summary, by(commit)));
            }
            continue;
        }
        let line = match (&update.before, &update.after, update.tag) {
            (_, None, true) => format!("Deleted the tag {} in {}.", update.name, push.repository),
            (_, None, false) => {
                format!("Deleted the branch {} in {}.", update.name, push.repository)
            }
            (_, Some(at), true) => format!("Tagged {} at {} in {}.", update.name, short(at), push.repository),
            (None, Some(_), false) if update.total == 0 => {
                format!("Created the branch {} in {}.", update.name, push.repository)
            }
            (None, Some(_), false) => {
                format!("Created the branch {} in {} with {}:", update.name, push.repository, commits(update.total))
            }
            (Some(_), Some(at), false) if update.forced && update.total == 0 => {
                format!("Force-pushed {} in {} back to {}.", update.name, push.repository, short(at))
            }
            (Some(_), Some(at), false) if update.total == 0 => {
                format!("Moved {} in {} to {}.", update.name, push.repository, short(at))
            }
            (Some(_), Some(_), false) => format!(
                "{} {} to {} in {}:",
                if update.forced { "Force-pushed" } else { "Pushed" },
                commits(update.total),
                update.name,
                push.repository
            ),
        };
        lines.push(line);
        for commit in &update.commits {
            lines.push(format!("- {} {} ({})", short(&commit.id), commit.summary, by(commit)));
        }
        if update.total > update.commits.len() as i64 {
            lines.push(format!("- and {} more", update.total - update.commits.len() as i64));
        }
    }
    if push.more > 0 {
        lines.push(format!("And {} more branches and tags.", push.more));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::u;

    #[test]
    fn a_commit_made_for_someone_names_both() {
        let commit = |id: &str, summary: &str, committer: Option<&str>| CommitSummary {
            id: id.repeat(40),
            summary: summary.into(),
            author: "Ada".into(),
            time: 0,
            committer: committer.map(str::to_owned),
            author_id: None,
            committer_id: None,
        };
        let update = RefUpdate {
            name: "dev".into(),
            tag: false,
            before: Some("c".repeat(40)),
            after: Some("a".repeat(40)),
            forced: false,
            commits: vec![commit("a", "feat: the engine", Some("Claude")), commit("b", "docs: the notes", None)],
            total: 2,
        };
        let push = Push { repository: "engine".into(), refs: vec![update], more: 0, merged: None, made_by: None };
        assert_eq!(
            describe(&push),
            "Pushed 2 commits to dev in engine:\n- aaaaaaa feat: the engine (Ada, with Claude)\n- bbbbbbb docs: the notes (Ada)"
        );
    }

    /// A commit by the party `by` (none: by no party), newest listed first as git lists them.
    fn by(id: char, by: Option<Id>) -> CommitSummary {
        CommitSummary {
            id: id.to_string().repeat(40),
            summary: format!("commit {id}"),
            author: "Someone".into(),
            time: 0,
            committer: None,
            author_id: by,
            committer_id: None,
        }
    }

    fn branch(before: Option<char>, after: char, commits: Vec<CommitSummary>, total: i64) -> RefUpdate {
        RefUpdate {
            name: "dev".into(),
            tag: false,
            before: before.map(|c| c.to_string().repeat(40)),
            after: Some(after.to_string().repeat(40)),
            forced: false,
            commits,
            total,
        }
    }

    fn split(refs: Vec<RefUpdate>, made_by: Id) -> Vec<(Id, Push)> {
        let push = Push { repository: "engine".into(), refs, more: 3, merged: None, made_by: Some(made_by) };
        by_author(push, made_by, |c| c.author_id.unwrap_or(made_by))
    }

    #[test]
    fn one_author_s_commits_make_one_notice_as_theirs() {
        let notices = split(vec![branch(Some('0'), 'b', vec![by('b', Some(u(1))), by('a', Some(u(1)))], 2)], u(9));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, u(1));
        assert_eq!(notices[0].1.refs[0].total, 2);
        assert_eq!(notices[0].1.more, 3);
        // By no party: as from whoever made the change, as before.
        let notices = split(vec![branch(Some('0'), 'b', vec![by('b', None), by('a', None)], 2)], u(9));
        assert_eq!(notices.iter().map(|n| n.0).collect::<Vec<_>>(), [u(9)]);
        // No commit at all (a tag, a branch deleted): as from whoever made it.
        let tag = RefUpdate { tag: true, ..branch(None, 't', Vec::new(), 0) };
        assert_eq!(split(vec![tag], u(9)).iter().map(|n| n.0).collect::<Vec<_>>(), [u(9)]);
    }

    #[test]
    fn each_author_has_their_own_notices_in_order() {
        // Oldest first: a and b by 1, c by 2, d by 1 (git lists the newest first), and two older ones only counted.
        let commits = vec![by('d', Some(u(1))), by('c', Some(u(2))), by('b', Some(u(1))), by('a', Some(u(1)))];
        let notices = split(vec![branch(Some('0'), 'd', commits, 6)], u(9));
        assert_eq!(notices.iter().map(|n| n.0).collect::<Vec<_>>(), [u(1), u(2), u(1)]);
        let refs: Vec<&RefUpdate> = notices.iter().map(|n| &n.1.refs[0]).collect();
        // Each run moves the branch from where the one before left it.
        let id = |c: char| Some(c.to_string().repeat(40));
        assert_eq!((refs[0].before.clone(), refs[0].after.clone()), (id('0'), id('b')));
        assert_eq!((refs[1].before.clone(), refs[1].after.clone()), (id('b'), id('c')));
        assert_eq!((refs[2].before.clone(), refs[2].after.clone()), (id('c'), id('d')));
        // Newest first in each, the uncounted ones with the first run.
        assert_eq!(refs[0].commits.iter().map(|c| c.id.chars().next().unwrap()).collect::<String>(), "ba");
        assert_eq!(refs.iter().map(|r| r.total).collect::<Vec<_>>(), [4, 1, 1]);
        // The branches and tags left out are counted in the last.
        assert_eq!(notices.iter().map(|n| n.1.more).collect::<Vec<_>>(), [0, 0, 3]);
        assert_eq!(describe(&notices[1].1), "Pushed 1 commit to dev in engine:\n- ccccccc commit c (Someone)");
        // A branch created: only its first run creates it.
        let created = split(vec![branch(None, 'b', vec![by('b', Some(u(2))), by('a', Some(u(1)))], 2)], u(9));
        assert!(describe(&created[0].1).starts_with("Created the branch dev in engine with 1 commit:"));
        assert!(describe(&created[1].1).starts_with("Pushed 1 commit to dev in engine:"));
    }

    /// Git in a repository of a test's own, as `author` and `committer` (a name and an address).
    fn git(dir: &FsPath, args: &[&str], author: (&str, &str), committer: (&str, &str)) {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", author.0)
            .env("GIT_AUTHOR_EMAIL", author.1)
            .env("GIT_COMMITTER_NAME", committer.0)
            .env("GIT_COMMITTER_EMAIL", committer.1)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn the_agent_s_work_is_said_as_from_each_author() {
        let (state, data, users) = crate::deploy::tests::people("notices").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let channel = {
            let conn = state.db.conn().await;
            let id = crate::ids::new();
            let made = "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (?1, 'channel', 'engine', ?2, 0)";
            conn.execute(made, (id, ada.id)).await.unwrap();
            for user in [ada, bo, claude] {
                conn.execute("INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)", (id, user.id))
                    .await
                    .unwrap();
            }
            id
        };
        let origin = state.public_origin.clone();
        let at = |user: &User| crate::repos::Identity::of(user, &origin);
        let (ada_at, bo_at, cy_at, claude_at) = (at(ada), at(bo), at(cy), at(claude));
        let who = |i: &crate::repos::Identity| (i.name.clone(), i.address.clone());
        let ((an, aa), (bn, ba), (cn, ca), (kn, ka)) = (who(&ada_at), who(&bo_at), who(&cy_at), who(&claude_at));
        let work = data.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "--quiet", "--initial-branch=dev"], (&an, &aa), (&an, &aa));
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "base"], (&an, &aa), (&an, &aa));
        let bare = state.git.path_of(channel);
        let out =
            std::process::Command::new("git").args(["clone", "--quiet", "--bare"]).arg(&work).arg(&bare).output().unwrap();
        assert!(out.status.success());
        let before = state.git.refs(&bare).await.unwrap();
        // Ada's own; Bo's, committed by the agent; Cy's (not in the conversation); and one by no party.
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Ada's"], (&an, &aa), (&an, &aa));
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "For Bo"], (&bn, &ba), (&kn, &ka));
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Cy's"], (&cn, &ca), (&cn, &ca));
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Theirs"], ("Them", "them@elsewhere"), (&kn, &ka));
        let out = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["fetch", "--quiet"])
            .arg(&work)
            .arg("dev:dev")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

        said_in_channel(&state, claude, channel, "engine", &bare, &before).await;
        let said = crate::chat::messages_in(&state.db, channel, None, Some(10)).await.unwrap();
        assert_eq!(said.iter().map(|m| m.author_id).collect::<Vec<_>>(), [ada.id, bo.id, claude.id]);
        let commits = |i: usize| said[i].push.as_ref().unwrap().refs[0].commits.clone();
        assert_eq!(commits(0)[0].author_id, Some(ada.id));
        assert_eq!((commits(1)[0].author_id, commits(1)[0].committer_id), (Some(bo.id), Some(claude.id)));
        assert_eq!(
            said[1].body,
            format!("Pushed 1 commit to dev in engine:\n- {} For Bo (Bo, with Claude)", &commits(1)[0].id[..7])
        );
        // What no party of the conversation wrote is said as from whoever made the change, as before.
        assert_eq!(commits(2).iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["Theirs", "Cy's"]);
        assert_eq!(commits(2)[1].author_id, Some(cy.id));
        // Each keeps that the agent made the change: what it did in Ada's or Bo's name is new to them, not to it.
        assert!(said.iter().all(|m| m.push.as_ref().and_then(|p| p.made_by) == Some(claude.id)));
        assert!(!said[0].is_own(ada.id) && !said[1].is_own(bo.id));
        assert!(said.iter().all(|m| m.is_own(claude.id)));
        for who in [ada, bo] {
            let standing = crate::reads::states(&state.db, who.id).await.unwrap();
            let newest = standing.at((channel, None)).and_then(|s| s.newest);
            assert_eq!(newest, Some(said[2].at()));
        }

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_tag_goes_with_the_one_author_or_whoever_made_the_change() {
        let tag = RefUpdate { name: "v1".into(), tag: true, ..branch(None, 'b', Vec::new(), 0) };
        let notices = split(vec![branch(Some('0'), 'b', vec![by('b', Some(u(1)))], 1), tag.clone()], u(9));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].1.refs.len(), 2);
        let notices = split(vec![branch(Some('0'), 'b', vec![by('b', Some(u(1))), by('a', Some(u(2)))], 2), tag], u(9));
        assert_eq!(notices.iter().map(|n| n.0).collect::<Vec<_>>(), [u(2), u(1), u(9)]);
    }
}
