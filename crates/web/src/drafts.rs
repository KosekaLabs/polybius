//! Live drafts. What the person writes in a place streams to the server as it changes (its text, the files already
//! uploaded for it, and whether a voice message is being recorded), about four times a second at most and the last
//! change always. The server keeps it, so it comes back after a reload, and shows it to the place's other members while
//! the person shares their drafts (Settings → Profile).
//!
//! The others' drafts show at the bottom of the conversation or thread, as faded bubbles in the order they began, each
//! with its writer's picture and name, "Writing…" (or "Recording…"), its text as it will read once sent and its files.

use std::{cell::RefCell, collections::HashMap};

use polybius_protocol::{Attachment, Draft as SharedDraft, DraftSignal, DraftUpdate, Id};
use sycamore::prelude::*;

use crate::{
    parties::role_tag_of,
    store::{DraftKey, Store},
    ui::avatar,
};

/// Where each file sits in a draft's text.
const OBJECT: char = '\u{FFFC}';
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

    /// Takes in a draft the server kept that this page does not know (written before a reload, or on another device):
    /// the server knows it already.
    fn known(&mut self, key: DraftKey, update: DraftUpdate) -> bool {
        if self.0.contains_key(&key) {
            return false;
        }
        self.0.insert(key, Place { current: update.clone(), sent: Some(update), ..Place::default() });
        true
    }
}

thread_local! {
    static OUTBOX: RefCell<Outbox> = RefCell::new(Outbox::default());
}

fn send(update: DraftUpdate) {
    if let Ok(text) = serde_json::to_string(&DraftSignal { draft: update }) {
        crate::live::say(text);
    }
}

fn act(key: DraftKey, next: Next) {
    match next {
        Next::Send(update) => send(update),
        Next::Wait(ms) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = ms.ceil().max(0.0) as u32;
            gloo_timers::callback::Timeout::new(ms, move || {
                let now = js_sys::Date::now();
                if let Some(update) = OUTBOX.with(|o| o.borrow_mut().due(key, now)) {
                    send(update);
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
        send(update);
    }
}

/// The live connection opened (again): every draft goes as it is now.
pub fn resend() {
    let now = js_sys::Date::now();
    for update in OUTBOX.with(|o| o.borrow_mut().all(now)) {
        send(update);
    }
}

/// Takes in the person's drafts the server kept: each place this page knows nothing of gets its draft back (after a
/// reload, or written on another device); what this page holds stays, and goes to the server when it connects.
pub fn adopt(store: Store, mine: Vec<SharedDraft>) {
    for draft in mine {
        let key = (draft.channel_id, draft.thread_root);
        let update = DraftUpdate {
            channel_id: draft.channel_id,
            thread_root: draft.thread_root,
            body: draft.body.clone(),
            attachments: draft.attachments.iter().map(|a| a.id).collect(),
            recording: false,
        };
        if OUTBOX.with(|o| o.borrow_mut().known(key, update)) {
            // (Straight into the drafts, not through `update_draft`: the server knows it already.)
            store.drafts.update(|all| {
                let kept = all.entry(key).or_default();
                kept.text = draft.body;
                kept.pending = draft.attachments;
            });
        }
    }
}

/// A draft's text as it will read once sent: without the characters where its files sit.
pub fn readable(body: &str) -> String {
    body.chars().filter(|c| *c != OBJECT).collect::<String>().trim().to_owned()
}

/// The others' drafts in a place, by when they began (their writers, in that order).
pub fn writers_in(drafts: &[SharedDraft], channel_id: Id, thread_root: Option<Id>, me: Id) -> Vec<Id> {
    let mut here: Vec<&SharedDraft> =
        drafts.iter().filter(|d| d.channel_id == channel_id && d.thread_root == thread_root && d.user_id != me).collect();
    here.sort_by_key(|d| (d.started_at, d.user_id));
    here.into_iter().map(|d| d.user_id).collect()
}

/// One of the others' drafts, live: faded, with its writer's picture, name and role, "Writing…" (or "Recording…"), its
/// text as it will read once sent, and its files.
fn bubble(store: Store, channel_id: Id, thread_root: Option<Id>, user_id: Id) -> View {
    let current = create_selector(move || {
        store.shared_drafts.with(|all| {
            all.iter().find(|d| d.user_id == user_id && d.channel_id == channel_id && d.thread_root == thread_root).cloned()
        })
    });
    let html = create_selector(move || {
        let body = current.with(|d| d.as_ref().map(|d| readable(&d.body)).unwrap_or_default());
        if body.is_empty() {
            return String::new();
        }
        let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
        crate::markdown::render(&body, &usernames, None)
    });
    let files = create_selector(move || current.with(|d| d.as_ref().map(|d| d.attachments.clone()).unwrap_or_default()));
    let recording = create_selector(move || current.with(|d| d.as_ref().is_some_and(|d| d.recording)));
    let name = create_selector(move || store.user(user_id).map_or_else(|| "Someone".to_owned(), |u| u.display_name));
    let picture = avatar(store, user_id, "h-9 w-9 text-xs");
    let tag = role_tag_of(store, user_id);
    view! {
        div(class="draft-live spawn mt-1 flex gap-1 px-1 pt-1 pb-1/3", aria-live="off") {
            div(class="flex-none") { (picture) }
            div(class="min-w-0 flex-1") {
                p(class="flex items-baseline gap-1") {
                    span(class="inline-flex min-w-0 items-center gap-1/2") {
                        span(class="text-sm font-semibold text-text") { (name.get_clone()) }
                        (tag)
                    }
                    (if recording.get() {
                        view! { span(class="flex items-center gap-1/2 text-xs text-faint") { span(class="dot recording") "Recording…" } }
                    } else {
                        view! { span(class="text-xs text-faint") { "Writing…" } }
                    })
                }
                (match html.get_clone() {
                    text if text.is_empty() => view! {},
                    text => view! {
                        div(class="message-body break-words text-[15px] leading-relaxed text-text", dangerously_set_inner_html=text)
                    },
                })
                (crate::attachments::draft_files(files.get_clone()))
            }
        }
    }
}

/// The others' drafts in a place (a conversation, or a thread in it), at its bottom.
pub fn live_bubbles(store: Store, channel_id: Id, thread_root: Option<Id>) -> View {
    let writers =
        create_selector(move || store.shared_drafts.with(|all| writers_in(all, channel_id, thread_root, store.me_id())));
    view! {
        Keyed(list=writers, view=move |user_id| bubble(store, channel_id, thread_root, user_id), key=|id| *id)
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
    fn text_as_it_will_read() {
        assert_eq!(readable(" Look \u{FFFC} here \u{FFFC}\n"), "Look  here");
        assert_eq!(readable("\u{FFFC}"), "");
    }
}
