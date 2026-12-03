//! What goes wrong in the workspace, kept apart from its conversations (2026-11-22). Polybius never posts a
//! failure as a message: how an agent's work in a place failed (it could not answer, its session reached its limit or
//! got stuck, its changes could not come in) shows as a bar at the bottom of that place (`Fault`, to its members) until
//! someone closes it or the agent writes there again; and every one is written into the workspace's log (`logbook`),
//! kind `error`, which the admins read in the Server view and the agents with their `logs` tool. What only says how the
//! work went (stopped by the person who asked, carried on after a restart, a session closed) is not an error: in a
//! direct conversation it is not said at all, in a channel it stays a notice of Polybius's (see `ended::notice`).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
};

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{
    Channel, Event, Fault, Id, OldId, User,
    words::{Notice, phrase},
};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// The sentences Polybius says when something went wrong (their English, as `words` keeps it): only these are errors.
/// (Those it no longer says stay: the notices kept in the conversations still carry them.)
const ERRORS: &[&str] = &[
    phrase("{agent} stopped before it could answer ({problem})."),
    phrase("{agent} could not do it just now ({problem})."),
    phrase("{agent} could not answer just now ({problem})."),
    phrase("{agent}'s session reached its {limit} limit and was closed after a {overtime} grace."),
    phrase("{agent}'s session reached its limit and was closed after a {overtime} grace."),
    phrase("{agent}'s session said nothing for {silence} with nothing of it at work, so it was taken as stuck and closed."),
    phrase("{agent}'s session ended before it could answer."),
    phrase("{agent} proposed a new {file}, but {why}, so it was not put to the heads."),
    phrase("{agent} proposed a new {file}, but {why}, so it was not put to anyone."),
    phrase("{agent} proposed a new {file}, but no channel's repository is called {name}, so it was not put to anyone."),
    phrase("{agent} proposed a new conduct for the agents, but {why}, so it was not put to the heads."),
    phrase("{agent}'s changes to #{channel} could not come in yet ({problem}); they are kept for next time."),
];

/// A notice split in two: what in it went wrong, and the rest.
pub fn split(notice: &Notice) -> (Notice, Notice) {
    let (mut wrong, mut rest) = (Notice::default(), Notice::default());
    for paragraph in &notice.paragraphs {
        let (bad, good): (Vec<_>, Vec<_>) = paragraph.iter().cloned().partition(|w| ERRORS.contains(&w.key.as_str()));
        if !bad.is_empty() {
            wrong.paragraphs.push(bad);
        }
        if !good.is_empty() {
            rest.paragraphs.push(good);
        }
    }
    (wrong, rest)
}

/// A place in a workspace (its folder: one server may hold several, as the tests do), a channel and a thread in it.
type Place = (std::path::PathBuf, Id, Option<Id>);

/// The fault showing in each place, until it is closed or the agent answers there again. (Kept in memory: a restart
/// clears the bars, never the log.)
static FAULTS: LazyLock<Mutex<HashMap<Place, Fault>>> = LazyLock::new(Mutex::default);

fn faults() -> std::sync::MutexGuard<'static, HashMap<Place, Fault>> {
    FAULTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Says what went wrong (`notice`) with `agent`'s work in `channel` (the thread `thread_root` in it): its bar to the
/// place's members, and a line in the day's error log.
pub async fn report(state: &AppState, channel: &Channel, agent: &User, thread_root: Option<Id>, notice: &Notice) {
    if notice.is_empty() {
        return;
    }
    let fault = Fault {
        channel_id: channel.id,
        thread_root,
        agent_id: agent.id,
        at: crate::db::now(),
        text: notice.english().trim().to_owned(),
        notice: notice.clone(),
    };
    log(state, &fault, channel, agent).await;
    faults().insert((state.layout.root().to_path_buf(), channel.id, thread_root), fault.clone());
    state.live.send(crate::chat::audience(channel), Event::Fault(fault));
}

/// The fault showing in a place (a channel, or a thread in it), if any.
#[cfg(test)]
pub fn showing_at(state: &AppState, (channel_id, thread_root): (Id, Option<Id>)) -> Option<Fault> {
    faults().get(&(state.layout.root().to_path_buf(), channel_id, thread_root)).cloned()
}

/// The place's fault is gone: closed, or `agent` answered there again (none: whoever's it was).
pub fn clear(state: &AppState, channel: &Channel, thread_root: Option<Id>, agent: Option<OldId>) {
    let gone = {
        let mut faults = faults();
        let place = (state.layout.root().to_path_buf(), channel.id, thread_root);
        match faults.get(&place) {
            Some(fault) if agent.is_none_or(|a| a == fault.agent_id) => faults.remove(&place).is_some(),
            _ => false,
        }
    };
    if gone {
        state.live.send(crate::chat::audience(channel), Event::FaultCleared { channel_id: channel.id, thread_root });
    }
}

