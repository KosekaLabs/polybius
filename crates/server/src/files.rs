//! Attachments: files, images and voice messages sent with messages. A file is uploaded first (`POST /api/uploads`,
//! the raw bytes as the body), kept on disk under the data folder's `files/`, named by its id, and posted with its
//! message. It is served at `GET /api/files/{id}` to whoever may read that message (with byte ranges, which audio
//! players need; `?download=1` to download it). Only images and recordings of known types are shown in the page;
//! anything else is served as plain bytes to download, under a sandbox policy, so no uploaded file ever runs as a page
//! on our origin. Who fetches a file an agent sent, and how, is kept for it (see `downloads`).

use polybius_protocol::words::words;
use std::path::{Path as FsPath, PathBuf};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use polybius_protocol::{Attachment, AttachmentKind, EditTranscript, Event, Id, Kind, Message, Named};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
};

/// The largest upload accepted.
pub const MAX_UPLOAD: usize = 100 * 1024 * 1024;

/// The image types shown in the conversation. SVG too: it can carry scripts, but they never run, in a page as a picture
/// (`<img>`) or opened on its own (the `SANDBOX` policy every stored file is sent with).
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/svg+xml"];
/// How much of a file's start is read to tell what it is (an SVG's `<svg` may come after its XML declaration and a
/// comment).
const HEAD: usize = 1024;
/// The audio types a voice message may have (what browsers record, and common recordings).
const VOICE_TYPES: &[&str] =
    &["audio/webm", "audio/ogg", "audio/mp4", "audio/mpeg", "audio/aac", "audio/wav", "audio/x-wav", "audio/x-m4a"];

/// The policy sent with every stored file: whatever it is, it runs nothing and loads nothing.
pub const SANDBOX: &str = "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'";

/// A media type reduced to its essence: lowercase, without parameters (`Audio/WebM; codecs=opus` is `audio/webm`).
fn essence(mime: &str) -> String {
    mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// A `Content-Disposition` value that is always a valid header: an ASCII fallback name, and the real name encoded
/// (RFC 6266 and 5987).
pub fn disposition(inline: bool, name: &str) -> HeaderValue {
    let fallback: String =
        name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    let kind = if inline { "inline" } else { "attachment" };
    HeaderValue::from_str(&format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// A temporary file that removes itself when dropped, unless it is kept (renamed into place). An upload whose client
/// hangs up mid-way (its handler dropped) leaves nothing behind.
pub struct TempFile {
    path: PathBuf,
    kept: bool,
}

impl TempFile {
    pub fn path(&self) -> &FsPath {
        &self.path
    }

    /// Moves the file into place and keeps it.
    pub async fn persist(mut self, to: &FsPath) -> std::io::Result<()> {
        tokio::fs::rename(&self.path, to).await?;
        self.kept = true;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Streams a request body into a new temporary file at `path`, refusing more than `limit` bytes. Returns its size and
/// the file, which removes itself unless it is persisted.
pub async fn store_body(body: Body, path: &FsPath, limit: usize) -> ApiResult<(usize, TempFile)> {
    let mut file = tokio::fs::File::create(path).await.map_err(|e| {
        tracing::error!("Could not create {}: {e}", path.display());
        ApiError::Internal
    })?;
    let temporary = TempFile { path: path.to_owned(), kept: false };
    let mut size = 0usize;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return Err(ApiError::BadRequest("The upload was interrupted.".into()));
        };
        size += chunk.len();
        if size > limit {
            return Err(ApiError::BadRequest(words("A file is at most {size} MB.").with("size", limit / 1024 / 1024)));
        }
        if let Err(e) = file.write_all(&chunk).await {
            tracing::error!("Could not write {}: {e}", path.display());
            return Err(ApiError::Internal);
        }
    }
    if let Err(e) = file.flush().await {
        tracing::error!("Could not write {}: {e}", path.display());
        return Err(ApiError::Internal);
    }
    Ok((size, temporary))
}

/// The audio type of a recording, from its first bytes, when the browser did not say it (some record without a type).
async fn sniff_audio(path: &FsPath) -> Option<&'static str> {
    use tokio::io::AsyncReadExt;
    let mut head = [0u8; 12];
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let read = file.read(&mut head).await.ok()?;
    let head = &head[..read];
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("audio/webm")
    } else if head.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if head.len() >= 8 && &head[4..8] == b"ftyp" {
        Some("audio/mp4")
    } else if head.starts_with(b"RIFF") && head.len() >= 12 && &head[8..12] == b"WAVE" {
        Some("audio/wav")
    } else if head.starts_with(b"ID3") || head.starts_with(&[0xFF, 0xFB]) || head.starts_with(&[0xFF, 0xF3]) {
        Some("audio/mpeg")
    } else {
        None
    }
}

/// The audio and video types a file is played as, in the page (any other file downloads as plain bytes). A sound or a
/// picture that moves runs nothing, whatever it holds.
const MEDIA_TYPES: &[&str] = &[
    "audio/mpeg",
    "audio/mp4",
    "audio/aac",
    "audio/wav",
    "audio/flac",
    "audio/ogg",
    "audio/webm",
    "audio/aiff",
    "video/mp4",
    "video/quicktime",
    "video/webm",
    "video/ogg",
    "video/x-matroska",
];

/// What an audio or video file is, from its first bytes, its name's extension telling apart what they share (an MP4
/// holding sound alone, a WebM): none for anything else (a picture in an MP4's box, HEIC or AVIF, is none).
pub fn sniff_media(head: &[u8], name: &str) -> Option<&'static str> {
    let at = |range: std::ops::Range<usize>| head.get(range).unwrap_or_default();
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let extension = extension.as_str();
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        match extension {
            "weba" => Some("audio/webm"),
            "mkv" | "mka" => Some("video/x-matroska"),
            _ => Some("video/webm"),
        }
    } else if head.starts_with(b"OggS") {
        Some(if extension == "ogv" { "video/ogg" } else { "audio/ogg" })
    } else if at(4..8) == b"ftyp" {
        match at(8..12) {
            b"M4A " | b"M4B " | b"M4P " => Some("audio/mp4"),
            b"qt  " => Some("video/quicktime"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"avif" | b"avis" => None,
            _ => match extension {
                "m4a" | "m4b" | "aac" => Some("audio/mp4"),
                "mov" => Some("video/quicktime"),
                _ => Some("video/mp4"),
            },
        }
    } else if head.starts_with(b"RIFF") && at(8..12) == b"WAVE" {
        Some("audio/wav")
    } else if head.starts_with(b"fLaC") {
        Some("audio/flac")
    } else if head.starts_with(b"FORM") && matches!(at(8..12), b"AIFF" | b"AIFC") {
        Some("audio/aiff")
    } else if head.starts_with(b"ID3") {
        Some("audio/mpeg")
    } else if head.len() >= 2 && head[0] == 0xFF && head[1] & 0xF6 == 0xF0 {
        Some("audio/aac")
    } else if head.len() >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0 && matches!(extension, "mp3" | "mpga" | "mp2") {
        Some("audio/mpeg")
    } else {
        None
    }
}

