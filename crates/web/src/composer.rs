//! The composer: an editable bubble, the last of a conversation or a thread, on its background like every message, with
//! its writer's picture and name. In it, the message box (`public/prompt/prompt.js`, a self-contained script, in its
//! bubble look), with Markdown written live and files added inside the text as miniatures, and the voice recorder: a
//! recording shows in the text where the caret was (its time running, throw it away; the record button stops it), the
//! box staying to write beside it; stopped, it becomes the voice message there, playable as its message will show it.
//! It goes on while the person looks at other conversations (the page's one recorder, one place at a time), and shows
//! in its box again when they come back. Files can be attached
//! and words written while a voice message records: Send then sends them all as one message, the voice message where it
//! was recording. Sending archives the draft in the conversation.
//!
//! The island keeps what is being written; this side keeps it in the store's drafts (the text, with one U+FFFC object
//! character where each file sits, and the uploaded files in that order), which the server keeps too and shows live to
//! the others there (`drafts.rs`), so switching away and back, or reloading, loses nothing. A message sent keeps each
//! file where it sat in the text, as a mark (`polybius_protocol::marks`); a voice message is the message's voice, never
//! placed. A message being edited is written in a box of its own (`edit_box`), its files where they sit. It uploads the files it is
//! given (a file still uploading sits in the draft too, its bytes kept on this device until it is in, so a reload or a
//! restart of the server only delays it), and posts the message. It also tells the island who may be mentioned there,
//! for the list an `@` opens, tells
//! the conversation's members when its person records or attaches a file (`activity.rs`), and shows above the bubble
//! what the others there are doing when their drafts do not show.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{Attachment, AttachmentKind, Id, Message, NewMessage, User, marks};
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::{Recorder, voice_name},
    i18n::{tr, trf},
    store::{Draft, DraftFile, DraftKey, Store, Upload},
    ui::icon,
};

/// Where a file sits in the text.
const OBJECT: char = '\u{FFFC}';
/// The image types shown as pictures (the server's list).
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/svg+xml"];

/// A file in the prompt, as the island describes it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FileRef {
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<Id>,
    name: String,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default)]
    pending: bool,
    /// A voice message's length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voice_ms: Option<i64>,
    /// A voice message's transcript, once known (shown in its chip's preview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript: Option<String>,
    /// A document's page (a Markdown document's, a text's or a PDF's, once uploaded), the address its miniature is
    /// drawn from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    /// A sound file's length, once known (the server measures it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_ms: Option<i64>,
}

impl FileRef {
    fn of(attachment: &Attachment) -> Self {
        let image = attachment.kind == AttachmentKind::Image;
        Self {
            key: format!("a{}", attachment.id),
            id: Some(attachment.id),
            name: attachment.name.clone(),
            mime: attachment.mime.clone(),
            size: attachment.size,
            kind: if image { "image" } else { "file" }.into(),
            // (A picture's, a video's and a sound's address: it shows, or plays, from there.)
            url: (image || attachment.mime.starts_with("video/") || attachment.mime.starts_with("audio/"))
                .then(|| crate::attachments::file_url(attachment)),
            pending: false,
            voice_ms: if attachment.kind == AttachmentKind::Voice { attachment.duration_ms } else { None },
            transcript: attachment.transcript.clone(),
            page: crate::attachments::shows_page(attachment).then(|| crate::attachments::page_url(attachment.id)),
            audio_ms: if attachment.kind == AttachmentKind::File { attachment.duration_ms } else { None },
        }
    }

    /// A file still uploading (with its miniature, if it is a picture this page has).
    fn of_upload(upload: &Upload) -> Self {
        let image = IMAGE_TYPES.contains(&upload.mime.as_str());
        Self {
            key: upload.key.clone(),
            id: None,
            name: upload.name.clone(),
            mime: upload.mime.clone(),
            size: upload.size,
            kind: if image { "image" } else { "file" }.into(),
            url: PREVIEWS.with(|p| p.borrow().get(&upload.key).cloned()),
            pending: true,
            voice_ms: upload.voice_ms,
            transcript: None,
            page: None,
            audio_ms: None,
        }
    }

    fn of_file(file: &DraftFile) -> Self {
        match file {
            DraftFile::Uploaded(attachment) => Self::of(attachment),
            DraftFile::Uploading(upload) => Self::of_upload(upload),
        }
    }

    fn attachment(&self) -> Option<Attachment> {
        let kind = if self.voice_ms.is_some() {
            AttachmentKind::Voice
        } else if self.kind == "image" {
            AttachmentKind::Image
        } else {
            AttachmentKind::File
        };
        Some(Attachment {
            id: self.id?,
            name: self.name.clone(),
            mime: self.mime.clone(),
            size: self.size,
            kind,
            duration_ms: self.voice_ms.or(self.audio_ms),
            transcript: self.transcript.clone(),
        })
    }

    /// The file as a draft keeps it: uploaded, or still uploading.
    fn draft_file(&self) -> DraftFile {
        match self.attachment() {
            Some(attachment) => DraftFile::Uploaded(attachment),
            None => DraftFile::Uploading(Upload {
                key: self.key.clone(),
                name: self.name.clone(),
                mime: self.mime.clone(),
                size: self.size,
                voice_ms: self.voice_ms,
                live: None,
            }),
        }
    }

    /// Whether this is how the prompt shows a draft's file.
    fn shows(&self, file: &DraftFile) -> bool {
        match file {
            DraftFile::Uploaded(attachment) => self.id == Some(attachment.id),
            DraftFile::Uploading(upload) => self.id.is_none() && self.key == upload.key,
        }
    }
}

/// What the prompt holds. While a voice message records in it, `voiceAt` says where (in characters of the text): sent
/// meanwhile, it goes there once it is in.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Content {
    text: String,
    files: Vec<FileRef>,
    #[serde(default, rename = "voiceAt", skip_serializing_if = "Option::is_none")]
    voice_at: Option<usize>,
}

impl Content {
    /// The files it holds that are uploaded.
    fn file_ids(&self) -> Vec<Id> {
        self.files.iter().filter_map(|f| f.id).collect()
    }

    /// The draft to keep: the text and its files, in order (those uploaded, and those still uploading).
    fn draft(&self) -> Draft {
        let mut files = self.files.iter();
        let mut text = String::with_capacity(self.text.len());
        let mut kept = Vec::new();
        for c in self.text.chars() {
            if c == OBJECT {
                if let Some(file) = files.next() {
                    text.push(OBJECT);
                    kept.push(file.draft_file());
                }
            } else {
                text.push(c);
            }
        }
        Draft { text, files: kept }
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }

    /// With the voice message that was recording in it, where it was (`voice_at`; nowhere, if it said no place).
    fn with_voice(&self, voice: &Attachment) -> Self {
        let Some(at) = self.voice_at else { return Self { voice_at: None, ..self.clone() } };
        let mut text = String::with_capacity(self.text.len() + 3);
        let mut files = Vec::with_capacity(self.files.len() + 1);
        let mut placed = false;
        let mut before = self.files.iter();
        for (index, c) in self.text.chars().enumerate() {
            if index == at {
                text.push(OBJECT);
                files.push(FileRef::of(voice));
                placed = true;
            }
            text.push(c);
            if c == OBJECT
                && let Some(file) = before.next()
            {
                files.push(file.clone());
            }
        }
        if !placed {
            text.push(OBJECT);
            files.push(FileRef::of(voice));
        }
        files.extend(before.cloned());
        Self { text, files, voice_at: None }
    }

    /// The text as a message keeps it: a mark where each file sits (a voice message too, where it was recorded), each
    /// file once.
    fn marked(&self) -> String {
        let ids: Vec<Option<Id>> = self.files.iter().map(|f| f.id).collect();
        marks::marks_from_places(&self.text, &ids).trim().to_owned()
    }

    /// What a message's text shows in a message box: a place where each file of its own placed in it sits (`files`:
    /// the message's attachments).
    fn of_message(body: &str, files: &[Attachment]) -> Self {
        let mut text = String::with_capacity(body.len());
        let mut shown: Vec<FileRef> = Vec::new();
        for part in marks::parts(body) {
            match part {
                marks::Part::Text(words) => text.push_str(words),
                marks::Part::File(id) => {
                    let file = files.iter().find(|a| a.id == id);
                    if let Some(file) = file.filter(|_| !shown.iter().any(|f| f.id == Some(id))) {
                        text.push(OBJECT);
                        shown.push(FileRef::of(file));
                    }
                }
            }
        }
        Self { text, files: shown, voice_at: None }
    }
}

/// How long the recording under way is, in milliseconds (its pill on the message's way shows it).
#[allow(clippy::cast_possible_truncation)]
fn recorded_ms(recorder: Recorder) -> i64 {
    (recorder.elapsed.get_untracked() * 1000.0).round() as i64
}

