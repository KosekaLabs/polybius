//! Notices: how people's messages reach the agent. When someone asks it in a place (its direct conversation with
//! them, or a channel's thread where they mention it), the agent is not handed what was said there: it gets a notice,
//! saying who wrote, where, how many new messages there are and when, with the arguments of its `read` tool that read
//! them, and it reads them itself, when it chooses (at once, or once the step under way is done). A message that comes
//! while a resident session works goes into its turn the same way, as a notice of its own. A notice never holds what
//! the messages say.
//!
//! What is new to the agent in a place is what came after its read mark there (see `reads`), its own messages
//! included, and what it read there and was edited since. Its mark moves only when it reads, so what is new stays right
//! however many notices came before it read, and each notice counts all that is new then. Polybius's own words (the
//! scheduled wake-ups, a restart coming, approvals, reminders) are not notices: they come as they are.

use std::collections::HashSet;

use polybius_protocol::{Channel, ChannelKind, Id, Message, MessageAt, OldId, User};

use crate::{AppState, jobs::Place};

/// What is new to a party in a place since it last read it.
pub struct News {
    /// The messages, oldest first: those it read and were edited since, then those after its mark (the newest
    /// `limit` of them).
    pub messages: Vec<Message>,
    /// Which of them it had read, and were edited since.
    pub edited: HashSet<Id>,
    /// How many messages after its mark were left out, older than those given.
    pub left_out: usize,
    /// The newest message after its mark: where its mark goes once it has read them.
    pub newest: Option<MessageAt>,
}

impl News {
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// What is new to `reader` in a place since it last read it: the messages after its mark (the newest `limit` of them),
/// and those up to it edited since it moved. All of the place, when it never read it.
pub async fn news(state: &AppState, reader: OldId, (channel_id, thread_root): Place, limit: i64) -> Result<News, String> {
    let failed = |e: crate::error::ApiError| format!("Polybius could not read it ({e}).");
    let read = crate::reads::last_read(&state.db, reader, channel_id, thread_root).await.map_err(failed)?;
    // (Never read: from the first.)
    let (mark, read_at) = read.map_or((0, 0), |(mark, at)| (mark.at, at));
    let after = crate::chat::messages_after(&state.db, channel_id, thread_root, mark, limit).await.map_err(failed)?;
    let all = crate::chat::senders_after(&state.db, channel_id, thread_root, mark).await.map_err(failed)?.len();
    let mut messages = match read {
        Some(_) => crate::chat::edited_after(&state.db, channel_id, thread_root, mark, read_at).await.map_err(failed)?,
        None => Vec::new(),
    };
    let edited = messages.iter().map(|m| m.id).collect();
    let newest = after.last().map(Message::at);
    let left_out = all.saturating_sub(after.len());
    messages.extend(after);
    Ok(News { messages, edited, left_out, newest })
}

/// What a notice says of what is new in a place.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    /// The others' new messages (the agent's own and commit notices aside).
    count: usize,
    /// Who wrote them, in the order they first wrote.
    authors: Vec<String>,
    /// When the newest of them was posted.
    newest_at: Option<i64>,
    /// The device the newest of them was sent from, in words (see `agent_tools::device_words`), if known.
    newest_from: Option<String>,
    /// The others' messages it had read, edited since.
    edited: usize,
    /// It had read the place before.
    read_before: bool,
}

/// The notice the agent (`agent`) gets when `asker` asks it in `place` of `channel` with the message `request`
/// (`resuming`: its session there goes on; a new one is told it may read what came before). None when its `read` tool
/// cannot name the place (a conversation with no one else), or what is new cannot be read: it is then given the
/// conversation itself.
pub async fn notice(
    state: &AppState,
    agent: &User,
    channel: &Channel,
    place: Place,
    asker: &User,
    request: &Message,
    resuming: bool,
) -> Option<String> {
    let from = crate::agent_tools::place_name(state, channel, agent.id).await?;
    let summary = summary(state, agent.id, place).await.inspect_err(|problem| tracing::warn!("{problem}")).ok()?;
    let whereabouts = match (channel.kind, place.1) {
        (ChannelKind::Direct, None) => "wrote to you in your direct conversation".to_owned(),
        (ChannelKind::Direct, Some(_)) => "wrote to you in a thread of your direct conversation".to_owned(),
        (ChannelKind::Channel, Some(_)) => format!("mentioned you in a thread of {from}"),
        (ChannelKind::Channel, None) => format!("mentioned you in {from}"),
    };
    let who = writer(state, asker, request).await;
    let notice = Notice {
        who: &who,
        whereabouts: &whereabouts,
        from: &from,
        thread: place.1,
        request: request.id,
        hint: !resuming && summary.read_before,
    };
    Some(notice.in_words(&summary, &clock))
}

