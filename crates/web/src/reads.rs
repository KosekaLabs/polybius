//! Read receipts: who has read one's messages, and what is unread for oneself. The page tells the server how far the
//! person has read where it shows a conversation or a thread while it is in front of them (visible and focused), a
//! second after it moves at most, and never the same twice. Under one's own messages, the other parties who have read
//! them show as small pictures, each once, on the newest of one's messages they have read (stacked on its bottom-right
//! corner); hovering them (or pressing them long) names them, with when.
//!
//! What is unread (the ring around a conversation's picture in the sidebar, the count in the tab's title, a dot on the
//! reply count of a thread with replies new to the person) is the person's, outside threads and in their own threads,
//! kept on the server, never the device's (`Standing`): the page takes it with the workspace, follows the person's own
//! read marks as they move on any of their devices (each of their connections is told), and asks again when it comes
//! back in front (a phone's page in the background may have missed them).

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use polybius_protocol::{
    Event, Id, MarkRead, Message, MessageAt, Place, ReadMark, ReadState, Timestamp, follows_thread, mentions,
};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    i18n::{tr, trf},
    store::{Pane, Phase, Screen, Store},
    time,
    ui::avatar,
};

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
/// `shown`: the messages shown (each as a mark names it, and its author), oldest first; `marks`: the conversation's, of
/// every place in it. Each list is in the order they read; each is under its message's id.
pub fn receipts(
    shown: &[(MessageAt, Id)],
    me: Id,
    members: &[Id],
    marks: &[ReadMark],
    thread_root: Option<Id>,
) -> HashMap<Id, Vec<ReadMark>> {
    let mut own: Vec<MessageAt> = shown.iter().filter(|(_, author)| *author == me).map(|(at, _)| *at).collect();
    own.sort_unstable_by_key(|m| m.at);
    let mut under: HashMap<Id, Vec<ReadMark>> = HashMap::new();
    for mark in marks {
        if mark.thread_root != thread_root || mark.user_id == me || !members.contains(&mark.user_id) {
            continue;
        }
        // The newest of one's messages they have read (by the moment each was posted, as marks are compared).
        let newer = own.partition_point(|m| m.at <= mark.message.at);
        if let Some(message) = newer.checked_sub(1).map(|i| own[i].id) {
            under.entry(message).or_default().push(*mark);
        }
    }
    for readers in under.values_mut() {
        // (Read at the same moment, in a fixed order that means nothing.)
        readers.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.user_id.as_str().cmp(b.user_id.as_str())));
    }
    under
}

/// A party's mark in a place, if they have one.
pub fn mark_of(marks: &[ReadMark], user_id: Id, place: Place) -> Option<MessageAt> {
    marks.iter().find(|m| (m.user_id, m.channel_id, m.thread_root) == (user_id, place.0, place.1)).map(|m| m.message)
}

/// Takes in a mark: it replaces the same party's in the same place if it is further, and is added otherwise.
pub fn take(marks: &mut Vec<ReadMark>, mark: ReadMark) {
    match marks
        .iter_mut()
        .find(|m| m.user_id == mark.user_id && (m.channel_id, m.thread_root) == (mark.channel_id, mark.thread_root))
    {
        Some(known) if known.message.at < mark.message.at => *known = mark,
        Some(_) => {}
        None => marks.push(mark),
    }
}

/// Where the person stands in each of their places (a conversation outside threads, or a thread in it): the newest
/// message they read there, and the newest there that is not their own doing (`Message::is_own`: someone else's, a
/// change someone else made even in their name, a notice of Polybius's); in a thread, only where it may be new to them
/// (`theirs`). A place is unread while the second is past the first; a conversation, while it is so outside threads
/// or in one of its threads (`is_unread`). Both only move forward, whatever brings them (the server's word, a live
/// event, the page itself as the person reads), so what arrives late never undoes what came before it; only a message
/// deleted takes one back, and the server is asked again then.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// By place, the newest message the person read there. A thread they have read in is one of theirs.
    read: HashMap<Place, MessageAt>,
    /// By place, the newest message there that may be new to the person.
    newest: HashMap<Place, MessageAt>,
}