async fn log(state: &AppState, fault: &Fault, channel: &Channel, agent: &User) {
    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, &agent.display_name, fault.text.clone());
    let entry = crate::logbook::Entry { at: fault.at, ..entry }.in_place(channel, fault.thread_root);
    crate::logbook::write_workspace(state, entry).await;
}

/// A day's errors, as the Server view lists them, newest first: `- 11:42:03 UTC · #polybius (channel 12) · Claude ·
/// what went wrong`.
async fn lines(state: &AppState, day: Option<&str>) -> ApiResult<(String, Vec<String>)> {
    let today = crate::db::utc(crate::db::now()).chars().take(10).collect::<String>();
    let day = day.map_or(today, str::to_owned);
    let from = crate::db::parse_utc(&day)
        .filter(|_| crate::logbook::valid_day(&day))
        .ok_or_else(|| ApiError::BadRequest("A day is written 2026-11-22.".into()))?;
    let kinds = [crate::logbook::kind::ERROR.to_owned()];
    let span = crate::logbook::Span { from, to: from + 86_400_000 - 1, kinds: &kinds, last: 10_000 };
    let entries = crate::logbook::read(state, &crate::logbook::Book::Workspace, &span, |_| true).await;
    let lines = entries
        .iter()
        .rev()
        .map(|e| {
            let clock = crate::db::utc(e.at).split_once(' ').map(|(_, c)| c.to_owned()).unwrap_or_default();
            let place = match e.channel {
                Some(id) => format!(" · {} (channel {id}){}", e.place, e.thread.map(|t| format!(", thread {t}")).unwrap_or_default()),
                None => String::new(),
            };
            format!("- {clock} UTC{place} · {} · {}", e.who, e.text.replace('\n', " "))
        })
        .collect();
    Ok((day, lines))
}

/// `GET /api/faults`: the bars showing in the places one is in.
pub async fn showing(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<Fault>>> {
    let root = state.layout.root().to_path_buf();
    let all: Vec<Fault> = faults().iter().filter(|(place, _)| place.0 == root).map(|(_, f)| f.clone()).collect();
    let mut shown = Vec::new();
    for fault in all {
        if crate::chat::accessible_channel(&state.db, fault.channel_id, &me).await.is_ok() {
            shown.push(fault);
        }
    }
    Ok(Json(shown))
}

#[derive(Deserialize)]
pub struct InThread {
    thread: Option<Id>,
}

/// `DELETE /api/faults/{channel_id}` (`?thread=` for a thread's): its bar closed, for everyone there.
pub async fn close(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(channel_id): Path<polybius_protocol::Named>,
    Query(place): Query<InThread>,
) -> ApiResult<Json<()>> {
    let channel_id = channel_id.id(polybius_protocol::Kind::Channel);
    let channel = crate::chat::accessible_channel(&state.db, channel_id, &me).await?;
    clear(&state, &channel, place.thread, None);
    Ok(Json(()))
}

#[derive(Deserialize)]
pub struct Day {
    day: Option<String>,
}

/// `GET /api/errors?day=2026-11-22`: a day's error log (today's by default) and the days it has (the admins: those who
/// see the Server view's settings).
pub async fn day(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(asked): Query<Day>,
) -> ApiResult<Json<serde_json::Value>> {
    crate::access::require_of(&state.db, &me, polybius_protocol::access::Act::UseTerminal).await?;
    let (day, lines) = lines(&state, asked.day.as_deref()).await?;
    let mut days = crate::logbook::days(&state, &crate::logbook::Book::Workspace).await;
    days.reverse();
    Ok(Json(serde_json::json!({ "day": day, "lines": lines, "days": days })))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::words::words;

    use super::*;

    #[test]
    fn only_what_went_wrong_is_an_error() {
        let failed = words("{agent} could not do it just now ({problem}).").with("agent", "Claude").with("problem", "x");
        let went = words("{agent}'s commit went onto {branch}.").with("agent", "Claude").with("branch", "dev");
        let notice = Notice::default().paragraph(failed.clone()).paragraph(went.clone());
        let (wrong, rest) = split(&notice);
        assert_eq!(wrong.paragraphs, vec![vec![failed]]);
        assert_eq!(rest.paragraphs, vec![vec![went]]);
        let stopped = crate::ended::stopped("Ada", "Claude", "");
        assert!(split(&stopped.into()).0.is_empty(), "stopped by someone is no error");
    }
}
