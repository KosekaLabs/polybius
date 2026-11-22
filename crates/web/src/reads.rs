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

use polybius_protocol::{Event, Id, MarkRead, Message, ReadMark, ReadState, Timestamp};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    i18n::{tr, trf},
    store::{Pane, Phase, Screen, Store},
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

/// Where the person stands in each of their conversations. Outside threads: the newest message they read there, and
/// the newest there that is not their own doing (`Message::is_own`: someone else's, a change someone else made even in
/// their name, a notice of Polybius's). In each of their threads (`theirs`): the same, by the thread's first message.
/// A conversation is unread while, outside threads or in one of their threads, the second is past the first. Both only
/// move forward, whatever brings them (the server's word, a live event, the page itself as the person reads), so what
/// arrives late never undoes what came before it; only a message deleted takes one back, and the server is asked again
/// then.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    read: HashMap<Id, Id>,
    newest: HashMap<Id, Id>,
    /// By conversation and thread (its first message): a thread the person has read in is one of theirs.
    thread_read: HashMap<(Id, Id), Id>,
    thread_newest: HashMap<(Id, Id), Id>,
}

/// Whether a reply is in one of the person's threads, so that it may be new to them: any thread of a direct
/// conversation; elsewhere, one whose first message they wrote, one they have read in (opened, or replied), or a reply
/// that mentions them by their handle (as the server counts it, `reads::states`).
pub fn theirs(me: Id, handle: &str, direct: bool, reply: &Message, root: Option<&Message>, read_in: bool) -> bool {
    direct
        || read_in
        || root.is_some_and(|root| root.author_id == me)
        || (!handle.is_empty() && reply.body.to_lowercase().contains(&format!("@{}", handle.to_lowercase())))
}

impl Standing {
    /// Takes in what the server says of some conversations.
    pub fn take(&mut self, states: &[ReadState]) {
        for state in states {
            let channel = state.channel_id;
            if let Some(read) = state.read {
                self.read_to(channel, read);
            }
            if let Some(newest) = state.newest {
                self.wrote(channel, newest);
            }
            // (A thread's first message comes before its replies: read up to it, none of them is.)
            for root in &state.read_threads {
                self.read_thread_to(channel, *root, *root);
            }
            for thread in &state.threads {
                if let Some(read) = thread.read {
                    self.read_thread_to(channel, thread.root, read);
                }
                self.wrote_in_thread(channel, thread.root, thread.newest);
            }
            // A thread it does not list has nothing new, as far as the server knew: what the page heard past that
            // stays.
            if let Some(upto) = state.upto {
                let done: Vec<((Id, Id), Id)> = self
                    .thread_newest
                    .iter()
                    .filter(|((c, root), newest)| {
                        *c == channel && **newest <= upto && !state.threads.iter().any(|t| t.root == *root)
                    })
                    .map(|(key, newest)| (*key, *newest))
                    .collect();
                for ((channel, root), newest) in done {
                    self.read_thread_to(channel, root, newest);
                }
            }
        }
    }

    /// Keeps only the conversations the person is in.
    pub fn keep_only(&mut self, channels: &HashSet<Id>) {
        self.read.retain(|id, _| channels.contains(id));
        self.newest.retain(|id, _| channels.contains(id));
        self.thread_read.retain(|(id, _), _| channels.contains(id));
        self.thread_newest.retain(|(id, _), _| channels.contains(id));
    }

    /// The person has read `channel` up to `message`.
    pub fn read_to(&mut self, channel: Id, message: Id) {
        let read = self.read.entry(channel).or_insert(message);
        *read = (*read).max(message);
    }

    /// Whether the person has read `channel` up to `message` already.
    pub fn has_read(&self, channel: Id, message: Id) -> bool {
        self.read.get(&channel).is_some_and(|read| *read >= message)
    }

    /// The person has read the thread `root` in `channel` up to `message`: it is one of theirs from then on.
    pub fn read_thread_to(&mut self, channel: Id, root: Id, message: Id) {
        let read = self.thread_read.entry((channel, root)).or_insert(message);
        *read = (*read).max(message);
    }

