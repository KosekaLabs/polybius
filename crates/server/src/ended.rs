//! How a piece of the agent's work ends in its place: the agent's own answer, posted as the agent's (only when it has no
//! tools to speak through: one that has them sends what it says itself, and its final text reaches no one, see
//! `speaking`), then what Polybius itself has to say: what went wrong as the place's error bar and in the error log
//! (`faults`), never a message; in a channel, the rest (that the work was stopped or cut short by a restart, and where
//! its changes went) as a notice of Polybius's own (see `chat::post_notice`); in a direct conversation, nothing else. Polybius never speaks as the
//! agent: what it says, it says in its own name, of the agent in the third person ("Claude's session reached its
//! 3-hour limit…"), and the agents read it as Polybius's too.

use polybius_protocol::{
    Channel, ChannelKind, Id, LineAnchor, User,
    words::{Notice, Words, counted, words},
};

use crate::AppState;

/// What a piece of work ends with: the agent's answer, its own words (none when it sent its answer itself, through its
/// draft, or said nothing: no word stands in for it), and Polybius's word on how it ended, if it ended badly, and where
/// its changes went. Where the changes went is said only in a channel: a direct conversation hears none of it (the
/// channel the commits land in is told, and the agent says what it did in its own answer).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ending {
    pub answer: Option<String>,
    /// How the work ended, if it ended badly.
    pub ended: Option<Words>,
    /// Where its changes went.
    pub changes: Vec<Words>,
}

impl Ending {
    /// The agent's answer (`sent_here`: it sent it itself already, in the place), Polybius's word on how the work ended
    /// if it ended badly (`notice`), and where the changes went (`changes`, Polybius's words too).
    pub fn of(answer: String, sent_here: bool, notice: Option<Words>, changes: &[Words]) -> Self {
        let answer = (!sent_here && !answer.trim().is_empty()).then(|| crate::agents::fit(answer));
        Ending { answer, ended: notice, changes: changes.to_vec() }
    }

    /// Only Polybius's word (and where the changes went).
    pub fn notice(notice: Words, changes: &[Words]) -> Self {
        Ending { answer: None, ended: Some(notice), changes: changes.to_vec() }
    }

    /// What a piece of work came to, as it ends.
    pub fn of_done(done: crate::work::Done) -> Self {
        Ending::of(done.answer, done.sent_here, done.notice, &done.changes)
    }

    /// Polybius's notice in a place of the kind `kind`: how the work ended, then where its changes went (in a channel
    /// only). None when it has nothing to say there.
    pub fn notice_in(&self, kind: ChannelKind) -> Option<Notice> {
        let changes: &[Words] = if kind == ChannelKind::Direct { &[] } else { &self.changes };
        notice_body(self.ended.clone(), changes)
    }
}

/// Polybius's notice: how the work ended (if it ended badly), then where the changes went, a paragraph each. None when
/// it has nothing to say.
pub fn notice_body(notice: Option<Words>, changes: &[Words]) -> Option<Notice> {
    let mut body = Notice::default();
    if let Some(notice) = notice {
        body = body.paragraph(notice);
    }
    for (i, change) in changes.iter().enumerate() {
        body = if i == 0 { body.paragraph(change.clone()) } else { body.then(change.clone()) };
    }
    (!body.is_empty()).then_some(body)
}

/// Posts how a piece of work ends in its place (a thread, if `thread_root`): the agent's answer as the agent (on the
/// line of a pull request's changes it answers, if `anchor`), then Polybius's notice.
pub async fn post(
    state: &AppState,
    channel: &Channel,
    agent: &User,
    thread_root: Option<Id>,
    anchor: Option<LineAnchor>,
    ending: Ending,
) {
    // (Never in a channel the agent is known no longer to work in, taken out of it or archived, whatever was under way
    // there: nothing of its is said there any more. A direct conversation is its own.)
    if channel.kind == ChannelKind::Channel
        && crate::work::membership(state, agent.id, channel.id).await == crate::work::Membership::Out
    {
        tracing::info!("{}'s work in channel {} ended: nothing is posted, it no longer works there", agent.username, channel.id);
        return;
    }
    let notice = ending.notice_in(channel.kind);
    // The log says it ended, with all Polybius had to say of it (where its changes went too, whatever of it is posted).
    let said = ending.notice_in(ChannelKind::Channel).map(|n| n.english().trim().to_owned()).unwrap_or_default();
    let how = if ending.ended.is_some() { "Its work ended badly." } else { "Its work ended." };
    let text = if said.is_empty() { how.to_owned() } else { format!("{how}\n{said}") };
    let entry = crate::logbook::Entry::new(crate::logbook::kind::WORK, &agent.display_name, text);
    crate::logbook::write_in(state, channel, thread_root, entry).await;
    if let Some(answer) = ending.answer {
        crate::agents::post_answer(state, channel, agent, thread_root, anchor, answer).await;
    }
    if let Some(notice) = notice {
        say(state, channel, agent, thread_root, &notice, false).await;
    }
}

