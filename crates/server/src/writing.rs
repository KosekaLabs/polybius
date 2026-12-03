//! Telling an agent that someone is writing to it: a person's message box goes from empty to not empty in their direct
//! conversation with the agent (the first character typed, a file attached, a recording begun), or, in a channel (or a
//! thread in one), their draft comes to mention the agent (`@handle`; each agent it mentions is told). Editing it
//! further tells nothing again; only once the box was emptied does the next start tell it anew. The agent never sees
//! the draft itself (drafts would only clutter its context): it is told only that someone writes to it,
//! and their message, once sent, reaches it as usual, with its own notice.
//!
//! It is told only into the turn of its session at work there (see `work::tell_turn`): never in a turn of its own,
//! which would read its whole context again for a notice that needs nothing done. With no turn under way there, it is
//! not told: the message, once sent, is what reaches it.

use polybius_protocol::{Channel, ChannelKind, Id, OldId, User};

use crate::AppState;

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone starts writing to you (in your direct conversation with them, or a message \
     that mentions you in a channel) while a turn of yours runs there, Polybius tells you so, for you alone. It is not a \
     message: their message, once sent, reaches you as usual. Carry on with your work meanwhile. Your `presence` tool \
     says who is writing to you now, whenever you want to know.";

/// What the agent is told: who started writing to it where (`from`, as its tools name the conversation; `thread`), and
/// when, in Polybius's words; that it is for it alone and not a message.
fn words(person: &User, channel: &Channel, from: &str, thread: Option<Id>, at: i64) -> String {
    let name = &person.display_name;
    let place = match (channel.kind, thread) {
        (ChannelKind::Direct, None) => "in your direct conversation".to_owned(),
        (ChannelKind::Direct, Some(_)) => "in a thread of your direct conversation".to_owned(),
        (ChannelKind::Channel, None) => format!("in {from}, a message that mentions you"),
        (ChannelKind::Channel, Some(_)) => format!("in a thread of {from}, a message that mentions you"),
    };
    format!(
        "Polybius tells you, for you alone (no one sees this): {name} started writing to you {place}, at {at}. It is \
         not sent yet: once it is, it reaches you as usual. Carry on with your work.",
        at = crate::notices::clock(at)
    )
}

/// `writer`'s draft began in `channel_id` (the thread `thread_root` in it): an agent whose direct conversation it is
/// is told, if the writer is a person. In the background.
pub fn began(state: &AppState, writer: OldId, channel_id: Id, thread_root: Option<Id>) {
    let state = state.clone();
    tokio::spawn(async move { tell(&state, writer, channel_id, thread_root, None).await });
}

/// `writer`'s draft in the channel `channel_id` came to mention the agents `agents` (their ids): each is told, if the
/// writer is a person. In the background.
pub fn mentioned(state: &AppState, writer: OldId, channel_id: Id, thread_root: Option<Id>, agents: Vec<OldId>) {
    if agents.is_empty() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move { tell(&state, writer, channel_id, thread_root, Some(agents)).await });
}

/// The agents among `agents` (all of them: `(id, handle)`) a draft newly mentions, from `before` to `after`.
pub fn newly_mentioned(agents: &[(OldId, String)], before: &str, after: &str) -> Vec<OldId> {
    if !after.contains('@') {
        return Vec::new();
    }
    agents
        .iter()
        .filter(|(_, handle)| polybius_protocol::mentions(after, handle) && !polybius_protocol::mentions(before, handle))
        .map(|(id, _)| *id)
        .collect()
}

/// Tells the agents concerned that `writer` writes to them: the agent of a direct conversation (`only` none), or those
/// a channel's draft mentions (`only`).
async fn tell(state: &AppState, writer: OldId, channel_id: Id, thread_root: Option<Id>, only: Option<Vec<OldId>>) {
    let Ok(Some(person)) = crate::auth::user_by_id(&state.db, writer).await else { return };
    let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel_id).await else { return };
    if person.is_agent || !channel.members.contains(&person.id) {
        return;
    }
    let now = crate::db::now();
    for agent in crate::agents::all(state).await {
        let concerned = match (&only, channel.kind) {
            (None, ChannelKind::Direct) => channel.members.contains(&agent.id),
            (Some(agents), ChannelKind::Channel) => agents.contains(&agent.id),
            _ => false,
        };
        if !concerned {
            continue;
        }
        let place = (channel.id, thread_root);
        let from =
            crate::agent_tools::place_name(state, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
        let said = words(&person, &channel, &from, thread_root, now);
        if crate::work::tell_turn(place, agent.id, &said).await {
            tracing::info!("{} is told in its turn that {} writes to it", agent.username, person.username);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    #[tokio::test]
    async fn the_notice_says_who_writes_where_and_that_it_is_not_sent() {
        let (state, data, users) = crate::agent_tools::tests::workspace("writing").await;
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let at = crate::db::now();
        let told = words(&users[1], &team, "#team", Some(crate::ids::m(1)), at);
        let expected = format!(
            "Polybius tells you, for you alone (no one sees this): Bo started writing to you in a thread of #team, a \
             message that mentions you, at {}. It is not sent yet",
            crate::notices::clock(at)
        );
        assert!(told.starts_with(&expected), "{told}");
        let (direct, _) = crate::chat::direct_between(&state, users[3].id, users[1].id).await.unwrap();
        let direct = words(&users[1], &direct, "@bo", None, at);
        assert!(direct.contains("Bo started writing to you in your direct conversation") && !direct.contains("draft"));
        assert!(!TOLD.contains("`drafts`"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn only_a_new_mention_of_an_agent_tells_it() {
        let agents = [(9, "claude".to_owned()), (10, "aria".to_owned())];
        assert_eq!(newly_mentioned(&agents, "", "hello"), Vec::<OldId>::new());
        assert_eq!(newly_mentioned(&agents, "hello", "hello @claude"), [9]);
        assert_eq!(newly_mentioned(&agents, "hello @claude", "hello @claude and @aria"), [10]);
        assert_eq!(newly_mentioned(&agents, "hello @claude and @aria", "hello @claude and @aria!"), Vec::<OldId>::new());
        assert_eq!(newly_mentioned(&agents, "", "@claudette"), Vec::<OldId>::new());
    }
}