/// The prompt a draft shows: its text (with a place for each file, added at the end for a draft written before files
/// sat in the text) and its files.
fn content_of(draft: &Draft) -> Content {
    let mut text = draft.text.clone();
    let places = text.chars().filter(|c| *c == OBJECT).count();
    for _ in places..draft.files.len() {
        text.push(OBJECT);
    }
    Content { text, files: draft.files.iter().map(FileRef::of_file).collect(), voice_at: None }
}

/// A party the island offers when an `@` starts a word: the handle a mention writes, the name, the role, and the face
/// (the profile picture's address; else an agent's star; else a person on one of the theme's gradients).
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Party {
    username: String,
    name: String,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
    tone: u32,
    agent: bool,
}

impl Party {
    fn of(user: &User) -> Self {
        let role = role_badge(polybius_protocol::access::workspace_role(user));
        Self {
            username: user.username.clone(),
            name: user.display_name.clone(),
            role,
            picture: user.avatar.map(|version| crate::api::ws_path(&format!("/api/users/{}/avatar?v={version}", user.id))),
            tone: crate::ui::tone_of(user.id),
            agent: user.is_agent,
        }
    }
}

/// A role's word, small beside a name in the list an `@` opens.
fn role_badge(role: polybius_protocol::access::Role) -> &'static str {
    use polybius_protocol::access::Role;
    match role {
        Role::Head => tr("head"),
        Role::Lead => tr("lead"),
        Role::Member => tr("member"),
        Role::Agent => tr("agent"),
    }
}

/// Who may be mentioned in a conversation, the writer left out: those who read it (a channel's members, agents among
/// them, the people of a direct conversation). A mention never makes anyone a member (a channel's leads or a head add
/// them, in its settings), and an agent not in a channel can neither read nor answer there. It all comes from the
/// workspace the client holds, which lists only the conversations its person is in.
fn parties(store: Store, channel_id: Id) -> Vec<Party> {
    let Some(members) = store.channels.with(|cs| cs.iter().find(|c| c.id == channel_id).map(|c| c.members.clone())) else {
        return Vec::new();
    };
    store.users.with(|users| {
        users.iter().filter(|u| !store.is_me(u.id) && !u.removed && members.contains(&u.id)).map(Party::of).collect()
    })
}

fn to_js<T: Serialize>(value: &T) -> JsValue {
    serde_json::to_string(value).ok().and_then(|json| js_sys::JSON::parse(&json).ok()).unwrap_or(JsValue::NULL)
}

fn from_js<T: for<'de> Deserialize<'de>>(value: &JsValue) -> Option<T> {
    let json: String = js_sys::JSON::stringify(value).ok()?.into();
    serde_json::from_str(&json).ok()
}

/// Calls one of the island's methods on a prompt.
fn call(handle: &JsValue, method: &str, args: &[JsValue]) -> Option<JsValue> {
    let function = js_sys::Reflect::get(handle, &JsValue::from_str(method)).ok()?.dyn_into::<js_sys::Function>().ok()?;
    let args: js_sys::Array = args.iter().collect();
    function.apply(handle, &args).ok()
}

fn content(handle: &JsValue) -> Content {
    call(handle, "getContent", &[]).and_then(|v| from_js(&v)).unwrap_or_default()
}

/// A key no other file in the prompts has, nor any kept from before a reload.
pub(crate) fn new_key() -> String {
    thread_local! {
        static NEXT: Cell<u64> = const { Cell::new(1) };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        static PAGE: u64 = js_sys::Date::now() as u64;
    }
    let page = PAGE.with(|p| *p);
    NEXT.with(|next| {
        let key = next.get();
        next.set(key + 1);
        format!("u{page}-{key}")
    })
}

thread_local! {
    /// The message box open for each place, if one is: a file whose upload ends takes its place there.
    static PROMPTS: RefCell<HashMap<DraftKey, JsValue>> = RefCell::new(HashMap::new());
    /// The miniatures of the pictures still uploading, by key (shown again if their message box is opened anew).
    static PREVIEWS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    /// What goes with each place's voice message being stopped to be sent: the words and files written beside it, and
    /// the message on its way that shows them (`sending.rs`).
    static WITH_VOICE: RefCell<HashMap<DraftKey, (Content, String)>> = RefCell::new(HashMap::new());
    /// How each open message box starts a voice message, for the record key (`record_key.rs`).
    static RECORDS: RefCell<HashMap<DraftKey, std::rc::Rc<dyn Fn()>>> = RefCell::new(HashMap::new());
    /// The message box last written in (focused): the record key records there first.
    static LAST_FOCUSED: Cell<Option<DraftKey>> = const { Cell::new(None) };
}

/// The record key's double tap starts a voice message: in the message box last written in, if it is open in the
/// conversation shown (or its thread), else in the conversation's own message box, else in the last one written in.
/// Only while a conversation shows: elsewhere (the settings, the server, search) it starts nothing, and says so (a
/// recording under way is still put in its box from anywhere: `record_key.rs`).
pub fn record_with_key(store: Store) {
    if store.screen.get_untracked() != crate::store::Screen::Chat {
        store.notice.set(Some(tr("Open a conversation or a channel to record a voice message.").into()));
        return;
    }
    let shown = store.current.get_untracked();
    let last = LAST_FOCUSED.get();
    let start = RECORDS.with(|r| {
        let open = r.borrow();
        let last = last.filter(|k| open.contains_key(k));
        let place = last
            .filter(|k| Some(k.0) == shown)
            .or_else(|| shown.map(|c| (c, None)).filter(|k| open.contains_key(k)))
            .or(last)?;
        open.get(&place).cloned()
    });
    if let Some(start) = start {
        start();
    }
}

/// A conversation shown again in the stage (opened, or come back to from elsewhere): its message box takes the focus,
/// its caret after its last character or file, so Enter sends what it holds. Not while a dialog is open over it, nor
/// with the focus already in a field shown (another box, a thread's).
pub fn focus_shown(store: Store, channel_id: Id) {
    if store.dialog.get_untracked().is_some() {
        return;
    }
    let Some(prompt) = prompt_of((channel_id, None)) else { return };
    let typing_elsewhere = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()).is_some_and(|e| {
        let tag = e.tag_name();
        let editable =
            tag == "INPUT" || tag == "TEXTAREA" || e.get_attribute("contenteditable").is_some_and(|c| c != "false");
        // (A field of a view gone, inert now, is not where one types.)
        editable && e.closest("[inert]").ok().flatten().is_none()
    });
    if typing_elsewhere {
        return;
    }
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &JsValue::from_str("end"), &JsValue::TRUE);
    call(&prompt, "focus", &[options.into()]);
}

fn prompt_of(key: DraftKey) -> Option<JsValue> {
    PROMPTS.with(|p| p.borrow().get(&key).cloned())
}

/// Keeps what a place's prompt holds as its draft.
fn keep_content(store: Store, key: DraftKey, content: &Content) {
    let draft = content.draft();
    store.update_draft(key, |d| *d = draft);
}

/// Whether an upload is still wanted: it is still in its place's draft, or in a message on its way.
fn wanted(store: Store, key: DraftKey, upload: &str) -> bool {
    store.drafts.with_untracked(|d| d.get(&key).is_some_and(|d| d.uploads().any(|u| u.key == upload)))
        || crate::sending::holds_upload(store, upload)
}

/// Uploads a file, trying again while the server cannot be reached (a restart: the live connection is down too; else
/// three tries); `None` once it is no longer wanted.
async fn upload_retrying(
    store: Store,
    key: DraftKey,
    upload: &Upload,
    blob: &web_sys::Blob,
) -> Option<api::ApiResult<Attachment>> {
    let mut delay = 1_000;
    let mut tries = 0;
    loop {
        let result = api::upload(blob, &upload.name, upload.voice_ms, upload.live.as_deref()).await;
        tries += 1;
        match result {
            Err(e) if matches!(e.status, 0 | 502 | 503 | 504) && (tries < 3 || !store.online.get_untracked()) => {
                TimeoutFuture::new(delay).await;
                delay = (delay * 2).min(15_000);
                if !wanted(store, key, &upload.key) {
                    return None;
                }
            }
            result => return Some(result),
        }
    }
}

/// An upload ended: the file takes its place (or, given up on, goes with it), in the message box open if one is.
fn settle(store: Store, key: DraftKey, upload: &str, into: Option<Attachment>) {
    match prompt_of(key) {
        Some(prompt) => {
            match &into {
                Some(attachment) => call(&prompt, "updateFile", &[JsValue::from_str(upload), to_js(&FileRef::of(attachment))]),
                None => call(&prompt, "removeFile", &[JsValue::from_str(upload)]),
            };
            keep_content(store, key, &content(&prompt));
        }
        None => store.update_draft(key, |d| d.settle(upload, into)),
    }
}

