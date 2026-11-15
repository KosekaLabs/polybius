//! The composer: an editable bubble, the last of a conversation or a thread, on its background like every message, with
//! its writer's picture and name. In it, the message box (`public/prompt/prompt.js`, a self-contained script, in its
//! bubble look), with Markdown written live and files added inside the text as miniatures, and the voice recorder
//! (paused and resumed as often as needed, then sent or thrown away). Sending archives the draft in the conversation.
//!
//! The island keeps what is being written; this side keeps it in the store's drafts (the text, with one U+FFFC object
//! character where each file sits, and the uploaded files in that order), which the server keeps too and shows live to
//! the others there (`drafts.rs`), so switching away and back, or reloading, loses nothing. It uploads the files it is
//! given, and posts the message. It also tells the island who may be mentioned there, for the list an `@` opens, tells
//! the conversation's members when its person records or attaches a file (`activity.rs`), and shows above the bubble
//! what the others there are doing when their drafts do not show.

use std::cell::Cell;

use polybius_protocol::{Attachment, AttachmentKind, ChannelKind, Id, Message, NewMessage, User};
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::Recorder,
    parties::role_tag_of,
    store::{DraftKey, Store},
    ui::{avatar, icon},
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
        }
    }

    fn attachment(&self) -> Option<Attachment> {
        Some(Attachment {
            id: self.id?,
            name: self.name.clone(),
            mime: self.mime.clone(),
            size: self.size,
            kind: if self.kind == "image" { AttachmentKind::Image } else { AttachmentKind::File },
            duration_ms: None,
            transcript: None,
        })
    }
}

/// What the prompt holds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Content {
    text: String,
    files: Vec<FileRef>,
}

impl Content {
    /// The draft to keep: the text with the files that are uploaded (a file still uploading is left out, its place in
    /// the text too) and those files, in order.
    fn draft(&self) -> (String, Vec<Attachment>) {
        let mut files = self.files.iter();
        let mut text = String::with_capacity(self.text.len());
        let mut kept = Vec::new();
        for c in self.text.chars() {
            if c == OBJECT {
                if let Some(attachment) = files.next().and_then(FileRef::attachment) {
                    text.push(OBJECT);
                    kept.push(attachment);
                }
            } else {
                text.push(c);
            }
        }
        (text, kept)
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }
}

