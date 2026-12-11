//! What the client knows: the signed-in person, the workspace, the conversation open and its messages, the thread open,
//! the drafts being written. The `Store` is a bundle of signals shared through Sycamore's context, alive as long as the
//! page; the views read it, the actions here change it, and the live events (`live.rs`) keep it current. Anything that
//! must survive a view being closed (a draft, an upload finishing late) lives here, not in the view.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{
    AgentJob, Attachment, Channel, ChannelKind, ChannelOrder, ConflictFile, Draft as SharedDraft, Entry, Event, Id, Message,
    PartyStatus, Place, PlaceActivity, Powers, ReadMark, Resolved, Role, Side, Space, Ticket, Timestamp, User, Workspace,
    access::{self, Act, Standing},
};
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api;

const LAST_CHANNEL_KEY: &str = "polybius-channel";

thread_local! {
    /// How many of the admin's changes to the channels' order are on their way to the server.
    static REORDERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The order the server told meanwhile, applied once the last of them is answered.
    static HEARD_ORDER: std::cell::RefCell<Option<Vec<Id>>> = const { std::cell::RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Asking the server who is signed in (and retrying while it cannot be reached).
    Loading,
    SignedOut,
    Ready,
}

/// What the main area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Chat,
    /// One's own settings (`settings.rs`, `Settings`).
    Settings,
    /// The workspace's settings, its heads' (`settings.rs`, `WorkspaceSettings`).
    WorkspaceSettings,
    /// The server: its resources live, and the admin's terminals (`server.rs`).
    Server,
    /// Searching the workspace (`search.rs`).
    Search,
    /// Pinned and recently visited repository files across all channels (`user_files.rs`).
    Files,
    /// Every list of tickets the person sees (`tickets.rs`).
    Tickets,
}

impl Screen {
    /// Its name in the page: the stage's `data-screen`, and a pill's classes (`.files-entry`, `.files-pill`,
    /// `.files-badge`).
    pub fn key(self) -> &'static str {
        match self {
            Screen::Chat => "chat",
            Screen::Settings => "settings",
            Screen::WorkspaceSettings => "workspace-settings",
            Screen::Server => "server",
            Screen::Search => "search",
            Screen::Files => "files",
            Screen::Tickets => "tickets",
        }
    }

    /// Its name as people read it (the tab's title, its header, its pill), in the language shown; a conversation's is
    /// the conversation's own.
    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            Screen::Chat => return None,
            Screen::Settings => crate::i18n::tr("Settings"),
            Screen::WorkspaceSettings => crate::i18n::tr("Workspace settings"),
            Screen::Server => crate::i18n::tr("Server"),
            Screen::Search => crate::i18n::tr("Search"),
            Screen::Files => crate::i18n::tr("Files"),
            Screen::Tickets => crate::i18n::tr("Tickets"),
        })
    }

    /// Its icon: its pill's and its header's badge.
    pub fn icon(self) -> &'static str {
        match self {
            Screen::Chat => "chat-round-line",
            Screen::Settings | Screen::WorkspaceSettings => "settings-minimalistic",
            Screen::Server => "server-minimalistic",
            Screen::Search => "magnifier",
            Screen::Files => "folder-with-files",
            Screen::Tickets => "checklist-minimalistic",
        }
    }
}

/// A dialog open over the app (drawn at the root: a pane of glass is the frame of anything fixed inside it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    /// Creating a channel.
    NewChannel,
    /// Starting a direct conversation (with oneself: notes to self).
    NewDirect,
    /// The icon of a file or a folder of a conversation (the one in `icon_target`).
    EntryIcon(Id),
    /// The versions of an edited message.
    History(Id),
    /// Making a workspace (an admin).
    NewWorkspace,
    /// Joining the workspace of the invite opened while signed in (`Store::invite`).
    JoinWorkspace,
    /// A channel's document whose link was followed by someone not in that channel: they have no access
    /// (`doc_links`).
    NoAccess,
    /// An agent's browser tab, watched live (`browser_tabs`).
    BrowserTab(u32),
}

/// What a conversation shows in the stage: its messages, its files (its notes, and its repository's code, history and
/// branches), in a direct conversation the other party's profile (one's own in one's notes to self), or in a channel
/// its details and settings (`channels::open_details`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Chat,
    Folder,
    Profile,
    Details,
    /// A channel's tickets (`tickets.rs`).
    Tickets,
}

/// What the repository shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeView {
    /// A folder (the top: empty).
    Files {
        path: String,
    },
    File {
        path: String,
    },
    /// The history of the branch or tag shown.
    History,
    /// The repository's pull requests, one of them, or one being opened (from a branch, into another, if given).
    Pulls,
    Pull {
        id: Id,
    },
    NewPull {
        source: Option<String>,
        target: Option<String>,
    },
    /// A file being changed on a branch, or written new (no path) in a folder.
    Edit {
        branch: String,
        path: Option<String>,
        folder: String,
    },
    Commit {
        id: String,
    },
    /// A pull request's conflicts being resolved.
    Resolve {
        id: Id,
    },
}

/// A comment on a line of a pull request's changes being written, kept while the person looks elsewhere: the changes it
/// is written on (where the branches part, the branch's tip), its line (the file, the side, the number), and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewDraft {
    pub changes: (String, String),
    pub writing: Option<(String, Side, i64)>,
    pub text: String,
}

/// What a conflict in a file is resolved with: one version's lines or the other's, both (the pull request's first), or
/// lines written by the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PieceChoice {
    Source,
    Target,
    Both,
    Written(String),
}

/// How a file that conflicts is resolved so far: conflict by conflict (none: not yet), or the whole file kept as one of
/// its versions, or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChoice {
    Pieces(Vec<Option<PieceChoice>>),
    Whole(Resolved),
}

/// What was chosen for a file that conflicts, kept while the person looks elsewhere: the file as it conflicted then (a
/// choice is kept only where it still conflicts the same way), its choice, and the lines being written for some of its
/// conflicts (by their number), not yet used.
#[derive(Clone, Debug)]
pub struct FileDraft {
    pub file: Rc<ConflictFile>,
    pub choice: Option<FileChoice>,
    pub writing: BTreeMap<usize, String>,
}

/// What was chosen for a pull request's conflicts, by file.
pub type ResolveDraft = HashMap<String, FileDraft>;

/// A file being changed in a repository, kept while the person looks elsewhere: the commit it began on, its path (it
/// may be renamed), its text, and the message written for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDraft {
    pub base: Option<String>,
    pub path: String,
    pub text: String,
    /// Whether the file's lines end with a carriage return too (kept so).
    pub crlf: bool,
    pub message: String,
}

/// Which file a change is to: the conversation, the branch, and the file's path (`+folder` for a new one).
pub type EditKey = (Id, String, String);

/// Where a draft is written: a place (a conversation, and the thread in it or none).
pub type DraftKey = polybius_protocol::Place;

/// Where each file sits in a draft's text.
const OBJECT: char = '\u{FFFC}';

/// A message being written: its text, with one U+FFFC object character where each file sits, and its files in that
/// order (those already uploaded, and those still uploading).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub text: String,
    pub files: Vec<DraftFile>,
}

/// A file of a draft: uploaded, or still uploading.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DraftFile {
    Uploaded(Attachment),
    Uploading(Upload),
}

