//! `edits`: a message's edit history, as Polybius keeps it (see `message_edits`): each edit with when it was made (the
//! time, and how long after the message was posted) and what it changed, in words (`[-gone-]{+new+}`, with a little
//! unchanged text around it), and the message's whole text now if asked. Only what the person the agent works for may
//! see, as `read`: a notice of an edit points here, so the agent reads what changed rather than the whole message again.

use polybius_protocol::marks;
use serde_json::{Value, json};

use super::{Caller, failed, id_in, lookups, time};
use crate::{AppState, message_edits};

/// What `edits` says of how a change is shown.
const HOW: &str = "In `changed`, what was taken out is between [- and -], what was put in between {+ and +}, with a little \
                   of the unchanged text around it, and … for the rest.";

/// `edits`: the edit history of a message the agent may look into for whom it works (see `lookups::place_for`).
pub(super) async fn edits(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = id_in(arguments, "message")?.ok_or("Give the message's id, as `message`.")?;
    let text = match &arguments["text"] {
        Value::Null => false,
        Value::Bool(text) => *text,
        _ => return Err("`text` is true or false.".into()),
    };
    let (message, _, said) = lookups::message_for(state, caller, id).await?;
    let history = message_edits::history(&state.db, &message).await.map_err(failed)?;
    let versions = history.shown(&crate::mentions::handles(&state.db).await)?;
    // (A file placed in the text is named where it sits.)
    let named = |text: &str| {
        marks::replace(text, |file| {
            message.attachments.iter().find(|a| a.id == file).map(|a| format!("[attached: {}]", a.name))
        })
    };
    let edits: Vec<Value> = history
        .edits
        .iter()
        .zip(versions.windows(2))
        .map(|(edit, pair)| {
            let mut shown = json!({
                "edit": edit.n,
                "at": time(edit.at, true),
                "after_posting": message_edits::after_posting(edit.at - message.created_at),
                "changed": named(&message_edits::delta::shown(
                    &pair[0].text,
                    &message_edits::delta::between(&pair[0].text, &pair[1].text)
                )),
            });
            if edit.by_polybius {
                shown["by"] = json!("Polybius");
            }
            shown
        })
        .collect();
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let author = users.iter().find(|u| u.id == message.author_id);
    let mut answer = json!({
        "message": message.id,
        "in": said,
        "thread": message.thread_root,
        "author": author.map(|a| a.display_name.as_str()),
        "posted": time(message.created_at, true),
        "edits": edits,
    });
    match (history.edits.is_empty(), message.edited_at) {
        (true, None) => answer["note"] = json!("It was never edited."),
        (true, Some(at)) => {
            answer["note"] = json!(format!(
                "It was edited at {}, before Polybius kept edits: what changed then is unknown.",
                time(at, true)
            ));
        }
        (false, _) => {
            answer["how"] = json!(HOW);
            if !history.as_posted() {
                answer["earlier"] = json!(format!(
                    "It was edited before Polybius kept edits too (last at {}): the first change shown starts from its \
                     text then, and what came before is unknown.",
                    time(history.first.at, true)
                ));
            }
        }
    }
    if text {
        answer["text"] = json!(named(&message.body));
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        extract::{Path, State},
    };
    use polybius_protocol::{EditMessage, NewMessage};

    use super::*;

    use crate::ids::c;
    use crate::{agent_tools::tests::caller, auth::CurrentUser};

    #[tokio::test]
    async fn edits_show_what_changed_and_when() {
        let (state, data, users) = crate::agent_tools::tests::workspace("edits-tool").await;
        let bo = &users[1];
        let say =
            NewMessage { body: "Can you check the build?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        // In #team (Bo, Cy, the agent).
        let (posted, _) = crate::chat::post_anchored(&state, c(3), bo, say, None).await.unwrap();
        let ask = async |who: usize, arguments: Value| edits(&state, &caller(&users, who), &arguments).await;
        let never = ask(1, json!({ "message": posted.id })).await.unwrap();
        assert_eq!((never["edits"].as_array().map(Vec::len), never["note"].as_str()), (Some(0), Some("It was never edited.")));
        for body in ["Can you fix the build?", "Can you fix the build on dev?"] {
            let form = Json(EditMessage { body: body.into(), attachments: Vec::new(), remove: Vec::new() });
            let _ =
                crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(posted.id)), form).await.unwrap();
        }
        let got = ask(1, json!({ "message": posted.id })).await.unwrap();
        let changed: Vec<&str> = got["edits"].as_array().unwrap().iter().map(|e| e["changed"].as_str().unwrap()).collect();
        assert_eq!(changed, ["Can you [-check-]{+fix+} the build?", "Can you fix the build{+ on dev+}?"]);
        assert_eq!(got["edits"][0]["edit"].as_i64(), Some(1));
        let after = got["edits"][1]["after_posting"].as_str().unwrap();
        assert!(after == "a moment" || after.ends_with(" s"), "{after}");
        assert!(got["edits"][0]["at"].as_str().unwrap().ends_with(" UTC"));
        assert_eq!((got["in"].as_str(), got["author"].as_str()), (Some("#team"), Some("Bo")));
        assert!(got["how"].as_str().unwrap().contains("[-") && got.get("text").is_none() && got.get("earlier").is_none());
        // Polybius's edit is said as its own, its mentions with their handles.
        let say = NewMessage { body: "@cy, see [[#alpha/a]]".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (linking, _) = crate::chat::post_anchored(&state, c(3), bo, say, None).await.unwrap();
        {
            let conn = state.db.conn().await;
            let at = crate::db::now();
            let after = format!("<@{}>, see [[#beta/a]]", users[2].id);
            crate::message_edits::rewrite(&conn, linking.id, &after, at).await.unwrap();
        }
        let got = ask(1, json!({ "message": linking.id })).await.unwrap();
        let changed = got["edits"][0]["changed"].as_str().unwrap();
        assert!(changed.starts_with("@cy, see ") && changed.contains("beta") && !changed.contains("<@"), "{changed}");
        assert_eq!(got["edits"][0]["by"], "Polybius");
        // Its text now, when asked.
        let with_text = ask(1, json!({ "message": posted.id, "text": true })).await.unwrap();
        assert_eq!(with_text["text"], "Can you fix the build on dev?");
        // Wherever the agent is, whoever asks (it checks what it may tell them).
        assert!(ask(0, json!({ "message": posted.id })).await.is_ok());
        let say = NewMessage { body: "In #general.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (general, _) = crate::chat::post_anchored(&state, c(1), bo, say, None).await.unwrap();
        assert!(ask(2, json!({ "message": general.id })).await.is_ok());
        // Bo and Cy's own conversation is never the agent's.
        assert!(ask(1, json!({ "message": 3 })).await.unwrap_err().contains("not yours"));
        assert!(ask(1, json!({})).await.unwrap_err().contains("Give the message's id"));
        assert!(ask(1, json!({ "message": 999_999 })).await.unwrap_err().contains("There is no message"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn read_says_how_many_times_what_it_read_was_edited_rather_than_all_of_it() {
        let (state, data, users) = crate::agent_tools::tests::workspace("edits-read").await;
        let bo = &users[1];
        let say = NewMessage { body: "Meet at noon.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (posted, _) = crate::chat::post_anchored(&state, c(3), bo, say, None).await.unwrap();
        let read = async |arguments: Value| super::super::read(&state, &caller(&users, 1), &arguments).await.unwrap();
        let first = read(json!({ "from": "#team", "new": true })).await;
        assert!(first["messages"].as_array().unwrap().iter().any(|m| m["text"] == "Meet at noon."));
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        for body in ["Meet at one.", "Meet at one, in the hall."] {
            let form = Json(EditMessage { body: body.into(), attachments: Vec::new(), remove: Vec::new() });
            let _ =
                crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(posted.id)), form).await.unwrap();
        }
        // What it read and was edited since: how many times, and where to see what changed, not the text again.
        let got = read(json!({ "from": "#team", "new": true })).await;
        let shown = &got["messages"][0];
        assert_eq!((shown["id"].as_str(), shown["edits_since_you_read"].as_i64()), (Some(posted.id.as_str()), Some(2)));
        assert_eq!((shown["edited_since_you_read"].as_bool(), shown["author"].as_str()), (Some(true), Some("Bo")));
        assert!(shown.get("text").is_none(), "{shown}");
        assert!(shown["note"].as_str().unwrap().starts_with("Edited 2 times since you read it: `edits` shows what changed"));
        // Read, it is no longer new; the whole text is there whenever asked.
        let again = read(json!({ "from": "#team", "new": true })).await;
        assert!(again["messages"].as_array().unwrap().is_empty());
        let latest = read(json!({ "from": "#team" })).await;
        let latest = latest["messages"].as_array().unwrap().iter().find(|m| m["id"] == posted.id.as_str()).unwrap().clone();
        assert_eq!((latest["text"].as_str(), latest["edits"].as_i64()), (Some("Meet at one, in the hall."), Some(2)));
        // Edited again: `whole` gives the text as it is now, with the mark that it was edited since.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let form = Json(EditMessage { body: "Meet at two.".into(), attachments: Vec::new(), remove: Vec::new() });
        let _ = crate::chat::edit_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(posted.id)), form).await.unwrap();
        let got = read(json!({ "from": "#team", "new": true, "whole": true })).await;
        let shown = &got["messages"][0];
        assert_eq!((shown["text"].as_str(), shown["edited_since_you_read"].as_bool()), (Some("Meet at two."), Some(true)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
