//! The composer: an editable bubble, the last of a conversation or a thread, on its background like every message, with
//! its writer's picture and name. In it, the message box (`public/prompt/prompt.js`, a self-contained script, in its
//! bubble look), with Markdown written live and files added inside the text as miniatures, and the voice recorder
//! (paused and resumed as often as needed, then sent or thrown away). Files can be attached and words written while a
//! voice message records or is paused: Send then sends them all as one message. Sending archives the draft in the
//! conversation.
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
//! what the others there are doing when their drafts do not show. On a phone where its person turned Polybius's own
//! keyboard on (`keyboard.rs`), it gives the keyboard the conversation's words and the server's suggestions.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{
    Attachment, AttachmentKind, ChannelKind, Id, Message, NewMessage, User, marks,
    suggest::{SuggestRequest, Suggestions},
};
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::Recorder,
    i18n::{tr, trf},
    store::{Draft, DraftFile, DraftKey, Store, Upload},
    ui::icon,
};

/// Where a file sits in the text.
const OBJECT: char = '\u{FFFC}';
/// The image types shown as pictures (the server's list).
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif"];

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
            url: image.then(|| crate::attachments::file_url(attachment)),
            pending: false,
            voice_ms: if attachment.kind == AttachmentKind::Voice { attachment.duration_ms } else { None },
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
            duration_ms: self.voice_ms,
            transcript: None,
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

/// What the prompt holds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Content {
    text: String,
    files: Vec<FileRef>,
}

impl Content {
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

    /// The text as a message keeps it: a mark where each file sits, never a voice message's (it is the message's voice,
    /// sent with it), each file once.
    fn marked(&self) -> String {
        let ids: Vec<Option<Id>> = self.files.iter().map(|f| f.id.filter(|_| f.voice_ms.is_none())).collect();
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
                    let file = files.iter().find(|a| a.id == id && a.kind != AttachmentKind::Voice);
                    if let Some(file) = file.filter(|_| !shown.iter().any(|f| f.id == Some(id))) {
                        text.push(OBJECT);
                        shown.push(FileRef::of(file));
                    }
                }
            }
        }
        Self { text, files: shown }
    }
}

/// The prompt a draft shows: its text (with a place for each file, added at the end for a draft written before files
/// sat in the text) and its files.
fn content_of(draft: &Draft) -> Content {
    let mut text = draft.text.clone();
    let places = text.chars().filter(|c| *c == OBJECT).count();
    for _ in places..draft.files.len() {
        text.push(OBJECT);
    }
    Content { text, files: draft.files.iter().map(FileRef::of_file).collect() }
}

/// A party the island offers when an `@` starts a word: the handle a mention writes, the name, the role, and the face
/// (the profile picture's address; else an agent's star; else the initials on one of the theme's gradients).
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Party {
    username: String,
    name: String,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
    initials: String,
    tone: i64,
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
            initials: crate::ui::initials(&user.display_name),
            tone: user.id.rem_euclid(3),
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

/// Who may be mentioned in a conversation, the writer left out: those who read it (a channel's members, the people of
/// a direct conversation), and in a channel the agents too, since a mention there brings one in (in a direct
/// conversation between people, an agent can neither read nor answer). It all comes from the workspace the client
/// holds, which lists only the conversations its person is in.
fn parties(store: Store, channel_id: Id) -> Vec<Party> {
    let me = store.me_id();
    let Some((kind, members)) =
        store.channels.with(|cs| cs.iter().find(|c| c.id == channel_id).map(|c| (c.kind, c.members.clone())))
    else {
        return Vec::new();
    };
    store.users.with(|users| {
        users
            .iter()
            .filter(|u| u.id != me && (members.contains(&u.id) || (kind == ChannelKind::Channel && u.is_agent)))
            .map(Party::of)
            .collect()
    })
}

/// How many of a conversation's latest messages its keyboard's suggestions learn from.
const CORPUS_MESSAGES: usize = 400;

/// A message's words for the keyboard's suggestions: its text without its files' marks, and whether it is one's own.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct CorpusItem {
    text: String,
    mine: bool,
}

