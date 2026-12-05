//! The places of the agents at work: how many agents' sessions may be at work at once on the server, all its workspaces
//! together, as the admin sets it in the settings (Server → Settings, "Agents at work at once"). No limit unless the
//! admin sets one: every agent asked works at once, their builds taking turns in the build slot.
//!
//! A session holds a place (`Place`) while it works, and gives it back once idle. New work (a message to an idle
//! session, or a session to start) waits for its turn, first come first served; a turn a session begins by itself (its
//! context compacted, a background task of its own ending) is work under way already, and takes its place at once
//! (`take_now`), past the limit if need be. The limit applies at once when the admin changes it: raised (or taken
//! away), the work waiting for a place starts; lowered, nothing under way is stopped, and the next one waits until
//! fewer are at work. While one waits, its agent shows waiting for a place, never thinking, and whoever asked is told
//! why (`work::session`).

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, PoisonError},
};

use axum::{Json, extract::State};
use polybius_protocol::{AgentsAtOnce, EditAgentsAtOnce, access::Act};
use tokio::sync::oneshot;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The setting's key: the limit, absent for none.
const LIMIT: &str = "agents_at_once";

/// How many places there are (none: no limit), how many are taken, and the work waiting for one, first come first
/// served: a place given back goes to the one that waited longest, never to work that comes after it.
struct Places {
    counts: Mutex<Counts>,
}

struct Counts {
    limit: Option<usize>,
    taken: usize,
    /// Those waiting, the longest first: each told when a place was taken for it.
    waiting: VecDeque<oneshot::Sender<()>>,
}

/// The server's places, one set for all its workspaces.
static PLACES: Places = Places::new();

impl Counts {
    fn room(&self) -> bool {
        self.limit.is_none_or(|limit| self.taken < limit)
    }

    /// Places taken for those waiting, the longest first, while there is room (one gone meanwhile is passed over).
    fn hand_out(&mut self) {
        while self.room() {
            let Some(next) = self.waiting.pop_front() else { return };
            self.taken += 1;
            if next.send(()).is_err() {
                self.taken -= 1;
            }
        }
    }
}

impl Places {
    const fn new() -> Self {
        Self { counts: Mutex::new(Counts { limit: None, taken: 0, waiting: VecDeque::new() }) }
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place, if one is free and nothing waits for one already.
    fn try_take(&'static self) -> Option<Place> {
        let mut counts = self.counts();
        if !counts.room() || !counts.waiting.is_empty() {
            return None;
        }
        counts.taken += 1;
        Some(Place(self))
    }

    /// A place, once it comes to this one's turn (cancel-safe: dropped while it waits, it takes none, and a place taken
    /// for it in the meantime is given back).
    async fn take(&'static self) -> Place {
        let told = {
            let mut counts = self.counts();
            if counts.room() && counts.waiting.is_empty() {
                counts.taken += 1;
                return Place(self);
            }
            let (tell, told) = oneshot::channel();
            // (Those who gave up waiting meanwhile leave the line now, rather than when a place is next given back.)
            counts.waiting.retain(|waiting| !waiting.is_closed());
            counts.waiting.push_back(tell);
            told
        };
        let mut turn = Turn { places: self, told };
        match (&mut turn.told).await {
            // (Received, it is no longer there for `Turn`'s drop to give back.)
            Ok(()) => Place(self),
            // (Never: those waiting are only ever told, or passed over once gone.)
            Err(_) => std::future::pending().await,
        }
    }

    fn take_now(&'static self) -> Place {
        self.counts().taken += 1;
        Place(self)
    }

    /// One place given back: to the one that waited longest, if any.
    fn give_back(&self) {
        let mut counts = self.counts();
        counts.taken = counts.taken.saturating_sub(1);
        counts.hand_out();
    }

    fn set_limit(&self, limit: Option<usize>) {
        let mut counts = self.counts();
        counts.limit = limit;
        counts.hand_out();
    }
}

/// A wait for a place, until its turn: dropped before its place came, it takes none; dropped once a place was taken for
/// it but before it was handed over, it gives that place back.
struct Turn {
    places: &'static Places,
    told: oneshot::Receiver<()>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        // (Closed first: no place is taken for it from now on; then one taken already, if any, goes back.)
        self.told.close();
        if self.told.try_recv().is_ok() {
            self.places.give_back();
        }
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
        self.0.give_back();
    }
}

/// A place, if one is free.
pub fn try_take() -> Option<Place> {
    PLACES.try_take()
}

/// A place for work that runs already (a turn a session began by itself), counted at once, past the limit if need be:
/// what runs is never kept waiting, and those waiting wait until fewer are at work.
pub fn take_now() -> Place {
    PLACES.take_now()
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
    Ok(setting(db, LIMIT).await?.and_then(|kept| kept.parse::<u32>().ok()).filter(|n| *n >= 1))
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
    if form.limit == Some(0) {
        return Err(ApiError::BadRequest(polybius_protocol::words::words("The limit is one agent at least, or none.")));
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
    async fn first_come_first_served_and_a_wait_given_up_keeps_nothing() {
        let places = places();
        places.set_limit(Some(1));
        let held = places.try_take().expect("one free");
        let mut first = Box::pin(places.take());
        let mut second = Box::pin(places.take());
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        // While some wait, nothing comes before them.
        assert!(places.try_take().is_none());
        // Given back, the place goes to the one that waited longest.
        drop(held);
        assert_eq!(taken(places), 1);
        assert!(futures_util::poll!(&mut second).is_pending(), "the second before the first");
        let got = match futures_util::poll!(&mut first) {
            std::task::Poll::Ready(place) => place,
            std::task::Poll::Pending => panic!("the first waited longest"),
        };
        // A place taken for a wait given up before it was handed over goes back, and on to the next.
        let mut third = Box::pin(places.take());
        assert!(futures_util::poll!(&mut third).is_pending());
        drop(got);
        assert_eq!(taken(places), 1, "taken for the second");
        drop(second);
        assert_eq!(taken(places), 1, "given back, then taken for the third");
        assert!(futures_util::poll!(&mut third).is_ready());
        drop(third);
        assert_eq!(taken(places), 0);
    }

    #[tokio::test]
    async fn work_under_way_takes_its_place_at_once_and_those_who_gave_up_leave_the_line() {
        let places = places();
        places.set_limit(Some(1));
        let held = places.try_take().expect("one free");
        // A turn a session began by itself: counted at once, past the limit.
        let running = places.take_now();
        assert_eq!(taken(places), 2);
        // Waits given up leave the line as the next one joins it, never piling up behind a long turn.
        for _ in 0..100 {
            assert!(futures_util::poll!(Box::pin(places.take())).is_pending());
        }
        let waiting = tokio::spawn(places.take());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(places.counts().waiting.len(), 1);
        // Two given back, one place under the limit of one: the one waiting starts only once fewer are at work.
        drop(running);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        drop(held);
        let next = tokio::time::timeout(Duration::from_secs(1), waiting).await.expect("it starts").unwrap();
        assert_eq!(taken(places), 1);
        drop(next);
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
