//! How a piece of the agent's work ends in its place: the agent's own answer, posted as the agent's (only when it has no
//! tools to speak through: one that has them sends what it says itself, and its final text reaches no one, see
//! `speaking`), then what Polybius itself has to say, posted as a notice of Polybius's own (see `chat::post_notice`): that the work was stopped, failed,
//! or was cut short by a restart or by the session's limit, and where its changes went. Polybius never speaks as the
//! agent: what it says, it says in its own name, of the agent in the third person ("Claude's session reached its
//! 3-hour limit…"), and the agents read it as Polybius's too.

use polybius_protocol::{Channel, Id, LineAnchor, User};

use crate::AppState;

/// What a piece of work ends with: the agent's answer, its own words (none when it sent its answer itself, through its
/// draft, or said nothing: no word stands in for it), and Polybius's notice, if it has something to say.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ending {
    pub answer: Option<String>,
    pub notice: Option<String>,
}

impl Ending {
    /// The agent's answer (`sent_here`: it sent it itself already, in the place), Polybius's word on how the work ended
    /// if it ended badly (`notice`), and where the changes went (`changes`, Polybius's words too).
    pub fn of(answer: String, sent_here: bool, notice: Option<String>, changes: &[String]) -> Self {
        let answer = (!sent_here && !answer.trim().is_empty()).then(|| crate::agents::fit(answer));
        Ending { answer, notice: notice_body(notice, changes) }
    }

    /// Only Polybius's word (and where the changes went).
    pub fn notice(notice: String, changes: &[String]) -> Self {
        Ending { answer: None, notice: notice_body(Some(notice), changes) }
    }

    /// What a piece of work came to, as it ends.
    pub fn of_done(done: crate::work::Done) -> Self {
        Ending::of(done.answer, done.sent_here, done.notice, &done.changes)
    }
}

/// Polybius's notice: how the work ended (if it ended badly), then where the changes went. None when it has nothing to
/// say.
pub fn notice_body(notice: Option<String>, changes: &[String]) -> Option<String> {
    let changes = (!changes.is_empty()).then(|| changes.join(" "));
    let parts: Vec<String> = notice.into_iter().chain(changes).collect();
    (!parts.is_empty()).then(|| crate::agents::fit(parts.join("\n\n")))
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
    if let Some(answer) = ending.answer {
        crate::agents::post_answer(state, channel, agent, thread_root, anchor, answer).await;
    }
    if let Some(notice) = ending.notice {
        self::notice(state, channel, agent, thread_root, &notice).await;
    }
}

/// Posts a notice of Polybius's own about `agent` in a place.
pub async fn notice(state: &AppState, channel: &Channel, agent: &User, thread_root: Option<Id>, body: &str) {
    if let Err(e) = crate::chat::post_notice(state, channel.id, agent, thread_root, body).await {
        tracing::error!("Could not post Polybius's notice about the agent: {e}");
    }
}

/// `who` stopped the work before `agent` began it.
pub fn stopped_before_it_began(who: &str, agent: &str) -> String {
    format!("{who} stopped this before {agent} began.")
}

/// `who` stopped `agent`'s work under way (its last step then, if any).
pub fn stopped(who: &str, agent: &str, step: &str) -> String {
    let last = if step.is_empty() { String::new() } else { format!(" Its last step: {step}.") };
    format!("{who} stopped {agent} before it finished.{last}")
}

/// `agent`'s work failed (`problem`), having changed something (`changed`), or not.
pub fn failed(agent: &str, problem: &str, changed: bool) -> String {
    if changed {
        format!("{agent} stopped before it could answer ({problem}).")
    } else {
        format!("{agent} could not do it just now ({problem}).")
    }
}

/// `agent`, only talking, could not answer (`problem`).
pub fn not_answered(agent: &str, problem: &str) -> String {
    format!("{agent} could not answer just now ({problem}).")
}

/// A restart of Polybius cut `agent`'s work short: it runs again once Polybius is back.
pub fn cut_short(agent: &str) -> String {
    format!("Polybius is restarting before {agent} finished: {agent} carries on once Polybius is back.")
}

/// `agent`'s session reached its limit (`limit`, in words as an adjective: `3-hour`) at work, and was closed at the end
/// of its overtime (`overtime`: `10-minute`).
pub fn limit_reached(agent: &str, limit: &str, overtime: &str) -> String {
    format!("{agent}'s session reached its {limit} limit and was closed after a {overtime} grace.")
}

/// `agent`'s session said nothing for long (`silence`, in words) with nothing of it at work, and was taken as stuck.
pub fn stuck(agent: &str, silence: &str) -> String {
    format!("{agent}'s session said nothing for {silence} with nothing of it at work, so it was taken as stuck and closed.")
}

/// `agent`'s session ended on its own while it was at work.
pub fn session_ended(agent: &str) -> String {
    format!("{agent}'s session ended before it could answer.")
}

/// `agent`'s session closed, with nothing under way.
pub fn session_closed(agent: &str) -> String {
    format!("{agent}'s session closed.")
}