/// A file's type as kept, from its first bytes: an audio or video type it is played as, else plain bytes; and an audio
/// file's length, measured from its sound (none when it cannot be read).
pub async fn file_type_of(path: &FsPath, head: &[u8], name: &str) -> (String, Option<i64>) {
    match sniff_media(head, name) {
        Some(media) if media.starts_with("audio/") => (media.to_owned(), crate::voice::measured(path).await),
        Some(media) => (media.to_owned(), None),
        None => ("application/octet-stream".to_owned(), None),
    }
}

/// The first bytes of a stored file, to tell what it is.
pub async fn head_of(path: &FsPath) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut head = vec![0u8; HEAD];
    let read = match tokio::fs::File::open(path).await {
        Ok(mut file) => file.read(&mut head).await.unwrap_or(0),
        Err(_) => 0,
    };
    head.truncate(read);
    head
}

/// The type of an image, from its first bytes (a file an agent attaches comes with no type).
fn sniff_image(head: &[u8]) -> Option<&'static str> {
    let at = |range: std::ops::Range<usize>| head.get(range).unwrap_or_default();
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.starts_with(b"RIFF") && at(8..12) == b"WEBP" {
        Some("image/webp")
    } else if at(4..8) == b"ftyp" && matches!(at(8..12), b"avif" | b"avis") {
        Some("image/avif")
    } else if is_svg(head) {
        Some("image/svg+xml")
    } else {
        None
    }
}

/// Whether a file's start is an SVG picture's: `<svg` first (after a byte order mark and blanks), or after an XML
/// declaration, a comment or a document type.
fn is_svg(head: &[u8]) -> bool {
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let text = text.trim_start();
    text.starts_with("<svg")
        || ((text.starts_with("<?xml") || text.starts_with("<!--") || text.starts_with("<!doctype svg"))
            && text.contains("<svg"))
}

/// Stores a file an agent attaches to its draft, read from `source` (which the caller opened safely), as an upload of
/// it would be: at most `limit` bytes, never empty, shown as an image if its first bytes say it is one, else a file to
/// download. Answers it, not sent yet, or why it could not be stored.
pub async fn store_from(
    state: &AppState,
    uploader: Id,
    name: &str,
    source: std::fs::File,
    limit: usize,
) -> Result<Attachment, String> {
    let temporary = TempFile { path: state.layout.files().join(temporary_name("attach")), kept: false };
    let path = temporary.path.clone();
    let copied = tokio::task::spawn_blocking(move || -> std::io::Result<(u64, Vec<u8>)> {
        use std::io::{Read, Write};
        let mut out = std::fs::File::create(&path)?;
        let size = std::io::copy(&mut source.take(limit as u64 + 1), &mut out)?;
        out.flush()?;
        let mut head = vec![0u8; HEAD];
        let read = std::fs::File::open(&path)?.read(&mut head)?;
        head.truncate(read);
        Ok((size, head))
    })
    .await
    .map_err(|e| format!("The file could not be read ({e})."))?;
    let (size, head) = copied.map_err(|e| format!("The file could not be read ({e})."))?;
    if size == 0 {
        return Err("The file is empty.".into());
    }
    if size > limit as u64 {
        return Err(format!("A file is at most {} MB.", limit / 1024 / 1024));
    }
    let name = clean_name(name);
    let (kind, mime, duration_ms) = match sniff_image(&head) {
        Some(image) => (AttachmentKind::Image, image.to_owned(), None),
        None => {
            let (mime, duration_ms) = file_type_of(temporary.path(), &head, &name).await;
            (AttachmentKind::File, mime, duration_ms)
        }
    };
    let size = i64::try_from(size).unwrap_or(i64::MAX);
    let id = crate::ids::new();
    {
        let conn = state.db.conn().await;
        conn.execute(
            "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, duration_ms, length_measured, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8)",
            (id, uploader, name.as_str(), mime.as_str(), size, kind_name(kind), duration_ms, now()),
        )
        .await
        .map_err(|e| format!("The file could not be kept ({e})."))?;
    }
    if let Err(e) = temporary.persist(&file_path(&state.layout.files(), id)).await {
        tracing::error!("Could not store the agent's file {id}: {e}");
        let _ = state.db.conn().await.execute("DELETE FROM attachments WHERE id = ?1", [id]).await;
        return Err("The file could not be kept.".into());
    }
    Ok(Attachment { id, name, mime, size, kind, duration_ms, transcript: None })
}

