//! Searching the workspace (`GET /api/search?q=`): in what the person may see, the messages holding every word given
//! (their text, or a voice message's transcript), the files of their channels' repositories whose path or a line holds
//! them all, and the commits whose message does. Letters' case aside, each word anywhere (a part of a word too). The
//! parties and the channels are looked for in the page, which has them already. And each person's past searches, kept
//! for them alone (`/api/search/history`), every device of theirs told at once (`Event::SearchHistory`).

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{
    Channel, Event, FoundCommit, FoundFile, Id, KeepSearch, PastSearch, RECENT_SEARCHES, RecentSearches, SearchResults, Timestamp,
};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    db::RowIds,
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
/// The longest search, in characters: asked or kept.
const LONGEST: usize = 200;

/// What a search too long is answered.
fn too_long() -> ApiError {
    ApiError::BadRequest(polybius_protocol::words::words("Look for {n} characters at most.").with("n", LONGEST))
}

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
    if q.trim().chars().count() > LONGEST {
        return Err(too_long());
    }
    let places = crate::chat::conversations_of(&state.db, me.id).await?;
    let ids: Vec<Id> = places.iter().map(|c| c.id).collect();
    let found = crate::chat::search_ids(&state, &ids, &words, None, MESSAGES).await?;
    let mut messages = crate::chat::messages_by_ids(&state.db, &found).await?;
    messages.sort_by_key(|m| std::cmp::Reverse(m.created_at));

    let mut files = Vec::new();
    let mut commits = Vec::new();
    if state.git.available().is_ok() {
        let hosted: Vec<&Channel> = places
            .iter()
            .filter(|c| c.repository.is_some())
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

/// The person's past searches, the latest first, older than `before` if given: `RECENT_SEARCHES` at most, and whether
/// older ones are kept beyond them.
async fn past(state: &AppState, me: Id, before: Option<Timestamp>) -> ApiResult<RecentSearches> {
    let conn = state.db.conn().await;
    let most = i64::try_from(RECENT_SEARCHES + 1).unwrap_or(i64::MAX);
    let mut rows = conn
        .query(
            "SELECT id, query, searched_at FROM search_history WHERE user_id = ?1 AND searched_at < ?2
             ORDER BY searched_at DESC, id LIMIT ?3",
            (me, before.unwrap_or(i64::MAX), most),
        )
        .await?;
    let mut searches = Vec::new();
    while let Some(row) = rows.next().await? {
        searches.push(PastSearch { id: row.id(0)?, query: row.get(1)?, searched_at: row.get(2)? });
    }
    let more = searches.len() > RECENT_SEARCHES;
    searches.truncate(RECENT_SEARCHES);
    Ok(RecentSearches { searches, more })
}

/// Their latest searches now, to every device of theirs at once, and as the answer.
async fn told(state: &AppState, me: Id) -> ApiResult<Json<RecentSearches>> {
    let latest = past(state, me, None).await?;
    state.live.send(Some(vec![me]), Event::SearchHistory(latest.clone()));
    Ok(Json(latest))
}

/// What `GET /api/search/history` takes: the moment to list the searches before (the last one listed), if not the
/// latest.
#[derive(Deserialize)]
pub struct Older {
    before: Option<Timestamp>,
}

/// `GET /api/search/history`: the person's latest searches, the latest first; with `before`, the next ones, older.
pub async fn history(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(older): Query<Older>,
) -> ApiResult<Json<RecentSearches>> {
    Ok(Json(past(&state, me.id, older.before).await?))
}

/// `POST /api/search/history`: keeps a search the person made (its words, as they wrote them, spaces tidied): made
/// again, letters' case aside as search reads it, it comes back first, as written this time. Every one is kept, until
/// the person forgets it.
pub async fn keep(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<KeepSearch>,
) -> ApiResult<Json<RecentSearches>> {
    let query = form.query.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Err(ApiError::BadRequest("Nothing to keep: the search is empty.".into()));
    }
    if query.chars().count() > LONGEST {
        return Err(too_long());
    }
    {
        let conn = state.db.conn().await;
        // (Its moment after every other of theirs, even within the same millisecond: the latest is always first.)
        let mut rows =
            conn.query("SELECT COALESCE(MAX(searched_at), 0) FROM search_history WHERE user_id = ?1", [me.id]).await?;
        let latest: i64 = match rows.next().await? {
            Some(row) => row.get(0)?,
            None => 0,
        };
        drop(rows);
        conn.execute(
            "INSERT INTO search_history (id, user_id, query, words, searched_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (user_id, words) DO UPDATE SET query = excluded.query, searched_at = excluded.searched_at",
            (crate::ids::new(), me.id, query.as_str(), query.to_lowercase(), crate::db::now().max(latest + 1)),
        )
        .await?;
    }
    told(&state, me.id).await
}

