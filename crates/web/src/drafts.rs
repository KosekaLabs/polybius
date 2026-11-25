//! Live drafts. What the person writes in a place streams to the server as it changes (its text, the files already
//! uploaded for it, and whether a voice message is being recorded), about four times a second at most and the last
//! change always. The server keeps it, so it comes back after a reload, and lets the agents in the place read it while
//! the person lets them (Settings → Profile); other people never see it, only that the person is writing. What is
//! written while the connection is down goes once it is back, and the server's copy, read again then, never replaces
//! it. A change still waiting its turn goes at once when the page is hidden or about to go, and this device keeps a
//! copy of each draft too (`keep.rs`), in case the server never got the last of it.
//!
//! The agents' drafts show at the bottom of the conversation or thread, as faded bubbles in the order they began, each
//! with its writer's picture and name, "Writing…", its text as it will read once sent and its files: that is how people
//! watch an answer being written. Whoever writes there whose draft does not show (a person, or an agent still working
//! before its first word) shows there too, as a small bubble of three blinking dots beside their picture.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use polybius_protocol::{AgentJob, Attachment, Draft as SharedDraft, DraftSignal, DraftUpdate, Id, PlaceActivity};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};

use crate::{
    i18n::tr,
    keep::{self, Winner},
    parties::role_tag_in,
    store::{Draft, DraftFile, DraftKey, Store},
    ui::{avatar, icon},
};

/// The shortest time between two updates of one draft.
const PACE_MS: f64 = 250.0;

/// What is told of a place's draft, and when.
#[derive(Default)]
struct Place {
    /// The draft as the person has it now.
    current: DraftUpdate,
    /// What the server was last told.
    sent: Option<DraftUpdate>,
    sent_at: f64,
    /// Whether a later update waits for its turn.
    waiting: bool,
}

/// What to do after a change: send an update now, or wait this long and send what the draft is then.
#[derive(Debug, PartialEq)]
enum Next {
    Send(DraftUpdate),
    Wait(f64),
    Nothing,
}

/// Every place's draft as told to the server.
#[derive(Default)]
struct Outbox(HashMap<DraftKey, Place>);

fn empty_update(key: DraftKey) -> DraftUpdate {
    DraftUpdate { channel_id: key.0, thread_root: key.1, ..DraftUpdate::default() }
}

impl Outbox {
    /// Changes a place's draft: it goes now if the last update went long enough ago, else when its turn comes.
    fn change(&mut self, key: DraftKey, change: impl FnOnce(&mut DraftUpdate), now: f64) -> Next {
        let place = self.0.entry(key).or_insert_with(|| Place { current: empty_update(key), ..Place::default() });
        change(&mut place.current);
        let told = place.sent.as_ref().map_or_else(|| place.current == empty_update(key), |sent| *sent == place.current);
        if told || place.waiting {
            return Next::Nothing;
        }
        let since = now - place.sent_at;
        if place.sent.is_none() || since >= PACE_MS {
            place.sent = Some(place.current.clone());
            place.sent_at = now;
            return Next::Send(place.current.clone());
        }
        place.waiting = true;
        Next::Wait(PACE_MS - since)
    }

    /// A place's turn came: what its draft is now, if the server has not been told.
    fn due(&mut self, key: DraftKey, now: f64) -> Option<DraftUpdate> {
        let place = self.0.get_mut(&key)?;
        place.waiting = false;
        if place.sent.as_ref() == Some(&place.current) {
            return None;
        }
        place.sent = Some(place.current.clone());
        place.sent_at = now;
        Some(place.current.clone())
    }

    /// Sends a place's draft at once, if the server has not been told (it was sent: its emptying goes before it).
    fn flush(&mut self, key: DraftKey, now: f64) -> Option<DraftUpdate> {
        let place = self.0.get_mut(&key)?;
        if place.sent.as_ref() == Some(&place.current) {
            return None;
        }
        place.sent = Some(place.current.clone());
        place.sent_at = now;
        Some(place.current.clone())
    }