/// Says a notice of Polybius's own about `agent` in a place. What in it went wrong is never a message: it shows as the
/// place's error bar, and goes to the error log (`faults`). In a direct conversation nothing else is said; in a channel,
/// the rest (where the changes went, say) is posted, as a notice.
pub async fn notice(state: &AppState, channel: &Channel, agent: &User, thread_root: Option<Id>, notice: &Notice) {
    say(state, channel, agent, thread_root, notice, true).await;
}

/// `notice`, written in the place's log too if `logged` (the end of a piece of work is logged whole, see `post`).
async fn say(state: &AppState, channel: &Channel, agent: &User, thread_root: Option<Id>, notice: &Notice, logged: bool) {
    let (wrong, rest) = crate::faults::split(notice);
    if !wrong.is_empty() {
        crate::faults::report(state, channel, agent, thread_root, &wrong).await;
    }
    if rest.is_empty() {
        return;
    }
    if logged {
        let entry =
            crate::logbook::Entry::new(crate::logbook::kind::NOTICE, &agent.display_name, rest.english().trim());
        crate::logbook::write_in(state, channel, thread_root, entry).await;
    }
    if channel.kind == ChannelKind::Direct {
        return;
    }
    if let Err(e) = crate::chat::post_notice(state, channel.id, agent, thread_root, &rest).await {
        tracing::error!("Could not post Polybius's notice about the agent: {e}");
    }
}

/// Words that may be Polybius's own (a step, a problem): translated when they are one of its sentences word for word,
/// else shown as they are.
pub fn perhaps_ours(text: &str) -> Words {
    Words::from(text)
}

/// `who` stopped the work before `agent` began it.
pub fn stopped_before_it_began(who: &str, agent: &str) -> Words {
    words("{who} stopped this before {agent} began.").with("who", who).with("agent", agent)
}

/// `who` stopped `agent`'s work under way (its last step then, if any).
pub fn stopped(who: &str, agent: &str, step: &str) -> Words {
    let said = if step.is_empty() {
        words("{who} stopped {agent} before it finished.")
    } else {
        words("{who} stopped {agent} before it finished. Its last step: {step}.").with("step", perhaps_ours(step))
    };
    said.with("who", who).with("agent", agent)
}

/// `agent`'s work failed (`problem`), having changed something (`changed`), or not.
pub fn failed(agent: &str, problem: &str, changed: bool) -> Words {
    failed_for(agent, perhaps_ours(problem), changed)
}

/// `failed`, its problem in Polybius's words.
pub fn failed_for(agent: &str, problem: Words, changed: bool) -> Words {
    let said = if changed {
        words("{agent} stopped before it could answer ({problem}).")
    } else {
        words("{agent} could not do it just now ({problem}).")
    };
    said.with("agent", agent).with("problem", problem)
}

/// `agent`, only talking, could not answer (`problem`).
pub fn not_answered(agent: &str, problem: &str) -> Words {
    words("{agent} could not answer just now ({problem}).").with("agent", agent).with("problem", perhaps_ours(problem))
}

/// A restart of Polybius cut `agent`'s work short: it runs again once Polybius is back.
pub fn cut_short(agent: &str) -> Words {
    words("Polybius is restarting before {agent} finished: {agent} carries on once Polybius is back.").with("agent", agent)
}

/// `agent`'s session reached its limit (`limit`, in words as an adjective: `3-hour`) at work, and was closed at the end
/// of its overtime (`overtime`: `10-minute`).
pub fn limit_reached(agent: &str, limit: Option<Words>, overtime: Words) -> Words {
    let said = match limit {
        Some(limit) => {
            words("{agent}'s session reached its {limit} limit and was closed after a {overtime} grace.").with("limit", limit)
        }
        None => words("{agent}'s session reached its limit and was closed after a {overtime} grace."),
    };
    said.with("agent", agent).with("overtime", overtime)
}

/// `agent`'s session said nothing for long (`silence`, in words) with nothing of it at work, and was taken as stuck.
pub fn stuck(agent: &str, silence: Words) -> Words {
    words("{agent}'s session said nothing for {silence} with nothing of it at work, so it was taken as stuck and closed.")
        .with("agent", agent)
        .with("silence", silence)
}

