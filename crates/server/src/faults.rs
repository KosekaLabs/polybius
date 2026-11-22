//! What goes wrong in the workspace, kept apart from its conversations (2026-11-22). Polybius never posts a
//! failure as a message: how an agent's work in a place failed (it could not answer, its session reached its limit or
//! got stuck, its changes could not come in) shows as a bar at the bottom of that place (`Fault`, to its members) until
//! someone closes it or the agent answers there again; and every one is written, timestamped, to the workspace's error
//! log, one Markdown file a day (`logs/errors/2026-11-22.md` in the workspace's folder), which the admins read in the
//! Server view and the agents with their `errors` tool. What only says how the work went (stopped by the person who
//! asked, carried on after a restart, a session closed) is not an error: in a direct conversation it is not said at
//! all, in a channel it stays a notice of Polybius's (see `ended::notice`).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
};

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{Channel, ChannelKind, Event, Fault, Id, User, words::Notice};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// The sentences Polybius says when something went wrong (their English, as `words` keeps it): only these are errors.
const ERRORS: &[&str] = &[
    "{agent} stopped before it could answer ({problem}).",
    "{agent} could not do it just now ({problem}).",
    "{agent} could not answer just now ({problem}).",
    "{agent}'s session reached its {limit} limit and was closed after a {overtime} grace.",
    "{agent}'s session reached its limit and was closed after a {overtime} grace.",
    "{agent}'s session said nothing for {silence} with nothing of it at work, so it was taken as stuck and closed.",
    "{agent}'s session ended before it could answer.",
    "{agent} proposed a new {file}, but {why}, so it was not put to the heads.",
    "{agent} proposed a new conduct for the agents, but {why}, so it was not put to the admins.",
    "{agent}'s changes to #{channel} could not come in yet ({problem}); they are kept for next time.",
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
pub fn clear(state: &AppState, channel: &Channel, thread_root: Option<Id>, agent: Option<Id>) {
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

/// The day's log file for a moment, and the line said of `fault`: `- 11:42:03 UTC · #polybius (channel 12) · Monday ·
/// what went wrong`.
fn line(fault: &Fault, channel: &Channel, agent: &User) -> (String, String) {
    let moment = crate::db::utc(fault.at);
    let (day, time) = moment.split_once(' ').unwrap_or((moment.as_str(), ""));
    let place = match channel.kind {
        ChannelKind::Direct => format!("a direct conversation (channel {})", channel.id),
        _ => format!("#{} (channel {})", channel.name, channel.id),
    };
    let thread = fault.thread_root.map(|root| format!(", thread {root}")).unwrap_or_default();
    let text = fault.text.replace('\n', " ");
    (day.to_owned(), format!("- {time} UTC · {place}{thread} · {} · {text}\n", agent.display_name))
}

async fn log(state: &AppState, fault: &Fault, channel: &Channel, agent: &User) {
    use tokio::io::AsyncWriteExt;
    let (day, line) = line(fault, channel, agent);
    let dir = state.layout.error_logs();
    let path = dir.join(format!("{day}.md"));
    let written = async {
        tokio::fs::create_dir_all(&dir).await?;
        let fresh = !tokio::fs::try_exists(&path).await.unwrap_or(false);
        let mut out = tokio::fs::OpenOptions::new().create(true).append(true).open(&path).await?;
        if fresh {
            out.write_all(format!("# Errors, {day} (UTC)\n\n").as_bytes()).await?;
        }
        out.write_all(line.as_bytes()).await?;
        out.flush().await
    }
    .await;
    if let Err(e) = written {
        tracing::warn!("Could not write to the error log: {e}");
    }
}

/// The days the error log has, newest first (`2026-11-22`).
pub async fn days(state: &AppState) -> Vec<String> {
    let mut days = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(state.layout.error_logs()).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if let Some(day) = entry.file_name().to_str().and_then(|n| n.strip_suffix(".md")).filter(|d| valid_day(d)) {
                days.push(day.to_owned());
            }
        }
    }
    days.sort_unstable_by(|a, b| b.cmp(a));
    days
}

fn valid_day(day: &str) -> bool {
    day.len() == 10 && day.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() })
}

/// The lines of a day's log (today's, UTC, if none is given), those about places `visible` keeps only.
pub async fn lines(state: &AppState, day: Option<&str>, visible: impl Fn(Id) -> bool) -> ApiResult<(String, Vec<String>)> {
    let today = crate::db::utc(crate::db::now()).chars().take(10).collect::<String>();
    let day = day.map_or(today, str::to_owned);
    if !valid_day(&day) {
        return Err(ApiError::BadRequest("A day is written 2026-11-22.".into()));
    }
    let text = tokio::fs::read_to_string(state.layout.error_logs().join(format!("{day}.md"))).await.unwrap_or_default();
    let kept = text.lines().filter(|l| l.starts_with("- ")).filter(|l| place_of(l).is_none_or(&visible)).map(str::to_owned);
    Ok((day, kept.collect()))
}

/// The channel a log line is about (`(channel 12`).
pub fn place_of(line: &str) -> Option<Id> {
    let (_, after) = line.split_once("(channel ")?;
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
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
    Path(channel_id): Path<Id>,
    Query(place): Query<InThread>,
) -> ApiResult<Json<()>> {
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
    let (day, lines) = lines(&state, asked.day.as_deref(), |_| true).await?;
    Ok(Json(serde_json::json!({ "day": day, "lines": lines, "days": days(&state).await })))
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

    #[test]
    fn a_log_line_says_when_where_and_who() {
        assert_eq!(place_of("- 11:42:03 UTC · #polybius (channel 12) · Monday · it failed"), Some(12));
        assert_eq!(place_of("- 11:42:03 UTC · a direct conversation (channel 7), thread 9 · Claude · x"), Some(7));
        assert!(valid_day("2026-11-22") && !valid_day("2026-11-2") && !valid_day("../secret.md"));
    }
}
