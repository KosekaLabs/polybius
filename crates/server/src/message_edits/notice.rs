//! Telling the agent when a message addressed to it is edited: a message in its direct conversation with someone, a
//! message that mentions it (before the edit or after it), or a message in a conversation or thread where it works on
//! its author's request (a piece of work of theirs under way there, or its live session there for them). Only a
//! person's edit of what the agent had read is told: a message it never read it reads as it is now, and one it read
//! again since the edit it has seen. An edit that newly mentions it asks it, as a new message would
//! (`agents::consider_edit`), and what it is told of that request says enough: such an edit is not told again.
//!
//! Edits close together make one notice: the first edit of a message opens a window of `BURST` (30 seconds), the edits
//! of that message within it join it, and the notice goes when it closes, saying how many there were and when the last
//! was made. It says who edited which message, where, when, and how long after it was posted, and points at the agent's
//! `edits` tool, which shows what changed. It reaches the agent as Polybius tells it something for it alone (see
//! `told`): into the turn of its session at work there, or as a piece of work of its own with the author's rights, once
//! other work there has ended (ten minutes at most). It is how Polybius works: no setting turns it off.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use polybius_protocol::{Channel, ChannelKind, Id, Message, User};

use crate::{AppState, jobs::Place};

/// How long the edits of one message are gathered into one notice, from the first: long enough for a few quick
/// fixes, short enough for the change still to matter.
pub const BURST: Duration = Duration::from_secs(30);
/// How long the notice waits for other work under way where it goes to end.
const WAIT_AT_MOST: Duration = Duration::from_secs(10 * 60);

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone edits a message addressed to you that you had read (in your direct \
     conversation with them, one that mentions you, or one where you work for them), Polybius tells you so, for you \
     alone. Read what changed with your `edits` tool rather than the whole message again; act on it only if it changes \
     what you did or are doing for them, and otherwise answer only the word quiet.";

/// The edits of one message gathered into one notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burst {
    /// How many.
    pub edits: usize,
    /// When the last was made.
    pub last_at: i64,
    /// The message's text before the first of them.
    pub before: String,
    /// Whether one of them newly mentioned the agent (and so asked it).
    pub asked: bool,
}

/// The windows open, by message.
static OPEN: LazyLock<Mutex<HashMap<Id, Burst>>> = LazyLock::new(Mutex::default);

fn open() -> MutexGuard<'static, HashMap<Id, Burst>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Adds an edit of the message `id` made at `at` (its text `before` it; `asked`: it newly mentioned the agent) to the
/// window open for it, or opens one: whether it opened one.
fn gather(open: &mut HashMap<Id, Burst>, id: Id, at: i64, before: &str, asked: bool) -> bool {
    match open.get_mut(&id) {
        Some(burst) => {
            burst.edits += 1;
            burst.last_at = burst.last_at.max(at);
            burst.asked |= asked;
            false
        }
        None => {
            open.insert(id, Burst { edits: 1, last_at: at, before: before.to_owned(), asked });
            true
        }
    }
}

/// `editor` edited `message` in `channel` (its text `before` the edit): the agent is told once the window of edits it
/// opens or joins closes, if the message is addressed to it and it had read it. In the background.
pub fn edited(state: &AppState, channel: &Channel, message: &Message, before: &str, editor: &User) {
    if crate::agents::configured().is_none() || editor.is_agent || message.author_id != editor.id {
        return;
    }
    let (state, channel, message, before, editor) =
        (state.clone(), channel.clone(), message.clone(), before.to_owned(), editor.clone());
    tokio::spawn(async move {
        // (An edit that newly mentions an agent asks it: that is a request, see `agents::consider_edit`.)
        let agents = crate::agents::all(&state).await;
        let asked = agents.iter().any(|a| crate::agents::newly_addressed(&before, &message.body, &channel, &a.username));
        let at = message.edited_at.unwrap_or_else(crate::db::now);
        if !gather(&mut open(), message.id, at, &before, asked) {
            return;
        }
        let id = message.id;
        tokio::time::sleep(BURST).await;
        let Some(burst) = open().remove(&id) else { return };
        tell(&state, &editor, id, &burst).await;
    });
}

/// What the agent's instructions say of a transcript that comes in after it read the message.
pub const TRANSCRIBED: &str = "\n\nWhen you read a voice message addressed to you before its transcript was in (it \
     shows as \"no transcript yet\"), Polybius tells you once it is, for you alone: read the message again with `read` \
     (the notice says how) and do what it asks, as you would have with its transcript there.";

