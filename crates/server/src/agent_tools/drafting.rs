//! The agent writes as people do: through a draft in a place, which the place's members see live as a faded bubble,
//! the agent typing there (and everywhere, in its status) as it changes it, for a few seconds after each change as a
//! person's keystrokes (then its status shows what its turn does); then it sends it, and it becomes a message like any
//! other, with its files. The draft is a draft like a person's (`crate::drafts`): kept on the server,
//! it stays when the agent's work is stopped or the server restarts, for the agent to finish or send later.
//!
//! - `draft` sets the agent's draft in a place, or adds to it (`append`), its files kept; empty, it is gone. It may be
//!   discarded whole, its files too (`discard`).
//! - `attach` adds a file from the agent's own folders: its copies of the repositories, its inbox, its home (its
//!   harness settings and sign-in aside). The file is named as the container shows it, found where it is on the
//!   server, and opened one folder at a time without following any link, so nothing else of the server is reachable.
//!   It is stored as an upload would be: 100 MB at most, 20 files a message at most.
//! - `send` posts the draft, as `post` would, counted and recorded with who asked.
//! - The agent sees no one's drafts but its own (they would only clutter its context): it is told only that someone
//!   writes to it (see `writing`), and their message, once sent, reaches it.

use std::{
    collections::HashSet,
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
};

use polybius_protocol::{
    Activity, Attachment, AttachmentKind, Channel, Draft, DraftUpdate, Id, NewMessage, PlaceActivity, User,
};
use serde_json::{Value, json};

use super::{Caller, Calls, Target, enter, failed, held, id_in, may_write, record, target, thread_in};
use crate::{
    AppState,
    drafts::{MAX_FILES, OBJECT, words},
    jobs::Place,
    presence::{Audience, Party},
};

/// The agent writes through no live connection: its drafts are never recording.
const CONNECTION: u64 = u64::MAX;

/// The agent's own folders, where it may attach files from: each as its container shows it and where it is on the
/// server (see `work::view`), with what is never attached.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Folders {
    /// The agent's working folder in its container, for a relative path.
    cwd: PathBuf,
    /// The workspace's data folder on the server, where they all are.
    data: PathBuf,
    /// The agent's home in its container, for `~`.
    home: PathBuf,
    /// Each folder as the container shows it, and on the server, the deepest first.
    places: Vec<(PathBuf, PathBuf)>,
    /// What is never attached, as the container shows it: its harness settings and sign-in folders.
    hidden: Vec<PathBuf>,
    /// Folders it may read files from but never attach from (the channels' data folders, read only ones too), as the
    /// container shows them and where they are on the server.
    #[serde(default)]
    readable: Vec<(PathBuf, PathBuf)>,
}

impl Folders {
    /// The agent's folders: `cwd` (its working folder) and `home` (its home) in its container, `data` (the workspace's
    /// data folder on the server, where they all are), `places` (each folder as shown, and where it is), and what is
    /// never attached, `hidden`.
    pub fn new(cwd: &Path, data: &Path, home: &Path, mut places: Vec<(PathBuf, PathBuf)>, hidden: Vec<PathBuf>) -> Folders {
        places.sort_by_key(|(shown, _)| std::cmp::Reverse(shown.components().count()));
        Folders { cwd: cwd.to_owned(), data: data.to_owned(), home: home.to_owned(), places, hidden, readable: Vec::new() }
    }

    /// The same, with folders it may read files from but never attach from (`readable`: each as the container shows
    /// it, and where it is on the server).
    pub fn reading(mut self, mut readable: Vec<(PathBuf, PathBuf)>) -> Folders {
        readable.sort_by_key(|(shown, _)| std::cmp::Reverse(shown.components().count()));
        self.readable = readable;
        self
    }

    /// Where a file the agent names is, if it may attach it (for tests elsewhere).
    #[cfg(test)]
    pub fn attachable(&self, given: &str) -> Result<PathBuf, String> {
        self.find(given, false)
    }

    /// Where a file the agent names is, if it may read it (for tests elsewhere).
    #[cfg(test)]
    pub fn readable(&self, given: &str) -> Result<PathBuf, String> {
        self.find(given, true)
    }