/// Whether a reply may be new to the person: it is in one of their threads (`follows_thread`: any thread of a direct
/// conversation; elsewhere, one whose first message they wrote or one they have read in), or it mentions them by their
/// handle (`mentions`). The server counts by the same two (`reads::states`).
pub fn theirs(me: Id, handle: &str, direct: bool, reply: &Message, root: Option<&Message>, read_in: bool) -> bool {
    follows_thread(direct, root.is_some_and(|root| root.author_id == me), read_in) || mentions(&reply.body, handle)
}

impl Standing {
    /// Takes in what the server says of the person's places.
    pub fn take(&mut self, state: &ReadState) {
        for stand in &state.places {
            if let Some(read) = stand.read {
                self.read_to(stand.place(), read);
            }
            if let Some(newest) = stand.newest {
                self.wrote(stand.place(), newest);
            }
        }
        // A thread it lists nothing new in has nothing new, as far as the server knew: what the page heard past that
        // stays. (Outside threads the person's mark, always listed, says it.)
        let Some(upto) = state.upto else { return };
        let listed = |channel: Id| state.at((channel, None)).is_some();
        let done: Vec<(Place, MessageAt)> = self
            .newest
            .iter()
            .filter(|(place, newest)| place.1.is_some() && listed(place.0) && newest.at <= upto)
            .filter(|(place, _)| state.at(**place).is_none_or(|stand| stand.newest.is_none()))
            .map(|(place, newest)| (*place, *newest))
            .collect();
        for (place, newest) in done {
            self.read_to(place, newest);
        }
    }

    /// Keeps only the conversations the person is in.
    pub fn keep_only(&mut self, channels: &HashSet<Id>) {
        self.read.retain(|place, _| channels.contains(&place.0));
        self.newest.retain(|place, _| channels.contains(&place.0));
    }

    /// The person has read `place` up to `message` (a thread: it is one of theirs from then on).
    pub fn read_to(&mut self, place: Place, message: MessageAt) {
        let read = self.read.entry(place).or_insert(message);
        if read.at < message.at {
            *read = message;
        }
    }

    /// Whether the person has read `place` up to `message` already.
    pub fn has_read(&self, place: Place, message: MessageAt) -> bool {
        self.read.get(&place).is_some_and(|read| read.at >= message.at)
    }

    /// Whether the person has read in `place` (a thread: it is one of theirs).
    pub fn read_in(&self, place: Place) -> bool {
        self.read.contains_key(&place)
    }

    /// Something that may be new to the person came to `place`: `message`.
    fn wrote(&mut self, place: Place, message: MessageAt) {
        let newest = self.newest.entry(place).or_insert(message);
        if newest.at < message.at {
            *newest = message;
        }
    }

    /// Whether something new to the person came to `place` past what they read there (a thread with it shows a dot on
    /// its reply count).
    pub fn is_place_unread(&self, place: Place) -> bool {
        self.newest.get(&place).is_some_and(|newest| !self.has_read(place, *newest))
    }

    /// Whether something new to the person came to `channel` past what they read there, outside threads or in one of
    /// their threads: a reply newer than the conversation as they last looked at it (`glanced`).
    pub fn is_unread(&self, channel: Id) -> bool {
        self.is_place_unread((channel, None)) || self.glanced(channel).is_some()
    }

    /// The newest reply new to the person in one of their threads in `channel` that is newer than the conversation as
    /// they last looked at it (its mark outside threads), if one is: shown, the conversation is looked at up to it
    /// (`follow`), and the thread's new replies show as its dot, no longer as the conversation unread.
    pub fn glanced(&self, channel: Id) -> Option<MessageAt> {
        self.newest
            .iter()
            .filter(|(place, newest)| {
                place.0 == channel
                    && place.1.is_some()
                    && self.is_place_unread(**place)
                    && !self.has_read((channel, None), **newest)
            })
            .map(|(_, newest)| *newest)
            .max_by_key(|newest| newest.at)
    }

    /// The conversations unread.
    pub fn unread(&self) -> HashSet<Id> {
        self.newest.keys().map(|place| place.0).filter(|id| self.is_unread(*id)).collect()
    }

    /// Whether an event may move where the person stands.
    pub fn moved_by(event: &Event) -> bool {
        matches!(event, Event::MessagePosted { .. } | Event::MessageDeleted { .. } | Event::Read(_) | Event::ChannelLeft { .. })
    }

