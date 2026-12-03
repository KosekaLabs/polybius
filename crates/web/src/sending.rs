//! The messages on their way. A message leaves its box the moment it is sent, and shows at once at the end of its
//! conversation or thread, marked as sending, while what it still needs happens behind it: its files finish uploading,
//! a voice message is stopped and uploaded, and the server answers. It then becomes the message itself; if it cannot be
//! sent, what was written comes back to its box. Messages leave a place in the order they were sent, and until the
//! server has one, this device keeps it (`keep.rs`), so a reload brings it back to its box rather than losing it.

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{Attachment, AttachmentKind, Id, Message, Timestamp};
use sycamore::prelude::*;

use crate::{
    i18n::tr,
    keep,
    parties::role_tag_in,
    store::{Draft, DraftFile, DraftKey, Store},
    ui::avatar,
};

/// How often a message on its way looks whether its files are in and its turn has come, in milliseconds.
const LOOK_EVERY_MS: u32 = 80;
/// How long a message waits for those sent before it in its place, in milliseconds: one stuck never holds the next.
const TURN_WAIT_MS: u32 = 30_000;

/// A message on its way.
#[derive(Clone, Debug, PartialEq)]
pub struct Leaving {
    pub id: String,
    pub place: DraftKey,
    /// What was written, its files as they stand (uploaded, or still uploading).
    pub draft: Draft,
    /// The voice message being recorded that goes with it, if one does: how long its recording was when it was sent,
    /// in milliseconds (its pill shows that length until it is in; its recording keeps it through a reload).
    pub voice_ms: Option<i64>,
    /// Whether one of its files could not be uploaded.
    pub lost: bool,
    /// When the newest message shown in its place when it was sent was posted (`Timestamp::MAX`, its place not being
    /// shown): its place in the order, past which it is looked for.
    pub after: Timestamp,
    /// Its text as the server is being sent it, once it is.
    pub body: Option<String>,
    /// Whose it is: the person, in the workspace, who sent it (`keep::owner`). It shows only to them.
    pub owner: Option<String>,
}

/// The messages on their way in a place that show to `owner` (the one signed in now): theirs, never another person's
/// (signed out since), nor theirs in another workspace.
fn shown_in<'a>(all: &'a [Leaving], place: DraftKey, owner: Option<&'a str>) -> impl Iterator<Item = &'a Leaving> {
    all.iter().filter(move |l| l.place == place && l.owner.as_deref() == owner)
}

/// Puts a file in where its upload sat, in the message waiting for it (`None`: it could not be uploaded). Answers that
/// message, if one was.
fn settle_in(all: &mut [Leaving], upload: &str, into: Option<Attachment>) -> Option<Leaving> {
    let leaving = all.iter_mut().find(|l| l.draft.uploads().any(|u| u.key == upload))?;
    leaving.lost |= into.is_none();
    leaving.draft.settle(upload, into);
    Some(leaving.clone())
}

/// Whether a message may go: all its files are in, and it is the first on its way in its place. One that lost a file
/// goes back to its box at once.
fn may_go(all: &[Leaving], id: &str, waited_enough: bool) -> bool {
    let Some(leaving) = all.iter().find(|l| l.id == id) else { return true };
    if leaving.lost {
        return true;
    }
    let first = all.iter().find(|l| l.place == leaving.place).is_some_and(|l| l.id == id);
    leaving.draft.uploads().next().is_none() && (first || waited_enough)
}

/// Whether the message has come into its place's list though its answer never came (the connection lost after the
/// server took it): a message of the person's (`me`, the one signed in) with its text, newer than those there when it
/// was sent.
fn came_through(messages: &[Message], me: Option<Id>, leaving: &Leaving) -> bool {
    let Some(body) = &leaving.body else { return false };
    messages.iter().any(|m| {
        m.created_at > leaving.after
            && Some(m.author_id) == me
            && m.channel_id == leaving.place.0
            && m.thread_root == leaving.place.1
            && m.body == *body
    })
}

/// The list a place's messages show in now, if it is shown.
fn pane_of(store: Store, place: DraftKey) -> Option<Signal<Vec<Message>>> {
    if store.current.get_untracked() != Some(place.0) {
        return None;
    }
    match place.1 {
        None => Some(store.conversation.messages),
        Some(root) if store.thread.root.get_untracked() == Some(root) => Some(store.thread.messages),
        Some(_) => None,
    }
}

/// A message leaves its box: it shows at once, on its way. Answers what names it.
pub fn begin(store: Store, place: DraftKey, draft: Draft, voice_ms: Option<i64>) -> String {
    let id = crate::composer::new_key();
    let after =
        pane_of(store, place).map_or(Timestamp::MAX, |pane| pane.with_untracked(|m| m.last().map_or(0, |m| m.created_at)));
    if voice_ms.is_none() {
        keep::keep_sending(&id, place, &draft);
    }
    let owner = keep::owner();
    let leaving = Leaving { id: id.clone(), place, draft, voice_ms, lost: false, after, body: None, owner };
    store.sending.update(|all| all.push(leaving));
    id
}

