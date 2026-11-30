//! Waking an agent's session for something of Polybius's own (a job's or a watch's end, a memory due, an update's
//! word): into its turn under way, waking it if it is idle, or starting it if it is not live.

use polybius_protocol::{Id, User};

use crate::AppState;

/// How long a note for a place where a piece of work runs once waits for it to end, before it starts there itself.
const WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Tells the agent's session something of Polybius's own (`said`, logged as `kind`: a job's or a watch's end, a memory
/// due, an update's word) for a place (`channel`, `thread`) and `asker`: into its turn under way, or waking it if it is
/// idle; where a piece of work runs once there, once it ends; where none runs, starting one, for `asker`. Answers how it
/// went, as the agent is told.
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
    wake_kept(state, agent, asker, channel, thread, said, kind, None).await
}

/// `wake`, for a notice no session could take at first (`kept`: its number, see `told::keep_undelivered`), or for a
/// new one (none). A session that cannot start for a new one keeps it undelivered, given again later; for one given
/// again, how it went is said back (`told::retried`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake_kept(
    state: &AppState,
    agent: &User,
    asker: &User,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
    kept: Option<Id>,
) -> Result<&'static str, String> {
    let place = (channel.id, thread);
    if crate::work::message_session_as(place, agent.id, asker, channel, &said, kind).await {
        tracing::info!("{}'s session in channel {} was told {kind}", agent.username, channel.id);
        if let Some(id) = kept {
            crate::told::retried(state, id, true).await;
        }
        return Ok("into that session, now (woken if it was idle)");
    }
    // No session lives there: one starts there for it (once other work there ends, ten minutes at most).
    let what = "a note from Polybius";
    let Some((own, config)) = crate::told::as_agent(state, agent, what).await else {
        return Err("Polybius cannot start a session of yours now (you cannot work: see `session`).".into());
    };
    let (agent, asker, channel) = (agent.clone(), asker.clone(), channel.clone());
    tokio::spawn(async move {
        // (A session that stays, when sessions do: what it starts lives past its turn.)
        if crate::resident::enabled() {
            let job = crate::jobs::Job::begin(&own, &channel, place, agent.id, asker.id);
            let run = crate::work::resident_told(&own, &config, &agent, &channel, &asker, &said, kind, job, false);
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
                (Err(problem), None) => {
                    crate::told::keep_undelivered(&own, &agent, asker.id, &channel, thread, kind, &said, &problem).await;
                }
            }
            return;
        }
        let say = move |_: bool| said.clone();
        let at = crate::db::now();
        crate::told::deliver_as_work(&own, &config, &agent, &asker, &channel, thread, at, &say, WAIT_AT_MOST, what).await;
        if let Some(id) = kept {
            crate::told::retried(&own, id, true).await;
        }
    });
    Ok(if crate::jobs::snapshot().iter().any(|j| (j.channel_id, j.thread_root) == place) {
        "once the work under way there ends (ten minutes at most), in a session that starts there for it"
    } else {
        "in a session that starts there for it, now"
    })
}
