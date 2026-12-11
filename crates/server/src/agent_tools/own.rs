//! `edit` and `delete`: an agent's own messages corrected or taken back, as a person corrects or deletes theirs (the
//! same rules: `chat::edit_message`, `chat::delete_message`). Only its own, never another's (it moderates nothing), in
//! a conversation it is in (as `post`, whoever asks: what it does for them is its to check, `may`). An edit is kept in
//! the message's history and shown as edited; an agent it newly mentions is asked, as by a new message.

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Attachment, EditMessage, Id, Message, marks};
use serde_json::{Value, json};

use super::{Caller, failed, id_in, lookups};
use crate::{AppState, auth::CurrentUser};

/// The agent's own message `id`, in a conversation it is in, with how its place is named.
async fn own(state: &AppState, caller: &Caller, id: Id) -> Result<(Message, String), String> {
    let (message, _, said) = lookups::message_for(state, caller, id).await?;
    if message.author_id != caller.agent.id {
        return Err("That message is not yours: you edit or delete only your own.".into());
    }
    Ok((message, said))
}

/// The files of a message (`files`) named in `text` as `read` and `edits` name them (`[attached: name]`, or with
/// `, at path`) put back as their marks, so they stay where the text has them (a file not named shows after the text).
pub(super) fn marks_back(text: &str, files: &[Attachment]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[attached: ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find(']') else {
            out.push_str(after);
            return out;
        };
        let inner = &after["[attached: ".len()..end];
        let name = inner.split_once(", at ").map_or(inner, |(name, _)| name).trim();
        match files.iter().find(|a| a.name == name) {
            Some(file) => out.push_str(&marks::mark(file.id)),
            None => out.push_str(&after[..=end]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `edit`: the agent's own message given a new text (its files kept).
pub(super) async fn edit(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = id_in(arguments, "message")?.ok_or("Give the message's id, as `message`.")?;
    let text = arguments["text"].as_str().unwrap_or_default().trim();
    super::clock::refused(text, "edited")?;
    super::message_names::refused(text, "edited")?;
    let (message, said) = own(state, caller, id).await?;
    if text.is_empty() && message.attachments.is_empty() {
        return Err("A message cannot be left empty: delete it instead.".into());
    }
    let form = EditMessage { body: marks_back(text, &message.attachments), attachments: Vec::new(), remove: Vec::new() };
    let edited = crate::chat::edit_message(State(state.clone()), CurrentUser(caller.agent.clone()), Path(polybius_protocol::Named::Id(id)), Json(form))
        .await
        .map_err(|e| format!("It could not be edited: {e}"))?
        .0;
    let changed = edited.body != message.body;
    let note = if changed {
        "Edited: it shows as edited, and its history keeps what it said before."
    } else {
        "It already said that: nothing changed."
    };
    let mut answer = json!({ "message": id, "in": said, "thread": edited.thread_root, "edited": changed, "note": note });
    // (Written to a person: told of its requests still waiting on them, after what became of the edit.)
    let channel = crate::chat::channel_by_id(&state.db, message.channel_id).await.ok().flatten();
    let person = match &channel {
        Some(channel) => super::person_in(state, &caller.agent, channel).await,
        None => None,
    };
    let mut waiting = json!({});
    super::with_waiting(state, &caller.agent, person, &mut waiting).await;
    if let Some(waits) = waiting["note"].as_str() {
        answer["note"] = json!(format!("{note} {waits}"));
    }
    Ok(answer)
}

/// `delete`: the agent's own message deleted, with its files; a thread's first message only if no one else replied
/// in it (its replies would go with it), but for a card still waiting, which deleting withdraws (a copy replied to
/// stays, saying so).
pub(super) async fn delete(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = id_in(arguments, "message")?.ok_or("Give the message's id, as `message`.")?;
    let (message, said) = own(state, caller, id).await?;
    let others = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT COUNT(*) FROM messages WHERE thread_root = ?1 AND author_id != ?2", (id, caller.agent.id))
            .await
            .map_err(|e| failed(e.into()))?;
        match rows.next().await.map_err(|e| failed(e.into()))? {
            Some(row) => row.get::<i64>(0).map_err(|e| failed(e.into()))?,
            None => 0,
        }
    };
    if others > 0 && !crate::approvals::waits(&message) {
        return Err(format!(
            "Others replied in its thread ({others}): deleting it would delete their replies too. Edit it instead."
        ));
    }
    crate::chat::delete_message(State(state.clone()), CurrentUser(caller.agent.clone()), Path(polybius_protocol::Named::Id(id)))
        .await
        .map_err(|e| format!("It could not be deleted: {e}"))?;
    let mut answer = json!({ "deleted": id, "in": said, "thread": message.thread_root });
    // (A card still waiting as it was deleted took its request with it, and its copies but those replied to.)
    if let Some(request) = message.permission.as_ref().filter(|_| crate::approvals::waits(&message)) {
        let withdrawn = crate::approvals::request_state(&state.db, request.id).await.map_err(failed)?;
        if withdrawn.as_deref() == Some("withdrawn") {
            answer["note"] = json!(format!(
                "It was a card still waiting: request {} is withdrawn, and its copies left the conversations (but any \
                 someone replied to in its thread, which stays, saying so). `requests` keeps it, as withdrawn.",
                request.id
            ));
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use polybius_protocol::NewMessage;

    use super::*;

    use crate::ids::c;
    use crate::agent_tools::tests::caller;

    #[tokio::test]
    async fn an_agent_edits_and_deletes_only_its_own_messages() {
        let (state, data, users) = crate::agent_tools::tests::workspace("own-messages").await;
        let (bo, agent) = (&users[1], &users[3]);
        let say = |body: &str, thread_root: Option<Id>| NewMessage {
            body: body.into(),
            thread_root,
            attachments: Vec::new(),
            anchor: None,
        };
        // In #team (Bo, Cy, the agent): the agent's message, and Bo's.
        let (mine, _) = crate::chat::post_anchored(&state, c(3), agent, say("The build is red.", None), None).await.unwrap();
        let (theirs, _) = crate::chat::post_anchored(&state, c(3), bo, say("Thanks.", None), None).await.unwrap();
        let ask = caller(&users, 1);
        let edited = edit(&state, &ask, &json!({ "message": mine.id, "text": "The build is green." })).await.unwrap();
        assert_eq!((edited["edited"].as_bool(), edited["in"].as_str()), (Some(true), Some("#team")));
        let now = crate::chat::message_by_id(&state.db, mine.id).await.unwrap().unwrap();
        assert_eq!(now.body, "The build is green.");
        assert!(now.edited_at.is_some());
        // The same text again changes nothing; an empty one is refused.
        let same = edit(&state, &ask, &json!({ "message": mine.id, "text": "The build is green." })).await.unwrap();
        assert_eq!(same["edited"].as_bool(), Some(false));
        assert!(edit(&state, &ask, &json!({ "message": mine.id, "text": "  " })).await.unwrap_err().contains("delete it"));
        // Never another's.
        let refused = edit(&state, &ask, &json!({ "message": theirs.id, "text": "No." })).await.unwrap_err();
        assert!(refused.contains("not yours"), "{refused}");
        assert!(delete(&state, &ask, &json!({ "message": theirs.id })).await.unwrap_err().contains("not yours"));
        // A thread of its own with Bo's reply in it stays; its own reply goes.
        let (reply, _) =
            crate::chat::post_anchored(&state, c(3), agent, say("Fixed in a1b2c3.", Some(mine.id)), None).await.unwrap();
        let (_, _) = crate::chat::post_anchored(&state, c(3), bo, say("Great.", Some(mine.id)), None).await.unwrap();
        let kept = delete(&state, &ask, &json!({ "message": mine.id })).await.unwrap_err();
        assert!(kept.contains("their replies"), "{kept}");
        let gone = delete(&state, &ask, &json!({ "message": reply.id })).await.unwrap();
        assert_eq!((gone["deleted"].as_str(), gone["thread"].as_str()), (Some(reply.id.as_str()), Some(mine.id.as_str())));
        assert!(crate::chat::message_by_id(&state.db, reply.id).await.unwrap().is_none());
        // A message of its own with no one else's reply goes.
        let (alone, _) = crate::chat::post_anchored(&state, c(3), agent, say("Wrong place.", None), None).await.unwrap();
        delete(&state, &ask, &json!({ "message": alone.id })).await.unwrap();
        assert!(crate::chat::message_by_id(&state.db, alone.id).await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn files_named_in_the_text_go_back_to_their_marks() {
        let seven = crate::ids::f(7);
        let files = [Attachment {
            id: seven,
            name: "plan.png".into(),
            mime: "image/png".into(),
            size: 1,
            kind: polybius_protocol::AttachmentKind::Image,
            duration_ms: None,
            transcript: None,
        }];
        let mark = marks::mark(seven);
        assert_eq!(marks_back("See [attached: plan.png] here", &files), format!("See {mark} here"));
        assert_eq!(marks_back("See [attached: plan.png, at /in/plan.png].", &files), format!("See {mark}."));
        assert_eq!(marks_back("[attached: other.png] and [x", &files), "[attached: other.png] and [x");
    }
}