/// Uploads a file into a place's draft. A new one (`fresh`) shows at once in its message box (or joins the draft, if
/// none is open), and its bytes wait on this device until it is in, so a reload starts it again; one taken up again
/// after a reload is in the draft already. Once it is in, it takes its place, in the message box open then if one is,
/// else in the draft.
pub fn upload_into(store: Store, key: DraftKey, upload: Upload, blob: web_sys::Blob, fresh: bool) {
    // (A picture shows, and a video or a sound plays, from this device's copy while it uploads.)
    let shown_here = IMAGE_TYPES.contains(&upload.mime.as_str())
        || upload.mime.starts_with("video/")
        || upload.mime.starts_with("audio/");
    if shown_here
        && let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob)
    {
        PREVIEWS.with(|p| p.borrow_mut().insert(upload.key.clone(), url));
    }
    let file = FileRef::of_upload(&upload);
    match prompt_of(key) {
        Some(prompt) if fresh => {
            call(&prompt, "insertFile", &[to_js(&file)]);
            keep_content(store, key, &content(&prompt));
        }
        // (Taken up again: its miniature shows.)
        Some(prompt) => {
            call(&prompt, "updateFile", &[JsValue::from_str(&upload.key), to_js(&file)]);
        }
        None if fresh => store.update_draft(key, |d| {
            d.text.push(OBJECT);
            d.files.push(DraftFile::Uploading(upload.clone()));
        }),
        None => {}
    }
    if fresh {
        crate::keep::keep_upload(&upload.key, &blob);
    }
    crate::activity::begin_attaching(key);
    // (Whose upload it is: the person, in the workspace, signed in as it starts.)
    let owner = crate::keep::owner();
    spawn_local(async move {
        let result = upload_retrying(store, key, &upload, &blob).await;
        crate::activity::end_attaching(key);
        // Refused because the session ended: the file stays in its message box and its bytes on this device, and it
        // goes once the person signs in again (at once, if they did meanwhile). A voice message included: a recording
        // is never lost to the session's end.
        if let Some(Err(e)) = &result
            && e.status == 401
        {
            after_sign_in(store, key, upload, blob, e.ends_session(), owner);
            return;
        }
        // A voice message the server refused stays: in its message box, and its bytes on this device, so that it is
        // tried again when Polybius opens next. A recording is never lost to an upload that failed.
        if upload.voice_ms.is_some()
            && let Some(Err(e)) = &result
        {
            store.notice.set(Some(trf(
                "The voice message could not be uploaded ({problem}). It stays in the message box and on this device, and is tried again when Polybius opens next.",
                &[("problem", &e.message)],
            )));
            return;
        }
        crate::keep::forget_upload(&upload.key);
        if let Some(url) = PREVIEWS.with(|p| p.borrow_mut().remove(&upload.key)) {
            // The miniature switches to the uploaded picture first, so the preview is not needed past this point.
            gloo_timers::callback::Timeout::new(2_000, move || {
                let _ = web_sys::Url::revoke_object_url(&url);
            })
            .forget();
        }
        match result {
            Some(Ok(attachment)) => {
                let voice = attachment.kind == AttachmentKind::Voice && attachment.transcript.is_none();
                let id = attachment.id;
                crate::sending::settled(store, &upload.key, Some(attachment.clone()));
                settle(store, key, &upload.key, Some(attachment));
                if voice {
                    await_transcript(store, key, id).await;
                }
            }
            Some(Err(e)) => {
                crate::sending::settled(store, &upload.key, None);
                settle(store, key, &upload.key, None);
                store.fail(e);
            }
            None => {}
        }
    });
}

/// An upload the session's end refused, waiting for the person to sign in again on this page: its place, its file
/// and bytes, and whose it is (the person and the workspace, `keep::owner`).
struct AfterSignIn {
    key: DraftKey,
    upload: Upload,
    blob: web_sys::Blob,
    owner: Option<String>,
}

thread_local! {
    /// The uploads the session's end refused, to go once the person signs in again (`signed_in_again`).
    static AFTER_SIGN_IN: RefCell<Vec<AfterSignIn>> = const { RefCell::new(Vec::new()) };
}

/// Holds an upload the session's end refused until its owner (who started it, in its workspace: `owner`) signs in
/// again (`ended`: the session it was sent under is the current one), or sends it again at once if they signed in
/// again meanwhile. Signed in again as someone else, or in another workspace, it is not sent: it waits for its owner,
/// its bytes on this device.
fn after_sign_in(store: Store, key: DraftKey, upload: Upload, blob: web_sys::Blob, ended: bool, owner: Option<String>) {
    if !ended && owner.is_some() && owner == crate::keep::owner() {
        upload_into(store, key, upload, blob, false);
        return;
    }
    AFTER_SIGN_IN.with(|waiting| waiting.borrow_mut().push(AfterSignIn { key, upload, blob, owner }));
}

/// Someone signed in again on this page: the uploads the session's end refused go again, those still wanted (their
/// file still in its message box, or in a message on its way), if it is the same person in the same workspace.
/// Another's stay on this device, with their drafts, for when they sign in again.
pub fn signed_in_again(store: Store) {
    let waiting = AFTER_SIGN_IN.with(|waiting| std::mem::take(&mut *waiting.borrow_mut()));
    let owner = crate::keep::owner();
    for AfterSignIn { key, upload, blob, owner: whose } in waiting {
        if whose.is_none() || whose != owner {
            continue;
        }
        if wanted(store, key, &upload.key) {
            upload_into(store, key, upload, blob, false);
        } else {
            crate::keep::forget_upload(&upload.key);
            if let Some(url) = PREVIEWS.with(|p| p.borrow_mut().remove(&upload.key)) {
                let _ = web_sys::Url::revoke_object_url(&url);
            }
        }
    }
}

/// How long a voice message in a message box waits for its transcript at most (the server makes it as it is uploaded:
/// a long one, or one behind others on the card, can take minutes), and how often it asks, in milliseconds: often at
/// first, then less.
const TRANSCRIPT_WAIT_MS: u32 = 30 * 60_000;
const TRANSCRIPT_EVERY_MS: u32 = 2_000;
const TRANSCRIPT_LATER_EVERY_MS: u32 = 5_000;
const TRANSCRIPT_SOON_MS: u32 = 120_000;

/// Asks for the transcript of the voice message `id` in a place's draft until it is made, then gives it to its chip
/// (shown in its preview, where it may then be corrected) and to the draft: as long as it is still there.
async fn await_transcript(store: Store, key: DraftKey, id: Id) {
    let mut waited = 0;
    while waited < TRANSCRIPT_WAIT_MS {
        let every = if waited < TRANSCRIPT_SOON_MS { TRANSCRIPT_EVERY_MS } else { TRANSCRIPT_LATER_EVERY_MS };
        TimeoutFuture::new(every).await;
        waited += every;
        let held = store.draft(key).files.iter().any(|f| matches!(f, DraftFile::Uploaded(a) if a.id == id));
        if !held && prompt_of(key).is_none_or(|prompt| !content(&prompt).files.iter().any(|f| f.id == Some(id))) {
            return;
        }
        let Ok(attachment) = api::get::<Attachment>(&format!("/api/attachments/{id}")).await else { continue };
        if attachment.transcript.is_none() {
            continue;
        }
        match prompt_of(key) {
            Some(prompt) => {
                let file = FileRef::of(&attachment);
                call(&prompt, "updateFile", &[JsValue::from_str(&file.key), to_js(&file)]);
                keep_content(store, key, &content(&prompt));
            }
            None => store.update_draft(key, |d| {
                for file in &mut d.files {
                    if let DraftFile::Uploaded(a) = file
                        && a.id == id
                    {
                        a.transcript = attachment.transcript.clone();
                    }
                }
            }),
        }
        return;
    }
}

/// A transcript corrected in a place's message box (in its voice message's menu): its voice message's element there
/// shows it, and its draft keeps it.
pub fn transcript_corrected(store: Store, key: DraftKey, attachment: &Attachment) {
    match prompt_of(key) {
        Some(prompt) => {
            let file = FileRef::of(attachment);
            call(&prompt, "updateFile", &[JsValue::from_str(&file.key), to_js(&file)]);
            keep_content(store, key, &content(&prompt));
        }
        None => store.update_draft(key, |d| {
            for file in &mut d.files {
                if let DraftFile::Uploaded(a) = file
                    && a.id == attachment.id
                {
                    a.transcript.clone_from(&attachment.transcript);
                }
            }
        }),
    }
}

/// Keeps a voice recording in a place's draft, as a file uploading into it (sent with the message, as a voice message).
pub fn keep_clip(store: Store, key: DraftKey, blob: web_sys::Blob, ms: i64, live: Option<String>) {
    let mime = blob.type_();
    #[allow(clippy::cast_possible_truncation)]
    let size = blob.size() as i64;
    let upload = Upload { key: new_key(), name: voice_name(&mime).to_owned(), mime, size, voice_ms: Some(ms), live };
    upload_into(store, key, upload, blob, true);
}

/// Adds an uploaded file to a place's draft, in the message box open if one is.
fn add_file(store: Store, key: DraftKey, attachment: Attachment) {
    match prompt_of(key) {
        Some(prompt) => {
            call(&prompt, "insertFile", &[to_js(&FileRef::of(&attachment))]);
            keep_content(store, key, &content(&prompt));
        }
        None => store.update_draft(key, |d| {
            d.text.push(OBJECT);
            d.files.push(DraftFile::Uploaded(attachment));
        }),
    }
}