/// Who asked, as a notice names them: the asker, or the agent that wrote the request for them ("Claude (an agent, for
/// Ada)").
pub(crate) async fn writer(state: &AppState, asker: &User, request: &Message) -> String {
    if request.author_id == asker.id {
        return asker.display_name.clone();
    }
    match crate::auth::user_by_id(&state.db, request.author_id).await {
        Ok(Some(author)) if author.is_agent => format!("{} (an agent, for {})", author.display_name, asker.display_name),
        _ => asker.display_name.clone(),
    }
}

/// What is new to `reader` in a place, as a notice says it.
async fn summary(state: &AppState, reader: OldId, (channel_id, thread_root): Place) -> Result<Summary, String> {
    let failed = |e: crate::error::ApiError| format!("What is new in channel {channel_id} could not be read: {e}");
    let read = crate::reads::last_read(&state.db, reader, channel_id, thread_root).await.map_err(failed)?;
    let (mark, read_at) = read.map_or((0, 0), |(mark, at)| (mark.at, at));
    let senders = crate::chat::senders_after(&state.db, channel_id, thread_root, mark).await.map_err(failed)?;
    let others: Vec<(Id, OldId, i64)> = senders
        .into_iter()
        .filter(|(_, author, _, notice)| *author != reader && !notice)
        .map(|(id, a, at, _)| (id, a, at))
        .collect();
    let newest_from = match others.last() {
        Some((id, ..)) => crate::chat::message_by_id(&state.db, *id)
            .await
            .map_err(failed)?
            .and_then(|m| m.sent_from)
            .map(|d| crate::agent_tools::device_words(&d)),
        None => None,
    };
    let edited = match read {
        Some(_) => crate::chat::edited_after(&state.db, channel_id, thread_root, mark, read_at).await.map_err(failed)?,
        None => Vec::new(),
    };
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let name = |id: OldId| users.iter().find(|u| u.id == id).map_or("Someone".to_owned(), |u| u.display_name.clone());
    let mut authors: Vec<String> = Vec::new();
    for (_, author, _) in &others {
        let author = name(*author);
        if !authors.contains(&author) {
            authors.push(author);
        }
    }
    Ok(Summary {
        count: others.len(),
        authors,
        newest_at: others.last().map(|(_, _, at)| *at),
        newest_from,
        edited: edited.iter().filter(|m| m.author_id != reader && m.push.is_none()).count(),
        read_before: read.is_some(),
    })
}

/// A notice, before it is put in words.
struct Notice<'a> {
    /// Who asked.
    who: &'a str,
    /// What they did, and where ("wrote to you in your direct conversation").
    whereabouts: &'a str,
    /// The place as `read` takes it (`@ada`, `#design`).
    from: &'a str,
    thread: Option<Id>,
    /// The message that asks.
    request: Id,
    /// The agent's session there is new, and it read the place before: it may read what came before too.
    hint: bool,
}

impl Notice<'_> {
    /// The notice in words, with `clock` saying a time.
    fn in_words(&self, summary: &Summary, clock: &dyn Fn(i64) -> String) -> String {
        let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        let mut parts = Vec::new();
        if summary.count > 0 {
            parts.push(plural(summary.count, "new message", "new messages"));
        }
        if summary.edited > 0 {
            parts.push(plural(summary.edited, "message you had read, edited since", "messages you had read, edited since"));
        }
        let mut what = parts.join(" and ");
        if summary.authors.iter().any(|a| a != self.who) {
            what.push_str(&format!(", from {}", listed(&summary.authors)));
        }
        if let (true, Some(at)) = (summary.count > 0, summary.newest_at) {
            what.push_str(&format!(", the last at {}", clock(at)));
            if let Some(device) = &summary.newest_from {
                what.push_str(&format!(" from {device}"));
            }
        }
        let thread = self.thread.map(|t| format!(", \"thread\": \"{t}\"")).unwrap_or_default();
        let from = serde_json::to_string(self.from).unwrap_or_default();
        let read = if what.is_empty() {
            what = format!("message {}, which you have read already", self.request);
            format!("Read it again with your `read` tool if you need to: {{\"from\": {from}{thread}}}.")
        } else {
            let them = if summary.count + summary.edited == 1 { "it" } else { "them" };
            format!("Read {them} with your `read` tool: {{\"from\": {from}{thread}, \"new\": true}}.")
        };
        let hint = if self.hint {
            " Your session is new: if you need what came before here, read it too (`new` false, and `before` to page back)."
        } else {
            ""
        };
        format!("{} {} ({what}). {read}{hint}", self.who, self.whereabouts)
    }
}