/// The server set the last missing transcript of a voice recording of the message `id`: each agent it is addressed to
/// (see `addressed`) that had read it before, without it, is told, as of an edit (see `told`); a message whose other
/// recordings still wait for theirs tells no one yet. In the background.
pub fn transcribed(state: &AppState, id: Id) {
    if crate::agents::configured().is_none() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let Ok(Some(message)) = crate::chat::message_by_id(&state.db, id).await else { return };
        let waiting = message
            .attachments
            .iter()
            .any(|a| a.kind == polybius_protocol::AttachmentKind::Voice && a.transcript.is_none());
        let Ok(Some(author)) = crate::auth::user_by_id(&state.db, message.author_id).await else { return };
        let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, message.channel_id).await else { return };
        if waiting || author.is_agent || channel.archived_at.is_some() {
            return;
        }
        let at = crate::db::now();
        let what = format!("that the transcript of message {id} is in");
        for (own, config, agent) in crate::told::working_agents(&state, &what).await {
            let state = &own;
            let work = work_of(agent.id);
            let Some(place) = addressed(&channel, &message, &message.body, agent.id, &config.username, author.id, &work)
            else {
                continue;
            };
            if !matches!(read_before(state, agent.id, &message, at).await, Ok(true)) {
                continue;
            }
            let from =
                crate::agent_tools::place_name(state, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
            let say = |joined| transcript_words(&author, &channel, &from, &message, joined);
            crate::told::deliver_as_work(state, &config, &agent, &author, &channel, place.1, at, &say, WAIT_AT_MOST, &what)
                .await;
        }
    });
}

/// What the agent is told of a transcript come in after it read the message: whose voice message, where (`from`, as
/// its tools name the conversation), how to read it again, and what to do. `joined`: it comes into a turn under way.
fn transcript_words(author: &User, channel: &Channel, from: &str, message: &Message, joined: bool) -> String {
    let name = &author.display_name;
    let place = match (channel.kind, message.thread_root) {
        (ChannelKind::Direct, None) => "in your direct conversation".to_owned(),
        (ChannelKind::Direct, Some(_)) => "in a thread of your direct conversation".to_owned(),
        (ChannelKind::Channel, None) => format!("in {from}"),
        (ChannelKind::Channel, Some(_)) => format!("in a thread of {from}"),
    };
    let how = match message.thread_root {
        Some(root) => format!("{{\"from\": \"{from}\", \"thread\": {root}, \"before\": {}, \"limit\": 1}}", message.id + 1),
        None => format!("{{\"from\": \"{from}\", \"before\": {}, \"limit\": 1}}", message.id + 1),
    };
    let said = format!(
        "The transcript of {name}'s voice message {id} {place} is in now; it was not yet when you read it. Read the \
         message again with your `read` tool ({how}).",
        id = message.id
    );
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} Do what it asks of you as you continue, as you \
             would have with its transcript there. If this is all you have to answer, answer only the word quiet, and \
             nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, for you alone: no one sees it. Do what it asks of you here, if you have not \
         already; if nothing is left to do, answer only the word quiet, and nothing is posted."
    )
}

