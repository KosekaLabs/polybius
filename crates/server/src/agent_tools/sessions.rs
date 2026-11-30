//! An agent's own sessions, as the agent reaches them: `sessions` lists those under way (each place where one of its
//! sessions lives between messages, or a piece of work of its runs once), with whom each last worked for, whether it is
//! at work, its step and its subagents; `tell` sends a message into one of them, into its turn under way or waking it
//! if it is idle, or starting one there if none lives there. So any session of an agent reaches any other, and through
//! it the subagents that session holds (a subagent calls the tools through its session, so it reaches them too).
//!
//! The agent is autonomous: its sessions talk to each other freely, whoever each works for. A
//! message goes in as Polybius's notice, saying which session sent it and for whom that one works; the session told
//! keeps its own place, its own person and its own rights. The session that sent it is told when the turn that takes it
//! ends, or when the session told closes before (`told_back`), as a notice that needs no turn of its own.

use polybius_protocol::{Id, User};
use serde_json::{Value, json};

use super::{Caller, Target, failed, id_in, place_name, target, thread_in, time};
use crate::{AppState, jobs::Place};

/// How long a message for a place where a piece of work runs once waits for it to end, before it starts there itself.
const WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// How a place is named for the agent: as its tools take it, with the thread.
async fn named(state: &AppState, agent: Id, (channel_id, thread): Place) -> Option<(String, Option<Id>)> {
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten()?;
    let name = place_name(state, &channel, agent).await.unwrap_or_else(|| format!("#{channel_id}"));
    Some((name, thread))
}

/// `sessions`: the agent's sessions under way, this one first.
pub(super) async fn sessions(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let agent = caller.agent.id;
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let username = |id: Id| users.iter().find(|u| u.id == id).map(|u| format!("@{}", u.username));
    let jobs = crate::jobs::snapshot();
    let mut places: Vec<Place> = crate::work::live_sessions_of(agent);
    for job in jobs.iter().filter(|j| j.user_id == agent) {
        let place = (job.channel_id, job.thread_root);
        if !places.contains(&place) {
            places.push(place);
        }
    }
    // (This one first.)
    places.sort_by_key(|p| (Some(*p) != caller.place, *p));
    let now = crate::db::now();
    let as_ms = |d: std::time::Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    let mut listed = Vec::new();
    for place in places {
        let Some((name, thread)) = named(state, agent, place).await else { continue };
        // (Its own session there: another agent's in the same place is not its.)
        let seat = crate::jobs::Seat::new(place, agent);
        let job = jobs.iter().find(|j| j.user_id == agent && (j.channel_id, j.thread_root) == place && !j.waiting);
        let live = crate::resident::is_live(seat.agent);
        let state_now = if crate::resident::at_work(seat.agent) || (!live && job.is_some()) {
            "at work"
        } else if crate::resident::in_background(seat.agent) {
            "its background tasks run"
        } else {
            "idle"
        };
        let mut shown = json!({
            "place": name,
            "kind": if live { "stays between messages" } else { "a piece of work run once" },
            "state": state_now,
        });
        if let Some(thread) = thread {
            shown["thread"] = json!(thread);
        }
        if Some(place) == caller.place {
            shown["this_one"] = json!(true);
        }
        // (Held by its keeper, it lives on through Polybius's restarts, its subagents and background tasks too.)
        // (One its keeper did not take runs as the server's child, and ends with it: why, as the last keeper said.)
        if crate::resident::is_kept(seat.agent) {
            shown["lives_through_restarts"] = json!(true);
        } else if live && crate::keeper::enabled() {
            shown["lives_through_restarts"] = json!(false);
            if let Some(problem) = crate::keeper::last_problem() {
                shown["no_keeper"] = json!(problem);
            }
        }
        let asker = crate::resident::focus(seat.agent).map(|f| f.asker).or(job.map(|j| j.asker_id));
        if let Some(asker) = asker.and_then(username) {
            shown["for"] = json!(asker);
        }
        let started = crate::resident::life(seat.agent).map(|(age, ..)| now - as_ms(age)).or(job.map(|j| j.started_at));
        if let Some(started) = started {
            shown["started"] = json!(time(started, false));
        }
        if let Some(step) = job.map(|j| j.step.trim()).filter(|s| !s.is_empty()) {
            shown["step"] = json!(step);
        }
        let subagents: Vec<Value> = crate::subagents::running_of(seat.agent)
            .into_iter()
            .map(|(description, background)| {
                json!({ "description": description, "runs": if background { "in the background" } else { "in its turn" } })
            })
            .collect();
        if !subagents.is_empty() {
            shown["subagents"] = json!(subagents);
        }
        // Its commands running in the background (its subagents are listed above), since when.
        let commands: Vec<Value> = crate::subagents::tasks_of(seat.agent)
            .into_iter()
            .filter(|(task, _)| task.kind != "local_agent")
            .map(|(task, since)| {
                let what = if task.description.is_empty() { "a command".to_owned() } else { task.description };
                let kind = if task.kind == "local_bash" { "command".to_owned() } else { task.kind };
                json!({ "for": what, "kind": kind, "since": time(since, false) })
            })
            .collect();
        if !commands.is_empty() {
            shown["background_tasks"] = json!(commands);
        }
        listed.push(shown);
    }
    let note = if listed.len() > 1 {
        "`tell` sends a message into one of them (`to` its place, and `thread`), waking it if it is idle: to reach its \
         subagents, ask it to pass your message on."
    } else {
        "Only this one runs now. `tell` reaches another place's session all the same: it starts one there if none lives \
         there."
    };
    Ok(json!({ "sessions": listed, "note": note }))
}