    /// Everything to tell a server the connection to which just opened again: every draft as it is now (it may have
    /// missed some, or restarted). Those left empty are forgotten once told.
    fn all(&mut self, now: f64) -> Vec<DraftUpdate> {
        let mut list: Vec<DraftUpdate> = self
            .0
            .values_mut()
            .map(|place| {
                place.sent = Some(place.current.clone());
                place.sent_at = now;
                place.current.clone()
            })
            .collect();
        self.0.retain(|key, place| place.waiting || place.current != empty_update(*key));
        list.sort_by_key(|u| (u.channel_id, u.thread_root));
        list
    }

    /// Every draft the server has not been told as it is now, to tell at once (the page is hidden, or going).
    fn waiting(&mut self, now: f64) -> Vec<DraftUpdate> {
        let mut list: Vec<DraftUpdate> = self
            .0
            .values_mut()
            .filter(|place| place.sent.as_ref() != Some(&place.current))
            .map(|place| {
                place.waiting = false;
                place.sent = Some(place.current.clone());
                place.sent_at = now;
                place.current.clone()
            })
            .collect();
        list.sort_by_key(|u| (u.channel_id, u.thread_root));
        list
    }

    /// Whether this page holds a place's draft (what it holds stays: the server hears it when it connects).
    fn holds(&self, key: DraftKey) -> bool {
        self.0.contains_key(&key)
    }

    /// Takes in a draft the server kept that this page does not know (written before a reload, or on another device):
    /// the server knows it already.
    fn known(&mut self, key: DraftKey, update: DraftUpdate) -> bool {
        if self.holds(key) {
            return false;
        }
        self.0.insert(key, Place { current: update.clone(), sent: Some(update), ..Place::default() });
        true
    }

    /// Takes in a draft this device kept that the server may not have (`server`: what it has), for the server to hear
    /// when the connection opens.
    fn restored(&mut self, key: DraftKey, update: DraftUpdate, server: Option<DraftUpdate>) {
        self.0.insert(key, Place { current: update, sent: server, ..Place::default() });
    }
}

thread_local! {
    static OUTBOX: RefCell<Outbox> = RefCell::new(Outbox::default());
}

/// Sends a draft over the connection open now, if one is; this device's copy is then told it (unless `told` is false:
/// the page is going, and may be gone before it leaves).
fn send(update: DraftUpdate, told: bool) {
    let Ok(text) = serde_json::to_string(&DraftSignal { draft: update.clone() }) else { return };
    if crate::live::say(text) && told {
        keep::told((update.channel_id, update.thread_root), &update.body, &update.attachments);
    }
}

fn act(key: DraftKey, next: Next) {
    match next {
        Next::Send(update) => send(update, true),
        Next::Wait(ms) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = ms.ceil().max(0.0) as u32;
            gloo_timers::callback::Timeout::new(ms, move || {
                let now = js_sys::Date::now();
                if let Some(update) = OUTBOX.with(|o| o.borrow_mut().due(key, now)) {
                    send(update, true);
                }
            })
            .forget();
        }
        Next::Nothing => {}
    }
}

/// The draft of a place changed: its text (with a U+FFFC where each file sits) and its uploaded files.
pub fn changed(key: DraftKey, text: &str, files: &[Attachment]) {
    let now = js_sys::Date::now();
    let ids: Vec<Id> = files.iter().map(|a| a.id).collect();
    let next = OUTBOX.with(|o| {
        o.borrow_mut().change(
            key,
            |u| {
                text.clone_into(&mut u.body);
                u.attachments = ids;
            },
            now,
        )
    });
    act(key, next);
}

/// Whether a voice message is being recorded in a place.
pub fn recording(key: DraftKey, on: bool) {
    let now = js_sys::Date::now();
    let next = OUTBOX.with(|o| o.borrow_mut().change(key, |u| u.recording = on, now));
    act(key, next);
}

/// Tells the server a place's draft at once (it was just sent, and its emptying goes before the message).
pub fn flush(key: DraftKey) {
    let now = js_sys::Date::now();
    if let Some(update) = OUTBOX.with(|o| o.borrow_mut().flush(key, now)) {
        send(update, true);
    }
}