/// Tells the agent working in the workspace of the edits `burst` of the message `id` by its author `editor`, if it is
/// to be told (see `to_tell`).
async fn tell(state: &AppState, editor: &User, id: Id, burst: &Burst) {
    if burst.asked {
        return;
    }
    let what = format!("that {} edited message {id}", editor.username);
    // (Each agent it was addressed to, that had read it.)
    for (own, config, agent) in crate::told::working_agents(state, &what).await {
        let state = &own;
        let work = work_of(agent.id);
        let Some((channel, message, place)) = to_tell(state, &agent, &config.username, editor, id, burst, &work).await else {
            continue;
        };
        let from =
            crate::agent_tools::place_name(state, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
        let say = |joined| words(editor, &channel, &from, &message, burst, joined);
        let at = burst.last_at;
        crate::told::deliver_as_work(state, &config, &agent, editor, &channel, place.1, at, &say, WAIT_AT_MOST, &what).await;
    }
}

/// Whether, and where, `agent` (named `username`) is told of the edits `burst` of the message `id` by its author
/// `editor` (`work`: the places of the agent's work under way, each with whom it is for): the message (still there, in
/// a conversation not archived), its conversation and the place, when the message is addressed to the agent (see
/// `addressed`) and the agent had read it before the edits and not since. None otherwise.
async fn to_tell(
    state: &AppState,
    agent: &User,
    username: &str,
    editor: &User,
    id: Id,
    burst: &Burst,
    work: &[(Place, Id)],
) -> Option<(Channel, Message, Place)> {
    let message = crate::chat::message_by_id(&state.db, id).await.ok().flatten()?;
    let channel = crate::chat::channel_by_id(&state.db, message.channel_id).await.ok().flatten()?;
    if channel.archived_at.is_some() || message.author_id != editor.id {
        return None;
    }
    let place = addressed(&channel, &message, &burst.before, agent.id, username, editor.id, work)?;
    match read_before(state, agent.id, &message, burst.last_at).await {
        Ok(true) => Some((channel, message, place)),
        Ok(false) => None,
        Err(e) => {
            tracing::warn!("Whether the agent read message {id} cannot be told: {e}");
            None
        }
    }
}

/// The places of the agent's work under way (`agent`: its id), each with whom it is for: its pieces of work, and its
/// live sessions.
fn work_of(agent: Id) -> Vec<(Place, Id)> {
    let jobs = crate::jobs::snapshot().into_iter().filter(|job| job.user_id == agent);
    let mut work: Vec<(Place, Id)> = jobs.map(|job| ((job.channel_id, job.thread_root), job.asker_id)).collect();
    let sessions = crate::resident::live_seats().into_iter().filter(|seat| seat.agent == agent);
    work.extend(sessions.filter_map(|seat| crate::resident::asker(seat).map(|asker| (seat.place, asker))));
    work
}

/// The places that show a message: the conversation outside threads, or its thread; and, for a message outside
/// threads, the thread it may have begun.
fn places_showing(message: &Message) -> Vec<Place> {
    let mut places = vec![(message.channel_id, message.thread_root)];
    if message.thread_root.is_none() {
        places.push((message.channel_id, Some(message.id)));
    }
    places
}

/// Where the agent (`agent`, named `username`) is told of an edit of `message` in `channel` (its text `before` the
/// edits) by its author `editor`, if the message is addressed to it: where it works on the editor's request, if it does
/// in a place showing the message (`work`: the places of its work under way, each with whom it is for); else where it
/// answers the message, if it is in its direct conversation with them or mentions it, before the edits or after. None
/// otherwise, and when the agent is not in the conversation.
fn addressed(
    channel: &Channel,
    message: &Message,
    before: &str,
    agent: Id,
    username: &str,
    editor: Id,
    work: &[(Place, Id)],
) -> Option<Place> {
    if !channel.members.contains(&agent) {
        return None;
    }
    let showing = places_showing(message);
    if let Some((place, _)) = work.iter().find(|(place, asker)| *asker == editor && showing.contains(place)) {
        return Some(*place);
    }
    let direct = channel.kind == ChannelKind::Direct;
    let mentions = crate::agents::mentions(before, username) || crate::agents::mentions(&message.body, username);
    (direct || mentions).then(|| crate::agents::place_of(channel, message))
}

/// Whether the agent (`agent`) had read `message` before its edits (the last made at `last_at`), and not since: its
/// read mark in a place showing it is at or past it, and it last read there before the edit.
async fn read_before(state: &AppState, agent: Id, message: &Message, last_at: i64) -> crate::error::ApiResult<bool> {
    let mut read = false;
    for (channel_id, thread_root) in places_showing(message) {
        if let Some((mark, read_at)) = crate::reads::last_read(&state.db, agent, channel_id, thread_root).await?
            && mark >= message.id
        {
            if read_at >= last_at {
                return Ok(false);
            }
            read = true;
        }
    }
    Ok(read)
}

/// What the agent is told: who edited which message, where (`from`, as its tools name the conversation), how many
/// times, when the last time, and how long after it was posted, in Polybius's words; how to see what changed; that it is
/// for it alone; and what to answer. `joined`: it comes into a turn under way.
fn words(editor: &User, channel: &Channel, from: &str, message: &Message, burst: &Burst, joined: bool) -> String {
    let name = &editor.display_name;
    let place = match (channel.kind, message.thread_root) {
        (ChannelKind::Direct, None) => "in your direct conversation".to_owned(),
        (ChannelKind::Direct, Some(_)) => "in a thread of your direct conversation".to_owned(),
        (ChannelKind::Channel, None) => format!("in {from}"),
        (ChannelKind::Channel, Some(_)) => format!("in a thread of {from}"),
    };
    let last = crate::notices::clock(burst.last_at);
    let times = match burst.edits {
        1 => format!("at {last}"),
        n => format!("{n} times in a row, the last at {last}"),
    };
    let after = super::after_posting(burst.last_at - message.created_at);
    let said = format!(
        "{name} edited message {id} {place} {times}, {after} after it was posted; you had read it before. Your `edits` \
         tool shows what changed ({{\"message\": {id}}}): read that rather than the whole message again.",
        id = message.id
    );
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} If the change matters to what you are doing for \
             {name}, take it into account; otherwise carry on with your work. If this is all you have to answer, answer \
             only the word quiet, and nothing is posted."
        );
    }
    format!(
        "{said} Polybius tells you so here, for you alone: no one sees it. If the change matters to what you did or said \
         for {name}, act on it here; otherwise answer only the word quiet, and nothing is posted."
    )
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        extract::{Path, State},
    };
    use polybius_protocol::{EditMessage, NewMessage};

    use super::*;
    use crate::auth::CurrentUser;

    fn burst(before: &str, last_at: i64) -> Burst {
        Burst { edits: 1, last_at, before: before.into(), asked: false }
    }

    #[test]
    fn edits_close_together_make_one_notice() {
        let mut open = HashMap::new();
        assert!(gather(&mut open, 7, 1_000, "First.", false));
        assert!(!gather(&mut open, 7, 5_000, "Second.", false));
        assert!(!gather(&mut open, 7, 9_000, "Third.", true));
        // Another message has a window of its own.
        assert!(gather(&mut open, 8, 2_000, "Other.", false));
        let seven = open.remove(&7).unwrap();
        assert_eq!(seven, Burst { edits: 3, last_at: 9_000, before: "First.".into(), asked: true });
        assert_eq!(open[&8].edits, 1);
        // Once the window closed (its notice gone), the next edit opens another.
        assert!(gather(&mut open, 7, 40_000, "Fourth.", false));
        assert_eq!(open[&7].edits, 1);
        assert_eq!(BURST, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn the_notice_says_who_which_where_when_and_how_to_see_it() {
        let (state, data, users) = crate::agent_tools::tests::workspace("edit-notice-words").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let say = NewMessage { body: "Hello.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (message, _) = crate::chat::post_anchored(&state, direct.id, ada, say, None).await.unwrap();
        let at = message.created_at + 4 * 60_000 + 10_000;
        let told = words(ada, &direct, "@ada", &message, &burst("", at), false);
        let expected = format!(
            "Ada edited message {} in your direct conversation at {}, 4 min after it was posted; you had read it \
             before. Your `edits` tool shows what changed ({{\"message\": {}}}): read that rather than the whole \
             message again. Polybius tells you so here, for you alone",
            message.id,
            crate::notices::clock(at),
            message.id
        );
        assert!(told.starts_with(&expected), "{told}");
        assert!(told.ends_with("otherwise answer only the word quiet, and nothing is posted."), "{told}");
        let team = crate::chat::channel_by_id(&state.db, 3).await.unwrap().unwrap();
        let reply = Message { thread_root: Some(1), ..message.clone() };
        let several = Burst { edits: 3, ..burst("", message.created_at + 40_000) };
        let joined = words(ada, &team, "#team", &reply, &several, true);
        let expected = format!(
            "Polybius tells you, for you alone (no one sees this): Ada edited message {} in a thread of #team 3 times in a \
             row, the last at ",
            message.id
        );
        assert!(joined.starts_with(&expected), "{joined}");
        assert!(joined.contains(", 40 s after it was posted;") && joined.contains("carry on with your work"), "{joined}");
        assert!(TOLD.contains("`edits`") && TOLD.contains("rather than the whole message again"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_transcript_come_in_late_says_how_to_read_the_message_again() {
        let (state, data, users) = crate::agent_tools::tests::workspace("transcript-notice-words").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let say = NewMessage { body: "Listen.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (message, _) = crate::chat::post_anchored(&state, direct.id, ada, say, None).await.unwrap();
        let told = transcript_words(ada, &direct, "@ada", &message, false);
        let expected = format!(
            "The transcript of Ada's voice message {id} in your direct conversation is in now; it was not yet when you \
             read it. Read the message again with your `read` tool ({{\"from\": \"@ada\", \"before\": {}, \"limit\": 1}}).",
            message.id + 1,
            id = message.id
        );
        assert!(told.starts_with(&expected), "{told}");
        let team = crate::chat::channel_by_id(&state.db, 3).await.unwrap().unwrap();
        let reply = Message { thread_root: Some(1), ..message.clone() };
        let joined = transcript_words(ada, &team, "#team", &reply, true);
        assert!(joined.starts_with("Polybius tells you, for you alone (no one sees this): "), "{joined}");
        assert!(joined.contains("in a thread of #team") && joined.contains("\"thread\": 1"), "{joined}");
        assert!(TRANSCRIBED.contains("no transcript yet") && TRANSCRIBED.contains("`read`"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn told_for_its_direct_conversation_a_mention_and_its_work_only() {
        let (state, data, users) = crate::agent_tools::tests::workspace("edit-notices").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let say =
            |body: &str, thread_root| NewMessage { body: body.into(), thread_root, attachments: Vec::new(), anchor: None };
        let edit = async |who: &User, id: Id, body: &str| {
            let form = Json(EditMessage { body: body.into(), attachments: Vec::new(), remove: Vec::new() });
            let _ = crate::chat::edit_message(State(state.clone()), CurrentUser(who.clone()), Path(id), form).await.unwrap();
        };
        let read_all = async |channel: &Channel, thread_root: Option<Id>, up_to: Id| {
            crate::reads::mark(&state, agent.id, channel, thread_root, up_to).await;
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(5));
        let told = async |who: &User, message: &Message, before: &str, work: &[(Place, Id)]| {
            let message = crate::chat::message_by_id(&state.db, message.id).await.unwrap().unwrap();
            let burst = burst(before, message.edited_at.unwrap());
            to_tell(&state, agent, "claude", who, message.id, &burst, work).await.map(|(_, _, place)| place)
        };

        // Ada's direct conversation with the agent: told once it had read the message, where it is.
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        let (asks, _) = crate::chat::post_anchored(&state, direct.id, ada, say("Deploy the site.", None), None).await.unwrap();
        edit(ada, asks.id, "Deploy the site, please.").await;
        assert_eq!(told(ada, &asks, "Deploy the site.", &[]).await, None, "never read: it reads it as it is now");
        read_all(&direct, None, asks.id).await;
        pause().await;
        edit(ada, asks.id, "Deploy the labs site.").await;
        assert_eq!(told(ada, &asks, "Deploy the site, please.", &[]).await, Some((direct.id, None)));
        // Read again since (with `read`, which marks it so): it has seen the edit.
        pause().await;
        crate::reads::reread(&state.db, agent.id, direct.id, None, crate::db::now()).await;
        assert_eq!(told(ada, &asks, "Deploy the site, please.", &[]).await, None);
        // The agent writing there afterwards is not reading it: an edit before its message is still new to it.
        pause().await;
        edit(ada, asks.id, "Deploy both sites.").await;
        pause().await;
        crate::chat::post_anchored(&state, direct.id, agent, say("On it.", None), None).await.unwrap();
        assert_eq!(told(ada, &asks, "Deploy the labs site.", &[]).await, Some((direct.id, None)));

        // A mention in #general (Ada, Bo, the agent), before the edit or after it: told in its thread.
        let general = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let (mention, _) =
            crate::chat::post_anchored(&state, 1, bo, say("@claude look at the logo", None), None).await.unwrap();
        read_all(&general, None, mention.id).await;
        pause().await;
        edit(bo, mention.id, "look at the logo").await;
        assert_eq!(told(bo, &mention, "@claude look at the logo", &[]).await, Some((1, Some(mention.id))));
        // An unrelated message in a channel: not told, though read.
        let (plain, _) = crate::chat::post_anchored(&state, 1, bo, say("Lunch at noon.", None), None).await.unwrap();
        read_all(&general, None, plain.id).await;
        pause().await;
        edit(bo, plain.id, "Lunch at one.").await;
        assert_eq!(told(bo, &plain, "Lunch at noon.", &[]).await, None);
        // Unless the agent works on Bo's request in a place showing it: told there. Someone else's work is not Bo's.
        assert_eq!(told(bo, &plain, "Lunch at noon.", &[((1, Some(plain.id)), bo.id)]).await, Some((1, Some(plain.id))));
        assert_eq!(told(bo, &plain, "Lunch at noon.", &[((1, None), ada.id)]).await, None);
        assert_eq!(told(bo, &plain, "Lunch at noon.", &[((1, Some(99)), bo.id)]).await, None);
        // A reply in a thread where it works for Bo.
        let (reply, _) =
            crate::chat::post_anchored(&state, 1, bo, say("Round, I think.", Some(mention.id)), None).await.unwrap();
        read_all(&general, Some(mention.id), reply.id).await;
        pause().await;
        edit(bo, reply.id, "Square, I think.").await;
        assert_eq!(told(bo, &reply, "Round, I think.", &[]).await, None);
        assert_eq!(told(bo, &reply, "Round, I think.", &[((1, Some(mention.id)), bo.id)]).await, Some((1, Some(mention.id))));

        // A conversation the agent is not in (Bo and Cy's): never.
        let between = crate::chat::channel_by_id(&state.db, 4).await.unwrap().unwrap();
        let theirs = crate::chat::message_by_id(&state.db, 3).await.unwrap().unwrap();
        assert_eq!(addressed(&between, &theirs, "@claude", agent.id, "claude", bo.id, &[((4, None), bo.id)]), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
