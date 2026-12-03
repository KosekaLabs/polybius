//! The places of the agents at work: how many pieces of work may be under way at once on the server, all its workspaces
//! together (a resident session at work, or the one piece of work on the shared copies), as the admin sets it in the
//! settings (Server → Settings, "Agents at work at once"). No limit unless the admin sets one: every agent asked works
//! at once, their builds taking turns in the build slot.
//!
//! A piece of work holds a place (`Place`) while it runs, and gives it back as it drops it. The limit applies at once
//! when the admin changes it: raised (or taken away), the work waiting for a place starts; lowered, nothing under way
//! is stopped, and the next one waits until fewer are at work. While one waits, its agent shows waiting for a place,
//! never thinking, and whoever asked is told why (`work::session`).

use std::sync::{Mutex, MutexGuard, PoisonError};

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

/// How many places there are (none: no limit), how many are taken, and who waits to be told one may be free.
struct Places {
    counts: Mutex<Counts>,
    /// Told whenever a place may have become free: one given back, or the limit changed.
    freed: Notify,
}

#[derive(Default)]
struct Counts {
    limit: Option<usize>,
    taken: usize,
}

/// The server's places, one set for all its workspaces.
static PLACES: Places = Places::new();

impl Places {
    const fn new() -> Self {
        Self { counts: Mutex::new(Counts { limit: None, taken: 0 }), freed: Notify::const_new() }
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_take(&'static self) -> Option<Place> {
        let mut counts = self.counts();
        if counts.limit.is_some_and(|limit| counts.taken >= limit) {
            return None;
        }
        counts.taken += 1;
        Some(Place(self))
    }

    async fn take(&'static self) -> Place {
        loop {
            // (Listening before looking, so that a place freed between the two is not missed.)
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if let Some(place) = self.try_take() {
                return place;
            }
            freed.await;
        }
    }

    fn set_limit(&self, limit: Option<usize>) {
        self.counts().limit = limit;
        self.freed.notify_waiters();
    }
}

/// A place among the agents at work, held while its piece of work runs and given back as it is dropped.
pub struct Place(&'static Places);

impl std::fmt::Debug for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Place")
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut counts = self.0.counts();
        counts.taken = counts.taken.saturating_sub(1);
        drop(counts);
        self.0.freed.notify_waiters();
    }
}

/// A place, if one is free.
pub fn try_take() -> Option<Place> {
    PLACES.try_take()
}

/// A place, once one is free (cancel-safe: dropped while it waits, it takes none).
pub async fn take() -> Place {
    PLACES.take().await
}

/// How many places are taken now.
pub fn at_work() -> usize {
    PLACES.counts().taken
}

/// Sets the limit (none: no limit), at once: the work waiting for a place takes those it frees.
fn set_limit(limit: Option<usize>) {
    PLACES.set_limit(limit);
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
        let said = polybius_protocol::words::words("The limit is a number from 1 to {max}, or none.");
        return Err(ApiError::BadRequest(said.with("max", MAX_AGENTS_AT_ONCE)));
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

    /// A set of places of its own, apart from the server's (which other tests take).
    fn places() -> &'static Places {
        Box::leak(Box::new(Places::new()))
    }

    fn taken(places: &Places) -> usize {
        places.counts().taken
    }

    #[tokio::test]
    async fn no_limit_unless_set_and_a_new_one_applies_at_once() {
        let places = places();
        let many: Vec<Place> = (0..50).map(|_| places.try_take().expect("no limit")).collect();
        // Lowered under what is at work: nothing is stopped, the next one waits.
        places.set_limit(Some(2));
        assert!(places.try_take().is_none());
        assert_eq!(taken(places), 50);
        let waiting = tokio::spawn(places.take());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        // Taken away, the work waiting starts at once, nothing given back.
        places.set_limit(None);
        let started = tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("it starts").unwrap();
        assert_eq!(taken(places), 51);
        drop((many, started));
        assert_eq!(taken(places), 0);
    }

    #[tokio::test]
    async fn a_place_given_back_lets_the_next_one_start() {
        let places = places();
        places.set_limit(Some(1));
        let held = places.try_take().expect("one free");
        assert!(places.try_take().is_none());
        let waiting = tokio::spawn(places.take());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        drop(held);
        let next = tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("it starts").unwrap();
        assert_eq!(taken(places), 1);
        drop(next);
        // A wait given up takes nothing.
        let held = places.try_take().expect("one free");
        assert!(tokio::time::timeout(Duration::from_millis(20), places.take()).await.is_err());
        drop(held);
        assert_eq!(taken(places), 0);
        // Raised, one more starts at once.
        let first = places.try_take().expect("one free");
        places.set_limit(Some(2));
        let second = places.try_take().expect("raised");
        drop((first, second));
    }
}
