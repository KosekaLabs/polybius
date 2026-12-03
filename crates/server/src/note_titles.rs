//! A note's title is its name (see `polybius_protocol::titles`) in what the agents commit too, as it is in the Repo
//! pane. As an agent's commits come in (`work::bring_in`), each note they add, move or change in the notes' folder is
//! brought in line, in one more commit of the agent's on top of them: a note whose `#` title they changed is renamed
//! to it (when the title can name a file and nothing is at that path yet); any other takes its name as its title.

use std::path::Path as FsPath;

use polybius_protocol::titles;

use crate::{
    folders::{make_commit, mode_of, note_name},
    repos::{Git, Identity},
};

/// What one note needs: its title rewritten to its name, or the note renamed to its title.
#[derive(Debug, PartialEq, Eq)]
enum Fix {
    Title { path: String, text: String },
    Rename { from: String, to: String },
}

/// The commit bringing the notes `base..tip` touched in line, on top of `tip`, by `identity` with `message`; none when
/// they are in line already (or something could not be read: the commits then come in as they are).
pub async fn follow(git: &Git, repo: &FsPath, base: &str, tip: &str, message: &str, identity: &Identity) -> Option<String> {
    let ran = git
        .run(repo, &["diff", "--name-status", "-z", "-M", base, tip, "--", crate::notes_order::NOTES], None, 1 << 20)
        .await
        .ok()?;
    if !ran.ok {
        return None;
    }
    let mut fixes = Vec::new();
    for (status, before, path) in changes(&ran.text()) {
        let Some(name) = note_name(&path) else { continue };
        let Some(text) = blob(git, repo, tip, &path).await else { continue };
        let now = titles::title(&text);
        if now == Some(name) {
            continue;
        }
        // A title changed in place renames the note.
        if status == 'M'
            && let Some(title) = now.filter(|t| titles::names_a_file(t))
            && blob(git, repo, base, &before).await.as_deref().map(titles::title) != Some(now)
        {
            let to = match path.rsplit_once('/') {
                Some((folder, _)) => format!("{folder}/{title}.md"),
                None => format!("{title}.md"),
            };
            if mode_of(git, repo, tip, &to).await.ok().flatten().is_none() {
                fixes.push(Fix::Rename { from: path.clone(), to });
                continue;
            }
        }
        fixes.push(Fix::Title { text: titles::with_title(&text, name), path });
    }
    if fixes.is_empty() {
        return None;
    }
    let mut removed: Vec<&String> = Vec::new();
    let mut added: Vec<(String, String, &String)> = Vec::new();
    for fix in &fixes {
        match fix {
            Fix::Title { path, text } => {
                let mode = mode_of(git, repo, tip, path).await.ok().flatten()?;
                added.push((mode, git.write_blob(repo, text.clone().into_bytes()).await.ok()?, path));
            }
            Fix::Rename { from, to } => {
                let mode = mode_of(git, repo, tip, from).await.ok().flatten()?;
                let object = git.run(repo, &["rev-parse", &format!("{tip}:{from}")], None, 4096).await.ok()?.text();
                removed.push(from);
                added.push((mode, object.trim().to_owned(), to));
            }
        }
    }
    let commit = make_commit(git, repo, Some(tip), &removed, &added, message, identity).await.ok()??;
    // The notes renamed keep their place among the others, and their icons.
    let renamed: Vec<(&String, &String)> =
        fixes.iter().filter_map(|f| if let Fix::Rename { from, to } = f { Some((from, to)) } else { None }).collect();
    if !renamed.is_empty() {
        let mut order = crate::notes_order::read(repo).await;
        for (from, to) in &renamed {
            crate::notes_order::moved(&mut order, from, to);
            crate::folders::follow_icons(repo, from, Some(to)).await;
        }
        if let Err(e) = crate::notes_order::write(repo, &order).await {
            tracing::warn!("Could not keep the notes' order in {}: {e}", repo.display());
        }
    }
    Some(commit)
}

