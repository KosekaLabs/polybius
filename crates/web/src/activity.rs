//! What the person is doing in a conversation (recording a voice message, attaching a file), told to its members through
//! the live connection: as it starts, renewed every three seconds while it goes on (the server lets it lapse otherwise),
//! and as it stops. Typing is not told from here: the server reads it from the person's draft (`drafts.rs`).

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use polybius_protocol::{Activity, ActivitySignal};

use crate::store::DraftKey;

/// How often what goes on is told again.
const RENEW_MS: f64 = 3_000.0;

/// Something the person is doing in a place.
struct Doing {
    /// How many of it are under way (two files uploading at once end with the second).
    count: u32,
    /// When the server was last told.
    told_at: f64,
}

/// What the person is doing, and what to tell the server as it changes.
#[derive(Default)]
struct Doings(HashMap<(DraftKey, Activity), Doing>);

impl Doings {
    /// One more of something begins in a place.
    fn begin(&mut self, place: DraftKey, activity: Activity, now: f64) -> Option<ActivitySignal> {
        match self.0.get_mut(&(place, activity)) {
            Some(doing) => {
                doing.count += 1;
                None
            }
            None => {
                self.0.insert((place, activity), Doing { count: 1, told_at: now });
                Some(signal(place, activity, true))
            }
        }
    }

    /// One of something ends in a place; it stops with the last.
    fn end(&mut self, place: DraftKey, activity: Activity) -> Option<ActivitySignal> {
        let doing = self.0.get_mut(&(place, activity))?;
        doing.count = doing.count.saturating_sub(1);
        if doing.count > 0 {
            return None;
        }
        self.0.remove(&(place, activity));
        Some(signal(place, activity, false))
    }

    /// Something stops in a place, however many of it were under way.
    fn stop(&mut self, place: DraftKey, activity: Activity) -> Option<ActivitySignal> {
        self.0.remove(&(place, activity)).map(|_| signal(place, activity, false))
    }

    /// What time changes: what goes on is told again every few seconds.
    fn tick(&mut self, now: f64) -> Vec<ActivitySignal> {
        let mut told = Vec::new();
        for ((place, activity), doing) in &mut self.0 {
            if now - doing.told_at >= RENEW_MS {
                doing.told_at = now;
                told.push(signal(*place, *activity, true));
            }
        }
        told
    }
}

fn signal(place: DraftKey, activity: Activity, active: bool) -> ActivitySignal {
    ActivitySignal { channel_id: place.0, thread_root: place.1, activity, active }
}

thread_local! {
    static DOINGS: RefCell<Doings> = RefCell::new(Doings::default());
}

fn tell(signals: impl IntoIterator<Item = ActivitySignal>) {
    for signal in signals {
        if let Ok(text) = serde_json::to_string(&signal) {
            crate::live::say(text);
        }
    }
}

/// Changes what the person is doing, and tells the server what changed.
fn change(apply: impl FnOnce(&mut Doings, f64) -> Option<ActivitySignal>) {
    keep_time();
    let now = js_sys::Date::now();
    let told = DOINGS.with(|doings| apply(&mut doings.borrow_mut(), now));
    tell(told);
}

/// Every second: what goes on is told again (started once, for the page's life).
fn keep_time() {
    thread_local!(static TICKING: Cell<bool> = const { Cell::new(false) });
    if TICKING.with(|t| t.replace(true)) {
        return;
    }
    gloo_timers::callback::Interval::new(1_000, || {
        let now = js_sys::Date::now();
        let told = DOINGS.with(|doings| doings.borrow_mut().tick(now));
        tell(told);
    })
    .forget();
}

/// A file begins uploading in a place.
pub fn begin_attaching(place: DraftKey) {
    change(|doings, now| doings.begin(place, Activity::Attaching, now));
}

/// A file finished uploading in a place (or failed to).
pub fn end_attaching(place: DraftKey) {
    change(|doings, _| doings.end(place, Activity::Attaching));
}

/// Whether the person is recording a voice message in a place.
pub fn recording(place: DraftKey, on: bool) {
    change(|doings, now| {
        let known = doings.0.contains_key(&(place, Activity::Recording));
        match (on, known) {
            (true, false) => doings.begin(place, Activity::Recording, now),
            (false, true) => doings.stop(place, Activity::Recording),
            _ => None,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::testing::c;

    /// The place the tests are in.
    fn here() -> DraftKey {
        (c(4), None)
    }

    #[test]
    fn recording_is_renewed_until_it_stops() {
        let mut doings = Doings::default();
        assert_eq!(doings.begin(here(), Activity::Recording, 0.0), Some(signal(here(), Activity::Recording, true)));
        assert!(doings.tick(2_000.0).is_empty());
        assert_eq!(doings.tick(3_000.0), vec![signal(here(), Activity::Recording, true)]);
        assert_eq!(doings.stop(here(), Activity::Recording), Some(signal(here(), Activity::Recording, false)));
        // Stopping what is not under way says nothing.
        assert_eq!(doings.stop(here(), Activity::Recording), None);
    }

    #[test]
    fn attaching_ends_with_the_last_file() {
        let mut doings = Doings::default();
        assert!(doings.begin(here(), Activity::Attaching, 0.0).is_some());
        assert_eq!(doings.begin(here(), Activity::Attaching, 10.0), None);
        assert_eq!(doings.end(here(), Activity::Attaching), None);
        // (It does not pause like typing: it is renewed until it ends.)
        assert_eq!(doings.tick(60_000.0), vec![signal(here(), Activity::Attaching, true)]);
        assert_eq!(doings.end(here(), Activity::Attaching), Some(signal(here(), Activity::Attaching, false)));
        assert_eq!(doings.end(here(), Activity::Attaching), None);
    }
}