/// A name for a temporary file no one else uses at the same time.
pub fn temporary_name(prefix: &str) -> String {
    format!(".{prefix}.{}.part", crate::ids::random_hex(12))
}

const ATTACHMENT_COLUMNS: &str = "id, name, mime, size, kind, duration_ms, transcript";

fn kind_from(text: &str) -> AttachmentKind {
    match text {
        "image" => AttachmentKind::Image,
        "voice" => AttachmentKind::Voice,
        _ => AttachmentKind::File,
    }
}

fn kind_name(kind: AttachmentKind) -> &'static str {
    match kind {
        AttachmentKind::File => "file",
        AttachmentKind::Image => "image",
        AttachmentKind::Voice => "voice",
    }
}

fn attachment_from(row: &turso::Row) -> turso::Result<Attachment> {
    Ok(Attachment {
        id: row.id(0)?,
        name: row.get(1)?,
        mime: row.get(2)?,
        size: row.get(3)?,
        kind: kind_from(&row.get::<String>(4)?),
        duration_ms: row.get(5)?,
        transcript: row.get(6)?,
    })
}

/// Where an attachment's bytes live.
pub fn file_path(files: &FsPath, id: Id) -> PathBuf {
    files.join(id.as_str())
}

/// Gives each attachment's stored file (and its page, drawn or not) the name of its identifier where it still has the
/// name of the number it had before identifiers (see `renumber::messages`), its old name kept as a link to it (for a
/// version before, put back by a rollback), as every file named by a number is (see `layout`). Run as the server
/// starts, before anything reads a file; never writes over a file, and leaves what is not an attachment's.
pub fn name_files_by_identifier(files: &FsPath) {
    crate::layout::rename_keeping_links(
        files,
        |name| {
            let rest = name.trim_start_matches(|c: char| c.is_ascii_digit());
            matches!(rest, "" | ".page.png" | ".page.none")
                .then(|| crate::layout::file_named_by_identifier(name, "", polybius_protocol::Kind::Attachment))
                .flatten()
        },
        std::fs::FileType::is_file,
    );
}

/// Fills in the attachments of `messages`, read in one query.
pub async fn attach(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let ids: Vec<Id> = messages.iter().map(|m| m.id).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");
    let conn = db.conn().await;
    // (In the order they were uploaded.)
    let mut rows = conn
        .query(
            format!(
                "SELECT {ATTACHMENT_COLUMNS}, message_id FROM attachments WHERE message_id IN ({placeholders})
                 ORDER BY created_at, rowid"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let message_id = row.id(7)?;
        let attachment = attachment_from(&row)?;
        if let Some(message) = messages.iter_mut().find(|m| m.id == message_id) {
            message.attachments.push(attachment);
        }
    }
    Ok(())
}

/// Checks, before a message is posted, that its attachments are the uploader's own and not sent yet.
pub async fn check_unsent(db: &Db, uploader: Id, attachments: &[Id]) -> ApiResult<()> {
    let conn = db.conn().await;
    for id in attachments {
        let mut rows = conn
            .query("SELECT 1 FROM attachments WHERE id = ?1 AND uploader_id = ?2 AND message_id IS NULL", (*id, uploader))
            .await?;
        if rows.next().await?.is_none() {
            return Err(ApiError::BadRequest("An attachment was already sent, or is not yours.".into()));
        }
    }
    Ok(())
}

/// The attachments among `ids` that are `uploader`'s own and not sent yet, in the order asked (for a draft).
pub async fn unsent_of(db: &Db, uploader: Id, ids: &[Id]) -> ApiResult<Vec<Attachment>> {
    let conn = db.conn().await;
    let mut found = Vec::new();
    for id in ids {
        let mut rows = conn
            .query(
                format!(
                    "SELECT {ATTACHMENT_COLUMNS} FROM attachments WHERE id = ?1 AND uploader_id = ?2 AND message_id IS NULL"
                ),
                (*id, uploader),
            )
            .await?;
        if let Some(row) = rows.next().await?
            && !found.iter().any(|a: &Attachment| a.id == *id)
        {
            found.push(attachment_from(&row)?);
        }
    }
    Ok(found)
}

/// Ties uploaded attachments to the message just posted. Only the uploader's own attachments, not yet sent, are taken;
/// if one was taken meanwhile (the same file sent twice at once), none stays tied and the caller deletes the message.
pub async fn link(db: &Db, message_id: Id, uploader: Id, attachments: &[Id]) -> ApiResult<()> {
    let conn = db.conn().await;
    for id in attachments {
        let changed = conn
            .execute(
                "UPDATE attachments SET message_id = ?1 WHERE id = ?2 AND uploader_id = ?3 AND message_id IS NULL",
                (message_id, *id, uploader),
            )
            .await?;
        if changed == 0 {
            conn.execute("UPDATE attachments SET message_id = NULL WHERE message_id = ?1", [message_id]).await?;
            return Err(ApiError::BadRequest("An attachment was already sent, or is not yours.".into()));
        }
    }
    Ok(())
}

/// Takes the attachments of the messages in `message_ids` off: their rows and what is kept of them. Answers their ids:
/// their files are for the caller to delete once the change is in (`remove_stored`), so they stay if it is rolled back.
pub(crate) async fn take_off_of(db: &Db, message_ids: &[Id]) -> ApiResult<Vec<Id>> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; message_ids.len()].join(", ");
    let mut ids = Vec::new();
    {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                format!("SELECT id FROM attachments WHERE message_id IN ({placeholders})"),
                turso::params_from_iter(message_ids.to_vec()),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            ids.push(row.id(0)?);
        }
        drop(rows);
        // (Where people stopped in its voice messages goes with them, and who fetched them.)
        for table in KEPT_OF_ATTACHMENTS {
            conn.execute(
                format!(
                    "DELETE FROM {table} WHERE attachment_id IN \
                     (SELECT id FROM attachments WHERE message_id IN ({placeholders}))"
                ),
                turso::params_from_iter(message_ids.to_vec()),
            )
            .await?;
        }
        conn.execute(
            format!("DELETE FROM attachments WHERE message_id IN ({placeholders})"),
            turso::params_from_iter(message_ids.to_vec()),
        )
        .await?;
    }
    Ok(ids)
}