/// What could not be sent comes back to its place: into its message box if that is empty, else before what has been
/// written there since (in the draft, if no message box is open there).
fn restore(store: Store, key: DraftKey, written: Content) {
    if written.is_empty() {
        return;
    }
    match prompt_of(key) {
        Some(prompt) => {
            let now = content(&prompt);
            let merged = if now.is_empty() {
                written
            } else {
                let mut files = written.files;
                files.extend(now.files);
                Content { text: format!("{}\n{}", written.text, now.text), files, voice_at: None }
            };
            call(&prompt, "setContent", &[to_js(&merged)]);
            keep_content(store, key, &merged);
        }
        None => {
            let sent = written.draft();
            store.update_draft(key, |d| *d = crate::keep::put_before(sent, std::mem::take(d)));
        }
    }
}

/// The owner of a message (who sent it, `keep::owner`), if they are no longer the one signed in, in the same
/// workspace: what they sent is then theirs alone, never to go into the drafts, or to the server, of whoever is signed
/// in now.
fn gone(owner: Option<&String>) -> Option<&str> {
    owner.filter(|owner| crate::keep::owner().as_ref() != Some(*owner)).map(String::as_str)
}

/// A voice message (and what was written beside it, `written`) that could not be sent before its owner (`owner`) was
/// no longer the one signed in: kept on this device for them, before their draft of its place in its workspace, the
/// recording as the file it was uploaded as (`voice`), else as its bytes, uploaded when Polybius next opens for them
/// there. Its pieces are then forgotten, so it does not come back twice.
fn keep_voice_for(owner: &str, key: DraftKey, written: &Content, voice: Option<Attachment>, recorded: Recorded) {
    let Recorded { blob, ms, pieces } = recorded;
    let mut draft = written.draft();
    draft.text.push(OBJECT);
    match voice {
        Some(voice) => draft.files.push(DraftFile::Uploaded(voice)),
        None => {
            let mime = blob.type_();
            #[allow(clippy::cast_possible_truncation)]
            let size = blob.size() as i64;
            let name = voice_name(&mime).to_owned();
            let upload = Upload { key: new_key(), name, mime, size, voice_ms: Some(ms), live: Some(pieces.live_key()) };
            crate::keep::keep_upload_for(owner, &upload.key, &blob);
            draft.files.push(DraftFile::Uploading(upload));
        }
    }
    crate::keep::keep_for(owner, key, &draft);
    pieces.forget_of(owner);
}

/// A recording stopped to be sent: its bytes, its length in milliseconds, and its pieces kept on this device.
struct Recorded {
    blob: web_sys::Blob,
    ms: i64,
    pieces: crate::attachments::Pieces,
}

/// At the start, after a reload: the uploads the drafts kept on this device hold start again (their bytes kept, else
/// they go), and the recordings left behind become voice messages in their places' drafts, with the words and files
/// they were being sent with.
pub fn resume(store: Store, mut uploads: Vec<(DraftKey, Upload)>) {
    spawn_local(async move {
        // What was on its way when the page went comes back to its box, its files still uploading starting again.
        let recordings = crate::keep::left_recordings().await;
        let mut came_back = false;
        for (key, draft) in crate::keep::left_sending() {
            if store.channel(key.0).is_some() {
                uploads.extend(draft.uploads().cloned().map(|u| (key, u)));
                restore(store, key, content_of(&draft));
                came_back = true;
            }
        }
        if came_back {
            store
                .notice
                .set(Some(tr("A message was still being sent when the page closed. It waits in its message box.").into()));
        }
        for left in &recordings {
            if let Some(with) = left.with.as_ref().filter(|_| store.channel(left.key.0).is_some()) {
                uploads.extend(with.uploads().cloned().map(|u| (left.key, u)));
                restore(store, left.key, content_of(with));
            }
        }
        crate::keep::clean_uploads(uploads.iter().map(|(_, u)| u.key.clone()).collect()).await;
        for (key, upload) in uploads {
            match crate::keep::upload_bytes(&upload.key).await {
                Some(blob) => upload_into(store, key, upload, blob, false),
                None => {
                    settle(store, key, &upload.key, None);
                    store.notice.set(Some(trf(
                        "{name} was still uploading and could not be kept. Attach it again.",
                        &[("name", &upload.name)],
                    )));
                }
            }
        }
        for left in recordings {
            // (A conversation the person left takes its recordings with it.)
            if store.channel(left.key.0).is_some()
                && let Some(blob) = left.blob
            {
                keep_clip(store, left.key, blob, left.ms, Some(left.id.to_string()));
            }
            crate::keep::forget_recording(left.key, left.id);
        }
    });
}

/// The island's module and its `mount`, once it has loaded (it loads beside the app), unless the view waiting for it
/// went meanwhile (`alive`); if it never loads, the person is told.
async fn island(store: Store, alive: impl Fn() -> bool) -> Option<(JsValue, js_sys::Function)> {
    let mut api_object = JsValue::UNDEFINED;
    for _ in 0..200 {
        if !alive() {
            return None;
        }
        api_object = web_sys::window()
            .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusPrompt")).ok())
            .unwrap_or(JsValue::UNDEFINED);
        if api_object.is_object() {
            break;
        }
        TimeoutFuture::new(50).await;
    }
    let mount =
        js_sys::Reflect::get(&api_object, &JsValue::from_str("mount")).ok().and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if mount.is_none() && alive() {
        store.notice.set(Some(tr("The message box could not load. Reload the page.").into()));
    }
    Some((api_object, mount?))
}