/// A file being uploaded into a draft: the key the message box knows it by (its bytes wait on this device under it
/// until it is in, `keep.rs`), its name, type and size, and a voice message's length.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Upload {
    pub key: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
    #[serde(default)]
    pub voice_ms: Option<i64>,
    /// For a voice message, the key its recording went to the server under as it was made (`/api/voice/live/{key}`):
    /// sent with its upload, so that only what is left after the parts transcribed live is transcribed then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.files.is_empty()
    }

    /// What the server keeps of it: the text with the places of the uploaded files only, and those files in order (a
    /// file whose place is missing from the text, in a draft written before files sat in it, gets one at the end).
    pub fn uploaded(&self) -> (String, Vec<Attachment>) {
        let mut files = self.files.iter();
        let mut text = String::with_capacity(self.text.len());
        let mut kept = Vec::new();
        for c in self.text.chars() {
            if c != OBJECT {
                text.push(c);
            } else if let Some(DraftFile::Uploaded(attachment)) = files.next() {
                text.push(OBJECT);
                kept.push(attachment.clone());
            }
        }
        for file in files {
            if let DraftFile::Uploaded(attachment) = file {
                text.push(OBJECT);
                kept.push(attachment.clone());
            }
        }
        (text, kept)
    }

    /// The files still uploading.
    pub fn uploads(&self) -> impl Iterator<Item = &Upload> {
        self.files.iter().filter_map(|f| match f {
            DraftFile::Uploading(upload) => Some(upload),
            DraftFile::Uploaded(_) => None,
        })
    }

    /// Puts a file where an upload sat (`None`: takes the upload out, with its place in the text). Nothing changes if
    /// the upload is no longer there (it was taken out of the message box meanwhile).
    pub fn settle(&mut self, key: &str, into: Option<Attachment>) {
        let Some(index) = self.files.iter().position(|f| matches!(f, DraftFile::Uploading(u) if u.key == key)) else {
            return;
        };
        match into {
            Some(attachment) => self.files[index] = DraftFile::Uploaded(attachment),
            None => {
                self.files.remove(index);
                let mut seen = 0;
                self.text = self
                    .text
                    .chars()
                    .filter(|c| {
                        if *c != OBJECT {
                            return true;
                        }
                        seen += 1;
                        seen != index + 1
                    })
                    .collect();
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Store {
    pub phase: Signal<Phase>,
    pub screen: Signal<Screen>,
    pub me: Signal<Option<User>>,
    pub users: Signal<Vec<User>>,
    /// The conversations one is in: the direct ones first, then the channels in the order the admin set.
    pub channels: Signal<Vec<Channel>>,
    /// One's channels in the order the admin set (`ChannelOrder`); a channel it misses goes at the end.
    pub channel_order: Signal<Vec<Id>>,
    /// The space: its name and its icon.
    pub space: Signal<Space>,
    /// Whether the person turned the suggestions in the message box off for themselves (`suggest`).
    pub suggestions_off: Signal<bool>,
    /// One's past searches, the latest first (`search::history`), the same on every device of one's.
    pub search_history: Signal<polybius_protocol::RecentSearches>,
    /// How many times the server told the past searches (`set_search_history`), changed or not.
    pub search_history_told: Signal<u32>,
    /// The workspaces one is in (this one among them), for the switcher.
    pub workspaces: Signal<Vec<polybius_protocol::WorkspaceEntry>>,
    /// The dialog open over the app, if any.
    pub dialog: Signal<Option<Dialog>>,
    /// The invite opened while signed in, and the workspace it is to (`Dialog::JoinWorkspace`).
    pub invite: Signal<Option<(String, polybius_protocol::InviteInfo)>>,
    /// The conversation open.
    pub current: Signal<Option<Id>>,
    /// What its pane shows: its messages outside threads.
    pub conversation: Shown,
    /// What the pane beside it shows: the thread open, if one is.
    pub thread: Shown,
    /// Where the person stands in each of their conversations: what they read, and what others wrote (`reads.rs`).
    pub standing: Signal<crate::reads::Standing>,
    /// The conversations with messages new to the person, as `standing` says: the same on all their devices.
    pub unread: ReadSignal<HashSet<Id>>,
    /// Whether the live connection is up.
    pub online: Signal<bool>,
    /// When the live connection was last known to be up (its opening, or its end): none until it first opens.
    pub last_contact: Signal<Option<f64>>,
    /// Whether the device itself has a network, as the browser says (`online` and `offline` events: `server.rs`).
    pub device_online: Signal<bool>,
    /// A problem to show the person, until they dismiss it.
    pub notice: Signal<Option<String>>,
    /// The sidebar, on a phone: shown over the conversation, or hidden.
    pub sidebar_open: Signal<bool>,
    /// The conversation's messages, or its project folder.
    pub pane: Signal<Pane>,
    /// The project folder's entries.
    pub tree: Signal<Vec<Entry>>,
    /// The note, whiteboard or file open in the project folder.
    pub open_path: Signal<Option<String>>,
    /// Whether the Repo pane shows the repository (`code`: a code file, the history, the branches, a commit) rather
    /// than the note open.
    pub files_repo: Signal<bool>,
    /// Whether the note open has changes not yet saved (it saves a second after the last keystroke).
    pub note_dirty: Signal<bool>,
    /// What the repository shows, and at which branch or tag (none: its default branch).
    pub code: Signal<CodeView>,
    pub code_rev: Signal<Option<String>>,
    /// Where a commit was opened from, to go back there.
    pub code_return: Signal<Option<CodeView>>,
    /// Counts the pushes to the open conversation's repository, so what shows it is read again.
    pub code_version: Signal<u32>,
    /// Changes to repositories' files not yet committed.
    pub code_drafts: Signal<HashMap<EditKey, EditDraft>>,
    /// Counts the changes to comments on lines of pull requests' changes, so the pull request shown reads them again.
    pub comments_version: Signal<u32>,
    /// Counts the changes to the archived channels (the admin's), so their list in the settings is read again.
    pub archived_version: Signal<u32>,
    /// Counts the changes to the terminals on the server (one opened, closed or ended, from any device), so each device
    /// reads their list again.
    pub terminals_version: Signal<u32>,
    /// The browser tabs one may watch of each agent shown somewhere (its profile, its conversation's header or window),
    /// read once for all of them, and again whenever the server says they changed (`browser_tabs::changed`).
    pub browser_tabs: Signal<HashMap<Id, Vec<polybius_protocol::BrowserTab>>>,
    /// The agent whose browser shows as a window in the stage (`browser_tabs::stage_window`), in a conversation with it.
    pub browser_shown: Signal<Option<Id>>,
    /// The calls under way in one's conversations, by conversation (`calls.rs`).
    pub calls: Signal<HashMap<Id, polybius_protocol::Call>>,
    /// The call this page is in, if any.
    pub in_call: Signal<Option<crate::calls::InCall>>,
    /// The person whose devices changed last (none yet), and how many changes there were: what lists their devices
    /// reads them again.
    pub devices_changed: Signal<(Option<Id>, u32)>,
    /// A comment on a line to show in its pull request's changes, asked for from its thread.
    pub code_focus: Signal<Option<Id>>,
    /// The comments on lines being written, by pull request.
    pub review_drafts: Signal<HashMap<Id, ReviewDraft>>,
    /// What was chosen for each pull request's conflicts.
    pub resolve_drafts: Signal<HashMap<Id, ResolveDraft>>,
    /// The last change announced in a project folder: the channel and the path.
    pub folder_changed: Signal<Option<(Id, String)>>,
    /// How many times what is open in a conversation's Files was taken in as another device changed it
    /// (`open_folders::take`): the Files showing follow.
    pub open_folders_taken: Signal<u64>,
    /// The last note or whiteboard whose text someone saved: the conversation and the path (the list of files is the
    /// same).
    pub note_saved: Signal<Option<(Id, String)>>,
    /// The file or folder whose icon is being chosen.
    pub icon_target: Signal<Option<String>>,
    /// The drafts, by conversation and thread, so switching away and back loses nothing.
    pub drafts: Signal<HashMap<DraftKey, Draft>>,
    /// How many times each place's draft was changed on another device of the person's (`drafts::take_own`): its
    /// message box shows it as it is there.
    pub drafts_elsewhere: Signal<HashMap<DraftKey, u64>>,
    /// The voice messages being recorded on another device of the person's, by place: its message box shows each as
    /// that device's does (its time, what is heard so far), the microphone red only there.
    pub recordings_elsewhere: Signal<HashMap<DraftKey, polybius_protocol::RecordingShown>>,
    /// How the agents' pieces of work under way go, where the person may see them: what each is doing now, since when,
    /// and who asked.
    pub jobs: Signal<Vec<AgentJob>>,
    /// Which live connection is current: each sign-in starts a new one, and an older one stops.
    pub live_generation: Signal<u32>,
    /// Whether the person has a terminal on the server (an admin, when the server has them on).
    pub terminal: Signal<bool>,
    /// The powers the person holds over the server (`access`): admin, may update.
    pub powers: Signal<Powers>,
    /// The admins, as an admin is told them (empty for anyone else).
    pub admins: Signal<Vec<Id>>,
    /// Each party's status: whether they are here, what they are doing (never where), an agent's work.
    pub statuses: Signal<HashMap<Id, PartyStatus>>,
    /// What people are doing now in the conversations the person is in.
    pub activities: Signal<Vec<PlaceActivity>>,
    /// The drafts the others share live in the conversations the person is in.
    pub shared_drafts: Signal<Vec<SharedDraft>>,
    /// The messages on their way, shown in their places until the server has them (`sending.rs`).
    pub sending: Signal<Vec<crate::sending::Leaving>>,
    /// The commit the server was built from, as it last said (`version.rs` compares it with the client's).
    pub server_version: Signal<Option<String>>,
    /// Whether an update of Polybius, or a newer version of it, is out (told only to those who may update): a quiet
    /// mark on the Server pill.
    pub update_available: Signal<bool>,
    /// The message box whose suggested words show above it, if one's do (one at a time: only a box with the focus
    /// shows them), so that what stands above it makes room (`composer.rs`, `chat.rs`).
    pub pills_in: Signal<Option<DraftKey>>,
    /// The open tickets of every list the person sees, each list's in its order (`tickets.rs`).
    pub tickets: Signal<Vec<Ticket>>,
    /// The signed-in person's pinned and recently visited repository files across all channels (`user_files.rs`).
    pub user_files: Signal<polybius_protocol::UserFiles>,
    /// Whether the Repo file viewer is currently widened to fill the full stage (`notes.rs`).
    pub repo_widened: Signal<bool>,
    /// Counts each time the tickets were read again (a list's closed ones read again too, where they show).
    pub tickets_changed: Signal<u64>,
    /// The ticket a link led to (`tickets::go_to`), until Tickets show it: its list's card shows (its closed tickets
    /// unfolded, with it among them, if it is one), and it comes into view, lit up.
    pub ticket_target: Signal<Option<crate::tickets::Target>>,
    /// The closed ticket the latest link led to (`tickets::go_to`): kept among its list's closed ones in Tickets, even when
    /// it closed before the latest, until they are folded or another link is followed.
    pub ticket_pin: Signal<Option<Ticket>>,
    /// How many updates or rollbacks started since the page opened (`Event::UpdateUnderWay`): the Updates card
    /// follows the one under way.
    pub updates_started: Signal<u32>,
    /// What went wrong in the places one is in, each shown as a bar at the bottom of its place (`composer::fault_bar`)
    /// until closed or its agent answers there again: never a message.
    pub faults: Signal<Vec<polybius_protocol::Fault>>,
    /// The message whose actions a long press shows on a touch screen (one at a time): its id, and whether it is the
    /// one in the thread pane (a thread's first message is in the conversation too).
    pub held: Signal<Option<(Id, bool)>>,
    /// How far each party has read in the conversation open, outside threads and in each thread (`reads.rs`).
    pub reads: Signal<Vec<ReadMark>>,
    /// Whether the page is in front of its person (shown and focused), so what it shows counts as read.
    pub in_front: Signal<bool>,
}

const PAGE: usize = 50;

/// What a pane shows of a place of the conversation open (`Place`): the conversation's pane shows it outside threads,
/// the pane beside it a thread. Both are one thing, loaded through the same pages and kept up to date by the same
/// events; a thread's first message is its first.
#[derive(Clone, Copy)]
pub struct Shown {
    /// Whether it is the thread's pane.
    pub in_thread: bool,
    /// The thread shown, by its first message: none in the conversation's pane, and in the thread's while it is closed.
    /// (The first of `messages`, in the thread's pane: it is open while it shows something, so what it shows and
    /// whether it is open change as one.)
    pub root: ReadSignal<Option<Id>>,
    /// The place's messages loaded so far, oldest first.
    pub messages: Signal<Vec<Message>>,
    /// The requests in the conversation that still wait (an agent's cards: what it proposes, holds or asks), oldest
    /// first, whatever of its history is loaded: they stay docked at its end, above the message box, until they are
    /// decided or answered, and then take their place in its history (`chat::rows` leaves waiting ones out). None in
    /// the thread's pane.
    pub docked: Signal<Vec<Message>>,
    /// Whether older messages may exist before the first one loaded.
    pub more_before: Signal<bool>,
    /// Whether a page of older messages is being loaded.
    pub loading_older: Signal<bool>,
    /// Whether newer messages exist after the last one loaded: the place is shown from further back (a link to a
    /// message followed), apart from its latest, which new messages then do not join until it is read on to them.
    pub more_after: Signal<bool>,
    /// Whether a page of newer messages is being loaded.
    pub loading_newer: Signal<bool>,
    /// The message to bring into view and light up once it shows (a link to it followed).
    pub target: Signal<Option<Id>>,
    /// Whether the list is to go to its end once its latest page is in (back to the latest, asked for).
    pub to_end: Signal<bool>,
    /// Counts each time a thread is asked for or the pane closes: a thread's load shows only if it answers the latest
    /// (one loading as the pane is closed, or another thread asked for, comes too late, and is dropped).
    asked: Signal<u64>,
}

impl Shown {
    fn new(in_thread: bool) -> Self {
        let messages = create_signal(Vec::<Message>::new());
        let root = match in_thread {
            true => create_selector(move || messages.with(|m| m.first().map(|m| m.id))),
            false => *create_signal(None),
        };
        let docked = create_signal(Vec::<Message>::new());
        let shown = Self {
            in_thread,
            root,
            messages,
            docked,
            more_before: create_signal(false),
            loading_older: create_signal(false),
            more_after: create_signal(false),
            loading_newer: create_signal(false),
            target: create_signal(None),
            to_end: create_signal(false),
            asked: create_signal(0),
        };
        // (Whatever loads the history: older pages, a page around a message, the latest again.)
        create_effect(move || {
            messages.track();
            shown.undock_shown();
        });
        shown
    }

    /// Lets go of the decided cards kept docked (`dock`) once their place in the history is loaded (older messages
    /// read, a link followed to them): they show there, and only there.
    fn undock_shown(self) {
        let shown: Vec<Message> = self.docked.with_untracked(|docked| {
            docked
                .iter()
                .filter(|m| m.permission.is_some() && !waits(m))
                .filter(|m| self.messages.with_untracked(|list| list.iter().any(|l| l.id == m.id)))
                .cloned()
                .collect()
        });
        if shown.is_empty() {
            return;
        }
        // (A page read before the decision brought the card in still waiting: it takes the decision shown.)
        if self.messages.with_untracked(|list| list.iter().any(|l| waits(l) && shown.iter().any(|s| s.id == l.id))) {
            self.messages.update(|list| {
                for decided in &shown {
                    if let Some(existing) = list.iter_mut().find(|l| l.id == decided.id && waits(l)) {
                        take_over(existing, decided.clone());
                    }
                }
            });
        }
        self.docked.update(|docked| docked.retain(|m| !shown.iter().any(|s| s.id == m.id)));
    }

    /// Shows nothing any more (the thread's pane closes; another conversation opens).
    pub fn close(self) {
        self.asked.set(self.asked.get_untracked().wrapping_add(1));
        self.more_before.set(false);
        self.more_after.set(false);
        self.target.set(None);
        self.messages.set(Vec::new());
        self.docked.set(Vec::new());
    }

    /// Keeps a request's card docked while it waits, and lets it go once it is decided or answered: it then shows in
    /// the history, where it was posted (taken in there if that part of the history is loaded and it was not yet), or,
    /// when that part is not loaded, stays docked, decided, until the conversation is opened again, so that it never
    /// vanishes under the hand that decided it.
    fn dock(self, message: &Message) {
        let Some(request) = &message.permission else { return };
        let waiting = request.state == "pending";
        // (A copy read before its decision never docks it again: `take_over`.)
        let decided = |list: &Vec<Message>| list.iter().any(|m| m.id == message.id && m.permission.is_some() && !waits(m));
        if waiting && (self.messages.with_untracked(decided) || self.docked.with_untracked(decided)) {
            return;
        }
        let leaving = !waiting && self.docked.with_untracked(|d| d.iter().any(|m| m.id == message.id));
        if leaving && !self.messages.with_untracked(|list| list.iter().any(|m| m.id == message.id)) {
            let loaded_there = !self.more_after.get_untracked()
                && (!self.more_before.get_untracked()
                    || self.messages.with_untracked(|list| list.first().is_some_and(|f| f.created_at <= message.created_at)));
            if !loaded_there {
                self.docked.update(|docked| {
                    if let Some(shown) = docked.iter_mut().find(|m| m.id == message.id) {
                        *shown = message.clone();
                    }
                });
                return;
            }
            self.messages.update(|list| Store::upsert_message(list, message));
        }
        self.docked.update(|docked| {
            docked.retain(|m| m.id != message.id);
            if waiting {
                docked.push(message.clone());
                docked.sort_by_key(|m| m.created_at);
            }
        });
    }

    /// Shows the thread begun by the first of `messages`, whole.
    fn show_thread(self, messages: Vec<Message>) {
        if !messages.is_empty() {
            self.more_before.set(false);
            self.messages.set(messages);
        }
    }

    /// The place it shows in the conversation `channel`, if it shows one.
    fn place(self, channel: Id) -> Option<Place> {
        match (self.in_thread, self.root.get_untracked()) {
            (false, _) => Some((channel, None)),
            (true, Some(root)) => Some((channel, Some(root))),
            (true, None) => None,
        }
    }
}

/// A page of a place's messages, oldest first: its latest, or those posted before the moment `before` (a message's
/// `created_at`, its place in the order).
async fn page(place: Place, before: Option<Timestamp>) -> api::ApiResult<Vec<Message>> {
    let before = before.map(|at| format!("&before={at}")).unwrap_or_default();
    page_where(place, &before).await
}

/// A page of a place's messages, oldest first, as `more` asks for them (`&before=`, `&after=`, `&around=`; nothing:
/// its latest).
async fn page_where(place: Place, more: &str) -> api::ApiResult<Vec<Message>> {
    let thread = place.1.map(|root| format!("&thread={root}")).unwrap_or_default();
    api::get(&format!("/api/channels/{}/messages?limit={PAGE}{thread}{more}", place.0)).await
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// Whether the window is a phone's (narrower than the sidebar and a conversation side by side).
pub fn narrow() -> bool {
    web_sys::window().and_then(|w| w.match_media("(max-width: 767px)").ok().flatten()).is_some_and(|q| q.matches())
}

/// The latest page of a conversation in place of what showed further back, with what arrived live after it while it
/// loaded (nothing of what showed before it: there is no hole).
fn latest_with_newer(latest: Vec<Message>, shown: &mut Vec<Message>) -> Vec<Message> {
    let last = latest.last().map_or(0, |m| m.created_at);
    let newer: Vec<Message> = std::mem::take(shown).into_iter().filter(|m| m.created_at > last).collect();
    merge(latest, newer)
}

/// Whether a request's card, as it was read, still waits: a copy read before it was decided says so after.
pub(crate) fn waits(message: &Message) -> bool {
    message.permission.as_ref().is_some_and(|p| p.state == "pending")
}

/// Takes a newer copy of a message over the one shown. A request's state only moves on from waiting, never back: a
/// copy read before its decision (a page, a card read again, on its way as the decision came) keeps the decision
/// shown.
fn take_over(existing: &mut Message, mut message: Message) {
    if waits(&message) && existing.permission.is_some() && !waits(existing) {
        message.permission = existing.permission.take();
    }
    *existing = message;
}

/// Messages merged by id, oldest first (by the moment each was posted): what was loaded, and what arrived live
/// meanwhile.
fn merge(mut into: Vec<Message>, more: impl IntoIterator<Item = Message>) -> Vec<Message> {
    for message in more {
        match into.iter_mut().find(|m| m.id == message.id) {
            Some(existing) => take_over(existing, message),
            None => into.push(message),
        }
    }
    into.sort_by_key(|m| m.created_at);
    into
}

impl Store {
    pub fn new() -> Self {
        let standing = create_signal(crate::reads::Standing::default());
        Self {
            phase: create_signal(Phase::Loading),
            screen: create_signal(Screen::Chat),
            me: create_signal(None),
            users: create_signal(Vec::new()),
            channels: create_signal(Vec::new()),
            channel_order: create_signal(Vec::new()),
            space: create_signal(Space::default()),
            suggestions_off: create_signal(false),
            search_history: create_signal(polybius_protocol::RecentSearches::default()),
            search_history_told: create_signal(0),
            workspaces: create_signal(Vec::new()),
            dialog: create_signal(None),
            invite: create_signal(None),
            current: create_signal(None),
            conversation: Shown::new(false),
            thread: Shown::new(true),
            standing,
            unread: create_memo(move || standing.with(crate::reads::Standing::unread)),
            online: create_signal(false),
            last_contact: create_signal(None),
            device_online: create_signal(
                web_sys::window().is_none_or(|w| w.navigator().on_line()),
            ),
            notice: create_signal(None),
            sidebar_open: create_signal(false),
            pane: create_signal(Pane::Chat),
            tree: create_signal(Vec::new()),
            open_path: create_signal(None),
            files_repo: create_signal(false),
            note_dirty: create_signal(false),
            folder_changed: create_signal(None),
            open_folders_taken: create_signal(0),
            icon_target: create_signal(None),
            note_saved: create_signal(None),
            code: create_signal(CodeView::Files { path: String::new() }),
            code_rev: create_signal(None),
            code_return: create_signal(None),
            code_version: create_signal(0),
            code_drafts: create_signal(HashMap::new()),
            comments_version: create_signal(0),
            archived_version: create_signal(0),
            terminals_version: create_signal(0),
            browser_tabs: create_signal(HashMap::new()),
            browser_shown: create_signal(None),
            calls: create_signal(HashMap::new()),
            in_call: create_signal(None),
            devices_changed: create_signal((None, 0)),
            code_focus: create_signal(None),
            review_drafts: create_signal(HashMap::new()),
            resolve_drafts: create_signal(HashMap::new()),
            drafts: create_signal(HashMap::new()),
            drafts_elsewhere: create_signal(HashMap::new()),
            recordings_elsewhere: create_signal(HashMap::new()),
            live_generation: create_signal(0),
            jobs: create_signal(Vec::new()),
            terminal: create_signal(false),
            powers: create_signal(Powers::default()),
            admins: create_signal(Vec::new()),
            statuses: create_signal(HashMap::new()),
            activities: create_signal(Vec::new()),
            shared_drafts: create_signal(Vec::new()),
            sending: create_signal(Vec::new()),
            server_version: create_signal(None),
            update_available: create_signal(false),
            pills_in: create_signal(None),
            tickets: create_signal(Vec::new()),
            user_files: create_signal(polybius_protocol::UserFiles::default()),
            repo_widened: create_signal(false),
            tickets_changed: create_signal(0),
            ticket_target: create_signal(None),
            ticket_pin: create_signal(None),
            faults: create_signal(Vec::new()),
            updates_started: create_signal(0),
            held: create_signal(None),
            reads: create_signal(Vec::new()),
            in_front: create_signal(false),
        }
    }

    /// The person signed in, if anyone is.
    pub fn me_id(&self) -> Option<Id> {
        self.me.with(|me| me.as_ref().map(|u| u.id))
    }

    /// Whether `id` names the person signed in.
    pub fn is_me(&self, id: Id) -> bool {
        self.me_id() == Some(id)
    }

    pub fn user(&self, id: Id) -> Option<User> {
        self.users.with(|users| users.iter().find(|u| u.id == id).cloned())
    }

    /// The workspace's agent, if it has one (the first, if several).
    pub fn agent(&self) -> Option<User> {
        self.users.with(|users| users.iter().find(|u| u.is_agent && !u.removed).cloned())
    }

    /// An agent in `channel`, if one is (the first, if several): the one a mention there asks. A mention never makes
    /// an agent a member: a channel's leads or a head add it, in its settings.
    pub fn agent_in(&self, channel: &Channel) -> Option<User> {
        self.users.with(|users| users.iter().find(|u| u.is_agent && !u.removed && channel.members.contains(&u.id)).cloned())
    }

    pub fn channel(&self, id: Id) -> Option<Channel> {
        self.channels.with(|channels| channels.iter().find(|c| c.id == id).cloned())
    }

    /// How a conversation is called: its display name for a channel, the other person's name for a direct one.
    pub fn title(&self, channel: &Channel) -> String {
        match channel.kind {
            ChannelKind::Channel => channel.shown_name().to_owned(),
            ChannelKind::Direct => {
                let others: Vec<String> = channel
                    .members
                    .iter()
                    .filter(|id| !self.is_me(**id))
                    .filter_map(|id| self.user(*id).map(|u| u.display_name))
                    .collect();
                if others.is_empty() {
                    self.me.with(|me| {
                        me.as_ref().map(|u| crate::i18n::trf("{name} (you)", &[("name", &u.display_name)])).unwrap_or_default()
                    })
                } else {
                    others.join(", ")
                }
            }
        }
    }

    /// The other person in a direct conversation (none for notes to self).
    pub fn other_member(&self, channel: &Channel) -> Option<Id> {
        channel.members.iter().copied().find(|id| !self.is_me(*id))
    }

    /// Where the person signed in stands: their role in the workspace and their powers (tracked), if anyone is.
    pub fn me_standing(&self) -> Option<Standing> {
        let powers = self.powers.get();
        self.me.with(|me| me.as_ref().map(|me| Standing::new(me, powers)))
    }

    /// Whether the person may do `act`, as the server decides it (`access::may`; a channel's act asks `may_in`).
    pub fn may(&self, act: Act) -> bool {
        self.me_standing().is_some_and(|standing| access::may(&standing, act, None))
    }

    /// Whether the person may do `act` in the channel `id` (one they see).
    pub fn may_in(&self, act: Act, id: Id) -> bool {
        let Some(standing) = self.me_standing() else { return false };
        self.channel(id).is_some_and(|channel| access::may(&standing, act, Some(&channel)))
    }

    /// Whether the person may do `act`, read without tracking (in an event's handler, or a view built once). It needs
    /// no reactive context, so it serves even where none is (a live event's, a timer's).
    pub fn may_untracked(&self, act: Act) -> bool {
        let powers = self.powers.get_untracked();
        self.me.with_untracked(|me| me.as_ref().is_some_and(|me| access::may(&Standing::new(me, powers), act, None)))
    }

    /// Whether the person may watch the server's resources: an admin.
    pub fn may_monitor(&self) -> bool {
        self.may(Act::WatchServer)
    }

    /// The badge `user_id` shows (tracked): in the channel `channel` if given, `Lead` when they lead it, else their
    /// role in the workspace (`access::role_in`).
    pub fn role_of(&self, user_id: Id, channel: Option<Id>) -> Option<Role> {
        let channel = channel.and_then(|id| self.channel(id));
        self.user(user_id).map(|user| access::role_in(&user, channel.as_ref()))
    }

    /// Asks the server who the admins are, when the person is one (the admins' list shows them, and those who may
    /// update are told apart from them).
    pub fn load_admins(&self) {
        if !self.powers.get_untracked().admin {
            self.admins.set(Vec::new());
            return;
        }
        let admins = self.admins;
        spawn_local(async move {
            if let Ok(ids) = api::get::<Vec<Id>>("/api/admins").await {
                admins.set(ids);
            }
        });
    }

    /// One's past searches as the server says them now, set only when they changed: the same searches told twice (the
    /// answer to a search kept, then the live event of it) never draw the list anew, under a pointer about to press one.
    /// Each telling is counted all the same (`search_history_told`): one forgotten beyond the latest leaves them as
    /// they were, and the older ones listed are asked again.
    pub fn set_search_history(&self, past: polybius_protocol::RecentSearches) {
        if self.search_history.with_untracked(|now| *now != past) {
            self.search_history.set(past);
        }
        self.search_history_told.update(|n| *n = n.wrapping_add(1));
    }

    /// Asks the server again whether the person has a terminal, as their powers change: taken away, it goes at once (and
    /// with it the Server pill, when nothing else of the server is theirs); granted, it comes once the server says
    /// terminals are on.
    pub fn load_terminal(&self) {
        let terminal = self.terminal;
        if !self.may_untracked(Act::UseTerminal) {
            terminal.set(false);
            return;
        }
        spawn_local(async move {
            if let Ok(workspace) = api::get::<Workspace>("/api/workspace").await {
                terminal.set(workspace.terminal);
            }
        });
    }

    /// Shows a problem. A 401 means the session ended (signed out elsewhere, or expired): back to the sign-in screen,
    /// once the code that met the problem has finished (it often goes on after saying so, with its own view's state,
    /// which leaving the workspace's screen takes away). Unless it answers a call made before the person last signed in
    /// on this page (`ApiError::ends_session`): then only a change they asked for is said (`ApiError::late_action`).
    pub fn fail(&self, error: api::ApiError) {
        if error.ends_session() {
            self.session_ended();
            return;
        }
        // (Asked under a session that ended before the person signed in again on this page: what it asked was not
        // done, and the session now is not in question. A change they asked for is said; a reading, the page's own, made
        // again as its views open, says nothing.)
        if error.late_action() {
            self.notice.set(Some(crate::i18n::tr("That was asked before you signed in again, and was not done. Do it again.").into()));
            return;
        }
        if error.status == 401 {
            return;
        }
        self.notice.set(Some(error.message));
    }

    /// The server answered that no one is signed in while the workspace shows: back to the sign-in screen, saying why
    /// (every call's answer comes here, `api::when_signed_out`). Before the workspace shows (signing in, starting), a
    /// 401 is expected and changes nothing.
    pub fn session_ended(&self) {
        if self.phase.get_untracked() != Phase::Ready {
            return;
        }
        self.notice.set(Some(crate::i18n::tr("Your session ended. Sign in again.").into()));
        let phase = self.phase;
        spawn_local(async move {
            if phase.get_untracked() == Phase::Ready {
                phase.set(Phase::SignedOut);
            }
        });
    }

    /// Asks the server who is signed in, and loads the workspace if someone is. While the server cannot be reached (a
    /// restart, a phone still reconnecting to the network), it keeps trying, waiting longer each time.
    pub fn start(self) {
        api::when_signed_out(move || self.session_ended());
        spawn_local(async move {
            let mut delay = 1_000;
            loop {
                match api::get::<Workspace>("/api/workspace").await {
                    Ok(workspace) => {
                        // (A call made before this sign-in no longer speaks for the session: `api::signed_in`.)
                        api::signed_in();
                        self.notice.set(None);
                        self.take(workspace, true);
                        self.load_faults();
                        crate::tickets::load(self);
                        crate::user_files::load(self);
                        self.phase.set(Phase::Ready);
                        crate::live::connect(self);
                        // What met the session's end waiting for this sign-in goes now (the files it was uploading).
                        crate::composer::signed_in_again(self);
                        // An invite opened while signed in: an offer to join its workspace; and the other workspaces'
                        // news, now and then, for the switcher.
                        crate::workspaces::offer_invite(self);
                        crate::workspaces::keep_fresh(self);
                        // This device's notifications follow whoever signed in on it.
                        spawn_local(crate::notify::sync());
                        return;
                    }
                    Err(e) if e.status == 401 => {
                        self.phase.set(Phase::SignedOut);
                        return;
                    }
                    // A workspace the person is not (or no longer) in, named by the address or remembered here: Polybius
                    // opens without it, on their own.
                    Err(e) if e.status == 404 && crate::api::workspace().is_some() => {
                        crate::api::forget_workspace();
                        return;
                    }
                    Err(e) => {
                        self.notice.set(Some(e.message));
                        TimeoutFuture::new(delay).await;
                        delay = (delay * 2).min(15_000);
                    }
                }
            }
        });
    }

    /// Takes in a freshly loaded workspace. At the start it opens the conversation remembered on this device (or the
    /// first one joined); after a reconnection it keeps what is open and only refreshes it.
    fn take(&self, workspace: Workspace, initial: bool) {
        // First, so that the workspace's views are made in the language the person chose (on any device).
        crate::i18n::adopt(workspace.language.as_deref(), initial);
        crate::clock::adopt(workspace.clock.as_deref());
        let me = workspace.me.id;
        // What this device keeps is the person's in this workspace (its id: a channel's id is only its workspace's).
        let slugs: Vec<&str> = workspace.workspaces.iter().map(|w| w.slug.as_str()).collect();
        let here = workspace.workspaces.iter().find(|w| w.slug == workspace.slug).map(|w| w.id);
        crate::keep::set_owner(me, here);
        crate::keep::take_in_old(me, &workspace.slug, &slugs);
        self.me.set(Some(workspace.me));
        self.users.set(workspace.users);
        let mut channels = workspace.channels;
        arrange(&mut channels, &workspace.channel_order);
        self.channel_order.set(workspace.channel_order);
        self.channels.set(channels);
        self.space.set(workspace.space);
        let off = self.suggestions_off;
        let searched = self.search_history;
        spawn_local(async move {
            if let Ok(suggestions) = api::get::<polybius_protocol::Suggestions>("/api/suggestions").await {
                off.set(suggestions.off_for_me);
            }
            if let Ok(past) = api::get::<polybius_protocol::RecentSearches>("/api/search/history").await {
                searched.set(past);
            }
        });
        // (The workspace the server answered is the one this page shows from now on, and the address says so.)
        if !workspace.slug.is_empty() {
            crate::api::set_workspace(&workspace.slug);
        }
        self.workspaces.set(workspace.workspaces);
        self.terminal.set(workspace.terminal);
        self.powers.set(workspace.powers);
        self.load_admins();
        self.server_version.set(Some(workspace.version));
        self.update_available.set(workspace.update_available);
        self.statuses.set(workspace.statuses.into_iter().map(|s| (s.user_id, s)).collect());
        self.activities.set(workspace.activities);
        let (mine, others): (Vec<SharedDraft>, Vec<SharedDraft>) = workspace.drafts.into_iter().partition(|d| d.user_id == me);
        self.shared_drafts.set(others);
        crate::drafts::adopt(*self, mine);
        let joined: HashSet<Id> = self.channels.with_untracked(|cs| cs.iter().map(|c| c.id).collect());
        self.standing.update(|s| {
            s.keep_only(&joined);
            s.take(&workspace.read_state);
        });
        if !initial && let Some(id) = self.current.get_untracked().filter(|id| self.channel(*id).is_some()) {
            self.refresh_conversation(id);
            return;
        }
        // A link to a message opened the app: its conversation (or thread), on it, once the one open last time is.
        let message = crate::doc_links::message_in_address();
        if let Some(at) = message {
            self.go_to_message(at);
        }
        // A link to a ticket: Tickets, on it, over the conversation open last time.
        if let Some(ticket) = crate::doc_links::ticket_in_address() {
            crate::tickets::go_to(*self, ticket);
        }
        // A link to a channel's document opened the app: the document, in its channel's files (or, outside the channel,
        // a word that there is no access, over the conversation open last time).
        if let Some(link) = crate::doc_links::in_address() {
            crate::doc_links::forget_address();
            let reachable = crate::doc_links::channel_of(*self, &link).is_some();
            crate::doc_links::open_here(*self, link);
            if reachable {
                return;
            }
        }
        // A tapped notification opened the app on its conversation (and thread); else the one open last time here.
        let notified = crate::notify::opened_from_address().filter(|(id, _)| self.channel(*id).is_some());
        let remembered =
            storage().and_then(|s| s.get_item(LAST_CHANNEL_KEY).ok().flatten()).and_then(|id| crate::keep::parse_channel(&id));
        let open = notified
            .map(|(id, _)| id)
            .or_else(|| remembered.filter(|id| self.channel(*id).is_some()))
            .or_else(|| self.channels.with(|cs| cs.iter().find(|c| c.members.contains(&me)).or(cs.first()).map(|c| c.id)));
        if let Some(id) = open {
            self.open(id);
            if let Some((_, Some(thread))) = notified {
                self.open_thread(thread);
            }
        }
        // Reloaded for a new language, chosen in the settings: back to them.
        if crate::i18n::reopen_settings() {
            self.screen.set(Screen::Settings);
        }
    }

    /// Reloads everything after the live connection came back, in case events were missed, without moving the person
    /// away from what they have open.
    pub async fn reload(self) {
        // An event saying a piece of work ended may have been missed while the connection was down: it goes rather than
        // stay on for good (the answer itself arrives with the messages).
        self.jobs.set(Vec::new());
        match api::get::<Workspace>("/api/workspace").await {
            Ok(workspace) => {
                self.take(workspace, false);
                if let Some(root) = self.thread.root.get_untracked() {
                    self.open_thread(root);
                }
            }
            Err(e) if e.ends_session() => self.fail(e),
            Err(_) => {}
        }
        // A ticket changed while the connection was down is missed no more.
        crate::tickets::load(self);
        crate::user_files::load(self);
        // The work still under way shows again (a long piece of work outlasts many reconnections, on a phone above all).
        if let Ok(jobs) = api::get::<Vec<AgentJob>>("/api/agent/jobs").await {
            self.jobs.set(jobs);
        }
        self.load_faults();
    }

    /// The error bars showing in the places one is in, as the server has them now.
    fn load_faults(self) {
        spawn_local(async move {
            if let Ok(faults) = api::get::<Vec<polybius_protocol::Fault>>("/api/faults").await {
                self.faults.set(faults);
            }
        });
    }

    /// A place's error bar closed, for everyone there.
    pub fn close_fault(self, (channel_id, thread_root): DraftKey) {
        self.faults.update(|f| f.retain(|f| (f.channel_id, f.thread_root) != (channel_id, thread_root)));
        spawn_local(async move {
            let thread = thread_root.map(|t| format!("?thread={t}")).unwrap_or_default();
            let _ = api::delete::<()>(&format!("/api/faults/{channel_id}{thread}")).await;
        });
    }

    /// Fetches the latest messages of the conversation open and merges them with what is shown. If more were missed
    /// than a page holds, the page replaces what was shown (older messages load on demand), so no gap is left. What is
    /// shown is looked at once the page has come, not when it was asked for: a link followed meanwhile (the live
    /// connection opening as the page loads asks for one) may have shown the conversation from further back.
    fn refresh_conversation(self, id: Id) {
        self.load_reads(id);
        // (A request posted, or decided elsewhere, while the connection was down is docked, or let go, as it now stands.)
        self.load_docked(id);
        // (Shown from further back, it is read on to its latest page by page: `load_newer`.)
        if self.conversation.more_after.get_untracked() {
            return;
        }
        spawn_local(async move {
            if let Ok(messages) = page((id, None), None).await
                && self.current.get_untracked() == Some(id)
                && !self.conversation.more_after.get_untracked()
            {
                let newest_shown = self.conversation.messages.with_untracked(|m| m.last().map(|m| m.created_at));
                let oldest_fetched = messages.first().map(|m| m.created_at);
                let gap = messages.len() == PAGE && matches!((newest_shown, oldest_fetched), (Some(n), Some(o)) if o > n);
                if gap {
                    // The page, and any message that arrived live while it loaded.
                    let newest_fetched = messages.last().map_or(0, |m| m.created_at);
                    self.conversation.more_before.set(true);
                    self.conversation.messages.update(|shown| {
                        let live: Vec<Message> = shown.iter().filter(|m| m.created_at > newest_fetched).cloned().collect();
                        *shown = merge(messages, live);
                    });
                } else {
                    self.conversation.messages.update(|shown| *shown = merge(std::mem::take(shown), messages));
                }
            }
        });
    }

    /// Loads how far each party has read in a conversation, if it is still the one open when it arrives (what arrived
    /// live meanwhile is kept where it is further).
    fn load_reads(self, id: Id) {
        spawn_local(async move {
            if let Ok(marks) = api::get::<Vec<ReadMark>>(&format!("/api/channels/{id}/reads")).await
                && self.current.get_untracked() == Some(id)
            {
                for mine in marks.iter().filter(|m| self.is_me(m.user_id)) {
                    self.standing.update(|s| s.read_to((id, mine.thread_root), mine.message));
                }
                self.reads.update(|known| {
                    for mark in marks {
                        crate::reads::take(known, mark);
                    }
                });
            }
        });
    }

    /// Opens a conversation and loads its latest messages.
    pub fn open(self, id: Id) {
        self.open_at(id, None);
    }

    /// Opens a conversation and loads its latest messages, or with `at`, those around that message (a link to it
    /// followed), which then shows in view, lit up.
    fn open_at(self, id: Id, at: Option<Id>) {
        if self.current.get_untracked() != Some(id) {
            self.thread.close();
            self.reads.set(Vec::new());
            self.conversation.close();
            self.tree.set(Vec::new());
            self.open_path.set(None);
            self.files_repo.set(false);
            self.repo_widened.set(false);
            self.code.set(CodeView::Files { path: String::new() });
            self.code_rev.set(None);
        }
        // A conversation shows its messages unless it has what the pane open shows.
        let channel = self.channel(id);
        let keeps = match self.pane.get_untracked() {
            Pane::Chat => true,
            Pane::Folder => channel.as_ref().is_some_and(|c| c.repository.is_some()),
            // (A profile, or a channel's details, shows only when asked for: `parties::open_profile`,
            // `channels::open_details`.)
            Pane::Profile | Pane::Details => false,
            // (Another channel shows its own tickets.)
            Pane::Tickets => channel.as_ref().is_some_and(|c| c.kind == ChannelKind::Channel),
        };
        if !keeps {
            self.pane.set(Pane::Chat);
        }
        self.current.set(Some(id));
        self.screen.set(Screen::Chat);
        self.sidebar_open.set(false);
        if let Some(s) = storage() {
            let _ = s.set_item(LAST_CHANNEL_KEY, &id.to_string());
        }
        self.load_reads(id);
        self.load_docked(id);
        if let Some(at) = at {
            self.show_around(id, at);
            return;
        }
        // (Shown from further back, what showed is replaced, never merged: nothing between it and the latest is loaded.)
        let further_back = self.conversation.more_after.get_untracked();
        self.conversation.more_after.set(false);
        spawn_local(async move {
            match page((id, None), None).await {
                // (Unless a link to a message showed it further back meanwhile.)
                Ok(_) if self.conversation.more_after.get_untracked() || self.conversation.target.get_untracked().is_some() => {}
                Ok(messages) if self.current.get_untracked() == Some(id) => {
                    self.conversation.more_before.set(messages.len() == PAGE);
                    if further_back {
                        self.conversation.messages.update(|shown| *shown = latest_with_newer(messages, shown));
                    } else {
                        // A message that arrived live while the page was loading is kept.
                        self.conversation.messages.update(|shown| *shown = merge(messages, std::mem::take(shown)));
                    }
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
        });
    }

    /// Loads the requests still waiting in a conversation, docked at its end (`Shown::docked`). A card docked here
    /// that the server no longer lists as waiting (decided elsewhere while the connection was down, or posted live as
    /// the list was on its way) is read again, and docked, kept or let go as it now stands: its copy in the history
    /// takes its state too, so that it never ends up neither docked nor shown.
    fn load_docked(self, id: Id) {
        spawn_local(async move {
            let mut waiting = match api::get::<Vec<Message>>(&format!("/api/channels/{id}/requests")).await {
                Ok(waiting) if self.current.get_untracked() == Some(id) => waiting,
                Ok(_) => return,
                Err(e) => return self.fail(e),
            };
            // (Decided here as the list was on its way: it waits no more.)
            waiting.retain(|w| self.decided_copy(w.id).is_none());
            let unlisted: Vec<Id> = self.conversation.docked.with_untracked(|docked| {
                docked
                    .iter()
                    .filter(|m| m.channel_id == id && !waiting.iter().any(|w| w.id == m.id))
                    .filter(|m| m.permission.as_ref().is_some_and(|p| p.state == "pending"))
                    .map(|m| m.id)
                    .collect()
            });
            for message in &waiting {
                self.refresh(message);
            }
            self.conversation.docked.update(|docked| {
                // (Cards of another conversation go; a card decided here and kept docked, as its place in the history
                // is not loaded, stays.)
                docked.retain(|m| m.channel_id == id);
                docked.retain(|m| !waiting.iter().any(|w| w.id == m.id));
                docked.extend(waiting);
                docked.sort_by_key(|m| m.created_at);
            });
            for card in unlisted {
                let read = api::get::<Message>(&format!("/api/messages/{card}")).await;
                if self.current.get_untracked() != Some(id) {
                    return;
                }
                match read {
                    Ok(message) => self.refresh(&message),
                    // (Gone, or no longer the person's to see: it leaves the dock.)
                    Err(e) if matches!(e.status, 403 | 404) => {
                        self.conversation.docked.update(|d| d.retain(|m| m.id != card));
                    }
                    // (Unanswered, the connection down again: the next reconnection reads it.)
                    Err(e) if e.unanswered() => {}
                    Err(e) => self.fail(e),
                }
            }
        });
    }

    /// Shows the conversation open around one of its messages: those loaded, if it is among them; else a page around
    /// it in place of what showed (none of the history between it and the latest is loaded), with the newer ones
    /// read on to as the person scrolls down (`load_newer`). The message comes into view, lit up.
    fn show_around(self, id: Id, at: Id) {
        if self.conversation.messages.with_untracked(|m| m.iter().any(|m| m.id == at)) {
            self.conversation.target.set(Some(at));
            return;
        }
        spawn_local(async move {
            match page_where((id, None), &format!("&around={at}")).await {
                Ok(messages) if self.current.get_untracked() == Some(id) => {
                    let half = PAGE / 2;
                    // (Placed by the moment it was posted, as the page is.)
                    let moment = messages.iter().find(|m| m.id == at).map(|m| m.created_at);
                    let before = messages.iter().filter(|m| moment.is_some_and(|t| m.created_at < t)).count();
                    let after = messages.iter().filter(|m| moment.is_some_and(|t| m.created_at > t)).count();
                    self.conversation.more_before.set(before >= half);
                    self.conversation.more_after.set(after >= half);
                    self.conversation.target.set(Some(at));
                    self.conversation.messages.set(messages);
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
        });
    }

    /// Follows a link to a message (`/?m=<id>`): its conversation opens on it, or its thread, beside it, on the
    /// reply; it comes into view, lit up, however far back it is. One that is gone, or in a conversation the person
    /// is not in, is said so.
    pub fn go_to_message(self, at: Id) {
        spawn_local(async move {
            let message = match api::get::<Message>(&format!("/api/messages/{at}")).await {
                Ok(message) => message,
                Err(_) => {
                    self.notice.set(Some(crate::i18n::tr("That message is gone, or in a conversation you are not in.").into()));
                    return;
                }
            };
            let channel = message.channel_id;
            self.pane.set(Pane::Chat);
            match message.thread_root {
                // A reply: its thread opens beside the conversation, on it.
                Some(root) => {
                    if self.current.get_untracked() != Some(channel) {
                        self.open_at(channel, Some(root));
                    } else {
                        self.screen.set(Screen::Chat);
                        self.show_around(channel, root);
                    }
                    self.thread.target.set(Some(at));
                    self.open_thread(root);
                }
                None if self.current.get_untracked() == Some(channel) => {
                    self.screen.set(Screen::Chat);
                    self.sidebar_open.set(false);
                    self.show_around(channel, at);
                }
                None => self.open_at(channel, Some(at)),
            }
        });
    }

    /// Back to the latest messages of the conversation open: its latest page in place of what showed, when it was shown
    /// from further back; else nothing to load (the list then glides to its end: `chat.rs`).
    pub fn back_to_latest(self) {
        let Some(id) = self.current.get_untracked() else { return };
        if !self.conversation.more_after.get_untracked() {
            return;
        }
        self.conversation.to_end.set(true);
        // (From now on, what arrives live joins what shows, and is kept once the latest page is in.)
        self.conversation.more_after.set(false);
        spawn_local(async move {
            match page((id, None), None).await {
                Ok(messages) if self.current.get_untracked() == Some(id) => {
                    self.conversation.more_before.set(messages.len() == PAGE);
                    self.conversation.target.set(None);
                    self.conversation.messages.update(|shown| *shown = latest_with_newer(messages, shown));
                }
                Ok(_) => {}
                Err(e) => {
                    // (What shows is still from further back: what follows it can be loaded again.)
                    if self.current.get_untracked() == Some(id) {
                        self.conversation.more_after.set(true);
                    }
                    self.fail(e)
                }
            }
        });
    }

    /// Loads the page of messages after the last one shown, when it is shown from further back (once at a time);
    /// once it reaches the latest, new messages join it again as they come.
    pub fn load_newer(self) {
        let last = self.conversation.messages.with_untracked(|m| m.last().map(|m| m.created_at));
        let (Some(id), Some(last)) = (self.current.get_untracked(), last) else {
            return;
        };
        if !self.conversation.more_after.get_untracked() || self.conversation.loading_newer.get_untracked() {
            return;
        }
        self.conversation.loading_newer.set(true);
        spawn_local(async move {
            match page_where((id, None), &format!("&after={last}")).await {
                Ok(newer) if self.current.get_untracked() == Some(id) => {
                    let caught_up = newer.len() < PAGE;
                    self.conversation.messages.update(|shown| *shown = merge(std::mem::take(shown), newer));
                    if caught_up {
                        self.conversation.more_after.set(false);
                        // (What came while the last page loaded.)
                        self.refresh_conversation(id);
                    }
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
            self.conversation.loading_newer.set(false);
        });
    }

    /// Loads the page of messages before the first one shown (once at a time).
    pub fn load_older(self) {
        let first = self.conversation.messages.with_untracked(|m| m.first().map(|m| m.created_at));
        let (Some(id), Some(first)) = (self.current.get_untracked(), first) else {
            return;
        };
        if self.conversation.loading_older.get_untracked() {
            return;
        }
        self.conversation.loading_older.set(true);
        spawn_local(async move {
            match page((id, None), Some(first)).await {
                Ok(older) if self.current.get_untracked() == Some(id) => {
                    self.conversation.more_before.set(older.len() == PAGE);
                    self.conversation.messages.update(|shown| *shown = merge(std::mem::take(shown), older));
                }
                Ok(_) => {}
                Err(e) => self.fail(e),
            }
            self.conversation.loading_older.set(false);
        });
    }

    /// Opens a thread of the conversation open (named by its first message, or by a reply in it) in the pane beside
    /// it, if that conversation is still the one open when it arrives: its messages, read as the conversation's are,
    /// a page at a time from the latest back to its first message (its pane shows it whole).
    pub fn open_thread(self, root: Id) {
        let Some(channel) = self.current.get_untracked() else { return };
        let asked = self.thread.asked.get_untracked().wrapping_add(1);
        self.thread.asked.set(asked);
        spawn_local(async move {
            let mut messages: Vec<Message> = Vec::new();
            loop {
                match page((channel, Some(root)), messages.first().map(|m| m.created_at)).await {
                    Ok(older) => {
                        let last = older.len() < PAGE;
                        messages = merge(older, messages);
                        if last {
                            break;
                        }
                    }
                    Err(e) => return self.fail(e),
                }
            }
            // (Its first message is the thread's.)
            if self.current.get_untracked() == Some(channel) && self.thread.asked.get_untracked() == asked {
                self.thread.show_thread(messages);
            }
        });
    }

    /// The panes: the conversation's, and the thread's beside it.
    fn panes(self) -> [Shown; 2] {
        [self.conversation, self.thread]
    }

    /// The panes that show a message now (the conversation's pane shows a thread's first message too).
    pub fn showing(self, message: &Message) -> Vec<Shown> {
        let Some(channel) = self.current.get_untracked() else { return Vec::new() };
        self.panes().into_iter().filter(|pane| pane.place(channel).is_some_and(|place| message.shown_in(place))).collect()
    }

    fn upsert_message(list: &mut Vec<Message>, message: &Message) {
        match list.iter_mut().find(|m| m.id == message.id) {
            Some(existing) => take_over(existing, message.clone()),
            None => {
                list.push(message.clone());
                list.sort_by_key(|m| m.created_at);
            }
        }
    }

    /// A request decided: each of its cards shown (the conversation, the thread open) shows it decided.
    pub fn card_decided(&self, request: &polybius_protocol::PermissionRequest) {
        for pane in self.panes() {
            pane.messages.update(|list| {
                for m in list.iter_mut().filter(|m| m.permission.as_ref().is_some_and(|p| p.id == request.id)) {
                    m.permission = Some(request.clone());
                }
            });
        }
        let decided = self.conversation.docked.with_untracked(|docked| {
            docked.iter().find(|m| m.permission.as_ref().is_some_and(|p| p.id == request.id)).cloned()
        });
        if let Some(mut message) = decided {
            message.permission = Some(request.clone());
            let id = message.id;
            self.conversation.dock(&message);
            // (Decided here, it goes back to its moment in the history: brought into view and lit up there, so that
            // it never seems gone from under the hand that decided it.)
            let placed = self.conversation.messages.with_untracked(|list| list.iter().any(|m| m.id == id))
                && !self.conversation.docked.with_untracked(|docked| docked.iter().any(|m| m.id == id));
            if placed {
                self.conversation.target.set(Some(id));
            }
        }
    }

    /// Updates a message wherever it is shown (the conversation, the thread open), if it is.
    fn refresh(&self, message: &Message) {
        // (A card read before its decision, which shows already, keeps it: `take_over`.)
        let mut message = message.clone();
        if waits(&message)
            && let Some(decided) = self.decided_copy(message.id)
        {
            message.permission = decided.permission;
        }
        for pane in self.panes() {
            pane.messages.update(|list| {
                if let Some(existing) = list.iter_mut().find(|m| m.id == message.id) {
                    take_over(existing, message.clone());
                }
            });
        }
        if self.current.get_untracked() == Some(message.channel_id) && message.thread_root.is_none() {
            self.conversation.dock(&message);
        }
    }

    /// A copy of a request's card shown decided, if one is (in the history of either pane, or kept docked).
    fn decided_copy(&self, id: Id) -> Option<Message> {
        let decided = |list: &Vec<Message>| list.iter().find(|m| m.id == id && m.permission.is_some() && !waits(m)).cloned();
        self.panes()
            .into_iter()
            .find_map(|pane| pane.messages.with_untracked(decided))
            .or_else(|| self.conversation.docked.with_untracked(decided))
    }

    /// The draft for a conversation (and thread), as it is now.
    pub fn draft(&self, key: DraftKey) -> Draft {
        self.drafts.with_untracked(|d| d.get(&key).cloned().unwrap_or_default())
    }

    /// Changes the draft for a conversation (and thread); an empty draft is forgotten. This device keeps a copy (for a
    /// reload), and the server hears of it (it keeps it, and shows it live to the others there).
    pub fn update_draft(&self, key: DraftKey, change: impl FnOnce(&mut Draft)) {
        let mut now = Draft::default();
        self.drafts.update(|drafts| {
            let draft = drafts.entry(key).or_default();
            change(draft);
            now = draft.clone();
            if draft.is_empty() {
                drafts.remove(&key);
            }
        });
        crate::keep::save(key, &now);
        let (body, files) = now.uploaded();
        crate::drafts::changed(key, &body, &files);
    }

    /// Takes in an event from the server.
    pub fn apply(&self, event: Event) {
        // What is unread for the person: someone else's message, the person's own mark (from this device or another).
        if crate::reads::Standing::moved_by(&event)
            && let Some(me) = self.me_id()
        {
            let handle = self.me.with_untracked(|me| me.as_ref().map(|u| u.username.clone()).unwrap_or_default());
            let channel = match &event {
                Event::MessagePosted { message, .. } => Some(message.channel_id),
                _ => None,
            };
            let direct = channel.and_then(|id| self.channel(id)).is_some_and(|c| c.kind == ChannelKind::Direct);
            let mut ask_again = false;
            self.standing.update(|s| ask_again = s.hear(me, &handle, direct, &event));
            if ask_again {
                crate::reads::ask_standing(*self);
            }
        }
        crate::tickets::heard(*self, &event);
        match event {
            Event::MessagePosted { message, root } => {
                // Its agent answering in a place takes the place's error bar away.
                let place = (message.channel_id, message.thread_root);
                // (One's own message seen arriving: the sending keys kept there are done with.)
                if self.is_me(message.author_id) {
                    crate::composer::forget_send_keys(place);
                }
                if !message.by_polybius
                    && self.faults.with_untracked(|f| {
                        f.iter().any(|f| (f.channel_id, f.thread_root) == place && f.agent_id == message.author_id)
                    })
                {
                    self.faults.update(|f| f.retain(|f| (f.channel_id, f.thread_root) != place));
                }
                let here = self.current.get_untracked() == Some(message.channel_id);
                // A comment on a line: the pull request shown places its comments again.
                if message.anchor.is_some() && here {
                    self.comments_version.update(|v| *v += 1);
                }
                match &root {
                    // (A reply comes with its thread's first message, whose count of replies changed.)
                    Some(root) => self.refresh(root),
                    // A push, or a new pull request: what shows the repository is read again.
                    None if here && (message.push.is_some() || message.pull.is_some()) => self.code_version.update(|v| *v += 1),
                    None => {}
                }
                // It comes into each pane that shows its place.
                for pane in self.showing(&message) {
                    // (Shown from further back, a conversation is read on to its latest: it joins it then.)
                    if !pane.in_thread && pane.more_after.get_untracked() {
                        continue;
                    }
                    pane.messages.update(|list| Self::upsert_message(list, &message));
                }
                if here && message.thread_root.is_none() {
                    self.conversation.dock(&message);
                }
            }
            Event::MessageEdited(message) => {
                if message.anchor.is_some() && self.current.get_untracked() == Some(message.channel_id) {
                    self.comments_version.update(|v| *v += 1);
                }
                // A pull request changed (reviewed, merged, closed): what shows it is read again.
                if message.pull.is_some() && self.current.get_untracked() == Some(message.channel_id) {
                    self.code_version.update(|v| *v += 1);
                }
                self.refresh(&message);
            }
            Event::MessageDeleted { id, root, channel_id } => {
                // A voice message of it playing stops at once.
                let mut gone: Vec<Id> = Vec::new();
                for pane in self.panes() {
                    pane.messages.with_untracked(|list| {
                        gone.extend(list.iter().filter(|m| m.id == id).flat_map(|m| m.attachments.iter().map(|a| a.id)));
                    });
                }
                crate::player::message_gone(channel_id, &gone);
                // (A thread's first message deleted takes its thread with it.)
                if self.thread.root.get_untracked() == Some(id) {
                    self.thread.close();
                }
                for pane in self.panes() {
                    pane.messages.update(|list| list.retain(|m| m.id != id));
                }
                self.conversation.docked.update(|docked| docked.retain(|m| m.id != id));
                if let Some(root) = root {
                    // A reply gone from a pull request's thread may have been a comment on a line.
                    if root.pull.is_some() {
                        self.comments_version.update(|v| *v += 1);
                    }
                    self.refresh(&root);
                }
            }
            Event::ChannelUpdated(channel) => {
                if self.current.get_untracked() == Some(channel.id) {
                    // A repository removed while it is open: back to the messages.
                    if channel.repository.is_none() {
                        self.files_repo.set(false);
                    }
                    // Another repository (removed, then added): it opens at its top, on its default branch.
                    let before = self.channel(channel.id).and_then(|c| c.repository);
                    if before != channel.repository {
                        self.code.set(CodeView::Files { path: String::new() });
                        self.code_rev.set(None);
                    }
                }
                // A channel with a repository listed again (brought back, or joined again) brings back the files pinned
                // or opened there that were kept (see `ChannelLeft`).
                let listed_again = channel.repository.is_some() && self.channel(channel.id).is_none();
                let order = self.channel_order.get_clone_untracked();
                self.channels.update(|list| {
                    match list.iter_mut().find(|c| c.id == channel.id) {
                        Some(existing) => *existing = channel,
                        None => list.push(channel),
                    }
                    arrange(list, &order);
                });
                if listed_again {
                    crate::user_files::load(*self);
                }
            }
            Event::ChannelLeft { channel_id } => {
                self.channels.update(|list| list.retain(|c| c.id != channel_id));
                self.shared_drafts.update(|all| all.retain(|d| d.channel_id != channel_id));
                // Its files leave the Files lists, left, archived or deleted alike. (The server forgets them for whoever
                // left, and for everyone as the channel is deleted; an archived channel keeps them, for when it comes
                // back.)
                self.user_files.update(|files| {
                    files.pinned.retain(|f| f.channel_id != channel_id);
                    files.recent.retain(|f| f.channel_id != channel_id);
                });
                if self.current.get_untracked() == Some(channel_id) {
                    self.current.set(None);
                    self.conversation.close();
                    self.reads.set(Vec::new());
                    self.thread.close();
                    let next = self.channels.with_untracked(|cs| cs.first().map(|c| c.id));
                    if let Some(next) = next {
                        self.open(next);
                    }
                }
            }
            Event::FolderChanged { channel_id, path, content: false } => self.folder_changed.set(Some((channel_id, path))),
            Event::FolderChanged { channel_id, path, content: true } => self.note_saved.set(Some((channel_id, path))),
            Event::UserJoined(user) | Event::UserUpdated(user) => {
                if self.is_me(user.id) {
                    self.me.set(Some(user.clone()));
                }
                // Renamed: the messages shown mention them by their new handle (as they read once loaded again).
                let before = self.users.with_untracked(|all| all.iter().find(|u| u.id == user.id).map(|u| u.username.clone()));
                if let Some(old) = before.filter(|old| *old != user.username) {
                    let old = old.to_lowercase();
                    for shown in [self.conversation.messages, self.thread.messages] {
                        if shown.with_untracked(|all| all.iter().any(|m| m.body.to_lowercase().contains(&format!("@{old}")))) {
                            shown.update(|all| {
                                for m in all.iter_mut() {
                                    m.body = polybius_protocol::handles::renamed(&m.body, &old, &user.username);
                                }
                            });
                        }
                    }
                }
                self.users.update(|list| match list.iter_mut().find(|u| u.id == user.id) {
                    Some(existing) => *existing = user,
                    None => list.push(user),
                });
            }
            // (Whether an agent thinks comes with its status, for everyone, and never shows in a conversation.)
            Event::Thinking { .. } => {}
            Event::AgentJobEnded { id } => {
                self.jobs.update(|jobs| jobs.retain(|j| j.id != id));
            }
            Event::AgentJob(job) => {
                self.jobs.update(|jobs| match jobs.iter_mut().find(|j| j.id == job.id) {
                    Some(known) => *known = job,
                    None => jobs.push(job),
                });
            }
            Event::SpaceUpdated(space) => self.space.set(space),
            Event::PartyStatus(status) => self.statuses.update(|all| {
                all.insert(status.user_id, status);
            }),
            Event::Activity { activity, active } => self.activities.update(|all| {
                all.retain(|a| *a != activity);
                if active {
                    all.push(activity);
                }
            }),
            Event::Draft(draft) => {
                // (The person's own, written on another device of theirs: their box here shows it.)
                if self.is_me(draft.user_id) {
                    crate::drafts::take_own(*self, &draft);
                } else {
                    self.shared_drafts.update(|all| {
                        let same = |d: &SharedDraft| {
                            (d.user_id, d.channel_id, d.thread_root) == (draft.user_id, draft.channel_id, draft.thread_root)
                        };
                        match all.iter_mut().find(|d| same(d)) {
                            Some(known) => *known = draft,
                            None => all.push(draft),
                        }
                    });
                }
            }
            Event::DraftStale { channel_id, thread_root, draft } => {
                crate::drafts::take_stale(*self, (channel_id, thread_root), draft.as_ref());
            }
            Event::DraftTaken { channel_id, thread_root, revision } => crate::drafts::taken((channel_id, thread_root), revision),
            Event::OpenFolders { conversation, opened } => crate::open_folders::take(*self, conversation, &opened),
            Event::DraftEnded { user_id, channel_id, thread_root, .. } => {
                if self.is_me(user_id) {
                    crate::drafts::take_own_ended(*self, (channel_id, thread_root));
                }
                self.shared_drafts.update(|all| {
                    all.retain(|d| (d.user_id, d.channel_id, d.thread_root) != (user_id, channel_id, thread_root));
                });
            }
            Event::Read(mark) => {
                if self.current.get_untracked() == Some(mark.channel_id) {
                    self.reads.update(|known| crate::reads::take(known, mark));
                }
            }
            Event::ArchivedChanged => self.archived_version.update(|v| *v += 1),
            Event::TerminalsChanged => self.terminals_version.update(|v| *v = v.wrapping_add(1)),
            // (Heard above, by `tickets::heard`.)
            Event::TicketsChanged { .. } => {}
            Event::BrowserTabsChanged { agent } => crate::browser_tabs::changed(*self, agent),
            Event::CallChanged(call) => crate::calls::changed(*self, call),
            Event::CallEnded { channel_id } => crate::calls::ended(*self, channel_id),
            Event::CallJoined { channel_id, leg, others } => crate::calls::joined(*self, channel_id, leg, &others),
            Event::CallRelay { channel_id, from, data } => crate::calls::relayed(*self, channel_id, from, &data),
            Event::UpdateAvailable { available } => self.update_available.set(available),
            Event::Fault(fault) => self.faults.update(|f| {
                f.retain(|o| (o.channel_id, o.thread_root) != (fault.channel_id, fault.thread_root));
                f.push(fault);
            }),
            Event::FaultCleared { channel_id, thread_root } => {
                self.faults.update(|f| f.retain(|o| (o.channel_id, o.thread_root) != (channel_id, thread_root)));
            }
            Event::UpdateUnderWay => self.updates_started.set(self.updates_started.get_untracked().wrapping_add(1)),
            Event::SuggestionsChanged(suggestions) => self.suggestions_off.set(suggestions.off_for_me),
            Event::SearchHistory(past) => self.set_search_history(past),
            Event::UserFiles(files) => crate::user_files::take(*self, files),
            Event::PowersChanged(powers) => {
                self.powers.set(powers);
                self.load_admins();
                self.load_terminal();
            }
            Event::AdminsChanged(ids) => {
                if self.powers.get_untracked().admin {
                    self.admins.set(ids);
                }
            }
            Event::ChannelOrder(ChannelOrder { order }) => {
                // While the admin's own changes are on their way, the server's word waits for the last of them (an
                // order from before them would show a moment, then go).
                if REORDERS.get() > 0 {
                    HEARD_ORDER.set(Some(order));
                } else {
                    self.set_channel_order(order);
                }
            }
            Event::DevicesChanged { user_id } => {
                self.devices_changed.update(|(who, n)| (*who, *n) = (Some(user_id), n.wrapping_add(1)))
            }
            Event::WorkspacesChanged(list) => {
                // The workspace this page shows, renamed: its slug follows its name, and so does the page's address.
                if let Some(here) = crate::api::workspace() {
                    let id = self.workspaces.with_untracked(|known| known.iter().find(|w| w.slug == here).map(|w| w.id));
                    if let Some(renamed) = id.and_then(|id| list.iter().find(|w| w.id == id)).filter(|w| w.slug != here) {
                        crate::api::set_workspace(&renamed.slug);
                    }
                }
                self.workspaces.set(list)
            }
        }
    }

    /// Puts one's channels in `order`; the entries that move in the sidebar slide to their new places.
    fn set_channel_order(&self, order: Vec<Id>) {
        if self.channel_order.with_untracked(|known| *known == order) {
            return;
        }
        crate::ui::before_reorder();
        self.channels.update(|list| arrange(list, &order));
        self.channel_order.set(order);
    }

    /// The admin puts the channels in a new order, for everyone: shown at once, then sent; what the server refuses
    /// goes back as it was.
    pub fn reorder_channels(&self, order: Vec<Id>) {
        let before = self.channel_order.get_clone_untracked();
        if before == order {
            return;
        }
        self.set_channel_order(order.clone());
        REORDERS.set(REORDERS.get() + 1);
        let store = *self;
        spawn_local(async move {
            let sent = api::put::<ChannelOrder>("/api/channels/order", &ChannelOrder { order }).await;
            REORDERS.set(REORDERS.get().saturating_sub(1));
            let last = REORDERS.get() == 0;
            let heard = if last { HEARD_ORDER.take() } else { None };
            match sent {
                Ok(ChannelOrder { order }) if last => store.set_channel_order(heard.unwrap_or(order)),
                Ok(_) => {}
                Err(e) => {
                    if last {
                        store.set_channel_order(heard.unwrap_or(before));
                    }
                    store.fail(e);
                }
            }
        });
    }

    /// One's channels in the order the sidebar shows them.
    pub fn channel_ids(&self) -> Vec<Id> {
        self.channels.with(|cs| cs.iter().filter(|c| c.kind == ChannelKind::Channel).map(|c| c.id).collect())
    }
}

/// Puts the conversations in their order: the direct ones first, then the channels in `order`, a channel it misses at
/// the end; those the order does not part stay as the list had them (as the server listed them, then as they came).
fn arrange(list: &mut [Channel], order: &[Id]) {
    let place: HashMap<Id, usize> = order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    list.sort_by_key(|c| (c.kind == ChannelKind::Channel, place.get(&c.id).copied().unwrap_or(usize::MAX)));
}

#[cfg(test)]
mod tests {
    use polybius_protocol::AttachmentKind;

    use super::*;
    use polybius_protocol::testing::{c, f, u};

    fn file(n: i64) -> DraftFile {
        DraftFile::Uploaded(Attachment {
            id: f(n),
            name: format!("{n}.txt"),
            mime: "text/plain".into(),
            size: 1,
            kind: AttachmentKind::File,
            duration_ms: None,
            transcript: None,
        })
    }

    fn uploading(key: &str) -> DraftFile {
        DraftFile::Uploading(Upload { key: key.into(), name: "a.pdf".into(), mime: String::new(), size: 1, voice_ms: None, live: None })
    }

    fn ids(files: &[Attachment]) -> Vec<Id> {
        files.iter().map(|a| a.id).collect()
    }

    fn conversation(n: i64, kind: ChannelKind) -> Channel {
        Channel {
            id: c(n),
            kind,
            name: format!("c{n}"),
            display_name: String::new(),
            topic: String::new(),
            members: Vec::new(),
            icon: None,
            created_by: u(1),
            repository: None,
            leads: Vec::new(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        }
    }

    /// A request's card, waiting or decided, as the server sends it.
    fn card(state: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": "qcard0000001",
            "channel_id": "chan00000001",
            "author_id": "user00000001",
            "thread_root": null,
            "body": "",
            "created_at": 1,
            "edited_at": null,
            "reply_count": 0,
            "attachments": [],
            "permission": {
                "id": "qcard0000001", "tool": "ask", "action": "Which?", "summary": "", "deciders": "people",
                "state": state, "decided_by": null, "decided_at": null, "replaced_by": null,
                "replaced_by_clashed": false, "replaces_waiting": false, "replaced_clashed": false,
                "kind": "questions", "targets": [], "questions": [], "may_decide": false,
            },
        }))
        .expect("a card")
    }

    #[test]
    fn a_cards_state_only_moves_on_from_waiting() {
        let state = |list: &[Message]| list[0].permission.as_ref().map(|p| p.state.clone());
        // A page read before the decision leaves the decision shown; a newer state comes in.
        let shown = merge(vec![card("answered")], [card("pending")]);
        assert_eq!(state(&shown).as_deref(), Some("answered"));
        let shown = merge(vec![card("pending")], [card("answered")]);
        assert_eq!(state(&shown).as_deref(), Some("answered"));
        let mut list = vec![card("allowed")];
        Store::upsert_message(&mut list, &card("pending"));
        assert_eq!(state(&list).as_deref(), Some("allowed"));
    }

    #[test]
    fn channels_follow_the_admins_order_after_the_direct_conversations() {
        let mut list = vec![
            conversation(5, ChannelKind::Channel),
            conversation(9, ChannelKind::Direct),
            conversation(2, ChannelKind::Channel),
            conversation(7, ChannelKind::Channel),
            conversation(3, ChannelKind::Direct),
            conversation(8, ChannelKind::Channel),
        ];
        // 8 is not in the order yet (just joined): it goes at the end. The direct ones stay as they were listed.
        arrange(&mut list, &[c(7), c(2), c(5)]);
        assert_eq!(list.iter().map(|c| c.id).collect::<Vec<_>>(), [c(9), c(3), c(7), c(2), c(5), c(8)]);
    }

    #[test]
    fn the_server_keeps_the_uploaded_files_in_their_places() {
        let draft = Draft { text: "a\u{FFFC}b\u{FFFC}c\u{FFFC}".into(), files: vec![file(1), uploading("u1"), file(3)] };
        let (text, files) = draft.uploaded();
        assert_eq!(text, "a\u{FFFC}bc\u{FFFC}");
        assert_eq!(ids(&files), vec![f(1), f(3)]);
        // A draft written before files sat in the text: their places at the end.
        let old = Draft { text: "Hi".into(), files: vec![file(4)] };
        assert_eq!(old.uploaded().0, "Hi\u{FFFC}");
    }

    #[test]
    fn an_upload_settles_in_its_place() {
        let mut draft = Draft { text: "a\u{FFFC}b\u{FFFC}c".into(), files: vec![uploading("u1"), uploading("u2")] };
        let Some(DraftFile::Uploaded(done)) = Some(file(9)) else { unreachable!() };
        draft.settle("u2", Some(done));
        assert_eq!(draft.files[1], file(9));
        // Given up on: gone, with its place.
        draft.settle("u1", None);
        assert_eq!(draft.text, "ab\u{FFFC}c");
        assert_eq!(draft.files, vec![file(9)]);
        // Taken out of the message box meanwhile: nothing changes.
        draft.settle("u3", None);
        assert_eq!(draft.text, "ab\u{FFFC}c");
        assert_eq!(draft.uploads().count(), 0);
    }
}