/// Names in a list: "Ada", "Ada and Bo", "Ada, Bo and Cy".
fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A time as a notice says it, in UTC: to the minute today, with its date before.
pub(crate) fn clock(at: i64) -> String {
    let (when, today) = (crate::db::utc(at), crate::db::utc(crate::db::now()));
    if when[..10] == today[..10] { format!("{} UTC", &when[11..16]) } else { format!("{} UTC", &when[..16]) }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::NewMessage;

    use super::*;
    use crate::ids::{c, m};


    fn said(notice: &Notice, summary: &Summary) -> String {
        notice.in_words(summary, &|at| format!("{}:00 UTC", at))
    }

    fn summary(count: usize, authors: &[&str], edited: usize) -> Summary {
        Summary {
            count,
            authors: authors.iter().map(|a| (*a).to_owned()).collect(),
            newest_at: (count > 0).then_some(18),
            newest_from: None,
            edited,
            read_before: true,
        }
    }

    #[test]
    fn notices_say_who_where_how_many_and_when() {
        let direct = Notice {
            who: "Ada",
            whereabouts: "wrote to you in your direct conversation",
            from: "@ada",
            thread: None,
            request: m(812),
            hint: false,
        };
        assert_eq!(
            said(&direct, &summary(2, &["Ada"], 0)),
            "Ada wrote to you in your direct conversation (2 new messages, the last at 18:00 UTC). Read them with your \
             `read` tool: {\"from\": \"@ada\", \"new\": true}."
        );
        let thread = Notice {
            who: "Bo",
            whereabouts: "mentioned you in a thread of #design",
            from: "#design",
            thread: Some(m(123)),
            request: m(130),
            hint: false,
        };
        assert_eq!(
            said(&thread, &summary(1, &["Bo"], 0)),
            format!(
                "Bo mentioned you in a thread of #design (1 new message, the last at 18:00 UTC). Read it with your \
                 `read` tool: {{\"from\": \"#design\", \"thread\": \"{}\", \"new\": true}}.",
                m(123)
            )
        );
        // Several people, edits, a new session: one notice says it all.
        let several = said(&Notice { hint: true, ..thread }, &summary(3, &["Cy", "Bo", "Ada"], 1));
        assert_eq!(
            several,
            format!(
                "Bo mentioned you in a thread of #design (3 new messages and 1 message you had read, edited since, \
                 from Cy, Bo and Ada, the last at 18:00 UTC). Read them with your `read` tool: {{\"from\": \
                 \"#design\", \"thread\": \"{}\", \"new\": true}}. Your session is new: if you need what came \
                 before here, read it too (`new` false, and `before` to page back).",
                m(123)
            )
        );
        // The device the last was sent from, when known.
        let from_phone = Summary { newest_from: Some("iPhone, a phone".into()), ..summary(2, &["Ada"], 0) };
        assert!(said(&direct, &from_phone).contains("(2 new messages, the last at 18:00 UTC from iPhone, a phone)"));
        // Only an edit; or nothing new left (it read it already, with `read`).
        assert_eq!(
            said(&thread, &summary(0, &[], 2)),
            format!(
                "Bo mentioned you in a thread of #design (2 messages you had read, edited since). Read them with your \
                 `read` tool: {{\"from\": \"#design\", \"thread\": \"{}\", \"new\": true}}.",
                m(123)
            )
        );
        assert_eq!(
            said(&direct, &summary(0, &[], 0)),
            format!(
                "Ada wrote to you in your direct conversation (message {}, which you have read already). Read it again \
                 with your `read` tool if you need to: {{\"from\": \"@ada\"}}.",
                m(812)
            )
        );
        assert_eq!(listed(&["A".into(), "B".into()]), "A and B");
    }

    #[tokio::test]
    async fn a_notice_counts_what_is_new_until_the_agent_reads_it() {
        let (state, data, users) = crate::agent_tools::tests::workspace("notice").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let say =
            |body: &str, thread_root| NewMessage { body: body.into(), thread_root, attachments: Vec::new(), anchor: None };
        // Ada's direct conversation with the agent: two messages, never read.
        let (direct, _) = crate::chat::direct_between(&state, agent.id, ada.id).await.unwrap();
        crate::chat::post_anchored(&state, direct.id, ada, say("First.", None), None).await.unwrap();
        let (second, _) = crate::chat::post_anchored(&state, direct.id, ada, say("Second.", None), None).await.unwrap();
        let place = (direct.id, None);
        let told = notice(&state, agent, &direct, place, ada, &second, false).await.unwrap();
        assert!(told.starts_with("Ada wrote to you in your direct conversation (2 new messages, the last at "), "{told}");
        assert!(told.contains("{\"from\": \"@ada\", \"new\": true}") && !told.contains("First") && !told.contains("Second"));
        assert!(!told.contains("Your session is new"), "nothing was read there before: {told}");
        // Being told moves no mark: what is new is all there to read, then nothing once read.
        assert!(crate::reads::last_read(&state.db, agent.id, direct.id, None).await.unwrap().is_none());
        let got = news(&state, agent.id, place, 50).await.unwrap();
        let texts: Vec<&str> = got.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!((texts, got.newest, got.left_out), (vec!["First.", "Second."], Some(second.at()), 0));
        crate::reads::mark(&state, agent.id, &direct, None, second.at()).await;
        assert!(news(&state, agent.id, place, 50).await.unwrap().is_empty());
        let told = notice(&state, agent, &direct, place, ada, &second, true).await.unwrap();
        assert!(told.contains("(message ") && told.contains("which you have read already"), "{told}");
        // Its own answer, posted after all it read, is read too; a message while it wrote stays new, its answer with it.
        crate::chat::post_anchored(&state, direct.id, agent, say("Done.", None), None).await.unwrap();
        assert!(news(&state, agent.id, place, 50).await.unwrap().is_empty());
        let (third, _) = crate::chat::post_anchored(&state, direct.id, ada, say("Third.", None), None).await.unwrap();
        crate::chat::post_anchored(&state, direct.id, agent, say("On it.", None), None).await.unwrap();
        let got = news(&state, agent.id, place, 50).await.unwrap();
        let texts: Vec<&str> = got.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(texts, ["Third.", "On it."]);
        let told = notice(&state, agent, &direct, place, ada, &third, false).await.unwrap();
        assert!(told.contains("(1 new message, the last at ") && told.contains("Read it with"), "{told}");
        assert!(told.contains("Your session is new: if you need what came before here"), "{told}");
        // An edit of what it read is new again, until it reads it again.
        crate::reads::mark(&state, agent.id, &direct, None, got.newest.unwrap()).await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        state
            .db
            .conn()
            .await
            .execute("UPDATE messages SET body = 'Third!', edited_at = ?1 WHERE id = ?2", (crate::db::now(), third.id))
            .await
            .unwrap();
        let got = news(&state, agent.id, place, 50).await.unwrap();
        assert_eq!((got.messages.len(), got.edited.contains(&third.id), got.newest), (1, true, None));
        let told = notice(&state, agent, &direct, place, ada, &third, true).await.unwrap();
        assert!(told.contains("(1 message you had read, edited since)"), "{told}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        crate::reads::reread(&state.db, agent.id, direct.id, None, crate::db::now()).await;
        assert!(news(&state, agent.id, place, 50).await.unwrap().is_empty());
        // A thread of a channel: several people's messages make one notice, which names the thread to read.
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let (root, _) = crate::chat::post_anchored(&state, c(1), bo, say("Logo?", None), None).await.unwrap();
        crate::chat::post_anchored(&state, c(1), bo, say("Round.", Some(root.id)), None).await.unwrap();
        let (asks, _) = crate::chat::post_anchored(&state, c(1), ada, say("@claude which?", Some(root.id)), None).await.unwrap();
        let told = notice(&state, agent, &general, (c(1), Some(root.id)), ada, &asks, true).await.unwrap();
        let expected = format!(
            "Ada mentioned you in a thread of #general (3 new messages, from Bo and Ada, the last at {}). Read them \
             with your `read` tool: {{\"from\": \"#general\", \"thread\": \"{}\", \"new\": true}}.",
            clock(asks.created_at),
            root.id
        );
        assert_eq!(told, expected);
        // Only the newest are given when there are many, and how many were left out is said.
        let got = news(&state, agent.id, (c(1), Some(root.id)), 2).await.unwrap();
        assert_eq!((got.messages.len(), got.left_out, got.newest), (2, 1, Some(asks.at())));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
