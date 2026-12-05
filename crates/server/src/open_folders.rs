//! What is open in each conversation's Files for a person, the same on each of their devices (`OpenFolders`): the
//! folders open in its tree of files and in its Data section. Each device keeps its own copy too, to show it at once,
//! and tells the server each change the person makes there; the server orders the changes as they reach it (no
//! device's clock decides), each given the person's next revision, and tells every page of theirs (`Event::OpenFolders`),
//! which takes a revision newer than its own. Kept in the workspace's settings, one book a person: at most
//! `MAX_CONVERSATIONS` and `MAX_BYTES`, the conversations changed last. A conversation with nothing open stays in it while
//! it is among them, so folders closed on one device close on the others.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Event, Id, OpenFolders};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// At most this many conversations a person, the ones changed last.
const MAX_CONVERSATIONS: usize = 100;
/// The book's size at most, in bytes (one conversation at its fullest always fits).
const MAX_BYTES: usize = 64 * 1024;

/// A person's book: the last revision given, and each conversation's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    conversations: HashMap<Id, OpenFolders>,
}

/// (One change at a time: two pages telling theirs at once never lose one. The books are small, and changed by a
/// person's clicks.)
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn key(user: Id) -> String {
    format!("open_folders:{user}")
}

async fn kept(state: &AppState, user: Id) -> ApiResult<Book> {
    let text = crate::db::setting(&state.db, &key(user)).await?;
    // (A book this version cannot read is started anew: it only says which folders were open.)
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
}

/// `GET /api/me/open-folders`: what is open in each conversation's Files, for the person signed in.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<HashMap<Id, OpenFolders>>> {
    Ok(Json(kept(&state, me.id).await?.conversations))
}

/// `PUT /api/me/open-folders/{conversation}`: keeps what is open in a conversation's Files (one the person is in, with
/// files), as the latest change; answers it with its revision, and tells the person's pages.
pub async fn keep(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(conversation): Path<Id>,
    Json(said): Json<OpenFolders>,
) -> ApiResult<Json<OpenFolders>> {
    let channel = crate::chat::accessible_channel(&state.db, conversation, &me).await?;
    if channel.kind == polybius_protocol::ChannelKind::Direct {
        return Err(ApiError::NotFound("A direct conversation has no files.".into()));
    }
    let _gate = WRITING.lock().await;
    let mut book = kept(&state, me.id).await?;
    let opened = take(&mut book, conversation, said);
    let text = serde_json::to_string(&book).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &key(me.id), Some(&text)).await?;
    state.live.send(Some(vec![me.id]), Event::OpenFolders { conversation, opened: opened.clone() });
    Ok(Json(opened))
}

/// Takes a change into the book, as the latest: tidy, with the next revision, the book kept within its bounds.
fn take(book: &mut Book, conversation: Id, said: OpenFolders) -> OpenFolders {
    book.revision += 1;
    let opened = OpenFolders { revision: book.revision, ..said.tidied() };
    book.conversations.insert(conversation, opened.clone());
    prune(book);
    opened
}

/// Keeps the conversations changed last, within `MAX_CONVERSATIONS` and `MAX_BYTES`.
fn prune(book: &mut Book) {
    let mut by_change: Vec<(Id, u64)> = book.conversations.iter().map(|(id, o)| (*id, o.revision)).collect();
    by_change.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.fixed_order(&b.0)));
    let mut bytes: usize = 0;
    for (at, (id, _)) in by_change.iter().enumerate() {
        let size = serde_json::to_string(&book.conversations[id]).map_or(usize::MAX, |t| t.len()) + 20;
        bytes = bytes.saturating_add(size);
        if at >= MAX_CONVERSATIONS || (at > 0 && bytes > MAX_BYTES) {
            book.conversations.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::testing::c;

    use super::*;

    #[test]
    fn each_change_is_the_latest_tidy_and_the_book_bounded() {
        let mut book = Book::default();
        let said = OpenFolders {
            revision: 99,
            tree: vec!["b".into(), "a".into(), "a".into(), String::new(), "x".repeat(OpenFolders::MAX_PATH + 1)],
            data_open: true,
            data: (0..150).map(|n| format!("d{n:03}")).collect(),
        };
        let first = take(&mut book, c(1), said);
        assert_eq!(first.revision, 1, "the device's revision ignored");
        assert_eq!(first.tree, ["a", "b"]);
        assert_eq!(first.data.len(), OpenFolders::MAX_FOLDERS);
        // A later change, whatever it says of its revision, comes after; closing everything is kept too.
        let closed = take(&mut book, c(1), OpenFolders::default());
        assert_eq!(closed.revision, 2);
        assert_eq!(book.conversations[&c(1)], closed);
        // Bounded by count, the oldest going first.
        for n in 2..=(i64::try_from(MAX_CONVERSATIONS).unwrap() + 5) {
            take(&mut book, c(n), OpenFolders { tree: vec!["docs".into()], ..OpenFolders::default() });
        }
        assert_eq!(book.conversations.len(), MAX_CONVERSATIONS);
        assert!(!book.conversations.contains_key(&c(1)), "the oldest go");
        // And by size: full lists, the latest always kept.
        let full = || OpenFolders {
            tree: (0..OpenFolders::MAX_FOLDERS).map(|i| format!("{i:03}{}", "t".repeat(OpenFolders::MAX_PATH - 3))).collect(),
            ..OpenFolders::default()
        };
        let mut big = Book::default();
        for n in 1..=5 {
            take(&mut big, c(n), full());
        }
        assert_eq!(big.conversations.len(), 2);
        assert!(big.conversations.contains_key(&c(5)));
    }
}