/// Takes the attachments of the channel `channel_id`'s messages off, on `conn`, which the caller holds (in its
/// transaction, deleting the channel): their rows and what is kept of them. Answers their ids: their files are deleted
/// once the change is in (`remove_stored`), and stay if it is rolled back.
pub(crate) async fn take_off_channel(conn: &turso::Connection, channel_id: Id) -> turso::Result<Vec<Id>> {
    let of_channel = "SELECT id FROM attachments WHERE message_id IN (SELECT id FROM messages WHERE channel_id = ?1)";
    let mut ids = Vec::new();
    let mut rows = conn.query(of_channel, [channel_id]).await?;
    while let Some(row) = rows.next().await? {
        ids.push(row.id(0)?);
    }
    drop(rows);
    for table in KEPT_OF_ATTACHMENTS {
        conn.execute(&format!("DELETE FROM {table} WHERE attachment_id IN ({of_channel})"), [channel_id]).await?;
    }
    conn.execute(&format!("DELETE FROM attachments WHERE id IN ({of_channel})"), [channel_id]).await?;
    Ok(ids)
}

/// What is kept of each attachment beside it (where people stopped in a voice message, who fetched a file): it goes
/// with the attachment.
const KEPT_OF_ATTACHMENTS: [&str; 2] = ["voice_positions", "file_fetches"];

/// Takes the attachments `ids` off the message `message_id`, on `conn`, which the caller holds (in its transaction):
/// their rows and what is kept of them. Says whether each was that message's (none is left half taken off: the caller
/// rolls back when one was not). Their files are deleted once the change is in (`remove_stored`).
pub(crate) async fn take_off(conn: &turso::Connection, message_id: Id, ids: &[Id]) -> turso::Result<bool> {
    for id in ids {
        let gone = conn.execute("DELETE FROM attachments WHERE id = ?1 AND message_id = ?2", (*id, message_id)).await?;
        if gone == 0 {
            return Ok(false);
        }
        for table in KEPT_OF_ATTACHMENTS {
            conn.execute(format!("DELETE FROM {table} WHERE attachment_id = ?1"), [*id]).await?;
        }
    }
    Ok(true)
}

/// Deletes the stored files of the attachments `ids` (their rows gone).
pub async fn remove_stored(files: &FsPath, ids: &[Id]) {
    for id in ids {
        let _ = tokio::fs::remove_file(file_path(files, *id)).await;
        // (And its page, drawn or not.)
        let _ = tokio::fs::remove_file(page_path(files, *id)).await;
        let _ = tokio::fs::remove_file(no_page_path(files, *id)).await;
    }
}

#[derive(Deserialize)]
pub struct UploadQuery {
    name: String,
    /// `voice` for a voice message; otherwise an image or a file, by its type.
    kind: Option<String>,
    duration_ms: Option<i64>,
    /// For a voice message, the key of its recording sent live as it was made (`transcribe::live`).
    live: Option<String>,
}

/// A file name safe to show and to send back in a header: no path, no control characters, at most 200 characters.
fn clean_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = base.chars().filter(|c| !c.is_control() && *c != '"').take(200).collect();
    if name.trim().is_empty() { "file".into() } else { name.trim().to_owned() }
}

