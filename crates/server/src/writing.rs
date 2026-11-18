//! Telling the agent when someone starts writing near it: a person's message box goes from empty to not empty (the
//! first character typed, a file attached, a recording begun) in a conversation the agent is in, its direct
//! conversation with them or a channel, or a thread in either. Their draft then begins (`drafts::Outcome::began`);
//! editing a box that is not empty tells nothing again, and only once it was emptied (no words, no files, no recording)
//! does the next start tell it anew. Who sees the draft itself is the drafts' rule, unchanged here: the agent reads a
//! shared draft with its `drafts` tool, as the place's members see it, and of an unshared one only that they write.
//!
//! The agent working in the workspace is told every time, as Polybius tells it something for it alone (see `told`):
//! into the turn of its session at work there, or, with nothing under way there, as when someone comes back online
//! (`wake`), with the writer's rights. With other work under way there, it is not told: the message, once sent, reaches
//! it. It is how Polybius works: no setting turns it off. A draft is not what its writer will send: the agent may read
//! it to prepare, never acts on it as if it were sent, and answers only the word quiet unless something truly needs
//! saying, so nothing is posted.

use polybius_protocol::{Channel, ChannelKind, Id, User};

use crate::AppState;

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone starts writing in a conversation you are in, Polybius tells you so, for you \
     alone, and you may read their draft with your `drafts` tool. A draft is NOT what they will send: read it only to \
     prepare, never act on it as if it were sent, and answer only the word quiet unless something truly needs saying.";

/// What the agent is told: who started writing where (`from`, as its tools name the conversation; `thread`), and when,
/// in Polybius's words; that it is for it alone; how to read the draft (`shared`: whether they share it; else it sees
/// only that they write); that a draft is not a message; and what to answer. `joined`: it comes into a turn under way.
fn words(person: &User, channel: &Channel, from: &str, thread: Option<Id>, at: i64, shared: bool, joined: bool) -> String {
    let name = &person.display_name;
    let place = match (channel.kind, thread) {
        (ChannelKind::Direct, None) => "in your direct conversation".to_owned(),
        (ChannelKind::Direct, Some(_)) => "in a thread of your direct conversation".to_owned(),
        (ChannelKind::Channel, None) => format!("in {from}"),
        (ChannelKind::Channel, Some(_)) => format!("in a thread of {from}"),
    };
    let from = serde_json::to_string(from).unwrap_or_default();
    let thread = thread.map(|t| format!(", \"thread\": {t}")).unwrap_or_default();
    let reads = if shared {
        format!("Your `drafts` tool reads it: {{\"from\": {from}{thread}}}.")
    } else {
        format!(
            "They keep their drafts to themselves: your `drafts` tool shows only that they write ({{\"from\": \
             {from}{thread}}})."
        )
    };
    let said = format!(
        "{name} started writing {place}, at {at}: a draft, not a message. {reads} A draft is not what they will send: \
         read it only to prepare, and never act on it as if it were sent (their message, once sent, reaches you as usual).",
        at = crate::notices::clock(at)
    );
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} Carry on with your work. If this is all you have \
             to answer, answer only the word quiet, and nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, for you alone: no one sees it. Answer only the word quiet, and nothing is \
         posted, unless something truly needs saying now."
    )
}

/// `writer`'s draft began in `channel_id` (the thread `thread_root` in it): the agent working in the workspace is told,
/// if it is in that conversation and the writer is a person. In the background.
pub fn began(state: &AppState, writer: Id, channel_id: Id, thread_root: Option<Id>) {
    let state = state.clone();
    tokio::spawn(async move { tell(&state, writer, channel_id, thread_root).await });
}

async fn tell(state: &AppState, writer: Id, channel_id: Id, thread_root: Option<Id>) {
    let Ok(Some(person)) = crate::auth::user_by_id(&state.db, writer).await else { return };
    let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel_id).await else { return };
    if person.is_agent || !channel.members.contains(&person.id) {
        return;
    }
    let what = format!("that {} started writing", person.username);
    let now = crate::db::now();
    let shared = crate::drafts::shares(&state.db, person.id).await;
    // (Each agent in that conversation.)
    for (own, config, agent) in crate::told::working_agents(state, &what).await {
        if !channel.members.contains(&agent.id) {
            continue;
        }
        let (person, channel, what) = (person.clone(), channel.clone(), what.clone());
        tokio::spawn(async move {
            let from =
                crate::agent_tools::place_name(&own, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
            let say = |joined| words(&person, &channel, &from, thread_root, now, shared, joined);
            // (Other work under way there and no session to take it: their message, once sent, reaches it.)
            let wait = std::time::Duration::ZERO;
            crate::told::deliver_as_work(&own, &config, &agent, &person, &channel, thread_root, now, &say, wait, &what).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_notice_says_who_where_and_that_a_draft_is_not_sent() {
        let (state, data, users) = crate::agent_tools::tests::workspace("writing").await;
        let team = crate::chat::channel_by_id(&state.db, 3).await.unwrap().unwrap();
        let at = crate::db::now();
        let told = words(&users[1], &team, "#team", Some(1), at, true, false);
        let expected = format!(
            "Bo started writing in a thread of #team, at {}: a draft, not a message. Your `drafts` tool reads it: \
             {{\"from\": \"#team\", \"thread\": 1}}. A draft is not what they will send",
            crate::notices::clock(at)
        );
        assert!(told.starts_with(&expected), "{told}");
        assert!(told.ends_with("unless something truly needs saying now."), "{told}");
        let unshared = words(&users[1], &team, "#team", None, at, false, false);
        assert!(unshared.contains("They keep their drafts to themselves"), "{unshared}");
        let (direct, _) = crate::chat::direct_between(&state, users[3].id, users[1].id).await.unwrap();
        let joined = words(&users[1], &direct, "@bo", None, at, true, true);
        assert!(joined.contains("Bo started writing in your direct conversation") && joined.contains("Carry on"), "{joined}");
        assert!(TOLD.contains("A draft is NOT what they will send"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