/// The words around a message box, for its keyboard's suggestions (`public/prompt/keyboard.js`): the latest messages
/// shown (`CORPUS_MESSAGES`), people's only (an agent's long prose and code would crowd out one's own words), one's
/// own marked; and their version, which changes as a message comes, goes or is edited.
fn corpus_of(messages: &[Message], me: Id, is_agent: impl Fn(Id) -> bool) -> (String, Vec<CorpusItem>) {
    let last = messages.last();
    let version = format!(
        "{}:{}:{}",
        messages.len(),
        last.map_or(0, |m| m.id),
        messages.iter().filter_map(|m| m.edited_at).max().unwrap_or(0)
    );
    let start = messages.len().saturating_sub(CORPUS_MESSAGES);
    let items = messages[start..]
        .iter()
        .filter(|m| !is_agent(m.author_id) && !m.by_polybius && m.push.is_none())
        .map(|m| {
            let text = marks::parts(&m.body)
                .into_iter()
                .filter_map(|part| match part {
                    marks::Part::Text(words) => Some(words),
                    marks::Part::File(_) => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            CorpusItem { text, mine: m.author_id == me }
        })
        .filter(|item| !item.text.trim().is_empty())
        .collect();
    (version, items)
}

/// The words around a conversation's (or a thread's) message box for its keyboard: null while they are still the
/// version `known`, else `{version, items}`.
fn corpus(store: Store, channel_id: Id, thread_root: Option<Id>, known: &JsValue) -> JsValue {
    let me = store.me.with_untracked(|m| m.as_ref().map_or(0, |u| u.id));
    let agents: Vec<Id> = store.users.with_untracked(|users| users.iter().filter(|u| u.is_agent).map(|u| u.id).collect());
    let messages: Vec<Message> = match thread_root {
        Some(root) => store.thread.with_untracked(|t| {
            t.as_ref()
                .filter(|t| t.root.id == root)
                .map(|t| std::iter::once(t.root.clone()).chain(t.replies.iter().cloned()).collect())
                .unwrap_or_default()
        }),
        None if store.current.get_untracked() == Some(channel_id) => store.messages.get_clone_untracked(),
        None => Vec::new(),
    };
    let (version, items) = corpus_of(&messages, me, |id| agents.contains(&id));
    if known.as_string().as_deref() == Some(version.as_str()) {
        return JsValue::NULL;
    }
    to_js(&serde_json::json!({ "version": version, "items": items }))
}

/// The server's suggestions for the keyboard (its "smart" ones), from what is typed up to the caret: a promise of up to
/// three words, none if the server cannot answer (the keyboard then shows its own alone).
fn server_suggestions(channel_id: Id, thread_root: Option<Id>, before: &JsValue) -> JsValue {
    let request = SuggestRequest { channel_id, thread_root, before: before.as_string().unwrap_or_default() };
    wasm_bindgen_futures::future_to_promise(async move {
        let words = api::post::<Suggestions>("/api/suggest", &request).await.map(|s| s.words).unwrap_or_default();
        Ok(to_js(&words))
    })
    .into()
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
fn new_key() -> String {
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
    /// What goes with each place's voice message being stopped to be sent: the words and files written beside it.
    static WITH_VOICE: RefCell<HashMap<DraftKey, Content>> = RefCell::new(HashMap::new());
}

fn prompt_of(key: DraftKey) -> Option<JsValue> {
    PROMPTS.with(|p| p.borrow().get(&key).cloned())
}

/// Keeps what a place's prompt holds as its draft.
fn keep_content(store: Store, key: DraftKey, content: &Content) {
    let draft = content.draft();
    store.update_draft(key, |d| *d = draft);
}

/// What a voice message is called, by the type it was recorded in.
fn voice_name(mime: &str) -> &'static str {
    if mime.contains("mp4") { "voice.m4a" } else { "voice.webm" }
}

/// Whether an upload is still wanted: it is still in its place's draft.
fn wanted(store: Store, key: DraftKey, upload: &str) -> bool {
    store.drafts.with_untracked(|d| d.get(&key).is_some_and(|d| d.uploads().any(|u| u.key == upload)))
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
        let result = api::upload(blob, &upload.name, upload.voice_ms).await;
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
    if IMAGE_TYPES.contains(&upload.mime.as_str())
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
    spawn_local(async move {
        let result = upload_retrying(store, key, &upload, &blob).await;
        crate::activity::end_attaching(key);
        crate::keep::forget_upload(&upload.key);
        if let Some(url) = PREVIEWS.with(|p| p.borrow_mut().remove(&upload.key)) {
            // The miniature switches to the uploaded picture first, so the preview is not needed past this point.
            gloo_timers::callback::Timeout::new(2_000, move || {
                let _ = web_sys::Url::revoke_object_url(&url);
            })
            .forget();
        }
        match result {
            Some(Ok(attachment)) => settle(store, key, &upload.key, Some(attachment)),
            Some(Err(e)) => {
                settle(store, key, &upload.key, None);
                store.fail(e);
            }
            None => {}
        }
    });
}

/// Keeps a voice recording in a place's draft, as a file uploading into it (sent with the message, as a voice message).
pub fn keep_clip(store: Store, key: DraftKey, blob: web_sys::Blob, ms: i64) {
    let mime = blob.type_();
    #[allow(clippy::cast_possible_truncation)]
    let size = blob.size() as i64;
    let upload = Upload { key: new_key(), name: voice_name(&mime).to_owned(), mime, size, voice_ms: Some(ms) };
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
                Content { text: format!("{}\n{}", written.text, now.text), files }
            };
            call(&prompt, "setContent", &[to_js(&merged)]);
            keep_content(store, key, &merged);
        }
        None => {
            let sent = written.draft();
            store.update_draft(key, |d| {
                d.text = if d.text.is_empty() { sent.text } else { format!("{}\n{}", sent.text, d.text) };
                let later = std::mem::take(&mut d.files);
                d.files = sent.files;
                d.files.extend(later);
            });
        }
    }
}