/// `POST /api/uploads?name=&kind=&duration_ms=&live=`: stores a file (the body, streamed to disk) to send with a message.
pub async fn upload(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<Attachment>)> {
    let name = clean_name(&query.name);
    let declared = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(essence).unwrap_or_default();
    let (mut stored, mut temporary) =
        store_body(body, &state.layout.files().join(temporary_name("upload")), MAX_UPLOAD).await?;
    // A voice message that came empty or unreadable (Safari's recordings sometimes do), while it came live as it was
    // recorded: it is what came live (never lost for its file alone).
    let voice = query.kind.as_deref() == Some("voice");
    let unreadable =
        voice && (stored == 0 || (!VOICE_TYPES.contains(&declared.as_str()) && sniff_audio(temporary.path()).await.is_none()));
    if unreadable && let Some(key) = query.live.as_deref() {
        let path = state.layout.files().join(temporary_name("upload"));
        let copy = TempFile { path, kept: false };
        if let Some(size) = crate::transcribe::live::copy_of(me.id, key, copy.path()).await {
            tracing::warn!("A voice message came unreadable ({stored} bytes): it is the recording that came live instead");
            stored = usize::try_from(size).unwrap_or(usize::MAX);
            temporary = copy;
        }
    }
    let declared = if unreadable && stored > 0 { String::new() } else { declared };
    if stored == 0 {
        return Err(ApiError::BadRequest("The file is empty.".into()));
    }
    let (kind, mime) = match query.kind.as_deref() {
        Some("voice") if VOICE_TYPES.contains(&declared.as_str()) => (AttachmentKind::Voice, declared),
        Some("voice") => match sniff_audio(temporary.path()).await {
            Some(audio) => (AttachmentKind::Voice, audio.to_owned()),
            None => {
                return Err(ApiError::BadRequest("A voice message must be an audio recording.".into()));
            }
        },
        _ if IMAGE_TYPES.contains(&declared.as_str()) => (AttachmentKind::Image, declared),
        // Anything else is a file: played if its first bytes say it is sound or video, else to download, whatever it
        // claims to be.
        _ => (AttachmentKind::File, String::new()),
    };
    let size = i64::try_from(stored).unwrap_or(i64::MAX);
    // A voice message's length is its sound's, measured here; the length the browser counted serves only when its
    // sound cannot be read. An audio file's is measured too.
    let (mime, file_length) = if kind == AttachmentKind::File {
        file_type_of(temporary.path(), &head_of(temporary.path()).await, &name).await
    } else {
        (mime, None)
    };
    let measured = if kind == AttachmentKind::Voice { crate::voice::measured(temporary.path()).await } else { file_length };
    let duration_ms = match kind {
        AttachmentKind::Voice => measured.or(query.duration_ms).map(|ms| ms.clamp(0, 86_400_000)),
        _ => file_length,
    };

    let id = crate::ids::new();
    {
        let conn = state.db.conn().await;
        let measured = i64::from(measured.is_some() || kind == AttachmentKind::File);
        conn.execute(
            "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, duration_ms, length_measured, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            (id, me.id, name.as_str(), mime.as_str(), size, kind_name(kind), duration_ms, measured, now()),
        )
        .await?;
    }
    if let Err(e) = temporary.persist(&file_path(&state.layout.files(), id)).await {
        tracing::error!("Could not store the upload {id}: {e}");
        state.db.conn().await.execute("DELETE FROM attachments WHERE id = ?1", [id]).await?;
        return Err(ApiError::Internal);
    }
    if kind == AttachmentKind::Voice {
        crate::voice::transcribe_later(state.clone(), id, query.live.map(|key| (me.id, key)));
    }
    let attachment = Attachment { id, name, mime, size, kind, duration_ms, transcript: None };
    Ok((StatusCode::CREATED, Json(attachment)))
}

/// The attachment `id`, its uploader, and the message it was sent with.
pub(crate) async fn attachment_by_id(db: &Db, id: Id) -> ApiResult<Option<(Attachment, Id, Option<Id>)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(format!("SELECT {ATTACHMENT_COLUMNS}, uploader_id, message_id FROM attachments WHERE id = ?1"), [id])
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some((attachment_from(&row)?, row.id(7)?, row.id_if_any(8)?)),
        None => None,
    })
}

