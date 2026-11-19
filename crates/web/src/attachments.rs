//! What messages carry besides their text: images shown in the conversation, files to download, and voice messages
//! (played at 1× to 3× in the app's one player, from where one last stopped, with a transcript hidden by default and
//! correctable by its sender). Also the recorder that makes a voice message, which can be paused and resumed as often
//! as needed before it is sent or thrown away. It records in pieces of a second, each kept on this device as it comes
//! (`keep.rs`), so a recording cut by a reload comes back as a voice message in its place's draft; one whose message
//! box goes away waits there too.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gloo_timers::callback::Interval;
use polybius_protocol::{Attachment, AttachmentKind, EditTranscript, Id, Message, VOICE_SPEEDS};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::{decimal, tr, trf},
    player::{Loaded, Player},
    store::{DraftKey, Store},
};

pub fn file_url(attachment: &Attachment) -> String {
    api::ws_path(&format!("/api/files/{}", attachment.id))
}

/// The address that downloads a file: the server keeps who downloaded the files an agent sent (and tells it), apart
/// from those only shown in place.
pub fn download_url(attachment: &Attachment) -> String {
    api::ws_path(&format!("/api/files/{}?download=1", attachment.id))
}

pub fn size_text(bytes: i64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if b < 1024.0 {
        trf("{n} B", &[("n", &bytes)])
    } else if b < 1024.0 * 1024.0 {
        trf("{n} KB", &[("n", &decimal(b / 1024.0, 0))])
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        trf("{n} MB", &[("n", &decimal(b / 1024.0 / 1024.0, 1))])
    } else {
        trf("{n} GB", &[("n", &decimal(b / 1024.0 / 1024.0 / 1024.0, 1))])
    }
}

fn clock_text(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 { seconds.round() as i64 } else { 0 };
    format!("{}:{:02}", s / 60, s % 60)
}

fn speed_text(speed: f64) -> String {
    // (In the language's decimal mark: 1,5× in French.)
    let places = if (speed - speed.round()).abs() < f64::EPSILON {
        0
    } else if (speed * 10.0 - (speed * 10.0).round()).abs() < 1e-9 {
        1
    } else {
        2
    };
    format!("{}×", decimal(speed, places))
}

/// The picture formats by type, and the names some extensions go by (as the message box says them).
const FORMATS: &[(&str, &str)] = &[
    ("image/png", "PNG"),
    ("image/jpeg", "JPEG"),
    ("image/gif", "GIF"),
    ("image/webp", "WEBP"),
    ("image/avif", "AVIF"),
    ("image/svg+xml", "SVG"),
    ("application/pdf", "PDF"),
];
const EXTENSIONS: &[(&str, &str)] = &[("jpg", "JPEG"), ("jpeg", "JPEG"), ("tif", "TIFF"), ("htm", "HTML")];

/// The extension of a file's name, in lower case ("" if it has none, or a long one).
fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) if (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) => {
            ext.to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

fn is_picture(attachment: &Attachment) -> bool {
    attachment.kind == AttachmentKind::Image || attachment.mime.to_ascii_lowercase().starts_with("image/")
}

/// What a file's chip says of it: its type, short (a picture's format, else the extension of its name), as the message
/// box says it (`prompt.js`).
pub fn type_label(attachment: &Attachment) -> String {
    let mime = attachment.mime.to_ascii_lowercase();
    let mime = mime.split(';').next().unwrap_or_default().trim();
    if let Some((_, label)) = FORMATS.iter().find(|(m, _)| *m == mime) {
        return (*label).to_owned();
    }
    let extension = extension_of(&attachment.name);
    if !extension.is_empty() && extension.len() <= 5 {
        return EXTENSIONS
            .iter()
            .find(|(e, _)| *e == extension)
            .map_or_else(|| extension.to_ascii_uppercase(), |(_, label)| (*label).to_owned());
    }
    if is_picture(attachment) { tr("Image") } else { tr("File") }.to_owned()
}

/// The icon a file's chip shows when it has no miniature, by its type (as the message box chooses it).
pub fn icon_name(attachment: &Attachment) -> &'static str {
    let mime = attachment.mime.to_ascii_lowercase();
    let extension = extension_of(&attachment.name);
    let either = |types: &[&str], extensions: &[&str]| {
        types.iter().any(|t| mime.contains(t)) || extensions.contains(&extension.as_str())
    };
    if is_picture(attachment) {
        "gallery"
    } else if either(&["audio/"], &["mp3", "wav", "ogg", "oga", "opus", "m4a", "flac", "aac"]) {
        "file-audio"
    } else if either(&["video/"], &["mp4", "mov", "webm", "mkv", "avi", "m4v"]) {
        "file-video-camera"
    } else if either(
        &["zip", "compressed", "x-tar", "x-7z", "x-rar", "gzip"],
        &["zip", "tar", "gz", "tgz", "7z", "rar", "xz", "bz2", "zst"],
    ) {
        "file-zip"
    } else if either(&["spreadsheet", "ms-excel", "csv"], &["csv", "tsv", "xls", "xlsx", "ods", "numbers"]) {
        "file-spreadsheet"
    } else if either(
        &["json", "javascript", "typescript", "xml", "x-sh", "wasm"],
        &[
            "json", "js", "mjs", "ts", "rs", "py", "go", "c", "h", "cpp", "java", "sh", "html", "css", "xml", "toml", "yaml",
            "yml", "wasm", "sql",
        ],
    ) {
        "file-code"
    } else if either(
        &["text/", "pdf", "document", "msword", "rtf", "opendocument"],
        &["pdf", "txt", "md", "doc", "docx", "odt", "rtf", "pages"],
    ) {
        "file-text"
    } else {
        "file"
    }
}

