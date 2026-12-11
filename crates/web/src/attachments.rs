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
use polybius_protocol::{Attachment, AttachmentKind, Id, Message, VOICE_SPEEDS};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::{decimal, tr, trf},
    player::Player,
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

pub(crate) fn clock_text(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 { seconds.round() as i64 } else { 0 };
    format!("{}:{:02}", s / 60, s % 60)
}

pub(crate) fn speed_text(speed: f64) -> String {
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

/// Whether a file is a PDF, shown as a page: its first page, drawn by the server (`GET /api/files/{id}/page`).
fn is_pdf(attachment: &Attachment) -> bool {
    attachment.mime.to_ascii_lowercase().starts_with("application/pdf") || extension_of(&attachment.name) == "pdf"
}

/// The address of a PDF's first page, drawn.
pub fn page_url(id: Id) -> String {
    api::ws_path(&format!("/api/files/{id}/page"))
}

/// Whether a file shows as a page (a Markdown document or a PDF), not a picture.
pub fn shows_page(attachment: &Attachment) -> bool {
    matches!(look_of(attachment), Look::Pdf | Look::Markdown | Look::Text)
}

/// Whether a file is a Markdown document, shown as a page: its miniature, and its beginning in its preview.
fn is_markdown(attachment: &Attachment) -> bool {
    let mime = attachment.mime.to_ascii_lowercase();
    mime.starts_with("text/markdown") || matches!(extension_of(&attachment.name).as_str(), "md" | "markdown")
}

/// How much of a Markdown document its miniature and preview show (its beginning), in bytes.
const PAGE_BYTES: usize = 6000;

thread_local! {
    /// The Markdown documents' beginnings, rendered, by file (none while it is fetched).
    static PAGES: RefCell<std::collections::HashMap<Id, Option<String>>> = RefCell::new(std::collections::HashMap::new());
}

/// A Markdown document's beginning, rendered, if it was fetched; else it is fetched (once), and every miniature of it
/// on the page (`[data-page-of]`) is filled once it is there.
///
/// (A miniature's HTML never holds it: a page's blocks, its titles and paragraphs, inside a miniature standing in a
/// message's paragraph would make the browser close that paragraph, and the miniature with it, as it reads the HTML,
/// the rest of the page spilling out into the conversation. It goes into the miniature as the miniature's own HTML,
/// once the miniature is on the page: `fill_pages`.)
fn page_of(attachment: &Attachment, look: Look) -> Option<String> {
    let id = attachment.id;
    if let Some(known) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) {
        return known;
    }
    // Nothing is fetched outside a browser (the tests).
    if !cfg!(target_arch = "wasm32") {
        return None;
    }
    PAGES.with_borrow_mut(|pages| pages.insert(id, None));
    let path = format!("/api/files/{id}/page");
    spawn_local(async move {
        let Ok(bytes) = api::get_bytes(&path).await else {
            PAGES.with_borrow_mut(|pages| pages.remove(&id));
            return;
        };
        let html = match look {
            Look::Markdown => crate::markdown::render(&beginning(&bytes), &[], None),
            _ => crate::markdown::escape(&beginning(&bytes)),
        };
        PAGES.with_borrow_mut(|pages| pages.insert(id, Some(html.clone())));
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
        if let Ok(found) = document.query_selector_all(&format!("[data-page-of=\"{id}\"]")) {
            for i in 0..found.length() {
                if let Some(element) = found.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                    element.set_inner_html(&html);
                }
            }
        }
    });
    None
}

/// Fills the miniatures of documents under `root` (`root` too) that are still empty with their beginning, if it was
/// fetched (else it fills them as it arrives: `page_of`).
fn fill_pages(root: &web_sys::Element) {
    let fill = |element: &web_sys::Element| {
        if !element.inner_html().is_empty() {
            return;
        }
        let Some(id) = element.get_attribute("data-page-of").and_then(|id| Id::parse(&id)) else { return };
        if let Some(Some(html)) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) {
            element.set_inner_html(&html);
        }
    };
    if root.has_attribute("data-page-of") {
        fill(root);
    }
    if let Ok(found) = root.query_selector_all("[data-page-of]") {
        for i in 0..found.length() {
            if let Some(element) = found.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                fill(&element);
            }
        }
    }
}

