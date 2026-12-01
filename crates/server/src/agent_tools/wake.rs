//! Waking an agent's session for something of Polybius's own (a job's or a watch's end, a memory due, an update's
//! word): into its turn under way, waking it if it is idle, or starting it if it is not live.

use polybius_protocol::{Id, User};

use crate::AppState;

/// Tells the agent's session something of Polybius's own (`said`, logged as `kind`: a job's or a watch's end, a memory
/// due, an update's word) for a place (`channel`, `thread`) and `asker`: into its turn under way, or waking it if it is
/// idle, or starting it if it is not live. Answers how it went, as the agent is told.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake(
    state: &AppState,
    agent: &User,
    asker: &User,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
) -> Result<&'static str, String> {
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
) -> Result<&'static str, String> {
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
) -> Result<&'static str, String> {
    let place = (channel.id, thread);
    // (Never in a channel the agent no longer works in, taken out of it or archived: what was kept for it there is
    // dropped, never given again.)
    if let Err(problem) = super::working_in(state, agent.id, channel.id).await {
        tracing::info!("{} is not told {kind} in channel {}: it no longer works there", agent.username, channel.id);
        if let Some(id) = kept {
            crate::told::retried(state, id, true).await;
        }
        return Err(problem);
    }
    if crate::work::message_session_as(place, agent.id, asker, request, channel, &said, kind).await {
        tracing::info!("{}'s session in channel {} was told {kind}", agent.username, channel.id);
        if let Some(id) = kept {
            crate::told::retried(state, id, true).await;
        }
        return Ok("into your session, now (woken if it was idle)");
    }
    // Its session is not live (or is ending): it starts for it, once the one ending has closed.
    let what = "a note from Polybius";
    let Some((own, config)) = crate::told::as_agent(state, agent, what).await else {
        return Err("Polybius cannot start a session of yours now (you cannot work: see `session`).".into());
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
            // (Stopped by someone: not to be given again.)
            (Err(problem), None) if problem.ends_with("stopped it") => {
                tracing::info!("{} was not told {what}: {problem}", agent.username);
                crate::work::note_for(&own, place, agent.id, asker.id, &said).await;
            }
            // (Kept to be given again, but in a channel it no longer works in: taken out of it meanwhile.)
            (Err(problem), None) if !crate::work::works_in(&own, agent.id, channel.id).await => {
                tracing::info!("{} was not told {what}: {problem}", agent.username);
            }
            (Err(problem), None) => {
                let kept = crate::told::Undelivered { asker: asker.id, request, thread_root: thread, kind };
                crate::told::keep_undelivered(&own, &agent, &channel, kept, &said, &problem).await;
            }
        }
    });
    Ok("into your session, which starts for it now")
}