/// A duration in words, as an adjective: `3-hour`, `10-minute`.
pub fn as_adjective(duration: std::time::Duration) -> String {
    let words = crate::session_limit::in_words(Some(duration));
    let words = words.strip_suffix('s').unwrap_or(&words);
    words.replacen(' ', "-", 1)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_ending_keeps_the_agents_words_and_polybius_apart() {
        let said = vec!["Claude's 1 commit went onto dev in #team.".to_owned()];
        // Its answer is its own; where its changes went is Polybius's.
        assert_eq!(
            Ending::of("Done.".into(), false, None, &said),
            Ending { answer: Some("Done.".into()), notice: Some(said[0].clone()) }
        );
        assert_eq!(Ending::of("Done.".into(), false, None, &[]), Ending { answer: Some("Done.".into()), notice: None });
        // A turn that said nothing, or sent its answer itself, posts no answer: only where its changes went, if anywhere.
        assert_eq!(Ending::of(" ".into(), false, None, &[]), Ending::default());
        assert_eq!(Ending::of("Sent.".into(), true, None, &[]), Ending::default());
        assert_eq!(Ending::of("Sent.".into(), true, None, &said), Ending { answer: None, notice: Some(said[0].clone()) });
        // Work that ended badly: Polybius says so, then where the changes went.
        let ended = Ending::notice(stopped("Ada", "Claude", "Running cargo test"), &said);
        assert_eq!(ended.answer, None);
        assert_eq!(
            ended.notice.as_deref(),
            Some(
                "Ada stopped Claude before it finished. Its last step: Running cargo test.\n\nClaude's 1 commit went onto dev in #team."
            )
        );
    }

    #[tokio::test]
    async fn a_notice_is_polybiuss_own_and_read_as_such() {
        let (state, root, users) = crate::agent_tools::tests::workspace("polybius-notice").await;
        let (ada, agent) = (&users[0], &users[3]);
        let general = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let said = "Claude's 1 commit went onto dev in #general.";
        let ending = Ending { answer: Some("Here it is.".into()), notice: Some(said.into()) };
        post(&state, &general, agent, None, None, ending).await;
        let posted = crate::chat::messages_after(&state.db, general.id, None, 0, 50).await.unwrap();
        let [answer, notice] = &posted[posted.len() - 2..] else { panic!("{posted:?}") };
        // The answer is the agent's; the notice, about it, is Polybius's (no push, though it is kept beside them).
        assert_eq!((answer.body.as_str(), answer.author_id, answer.by_polybius), ("Here it is.", agent.id, false));
        assert_eq!((notice.body.as_str(), notice.author_id, notice.by_polybius), (said, agent.id, true));
        assert!(notice.push.is_none());
        let again = crate::chat::message_by_id(&state.db, notice.id).await.unwrap().unwrap();
        assert!(again.by_polybius && again.push.is_none());
        // Nobody edits it, not even its agent.
        let edit = polybius_protocol::EditMessage { body: "Mine now.".into() };
        let edited = crate::chat::edit_message(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser(agent.clone()),
            axum::extract::Path(notice.id),
            axum::Json(edit),
        )
        .await;
        assert!(matches!(edited, Err(crate::error::ApiError::BadRequest(_))));
        // The agents read it as Polybius's, in a transcript and with their tools; it is no one's message to them.
        let (transcript, _) = crate::agents::transcript_since(&state, agent.id, &general, notice, None, None).await.unwrap();
        assert!(transcript.contains(&format!("[Polybius's notice]: {said}")), "{transcript}");
        assert!(transcript.contains("Claude ("), "{transcript}");
        let caller =
            crate::agent_tools::Caller { asker: ada.clone(), agent: agent.clone(), folders: Default::default(), place: None };
        let calls = crate::agent_tools::Calls::default();
        let read =
            crate::agent_tools::call(&state, &caller, &calls, "read", &serde_json::json!({ "from": "#general", "new": false }))
                .await
                .unwrap();
        let shown = read.to_string();
        assert!(shown.contains("\"kind\":\"notice from Polybius\""), "{shown}");
        assert!(shown.contains("\"author\":\"Polybius\""), "{shown}");
        let senders = crate::chat::senders_after(&state.db, general.id, None, answer.id - 1).await.unwrap();
        assert_eq!(senders.iter().map(|(_, _, _, notice)| *notice).collect::<Vec<_>>(), [false, true]);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn polybius_speaks_of_the_agent_in_the_third_person() {
        assert_eq!(stopped_before_it_began("Ada", "Claude"), "Ada stopped this before Claude began.");
        assert_eq!(stopped("Ada", "Claude", ""), "Ada stopped Claude before it finished.");
        assert_eq!(failed("Claude", "it broke", false), "Claude could not do it just now (it broke).");
        assert_eq!(failed("Claude", "it broke", true), "Claude stopped before it could answer (it broke).");
        assert_eq!(not_answered("Claude", "no network"), "Claude could not answer just now (no network).");
        assert_eq!(
            cut_short("Claude"),
            "Polybius is restarting before Claude finished: Claude carries on once Polybius is back."
        );
        assert_eq!(
            limit_reached("Claude", &as_adjective(Duration::from_secs(3 * 3600)), &as_adjective(Duration::from_secs(600))),
            "Claude's session reached its 3-hour limit and was closed after a 10-minute grace."
        );
        assert_eq!(
            stuck("Claude", "30 minutes"),
            "Claude's session said nothing for 30 minutes with nothing of it at work, so it was taken as stuck and closed."
        );
        assert_eq!(as_adjective(Duration::from_secs(3600)), "1-hour");
        assert_eq!(as_adjective(Duration::from_secs(90 * 60)), "90-minute");
        for words in
            [stopped("Ada", "Claude", "x"), failed("Claude", "x", true), session_ended("Claude"), session_closed("Claude")]
        {
            assert!(!words.contains(" I ") && !words.contains(" my ") && !words.contains(" me "), "{words}");
        }
    }
}