/// Tells the server at once every change still waiting its turn: the page is hidden, or about to go (`going`: a reload,
/// after which this device's copy still counts, since the page may be gone before the change leaves).
pub fn flush_all(going: bool) {
    let now = js_sys::Date::now();
    for update in OUTBOX.with(|o| o.borrow_mut().waiting(now)) {
        send(update, !going);
    }
}

/// When the page is hidden or goes, the changes waiting their turn go at once; when it goes, its recordings under way
/// are left for the next start (listening once for the page's life).
pub fn watch_leaving() {
    thread_local!(static LISTENING: Cell<bool> = const { Cell::new(false) });
    if LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let on_hide = Closure::<dyn FnMut()>::new(|| {
        if web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.hidden()) {
            flush_all(false);
        }
    });
    let on_leave = Closure::<dyn FnMut()>::new(|| {
        flush_all(true);
        keep::leaving();
    });
    if let Some(document) = window.document() {
        let _ = document.add_event_listener_with_callback("visibilitychange", on_hide.as_ref().unchecked_ref());
    }
    let _ = window.add_event_listener_with_callback("pagehide", on_leave.as_ref().unchecked_ref());
    // (They live as long as the page.)
    on_hide.forget();
    on_leave.forget();
}

/// The live connection opened (again): every draft goes as it is now.
pub fn resend() {
    let now = js_sys::Date::now();
    for update in OUTBOX.with(|o| o.borrow_mut().all(now)) {
        send(update, true);
    }
}

fn update_of(key: DraftKey, body: String, attachments: &[Attachment]) -> DraftUpdate {
    DraftUpdate {
        channel_id: key.0,
        thread_root: key.1,
        body,
        attachments: attachments.iter().map(|a| a.id).collect(),
        recording: false,
    }
}

/// Takes in the person's drafts the server kept: each place this page knows nothing of gets its draft back (after a
/// reload, or written on another device); what this page holds stays, and goes to the server when it connects. At the
/// start, this device's copies count too: one the server has the same of, or never got, comes back instead (with its
/// files still uploading, which start again, and the recordings left behind, which become voice messages).
pub fn adopt(store: Store, mine: Vec<SharedDraft>) {
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    let start = !STARTED.with(|s| s.replace(true));
    let mut kept: HashMap<DraftKey, keep::Backup> = if start { keep::backups().into_iter().collect() } else { HashMap::new() };
    let mut uploads = Vec::new();
    for draft in mine {
        let key = (draft.channel_id, draft.thread_root);
        let local = kept.remove(&key);
        if OUTBOX.with(|o| o.borrow().holds(key)) {
            continue;
        }
        let update = update_of(key, draft.body.clone(), &draft.attachments);
        let ids = update.attachments.clone();
        match local.filter(|l| keep::winner(l, Some((&draft.body, &ids, draft.updated_at))) == Winner::Local) {
            Some(local) => restore(store, key, local.draft, Some(update), &mut uploads),
            None => {
                OUTBOX.with(|o| o.borrow_mut().known(key, update));
                let taken = Draft { text: draft.body, files: draft.attachments.into_iter().map(DraftFile::Uploaded).collect() };
                keep::save_told(key, &taken);
                // (Straight into the drafts, not through `update_draft`: the server knows it already.)
                store.drafts.update(|all| {
                    all.insert(key, taken);
                });
            }
        }
    }
    // What this device kept where the server has nothing (written while it could not be reached, or sent elsewhere).
    for (key, local) in kept {
        if OUTBOX.with(|o| o.borrow().holds(key)) {
            continue;
        }
        // (A conversation the person left takes its drafts with it.)
        if store.channel(key.0).is_none() || keep::winner(&local, None) == Winner::Server {
            keep::forget(key);
            continue;
        }
        restore(store, key, local.draft, None, &mut uploads);
    }
    if start {
        crate::composer::resume(store, uploads);
    }
}