/// `agent`'s session ended on its own while it was at work.
pub fn session_ended(agent: &str) -> Words {
    words("{agent}'s session ended before it could answer.").with("agent", agent)
}

/// `agent`'s session ended on its own while it was at work, after it had answered in the place.
pub fn session_ended_after_answering(agent: &str) -> Words {
    words("{agent}'s session ended on its own before its turn was over.").with("agent", agent)
}

/// `agent`'s session ended on its own while it was at work, and `agent` carries on: the same conversation, in a new
/// process.
pub fn session_ended_carries_on(agent: &str) -> Words {
    words("{agent}'s session ended on its own while at work: {agent} carries on with the same conversation in a new process.")
        .with("agent", agent)
}

/// `agent`'s session stopped reading what Polybius wrote to it while it was at work, and Polybius ended it (see
/// `resident::Refused::Cut`).
pub fn session_cut(agent: &str) -> Words {
    words("{agent}'s session stopped reading what Polybius sent it, so Polybius ended it before its turn was over.")
        .with("agent", agent)
}

/// `agent`'s session stopped reading what Polybius wrote to it while it was at work, Polybius ended it, and `agent`
/// carries on: the same conversation, in a new process.
pub fn session_cut_carries_on(agent: &str) -> Words {
    words(
        "{agent}'s session stopped reading what Polybius sent it, so Polybius ended it: {agent} carries on with the same \
         conversation in a new process.",
    )
    .with("agent", agent)
}

/// `agent`'s session closed, with nothing under way.
pub fn session_closed(agent: &str) -> Words {
    words("{agent}'s session closed.").with("agent", agent)
}