    /// Whether the person has read the thread `root` in `channel` up to `message` already.
    pub fn has_read_thread(&self, channel: Id, root: Id, message: Id) -> bool {
        self.thread_read.get(&(channel, root)).is_some_and(|read| *read >= message)
    }

    /// Whether the person has read in the thread `root` in `channel` (it is one of theirs).
    pub fn read_in(&self, channel: Id, root: Id) -> bool {
        self.thread_read.contains_key(&(channel, root))
    }

    /// Something not the person's own doing came to `channel` outside threads: `message`.
    fn wrote(&mut self, channel: Id, message: Id) {
        let newest = self.newest.entry(channel).or_insert(message);
        *newest = (*newest).max(message);
    }

    /// A reply not the person's own doing came to their thread `root` in `channel`: `message`.
    fn wrote_in_thread(&mut self, channel: Id, root: Id, message: Id) {
        let newest = self.thread_newest.entry((channel, root)).or_insert(message);
        *newest = (*newest).max(message);
    }

    /// Whether a reply not the person's own doing came to their thread `root` in `channel` past what they read there.
    pub fn is_thread_unread(&self, channel: Id, root: Id) -> bool {
        self.thread_newest.get(&(channel, root)).is_some_and(|newest| !self.has_read_thread(channel, root, *newest))
    }

    /// Whether something not the person's own doing came to `channel` past what they read there, outside threads or
    /// in one of their threads: a reply newer than the conversation as they last looked at it (`glanced`).
    pub fn is_unread(&self, channel: Id) -> bool {
        self.newest.get(&channel).is_some_and(|newest| !self.has_read(channel, *newest)) || self.glanced(channel).is_some()
    }

    /// The newest reply new to the person in one of their threads in `channel` that is newer than the conversation as
    /// they last looked at it (its mark outside threads), if one is: shown, the conversation is looked at up to it
    /// (`follow`), and the thread's new replies show as its dot, no longer as the conversation unread.
    pub fn glanced(&self, channel: Id) -> Option<Id> {
        self.thread_newest
            .iter()
            .filter(|((c, root), newest)| {
                *c == channel && self.is_thread_unread(channel, *root) && !self.has_read(channel, **newest)
            })
            .map(|(_, newest)| *newest)
            .max()
    }

    /// The conversations unread.
    pub fn unread(&self) -> HashSet<Id> {
        self.newest.keys().chain(self.thread_newest.keys().map(|(c, _)| c)).copied().filter(|id| self.is_unread(*id)).collect()
    }

    /// Whether an event may move where the person stands.
    pub fn moved_by(event: &Event) -> bool {
        matches!(event, Event::MessagePosted { .. } | Event::MessageDeleted { .. } | Event::Read(_) | Event::ChannelLeft { .. })
    }

    /// Takes in a live event, for the person `me` (whose handle is `handle`; `direct`: whether the event's
    /// conversation is a direct one): a message that is not their own doing (the agent's commits landed in their name
    /// are not), outside threads or a reply in one of their threads (`theirs`); the person's own read mark (read on
    /// this device or another); a message deleted; a conversation left. Says whether the server must be asked again:
    /// the newest message new to them was deleted, and what came before it may still be new.
    pub fn hear(&mut self, me: Id, handle: &str, direct: bool, event: &Event) -> bool {
        match event {
            Event::MessagePosted { message, root } if !message.is_own(me) => match message.thread_root {
                None => self.wrote(message.channel_id, message.id),
                Some(thread) => {
                    let read_in = self.read_in(message.channel_id, thread);
                    if theirs(me, handle, direct, message, root.as_ref(), read_in) {
                        self.wrote_in_thread(message.channel_id, thread, message.id);
                    }
                }
            },
            Event::Read(mark) if mark.user_id == me => match mark.thread_root {
                None => self.read_to(mark.channel_id, mark.message_id),
                Some(thread) => self.read_thread_to(mark.channel_id, thread, mark.message_id),
            },
            Event::MessageDeleted { channel_id, id, root: None } => {
                // (A first message deleted takes its thread with it.)
                let thread_unread = self.is_thread_unread(*channel_id, *id);
                self.thread_read.remove(&(*channel_id, *id));
                self.thread_newest.remove(&(*channel_id, *id));
                if self.newest.get(channel_id) == Some(id) {
                    let unread = self.is_unread(*channel_id) || thread_unread;
                    self.newest.remove(channel_id);
                    return unread;
                }
            }
            Event::MessageDeleted { channel_id, id, root: Some(root) } => {
                let key = (*channel_id, root.id);
                if self.thread_newest.get(&key) == Some(id) {
                    let unread = self.is_thread_unread(*channel_id, root.id);
                    self.thread_newest.remove(&key);
                    return unread;
                }
            }
            Event::ChannelLeft { channel_id } => {
                self.read.remove(channel_id);
                self.newest.remove(channel_id);
                self.thread_read.retain(|(c, _), _| c != channel_id);
                self.thread_newest.retain(|(c, _), _| c != channel_id);
            }
            _ => {}
        }
        false
    }
}