    /// Takes in a live event, for the person `me` (whose handle is `handle`; `direct`: whether the event's
    /// conversation is a direct one): a message that is not their own doing (the agent's commits landed in their name
    /// are not), outside threads or a reply that may be new to them (`theirs`); the person's own read mark (read on
    /// this device or another); a message deleted; a conversation left. Says whether the server must be asked again:
    /// the newest message new to them in a place was deleted, and what came before it may still be new.
    pub fn hear(&mut self, me: Id, handle: &str, direct: bool, event: &Event) -> bool {
        match event {
            Event::MessagePosted { message, root } if !message.is_own(me) => {
                let place = message.place();
                // (Everyone in a conversation follows it outside threads.)
                if place.1.is_none() || theirs(me, handle, direct, message, root.as_ref(), self.read_in(place)) {
                    self.wrote(place, message.at());
                }
            }
            Event::Read(mark) if mark.user_id == me => self.read_to((mark.channel_id, mark.thread_root), mark.message),
            Event::MessageDeleted { channel_id, id, root } => {
                // (A message outside threads takes the thread it began with it.)
                let mut ask = false;
                if root.is_none() {
                    let thread = (*channel_id, Some(*id));
                    ask = self.is_place_unread(thread);
                    self.read.remove(&thread);
                    self.newest.remove(&thread);
                }
                let place = (*channel_id, root.as_ref().map(|root| root.id));
                if self.newest.get(&place).map(|newest| newest.id) == Some(*id) {
                    let unread = match place.1 {
                        None => self.is_unread(*channel_id),
                        Some(_) => self.is_place_unread(place),
                    };
                    self.newest.remove(&place);
                    return unread || ask;
                }
            }
            Event::ChannelLeft { channel_id } => {
                self.read.retain(|place, _| place.0 != *channel_id);
                self.newest.retain(|place, _| place.0 != *channel_id);
            }
            _ => {}
        }
        false
    }
}

/// Asks the server where the person stands in each of their places, and takes it in.
pub fn ask_standing(store: Store) {
    spawn_local(async move {
        if let Ok(state) = crate::api::get::<ReadState>("/api/reads").await {
            store.standing.update(|s| s.take(&state));
        }
    });
}

/// How long, at least, between two askings when the page comes back in front.
const ASK_EVERY_MS: f64 = 2_000.0;