/// At the start, after a reload: the uploads the drafts kept on this device hold start again (their bytes kept, else
/// they go), and the recordings left behind become voice messages in their places' drafts, with the words and files
/// they were being sent with.
pub fn resume(store: Store, uploads: Vec<(DraftKey, Upload)>) {
    spawn_local(async move {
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
        for left in crate::keep::left_recordings().await {
            // (A conversation the person left takes its recordings with it.)
            if store.channel(left.key.0).is_some() {
                if let Some(with) = &left.with {
                    restore(store, left.key, content_of(with));
                }
                if let Some(blob) = left.blob {
                    keep_clip(store, left.key, blob, left.ms);
                }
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
    let initial = Content::of_message(body, files);
    let callbacks = std::rc::Rc::new((changed, save, cancel));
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
                Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    if handle.is_alive() {
                        (callbacks.0)(from_js::<Content>(&value).unwrap_or_default().marked());
                    }
                })
            };
            // (Saving and cancelling close the box: after the island's event, not in it.)
            let on_submit = {
                let callbacks = callbacks.clone();
                Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    let body = from_js::<Content>(&value).unwrap_or_default().marked();
                    let callbacks = callbacks.clone();
                    spawn_local(async move {
                        if handle.is_alive() {
                            (callbacks.1)(body);
                        }
                    });
                })
            };
            let on_escape = Closure::<dyn FnMut()>::new(move || {
                let callbacks = callbacks.clone();
                spawn_local(async move {
                    if handle.is_alive() {
                        (callbacks.2)();
                    }
                });
            });
            // (The conversation's words, for the keyboard's suggestions, whether the message is in a thread or not.)
            let on_corpus = Closure::<dyn FnMut(JsValue) -> JsValue>::new(move |known: JsValue| {
                if handle.is_alive() { corpus(store, channel_id, None, &known) } else { JsValue::NULL }
            });
            let on_suggest = Closure::<dyn FnMut(JsValue) -> JsValue>::new(move |before: JsValue| {
                if handle.is_alive() { server_suggestions(channel_id, None, &before) } else { JsValue::NULL }
            });
            set("onChange", &on_change.into_js_value());
            set("onSubmit", &on_submit.into_js_value());
            set("onEscape", &on_escape.into_js_value());
            set("onCorpus", &on_corpus.into_js_value());
            set("onSuggest", &on_suggest.into_js_value());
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

