//! Searching the workspace (`GET /api/search?q=`): in what the person may see, the messages holding every word given
//! (their text, or a voice message's transcript), the files of their channels' repositories whose path or a line holds
//! them all, and the commits whose message does. Letters' case aside, each word anywhere (a part of a word too). The
//! parties and the channels are looked for in the page, which has them already.

use axum::{
    Json,
    extract::{Query, State},
};
use polybius_protocol::{Channel, FoundCommit, FoundFile, Id, RepositoryKind, SearchResults};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// The most words looked for at once.
const MOST_WORDS: usize = 8;
/// How many of each kind a search answers with.
const MESSAGES: i64 = 40;
const FILES: usize = 40;
const COMMITS: usize = 30;
/// How many of a repository's files and commits are looked at, at most, per repository.
const PER_REPOSITORY: usize = 15;
/// How long a found line is kept, in characters.
const LINE: usize = 200;

#[derive(Deserialize)]
pub struct Asked {
    q: Option<String>,
}

/// The words of a search, lowercase: at most `MOST_WORDS`, none empty.
fn words_of(q: &str) -> Vec<String> {
    q.split_whitespace().take(MOST_WORDS).map(str::to_lowercase).collect()
}

/// `GET /api/search?q=`: what the workspace holds with every word of `q`, in what the person may see.
pub async fn search(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(asked): Query<Asked>,
) -> ApiResult<Json<SearchResults>> {
    let q = asked.q.unwrap_or_default();
    let words = words_of(&q);
    if words.is_empty() {
        return Ok(Json(SearchResults::default()));
    }
    if q.trim().chars().count() > 200 {
        return Err(ApiError::BadRequest("Look for 200 characters at most.".into()));
    }
    let places = crate::chat::conversations_of(&state.db, me.id).await?;
    let ids: Vec<Id> = places.iter().map(|c| c.id).collect();
    let found = crate::chat::search_ids(&state.db, &ids, &words, Id::MAX, MESSAGES).await?;
    let mut messages = crate::chat::messages_by_ids(&state.db, &found).await?;
    messages.sort_by_key(|m| std::cmp::Reverse(m.id));

    let mut files = Vec::new();
    let mut commits = Vec::new();
    if state.git.available().is_ok() {
        let hosted: Vec<&Channel> = places
            .iter()
            .filter(|c| c.repository.as_ref().is_some_and(|r| r.kind == RepositoryKind::Hosted))
            .collect();
        let mut listed = Vec::new();
        for channel in hosted {
            let repo = state.git.path_of(channel.id);
            let Ok(head) = state.git.resolve(&repo, "HEAD").await else { continue };
            if files.len() < FILES {
                files.extend(files_in(&state, &repo, &head, channel.id, &words).await);
            }
            if listed.len() < COMMITS {
                for found in commits_in(&state, &repo, &head, &words).await {
                    listed.push((channel.id, found));
                }
            }
        }
        files.truncate(FILES);
        listed.sort_by_key(|(_, l)| std::cmp::Reverse(l.commit.time));
        listed.truncate(COMMITS);
        let authors = crate::contributions::Authors::load(&state).await;
        let (channels, found): (Vec<Id>, Vec<crate::repos::Listed>) = listed.into_iter().unzip();
        commits = channels
            .into_iter()
            .zip(authors.name(found))
            .map(|(channel_id, commit)| FoundCommit { channel_id, commit })
            .collect();
    }
    Ok(Json(SearchResults { messages, files, commits }))
}

/// The files of a repository at `head` whose path holds every word, then those with a line holding them all (its first
/// such line), `PER_REPOSITORY` at most.
async fn files_in(state: &AppState, repo: &std::path::Path, head: &str, channel_id: Id, words: &[String]) -> Vec<FoundFile> {
    let mut found: Vec<FoundFile> = Vec::new();
    if let Ok(listing) = state.git.run(repo, &["ls-tree", "-r", "-z", "--name-only", head], None, 16 << 20).await {
        for path in listing.text().split('\0').filter(|p| !p.is_empty()) {
            let lower = path.to_lowercase();
            if words.iter().all(|w| lower.contains(w.as_str())) {
                found.push(FoundFile { channel_id, path: path.to_owned(), line: None, text: None });
                if found.len() >= PER_REPOSITORY {
                    return found;
                }
            }
        }
    }
    // Lines holding every word: `git grep` with each word joined by `--and`, fixed strings, case aside, text files.
    let mut args: Vec<&str> = vec!["grep", "-I", "-n", "-i", "-F", "--full-name", "-z", "--max-count=1"];
    for (n, word) in words.iter().enumerate() {
        if n > 0 {
            args.push("--and");
        }
        args.push("-e");
        args.push(word);
    }
    args.push(head);
    args.push("--");
    let Ok(ran) = state.git.run(repo, &args, None, 1 << 20).await else { return found };
    // Each line: `{head}:{path}\0{line}\0{text}`.
    for record in ran.text().lines() {
        let mut parts = record.splitn(3, '\0');
        let (Some(at), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let path = at.strip_prefix(head).and_then(|p| p.strip_prefix(':')).unwrap_or(at);
        if found.iter().any(|f| f.path == path) {
            continue;
        }
        let text: String = text.trim().chars().take(LINE).collect();
        found.push(FoundFile { channel_id, path: path.to_owned(), line: line.parse().ok(), text: Some(text) });
        if found.len() >= PER_REPOSITORY {
            break;
        }
    }
    found
}

/// The commits reachable from `head` whose message holds every word, newest first, `PER_REPOSITORY` at most.
async fn commits_in(state: &AppState, repo: &std::path::Path, head: &str, words: &[String]) -> Vec<crate::repos::Listed> {
    let greps: Vec<String> = words.iter().map(|w| format!("--grep={w}")).collect();
    let count = PER_REPOSITORY.to_string();
    let mut args: Vec<&str> =
        vec!["log", crate::repos::LOG_FORMAT, "-i", "-F", "--all-match", "-n", count.as_str()];
    args.extend(greps.iter().map(String::as_str));
    args.push(head);
    args.push("--");
    match state.git.run(repo, &args, None, 1 << 20).await {
        Ok(ran) if ran.ok => crate::repos::parse_commits(&ran.text()),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::words_of;

    #[test]
    fn a_search_is_its_words_lowercase() {
        assert_eq!(words_of("  Release  DAY "), ["release", "day"]);
        assert!(words_of("   ").is_empty());
        assert_eq!(words_of("a b c d e f g h i j").len(), 8);
    }
}
