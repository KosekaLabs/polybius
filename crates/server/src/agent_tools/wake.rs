//! Waking an agent's session for something of Polybius's own (a job's or a watch's end, a memory due, an update's
//! word): into its turn under way, waking it if it is idle, or starting it if it is not live.

use polybius_protocol::{Id, User};

use crate::AppState;

/// Why Polybius's word was not given to the agent's session now (see `wake_kept`).
#[derive(Debug)]
pub(crate) struct NotGiven {
    /// Why, as the agent is told.
    pub problem: String,
    /// It was kept, to be given again later (see `told::keep_undelivered`): whoever asked must not give it some other
    /// way meanwhile, or the agent would hear it twice.
    pub kept: bool,
}

impl NotGiven {
    /// Not given, and not kept either.
    fn dropped(problem: impl Into<String>) -> Self {
        Self { problem: problem.into(), kept: false }
    }
}

impl std::fmt::Display for NotGiven {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.problem)
    }
}

/// Tells the agent's session something of Polybius's own (`said`, logged as `kind`: a job's or a watch's end, a memory
/// due, an update's word) for a place (`channel`, `thread`) and `asker`: into its turn under way, or waking it if it is
/// idle, or starting it if it is not live. Answers how it went, as the agent is told (see `NotGiven`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake(
    state: &AppState,
    agent: &User,
    asker: &User,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
) -> Result<&'static str, NotGiven> {
    wake_kept(state, agent, asker, None, channel, thread, said, kind, None).await
}

/// `wake`, following up `asker`'s request of the message `request` (a job or a watch set for it ended): the turn it
/// begins acts for that request in what follows it up (see `agent_tools::for_request`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake_for(
    state: &AppState,
    agent: &User,
    asker: &User,
    request: Option<Id>,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
) -> Result<&'static str, NotGiven> {
    wake_kept(state, agent, asker, request, channel, thread, said, kind, None).await
}

/// `wake_for`, for a notice no session could take at first (`kept`: its number, see `told::keep_undelivered`), or for
/// a new one (none). A session that cannot start for a new one keeps it undelivered, given again later; for one given
/// again, how it went is said back (`told::retried`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake_kept(
    state: &AppState,
    agent: &User,
    asker: &User,
    request: Option<Id>,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
    kept: Option<Id>,
) -> Result<&'static str, NotGiven> {
    let place = (channel.id, thread);
    match crate::work::membership(state, agent.id, channel.id).await {
        crate::work::Membership::Member => {}
        // (Never in a channel the agent no longer works in, taken out of it or archived: what was kept for it there is
        // dropped, never given again.)
        crate::work::Membership::Out => {
            tracing::info!("{} is not told {kind} in channel {}: it no longer works there", agent.username, channel.id);
            if let Some(id) = kept {
                crate::told::retried(state, id, true).await;
            }
            return Err(NotGiven::dropped(crate::work::no_longer_in(channel)));
        }
        // (Nor while whether it works there cannot be told: kept, and given again; said not kept when it could not be,
        // so the caller gives it some other way.)
        crate::work::Membership::Unknown => {
            let problem = crate::work::not_known_in(channel.id);
            tracing::info!("{} is not told {kind} in channel {} for now: {problem}", agent.username, channel.id);
            let kept = match kept {
                Some(id) => {
                    crate::told::retried(state, id, false).await;
                    true
                }
                None => {
                    let kept = crate::told::Undelivered { asker: asker.id, request, thread_root: thread, kind };
                    crate::told::keep_undelivered(state, agent, channel, kept, &said, &problem).await
                }
            };
            return Err(NotGiven { problem, kept });
        }
    }
    if crate::work::message_session_as(place, agent.id, asker, request, channel, &said, kind).await {
        tracing::info!("{}'s session in channel {} was told {kind}", agent.username, channel.id);
        if let Some(id) = kept {
            crate::told::retried(state, id, true).await;
        }
        return Ok("into your session, now, into its turn under way");
    }
    // Its session is idle (it takes a place first, as a person's request does), not live, or ending (it starts for it,
    // once the one ending has closed).
    let what = "a note from Polybius";
    let Some((own, config)) = crate::told::as_agent(state, agent, what).await else {
        return Err(NotGiven::dropped("Polybius cannot start a session of yours now (you cannot work: see `session`)."));
    };
    let (agent, asker, channel) = (agent.clone(), asker.clone(), channel.clone());
    tokio::spawn(async move {
        // (The agent's one session: what it starts lives past its turn.)
        let job = crate::jobs::Job::begin(&own, &channel, place, agent.id, asker.id);
        let run = crate::work::resident_told(&own, &config, &agent, &channel, &asker, request, &said, kind, job, false);
        match (run.await, kept) {
            (Ok(()), Some(id)) => crate::told::retried(&own, id, true).await,
            (Ok(()), None) => {}
            (Err(problem), Some(id)) => {
                tracing::info!("{} could not be told {what} again: {problem}", agent.username);
                crate::told::retried(&own, id, false).await;
            }
            // (In a channel it no longer works in, taken out of it meanwhile: dropped.)
            (Err(problem), None)
                if crate::work::membership(&own, agent.id, channel.id).await == crate::work::Membership::Out =>
            {
                tracing::info!("{} was not told {what}: {problem}", agent.username);
            }
            // (Stopped by someone: not to be given again.)
            (Err(problem), None) if problem.ends_with("stopped it") => {
                tracing::info!("{} was not told {what}: {problem}", agent.username);
                crate::work::note_for(&own, place, agent.id, asker.id, &said).await;
            }
            // (Kept, to be given again; or, when it cannot be kept, into its next input.)
            (Err(problem), None) => {
                let kept = crate::told::Undelivered { asker: asker.id, request, thread_root: thread, kind };
                if !crate::told::keep_undelivered(&own, &agent, &channel, kept, &said, &problem).await {
                    crate::work::note_for(&own, place, agent.id, asker.id, &said).await;
                }
            }
        }
    });
    Ok("into your session, once it holds a place among the agents at work (it starts for it if none is live)")
}
