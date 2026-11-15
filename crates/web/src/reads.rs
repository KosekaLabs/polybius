//! Read receipts: who has read one's messages. The page tells the server how far the person has read where it shows a
//! conversation or a thread while it is in front of them (visible and focused), a second after it moves at most, and
//! never the same twice. Under one's own messages, the other parties who have read them show as small pictures, each
//! once, on the newest of one's messages they have read (stacked on its bottom-right corner); hovering them (or
//! pressing them long) names them, with when.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use polybius_protocol::{Id, MarkRead, ReadMark, Timestamp};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    store::{Pane, Screen, Store},
    time,
    ui::avatar,
};

/// A place: a conversation, and the thread in it (none for its messages outside threads).
type Place = (Id, Option<Id>);

/// How long the page waits before it tells the server, so that a burst of messages is told once.
const WAIT_MS: u32 = 1_000;
/// How long a finger rests on the row before it names the readers.
const LONG_PRESS_MS: u32 = 450;
/// How long the names stay after a long press.
const SHOWN_MS: u32 = 4_000;
/// How many readers' pictures a message shows at most: a pill counts the others.
const FACES: usize = 3;

/// Who shows under each of one's own messages: each other party in the place, with the newest message they have read
/// there, under the newest of one's messages they have read (at or after one's message, and before one's next one).
/// `shown`: the messages shown (their id and author), oldest first; `marks`: the conversation's, of every place in it.
/// Each list is in the order they read.
pub fn receipts(
    shown: &[(Id, Id)],
    me: Id,
    members: &[Id],
    marks: &[ReadMark],
    thread_root: Option<Id>,
) -> HashMap<Id, Vec<ReadMark>> {
    let mut own: Vec<Id> = shown.iter().filter(|(_, author)| *author == me).map(|(id, _)| *id).collect();
    own.sort_unstable();
    let mut under: HashMap<Id, Vec<ReadMark>> = HashMap::new();
    for mark in marks {
        if mark.thread_root != thread_root || mark.user_id == me || !members.contains(&mark.user_id) {
            continue;
        }
        // The newest of one's messages they have read.
        let newer = own.partition_point(|id| *id <= mark.message_id);
        if let Some(message) = newer.checked_sub(1).map(|i| own[i]) {
            under.entry(message).or_default().push(*mark);
        }
    }
    for readers in under.values_mut() {
        readers.sort_by_key(|m| (m.at, m.user_id));
    }
    under
}

/// A party's mark in a place, if they have one.
pub fn mark_of(marks: &[ReadMark], user_id: Id, place: Place) -> Option<Id> {
    marks.iter().find(|m| (m.user_id, m.channel_id, m.thread_root) == (user_id, place.0, place.1)).map(|m| m.message_id)
}

/// Takes in a mark: it replaces the same party's in the same place if it is further, and is added otherwise.
pub fn take(marks: &mut Vec<ReadMark>, mark: ReadMark) {
    match marks
        .iter_mut()
        .find(|m| m.user_id == mark.user_id && (m.channel_id, m.thread_root) == (mark.channel_id, mark.thread_root))
    {
        Some(known) if known.message_id < mark.message_id => *known = mark,
        Some(_) => {}
        None => marks.push(mark),
    }
}

/// When someone read, as it ends a sentence: `at 14:05`, `yesterday at 14:05`, `on Monday 9 November at 14:05`.
fn when(at: Timestamp) -> String {
    let clock = time::clock(at);
    #[allow(clippy::cast_possible_truncation)]
    let now = js_sys::Date::now() as Timestamp;
    if time::same_day(at, now) {
        return format!("at {clock}");
    }
    match time::day(at).as_str() {
        "Yesterday" => format!("yesterday at {clock}"),
        day => format!("on {day} at {clock}"),
    }
}

/// The sentence naming who read: `Read by Ada at 14:05, Claude at 14:07`.
fn read_by(store: Store, readers: &[ReadMark]) -> String {
    let named: Vec<String> = readers
        .iter()
        .map(|m| {
            let name = store.user(m.user_id).map_or_else(|| "Someone".to_owned(), |u| u.display_name);
            format!("{name} {}", when(m.at))
        })
        .collect();
    format!("Read by {}", named.join(", "))
}