/// Whether a message on its way waits for this upload.
pub fn holds_upload(store: Store, upload: &str) -> bool {
    store.sending.with_untracked(|all| all.iter().any(|l| l.draft.uploads().any(|u| u.key == upload)))
}

/// An upload ended: the message waiting for it, if one is, has its file (`None`: it could not be uploaded).
pub fn settled(store: Store, upload: &str, into: Option<Attachment>) {
    if !holds_upload(store, upload) {
        return;
    }
    let mut changed = None;
    store.sending.update(|all| changed = settle_in(all, upload, into));
    if let Some(leaving) = changed.filter(|l| l.voice_ms.is_none()) {
        keep::keep_sending(&leaving.id, leaving.place, &leaving.draft);
    }
}

/// Waits until a message may go. Answers what it holds then, and whether one of its files was lost.
pub async fn turn(store: Store, id: &str) -> (Draft, bool) {
    let mut waited = 0;
    while !store.sending.with_untracked(|all| may_go(all, id, waited >= TURN_WAIT_MS)) {
        TimeoutFuture::new(LOOK_EVERY_MS).await;
        waited += LOOK_EVERY_MS;
    }
    store.sending.with_untracked(|all| all.iter().find(|l| l.id == id).map(|l| (l.draft.clone(), l.lost))).unwrap_or_default()
}

/// A message is being given to the server, with this text. (What came in before now is not it, even in the same words:
/// the same thing said twice in a row, the first is in by now.)
pub fn posting(store: Store, id: &str, body: &str) {
    let place = store.sending.with_untracked(|all| all.iter().find(|l| l.id == id).map(|l| l.place));
    let newest =
        place.and_then(|place| pane_of(store, place)).map(|pane| pane.with_untracked(|m| m.last().map_or(0, |m| m.created_at)));
    store.sending.update(|all| {
        if let Some(leaving) = all.iter_mut().find(|l| l.id == id) {
            leaving.body = Some(body.to_owned());
            leaving.after = newest.unwrap_or(Timestamp::MAX);
        }
    });
}

/// Whether the server has the message after all, its answer lost on the way.
pub fn arrived(store: Store, id: &str) -> bool {
    let Some(leaving) = store.sending.with_untracked(|all| all.iter().find(|l| l.id == id).cloned()) else { return false };
    let me = store.me_id();
    pane_of(store, leaving.place).is_some_and(|pane| pane.with_untracked(|m| came_through(m, me, &leaving)))
}

/// A message is no longer on its way: it was sent, or went back to its box.
pub fn end(store: Store, id: &str) {
    keep::forget_sending(id);
    store.sending.update(|all| all.retain(|l| l.id != id));
}

/// A message whose owner is no longer the one signed in leaves this page unsent, but stays kept on this device under
/// their keys (`keep::keep_sending`): it comes back to its box when Polybius next opens for them, in its workspace.
pub fn leave(store: Store, id: &str) {
    store.sending.update(|all| all.retain(|l| l.id != id));
}

/// How many messages on their way in a place show to the one signed in.
pub fn count(store: Store, place: DraftKey) -> usize {
    let owner = keep::owner();
    store.sending.with(|all| shown_in(all, place, owner.as_deref()).count())
}

/// The messages on their way in a place, at the end of its messages (each gone as the message itself comes in).
pub fn bubbles(store: Store, place: DraftKey) -> View {
    let ids = create_selector(move || {
        let owner = keep::owner();
        let here: Vec<Leaving> = store.sending.with(|all| shown_in(all, place, owner.as_deref()).cloned().collect());
        if here.is_empty() {
            return Vec::new();
        }
        let me = store.me_id();
        let pane = pane_of(store, place);
        here.into_iter().filter(|l| !pane.is_some_and(|p| p.with(|m| came_through(m, me, l)))).map(|l| l.id).collect::<Vec<_>>()
    });
    view! {
        Keyed(list=ids, view=move |id| bubble(store, id), key=|id| id.clone())
    }
}

/// What a message on its way shows, as it will read once sent (`Shown`): its text with its files in their places, the
/// files it does not place after it as chips, its voice messages as their pills (one still uploading, or still being
/// recorded, as a pill of its length too: never for a moment as a file to download), and the names of the other files
/// still uploading.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shown {
    html: String,
    files: Vec<Attachment>,
    voices: Vec<Attachment>,
    uploading: Vec<String>,
}