/// A message being edited, in a message box of its own: its text written live as a new one is, its files where they
/// sit as chips (moved, or taken out like characters: a file taken out shows after the text), the parties an `@`
/// offers, and no attach or record button: its send button saves, as Enter does on a computer, and Escape cancels.
/// `body` is the text with its marks, `files` the message's attachments; `changed` hears the text (with its marks) at
/// each change, `save` gets it to save, `cancel` hears Escape.
pub fn edit_box(
    store: Store,
    channel_id: Id,
    body: &str,
    files: &[Attachment],
    changed: impl Fn(String) + 'static,
    save: impl Fn(String) + 'static,
    cancel: impl Fn() + 'static,
) -> View {
    let host = create_node_ref();
    let handle = create_signal(None::<JsValue>);
    // (The island calls back from outside the app's reactive context: each callback runs in this box's own scope.)
    let scope = use_current_scope();
    let initial = Content::of_message(body, files);
    let callbacks = std::rc::Rc::new((changed, save, cancel));
    let player = use_context::<crate::player::Player>();
    on_mount(move || {
        let Some(element) = host.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        spawn_local(async move {
            let Some((api_object, mount)) = island(store, move || handle.is_alive()).await else { return };
            let options = js_sys::Object::new();
            let set = |name: &str, value: &JsValue| {
                let _ = js_sys::Reflect::set(&options, &JsValue::from_str(name), value);
            };
            set("placeholder", &JsValue::from_str(tr("Edit the message…")));
            set("tools", &JsValue::FALSE);
            // Saving, not sending: a check in place of the arrow (on a phone, Enter goes to a new line and this saves).
            set("submitIcon", &JsValue::from_str("check"));
            set("labels", &to_js(&serde_json::json!({ "send": tr("Save"), "parties": tr("Parties to mention") })));
            set("initial", &to_js(&initial));
            let on_change = {
                let callbacks = callbacks.clone();
                let held = std::cell::RefCell::new(initial.file_ids());
                Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    in_box(scope, handle, || {
                        let content = from_js::<Content>(&value).unwrap_or_default();
                        stop_taken_out(player, &held, &content);
                        (callbacks.0)(content.marked());
                    });
                })
            };
            // (Saving and cancelling close the box: after the island's event, not in it.)
            let on_submit = {
                let callbacks = callbacks.clone();
                Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    let body = from_js::<Content>(&value).unwrap_or_default().marked();
                    let callbacks = callbacks.clone();
                    spawn_local(async move { in_box(scope, handle, || (callbacks.1)(body)) });
                })
            };
            let on_escape = Closure::<dyn FnMut()>::new(move || {
                let callbacks = callbacks.clone();
                spawn_local(async move { in_box(scope, handle, || (callbacks.2)()) });
            });
            let on_play = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                in_box(scope, handle, || play_in_box(player, channel_id, store.me_id(), &value));
            });
            let on_speed = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if let Some(id) = from_js::<FileRef>(&value).and_then(|f| f.id) {
                    in_box(scope, handle, || {
                        player.next_speed(id);
                    });
                }
            });
            let on_seek = Closure::<dyn FnMut(JsValue, f64)>::new(move |value: JsValue, fraction: f64| {
                let Some(file) = from_js::<FileRef>(&value) else { return };
                if let (Some(id), Some(ms)) = (file.id, file.voice_ms) {
                    #[allow(clippy::cast_precision_loss)]
                    in_box(scope, handle, || player.seek(id, fraction.clamp(0.0, 1.0) * ms as f64 / 1000.0));
                }
            });
            set("onChange", &on_change.into_js_value());
            set("onSubmit", &on_submit.into_js_value());
            set("onEscape", &on_escape.into_js_value());
            set("onPlay", &on_play.into_js_value());
            set("onSpeed", &on_speed.into_js_value());
            set("onSeek", &on_seek.into_js_value());
            match mount.call2(&api_object, &element, &options) {
                Ok(prompt) if handle.is_alive() => {
                    call(&prompt, "setParties", &[to_js(&parties(store, channel_id))]);
                    call(&prompt, "focus", &[]);
                    handle.set(Some(prompt));
                }
                Ok(prompt) => {
                    call(&prompt, "destroy", &[]);
                }
                Err(_) => store.notice.set(Some(tr("The message box could not load. Reload the page.").into())),
            }
        });
    });
    on_cleanup(move || {
        if let Some(prompt) = handle.get_clone_untracked() {
            call(&prompt, "destroy", &[]);
        }
    });
    // (In the message's own type size.)
    view! { div(r#ref=host, class="prompt-host text-[15px]") }
}

/// What the island calls back with (a JavaScript event, outside the app's reactive context) runs in the box's own
/// `scope`, as an event of the app's would: what it calls may use what needs one (`untrack`, a context, a new signal),
/// which would otherwise stop the app ("no root found"). Nothing runs once the box is gone (its `handle` with it).
fn in_box(scope: NodeHandle, handle: Signal<Option<JsValue>>, f: impl FnOnce()) {
    if handle.is_alive() {
        scope.run_in(f);
    }
}

/// A message box's content changed: a voice message taken out of it (deleted, cut, undone, however) stops at once if it
/// plays or is paused (`held`: the files the box held before, uploaded; sending empties the box without a change, so
/// one sent plays on).
fn stop_taken_out(player: crate::player::Player, held: &std::cell::RefCell<Vec<Id>>, content: &Content) {
    let now = content.file_ids();
    for gone in held.replace(now.clone()).into_iter().filter(|id| !now.contains(id)) {
        player.let_go(gone);
    }
}

/// A voice message's chip pressed in a message box (`value`, its file as the island describes it): it plays, or pauses,
/// in the one player, once it is uploaded (`channel` and `author`: where it is written, and by whom, the person signed
/// in: with no one signed in, nothing plays).
fn play_in_box(player: crate::player::Player, channel: Id, author: Option<Id>, value: &JsValue) {
    let (Some(author), Some(file)) = (author, from_js::<FileRef>(value)) else { return };
    if let (Some(attachment), Some(ms)) = (file.id, file.voice_ms) {
        player.toggle(crate::player::Loaded { attachment, channel, author }, ms);
    }
}

/// How long the server has to answer a message, in milliseconds: a connection that died (a phone waking up) would
/// otherwise hold it for as long as the browser cares to.
const POST_WAIT_MS: u32 = 30_000;

/// How long a message whose answer was lost waits before it is sent again, once, with its sending key (milliseconds).
const RESEND_AFTER_MS: u32 = 2_000;

/// What a message on its way is: its place, its text and its files.
type Sending = (DraftKey, String, Vec<Id>);

thread_local! {
    /// The sending key of each message not known to have arrived, by what it is (its place, text and files): sent again
    /// (by itself, or by its writer once it came back to the box), it keeps its key, and the server posts it once.
    static SEND_KEYS: std::cell::RefCell<std::collections::HashMap<Sending, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// One's own message arrived in a place, live: the sending keys kept there are done with (a message whose answer was
/// lost, and that was posted, arrived before it).
pub fn forget_send_keys(place: DraftKey) {
    SEND_KEYS.with_borrow_mut(|keys| keys.retain(|(at, _, _), _| *at != place));
}

/// A new sending key: unlikely ever to be another's.
fn new_send_key() -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (now, random) = (js_sys::Date::now() as u64, (js_sys::Math::random() * 9_007_199_254_740_991.0) as u64);
    format!("{now:x}-{random:x}")
}

/// Posts a message (text, attachments, or both), on its way as `leaving` (see `sending`), and shows it at once. With its
/// sending key: an answer lost, it is sent again once; still lost, and not seen arriving live, its key is kept for when
/// it is sent again from the box.
async fn post(
    store: Store,
    channel_id: Id,
    thread_root: Option<Id>,
    body: String,
    attachments: Vec<Id>,
    leaving: &str,
) -> api::ApiResult<()> {
    let what = ((channel_id, thread_root), body.clone(), attachments.clone());
    let key = SEND_KEYS.with_borrow_mut(|keys| keys.entry(what.clone()).or_insert_with(new_send_key).clone());
    let form = NewMessage { body, thread_root, attachments, anchor: None };
    let path = format!("/api/channels/{channel_id}/messages");
    let mut sent = api::post_keyed_within::<Message>(&path, &form, POST_WAIT_MS, &key).await;
    if sent.as_ref().is_err_and(api::ApiError::unanswered) {
        gloo_timers::future::TimeoutFuture::new(RESEND_AFTER_MS).await;
        sent = api::post_keyed_within::<Message>(&path, &form, POST_WAIT_MS, &key).await;
    }
    // (Answered, posted or refused, or seen arriving live: its key is done with, so the same words sent later are
    // another message.)
    if !sent.as_ref().is_err_and(api::ApiError::unanswered) || crate::sending::arrived(store, leaving) {
        SEND_KEYS.with_borrow_mut(|keys| keys.remove(&what));
    }
    let message = sent?;
    // The live event brings it too; showing it now, in the pane of its place, covers a live connection that is down.
    // (A conversation shown from further back goes back to its latest, which holds it: put after what shows, it would
    // leave out what came between.)
    for pane in store.showing(&message) {
        if !pane.in_thread && pane.more_after.get_untracked() {
            store.back_to_latest();
            continue;
        }
        pane.messages.update(|list| {
            if !list.iter().any(|m| m.id == message.id) {
                list.push(message.clone());
            }
        });
    }
    Ok(())
}

/// What a message on its way holds once it may go (`written`, with its files now in), and whether a file of it was lost
/// (its upload's failure was said).
async fn when_ready(store: Store, written: &Content, leaving: &str) -> (Content, bool) {
    let (draft, lost) = crate::sending::turn(store, leaving).await;
    let mut content = content_of(&draft);
    content.voice_at = written.voice_at;
    (content, lost)
}

/// Sends a message that left its box, once its files are in; if it cannot go, what was written comes back to the box,
/// before whatever has been written since.
///
/// When its owner (who sent it) is no longer the one signed in, in its workspace, it neither goes to the server nor
/// comes back to whoever's box is open now: it stays kept on this device for them (`sending::leave`).
async fn deliver(store: Store, key: DraftKey, written: Content, leaving: String) {
    let owner = crate::keep::owner();
    let (written, lost) = when_ready(store, &written, &leaving).await;
    if gone(owner.as_ref()).is_some() {
        crate::sending::leave(store, &leaving);
        return;
    }
    if lost {
        restore(store, key, written);
        crate::sending::end(store, &leaving);
        return;
    }
    let body = written.marked();
    let attachments: Vec<Id> = written.files.iter().filter_map(|f| f.id).collect();
    crate::sending::posting(store, &leaving, &body);
    let result = post(store, key.0, key.1, body, attachments, &leaving).await;
    if let Err(e) = result
        && !crate::sending::arrived(store, &leaving)
    {
        if gone(owner.as_ref()).is_some() {
            crate::sending::leave(store, &leaving);
            return;
        }
        restore(store, key, written);
        store.fail(e);
    }
    crate::sending::end(store, &leaving);
}

/// Whether text holds at least one real visible character (never empty, only spaces, zero-width anchors, or file
/// placeholders) before asking the server for suggested words.
fn has_suggestible_text(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && !matches!(c, '\u{fffc}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'))
}

/// A filename for an attached or pasted file: keeps a non-empty name as given, or synthesizes a clean fallback from its
/// MIME type when a browser clipboard image carries no filename.
fn pasted_or_file_name(name: &str, mime: &str) -> String {
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let ext = match mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        "audio/webm" => "webm",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => "bin",
    };
    let kind = if mime.starts_with("image/") { "image" } else { "file" };
    format!("{kind}.{ext}")
}

