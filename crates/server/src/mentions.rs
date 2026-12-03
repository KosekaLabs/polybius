//! Mentions kept by id (see `polybius_protocol::handles`): a message is kept with each `@handle` of a party as a
//! reference to its id (`keep`, as it is posted or edited), and read with each reference as the party's handle now
//! (`show`, as it is read: by the app, the agents, the search, the notifications), so renaming a party renames every
//! mention of it. The messages kept before are turned so once (`convert`).
//!
//! A handle given up is free for anyone at once: the mentions written before stay their party's (they are kept by
//! id), and a mention typed with it afterwards names whoever holds it then, if anyone.

use std::collections::HashMap;

use polybius_protocol::{Id, Message, OldId};

use crate::{AppState, db::Db, handle_history::Holders};

/// The setting that says a workspace's messages are kept with their mentions by id.
pub(crate) const CONVERTED: &str = "mentions_by_id";

/// Each party's handle now, by id (those removed too: their old messages still name them).
pub async fn handles(db: &Db) -> HashMap<OldId, String> {
    match crate::auth::all_users(db).await {
        Ok(users) => users.into_iter().map(|u| (u.id, u.username)).collect(),
        Err(e) => {
            tracing::warn!("The parties' handles could not be read: {e:?}");
            HashMap::new()
        }
    }
}

/// The parties a mention may name in the workspace, by handle (lowercase): each party's handle now.
pub async fn parties(state: &AppState) -> HashMap<String, OldId> {
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    users.iter().filter(|u| !u.removed).map(|u| (u.username.to_lowercase(), u.id)).collect()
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
pub fn shown(text: &str, handles: &HashMap<OldId, String>) -> String {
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

/// Who held which handle when, among the parties of the workspace whose database is `db` (those removed too: their
/// old messages still name them), as the installation's accounts (`accounts`) keep it (see `handle_history`).
pub async fn holders(accounts: &Db, db: &Db) -> Result<Holders, String> {
    let history = crate::handle_history::all(accounts).await.map_err(|e| format!("{e:?}"))?;
    let users = crate::auth::all_users(db).await.map_err(|e| format!("{e:?}"))?;
    let parties: Vec<(OldId, &str)> = users.iter().map(|u| (u.id, u.username.as_str())).collect();
    Ok(Holders::of(&history, &parties))
}

/// Keeps the workspace's messages with their mentions by id, once: those kept before held `@handle` as written (see
/// `convert_in`; their histories after, see `message_edits::convert`). What cannot be read or written is said in the
/// log, and the next start tries again.
pub async fn convert(state: &AppState) {
    if crate::db::setting(&state.db, CONVERTED).await.ok().flatten().is_some() {
        return;
    }
    let holders = match holders(&state.accounts, &state.db).await {
        Ok(holders) => holders,
        Err(e) => {
            tracing::error!("Who held which handle could not be read, to keep the mentions by id: {e}");
            return;
        }
    };
    match convert_in(&state.db, &holders, true).await {
        Ok(turned) => {
            if let Err(e) = crate::db::set_setting(&state.db, CONVERTED, Some("1")).await {
                tracing::error!("Could not note that the mentions are kept by id: {e:?}");
            }
            tracing::info!("{turned} messages keep their mentions by id now");
        }
        Err(e) => tracing::error!("The messages' mentions could not all be kept by id (tried again): {e}"),
    }
}

/// Keeps the messages of the workspace whose database is `db` with their mentions by id (written, if `write`; else only
/// counted, see `migration_rehearsal`): each handle of a party who held it when the message took its text (its last
/// edit, else its posting), as `holders` tells it, turned into its reference. How many messages change.
pub async fn convert_in(db: &Db, holders: &Holders, write: bool) -> Result<usize, String> {
    let found: Vec<(Id, String, i64)> = {
        let conn = db.conn().await;
        let read = async {
            let sql = "SELECT id, body, COALESCE(edited_at, created_at) FROM messages WHERE instr(body, '@') > 0";
            let mut rows = conn.query(sql, ()).await?;
            let mut found = Vec::new();
            while let Some(row) = rows.next().await? {
                found.push((crate::db::RowIds::id(&row, 0)?, row.get(1)?, row.get(2)?));
            }
            Ok::<_, turso::Error>(found)
        };
        read.await.map_err(|e| format!("the messages could not be read ({e})"))?
    };
    let mut turned = 0;
    for (id, body, at) in found {
        let kept = polybius_protocol::handles::encode(&body, |handle| holders.holder(handle, at));
        if kept == body {
            continue;
        }
        turned += 1;
        if write {
            let conn = db.conn().await;
            let sql = "UPDATE messages SET body = ?1 WHERE id = ?2";
            conn.execute(sql, (kept.as_str(), id)).await.map_err(|e| format!("message {id} could not be written ({e})"))?;
        }
    }
    Ok(turned)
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
    use crate::ids::m;

    #[tokio::test]
    async fn mentions_are_kept_by_id_read_with_the_handle_now_and_a_handle_given_up_is_free_at_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("mentions-by-id").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let rename = |state: &AppState, id: OldId, handle: &'static str| {
            let state = state.clone();
            async move {
                let change = crate::accounts::Change { username: Some(handle), ..Default::default() };
                crate::accounts::change(&state.accounts, id, change).await.unwrap();
                crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await.unwrap();
            }
        };
        let kept = keep(&state, "Hi @Bo and @ada, not @nobody.").await;
        assert_eq!(kept, format!("Hi <@{}> and <@{}>, not @nobody.", bo.id, ada.id));
        assert_eq!(shown(&kept, &handles(&state.db).await), "Hi @bo and @ada, not @nobody.");
        // Bo becomes @bob: the message reads so, and @bo is free at once: typed now, it names no one.
        rename(&state, bo.id, "bob").await;
        assert_eq!(shown(&kept, &handles(&state.db).await), "Hi @bob and @ada, not @nobody.");
        assert_eq!(keep(&state, "@bo? @bob?").await, format!("@bo? <@{}>?", bo.id));
        assert!(!crate::accounts::username_taken(&state.accounts, "bo", None).await.unwrap());
        // Cy takes it at once: a mention typed with it names Cy now, and the one written before is still Bo's.
        rename(&state, cy.id, "bo").await;
        assert_eq!(keep(&state, "@bo?").await, format!("<@{}>?", cy.id));
        assert_eq!(shown(&kept, &handles(&state.db).await), "Hi @bob and @ada, not @nobody.");
        rename(&state, cy.id, "cy").await;
        // Messages kept before are turned once.
        state.db.conn().await.execute("UPDATE messages SET body = 'Lunch, @cy?' WHERE id = ?1", [m(1)]).await.unwrap();
        convert(&state).await;
        let mut messages = vec![crate::chat::message_by_id(&state.db, m(1)).await.unwrap().unwrap()];
        assert_eq!(messages[0].body, "Lunch, @cy?");
        let raw: String = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM messages WHERE id = ?1", [m(1)]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(raw, format!("Lunch, <@{}>?", users[2].id));
        show(&state.db, &mut messages).await;
        assert_eq!(messages[0].body, "Lunch, @cy?");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