/// Puts back a draft this device kept, for the server to hear when the connection opens.
fn restore(
    store: Store,
    key: DraftKey,
    draft: Draft,
    server: Option<DraftUpdate>,
    uploads: &mut Vec<(DraftKey, crate::store::Upload)>,
) {
    let (body, files) = draft.uploaded();
    OUTBOX.with(|o| o.borrow_mut().restored(key, update_of(key, body, &files), server));
    uploads.extend(draft.uploads().cloned().map(|u| (key, u)));
    store.drafts.update(|all| {
        all.insert(key, draft);
    });
}

/// A draft's text as it will read once sent: each file it holds (`files`, in the order of their places) marked where it
/// sits (`marks`), a voice message too (as its pill, where it was recorded).
pub fn readable(body: &str, files: &[Attachment]) -> String {
    let ids: Vec<Option<Id>> = files.iter().map(|a| Some(a.id)).collect();
    polybius_protocol::marks::marks_from_places(body, &ids).trim().to_owned()
}

/// The others' drafts in a place, by when they began (their writers, in that order).
pub fn writers_in(drafts: &[SharedDraft], channel_id: Id, thread_root: Option<Id>, me: Id) -> Vec<Id> {
    let mut here: Vec<&SharedDraft> =
        drafts.iter().filter(|d| d.channel_id == channel_id && d.thread_root == thread_root && d.user_id != me).collect();
    here.sort_by_key(|d| (d.started_at, d.user_id));
    here.into_iter().map(|d| d.user_id).collect()
}

/// Those who write in a place (a conversation, or a thread in it) whose draft does not show there, in order: the others
/// doing something there (writing, attaching a file, recording), then the agents working there (not waiting their turn),
/// each once, but for one's own and those whose drafts show (`writers_in`).
pub fn answering(
    drafts: &[SharedDraft],
    activities: &[PlaceActivity],
    jobs: &[AgentJob],
    channel_id: Id,
    thread_root: Option<Id>,
    me: Id,
) -> Vec<Id> {
    let drafting = writers_in(drafts, channel_id, thread_root, me);
    let doing = activities.iter().filter(|a| a.channel_id == channel_id && a.thread_root == thread_root).map(|a| a.user_id);
    let working =
        jobs.iter().filter(|j| j.channel_id == channel_id && j.thread_root == thread_root && !j.waiting).map(|j| j.user_id);
    let mut all: Vec<Id> = Vec::new();
    for user in doing.chain(working) {
        if user != me && !drafting.contains(&user) && !all.contains(&user) {
            all.push(user);
        }
    }
    all
}

/// Someone writing in a place whose draft does not show: their picture, and beside it a small bubble of three blinking
/// dots (what they do, in words, for a screen reader).
fn dots_bubble(store: Store, channel_id: Id, thread_root: Option<Id>, user_id: Id) -> View {
    let words = create_selector(move || {
        let name = store.user(user_id).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name);
        let activity = store.activities.with(|all| {
            all.iter()
                .find(|a| a.user_id == user_id && a.channel_id == channel_id && a.thread_root == thread_root)
                .map(|a| a.activity)
        });
        crate::parties::describe(&[(name, activity.unwrap_or(polybius_protocol::Activity::Typing))]).unwrap_or_default()
    });
    let picture = avatar(store, user_id, "h-9 w-9 text-xs");
    view! {
        div(class="typing-live spawn", role="status", aria-label=move || words.get_clone()) {
            div(class="flex-none") { (picture) }
            span(class="typing-bubble", aria-hidden="true") {
                span(class="thinking-dots") { i() i() i() }
            }
        }
    }
}