/// Who read one of one's messages (none: nothing): their pictures stacked on its bottom-right corner, the first to read
/// on the corner and each next one to the left of the one before and over it (styles.css, `.receipts`), three at
/// most, then a pill counting the others. All of them are named, with when, on a hover, a focus or a long press.
pub fn receipts_view(store: Store, readers: ReadSignal<Vec<ReadMark>>) -> View {
    let pressed = create_signal(false);
    let timer: Rc<RefCell<Option<gloo_timers::callback::Timeout>>> = Rc::default();
    let start = {
        let timer = timer.clone();
        move |e: web_sys::PointerEvent| {
            if e.pointer_type() == "mouse" {
                return;
            }
            let later = gloo_timers::callback::Timeout::new(LONG_PRESS_MS, move || {
                if pressed.is_alive() {
                    pressed.set(true);
                    gloo_timers::callback::Timeout::new(SHOWN_MS, move || {
                        if pressed.is_alive() {
                            pressed.set(false);
                        }
                    })
                    .forget();
                }
            });
            *timer.borrow_mut() = Some(later);
        }
    };
    // A press that ends early, or moves away, is no long press.
    let end = move |_: web_sys::PointerEvent| {
        timer.borrow_mut().take();
    };
    let cancel = end.clone();
    view! {
        (if readers.with(Vec::is_empty) {
            view! {}
        } else {
            let list = readers.get_clone();
            let words = read_by(store, &list);
            let label = words.clone();
            let faces = list
                .iter()
                .take(FACES)
                .map(|m| {
                    let user = m.user_id;
                    let face = avatar(store, user, "h-[var(--read-face)] w-[var(--read-face)] text-[7px]");
                    view! { span(class="receipt-face") { (face) } }
                })
                .collect::<Vec<_>>();
            let more = match list.len().saturating_sub(FACES) {
                0 => view! {},
                others => view! { span(class="receipt-more") { (format!("+{others}")) } },
            };
            let (start, end, cancel) = (start.clone(), end.clone(), cancel.clone());
            view! {
                div(class="receipts") {
                    span(
                        class=move || if pressed.get() { "receipt-faces open" } else { "receipt-faces" },
                        tabindex="0",
                        aria-label=label,
                        on:pointerdown=start,
                        on:pointerup=end,
                        on:pointercancel=cancel,
                        on:contextmenu=|e: web_sys::MouseEvent| e.prevent_default(),
                    ) {
                        span(class="receipt-stack") { (faces) (more) }
                        span(class="receipt-names glass-chip", aria-hidden="true") { (words) }
                    }
                }
            }
        })
    }
}