/// The prompt a draft shows: its text (with a place for each file, added at the end for a draft written before files
/// sat in the text) and its files.
fn content_of(text: &str, pending: &[Attachment]) -> Content {
    let mut text = text.to_owned();
    let places = text.chars().filter(|c| *c == OBJECT).count();
    for _ in places..pending.len() {
        text.push(OBJECT);
    }
    Content { text, files: pending.iter().map(FileRef::of).collect() }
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
        let role = if user.is_agent {
            "agent"
        } else if user.is_admin {
            "admin"
        } else {
            "member"
        };
        Self {
            username: user.username.clone(),
            name: user.display_name.clone(),
            role,
            picture: user.avatar.map(|version| format!("/api/users/{}/avatar?v={version}", user.id)),
            initials: crate::ui::initials(&user.display_name),
            tone: user.id.rem_euclid(3),
            agent: user.is_agent,
        }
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

/// A key no other file in the prompts has.
fn new_key() -> String {
    thread_local!(static NEXT: Cell<u64> = const { Cell::new(1) });
    NEXT.with(|next| {
        let key = next.get();
        next.set(key + 1);
        format!("u{key}")
    })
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
    let keep = move |content: &Content| {
        let (text, pending) = content.draft();
        store.update_draft(key, |d| {
            d.text = text;
            d.pending = pending;
        });
    };

    // Uploads a file into the prompt: its miniature shows at once, and becomes the uploaded file when it is in. If the
    // composer is gone by then, the file still lands in the draft.
    let upload = move |file: web_sys::File| {
        let Some(prompt) = handle.get_clone_untracked() else { return };
        let mime = file.type_();
        let image = IMAGE_TYPES.contains(&mime.as_str());
        let preview = if image { web_sys::Url::create_object_url_with_blob(&file).ok() } else { None };
        let temporary = new_key();
        let placeholder = FileRef {
            key: temporary.clone(),
            id: None,
            name: file.name(),
            mime: mime.clone(),
            #[allow(clippy::cast_possible_truncation)]
            size: file.size() as i64,
            kind: if image { "image" } else { "file" }.into(),
            url: preview.clone(),
            pending: true,
        };
        call(&prompt, "insertFile", &[to_js(&placeholder)]);
        crate::activity::begin_attaching(key);
        spawn_local(async move {
            let result = api::upload(&file, &file.name(), None).await;
            crate::activity::end_attaching(key);
            if let Some(url) = &preview {
                // The miniature switches to the uploaded picture first, so the preview is not needed past this point.
                let url = url.clone();
                gloo_timers::callback::Timeout::new(2_000, move || {
                    let _ = web_sys::Url::revoke_object_url(&url);
                })
                .forget();
            }
            let alive = handle.is_alive().then(|| handle.get_clone_untracked()).flatten();
            match (result, alive) {
                (Ok(attachment), Some(prompt)) => {
                    let done = FileRef::of(&attachment);
                    call(&prompt, "updateFile", &[JsValue::from_str(&temporary), to_js(&done)]);
                    keep(&content(&prompt));
                }
                (Ok(attachment), None) => store.update_draft(key, |d| {
                    d.text.push(OBJECT);
                    d.pending.push(attachment);
                }),
                (Err(e), alive) => {
                    if let Some(prompt) = alive {
                        call(&prompt, "removeFile", &[JsValue::from_str(&temporary)]);
                    }
                    store.fail(e);
                }
            }
        });
    };

    // Sends what the prompt holds: it empties at once, so the next message can be written while this one is on its
    // way; if sending fails, what was written comes back (into the prompt if it is still empty, else into the draft).
    let send = move |written: Content| {
        if written.is_empty() {
            return;
        }
        if written.files.iter().any(|f| f.pending || f.id.is_none()) {
            store.notice.set(Some("A file is still uploading. Send again once it is in.".into()));
            return;
        }
        let body = written.text.replace(OBJECT, "").trim().to_owned();
        let attachments: Vec<Id> = written.files.iter().filter_map(|f| f.id).collect();
        if let Some(prompt) = handle.get_clone_untracked() {
            call(&prompt, "clear", &[]);
        }
        store.update_draft(key, |d| {
            d.text.clear();
            d.pending.clear();
        });
        // The live draft goes at once, before the message it becomes.
        crate::drafts::flush(key);
        spawn_local(async move {
            if let Err(e) = post(store, channel_id, thread_root, body, attachments).await {
                // What was sent comes back before whatever has been written since.
                let alive = handle.is_alive().then(|| handle.get_clone_untracked()).flatten();
                match alive {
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
                        keep(&merged);
                    }
                    None => {
                        let (text, pending) = written.draft();
                        store.update_draft(key, |d| {
                            d.text = if d.text.is_empty() { text } else { format!("{text}\n{}", d.text) };
                            let later = std::mem::take(&mut d.pending);
                            d.pending = pending;
                            d.pending.extend(later);
                        });
                    }
                }
                store.fail(e);
            }
        });
    };

    // The record button starts a recording; while one runs, the recording's pill in its place pauses and resumes it.
    let record = move || {
        if recorder.busy() {
            recorder.toggle_pause();
            return;
        }
        recorder.start(store, move |blob, ms| {
            spawn_local(async move {
                let name = if blob.type_().contains("mp4") { "voice.m4a" } else { "voice.webm" };
                let result = match api::upload(&blob, name, Some(ms)).await {
                    Ok(attachment) => post(store, channel_id, thread_root, String::new(), vec![attachment.id]).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = result {
                    store.fail(e);
                }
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
            let mut api_object = JsValue::UNDEFINED;
            for _ in 0..200 {
                if !handle.is_alive() {
                    return;
                }
                api_object = web_sys::window()
                    .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusPrompt")).ok())
                    .unwrap_or(JsValue::UNDEFINED);
                if api_object.is_object() {
                    break;
                }
                gloo_timers::future::TimeoutFuture::new(50).await;
            }
            let Some(mount) = js_sys::Reflect::get(&api_object, &JsValue::from_str("mount"))
                .ok()
                .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
            else {
                store.notice.set(Some("The message box could not load. Reload the page.".into()));
                return;
            };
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
                    "attach": "Attach a file", "record": "Record a voice message", "recording": "Recording", "send": "Send",
                    "pause": "Pause", "resume": "Resume",
                    "parties": "Parties to mention"
                })),
            );
            set("initial", &to_js(&content_of(&draft.text, &draft.pending)));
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
            set("onSubmit", &on_submit.into_js_value());
            set("onChange", &on_change.into_js_value());
            set("onAttach", &on_attach.into_js_value());
            set("onFiles", &on_files.into_js_value());
            set("onRecord", &on_record.into_js_value());
            match mount.call2(&api_object, &element, &options) {
                Ok(prompt) if handle.is_alive() => handle.set(Some(prompt)),
                Ok(prompt) => {
                    call(&prompt, "destroy", &[]);
                }
                Err(_) => store.notice.set(Some("The message box could not load. Reload the page.".into())),
            }
        });
    });
    on_cleanup(move || {
        if let Some(prompt) = handle.get_clone_untracked() {
            call(&prompt, "destroy", &[]);
        }
        // (A file still uploading goes on, and says when it is in.)
        crate::activity::recording(key, false);
        crate::drafts::recording(key, false);
    });

    // What reaches the draft from elsewhere shows here: a message whose sending failed after this composer was closed
    // and opened again (into an empty prompt), or a file whose upload finished meanwhile (added to what is written).
    let stored = create_selector(move || {
        store.drafts.with(|d| d.get(&key).map(|d| (d.text.clone(), d.pending.iter().map(|a| a.id).collect::<Vec<_>>())))
    });
    create_effect(move || {
        let Some((text, _)) = stored.get_clone() else { return };
        let Some(prompt) = handle.get_clone() else { return };
        let shown = content(&prompt);
        let draft = store.draft(key);
        if shown.is_empty() {
            if !text.is_empty() || !draft.pending.is_empty() {
                call(&prompt, "setContent", &[to_js(&content_of(&draft.text, &draft.pending))]);
            }
            return;
        }
        for attachment in draft.pending.iter().filter(|a| !shown.files.iter().any(|f| f.id == Some(a.id))) {
            call(&prompt, "insertFile", &[to_js(&FileRef::of(attachment))]);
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

    // The bubble's header: one's picture, name and role, and while one writes where others would see it, that they do.
    let me = store.me_id();
    let picture = avatar(store, me, "h-9 w-9 text-xs");
    let tag = role_tag_of(store, me);
    let name = create_selector(move || store.me.with(|m| m.as_ref().map(|u| u.display_name.clone()).unwrap_or_default()));
    let watched = create_selector(move || {
        let others = store
            .channel(channel_id)
            .is_some_and(|c| c.members.iter().any(|m| *m != me && store.user(*m).is_some_and(|u| !u.is_agent)));
        others && store.live_drafts.get() && store.drafts.with(|d| d.contains_key(&key))
    });

    view! {
        div(
            class="composer-zone absolute inset-x-0 bottom-0 z-10 px-[var(--space)] pb-[calc(var(--space)+var(--safe-bottom))]",
            data-size-var="--composer-height",
        ) {
            div(class="mx-auto w-full max-w-[60rem]") {
                (here)
                div(class="draft-bubble flex gap-1 px-1 pt-1") {
                    div(class="flex-none") { (picture) }
                    div(class="min-w-0 flex-1") {
                        p(class="flex items-baseline gap-1") {
                            span(class="text-sm font-semibold text-text") { (name.get_clone()) }
                            (tag)
                            (if watched.get() {
                                view! { span(class="text-xs text-faint", title="The others here see your draft as you write it (Settings, Profile)") { "shown as you write" } }
                            } else {
                                view! {}
                            })
                        }
                        (if recorder.busy() {
                            view! {
                                div(class="spawn mt-1/3 flex flex-wrap items-center gap-1", role="status") {
                                    span(class=move || if recorder.paused.get() { "dot opacity-70" } else { "dot recording" })
                                    span(class="text-sm font-medium") { (if recorder.paused.get() { "Paused" } else { "Recording" }) }
                                    span(class="flex-1 text-sm tabular-nums text-muted") { (recorder.elapsed_text()) }
                                    button(
                                        r#type="button",
                                        class="btn btn-small btn-danger",
                                        aria-label="Throw the recording away",
                                        on:click=move |_| recorder.stop(true),
                                    ) { (icon("trash-bin-minimalistic", "h-4 w-4")) span(class="hidden sm:inline") { "Discard" } }
                                    button(
                                        r#type="button",
                                        class="btn btn-small",
                                        on:click=move |_| recorder.toggle_pause(),
                                    ) {
                                        (if recorder.paused.get() { icon("bold/play", "h-4 w-4") } else { icon("bold/pause", "h-4 w-4") })
                                        (if recorder.paused.get() { "Resume" } else { "Pause" })
                                    }
                                    button(
                                        r#type="button",
                                        class="btn btn-small btn-primary",
                                        on:click=move |_| recorder.stop(false),
                                    ) { (icon("arrow-up", "h-4 w-4")) "Send" }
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