/// The changes `git diff --name-status -z -M` lists: each one's status letter, its path before and its path now (the
/// same but for a move).
fn changes(listed: &str) -> Vec<(char, String, String)> {
    let mut fields = listed.split('\0').filter(|f| !f.is_empty());
    let mut found = Vec::new();
    while let Some(status) = fields.next() {
        let letter = status.chars().next().unwrap_or(' ');
        let Some(first) = fields.next() else { break };
        let (before, now) = if matches!(letter, 'R' | 'C') {
            let Some(second) = fields.next() else { break };
            (first.to_owned(), second.to_owned())
        } else {
            (first.to_owned(), first.to_owned())
        };
        if letter != 'D' {
            found.push((letter, before, now));
        }
    }
    found
}

/// The text of `path` at `commit`, if it is text there.
async fn blob(git: &Git, repo: &FsPath, commit: &str, path: &str) -> Option<String> {
    let ran = git.run(repo, &["cat-file", "blob", &format!("{commit}:{path}")], None, 50 << 20).await.ok()?;
    (ran.ok && !ran.truncated).then_some(())?;
    String::from_utf8(ran.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    #[test]
    fn the_changes_are_read_with_their_moves() {
        let listed = "M\0.polybius/A.md\0R100\0.polybius/B.md\0.polybius/C.md\0D\0.polybius/D.md\0A\0.polybius/E.md\0";
        assert_eq!(
            changes(listed),
            [
                ('M', ".polybius/A.md".to_owned(), ".polybius/A.md".to_owned()),
                ('R', ".polybius/B.md".to_owned(), ".polybius/C.md".to_owned()),
                ('A', ".polybius/E.md".to_owned(), ".polybius/E.md".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn an_agents_notes_come_in_with_their_names_as_titles() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("note-titles-in").await;
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        crate::repos::establish(&state, general.id).await.unwrap();
        let repo = state.git.path_of(general.id);
        let identity = Identity::of(&users[3], &state.public_origin);
        let commit = |tip: Option<String>, files: Vec<(&'static str, &'static str)>| {
            let (state, repo, identity) = (state.clone(), repo.clone(), identity.clone());
            async move {
                let paths: Vec<String> = files.iter().map(|(p, _)| (*p).to_owned()).collect();
                let mut added = Vec::new();
                for ((_, text), path) in files.iter().zip(&paths) {
                    added.push((
                        "100644".to_owned(),
                        state.git.write_blob(&repo, text.as_bytes().to_vec()).await.unwrap(),
                        path,
                    ));
                }
                make_commit(&state.git, &repo, tip.as_deref(), &[], &added, "work", &identity).await.unwrap().unwrap()
            }
        };
        let base = commit(None, vec![(".polybius/Plan.md", "# Plan\n\nText\n"), (".polybius/Old.md", "# Old\n")]).await;
        // The agent changes Plan's title, adds a note titled otherwise, and leaves Old alone.
        let tip = commit(
            Some(base.clone()),
            vec![
                (".polybius/Plan.md", "# The plan\n\nText\n"),
                (".polybius/New.md", "# Something else\n"),
                ("README.md", "# Not a note\n"),
            ],
        )
        .await;
        let fixed = follow(&state.git, &repo, &base, &tip, "docs: titles\n\nAsked-by: Ada", &identity).await.unwrap();
        assert!(blob(&state.git, &repo, &fixed, ".polybius/Plan.md").await.is_none());
        assert_eq!(blob(&state.git, &repo, &fixed, ".polybius/The plan.md").await.unwrap(), "# The plan\n\nText\n");
        assert_eq!(blob(&state.git, &repo, &fixed, ".polybius/New.md").await.unwrap(), "# New\n");
        assert_eq!(blob(&state.git, &repo, &fixed, "README.md").await.unwrap(), "# Not a note\n");
        // In line already: nothing more.
        assert!(follow(&state.git, &repo, &tip, &fixed, "docs: titles", &identity).await.is_none());
    }
}
