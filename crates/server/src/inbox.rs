//! The agent's inbox: the files attached to the messages it reads, so it can open them (Claude Code reads images, PDFs
//! and text). It only ever holds what the agent reads, so it gets no file of a message it does not read anyway. The
//! agent has one, outside its home (`inbox/session` in the agent's folder), given read only to its session, where its
//! container shows it as its home's `inbox` (see `work::view`): what it reads, with its `read` tool or given with a
//! request (a scheduled wake-up's thread; the conversation, when it has no tools), brings the files there
//! (`<message id>/<name>`), wherever it read them, and the inbox is emptied when its session has nothing left to do,
//! and when it closes. Voice messages are read by their transcripts
//! instead.

use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
};

use polybius_protocol::{Attachment, AttachmentKind, Id, Message};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{AppState, layout::Layout};

/// The largest file the agent is given.
const MAX_FILE: i64 = 25 * 1024 * 1024;
/// The most it is given with one request, the newest messages' files first.
const MAX_TOTAL: i64 = 200 * 1024 * 1024;

/// The files given to the agent with a request: where it finds each attachment of the conversation it reads in its
/// place's inbox (`<message id>/<name>`), by the attachment's id (none: too large to be given).
pub struct Inbox {
    places: HashMap<Id, Option<PathBuf>>,
    /// The agent's inbox, on the server.
    own: PathBuf,
    /// Where the agent's container shows it.
    shown: PathBuf,
}

impl Inbox {
    /// The agent's inbox, with nothing planned yet, which its container shows at `shown`.
    pub fn of_agent(layout: &Layout, shown: &FsPath) -> Inbox {
        Inbox { places: HashMap::new(), own: layout.agent_inbox(), shown: shown.to_owned() }
    }

    /// Plans where the attachments of `messages` go in this inbox, the newest messages' first while they fit.
    pub fn replan(&mut self, messages: &[Message]) {
        self.places = places_in(messages);
    }