thread_local! {
    /// How far the server was told the person read, by person and place.
    static TOLD: RefCell<HashMap<(Id, Place), Id>> = RefCell::new(HashMap::new());
    /// What is to be told, once the wait is over.
    static WANTED: RefCell<HashMap<Place, Id>> = RefCell::new(HashMap::new());
    /// Whether a wait is under way.
    static WAITING: Cell<bool> = const { Cell::new(false) };
    /// Whether the page's listeners are set (once for its life).
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

/// Whether the page is in front of its person: shown, and focused.
fn in_front() -> bool {
    web_sys::window().and_then(|w| w.document()).is_some_and(|d| !d.hidden() && d.has_focus().unwrap_or(false))
}

/// Keeps `store.in_front` current as the page is shown, hidden, focused or left (listening once for the page's life).
fn listen(store: Store) {
    store.in_front.set(in_front());
    if LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let on_change = Closure::<dyn FnMut()>::new(move || store.in_front.set(in_front()));
    for kind in ["focus", "blur"] {
        let _ = window.add_event_listener_with_callback(kind, on_change.as_ref().unchecked_ref());
    }
    if let Some(document) = window.document() {
        let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    }
    on_change.forget(); // lives as long as the page
}

/// Tells the server how far the person reads, as long as the conversation view lives: where the page shows the
/// conversation's messages or a thread while it is in front of them (on a phone, not under the menu), up to the newest
/// message there. A place whose newest message is the person's own is read already: posting it read up to it.
pub fn follow(store: Store) {
    listen(store);
    create_effect(move || {
        let shown = store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat && !store.sidebar_open.get();
        if !store.in_front.get() || !shown {
            return;
        }
        let Some(channel) = store.current.get() else { return };
        let me = store.me_id();
        let newest = store.messages.with(|m| m.last().filter(|m| m.channel_id == channel).map(|m| (m.id, m.author_id)));
        if let Some((newest, author)) = newest
            && author != me
        {
            want(store, (channel, None), newest);
        }
        let thread = store.thread.with(|t| {
            t.as_ref().filter(|t| t.root.channel_id == channel).map(|t| {
                let newest = t.replies.last().unwrap_or(&t.root);
                (t.root.id, newest.id, newest.author_id)
            })
        });
        if let Some((root, newest, author)) = thread
            && author != me
        {
            want(store, (channel, Some(root)), newest);
        }
    });
}

/// Whether the server knows the person read `place` up to `message` already: it said so, or was told so.
fn known(store: Store, place: Place, message: Id) -> bool {
    let me = store.me_id();
    let said = store.reads.with_untracked(|marks| mark_of(marks, me, place));
    let told = TOLD.with(|t| t.borrow().get(&(me, place)).copied());
    said.max(told).is_some_and(|at| at >= message)
}

/// The person has read `place` up to `message`: the server hears it after the wait, unless it knows already.
fn want(store: Store, place: Place, message: Id) {
    if known(store, place, message) {
        return;
    }
    WANTED.with(|w| {
        let mut wanted = w.borrow_mut();
        let entry = wanted.entry(place).or_insert(message);
        *entry = (*entry).max(message);
    });
    if WAITING.with(|w| w.replace(true)) {
        return;
    }
    gloo_timers::callback::Timeout::new(WAIT_MS, move || {
        WAITING.with(|w| w.set(false));
        for (place, message) in WANTED.with(|w| std::mem::take(&mut *w.borrow_mut())) {
            tell(store, place, message);
        }
    })
    .forget();
}

/// Tells the server the person read `place` up to `message`, unless it knows already (told again only if it failed).
fn tell(store: Store, place: Place, message: Id) {
    if known(store, place, message) {
        return;
    }
    let key = (store.me_id(), place);
    TOLD.with(|t| t.borrow_mut().insert(key, message));
    spawn_local(async move {
        let form = MarkRead { thread_root: place.1, message_id: message };
        if crate::api::post::<()>(&format!("/api/channels/{}/reads", place.0), &form).await.is_err() {
            TOLD.with(|t| {
                let mut told = t.borrow_mut();
                if told.get(&key) == Some(&message) {
                    told.remove(&key);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Id = 1;
    const BO: Id = 2;
    const CLAUDE: Id = 3;
    const GONE: Id = 4;

    fn mark(user_id: Id, thread_root: Option<Id>, message_id: Id, at: Timestamp) -> ReadMark {
        ReadMark { user_id, channel_id: 7, thread_root, message_id, at }
    }

    #[test]
    fn each_reader_shows_once_under_the_newest_of_ones_messages_they_read() {
        // Mine: 10, 12, 15; theirs: 11, 13, 14.
        let shown = [(10, ME), (11, BO), (12, ME), (13, CLAUDE), (14, BO), (15, ME)];
        let members = [ME, BO, CLAUDE];
        let marks = [mark(BO, None, 14, 500), mark(CLAUDE, None, 12, 400), mark(ME, None, 15, 600)];
        let under = receipts(&shown, ME, &members, &marks, None);
        // Both read 12, and not 15: under 12, in the order they read. Never oneself; nobody under 10 or 15.
        let readers: Vec<Id> = under[&12].iter().map(|m| m.user_id).collect();
        assert_eq!(readers, [CLAUDE, BO]);
        assert_eq!(under.len(), 1);

        // Read to one's newest message, or past it: under it.
        let marks = [mark(BO, None, 15, 700), mark(CLAUDE, None, 16, 800)];
        let under = receipts(&shown, ME, &members, &marks, None);
        assert_eq!(under[&15].len(), 2);
        assert_eq!(under.len(), 1);

        // Read before one's first message shown: nowhere.
        let under = receipts(&shown, ME, &members, &[mark(BO, None, 9, 1)], None);
        assert!(under.is_empty());
    }

    #[test]
    fn only_the_places_marks_of_its_present_members_count() {
        let shown = [(10, ME), (11, BO)];
        let marks = [mark(BO, Some(10), 11, 1), mark(GONE, None, 11, 2), mark(CLAUDE, None, 10, 3)];
        // Outside threads: Bo's mark is the thread's, and whoever left the conversation is not shown.
        let under = receipts(&shown, ME, &[ME, BO, CLAUDE], &marks, None);
        assert_eq!(under[&10].iter().map(|m| m.user_id).collect::<Vec<_>>(), [CLAUDE]);
        // In the thread: only its marks.
        let under = receipts(&shown, ME, &[ME, BO, CLAUDE], &marks, Some(10));
        assert_eq!(under[&10].iter().map(|m| m.user_id).collect::<Vec<_>>(), [BO]);
        // Nothing of one's own: nothing to show.
        assert!(receipts(&[(11, BO)], ME, &[ME, BO], &marks, Some(10)).is_empty());
    }

    #[test]
    fn marks_taken_in_only_move_forward() {
        let mut marks = vec![mark(BO, None, 5, 1)];
        take(&mut marks, mark(BO, None, 3, 2));
        assert_eq!(marks, [mark(BO, None, 5, 1)]);
        take(&mut marks, mark(BO, None, 8, 3));
        take(&mut marks, mark(BO, Some(5), 6, 4));
        assert_eq!(marks, [mark(BO, None, 8, 3), mark(BO, Some(5), 6, 4)]);
        assert_eq!(mark_of(&marks, BO, (7, Some(5))), Some(6));
        assert_eq!(mark_of(&marks, BO, (8, None)), None);
    }
}