/// A voice message not uploaded yet, as its pill shows it: its length, nothing to play (an identifier no file has).
fn voice_on_its_way(ms: i64) -> Attachment {
    Attachment {
        id: Id::made_from("a voice message on its way"),
        name: String::new(),
        mime: String::new(),
        size: 0,
        kind: AttachmentKind::Voice,
        duration_ms: Some(ms),
        transcript: None,
    }
}

fn shown_of(usernames: &[String], leaving: &Leaving) -> Shown {
    let mut uploaded = Vec::new();
    let mut places = Vec::new();
    let mut shown = Shown::default();
    for file in &leaving.draft.files {
        match file {
            DraftFile::Uploaded(attachment) => {
                places.push(Some(attachment.id));
                uploaded.push(attachment.clone());
            }
            DraftFile::Uploading(upload) => {
                places.push(None);
                match upload.voice_ms {
                    Some(ms) => shown.voices.push(voice_on_its_way(ms)),
                    None => shown.uploading.push(upload.name.clone()),
                }
            }
        }
    }
    if let Some(ms) = leaving.voice_ms {
        shown.voices.push(voice_on_its_way(ms));
    }
    let body = polybius_protocol::marks::marks_from_places(&leaving.draft.text, &places);
    let body = body.trim();
    let placed = if body.is_empty() {
        Vec::new()
    } else {
        let (html, placed) = crate::markdown::render_message(body, usernames, &uploaded, None);
        shown.html = html;
        placed
    };
    for attachment in uploaded.into_iter().filter(|a| !placed.contains(&a.id)) {
        if attachment.kind == AttachmentKind::Voice {
            shown.voices.insert(0, attachment);
        } else {
            shown.files.push(attachment);
        }
    }
    shown
}

