//! What the person is doing in a conversation (typing, recording a voice message, attaching a file), told to its members
//! through the live connection: as it starts, renewed every three seconds while it goes on (the server lets it lapse
//! otherwise), and as it stops. Typing stops by itself four seconds after the last keystroke.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use polybius_protocol::{Activity, ActivitySignal};

use crate::store::DraftKey;

/// How long typing lasts after the last keystroke.
const TYPING_PAUSE_MS: f64 = 4_000.0;
/// How often what goes on is told again.
const RENEW_MS: f64 = 3_000.0;

/// Something the person is doing in a place.
struct Doing {
    /// How many of it are under way (two files uploading at once end with the second).
    count: u32,
    /// When they last typed (for typing).
    typed_at: f64,
    /// When the server was last told.
    told_at: f64,
}

/// What the person is doing, and what to tell the server as it changes.
#[derive(Default)]
struct Doings(HashMap<(DraftKey, Activity), Doing>);

impl Doings {
    /// They typed in a place: typing begins there, or goes on.
    fn typed(&mut self, place: DraftKey, now: f64) -> Option<ActivitySignal> {
        match self.0.get_mut(&(place, Activity::Typing)) {
            Some(doing) => {
                doing.typed_at = now;
                None
            }
            None => {
                self.0.insert((place, Activity::Typing), Doing { count: 1, typed_at: now, told_at: now });
                Some(signal(place, Activity::Typing, true))
            }
        }
    }

    /// One more of something begins in a place.
    fn begin(&mut self, place: DraftKey, activity: Activity, now: f64) -> Option<ActivitySignal> {
        match self.0.get_mut(&(place, activity)) {
            Some(doing) => {
                doing.count += 1;
                None
            }
            None => {
                self.0.insert((place, activity), Doing { count: 1, typed_at: now, told_at: now });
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

    /// What time changes: typing paused long enough stops, and what goes on is told again every few seconds.
    fn tick(&mut self, now: f64) -> Vec<ActivitySignal> {
        let mut told = Vec::new();
        self.0.retain(|(place, activity), doing| {
            if *activity == Activity::Typing && now - doing.typed_at >= TYPING_PAUSE_MS {
                told.push(signal(*place, *activity, false));
                return false;
            }
            if now - doing.told_at >= RENEW_MS {
                doing.told_at = now;
                told.push(signal(*place, *activity, true));
            }
            true
        });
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

/// Every second: typing that paused stops, and what goes on is told again (started once, for the page's life).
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

/// The person typed in a place's message box.
pub fn typed(place: DraftKey) {
    change(|doings, now| doings.typed(place, now));
}

/// The person stopped typing in a place (they sent the message, or emptied the box).
pub fn stopped_typing(place: DraftKey) {
    change(|doings, _| doings.stop(place, Activity::Typing));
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

    const HERE: DraftKey = (4, None);

    #[test]
    fn typing_starts_once_and_pauses() {
        let mut doings = Doings::default();
        assert_eq!(doings.typed(HERE, 0.0), Some(signal(HERE, Activity::Typing, true)));
        assert_eq!(doings.typed(HERE, 1_000.0), None);
        // Renewed while it goes on.
        assert!(doings.tick(2_000.0).is_empty());
        assert_eq!(doings.tick(3_000.0), vec![signal(HERE, Activity::Typing, true)]);
        // Four seconds after the last keystroke, it stops.
        assert_eq!(doings.tick(5_000.0), vec![signal(HERE, Activity::Typing, false)]);
        assert!(doings.tick(9_000.0).is_empty());
        // Stopping what is not under way says nothing.
        assert_eq!(doings.stop(HERE, Activity::Typing), None);
    }

    #[test]
    fn attaching_ends_with_the_last_file() {
        let mut doings = Doings::default();
        assert!(doings.begin(HERE, Activity::Attaching, 0.0).is_some());
        assert_eq!(doings.begin(HERE, Activity::Attaching, 10.0), None);
        assert_eq!(doings.end(HERE, Activity::Attaching), None);
        // (It does not pause like typing: it is renewed until it ends.)
        assert_eq!(doings.tick(60_000.0), vec![signal(HERE, Activity::Attaching, true)]);
        assert_eq!(doings.end(HERE, Activity::Attaching), Some(signal(HERE, Activity::Attaching, false)));
        assert_eq!(doings.end(HERE, Activity::Attaching), None);
    }
}