/// A duration in words, as an adjective: `3-hour`, `10-minute`.
pub fn as_adjective(duration: std::time::Duration) -> Words {
    let minutes = duration.as_secs().div_ceil(60);
    if minutes >= 60 && minutes.is_multiple_of(60) {
        counted(minutes / 60, "{n}-hour", "several|{n}-hour")
    } else {
        counted(minutes, "{n}-minute", "several|{n}-minute")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    use crate::ids::c;

    #[test]
    fn an_ending_keeps_the_agents_words_and_polybius_apart() {
        let said = vec![words("{agent}'s commit went onto {branch}.").with("agent", "Claude").with("branch", "dev")];
        let notice = |w: &[Words]| notice_body(None, w);
        let channel = ChannelKind::Channel;
        // Its answer is its own; where its changes went is Polybius's.
        let done = Ending::of("Done.".into(), false, None, &said);
        assert_eq!((done.answer.as_deref(), done.notice_in(channel)), (Some("Done."), notice(&said)));
        assert_eq!(Ending::of("Done.".into(), false, None, &[]).notice_in(channel), None);
        // A turn that said nothing, or sent its answer itself, posts no answer: only where its changes went, if anywhere.
        assert_eq!(Ending::of(" ".into(), false, None, &[]), Ending::default());
        assert_eq!(Ending::of("Sent.".into(), true, None, &[]), Ending::default());
        let sent = Ending::of("Sent.".into(), true, None, &said);
        assert_eq!((sent.notice_in(channel), sent.answer.as_deref()), (notice(&said), None));
        // Work that ended badly: Polybius says so, then where the changes went (each in a sentence of its own).
        let two = [said[0].clone(), words("Nothing else.")];
        let ended = Ending::notice(stopped("Ada", "Claude", "Running cargo test"), &two);
        assert_eq!(ended.answer, None);
        assert_eq!(
            ended.notice_in(channel).map(|n| n.english()).as_deref(),
            Some(
                "Ada stopped Claude before it finished. Its last step: Running cargo test.\n\nClaude's commit went onto dev. Nothing else."
            )
        );
        // A direct conversation hears how it ended, but not where the changes went: the channel they land in is told.
        // (Said there only if it went wrong, and then as its error bar: `notice`, `faults`.)
        assert_eq!(
            ended.notice_in(ChannelKind::Direct).map(|n| n.english()).as_deref(),
            Some("Ada stopped Claude before it finished. Its last step: Running cargo test.")
        );
        assert_eq!(sent.notice_in(ChannelKind::Direct), None);
    }

    #[tokio::test]
    async fn a_notice_is_polybiuss_own_and_read_as_such() {
        let (state, root, users) = crate::agent_tools::tests::workspace("polybius-notice").await;
        let (ada, agent) = (&users[0], &users[3]);
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let words = words("{agent}'s commit went onto {branch}.").with("agent", "Claude").with("branch", "dev");
        let said = "Claude's commit went onto dev.";
        let ending = Ending { answer: Some("Here it is.".into()), ended: None, changes: vec![words.clone()] };
        post(&state, &general, agent, None, None, ending).await;
        let posted = crate::chat::messages_after(&state.db, general.id, None, 0, 50).await.unwrap();
        let [answer, notice] = &posted[posted.len() - 2..] else { panic!("{posted:?}") };
        // The answer is the agent's; the notice, about it, is Polybius's (no push, though it is kept beside them).
        assert_eq!((answer.body.as_str(), answer.author_id, answer.by_polybius), ("Here it is.", agent.id, false));
        assert_eq!((notice.body.as_str(), notice.author_id, notice.by_polybius), (said, agent.id, true));
        assert!(notice.push.is_none());
        let again = crate::chat::message_by_id(&state.db, notice.id).await.unwrap().unwrap();
        assert!(again.by_polybius && again.push.is_none());
        // Its words are kept, for each reader to see it in their language.
        assert_eq!(again.notice, Some(words.into()));
        // Nobody edits it, not even its agent.
        let edit = polybius_protocol::EditMessage { body: "Mine now.".into(), attachments: Vec::new(), remove: Vec::new() };
        let edited = crate::chat::edit_message(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser(agent.clone()),
            axum::extract::Path(polybius_protocol::Named::Id(notice.id)),
            axum::Json(edit),
        )
        .await;
        assert!(matches!(edited, Err(crate::error::ApiError::BadRequest(_))));
        // The agents read it as Polybius's, in a transcript and with their tools; it is no one's message to them.
        let (transcript, _) = crate::agents::transcript_since(&state, agent.id, &general, notice, None, None).await.unwrap();
        assert!(transcript.contains(&format!("[Polybius's notice]: {said}")), "{transcript}");
        assert!(transcript.contains("Claude ("), "{transcript}");
        let caller = crate::agent_tools::Caller {
            asker: ada.clone(),
            agent: agent.clone(),
            folders: Default::default(),
            place: None,
            request: None,
        };
        let calls = crate::agent_tools::Calls::default();
        let read =
            crate::agent_tools::call(&state, &caller, &calls, "read", &serde_json::json!({ "from": "#general", "new": false }))
                .await
                .unwrap();
        let shown = read.to_string();
        assert!(shown.contains("\"kind\":\"notice from Polybius\""), "{shown}");
        assert!(shown.contains("\"author\":\"Polybius\""), "{shown}");
        let senders = crate::chat::senders_after(&state.db, general.id, None, answer.created_at - 1).await.unwrap();
        assert_eq!(senders.iter().map(|(_, _, _, notice)| *notice).collect::<Vec<_>>(), [false, true]);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn polybius_speaks_of_the_agent_in_the_third_person() {
        let said = |w: Words| w.english();
        assert_eq!(said(stopped_before_it_began("Ada", "Claude")), "Ada stopped this before Claude began.");
        assert_eq!(said(stopped("Ada", "Claude", "")), "Ada stopped Claude before it finished.");
        assert_eq!(said(failed("Claude", "it broke", false)), "Claude could not do it just now (it broke).");
        assert_eq!(said(failed("Claude", "it broke", true)), "Claude stopped before it could answer (it broke).");
        assert_eq!(said(not_answered("Claude", "no network")), "Claude could not answer just now (no network).");
        assert_eq!(
            said(cut_short("Claude")),
            "Polybius is restarting before Claude finished: Claude carries on once Polybius is back."
        );
        assert_eq!(
            said(limit_reached(
                "Claude",
                Some(as_adjective(Duration::from_secs(3 * 3600))),
                as_adjective(Duration::from_secs(600))
            )),
            "Claude's session reached its 3-hour limit and was closed after a 10-minute grace."
        );
        assert_eq!(
            said(stuck("Claude", crate::session_limit::duration_words(Duration::from_secs(1800)))),
            "Claude's session said nothing for 30 minutes with nothing of it at work, so it was taken as stuck and closed."
        );
        assert_eq!(said(as_adjective(Duration::from_secs(3600))), "1-hour");
        assert_eq!(said(as_adjective(Duration::from_secs(90 * 60))), "90-minute");
        for words in
            [stopped("Ada", "Claude", "x"), failed("Claude", "x", true), session_ended("Claude"), session_closed("Claude")]
        {
            let words = words.english();
            assert!(!words.contains(" I ") && !words.contains(" my ") && !words.contains(" me "), "{words}");
        }
    }
}
