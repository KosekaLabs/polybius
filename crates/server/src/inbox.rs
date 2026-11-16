//! The agent's inbox: the files attached to the messages it reads, so it can open them (Claude Code reads images, PDFs
//! and text). It only ever holds what the agent reads, so it gets no file of a message it does not read anyway. Each
//! place where the agent is asked has an inbox of its own, outside the agent's folder and given to it read only
//! (`agent-inbox/<channel>-<thread, or 0>` in the data folder): what it reads with its `read` tool brings the files
//! there (`<message id>/<name>`), wherever it read them, and the inbox is emptied when a piece of work there begins and
//! ends (a resident session's when it has nothing left to do, and when it closes), so nothing of one conversation is
//! left for the next. What it is given to read with a request instead (a scheduled look's thread; the conversation,
//! when it has no tools) brings its files into its shared inbox (`agent/inbox/<message id>/<name>`, in its folder),
//! made anew for each piece of work, or into the place's own for a resident session. Voice messages are read by their
//! transcripts instead.

use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
};

use polybius_protocol::{Attachment, AttachmentKind, Id, Message};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::AppState;

/// The largest file the agent is given.
const MAX_FILE: i64 = 25 * 1024 * 1024;
/// The most it is given with one request, the newest messages' files first.
const MAX_TOTAL: i64 = 200 * 1024 * 1024;

/// The inbox, in the agent's folder.
pub fn folder(data: &FsPath) -> PathBuf {
    crate::work::folder(data).join("inbox")
}

/// A place's own inbox, for its resident session.
pub fn place_folder(data: &FsPath, place: crate::jobs::Place) -> PathBuf {
    data.join("agent-inbox").join(format!("{}-{}", place.0, place.1.unwrap_or(0)))
}

/// The files given to the agent with a request: where it finds each attachment of the conversation it reads, by the
/// attachment's id (none: too large to be given).
#[derive(Default)]
pub struct Inbox {
    places: HashMap<Id, Option<PathBuf>>,
    /// A place's own inbox, if it is one (none: the agent's shared one).
    own: Option<PathBuf>,
}

impl Inbox {
    /// A place's own inbox, with nothing planned yet.
    pub fn of_place(data: &FsPath, place: crate::jobs::Place) -> Inbox {
        Inbox { places: HashMap::new(), own: Some(place_folder(data, place)) }
    }

    /// Plans where the attachments of `messages` go in this inbox, the newest messages' first while they fit.
    pub fn replan(&mut self, data: &FsPath, messages: &[Message]) {
        let root = self.own.clone().unwrap_or_else(|| folder(data));
        self.places = places_in(&root, messages);
    }

    /// Empties the inbox and copies the files in, from where the server keeps them. The agent's folder is its own, but
    /// it runs only inside a container that ends with it, and never while this is done (one piece of work at a time):
    /// the inbox is made anew and every file in it created new, so nothing the agent left there (a link) is followed.
    pub async fn fill(&self, state: &AppState) -> Result<(), String> {
        if let Some(own) = &self.own {
            return self.add_to(state, own).await;
        }
        // (An inbox that had to be set aside is said in the log; the work goes on with a new one.)
        if let Err(problem) = empty(&state.data) {
            tracing::warn!("{problem}");
        }
        let given: Vec<(Id, &PathBuf)> = self.places.iter().filter_map(|(id, path)| Some((*id, path.as_ref()?))).collect();
        if given.is_empty() {
            return Ok(());
        }
        let inbox = folder(&state.data);
        std::fs::create_dir(&inbox).map_err(|e| format!("could not make the inbox: {e}"))?;
        for (id, path) in given {
            if let Some(parent) = path.parent()
                && let Err(e) = std::fs::create_dir(parent)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(format!("could not make {}: {e}", parent.display()));
            }
            if let Err(e) = copy(&crate::files::file_path(&state.layout.files(), id), path).await {
                tracing::warn!("Attachment {id} could not be given to the agent: {e}");
            }
        }
        Ok(())
    }
}