/// Posts a message (text, attachments, or both) and shows it at once.
async fn post(store: Store, channel_id: Id, thread_root: Option<Id>, body: String, attachments: Vec<Id>) -> api::ApiResult<()> {
    let form = NewMessage { body, thread_root, attachments, anchor: None };
    let message = api::post::<Message>(&format!("/api/channels/{channel_id}/messages"), &form).await?;
    // The live event brings it too; showing it now covers a live connection that is down.
    if thread_root.is_none() && store.current.get_untracked() == Some(channel_id) {
        store.messages.update(|list| {
            if !list.iter().any(|m| m.id == message.id) {
                list.push(message);
            }
        });
    } else if let Some(root) = thread_root {
        store.thread.update(|t| {
            if let Some(t) = t.as_mut().filter(|t| t.root.id == root)
                && !t.replies.iter().any(|m| m.id == message.id)
            {
                t.replies.push(message);
            }
        });
    }
    Ok(())
}

/// The composer of a conversation (or of a thread in it, with `thread_root`).
pub fn composer(store: Store, channel_id: Id, thread_root: Option<Id>, placeholder: String) -> View {
    let key: DraftKey = (channel_id, thread_root);
    let host = create_node_ref();
    let picker = create_node_ref();
    let handle = create_signal(None::<JsValue>);
    let recorder = Recorder::new();

    // Keeps the draft as the prompt changes (the server hears of it, and reads typing from it).
    let keep = move |content: &Content| keep_content(store, key, content);

    // Uploads a file into the prompt: its miniature shows at once, and becomes the uploaded file when it is in (in the
    // draft, if the composer is gone by then).
    let upload = move |file: web_sys::File| {
        #[allow(clippy::cast_possible_truncation)]
        let upload = Upload { key: new_key(), name: file.name(), mime: file.type_(), size: file.size() as i64, voice_ms: None };
        upload_into(store, key, upload, file.into(), true);
    };

    // Sends what the prompt holds: it empties at once, so the next message can be written while this one is on its
    // way; if sending fails, what was written comes back (into the prompt if it is still empty, else into the draft).
    // With a voice message recording (or paused), they go together: the recording stops, and the message leaves once
    // it is uploaded.
    let send = move |written: Content| {
        let with_voice = recorder.started();
        if written.is_empty() && !with_voice {
            return;
        }
        if written.files.iter().any(|f| f.pending || f.id.is_none()) {
            store.notice.set(Some(tr("A file is still uploading. Send again once it is in.").into()));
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
        if with_voice {
            // (Kept with the recording's pieces on this device until it is sent: a reload brings them back with it.)
            recorder.send_with(key, &written.draft());
            WITH_VOICE.with_borrow_mut(|w| w.insert(key, written));
            recorder.stop(false);
            return;
        }
        let body = written.marked();
        let attachments: Vec<Id> = written.files.iter().filter_map(|f| f.id).collect();
        spawn_local(async move {
            if let Err(e) = post(store, channel_id, thread_root, body, attachments).await {
                // What was sent comes back before whatever has been written since.
                restore(store, key, written);
                store.fail(e);
            }
        });
    };

    // The record button starts a recording; while one runs, the recording's pill in its place pauses and resumes it.
    // A recording sent goes in a message of its own, or with what was written beside it (`send`); if it cannot (the
    // server restarting), or if the composer goes away first, it waits in the draft, to be sent with it.
    let record = move || {
        if recorder.busy() {
            recorder.toggle_pause();
            return;
        }
        recorder.start(store, key, move |blob, ms, send, pieces| {
            if !send {
                keep_clip(store, key, blob, ms);
                pieces.forget();
                return;
            }
            let written = WITH_VOICE.with_borrow_mut(|w| w.remove(&key)).unwrap_or_default();
            spawn_local(async move {
                let waits = if written.is_empty() {
                    tr("The voice message could not be sent. It waits in the message box: send it again.")
                } else {
                    tr("The message could not be sent. It waits in the message box: send it again.")
                };
                let body = written.marked();
                let files: Vec<Id> = written.files.iter().filter_map(|f| f.id).collect();
                match api::upload(&blob, voice_name(&blob.type_()), Some(ms)).await {
                    Ok(voice) => {
                        let attachments = std::iter::once(voice.id).chain(files).collect();
                        if let Err(e) = post(store, channel_id, thread_root, body, attachments).await {
                            restore(store, key, written);
                            add_file(store, key, voice);
                            if e.status == 401 { store.fail(e) } else { store.notice.set(Some(waits.into())) }
                        }
                    }
                    Err(e) => {
                        restore(store, key, written);
                        keep_clip(store, key, blob, ms);
                        if e.status == 401 { store.fail(e) } else { store.notice.set(Some(waits.into())) }
                    }
                }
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
            set(
                "labels",
                &to_js(&serde_json::json!({
                    "attach": tr("Attach a file"), "record": tr("Record a voice message"),
                    "recording": tr("Recording {time}"), "send": tr("Send"), "pause": tr("Pause"), "resume": tr("Resume"),
                    "parties": tr("Parties to mention")
                })),
            );
            set("initial", &to_js(&content_of(&draft)));
            // The callbacks belong to the island from now on (it drops them with the prompt); each checks that this
            // composer is still alive.
            let on_submit = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if handle.is_alive() {
                    send(from_js(&value).unwrap_or_default());
                }
            });
            let on_change = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if handle.is_alive() {
                    keep(&from_js(&value).unwrap_or_default());
                }
            });
            let on_attach = Closure::<dyn FnMut()>::new(move || {
                if handle.is_alive() {
                    open_picker();
                }
            });
            let on_files = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if !handle.is_alive() {
                    return;
                }
                for file in js_sys::Array::from(&value).iter() {
                    if let Ok(file) = file.dyn_into::<web_sys::File>() {
                        upload(file);
                    }
                }
            });
            let on_record = Closure::<dyn FnMut()>::new(move || {
                if handle.is_alive() {
                    record();
                }
            });
            // (Polybius's own keyboard, on a phone where it is on: the words it suggests from.)
            let on_corpus = Closure::<dyn FnMut(JsValue) -> JsValue>::new(move |known: JsValue| {
                if handle.is_alive() { corpus(store, channel_id, thread_root, &known) } else { JsValue::NULL }
            });
            let on_suggest = Closure::<dyn FnMut(JsValue) -> JsValue>::new(move |before: JsValue| {
                if handle.is_alive() { server_suggestions(channel_id, thread_root, &before) } else { JsValue::NULL }
            });
            set("onSubmit", &on_submit.into_js_value());
            set("onChange", &on_change.into_js_value());
            set("onAttach", &on_attach.into_js_value());
            set("onFiles", &on_files.into_js_value());
            set("onRecord", &on_record.into_js_value());
            set("onCorpus", &on_corpus.into_js_value());
            set("onSuggest", &on_suggest.into_js_value());
            match mount.call2(&api_object, &element, &options) {
                Ok(prompt) if handle.is_alive() => {
                    PROMPTS.with(|p| p.borrow_mut().insert(key, prompt.clone()));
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
            PROMPTS.with(|p| {
                let mut prompts = p.borrow_mut();
                if prompts.get(&key).is_some_and(|open| js_sys::Object::is(open, &prompt)) {
                    prompts.remove(&key);
                }
            });
            call(&prompt, "destroy", &[]);
        }
        // (A file still uploading goes on, and says when it is in.)
        crate::activity::recording(key, false);
        crate::drafts::recording(key, false);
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
        if shown.is_empty() {
            if !text.is_empty() || !draft.files.is_empty() {
                call(&prompt, "setContent", &[to_js(&content_of(&draft))]);
            }
            return;
        }
        for file in draft.files.iter().filter(|f| !shown.files.iter().any(|s| s.shows(f))) {
            call(&prompt, "insertFile", &[to_js(&FileRef::of_file(file))]);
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

    // The conversation's members hear while a voice message is recorded here, and see it in the live draft.
    create_effect(move || {
        let busy = recorder.busy();
        crate::activity::recording(key, busy);
        crate::drafts::recording(key, busy);
    });

    // The recording's pill shows its state.
    create_effect(move || {
        let state = if !recorder.busy() {
            "idle"
        } else if recorder.paused.get() {
            "paused"
        } else {
            "recording"
        };
        let label = recorder.elapsed_text();
        if let Some(prompt) = handle.get_clone() {
            call(&prompt, "setRecording", &[to_js(&serde_json::json!({ "state": state, "label": label }))]);
        }
    });

    // What the others are doing here, when their drafts do not show.
    let here = crate::parties::here(store, channel_id, thread_root);

    // No picture, name or role: one knows who is writing. Only, while one writes where an agent can read it before it is
    // sent, that it can (other people never see it), on the line the others' "Writing…" starts at, over the box's +.
    let me = store.me_id();
    let watched = create_selector(move || {
        let agents = store
            .channel(channel_id)
            .is_some_and(|c| c.members.iter().any(|m| *m != me && store.user(*m).is_some_and(|u| u.is_agent)));
        agents && store.live_drafts.get() && store.drafts.with(|d| d.contains_key(&key))
    });

    // Recording now (not paused): the controls take the box's place.
    let recording_now = move || recorder.busy() && !recorder.paused.get();

    view! {
        div(
            class="composer-zone absolute inset-x-0 bottom-0 z-10 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
            data-size-var="--composer-height",
        ) {
            div(class="mx-auto w-full max-w-[60rem]") {
                (here)
                div(class="draft-bubble px-1 pt-1") {
                    // While a voice message records, its controls take the message box's place (the box, its + and its
                    // record button hide; what is written in it stays). Paused, the box comes back, the recording in it
                    // as a chip: one types, adds files, and the box's own send sends it all together.
                    div(class=move || if recording_now() { "min-w-0 recording" } else { "min-w-0" }) {
                        (if watched.get() {
                            view! { p(class="pl-1 text-xs text-faint", title=tr("You can turn this off in Settings, Profile.")) { (tr("Agents here can read what you write before you send it.")) } }
                        } else {
                            view! {}
                        })
                        // A voice message being recorded, its controls centred in the box's place, on its line: throw it
                        // away, and its sound bars and length (a tap pauses it). No send of its own: paused, the box's.
                        (if recording_now() {
                            view! {
                                div(class="rec-row", role="group", aria-label=move || trf("Recording {time}", &[("time", &recorder.elapsed_text())])) {
                                    button(
                                        r#type="button",
                                        class="rec-round rec-cancel",
                                        aria-label=tr("Throw the recording away"),
                                        title=tr("Throw the recording away"),
                                        on:click=move |_| recorder.stop(true),
                                    ) { (icon("close", "h-5 w-5")) }
                                    button(
                                        r#type="button",
                                        class=move || if recorder.paused.get() { "rec-pill paused" } else { "rec-pill" },
                                        aria-pressed=move || if recorder.paused.get() { "true" } else { "false" },
                                        aria-label=move || if recorder.paused.get() { tr("Resume") } else { tr("Pause") },
                                        title=move || if recorder.paused.get() { tr("Resume") } else { tr("Pause") },
                                        on:click=move |_| recorder.toggle_pause(),
                                    ) {
                                        span(class="rec-bars", aria-hidden="true") { span {} span {} span {} span {} span {} }
                                        span(class="rec-time") { (recorder.elapsed_text()) }
                                    }
                                }
                            }
                        } else if recorder.busy() {
                            // Paused: the recording, in the box as a chip (one per message): a tap carries on recording
                            // into the same audio, its × throws it away.
                            view! {
                                div(class="rec-chip", role="group", aria-label=move || trf("Voice message, {time}", &[("time", &recorder.elapsed_text())])) {
                                    button(
                                        r#type="button",
                                        class="rec-chip-main",
                                        aria-label=tr("Carry on recording"),
                                        title=tr("Carry on recording"),
                                        on:click=move |_| recorder.toggle_pause(),
                                    ) {
                                        (icon("microphone", "h-4 w-4"))
                                        span(class="rec-bars still", aria-hidden="true") { span {} span {} span {} span {} span {} }
                                        span(class="rec-time") { (recorder.elapsed_text()) }
                                    }
                                    button(
                                        r#type="button",
                                        class="rec-chip-remove",
                                        aria-label=tr("Throw the recording away"),
                                        title=tr("Throw the recording away"),
                                        on:click=move |_| recorder.stop(true),
                                    ) { (icon("close-circle", "h-4 w-4")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        input(r#ref=picker, r#type="file", multiple=true, class="hidden", on:change=on_picked)
                        div(r#ref=host, class="prompt-host")
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::marks::mark;

    use super::*;

    fn file(id: Id, kind: AttachmentKind) -> Attachment {
        Attachment {
            id,
            name: format!("{id}.png"),
            mime: "image/png".into(),
            size: 1,
            kind,
            duration_ms: (kind == AttachmentKind::Voice).then_some(1_000),
            transcript: None,
        }
    }

    #[test]
    fn a_message_keeps_its_files_where_they_were_written() {
        let picture = FileRef::of(&file(4, AttachmentKind::Image));
        let voice = FileRef::of(&file(5, AttachmentKind::Voice));
        let written = Content { text: " Look at \u{FFFC} and tell me \u{FFFC}\n".into(), files: vec![picture, voice] };
        // (A voice message is the message's voice, sent with it but never placed.)
        assert_eq!(written.marked(), format!("Look at {} and tell me", mark(4)));
    }

    fn message(id: Id, author: Id, body: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": 1, "author_id": author, "thread_root": null, "body": body, "created_at": 0,
            "edited_at": null, "reply_count": 0,
        }))
        .unwrap()
    }

    #[test]
    fn the_keyboard_learns_from_people_s_words() {
        let messages = [
            message(1, 2, &format!("Look at {} please", mark(4))),
            message(2, 3, "Mine"),
            message(3, 9, "An agent's long answer"),
        ];
        let (version, items) = corpus_of(&messages, 2, |id| id == 9);
        assert_eq!(
            items,
            [CorpusItem { text: "Look at   please".into(), mine: true }, CorpusItem { text: "Mine".into(), mine: false }]
        );
        // A message more, or one edited, is a new version.
        let mut more = messages.to_vec();
        more.push(message(4, 3, "Later"));
        assert_ne!(corpus_of(&more, 2, |_| false).0, version);
        let mut edited = messages.to_vec();
        edited[0].edited_at = Some(5);
        assert_ne!(corpus_of(&edited, 2, |_| false).0, version);
        assert_eq!(corpus_of(&messages, 2, |id| id == 9).0, version);
    }

    #[test]
    fn a_message_edited_shows_its_files_where_they_sit() {
        let files = [file(4, AttachmentKind::Image), file(5, AttachmentKind::Voice), file(6, AttachmentKind::File)];
        let body = format!("{} first, {} then {} and {}", mark(6), mark(5), mark(4), mark(9));
        let content = Content::of_message(&body, &files);
        assert_eq!(content.text, "\u{FFFC} first,  then \u{FFFC} and ");
        assert_eq!(content.files.iter().map(|f| f.id).collect::<Vec<_>>(), vec![Some(6), Some(4)]);
        // Saved as it was, its marks come back.
        assert_eq!(content.marked(), format!("{} first,  then {} and", mark(6), mark(4)));
    }
}