/// `DELETE /api/search/history/{id}`: forgets one of the person's past searches (one of another's is no business of
/// theirs: nothing happens to it).
pub async fn forget(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<RecentSearches>> {
    {
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM search_history WHERE id = ?1 AND user_id = ?2", (id, me.id)).await?;
    }
    told(&state, me.id).await
}

/// `DELETE /api/search/history`: forgets all of the person's past searches.
pub async fn clear(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<RecentSearches>> {
    {
        let conn = state.db.conn().await;
        conn.execute("DELETE FROM search_history WHERE user_id = ?1", [me.id]).await?;
    }
    told(&state, me.id).await
}

#[cfg(test)]
mod tests {
    use super::words_of;

    #[tokio::test]
    async fn each_person_keeps_their_own_searches_the_latest_first() {
        use axum::extract::{Path, Query, State};
        use polybius_protocol::{KeepSearch, RECENT_SEARCHES, RecentSearches};

        use super::{Older, clear, forget, history, keep};
        use crate::auth::CurrentUser;
        let (state, data, users) = crate::agent_tools::tests::workspace("search-history").await;
        let (ada, bo) = (users[0].clone(), users[1].clone());
        let said = |words: &str| axum::Json(KeepSearch { query: words.to_owned() });
        let kept = |now: &RecentSearches| now.searches.iter().map(|p| p.query.clone()).collect::<Vec<_>>();
        let latest = || Query(Older { before: None });
        let now = keep(State(state.clone()), CurrentUser(ada.clone()), said("release  day")).await.unwrap().0;
        assert_eq!(kept(&now), ["release day"]);
        let now = keep(State(state.clone()), CurrentUser(ada.clone()), said("plans")).await.unwrap().0;
        assert_eq!(kept(&now), ["plans", "release day"]);
        // Made again, a search comes back first, once (its spaces tidied), as written this time (letters' case aside).
        let now = keep(State(state.clone()), CurrentUser(ada.clone()), said(" Release day ")).await.unwrap().0;
        assert_eq!(kept(&now), ["Release day", "plans"]);
        assert!(!now.more);
        assert!(keep(State(state.clone()), CurrentUser(ada.clone()), said("   ")).await.is_err(), "an empty search");
        // Bo's are his alone, and Ada's are no business of his.
        assert!(history(State(state.clone()), CurrentUser(bo.clone()), latest()).await.unwrap().0.searches.is_empty());
        let ids: Vec<_> = now.searches.iter().map(|p| p.id).collect();
        assert!(forget(State(state.clone()), CurrentUser(bo.clone()), Path(ids[0])).await.unwrap().0.searches.is_empty());
        let ada_now = history(State(state.clone()), CurrentUser(ada.clone()), latest()).await.unwrap().0;
        assert_eq!(kept(&ada_now), ["Release day", "plans"]);
        // One forgotten, then all.
        let now = forget(State(state.clone()), CurrentUser(ada.clone()), Path(ids[1])).await.unwrap().0;
        assert_eq!(kept(&now), ["Release day"]);
        assert!(clear(State(state.clone()), CurrentUser(ada.clone())).await.unwrap().0.searches.is_empty());
        // Every search is kept, however many, until its person forgets it: none goes by itself. They are listed
        // `RECENT_SEARCHES` at a time, the latest first, each listing saying whether older ones follow.
        for n in 0..120 {
            let now = keep(State(state.clone()), CurrentUser(bo.clone()), said(&format!("search {n}"))).await.unwrap().0;
            assert_eq!(now.searches[0].query, format!("search {n}"));
        }
        let mut all = Vec::new();
        let mut before = None;
        loop {
            let page = history(State(state.clone()), CurrentUser(bo.clone()), Query(Older { before })).await.unwrap().0;
            assert!(page.searches.len() <= RECENT_SEARCHES);
            before = page.searches.last().map(|p| p.searched_at);
            all.extend(kept(&page));
            if !page.more {
                break;
            }
        }
        assert_eq!(all.len(), 120);
        assert_eq!(all.first().map(String::as_str), Some("search 119"));
        assert_eq!(all.last().map(String::as_str), Some("search 0"), "the oldest is still kept");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn search_only_returns_what_the_person_may_see() {
        use axum::extract::{Query, State};
        use polybius_protocol::testing::{c, m, u};

        use super::{Asked, search};
        use crate::auth::CurrentUser;
        let (state, data, users) = crate::agent_tools::tests::workspace("search-access").await;
        let (ada, bo, cy) = (users[0].clone(), users[1].clone(), users[2].clone());
        // c1 (#general): Ada, Bo; c2 (#design): Cy only; c4 (DM): Bo <-> Cy; c5 (archived): Ada, Bo.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, created_by, created_at, archived_at)
                 VALUES ('{c5}', 'channel', 'old', '{u1}', 0, 100);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{c5}', '{u1}', 0), ('{c5}', '{u2}', 0);
                 INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at)
                 VALUES ('{m1}', '{c1}', '{u1}', NULL, 'obsidian-secret in general', 2000),
                        ('{m2}', '{c2}', '{u3}', NULL, 'obsidian-secret in design', 2001),
                        ('{m3}', '{c4}', '{u2}', NULL, 'obsidian-secret in dm', 2002),
                        ('{m4}', '{c5}', '{u1}', NULL, 'obsidian-secret in archived', 2003);",
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
                c1 = c(1),
                c2 = c(2),
                c4 = c(4),
                c5 = c(5),
                m1 = m(10),
                m2 = m(11),
                m3 = m(12),
                m4 = m(13),
            ))
            .await
            .unwrap();
        let id_ada = crate::repos::Identity::of(&ada, &state.public_origin);
        let id_cy = crate::repos::Identity::of(&cy, &state.public_origin);
        crate::folders::rewrite_text(&state, c(1), "notes.md", "docs: add obsidian-secret", &id_ada, |_| {
            Ok::<_, ()>(((), Some("obsidian-secret line\n".to_owned())))
        })
        .await
        .unwrap()
        .unwrap();
        crate::folders::rewrite_text(&state, c(2), "secret.md", "docs: add obsidian-secret", &id_cy, |_| {
            Ok::<_, ()>(((), Some("obsidian-secret line\n".to_owned())))
        })
        .await
        .unwrap()
        .unwrap();

        let query = || Query(Asked { q: Some("obsidian-secret".to_owned()) });
        // Bo sees #general (messages, files, commits) and his DM with Cy, never #design or the archived channel.
        let bo_got = search(State(state.clone()), CurrentUser(bo.clone()), query()).await.unwrap().0;
        let bo_msg_ch: Vec<_> = bo_got.messages.iter().map(|msg| msg.channel_id).collect();
        assert!(bo_msg_ch.contains(&c(1)) && bo_msg_ch.contains(&c(4)), "Bo sees his channel and DM: {bo_msg_ch:?}");
        assert!(!bo_msg_ch.contains(&c(2)) && !bo_msg_ch.contains(&c(5)), "Bo never sees non-member or archived: {bo_msg_ch:?}");
        assert_eq!(bo_got.files.iter().map(|f| f.channel_id).collect::<Vec<_>>(), [c(1)]);
        assert_eq!(bo_got.commits.iter().map(|k| k.channel_id).collect::<Vec<_>>(), [c(1)]);

        // Cy sees #design (messages, files, commits) and her DM with Bo, never #general or the archived channel.
        let cy_got = search(State(state.clone()), CurrentUser(cy.clone()), query()).await.unwrap().0;
        let cy_msg_ch: Vec<_> = cy_got.messages.iter().map(|msg| msg.channel_id).collect();
        assert!(cy_msg_ch.contains(&c(2)) && cy_msg_ch.contains(&c(4)), "Cy sees her channel and DM: {cy_msg_ch:?}");
        assert!(!cy_msg_ch.contains(&c(1)) && !cy_msg_ch.contains(&c(5)), "Cy never sees #general or archived: {cy_msg_ch:?}");
        assert_eq!(cy_got.files.iter().map(|f| f.channel_id).collect::<Vec<_>>(), [c(2)]);
        assert_eq!(cy_got.commits.iter().map(|k| k.channel_id).collect::<Vec<_>>(), [c(2)]);

        // Even a head (Ada) sees only channels she is in, never Bo <-> Cy's private DM or non-member #design or archived.
        let ada_got = search(State(state.clone()), CurrentUser(ada.clone()), query()).await.unwrap().0;
        let ada_msg_ch: Vec<_> = ada_got.messages.iter().map(|msg| msg.channel_id).collect();
        assert_eq!(ada_msg_ch, [c(1)], "Ada sees only #general: {ada_msg_ch:?}");
        assert_eq!(ada_got.files.iter().map(|f| f.channel_id).collect::<Vec<_>>(), [c(1)]);
        assert_eq!(ada_got.commits.iter().map(|k| k.channel_id).collect::<Vec<_>>(), [c(1)]);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_search_is_its_words_lowercase() {
        assert_eq!(words_of("  Release  DAY "), ["release", "day"]);
        assert!(words_of("   ").is_empty());
        assert_eq!(words_of("a b c d e f g h i j").len(), 8);
    }
}