impl Inbox {
    /// Adds the files to a place's own inbox, beside those of the messages before (a turn may still read them). The
    /// agent can change nothing there (it is given read only), so what is there is the server's own.
    async fn add_to(&self, state: &AppState, own: &FsPath) -> Result<(), String> {
        let given: Vec<(Id, &PathBuf)> = self.places.iter().filter_map(|(id, path)| Some((*id, path.as_ref()?))).collect();
        crate::work::real_folders(&state.data, own)?;
        for (id, path) in given {
            if let Some(parent) = path.parent()
                && let Err(e) = std::fs::create_dir(parent)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(format!("could not make {}: {e}", parent.display()));
            }
            // (A file given with an earlier message is there already.)
            match copy(&crate::files::file_path(&state.layout.files(), id), path).await {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    tracing::warn!("Attachment {id} could not be given to the agent: {e}");
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Empties a place's own inbox. The folder itself stays: its session sees it where it was given.
pub fn empty_place(data: &FsPath, place: crate::jobs::Place) -> Result<(), String> {
    let own = place_folder(data, place);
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

/// Where the attachments of `messages` go in the inbox `root`, the newest messages' first while they fit.
fn places_in(root: &FsPath, messages: &[Message]) -> HashMap<Id, Option<PathBuf>> {
    let mut places = HashMap::new();
    let mut total = 0;
    for message in messages.iter().rev() {
        let mut names = HashSet::new();
        for attachment in message.attachments.iter().filter(|a| a.kind != AttachmentKind::Voice) {
            // (Two files of one message with the same name each keep their own.)
            let mut name = safe_name(attachment);
            while !names.insert(name.clone()) {
                name = format!("{}-{name}", attachment.id);
            }
            let fits = (0..=MAX_FILE).contains(&attachment.size) && total + attachment.size <= MAX_TOTAL;
            if fits {
                total += attachment.size;
            }
            places.insert(attachment.id, fits.then(|| root.join(message.id.to_string()).join(name)));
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
    match inbox.and_then(|inbox| inbox.places.get(&attachment.id)) {
        Some(Some(path)) => format!("{}, at {}", attachment.name, path.display()),
        Some(None) => format!("{}, too large to be given to you", attachment.name),
        None => attachment.name.clone(),
    }
}

/// Empties the inbox: removes it, and whatever the agent left in its place (a link is removed, never followed; nor
/// does the removal follow one inside it).
pub fn empty(data: &FsPath) -> Result<(), String> {
    let inbox = folder(data);
    let removed = match std::fs::symlink_metadata(&inbox) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => {
            // Folders the agent left locked (read only, or closed) are opened first, so they can be emptied.
            let _ = open_up(&inbox);
            std::fs::remove_dir_all(&inbox)
        }
        Ok(_) => std::fs::remove_file(&inbox),
    };
    match removed {
        Ok(()) => Ok(()),
        // Whatever could still not be removed is set aside, so the next piece of work gets an empty inbox all the same.
        Err(e) => {
            let aside = inbox.with_file_name(format!("inbox-left-{}", crate::db::now()));
            std::fs::rename(&inbox, &aside).map_err(|_| format!("could not empty the inbox: {e}"))?;
            Err(format!("the inbox could not be emptied ({e}), so it was set aside as {}", aside.display()))
        }
    }
}

/// Gives the server back every folder under `path` (a real folder each, never a link followed): read, write, enter.
fn open_up(path: &FsPath) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    for entry in std::fs::read_dir(path)?.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = open_up(&entry.path());
        }
    }
    Ok(())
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

    fn attachment(id: Id, name: &str, kind: AttachmentKind, mime: &str, size: i64) -> Attachment {
        Attachment { id, name: name.into(), mime: mime.into(), size, kind, duration_ms: None, transcript: None }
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
        let data = FsPath::new("/data");
        let message = |id: Id, attachments: Vec<Attachment>| Message {
            id,
            channel_id: 1,
            author_id: 1,
            thread_root: None,
            body: String::new(),
            created_at: 0,
            edited_at: None,
            reply_count: 0,
            attachments,
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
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
        let mut inbox = Inbox::default();
        inbox.replan(data, &messages);
        assert_eq!(inbox.places[&12].as_deref(), Some(FsPath::new("/data/agent/inbox/3/a.png")));
        assert_eq!(inbox.places[&13].as_deref(), Some(FsPath::new("/data/agent/inbox/3/13-a.png")));
        assert!(!inbox.places.contains_key(&14));
        assert_eq!(inbox.places[&11], None);
        // The oldest file no longer fits once the newer ones are in.
        assert_eq!(inbox.places[&10], None);
        let said = said(Some(&inbox), &messages[2].attachments[0]);
        assert_eq!(said, " [attached: a.png, at /data/agent/inbox/3/a.png]");
        assert_eq!(super::said(None, &messages[2].attachments[0]), " [attached: a.png]");
    }

    #[test]
    fn a_place_has_an_inbox_of_its_own() {
        let data = std::env::temp_dir().join(format!("polybius-inbox-{}", std::process::id()));
        let message = Message {
            id: 3,
            channel_id: 4,
            author_id: 1,
            thread_root: Some(9),
            body: String::new(),
            created_at: 0,
            edited_at: None,
            reply_count: 0,
            attachments: vec![attachment(12, "a.png", AttachmentKind::Image, "image/png", 5)],
            push: None,
            pull: None,
            anchor: None,
            permission: None,
            by_polybius: false,
        };
        let mut inbox = Inbox::of_place(&data, (4, Some(9)));
        inbox.replan(&data, &[message]);
        assert_eq!(inbox.places[&12].as_deref(), Some(data.join("agent-inbox/4-9/3/a.png").as_path()));
        // Emptied, it keeps its folder: its session sees it where it was given.
        let own = place_folder(&data, (4, Some(9)));
        std::fs::create_dir_all(own.join("3")).unwrap();
        std::fs::write(own.join("3/a.png"), "png").unwrap();
        std::fs::write(own.join("loose"), "x").unwrap();
        empty_place(&data, (4, Some(9))).unwrap();
        assert!(own.is_dir());
        assert_eq!(std::fs::read_dir(&own).unwrap().count(), 0);
        empty_place(&data, (4, Some(10))).unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }
}