    /// Copies the files in, from where the server keeps them, beside those of the messages before (a turn may still
    /// read them). The agent can change nothing there (it is given read only), so what is there is the server's own.
    pub async fn fill(&self, state: &AppState) -> Result<(), String> {
        let given: Vec<(Id, PathBuf)> =
            self.places.iter().filter_map(|(id, path)| Some((*id, self.own.join(path.as_ref()?)))).collect();
        crate::work::real_folders(state.layout.root(), &self.own)?;
        for (id, path) in given {
            if let Some(parent) = path.parent()
                && let Err(e) = std::fs::create_dir(parent)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(format!("could not make {}: {e}", parent.display()));
            }
            // (A file given with an earlier message is there already.)
            match copy(&crate::files::file_path(&state.layout.files(), id), &path).await {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    tracing::warn!("Attachment {id} could not be given to the agent: {e}");
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Empties the agent's inbox. The folder itself stays: its session sees it where it was given.
pub fn empty(layout: &Layout) -> Result<(), String> {
    let own = layout.agent_inbox();
    let entries = match std::fs::read_dir(&own) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not empty {}: {e}", own.display())),
        Ok(entries) => entries,
    };
    for entry in entries.flatten() {
        let removed = match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(entry.path()),
            _ => std::fs::remove_file(entry.path()),
        };
        if let Err(e) = removed {
            return Err(format!("could not empty {}: {e}", own.display()));
        }
    }
    Ok(())
}

/// Where the attachments of `messages` go in an inbox, the newest messages' first while they fit.
fn places_in(messages: &[Message]) -> HashMap<Id, Option<PathBuf>> {
    let mut places = HashMap::new();
    let mut total = 0;
    for message in messages.iter().rev() {
        let mut names = HashSet::new();
        // (A voice message's sound too: its transcript is told, its recording given, to listen to or hear again.)
        for attachment in &message.attachments {
            // (Two files of one message with the same name each keep their own.)
            let mut name = safe_name(attachment);
            while !names.insert(name.clone()) {
                name = format!("{}-{name}", attachment.id);
            }
            let fits = (0..=MAX_FILE).contains(&attachment.size) && total + attachment.size <= MAX_TOTAL;
            if fits {
                total += attachment.size;
            }
            places.insert(attachment.id, fits.then(|| FsPath::new(message.id.as_str()).join(name)));
        }
    }
    places
}

/// How the transcript shows an attachment: where the agent finds it, or that it is not given (or, without an inbox,
/// only its name).
pub fn said(inbox: Option<&Inbox>, attachment: &Attachment) -> String {
    format!(" [attached: {}]", given(inbox, attachment))
}

/// An attachment as the agent is told of it: its name, and where it finds it (`plan.png, at …/plan.png`), or that it
/// is not given (or, without an inbox, only its name).
pub fn given(inbox: Option<&Inbox>, attachment: &Attachment) -> String {
    let Some(inbox) = inbox else { return attachment.name.clone() };
    match inbox.places.get(&attachment.id) {
        Some(Some(path)) => format!("{}, at {}", attachment.name, inbox.shown.join(path).display()),
        Some(None) => format!("{}, too large to be given to you", attachment.name),
        None => attachment.name.clone(),
    }
}

/// Where the agent finds a voice message's recording in its inbox, if it was given (none: too large, or no inbox).
pub fn sound(inbox: Option<&Inbox>, attachment: &Attachment) -> Option<String> {
    let path = inbox?.places.get(&attachment.id)?.as_ref()?;
    Some(inbox?.shown.join(path).display().to_string())
}

/// Copies a stored file into the inbox, as a new file (never through anything already there), up to the largest size.
async fn copy(from: &FsPath, to: &FsPath) -> std::io::Result<()> {
    let source = tokio::fs::File::open(from).await?;
    let mut target = tokio::fs::OpenOptions::new().write(true).create_new(true).open(to).await?;
    tokio::io::copy(&mut source.take(MAX_FILE.unsigned_abs()), &mut target).await?;
    target.flush().await
}

/// The extensions an image of each type may have, the usual one first.
const IMAGE_EXTENSIONS: [(&str, &[&str]); 5] = [
    ("image/png", &["png"]),
    ("image/jpeg", &["jpg", "jpeg"]),
    ("image/gif", &["gif"]),
    ("image/webp", &["webp"]),
    ("image/avif", &["avif"]),
];

/// An attachment's name as a file in the inbox: letters, digits, `.`, `-` and `_` (anything else made `_`), never
/// hidden, at most a hundred characters before its extension, and, for an image, the extension of its type (Claude
/// Code tells an image by it).
fn safe_name(attachment: &Attachment) -> String {
    let plain: String =
        attachment.name.chars().map(|c| if c.is_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    let plain = plain.trim_start_matches(['.', '-']);
    let (stem, extension) = match plain.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && (1..=10).contains(&extension.chars().count()) => {
            (stem, Some(extension.to_owned()))
        }
        _ => (plain, None),
    };
    // (At most 150 bytes, whatever the script: a file's name holds 255, with the extension and a prefix to come.)
    let source = stem;
    let mut stem = String::new();
    for c in source.chars() {
        if stem.len() + c.len_utf8() > 150 {
            break;
        }
        stem.push(c);
    }
    if stem.is_empty() {
        stem = "file".into();
    }
    let wanted = IMAGE_EXTENSIONS.iter().find(|(mime, _)| *mime == attachment.mime).map(|(_, extensions)| *extensions);
    let extension = match (attachment.kind, wanted, extension) {
        (AttachmentKind::Image, Some(wanted), Some(extension)) if wanted.contains(&extension.to_lowercase().as_str()) => {
            Some(extension.to_lowercase())
        }
        // (An image named otherwise keeps its name whole, and takes its type's extension after it.)
        (AttachmentKind::Image, Some(wanted), extension) => {
            if let Some(extension) = extension {
                stem = format!("{stem}_{extension}");
            }
            Some(wanted[0].to_owned())
        }
        (_, _, extension) => extension,
    };
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, f, m, u};



    fn attachment(n: i64, name: &str, kind: AttachmentKind, mime: &str, size: i64) -> Attachment {
        Attachment { id: f(n), name: name.into(), mime: mime.into(), size, kind, duration_ms: None, transcript: None }
    }

    fn file(name: &str) -> String {
        safe_name(&attachment(1, name, AttachmentKind::File, "application/octet-stream", 1))
    }