/// A document's beginning: its first `PAGE_BYTES`, cut between two characters.
fn beginning(bytes: &[u8]) -> String {
    let mut end = bytes.len().min(PAGE_BYTES);
    while end > 0 && end < bytes.len() && (bytes[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    String::from_utf8_lossy(&bytes[..end]).into_owned()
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

/// How a file shows, in a message as in the message box (`prompt.js`, `lookOf`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A picture, as its miniature.
    Picture,
    /// A video, as a picture: its first frame.
    Video,
    /// A PDF, as a small page: its first page, drawn by the server.
    Pdf,
    /// A Markdown document, as a small page: its beginning, rendered.
    Markdown,
    /// Plain text or code, as a small page: its beginning, as written.
    Text,
    /// Sound (not a voice message): a player of its own.
    Audio,
    /// Anything else: a square with the icon of its kind and its type.
    Tile,
}

pub fn look_of(attachment: &Attachment) -> Look {
    let mime = attachment.mime.to_ascii_lowercase();
    let extension = extension_of(&attachment.name);
    if is_picture(attachment) {
        Look::Picture
    } else if attachment.kind == AttachmentKind::File && mime.starts_with("video/") {
        Look::Video
    } else if attachment.kind == AttachmentKind::File && mime.starts_with("audio/") {
        Look::Audio
    } else if is_pdf(attachment) {
        Look::Pdf
    } else if is_markdown(attachment) {
        Look::Markdown
    } else if mime.starts_with("text/") || polybius_protocol::TEXT_EXTENSIONS.contains(&extension.as_str()) {
        Look::Text
    } else {
        Look::Tile
    }
}

/// A file as a chip, the way the message box shows it, standing in the text as a picture in a document does: a
/// picture's miniature, a video's first frame, a document's page (a PDF's first page, a Markdown document's or a text's
/// beginning), or a square with the icon of its kind and its type; sound has its own player (`audio_chip_html`). A
/// click opens a picture or a video in a tab of its own, and shows any other file's preview; its name and size show in
/// its preview, on a hover or a tap (`listen_for_chips`). Only the round glass button in its top corner downloads it,
/// whatever it is (`download_from`).
pub fn chip_html(attachment: &Attachment) -> String {
    use crate::markdown::escape;
    let look = look_of(attachment);
    if look == Look::Audio {
        return audio_chip_html(attachment);
    }
    let shown_inline = matches!(look, Look::Picture | Look::Video);
    let url = if shown_inline { file_url(attachment) } else { download_url(attachment) };
    let name = escape(&attachment.name);
    let label = type_label(attachment);
    let icon = |name: &str| format!(r#"<span class="icon" style="--i:url({})"></span>"#, crate::ui::icon_url(name));
    let face = match look {
        Look::Picture => format!(r#"<img src="{url}" alt="" loading="lazy" draggable="false">"#),
        // Its first frame (the address's `#t` makes every browser draw one), a play glyph over it.
        Look::Video => format!(
            r#"<video src="{url}#t=0.1" muted playsinline preload="metadata" disablepictureinpicture tabindex="-1"></video><span class="file-chip-glyph" aria-hidden="true"></span>"#
        ),
        // A page: the PDF's first page, drawn; its icon under it, in case it cannot be (`listen_for_chips`).
        Look::Pdf => format!(
            r#"<span class="file-page file-page-pdf">{}<img src="{}" alt="" loading="lazy" draggable="false"></span>"#,
            icon(icon_name(attachment)),
            page_url(attachment.id),
        ),
        // A page: the document's beginning, small, standing as a picture's miniature does.
        Look::Markdown | Look::Text => format!(
            r#"<span class="file-page"><span class="file-page-text{}" data-page-of="{}">{}</span></span>"#,
            if look == Look::Markdown { " message-body" } else { " file-page-code" },
            attachment.id,
            // (Fetched now if it was not yet; it goes in once the miniature is on the page: `page_of`.)
            page_of(attachment, look).map(|_| "").unwrap_or_default()
        ),
        Look::Tile | Look::Audio => {
            format!(r#"<span class="file-tile">{}<span class="file-tile-type">{}</span></span>"#, icon(icon_name(attachment)), escape(&label))
        }
    };
    let download = if shown_inline { String::new() } else { format!(r#" download="{name}""#) };
    let target = if shown_inline { r#" target="_blank" rel="noopener""# } else { "" };
    let shape = match look {
        Look::Picture => r#" data-image="""#,
        Look::Video => r#" data-image="" data-video="""#,
        Look::Pdf | Look::Markdown | Look::Text => r#" data-page="""#,
        Look::Tile | Look::Audio => r#" data-tile="""#,
    };
    format!(
        r#"<a class="file-chip" href="{url}"{target}{download} data-file="{id}" data-name="{name}" data-size="{size}" data-type="{label}" data-icon="{icon}"{shape} aria-label="{name}"><span class="file-chip-face" aria-hidden="true">{face}</span><span class="file-chip-type" data-type="{label}" aria-hidden="true"></span><span class="file-chip-download btn-glass" role="button" data-download="{save}" aria-label="{save_label}" title="{save_label}"></span></a>"#,
        id = attachment.id,
        save = escape(&download_url(attachment)),
        save_label = escape(&trf("Download {name}", &[("name", &attachment.name)])),
        size = escape(&size_text(attachment.size)),
        label = escape(&label),
        icon = icon_name(attachment),
    )
}

/// A sound file's element (an MP3, say: not a voice message), the same in a message as in the message box
/// (`prompt.js`, `drawAudio`): play (pause while it plays), where it is and its length (no limit to it), a line to seek
/// along, its speed, and its type, which downloads it. No bars and no transcript: an agent transcribes it with its own
/// tool, if asked. It plays in the page's player for sound files (`public/audio/files.js`), streamed.
pub fn audio_chip_html(attachment: &Attachment) -> String {
    use crate::markdown::escape;
    #[allow(clippy::cast_precision_loss)]
    let seconds = attachment.duration_ms.map_or(0.0, |ms| ms as f64 / 1000.0).max(0.0);
    let total = if seconds > 0.0 { long_clock_text(seconds) } else { "–:––".to_owned() };
    let name = escape(&attachment.name);
    let play = escape(tr("Play"));
    let speed_label = escape(tr("Playback speed"));
    let position = escape(&trf("Position in {name}", &[("name", &attachment.name)]));
    let download = escape(&trf("Download {name}", &[("name", &attachment.name)]));
    format!(
        concat!(
            r#"<span class="audio-chip" role="group" data-audio="{src}" data-ms="{ms}" data-file="{id}" data-name="{name}" data-size="{size}" aria-label="{name}" style="--played:0">"#,
            r#"<button type="button" class="audio-chip-play" data-part="play" aria-label="{play}" title="{play}"></button>"#,
            r#"<span class="audio-chip-time"><span data-part="at">0:00</span> / <span data-part="total">{total}</span></span>"#,
            r#"<span class="audio-chip-track" data-part="track" role="slider" tabindex="0" aria-label="{position}" aria-valuemin="0" aria-valuemax="{max:.0}" aria-valuenow="0"><span class="audio-chip-line"></span></span>"#,
            r#"<button type="button" class="audio-chip-speed" data-part="speed" aria-label="{speed_label}" title="{speed_label}">1×</button>"#,
            r#"<a class="audio-chip-download" data-part="download" href="{href}" download="{name}" aria-label="{download}" title="{download}"></a>"#,
            r#"</span>"#,
        ),
        src = escape(&file_url(attachment)),
        ms = attachment.duration_ms.unwrap_or(0),
        id = attachment.id,
        name = name,
        size = escape(&size_text(attachment.size)),
        play = play,
        total = total,
        position = position,
        max = seconds,
        speed_label = speed_label,
        href = escape(&download_url(attachment)),
        download = download,
    )
}

/// A length as a sound file shows it: `3:24`, `1:02:09` past an hour.
pub(crate) fn long_clock_text(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let s = if seconds.is_finite() && seconds > 0.0 { seconds.floor() as i64 } else { 0 };
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// A voice message's element, the same wherever it shows (alone in its message, placed in its text where it was
/// recorded, in notes to self; the message box draws its own alike): a pill with play (pause while it plays) holding
/// what is left to hear (its length before it plays; its figures all as wide, and a voice message never past 9:59,
/// so it never changes size), its bars (pressed and dragged, they go to that point; what has played shows full, the rest faint,
/// `--played` from 0 to 1), its speed (as wide for every speed), and its transcript's button, which opens the
/// transcript in a menu (`listen_for_chips`), to read: it is corrected only before it is sent, in the message box.
/// It plays in the app's one player (`player::listen_for_voice_chips`), which keeps it showing as it goes; `from`:
/// its message's conversation and author (none in a live draft, where it does not play). Each part says what it is
/// (`data-part`).
pub fn voice_chip_html(attachment: &Attachment, from: Option<(Id, Id)>) -> String {
    use crate::markdown::escape;
    #[allow(clippy::cast_precision_loss)]
    let seconds = attachment.duration_ms.map_or(0.0, |ms| ms as f64 / 1000.0).max(0.0);
    let (playing, at, speed) = crate::player::state_for(attachment.id);
    let at = if seconds > 0.0 { at.clamp(0.0, seconds) } else { 0.0 };
    let played = if seconds > 0.0 { at / seconds } else { 0.0 };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let heights = bar_heights(seconds.round() as u64);
    let bars: String = heights.iter().map(|h| format!(r#"<span style="height:{:.0}%"></span>"#, h * 100.0)).collect();
    let time = clock_text(seconds);
    let label = escape(&trf("Voice message, {time}", &[("time", &time)]));
    let from =
        from.map_or_else(String::new, |(channel, author)| format!(r#" data-channel="{channel}" data-author="{author}""#));
    let transcript = attachment
        .transcript
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map_or_else(String::new, |t| format!(r#" data-transcript="{}""#, escape(t)));
    let play = escape(if playing { tr("Pause") } else { tr("Play") });
    let speed_label = escape(tr("Playback speed"));
    let said = escape(tr("Transcript"));
    format!(
        concat!(
            r#"<span class="voice-chip" role="group" data-voice="{id}" data-ms="{ms}"{from}{transcript}{playing} data-length="{time}" aria-label="{label}" style="--played:{played:.3}">"#,
            r#"<button type="button" class="voice-chip-play" data-part="play" aria-label="{play}" title="{play}"><span class="voice-chip-time" data-part="left" aria-hidden="true">{left}</span></button>"#,
            r#"<span class="voice-chip-bars" data-part="bars" role="slider" tabindex="0" aria-label="{position}" aria-valuemin="0" aria-valuemax="{max:.0}" aria-valuenow="{at:.0}" aria-valuetext="{at_text}">"#,
            r#"<span class="voice-chip-line faint" aria-hidden="true">{bars}</span><span class="voice-chip-line full" aria-hidden="true">{bars}</span></span>"#,
            r#"<button type="button" class="voice-chip-speed" data-part="speed" aria-label="{speed_label}" title="{speed_label}">{speed}</button>"#,
            r#"<button type="button" class="voice-chip-text" data-part="text" aria-haspopup="dialog" aria-label="{said}" title="{said}"></button>"#,
            r#"</span>"#,
        ),
        id = attachment.id,
        ms = attachment.duration_ms.unwrap_or(0),
        from = from,
        transcript = transcript,
        time = time,
        label = label,
        played = played,
        play = play,
        at = at,
        bars = bars,
        speed_label = speed_label,
        said = said,
        playing = if playing { " data-playing" } else { "" },
        left = clock_text(seconds - at),
        position = escape(tr("Position in the voice message")),
        max = seconds,
        at_text = clock_text(at),
        speed = speed_text(VOICE_SPEEDS[speed.min(VOICE_SPEEDS.len() - 1)]),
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
    /// The voice attachment id (`data-voice`) whose transcript menu is currently open, so DOM redraws (live chunks ->
    /// final timestamped transcript, or `sending.rs` -> real message) rebind and update in place without closing.
    static SHOWN_VOICE: RefCell<Option<String>> = const { RefCell::new(None) };
    /// What the open transcript menu's text was last drawn from (`said_html`'s output), so a redraw is made only when
    /// the transcript changed: the browser serialises what it was given otherwise (`&#39;` back as `'`, a non-breaking
    /// space as `&nbsp;`), so the menu's own `innerHTML` can never tell.
    static SHOWN_SAID: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Pending touch tap on a voice chip's transcript button: `(voice_id, pointer_id, x, y)`. Handled on `pointerup`
    /// so tapping on phone never fails if the chip redraws mid-tap or the thumb rolls slightly.
    static TEXT_TAP: RefCell<Option<(String, i32, i32, i32)>> = const { RefCell::new(None) };
    /// Timestamp (ms) when `TEXT_TAP` last toggled a transcript menu, to ignore the browser's trailing synthetic click.
    static TEXT_TOGGLED_AT: Cell<f64> = const { Cell::new(0.0) };
    /// Which wait for a preview is the current one (a mouse resting on a chip): an older one shows nothing.
    static PREVIEW_WAIT: Cell<u32> = const { Cell::new(0) };
    /// What the last press was made with (`mouse`, `touch`, `pen`).
    static LAST_POINTER: RefCell<String> = RefCell::new("mouse".to_owned());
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

fn voice_id_of(chip: &web_sys::Element) -> Option<String> {
    chip.get_attribute("data-voice").filter(|id| !id.is_empty())
}

fn is_shown(chip: &web_sys::Element) -> bool {
    if shown_chip().is_some_and(|shown| js_sys::Object::is(&shown, chip)) {
        return true;
    }
    voice_id_of(chip).is_some_and(|id| SHOWN_VOICE.with_borrow(|open| open.as_deref() == Some(id.as_str())))
}

/// Finds the live `.voice-chip` element in the document for `voice_id` (preferring the currently bound chip if still
/// connected).
fn live_voice_chip(voice_id: &str) -> Option<web_sys::Element> {
    if let Some(chip) = shown_chip()
        && chip.is_connected()
        && voice_id_of(&chip).as_deref() == Some(voice_id)
    {
        return Some(chip);
    }
    let document = web_sys::window()?.document()?;
    let chips = document.query_selector_all(".voice-chip[data-voice]").ok()?;
    for i in 0..chips.length() {
        if let Some(el) = chips.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            && voice_id_of(&el).as_deref() == Some(voice_id)
        {
            return Some(el);
        }
    }
    None
}

/// Updates an open voice transcript preview in place whenever its chip redraws or its `data-transcript` updates
/// (e.g. live chunks arriving or final timestamped transcript replacing live text). Preserves scroll position or keeps
/// pinned to the bottom when the reader was already at the bottom.
fn sync_voice_preview() {
    use crate::markdown::escape;
    let Some(voice_id) = SHOWN_VOICE.with_borrow(Clone::clone) else { return };
    let Some(element) = PREVIEW.with_borrow(|(e, _)| e.clone()).filter(|e| !e.hidden()) else {
        SHOWN_VOICE.with_borrow_mut(|v| *v = None);
        SHOWN_SAID.with_borrow_mut(|drawn| *drawn = None);
        return;
    };
    let Some(chip) = live_voice_chip(&voice_id) else {
        hide_preview();
        return;
    };
    PREVIEW.with_borrow_mut(|(_, shown)| *shown = Some(chip.clone()));
    let _ = chip.set_attribute("data-previewed", "");
    if let Ok(Some(button)) = chip.query_selector("[data-part=\"text\"]") {
        let _ = button.set_attribute("aria-expanded", "true");
    }
    let (html, faint) = if chip.has_attribute("data-transcript") {
        (said_html(&chip.get_attribute("data-transcript").unwrap_or_default()), false)
    } else {
        (escape(tr("No transcript yet.")), true)
    };
    if let Ok(Some(scroll)) = element.query_selector(".voice-said-scroll")
        && let Ok(Some(said_el)) = element.query_selector(".voice-said-text")
    {
        let at_bottom = scroll.scroll_top() + scroll.client_height() >= scroll.scroll_height() - 10;
        let saved_top = scroll.scroll_top();
        if SHOWN_SAID.with_borrow(|drawn| drawn.as_deref() != Some(html.as_str())) {
            said_el.set_inner_html(&html);
            SHOWN_SAID.with_borrow_mut(|drawn| *drawn = Some(html));
        }
        let _ = said_el.class_list().toggle_with_force("faint", faint);
        if let Ok(Some(len_el)) = element.query_selector(".voice-said-length") {
            let length = chip.get_attribute("data-length").unwrap_or_default();
            if len_el.text_content().as_deref() != Some(length.as_str()) {
                len_el.set_text_content(Some(&length));
            }
        }
        if at_bottom {
            scroll.set_scroll_top(scroll.scroll_height());
        } else {
            scroll.set_scroll_top(saved_top);
        }
    }
    place_preview();
}

/// A voice message's transcript in its menu (`said`, its paragraph, escaped), under its header: "Voice message" and its
/// length (`length`, escaped), in a pill of glass the menu's whole width, its length on the right. The transcript
/// scrolls edge to edge of the menu, under that pill, which blurs it as the conversation's header buttons blur what
/// passes under them (no blur gradient inside so small a window). The message box draws the same (prompt.js,
/// `drawPreview`).
fn voice_said_html(length: &str, said: &str) -> String {
    let name = crate::markdown::escape(tr("Voice message"));
    format!(
        concat!(
            r#"<div class="voice-said">"#,
            r#"<div class="voice-said-scroll">{said}</div>"#,
            r#"<div class="voice-said-head"><span>{name}</span><span class="voice-said-length">{length}</span></div>"#,
            r#"</div>"#,
        ),
        said = said,
        name = name,
        length = length,
    )
}

/// A transcript in its menu, escaped: each of its timed blocks a line (`[0:12–0:31] …`, see the server's
/// `transcribe::blocks`) with its times apart, faint, and a pause's `…` faint too; a transcript with no blocks as it is.
fn said_html(transcript: &str) -> String {
    use crate::markdown::escape;
    transcript
        .lines()
        .map(|line| match timed(line) {
            Some((times, "…")) => {
                format!(r#"<span class="voice-said-time">{}</span> <span class="faint">…</span>"#, escape(times))
            }
            Some((times, said)) => format!(r#"<span class="voice-said-time">{}</span> {}"#, escape(times), escape(said)),
            None => escape(line),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A transcript's line's times and what it says, if it is a timed block (`[0:12–0:31] …`).
fn timed(line: &str) -> Option<(&str, &str)> {
    let (times, said) = line.strip_prefix('[')?.split_once("] ")?;
    let (from, to) = times.split_once('–')?;
    let a_time = |t: &str| t.contains(':') && t.chars().all(|c| c.is_ascii_digit() || c == ':');
    (a_time(from) && a_time(to)).then_some((times, said))
}

/// Shows a chip's preview where it shows whole (`place_preview`): the file's name and size, then the picture or a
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
    // A voice message's: its length, and its transcript, to read (sent, it is no longer corrected). A long one
    // scrolls under its header, a pill of glass ("Voice message" and its length: `voice_said_html`).
    if chip.has_attribute("data-voice") {
        let (html, faint) = if chip.has_attribute("data-transcript") {
            (said_html(&chip.get_attribute("data-transcript").unwrap_or_default()), "")
        } else {
            (escape(tr("No transcript yet.")), " faint")
        };
        let said = format!(r#"<p class="voice-said-text{faint}">{html}</p>"#);
        element.set_inner_html(&voice_said_html(&read("data-length"), &said));
        SHOWN_SAID.with_borrow_mut(|drawn| *drawn = Some(html));
        let _ = element.remove_attribute("data-tapped");
        let _ = element.remove_attribute("aria-label");
        element.set_hidden(false);
        let _ = chip.set_attribute("data-previewed", "");
        if let Ok(Some(button)) = chip.query_selector("[data-part=\"text\"]") {
            let _ = button.set_attribute("aria-expanded", "true");
        }
        PREVIEW.with_borrow_mut(|(_, shown)| *shown = Some(chip.clone()));
        SHOWN_VOICE.with_borrow_mut(|v| *v = voice_id_of(chip));
        place_preview();
        return;
    }
    let size = read("data-size");
    let size = if size.is_empty() { String::new() } else { format!(r#"<span class="file-preview-size">{size}</span>"#) };
    let page_of = chip.query_selector("[data-page-of]").ok().flatten();
    let code = page_of.as_ref().is_some_and(|p| p.class_list().contains("file-page-code"));
    let page = page_of.map(|p| p.inner_html()).filter(|p| !p.is_empty());
    let drawn = chip
        .query_selector(".file-page-pdf img:not([data-failed])")
        .ok()
        .flatten()
        .and_then(|img| img.get_attribute("src"));
    let shown = if chip.has_attribute("data-video") {
        // A video, to watch there.
        format!(r#"<video class="file-preview-picture" src="{}" controls playsinline preload="metadata"></video>"#, read("href"))
    } else if chip.has_attribute("data-image") {
        format!(r#"<img class="file-preview-picture" src="{}" alt="" draggable="false">"#, read("href"))
    } else if let Some(drawn) = drawn {
        // A PDF's first page, larger.
        format!(r#"<img class="file-preview-picture file-preview-pdf" src="{}" alt="" draggable="false">"#, escape(&drawn))
    } else if let Some(page) = page {
        // A document's beginning, to read: a Markdown document's rendered, a text's as written.
        let class = if code { "file-page-code" } else { "message-body" };
        let id = read("data-file");
        let page = read_whole(&id, code).unwrap_or(page);
        format!(r#"<div class="file-preview-page {class}" data-whole-of="{id}">{page}</div>"#)
    } else {
        format!(
            r#"<div class="file-preview-card"><span class="icon" style="--i:url({})"></span><span class="file-preview-type">{}</span></div>"#,
            escape(&crate::ui::icon_url(&chip.get_attribute("data-icon").unwrap_or_else(|| "file".to_owned()))),
            read("data-type"),
        )
    };
    element.set_inner_html(&format!(r#"<div class="file-preview-name"><span>{}</span>{size}</div>{shown}"#, read("data-name")));
    if tapped && opens(chip) {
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

/// Puts the preview where it shows whole, in the part of the page one sees (on a phone, above the keyboard): over its
/// chip, centred on it as far as the window allows; else under it; else beside it (to its right, else its left),
/// level with it as far as the window allows; else, when it fits nowhere whole, on the side with the most room, made
/// as short as that room (its picture or page shrinks to it). Never cut by the window's edges.
fn place_preview() {
    let Some(window) = web_sys::window() else { return };
    let (Some(element), Some(chip)) = PREVIEW.with_borrow(|(e, c)| (e.clone(), c.clone())) else { return };
    if element.hidden() {
        return;
    }
    let margin = 10.0;
    let gap = 5.0;
    let rect = chip.get_bounding_client_rect();
    // The part of the page one sees, in the page's own coordinates (a phone's keyboard takes the rest).
    let (seen_top, seen_left, seen_width, seen_height) = match window.visual_viewport() {
        Some(seen) => (seen.offset_top(), seen.offset_left(), seen.width(), seen.height()),
        None => (
            0.0,
            0.0,
            window.inner_width().ok().and_then(|w| w.as_f64()).unwrap_or(0.0),
            window.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(0.0),
        ),
    };
    let seen_right = seen_left + seen_width;
    let seen_bottom = seen_top + seen_height;
    let style = element.style();
    // Its whole height first, at most the window's.
    let _ = style.set_property("max-height", &format!("{:.0}px", (seen_height - 2.0 * margin).max(80.0)));
    let width = f64::from(element.offset_width());
    let height = f64::from(element.offset_height());
    let centred = (rect.left() + rect.width() / 2.0 - width / 2.0).min(seen_right - width - margin).max(seen_left + margin);
    let level = (rect.top() + rect.height() / 2.0 - height / 2.0).min(seen_bottom - height - margin).max(seen_top + margin);
    let room_above = rect.top() - gap - (seen_top + margin);
    let room_below = seen_bottom - margin - (rect.bottom() + gap);
    let (left, top, side) = if height <= room_above {
        (centred, rect.top() - gap - height, "above")
    } else if height <= room_below {
        (centred, rect.bottom() + gap, "below")
    } else if rect.right() + gap + width <= seen_right - margin {
        (rect.right() + gap, level, "right")
    } else if rect.left() - gap - width >= seen_left + margin {
        (rect.left() - gap - width, level, "left")
    } else if room_above >= room_below {
        let _ = style.set_property("max-height", &format!("{:.0}px", room_above.max(80.0)));
        let height = f64::from(element.offset_height());
        (centred, rect.top() - gap - height, "above")
    } else {
        let _ = style.set_property("max-height", &format!("{:.0}px", room_below.max(80.0)));
        (centred, rect.bottom() + gap, "below")
    };
    let _ = style.set_property("left", &format!("{left:.0}px"));
    let _ = style.set_property("top", &format!("{top:.0}px"));
    let _ = element.set_attribute("data-side", side);
    let _ = if side == "below" { element.set_attribute("data-below", "") } else { element.remove_attribute("data-below") };
}

fn hide_preview() {
    PREVIEW_WAIT.set(PREVIEW_WAIT.get().wrapping_add(1));
    SHOWN_VOICE.with_borrow_mut(|v| *v = None);
    SHOWN_SAID.with_borrow_mut(|drawn| *drawn = None);
    let (element, chip) = PREVIEW.with_borrow_mut(|(element, chip)| (element.clone(), chip.take()));
    if let Some(chip) = chip {
        let _ = chip.remove_attribute("data-previewed");
        if let Ok(Some(button)) = chip.query_selector("[data-part=\"text\"]") {
            let _ = button.remove_attribute("aria-expanded");
        }
    }
    if let Some(element) = element.filter(|e| !e.hidden()) {
        element.set_hidden(true);
        element.set_inner_html("");
    }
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

/// Whether a click opens a chip's file: a picture or a video, in a tab of its own. Any other file shows its preview,
/// and only its download button downloads it.
fn opens(chip: &web_sys::Element) -> bool {
    chip.has_attribute("data-image") || chip.has_attribute("data-video")
}

/// Opens a chip's picture or video in a tab of its own (over the app, on the home screen: on an iPhone, in a sheet
/// with its Done button).
fn open_chip(chip: &web_sys::Element) {
    let Some(window) = web_sys::window() else { return };
    let href = chip.get_attribute("href").unwrap_or_default();
    if href.is_empty() || !opens(chip) {
        return;
    }
    let _ = window.open_with_url_and_target_and_features(&href, "_blank", "noopener");
}

/// The most of a document its preview reads through, in bytes: beyond it, the preview shows that much and the
/// download button has the rest.
const WHOLE_BYTES: usize = 512 * 1024;

thread_local! {
    /// The documents read whole for their previews, rendered, by file (none while it is fetched).
    static WHOLE: RefCell<std::collections::HashMap<String, Option<String>>> = RefCell::new(std::collections::HashMap::new());
}

/// A document's whole text for its preview (`id`, its file; `code`, a text shown as written, else Markdown), if it was
/// fetched; else it is fetched (once), and put in the preview if it still shows that document. The preview scrolls
/// through it under the mouse.
fn read_whole(id: &str, code: bool) -> Option<String> {
    if let Some(known) = WHOLE.with_borrow(|whole| whole.get(id).cloned()) {
        return known;
    }
    if !cfg!(target_arch = "wasm32") || id.is_empty() {
        return None;
    }
    WHOLE.with_borrow_mut(|whole| whole.insert(id.to_owned(), None));
    let id = id.to_owned();
    spawn_local(async move {
        let Ok(bytes) = api::get_bytes(&format!("/api/files/{id}")).await else {
            WHOLE.with_borrow_mut(|whole| whole.remove(&id));
            return;
        };
        let mut end = bytes.len().min(WHOLE_BYTES);
        while end > 0 && end < bytes.len() && (bytes[end] & 0xC0) == 0x80 {
            end -= 1;
        }
        let text = String::from_utf8_lossy(&bytes[..end]);
        let html = if code { crate::markdown::escape(&text) } else { crate::markdown::render(&text, &[], None) };
        WHOLE.with_borrow_mut(|whole| whole.insert(id.clone(), Some(html.clone())));
        let page = PREVIEW.with_borrow(|(element, _)| element.clone())
            .and_then(|e| e.query_selector(&format!("[data-whole-of=\"{id}\"]")).ok().flatten());
        if let Some(page) = page {
            page.set_inner_html(&html);
            place_preview();
        }
    });
    None
}

/// The previews of the files' chips in messages and live drafts, for the whole page: a mouse resting on a chip shows
/// its preview, which the mouse may go into (a document scrolls there); a click opens a picture or a video, and shows
/// any other file's preview; on a touch screen a tap shows the preview (a tap on a picture's or a video's opens it,
/// elsewhere hides it). Only a chip's download button downloads. One set of listeners for the page's life.
/// The address a file's download button (`chip_html`) under `target` downloads from, if it is on one.
fn download_button(target: Option<web_sys::EventTarget>) -> Option<String> {
    let element = target?.dyn_into::<web_sys::Element>().ok()?;
    element.closest("[data-download]").ok().flatten()?.get_attribute("data-download")
}

/// Downloads what `address` serves, as a link with `download` does.
fn download_from(address: &str) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Some(link) = document.create_element("a").ok().and_then(|a| a.dyn_into::<web_sys::HtmlElement>().ok()) else {
        return;
    };
    let _ = link.set_attribute("href", address);
    let _ = link.set_attribute("download", "");
    link.click();
}

pub fn listen_for_chips() {
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    // A document's miniature put on the page is filled with its beginning (`page_of`), and an open voice transcript
    // menu follows any DOM redraw or `data-transcript` update in place instead of going stale or closing.
    let added = Closure::<dyn FnMut(js_sys::Array)>::new(|records: js_sys::Array| {
        let mut sync_voice = false;
        for record in records.iter() {
            // The menu's own redraws are never a reason to redraw it: following them would redraw it forever.
            if in_preview(js_sys::Reflect::get(&record, &JsValue::from_str("target")).ok().and_then(|t| t.dyn_into().ok())) {
                continue;
            }
            let kind = js_sys::Reflect::get(&record, &JsValue::from_str("type")).ok().and_then(|v| v.as_string());
            if kind.as_deref() == Some("attributes") {
                if let Ok(target) = js_sys::Reflect::get(&record, &JsValue::from_str("target"))
                    && let Ok(element) = target.dyn_into::<web_sys::Element>()
                    && element.has_attribute("data-voice")
                {
                    sync_voice = true;
                }
                continue;
            }
            if let Ok(nodes) = js_sys::Reflect::get(&record, &JsValue::from_str("addedNodes"))
                && let Ok(nodes) = nodes.dyn_into::<web_sys::NodeList>()
            {
                if nodes.length() > 0 {
                    sync_voice = true;
                }
                for i in 0..nodes.length() {
                    if let Some(element) = nodes.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                        fill_pages(&element);
                    }
                }
            }
            if let Ok(nodes) = js_sys::Reflect::get(&record, &JsValue::from_str("removedNodes"))
                && let Ok(nodes) = nodes.dyn_into::<web_sys::NodeList>()
                && nodes.length() > 0
            {
                sync_voice = true;
            }
        }
        if sync_voice && SHOWN_VOICE.with_borrow(Option::is_some) {
            sync_voice_preview();
        }
    });
    if let (Ok(observer), Some(body)) = (web_sys::MutationObserver::new(added.as_ref().unchecked_ref()), document.body()) {
        let options = web_sys::MutationObserverInit::new();
        options.set_child_list(true);
        options.set_subtree(true);
        options.set_attributes(true);
        let filter = js_sys::Array::of2(&JsValue::from_str("data-transcript"), &JsValue::from_str("data-length"));
        options.set_attribute_filter(&filter);
        let _ = observer.observe_with_options(&body, &options);
        std::mem::forget(observer); // watches as long as the page
    }
    added.forget(); // lives as long as the page
    if let Some(body) = document.body() {
        fill_pages(&body);
    }
    let on_press = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(|e: web_sys::PointerEvent| {
        let kind = e.pointer_type();
        LAST_POINTER.with_borrow_mut(|p| *p = kind.clone());
        // Track touch/pen taps on a voice chip's transcript button by voice id so a tap still toggles cleanly on
        // `pointerup` even if the chip redraws mid-tap or the thumb rolls slightly.
        if kind != "mouse"
            && let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            && target.closest("[data-part=\"text\"]").ok().flatten().is_some()
            && let Some(chip) = chip_at(e.target())
            && let Some(voice_id) = voice_id_of(&chip)
        {
            TEXT_TAP.with_borrow_mut(|tap| *tap = Some((voice_id, e.pointer_id(), e.client_x(), e.client_y())));
        } else {
            TEXT_TAP.with_borrow_mut(|tap| *tap = None);
        }
        let on_shown = chip_at(e.target()).is_some_and(|chip| is_shown(&chip));
        if !on_shown && !in_preview(e.target()) {
            hide_preview();
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("pointerdown", on_press.as_ref().unchecked_ref(), true);
    on_press.forget(); // lives as long as the page
    let on_release = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(|e: web_sys::PointerEvent| {
        let Some((voice_id, pointer_id, start_x, start_y)) = TEXT_TAP.with_borrow_mut(Option::take) else { return };
        if e.type_() != "pointerup" || e.pointer_id() != pointer_id {
            return;
        }
        if (e.client_x() - start_x).abs() > 14 || (e.client_y() - start_y).abs() > 14 {
            return;
        }
        let Some(chip) = live_voice_chip(&voice_id) else { return };
        TEXT_TOGGLED_AT.set(js_sys::Date::now());
        if is_shown(&chip) {
            hide_preview();
        } else {
            show_preview(&chip, false);
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("pointerup", on_release.as_ref().unchecked_ref(), true);
    let _ = document.add_event_listener_with_callback_and_bool("pointercancel", on_release.as_ref().unchecked_ref(), true);
    on_release.forget(); // lives as long as the page
    // A PDF whose first page could not be drawn shows its icon instead (under it, `chip_html`).
    let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(|e: web_sys::Event| {
        let Some(img) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        if img.tag_name().eq_ignore_ascii_case("img") && img.closest(".file-page-pdf").ok().flatten().is_some() {
            let _ = img.set_attribute("data-failed", "");
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("error", on_error.as_ref().unchecked_ref(), true);
    on_error.forget(); // lives as long as the page
    // (After the conversation's own: a press that held a message, or a tap that closed its actions, comes no further.)
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if e.default_prevented() {
            return;
        }
        // A file's download button downloads it, and nothing else: no preview, no opening.
        if let Some(address) = download_button(e.target()) {
            e.prevent_default();
            hide_preview();
            download_from(&address);
            return;
        }
        if in_preview(e.target()) {
            // A voice message's: its transcript, to read (and scroll).
            if shown_chip().is_some_and(|chip| chip.has_attribute("data-voice")) {
                return;
            }
            // A picture's or a video's opens it; a document's is read (and scrolled) there, and opens nothing.
            if let Some(chip) = shown_chip().filter(opens) {
                e.prevent_default();
                hide_preview();
                open_chip(&chip);
            }
            return;
        }
        let Some(chip) = chip_at(e.target()) else { return };
        let mouse = LAST_POINTER.with_borrow(|p| p == "mouse");
        // A voice message's transcript's button opens its menu, or closes it; the rest of it plays
        // (`player::listen_for_voice_chips`).
        if chip.has_attribute("data-voice") {
            let on_text = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|t| t.closest("[data-part=\"text\"]").ok().flatten())
                .is_some();
            if on_text {
                e.prevent_default();
                // Already toggled on touch `pointerup`: ignore the trailing synthetic click so it never closes right back.
                if e.detail() != 0 && js_sys::Date::now() - TEXT_TOGGLED_AT.get() < 500.0 {
                    return;
                }
                if is_shown(&chip) {
                    hide_preview();
                } else {
                    show_preview(&chip, false);
                }
            }
            return;
        }
        // A click with a mouse, or from the keyboard: a picture or a video opens as a link does (over the app, on the
        // home screen); any other file shows its preview and stays there, never downloaded (its button does that).
        if mouse || e.detail() == 0 {
            if opens(&chip) {
                hide_preview();
                if web_sys::window().is_some_and(|w| crate::live::on_home_screen(&w)) {
                    e.prevent_default();
                    open_chip(&chip);
                }
            } else {
                e.prevent_default();
                if !is_shown(&chip) {
                    show_preview(&chip, false);
                }
            }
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
        // (A voice message's transcript shows from its button, as a menu.)
        if chip.has_attribute("data-voice") {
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
        // A voice message's transcript, a menu, stays until a press elsewhere (or Escape) closes it.
        if shown_chip().is_some_and(|chip| chip.has_attribute("data-voice")) {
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
        // (A moment, so that the mouse crosses the gap to the preview, to read and scroll it.)
        if is_shown(&chip) && !into_preview {
            hide_preview_soon();
        }
    });
    let _ = document.add_event_listener_with_callback("pointerout", on_out.as_ref().unchecked_ref());
    on_out.forget(); // lives as long as the page
    // What moves a file chip away hides its preview: a scroll anywhere, the window resized, Escape. An open voice
    // transcript menu stays open through timeline auto-scrolls and resizes while its chip remains visible on screen.
    let on_away = Closure::<dyn FnMut(web_sys::Event)>::new(|e: web_sys::Event| {
        let kind = e.type_();
        if kind == "scroll" && in_preview(e.target()) {
            return;
        }
        if SHOWN_VOICE.with_borrow(Option::is_some) {
            if kind == "scroll" {
                sync_voice_preview();
                let visible = shown_chip().is_some_and(|chip| {
                    if !chip.is_connected() {
                        return false;
                    }
                    let rect = chip.get_bounding_client_rect();
                    let vh = web_sys::window()
                        .map(|w| {
                            w.visual_viewport()
                                .map(|v| v.height())
                                .unwrap_or_else(|| w.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(0.0))
                        })
                        .unwrap_or(0.0);
                    rect.bottom() > 0.0 && rect.top() < vh
                });
                if !visible {
                    hide_preview();
                }
                return;
            }
            if kind == "resize" {
                sync_voice_preview();
                return;
            }
        }
        let escape = e.dyn_ref::<web_sys::KeyboardEvent>().is_some_and(|k| k.key() == "Escape");
        if kind != "keydown" || escape {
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
pub fn attachments_view(message: &Message, current: ReadSignal<Option<Message>>, placed: ReadSignal<Vec<Id>>) -> View {
    if message.attachments.is_empty() {
        return view! {};
    }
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
                    Some(attachment) => voice_player(attachment, place, current),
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

/// A voice message shown apart from its message's text (alone in its message, or in notes to self): its element
/// (`voice_chip_html`), the same as one placed in a text, on a line of its own. It plays in the app's one player
/// (`player.rs`), so it goes on while the person looks elsewhere, and it starts where they last stopped (`channel`
/// and `author` are its message's). A transcript that arrives (or is corrected) shows in it as it comes.
pub(crate) fn voice_player(attachment: Attachment, (channel, author): (Id, Id), current: ReadSignal<Option<Message>>) -> View {
    let player = use_context::<Player>();
    let id = attachment.id;
    player.shown(id, channel);
    let shown =
        create_selector(move || current.with(|m| m.as_ref().and_then(|m| m.attachments.iter().find(|a| a.id == id).cloned())));
    let html = move || {
        let file = shown.get_clone().unwrap_or_else(|| attachment.clone());
        let html = voice_chip_html(&file, Some((channel, author)));
        view! { div(class="voice-message", dangerously_set_inner_html=html) }
    };
    view! { (html()) }
}

/// The callbacks the recorder calls, kept alive as long as the recording: its pieces, its stop, its start and its
/// errors. (Its pieces come as a `BlobEvent`, or, from record.js where the browser has no such class, as an event with
/// the same `data`: taken as it comes, never checked.)
type RecorderCallbacks =
    (Closure<dyn FnMut(web_sys::BlobEvent)>, Closure<dyn FnMut()>, Closure<dyn FnMut()>, Closure<dyn FnMut(web_sys::Event)>);

/// How long each piece of a recording is, in milliseconds.
const PIECE_MS: i32 = 1_000;

/// The longest the recorder may take to say it started (`start`), in milliseconds: record.js opens its audio first (a
/// moment, a second at most where the browser is slow to run it). One that says nothing by then is taken as started.
const START_MS: u32 = 5_000;

/// How a recording ends: sent, kept in its place's draft (its message box went away), thrown away, or cut by the device
/// with nobody asking (a call, another app taking the microphone): what it holds is kept in its draft, never sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Send,
    Keep,
    Discard,
    Cut,
}

/// A recording's pieces kept on this device, until it is safe elsewhere (sent, or kept in its draft).
pub struct Pieces {
    place: DraftKey,
    id: u64,
}

impl Pieces {
    /// The key its pieces went to the server under, as it was recorded (`/api/voice/live/{key}`).
    pub fn live_key(&self) -> String {
        self.id.to_string()
    }

    pub fn forget(&self) {
        crate::keep::forget_recording(self.place, self.id);
    }

    /// Forgets them under `owner`'s keys (the one signed in as it was recorded), when someone else is signed in now.
    pub fn forget_of(&self, owner: &str) {
        crate::keep::forget_recording_of(owner, self.place, self.id);
    }
}

thread_local! {
    /// The recordings stopping: kept until the recorder says it stopped (its callbacks must outlive the composer).
    static ENDING: RefCell<Vec<Rc<Recording>>> = const { RefCell::new(Vec::new()) };
    /// The microphone opened ahead (`warm_microphone`): its asking, and which opening it is.
    static WARM: RefCell<Option<(js_sys::Promise, u32)>> = const { RefCell::new(None) };
    /// Which opening ahead is the latest: an older one's release does nothing.
    static WARM_COUNT: Cell<u32> = const { Cell::new(0) };
    /// Whether the page may open the microphone without asking the person (it did, or the browser says so).
    static GRANTED: Cell<bool> = const { Cell::new(false) };
    /// Every microphone stream the page opened to record, with when (`sweep_microphone` closes those left open).
    static OPENED: RefCell<Vec<(web_sys::MediaStream, f64)>> = const { RefCell::new(Vec::new()) };
    /// The streams recordings under way record from, by their id.
    static RECORDING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Screen wake lock held while a voice recording is under way so phones do not auto-lock and cut the microphone.
    static WAKE_LOCK: RefCell<Option<JsValue>> = const { RefCell::new(None) };
    /// Whether a wake lock is still wanted when `navigator.wakeLock.request("screen")` resolves.
    static WAKE_LOCK_WANTED: Cell<bool> = const { Cell::new(false) };
}

/// How long a stream just opened is left alone by `sweep_microphone`, in milliseconds: the recording it is for may not
/// have begun yet.
const OPENING_MS: f64 = 5_000.0;

/// Keeps a stream the page opened, for `sweep_microphone`.
fn opened(stream: &web_sys::MediaStream) {
    let id = stream.id();
    let now = js_sys::Date::now();
    OPENED.with_borrow_mut(|opened| {
        if let Some((_, at)) = opened.iter_mut().find(|(s, _)| s.id() == id) {
            *at = now;
        } else {
            opened.push((stream.clone(), now));
        }
    });
}

fn release_sentinel(sentinel: JsValue) {
    if let Ok(release) = js_sys::Reflect::get(&sentinel, &JsValue::from_str("release"))
        && let Ok(func) = release.dyn_into::<js_sys::Function>()
        && let Ok(promise) = func.call0(&sentinel)
        && let Ok(promise) = promise.dyn_into::<js_sys::Promise>()
    {
        spawn_local(async move {
            let _ = JsFuture::from(promise).await;
        });
    }
}

/// Requests a screen wake lock while a voice recording runs so iOS/Android phones do not auto-lock mid-recording.
fn acquire_wake_lock() {
    WAKE_LOCK_WANTED.set(true);
    let Some(window) = web_sys::window() else { return };
    let Ok(wake_lock) = js_sys::Reflect::get(&window.navigator(), &JsValue::from_str("wakeLock")) else { return };
    let Ok(request) = js_sys::Reflect::get(&wake_lock, &JsValue::from_str("request")) else { return };
    let Ok(request) = request.dyn_into::<js_sys::Function>() else { return };
    let Ok(promise) = request.call1(&wake_lock, &JsValue::from_str("screen")) else { return };
    let Ok(promise) = promise.dyn_into::<js_sys::Promise>() else { return };
    spawn_local(async move {
        let Ok(sentinel) = JsFuture::from(promise).await else { return };
        if WAKE_LOCK_WANTED.get() {
            let previous = WAKE_LOCK.with_borrow_mut(|lock| lock.replace(sentinel));
            if let Some(previous) = previous {
                release_sentinel(previous);
            }
        } else {
            release_sentinel(sentinel);
        }
    });
}

/// Releases any screen wake lock held by the voice recorder.
fn release_wake_lock() {
    WAKE_LOCK_WANTED.set(false);
    if let Some(sentinel) = WAKE_LOCK.with_borrow_mut(Option::take) {
        release_sentinel(sentinel);
    }
}

/// Builds a `MediaRecorder` with an explicit supported `mimeType` so mobile WebKit does not renegotiate its container
/// mid-recording across timeslice chunks, falling back to the browser default when none matches.
fn make_media_recorder(stream: &web_sys::MediaStream) -> Result<web_sys::MediaRecorder, JsValue> {
    if let Some(window) = web_sys::window()
        && let Ok(ctor_val) = js_sys::Reflect::get(&window, &JsValue::from_str("MediaRecorder"))
        && let Ok(ctor) = ctor_val.dyn_into::<js_sys::Function>()
        && let Ok(check_val) = js_sys::Reflect::get(&ctor, &JsValue::from_str("isTypeSupported"))
        && let Ok(check) = check_val.dyn_into::<js_sys::Function>()
    {
        for candidate in ["audio/webm;codecs=opus", "audio/ogg;codecs=opus", "audio/mp4", "audio/webm"] {
            let ok = check
                .call1(&ctor, &JsValue::from_str(candidate))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if ok {
                let options = js_sys::Object::new();
                let _ = js_sys::Reflect::set(&options, &JsValue::from_str("mimeType"), &JsValue::from_str(candidate));
                let args = js_sys::Array::of2(stream.as_ref(), options.as_ref());
                if let Ok(instance) = js_sys::Reflect::construct(&ctor, &args)
                    && let Ok(recorder) = instance.dyn_into::<web_sys::MediaRecorder>()
                {
                    return Ok(recorder);
                }
            }
        }
    }
    web_sys::MediaRecorder::new_with_media_stream(stream)
}

/// Closes every microphone stream the page opened to record that no recording takes any more: whatever path left one
/// open, the microphone (and the browser's light for it) is never left on with nothing recording. Run every few
/// seconds (`App`); the microphone opened ahead (`warm_microphone`) is left to its own end.
pub fn sweep_microphone() {
    if WARM.with_borrow(Option::is_some) {
        return;
    }
    let now = js_sys::Date::now();
    let recording = RECORDING.with_borrow(Clone::clone);
    let left: Vec<web_sys::MediaStream> = OPENED.with_borrow_mut(|opened| {
        let (keep, close): (Vec<_>, Vec<_>) = std::mem::take(opened)
            .into_iter()
            .filter(|(stream, _)| stream.active())
            .partition(|(stream, at)| recording.contains(&stream.id()) || now - at < OPENING_MS);
        *opened = keep;
        close.into_iter().map(|(stream, _)| stream).collect()
    });
    for stream in left {
        close_stream(&stream);
    }
}

/// How long a recording started by the record key waits before it records, in milliseconds: the key's click and the
/// microphone's opening pass meanwhile (`Recorder::begin`).
const KEY_SETTLE_MS: u32 = 150;

/// How long the microphone opened ahead waits for its recording, in milliseconds, before it is closed again.
const WARM_MS: u32 = 1_500;

/// The record key's first tap (`record_key`): the microphone opens now, so that the second, a moment later, records
/// from the first word, rather than from once the device woke up (a few hundred milliseconds, the words said meanwhile
/// lost). Only where the microphone is granted already (it never asks from a tap), and closed again unless a recording
/// takes it within `WARM_MS`.
pub fn warm_microphone() {
    if !GRANTED.get() || WARM.with_borrow(Option::is_some) {
        return;
    }
    let Some(devices) = web_sys::window().and_then(|w| w.navigator().media_devices().ok()) else { return };
    let constraints = web_sys::MediaStreamConstraints::new();
    constraints.set_audio(&JsValue::TRUE);
    let Ok(asked) = devices.get_user_media_with_constraints(&constraints) else { return };
    let count = WARM_COUNT.get().wrapping_add(1);
    WARM_COUNT.set(count);
    WARM.set(Some((asked.clone(), count)));
    spawn_local(async move {
        if let Ok(stream) = JsFuture::from(asked).await.and_then(|s| s.dyn_into::<web_sys::MediaStream>()) {
            opened(&stream);
        }
    });
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(WARM_MS).await;
        let unused = WARM.with_borrow_mut(|warm| match warm {
            Some((_, latest)) if *latest == count => warm.take(),
            _ => None,
        });
        if let Some((asked, _)) = unused
            && let Ok(stream) = JsFuture::from(asked).await.and_then(|s| s.dyn_into::<web_sys::MediaStream>())
        {
            close_stream(&stream);
        }
    });
}

/// Learns whether the browser lets the page open the microphone without asking (where it says: the Permissions API).
pub fn learn_microphone_granted() {
    let Some(window) = web_sys::window() else { return };
    let Ok(permissions) = js_sys::Reflect::get(&window.navigator(), &JsValue::from_str("permissions")) else { return };
    let Ok(query) = js_sys::Reflect::get(&permissions, &JsValue::from_str("query")) else { return };
    let Ok(query) = query.dyn_into::<js_sys::Function>() else { return };
    let asked = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&asked, &JsValue::from_str("name"), &JsValue::from_str("microphone"));
    let Ok(answer) = query.call1(&permissions, &asked) else { return };
    let Ok(answer) = answer.dyn_into::<js_sys::Promise>() else { return };
    spawn_local(async move {
        let Ok(status) = JsFuture::from(answer).await else { return };
        let state = js_sys::Reflect::get(&status, &JsValue::from_str("state")).ok().and_then(|s| s.as_string());
        if state.as_deref() == Some("granted") {
            GRANTED.set(true);
        }
    });
}

/// The microphone opened ahead, if it was: taken by the recording starting.
fn take_warm() -> Option<js_sys::Promise> {
    WARM.take().map(|(asked, _)| asked)
}

/// Closes a stream's tracks (the microphone's light goes out once none is open).
fn close_stream(stream: &web_sys::MediaStream) {
    let id = stream.id();
    RECORDING.with_borrow_mut(|recording| recording.retain(|r| *r != id));
    for track in stream.get_tracks().iter() {
        if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
            track.stop();
        }
    }
}

/// The type the browser records in (WebM, MP4, or Ogg from record.js), known once recording started (Chrome reports
/// none before), else the recorded data's own, else WebM (what Chrome and Firefox record).
fn recorded_type(recorder: &web_sys::MediaRecorder, sample: Option<&web_sys::Blob>) -> String {
    Some(recorder.mime_type())
        .filter(|m| !m.is_empty())
        .or_else(|| sample.map(web_sys::Blob::type_).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| "audio/webm".to_owned())
}

/// What a voice message is called, by the type it was recorded in: MP4 (Safari's), Ogg (record.js's, in a browser
/// with no recorder of its own) or WebM (Chrome's, Firefox's).
pub(crate) fn voice_name(mime: &str) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    if mime.contains("mp4") {
        "voice.m4a"
    } else if mime.contains("ogg") {
        "voice.ogg"
    } else {
        "voice.webm"
    }
}

/// How long a recording has run, counting only the time it was not paused.
#[derive(Default)]
struct Clock {
    /// Milliseconds recorded before the current stretch.
    banked: f64,
    /// When the current stretch started (none while paused).
    since: Option<f64>,
}

/// The longest a voice message may be: 9:59, so its time always shows as one minute digit and two of seconds, and
/// its play button keeps one width. The recording ends by itself there, kept in its place's draft.
pub(crate) const MAX_VOICE_MS: f64 = 599_000.0;

impl Clock {
    /// Never past `MAX_VOICE_MS`: the moment the recorder takes to stop is not counted.
    fn total_ms(&self) -> f64 {
        (self.banked + self.since.map_or(0.0, |since| js_sys::Date::now() - since)).min(MAX_VOICE_MS)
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
        // (Its length is what was recorded until now: the recorder's own stopping takes a moment more.)
        {
            let mut clock = self.clock.borrow_mut();
            clock.banked = clock.total_ms();
            clock.since = None;
        }
        ENDING.with(|ending| ending.borrow_mut().push(Rc::clone(self)));
        let _ = self.recorder.stop();
        close_stream(&self.stream);
        release_wake_lock();
        crate::player::microphone(false);
    }
}

/// The recorder's state. The page's one (`App`, in context) records in one place at a time (`place`), whatever is
/// shown: the person may look at other conversations while it records, and find it in its message box when they come
/// back. Notes to self have their own, which stops when the note is left (its recording ends in the note).
#[derive(Clone, Copy)]
pub struct Recorder {
    session: Signal<Option<Rc<Recording>>>,
    /// Where it records (from the microphone's asking until it stopped).
    place: Signal<Option<DraftKey>>,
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
            place: create_signal(None),
            starting: create_signal(false),
            elapsed: create_signal(0.0),
            paused: create_signal(false),
            abandoned: create_signal(false),
        };
        let session = recorder.session;
        // At 9:59 the recording ends by itself, kept where it was recorded (the ticker runs every 250 ms: it stops
        // within the last quarter second before the limit).
        let elapsed = recorder.elapsed;
        create_effect(move || {
            if elapsed.get() * 1000.0 < MAX_VOICE_MS - 250.0 {
                return;
            }
            // (Only once, while it runs: stopped, its clock stands still.)
            let running = session.with_untracked(|s| s.as_ref().is_some_and(|r| r.clock.borrow().since.is_some()));
            if running {
                recorder.keep();
            }
        });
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
        self.place.set(Some(place));
        self.elapsed.set(0.0);
        self.paused.set(false);
        self.abandoned.set(false);
        spawn_local(async move {
            let result = self.begin(store, place, done).await.map(Rc::new);
            // The composer may be gone by now (the microphone prompt can take a while): then nothing is kept.
            if !self.session.is_alive() {
                if let Ok(recording) = result {
                    recording.stop(End::Discard);
                }
                return;
            }
            // (The session is set before `starting` is let go of: between the two, the recorder would say it is not
            // busy, and the message box would take its recording for stopped.)
            match result {
                // Discarded while the microphone was asked for: it stops at once, nothing recorded.
                Ok(recording) if self.abandoned.get_untracked() => {
                    self.starting.set(false);
                    self.place.set(None);
                    recording.stop(End::Discard);
                }
                Ok(recording) => {
                    self.elapsed.set(0.0);
                    self.paused.set(false);
                    self.session.set(Some(recording));
                    self.starting.set(false);
                }
                Err(problem) => {
                    self.starting.set(false);
                    self.place.set(None);
                    store.notice.set(Some(microphone_problem(&problem)));
                }
            }
        });
    }

    async fn begin(
        self,
        store: Store,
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
            // (Opened ahead by the record key's first tap, if it was and is still open: it records from the first word.)
            if let Some(warm) = take_warm()
                && let Ok(stream) = JsFuture::from(warm).await.and_then(|s| s.dyn_into::<web_sys::MediaStream>())
            {
                if stream.active() {
                    return Ok((stream, true));
                }
                close_stream(&stream);
            }
            let stream = JsFuture::from(devices.get_user_media_with_constraints(&constraints)?).await?;
            stream.dyn_into::<web_sys::MediaStream>().map(|stream| (stream, false))
        };
        let stream: web_sys::MediaStream = match asked.await {
            Ok((stream, by_key)) => {
                // Claim the stream before `KEY_SETTLE_MS` and `opened(&stream)` so `sweep_microphone()` can never close
                // a warm or freshly opened stream while the recorder is starting up.
                let id = stream.id();
                RECORDING.with_borrow_mut(|recording| {
                    if !recording.contains(&id) {
                        recording.push(id);
                    }
                });
                // (Started by the record key, the microphone open since its first tap: the second tap's click, a
                // moment ago, and the microphone's gain still high from just opening, made a knock at the recording's
                // start. It starts once they have passed, before anyone speaks.)
                if by_key {
                    gloo_timers::future::TimeoutFuture::new(KEY_SETTLE_MS).await;
                }
                GRANTED.set(true);
                opened(&stream);
                stream
            }
            Err(e) => {
                crate::player::microphone(false);
                return Err(e);
            }
        };
        let release = |stream: &web_sys::MediaStream| {
            close_stream(stream);
            release_wake_lock();
            crate::player::microphone(false);
        };
        let recorder = match make_media_recorder(&stream) {
            Ok(recorder) => recorder,
            Err(e) => {
                release(&stream);
                return Err(e);
            }
        };
        let chunks: Rc<RefCell<Vec<web_sys::Blob>>> = Rc::default();
        // (Until someone ends it: a recorder that stops with nobody asking was cut.)
        let end = Rc::new(Cell::new(End::Cut));
        // What the recorder said went wrong (`error`) once it had started: its stop then says why, not "interrupted".
        let failed: Rc<RefCell<Option<JsValue>>> = Rc::default();
        let clock = Rc::new(RefCell::new(Clock { banked: 0.0, since: Some(js_sys::Date::now()) }));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = js_sys::Date::now() as u64;

        // Each piece is kept on this device as it comes, with the recording's type and length so far.
        let on_data = {
            let chunks = Rc::clone(&chunks);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            Closure::<dyn FnMut(web_sys::BlobEvent)>::new(move |e: web_sys::BlobEvent| {
                // (An empty piece, as Safari gives while the microphone is taken from it, is no piece.)
                let Some(data) = e.data().filter(|d| d.size() > 0.0) else { return };
                let seq = u32::try_from(chunks.borrow().len()).unwrap_or(u32::MAX);
                let mime = recorded_type(&recorder, Some(&data));
                #[allow(clippy::cast_possible_truncation)]
                let ms = clock.borrow().total_ms() as i64;
                crate::keep::keep_piece(place, id, seq, &mime, ms, &data);
                // (And sent to the server as it comes, which transcribes it while it is recorded.)
                let piece = data.clone();
                spawn_local(async move {
                    let _ = api::send_blob::<()>("PUT", &format!("/api/voice/live/{id}/{seq}"), &piece).await;
                });
                chunks.borrow_mut().push(data);
            })
        };
        let stopped = Rc::new(Cell::new(false));
        let on_stop = {
            let chunks = Rc::clone(&chunks);
            let failed = Rc::clone(&failed);
            let end = Rc::clone(&end);
            let clock = Rc::clone(&clock);
            let recorder = recorder.clone();
            let stream = stream.clone();
            let session = self.session;
            let place_now = self.place;
            let stopped = Rc::clone(&stopped);
            Closure::<dyn FnMut()>::new(move || {
                // Guard against WebKit occasionally firing `stop` twice after an abrupt audio-session cut.
                if stopped.replace(true) {
                    return;
                }
                // This closure belongs to the recording being cleared: it is dropped after it returns, not now.
                let finished = ENDING.with(|ending| {
                    let mut ending = ending.borrow_mut();
                    ending.iter().position(|r| r.id == id).map(|index| ending.remove(index))
                });
                let current = if session.is_alive() {
                    let current = session.get_clone_untracked();
                    session.set(None);
                    place_now.set(None);
                    current
                } else {
                    None
                };
                spawn_local(async move { drop((finished, current)) });
                let pieces = Pieces { place, id };
                if end.get() == End::Cut {
                    // Log diagnostic track state before closing so OS/WebKit audio interruptions can be diagnosed.
                    let tracks: Vec<String> = stream
                        .get_audio_tracks()
                        .iter()
                        .map(|t| {
                            let ready = js_sys::Reflect::get(&t, &JsValue::from_str("readyState"))
                                .ok()
                                .and_then(|v| v.as_string())
                                .unwrap_or_else(|| "?".to_owned());
                            let muted = js_sys::Reflect::get(&t, &JsValue::from_str("muted"))
                                .ok()
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            format!("{ready}(muted={muted})")
                        })
                        .collect();
                    let rec_state = js_sys::Reflect::get(&recorder, &JsValue::from_str("state"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_else(|| "?".to_owned());
                    web_sys::console::warn_1(&JsValue::from_str(&format!(
                        "Voice recording interrupted: state={rec_state}, chunks={}, tracks=[{}]",
                        chunks.borrow().len(),
                        tracks.join(", "),
                    )));
                    // (`Recording::stop` did not run: the microphone and wake lock are still to close.)
                    close_stream(&stream);
                    release_wake_lock();
                    crate::player::microphone(false);
                    // (A recorder that failed says why: record.js unable to go on in this browser, say.)
                    let said = match failed.borrow_mut().take() {
                        Some(problem) => microphone_problem(&problem),
                        None if chunks.borrow().is_empty() => {
                            tr("The recording was interrupted before anything was recorded.").to_owned()
                        }
                        None => tr("The recording was interrupted. What was recorded until then is kept.").to_owned(),
                    };
                    store.notice.set(Some(said));
                    if chunks.borrow().is_empty() {
                        pieces.forget();
                        return;
                    }
                }
                if end.get() == End::Discard {
                    pieces.forget();
                    spawn_local(async move {
                        let _ = api::delete::<()>(&format!("/api/voice/live/{id}")).await;
                    });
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
        // Its start, or what went wrong before it: a recorder that fails then never started, and says why.
        let (said_started, started) = futures_channel::oneshot::channel::<Result<(), JsValue>>();
        let said_started = Rc::new(RefCell::new(Some(said_started)));
        let on_start = {
            let said = Rc::clone(&said_started);
            Closure::<dyn FnMut()>::new(move || {
                if let Some(said) = said.borrow_mut().take() {
                    let _ = said.send(Ok(()));
                }
            })
        };
        let on_error = {
            let said = Rc::clone(&said_started);
            let failed = Rc::clone(&failed);
            Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
                let problem = recorder_problem(&event);
                web_sys::console::warn_2(&JsValue::from_str("The recorder failed:"), &event);
                let before_start = said.borrow_mut().take().map(|said| {
                    let why = problem.clone().unwrap_or_else(|| event.clone().into());
                    said.send(Err(why)).is_ok()
                });
                // (Once it started, said by its stop, which comes next, if it says what went wrong.)
                if before_start != Some(true) {
                    *failed.borrow_mut() = problem;
                }
            })
        };
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        recorder.set_onstart(Some(on_start.as_ref().unchecked_ref()));
        recorder.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        let unhook = |recorder: &web_sys::MediaRecorder| {
            recorder.set_ondataavailable(None);
            recorder.set_onstop(None);
            recorder.set_onstart(None);
            recorder.set_onerror(None);
        };
        if let Err(e) = recorder.start_with_time_slice(PIECE_MS) {
            unhook(&recorder);
            release(&stream);
            return Err(e);
        }
        // The recording counts from its start, as the recorder says it (at once for a browser's own; record.js once its
        // audio runs): until then it shows as starting, so nothing said before it is lost unseen.
        let waited = futures_util::future::select(started, gloo_timers::future::TimeoutFuture::new(START_MS)).await;
        if let futures_util::future::Either::Left((Ok(Err(problem)), _)) = waited {
            unhook(&recorder);
            let _ = recorder.stop();
            release(&stream);
            return Err(problem);
        }
        clock.borrow_mut().since = Some(js_sys::Date::now());
        let elapsed = self.elapsed;
        let ticking = Rc::clone(&clock);
        let ticker = Interval::new(250, move || {
            if elapsed.is_alive() {
                elapsed.set(ticking.borrow().total_ms() / 1000.0);
            }
        });
        acquire_wake_lock();
        Ok(Recording { id, recorder, stream, end, clock, _ticker: ticker, _closures: (on_data, on_stop, on_start, on_error) })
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

    /// Where a recording is starting or under way, if one is.
    pub fn recording_in(&self) -> Option<DraftKey> {
        if self.busy() { self.place.get() } else { None }
    }

    /// Whether a recording is starting or under way in `place`.
    pub fn busy_in(&self, place: DraftKey) -> bool {
        self.recording_in() == Some(place)
    }

    /// Whether a recording is under way (paused or not) in `place`, past the microphone's asking. Not tracked.
    pub fn started_in(&self, place: DraftKey) -> bool {
        self.started() && self.place.get_untracked() == Some(place)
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

    /// The key the recording under way in `place` sends its pieces under (`/api/voice/live/{key}`), if one is.
    pub fn live_key_in(&self, place: DraftKey) -> Option<String> {
        if self.place.get() != Some(place) {
            return None;
        }
        self.session.with(|s| s.as_ref().map(|r| r.id.to_string()))
    }

    /// The recording under way, as the person's other devices show it (`RecordingShown`), once it has started: tracks
    /// whether it is paused and which it is, not its time (read as it is now: the other devices count on from it).
    pub fn shown(&self) -> Option<polybius_protocol::RecordingShown> {
        let paused = self.paused.get();
        let live = self.session.with(|s| s.as_ref().map(|r| r.id.to_string()))?;
        #[allow(clippy::cast_possible_truncation)]
        let elapsed_ms = (self.elapsed.get_untracked() * 1000.0).round() as i64;
        #[allow(clippy::cast_possible_truncation)]
        let now = js_sys::Date::now() as i64;
        Some(polybius_protocol::RecordingShown { from: now - elapsed_ms, held_ms: paused.then_some(elapsed_ms), live, page: None })
    }
}

/// Over a sidebar entry's picture, a red dot while the page's recorder records in its conversation (`channel`, or a
/// thread in it): it goes on while the person looks elsewhere, and this says where (styles.css, `.rec-mark`).
pub fn recording_mark(channel: impl Fn() -> Option<Id> + 'static) -> View {
    let Some(recorder) = try_use_context::<Recorder>() else { return view! {} };
    let on = create_selector(move || recorder.recording_in().is_some_and(|(id, _)| Some(id) == channel()));
    view! { span(class=move || if on.get() { "rec-mark on" } else { "rec-mark" }, aria-hidden="true") }
}

/// What a recorder's `error` says went wrong (its `error`, a `DOMException`), if it says (a browser's own may give a
/// bare event).
fn recorder_problem(event: &web_sys::Event) -> Option<JsValue> {
    let problem = js_sys::Reflect::get(event, &JsValue::from_str("error")).ok()?;
    let name = js_sys::Reflect::get(&problem, &JsValue::from_str("name")).ok().and_then(|n| n.as_string());
    name.is_some_and(|n| !n.is_empty()).then_some(problem)
}

/// What the person is told when recording cannot start, or a recorder fails, by what the browser said (`problem`, a
/// `DOMException` or another error): each cause its own sentence, so a phone that refuses says why. Logged whole for
/// the console.
fn microphone_problem(problem: &JsValue) -> String {
    let name = js_sys::Reflect::get(problem, &JsValue::from_str("name")).ok().and_then(|n| n.as_string()).unwrap_or_default();
    web_sys::console::warn_2(&JsValue::from_str("The microphone could not start:"), problem);
    let secure = web_sys::window().is_some_and(|w| w.is_secure_context());
    let said = match name.as_str() {
        _ if !secure => tr("The microphone needs Polybius opened over HTTPS."),
        "NotAllowedError" | "SecurityError" => {
            tr("The microphone is not allowed here. Allow it for this site in the browser's or the phone's settings, and try again.")
        }
        "NotFoundError" | "OverconstrainedError" => tr("No microphone was found on this device."),
        "NotReadableError" | "AbortError" => tr("The microphone is busy elsewhere (a call, another app): free it and try again."),
        // (A browser with no recorder at all, `MediaRecorder` missing and no Opus encoder for record.js to stand in
        // with, says so with a ReferenceError; record.js says what this browser cannot do for it, its audio or its
        // encoder, with a NotSupportedError or the encoder's EncodingError.)
        "NotSupportedError" | "InvalidStateError" | "TypeError" | "ReferenceError" | "EncodingError" => {
            tr("This browser cannot record sound here.")
        }
        _ => tr("The microphone could not start. Try again."),
    };
    said.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(transcript: Option<&str>) -> Attachment {
        Attachment {
            id: polybius_protocol::testing::f(9),
            name: "voice.webm".into(),
            mime: "audio/webm".into(),
            size: 1,
            kind: AttachmentKind::Voice,
            duration_ms: Some(76_000),
            transcript: transcript.map(Into::into),
        }
    }

    #[test]
    fn a_voice_recording_is_named_by_its_type() {
        assert_eq!(voice_name("audio/mp4"), "voice.m4a");
        assert_eq!(voice_name("audio/webm;codecs=opus"), "voice.webm");
        assert_eq!(voice_name("audio/ogg; codecs=opus"), "voice.ogg");
        assert_eq!(voice_name("Audio/Ogg"), "voice.ogg");
        assert_eq!(voice_name(""), "voice.webm");
    }

    #[test]
    fn a_voice_message_has_one_element_wherever_it_shows() {
        let html = voice_chip_html(&voice(Some("Say <b>\"hi\"</b>")), Some((polybius_protocol::testing::c(7), polybius_protocol::testing::u(8))));
        assert!(
            html.starts_with(&format!(
                r#"<span class="voice-chip" role="group" data-voice="{}" data-ms="76000" data-channel="{}" data-author="{}""#,
                polybius_protocol::testing::f(9),
                polybius_protocol::testing::c(7),
                polybius_protocol::testing::u(8)
            )),
            "{html}"
        );
        // Every part, in order: play, holding what is left (its length, before it plays), the bars, the speed, the
        // transcript's button.
        let parts: Vec<&str> = html
            .match_indices("data-part=\"")
            .map(|(i, _)| &html[i + 11..])
            .map(|rest| &rest[..rest.find('"').unwrap()])
            .collect();
        assert_eq!(parts, ["play", "left", "bars", "speed", "text"]);
        assert!(html.contains(r#"data-part="left" aria-hidden="true">1:16</span></button>"#), "{html}");
        assert!(html.contains(">1×</button>"), "{html}");
        assert!(
            html.contains(
                r#"<button type="button" class="voice-chip-play" data-part="play" aria-label="Play" title="Play"><span"#
            ),
            "{html}"
        );
        assert!(html.contains(r#"aria-haspopup="dialog""#));
        // Its bars: two lines of all of them, the same rhythm as its message's before.
        assert_eq!(html.matches(r#"<span style="height:"#).count(), 2 * VOICE_BARS);
        // Nothing played yet, and not playing (no player on this page).
        assert!(html.contains("--played:0.000") && !html.contains("data-playing"), "{html}");
        // The transcript, escaped, for its menu.
        assert!(html.contains(r#"data-transcript="Say &lt;b&gt;&quot;hi&quot;&lt;/b&gt;""#) && !html.contains("<b>"), "{html}");
        // In a live draft (no message yet): the same element, which does not play.
        let draft = voice_chip_html(&voice(None), None);
        assert!(!draft.contains("data-channel") && !draft.contains("data-transcript"), "{draft}");
        assert_eq!(draft.matches("data-part=").count(), 5);
    }

    #[test]
    fn a_transcript_s_timed_blocks_show_their_times_apart() {
        let html = said_html("[0:00–0:12] Call <Bo>.\n[0:12–0:15] …\n[0:15–0:20] Then Cy.");
        assert_eq!(
            html,
            "<span class=\"voice-said-time\">0:00–0:12</span> Call &lt;Bo&gt;.\n\
             <span class=\"voice-said-time\">0:12–0:15</span> <span class=\"faint\">…</span>\n\
             <span class=\"voice-said-time\">0:15–0:20</span> Then Cy."
        );
        // A transcript with no blocks, or a line that only looks like one: as it is.
        assert_eq!(said_html("Call Bo.\n[note] here"), "Call Bo.\n[note] here");
    }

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