/// Whether the attachment `id`, not sent yet, is in a draft of `uploader`'s that `reader` sees, in a place `reader` is
/// in (an agent's draft, or for an agent, a draft its writer shares: see `drafts`).
pub async fn in_draft_for(state: &AppState, uploader: Id, id: Id, reader: Id) -> ApiResult<bool> {
    for channel_id in state.live.drafts(|d| d.showing(uploader, id, reader)) {
        let channel = crate::chat::channel_by_id(&state.db, channel_id).await?;
        if channel.is_some_and(|c| c.members.contains(&reader)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `GET /api/files/{id}`: an attachment's bytes, for whoever may read its message. Before it is sent, for its uploader,
/// and for the members of a place where a draft they see holds it (they see it as they will once it is sent): an
/// agent's draft, which everyone there sees; a person's, only the agents there.
pub async fn serve(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
    request: Request,
) -> ApiResult<Response> {
    let id = id.id(Kind::Attachment);
    let not_found = || ApiError::NotFound("This file does not exist.".into());
    let (attachment, uploader, message) = attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    match message {
        Some(message_id) => {
            crate::chat::accessible_message(&state.db, message_id, &me).await?;
        }
        None if uploader == me.id => {}
        None if in_draft_for(&state, uploader, id, me.id).await? => {}
        None => return Err(not_found()),
    }
    // Images and recordings of an allowed type show in the page; anything else downloads as plain bytes. Asked for as
    // a download (`?download=1`), any file downloads.
    let essence = essence(&attachment.mime);
    let shown = match attachment.kind {
        AttachmentKind::Image => IMAGE_TYPES.contains(&essence.as_str()),
        AttachmentKind::Voice => VOICE_TYPES.contains(&essence.as_str()),
        AttachmentKind::File => MEDIA_TYPES.contains(&essence.as_str()),
    };
    let fetch = crate::downloads::Fetch::of(request.uri().query(), shown);
    let counted = crate::downloads::counts(request.headers().get(header::RANGE).and_then(|v| v.to_str().ok()));
    let mut response = ServeFile::new(file_path(&state.layout.files(), id))
        .oneshot(request)
        .await
        .map_err(|_| ApiError::Internal)?
        .map(Body::new);
    // Who fetched a sent file, and how, is kept for the agent that sent it (see `downloads`).
    let served = response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED;
    if let Some(message_id) = message
        && served
        && counted
    {
        crate::downloads::fetched(&state, &me, &attachment, uploader, message_id, fetch);
    }
    let headers = response.headers_mut();
    let content_type = if shown { essence.as_str() } else { "application/octet-stream" };
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(header::CONTENT_DISPOSITION, disposition(fetch == crate::downloads::Fetch::View, &attachment.name));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    Ok(response.into_response())
}

/// How much of a Markdown document its page shows (its beginning), in bytes.
const PAGE_TEXT: usize = 6000;
/// The width of a PDF's first page as its miniature shows it, in pixels.
const PAGE_WIDTH: f32 = 480.0;
/// The largest PDF whose first page is drawn.
const PAGE_PDF_MOST: u64 = 64 * 1024 * 1024;
/// How long drawing a PDF's first page may take.
const PAGE_TIME: std::time::Duration = std::time::Duration::from_secs(20);

/// What kind of page a file shows as: a Markdown document, a PDF, or none.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PageKind {
    /// A Markdown document, or any other text: its beginning.
    Text,
    Pdf,
}

fn page_kind(attachment: &Attachment) -> Option<PageKind> {
    let essence = essence(&attachment.mime);
    let extension = attachment.name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    if essence == "application/pdf" || extension == "pdf" {
        Some(PageKind::Pdf)
    } else if essence == "text/markdown"
        || matches!(extension.as_str(), "md" | "markdown")
        || polybius_protocol::TEXT_EXTENSIONS.contains(&extension.as_str())
    {
        Some(PageKind::Text)
    } else {
        None
    }
}

/// Where a PDF's first page, drawn, is kept beside its file (and that it could not be drawn).
fn page_path(files: &FsPath, id: Id) -> PathBuf {
    files.join(format!("{id}.page.png"))
}

fn no_page_path(files: &FsPath, id: Id) -> PathBuf {
    files.join(format!("{id}.page.none"))
}

/// One PDF drawn at a time: the server is shared.
static DRAWING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// `GET /api/files/{id}/page`: a document's page, for its miniature and its preview, to whoever may read the file: a
/// Markdown document's beginning (as text, the app renders it), a PDF's first page (a PNG, drawn once and kept beside
/// the file). Not a download: it is not counted as one.
pub async fn page(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<Named>) -> ApiResult<Response> {
    let id = id.id(Kind::Attachment);
    let not_found = || ApiError::NotFound("This file does not exist.".into());
    let (attachment, uploader, message) = attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    match message {
        Some(message_id) => {
            crate::chat::accessible_message(&state.db, message_id, &me).await?;
        }
        None if uploader == me.id => {}
        None if in_draft_for(&state, uploader, id, me.id).await? => {}
        None => return Err(not_found()),
    }
    let files = state.layout.files();
    let stored = file_path(&files, id);
    let no_page = || ApiError::NotFound("This file has no page to show.".into());
    let (body, content_type) = match page_kind(&attachment).ok_or_else(no_page)? {
        PageKind::Text => {
            let mut bytes = Vec::with_capacity(PAGE_TEXT);
            let file = tokio::fs::File::open(&stored).await.map_err(|_| not_found())?;
            tokio::io::AsyncReadExt::read_to_end(&mut tokio::io::AsyncReadExt::take(file, PAGE_TEXT as u64), &mut bytes)
                .await
                .map_err(|_| ApiError::Internal)?;
            // (Cut between two characters.)
            let mut end = bytes.len();
            while end > 0 && std::str::from_utf8(&bytes[..end]).is_err() && bytes.len() - end < 4 {
                end -= 1;
            }
            (String::from_utf8_lossy(&bytes[..end]).into_owned().into_bytes(), "text/plain; charset=utf-8")
        }
        PageKind::Pdf => (pdf_page(&files, id, &stored).await.ok_or_else(no_page)?, "image/png"),
    };
    let mut response = Body::from(body).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400"));
    Ok(response)
}

/// A PDF's first page as a PNG: kept from before, else drawn now (one at a time, `PAGE_TIME` at most) and kept. None
/// when it cannot be drawn (that is kept too, so it is not tried again).
async fn pdf_page(files: &FsPath, id: Id, stored: &FsPath) -> Option<Vec<u8>> {
    let kept = page_path(files, id);
    if let Ok(png) = tokio::fs::read(&kept).await {
        return Some(png);
    }
    if tokio::fs::try_exists(no_page_path(files, id)).await.unwrap_or(false) {
        return None;
    }
    let size = tokio::fs::metadata(stored).await.ok()?.len();
    let _turn = DRAWING.acquire().await.ok()?;
    // (Drawn meanwhile by another request.)
    if let Ok(png) = tokio::fs::read(&kept).await {
        return Some(png);
    }
    let drawn = if size > PAGE_PDF_MOST {
        None
    } else {
        let bytes = tokio::fs::read(stored).await.ok()?;
        let drawing = tokio::task::spawn_blocking(move || first_page(bytes));
        tokio::time::timeout(PAGE_TIME, drawing).await.ok().and_then(Result::ok).flatten()
    };
    match &drawn {
        Some(png) => {
            let part = files.join(format!(".{id}.page.png.part"));
            if tokio::fs::write(&part, png).await.is_ok() {
                let _ = tokio::fs::rename(&part, &kept).await;
            }
        }
        None => {
            let _ = tokio::fs::write(no_page_path(files, id), b"").await;
        }
    }
    drawn
}

/// A PDF's first page, drawn `PAGE_WIDTH` wide on white, as a PNG.
fn first_page(bytes: Vec<u8>) -> Option<Vec<u8>> {
    let pdf = hayro::hayro_syntax::Pdf::new(bytes).ok()?;
    let pages = pdf.pages();
    let page = pages.first()?;
    let (width, _) = page.render_dimensions();
    if width <= 0.0 {
        return None;
    }
    let scale = (PAGE_WIDTH / width).min(4.0);
    let settings = hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE };
    let cache = hayro::RenderCache::new();
    let pixmap = hayro::render(
        page,
        &cache,
        &hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        &settings,
    );
    pixmap.into_png().ok()
}

/// `PATCH /api/attachments/{id}`: corrects a voice message's transcript, while it is still its sender's, in their
/// message box: once sent, a transcript stays as it was sent.
pub async fn edit_transcript(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
    Json(form): Json<EditTranscript>,
) -> ApiResult<Json<Attachment>> {
    let id = id.id(Kind::Attachment);
    let not_found = || ApiError::NotFound("This voice message does not exist.".into());
    let (attachment, uploader, message) = attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    if uploader != me.id {
        return Err(not_found());
    }
    if attachment.kind != AttachmentKind::Voice {
        return Err(ApiError::BadRequest("Only a voice message has a transcript.".into()));
    }
    if message.is_some() {
        return Err(ApiError::Forbidden("A transcript is corrected only before its voice message is sent.".into()));
    }
    let transcript: String = form.transcript.trim().chars().take(20_000).collect();
    state.db.conn().await.execute("UPDATE attachments SET transcript = ?1 WHERE id = ?2", (transcript.as_str(), id)).await?;
    let (attachment, _, _) = attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    // (The drafts holding it hold it corrected: on another device of its writer's, the box shows it so.)
    let told = state.live.drafts(|d| d.renewed(&attachment));
    crate::drafts::tell(&state, told);
    Ok(Json(attachment))
}

/// `GET /api/attachments/{id}`: a file as its uploader has it before sending it (a voice message's transcript, once
/// made, for its pill in the message box), or as a message carrying it shows it to who may read that message.
pub async fn attachment(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
) -> ApiResult<Json<Attachment>> {
    let id = id.id(Kind::Attachment);
    let not_found = || ApiError::NotFound("This file does not exist.".into());
    let (attachment, uploader, message) = attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    match message {
        Some(message_id) => {
            crate::chat::accessible_message(&state.db, message_id, &me).await?;
        }
        None if uploader == me.id => {}
        None => return Err(not_found()),
    }
    Ok(Json(attachment))
}

/// Sets a transcript produced by the server (the transcription), and tells the people concerned.
pub async fn set_transcript(state: &AppState, id: Id, transcript: &str) -> ApiResult<()> {
    let Some((_, _, message)) = attachment_by_id(&state.db, id).await? else {
        return Ok(());
    };
    state
        .db
        .conn()
        .await
        .execute("UPDATE attachments SET transcript = ?1 WHERE id = ?2 AND transcript IS NULL", (transcript, id))
        .await?;
    // (Not sent yet: the drafts holding it hold its transcript now, so the box shows it on every device.)
    if message.is_none()
        && let Some((attachment, _, _)) = attachment_by_id(&state.db, id).await?
    {
        let told = state.live.drafts(|d| d.renewed(&attachment));
        crate::drafts::tell(state, told);
    }
    if let Some(message_id) = message
        && let Some(message) = crate::chat::message_by_id(&state.db, message_id).await?
        && let Some(channel) = crate::chat::channel_by_id(&state.db, message.channel_id).await?
    {
        state.live.send(crate::chat::audience(&channel), Event::MessageEdited(message));
        // (An agent that read it before its transcript was in is told it is now: when there is one to read.)
        if !transcript.trim().is_empty() {
            crate::message_edits::notice::transcribed(state, message_id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::f;

    /// A stored file named by its attachment's number before identifiers is named by its identifier, its page too, the
    /// old names kept as links to them; what is no attachment's stays as it is.
    #[test]
    fn stored_files_are_named_by_their_identifiers_their_old_names_kept_as_links() {
        let files = std::env::temp_dir().join(format!("polybius-files-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&files);
        std::fs::create_dir_all(&files).unwrap();
        for (name, text) in [("7", "bytes"), ("7.page.png", "page"), ("notes.txt", "other"), ("0", "none")] {
            std::fs::write(files.join(name), text).unwrap();
        }
        name_files_by_identifier(&files);
        assert_eq!(std::fs::read_to_string(file_path(&files, f(7))).unwrap(), "bytes");
        assert_eq!(std::fs::read_to_string(files.join(format!("{}.page.png", f(7)))).unwrap(), "page");
        for old in ["7", "7.page.png"] {
            assert!(std::fs::symlink_metadata(files.join(old)).unwrap().is_symlink(), "{old}");
        }
        assert_eq!(std::fs::read_to_string(files.join("7")).unwrap(), "bytes", "a version before still reads it");
        for kept in ["notes.txt", "0"] {
            assert!(std::fs::symlink_metadata(files.join(kept)).unwrap().is_file(), "{kept}");
        }
        // (Once more, at the next start: nothing changes.)
        name_files_by_identifier(&files);
        assert_eq!(std::fs::read_to_string(file_path(&files, f(7))).unwrap(), "bytes");
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn an_svg_is_told_by_its_start_and_shown_as_a_picture() {
        let svg = |text: &str| sniff_image(text.as_bytes());
        assert_eq!(svg(r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#), Some("image/svg+xml"));
        assert_eq!(svg("\u{feff}  \n<SVG viewBox='0 0 1 1'></SVG>"), Some("image/svg+xml"));
        assert_eq!(svg("<?xml version=\"1.0\"?>\n<!-- drawn -->\n<svg></svg>"), Some("image/svg+xml"));
        assert_eq!(svg("<?xml version=\"1.0\"?><note/>"), None, "XML that is no picture");
        assert_eq!(svg("<html><svg></svg></html>"), None, "a page holding one");
        assert_eq!(svg("plain words"), None);
        assert!(IMAGE_TYPES.contains(&"image/svg+xml"));
        // Whatever it is, a stored file runs nothing: no script, nothing loaded from elsewhere.
        assert!(SANDBOX.starts_with("sandbox;") && SANDBOX.contains("default-src 'none'"));
    }

    /// A PDF of one page, 200 by 300 points, with a red square on it.
    fn one_page_pdf() -> Vec<u8> {
        let content = "1 0 0 rg 20 20 100 100 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R /Resources << >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_pdfs_first_page_is_drawn_as_its_miniature() {
        let png = first_page(one_page_pdf()).expect("drawn");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (width, height) = (
            u32::from_be_bytes(png[16..20].try_into().unwrap()),
            u32::from_be_bytes(png[20..24].try_into().unwrap()),
        );
        assert_eq!((width, height), (480, 720), "PAGE_WIDTH wide, as tall as its shape makes it");
        // What is no PDF is not drawn.
        assert!(first_page(b"%PDF-1.4 nothing".to_vec()).is_none());
        assert!(first_page(b"plain words".to_vec()).is_none());
    }

    #[tokio::test]
    async fn a_pdfs_page_is_drawn_once_and_one_that_cannot_be_is_not_tried_again() {
        let folder = std::env::temp_dir().join(format!("polybius-pages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let files = folder.as_path();
        let (good, bad) = (files.join("1"), files.join("2"));
        std::fs::write(&good, one_page_pdf()).unwrap();
        std::fs::write(&bad, b"not a pdf").unwrap();
        let drawn = pdf_page(files, f(1), &good).await.expect("drawn");
        assert_eq!(std::fs::read(page_path(files, f(1))).unwrap(), drawn, "kept beside the file");
        // Kept: the file itself changed, the page is what was drawn.
        std::fs::write(&good, b"changed").unwrap();
        assert_eq!(pdf_page(files, f(1), &good).await, Some(drawn));
        assert_eq!(pdf_page(files, f(2), &bad).await, None);
        assert!(no_page_path(files, f(2)).exists());
        // Its file removed, its page goes with it.
        remove_stored(files, &[f(1), f(2)]).await;
        assert!(!page_path(files, f(1)).exists() && !no_page_path(files, f(2)).exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn markdown_and_pdf_files_show_as_pages() {
        let file = |name: &str, mime: &str| Attachment {
            id: f(1),
            name: name.into(),
            mime: mime.into(),
            size: 1,
            kind: polybius_protocol::AttachmentKind::File,
            duration_ms: None,
            transcript: None,
        };
        assert!(page_kind(&file("Plan.md", "application/octet-stream")) == Some(PageKind::Text));
        assert!(page_kind(&file("notes", "text/markdown; charset=utf-8")) == Some(PageKind::Text));
        assert!(page_kind(&file("Deck.PDF", "")) == Some(PageKind::Pdf));
        assert!(page_kind(&file("scan", "application/pdf")) == Some(PageKind::Pdf));
        assert!(page_kind(&file("photo.png", "image/png")).is_none());
        assert!(page_kind(&file("main.RS", "application/octet-stream")) == Some(PageKind::Text));
        assert!(page_kind(&file("notes.txt", "")) == Some(PageKind::Text));
        assert!(page_kind(&file("archive.zip", "")).is_none());
    }

    #[test]
    fn sound_and_video_are_told_by_their_first_bytes() {
        let ftyp = |brand: &[u8; 4]| [&[0, 0, 0, 0x20][..], b"ftyp", brand, &[0; 4]].concat();
        assert_eq!(sniff_media(b"ID3\x04\0\0", "song.mp3"), Some("audio/mpeg"));
        assert_eq!(sniff_media(&[0xFF, 0xFB, 0x90, 0], "song.mp3"), Some("audio/mpeg"));
        assert_eq!(sniff_media(&[0xFF, 0xFB, 0x90, 0], "data.bin"), None);
        assert_eq!(sniff_media(&ftyp(b"M4A "), "talk.m4a"), Some("audio/mp4"));
        assert_eq!(sniff_media(&ftyp(b"isom"), "clip.mp4"), Some("video/mp4"));
        assert_eq!(sniff_media(&ftyp(b"qt  "), "clip.mov"), Some("video/quicktime"));
        assert_eq!(sniff_media(&ftyp(b"heic"), "photo.heic"), None);
        assert_eq!(sniff_media(b"RIFF\0\0\0\0WAVEfmt ", "a.wav"), Some("audio/wav"));
        assert_eq!(sniff_media(b"fLaC\0", "a.flac"), Some("audio/flac"));
        assert_eq!(sniff_media(&[0x1A, 0x45, 0xDF, 0xA3], "clip.webm"), Some("video/webm"));
        assert_eq!(sniff_media(b"PK\x03\x04", "a.zip"), None);
    }
}