/// One of the others' drafts, live: faded, with its writer's picture, name and role, "Writing…" (or "Recording…"), its
/// text as it will read once sent, and its files.
fn bubble(store: Store, channel_id: Id, thread_root: Option<Id>, user_id: Id) -> View {
    let current = create_selector(move || {
        store.shared_drafts.with(|all| {
            all.iter().find(|d| d.user_id == user_id && d.channel_id == channel_id && d.thread_root == thread_root).cloned()
        })
    });
    // Its text, each file in it as a chip where it sits, and the files it does not show there (a voice message kept in
    // it) after it.
    let shown = create_selector(move || {
        current.with(|d| {
            let Some(d) = d.as_ref() else { return (String::new(), Vec::new()) };
            let body = readable(&d.body, &d.attachments);
            let (html, placed) = if body.is_empty() {
                (String::new(), Vec::new())
            } else {
                let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
                crate::markdown::render_message(&body, &usernames, &d.attachments, None)
            };
            let left: Vec<Attachment> = d.attachments.iter().filter(|a| !placed.contains(&a.id)).cloned().collect();
            (html, left)
        })
    });
    let recording = create_selector(move || current.with(|d| d.as_ref().is_some_and(|d| d.recording)));
    let name = create_selector(move || store.user(user_id).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name));
    let picture = avatar(store, user_id, "h-9 w-9 text-xs");
    let tag = role_tag_in(store, user_id, store.current.get_untracked());
    view! {
        div(class="draft-live spawn mt-1", aria-live="off") {
            div(class="flex-none") { (picture) }
            div(class="msg-main") {
                p(class="flex items-baseline gap-1") {
                    span(class="inline-flex min-w-0 items-center gap-1/2") {
                        span(class="text-sm font-semibold text-text") { (name.get_clone()) }
                        (tag)
                    }
                    (if recording.get() {
                        view! { span(class="flex items-center gap-1/2 text-xs text-faint") { span(class="dot recording") (tr("Recording…")) } }
                    } else {
                        view! { span(class="text-xs text-faint") { (tr("Writing…")) } }
                    })
                }
                div(class="msg-blocks") {
                    (match shown.with(|(html, _)| html.clone()) {
                        text if text.is_empty() => view! {},
                        text => view! {
                            div(class="message-body break-words text-[15px] leading-relaxed text-text", dangerously_set_inner_html=text)
                        },
                    })
                    (crate::attachments::chips_view(&shown.with(|(_, left)| left.clone())))
                }
            }
        }
    }
}

/// Someone's draft in the thread of the message `root`, under that message in the conversation: their picture and
/// name, "Writing…" (or "Recording…"), the start of what they write, faded; pressed, it opens the thread. It shows from
/// the draft's first word, so an answer starting a thread is seen, and its thread opened, before it is sent.
pub fn thread_preview(store: Store, channel_id: Id, root: Id, user_id: Id) -> View {
    let current = create_selector(move || {
        store.shared_drafts.with(|all| {
            all.iter()
                .find(|d| d.user_id == user_id && d.channel_id == channel_id && d.thread_root == Some(root))
                .map(|d| (readable(&d.body, &d.attachments), d.recording))
        })
    });
    let name = create_selector(move || store.user(user_id).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name));
    let picture = avatar(store, user_id, "h-5 w-5 text-[8px]");
    let label = move || crate::i18n::trf("Open the thread {name} is writing in", &[("name", &name.get_clone())]);
    view! {
        button(
            r#type="button",
            class="thread-preview spawn -ml-1 self-start",
            aria-label=label,
            on:click=move |_| store.open_thread(root),
        ) {
            span(class="flex items-center gap-1/2 text-xs") {
                (icon("chat-round-line", "h-4 w-4 shrink-0 text-[var(--accent-strong)]"))
                (picture)
                span(class="font-semibold text-text") { (name.get_clone()) }
                (if current.with(|c| c.as_ref().is_some_and(|c| c.1)) {
                    view! { span(class="text-faint") { (tr("Recording…")) } }
                } else {
                    view! { span(class="text-faint") { (tr("Writing…")) } }
                })
            }
            (match current.with(|c| c.as_ref().map(|c| c.0.clone()).filter(|t| !t.is_empty())) {
                Some(text) => view! { span(class="thread-preview-text") { (text) } },
                None => view! {},
            })
        }
    }
}

