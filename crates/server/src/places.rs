//! The places of the agents at work: how many pieces of work may be under way at once on the server, all its workspaces
//! together (a resident session at work, or the one piece of work on the shared copies), as the admin sets it in the
//! settings (Server → Settings, "Agents at work at once"). No limit unless the admin sets one: every agent asked works
//! at once, their builds taking turns in the build slot.
//!
//! A piece of work holds a place (`Place`) while it runs, and gives it back as it drops it. The limit applies at once
//! when the admin changes it: raised (or taken away), the work waiting for a place starts; lowered, nothing under way
//! is stopped, and the next one waits until fewer are at work. While one waits, its agent shows waiting for a place,
//! never thinking, and whoever asked is told why (`work::session`).

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use axum::{Json, extract::State};
use polybius_protocol::{AgentsAtOnce, EditAgentsAtOnce, MAX_AGENTS_AT_ONCE, access::Act};
use tokio::sync::Notify;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The setting's key: the limit, absent for none.
const LIMIT: &str = "agents_at_once";

/// How many places there are (none: no limit), and how many are taken.
#[derive(Default)]
struct Places {
    limit: Option<usize>,
    taken: usize,
}

static PLACES: Mutex<Places> = Mutex::new(Places { limit: None, taken: 0 });
/// Told whenever a place may have become free: one given back, or the limit changed.
static FREED: LazyLock<Notify> = LazyLock::new(Notify::new);

fn places() -> MutexGuard<'static, Places> {
    PLACES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place among the agents at work, held while its piece of work runs and given back as it is dropped.
#[derive(Debug)]
pub struct Place(());

impl Drop for Place {
    fn drop(&mut self) {
        let mut places = places();
        places.taken = places.taken.saturating_sub(1);
        drop(places);
        FREED.notify_waiters();
    }
}

/// A place, if one is free.
pub fn try_take() -> Option<Place> {
    let mut places = places();
    if places.limit.is_some_and(|limit| places.taken >= limit) {
        return None;
    }
    places.taken += 1;
    Some(Place(()))
}

/// A place, once one is free (cancel-safe: dropped while it waits, it takes none).
pub async fn take() -> Place {
    loop {
        // (Listening before looking, so that a place freed between the two is not missed.)
        let freed = FREED.notified();
        tokio::pin!(freed);
        freed.as_mut().enable();
        if let Some(place) = try_take() {
            return place;
        }
        freed.await;
    }
}

/// How many places are taken now.
pub fn at_work() -> usize {
    places().taken
}

/// Sets the limit (none: no limit), at once: the work waiting for a place takes those it frees.
fn set_limit(limit: Option<usize>) {
    places().limit = limit;
    FREED.notify_waiters();
}

/// The limit as kept in the settings (none, or one out of bounds: no limit).
async fn kept(db: &Db) -> ApiResult<Option<u32>> {
    Ok(setting(db, LIMIT).await?.and_then(|kept| kept.parse::<u32>().ok()).filter(|n| (1..=MAX_AGENTS_AT_ONCE).contains(n)))
}

/// Applies the limit kept in the settings, as the server starts.
pub async fn start(state: &AppState) {
    match kept(&state.accounts).await {
        Ok(limit) => set_limit(limit.map(|n| n as usize)),
        Err(e) => tracing::warn!("the agents at work at once could not be read, so there is no limit: {e:?}"),
    }
}

async fn overview(state: &AppState) -> ApiResult<AgentsAtOnce> {
    let at_work = u32::try_from(at_work()).unwrap_or(u32::MAX);
    Ok(AgentsAtOnce { limit: kept(&state.accounts).await?, at_work })
}

async fn admin_only(state: &AppState, me: &polybius_protocol::User) -> ApiResult<()> {
    crate::access::require_of(&state.db, me, Act::SetAgentsAtOnce).await
}

/// `GET /api/agents/at-once`: how many agents may be at work at once, and how many are (admins only).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<AgentsAtOnce>> {
    admin_only(&state, &me).await?;
    Ok(Json(overview(&state).await?))
}

/// `PUT /api/agents/at-once`: sets how many agents may be at work at once, or no limit (admins only); it applies at
/// once.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditAgentsAtOnce>,
) -> ApiResult<Json<AgentsAtOnce>> {
    admin_only(&state, &me).await?;
    if form.limit.is_some_and(|n| !(1..=MAX_AGENTS_AT_ONCE).contains(&n)) {
        return Err(ApiError::BadRequest(format!("The limit is a number from 1 to {MAX_AGENTS_AT_ONCE}, or none.")));
    }
    to_completion(async move {
        let value = form.limit.map(|n| n.to_string());
        set_setting(&state.accounts, LIMIT, value.as_deref()).await?;
        set_limit(form.limit.map(|n| n as usize));
        match form.limit {
            Some(n) => tracing::info!("{} let {n} agents be at work at once", me.username),
            None => tracing::info!("{} let every agent be at work at once", me.username),
        }
        Ok(Json(overview(&state).await?))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The places are the server's, one set for all: the tests that change them take turns.
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn no_limit_unless_set_and_a_new_one_applies_at_once() {
        let _turn = TURN.lock().await;
        set_limit(None);
        let many: Vec<Place> = (0..50).map(|_| try_take().expect("no limit")).collect();
        // Lowered under what is at work: nothing is stopped, the next one waits.
        set_limit(Some(2));
        assert!(try_take().is_none());
        let waiting = tokio::spawn(take());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        // Raised again (or taken away), the work waiting starts at once, nothing given back.
        set_limit(None);
        let started = tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("it starts").unwrap();
        drop((many, started));
        set_limit(None);
    }

    #[tokio::test]
    async fn a_place_given_back_lets_the_next_one_start() {
        let _turn = TURN.lock().await;
        set_limit(None);
        let before = at_work();
        set_limit(Some(before + 1));
        let held = try_take().expect("one free");
        assert!(try_take().is_none());
        let waiting = tokio::spawn(take());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        drop(held);
        let next = tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("it starts").unwrap();
        assert_eq!(at_work(), before + 1);
        drop(next);
        assert_eq!(at_work(), before);
        // A wait given up takes nothing.
        let held = try_take().expect("one free");
        let given_up = tokio::time::timeout(Duration::from_millis(20), take()).await;
        assert!(given_up.is_err());
        drop(held);
        assert_eq!(at_work(), before);
        set_limit(None);
    }
}
