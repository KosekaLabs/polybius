//! An agent's own sessions, as the agent reaches them: `sessions` lists those under way (each place where one of its
//! sessions lives between messages, or a piece of work of its runs once), with whom each last worked for, whether it is
//! at work, its step and its subagents; `tell` sends a message into one of them, into its turn under way or waking it
//! if it is idle, or starting one there if none lives there. So any session of an agent reaches any other, and through
//! it the subagents that session holds (a subagent calls the tools through its session, so it reaches them too).
//!
//! The agent is autonomous: its sessions talk to each other freely, whoever each works for. A
//! message goes in as Polybius's notice, saying which session sent it and for whom that one works; the session told
//! keeps its own place, its own person and its own rights.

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
        let live = crate::resident::is_live(seat);
        let state_now = if crate::resident::at_work(seat) || (!live && job.is_some()) {
            "at work"
        } else if crate::resident::in_background(seat) {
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
        if crate::resident::is_kept(seat) {
            shown["lives_through_restarts"] = json!(true);
        } else if live && crate::keeper::enabled() {
            shown["lives_through_restarts"] = json!(false);
            if let Some(problem) = crate::keeper::last_problem() {
                shown["no_keeper"] = json!(problem);
            }
        }
        let asker = crate::resident::asker(seat).or(job.map(|j| j.asker_id));
        if let Some(asker) = asker.and_then(username) {
            shown["for"] = json!(asker);
        }
        let started = crate::resident::life(seat).map(|(age, ..)| now - as_ms(age)).or(job.map(|j| j.started_at));
        if let Some(started) = started {
            shown["started"] = json!(time(started, false));
        }
        if let Some(step) = job.map(|j| j.step.trim()).filter(|s| !s.is_empty()) {
            shown["step"] = json!(step);
        }
        let subagents: Vec<Value> = crate::subagents::in_place(seat)
            .into_iter()
            .map(|(description, background)| {
                json!({ "description": description, "runs": if background { "in the background" } else { "in its turn" } })
            })
            .collect();
        if !subagents.is_empty() {
            shown["subagents"] = json!(subagents);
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
    if crate::work::message_session(place, agent.id, &said).await {
        tracing::info!("{} told its session in channel {} something from another", agent.username, channel.id);
        return Ok(json!({ "told": shown, "thread": thread, "how": "into that session, now (woken if it was idle)" }));
    }
    // No session lives there: one starts there for it (once other work there ends, ten minutes at most).
    let Some((own, config)) = crate::told::as_agent(state, agent, "a message from another session").await else {
        return Err("Polybius cannot start a session of yours now (you cannot work: see `session`).".into());
    };
    let (agent, asker, channel) = (agent.clone(), caller.asker.clone(), channel.clone());
    let what = "a message from another session".to_owned();
    tokio::spawn(async move {
        // (A session that stays, when sessions do: what it starts lives past its turn.)
        if crate::resident::enabled() {
            let job = crate::jobs::Job::begin(&own, &channel, place, agent.id, asker.id);
            let run = crate::work::resident_told(&own, &config, &agent, &channel, &asker, &said, "session", job, false);
            if let Err(problem) = run.await {
                tracing::warn!("{} could not be told {what}: {problem}", agent.username);
            }
            return;
        }
        let say = move |_: bool| said.clone();
        let at = crate::db::now();
        crate::told::deliver_as_work(&own, &config, &agent, &asker, &channel, thread, at, &say, WAIT_AT_MOST, &what).await;
    });
    let how = if crate::jobs::snapshot().iter().any(|j| (j.channel_id, j.thread_root) == place) {
        "once the work under way there ends (ten minutes at most), in a session that starts there for it"
    } else {
        "in a session that starts there for it, now"
    };
    Ok(json!({ "told": shown, "thread": thread, "how": how }))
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
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