/// The composer of a conversation (or of a thread in it, with `thread_root`).
pub fn composer(store: Store, channel_id: Id, thread_root: Option<Id>, placeholder: String) -> View {
    let key: DraftKey = (channel_id, thread_root);
    let host = create_node_ref();
    let picker = create_node_ref();
    let handle = create_signal(None::<JsValue>);
    // (The island calls back from outside the app's reactive context: each callback runs in this box's own scope.)
    let scope = use_current_scope();
    // (The page's one: a recording goes on while the person looks elsewhere, and shows here again when they come back.)
    let recorder = use_context::<Recorder>();
    let player = use_context::<crate::player::Player>();
    // Keeps the draft as the prompt changes (the server hears of it, and reads typing from it).
    let keep = move |content: &Content| keep_content(store, key, content);

    // Uploads a file into the prompt: its miniature shows at once, and becomes the uploaded file when it is in (in the
    // draft, if the composer is gone by then).
    let upload = move |file: web_sys::File| {
        #[allow(clippy::cast_possible_truncation)]
        let attach = move |blob: web_sys::Blob, name: String, mime: String| {
            let name = pasted_or_file_name(&name, &mime);
            let upload = Upload { key: new_key(), name, mime, size: blob.size() as i64, voice_ms: None, live: None };
            upload_into(store, key, upload, blob, true);
        };
        // A picture not every browser shows (a HEIC from an iPhone) is made into one that every browser shows first.
        if crate::pictures::converted_type(&file.name(), &file.type_()).is_some() {
            spawn_local(async move {
                // (Into the place's draft even if its box has gone meanwhile.)
                let (blob, name, mime) = crate::pictures::displayable(file).await;
                attach(blob, name, mime);
            });
        } else {
            let (name, mime) = (file.name(), file.type_());
            attach(file.into(), name, mime);
        }
    };

    // Sends what the prompt holds: it empties at once and the message shows in the conversation, on its way
    // (`sending.rs`), so the next one can be written meanwhile, whatever is still uploading; if sending fails, what was
    // written comes back (into the prompt if it is still empty, else into the draft). With a voice message recording,
    // they go together: the recording stops, and the message leaves once it is uploaded.
    let send = move |written: Content| {
        let with_voice = recorder.started_in(key);
        if written.is_empty() && !with_voice {
            return;
        }
        if let Some(prompt) = handle.get_clone_untracked() {
            call(&prompt, "clear", &[]);
        }
        store.update_draft(key, |d| {
            d.text.clear();
            d.files.clear();
        });
        // The live draft goes at once, before the message it becomes.
        crate::drafts::flush(key);
        let leaving = crate::sending::begin(store, key, written.draft(), with_voice.then(|| recorded_ms(recorder)));
        if with_voice {
            // (Kept with the recording's pieces on this device until it is sent: a reload brings them back with it.)
            recorder.send_with(key, &written.draft());
            WITH_VOICE.with_borrow_mut(|w| w.insert(key, (written, leaving)));
            recorder.stop(false);
            return;
        }
        spawn_local(deliver(store, key, written, leaving));
    };

    // The record button starts a recording; while one runs, the recording's pill in its place ends it, and it goes into
    // the text where the caret is, as its own pill (several in a message, among words and files).
    // A recording sent goes in a message of its own, or with what was written beside it (`send`); if it cannot (the
    // server restarting), or if the composer goes away first, it waits in the draft, to be sent with it.
    let record = move || {
        if let Some(place) = untrack(|| recorder.recording_in()) {
            if place == key {
                recorder.keep();
            } else {
                // (One recording at a time: the one under way elsewhere is stopped there.)
                let name = store.channel(place.0).map(|c| store.title(&c)).unwrap_or_default();
                let said = if place.1.is_some() {
                    trf("A voice message is being recorded in a thread of {place}. Stop it there first.", &[("place", &name)])
                } else {
                    trf("A voice message is being recorded in {place}. Stop it there first.", &[("place", &name)])
                };
                store.notice.set(Some(said));
            }
            return;
        }
        recorder.start(store, key, move |blob, ms, send, pieces| {
            if !send {
                keep_clip(store, key, blob, ms, Some(pieces.live_key()));
                pieces.forget();
                return;
            }
            let (written, leaving) = WITH_VOICE
                .with_borrow_mut(|w| w.remove(&key))
                .unwrap_or_else(|| (Content::default(), crate::sending::begin(store, key, Draft::default(), Some(ms))));
            // (Whose it is: the person, in the workspace, signed in as it is sent.)
            let owner = crate::keep::owner();
            spawn_local(async move {
                let waits = if written.is_empty() {
                    tr("The voice message could not be sent. It waits in the message box: send it again.")
                } else {
                    tr("The message could not be sent. It waits in the message box: send it again.")
                };
                let uploaded = api::upload(&blob, voice_name(&blob.type_()), Some(ms), Some(&pieces.live_key())).await;
                // (The files sent with it may still be uploading, and what was sent before it goes first.)
                let (written, lost) = when_ready(store, &written, &leaving).await;
                // Someone else signed in meanwhile, or the same person in another workspace: it is kept for its owner.
                if let Some(owner) = gone(owner.as_ref()) {
                    keep_voice_for(owner, key, &written, uploaded.ok(), Recorded { blob, ms, pieces });
                    crate::sending::end(store, &leaving);
                    return;
                }
                match uploaded {
                    Ok(voice) if lost => {
                        restore(store, key, written);
                        add_file(store, key, voice);
                    }
                    Ok(voice) => {
                        let files: Vec<Id> = written.files.iter().filter_map(|f| f.id).collect();
                        // (Where it was recording in the text, there it goes.)
                        let body = written.with_voice(&voice).marked();
                        let attachments = std::iter::once(voice.id).chain(files).collect();
                        crate::sending::posting(store, &leaving, &body);
                        let result = post(store, channel_id, thread_root, body, attachments, &leaving).await;
                        if let Err(e) = result
                            && !crate::sending::arrived(store, &leaving)
                        {
                            if let Some(owner) = gone(owner.as_ref()) {
                                keep_voice_for(owner, key, &written, Some(voice), Recorded { blob, ms, pieces });
                                crate::sending::end(store, &leaving);
                                return;
                            }
                            restore(store, key, written);
                            add_file(store, key, voice);
                            if e.ends_session() { store.fail(e) } else { store.notice.set(Some(waits.into())) }
                        }
                    }
                    Err(e) => {
                        restore(store, key, written);
                        keep_clip(store, key, blob, ms, Some(pieces.live_key()));
                        if e.ends_session() { store.fail(e) } else { store.notice.set(Some(waits.into())) }
                    }
                }
                crate::sending::end(store, &leaving);
                pieces.forget();
            });
        });
    };

    let open_picker = move || {
        if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            input.click();
        }
    };
    let on_picked = move |e: web_sys::Event| {
        let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        if let Some(files) = input.files() {
            for index in 0..files.length() {
                if let Some(file) = files.get(index) {
                    upload(file);
                }
            }
        }
        input.set_value("");
    };

    // Mounts the island once the view is in the page (and the island's module has loaded: it loads beside the app).
    on_mount(move || {
        let Some(element) = host.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        let placeholder = placeholder.clone();
        spawn_local(async move {
            let Some((api_object, mount)) = island(store, move || handle.is_alive()).await else { return };
            let draft = store.draft(key);
            let options = js_sys::Object::new();
            let set = |name: &str, value: &JsValue| {
                let _ = js_sys::Reflect::set(&options, &JsValue::from_str(name), value);
            };
            set("placeholder", &JsValue::from_str(&placeholder));
            set("look", &JsValue::from_str("bubble"));
            let (system, record_key) = (crate::record_key::System::here(), crate::record_key::current());
            set(
                "labels",
                &to_js(&serde_json::json!({
                    "attach": tr("Attach a file"), "record": tr("Record a voice message"),
                    "recording": tr("Recording {time}"), "send": tr("Send"), "pause": tr("Pause"), "resume": tr("Resume"),
                    "parties": tr("Parties to mention"),
                    "recordKey": record_key.start_hint(system), "stopKey": record_key.stop_hint(system)
                })),
            );
            let first = content_of(&draft);
            set("initial", &to_js(&first));
            // The callbacks belong to the island from now on (it drops them with the prompt); each checks that this
            // composer is still alive.
            let on_submit = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                in_box(scope, handle, || send(from_js(&value).unwrap_or_default()));
            });
            let held = std::cell::RefCell::new(first.file_ids());
            let on_change = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                in_box(scope, handle, || {
                    let content = from_js(&value).unwrap_or_default();
                    stop_taken_out(player, &held, &content);
                    keep(&content);
                });
            });
            let on_attach = Closure::<dyn FnMut()>::new(move || {
                in_box(scope, handle, open_picker);
            });
            let on_files = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                in_box(scope, handle, || {
                    for file in js_sys::Array::from(&value).iter() {
                        if let Ok(file) = file.dyn_into::<web_sys::File>() {
                            upload(file);
                        }
                    }
                });
            });
            let on_record = Closure::<dyn FnMut()>::new(move || {
                in_box(scope, handle, record);
            });
            let on_play = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                in_box(scope, handle, || play_in_box(player, channel_id, store.me_id(), &value));
            });
            let on_speed = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if let Some(id) = from_js::<FileRef>(&value).and_then(|f| f.id) {
                    in_box(scope, handle, || {
                        player.next_speed(id);
                    });
                }
            });
            let on_seek = Closure::<dyn FnMut(JsValue, f64)>::new(move |value: JsValue, fraction: f64| {
                let Some(file) = from_js::<FileRef>(&value) else { return };
                if let (Some(id), Some(ms)) = (file.id, file.voice_ms) {
                    #[allow(clippy::cast_precision_loss)]
                    in_box(scope, handle, || player.seek(id, fraction.clamp(0.0, 1.0) * ms as f64 / 1000.0));
                }
            });
            // A voice message's transcript corrected before it is sent (typed into, in its menu): saved, then shown
            // in the box and kept in its draft.
            let on_correct = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let Some(file) = from_js::<FileRef>(&value) else { return };
                let Some(id) = file.id else { return };
                let form = polybius_protocol::EditTranscript { transcript: file.transcript.unwrap_or_default() };
                spawn_local(async move {
                    match api::patch::<Attachment>(&format!("/api/attachments/{id}"), &form).await {
                        Ok(attachment) => in_box(scope, handle, || transcript_corrected(store, key, &attachment)),
                        Err(e) => store.fail(e),
                    }
                });
            });
            // The recording's × in the box throws it away.
            let on_discard = Closure::<dyn FnMut()>::new(move || {
                in_box(scope, handle, || {
                    if untrack(|| recorder.busy_in(key)) {
                        recorder.stop(true);
                    }
                });
            });
            set("onSubmit", &on_submit.into_js_value());
            set("onChange", &on_change.into_js_value());
            set("onAttach", &on_attach.into_js_value());
            set("onFiles", &on_files.into_js_value());
            set("onRecord", &on_record.into_js_value());
            set("onPlay", &on_play.into_js_value());
            set("onSpeed", &on_speed.into_js_value());
            set("onSeek", &on_seek.into_js_value());
            set("onDiscard", &on_discard.into_js_value());
            // The box asks how the message goes on (suggestions on): the server's words, given back for that text.
            let on_suggest = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let Some(text) = value.as_string() else { return };
                if !has_suggestible_text(&text) {
                    return;
                }
                let form = polybius_protocol::SuggestFor { thread_root, text: text.clone() };
                spawn_local(async move {
                    let path = format!("/api/channels/{channel_id}/suggest");
                    let Ok(suggestion) = api::post::<polybius_protocol::Suggestion>(&path, &form).await else { return };
                    if suggestion.choices.is_empty() || !handle.is_alive() {
                        return;
                    }
                    if let Some(prompt) = handle.get_clone_untracked() {
                        call(&prompt, "offerSuggestion", &[JsValue::from_str(&text), to_js(&suggestion.choices)]);
                    }
                });
            });
            // Its suggested words come and go: what stands above the box makes room for them.
            let on_pills = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if value.as_bool() == Some(true) {
                    store.pills_in.set(Some(key));
                } else if store.pills_in.get_untracked() == Some(key) {
                    store.pills_in.set(None);
                }
            });
            set("onCorrect", &on_correct.into_js_value());
            set("onSuggest", &on_suggest.into_js_value());
            set("onPills", &on_pills.into_js_value());
            match mount.call2(&api_object, &element, &options) {
                Ok(prompt) if handle.is_alive() => {
                    PROMPTS.with(|p| p.borrow_mut().insert(key, prompt.clone()));
                    let by_key: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || in_box(scope, handle, record));
                    RECORDS.with(|r| r.borrow_mut().insert(key, by_key));
                    handle.set(Some(prompt));
                }
                Ok(prompt) => {
                    call(&prompt, "destroy", &[]);
                }
                Err(_) => store.notice.set(Some(tr("The message box could not load. Reload the page.").into())),
            }
        });
    });
    on_cleanup(move || {
        if store.pills_in.get_untracked() == Some(key) {
            store.pills_in.set(None);
        }
        if let Some(prompt) = handle.get_clone_untracked() {
            PROMPTS.with(|p| {
                let mut prompts = p.borrow_mut();
                if prompts.get(&key).is_some_and(|open| js_sys::Object::is(open, &prompt)) {
                    prompts.remove(&key);
                    RECORDS.with(|r| r.borrow_mut().remove(&key));
                }
            });
            call(&prompt, "destroy", &[]);
        }
        // (A file still uploading goes on, and says when it is in; a recording too, the page's: `App`.)
    });

    // What reaches the draft from elsewhere shows here: a message whose sending failed after this composer was closed
    // and opened again (into an empty prompt), or a file added meanwhile (to what is written).
    let stored = create_selector(move || {
        store.drafts.with(|d| {
            d.get(&key).map(|d| (d.text.clone(), d.files.iter().map(FileRef::of_file).map(|f| f.key).collect::<Vec<_>>()))
        })
    });
    create_effect(move || {
        let Some((text, _)) = stored.get_clone() else { return };
        let Some(prompt) = handle.get_clone() else { return };
        let shown = content(&prompt);
        let draft = store.draft(key);
        // (Only a box holding nothing at all: a space typed, or a recording under way, is something.)
        if shown.text.is_empty() && shown.files.is_empty() && shown.voice_at.is_none() {
            if !text.is_empty() || !draft.files.is_empty() {
                call(&prompt, "setContent", &[to_js(&content_of(&draft))]);
            }
            return;
        }
        for file in draft.files.iter().filter(|f| !shown.files.iter().any(|s| s.shows(f))) {
            call(&prompt, "insertFile", &[to_js(&FileRef::of_file(file))]);
        }
    });

    // What the person wrote in this place on another device shows here as it is there (`drafts::take_own`, which
    // leaves alone a box the person is writing in).
    let elsewhere = create_selector(move || store.drafts_elsewhere.with(|all| all.get(&key).copied()));
    create_effect(move || {
        if elsewhere.get().is_none() {
            return;
        }
        let Some(prompt) = handle.get_clone() else { return };
        let draft = store.draft(key);
        call(&prompt, "setContent", &[to_js(&content_of(&draft))]);
    });

    // Suggestions as one writes, unless the person turned them off.
    create_effect(move || {
        let on = !store.suggestions_off.get();
        if let Some(prompt) = handle.get_clone() {
            call(&prompt, "setSuggesting", &[JsValue::from_bool(on)]);
        }
    });

    // The parties an `@` offers follow the conversation's members and their profiles.
    let offered = create_selector(move || parties(store, channel_id));
    create_effect(move || {
        let list = offered.get_clone();
        if let Some(prompt) = handle.get_clone() {
            call(&prompt, "setParties", &[to_js(&list)]);
        }
    });

    // (The conversation's members hear while a voice message is recorded here, wherever the person is: `App`.)

    // The recording's pill shows its state: a recording here, under way or back to (it went on meanwhile).
    // One recorded on another device of the person's shows here too, its time running as there (`elsewhere`: the
    // microphone is red only there, and the recording is stopped only there).
    let elsewhere_recording = create_selector(move || store.recordings_elsewhere.with(|all| all.get(&key).cloned()));
    let tick = create_signal(0u32);
    let ticker = Rc::new(RefCell::new(None::<gloo_timers::callback::Interval>));
    {
        let ticker = ticker.clone();
        create_effect(move || {
            let running = elsewhere_recording.with(|r| r.as_ref().is_some_and(|r| r.held_ms.is_none()));
            *ticker.borrow_mut() = running.then(|| gloo_timers::callback::Interval::new(250, move || tick.update(|t| *t = t.wrapping_add(1))));
        });
    }
    on_cleanup(move || drop(ticker.borrow_mut().take()));
    create_effect(move || {
        let here = recorder.busy_in(key);
        let (state, label) = if here {
            ("recording", recorder.elapsed_text())
        } else if let Some(there) = elsewhere_recording.get_clone() {
            tick.track();
            ("elsewhere", elsewhere_time(&there, js_sys::Date::now()))
        } else {
            ("idle", String::new())
        };
        if let Some(prompt) = handle.get_clone() {
            call(&prompt, "setRecording", &[to_js(&serde_json::json!({ "state": state, "label": label }))]);
        }
    });

    // While a voice message records here, what is heard of it so far shows in its transcript's menu, growing as its
    // parts are transcribed on the server (`/api/voice/live/{key}`, asked every two seconds).
    // (So does one recorded on another device of the person's: what is heard of it is theirs to read.)
    let live_key = create_selector(move || {
        recorder
            .live_key_in(key)
            .or_else(|| elsewhere_recording.with(|r| r.as_ref().map(|r| r.live.clone()).filter(|l| !l.is_empty())))
    });
    let live_key_untracked = move || live_key.get_clone_untracked();
    create_effect(move || {
        let Some(live) = live_key.get_clone() else { return };
        spawn_local(async move {
            #[derive(Deserialize)]
            struct Heard {
                text: String,
            }
            let mut said = String::new();
            loop {
                TimeoutFuture::new(2_000).await;
                if !handle.is_alive() || live_key_untracked().as_deref() != Some(live.as_str()) {
                    return;
                }
                let Ok(heard) = api::get::<Heard>(&format!("/api/voice/live/{live}")).await else { continue };
                if heard.text == said || !handle.is_alive() {
                    continue;
                }
                said = heard.text;
                if let Some(prompt) = handle.get_clone_untracked() {
                    call(&prompt, "setRecordingTranscript", &[JsValue::from_str(&said)]);
                }
            }
        });
    });

    // What the others are doing here, when their drafts do not show.
    let here = crate::parties::here(store, channel_id, thread_root);
    // What went wrong here, if anything: a bar over the box, never a message.
    let fault = fault_bar(store, key);

    // No picture, name or role: one knows who is writing.

    view! {
        div(
            class=move || {
                let pills = if store.pills_in.get() == Some(key) { " pills" } else { "" };
                format!("composer-zone{pills} absolute inset-x-0 bottom-0 z-10 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]")
            },
            data-size-var="--composer-height --stage-foot",
            // (In a conversation, on the stage, whose blur over the message box stays whatever shows: a conversation,
            // a profile, the settings, the cards waiting (`--stage-foot`, styles.css). A thread's, outside it, on its
            // own pane.)
            data-size-var-on=".main-area",
        ) {
            div(class="mx-auto w-full max-w-[60rem]") {
                (fault)
                (here)
                div(class="draft-bubble px-1 pt-1") {
                    // (A voice message being recorded shows in the message box, where the caret was: its time and
                    // throw it away; the record button stops it. The box stays, to write beside it; its send sends it
                    // all together.)
                    div(class="min-w-0") {
                        input(r#ref=picker, r#type="file", multiple=true, class="hidden", on:change=on_picked)
                        div(r#ref=host, class="prompt-host", on:focusin=move |_| LAST_FOCUSED.set(Some(key)))
                    }
                }
            }
        }
    }
}

/// A recording's time as another device of the person's shows it, at `now` (milliseconds, this device's clock): from
/// when it would have begun had it never paused, else its length while paused; 0:00 until it has begun.
fn elsewhere_time(shown: &polybius_protocol::RecordingShown, now: f64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let ms = match shown.held_ms {
        _ if shown.live.is_empty() => 0.0,
        Some(held) => held as f64,
        None => (now - shown.from as f64).max(0.0),
    };
    crate::attachments::clock_text(ms / 1000.0)
}

/// What went wrong in the place `key` (an agent's work that failed there, said by Polybius: `faults` on the server), as
/// a bar over its message box with its time, until it is closed (for everyone there) or the agent answers there again.
/// (Over the box's blur past its top edge, as the line saying who is writing.)
fn fault_bar(store: Store, key: DraftKey) -> View {
    let fault =
        create_selector(move || store.faults.with(|f| f.iter().find(|f| (f.channel_id, f.thread_root) == key).cloned()));
    view! {
        (match fault.get_clone() {
            Some(fault) => {
                let said = crate::i18n::notice(&fault.notice);
                let at = crate::time::clock(fault.at);
                view! {
                    div(class="fault-bar over-box spawn relative z-[3] mb-1/2", role="alert") {
                        (icon("danger-triangle", "h-4 w-4 shrink-0"))
                        span(class="min-w-0 flex-1") { (said) }
                        span(class="fault-time") { (at) }
                        button(
                            r#type="button",
                            class="btn btn-icon btn-small fault-close",
                            aria-label=tr("Close"),
                            title=tr("Close"),
                            on:click=move |_| store.close_fault(key),
                        ) { (icon("close-circle", "h-4 w-4")) }
                    }
                }
            }
            None => view! {},
        })
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::marks::mark;

    use super::*;
    use polybius_protocol::testing::f;

    fn file(n: i64, kind: AttachmentKind) -> Attachment {
        Attachment {
            id: f(n),
            name: format!("{n}.png"),
            mime: "image/png".into(),
            size: 1,
            kind,
            duration_ms: (kind == AttachmentKind::Voice).then_some(1_000),
            transcript: None,
        }
    }

    /// The island calls back from a JavaScript event, outside the app's reactive context: what it calls still has the
    /// box's (a context, `untrack`), as the record button needs (it stopped the app, "no root found"); once the box
    /// is gone, nothing runs.
    #[test]
    fn the_island_calls_back_into_the_box_scope() {
        #[derive(Clone)]
        struct Here(u8);
        let mut taken = None;
        let mut scope = None;
        let mut handle = None;
        let root = create_root(|| {
            provide_context(Here(7));
            scope = Some(use_current_scope());
            handle = Some(create_signal(None::<JsValue>));
        });
        let (scope, handle) = (scope.unwrap(), handle.unwrap());
        // (Outside the root now, as a JavaScript event is.)
        in_box(scope, handle, || taken = Some(untrack(|| use_context::<Here>().0)));
        assert_eq!(taken, Some(7));
        root.dispose();
        let mut ran = false;
        in_box(scope, handle, || ran = true);
        assert!(!ran, "nothing runs once the box is gone");
    }

    #[test]
    fn a_message_keeps_its_files_where_they_were_written() {
        let picture = FileRef::of(&file(4, AttachmentKind::Image));
        let voice = FileRef::of(&file(5, AttachmentKind::Voice));
        let written =
            Content { text: " Look at \u{FFFC} and tell me \u{FFFC}\n".into(), files: vec![picture, voice], voice_at: None };
        // (A voice message too, where it was recorded.)
        assert_eq!(written.marked(), format!("Look at {} and tell me {}", mark(f(4)), mark(f(5))));
    }

    #[test]
    fn a_voice_message_sent_while_it_records_goes_where_it_was_recording() {
        let picture = FileRef::of(&file(4, AttachmentKind::Image));
        let voice = file(5, AttachmentKind::Voice);
        // As the box says it: the text without the recording, and where it sits (in characters).
        let written: Content = serde_json::from_str(r#"{"text":"Look é \uFFFC then","files":[],"voiceAt":7}"#)
            .map(|mut c: Content| {
                c.files.push(picture.clone());
                c
            })
            .unwrap();
        assert_eq!(written.voice_at, Some(7));
        let sent = written.with_voice(&voice);
        assert_eq!(sent.marked(), format!("Look é {}{} then", mark(f(5)), mark(f(4))));
        assert_eq!(sent.voice_at, None);
        // After everything written.
        let at_end = Content { text: "Hi \u{FFFC}".into(), files: vec![picture.clone()], voice_at: Some(4) };
        assert_eq!(at_end.with_voice(&voice).marked(), format!("Hi {}{}", mark(f(4)), mark(f(5))));
        // Past the end (the text changed meanwhile), at the end.
        let past = Content { text: "Hi".into(), files: vec![], voice_at: Some(40) };
        assert_eq!(past.with_voice(&voice).marked(), format!("Hi{}", mark(f(5))));
        // At the start.
        let first = Content { text: "Hi".into(), files: vec![], voice_at: Some(0) };
        assert_eq!(first.with_voice(&voice).marked(), format!("{}Hi", mark(f(5))));
        // With no place said (its chip was undone away), not placed: it shows apart, as a voice message does.
        let nowhere = Content { text: "Hi".into(), files: vec![], voice_at: None };
        assert_eq!(nowhere.with_voice(&voice).marked(), "Hi");
        // Kept as a draft, the place goes: a draft holds no recording.
        assert_eq!(written.draft().files.len(), 1);
    }

    #[test]
    fn a_message_edited_shows_its_files_where_they_sit() {
        let files = [file(4, AttachmentKind::Image), file(5, AttachmentKind::Voice), file(6, AttachmentKind::File)];
        let body = format!("{} first, {} then {} and {}", mark(f(6)), mark(f(5)), mark(f(4)), mark(f(9)));
        let content = Content::of_message(&body, &files);
        assert_eq!(content.text, "\u{FFFC} first, \u{FFFC} then \u{FFFC} and ");
        assert_eq!(content.files.iter().map(|f| f.id).collect::<Vec<_>>(), vec![Some(f(6)), Some(f(5)), Some(f(4))]);
        // Saved as it was, its marks come back.
        assert_eq!(content.marked(), format!("{} first, {} then {} and", mark(f(6)), mark(f(5)), mark(f(4))));
    }

    #[test]
    fn empty_whitespace_and_zero_width_text_never_asks_for_suggestions() {
        for blank in ["", " ", "   \t\n\u{00a0}", "\u{200b}", "\u{200b}  ", "\u{fffc}", "\u{fffc} \u{feff}"] {
            assert!(!has_suggestible_text(blank), "unexpectedly suggestible: {blank:?}");
        }
        for real in ["a", " hi", "\u{fffc} look", "@"] {
            assert!(has_suggestible_text(real), "should be suggestible: {real:?}");
        }
    }

    #[test]
    fn pasted_files_without_a_name_get_a_clean_fallback() {
        assert_eq!(pasted_or_file_name("screenshot.png", "image/png"), "screenshot.png");
        assert_eq!(pasted_or_file_name("", "image/png"), "image.png");
        assert_eq!(pasted_or_file_name("   ", "image/jpeg; charset=binary"), "image.jpg");
        assert_eq!(pasted_or_file_name("", "application/pdf"), "file.pdf");
        assert_eq!(pasted_or_file_name("", ""), "file.bin");
    }
}
