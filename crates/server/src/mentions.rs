//! Mentions kept by id (see `polybius_protocol::handles`): a message is kept with each `@handle` of a party as a
//! reference to its id (`keep`, as it is posted or edited), and read with each reference as the party's handle now
//! (`show`, as it is read: by the app, the agents, the search, the notifications), so renaming a party renames every
//! mention of it. The messages kept before are turned so once (`convert`).
//!
//! A handle renamed stays the party's a while (`RETIRED_FOR`): no one else may take it meanwhile, and a mention typed
//! with it still reaches that party (it is kept as its reference). The handles retired are the installation's
//! (`retired_handles`): a person's username is the server's, an agent's handle its workspace's.

use std::collections::HashMap;

use polybius_protocol::{Id, Message};

use crate::{AppState, db::Db, error::ApiResult};

/// How long a handle renamed stays its party's: 30 days.
pub const RETIRED_FOR: i64 = 30 * 24 * 60 * 60 * 1000;

/// The setting that says a workspace's messages are kept with their mentions by id.
const CONVERTED: &str = "mentions_by_id";

/// Each party's handle now, by id (those removed too: their old messages still name them).
pub async fn handles(db: &Db) -> HashMap<Id, String> {
    match crate::auth::all_users(db).await {
        Ok(users) => users.into_iter().map(|u| (u.id, u.username)).collect(),
        Err(e) => {
            tracing::warn!("The parties' handles could not be read: {e:?}");
            HashMap::new()
        }
    }
}

/// The parties a mention may name in the workspace, by handle (lowercase): each party's handle now, and the handles
/// retired a while ago that no party holds now (see `RETIRED_FOR`).
pub async fn parties(state: &AppState) -> HashMap<String, Id> {
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let mut by_handle: HashMap<String, Id> =
        users.iter().filter(|u| !u.removed).map(|u| (u.username.to_lowercase(), u.id)).collect();
    for (handle, id) in retired(&state.accounts, Some(state.workspace.id)).await {
        if users.iter().any(|u| u.id == id && !u.removed) {
            by_handle.entry(handle).or_insert(id);
        }
    }
    by_handle
}

/// `body` as a message keeps it: each mention of a party of the workspace as a reference to its id.
pub async fn keep(state: &AppState, body: &str) -> String {
    if !body.contains('@') {
        return body.to_owned();
    }
    let parties = parties(state).await;
    polybius_protocol::handles::encode(body, |handle| parties.get(handle).copied())
}

/// A text kept with references, as it reads: each reference as its party's handle now (`handles`).
pub fn shown(text: &str, handles: &HashMap<Id, String>) -> String {
    polybius_protocol::handles::decode(text, |id| handles.get(&id).cloned())
}

/// Messages as they read: their mentions with each party's handle now.
pub async fn show(db: &Db, messages: &mut [Message]) {
    if !messages.iter().any(|m| m.body.contains("<@")) {
        return;
    }
    let handles = handles(db).await;
    for message in messages {
        if message.body.contains("<@") {
            message.body = shown(&message.body, &handles);
        }
    }
}

/// The handles retired that are still their party's (lowercase), with whose: a person's (anywhere on the server), and
/// the workspace `workspace`'s agents' (if given).
pub async fn retired(accounts: &Db, workspace: Option<Id>) -> Vec<(String, Id)> {
    let conn = accounts.conn().await;
    let rows = conn
        .query(
            "SELECT handle, user_id FROM retired_handles WHERE until > ?1 AND (workspace_id IS NULL OR workspace_id = ?2)
             ORDER BY until DESC",
            (crate::db::now(), workspace.unwrap_or(-1)),
        )
        .await;
    let mut found = Vec::new();
    let Ok(mut rows) = rows else { return found };
    while let Ok(Some(row)) = rows.next().await {
        if let (Ok(handle), Ok(id)) = (row.get::<String>(0), row.get::<Id>(1)) {
            found.push((handle, id));
        }
    }
    found
}