/// The others' drafts in a place (a conversation, or a thread in it), at its bottom.
pub fn live_bubbles(store: Store, channel_id: Id, thread_root: Option<Id>) -> View {
    let writers =
        create_selector(move || store.shared_drafts.with(|all| writers_in(all, channel_id, thread_root, store.me_id())));
    let dotted = create_selector(move || {
        let me = store.me_id();
        store.shared_drafts.with(|drafts| {
            store.activities.with(|activities| {
                store.jobs.with(|jobs| answering(drafts, activities, jobs, channel_id, thread_root, me))
            })
        })
    });
    view! {
        Keyed(list=writers, view=move |user_id| bubble(store, channel_id, thread_root, user_id), key=|id| *id)
        Keyed(list=dotted, view=move |user_id| dots_bubble(store, channel_id, thread_root, user_id), key=|id| *id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: DraftKey = (4, None);

    fn with_body(body: &str) -> DraftUpdate {
        DraftUpdate { body: body.to_owned(), ..empty_update(HERE) }
    }

    #[test]
    fn four_updates_a_second_and_the_last_always() {
        let mut outbox = Outbox::default();
        // The first change goes at once.
        assert_eq!(outbox.change(HERE, |u| u.body = "H".into(), 1_000.0), Next::Send(with_body("H")));
        // The next ones wait their turn, once.
        assert_eq!(outbox.change(HERE, |u| u.body = "He".into(), 1_100.0), Next::Wait(150.0));
        assert_eq!(outbox.change(HERE, |u| u.body = "Hel".into(), 1_200.0), Next::Nothing);
        // Its turn: what the draft is then.
        assert_eq!(outbox.due(HERE, 1_250.0), Some(with_body("Hel")));
        assert_eq!(outbox.due(HERE, 1_300.0), None);
        // Long enough after, a change goes at once again.
        assert_eq!(outbox.change(HERE, |u| u.body = "Hello".into(), 2_000.0), Next::Send(with_body("Hello")));
        // A change back to what was told says nothing.
        assert_eq!(outbox.change(HERE, |u| u.body = "Hello".into(), 3_000.0), Next::Nothing);
    }

    #[test]
    fn sending_empties_the_draft_at_once() {
        let mut outbox = Outbox::default();
        outbox.change(HERE, |u| u.body = "Hi".into(), 0.0);
        assert_eq!(outbox.change(HERE, |u| u.body.clear(), 10.0), Next::Wait(240.0));
        // Flushed before the message goes, not a quarter of a second later.
        assert_eq!(outbox.flush(HERE, 20.0), Some(empty_update(HERE)));
        assert_eq!(outbox.due(HERE, 250.0), None);
        // An empty place never told anything says nothing.
        assert_eq!(outbox.change((5, Some(9)), |u| u.body.clear(), 0.0), Next::Nothing);
    }

    #[test]
    fn a_new_connection_hears_every_draft() {
        let mut outbox = Outbox::default();
        outbox.change(HERE, |u| u.body = "Kept".into(), 0.0);
        outbox.change((5, None), |u| u.body = "Gone".into(), 0.0);
        outbox.change((5, None), |u| u.body.clear(), 1_000.0);
        let all = outbox.all(2_000.0);
        assert_eq!(all, vec![with_body("Kept"), empty_update((5, None))]);
        // The emptied one is forgotten once told; the other is still known.
        assert_eq!(outbox.all(3_000.0), vec![with_body("Kept")]);
    }

    #[test]
    fn drafts_kept_by_the_server_come_back_once() {
        let mut outbox = Outbox::default();
        assert!(outbox.known(HERE, with_body("From before")));
        // The server knows it: nothing to send for it.
        assert_eq!(outbox.change(HERE, |u| u.body = "From before".into(), 0.0), Next::Nothing);
        // What this page holds stays.
        assert!(!outbox.known(HERE, with_body("Older")));
    }

    #[test]
    fn a_page_going_tells_what_waits_at_once() {
        let mut outbox = Outbox::default();
        outbox.change(HERE, |u| u.body = "H".into(), 0.0);
        assert_eq!(outbox.change(HERE, |u| u.body = "Hello".into(), 100.0), Next::Wait(150.0));
        outbox.change((5, None), |u| u.body = "Told".into(), 0.0);
        // Only what waits goes, and its turn then says nothing.
        assert_eq!(outbox.waiting(120.0), vec![with_body("Hello")]);
        assert_eq!(outbox.due(HERE, 250.0), None);
        assert!(outbox.waiting(300.0).is_empty());
        // What changes afterwards goes as usual.
        assert_eq!(outbox.change(HERE, |u| u.body = "Hello!".into(), 1_000.0), Next::Send(with_body("Hello!")));
    }

    #[test]
    fn a_draft_kept_on_this_device_goes_to_the_server_once_connected() {
        let mut outbox = Outbox::default();
        outbox.restored(HERE, with_body("Written offline"), Some(with_body("Written")));
        assert!(outbox.holds(HERE));
        // The server's older copy, read again, does not replace it.
        assert!(!outbox.known(HERE, with_body("Written")));
        assert_eq!(outbox.all(0.0), vec![with_body("Written offline")]);
    }

    #[test]
    fn the_others_drafts_in_a_place() {
        let draft = |user_id, thread_root, started_at| SharedDraft {
            user_id,
            channel_id: 4,
            thread_root,
            body: "x".into(),
            attachments: Vec::new(),
            recording: false,
            started_at,
            updated_at: started_at,
        };
        let all = vec![draft(3, None, 30), draft(1, None, 10), draft(2, None, 20), draft(5, Some(8), 5)];
        // One's own is left out (one writes in one's own bubble), the thread's are its own.
        assert_eq!(writers_in(&all, 4, None, 2), vec![1, 3]);
        assert_eq!(writers_in(&all, 4, Some(8), 2), vec![5]);
        assert!(writers_in(&all, 9, None, 2).is_empty());
    }

    #[test]
    fn whoever_writes_with_no_draft_shown_has_dots() {
        use polybius_protocol::Activity;
        let draft = |user_id| SharedDraft {
            user_id,
            channel_id: 4,
            thread_root: None,
            body: "x".into(),
            attachments: Vec::new(),
            recording: false,
            started_at: 0,
            updated_at: 0,
        };
        let doing = |user_id, thread_root| PlaceActivity { channel_id: 4, thread_root, user_id, activity: Activity::Typing };
        let job = |user_id: Id, waiting: bool| -> AgentJob {
            serde_json::from_value(serde_json::json!({
                "id": user_id, "channel_id": 4, "thread_root": null, "user_id": user_id, "asker_id": 1,
                "started_at": 0, "step": "", "waiting": waiting,
            }))
            .unwrap()
        };
        let (me, bo, cy, agent, other_agent, drafting_agent) = (1, 2, 3, 7, 8, 9);
        let activities = [doing(bo, None), doing(me, None), doing(cy, Some(5)), doing(drafting_agent, None)];
        let jobs = [job(agent, false), job(other_agent, true), job(drafting_agent, false), job(bo, false)];
        let drafts = [draft(drafting_agent)];
        // Bo writing, the agent working: each once; one's own, a thread's, an agent waiting its turn and one whose
        // draft shows already, not.
        assert_eq!(answering(&drafts, &activities, &jobs, 4, None, me), vec![bo, agent]);
        assert_eq!(answering(&drafts, &activities, &jobs, 4, Some(5), me), vec![cy]);
        assert!(answering(&drafts, &activities, &jobs, 6, None, me).is_empty());
    }

    #[test]
    fn text_as_it_will_read() {
        use polybius_protocol::{AttachmentKind, marks::mark};
        let file = |id: Id, kind: AttachmentKind| Attachment {
            id,
            name: format!("{id}"),
            mime: String::new(),
            size: 1,
            kind,
            duration_ms: None,
            transcript: None,
        };
        let files = [file(4, AttachmentKind::Image), file(5, AttachmentKind::Voice)];
        assert_eq!(readable(" Look \u{FFFC} here \u{FFFC}\n", &files), format!("Look {} here {}", mark(4), mark(5)));
        assert_eq!(readable("\u{FFFC}", &[]), "");
    }
}