/// Catches up with what the person read elsewhere each time the page comes back in front (shown again, or restored
/// from the browser's cache): a phone's page in the background may have heard nothing meanwhile (listening once for
/// the page's life).
pub fn catch_up(store: Store) {
    thread_local! {
        static CATCHING_UP: Cell<bool> = const { Cell::new(false) };
        static ASKED: Cell<f64> = const { Cell::new(0.0) };
    }
    if CATCHING_UP.with(|c| c.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let on_show = Closure::<dyn FnMut()>::new(move || {
        let shown = web_sys::window().and_then(|w| w.document()).is_some_and(|d| !d.hidden());
        let now = js_sys::Date::now();
        if !shown || store.phase.get_untracked() != Phase::Ready || now - ASKED.with(Cell::get) < ASK_EVERY_MS {
            return;
        }
        ASKED.with(|asked| asked.set(now));
        ask_standing(store);
    });
    let _ = window.add_event_listener_with_callback("pageshow", on_show.as_ref().unchecked_ref());
    if let Some(document) = window.document() {
        let _ = document.add_event_listener_with_callback("visibilitychange", on_show.as_ref().unchecked_ref());
    }
    on_show.forget(); // lives as long as the page
}

/// When someone read, as it ends a sentence: `at 14:05`, `yesterday at 14:05`, `on Monday 9 November at 14:05`.
pub(crate) fn when(at: Timestamp) -> String {
    let clock = time::clock(at);
    #[allow(clippy::cast_possible_truncation)]
    let now = js_sys::Date::now() as Timestamp;
    if time::same_day(at, now) {
        return trf("at {time}", &[("time", &clock)]);
    }
    match time::day_of(at) {
        time::Day::Today => trf("at {time}", &[("time", &clock)]),
        time::Day::Yesterday => trf("yesterday at {time}", &[("time", &clock)]),
        time::Day::On(day) => trf("on {day} at {time}", &[("day", &day), ("time", &clock)]),
    }
}

/// The sentence naming who read: `Read by Ada at 14:05, Claude at 14:07`.
fn read_by(store: Store, readers: &[ReadMark]) -> String {
    let named: Vec<String> = readers
        .iter()
        .map(|m| {
            let name = store.user(m.user_id).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name);
            format!("{name} {}", when(m.at))
        })
        .collect();
    trf("Read by {names}", &[("names", &named.join(", "))])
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
                    let face = avatar(store, user, "h-[var(--read-face)] w-[var(--read-face)]");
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
    static TOLD: RefCell<HashMap<(Id, Place), MessageAt>> = RefCell::new(HashMap::new());
    /// What is to be told, once the wait is over.
    static WANTED: RefCell<HashMap<Place, MessageAt>> = RefCell::new(HashMap::new());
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
/// message there, whoever's it is. Even when it is the person's own doing (`Message::is_own`): what they typed marks
/// them read up to it as it is posted, but what Polybius posts as theirs (an update's notice, a push from their own
/// git, a merge) does not, and a message of someone else's before it would stay unread for ever, its ring coming back
/// at every reload until someone else wrote. (Told only if the server does not know it already, see `known`.)
pub fn follow(store: Store) {
    listen(store);
    create_effect(move || {
        let shown = store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat && !store.sidebar_open.get();
        if !store.in_front.get() || !shown {
            return;
        }
        let Some(channel) = store.current.get() else { return };
        let newest = store.conversation.messages.with(|m| m.last().filter(|m| m.channel_id == channel).map(Message::at));
        if let Some(newest) = newest {
            want(store, (channel, None), newest);
        }
        // (The thread open beside it, named by its first message, up to its newest reply, or to that first message
        // while it has none.)
        let thread = store.thread.messages.with(|m| match (m.first(), m.last()) {
            (Some(first), Some(last)) if first.channel_id == channel => Some((first.id, last.at())),
            _ => None,
        });
        if let Some((root, newest)) = thread {
            want(store, (channel, Some(root)), newest);
        }
    });
    // The conversation shown is looked at up to its threads' newest replies too: they stay new in their threads (the
    // dot on their reply count), but no longer make the conversation unread once it is left. (Told after this run:
    // `want` moves the standing this follows.)
    create_effect(move || {
        let shown = store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat && !store.sidebar_open.get();
        if !store.in_front.get() || !shown {
            return;
        }
        let Some(channel) = store.current.get() else { return };
        if let Some(reply) = store.standing.with(|s| s.glanced(channel)) {
            spawn_local(async move { want(store, (channel, None), reply) });
        }
    });
}

/// Whether the server knows the person read `place` up to `message` already: it said so, or was told so.
/// (With no one signed in, there is nothing to tell.)
fn known(store: Store, place: Place, message: MessageAt) -> bool {
    let Some(me) = store.me_id() else { return true };
    let said = store.reads.with_untracked(|marks| mark_of(marks, me, place));
    let told = TOLD.with(|t| t.borrow().get(&(me, place)).copied());
    [said, told].into_iter().flatten().any(|known| known.at >= message.at)
}

/// The person has read `place` up to `message`: it is no longer unread here at once, and the server hears it after the
/// wait, unless it knows already (then tells their other devices).
fn want(store: Store, place: Place, message: MessageAt) {
    if !store.standing.with_untracked(|s| s.has_read(place, message)) {
        store.standing.update(|s| s.read_to(place, message));
    }
    if known(store, place, message) {
        return;
    }
    WANTED.with(|w| {
        let mut wanted = w.borrow_mut();
        let entry = wanted.entry(place).or_insert(message);
        if entry.at < message.at {
            *entry = message;
        }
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
fn tell(store: Store, place: Place, message: MessageAt) {
    if known(store, place, message) {
        return;
    }
    let Some(me) = store.me_id() else { return };
    let key = (me, place);
    TOLD.with(|t| t.borrow_mut().insert(key, message));
    spawn_local(async move {
        let form = MarkRead { thread_root: place.1, message_id: message.id };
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
    use polybius_protocol::PlaceState;

    use super::*;
    use crate::test_ids::{at as at_msg, c, m};

    const ME: Id = Id::constant("partyme00001");
    const BO: Id = Id::constant("partybo00002");
    const CLAUDE: Id = Id::constant("partyclaude3");
    const GONE: Id = Id::constant("partygone004");

    fn mark(user_id: Id, thread_root: Option<i64>, message: i64, at: Timestamp) -> ReadMark {
        ReadMark { user_id, channel_id: c(7), thread_root: thread_root.map(m), message: at_msg(message), at }
    }

    #[test]
    fn each_reader_shows_once_under_the_newest_of_ones_messages_they_read() {
        // Mine: 10, 12, 15; theirs: 11, 13, 14.
        let shown = [(at_msg(10), ME), (at_msg(11), BO), (at_msg(12), ME), (at_msg(13), CLAUDE), (at_msg(14), BO), (at_msg(15), ME)];
        let members = [ME, BO, CLAUDE];
        let marks = [mark(BO, None, 14, 500), mark(CLAUDE, None, 12, 400), mark(ME, None, 15, 600)];
        let under = receipts(&shown, ME, &members, &marks, None);
        // Both read 12, and not 15: under 12, in the order they read. Never oneself; nobody under 10 or 15.
        let readers: Vec<Id> = under[&m(12)].iter().map(|m| m.user_id).collect();
        assert_eq!(readers, [CLAUDE, BO]);
        assert_eq!(under.len(), 1);

        // Read to one's newest message, or past it: under it.
        let marks = [mark(BO, None, 15, 700), mark(CLAUDE, None, 16, 800)];
        let under = receipts(&shown, ME, &members, &marks, None);
        assert_eq!(under[&m(15)].len(), 2);
        assert_eq!(under.len(), 1);

        // Read before one's first message shown: nowhere.
        let under = receipts(&shown, ME, &members, &[mark(BO, None, 9, 1)], None);
        assert!(under.is_empty());
    }

    #[test]
    fn only_the_places_marks_of_its_present_members_count() {
        let shown = [(at_msg(10), ME), (at_msg(11), BO)];
        let marks = [mark(BO, Some(10), 11, 1), mark(GONE, None, 11, 2), mark(CLAUDE, None, 10, 3)];
        // Outside threads: Bo's mark is the thread's, and whoever left the conversation is not shown.
        let under = receipts(&shown, ME, &[ME, BO, CLAUDE], &marks, None);
        assert_eq!(under[&m(10)].iter().map(|m| m.user_id).collect::<Vec<_>>(), [CLAUDE]);
        // In the thread: only its marks.
        let under = receipts(&shown, ME, &[ME, BO, CLAUDE], &marks, Some(m(10)));
        assert_eq!(under[&m(10)].iter().map(|m| m.user_id).collect::<Vec<_>>(), [BO]);
        // Nothing of one's own: nothing to show.
        assert!(receipts(&[(at_msg(11), BO)], ME, &[ME, BO], &marks, Some(m(10))).is_empty());
    }

    fn posted(id: i64, author_id: Id, thread_root: Option<i64>) -> Event {
        let message = serde_json::from_value(serde_json::json!({
            "id": m(id), "channel_id": c(7), "author_id": author_id, "thread_root": thread_root.map(m), "body": "",
            "created_at": id, "edited_at": null, "reply_count": 0,
        }))
        .unwrap();
        // (A reply comes with its root; the root's own fields do not matter here.)
        let root = thread_root.map(|root| {
            serde_json::from_value(serde_json::json!({
                "id": m(root), "channel_id": c(7), "author_id": BO, "thread_root": null, "body": "",
                "created_at": root, "edited_at": null, "reply_count": 1,
            }))
            .unwrap()
        });
        Event::MessagePosted { message, root }
    }

    /// A message outside threads posted in #7 as from `author_id`, with these fields besides (a push's record, a notice
    /// of Polybius's).
    fn posted_with(id: i64, author_id: Id, fields: serde_json::Value) -> Event {
        let mut message = serde_json::json!({
            "id": m(id), "channel_id": c(7), "author_id": author_id, "thread_root": null, "body": "",
            "created_at": id, "edited_at": null, "reply_count": 0,
        });
        message.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        Event::MessagePosted { message: serde_json::from_value(message).unwrap(), root: None }
    }

    /// The record of a change to the repository that `made_by` made (none: a record from before that was kept).
    fn record(made_by: Option<Id>) -> serde_json::Value {
        serde_json::json!({ "push": { "repository": "polybius", "refs": [], "made_by": made_by } })
    }

    #[test]
    fn what_the_agent_landed_in_ones_name_is_new_and_ones_own_push_is_not() {
        let mut standing = Standing::default();
        standing.take(&state(Some(5), None));
        // One's own push, from one's own git, told as from oneself: not new. Nor a record from before.
        standing.hear(ME, "me", false, &posted_with(6, ME, record(Some(ME))));
        standing.hear(ME, "me", false, &posted_with(7, ME, record(None)));
        assert!(!standing.is_unread(c(7)));
        // The agent's commits in one's name, landed by Polybius: told as from oneself, still new.
        standing.hear(ME, "me", false, &posted_with(8, ME, record(Some(CLAUDE))));
        assert!(standing.is_unread(c(7)));
        // Read here: the page reads it (`follow`), and it is read.
        standing.read_to((c(7), None), at_msg(8));
        assert!(!standing.is_unread(c(7)));
        // Someone else's commits merged by oneself: one's own doing.
        standing.hear(ME, "me", false, &posted_with(9, BO, record(Some(ME))));
        assert!(!standing.is_unread(c(7)));
        // A notice of Polybius's: new to every person there, even told as from them.
        standing.hear(ME, "me", false, &posted_with(10, CLAUDE, serde_json::json!({ "by_polybius": true })));
        assert!(standing.is_unread(c(7)));
        standing.read_to((c(7), None), at_msg(10));
        standing.hear(ME, "me", false, &posted_with(11, ME, serde_json::json!({ "by_polybius": true })));
        assert!(standing.is_unread(c(7)));
    }

    #[test]
    fn what_came_before_ones_own_notice_is_read_once_read_up_to_it() {
        // Someone's message, then an update's notice in one's name (one's own doing, never new itself).
        let mut standing = Standing::default();
        standing.take(&state(Some(5), None));
        standing.hear(ME, "me", false, &posted(6, BO, None));
        standing.hear(ME, "me", false, &posted_with(7, ME, serde_json::json!({ "notice": { "paragraphs": [] } })));
        assert!(standing.is_unread(c(7)));
        // The page reads up to the newest message shown, whoever's (`follow`): both are read.
        standing.read_to((c(7), None), at_msg(7));
        assert!(!standing.is_unread(c(7)));
    }

    /// Where the person stands in a place, as the server says it: their mark there, and the newest message new to them.
    fn at(channel_id: Id, thread_root: Option<i64>, read: Option<i64>, newest: Option<i64>) -> PlaceState {
        PlaceState { channel_id, thread_root: thread_root.map(m), read: read.map(at_msg), newest: newest.map(at_msg) }
    }

    /// The server's word: where the person stands in these places, and the newest message it knew of.
    fn said(places: &[PlaceState], upto: Option<Timestamp>) -> ReadState {
        ReadState { places: places.to_vec(), upto }
    }

    /// The server's word of #7 outside threads alone.
    fn state(read: Option<i64>, newest: Option<i64>) -> ReadState {
        said(&[at(c(7), None, read, newest)], None)
    }

    #[test]
    fn reading_on_another_device_clears_what_is_unread_here() {
        // The phone's page: #7 is unread (Bo wrote 8 past the person's mark at 5).
        let mut standing = Standing::default();
        standing.take(&said(&[at(c(7), None, Some(5), Some(8)), at(c(9), None, Some(3), None)], None));
        assert_eq!(standing.unread(), HashSet::from([c(7)]));
        // Someone else reading it, or the person reading a thread there, changes nothing for them.
        assert!(!standing.hear(ME, "me", false, &Event::Read(mark(BO, None, 8, 1))));
        assert!(!standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(2), 8, 1))));
        assert!(standing.is_unread(c(7)));
        // The person read it on their computer: their own mark comes to every page of theirs, and the ring goes.
        assert!(!standing.hear(ME, "me", false, &Event::Read(mark(ME, None, 8, 2))));
        assert!(standing.unread().is_empty());
    }

    #[test]
    fn what_comes_late_never_undoes_what_came_before() {
        let mut standing = Standing::default();
        // Someone else writes outside threads: unread. One's own messages and a thread's replies are not.
        standing.hear(ME, "me", false, &posted(10, ME, None));
        standing.hear(ME, "me", false, &posted(11, BO, Some(4)));
        assert!(standing.unread().is_empty());
        standing.hear(ME, "me", false, &posted(12, BO, None));
        assert_eq!(standing.unread(), HashSet::from([c(7)]));
        // A mark from before that message (read elsewhere while it was on its way) leaves it unread.
        standing.hear(ME, "me", false, &Event::Read(mark(ME, None, 10, 1)));
        assert!(standing.is_unread(c(7)));
        // So does the server's word if it left before the message did; a mark past it reads it.
        standing.take(&state(Some(9), None));
        assert!(standing.is_unread(c(7)));
        standing.take(&state(Some(12), None));
        assert!(!standing.is_unread(c(7)));
        // The page reading it itself (`want`) does as well, and a mark from before comes too late to undo it.
        standing.hear(ME, "me", false, &posted(13, CLAUDE, None));
        standing.read_to((c(7), None), at_msg(13));
        standing.hear(ME, "me", false, &Event::Read(mark(ME, None, 12, 2)));
        assert!(!standing.is_unread(c(7)));
    }

    #[test]
    fn a_deleted_message_is_new_no_more_and_left_conversations_are_forgotten() {
        let mut standing = Standing::default();
        standing.take(&state(Some(5), Some(8)));
        let deleted = |id| Event::MessageDeleted { channel_id: c(7), id: m(id), root: None };
        // An older one: nothing changes.
        assert!(!standing.hear(ME, "me", false, &deleted(6)));
        assert!(standing.is_unread(c(7)));
        // The newest someone else wrote: read meanwhile, and the server is asked what is still new there.
        assert!(standing.hear(ME, "me", false, &deleted(8)));
        assert!(!standing.is_unread(c(7)));
        standing.take(&state(Some(5), Some(6)));
        assert!(standing.is_unread(c(7)));
        // A conversation left, or no longer listed, is never unread.
        standing.hear(ME, "me", false, &Event::ChannelLeft { channel_id: c(7) });
        assert!(standing.unread().is_empty());
        standing.take(&said(&[at(c(7), None, Some(5), Some(6)), at(c(9), None, None, Some(2))], None));
        standing.keep_only(&HashSet::from([c(9)]));
        assert_eq!(standing.unread(), HashSet::from([c(9)]));
        // Events that do not concern it are not taken in.
        assert!(!Standing::moved_by(&Event::ArchivedChanged));
        assert!(Standing::moved_by(&Event::Read(mark(ME, None, 1, 1))));
    }

    /// A reply in #7's thread `root` (its first message `root_author`'s), saying `body`.
    fn replied(id: i64, author_id: Id, root: i64, root_author: Id, body: &str) -> Event {
        let message = serde_json::from_value(serde_json::json!({
            "id": m(id), "channel_id": c(7), "author_id": author_id, "thread_root": m(root), "body": body,
            "created_at": id, "edited_at": null, "reply_count": 0,
        }))
        .unwrap();
        let root = serde_json::from_value(serde_json::json!({
            "id": m(root), "channel_id": c(7), "author_id": root_author, "thread_root": null, "body": "",
            "created_at": root, "edited_at": null, "reply_count": 1,
        }))
        .unwrap();
        Event::MessagePosted { message, root: Some(root) }
    }

    #[test]
    fn a_conversation_looked_at_rings_no_more_for_its_threads() {
        let mut standing = Standing::default();
        standing.take(&state(Some(5), None));
        // A reply in a thread of a direct conversation, newer than all else there: the conversation is unread.
        standing.hear(ME, "me", true, &replied(20, CLAUDE, 3, CLAUDE, "Session closed."));
        assert!(standing.is_unread(c(7)) && standing.is_place_unread((c(7), Some(m(3)))));
        assert_eq!(standing.glanced(c(7)), Some(at_msg(20)));
        // Shown, it is looked at up to that reply: the thread keeps its dot, the conversation rings no more.
        standing.read_to((c(7), None), at_msg(20));
        assert_eq!(standing.glanced(c(7)), None);
        assert!(!standing.is_unread(c(7)) && standing.is_place_unread((c(7), Some(m(3)))));
        // A newer reply rings it again; the thread read, nothing is new.
        standing.hear(ME, "me", true, &replied(21, CLAUDE, 3, CLAUDE, "Back."));
        assert!(standing.is_unread(c(7)));
        standing.read_to((c(7), Some(m(3))), at_msg(21));
        assert!(standing.unread().is_empty() && standing.glanced(c(7)).is_none());
        // As the server says it too.
        let thread = at(c(7), Some(3), None, Some(21));
        assert!(said(&[at(c(7), None, Some(20), None), thread], None).is_unread(c(7)));
        assert!(!said(&[at(c(7), None, Some(21), None), thread], None).is_unread(c(7)));
        assert!(said(&[at(c(7), None, None, None), thread], None).is_unread(c(7)));
    }

    #[test]
    fn a_reply_in_ones_own_thread_is_new() {
        let mut standing = Standing::default();
        standing.take(&state(Some(5), None));
        // Someone else's thread one never read in: not one's own.
        standing.hear(ME, "me", false, &replied(10, BO, 4, BO, "Yes."));
        assert!(standing.unread().is_empty());
        // One's own message answered in its thread: new, there and in the conversation.
        standing.hear(ME, "me", false, &replied(11, BO, 5, ME, "Yes."));
        assert!(standing.is_place_unread((c(7), Some(m(5)))) && standing.is_unread(c(7)));
        assert!(!standing.is_place_unread((c(7), Some(m(4)))));
        // Reading the conversation outside threads leaves it; opening the thread reads it.
        standing.read_to((c(7), None), at_msg(9));
        assert!(standing.is_unread(c(7)));
        standing.read_to((c(7), Some(m(5))), at_msg(11));
        assert!(standing.unread().is_empty());
        // One's own reply is never new; a thread one has read in is one's own from then on.
        standing.hear(ME, "me", false, &replied(12, ME, 4, BO, "Me too."));
        standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(4), 12, 3)));
        assert!(standing.unread().is_empty());
        standing.hear(ME, "me", false, &replied(13, CLAUDE, 4, BO, "Noon."));
        assert!(standing.is_place_unread((c(7), Some(m(4)))));
        // Read on another device: their mark comes here too.
        standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(4), 13, 4)));
        assert!(standing.unread().is_empty());
        // Mentioned, in any thread; and any thread of a direct conversation.
        standing.hear(ME, "me", false, &replied(14, CLAUDE, 6, BO, "Ask @Me."));
        assert!(standing.is_place_unread((c(7), Some(m(6)))));
        // (A longer handle is someone else's.)
        standing.hear(ME, "me", false, &replied(16, CLAUDE, 9, BO, "Ask @Meg."));
        assert!(!standing.is_place_unread((c(7), Some(m(9)))));
        standing.hear(ME, "me", true, &replied(15, CLAUDE, 8, BO, "Done."));
        assert!(standing.is_place_unread((c(7), Some(m(8)))));
        // The server's word: what it lists is new; what it knew of and does not list was read elsewhere; what came
        // after it stays.
        standing.hear(ME, "me", true, &replied(30, CLAUDE, 8, BO, "Later."));
        let read_in = [at(c(7), Some(4), Some(13), None), at(c(7), Some(5), Some(11), None)];
        let places = [at(c(7), None, Some(9), None), read_in[0], read_in[1], at(c(7), Some(6), None, Some(14))];
        standing.take(&said(&places, Some(20)));
        assert!(standing.is_place_unread((c(7), Some(m(6)))));
        assert!(standing.is_place_unread((c(7), Some(m(8)))));
        standing.read_to((c(7), Some(m(8))), at_msg(30));
        standing.take(&said(&[at(c(7), None, Some(9), None)], Some(20)));
        assert!(standing.unread().is_empty());
        // A reply deleted, the newest new there: read meanwhile, and the server is asked again.
        standing.hear(ME, "me", false, &replied(31, CLAUDE, 4, BO, "Oops."));
        let root: Message = serde_json::from_value(serde_json::json!({
            "id": m(4), "channel_id": c(7), "author_id": BO, "thread_root": null, "body": "",
            "created_at": 4, "edited_at": null, "reply_count": 1,
        }))
        .unwrap();
        assert!(standing.hear(ME, "me", false, &Event::MessageDeleted { channel_id: c(7), id: m(31), root: Some(root) }));
        assert!(standing.unread().is_empty());
    }

    #[test]
    fn marks_taken_in_only_move_forward() {
        let mut marks = vec![mark(BO, None, 5, 1)];
        take(&mut marks, mark(BO, None, 3, 2));
        assert_eq!(marks, [mark(BO, None, 5, 1)]);
        take(&mut marks, mark(BO, None, 8, 3));
        take(&mut marks, mark(BO, Some(5), 6, 4));
        assert_eq!(marks, [mark(BO, None, 8, 3), mark(BO, Some(5), 6, 4)]);
        assert_eq!(mark_of(&marks, BO, (c(7), Some(m(5)))), Some(at_msg(6)));
        assert_eq!(mark_of(&marks, BO, (c(8), None)), None);
    }
}