    /// Where a file the agent names is on the server, if it lies in its own folders (or, `reading`, in a folder it may
    /// read from): its path as the container shows it (absolute, from its working folder, or from `~`), with no `..`.
    fn find(&self, given: &str, reading: bool) -> Result<PathBuf, String> {
        let full = match given.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => self.cwd.join(given),
        };
        let mut path = PathBuf::new();
        for part in full.components() {
            match part {
                Component::RootDir | Component::Normal(_) => path.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::Prefix(_) => return Err("Name the file without `..`.".into()),
            }
        }
        if self.hidden.iter().any(|hidden| path.starts_with(hidden)) {
            return Err("Your harness settings and sign-in are never attached.".into());
        }
        let read_from = if reading { &self.readable[..] } else { &[] };
        for (shown, real) in self.places.iter().chain(read_from) {
            if let Ok(rest) = path.strip_prefix(shown) {
                if rest.as_os_str().is_empty() {
                    return Err(format!("{given} is a folder: name a file in it."));
                }
                return Ok(real.join(rest));
            }
        }
        Err(if reading {
            format!("{given} is not in your folders: name a file in your copies, your inbox, your home or a channel's data folder.")
        } else {
            format!("{given} is not in your own folders: attach only files in your copies, your inbox or your home.")
        })
    }

    /// The agent's home on the server (where its container shows `~`).
    pub(super) fn home_on_server(&self) -> Result<PathBuf, String> {
        self.places
            .iter()
            .find_map(|(shown, real)| self.home.strip_prefix(shown).ok().map(|rest| real.join(rest)))
            .ok_or_else(|| "Your home is not among your folders here.".to_owned())
    }

    /// Opens a file the agent names to attach it (see `find`), if it is a file of at most `limit` bytes: from the
    /// workspace's data folder down, one folder at a time, never through a link.
    pub(super) fn open(&self, given: &str, limit: usize) -> Result<(std::fs::File, String), String> {
        self.open_in(given, limit, false)
    }

    /// Opens a file the agent names to read it (an audio file to transcribe), as `open` does, from the channels' data
    /// folders too, read only ones included.
    pub(super) fn open_to_read(&self, given: &str, limit: usize) -> Result<(std::fs::File, String), String> {
        self.open_in(given, limit, true)
    }

    fn open_in(&self, given: &str, limit: usize, reading: bool) -> Result<(std::fs::File, String), String> {
        let path = self.find(given, reading)?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let relative = path.strip_prefix(&self.data).map_err(|_| format!("{given} is not in your own folders."))?;
        let file = open_beneath(&self.data, relative).map_err(|e| match e.raw_os_error() {
            Some(libc::ENOENT) => format!("There is no file at {given}."),
            Some(libc::ELOOP | libc::ENOTDIR) => {
                format!("{given} is, or lies through, a link or not a folder: links are never followed, name the file itself.")
            }
            _ => format!("{given} could not be opened ({e})."),
        })?;
        let meta = file.metadata().map_err(|e| format!("{given} could not be read ({e})."))?;
        if !meta.is_file() {
            return Err(format!("{given} is not a file."));
        }
        if meta.len() > limit as u64 {
            return Err(format!("{given} is larger than a file may be ({} MB).", limit / 1024 / 1024));
        }
        if meta.len() == 0 {
            return Err(format!("{given} is empty."));
        }
        Ok((file, name))
    }
}

