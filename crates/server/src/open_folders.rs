//! What is open in each conversation's Files for a person, the same on each of their devices (`OpenFolders`): the
//! folders open in its tree of files and in its Data section. Each device keeps its own copy too, to show it at once,
//! and tells the server each change; the latest change wins, by the clock of the device that made it, and every page of
//! the person's follows it (`Event::OpenFolders`). Kept in the workspace's settings, one item a person, at most
//! `MAX_CONVERSATIONS` (those changed last) and `MAX_FOLDERS` folders in each list.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Event, Id, Named, OpenFolders};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// At most this many conversations a person, the ones changed last.
const MAX_CONVERSATIONS: usize = 100;
/// At most this many folders in each list.
const MAX_FOLDERS: usize = 100;
/// A longer path is not kept.
const MAX_PATH: usize = 256;

/// Every conversation's, by its id.
type Book = BTreeMap<Id, OpenFolders>;

fn key(user: Id) -> String {
    format!("open_folders:{user}")
}

async fn kept(state: &AppState, user: Id) -> Book {
    let text = crate::db::setting(&state.db, &key(user)).await.ok().flatten();
    text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// `GET /api/me/open-folders`: what is open in each conversation's Files, for the person signed in.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> Json<Book> {
    Json(kept(&state, me.id).await)
}

/// `PUT /api/me/open-folders/{conversation}`: keeps what is open in a conversation's Files (one the person is in),
/// unless what is kept changed later; answers what is kept, and tells the person's pages when it changed.
pub async fn keep(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(conversation): Path<Named>,
    Json(said): Json<OpenFolders>,
) -> ApiResult<Json<OpenFolders>> {
    let conversation = conversation.id(polybius_protocol::Kind::Channel);
    crate::chat::accessible_channel(&state.db, conversation, &me).await?;
    let said = tidy(said);
    // (One change at a time: two pages telling theirs at once never lose one.)
    let _gate = state.writes.lock().await;
    let mut book = kept(&state, me.id).await;
    if let Some(before) = book.get(&conversation)
        && before.changed > said.changed
    {
        return Ok(Json(before.clone()));
    }
    if book.get(&conversation) == Some(&said) {
        return Ok(Json(said));
    }
    book.insert(conversation, said.clone());
    prune(&mut book);
    let text = serde_json::to_string(&book).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &key(me.id), Some(&text)).await?;
    state.live.send(Some(vec![me.id]), Event::OpenFolders { conversation, opened: said.clone() });
    Ok(Json(said))
}

/// A list as it is kept: each folder once, in order, none empty or too long, at most `MAX_FOLDERS`, the ones nearest the
/// top first.
fn tidy_list(folders: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = folders.into_iter().filter(|f| !f.is_empty() && f.len() <= MAX_PATH).collect();
    kept.sort_by(|a, b| a.matches('/').count().cmp(&b.matches('/').count()).then_with(|| a.cmp(b)));
    kept.dedup();
    kept.truncate(MAX_FOLDERS);
    kept.sort();
    kept
}

fn tidy(said: OpenFolders) -> OpenFolders {
    OpenFolders { tree: tidy_list(said.tree), data: tidy_list(said.data), ..said }
}

/// Keeps the `MAX_CONVERSATIONS` changed last. (A conversation with nothing open stays, as long as it is among them:
/// its folders closed on one device close on the others.)
fn prune(book: &mut Book) {
    if book.len() <= MAX_CONVERSATIONS {
        return;
    }
    let mut by_change: Vec<(Id, i64)> = book.iter().map(|(id, opened)| (*id, opened.changed)).collect();
    by_change.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (id, _) in by_change.into_iter().skip(MAX_CONVERSATIONS) {
        book.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::testing::c;

    use super::*;

    #[test]
    fn what_is_kept_is_tidy_and_bounded() {
        let said = OpenFolders {
            changed: 5,
            tree: vec!["b".into(), "a".into(), "a".into(), String::new(), "x".repeat(MAX_PATH + 1)],
            data_open: true,
            data: (0..150).map(|n| format!("d{n:03}")).collect(),
        };
        let kept = tidy(said);
        assert_eq!(kept.tree, ["a", "b"]);
        assert_eq!(kept.data.len(), MAX_FOLDERS);
        let last = i64::try_from(MAX_CONVERSATIONS).unwrap() + 5;
        let mut book: Book = (1..=last).map(|n| (c(n), OpenFolders { changed: n, ..OpenFolders::default() })).collect();
        prune(&mut book);
        assert_eq!(book.len(), MAX_CONVERSATIONS);
        assert!(!book.contains_key(&c(1)) && book.contains_key(&c(last)), "the oldest go");
    }
}
