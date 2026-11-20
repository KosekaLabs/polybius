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

/// A voice message placed in a message's text, where it was recorded: a small pill (play, its bars, its length) that
/// a tap plays or pauses in the app's one player (`listen_for_voice_chips`), its bars filling as it plays; `from`, its
/// message's conversation and author (none in a live draft, where it does not play). Its transcript shows in its
/// preview: a mouse resting on it, or a tap that plays it (`listen_for_chips`); its sender corrects it from there.
pub fn voice_chip_html(attachment: &Attachment, from: Option<(Id, Id)>) -> String {
    #[allow(clippy::cast_precision_loss)]
    let seconds = attachment.duration_ms.map_or(0.0, |ms| ms as f64 / 1000.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let heights = bar_heights(seconds.max(0.0).round() as u64);
    let bars: String =
        heights.iter().step_by(2).map(|h| format!(r#"<span style="height:{:.0}%"></span>"#, h * 100.0)).collect();
    let time = clock_text(seconds);
    let label = crate::markdown::escape(&trf("Voice message, {time}", &[("time", &time)]));
    let from =
        from.map_or_else(String::new, |(channel, author)| format!(r#" data-channel="{channel}" data-author="{author}""#));
    let transcript = attachment
        .transcript
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map_or_else(String::new, |t| format!(r#" data-transcript="{}""#, crate::markdown::escape(t)));
    format!(
        r#"<span class="voice-chip" role="button" tabindex="0" data-voice="{id}" data-ms="{ms}"{from}{transcript} data-length="{time}" aria-label="{label}"><span class="voice-chip-play" aria-hidden="true"></span><span class="voice-chip-bars" aria-hidden="true"><span class="voice-chip-line faint">{bars}</span><span class="voice-chip-line full">{bars}</span></span><span class="voice-chip-time">{time}</span></span>"#,
        id = attachment.id,
        ms = attachment.duration_ms.unwrap_or(0),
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
    /// The transcript a pill's preview hands to its correction (`transcript_editor`), as it was then.
    static TO_CORRECT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// How long a mouse rests on a chip before its preview shows, in milliseconds (as in the message box).
const HOVER_MS: u32 = 300;

/// How long a preview one may act in stays once the mouse leaves its chip, to be reached across the gap, in
/// milliseconds.
const LEAVE_MS: u32 = 250;

/// The chip of a file an event happened on, if it did on one.
fn chip_at(target: Option<web_sys::EventTarget>) -> Option<web_sys::Element> {
    target?.dyn_into::<web_sys::Element>().ok()?.closest("a.file-chip, .voice-chip").ok().flatten()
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
fn show_preview(store: Store, chip: &web_sys::Element, tapped: bool) {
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
            // Placed again whenever its size changes (its picture in, its words wrapping), whatever changed it, so
            // it never stays where a smaller preview stood.
            let resized = Closure::<dyn FnMut()>::new(place_preview);
            if let Ok(observer) = web_sys::ResizeObserver::new(resized.as_ref().unchecked_ref()) {
                observer.observe(&made);
            }
            resized.forget(); // lives as long as the page, as the preview does
            PREVIEW.with_borrow_mut(|(element, _)| *element = Some(made.clone()));
            made
        }
    };
    hide_preview();
    let read = |name: &str| escape(&chip.get_attribute(name).unwrap_or_default());
    // A voice message's: its length, and its transcript, which its sender (or whoever moderates there) may correct.
    if chip.has_attribute("data-voice") {
        let said = if chip.has_attribute("data-transcript") {
            format!(r#"<p class="file-preview-transcript">{}</p>"#, read("data-transcript"))
        } else {
            format!(r#"<p class="file-preview-transcript faint">{}</p>"#, escape(tr("No transcript yet.")))
        };
        let correct = if may_correct(store, chip) {
            let _ = element.set_attribute("data-correctable", "");
            format!(
                r#"<button type="button" class="btn btn-small file-preview-correct" data-correct>{}</button>"#,
                escape(tr("Correct it"))
            )
        } else {
            String::new()
        };
        let name = escape(tr("Voice message"));
        element.set_inner_html(&format!(
            r#"<div class="file-preview-name"><span>{name}</span><span class="file-preview-size">{}</span></div>{said}{correct}"#,
            read("data-length")
        ));
        let _ = element.remove_attribute("data-tapped");
        let _ = element.remove_attribute("aria-label");
        element.set_hidden(false);
        let _ = chip.set_attribute("data-previewed", "");
        PREVIEW.with_borrow_mut(|(_, shown)| *shown = Some(chip.clone()));
        place_preview();
        return;
    }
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
}

/// Puts the preview over its chip, centred on it as far as the window allows; under it when the room above, in the
/// part of the page one sees (on a phone, above the keyboard), is too small for it.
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
    // The part of the page one sees, in the page's own coordinates (a phone's keyboard takes the rest).
    let (seen_top, seen_left, seen_width) = match window.visual_viewport() {
        Some(seen) => (seen.offset_top(), seen.offset_left(), seen.width()),
        None => (0.0, 0.0, window.inner_width().ok().and_then(|w| w.as_f64()).unwrap_or(0.0)),
    };
    let left =
        (rect.left() + rect.width() / 2.0 - width / 2.0).min(seen_left + seen_width - width - margin).max(seen_left + margin);
    let above = rect.top() - height - gap;
    let below = above < seen_top + margin;
    let top = if below { rect.bottom() + gap } else { above };
    let style = element.style();
    let _ = style.set_property("left", &format!("{left:.0}px"));
    let _ = style.set_property("top", &format!("{top:.0}px"));
    let _ = if below { element.set_attribute("data-below", "") } else { element.remove_attribute("data-below") };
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
        let _ = element.remove_attribute("data-correctable");
    }
}

/// Whether the preview shown is one to act in (a transcript to correct): a mouse may go from its chip into it.
fn preview_correctable() -> bool {
    PREVIEW.with_borrow(|(element, _)| element.as_ref().is_some_and(|e| !e.hidden() && e.has_attribute("data-correctable")))
}

/// Hides the preview a moment from now, unless the mouse comes back to it or its chip first (`PREVIEW_WAIT`).
fn hide_preview_soon() {
    let wait = PREVIEW_WAIT.get().wrapping_add(1);
    PREVIEW_WAIT.set(wait);
    gloo_timers::callback::Timeout::new(LEAVE_MS, move || {
        if PREVIEW_WAIT.get() == wait {
            hide_preview();
        }
    })
    .forget();
}

/// Whether the person here may correct the transcript of the voice message `chip` (placed in a sent message): its
/// sender, or whoever moderates its conversation, as the server allows.
fn may_correct(store: Store, chip: &web_sys::Element) -> bool {
    let number = |name: &str| chip.get_attribute(name).and_then(|v| v.parse::<Id>().ok());
    let (Some(channel), Some(author)) = (number("data-channel"), number("data-author")) else { return false };
    author == store.me_id() || untrack(|| store.may_in(polybius_protocol::access::Act::Moderate, channel))
}

/// The transcript of the voice message `id`, as its pill's preview showed it, to correct: saved, every message holding
/// it shows the new one.
pub fn transcript_editor(store: Store, id: Id) -> View {
    let draft = create_signal(TO_CORRECT.with_borrow(Clone::clone));
    let close = move || store.dialog.set(None);
    let save = move |_| {
        let form = EditTranscript { transcript: draft.get_clone_untracked() };
        close();
        spawn_local(async move {
            if let Err(e) = api::patch::<Message>(&format!("/api/attachments/{id}"), &form).await {
                store.fail(e);
            }
        });
    };
    let small = "btn btn-small";
    view! {
        div(class="space-y-1") {
            textarea(class="field text-sm", rows="6", aria-label=tr("Transcript"), bind:value=draft)
            div(class="flex justify-end gap-1/3") {
                button(r#type="button", class=small, on:click=move |_| close()) { (tr("Cancel")) }
                button(r#type="button", class=small, on:click=save) { (tr("Save")) }
            }
        }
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
pub fn listen_for_chips(store: Store) {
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
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if e.default_prevented() {
            return;
        }
        if in_preview(e.target()) {
            // A voice message's: its transcript, to correct in a dialog of its own.
            if let Some(chip) = shown_chip().filter(|chip| chip.has_attribute("data-voice")) {
                let correct = e
                    .target()
                    .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                    .and_then(|t| t.closest("[data-correct]").ok().flatten())
                    .is_some();
                let id = chip.get_attribute("data-voice").and_then(|v| v.parse::<Id>().ok());
                if let Some(id) = id.filter(|_| correct) {
                    e.prevent_default();
                    TO_CORRECT.with_borrow_mut(|t| *t = chip.get_attribute("data-transcript").unwrap_or_default());
                    hide_preview();
                    store.dialog.set(Some(crate::store::Dialog::Transcript(id)));
                }
                return;
            }
            if let Some(chip) = shown_chip() {
                e.prevent_default();
                hide_preview();
                open_chip(&chip);
            }
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        let mouse = LAST_POINTER.with_borrow(|p| p == "mouse");
        // A voice message's plays (`player::listen_for_voice_chips`); a tap shows its transcript while it plays, and
        // the next one, which pauses it, hides it.
        if chip.has_attribute("data-voice") {
            if mouse || is_shown(&chip) {
                hide_preview();
            } else {
                show_preview(store, &chip, false);
            }
            return;
        }
        // A click with a mouse, or from the keyboard, opens the file as a link does.
        if mouse || e.detail() == 0 {
            hide_preview();
            return;
        }
        e.prevent_default();
        if is_shown(&chip) {
            hide_preview();
        } else {
            show_preview(store, &chip, true);
        }
    });
    let _ = document.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
    on_click.forget(); // lives as long as the page
    let on_over = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        if e.pointer_type() != "mouse" || e.buttons() != 0 {
            return;
        }
        // Back on the preview one acts in, or on its chip: it stays.
        if in_preview(e.target()) {
            PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        if is_shown(&chip) {
            PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
            return;
        }
        let wait = PREVIEW_WAIT.get().wrapping_add(1);
        PREVIEW_WAIT.set(wait);
        gloo_timers::callback::Timeout::new(HOVER_MS, move || {
            if PREVIEW_WAIT.get() == wait && chip.is_connected() {
                show_preview(store, &chip, false);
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
        let into = e.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
        let into_preview = in_preview(e.related_target());
        // Out of a preview one acts in, elsewhere than its chip: it goes a moment later.
        if in_preview(e.target()) {
            let to_chip = shown_chip().is_some_and(|chip| into.as_ref().is_some_and(|node| chip.contains(Some(node))));
            if !into_preview && !to_chip {
                hide_preview_soon();
            }
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        if into.is_some_and(|node| chip.contains(Some(&node))) {
            return;
        }
        PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
        if is_shown(&chip) {
            // (One it can be acted in stays a moment, for the mouse to reach it.)
            if preview_correctable() {
                if !into_preview {
                    hide_preview_soon();
                }
            } else {
                hide_preview();
            }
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
/// message from before files had places, or from a tool that places none), as chips after it, then its voice messages
/// not placed (as their full players).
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
    // (The voice messages its text does not place, as their full players: one alone, or one from before they had
    // places.)
    let message_id = message.id;
    let all_voices: Vec<Attachment> = message.attachments.iter().filter(|a| a.kind == AttachmentKind::Voice).cloned().collect();
    let apart = create_selector(move || {
        placed.with(|placed| all_voices.iter().filter(|a| !placed.contains(&a.id)).map(|a| a.id).collect::<Vec<_>>())
    });
    view! {
        (chips_view(&left.get_clone()))
        Keyed(
            list=apart,
            view=move |id| {
                let attachment = current.with_untracked(|m| {
                    m.as_ref().filter(|m| m.id == message_id).and_then(|m| m.attachments.iter().find(|a| a.id == id).cloned())
                });
                match attachment {
                    Some(attachment) => voice_player(store, attachment, place, sender_or_admin, current),
                    None => view! {},
                }
            },
            key=|id| *id,
        )
    }
}

/// How many bars a voice message's face shows: its scrubbing line.
const VOICE_BARS: usize = 28;

/// The heights of a voice message's bars (a fraction of the line's height), a fixed rhythm drawn from `seed` (its
/// length in whole seconds, known alike before and after it is sent) so a recording keeps its own once sent: not its
/// sound, which nothing here measures, but a waveform's look.
fn bar_heights(seed: u64) -> Vec<f64> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..VOICE_BARS)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            #[allow(clippy::cast_precision_loss)]
            let noise = (state % 1000) as f64 / 1000.0;
            #[allow(clippy::cast_precision_loss)]
            let swell = (i as f64 / VOICE_BARS as f64 * std::f64::consts::PI).sin();
            (0.3 + 0.35 * swell + 0.35 * noise).clamp(0.25, 1.0)
        })
        .collect()
}

/// A voice message's face, in its message (`voice_player`): a pill with what is left to hear, play and pause, its bars (pressed anywhere and dragged,
/// or moved with the arrow keys, they scrub to that point; what has played shows full, the rest faint), its length,
/// and `trailing` (its speed). `seek` takes seconds.
pub(crate) fn voice_face(
    playing: ReadSignal<bool>,
    position: ReadSignal<f64>,
    duration: ReadSignal<f64>,
    toggle: impl Fn() + Copy + 'static,
    seek: impl Fn(f64) + Copy + 'static,
    trailing: View,
) -> View {
    let dragging = create_signal(false);
    let seek_to = move |seconds: f64| {
        let total = duration.get_untracked();
        if total > 0.0 {
            seek(seconds.clamp(0.0, total));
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
    let fraction = move || {
        let total = duration.get();
        if total > 0.0 { (position.get() / total).clamp(0.0, 1.0) } else { 0.0 }
    };
    let played = move || format!("clip-path: inset(0 {:.2}% 0 0)", (1.0 - fraction()) * 100.0);
    let bars = |heights: &[f64]| {
        heights
            .iter()
            .map(|h| {
                let style = format!("height: {:.0}%", h * 100.0);
                view! { span(style=style) }
            })
            .collect::<Vec<_>>()
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let heights = bar_heights(duration.get_untracked().max(0.0).round() as u64);
    let (faint, full) = (bars(&heights), bars(&heights));
    // Left of play, what is left to hear (counting down as it plays); right of the bars, its whole length.
    let left = move || clock_text((duration.get() - position.get()).max(0.0));
    let length = move || clock_text(duration.get());
    view! {
        div(class="voice-face") {
            span(class="voice-time voice-left", aria-label=tr("Time left")) { (left()) }
            button(
                r#type="button",
                class="voice-play",
                aria-label=move || if playing.get() { tr("Pause") } else { tr("Play") },
                title=move || if playing.get() { tr("Pause") } else { tr("Play") },
                on:click=move |_| toggle(),
            ) { (if playing.get() { crate::ui::icon("bold/pause", "h-3 w-3") } else { crate::ui::icon("bold/play", "h-3 w-3") }) }
            div(
                class=move || if dragging.get() { "voice-bars dragging" } else { "voice-bars" },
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
                span(class="voice-bars-line faint", aria-hidden="true") { (faint) }
                span(class="voice-bars-line full", aria-hidden="true", style=played) { (full) }
            }
            span(class="voice-time", aria-label=tr("Length")) { (length()) }
            (trailing)
        }
    }
}

/// A voice message: its face (`voice_face`: play and pause, its bars to scrub, its time), the speed (1× to 3×), and
/// the transcript. It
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
    // The length the server measured from its sound is the length: a recording made in pieces (or a WebM from
    // MediaRecorder) may tell the browser a wrong one (its first piece's, or none at all), though it plays to its end.
    // The browser's own length serves only when the server has none.
    let duration = create_selector(move || {
        if recorded > 0.0 {
            return recorded;
        }
        let read = if held.get() { player.duration.get() } else { 0.0 };
        if read.is_finite() { read } else { 0.0 }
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

    let toggle = move |(): ()| {
        if playing.get_untracked() {
            player.pause();
        } else {
            player.play(Loaded { attachment: id, channel, author }, duration.get_untracked(), speed.get_untracked());
        }
    };
    let next_speed = move |_: web_sys::MouseEvent| {
        let next = (speed.get_untracked() + 1) % VOICE_SPEEDS.len();
        chosen_speed.set(next);
        if held.get_untracked() {
            player.set_speed(next);
        }
    };
    let seek = move |seconds: f64| player.seek(id, seconds);
    let speed_button = view! {
        button(r#type="button", class="voice-speed", title=tr("Playback speed"), on:click=next_speed) {
            (speed_text(VOICE_SPEEDS[speed.get()]))
        }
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
    let face = voice_face(playing, position, duration, move || toggle(()), seek, speed_button);
    let small = "btn btn-small";

    view! {
        div(class="voice-message") {
            (face)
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
        // (What was recorded since the last piece comes as a piece now, so it can be heard back at once.)
        let _ = self.recorder.request_data();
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
        crate::player::microphone(false);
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
        // (The audio session made one that records first: once a voice message has played, Safari's refuses it.)
        crate::player::microphone(true);
        let asked = async {
            JsFuture::from(devices.get_user_media_with_constraints(&constraints)?).await?.dyn_into::<web_sys::MediaStream>()
        };
        let stream: web_sys::MediaStream = match asked.await {
            Ok(stream) => stream,
            Err(e) => {
                crate::player::microphone(false);
                return Err(e);
            }
        };
        let release = |stream: &web_sys::MediaStream| {
            for track in stream.get_tracks().iter() {
                if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                    track.stop();
                }
            }
            crate::player::microphone(false);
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
            // (Its length to the moment: the ticker may be a moment behind.)
            self.elapsed.set(recording.clock.borrow().total_ms() / 1000.0);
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
    /// Ends the recording, kept in its place's draft: in the message box, where the caret is, as its pill.
    pub fn keep(&self) {
        if let Some(recording) = self.session.get_clone_untracked() {
            recording.stop(End::Keep);
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voice_message_keeps_its_bars_once_sent() {
        // Drawn from its length in whole seconds: the same before and after it is sent.
        assert_eq!(bar_heights(12), bar_heights(12));
        assert_ne!(bar_heights(12), bar_heights(13));
        for seed in [0, 1, 7, 600] {
            let bars = bar_heights(seed);
            assert_eq!(bars.len(), VOICE_BARS);
            assert!(bars.iter().all(|h| (0.25..=1.0).contains(h)), "{bars:?}");
        }
    }
}