/// Opens `relative` (no `..` in it) under `root`, one part at a time, never following a link: folders on the way, then
/// the file (without waiting, should it be a pipe).
fn open_beneath(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    let mut parts = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(part) => parts.push(part),
            _ => return Err(std::io::Error::from_raw_os_error(libc::ENOENT)),
        }
    }
    let mut at = std::fs::File::open(root)?;
    for (n, part) in parts.iter().enumerate() {
        let last = n + 1 == parts.len();
        let name = CString::new(part.as_bytes()).map_err(|_| std::io::Error::from_raw_os_error(libc::ENOENT))?;
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NOCTTY;
        flags |= if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
        // SAFETY: `at` is an open folder, and `name` a string ended by a zero byte, both alive for the call.
        let fd = unsafe { libc::openat(at.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened, and nothing else owns it.
        at = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    Ok(at)
}

/// The agent's draft in a place changed, and it types there (`on`: for a few seconds, as a person's change to theirs
/// does, renewed by each change; its turn ending ends it at once); or emptied, and it no longer does. `with` is the
/// place's other party, if it is a direct conversation.
fn typing(
    state: &AppState,
    calls: &Calls,
    agent: Id,
    channel: &Channel,
    with: Option<Party>,
    thread_root: Option<Id>,
    on: bool,
) {
    let place = (channel.id, thread_root);
    if on {
        held(&calls.typing).insert(place);
    } else {
        held(&calls.typing).remove(&place);
    }
    let activity = PlaceActivity { channel_id: channel.id, thread_root, user_id: agent, activity: Activity::Typing };
    let audience = Audience { members: channel.members.clone().into(), with };
    let now = crate::db::now();
    let lasts = crate::drafts::TYPING_LASTS;
    let changes = state.live.track(|tracker| tracker.activity_for(activity, on, audience, now, lasts));
    state.live.tell(&changes);
}

/// Changes the agent's draft in a place (its words and its files, as `edit` does) in one step, and tells the place's
/// members (`with`: its other party, if it is a direct conversation). Answers it as it is then (none: emptied, it is
/// gone).
fn change(
    state: &AppState,
    calls: &Calls,
    agent: Id,
    channel: &Channel,
    with: Option<Party>,
    thread_root: Option<Id>,
    edit: impl FnOnce(&mut String, &mut Vec<Attachment>) -> Result<(), String>,
) -> Result<Option<Draft>, String> {
    let key = (agent, channel.id, thread_root);
    let now = crate::db::now();
    let (told, draft) = state.live.drafts(|drafts| {
        let (mut text, mut files) = drafts.draft(key).map(|d| (words(&d.body), d.attachments)).unwrap_or_default();
        edit(&mut text, &mut files)?;
        // (Its files sit at its end.)
        let body: String = text.chars().chain(std::iter::repeat_n(OBJECT, files.len())).collect();
        let attachments = files.iter().map(|a| a.id).collect();
        let update = DraftUpdate { thread_root, body, attachments, ..DraftUpdate::empty_in((channel.id, None)) };
        // (An agent's draft shows to everyone in the place.)
        drafts.know_agent(agent);
        let outcome = drafts.update(agent, CONNECTION, update, files, &channel.members, now);
        Ok::<_, String>((outcome.told, drafts.draft(key)))
    })?;
    crate::drafts::tell(state, told);
    typing(state, calls, agent, channel, with, thread_root, draft.is_some());
    Ok(draft)
}

/// The names of a draft's files.
fn names(draft: Option<&Draft>) -> Vec<String> {
    draft.map(|d| d.attachments.iter().map(|a| a.name.clone()).collect()).unwrap_or_default()
}

/// `draft`: sets the agent's draft in a place, adds to it, or discards it (its files too).
pub(super) async fn draft(state: &AppState, caller: &Caller, calls: &Calls, arguments: &Value) -> Result<Value, String> {
    let agent = &caller.agent;
    let text: String = arguments["text"].as_str().unwrap_or_default().chars().filter(|c| *c != OBJECT).collect();
    let append = arguments["append"].as_bool().unwrap_or(false);
    let discard = arguments["discard"].as_bool().unwrap_or(false);
    let place = target(state, arguments["to"].as_str().unwrap_or_default()).await?;
    may_write(caller, &place)?;
    let thread = id_in(arguments, "thread")?;
    let (channel, said, thread_root) = enter(state, agent, place, thread).await?;
    let with = crate::presence::other_party(&state.db, &channel, agent.id).await;
    let mut dropped = Vec::new();
    let draft = change(state, calls, agent.id, &channel, with, thread_root, |words, files| {
        if discard {
            words.clear();
            dropped = std::mem::take(files);
            return Ok(());
        }
        let next = if append { format!("{words}{text}") } else { text };
        let length = next.chars().count();
        if length > crate::chat::MAX_BODY {
            return Err(format!(
                "A message holds {} characters at most, and this draft would hold {length}: send it, then write the rest \
                 in another.",
                crate::chat::MAX_BODY
            ));
        }
        *words = next;
        Ok(())
    })?;
    // (Files never sent are gone with their draft.)
    for file in dropped {
        forget_file(state, file.id).await;
    }
    let characters = draft.as_ref().map_or(0, |d| words(&d.body).chars().count());
    Ok(json!({
        "to": said,
        "thread": thread_root,
        "draft": if draft.is_some() { "kept, not sent yet" } else { "empty, so gone" },
        "characters": characters,
        "files": names(draft.as_ref()),
    }))
}

/// Takes back a file stored for a draft, never sent.
async fn forget_file(state: &AppState, attachment: Id) {
    let conn = state.db.conn().await;
    let forgotten = conn.execute("DELETE FROM attachments WHERE id = ?1 AND message_id IS NULL", [attachment]).await;
    if matches!(forgotten, Ok(1)) {
        let _ = tokio::fs::remove_file(crate::files::file_path(&state.layout.files(), attachment)).await;
    }
}

/// `attach`: adds a file from the agent's own folders to its draft in a place.
pub(super) async fn attach(state: &AppState, caller: &Caller, calls: &Calls, arguments: &Value) -> Result<Value, String> {
    let agent = &caller.agent;
    let given = arguments["path"].as_str().unwrap_or_default().trim().to_owned();
    if given.is_empty() {
        return Err("Name the file to attach, by its path.".into());
    }
    let place = target(state, arguments["to"].as_str().unwrap_or_default()).await?;
    may_write(caller, &place)?;
    let thread = id_in(arguments, "thread")?;
    // The file is found and opened before anything changes.
    let folders = caller.folders.clone();
    let opened = tokio::task::spawn_blocking(move || folders.open(&given, crate::files::MAX_UPLOAD))
        .await
        .map_err(|e| format!("The file could not be opened ({e})."))?;
    let (file, name) = opened?;
    let (channel, said, thread_root) = enter(state, agent, place, thread).await?;
    let full = || format!("A message carries {MAX_FILES} files at most: send this one, then attach the rest to another.");
    let key = (agent.id, channel.id, thread_root);
    if state.live.drafts(|d| d.attachment_ids(key)).is_some_and(|ids| ids.len() >= MAX_FILES) {
        return Err(full());
    }
    let attachment = crate::files::store_from(state, agent.id, &name, file, crate::files::MAX_UPLOAD).await?;
    let with = crate::presence::other_party(&state.db, &channel, agent.id).await;
    let added = change(state, calls, agent.id, &channel, with, thread_root, |_, files| {
        if files.len() >= MAX_FILES {
            return Err(full());
        }
        files.push(attachment.clone());
        Ok(())
    });
    let draft = match added {
        Ok(draft) => draft,
        Err(problem) => {
            forget_file(state, attachment.id).await;
            return Err(problem);
        }
    };
    let kind = if attachment.kind == AttachmentKind::Image { "image, shown" } else { "file, to download" };
    Ok(json!({
        "to": said,
        "thread": thread_root,
        "attached": { "name": attachment.name, "size": attachment.size, "kind": kind },
        "files": names(draft.as_ref()),
    }))
}

/// `send`: posts the agent's draft in a place, with its files, as `post` would.
pub(super) async fn send(state: &AppState, caller: &Caller, calls: &Calls, arguments: &Value) -> Result<Value, String> {
    let (asker, agent) = (&caller.asker, &caller.agent);
    let place = target(state, arguments["to"].as_str().unwrap_or_default()).await?;
    may_write(caller, &place)?;
    let thread = id_in(arguments, "thread")?;
    let none = || "You have no draft there: write one with `draft` first.".to_owned();
    // A draft is only ever where the agent is (nothing is opened or joined here).
    let person = match &place {
        Target::Party(party) => Some(party.clone()),
        Target::Channel(_) => None,
    };
    let (channel, said) = match place {
        Target::Party(party) => {
            let direct = crate::chat::direct_of(&state.db, agent.id, party.id).await.map_err(failed)?;
            (direct.ok_or_else(none)?, format!("@{}", party.username))
        }
        Target::Channel(channel) if channel.members.contains(&agent.id) => {
            let said = format!("#{}", channel.name);
            (channel, said)
        }
        Target::Channel(_) => return Err(none()),
    };
    let thread_root = thread_in(state, &channel, thread).await?;
    let draft = state.live.drafts(|d| d.draft((agent.id, channel.id, thread_root))).ok_or_else(none)?;
    super::clock::refused(&words(&draft.body), "sent")
        .and_then(|()| super::message_names::refused(&words(&draft.body), "sent"))
        .map_err(|e| format!("{e} Your draft stays: fix it with `draft`, then send it again."))?;
    let counted = calls.count()?;
    let attachments: Vec<Id> = draft.attachments.iter().map(|a| a.id).collect();
    // (Its files named in its words, `[attached: name]`, stand there; the others after them.)
    let body = super::own::marks_back(words(&draft.body).trim(), &draft.attachments);
    let form = NewMessage { body, thread_root, attachments, anchor: None };
    // (Posting it ends the draft, for everyone, and the agent's typing there.)
    let posted = match crate::chat::post_anchored(state, channel.id, agent, form, None).await {
        Ok((posted, _)) => posted,
        Err(e) => {
            calls.uncount(counted);
            return Err(format!("It could not be sent: {e}"));
        }
    };
    held(&calls.typing).remove(&(channel.id, thread_root));
    record(state, calls, asker, &posted, &said, super::wakes(arguments)).await;
    let mut sent = json!({ "id": posted.id, "to": said, "thread": posted.thread_root, "files": draft.attachments.len() });
    super::with_waiting(state, agent, person, &mut sent).await;
    Ok(sent)
}

/// How much of a draft's words the agent is told as its work begins: their end, when there are more.
const TOLD_OF_A_DRAFT: usize = 4_000;

/// A draft as the agent is told of it: how long it is and its files, then its words (their end, if long), quoted.
fn told_of(draft: &Draft, with_words: bool) -> String {
    let text = words(&draft.body).trim().to_owned();
    let length = text.chars().count();
    let files = names(Some(draft));
    let mut told = if length == 0 { "no words".to_owned() } else { format!("{length} characters") };
    match files.len() {
        0 => {}
        1 => told.push_str(&format!(" and the file {}", files[0])),
        _ => told.push_str(&format!(" and the files {}", files.join(", "))),
    }
    if !with_words || text.is_empty() {
        told.push('.');
        return told;
    }
    let shown: String = if length > TOLD_OF_A_DRAFT {
        told.push_str(&format!(", ending (its last {TOLD_OF_A_DRAFT} characters):"));
        text.chars().skip(length - TOLD_OF_A_DRAFT).collect()
    } else {
        told.push_str(", reading:");
        text
    };
    for line in shown.lines() {
        told.push_str(if line.is_empty() { "\n>" } else { "\n> " });
        told.push_str(line);
    }
    told
}

/// What the agent is told, as a piece of work for `asker` begins in `at`, of the drafts it has not sent: the one there,
/// its words and its files, to go on from it; and when the work runs again after a restart (`again`: when it was
/// asked), those it began elsewhere since then, except where another request kept waits (they are that one's): its own
/// words, wherever they are. None if there are none.
pub async fn unsent(state: &AppState, agent: &User, _asker: &User, at: Place, again: Option<i64>) -> Option<String> {
    // (Its own drafts, wherever they are.)
    let mine = state.live.drafts(|d| d.seen_by(agent.id, &HashSet::new()));
    let mut told = Vec::new();
    if let Some(here) = mine.iter().find(|d| (d.channel_id, d.thread_root) == at) {
        told.push(if again.is_some() {
            format!(
                "Your draft of the answer there, not sent yet, is kept as you left it: go on from it rather than start \
                 over (add to it with `draft` and `append`, or write over it), then send it. It holds {}",
                told_of(here, true)
            )
        } else {
            format!(
                "Your draft there from before, never sent, is still there: write over it, or finish it if it still \
                 answers. It holds {}",
                told_of(here, true)
            )
        });
    }
    if let Some(since) = again {
        let others: Vec<Place> =
            crate::pending::all(&state.db).await.into_iter().map(|p| p.place).filter(|p| *p != at).collect();
        let mut elsewhere = Vec::new();
        for draft in &mine {
            let place = (draft.channel_id, draft.thread_root);
            if place == at || draft.started_at < since || others.contains(&place) {
                continue;
            }
            let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, draft.channel_id).await else { continue };
            let Some(to) = super::address(state, &channel, draft.thread_root, agent.id).await else { continue };
            elsewhere.push(format!("- {to}: {}", told_of(draft, true)));
        }
        if !elsewhere.is_empty() {
            told.push(format!(
                "Since it was asked, you also began these drafts elsewhere, not sent yet: finish and send each, or \
                 discard it (`draft` with `discard`) if it no longer serves.\n{}",
                elsewhere.join("\n")
            ));
        }
    }
    (!told.is_empty()).then(|| told.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Event, WritingTo};

    use super::*;
    use crate::agent_tools::{
        call,
        tests::{caller, id_of, workspace},
    };
    use crate::ids::{c, m, u};

    const AGENT: Id = crate::ids::PARTY[3];
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];

    /// The agent's folders in a test workspace, as its container shows them: its home, a shared copy and its inbox, and
    /// a copy of its own shown where the shared one would be, with its build cache (as a resident session's).
    fn folders(data: &Path) -> Folders {
        let (agent, site) = (data.join("agents/claude"), data.join("channels/site/copies/claude"));
        let (own, target) = (data.join("channels/notes/copies/claude@3-1"), data.join("channels/notes/copies/claude@cache"));
        let inbox = agent.join("inbox/session");
        for made in [
            agent.join("home/.claude"),
            agent.join("home/.codex"),
            agent.join("home/.gemini"),
            site.clone(),
            inbox.join("5"),
            own.clone(),
            target.clone(),
        ] {
            std::fs::create_dir_all(made).unwrap();
        }
        let places = vec![
            ("/workspace/site".into(), site),
            ("/workspace/notes".into(), own),
            ("/workspace/notes/target".into(), target),
            ("/home/claude".into(), agent.join("home")),
            ("/home/claude/inbox".into(), inbox),
        ];
        let (cwd, home) = (Path::new("/workspace"), Path::new("/home/claude"));
        Folders::new(
            cwd,
            data,
            home,
            places,
            vec!["/home/claude/.claude".into(), "/home/claude/.codex".into(), "/home/claude/.gemini".into()],
        )
    }

    /// What the agent began (`true`) or stopped doing, as its places hear it.
    fn typed(events: &[(Option<Vec<Id>>, Event)]) -> Vec<(Id, Option<Id>, bool)> {
        events
            .iter()
            .filter_map(|(_, e)| match e {
                Event::Activity { activity, active } if activity.user_id == AGENT => {
                    Some((activity.channel_id, activity.thread_root, *active))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether the agent has a draft, not sent yet, in a place.
    fn has_draft(state: &AppState, at: Place) -> bool {
        state.live.drafts(|d| d.draft((AGENT, at.0, at.1))).is_some()
    }

    fn typing_now(state: &AppState) -> bool {
        state.live.track(|t| t.status(AGENT, u(1), crate::db::now()).activity) == Some(Activity::Typing)
    }

    #[test]
    fn only_the_agents_own_files_are_attached() {
        let data = std::env::temp_dir().join(format!("polybius-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let folders = folders(&data);
        let home = data.join("agents/claude/home");
        let inbox = data.join("agents/claude/inbox/session");
        std::fs::write(home.join("plot.png"), PNG).unwrap();
        std::fs::write(data.join("channels/site/copies/claude/README.md"), "# Site\n").unwrap();
        std::fs::write(data.join("channels/notes/copies/claude@3-1/a.md"), "Own copy\n").unwrap();
        std::fs::write(data.join("channels/notes/copies/claude@cache/out.bin"), "built").unwrap();
        std::fs::write(inbox.join("5/pic.jpg"), [0xFF, 0xD8, 0xFF]).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
        std::fs::write(home.join(".codex/auth.json"), "{}").unwrap();
        std::fs::write(home.join(".gemini/oauth_creds.json"), "{}").unwrap();
        std::fs::write(data.join("workspace.db.secret"), "secret").unwrap();
        std::fs::write(home.join("empty.txt"), "").unwrap();
        std::fs::create_dir(home.join("folder")).unwrap();
        std::os::unix::fs::symlink(data.join("workspace.db.secret"), home.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&data, home.join("linked")).unwrap();
        let fifo = CString::new(home.join("pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: a path ended by a zero byte.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let open = |given: &str| folders.open(given, 1024).map(|(_, name)| name);
        let at = |path: PathBuf| path.to_string_lossy().into_owned();

        // In its home (by `~` too), its copies (from its working folder too), its own copy and its build cache, its
        // inbox: each by its path in the container.
        assert_eq!(open("/home/claude/plot.png"), Ok("plot.png".to_owned()));
        assert_eq!(open("~/plot.png"), Ok("plot.png".to_owned()));
        assert_eq!(open("site/README.md"), Ok("README.md".to_owned()));
        assert_eq!(open("./notes/a.md"), Ok("a.md".to_owned()), "a session's own copy, where the shared one is");
        assert_eq!(open("/workspace/notes/target/out.bin"), Ok("out.bin".to_owned()));
        assert_eq!(open("/home/claude/inbox/5/pic.jpg"), Ok("pic.jpg".to_owned()));
        // Not by where they are on the server.
        assert!(open(&at(home.join("plot.png"))).is_err());
        // Nothing outside, nor through `..`, nor its sign-in.
        let refused = |given: &str, said: &str| {
            let problem = open(given).unwrap_err();
            assert!(problem.contains(said), "{given}: {problem}");
        };
        refused("/etc/hostname", "not in your own folders");
        refused(&at(data.join("workspace.db.secret")), "not in your own folders");
        refused("~/../../workspace.db.secret", "without `..`");
        refused("~/.claude/.credentials.json", "Your harness settings and sign-in are never attached.");
        refused("~/.codex/auth.json", "Your harness settings and sign-in are never attached.");
        refused("~/.gemini/oauth_creds.json", "Your harness settings and sign-in are never attached.");
        // Never through a link, to a file or a folder.
        refused("~/link.txt", "links are never followed");
        refused("~/linked/workspace.db.secret", "links are never followed");
        // Only files, neither empty nor too large; a pipe is not waited on.
        refused("/home/claude", "is a folder");
        refused("~/folder", "is not a file");
        refused("~/pipe", "is not a file");
        refused("~/empty.txt", "is empty");
        refused("~/nothing.txt", "There is no file");
        let too_large = folders.open("~/plot.png", 4).unwrap_err();
        assert!(too_large.contains("larger than a file may be"), "{too_large}");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[tokio::test]
    async fn drafts_go_live_where_the_agent_may_write() {
        let (state, data, users) = workspace("draft").await;
        let (calls, bo) = (Calls::default(), caller(&users, 1));
        let mut heard = state.live.listen();
        let draft = |to: &str, text: &str| json!({ "to": to, "text": text });
        // Never to itself.
        assert!(call(&state, &bo, &calls, "draft", &draft("@claude", "Hi")).await.is_err());
        assert!(heard.drain().is_empty());

        // To Cy: the direct conversation opens, Cy sees the draft live, and the agent types there and in its status.
        let got = call(&state, &bo, &calls, "draft", &draft("@cy", "Hel")).await.unwrap();
        assert_eq!((got["to"].as_str(), got["characters"].as_i64()), (Some("@cy"), Some(3)));
        let direct = crate::chat::direct_of(&state.db, AGENT, u(3)).await.unwrap().unwrap();
        let events = heard.drain();
        assert!(events.iter().any(|(who, e)| who.as_deref() == Some(&[u(3)][..])
            && matches!(e, Event::Draft(d) if d.user_id == AGENT && d.body == "Hel")));
        assert_eq!(typed(&events), [(direct.id, None, true)]);
        assert!(typing_now(&state));
        // Cy sees it write to her; Bo, though he asked, that it writes to others.
        let to_whom = |viewer| state.live.track(|t| t.status(AGENT, viewer, crate::db::now()).writing_to);
        assert_eq!(to_whom(u(3)), Some(WritingTo::You));
        assert_eq!(to_whom(u(2)), Some(WritingTo::Others));
        // Added to, replaced; what stands for a file in a person's draft is dropped.
        call(&state, &bo, &calls, "draft", &json!({ "to": "@cy", "text": "lo", "append": true })).await.unwrap();
        let body = |thread| state.live.drafts(|d| d.draft((AGENT, direct.id, thread)).map(|d| d.body));
        assert_eq!(body(None).as_deref(), Some("Hello"));
        call(&state, &bo, &calls, "draft", &draft("@cy", "Hi \u{FFFC}Cy")).await.unwrap();
        assert_eq!(body(None).as_deref(), Some("Hi Cy"));
        // No longer than a message.
        let long = "a".repeat(crate::chat::MAX_BODY - 4);
        let refused = call(&state, &bo, &calls, "draft", &json!({ "to": "@cy", "text": long, "append": true })).await;
        assert!(refused.unwrap_err().contains("16000 characters at most"));
        assert_eq!(body(None).as_deref(), Some("Hi Cy"));
        // In a thread of a channel the asker is in.
        let got = call(&state, &bo, &calls, "draft", &json!({ "to": "#team", "text": "Yes", "thread": 2 })).await.unwrap();
        assert_eq!(got["thread"], m(1).as_str());
        assert!(state.live.drafts(|d| d.draft((AGENT, c(3), Some(m(1))))).is_some());
        // Emptied, it is gone for everyone, and the agent no longer types there.
        heard.drain();
        let got = call(&state, &bo, &calls, "draft", &draft("@cy", "")).await.unwrap();
        assert_eq!(got["draft"], "empty, so gone");
        let events = heard.drain();
        assert!(events.iter().any(|(_, e)| matches!(e, Event::DraftEnded { user_id: AGENT, posted: None, .. })));
        assert_eq!(typed(&events), [(direct.id, None, false)]);
        assert!(typing_now(&state), "it still types in #team");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn sending_posts_the_draft_with_its_files() {
        let (state, data, users) = workspace("send").await;
        let calls = Calls::default();
        let bo = Caller { folders: folders(&data), ..caller(&users, 1) };
        let home = data.join("agents/claude/home");
        std::fs::write(home.join("plot.png"), PNG).unwrap();
        std::fs::write(home.join("notes.txt"), "Some notes.\n").unwrap();
        // Nothing to send yet: nothing opened either.
        let none = call(&state, &bo, &calls, "send", &json!({ "to": "@cy" })).await.unwrap_err();
        assert!(none.contains("no draft there"), "{none}");
        assert!(crate::chat::direct_of(&state.db, AGENT, u(3)).await.unwrap().is_none());

        // Written in #team's thread, with an image and a file.
        let here = json!({ "to": "#team", "thread": 2 });
        call(&state, &bo, &calls, "draft", &json!({ "to": "#team", "thread": 2, "text": "Here it is." })).await.unwrap();
        let got =
            call(&state, &bo, &calls, "attach", &json!({ "to": "#team", "thread": 2, "path": "~/plot.png" })).await.unwrap();
        assert_eq!(got["attached"]["kind"], "image, shown");
        let got = call(&state, &bo, &calls, "attach", &json!({ "to": "#team", "thread": 2, "path": "/home/claude/notes.txt" }))
            .await
            .unwrap();
        assert_eq!(got["files"], json!(["plot.png", "notes.txt"]));
        let draft = state.live.drafts(|d| d.draft((AGENT, c(3), Some(m(1))))).unwrap();
        assert_eq!(draft.body, "Here it is.\u{FFFC}\u{FFFC}");
        assert_eq!(draft.attachments[0].mime, "image/png");
        assert_eq!(draft.attachments[1].kind, AttachmentKind::File);
        // A file it may not attach changes nothing.
        let path = state.layout.database().to_string_lossy().into_owned();
        assert!(call(&state, &bo, &calls, "attach", &json!({ "to": "#team", "thread": 2, "path": path })).await.is_err());
        assert_eq!(state.live.drafts(|d| d.attachment_ids((AGENT, c(3), Some(m(1))))).map(|ids| ids.len()), Some(2));

        // Sent: a message as the agent with its files, in the thread; the draft is gone; who asked is recorded.
        let mut heard = state.live.listen();
        let sent = call(&state, &bo, &calls, "send", &here).await.unwrap();
        let message = crate::chat::message_by_id(&state.db, id_of(&sent["id"])).await.unwrap().unwrap();
        assert_eq!((message.author_id, message.body.as_str(), message.thread_root), (AGENT, "Here it is.", Some(m(1))));
        let names: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["plot.png", "notes.txt"]);
        assert!(state.live.drafts(|d| d.draft((AGENT, c(3), Some(m(1))))).is_none());
        let events = heard.drain();
        assert!(events.iter().any(|(_, e)| matches!(e, Event::DraftEnded { posted: Some(id), .. } if *id == message.id)));
        assert_eq!(typed(&events), [(c(3), Some(m(1)), false)]);
        let asked = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT asked_by FROM agent_posts WHERE message_id = ?1", [message.id]).await.unwrap();
            crate::db::RowIds::id(&rows.next().await.unwrap().unwrap(), 0).unwrap()
        };
        assert_eq!(asked, crate::ids::u(2));
        assert!(call(&state, &bo, &calls, "send", &here).await.is_err(), "sent once");

        // At most 20 files: the one more is refused, and not kept.
        for _ in 0..MAX_FILES {
            call(&state, &bo, &calls, "attach", &json!({ "to": "@cy", "path": "~/notes.txt" })).await.unwrap();
        }
        let full = call(&state, &bo, &calls, "attach", &json!({ "to": "@cy", "path": "~/notes.txt" })).await.unwrap_err();
        assert!(full.contains("20 files at most"), "{full}");
        let unsent: i64 = {
            let conn = state.db.conn().await;
            let unsent = "SELECT COUNT(*) FROM attachments WHERE uploader_id = ?1 AND message_id IS NULL";
            let mut rows = conn.query(unsent, [crate::ids::u(4)]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(unsent, 20);
        // Sending counts among the posts of the minute; a refused one keeps its draft.
        let busy = Calls::default();
        for n in 0..crate::agent_tools::MAX_POSTS {
            call(&state, &bo, &busy, "post", &json!({ "to": "#general", "text": format!("Note {n}") })).await.unwrap();
        }
        let refused = call(&state, &bo, &busy, "send", &json!({ "to": "@cy" })).await.unwrap_err();
        assert!(refused.contains("last minute"), "{refused}");
        assert!(has_draft(&state, (crate::chat::direct_of(&state.db, AGENT, u(3)).await.unwrap().unwrap().id, None)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_agent_types_only_while_its_draft_changes() {
        let (state, data, users) = workspace("lapse").await;
        let (calls, bo) = (Calls::default(), caller(&users, 1));
        let lasts = crate::drafts::TYPING_LASTS;
        let sweep = |at: i64| {
            let changes = state.live.track(|t| t.sweep(at));
            state.live.tell(&changes);
        };
        let written = crate::db::now();
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": "Half" })).await.unwrap();
        assert!(typing_now(&state));
        // Changed again a moment later: it types on, as long after that change.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": " an answer", "append": true })).await.unwrap();
        sweep(written + lasts);
        assert!(typing_now(&state), "renewed by its last change");
        // Untouched for a few seconds, as a person's keystrokes: it types no more, though its turn and its draft go on
        // (its status then shows what its turn does).
        let mut heard = state.live.listen();
        sweep(crate::db::now() + lasts);
        assert_eq!(typed(&heard.drain()), [(c(1), None, false)]);
        assert!(!typing_now(&state));
        assert!(has_draft(&state, (c(1), None)));
        // Changed again, it types again.
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": ".", "append": true })).await.unwrap();
        assert_eq!(typed(&heard.drain()), [(c(1), None, true)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_draft_outlives_a_stop_and_a_restart() {
        let (state, data, users) = workspace("stop").await;
        let calls = Calls::default();
        let bo = Caller { folders: folders(&data), ..caller(&users, 1) };
        std::fs::write(data.join("agents/claude/home/plot.png"), PNG).unwrap();
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": "Half an answer" })).await.unwrap();
        call(&state, &bo, &calls, "attach", &json!({ "to": "#general", "path": "~/plot.png" })).await.unwrap();
        assert!(typing_now(&state));
        // Stopped (or its turn over): it types no more, and its draft stays.
        let mut heard = state.live.listen();
        calls.rest(&state, AGENT);
        assert_eq!(typed(&heard.drain()), [(c(1), None, false)]);
        assert!(!typing_now(&state));
        assert!(has_draft(&state, (c(1), None)));
        // A restart: kept in the database, and read back with its file.
        crate::drafts::flush(&state).await;
        let (stored, _) = crate::drafts::read(&state.db).await;
        assert_eq!(stored.len(), 1);
        let (key, body, files, ..) = &stored[0];
        assert_eq!((*key, body.as_str(), files.len()), ((AGENT, c(1), None), "Half an answer\u{FFFC}", 1));
        // What it runs again is told so, with its words and its file (see `a_rerun_goes_on_from_its_drafts`).
        let (asker, agent) = (&users[1], &users[3]);
        let told = unsent(&state, agent, asker, (c(1), None), Some(0)).await.unwrap();
        assert!(told.contains("draft of the answer there, not sent yet"), "{told}");
        assert!(told.contains("14 characters and the file plot.png, reading:\n> Half an answer"), "{told}");
        let again = crate::work::asking(&asker.display_name, agent, None, true, Some(&told));
        assert!(again.starts_with("Polybius restarted") && again.ends_with(&format!("\n\n{told}")), "{again}");
        assert!(unsent(&state, agent, asker, (c(1), None), None).await.unwrap().contains("never sent"));
        assert!(!crate::work::asking(&asker.display_name, agent, None, true, None).contains("draft"));
        // Until the agent discards it, its file too.
        let got = call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "discard": true })).await.unwrap();
        assert_eq!(got["draft"], "empty, so gone");
        assert!(!has_draft(&state, (c(1), None)));
        let kept: i64 = {
            let conn = state.db.conn().await;
            let sql = "SELECT COUNT(*) FROM attachments WHERE uploader_id = ?1";
            let mut rows = conn.query(sql, [crate::ids::u(4)]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(kept, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_rerun_goes_on_from_its_drafts() {
        let (state, data, users) = workspace("rerun").await;
        let calls = Calls::default();
        let bo = Caller { folders: folders(&data), ..caller(&users, 1) };
        let (ada_user, bo_user, agent) = (&users[0], &users[1], &users[3]);
        std::fs::write(data.join("agents/claude/home/plot.png"), PNG).unwrap();
        // A draft from before the request.
        call(&state, &bo, &calls, "draft", &json!({ "to": "@ada", "text": "An older note" })).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let since = crate::db::now();
        // Asked in #general, it began its answer there with a file, a message to Cy (named as its prompt shows `@`), a
        // reply in a thread of #team; and a draft in #team where another request waits.
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": "Half an answer" })).await.unwrap();
        call(&state, &bo, &calls, "attach", &json!({ "to": "#general", "path": "~/plot.png" })).await.unwrap();
        call(&state, &bo, &calls, "draft", &json!({ "to": "\u{FF20}cy", "text": "From Bo: lunch at noon?" })).await.unwrap();
        call(&state, &bo, &calls, "draft", &json!({ "to": "#team", "thread": 1, "text": "Noon works." })).await.unwrap();
        call(&state, &bo, &calls, "draft", &json!({ "to": "#team", "text": "Another request's answer" })).await.unwrap();
        crate::pending::accept(&state.db, m(99), (c(3), None), crate::ids::u(3), crate::ids::u(0)).await;

        // A restart: the drafts are read back from the database, their files with them.
        crate::drafts::flush(&state).await;
        let (stored, private) = crate::drafts::read(&state.db).await;
        assert_eq!(stored.len(), 5);
        state.live.drafts(|d| {
            *d = crate::drafts::Drafts::default();
            d.restore(stored, private);
        });

        // Run again, it is told its draft there, word for word with its file, and those it began elsewhere since.
        let told = unsent(&state, agent, bo_user, (c(1), None), Some(since)).await.unwrap();
        assert!(told.starts_with("Your draft of the answer there, not sent yet"), "{told}");
        assert!(told.contains("It holds 14 characters and the file plot.png, reading:\n> Half an answer"), "{told}");
        let noon = format!("\n- `to` #team with `thread` \"{}\": 11 characters, reading:\n> Noon works.", m(1));
        assert!(told.contains(&noon), "{told}");
        // Its own words, wherever they are, whoever asked.
        assert!(told.contains("\n- `to` @cy: 23 characters, reading:\n> From Bo: lunch at noon?"), "{told}");
        // Not the one from before it was asked, nor the one of the other request.
        assert!(!told.contains("older note") && !told.contains("Another request"), "{told}");
        let for_ada = unsent(&state, agent, ada_user, (c(1), None), Some(since)).await.unwrap();
        assert_eq!(for_ada, told);
        // A new request (after a stop, say) is told only of its draft there; with none, nothing.
        let next = unsent(&state, agent, bo_user, (c(1), None), None).await.unwrap();
        assert!(next.contains("never sent") && !next.contains("elsewhere"), "{next}");
        assert_eq!(unsent(&state, agent, bo_user, (c(3), Some(m(2))), None).await, None);

        // What it goes on with is sent with its file, as it was attached before the restart.
        call(&state, &bo, &calls, "draft", &json!({ "to": "#general", "text": " and the rest.", "append": true }))
            .await
            .unwrap();
        let sent = call(&state, &bo, &calls, "send", &json!({ "to": "#general" })).await.unwrap();
        let message = crate::chat::message_by_id(&state.db, id_of(&sent["id"])).await.unwrap().unwrap();
        assert_eq!(message.body, "Half an answer and the rest.");
        assert_eq!(message.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["plot.png"]);
        call(&state, &bo, &calls, "send", &json!({ "to": "\u{FF20}cy" })).await.unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn long_drafts_are_told_by_their_end() {
        let draft = |body: String| Draft {
            user_id: AGENT,
            channel_id: c(1),
            thread_root: None,
            body,
            attachments: Vec::new(),
            recording: false,
            recording_shown: None,
            started_at: 0,
            updated_at: 0,
            revision: 0,
        };
        assert_eq!(told_of(&draft("One\n\nTwo".into()), true), "8 characters, reading:\n> One\n>\n> Two");
        assert_eq!(told_of(&draft("One".into()), false), "3 characters.");
        assert_eq!(told_of(&draft(String::new()), true), "no words.");
        let long = told_of(&draft(format!("{}END", "a".repeat(5_000))), true);
        assert!(long.starts_with("5003 characters, ending (its last 4000 characters):"), "{long}");
        assert!(long.ends_with("aEND") && long.matches('a').count() < 4_100, "{long}");
    }

    #[tokio::test]
    async fn an_answer_sent_here_is_not_posted_again() {
        let (state, data, users) = workspace("twice").await;
        let (calls, bo) = (Calls::default(), caller(&users, 1));
        let here = (c(3), Some(m(1)));
        let said = vec![polybius_protocol::words::words("Claude's commit went onto dev in #team.")];
        let ending = |answer: &str, changes: &[polybius_protocol::words::Words], sent_here| {
            crate::ended::Ending::of(answer.into(), sent_here, None, changes)
        };
        // A turn that wrote elsewhere only: its answer is posted, as before.
        call(&state, &bo, &calls, "post", &json!({ "to": "@cy", "text": "From Bo: lunch?" })).await.unwrap();
        assert!(!calls.wrote().contains(&here));
        assert_eq!(ending("Done.", &[], false).answer.as_deref(), Some("Done."));
        // A turn that said nothing posts nothing: no word stands in for it (where its changes went is Polybius's).
        assert_eq!(ending("", &[], false), crate::ended::Ending::default());
        let quiet = ending(" ", &said, false);
        let channel = polybius_protocol::ChannelKind::Channel;
        assert_eq!((quiet.notice_in(channel), quiet.answer.as_deref()), (Some(said[0].clone().into()), None));
        // A turn that sent its answer here: only where its changes went is said, if anywhere, by Polybius.
        call(&state, &bo, &calls, "draft", &json!({ "to": "#team", "thread": 2, "text": "Lunch is at noon." })).await.unwrap();
        call(&state, &bo, &calls, "send", &json!({ "to": "#team", "thread": 1 })).await.unwrap();
        assert!(calls.wrote().contains(&here));
        assert_eq!(ending("Sent.", &[], true), crate::ended::Ending::default());
        let sent = ending("Sent.", &said, true);
        assert_eq!((sent.notice_in(channel), sent.answer.as_deref()), (Some(said[0].clone().into()), None));
        // The next turn starts afresh.
        assert!(!calls.wrote().contains(&here));
        // Where it answers, as the tools name it.
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        assert_eq!(
            crate::agent_tools::address(&state, &team, Some(m(1)), AGENT).await,
            Some(format!("`to` #team with `thread` \"{}\"", m(1)))
        );
        let (direct, _) = crate::chat::direct_between(&state, AGENT, u(3)).await.unwrap();
        assert_eq!(crate::agent_tools::address(&state, &direct, None, AGENT).await.as_deref(), Some("`to` @cy"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