    fn image(name: &str, mime: &str) -> String {
        safe_name(&attachment(1, name, AttachmentKind::Image, mime, 1))
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(file("report.pdf"), "report.pdf");
        assert_eq!(file("Compte rendu (v2).pdf"), "Compte_rendu__v2_.pdf");
        assert_eq!(file("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(file(".bashrc"), "bashrc");
        assert_eq!(file("-rf"), "rf");
        assert_eq!(file("..."), "file");
        assert_eq!(file("résumé.txt"), "résumé.txt");
        assert_eq!(file(&format!("{}.tar", "a".repeat(300))), format!("{}.tar", "a".repeat(150)));
        // (Letters of several bytes are counted by their bytes, so a name never outgrows what a file name holds.)
        assert!(file(&format!("{}.txt", "日".repeat(120))).len() <= 160);
        assert_eq!(image("photo", "image/png"), "photo.png");
        assert_eq!(image("IMG_1.JPG", "image/jpeg"), "IMG_1.jpg");
        assert_eq!(image("shot.heic", "image/jpeg"), "shot_heic.jpg");
    }

    #[test]
    fn the_newest_files_come_first() {
        let data = &Layout::within("/data");
        let message = |n: i64, attachments: Vec<Attachment>| Message {
            id: m(n),
            channel_id: c(1),
            author_id: u(1),
            thread_root: None,
            body: String::new(),
            created_at: 0,
            edited_at: None,
            rewritten_at: None,
            edits: 0,
            reply_count: 0,
            attachments,
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
            notice: None,
            sent_from: None,
            via: None,
        };
        let messages = vec![
            message(1, vec![attachment(10, "old.pdf", AttachmentKind::File, "application/octet-stream", MAX_TOTAL)]),
            message(2, vec![attachment(11, "big.bin", AttachmentKind::File, "application/octet-stream", MAX_FILE + 1)]),
            message(
                3,
                vec![
                    attachment(12, "a.png", AttachmentKind::Image, "image/png", 5),
                    attachment(13, "a.png", AttachmentKind::Image, "image/png", 5),
                    attachment(14, "voice", AttachmentKind::Voice, "audio/webm", 5),
                ],
            ),
        ];
        let mut inbox = Inbox::of_agent(data, FsPath::new("/home/claude/inbox"));
        inbox.replan(&messages);
        assert_eq!(inbox.places[&f(12)].as_deref(), Some(FsPath::new(&format!("{}/a.png", m(3)))));
        assert_eq!(inbox.places[&f(13)].as_deref(), Some(FsPath::new(&format!("{}/{}-a.png", m(3), f(13)))));
        assert!(inbox.places[&f(14)].is_some(), "a voice message's recording is given too");
        assert_eq!(inbox.places[&f(11)], None);
        // The oldest file no longer fits once the newer ones are in.
        assert_eq!(inbox.places[&f(10)], None);
        let said = said(Some(&inbox), &messages[2].attachments[0]);
        assert_eq!(said, format!(" [attached: a.png, at /home/claude/inbox/{}/a.png]", m(3)), "where its container shows it");
        assert_eq!(super::said(None, &messages[2].attachments[0]), " [attached: a.png]");
    }

    #[test]
    fn the_agent_has_an_inbox_of_its_own() {
        let data = std::env::temp_dir().join(format!("polybius-inbox-{}", std::process::id()));
        let message = Message {
            id: m(3),
            channel_id: c(4),
            author_id: u(1),
            thread_root: Some(m(9)),
            body: String::new(),
            created_at: 0,
            edited_at: None,
            rewritten_at: None,
            edits: 0,
            reply_count: 0,
            attachments: vec![attachment(12, "a.png", AttachmentKind::Image, "image/png", 5)],
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
            notice: None,
            sent_from: None,
            via: None,
        };
        let layout = Layout::within(&data);
        let mut inbox = Inbox::of_agent(&layout, FsPath::new("/home/claude/inbox"));
        inbox.replan(&[message]);
        assert_eq!(inbox.own.join(inbox.places[&f(12)].as_ref().unwrap()), layout.agent_inbox().join(format!("{}/a.png", m(3))));
        // Emptied, it keeps its folder: its session sees it where it was given.
        let own = layout.agent_inbox();
        std::fs::create_dir_all(own.join("3")).unwrap();
        std::fs::write(own.join("3/a.png"), "png").unwrap();
        std::fs::write(own.join("loose"), "x").unwrap();
        empty(&layout).unwrap();
        assert!(own.is_dir());
        assert_eq!(std::fs::read_dir(&own).unwrap().count(), 0);
        std::fs::remove_dir_all(&data).unwrap();
    }
}