/// Asks the server where the person stands in each of their conversations, and takes it in.
pub fn ask_standing(store: Store) {
    spawn_local(async move {
        if let Ok(states) = crate::api::get::<Vec<ReadState>>("/api/reads").await {
            store.standing.update(|s| s.take(&states));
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
/// conversation's messages or a thread while it is in front of them (on a phone, not under the menu, nor while a finger
/// sweeps through the rail), up to the newest message there, whoever's it is. Even when it is the person's own doing
/// (`Message::is_own`): what they typed marks them read up to it as it is posted, but what Polybius posts as theirs (an
/// update's notice, a push from their own git, a merge) does not, and a message of someone else's before it would stay
/// unread for ever, its ring coming back at every reload until someone else wrote. (Told only if the server does not
/// know it already, see `known`.)
pub fn follow(store: Store) {
    listen(store);
    create_effect(move || {
        let shown = store.screen.get() == Screen::Chat
            && store.pane.get() == Pane::Chat
            && !store.sidebar_open.get()
            && !store.sweeping.get();
        if !store.in_front.get() || !shown {
            return;
        }
        let Some(channel) = store.current.get() else { return };
        let newest = store.messages.with(|m| m.last().filter(|m| m.channel_id == channel).map(|m| m.id));
        if let Some(newest) = newest {
            want(store, (channel, None), newest);
        }
        let thread = store.thread.with(|t| {
            t.as_ref().filter(|t| t.root.channel_id == channel).map(|t| (t.root.id, t.replies.last().unwrap_or(&t.root).id))
        });
        if let Some((root, newest)) = thread {
            want(store, (channel, Some(root)), newest);
        }
    });
    // The conversation shown is looked at up to its threads' newest replies too: they stay new in their threads (the
    // dot on their reply count), but no longer make the conversation unread once it is left. (Told after this run:
    // `want` moves the standing this follows.)
    create_effect(move || {
        let shown = store.screen.get() == Screen::Chat
            && store.pane.get() == Pane::Chat
            && !store.sidebar_open.get()
            && !store.sweeping.get();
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
fn known(store: Store, place: Place, message: Id) -> bool {
    let me = store.me_id();
    let said = store.reads.with_untracked(|marks| mark_of(marks, me, place));
    let told = TOLD.with(|t| t.borrow().get(&(me, place)).copied());
    said.max(told).is_some_and(|at| at >= message)
}

/// The person has read `place` up to `message`: it is no longer unread here at once, and the server hears it after the
/// wait, unless it knows already (then tells their other devices).
fn want(store: Store, place: Place, message: Id) {
    match place.1 {
        None if !store.standing.with_untracked(|s| s.has_read(place.0, message)) => {
            store.standing.update(|s| s.read_to(place.0, message));
        }
        Some(root) if !store.standing.with_untracked(|s| s.has_read_thread(place.0, root, message)) => {
            store.standing.update(|s| s.read_thread_to(place.0, root, message));
        }
        _ => {}
    }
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

    fn posted(id: Id, author_id: Id, thread_root: Option<Id>) -> Event {
        let message = serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": 7, "author_id": author_id, "thread_root": thread_root, "body": "",
            "created_at": 0, "edited_at": null, "reply_count": 0,
        }))
        .unwrap();
        // (A reply comes with its root; the root's own fields do not matter here.)
        let root = thread_root.map(|_| {
            serde_json::from_value(serde_json::json!({
                "id": thread_root, "channel_id": 7, "author_id": BO, "thread_root": null, "body": "",
                "created_at": 0, "edited_at": null, "reply_count": 1,
            }))
            .unwrap()
        });
        Event::MessagePosted { message, root }
    }

    /// A message outside threads posted in #7 as from `author_id`, with these fields besides (a push's record, a notice
    /// of Polybius's).
    fn posted_with(id: Id, author_id: Id, fields: serde_json::Value) -> Event {
        let mut message = serde_json::json!({
            "id": id, "channel_id": 7, "author_id": author_id, "thread_root": null, "body": "",
            "created_at": 0, "edited_at": null, "reply_count": 0,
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
        standing.take(&[state(Some(5), None)]);
        // One's own push, from one's own git, told as from oneself: not new. Nor a record from before.
        standing.hear(ME, "me", false, &posted_with(6, ME, record(Some(ME))));
        standing.hear(ME, "me", false, &posted_with(7, ME, record(None)));
        assert!(!standing.is_unread(7));
        // The agent's commits in one's name, landed by Polybius: told as from oneself, still new.
        standing.hear(ME, "me", false, &posted_with(8, ME, record(Some(CLAUDE))));
        assert!(standing.is_unread(7));
        // Read here: the page reads it (`follow`), and it is read.
        standing.read_to(7, 8);
        assert!(!standing.is_unread(7));
        // Someone else's commits merged by oneself: one's own doing.
        standing.hear(ME, "me", false, &posted_with(9, BO, record(Some(ME))));
        assert!(!standing.is_unread(7));
        // A notice of Polybius's: new to every person there, even told as from them.
        standing.hear(ME, "me", false, &posted_with(10, CLAUDE, serde_json::json!({ "by_polybius": true })));
        assert!(standing.is_unread(7));
        standing.read_to(7, 10);
        standing.hear(ME, "me", false, &posted_with(11, ME, serde_json::json!({ "by_polybius": true })));
        assert!(standing.is_unread(7));
    }

    #[test]
    fn what_came_before_ones_own_notice_is_read_once_read_up_to_it() {
        // Someone's message, then an update's notice in one's name (one's own doing, never new itself).
        let mut standing = Standing::default();
        standing.take(&[state(Some(5), None)]);
        standing.hear(ME, "me", false, &posted(6, BO, None));
        standing.hear(ME, "me", false, &posted_with(7, ME, serde_json::json!({ "notice": { "paragraphs": [] } })));
        assert!(standing.is_unread(7));
        // The page reads up to the newest message shown, whoever's (`follow`): both are read.
        standing.read_to(7, 7);
        assert!(!standing.is_unread(7));
    }

    fn state(read: Option<Id>, newest: Option<Id>) -> ReadState {
        ReadState { channel_id: 7, read, newest, ..ReadState::default() }
    }

    #[test]
    fn reading_on_another_device_clears_what_is_unread_here() {
        // The phone's page: #7 is unread (Bo wrote 8 past the person's mark at 5).
        let mut standing = Standing::default();
        standing.take(&[state(Some(5), Some(8)), ReadState { channel_id: 9, read: Some(3), ..ReadState::default() }]);
        assert_eq!(standing.unread(), HashSet::from([7]));
        // Someone else reading it, or the person reading a thread there, changes nothing for them.
        assert!(!standing.hear(ME, "me", false, &Event::Read(mark(BO, None, 8, 1))));
        assert!(!standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(2), 8, 1))));
        assert!(standing.is_unread(7));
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
        assert_eq!(standing.unread(), HashSet::from([7]));
        // A mark from before that message (read elsewhere while it was on its way) leaves it unread.
        standing.hear(ME, "me", false, &Event::Read(mark(ME, None, 10, 1)));
        assert!(standing.is_unread(7));
        // So does the server's word if it left before the message did; a mark past it reads it.
        standing.take(&[state(Some(9), None)]);
        assert!(standing.is_unread(7));
        standing.take(&[state(Some(12), None)]);
        assert!(!standing.is_unread(7));
        // The page reading it itself (`want`) does as well, and a mark from before comes too late to undo it.
        standing.hear(ME, "me", false, &posted(13, CLAUDE, None));
        standing.read_to(7, 13);
        standing.hear(ME, "me", false, &Event::Read(mark(ME, None, 12, 2)));
        assert!(!standing.is_unread(7));
    }

    #[test]
    fn a_deleted_message_is_new_no_more_and_left_conversations_are_forgotten() {
        let mut standing = Standing::default();
        standing.take(&[state(Some(5), Some(8))]);
        let deleted = |id| Event::MessageDeleted { channel_id: 7, id, root: None };
        // An older one: nothing changes.
        assert!(!standing.hear(ME, "me", false, &deleted(6)));
        assert!(standing.is_unread(7));
        // The newest someone else wrote: read meanwhile, and the server is asked what is still new there.
        assert!(standing.hear(ME, "me", false, &deleted(8)));
        assert!(!standing.is_unread(7));
        standing.take(&[state(Some(5), Some(6))]);
        assert!(standing.is_unread(7));
        // A conversation left, or no longer listed, is never unread.
        standing.hear(ME, "me", false, &Event::ChannelLeft { channel_id: 7 });
        assert!(standing.unread().is_empty());
        standing.take(&[state(Some(5), Some(6)), ReadState { channel_id: 9, newest: Some(2), ..ReadState::default() }]);
        standing.keep_only(&HashSet::from([9]));
        assert_eq!(standing.unread(), HashSet::from([9]));
        // Events that do not concern it are not taken in.
        assert!(!Standing::moved_by(&Event::ArchivedChanged));
        assert!(Standing::moved_by(&Event::Read(mark(ME, None, 1, 1))));
    }

    /// A reply in #7's thread `root` (its first message `root_author`'s), saying `body`.
    fn replied(id: Id, author_id: Id, root: Id, root_author: Id, body: &str) -> Event {
        let message = serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": 7, "author_id": author_id, "thread_root": root, "body": body,
            "created_at": 0, "edited_at": null, "reply_count": 0,
        }))
        .unwrap();
        let root = serde_json::from_value(serde_json::json!({
            "id": root, "channel_id": 7, "author_id": root_author, "thread_root": null, "body": "",
            "created_at": 0, "edited_at": null, "reply_count": 1,
        }))
        .unwrap();
        Event::MessagePosted { message, root: Some(root) }
    }

    #[test]
    fn a_conversation_looked_at_rings_no_more_for_its_threads() {
        let mut standing = Standing::default();
        standing.take(&[state(Some(5), None)]);
        // A reply in a thread of a direct conversation, newer than all else there: the conversation is unread.
        standing.hear(ME, "me", true, &replied(20, CLAUDE, 3, CLAUDE, "Session closed."));
        assert!(standing.is_unread(7) && standing.is_thread_unread(7, 3));
        assert_eq!(standing.glanced(7), Some(20));
        // Shown, it is looked at up to that reply: the thread keeps its dot, the conversation rings no more.
        standing.read_to(7, 20);
        assert_eq!(standing.glanced(7), None);
        assert!(!standing.is_unread(7) && standing.is_thread_unread(7, 3));
        // A newer reply rings it again; the thread read, nothing is new.
        standing.hear(ME, "me", true, &replied(21, CLAUDE, 3, CLAUDE, "Back."));
        assert!(standing.is_unread(7));
        standing.read_thread_to(7, 3, 21);
        assert!(standing.unread().is_empty() && standing.glanced(7).is_none());
        // As the server says it too.
        let threads = vec![polybius_protocol::ThreadReadState { root: 3, read: None, newest: 21 }];
        assert!(ReadState { channel_id: 7, read: Some(20), threads: threads.clone(), ..ReadState::default() }.is_unread());
        assert!(!ReadState { channel_id: 7, read: Some(21), threads: threads.clone(), ..ReadState::default() }.is_unread());
        assert!(ReadState { channel_id: 7, read: None, threads, ..ReadState::default() }.is_unread());
    }

    #[test]
    fn a_reply_in_ones_own_thread_is_new() {
        let mut standing = Standing::default();
        standing.take(&[state(Some(5), None)]);
        // Someone else's thread one never read in: not one's own.
        standing.hear(ME, "me", false, &replied(10, BO, 4, BO, "Yes."));
        assert!(standing.unread().is_empty());
        // One's own message answered in its thread: new, there and in the conversation.
        standing.hear(ME, "me", false, &replied(11, BO, 5, ME, "Yes."));
        assert!(standing.is_thread_unread(7, 5) && standing.is_unread(7));
        assert!(!standing.is_thread_unread(7, 4));
        // Reading the conversation outside threads leaves it; opening the thread reads it.
        standing.read_to(7, 9);
        assert!(standing.is_unread(7));
        standing.read_thread_to(7, 5, 11);
        assert!(standing.unread().is_empty());
        // One's own reply is never new; a thread one has read in is one's own from then on.
        standing.hear(ME, "me", false, &replied(12, ME, 4, BO, "Me too."));
        standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(4), 12, 3)));
        assert!(standing.unread().is_empty());
        standing.hear(ME, "me", false, &replied(13, CLAUDE, 4, BO, "Noon."));
        assert!(standing.is_thread_unread(7, 4));
        // Read on another device: their mark comes here too.
        standing.hear(ME, "me", false, &Event::Read(mark(ME, Some(4), 13, 4)));
        assert!(standing.unread().is_empty());
        // Mentioned, in any thread; and any thread of a direct conversation.
        standing.hear(ME, "me", false, &replied(14, CLAUDE, 6, BO, "Ask @Me."));
        assert!(standing.is_thread_unread(7, 6));
        standing.hear(ME, "me", true, &replied(15, CLAUDE, 8, BO, "Done."));
        assert!(standing.is_thread_unread(7, 8));
        // The server's word: what it lists is new; what it knew of and does not list was read elsewhere; what came
        // after it stays.
        standing.hear(ME, "me", true, &replied(30, CLAUDE, 8, BO, "Later."));
        let threads = vec![polybius_protocol::ThreadReadState { root: 6, read: None, newest: 14 }];
        let (read, read_threads, upto) = (Some(9), vec![4, 5], Some(20));
        standing.take(&[ReadState { channel_id: 7, read, threads, read_threads, upto, ..ReadState::default() }]);
        assert!(standing.is_thread_unread(7, 6));
        assert!(standing.is_thread_unread(7, 8));
        standing.read_thread_to(7, 8, 30);
        standing.take(&[ReadState { channel_id: 7, read: Some(9), upto: Some(20), ..ReadState::default() }]);
        assert!(standing.unread().is_empty());
        // A reply deleted, the newest new there: read meanwhile, and the server is asked again.
        standing.hear(ME, "me", false, &replied(31, CLAUDE, 4, BO, "Oops."));
        let root: Message = serde_json::from_value(serde_json::json!({
            "id": 4, "channel_id": 7, "author_id": BO, "thread_root": null, "body": "",
            "created_at": 0, "edited_at": null, "reply_count": 1,
        }))
        .unwrap();
        assert!(standing.hear(ME, "me", false, &Event::MessageDeleted { channel_id: 7, id: 31, root: Some(root) }));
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
        assert_eq!(mark_of(&marks, BO, (7, Some(5))), Some(6));
        assert_eq!(mark_of(&marks, BO, (8, None)), None);
    }
}
