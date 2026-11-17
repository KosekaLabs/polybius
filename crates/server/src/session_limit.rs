//! How long each of an agent's sessions may run: the admin sets it in the settings, for each agent
//! (`agent_session_limit_{agent}`: a number of hours from 1 to 24, or `none` for no limit; 3 hours until set). A
//! resident session at work is told twenty minutes before its limit to round things up, told at its limit to finish,
//! and closed ten minutes later if it has not by then (see `resident`); a piece of work run once is stopped at it. A
//! change applies at once, to the sessions running too.

use polybius_protocol::words::words;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{DEFAULT_SESSION_HOURS, Id, MAX_SESSION_HOURS, SessionLimit, User};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

fn key(agent: Id) -> String {
    format!("agent_session_limit_{agent}")
}

/// The setting as it is kept: a number of hours, or `none` for no limit.
fn kept(hours: Option<u32>) -> String {
    hours.map_or_else(|| "none".to_owned(), |h| h.to_string())
}

/// The setting as it was kept (3 hours if it was never set, or cannot be read).
fn read(kept: Option<&str>) -> Option<u32> {
    match kept.map(str::trim) {
        Some("none") => None,
        Some(hours) => {
            Some(hours.parse::<u32>().ok().filter(|h| (1..=MAX_SESSION_HOURS).contains(h)).unwrap_or(DEFAULT_SESSION_HOURS))
        }
        None => Some(DEFAULT_SESSION_HOURS),
    }
}

/// How many hours each of `agent`'s sessions may run: none for no limit.
pub async fn hours(state: &AppState, agent: Id) -> Option<u32> {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    read(kept.as_deref())
}

/// How long each of `agent`'s sessions may run: none for no limit.
pub async fn limit(state: &AppState, agent: Id) -> Option<Duration> {
    hours(state, agent).await.map(of_hours)
}

fn of_hours(hours: u32) -> Duration {
    Duration::from_secs(u64::from(hours) * 60 * 60)
}

/// A limit in words: `3 hours`, `1 hour`, `90 minutes`, or `no limit`.
pub fn in_words(limit: Option<Duration>) -> String {
    let Some(limit) = limit else { return "no limit".to_owned() };
    let minutes = limit.as_secs().div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (1, 0) => "1 hour".to_owned(),
        (hours, 0) => format!("{hours} hours"),
        (_, _) if minutes == 1 => "1 minute".to_owned(),
        (_, _) => format!("{minutes} minutes"),
    }
}

/// A duration in words, for each reader's language: `3 hours`, `1 hour`, `90 minutes`.
pub fn duration_words(duration: Duration) -> polybius_protocol::words::Words {
    use polybius_protocol::words::counted;
    let minutes = duration.as_secs().div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (hours, 0) if hours > 0 => counted(hours, "{n} hour", "{n} hours"),
        _ => counted(minutes, "{n} minute", "{n} minutes"),
    }
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/session-limit`: how long each of an agent's sessions may run (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<SessionLimit>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(SessionLimit { hours: hours(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/session-limit`: the admin sets how long each of an agent's sessions may run, from 1 hour to
/// 24, or with no limit. It applies at once, to the sessions running too.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<SessionLimit>,
) -> ApiResult<Json<SessionLimit>> {
    let agent = agent_for(&state, &me, id).await?;
    if form.hours.is_some_and(|h| !(1..=MAX_SESSION_HOURS).contains(&h)) {
        return Err(ApiError::BadRequest(
            words("A session's limit is from 1 to {max} hours, or no limit at all.").with("max", MAX_SESSION_HOURS),
        ));
    }
    crate::db::set_setting(&state.db, &key(agent.id), Some(&kept(form.hours))).await?;
    let hours = hours(&state, agent.id).await;
    tracing::info!("{} set the sessions of {} to {}", me.username, agent.username, in_words(hours.map(of_hours)));
    crate::work::limit_changed(agent.id, hours.map(of_hours));
    Ok(Json(SessionLimit { hours }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_reads_back() {
        assert_eq!(read(None), Some(3), "3 hours until it is set");
        assert_eq!(read(Some("none")), None);
        assert_eq!(read(Some(&kept(None))), None);
        assert_eq!(read(Some(&kept(Some(12)))), Some(12));
        // (What cannot be read, or is out of bounds, counts as the default rather than no limit.)
        assert_eq!(read(Some("0")), Some(3));
        assert_eq!(read(Some("25")), Some(3));
        assert_eq!(read(Some("soon")), Some(3));
    }

    #[test]
    fn limits_in_words() {
        assert_eq!(in_words(None), "no limit");
        assert_eq!(in_words(Some(of_hours(1))), "1 hour");
        assert_eq!(in_words(Some(of_hours(3))), "3 hours");
        assert_eq!(in_words(Some(Duration::from_secs(90 * 60))), "90 minutes");
        assert_eq!(in_words(Some(Duration::from_secs(60))), "1 minute");
    }

    #[tokio::test]
    async fn only_the_admin_sets_it_and_it_is_checked() {
        let (state, root, users) = crate::agent_tools::tests::workspace("session-limit").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        assert!(
            admin.role == polybius_protocol::Role::Head && member.role == polybius_protocol::Role::Member && agent.is_agent
        );
        let get = |who: &User, id: Id| view(State(state.clone()), CurrentUser(who.clone()), Path(id));
        assert_eq!(get(admin, agent.id).await.unwrap().0, SessionLimit { hours: Some(3) });
        assert!(matches!(get(member, agent.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(get(admin, member.id).await, Err(ApiError::NotFound(_))));
        let set = |who: &User, hours: Option<u32>| {
            edit(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(SessionLimit { hours }))
        };
        assert!(matches!(set(member, None).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(admin, Some(0)).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(set(admin, Some(25)).await, Err(ApiError::BadRequest(_))));
        assert_eq!(set(admin, Some(6)).await.unwrap().0, SessionLimit { hours: Some(6) });
        assert_eq!(limit(&state, agent.id).await, Some(of_hours(6)));
        assert_eq!(set(admin, None).await.unwrap().0, SessionLimit { hours: None });
        assert_eq!(limit(&state, agent.id).await, None);
        assert_eq!(get(admin, agent.id).await.unwrap().0, SessionLimit { hours: None });
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }
}