fn bubble(store: Store, id: String) -> View {
    let current = create_selector(move || store.sending.with(|all| all.iter().find(|l| l.id == id).cloned()));
    let shown = create_selector(move || {
        let leaving = current.get_clone();
        let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
        leaving.map_or_else(Shown::default, |l| shown_of(&usernames, &l))
    });
    let Some(me) = store.me_id() else { return view! {} };
    let name = store.user(me).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name);
    let picture = avatar(store, me, "h-9 w-9");
    let tag = role_tag_in(store, me, store.current.get_untracked());
    view! {
        div(class="draft-live spawn mt-1", data-sending="", aria-live="off") {
            div(class="flex-none") { (picture) }
            div(class="msg-main") {
                p(class="flex items-baseline gap-1") {
                    span(class="inline-flex min-w-0 items-center gap-1/2") {
                        span(class="text-sm font-semibold text-text") { (name) }
                        (tag)
                    }
                    span(class="text-xs text-faint") { (tr("Sending…")) }
                }
                div(class="msg-blocks") {
                    (match shown.with(|s| s.html.clone()) {
                        text if text.is_empty() => view! {},
                        text => view! {
                            div(class="message-body break-words text-[15px] leading-relaxed text-text", dangerously_set_inner_html=text)
                        },
                    })
                    (crate::attachments::chips_view(&shown.with(|s| s.files.clone())))
                    (shown.with(|s| s.voices.iter().map(|v| {
                        let html = crate::attachments::voice_chip_html(v, None);
                        view! { div(class="voice-message", dangerously_set_inner_html=html) }
                    }).collect::<Vec<View>>()))
                    (match shown.with(|s| s.uploading.join(" · ")) {
                        names if names.is_empty() => view! {},
                        names => view! { p(class="truncate text-xs text-muted", data-sending-files="") { (names) } },
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Upload;
    use polybius_protocol::testing::{c, f, m, u};

    /// Where a file sits in a draft's text.
    const OBJECT: char = '\u{FFFC}';

    fn upload(key: &str) -> DraftFile {
        DraftFile::Uploading(Upload {
            key: key.into(),
            name: "big.pdf".into(),
            mime: String::new(),
            size: 9,
            voice_ms: None,
            live: None,
        })
    }

    fn attachment(n: i64) -> Attachment {
        Attachment {
            id: f(n),
            name: "big.pdf".into(),
            mime: String::new(),
            size: 9,
            kind: AttachmentKind::File,
            duration_ms: None,
            transcript: None,
        }
    }

    fn leaving(id: &str, place: DraftKey, files: Vec<DraftFile>) -> Leaving {
        let text = format!("Look{}", OBJECT.to_string().repeat(files.len()));
        Leaving {
            id: id.into(),
            place,
            draft: Draft { text, files },
            voice_ms: None,
            lost: false,
            after: 10,
            body: None,
            owner: Some("5@2".into()),
        }
    }

    /// A message on its way shows only to whoever sent it, in the workspace it was sent in: never to someone else
    /// signed in on the page since, in a channel of the same id, nor to the same person in another workspace.
    #[test]
    fn a_message_on_its_way_shows_only_to_its_owner() {
        let all = vec![leaving("a", (c(1), None), Vec::new()), leaving("b", (c(2), None), Vec::new())];
        let ids = |owner: Option<&str>| shown_in(&all, (c(1), None), owner).map(|l| l.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(Some("5@2")), ["a"]);
        assert!(ids(Some("6@2")).is_empty());
        assert!(ids(Some("5@3")).is_empty());
        assert!(ids(None).is_empty());
    }

    /// A message sent while its file uploads waits for it on its way, never in the box (it used to be refused there).
    #[test]
    fn a_message_goes_once_its_upload_is_in() {
        let mut all = vec![leaving("a", (c(1), None), vec![upload("u1")])];
        assert!(!may_go(&all, "a", false));
        settle_in(&mut all, "u1", Some(attachment(5)));
        assert!(may_go(&all, "a", false));
        assert!(!all[0].lost);
        assert_eq!(all[0].draft.files, vec![DraftFile::Uploaded(attachment(5))]);
    }

    #[test]
    fn a_lost_upload_sends_the_message_back_at_once() {
        let mut all = vec![leaving("a", (c(1), None), vec![upload("u1"), upload("u2")])];
        settle_in(&mut all, "u1", None);
        assert!(all[0].lost);
        assert!(may_go(&all, "a", false), "it does not wait for its other file");
    }

    #[test]
    fn messages_leave_a_place_in_order() {
        let mut all = vec![
            leaving("a", (c(1), None), vec![upload("u1")]),
            leaving("b", (c(1), None), Vec::new()),
            leaving("c", (c(2), None), Vec::new()),
        ];
        assert!(!may_go(&all, "b", false), "the words wait for the file sent before them");
        assert!(may_go(&all, "b", true), "but not forever");
        assert!(may_go(&all, "c", false), "another place does not wait");
        settle_in(&mut all, "u1", Some(attachment(5)));
        all.remove(0);
        assert!(may_go(&all, "b", false));
    }

    fn message(n: i64, author: i64, body: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": m(n), "channel_id": c(1), "author_id": u(author), "thread_root": null, "body": body,
            "created_at": n, "edited_at": null, "reply_count": 0,
        }))
        .unwrap()
    }

    fn voice(n: i64) -> Attachment {
        Attachment { kind: AttachmentKind::Voice, duration_ms: Some(4_000), name: "voice.webm".into(), ..attachment(n) }
    }

    /// A voice message on its way shows as its pill, uploaded or not, never as a file to download.
    #[test]
    fn a_voice_message_on_its_way_keeps_its_look() {
        let mut sent = leaving("a", (c(1), None), vec![DraftFile::Uploaded(voice(5)), upload("u1")]);
        sent.draft.text = format!("Hi {OBJECT} and {OBJECT}");
        let shown = shown_of(&[], &sent);
        assert!(shown.files.is_empty(), "no voice message among the files");
        assert_eq!(shown.uploading, vec!["big.pdf".to_owned()]);
        assert!(shown.html.contains("voice-chip") || shown.voices.iter().any(|v| v.id == f(5)), "the voice message as a pill");
        assert!(!shown.html.contains("file-chip"), "not as a file: {}", shown.html);
        // Still uploading, or still being recorded: a pill of its length.
        let mut recording = leaving("b", (c(1), None), vec![DraftFile::Uploading(Upload { voice_ms: Some(3_000), ..up("u2") })]);
        recording.voice_ms = Some(2_500);
        let shown = shown_of(&[], &recording);
        assert!(shown.uploading.is_empty());
        assert_eq!(shown.voices.iter().map(|v| v.duration_ms).collect::<Vec<_>>(), vec![Some(3_000), Some(2_500)]);
        assert!(shown.voices.iter().all(|v| v.kind == AttachmentKind::Voice));
    }

    fn up(key: &str) -> Upload {
        match upload(key) {
            DraftFile::Uploading(upload) => upload,
            DraftFile::Uploaded(_) => unreachable!(),
        }
    }

    /// The answer lost (a phone's connection dying), the message already in the conversation is not sent back.
    #[test]
    fn a_message_the_server_took_is_seen() {
        let mut sent = leaving("a", (c(1), None), Vec::new());
        assert!(!came_through(&[message(11, 7, "Hello")], Some(u(7)), &sent), "not before it was given to the server");
        sent.body = Some("Hello".into());
        assert!(came_through(&[message(11, 7, "Hello")], Some(u(7)), &sent));
        assert!(!came_through(&[message(9, 7, "Hello")], Some(u(7)), &sent), "the same words, said before");
        assert!(!came_through(&[message(11, 8, "Hello")], Some(u(7)), &sent), "the same words, by someone else");
        assert!(!came_through(&[message(11, 7, "Hello")], None, &sent), "no one signed in");
    }
}