/// Whose a handle retired is still, if a party's other than `except` (a person's anywhere; an agent's in the workspace
/// `workspace`, when given: then a person's too).
pub async fn retired_holder(accounts: &Db, handle: &str, workspace: Option<Id>, except: Option<Id>) -> ApiResult<Option<Id>> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT user_id FROM retired_handles WHERE handle = ?1 AND until > ?2
             AND (workspace_id IS NULL OR workspace_id = ?3 OR ?3 = -1)",
            (handle.to_lowercase(), crate::db::now(), workspace.unwrap_or(-1)),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let id: Id = row.get(0)?;
        if Some(id) != except {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Keeps `old`, the handle `user` had, as retired: still theirs for `RETIRED_FOR` (an agent's in the workspace
/// `workspace`; a person's, none, on the whole server). A handle they take again is theirs again, not retired.
pub async fn retire(accounts: &Db, user: Id, workspace: Option<Id>, old: &str, new: &str) -> ApiResult<()> {
    let conn = accounts.conn().await;
    let (old, new) = (old.to_lowercase(), new.to_lowercase());
    conn.execute("DELETE FROM retired_handles WHERE handle = ?1 OR handle = ?2", (old.as_str(), new.as_str())).await?;
    if old != new {
        conn.execute(
            "INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES (?1, ?2, ?3, ?4)",
            (old.as_str(), user, workspace, crate::db::now() + RETIRED_FOR),
        )
        .await?;
    }
    Ok(())
}

/// Keeps the workspace's messages with their mentions by id, once: those kept before held `@handle` as written. Each
/// handle a party has now is turned into its reference (the old texts' edits stay as written).
pub async fn convert(state: &AppState) {
    if crate::db::setting(&state.db, CONVERTED).await.ok().flatten().is_some() {
        return;
    }
    let parties = parties(state).await;
    let found: Vec<(Id, String)> = {
        let conn = state.db.conn().await;
        let mut found = Vec::new();
        if let Ok(mut rows) = conn.query("SELECT id, body FROM messages WHERE instr(body, '@') > 0", ()).await {
            while let Ok(Some(row)) = rows.next().await {
                if let (Ok(id), Ok(body)) = (row.get::<Id>(0), row.get::<String>(1)) {
                    found.push((id, body));
                }
            }
        }
        found
    };
    let mut turned = 0;
    for (id, body) in found {
        let kept = polybius_protocol::handles::encode(&body, |handle| parties.get(handle).copied());
        if kept == body {
            continue;
        }
        let conn = state.db.conn().await;
        match conn.execute("UPDATE messages SET body = ?1 WHERE id = ?2", (kept.as_str(), id)).await {
            Ok(_) => turned += 1,
            Err(e) => {
                tracing::error!("Message {id}'s mentions could not be kept by id: {e}");
                return;
            }
        }
    }
    if let Err(e) = crate::db::set_setting(&state.db, CONVERTED, Some("1")).await {
        tracing::error!("Could not note that the mentions are kept by id: {e:?}");
    }
    tracing::info!("{turned} messages keep their mentions by id now");
}

/// The words a search looks for, each with what it may also match in a message as kept: a word that is a party's
/// handle (with its `@` or not) matches its references too.
pub async fn searched(state: &AppState, words: &[String]) -> Vec<(String, Option<String>)> {
    let parties = parties(state).await;
    words
        .iter()
        .map(|word| {
            let handle = word.trim_start_matches('@').to_lowercase();
            (word.clone(), parties.get(&handle).map(|id| format!("<@{id}>")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mentions_are_kept_by_id_read_with_the_handle_now_and_a_retired_handle_stays_its_party_s() {
        let (state, data, users) = crate::agent_tools::tests::workspace("mentions-by-id").await;
        let (ada, bo) = (&users[0], &users[1]);
        let kept = keep(&state, "Hi @Bo and @ada, not @nobody.").await;
        assert_eq!(kept, format!("Hi <@{}> and <@{}>, not @nobody.", bo.id, ada.id));
        assert_eq!(shown(&kept, &handles(&state.db).await), "Hi @bo and @ada, not @nobody.");
        // Bo becomes @bob: the message reads so; @bo stays Bo's a while, and is no one else's.
        crate::accounts::change(
            &state.accounts,
            bo.id,
            crate::accounts::Change { username: Some("bob"), ..Default::default() },
        )
        .await
        .unwrap();
        crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(bo.id)).await.unwrap();
        retire(&state.accounts, bo.id, None, "bo", "bob").await.unwrap();
        assert_eq!(shown(&kept, &handles(&state.db).await), "Hi @bob and @ada, not @nobody.");
        assert_eq!(keep(&state, "@bo?").await, format!("<@{}>?", bo.id));
        assert_eq!(retired_holder(&state.accounts, "bo", None, None).await.unwrap(), Some(bo.id));
        assert_eq!(retired_holder(&state.accounts, "bo", None, Some(bo.id)).await.unwrap(), None);
        // Taken back, it is no longer retired.
        retire(&state.accounts, bo.id, None, "bob", "bo").await.unwrap();
        assert_eq!(retired_holder(&state.accounts, "bo", None, None).await.unwrap(), None);
        assert_eq!(retired_holder(&state.accounts, "bob", None, None).await.unwrap(), Some(bo.id));
        // Messages kept before are turned once.
        state.db.conn().await.execute("UPDATE messages SET body = 'Lunch, @cy?' WHERE id = 1", ()).await.unwrap();
        convert(&state).await;
        let mut messages = vec![crate::chat::message_by_id(&state.db, 1).await.unwrap().unwrap()];
        assert_eq!(messages[0].body, "Lunch, @cy?");
        let raw: String = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM messages WHERE id = 1", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(raw, format!("Lunch, <@{}>?", users[2].id));
        show(&state.db, &mut messages).await;
        assert_eq!(messages[0].body, "Lunch, @cy?");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