/// What a session is told of a message from another (`from`, its place as the tools name it; `thread`), working for
/// `asker`.
fn words(from: &str, thread: Option<Id>, asker: &User, text: &str) -> String {
    let thread_said = thread.map(|t| format!(", in its thread {t}")).unwrap_or_default();
    let back = thread.map(|t| format!(", `thread` {t}")).unwrap_or_default();
    format!(
        "A message from another session of yours, the one in {from}{thread_said} (working for {}), through Polybius: \
         no one else sees it.\n\n{text}\n\nTo answer it, `tell` that session (`to` {from}{back}); otherwise carry on.",
        asker.display_name
    )
}

/// What became of a message one of the agent's sessions sent another with `tell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// The turn that took it ended (`idle`: nothing of that session runs any more).
    Ended { idle: bool },
    /// That session closed before a turn that took it ended.
    Closed,
}

/// What the agent's session in `from` is told when its message, sent at `sent` to its session in `here` (named as its
/// tools name it), became `how`, at `now`.
fn told_back_words(here: &str, sent: i64, how: Told, now: i64) -> String {
    let (sent, now) = (time(sent, false), time(now, false));
    match how {
        Told::Ended { idle } => format!(
            "Your session in {here} ended, at {now}, the turn that took the message you sent it at {sent}; {}. It \
             answers you itself with `tell` if it has something to say: `sessions` shows how it stands.",
            if idle { "it is idle now" } else { "it works on (another message, its subagents or background tasks)" }
        ),
        Told::Closed => format!(
            "Your session in {here} closed, at {now}, before a turn of its took the message you sent it at {sent} to its \
             end. If it still matters, `tell` it again: a session starts there for it."
        ),
    }
}

/// The agent's session in `here` (working for `asker`) took a message its session in `from` sent it at `sent`, and
/// that became `how`: the sender is told, into its turn under way or else with its next input, never a turn of its own
/// (see `work::note_for`); kept for its `notices` tool.
pub async fn told_back(state: &AppState, here: crate::jobs::Seat, from: crate::jobs::Seat, asker: Id, sent: i64, how: Told) {
    let Some((name, thread)) = named(state, here.agent, here.place).await else { return };
    let here_said = match thread {
        Some(thread) => format!("{name}, thread {thread}"),
        None => name,
    };
    let said = told_back_words(&here_said, sent, how, crate::db::now());
    crate::work::note_for(state, from.place, from.agent, asker, &said).await;
}