/// A file as a chip, the way the message box shows it: its miniature (a picture's) or its icon, then its type. It
/// opens the file (a picture in a tab of its own, another file downloads, through the address that says so); its name
/// and size show in its preview, on a hover or a tap (`listen_for_chips`). The text around it flows as it would around
/// a word.
pub fn chip_html(attachment: &Attachment) -> String {
    use crate::markdown::escape;
    let picture = is_picture(attachment);
    let url = if picture { file_url(attachment) } else { download_url(attachment) };
    let name = escape(&attachment.name);
    let face = if picture {
        format!(r#"<img src="{url}" alt="" loading="lazy" draggable="false">"#)
    } else {
        format!(r#"<span class="icon" style="--i:url({})"></span>"#, crate::ui::icon_url(icon_name(attachment)))
    };
    let download = if picture { String::new() } else { format!(r#" download="{name}""#) };
    let target = if picture { r#" target="_blank" rel="noopener""# } else { "" };
    let label = type_label(attachment);
    format!(
        r#"<a class="file-chip" href="{url}"{target}{download} data-file="{id}" data-name="{name}" data-size="{size}" data-type="{label}" data-icon="{icon}"{image} aria-label="{name}"><span class="file-chip-face" aria-hidden="true">{face}</span><span class="file-chip-type" data-type="{label}" aria-hidden="true"></span></a>"#,
        id = attachment.id,
        size = escape(&size_text(attachment.size)),
        label = escape(&label),
        icon = icon_name(attachment),
        image = if picture { r#" data-image="""# } else { "" },
    )
}

/// Files as chips side by side, wrapping like words.
pub fn chips_html(files: &[Attachment]) -> String {
    files.iter().map(chip_html).collect::<Vec<_>>().join(" ")
}

/// Files shown after a text (those not placed in it), as chips on a line of their own that wraps like text.
pub fn chips_view(files: &[Attachment]) -> View {
    if files.is_empty() {
        return view! {};
    }
    let html = chips_html(files);
    view! { div(class="msg-files text-[15px] leading-relaxed", dangerously_set_inner_html=html) }
}

thread_local! {
    /// The preview of a file's chip: its element (made once, on the page's body), and the chip it shows.
    static PREVIEW: RefCell<(Option<web_sys::HtmlElement>, Option<web_sys::Element>)> = const { RefCell::new((None, None)) };
    /// Which wait for a preview is the current one (a mouse resting on a chip): an older one shows nothing.
    static PREVIEW_WAIT: Cell<u32> = const { Cell::new(0) };
    /// What the last press was made with (`mouse`, `touch`, `pen`).
    static LAST_POINTER: RefCell<String> = RefCell::new("mouse".to_owned());
}

/// How long a mouse rests on a chip before its preview shows, in milliseconds (as in the message box).
const HOVER_MS: u32 = 300;

/// The chip of a file an event happened on, if it did on one.
fn chip_at(target: Option<web_sys::EventTarget>) -> Option<web_sys::Element> {
    target?.dyn_into::<web_sys::Element>().ok()?.closest("a.file-chip").ok().flatten()
}

/// Whether an event happened in the preview.
fn in_preview(target: Option<web_sys::EventTarget>) -> bool {
    let Some(node) = target.and_then(|t| t.dyn_into::<web_sys::Node>().ok()) else { return false };
    PREVIEW.with_borrow(|(element, _)| element.as_ref().is_some_and(|e| e.contains(Some(&node))))
}

fn shown_chip() -> Option<web_sys::Element> {
    PREVIEW.with_borrow(|(_, chip)| chip.clone())
}

fn is_shown(chip: &web_sys::Element) -> bool {
    shown_chip().is_some_and(|shown| js_sys::Object::is(&shown, chip))
}

/// Shows a chip's preview over it (under it, without the room above): the file's name and size, then the picture or a
/// card with the file's icon and type. Shown by a tap, a tap on it opens the file.
fn show_preview(chip: &web_sys::Element, tapped: bool) {
    use crate::markdown::escape;
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Some(body) = document.body() else { return };
    let element = match PREVIEW.with_borrow(|(element, _)| element.clone()) {
        Some(element) => element,
        None => {
            let Some(made) = document.create_element("div").ok().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) else {
                return;
            };
            made.set_class_name("file-preview glass");
            let _ = made.set_attribute("role", "tooltip");
            made.set_hidden(true);
            let _ = body.append_child(&made);
            PREVIEW.with_borrow_mut(|(element, _)| *element = Some(made.clone()));
            made
        }
    };
    hide_preview();
    let read = |name: &str| escape(&chip.get_attribute(name).unwrap_or_default());
    let size = read("data-size");
    let size = if size.is_empty() { String::new() } else { format!(r#"<span class="file-preview-size">{size}</span>"#) };
    let shown = if chip.has_attribute("data-image") {
        format!(r#"<img class="file-preview-picture" src="{}" alt="" draggable="false">"#, read("href"))
    } else {
        format!(
            r#"<div class="file-preview-card"><span class="icon" style="--i:url({})"></span><span class="file-preview-type">{}</span></div>"#,
            escape(&crate::ui::icon_url(&chip.get_attribute("data-icon").unwrap_or_else(|| "file".to_owned()))),
            read("data-type"),
        )
    };
    element.set_inner_html(&format!(r#"<div class="file-preview-name"><span>{}</span>{size}</div>{shown}"#, read("data-name")));
    if tapped {
        let _ = element.set_attribute("data-tapped", "");
        let _ = element.set_attribute("aria-label", tr("Open the file"));
    } else {
        let _ = element.remove_attribute("data-tapped");
        let _ = element.remove_attribute("aria-label");
    }
    element.set_hidden(false);
    let _ = chip.set_attribute("data-previewed", "");
    PREVIEW.with_borrow_mut(|(_, shown)| *shown = Some(chip.clone()));
    place_preview();
    // A picture moves the preview once it is in.
    if let Ok(Some(picture)) = element.query_selector("img") {
        let placed = Closure::once_into_js(place_preview);
        let _ = picture.add_event_listener_with_callback("load", placed.unchecked_ref());
    }
}

/// Puts the preview over its chip, centred on it as far as the window allows.
fn place_preview() {
    let Some(window) = web_sys::window() else { return };
    let (Some(element), Some(chip)) = PREVIEW.with_borrow(|(e, c)| (e.clone(), c.clone())) else { return };
    if element.hidden() {
        return;
    }
    let margin = 10.0;
    let gap = 5.0;
    let rect = chip.get_bounding_client_rect();
    let width = f64::from(element.offset_width());
    let height = f64::from(element.offset_height());
    let room_x = window.inner_width().ok().and_then(|w| w.as_f64()).unwrap_or(0.0);
    let left = (rect.left() + rect.width() / 2.0 - width / 2.0).min(room_x - width - margin).max(margin);
    let above = rect.top() - height - gap;
    let top = if above >= margin { above } else { rect.bottom() + gap };
    let _ = element.style().set_property("left", &format!("{left:.0}px"));
    let _ = element.style().set_property("top", &format!("{top:.0}px"));
}

fn hide_preview() {
    PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
    let (element, chip) = PREVIEW.with_borrow_mut(|(element, chip)| (element.clone(), chip.take()));
    if let Some(chip) = chip {
        let _ = chip.remove_attribute("data-previewed");
    }
    if let Some(element) = element.filter(|e| !e.hidden()) {
        element.set_hidden(true);
        element.set_inner_html("");
    }
}

/// Opens a chip's file as a click on it would: a picture in a tab of its own, another file downloaded.
fn open_chip(chip: &web_sys::Element) {
    let Some(window) = web_sys::window() else { return };
    let href = chip.get_attribute("href").unwrap_or_default();
    if href.is_empty() {
        return;
    }
    if chip.has_attribute("data-image") {
        let _ = window.open_with_url_and_target_and_features(&href, "_blank", "noopener");
        return;
    }
    let Some(document) = window.document() else { return };
    let Some(link) = document.create_element("a").ok().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) else {
        return;
    };
    let _ = link.set_attribute("href", &href);
    let _ = link.set_attribute("download", &chip.get_attribute("data-name").unwrap_or_default());
    link.click();
}

/// The previews of the files' chips in messages and live drafts, for the whole page: a mouse resting on a chip shows
/// its preview, and a click opens the file; on a touch screen a tap shows the preview (a tap on it opens the file,
/// elsewhere hides it). One set of listeners for the page's life.
pub fn listen_for_chips() {
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    let on_press = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(|e: web_sys::PointerEvent| {
        LAST_POINTER.with_borrow_mut(|p| *p = e.pointer_type());
        let on_shown = chip_at(e.target()).is_some_and(|chip| is_shown(&chip));
        if !on_shown && !in_preview(e.target()) {
            hide_preview();
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("pointerdown", on_press.as_ref().unchecked_ref(), true);
    on_press.forget(); // lives as long as the page
    // (After the conversation's own: a press that held a message, or a tap that closed its actions, comes no further.)
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(|e: web_sys::MouseEvent| {
        if e.default_prevented() {
            return;
        }
        if in_preview(e.target()) {
            if let Some(chip) = shown_chip() {
                e.prevent_default();
                hide_preview();
                open_chip(&chip);
            }
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        // A click with a mouse, or from the keyboard, opens the file as a link does.
        let mouse = LAST_POINTER.with_borrow(|p| p == "mouse");
        if mouse || e.detail() == 0 {
            hide_preview();
            return;
        }
        e.prevent_default();
        if is_shown(&chip) {
            hide_preview();
        } else {
            show_preview(&chip, true);
        }
    });
    let _ = document.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
    on_click.forget(); // lives as long as the page
    let on_over = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(|e: web_sys::PointerEvent| {
        if e.pointer_type() != "mouse" || e.buttons() != 0 {
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        if is_shown(&chip) {
            return;
        }
        let wait = PREVIEW_WAIT.get().wrapping_add(1);
        PREVIEW_WAIT.set(wait);
        gloo_timers::callback::Timeout::new(HOVER_MS, move || {
            if PREVIEW_WAIT.get() == wait && chip.is_connected() {
                show_preview(&chip, false);
            }
        })
        .forget();
    });
    let _ = document.add_event_listener_with_callback("pointerover", on_over.as_ref().unchecked_ref());
    on_over.forget(); // lives as long as the page
    let on_out = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(|e: web_sys::PointerEvent| {
        if e.pointer_type() != "mouse" {
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        let into = e.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
        if into.is_some_and(|node| chip.contains(Some(&node))) {
            return;
        }
        PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
        if is_shown(&chip) {
            hide_preview();
        }
    });
    let _ = document.add_event_listener_with_callback("pointerout", on_out.as_ref().unchecked_ref());
    on_out.forget(); // lives as long as the page
    // What moves the chip away hides its preview: a scroll anywhere, the window resized, Escape.
    let on_away = Closure::<dyn FnMut(web_sys::Event)>::new(|e: web_sys::Event| {
        let escape = e.dyn_ref::<web_sys::KeyboardEvent>().is_some_and(|k| k.key() == "Escape");
        if e.type_() != "keydown" || escape {
            hide_preview();
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("scroll", on_away.as_ref().unchecked_ref(), true);
    let _ = document.add_event_listener_with_callback("keydown", on_away.as_ref().unchecked_ref());
    let _ = window.add_event_listener_with_callback("resize", on_away.as_ref().unchecked_ref());
    on_away.forget(); // lives as long as the page
}

/// What a message carries besides what its text shows: the files it did not place in its text (all of them, for a
/// message from before files had places, or from a tool that places none), as chips after it, then its voice messages.
/// `placed` says which files its text shows, as it is now.
pub fn attachments_view(
    store: Store,
    message: &Message,
    current: ReadSignal<Option<Message>>,
    placed: ReadSignal<Vec<Id>>,
) -> View {
    if message.attachments.is_empty() {
        return view! {};
    }
    let sender_or_admin = message.author_id == store.me_id()
        || untrack(|| store.may_in(polybius_protocol::access::Act::Moderate, message.channel_id));
    let place = (message.channel_id, message.author_id);
    let files: Vec<Attachment> = message.attachments.iter().filter(|a| a.kind != AttachmentKind::Voice).cloned().collect();
    let left = create_selector(move || {
        placed.with(|placed| files.iter().filter(|a| !placed.contains(&a.id)).cloned().collect::<Vec<_>>())
    });
    let voices = message
        .attachments
        .iter()
        .filter(|a| a.kind == AttachmentKind::Voice)
        .cloned()
        .map(|attachment| voice_player(store, attachment, place, sender_or_admin, current))
        .collect::<Vec<_>>();
    view! {
        (chips_view(&left.get_clone()))
        (voices)
    }
}

/// A voice message: play and pause, a bar whose knob one drags to seek, the speed (1× to 3×), and the transcript. It
/// plays in the app's one player (`player.rs`), so it goes on while the person looks elsewhere, and it starts where they
/// last stopped (`channel` and `author` are its message's).
pub(crate) fn voice_player(
    store: Store,
    attachment: Attachment,
    (channel, author): (Id, Id),
    can_edit: bool,
    current: ReadSignal<Option<Message>>,
) -> View {
    let player = use_context::<Player>();
    let id = attachment.id;
    player.shown(id, channel);
    #[allow(clippy::cast_precision_loss)]
    let recorded = attachment.duration_ms.map_or(0.0, |ms| ms as f64 / 1000.0);
    // While the player holds it, what it says; else where the person stopped.
    let held = create_selector(move || player.holds(id));
    let playing = create_selector(move || held.get() && player.playing.get());
    let position = create_selector(move || if held.get() { player.position.get() } else { player.place(id) });
    // The length measured while recording comes first: a recording made in pieces (or a WebM from MediaRecorder) may
    // tell the browser a wrong length (its first piece's, or none at all), though it plays to its end. The browser's
    // own length serves only when nothing was measured, or when it is longer (a file whose recorder stopped early).
    let duration = create_selector(move || {
        let read = if held.get() { player.duration.get() } else { 0.0 };
        let read = if read.is_finite() { read } else { 0.0 };
        if recorded > 0.0 { recorded.max(read) } else { read }
    });
    let chosen_speed = create_signal(player.speed_for(id));
    let speed = create_selector(move || if held.get() { player.speed.get() } else { chosen_speed.get() });
    let show_text = create_signal(false);
    let editing = create_signal(false);
    let attachment_id = attachment.id;
    // Live: a transcript that arrives (or is corrected) shows without rebuilding the player, which keeps playing.
    let transcript = create_selector(move || {
        current.with(|m| {
            m.as_ref().and_then(|m| m.attachments.iter().find(|a| a.id == attachment_id)).and_then(|a| a.transcript.clone())
        })
    });
    let draft = create_signal(String::new());

    let toggle = move |_| {
        if playing.get_untracked() {
            player.pause();
        } else {
            player.play(Loaded { attachment: id, channel, author }, duration.get_untracked(), speed.get_untracked());
        }
    };
    let next_speed = move |_| {
        let next = (speed.get_untracked() + 1) % VOICE_SPEEDS.len();
        chosen_speed.set(next);
        if held.get_untracked() {
            player.set_speed(next);
        }
    };
    // Seeking: the bar's knob follows a finger or the mouse, pressed anywhere on the bar and dragged, and the arrow keys.
    let dragging = create_signal(false);
    let seek_to = move |seconds: f64| {
        let total = duration.get_untracked();
        if total > 0.0 {
            player.seek(id, seconds.clamp(0.0, total));
        }
    };
    let seek_at = move |e: &web_sys::PointerEvent| {
        let Some(bar) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let rect = bar.get_bounding_client_rect();
        let fraction = ((f64::from(e.client_x()) - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        seek_to(fraction * duration.get_untracked());
    };
    let grab = move |e: web_sys::PointerEvent| {
        if e.button() != 0 {
            return;
        }
        if let Some(bar) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = bar.set_pointer_capture(e.pointer_id());
        }
        dragging.set(true);
        seek_at(&e);
    };
    let drag = move |e: web_sys::PointerEvent| {
        if dragging.get_untracked() {
            seek_at(&e);
        }
    };
    let release = move |_: web_sys::PointerEvent| dragging.set(false);
    let step = move |e: web_sys::KeyboardEvent| {
        let now = position.get_untracked();
        let to = match e.key().as_str() {
            "ArrowLeft" | "ArrowDown" => now - 5.0,
            "ArrowRight" | "ArrowUp" => now + 5.0,
            "Home" => 0.0,
            "End" => duration.get_untracked(),
            _ => return,
        };
        e.prevent_default();
        seek_to(to);
    };
    let save = move |_| {
        let form = EditTranscript { transcript: draft.get_clone() };
        editing.set(false);
        spawn_local(async move {
            if let Err(e) = api::patch::<Message>(&format!("/api/attachments/{id}"), &form).await {
                store.fail(e);
            }
        });
    };
    let fraction = move || {
        let total = duration.get();
        if total > 0.0 { (position.get() / total).clamp(0.0, 1.0) } else { 0.0 }
    };
    let progress = move || format!("width: {:.1}%", fraction() * 100.0);
    let knob_at = move || format!("left: {:.1}%", fraction() * 100.0);
    let small = "btn btn-small";

    view! {
        div(class="w-full max-w-md") {
            div(class="glass-chip flex items-center gap-1 rounded-full py-1/2 pr-1/2 pl-1/2") {
                button(
                    r#type="button",
                    class="btn btn-primary btn-icon",
                    aria-label=move || if playing.get() { tr("Pause") } else { tr("Play") },
                    on:click=toggle,
                ) { (if playing.get() { crate::ui::icon("bold/pause", "h-4 w-4") } else { crate::ui::icon("bold/play", "h-4 w-4") }) }
                div(
                    class="flex h-8 min-w-0 flex-1 cursor-pointer touch-none select-none items-center",
                    role="slider",
                    tabindex="0",
                    aria-label=tr("Position in the voice message"),
                    aria-valuemin="0",
                    aria-valuemax=move || format!("{:.0}", duration.get()),
                    aria-valuenow=move || format!("{:.0}", position.get()),
                    aria-valuetext=move || clock_text(position.get()),
                    on:pointerdown=grab,
                    on:pointermove=drag,
                    on:pointerup=release,
                    on:pointercancel=release,
                    on:keydown=step,
                ) {
                    div(class="pointer-events-none relative h-1.5 w-full rounded-full bg-[var(--hover)]") {
                        div(class="absolute inset-y-0 left-0 rounded-full bg-gradient-to-r from-[var(--pulse-a)] to-[var(--pulse-b)]", style=progress)
                        div(
                            class=move || format!(
                                "absolute top-[50%] -translate-x-1/2 -translate-y-1/2 rounded-full bg-text shadow transition-[width,height] duration-150 {}",
                                if dragging.get() { "h-4 w-4" } else { "h-3 w-3" },
                            ),
                            style=knob_at,
                        )
                    }
                }
                span(class="shrink-0 text-xs tabular-nums text-muted") {
                    (format!("{} / {}", clock_text(position.get()), clock_text(duration.get())))
                }
                button(r#type="button", class="btn btn-small min-w-[3rem] tabular-nums", title=tr("Playback speed"), on:click=next_speed) {
                    (speed_text(VOICE_SPEEDS[speed.get()]))
                }
            }
            div(class="mt-1/3 flex gap-1/3 pl-1/3") {
                button(r#type="button", class=small, on:click=move |_| show_text.set(!show_text.get())) {
                    (if show_text.get() { tr("Hide transcript") } else { tr("Transcript") })
                }
            }
            (if show_text.get() {
                if editing.get() {
                    view! {
                        div(class="mt-1/3 space-y-1") {
                            textarea(class="field text-sm", rows="4", bind:value=draft)
                            div(class="flex gap-1/3") {
                                button(r#type="button", class=small, on:click=save) { (tr("Save")) }
                                button(r#type="button", class=small, on:click=move |_| editing.set(false)) { (tr("Cancel")) }
                            }
                        }
                    }
                } else {
                    let shown = transcript.get_clone();
                    view! {
                        div(class="mt-1/3 space-y-1/3") {
                            (match shown.clone() {
                                Some(text) if !text.is_empty() => view! { p(class="whitespace-pre-wrap text-sm text-text") { (text) } },
                                _ => view! { p(class="text-sm text-faint") { (tr("No transcript yet.")) } },
                            })
                            (if can_edit {
                                view! { button(r#type="button", class=small, on:click=move |_| { draft.set(transcript.get_clone_untracked().unwrap_or_default()); editing.set(true); }) { (tr("Correct it")) } }
                            } else {
                                view! {}
                            })
                        }
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// The callbacks the recorder calls, kept alive as long as the recording.
type RecorderCallbacks = (Closure<dyn FnMut(web_sys::BlobEvent)>, Closure<dyn FnMut()>);

/// How long each piece of a recording is, in milliseconds.
const PIECE_MS: i32 = 1_000;

/// How a recording ends: sent, kept in its place's draft (its message box went away), or thrown away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Send,
    Keep,
    Discard,
}

/// A recording's pieces kept on this device, until it is safe elsewhere (sent, or kept in its draft).
pub struct Pieces {
    place: DraftKey,
    id: u64,
}

impl Pieces {
    pub fn forget(&self) {
        crate::keep::forget_recording(self.place, self.id);
    }
}

thread_local! {
    /// The recordings stopping: kept until the recorder says it stopped (its callbacks must outlive the composer).
    static ENDING: RefCell<Vec<Rc<Recording>>> = const { RefCell::new(Vec::new()) };
}

/// The type the browser records in, known once recording started (Chrome reports none before), else the recorded
/// data's own, else WebM (what Chrome and Firefox record).
fn recorded_type(recorder: &web_sys::MediaRecorder, sample: Option<&web_sys::Blob>) -> String {
    Some(recorder.mime_type())
        .filter(|m| !m.is_empty())
        .or_else(|| sample.map(web_sys::Blob::type_).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| "audio/webm".to_owned())
}

/// How long a recording has run, counting only the time it was not paused.
#[derive(Default)]
struct Clock {
    /// Milliseconds recorded before the current stretch.
    banked: f64,
    /// When the current stretch started (none while paused).
    since: Option<f64>,
}

impl Clock {
    fn total_ms(&self) -> f64 {
        self.banked + self.since.map_or(0.0, |since| js_sys::Date::now() - since)
    }
}

/// A recording under way.
struct Recording {
    /// Which one: its pieces are kept under it.
    id: u64,
    recorder: web_sys::MediaRecorder,
    stream: web_sys::MediaStream,
    end: Rc<Cell<End>>,
    clock: Rc<RefCell<Clock>>,
    _ticker: Interval,
    _closures: RecorderCallbacks,
}

impl Recording {
    fn pause(&self) -> bool {
        let mut clock = self.clock.borrow_mut();
        if clock.since.is_none() || self.recorder.pause().is_err() {
            return false;
        }
        clock.banked = clock.total_ms();
        clock.since = None;
        true
    }

    fn resume(&self) -> bool {
        let mut clock = self.clock.borrow_mut();
        if clock.since.is_some() || self.recorder.resume().is_err() {
            return false;
        }
        clock.since = Some(js_sys::Date::now());
        true
    }

    fn stop(self: &Rc<Self>, end: End) {
        self.end.set(end);
        ENDING.with(|ending| ending.borrow_mut().push(Rc::clone(self)));
        let _ = self.recorder.stop();
        for track in self.stream.get_tracks().iter() {
            if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                track.stop();
            }
        }
    }
}

/// The recorder's state, shared between the composer's buttons. When the composer goes away (another conversation is
/// opened, the thread is closed), the recording stops and waits in the place's draft, and the microphone is released.
#[derive(Clone, Copy)]
pub struct Recorder {
    session: Signal<Option<Rc<Recording>>>,
    /// Whether the microphone is being asked for (a second click then does nothing).
    starting: Signal<bool>,
    /// Seconds recorded so far (paused stretches not counted).
    pub elapsed: Signal<f64>,
    /// Whether the recording is paused.
    pub paused: Signal<bool>,
    /// Whether the recording was thrown away (or sent) while the microphone was still being asked for.
    abandoned: Signal<bool>,
}

impl Recorder {
    pub fn new() -> Self {
        let recorder = Self {
            session: create_signal(None),
            starting: create_signal(false),
            elapsed: create_signal(0.0),
            paused: create_signal(false),
            abandoned: create_signal(false),
        };
        let session = recorder.session;
        on_cleanup(move || {
            if session.is_alive()
                && let Some(recording) = session.get_clone_untracked()
            {
                recording.stop(End::Keep);
            }
        });
        recorder
    }

    /// Asks for the microphone and starts recording in `place`; `done` receives the recording, its length in
    /// milliseconds, whether it is to be sent (else kept in the draft), and its pieces kept on this device, to forget
    /// once it is safe.
    pub fn start(self, store: Store, place: DraftKey, done: impl Fn(web_sys::Blob, i64, bool, Pieces) + 'static) {
        if self.starting.get_untracked() || self.session.with_untracked(Option::is_some) {
            return;
        }
        self.starting.set(true);
        self.elapsed.set(0.0);
        self.paused.set(false);
        self.abandoned.set(false);
        spawn_local(async move {
            let result = self.begin(place, done).await.map(Rc::new);
            // The composer may be gone by now (the microphone prompt can take a while): then nothing is kept.
            if !self.session.is_alive() {
                if let Ok(recording) = result {
                    recording.stop(End::Discard);
                }
                return;
            }
            self.starting.set(false);
            match result {
                // Discarded while the microphone was asked for: it stops at once, nothing recorded.
                Ok(recording) if self.abandoned.get_untracked() => recording.stop(End::Discard),
                Ok(recording) => {
                    self.elapsed.set(0.0);
                    self.paused.set(false);
                    self.session.set(Some(recording));
                }
                Err(problem) => store.notice.set(Some(microphone_problem(&problem))),
            }
        });
    }

    async fn begin(
        self,
        place: DraftKey,
        done: impl Fn(web_sys::Blob, i64, bool, Pieces) + 'static,
    ) -> Result<Recording, JsValue> {
        let window = web_sys::window().ok_or(JsValue::NULL)?;
        let devices = window.navigator().media_devices()?;
        let constraints = web_sys::MediaStreamConstraints::new();
        constraints.set_audio(&JsValue::TRUE);
        let stream: web_sys::MediaStream =
            JsFuture::from(devices.get_user_media_with_constraints(&constraints)?).await?.dyn_into()?;
        let release = |stream: &web_sys::MediaStream| {
            for track in stream.get_tracks().iter() {
                if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                    track.stop();
                }
            }
        };
        let recorder = match web_sys::MediaRecorder::new_with_media_stream(&stream) {
            Ok(recorder) => recorder,
            Err(e) => {
                release(&stream);
                return Err(e);
            }
        };
        let chunks: Rc<RefCell<Vec<web_sys::Blob>>> = Rc::default();
        let end = Rc::new(Cell::new(End::Send));
        let clock = Rc::new(RefCell::new(Clock { banked: 0.0, since: Some(js_sys::Date::now()) }));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = js_sys::Date::now() as u64;

        // Each piece is kept on this device as it comes, with the recording's type and length so far.
        let on_data = {
            let chunks = Rc::clone(&chunks);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            Closure::<dyn FnMut(web_sys::BlobEvent)>::new(move |e: web_sys::BlobEvent| {
                let Some(data) = e.data() else { return };
                let seq = u32::try_from(chunks.borrow().len()).unwrap_or(u32::MAX);
                let mime = recorded_type(&recorder, Some(&data));
                #[allow(clippy::cast_possible_truncation)]
                let ms = clock.borrow().total_ms() as i64;
                crate::keep::keep_piece(place, id, seq, &mime, ms, &data);
                chunks.borrow_mut().push(data);
            })
        };
        let on_stop = {
            let chunks = Rc::clone(&chunks);
            let end = Rc::clone(&end);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            let session = self.session;
            Closure::<dyn FnMut()>::new(move || {
                // This closure belongs to the recording being cleared: it is dropped after it returns, not now.
                let finished = ENDING.with(|ending| {
                    let mut ending = ending.borrow_mut();
                    ending.iter().position(|r| r.id == id).map(|index| ending.remove(index))
                });
                let current = if session.is_alive() {
                    let current = session.get_clone_untracked();
                    session.set(None);
                    current
                } else {
                    None
                };
                spawn_local(async move { drop((finished, current)) });
                let pieces = Pieces { place, id };
                if end.get() == End::Discard {
                    pieces.forget();
                    return;
                }
                let parts = js_sys::Array::new();
                for chunk in chunks.borrow().iter() {
                    parts.push(chunk);
                }
                let mime = recorded_type(&recorder, chunks.borrow().first());
                let options = web_sys::BlobPropertyBag::new();
                options.set_type(&mime);
                match web_sys::Blob::new_with_blob_sequence_and_options(&parts, &options) {
                    #[allow(clippy::cast_possible_truncation)]
                    Ok(blob) => done(blob, clock.borrow().total_ms() as i64, end.get() == End::Send, pieces),
                    Err(_) => pieces.forget(),
                }
            })
        };
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        if let Err(e) = recorder.start_with_time_slice(PIECE_MS) {
            release(&stream);
            return Err(e);
        }
        let elapsed = self.elapsed;
        let ticking = Rc::clone(&clock);
        let ticker = Interval::new(250, move || {
            if elapsed.is_alive() {
                elapsed.set(ticking.borrow().total_ms() / 1000.0);
            }
        });
        Ok(Recording { id, recorder, stream, end, clock, _ticker: ticker, _closures: (on_data, on_stop) })
    }

    /// Pauses the recording (the microphone stays open), or resumes it.
    pub fn toggle_pause(&self) {
        let Some(recording) = self.session.get_clone_untracked() else { return };
        if self.paused.get_untracked() {
            if recording.resume() {
                self.paused.set(false);
            }
        } else if recording.pause() {
            self.paused.set(true);
        }
    }

    /// Whether a recording is under way (paused or not), past the microphone's asking. Not tracked.
    pub fn started(&self) -> bool {
        self.session.with_untracked(Option::is_some)
    }

    /// The recording under way is being sent with words or files (`draft`): they are kept with its pieces on this
    /// device until it is sent (`keep.rs`).
    pub fn send_with(&self, place: DraftKey, draft: &crate::store::Draft) {
        if let Some(recording) = self.session.get_clone_untracked() {
            crate::keep::send_with_recording(place, recording.id, draft);
        }
    }

    /// Whether a recording is starting (the microphone being asked for) or under way.
    pub fn busy(&self) -> bool {
        (self.starting.get() && !self.abandoned.get()) || self.session.with(Option::is_some)
    }

    /// Stops and sends (or, with `cancel`, throws the recording away). Before the recording has started (the
    /// microphone still being asked for), there is nothing to send: it will not start.
    pub fn stop(&self, cancel: bool) {
        match self.session.get_clone_untracked() {
            Some(recording) => recording.stop(if cancel { End::Discard } else { End::Send }),
            None if self.starting.get_untracked() => self.abandoned.set(true),
            None => {}
        }
    }

    pub fn elapsed_text(&self) -> String {
        clock_text(self.elapsed.get())
    }
}

/// What the person is told when recording cannot start, by what the browser said (`problem`, a `DOMException` or
/// another error): each cause its own sentence, so a phone that refuses says why. Logged whole for the console.
fn microphone_problem(problem: &JsValue) -> String {
    let name = js_sys::Reflect::get(problem, &JsValue::from_str("name")).ok().and_then(|n| n.as_string()).unwrap_or_default();
    web_sys::console::warn_2(&JsValue::from_str("The microphone could not start:"), problem);
    let secure = web_sys::window().is_some_and(|w| w.is_secure_context());
    let said = match name.as_str() {
        _ if !secure => "The microphone needs Polybius opened over HTTPS.",
        "NotAllowedError" | "SecurityError" => {
            "The microphone is not allowed here. Allow it for this site in the browser's or the phone's settings, and try again."
        }
        "NotFoundError" | "OverconstrainedError" => "No microphone was found on this device.",
        "NotReadableError" | "AbortError" => "The microphone is busy elsewhere (a call, another app): free it and try again.",
        "NotSupportedError" | "InvalidStateError" | "TypeError" => "This browser cannot record sound here.",
        _ => "The microphone could not start. Try again.",
    };
    tr(said).to_owned()
}