/// `tell`: sends a message into another session of the agent's (`to`, `thread`): into its turn under way, or waking it
/// if it is idle; where a piece of work runs once, once it ends; where none runs, starting one there.
pub(super) async fn tell(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let agent = &caller.agent;
    let text = arguments["text"].as_str().unwrap_or_default().trim();
    if text.is_empty() {
        return Err("A message cannot be empty: say it in `text`.".into());
    }
    if text.chars().count() > crate::chat::MAX_BODY {
        return Err(format!("A message holds {} characters at most.", crate::chat::MAX_BODY));
    }
    let to = arguments["to"].as_str().unwrap_or_default();
    let channel = match target(state, to).await? {
        Target::Party(party) if party.id == agent.id => return Err("That is no place: name a conversation.".into()),
        Target::Party(party) => {
            let _gate = state.writes.lock().await;
            crate::chat::direct_between(state, agent.id, party.id).await.map_err(failed)?.0
        }
        Target::Channel(channel) if !channel.members.contains(&agent.id) => {
            return Err(format!("You are not in #{}: no session of yours is there.", channel.name));
        }
        Target::Channel(channel) => channel,
    };
    let thread = thread_in(state, &channel, id_in(arguments, "thread")?).await?;
    let place = (channel.id, thread);
    if Some(place) == caller.place {
        return Err("That is this session: tell another one.".into());
    }
    let (from, from_thread) = match caller.place {
        Some(here) => named(state, agent.id, here).await.unwrap_or_else(|| ("another conversation".to_owned(), None)),
        None => ("no conversation".to_owned(), None),
    };
    let said = words(&from, from_thread, &caller.asker, text);
    let shown = place_name(state, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
    // Quietly (`wake` false): into its turn under way, else with its next input, never a turn of its own; with no
    // session of its there, kept for its `notices` tool (see `work::note_for`).
    if arguments["wake"].as_bool() == Some(false) {
        let live = crate::work::live_sessions_of(agent.id).contains(&place);
        crate::work::note_for(state, place, agent.id, caller.asker.id, &said).await;
        let how = if live {
            "quietly: into its turn under way, else with its next input (it was not woken)"
        } else {
            "quietly: no session of yours lives there, so it is kept for that place's `notices` (none was started)"
        };
        return Ok(json!({ "told": shown, "thread": thread, "how": how }));
    }
    let how = wake(state, agent, &caller.asker, &channel, thread, said, "session", caller.place).await?;
    Ok(json!({ "told": shown, "thread": thread, "how": how }))
}

/// Tells the agent's session in a place (`channel`, `thread`) something (`said`, logged as `kind`), from another of its
/// sessions (`from`) or from Polybius (none): into its turn under way, or waking it if it is idle; where a piece of work
/// runs once, once it ends; where none runs, starting one there, for `asker`. Answers how it went, as the agent is told.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wake(
    state: &AppState,
    agent: &User,
    asker: &User,
    channel: &polybius_protocol::Channel,
    thread: Option<Id>,
    said: String,
    kind: &'static str,
    from: Option<Place>,
) -> Result<&'static str, String> {
    wake_kept(state, agent, asker, channel, thread, said, kind, from, None).await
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
    from: Option<Place>,
    kept: Option<Id>,
) -> Result<&'static str, String> {
    let place = (channel.id, thread);
    if crate::work::message_session_as(place, agent.id, &said, kind, from).await {
        tracing::info!("{}'s session in channel {} was told {kind}", agent.username, channel.id);
        if let Some(id) = kept {
            crate::told::retried(state, id, true).await;
        }
        return Ok("into that session, now (woken if it was idle)");
    }
    // No session lives there: one starts there for it (once other work there ends, ten minutes at most).
    let what = match kind {
        "session" => "a message from another session",
        _ => "a note from Polybius",
    };
    let Some((own, config)) = crate::told::as_agent(state, agent, what).await else {
        return Err("Polybius cannot start a session of yours now (you cannot work: see `session`).".into());
    };
    let (agent, asker, channel) = (agent.clone(), asker.clone(), channel.clone());
    tokio::spawn(async move {
        // (A session that stays, when sessions do: what it starts lives past its turn.)
        if crate::resident::enabled() {
            let job = crate::jobs::Job::begin(&own, &channel, place, agent.id, asker.id);
            let run = crate::work::resident_told(&own, &config, &agent, &channel, &asker, &said, kind, from, job, false);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::{
        Calls, call,
        tests::{caller, workspace},
    };

    #[tokio::test]
    async fn sessions_are_listed_and_told_from_one_another() {
        let (state, data, users) = workspace("sessions").await;
        let calls = Calls::default();
        let (bo, agent) = (&users[1], &users[3]);
        crate::chat::direct_between(&state, agent.id, bo.id).await.unwrap();
        let here = Caller { place: Some((3, Some(1))), ..caller(&users, 1) };
        // Nothing runs: only this one would be listed, if it ran.
        let listed = call(&state, &here, &calls, "sessions", &json!({})).await.unwrap();
        assert!(listed["sessions"].as_array().unwrap().is_empty(), "{listed}");
        assert!(listed["note"].as_str().unwrap().starts_with("Only this one"));
        // Not itself, not empty, not where it is not.
        let told = async |arguments: Value| call(&state, &here, &calls, "tell", &arguments).await;
        assert!(told(json!({ "to": "#team", "thread": 1, "text": "Save." })).await.unwrap_err().contains("this session"));
        assert!(told(json!({ "to": "@bo", "text": " " })).await.unwrap_err().contains("cannot be empty"));
        assert!(told(json!({ "to": "#design", "text": "Hi." })).await.unwrap_err().contains("You are not in #design"));
        // What the session told reads: who sent it, from where, for whom, and how to answer.
        let said = words("#team", Some(1), bo, "Save your subagents' state: an update comes.");
        assert!(
            said.starts_with("A message from another session of yours, the one in #team, in its thread 1 (working for Bo)")
        );
        assert!(said.contains("\n\nSave your subagents' state: an update comes.\n\n"));
        assert!(said.ends_with("`tell` that session (`to` #team, `thread` 1); otherwise carry on."));

        // The session that sent it is told when the turn that took it ends, or when the session told closes first:
        // where none of its sessions lives now, kept for its `notices` tool.
        let (team, direct) = (crate::jobs::Seat::new((3, Some(1)), agent.id), crate::jobs::Seat::new((3, None), agent.id));
        told_back(&state, direct, team, bo.id, 0, Told::Ended { idle: true }).await;
        told_back(&state, direct, team, bo.id, 0, Told::Closed).await;
        let kept = crate::told::logged(&state, agent.id, None, None, 10).await;
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|n| n.place == (3, Some(1)) && n.asker == bo.id && n.kind == "told"));
        assert!(kept[0].words.starts_with("Your session in #team ended, at "), "{}", kept[0].words);
        assert!(kept[1].words.starts_with("Your session in #team closed, at "), "{}", kept[1].words);
        // Quietly (`wake` false), it starts nothing: with no session of its there, it is kept for that place's
        // `notices`.
        let quiet = told(json!({ "to": "@bo", "text": "No answer needed.", "wake": false })).await.unwrap();
        assert!(quiet["how"].as_str().unwrap().starts_with("quietly: no session"), "{quiet}");
        let kept = crate::told::logged(&state, agent.id, None, None, 10).await;
        assert_eq!(kept.len(), 3);
        assert!(kept.iter().any(|n| n.words.contains("\n\nNo answer needed.\n\n") && n.place.1.is_none()));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_sender_is_told_what_became_of_its_message() {
        // 2026-11-19 14:00 and 14:20 UTC.
        let (sent, now) = (1_795_096_800_000, 1_795_098_000_000);
        assert_eq!(
            told_back_words("@bo, thread 7", sent, Told::Ended { idle: true }, now),
            "Your session in @bo, thread 7 ended, at 2026-11-19 14:20 UTC, the turn that took the message you sent it at \
             2026-11-19 14:00 UTC; it is idle now. It answers you itself with `tell` if it has something to say: \
             `sessions` shows how it stands."
        );
        assert!(
            told_back_words("#team", sent, Told::Ended { idle: false }, now).contains("; it works on (another message, its")
        );
        assert_eq!(
            told_back_words("#team", sent, Told::Closed, now),
            "Your session in #team closed, at 2026-11-19 14:20 UTC, before a turn of its took the message you sent it at \
             2026-11-19 14:00 UTC to its end. If it still matters, `tell` it again: a session starts there for it."
        );
    }
}
