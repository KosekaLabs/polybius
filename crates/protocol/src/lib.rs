//! The types the Polybius server and its clients exchange, shared so both sides agree on them at compile time.

use serde::{Deserialize, Serialize};

pub mod access;
pub mod handles;
pub mod id;
pub mod marks;
pub mod memory;
pub mod mirror;
pub mod monitor;
pub mod place;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod titles;
pub mod words;

pub use access::{Powers, Role};
pub use id::{Id, Kind, Named, NotAnId};
pub use place::{Place, follows_thread, listing_order, mentions, shows};

/// What `GET /api/health` answers: the server is up, and which build it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// The server's crate version (the Phased Versioning release is the git tag it was built from).
    pub version: String,
}

/// The interface's colour themes. `Mono` (black on white, or white on black) is the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Mono,
    Clay,
    Honey,
    Sage,
    Tide,
    Heather,
    Rose,
}

impl Theme {
    /// Every theme, in the order the settings show them: Mono, then the others around the colour wheel.
    pub const ALL: [Theme; 7] = [Theme::Mono, Theme::Clay, Theme::Honey, Theme::Sage, Theme::Tide, Theme::Heather, Theme::Rose];

    /// The name used in the `data-theme` attribute and in the settings.
    pub fn id(self) -> &'static str {
        match self {
            Theme::Mono => "mono",
            Theme::Clay => "clay",
            Theme::Honey => "honey",
            Theme::Sage => "sage",
            Theme::Tide => "tide",
            Theme::Heather => "heather",
            Theme::Rose => "rose",
        }
    }

    /// Its name, as people read it (Sage reads Moss, and Tide Lagoon: renamed, their ids kept).
    pub fn name(self) -> &'static str {
        match self {
            Theme::Mono => "Mono",
            Theme::Clay => "Clay",
            Theme::Honey => "Honey",
            Theme::Sage => "Moss",
            Theme::Tide => "Lagoon",
            Theme::Heather => "Heather",
            Theme::Rose => "Rose",
        }
    }

    /// The theme of a name, as `id` gives it.
    pub fn of_id(id: &str) -> Option<Theme> {
        Theme::ALL.into_iter().find(|t| t.id() == id)
    }
}

/// The harnesses Polybius runs its agents through: Claude Code, with a Claude subscription; Polybius's own, with a model
/// of an API; OpenAI's Codex, with a ChatGPT account, and Google's Antigravity, with a Google account, both driven
/// through the server's bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HarnessKind {
    ClaudeCode,
    Polybius,
    Codex,
    Antigravity,
}

impl HarnessKind {
    /// Every harness, in the order the settings list them.
    pub const ALL: [HarnessKind; 4] =
        [HarnessKind::Polybius, HarnessKind::ClaudeCode, HarnessKind::Codex, HarnessKind::Antigravity];

    /// How the setting keeps it.
    pub fn id(self) -> &'static str {
        match self {
            HarnessKind::ClaudeCode => "claude-code",
            HarnessKind::Polybius => "polybius",
            HarnessKind::Codex => "codex",
            HarnessKind::Antigravity => "antigravity",
        }
    }

    /// Its name, as people read it.
    pub fn name(self) -> &'static str {
        match self {
            HarnessKind::ClaudeCode => "Claude Code",
            HarnessKind::Polybius => "Polybius",
            HarnessKind::Codex => "Codex",
            HarnessKind::Antigravity => "Antigravity",
        }
    }

    /// The account it is signed in to, as people read it (none for Polybius's own, which works with a provider's key).
    pub fn account(self) -> Option<&'static str> {
        match self {
            HarnessKind::ClaudeCode => Some("Claude"),
            HarnessKind::Polybius => None,
            HarnessKind::Codex => Some("ChatGPT"),
            HarnessKind::Antigravity => Some("Google"),
        }
    }

    /// The harness kept as `id`, if it is one.
    pub fn of(id: &str) -> Option<HarnessKind> {
        HarnessKind::ALL.into_iter().find(|kind| kind.id() == id.trim())
    }
}

/// Whether a theme is shown light, dark, or as the system says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

impl Mode {
    /// Its name, as kept: `system`, `light`, `dark`.
    pub fn id(self) -> &'static str {
        match self {
            Mode::System => "system",
            Mode::Light => "light",
            Mode::Dark => "dark",
        }
    }

    /// The mode of a name, as `id` gives it (`System` for any other).
    pub fn of_id(id: &str) -> Mode {
        match id {
            "light" => Mode::Light,
            "dark" => Mode::Dark,
            _ => Mode::System,
        }
    }
}

/// A moment, in milliseconds since the Unix epoch (UTC).
pub type Timestamp = i64;

/// A member of the workspace, as everyone else sees them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: Id,
    /// The handle used in mentions, lowercase, unique in the workspace.
    pub username: String,
    /// The name shown beside messages.
    pub display_name: String,
    /// Their role in the workspace: a head, a member or an agent (`access::workspace_role` reads it). A channel's
    /// leads are the channel's to say (`Channel::leads`). Powers are no role: each person is told their own
    /// (`Workspace::powers`).
    #[serde(default)]
    pub role: Role,
    /// An agent (Claude), not a person: it answers when mentioned, and in direct messages.
    #[serde(default)]
    pub is_agent: bool,
    /// The version of their profile picture (shown from `GET /api/users/{id}/avatar?v={version}`), or none.
    #[serde(default)]
    pub avatar: Option<i64>,
    /// Whether they may update Polybius (and roll it back): an admin always, anyone else once an admin lets them.
    #[serde(default)]
    pub may_update: bool,
    /// The GitHub account they linked, by its login, if they did: their commits, and those made at their request,
    /// show as theirs there.
    #[serde(default)]
    pub github_login: Option<String>,
    /// That account's number on GitHub, which the address of their commits carries.
    #[serde(default)]
    pub github_id: Option<i64>,
    /// A few words about them, shown on their profile (empty for none).
    #[serde(default)]
    pub bio: String,
    /// An agent a head removed from the workspace: no longer a party (not listed, not mentioned, never asked), kept only
    /// so its messages still show who wrote them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// What `GET /api/session` answers: who is signed in (as the workspace asked knows them), the powers they hold, and the
/// workspaces they are in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    #[serde(flatten)]
    pub me: User,
    #[serde(default)]
    pub powers: Powers,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

/// One of the workspaces a person is in, as the switcher shows it: its slug (in its addresses, `?w=<slug>`, and the
/// API's, `/api/w/<slug>/…`), its name and picture, their role there, and whether anything there is unread for them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub id: Id,
    pub slug: String,
    pub name: String,
    /// The version of its icon (`GET /api/w/<slug>/space/icon?v=`), or none for Polybius's own.
    #[serde(default)]
    pub icon: Option<i64>,
    pub role: Role,
    #[serde(default)]
    pub unread: bool,
}

/// What `POST /api/workspaces` takes (an admin): a new workspace's name (its slug, in its address, follows it). Whoever
/// makes it is its first head.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewWorkspace {
    pub name: String,
}

/// What `GET /api/invites/{token}` answers, to anyone holding the invite: the workspace it is to, and whether it can
/// still be used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteInfo {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<i64>,
    pub valid: bool,
}

/// What `POST /api/invites/accept` takes: someone signed in joins the workspace an invite is to.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcceptInvite {
    pub invite: String,
}

/// Whether a party is here, by one rule for people and agents alike. A party is connected while a Polybius page of theirs
/// is open (a person), or while a turn of its runs or a subagent of its does (an agent). Connected, they are `online`
/// while active in the last five minutes (a person using the page; an agent while its own turn runs, and for five
/// minutes after it), else `idle`; not connected, `offline`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Presence {
    Online,
    Idle,
    #[default]
    Offline,
}

/// The kind of a device: a phone (a tablet counts as one), a laptop or a desktop computer, in the order they show. A
/// page guesses its kind as it connects (a computer is taken for a laptop: a browser cannot tell the two apart), and its
/// person may set it in the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Phone,
    #[default]
    Laptop,
    Desktop,
}

impl Device {
    /// Every kind, in the order they show: a phone, a laptop, a desktop.
    pub const ALL: [Device; 3] = [Device::Phone, Device::Laptop, Device::Desktop];

    /// The kind's name, as a client says it and the server keeps it.
    pub fn as_str(self) -> &'static str {
        match self {
            Device::Phone => "phone",
            Device::Laptop => "laptop",
            Device::Desktop => "desktop",
        }
    }

    /// The kind a client says it is on: a laptop, unless it says `phone` or `desktop`.
    pub fn named(name: Option<&str>) -> Self {
        match name {
            Some("phone") => Device::Phone,
            Some("desktop") => Device::Desktop,
            _ => Device::Laptop,
        }
    }

    /// The kind in a word, for a label: `Phone`, `Laptop`, `Desktop`.
    pub fn label(self) -> &'static str {
        match self {
            Device::Phone => "Phone",
            Device::Laptop => "Laptop",
            Device::Desktop => "Desktop",
        }
    }
}

/// The device a message was sent from, as it was known then: its kind and its name. None for an agent's, and for
/// messages from before it was kept or from a page that named none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFrom {
    pub kind: Device,
    #[serde(default)]
    pub name: String,
}

/// The header a page names its device in (its browser's id for it, see the server's `devices`), on every request.
pub const DEVICE_HEADER: &str = "x-polybius-device";

/// A message's sending key, made by the page that sends it (`POST /api/channels/{id}/messages`): sent again with the
/// same key (its answer lost, say), the message is not posted twice; the server answers the one it posted. Up to 64
/// letters, digits, `-` and `_`.
pub const SEND_KEY_HEADER: &str = "x-polybius-send-key";

/// A device a person is on, as their status tells it: its kind and its name (empty for a page that named none).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OnDevice {
    pub kind: Device,
    #[serde(default)]
    pub name: String,
}

/// The longest name a device may have, in characters.
pub const MAX_DEVICE_NAME: usize = 40;

/// A device's name as it is kept, or what is wrong with it: trimmed, one line, `MAX_DEVICE_NAME` characters at most, and
/// not empty.
pub fn clean_device_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("A device needs a name.");
    }
    if name.chars().count() > MAX_DEVICE_NAME {
        return Err("A device's name is 40 characters at most.");
    }
    if name.chars().any(char::is_control) {
        return Err("A device's name holds no control characters.");
    }
    Ok(name)
}

/// How a device shows Polybius: the theme and the mode chosen there, and whether it shows dark now (the mode, or the
/// system's, for `System`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Appearance {
    pub theme: Theme,
    pub mode: Mode,
    #[serde(default)]
    pub dark: bool,
}

/// What a client says over its live connection when its appearance changes (`{"appearance": {...}}`): the theme or the
/// mode chosen on its device, or the system switching between light and dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppearanceSignal {
    pub appearance: Appearance,
}

/// A device of a person's, as Polybius knows it (`GET /api/parties/{id}/devices`): each browser they use it in keeps an
/// id of its own and says, as it connects, its kind, a name guessed for it and how it shows Polybius. A browser new to
/// Polybius that looks like one of the person's devices (Safari and the home-screen app on one phone) is taken as that
/// device. The person renames it, sets its kind, merges it into another, splits a browser off it or forgets it in the
/// settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDevice {
    pub id: Id,
    pub name: String,
    pub kind: Device,
    pub appearance: Appearance,
    pub first_seen: Timestamp,
    /// When its person last used it (while it is in use, about now).
    pub last_active: Timestamp,
    /// Whether it is open now: online while used in the last five minutes, idle while open but untouched, else
    /// offline.
    pub presence: Presence,
    /// The id the browser keeps, told only to the device's person (so a page knows which is itself).
    #[serde(default)]
    pub key: Option<String>,
    /// The browsers it is known by, each with the id it keeps, the one used last first: told only to the device's
    /// person (empty for anyone else).
    #[serde(default)]
    pub browsers: Vec<DeviceBrowser>,
}

/// One of the browsers a device of one's own is known by: the id it keeps, which browser it is, when it was first seen
/// and when it last connected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceBrowser {
    pub key: String,
    /// Which browser: `safari`, `chrome`, `firefox`, `edge`, `opera`, `samsung`, `app` (Polybius added to the home
    /// screen), or empty when it could not be told.
    pub browser: String,
    pub first_seen: Timestamp,
    pub last_seen: Timestamp,
}

/// What `POST /api/me/devices/{id}/merge` takes: the device of one's own it becomes one with (its name and kind stay).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergeDevice {
    pub into: Id,
}

/// What `POST /api/me/devices/{id}/split` takes: the id of the browser that becomes a device of its own again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SplitDevice {
    pub key: String,
}

/// What `PATCH /api/me/devices/{id}` takes: a device's new name, or kind, each changed only if given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditDevice {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<Device>,
}

/// What a person is doing in a conversation: writing a message, recording a voice message, or sending a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    Typing,
    Attaching,
    Recording,
}

/// For whom someone writes, records or attaches a file, as the one looking may know it: them, in their direct
/// conversation (`you`); an agent, in a direct conversation with it (`agent`); for an agent writing, another agent
/// (`agents`); another person, in a direct conversation with them (`others`); or a channel (`channel`). Where they do it
/// in several places at once, the first of these wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WritingTo {
    Channel,
    Others,
    Agents,
    Agent,
    You,
}

/// The kind of tool use of its own an agent has under way, in one word beside its name (`Reading…`), whatever harness
/// it works through: reading (a file, or a workspace tool that looks something up), editing a file, executing a command,
/// searching (files, or its tools), browsing the web, delegating to a subagent, planning, remembering (its memory
/// tools), writing a message (its tools that write one), compacting (its harness replacing its context's older part by a summary, to go on in less
/// room), or anything else, working. Between its turns, a job of its running in the background shows
/// too: building (a build, a check or a test suite) or running (any other command). A kind an older client does not
/// know reads as working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolUse {
    Reading,
    Editing,
    Executing,
    Searching,
    Browsing,
    Delegating,
    Planning,
    Remembering,
    Memorizing,
    Writing,
    Compacting,
    Building,
    Running,
    #[default]
    #[serde(other)]
    Working,
}

impl ToolUse {
    /// The kind in a word, as the protocol says it (`reading`).
    pub fn as_str(self) -> &'static str {
        match self {
            ToolUse::Reading => "reading",
            ToolUse::Editing => "editing",
            ToolUse::Executing => "executing",
            ToolUse::Searching => "searching",
            ToolUse::Browsing => "browsing",
            ToolUse::Delegating => "delegating",
            ToolUse::Planning => "planning",
            ToolUse::Remembering => "remembering",
            ToolUse::Memorizing => "memorizing",
            ToolUse::Writing => "writing",
            ToolUse::Compacting => "compacting",
            ToolUse::Building => "building",
            ToolUse::Running => "running",
            ToolUse::Working => "working",
        }
    }
}

/// A party as everyone sees them, wherever they are: whether they are here (and when they were last online, since when
/// they are idle, and on which devices), what they are doing now (never where), and for an agent, whether a turn
/// of its runs, whether a tool use of its own is under way in it (and of which kind), and how many of its subagents
/// run. The server tells each one looking to whom the party writes, in its own terms (`writing_to`), and nothing more
/// of where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyStatus {
    pub user_id: Id,
    pub presence: Presence,
    /// The last time they were online, once they have been: when they were last active, by one rule for all (a
    /// person's last use of Polybius before they left; an agent's last turn ending, or the last thing it wrote or
    /// recorded lapsing, whichever came later).
    #[serde(default)]
    pub last_online: Option<Timestamp>,
    /// While they are idle, when they were last active: how long they have been idle counts from it.
    #[serde(default)]
    pub last_active: Option<Timestamp>,
    #[serde(default)]
    pub activity: Option<Activity>,
    /// While they write, record or attach a file, for whom, in the terms of the one this status is sent to.
    #[serde(default)]
    pub writing_to: Option<WritingTo>,
    #[serde(default)]
    pub thinking: bool,
    /// An agent asked that waits for a place among the agents at work (as many are at work as the server's settings
    /// allow): shown waiting, never thinking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// While a tool use of its own is under way in its turn, the kind of the latest begun.
    #[serde(default)]
    pub tool: Option<ToolUse>,
    #[serde(default)]
    pub subagents: u32,
    /// The devices a person is on (none for an agent, nor while offline): while they are online, those used in the
    /// last five minutes; while they are idle, those open. Each device once, by kind (a phone, a laptop, a desktop)
    /// then name.
    #[serde(default)]
    pub on: Vec<OnDevice>,
    /// An agent offline (no turn nor subagent of its running) that is set up and ready to work (signed in, able to
    /// run): shown available, its own quiet mark, rather than as gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ready: bool,
    /// Offline here, but connected in another workspace of the server: shown elsewhere, never what they do there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elsewhere: bool,
}

impl PartyStatus {
    /// `user_id`'s status as nothing is known of them yet: offline, doing nothing.
    pub fn of(user_id: Id) -> PartyStatus {
        PartyStatus {
            user_id,
            presence: Presence::default(),
            last_online: None,
            last_active: None,
            activity: None,
            writing_to: None,
            thinking: false,
            queued: false,
            tool: None,
            subagents: 0,
            on: Vec::new(),
            ready: false,
            elsewhere: false,
        }
    }
}

/// What a person is doing in a conversation (or a thread in it), as the others there see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaceActivity {
    pub channel_id: Id,
    pub thread_root: Option<Id>,
    pub user_id: Id,
    pub activity: Activity,
}

/// What a client says over its live connection when its person starts or stops doing something in a conversation (it
/// renews what goes on every few seconds; the server lets it lapse otherwise). The client also sends the bare words
/// `visible` and `hidden` when its page shows or hides, and `active` when its person uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivitySignal {
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    pub activity: Activity,
    pub active: bool,
}

/// What a party is writing in a place (a conversation, or a thread in it), kept on the server until it is sent or
/// emptied. Its writer finds it again after a reload; the place's other members see it live while its writer shares
/// their drafts (the default), as a faded bubble at the bottom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub user_id: Id,
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    /// The text, with one U+FFFC object character where each file sits.
    pub body: String,
    /// The files already uploaded for it, in the order of those characters.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Whether its writer is recording a voice message there.
    #[serde(default)]
    pub recording: bool,
    /// The recording under way, as the writer's other devices show it (its time, what is heard of it so far).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_shown: Option<RecordingShown>,
    /// When it began: several drafts in a place show in that order.
    pub started_at: Timestamp,
    pub updated_at: Timestamp,
    /// Its revision on the server: each change it takes makes a new, higher one (see `DraftUpdate::base`).
    #[serde(default)]
    pub revision: u64,
}

/// A draft as its writer's client sends it over the live connection, as it changes (a few times a second at most):
/// `{"draft": {…}}`. An empty draft, not recording, is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftUpdate {
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    #[serde(default)]
    pub body: String,
    /// The uploaded files' ids, in order.
    #[serde(default)]
    pub attachments: Vec<Id>,
    #[serde(default)]
    pub recording: bool,
    /// The recording under way, for the writer's other devices to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_shown: Option<RecordingShown>,
    /// The revision of the server's copy this change was made on, as the page last heard it (`Draft::revision`): a page
    /// that was away while another of its writer's pages wrote, and sends what it held then, is refused and told the
    /// draft as it is (`Event::DraftStale`). None: a draft begun on this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<u64>,
    /// The page that writes (a name it draws as it loads): its own changes in a row are never stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

impl DraftUpdate {
    /// An empty draft in `place`, nothing recording, begun on no page: what each change fills in.
    pub fn empty_in(place: Place) -> DraftUpdate {
        DraftUpdate {
            channel_id: place.0,
            thread_root: place.1,
            body: String::new(),
            attachments: Vec::new(),
            recording: false,
            recording_shown: None,
            base: None,
            page: None,
        }
    }
}

/// A voice message being recorded on one of its writer's devices, as their other devices show it in the same message
/// box: its time (from `from`, the moment it would have begun had it never paused, on the recording device's clock;
/// `held_ms` its length while it is paused) and what is heard of it so far (`/api/voice/live/{live}`, which only its
/// writer reads).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingShown {
    pub from: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<i64>,
    #[serde(default)]
    pub live: String,
    /// The page that records (`DraftUpdate::page`): never shown as recording elsewhere on that page itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

/// What wraps a `DraftUpdate` on the live connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSignal {
    pub draft: DraftUpdate,
}

/// What `PATCH /api/me` takes: the name shown, the username, and whether one's drafts show live, each changed only if
/// given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditProfile {
    pub display_name: Option<String>,
    pub username: Option<String>,
    #[serde(default)]
    pub live_drafts: Option<bool>,
    /// The words about oneself on one's profile (`MAX_BIO` characters at most; empty: none).
    #[serde(default)]
    pub bio: Option<String>,
    /// The language of one's interface, by its code (`fr`, `en`), on every device one uses; empty: the browser's, on
    /// each device (`clean_language`).
    #[serde(default)]
    pub language: Option<String>,
    /// The clock one reads times on, on every device one uses: `24`, `12`, or empty for the language's own
    /// (`clean_clock`).
    #[serde(default)]
    pub clock: Option<String>,
}

/// A clock as it is kept: `24` or `12`, or empty for the language's own; anything else is refused.
pub fn clean_clock(raw: &str) -> Result<String, &'static str> {
    match raw.trim() {
        "" => Ok(String::new()),
        code @ ("24" | "12") => Ok(code.to_owned()),
        _ => Err(crate::words::phrase("A clock is 24 or 12 hours.")),
    }
}

/// A language's code as it is kept (`fr`, `pt-BR`), or what is wrong with it: a language tag of letters, digits and
/// hyphens, starting with a letter, 2 to 16 characters long; empty for the browser's language. Which languages there
/// are is the client's to know: a server keeps whatever a newer page may offer.
pub fn clean_language(raw: &str) -> Result<String, &'static str> {
    let code = raw.trim();
    if code.is_empty() {
        return Ok(String::new());
    }
    let well_formed = (2..=16).contains(&code.len())
        && code.starts_with(|c: char| c.is_ascii_alphabetic())
        && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !code.ends_with('-')
        && !code.contains("--");
    if well_formed { Ok(code.to_owned()) } else { Err("A language is given by its code, such as en or fr.") }
}

/// What `PUT /api/me/github` takes: the login of one's GitHub account.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LinkGithub {
    pub login: String,
}

/// What `PATCH /api/parties/{id}` takes (a head, for an agent): the name shown and the words about it on its
/// profile, each changed only if given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditParty {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    /// A person's handle (a head only; an agent's changes with `RenameAgent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// An agent's scheduled wake-ups (`GET` and `PUT /api/agents/{id}/wake-ups`, the heads only): whether it wakes up on
/// its own, and how often. At each, it works in a thread of its own in its direct conversation with the head who turned
/// them on, with that head's rights, and does what is due by its memory and the workspace's instructions; it says
/// something only through its tools. A change applies at once; each wake-up still comes one interval after the last one
/// started (soon, when that is past).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWakeUps {
    pub on: bool,
    /// Every how many minutes (`MIN_WAKE_MINUTES` at least, `MAX_WAKE_MINUTES` at most).
    pub minutes: i64,
    /// When the last one started. Ignored when sent.
    #[serde(default)]
    pub last: Option<Timestamp>,
    /// When the next one comes, while they are on and the agent works here. Ignored when sent.
    #[serde(default)]
    pub next: Option<Timestamp>,
    /// The head who turned them on (whose rights they have, and in whose conversation with the agent they happen; the
    /// workspace's first head if none, or if they are no longer a head). Ignored when sent: it is who turns them on.
    #[serde(default)]
    pub by: Option<Id>,
    /// Whether this agent is the one that works in this workspace (only its wake-ups run). Ignored when sent.
    #[serde(default)]
    pub works: bool,
}

impl Default for AgentWakeUps {
    fn default() -> Self {
        Self { on: false, minutes: DEFAULT_WAKE_MINUTES, last: None, next: None, by: None, works: false }
    }
}

/// The shortest and the longest time between two scheduled wake-ups, in minutes (5 minutes, a week).
pub const MIN_WAKE_MINUTES: i64 = 5;
/// How often wake-ups come when first turned on (an agent a head adds has them on from the start), or when
/// `POLYBIUS_AGENT_WAKE` is set without minutes: every hour.
pub const DEFAULT_WAKE_MINUTES: i64 = 60;
pub const MAX_WAKE_MINUTES: i64 = 7 * 24 * 60;

/// How many subagents an agent may run at once, for all its work together (`GET` and `PUT /api/agents/{id}/subagents`,
/// the heads only): from `MIN_SUBAGENTS` (1: every agent runs the subagent that reviews a ticket before it is closed),
/// with no upper limit, `DEFAULT_SUBAGENTS` until a head sets it. The agent is told
/// it at each turn, and Polybius refuses a subagent beyond it; a limit lowered stops none already running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentLimit {
    pub max: u32,
}

pub const MIN_SUBAGENTS: u32 = 1;
pub const DEFAULT_SUBAGENTS: u32 = 4;

/// How long each of an agent's sessions may run (`GET` and `PUT /api/agents/{id}/session-limit`, the heads only): a
/// number of hours, from 1 to `MAX_SESSION_HOURS`, or none for no limit; `DEFAULT_SESSION_HOURS` until a head sets
/// it. Near its limit, a session at work is told to
/// round things up, and at it to finish, with a few minutes more before it is closed. A change applies at once, to the
/// sessions running too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLimit {
    pub hours: Option<u32>,
}

/// The longest one of an agent's shell commands runs in the foreground, in seconds (`GET` and `PUT
/// /api/agents/{id}/bash-ceiling`, the heads only): one of `BASH_CEILING_SECONDS`, `DEFAULT_BASH_CEILING_SECONDS` until a
/// head sets it. What is known to take long, and every wait, goes to the background whatever it is (the server's bash
/// gate); it bounds the rest. It applies to the agent's next command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashCeiling {
    pub seconds: u32,
}

/// The ceilings the settings offer, in seconds.
pub const BASH_CEILING_SECONDS: [u32; 6] = [10, 30, 60, 120, 300, 600];
pub const DEFAULT_BASH_CEILING_SECONDS: u32 = 30;

/// The session limits the settings offer, in hours (and no limit).
pub const SESSION_HOURS: [u32; 6] = [1, 2, 3, 6, 12, 24];
pub const DEFAULT_SESSION_HOURS: u32 = 3;
pub const MAX_SESSION_HOURS: u32 = 24;

/// How large an agent's context window is (`GET` and `PUT /api/agents/{id}/context-window`, the heads only): a number
/// of tokens, from `MIN_CONTEXT_WINDOW` to `MAX_CONTEXT_WINDOW`, or none for automatic (what its harness says for its
/// model, else what its model's name says). `automatic` is only said, never taken: what automatic means for it now.
/// Its harness compacts its sessions before the window is full (see the server's `context`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextWindow {
    pub tokens: Option<u64>,
    #[serde(default)]
    pub automatic: u64,
}

/// The context windows a head may set, in tokens (or automatic), and the step the settings move by.
pub const MIN_CONTEXT_WINDOW: u64 = 100_000;
pub const MAX_CONTEXT_WINDOW: u64 = 1_000_000;
pub const CONTEXT_WINDOW_STEP: u64 = 50_000;

/// Past how many tokens of context an agent's sessions are compacted (`GET` and `PUT /api/agents/{id}/idle-compact`, the
/// heads only): each turn reads the whole context again, so a smaller one costs less. Polybius's own harness compacts
/// at it by itself, Claude Code's automatic compaction is set to it, and a Claude Code session whose turn ends with
/// nothing left running past it is asked to compact then, while nobody waits on it. From `MIN_IDLE_COMPACT` to
/// `MAX_IDLE_COMPACT`, by thousands of tokens; `DEFAULT_IDLE_COMPACT` until a head sets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleCompact {
    pub tokens: u64,
}

pub const MIN_IDLE_COMPACT: u64 = 100_000;
pub const MAX_IDLE_COMPACT: u64 = 1_000_000;
pub const DEFAULT_IDLE_COMPACT: u64 = 250_000;

/// How voice messages are transcribed (`GET` and `PUT /api/transcription`, the admins): whether they are (`on`, the
/// only field a `PUT` takes), where that stands now, the corrections applied to every transcript (set with `PUT
/// /api/transcription/corrections`), and the hints weighed as each is decoded (set with `PUT
/// /api/transcription/hints`). One model only, Parakeet Redux, on the processor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcription {
    pub on: bool,
    #[serde(default)]
    pub stands: Standing,
    #[serde(default)]
    pub corrections: Vec<Correction>,
    #[serde(default)]
    pub hints: Vec<String>,
}

/// A correction the admins keep (`Transcription::corrections`): a word or words the model writes wrongly, and what
/// they should be, applied to every transcript after it is heard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    pub wrong: String,
    pub right: String,
}

/// The most corrections kept.
pub const MAX_CORRECTIONS: usize = 500;
/// The longest side of a correction, in characters.
pub const MAX_CORRECTION: usize = 100;

/// The corrections as the settings show them: one a line, `wrong => right`.
pub fn corrections_text(corrections: &[Correction]) -> String {
    corrections.iter().map(|c| format!("{} => {}", c.wrong, c.right)).collect::<Vec<_>>().join("\n")
}

/// The corrections written one a line, `wrong => right` (empty lines left out), checked (`check_corrections`).
pub fn parse_corrections(text: &str) -> Result<Vec<Correction>, &'static str> {
    let mut corrections = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((wrong, right)) = line.split_once("=>") else {
            return Err("Each line is a correction: what the model writes, then => and what it should be.");
        };
        corrections.push(Correction { wrong: wrong.trim().to_owned(), right: right.trim().to_owned() });
    }
    check_corrections(&corrections)?;
    Ok(corrections)
}

/// Whether corrections may be kept: each side some words on one line, `MAX_CORRECTION` characters at most, a wrong
/// side given once, `MAX_CORRECTIONS` at most.
pub fn check_corrections(corrections: &[Correction]) -> Result<(), &'static str> {
    if corrections.len() > MAX_CORRECTIONS {
        return Err("500 corrections at most.");
    }
    let mut seen = std::collections::HashSet::new();
    for c in corrections {
        let words = |side: &str| side.chars().any(char::is_alphanumeric) && !side.contains(['\n', '\r']);
        if !words(&c.wrong) || !words(&c.right) {
            return Err("Each side of a correction holds a word at least.");
        }
        if c.wrong.chars().count() > MAX_CORRECTION || c.right.chars().count() > MAX_CORRECTION {
            return Err("Each side of a correction is 100 characters at most.");
        }
        if !seen.insert(c.wrong.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()) {
            return Err("Each wrong spelling is corrected once.");
        }
    }
    Ok(())
}

/// The most hints kept (`Transcription::hints`: words or phrases to expect, weighed as a transcript is decoded).
pub const MAX_HINTS: usize = 200;
/// The longest hint, in characters.
pub const MAX_HINT: usize = 100;

/// The hints as the settings show them: one a line.
pub fn hints_text(hints: &[String]) -> String {
    hints.join("\n")
}

/// A hint as it is kept: its words one space apart, and the apostrophes that look alike (’ ‘ ʼ) as the plain one, the
/// model's. (The server also composes its accents, Unicode's NFC, as the model's pieces are.)
pub fn clean_hint(hint: &str) -> String {
    hint.split_whitespace().collect::<Vec<_>>().join(" ").replace(['\u{2019}', '\u{2018}', '\u{2bc}'], "'")
}

/// The hints written one a line (empty lines left out, each `clean_hint`), checked (`check_hints`).
pub fn parse_hints(text: &str) -> Result<Vec<String>, &'static str> {
    let hints: Vec<String> = text.lines().map(clean_hint).filter(|l| !l.is_empty()).collect();
    check_hints(&hints)?;
    Ok(hints)
}

/// Whether hints may be kept: each some words on one line, `MAX_HINT` characters at most, given once (whatever its case
/// and spaces), `MAX_HINTS` at most.
pub fn check_hints(hints: &[String]) -> Result<(), &'static str> {
    if hints.len() > MAX_HINTS {
        return Err("200 hints at most.");
    }
    let mut seen = std::collections::HashSet::new();
    for hint in hints {
        if !hint.chars().any(char::is_alphanumeric) || hint.contains(['\n', '\r']) {
            return Err("Each hint holds a word at least.");
        }
        if hint.chars().count() > MAX_HINT {
            return Err("Each hint is 100 characters at most.");
        }
        if !seen.insert(clean_hint(hint).to_lowercase()) {
            return Err("Each hint is given once.");
        }
    }
    Ok(())
}

/// Where transcription stands (`Transcription::stands`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "is")]
pub enum Standing {
    /// Turned off: voice messages arrive without a transcript.
    #[default]
    Off,
    /// A command of the server's (`POLYBIUS_TRANSCRIBE`) transcribes instead.
    Command,
    /// The model's files are downloading (bytes so far, of how many).
    Downloading { done: u64, total: u64 },
    /// The model is loading.
    Loading,
    /// The model is loaded, its process holding this many MiB of memory, ready.
    Ready { held: u64 },
    /// The model failed (what it said); it is tried again shortly.
    Failed { problem: String },
}

/// Where a person is, for their time (`PUT /api/me/whereabouts`): the time zone their device is set to (its IANA
/// name, `Europe/Brussels`), and where it is if they let the app know (latitude and longitude in degrees, how sure in
/// metres; kept rounded to about a kilometre). `no_location`: the app may not know it (the location kept is forgotten).
/// What is left out is kept as it was. The answer is what is kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Whereabouts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_location: bool,
}

/// How long a person must have been offline for their return to be told to the agent, in minutes.
pub const WAKE_AWAY_MINUTES: i64 = 5;

/// Whether an agent's commands may use the server's graphics cards (`GET` and `PUT /api/agents/{id}/gpu`, the admins
/// only; off until an admin turns it on): its container then has the cards' devices, and runs CUDA, Vulkan or wgpu
/// programs on them. `found` is only said, never taken: whether the server has a card the container could be given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentGpu {
    pub on: bool,
    #[serde(default)]
    pub found: bool,
}

/// A folder of the server the admins let an agent reach, at the same path in its container: read only, or written to
/// when `writable`, for the admins' requests (and the scheduled wake-ups), or, with `channel`, for the requests of anyone
/// who may change that channel (read only for the others).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFolder {
    pub path: String,
    #[serde(default)]
    pub writable: bool,
    /// (Kept in a setting since before channels had identifiers, by its old number then.)
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "id::channel_if_kept")]
    pub channel: Option<Id>,
}

/// What `GET` and `PUT /api/agents/{id}/folders` say and take (the admins only): the server folders an agent reaches,
/// `MAX_AGENT_FOLDERS` at most. Never the root, the server's home or its hidden folders, nor the workspace's own folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFolders {
    pub folders: Vec<AgentFolder>,
}

pub const MAX_AGENT_FOLDERS: usize = 32;

/// Whether an agent may read the server (`GET` and `PUT /api/agents/{id}/server`, an admin only; off until an admin
/// turns it on): list its folders, read its text files and run a fixed set of read-only programs on it, from tools
/// Polybius serves outside the agent's container, nothing that changes the server and nothing that holds a secret.
/// It does so only for an admin's requests, unless `anyone` (off until an admin turns it on) lets it for anyone's.
/// `terminals` (off until an admin turns it on) lets it read the admins' terminals: its `terminal` tool then gives
/// their snapshot, with no card ever; off, it is refused. `calls` is only said, never taken: its latest
/// reads of the server and of terminals, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentServerRead {
    pub on: bool,
    #[serde(default)]
    pub anyone: bool,
    #[serde(default)]
    pub terminals: bool,
    #[serde(default)]
    pub calls: Vec<ServerCall>,
}

/// One of an agent's reads of the server, as it is recorded: when, for whom, which tool and with what (`server_run`
/// names its program and arguments), how it went, and how much it answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCall {
    pub at: i64,
    /// (As the server kept it before people had identifiers, too.)
    #[serde(deserialize_with = "crate::id::user_as_kept")]
    pub asked_by: Id,
    pub tool: String,
    pub arguments: String,
    pub outcome: String,
    #[serde(default)]
    pub bytes: u64,
}

/// How many of an agent's latest reads of the server are kept, for the settings.
pub const SERVER_CALLS_KEPT: usize = 30;

/// The longest bio, in characters, and the most lines it may take.
pub const MAX_BIO: usize = 300;
pub const MAX_BIO_LINES: usize = 5;

/// A bio as it is kept, or what is wrong with it: trimmed, `MAX_BIO` characters and `MAX_BIO_LINES` lines at most, and
/// no control characters but line breaks.
pub fn clean_bio(raw: &str) -> Result<String, &'static str> {
    let bio = raw.trim().replace("\r\n", "\n");
    if bio.chars().count() > MAX_BIO {
        return Err("A bio is 300 characters at most.");
    }
    if bio.lines().count() > MAX_BIO_LINES {
        return Err("A bio is 5 lines at most.");
    }
    if bio.chars().any(|c| c.is_control() && c != '\n') {
        return Err("A bio holds no control characters.");
    }
    Ok(bio)
}

/// A party's profile beyond what everyone knows of them (`GET /api/parties/{id}/profile?project=`): the projects the
/// one asking may filter it by, and for the project chosen (none: all of those), the commits counted as theirs (their time
/// connected is asked apart: `TimeConnected`). The server says only what the one asking shares with them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyProfile {
    pub party: Id,
    /// The projects (channels with a repository) both are in, by name; every project the party is in for a head.
    pub projects: Vec<ChannelName>,
    /// The project the figures are for, if one was chosen.
    #[serde(default)]
    pub project: Option<Id>,
    /// When each commit counted as theirs was made, oldest first: those of the last 53 weeks (and a day more, for time
    /// zones), each counted once.
    pub commits: Vec<Timestamp>,
    /// The workspaces both are in, the party's role in each, and the channels they lead there that the one asking
    /// sees.
    #[serde(default)]
    pub workspaces: Vec<SharedWorkspace>,
}

/// A workspace two people share, as a profile says it: its name, the party's role there, the channels they lead there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedWorkspace {
    pub slug: String,
    pub name: String,
    pub role: Role,
    #[serde(default)]
    pub leads: Vec<String>,
}

/// The time a party spent in Polybius (a person: with a page of theirs open and visible; an agent: with a turn of its
/// running), over a period (`GET /api/parties/{id}/time?from=&to=`), as the one asking may see it: only the time in
/// conversations both are in, or in none (a head sees all). Projects do not filter it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeConnected {
    /// When the server began to record it (none before it ever did).
    #[serde(default)]
    pub since: Option<Timestamp>,
    /// When the earliest time of theirs the one asking may see falls, whatever the period (none: no time yet).
    #[serde(default)]
    pub first: Option<Timestamp>,
    /// The period answered: from its start to its end (excluded), within what is kept (400 days).
    pub from: Timestamp,
    pub to: Timestamp,
    /// How long each of `buckets` is, in milliseconds: a quarter of an hour, or an hour for a period over 35 days.
    pub step: i64,
    /// The start of each bucket of the period with time in it, and how many seconds.
    pub buckets: Vec<(Timestamp, u32)>,
    /// The seconds of the period spent on a phone, a laptop and a desktop (none for an agent).
    pub phone: u64,
    #[serde(default)]
    pub laptop: u64,
    #[serde(default)]
    pub desktop: u64,
}

/// A call in a conversation (a direct one, or a channel), as its members see it: who started it, who is in it (each
/// of their devices apart, a leg: one page's live connection) and who is rung and has not answered yet. Its sound and
/// pictures go straight between the pages in it (WebRTC, every page to every other); the server only carries what they
/// say to find each other (`CallAction::Relay`). A call ends when no one is left in it, or in a direct conversation,
/// when one of its two people leaves, or the one called declines or does not answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub channel_id: Id,
    pub started_by: Id,
    pub started_at: Timestamp,
    pub legs: Vec<CallLeg>,
    /// Who is rung: the conversation's people (never an agent) not in it, until they answer, decline, or a while
    /// passes.
    pub ringing: Vec<Id>,
}

/// One device in a call: its leg (its page's live connection, unique while the server runs), whose it is, and
/// whether its sound and its camera are on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLeg {
    pub leg: u64,
    pub user_id: Id,
    pub audio: bool,
    pub video: bool,
}

/// What a page does about a call, over its live connection (`{"call": {"do": "start", "channel_id": 4, "video":
/// false}}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallSignal {
    pub call: CallAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum CallAction {
    /// Calls the conversation's people (or joins its call, if one is under way), with sound, and the camera on or not.
    Start { channel_id: Id, video: bool },
    /// Joins the conversation's call under way (answering it).
    Join { channel_id: Id, video: bool },
    /// Leaves the call (hangs up).
    Leave { channel_id: Id },
    /// Declines a call one is rung for, on all of one's devices.
    Decline { channel_id: Id },
    /// Turns one's sound or camera on or off.
    Media { channel_id: Id, audio: bool, video: bool },
    /// Passes what a page says to another leg of the call (a WebRTC offer, answer or candidate), as it is.
    Relay { channel_id: Id, to: u64, data: String },
}

/// What a client says over its live connection when the conversation its page shows changes (`{"viewing": 12}`, or
/// `{"viewing": null}` for none), so time connected is kept per conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewingSignal {
    pub viewing: Option<Id>,
}

/// A channel as a list names it: its id, its name and its icon, and whether the party it is listed for leads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelName {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub picture: Option<i64>,
    #[serde(default)]
    pub leads: bool,
}

/// The channels a party is in (not the direct conversations), as the heads see them in the settings
/// (`GET /api/parties`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyChannels {
    pub party: Id,
    pub channels: Vec<ChannelName>,
    /// Whether the viewer may make a recovery link for this party (an installation admin always may for any person
    /// here; a non-admin head only for a person with no server powers who belongs to no workspace the head does not
    /// also head).
    #[serde(default)]
    pub may_recover: bool,
}

/// The space everyone here belongs to: its name, its icon and what its heads chose for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub name: String,
    /// The version of the icon a head set for the workspace (shown from `GET /api/space/icon?v={version}`), or none
    /// for Polybius's own.
    #[serde(default)]
    pub icon: Option<i64>,
    /// The branch a new repository starts on (a head sets it; `dev` until then). Each repository's main branch is
    /// where its own `HEAD` points: an imported project keeps its own.
    #[serde(default = "dev_branch")]
    pub default_branch: String,
    /// Whether the server has an archive (an admin chose its folder): the Repo pane then offers to archive files and
    /// folders.
    #[serde(default)]
    pub archive: bool,
}

fn dev_branch() -> String {
    "dev".to_owned()
}

/// What `PATCH /api/space` takes: a head renames the space, or sets the branch new repositories start on, each if
/// given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditSpace {
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
}

/// The workspace's instructions for agents (`AGENTS.md`), as its heads edit them in its settings (`GET` and `PUT
/// /api/space/instructions`): the workspace's own part (`content`; empty: none, or no file), and, when saved, the own
/// part the editing began from (`base`), so a change made meanwhile (an agent's proposal approved) is merged with it
/// rather than lost. The file may follow Polybius's default rules (`follows_default`): they come first in it, kept
/// current by Polybius's updates, then the own part. Read, `default` is the default's text as this version ships it
/// (shown, never changed); saved, `follows_default` chooses whether the file follows it (none: as it does now).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instructions {
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_default: Option<bool>,
}

/// An agent's local system prompt (`GET` and `PUT /api/agents/{id}/local-prompt`, the heads): its own ways, tied to
/// no channel (empty: none), and, read, who changed it last (a head, or the agent itself) and when.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalPrompt {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_by: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<i64>,
}

/// A passkey ceremony begun (`POST /api/passkeys/.../start`): its id, to give back with the answer, and the options for
/// the browser (`navigator.credentials.create` or `.get`), as WebAuthn's JSON (byte strings in base64url), as text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyStart {
    pub ceremony: String,
    pub options: String,
}

/// The browser's answer to a passkey ceremony: its id, the credential as WebAuthn's JSON (byte strings in base64url), as
/// text, and, for a passkey made, the name it is shown by (the device it was made on, as the page says it).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyAnswer {
    pub ceremony: String,
    pub credential: String,
    #[serde(default)]
    pub name: String,
}

/// What `POST /api/passkeys/recover/start` and `.../finish` take: the recovery link's token, and, to finish, the answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recover {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<PasskeyAnswer>,
}

/// A passkey of the person's (`GET /api/me/passkeys`): its id, the name it is shown by, when it was made and last used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passkey {
    pub id: String,
    pub name: String,
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
}

/// A recovery link a head made for someone who lost their passkeys (`POST /api/users/{id}/recovery`): whoever opens it
/// (`/?recover=<token>`) makes a new passkey for that account, once, until it expires; every other session of theirs
/// then ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub token: String,
    pub expires_at: Timestamp,
}

/// What `GET /api/passkeys/recover/{token}` answers: whose account the link is for, and whether it can still be used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryInfo {
    pub username: String,
    pub display_name: String,
    pub valid: bool,
}

/// What `POST /api/users` takes to create an account with an invite: the account, and how the commits made for the
/// person are made (see `CommitSettings`: the name and the address they carry are required), with the language of
/// their interface if they chose one. What else is not said takes its default.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignUp {
    pub invite: String,
    pub username: String,
    pub display_name: String,
    /// The name on the commits made for the person (required: an empty one is refused).
    #[serde(default)]
    pub commit_name: String,
    /// The address on them (required, though it need not receive mail: an empty one is refused).
    #[serde(default)]
    pub commit_email: String,
    /// Whether Polybius signs them (on unless said).
    #[serde(default = "on")]
    pub sign_commits: bool,
    /// Whether the agents commit in the person's name for them (on unless said).
    #[serde(default = "on")]
    pub agents_commit: bool,
    /// The language of their interface (`EditProfile::language`; empty: the browser's).
    #[serde(default)]
    pub language: String,
    /// The passkey made for the account (`POST /api/passkeys/sign-up/start` began it): an account is made only with
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey: Option<PasskeyAnswer>,
}

/// A switch that is on unless said otherwise.
fn on() -> bool {
    true
}

/// How the commits made for a person are made (`GET /api/me/commits`): by whom, signed or not, and whether the agents
/// commit in their name. Polybius signs, with a key of the person's own that it keeps, only the commits it brings in
/// from an agent's work from now on; it never signs or rewrites a history again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSettings {
    /// The name on the commits made for them.
    pub name: String,
    /// The address on them (GitHub verifies a signature only when this address is the GitHub account's).
    pub email: String,
    /// What the name is when they give none: the name they show.
    pub suggested_name: String,
    /// What the address is when they give none: GitHub's own address for their account if they linked one, else their
    /// username at the server's host.
    pub suggested_email: String,
    /// Whether Polybius signs the commits the agents make for them, with their key, as committed by them.
    pub sign: bool,
    /// Whether the agents commit in their name for them; off, the agents commit in their own names for them, signed
    /// with the agent's key, and say who asked (`Asked-by`).
    pub agents_commit: bool,
    /// Whether the agents may write messages in their name when they ask (in channels and direct conversations, shown
    /// as written through the agent, `Via`); off, an agent writes only as itself.
    #[serde(default = "yes")]
    pub agents_write: bool,
    /// Their public signing key (`ssh-ed25519 …`), to add to GitHub as a signing key; none until signing is on.
    pub public_key: Option<String>,
    /// The keys they signed with before, newest first.
    #[serde(default)]
    pub retired_keys: Vec<RetiredKey>,
    /// Why their key could not be made, if it could not (the server lacks `ssh-keygen`, say): nothing is signed then.
    #[serde(default)]
    pub key_problem: Option<String>,
}

/// A signing key no longer used: its public half, and when another replaced it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredKey {
    pub key: String,
    pub retired_at: Timestamp,
}

/// What `PATCH /api/me/commits` takes, each changed only if given (an empty name or address: back to the suggested
/// one).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditCommits {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub sign: Option<bool>,
    #[serde(default)]
    pub agents_commit: Option<bool>,
    #[serde(default)]
    pub agents_write: Option<bool>,
}

/// A name on commits as it is kept (trimmed), or what is wrong with it: 1 to 64 characters, at least one a letter or a
/// digit, no control characters and no `<` or `>` (git refuses them); empty for the suggested one.
pub fn clean_commit_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() {
        return Ok(String::new());
    }
    if name.chars().count() > 64 {
        return Err("A name on commits is 64 characters at most.");
    }
    if name.chars().any(|c| c.is_control() || c == '<' || c == '>') || !name.chars().any(char::is_alphanumeric) {
        return Err("A name on commits holds a letter or a digit, and no control characters, < or >.");
    }
    Ok(name.to_owned())
}

/// An address on commits as it is kept (trimmed), or what is wrong with it: something@somewhere, 254 characters at
/// most, without spaces, control characters, quotes, commas, `<`, `>`, or the wildcards of a signers' list (`*`, `?`,
/// `!`: the address names who signs, see the server's `signing`); empty for the suggested one.
pub fn clean_commit_email(raw: &str) -> Result<String, &'static str> {
    let address = raw.trim();
    if address.is_empty() {
        return Ok(String::new());
    }
    let well_formed = address.len() <= 254
        && !address.chars().any(|c| c.is_control() || c.is_whitespace() || "<>\",*?!".contains(c))
        && address.split_once('@').is_some_and(|(local, host)| !local.is_empty() && !host.is_empty() && !host.contains('@'));
    if !well_formed {
        return Err("An address on commits looks like name@example.com.");
    }
    Ok(address.to_owned())
}

/// An invite to the workspace: whoever holds the token can create one account until it expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub token: String,
    pub expires_at: Timestamp,
}

/// A channel is a project its members were invited into; a direct conversation is between two people (or one, for
/// notes to self). Both are open to their members only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Channel,
    Direct,
}

/// A place where people talk: a channel, or a direct conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub id: Id,
    pub kind: ChannelKind,
    /// The channel's slug (`#name` for the agent, `[[#name/path]]` in a link to its documents), made from its display
    /// name and following it as it is renamed; empty for a direct conversation.
    pub name: String,
    /// The name people see, which those who manage the channel change freely (`channel_display_name` says what it may
    /// hold); empty for a direct conversation.
    #[serde(default)]
    pub display_name: String,
    pub topic: String,
    /// Who is in it: the only ones who see it and may read it.
    pub members: Vec<Id>,
    /// Its icon, a Solar icon as `style/name` (`linear/chat-round`), or none.
    #[serde(default)]
    pub icon: Option<String>,
    /// Who created it (and so led it first).
    pub created_by: Id,
    /// Its repository (code beside the conversation), if a member added one.
    #[serde(default)]
    pub repository: Option<Repository>,
    /// Its leads, who run it (its name, icon, topic and picture, who is in it, who leads it with them, archiving it,
    /// what is written in it): always one at least, each in it. The workspace's heads may do all of that too.
    #[serde(default)]
    pub leads: Vec<Id>,
    /// The version of its picture (shown from `GET /api/channels/{id}/picture?v={version}`), if one was uploaded: it
    /// shows in place of its icon.
    #[serde(default)]
    pub picture: Option<i64>,
    /// When it was archived (by one of its leads, or a head), if it is: it keeps everything, but no one is in it and no
    /// one sees it listed, until a head brings it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    /// How its repository's versions are written and cut (see `Versioning`).
    #[serde(default)]
    pub versioning: Versioning,
}

/// How a channel's repository is versioned, chosen as the channel is made and changed by those who run it: Polybius
/// cuts its releases by its rules (its agents' `release` tool).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Versioning {
    /// Phased Versioning (`vN-phase.i`): version branches `v1`, `v2`… cut from `dev`, phases and revisions tagged on them.
    #[default]
    Phased,
    /// Semantic Versioning (`vX.Y.Z`), tagged on the main branch.
    Semantic,
}

impl Versioning {
    /// As kept in the database.
    pub fn id(self) -> &'static str {
        match self {
            Versioning::Phased => "phased",
            Versioning::Semantic => "semantic",
        }
    }

    /// From the database (anything else: the default).
    pub fn from_id(id: &str) -> Self {
        if id == "semantic" { Versioning::Semantic } else { Versioning::Phased }
    }
}

impl Channel {
    /// The name people see: its display name, else its slug.
    pub fn shown_name(&self) -> &str {
        if self.display_name.is_empty() { &self.name } else { &self.display_name }
    }
}

/// The longest display name of a channel, in characters.
pub const MAX_CHANNEL_NAME: usize = 64;

/// A name as it is kept (a channel's, a workspace's): its spaces, tabs and line breaks taken off at both ends, and each
/// run of them inside made one space (`  Web   site ` is `Web site`).
pub fn tidy_name(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A channel's display name as it is kept, or what is wrong with it, in words: tidied (`tidy_name`), 1 to 64
/// characters, only letters and digits (of any script), spaces, `-`, `_` and `.`, and a letter or a digit at each end.
pub fn channel_display_name(raw: &str) -> Result<String, &'static str> {
    let name = tidy_name(raw);
    let name = name.as_str();
    if name.is_empty() {
        return Err("A channel needs a name.");
    }
    if name.chars().count() > MAX_CHANNEL_NAME {
        return Err("A channel's name is at most 64 characters.");
    }
    if !name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')) {
        return Err("A channel's name holds only letters, digits, spaces, hyphens, underscores and dots.");
    }
    let edge = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    if !edge(name.chars().next()) || !edge(name.chars().next_back()) {
        return Err("A channel's name starts and ends with a letter or a digit.");
    }
    Ok(name.to_owned())
}

/// What `POST /api/channels` takes: its display name (its slug is made from it), topic and icon, and the people
/// invited into it from the start.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewChannel {
    pub display_name: String,
    pub topic: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub members: Vec<Id>,
    /// How its repository is versioned (Phased Versioning unless chosen).
    #[serde(default)]
    pub versioning: Versioning,
}

/// What `PATCH /api/channels/{id}` takes: each field changed only if given (an empty icon removes it; an icon chosen
/// takes the place of the picture). The slug follows the display name.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditChannel {
    pub display_name: Option<String>,
    pub topic: Option<String>,
    pub icon: Option<String>,
    #[serde(default)]
    pub versioning: Option<Versioning>,
}

/// What `POST /api/channels/{id}/members` takes: someone invited into the channel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddMember {
    pub user_id: Id,
}

/// Someone who was in a channel when it was archived: since when, and when the archive took them out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormerMember {
    pub user_id: Id,
    pub joined_at: Timestamp,
    pub archived_at: Timestamp,
}

/// An archived channel, as the heads see it (`GET /api/channels/archived`): the channel, and who was in it when it was
/// archived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedChannel {
    pub channel: Channel,
    pub former_members: Vec<FormerMember>,
}

/// The channels' order, which the heads set for everyone: each person sees their own channels in it. `PUT
/// /api/channels/order` takes some channels in their new order (they take the places they held, the others stay where
/// they are) and answers the head's channels in the workspace's order; `Event::ChannelOrder` and
/// `Workspace::channel_order` give each person their own channels in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelOrder {
    pub order: Vec<Id>,
}

/// Which archived channels an agent may read, as the heads set it: none (the default), all of them, or only those
/// listed. It reads them only (their repositories, read only, and their messages), never changes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchivedReading {
    #[default]
    None,
    All,
    Only,
}

/// What `GET` and `PUT /api/agents/{id}/archived` say and take: which archived channels the agent may read (`channels`:
/// those listed, with `Only`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedAccess {
    pub reads: ArchivedReading,
    #[serde(default)]
    pub channels: Vec<Id>,
}

/// What `POST /api/channels/{id}/unarchive` takes: the former members invited back. The head bringing it back is always in it again, as its lead;
/// no one else is unless chosen here.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Unarchive {
    #[serde(default)]
    pub reinvite: Vec<Id>,
}

/// What `DELETE /api/channels/{id}` takes: the channel's display name, typed by a head to confirm.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteChannel {
    pub confirm: String,
}

/// What `POST /api/directs` takes: the other person in the conversation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewDirect {
    pub user_id: Id,
}

/// A message in a channel. A message with a `thread_root` is a reply in that message's thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: Id,
    pub channel_id: Id,
    pub author_id: Id,
    pub thread_root: Option<Id>,
    /// Its text, Markdown, with a mark where each file placed in it sits (`marks`).
    pub body: String,
    pub created_at: Timestamp,
    /// When its author last edited it.
    pub edited_at: Option<Timestamp>,
    /// When Polybius last edited it (its links following a renamed channel), apart from its author's edits: it was not
    /// edited since anyone read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten_at: Option<Timestamp>,
    /// How many times it was edited, as Polybius keeps its edits (`MessageHistory`). One edited before Polybius kept
    /// them counts only those made since, none perhaps, though `edited_at` says it was edited.
    #[serde(default)]
    pub edits: i64,
    /// How many replies its thread holds (always 0 for a reply).
    pub reply_count: i64,
    /// The files, images and voice recordings sent with it.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// A push to the channel's repository, said in the conversation by whoever pushed (its `body` says it in words,
    /// for the agents that read the chat).
    #[serde(default)]
    pub push: Option<Push>,
    /// The pull request this message opened: its card in the conversation, whose thread is its discussion and review.
    #[serde(default)]
    pub pull: Option<PullRequest>,
    /// The line of a pull request's changes this reply in its thread comments on.
    #[serde(default)]
    pub anchor: Option<LineAnchor>,
    /// What the agent asks to be allowed to do as it works: its card in the conversation, approved or denied there.
    #[serde(default)]
    pub permission: Option<PermissionRequest>,
    /// A notice of Polybius's own, about the agent whose id is its `author_id` (its work stopped, failed or was cut
    /// short, where its changes went), or about a change of Polybius's own made for its `author_id` (a channel's notes
    /// following other channels' new slugs): Polybius's words, never the author's, and shown as Polybius's.
    #[serde(default)]
    pub by_polybius: bool,
    /// What a notice says, kept so that each reader sees it in their language (its `body` says it in English, for the
    /// agents and for clients that do not know it): Polybius's own notices about the agent, and an update's. None for
    /// what people and agents write, and for notices from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<words::Notice>,
    /// The device it was sent from (see `SentFrom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_from: Option<SentFrom>,
    /// The agent that wrote it in its author's name, at their request (see `Via`); none for what its author wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
}

/// An agent writing a message in a person's name, as that person asked it to (they let the agents write for them:
/// `CommitSettings::agents_write`): the message is theirs (their name, their notifications), shown as written through
/// the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Via {
    /// The agent that wrote it.
    pub agent_id: Id,
    /// Where they asked for it: the conversation (and its thread) the agent worked in, if it worked in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_in: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_thread: Option<Id>,
}

impl Message {
    /// Whether the message is the person `me`'s own doing, so never new to them: what they wrote, or a change they
    /// made themselves (pushed from their own git, merged), whoever's commits it brought. A change someone else made,
    /// even one told as from them (the agent's commits in their name, landed by Polybius), is not, nor is a message an
    /// agent wrote in their name (`via`), nor a notice of Polybius's: they did not do it then, and need to see it
    /// arrived. The server counts what is unread by the same
    /// rule (`reads::states`).
    pub fn is_own(&self, me: Id) -> bool {
        !self.by_polybius
            && self.via.is_none()
            && self.push.as_ref().and_then(|p| p.made_by).unwrap_or(self.author_id) == me
    }

    /// Whether it is the notice of an update (or a rollback) of Polybius: Polybius's words, kept as from whoever
    /// started it (their own doing, see `is_own`), shown as Polybius's with them named as its starter, never as words
    /// they wrote.
    pub fn is_update(&self) -> bool {
        self.notice.is_some() && !self.by_polybius && self.push.is_none()
    }

    /// Whether Polybius speaks in it, rather than its author: a notice of Polybius's own, a card it posted, or an
    /// update's notice. Only those who moderate where it is delete it, and no one edits it.
    pub fn speaks_for_polybius(&self) -> bool {
        self.by_polybius || self.is_update()
    }

    /// Whether it is the card of a request still waiting (as it was read: a copy read before its decision says so
    /// after).
    pub fn waits(&self) -> bool {
        self.permission.as_ref().is_some_and(|request| request.state == "pending")
    }

    /// When it was last edited, and whether Polybius made that edit (see `rewritten_at`), if it was ever edited.
    pub fn last_edit(&self) -> Option<(Timestamp, bool)> {
        match (self.edited_at, self.rewritten_at) {
            (edited, Some(rewritten)) if edited.is_none_or(|at| rewritten > at) => Some((rewritten, true)),
            (edited, _) => edited.map(|at| (at, false)),
        }
    }
}

/// What `GET /api/messages/{id}/edits` answers: a message's versions as Polybius kept them, oldest first. The first is
/// its text as posted, or, for a message edited before Polybius kept edits (`from_posting` false), as it was then; each
/// one after it is its text after an edit, dated by that edit. The last is its text now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageHistory {
    pub message_id: Id,
    pub posted_at: Timestamp,
    /// Whether the first version is the text as posted.
    pub from_posting: bool,
    pub versions: Vec<MessageVersion>,
}

/// One version of a message's text: what it said, and since when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageVersion {
    pub at: Timestamp,
    pub body: String,
    /// Polybius made the edit that gave it (as its links followed a renamed channel), not the message's author.
    #[serde(default)]
    pub by_polybius: bool,
}

/// What an agent asks people for, on a card (`POST /api/agent/requests/{id}` decides it): a new version of an
/// `AGENTS.md` it proposes (the workspace's, or a channel's), or commits it made that are attributed to someone else.
/// Cards of kinds no longer made (what it asked to do as it works under a permission mode, a read of a terminal) stay
/// as they were decided. `deciders` says who may answer: `heads` (the workspace's heads: the workspace's `AGENTS.md`,
/// held commits), `leads` (the channel's leads and the workspace's heads: a channel's `AGENTS.md`), or, on cards from
/// before, `members` or `admin`; `state` is `pending`, `allowed`, `denied`, `answered`, `expired`, `replaced` (a newer
/// proposal of the same agent for the same file took its place), or `outdated` when it no longer applies
/// (`outdated_reason` says why).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub id: Id,
    /// Claude Code's name for the tool (`Bash`, `Edit`…), and what it does, in words (`Run a command`).
    pub tool: String,
    pub action: String,
    /// What exactly: the command, the file, the plan, or the tool's input, short; for a proposal, its diff; for a
    /// terminal's read, why the agent asks.
    pub summary: String,
    pub deciders: String,
    /// How it stands: `pending` while it waits; `allowed` or `denied` once decided; `answered` once one of its people
    /// answered its questions (a `questions` card); `outdated` when it no longer applied (`outdated_reason` says why);
    /// `replaced` for a proposal a newer one took the place of; `withdrawn` when its agent or a head deleted a card of it
    /// while it waited (its cards then leave the conversations but those someone replied to, the request's record
    /// staying); `expired` on cards from before cards
    /// waited.
    pub state: String,
    /// When `state` is `outdated`, why it no longer applied.
    #[serde(default)]
    pub outdated_reason: OutdatedReason,
    /// Who decided or answered it, by name.
    pub decided_by: Option<String>,
    /// When it was answered, or expired (none while it waits).
    #[serde(default)]
    pub decided_at: Option<Timestamp>,
    /// A request to read one of the server's terminals, from when agents asked for those: which one, and how much.
    #[serde(default)]
    pub terminal: Option<TerminalRead>,
    /// Commits the agent made that are attributed to someone else than whom it worked for (or itself), held on a
    /// branch of their own until a head approves them (they come in then) or denies them.
    #[serde(default)]
    pub authorship: Option<HeldCommits>,
    /// When `state` is `replaced`, the newer proposal card (its message id, in the same conversation) that took this
    /// card's place, so the card can link straight to it.
    #[serde(default)]
    pub replaced_by: Option<Id>,
    /// When `state` is `replaced`, whether the newer proposal that took this card's place clashed with it (so the newer
    /// one stood where the two clashed).
    #[serde(default)]
    pub replaced_by_clashed: bool,
    /// Whether this proposal replaced an earlier waiting proposal of the same agent for the same file.
    #[serde(default)]
    pub replaces_waiting: bool,
    /// When `replaces_waiting` is true, whether the two proposals clashed (and this newer one stood where they did).
    #[serde(default)]
    pub replaced_clashed: bool,
    /// What it asks: `instructions` (the workspace's `AGENTS.md`), `channel-instructions` (a channel's), `authorship` and
    /// `channel-instructions-commits` (commits held to be merged), `questions` (an agent's questions or suggestions,
    /// each with its prepared answers), or, on cards from before, `permission`, `terminal` or `conduct`.
    #[serde(default)]
    pub kind: String,
    /// The people it waits on, by name: each sees it in their direct conversation with the agent (never in a channel),
    /// and whoever decides or answers first does so for all.
    #[serde(default)]
    pub targets: Vec<String>,
    /// For a `questions` card: its questions, in order, each with its prepared answers and what is picked (by whoever
    /// reads it while it waits, kept as they go; once answered, the answer, `decided_by` saying whose).
    #[serde(default)]
    pub questions: Vec<RequestQuestion>,
    /// Whether the person it is shown to may decide or answer it now.
    #[serde(default)]
    pub may_decide: bool,
    /// Whether it waits on the person it is shown to: it is pending, and they are one of the people it waits on
    /// (`targets`), with a copy of it in their own direct conversation with the agent.
    #[serde(default)]
    pub waits_on_you: bool,
}

/// Why a request no longer applies (its `state` is `outdated`): what it is about changed since it was made (a proposal's
/// file, held commits' branch: the default, and what every request settled before reasons were kept says), it is of
/// a kind agents no longer ask for, the channel it is about was deleted, or no one is left who could decide it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutdatedReason {
    #[default]
    Changed,
    Retired,
    ChannelDeleted,
    NoOneLeft,
}

impl OutdatedReason {
    /// The reason's name, as the server keeps it and a client reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            OutdatedReason::Changed => "changed",
            OutdatedReason::Retired => "retired",
            OutdatedReason::ChannelDeleted => "channel-deleted",
            OutdatedReason::NoOneLeft => "no-one-left",
        }
    }

    /// The reason a name says: `changed` for one it does not know.
    pub fn named(name: &str) -> Self {
        match name {
            "retired" => OutdatedReason::Retired,
            "channel-deleted" => OutdatedReason::ChannelDeleted,
            "no-one-left" => OutdatedReason::NoOneLeft,
            _ => OutdatedReason::Changed,
        }
    }
}

/// One question (or suggestion) of a `questions` card: its words, its prepared answers, whether more than one may be
/// picked, the answers picked (by their place in `choices`), and those the agent recommends (picked for its people
/// as the card is posted, until they pick otherwise).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestQuestion {
    pub text: String,
    pub choices: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub picked: Vec<u32>,
    #[serde(default)]
    pub recommended: Vec<u32>,
}

/// What `PUT /api/agent/requests/{id}/picked` takes: the answers picked so far for one question of a `questions` card
/// (none: taken back), shared by every copy of the card and kept until one of its people answers it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PickAnswers {
    pub question: u32,
    pub picked: Vec<u32>,
}

/// What `POST /api/agent/requests/{id}/answer` takes: the answers to every question of a `questions` card, in order
/// (each the places of its picked answers in `choices`). The first answer settles the card for all its people.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnswerQuestions {
    pub answers: Vec<Vec<u32>>,
}

/// The agent's commits held for a card (for their authorship, or for the `AGENTS.md` files they change): where (the
/// channel, as `#name`, and the branch they wait on), who
/// asked for the work (none: the agent did it on its own, a scheduled wake-up say), whom they are attributed to, the
/// commits so attributed (the first few), how many more there are, how many other commits of the same work wait with
/// them, and once approved, where they went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldCommits {
    pub channel: String,
    pub branch: String,
    pub asked_by: Option<String>,
    pub attributed_to: Vec<String>,
    pub commits: Vec<HeldCommit>,
    #[serde(default)]
    pub more: u32,
    #[serde(default)]
    pub others: u32,
    /// Once approved, where they went, in Polybius's words.
    #[serde(default)]
    pub outcome: Option<String>,
    /// For whom they were made who may not change the channel (`Name (@username)`): held for that, when no one else
    /// is named (`attributed_to`).
    #[serde(default)]
    pub not_allowed: Vec<String>,
    /// The `AGENTS.md` files they change (a channel's instructions): held for that alone when no one is named, and then
    /// decided by the channel's leads and the workspace's heads.
    #[serde(default)]
    pub instructions: Vec<String>,
}

/// One held commit: its short hash, its subject, its author (`Name (address)`), and its committer when that is not
/// the agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldCommit {
    pub id: String,
    pub subject: String,
    pub author: String,
    #[serde(default)]
    pub committer: Option<String>,
}

/// What the agent asked to read of one of the server's terminals, on a card from when it asked for those: the terminal,
/// by its name (`Terminal 2`), how many of its last lines, and whether that terminal had ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRead {
    pub session: String,
    pub lines: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
}

/// What `POST /api/agent/requests/{id}` takes: whether the agent may do what it asked.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decide {
    pub allow: bool,
}

/// What an attachment is, which decides how it is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
    File,
    Image,
    /// A voice message: played in the app, at the speed chosen, with its transcript.
    Voice,
}

/// A file sent with a message, served at `GET /api/files/{id}`. It is uploaded first (`POST /api/uploads`), then
/// posted with its message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: Id,
    pub name: String,
    pub mime: String,
    /// In bytes.
    pub size: i64,
    pub kind: AttachmentKind,
    /// A voice message's length.
    pub duration_ms: Option<i64>,
    /// A voice message's transcript (hidden by default, editable), mainly for the agents that read the chat.
    pub transcript: Option<String>,
}

/// What `PATCH /api/attachments/{id}` takes: a voice message's transcript, corrected.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditTranscript {
    pub transcript: String,
}

/// The extensions of the files shown as a page of text (a miniature and a preview of their beginning), beside Markdown
/// documents: plain text, data and code.
pub const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "text", "log", "csv", "tsv", "json", "jsonl", "ndjson", "yaml", "yml", "toml", "ini", "cfg", "conf", "xml",
    "html", "htm", "css", "scss", "js", "mjs", "cjs", "ts", "tsx", "jsx", "rs", "py", "go", "c", "h", "cpp", "hpp", "cc",
    "java", "kt", "swift", "rb", "php", "sh", "bash", "zsh", "fish", "sql", "lua", "r", "scala", "cs", "dart", "vue",
    "svelte", "tex", "srt", "vtt", "diff", "patch", "graphql", "proto", "nix", "zig", "ex", "exs", "erl", "hs", "ml",
    "clj", "el", "vim", "rst", "adoc", "org",
];

/// The playback speeds a voice message offers.
pub const VOICE_SPEEDS: [f64; 5] = [1.0, 1.5, 2.0, 2.5, 3.0];

/// Where someone stopped in a voice message, kept for them alone: `PUT /api/attachments/{id}/position` takes it (0:
/// from the start), and `GET /api/channels/{id}/voice-positions` lists theirs in a conversation (those not at the start).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoicePosition {
    /// The voice message's attachment (none in what `PUT` takes: it is in the address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<Id>,
    /// Milliseconds from its start.
    pub position_ms: i64,
}

/// What `POST /api/channels/{id}/messages` takes. A `thread_root` posts the message as a reply in that thread.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewMessage {
    /// The text, with a mark where each of its files is placed, if any is (`marks`; one not among its attachments, or
    /// of a voice message, is dropped).
    pub body: String,
    pub thread_root: Option<Id>,
    /// Attachments uploaded beforehand by the same person, sent with the message.
    #[serde(default)]
    pub attachments: Vec<Id>,
    /// In a pull request's thread: the line of its changes the reply comments on.
    #[serde(default)]
    pub anchor: Option<NewAnchor>,
}

/// How far a party has read in a place (a conversation, or a thread in it: none for its messages outside threads): the
/// newest message they have read there, and when (`GET /api/channels/{id}/reads`, and live as `Event::Read`). A mark
/// only ever moves forward. A person reads where their page shows a place in front of them, and up to what they post;
/// an agent, up to what it is given to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadMark {
    pub user_id: Id,
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    /// The message read up to.
    pub message: MessageAt,
    pub at: Timestamp,
}

/// A message as a read mark or what is new names it: its identifier, and its place in its conversation's order, the
/// moment it was posted (`Message::created_at`: no two messages share one), by which marks and messages are compared,
/// even once the message is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageAt {
    pub id: Id,
    pub at: Timestamp,
}

impl Message {
    /// It, as a read mark names it.
    pub fn at(&self) -> MessageAt {
        MessageAt { id: self.id, at: self.created_at }
    }
}

/// Where the person stands in one of their places (`Place`: a conversation outside threads, or a thread in it): the
/// newest message they have read there (their read mark; none yet), and the newest message there that is new to them
/// (not their own doing, past their mark, or with no mark, since they joined; none: none is).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceState {
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    #[serde(default)]
    pub read: Option<MessageAt>,
    #[serde(default)]
    pub newest: Option<MessageAt>,
}

impl PlaceState {
    /// The place it speaks of.
    pub fn place(&self) -> Place {
        (self.channel_id, self.thread_root)
    }
}

/// Where the person stands (`GET /api/reads`, and with the workspace), place by place: each conversation they are in
/// outside threads, and each thread there where they have a mark or something new to them. It is the person's, kept
/// on the server, so each of their devices shows the same: their read marks move live on all of them (`Event::Read`).
///
/// Everyone in a conversation follows it outside threads. A thread is the person's (`follows_thread`) when it is in a
/// direct conversation, they wrote its first message, or they have read in it (opened it, or replied: they have a
/// mark there); in a thread that is not theirs, only a reply that mentions them is new to them.
///
/// A conversation is unread (`is_unread`) while something is new to them outside threads, or one of its threads has
/// a reply new to them that is newer than the conversation as they last looked at it (its mark outside threads, which
/// moves past a thread's replies as the conversation shows: what they glanced over shows as its thread's dot, not as
/// the conversation unread).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadState {
    #[serde(default)]
    pub places: Vec<PlaceState>,
    /// When the newest message in the workspace was posted, when this was said (its place in the order: see
    /// `MessageAt`): a thread it lists nothing new in, of which the page knew nothing newer, has nothing new for the
    /// person.
    #[serde(default)]
    pub upto: Option<Timestamp>,
}

impl ReadState {
    /// Where the person stands in a place, if it is listed.
    pub fn at(&self, place: Place) -> Option<&PlaceState> {
        self.places.iter().find(|p| p.place() == place)
    }

    /// Whether something in the conversation is new to the person: outside threads, or in a thread (a reply newer than
    /// the conversation as they last looked at it).
    pub fn is_unread(&self, channel_id: Id) -> bool {
        let read = self.at((channel_id, None)).and_then(|outside| outside.read);
        self.places.iter().filter(|p| p.channel_id == channel_id).any(|p| match (p.thread_root, p.newest) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(_), Some(newest)) => read.is_none_or(|read| newest.at > read.at),
        })
    }

    /// Whether any conversation is unread.
    pub fn any_unread(&self) -> bool {
        self.places.iter().any(|p| p.thread_root.is_none() && self.is_unread(p.channel_id))
    }
}

/// What `POST /api/channels/{id}/reads` takes: the person has read the place (the conversation, or the thread in it)
/// up to this message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRead {
    #[serde(default)]
    pub thread_root: Option<Id>,
    pub message_id: Id,
}

/// What `PATCH /api/messages/{id}` takes: the new text, files uploaded beforehand by its author to add to the message
/// (a voice recording added to a note), if any, and files of the message to take off it (deleted for good), if any;
/// its other files stay with it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditMessage {
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Id>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<Id>,
}

/// What a signed-in client loads first (`GET /api/workspace`): who it is, who else is here, and the channels it can see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub me: User,
    pub users: Vec<User>,
    pub channels: Vec<Channel>,
    /// The person's channels in the order the heads set (`ChannelOrder`).
    #[serde(default)]
    pub channel_order: Vec<Id>,
    #[serde(default)]
    pub space: Space,
    /// Whether the person has a terminal on the server: an admin, when the server has them on (`POLYBIUS_TERMINAL=1`).
    #[serde(default)]
    pub terminal: bool,
    /// The powers the person holds over the server (none of them a role): admin, may update.
    #[serde(default)]
    pub powers: Powers,
    /// Every party's status, as it is now.
    #[serde(default)]
    pub statuses: Vec<PartyStatus>,
    /// What people are doing now in the conversations the person is in.
    #[serde(default)]
    pub activities: Vec<PlaceActivity>,
    /// The person's own drafts, and the drafts the others share live in the conversations the person is in, by when
    /// they began.
    #[serde(default)]
    pub drafts: Vec<Draft>,
    /// Whether the person's drafts show live to the others (else they see only that the person is typing).
    #[serde(default = "yes")]
    pub live_drafts: bool,
    /// The commit the server was built from (`dev` when an update did not build it): read each time the live
    /// connection opens, so a page learns when the server it talks to is a new version.
    #[serde(default)]
    pub version: String,
    /// Whether an update of Polybius, or a newer version of it, is out: told only to those who may update.
    #[serde(default)]
    pub update_available: bool,
    /// Where the person stands in each of their places: what is unread for them.
    #[serde(default)]
    pub read_state: ReadState,
    /// The language the person chose for the interface, on every device they use (`EditProfile::language`); none: the
    /// browser's, on each device.
    #[serde(default)]
    pub language: Option<String>,
    /// The clock the person reads times on, on every device they use (`EditProfile::clock`: `24` or `12`); none: the
    /// language's own.
    #[serde(default)]
    pub clock: Option<String>,
    /// This workspace's slug (in its addresses: `?w=<slug>`, `/api/w/<slug>/…`).
    #[serde(default)]
    pub slug: String,
    /// The workspaces the person is in, this one among them, for the switcher.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceEntry>,
}

/// What `PUT /api/parties/{user_id}/head` takes (a head): whether that person is a head of the workspace.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct HeadGrant {
    pub head: bool,
}

/// What `GET /api/version` answers: the commit the server was built from, `dev` when an update did not build it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub commit: String,
}

fn yes() -> bool {
    true
}

/// Something that went wrong in a place (a conversation, or a thread in it), as Polybius says it: how an agent's work
/// there failed. Never a message: a bar at the bottom of the place, until it is closed or the agent answers there
/// again; kept too in the workspace's error log, one file a day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub channel_id: Id,
    pub thread_root: Option<Id>,
    /// The agent whose work it was.
    pub agent_id: Id,
    /// When, in milliseconds since the Unix epoch.
    pub at: i64,
    /// What went wrong, in English (for the agents, and clients that do not know the words).
    pub text: String,
    /// The same, in Polybius's words (said in each reader's language).
    pub notice: words::Notice,
}

/// What is open in one conversation's Files for a person, the same on each of their devices: the folders open in its
/// tree of files (by their paths), whether its Data section is open and the folders open in it (by their paths in the
/// data folder). `PUT /api/me/open-folders/{conversation}` keeps it as a device changed it (its `revision` ignored);
/// the server orders the changes as they reach it, each given the person's next revision, and tells the person's pages
/// (`Event::OpenFolders`); `GET /api/me/open-folders` gives them all, by conversation. A page takes a change whose
/// revision is newer than the one it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFolders {
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub data_open: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<String>,
}

impl OpenFolders {
    /// At most this many conversations' folders kept for a person, the latest first (changed last on the server, shown
    /// last in a page).
    pub const MAX_CONVERSATIONS: usize = 100;
    /// Their size at most, in bytes, the latest conversations filling it first (one conversation at its fullest always
    /// fits, so the one in front of the person is always kept).
    pub const MAX_BYTES: usize = 64 * 1024;
    /// At most this many folders in each list.
    pub const MAX_FOLDERS: usize = 100;
    /// A longer path is not kept.
    pub const MAX_PATH: usize = 256;

    /// Whether nothing is open.
    pub fn is_empty(&self) -> bool {
        self.tree.is_empty() && !self.data_open && self.data.is_empty()
    }

    /// Whether it holds what `other` does, whatever their revisions.
    pub fn same_as(&self, other: &OpenFolders) -> bool {
        self.tree == other.tree && self.data_open == other.data_open && self.data == other.data
    }

    /// A list of folders as it is kept: each once, in order, none empty or too long, at most `MAX_FOLDERS`, the ones
    /// nearest the top first.
    pub fn tidy(folders: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut kept: Vec<String> = folders.into_iter().filter(|f| !f.is_empty() && f.len() <= Self::MAX_PATH).collect();
        kept.sort_by(|a, b| a.matches('/').count().cmp(&b.matches('/').count()).then_with(|| a.cmp(b)));
        kept.dedup();
        kept.truncate(Self::MAX_FOLDERS);
        kept.sort();
        kept
    }

    /// The same, its lists tidy.
    pub fn tidied(self) -> OpenFolders {
        OpenFolders { tree: Self::tidy(self.tree), data: Self::tidy(self.data), ..self }
    }
}

/// What the server pushes through the WebSocket (`GET /api/live`) as things happen.
// An event lives only while it is sent or applied: its size does not matter, and boxing its messages would only cost.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// What is open in a conversation's Files changed on one of the person's devices (`OpenFolders`): to them alone.
    OpenFolders {
        conversation: Id,
        opened: OpenFolders,
    },
    /// A message was posted. A reply also comes with its root, its reply count updated.
    MessagePosted {
        message: Message,
        root: Option<Message>,
    },
    MessageEdited(Message),
    MessageDeleted {
        channel_id: Id,
        id: Id,
        root: Option<Message>,
    },
    /// A channel was created or changed (its name, topic, icon, folder, members).
    ChannelUpdated(Channel),
    /// You are no longer in this channel (you left, were removed, or it was archived or deleted).
    ChannelLeft {
        channel_id: Id,
    },
    /// Someone joined the workspace.
    UserJoined(User),
    /// An agent started (`active`) or finished working on an answer in a conversation (or a thread in it).
    Thinking {
        channel_id: Id,
        thread_root: Option<Id>,
        user_id: Id,
        active: bool,
    },
    /// An agent's piece of work moved on: what it is doing now (sent as it goes, until it ends).
    AgentJob(AgentJob),
    /// An agent's piece of work ended (its answer, if any, follows as a message).
    AgentJobEnded {
        id: u64,
    },
    /// Someone changed their name, username or profile picture.
    UserUpdated(User),
    /// The space was renamed.
    SpaceUpdated(Space),
    /// Something changed in a conversation's files: `path` was created, moved or deleted, or (`content`) only its text
    /// changed, so the list of files did not.
    FolderChanged {
        channel_id: Id,
        path: String,
        #[serde(default)]
        content: bool,
    },
    /// A party's status changed (sent to everyone).
    PartyStatus(PartyStatus),
    /// Someone started (`active`) or stopped doing something in a conversation (sent to its members).
    Activity {
        activity: PlaceActivity,
        active: bool,
    },
    /// What someone writes in a place began or changed (sent to its other members, while they share it).
    Draft(Draft),
    /// A draft is gone: emptied, kept to its writer from now on, or sent (`posted`: the message it became).
    DraftEnded {
        user_id: Id,
        channel_id: Id,
        thread_root: Option<Id>,
        #[serde(default)]
        posted: Option<Id>,
    },
    /// A page's change to its writer's own draft was refused, made on an older copy than the server's (the page was away
    /// while another device wrote there, or sent it): the draft as it is now (none: it ended), for that page's box to
    /// show (sent to that page alone).
    DraftStale {
        channel_id: Id,
        thread_root: Option<Id>,
        draft: Option<Draft>,
    },
    /// A page's change to its writer's own draft was taken: the revision it made (sent to that page alone), which its
    /// next change is made on (`DraftUpdate::base`).
    DraftTaken {
        channel_id: Id,
        thread_root: Option<Id>,
        revision: u64,
    },
    /// A party read a place further (sent to the conversation's members).
    Read(ReadMark),
    /// A channel was archived, brought back or deleted, so the list of archived channels changed (sent to the heads).
    ArchivedChanged,
    /// Something went wrong in a place (sent to its members): its bar shows.
    Fault(Fault),
    /// A place's fault is gone (closed, or the agent answered there again): its bar goes.
    FaultCleared {
        channel_id: Id,
        thread_root: Option<Id>,
    },
    /// Whether an update of Polybius, or a newer version of it, is out (sent to those who may update, when a check
    /// finds it changed).
    UpdateAvailable {
        available: bool,
    },
    /// An update or a rollback of Polybius started, whoever started it (sent to those who may update, in every
    /// workspace): the Server view's Updates card follows it from then on.
    UpdateUnderWay,
    /// The channels' order changed, or a channel joined it (sent to each person with their own channels in it).
    ChannelOrder(ChannelOrder),
    /// The powers of the one told changed (sent to them alone): they were made an admin, or let update Polybius, or
    /// no longer.
    PowersChanged(Powers),
    /// The one told turned their suggestions in the message box off, or on again (sent to them alone, so that every
    /// device of theirs follows at once).
    SuggestionsChanged(Suggestions),
    /// The one told kept a search in their history, or forgot one or all: their latest searches now, the latest first
    /// (sent to them alone, so that every device of theirs follows at once).
    SearchHistory(RecentSearches),
    /// The one told pinned, unpinned, or opened a repository file: their pinned and recent files now (sent to them
    /// alone, so that every device of theirs follows at once).
    UserFiles(UserFiles),
    /// Someone was made an admin, or no longer: the admins now (sent to the admins, and to whoever is no longer one).
    AdminsChanged(Vec<Id>),
    /// The workspaces of the one told changed (sent to them alone, in every workspace they are in): they joined one, or
    /// one was made, renamed or given another icon.
    WorkspacesChanged(Vec<WorkspaceEntry>),
    /// A person's devices changed: one was added, renamed, given another kind or forgotten, opened or closed, or shows
    /// another theme (sent to everyone, who read the list again if they show it).
    DevicesChanged {
        user_id: Id,
    },
    /// A terminal on the server opened, or closed or ended (sent to the admins, whose devices read the list again).
    TerminalsChanged,
    /// A list of tickets changed: a ticket added, edited, moved, started, waiting, patched (a temporary solution landed),
    /// done or dropped (sent to every person; the event says only which list, and those who show it read it again, as
    /// they may see it).
    TicketsChanged {
        /// The channel whose list it is; none for the workspace's.
        channel_id: Option<Id>,
    },
    /// An agent's browser tabs changed: one opened, closed, renamed, shared, or went to another page (sent to those who
    /// may watch them, who read the agent's list again if they show it).
    BrowserTabsChanged {
        agent: Id,
    },
    /// A call began or changed in a conversation (sent to its people, and to each page as its live connection opens,
    /// for the calls under way in its person's conversations).
    CallChanged(Call),
    /// A conversation's call ended (sent to its people).
    CallEnded {
        channel_id: Id,
    },
    /// This page is in the conversation's call now, as `leg` (sent to that page alone): it offers to connect to each of
    /// the `others` already there; those who come after offer to it.
    CallJoined {
        channel_id: Id,
        leg: u64,
        others: Vec<u64>,
    },
    /// What another leg of a call said to this page (sent to it alone): a WebRTC offer, answer or candidate, as sent.
    CallRelay {
        channel_id: Id,
        from: u64,
        data: String,
    },
}

/// A channel's data folder (`GET /api/channels/{id}/data`, its people only): the place for its large, changing files
/// that do not belong in git (training runs, model binaries, logs, datasets), outside its repository and never
/// committed. Its people read it (`DataListing`); the agent writes there for those who may change the channel, and the
/// server's own programs at its path. Made when it is first used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataFolder {
    /// Where it is on the server, which is where the agent sees it too: said to the admins only (empty for others).
    #[serde(default)]
    pub path: String,
    pub exists: bool,
    /// What its files weigh together, in bytes, and how many there are.
    pub size: u64,
    pub files: u64,
}

/// One entry of a folder in a channel's data folder: a folder or a file (links and the like are not listed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataEntry {
    pub name: String,
    pub folder: bool,
    /// A file's size in bytes (a folder's: 0).
    pub size: u64,
    pub modified: Timestamp,
}

/// What a folder of a channel's data folder holds (`GET /api/channels/{id}/data/list?path=`, `path` relative to the
/// data folder, empty for its top): its folders, then its files, by name, `MAX_DATA_ENTRIES` at most, with how many
/// more were left out. A file downloads from `GET /api/channels/{id}/data/file?path=`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataListing {
    pub entries: Vec<DataEntry>,
    #[serde(default)]
    pub left_out: u64,
}

pub const MAX_DATA_ENTRIES: usize = 2000;

/// What an entry of a conversation's files is, which decides how it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Folder,
    /// A Markdown note (`.md`).
    Note,
    /// A whiteboard (`.excalidraw`).
    Drawing,
    /// A PDF document (`.pdf`), opened in the browser's own viewer.
    Pdf,
    /// A page (`.html`, `.htm`): shown in a sandboxed frame of its own, and edited as text like a note.
    Page,
    /// Anything else (an image, code), served as it is.
    File,
}

/// An entry of a conversation's files, as its repository's main branch holds them (`GET /api/channels/{id}/tree`).
/// Paths are relative to the repository's top, with `/` between names; the icon is one people gave it, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    pub size: i64,
    #[serde(default)]
    pub icon: Option<String>,
}

/// What `PUT /api/channels/{id}/icon` takes: a file's or a folder's icon (a Solar icon as `style/name`), or none.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetIcon {
    pub path: String,
    #[serde(default)]
    pub icon: Option<String>,
}

/// A note's or a drawing's text (`GET /api/channels/{id}/note?path=`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteContent {
    pub path: String,
    pub content: String,
    /// The version read (git's id of the file's content), which a save is checked against.
    pub version: String,
}

/// What `PUT /api/channels/{id}/note?path=` takes. With `base_version`, the save is refused (409) if the file changed
/// since that version was read, so one writer doesn't silently overwrite another.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveNote {
    pub content: String,
    #[serde(default)]
    pub base_version: Option<String>,
    /// Create the file, refusing (409) if one of that name exists, rather than write over it.
    #[serde(default)]
    pub create: bool,
}

/// What `POST /api/channels/{id}/folders` takes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewFolder {
    pub path: String,
}

/// What `POST /api/channels/{id}/move` takes: renames or moves an entry within the folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveEntry {
    pub from: String,
    pub to: String,
    /// In the notes' folder (`.polybius`), where it goes among what is beside it there: before the entry of this name,
    /// or last if none. With `to` the same as `from`, only that changes (a note dragged up or down).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// What `GET /api/push` answers: the server's public key, which a device's push subscription is made with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushKey {
    pub public_key: String,
}

/// What `POST /api/push/test` answers once the test notification was handed to each device's push service: how each
/// answered, to tell why one does not arrive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTested {
    /// The devices whose push service took it (it shows unless the device holds it back).
    pub accepted: u32,
    /// The devices their push service no longer knows: forgotten (their notifications must be turned on again).
    pub gone: u32,
    /// What the push services that refused it said (`web.push.apple.com: 403 BadJwtToken`).
    pub refused: Vec<String>,
    /// The devices whose push service could not be reached.
    pub unreachable: u32,
}

/// A device's push subscription (`POST /api/push/subscriptions`), as the browser gives it: where to send, and the
/// keys that encrypt what is sent (base64url).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// A device that no longer wants notifications (`DELETE /api/push/subscriptions`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushEndpoint {
    pub endpoint: String,
}

/// A channel's repository, on the server that runs Polybius: cloned, pulled and pushed at `/git/{name}.git` with a
/// Polybius account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// Its name, unique in the space (its address is `/git/{name}.git`).
    pub name: String,
}

/// A branch or a tag, and the commit it points to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRef {
    pub name: String,
    pub commit: String,
    pub time: Timestamp,
    pub summary: String,
}

/// What `GET /api/channels/{id}/repository` answers for a hosted repository: how to reach it, and its branches and
/// tags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryView {
    pub repository: Repository,
    /// The branch shown first (where `HEAD` points), once there is one.
    pub default_branch: Option<String>,
    /// The branch `HEAD` names, the repository's main branch, even before it has a commit (where its first file goes).
    #[serde(default)]
    pub head: Option<String>,
    pub branches: Vec<GitRef>,
    pub tags: Vec<GitRef>,
}

/// What an entry of a repository's tree is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeEntryKind {
    Folder,
    File,
    /// A symbolic link (its target is its content).
    Link,
    /// Another repository, at a commit.
    Submodule,
}

/// An entry of a folder of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub name: String,
    pub kind: TreeEntryKind,
    /// A file's size, in bytes.
    pub size: Option<i64>,
}

/// A commit, in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSummary {
    pub id: String,
    /// Its message's first line.
    pub summary: String,
    pub author: String,
    pub time: Timestamp,
    /// Who committed it, if not its author (the agent, for whoever asked).
    #[serde(default)]
    pub committer: Option<String>,
    /// The party who wrote it, when its author's address is one of a party's (their GitHub account's, or their
    /// username at the server's host): shown with their picture and name, its commit notice posted as theirs.
    #[serde(default)]
    pub author_id: Option<Id>,
    /// The party who committed it, when another than its author and known.
    #[serde(default)]
    pub committer_id: Option<Id>,
}

/// What `GET /api/channels/{id}/repository/tree?rev=&path=` answers: a folder at a commit, with the latest commit
/// that changed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// The commit `rev` names.
    pub commit: String,
    pub path: String,
    /// The latest commit that changed this folder.
    pub last: Option<CommitSummary>,
    /// Folders first, then files, each in name order.
    pub entries: Vec<TreeEntry>,
}

/// What `GET /api/channels/{id}/repository/commits?rev=&path=&skip=` answers: a page of history, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitPage {
    pub commits: Vec<CommitSummary>,
    pub more: bool,
}

/// How a commit changed a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    /// A file became a link, or the other way round.
    Retyped,
}

/// A file a commit changed, with its patch (the changed lines, in git's unified format).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    /// Where it was before a rename or a copy.
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    /// Lines added and removed; none for a binary file.
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    /// The patch's hunks; none for a binary file, or one too long to show.
    pub patch: Option<String>,
}

/// What `GET /api/channels/{id}/repository/commits/{id}` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub id: String,
    pub summary: String,
    /// The rest of its message, after the first line.
    pub body: String,
    pub author: String,
    pub time: Timestamp,
    /// Who committed it, if not its author.
    pub committer: Option<String>,
    /// The parties who wrote and committed it, when known (as in `CommitSummary`).
    #[serde(default)]
    pub author_id: Option<Id>,
    #[serde(default)]
    pub committer_id: Option<Id>,
    pub parents: Vec<String>,
    /// Compared with its first parent.
    pub files: Vec<FileChange>,
    /// Whether some files or patches were left out (too many, or too long).
    pub truncated: bool,
}

/// A branch or a tag a push created, moved or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefUpdate {
    /// The branch's or the tag's name.
    pub name: String,
    pub tag: bool,
    /// Where it pointed before (none: created).
    pub before: Option<String>,
    /// Where it points now (none: deleted).
    pub after: Option<String>,
    /// Whether history was rewritten (the commit before is no longer in it).
    pub forced: bool,
    /// The commits it brought, newest first (at most twenty).
    pub commits: Vec<CommitSummary>,
    /// How many commits it brought in all.
    pub total: i64,
}

/// A push to a channel's repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Push {
    pub repository: String,
    pub refs: Vec<RefUpdate>,
    /// How many more branches and tags it changed, left out of `refs` (a push of hundreds is described in part).
    #[serde(default)]
    pub more: i64,
    /// The pull request it merged, when it is a merge made in Polybius.
    #[serde(default)]
    pub merged: Option<PullRef>,
    /// Who made the change (pushed it, merged it, or had the agent's work landed): its record is told as from the
    /// author of its commits, who may be someone else. None in records from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<Id>,
}

/// A pull request, as something else names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRef {
    pub id: Id,
    pub number: i64,
    pub title: String,
}

/// Where a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullState {
    Open,
    Merged,
    Closed,
}

/// What a reviewer says of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approved,
    ChangesRequested,
}

/// A member's review of a pull request: the latest verdict each one gave, and the commit it was given on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub user_id: Id,
    pub verdict: Verdict,
    pub commit: String,
    pub at: Timestamp,
}

/// A pull request: a branch of a channel's hosted repository proposed for another (its target), opened as a card in
/// the channel's conversation, discussed and reviewed in that card's thread, and merged from Polybius.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub id: Id,
    pub channel_id: Id,
    /// Its number in the channel's repository (`#3`).
    pub number: i64,
    /// Its card in the conversation.
    pub message_id: Id,
    pub author_id: Id,
    pub title: String,
    /// What it is for, in Markdown.
    pub body: String,
    /// The branch proposed, and the branch it would go into.
    pub source: String,
    pub target: String,
    pub state: PullState,
    pub reviews: Vec<Review>,
    pub merged_by: Option<Id>,
    /// The commit its target pointed to once it was merged.
    pub merge_commit: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// What `POST /api/channels/{id}/pulls` takes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewPull {
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub source: String,
    pub target: String,
}

/// What `PATCH /api/pulls/{id}` takes: a new title or description (its author, or one of the channel's leads, or a head), or a new state (closed,
/// or open again), each only if given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditPull {
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<PullState>,
}

/// What `POST /api/pulls/{id}/reviews` takes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewReview {
    pub verdict: Verdict,
}

/// How a pull request is merged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    /// A merge commit joining both histories.
    #[default]
    Merge,
    /// All its commits as one, on top of the target.
    Squash,
}

/// What `POST /api/pulls/{id}/merge` takes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MergePull {
    #[serde(default)]
    pub method: MergeMethod,
}

/// Whether a branch can be merged into another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Mergeable {
    /// Without conflict.
    Clean,
    /// Not without resolving these files.
    Conflicts { files: Vec<String> },
    /// The target has everything already.
    Nothing,
    /// One of the branches no longer exists.
    Missing,
}

/// What `GET /api/channels/{id}/repository/compare?target=&source=` answers: what a branch would bring to another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compare {
    /// The commits compared: where the branches part, and the tip of the proposed one.
    pub base: String,
    pub head: String,
    /// The commits it would bring, newest first.
    pub commits: Vec<CommitSummary>,
    pub more_commits: bool,
    pub files: Vec<FileChange>,
    /// Whether some files or patches were left out (too many, or too long).
    pub truncated: bool,
    pub mergeable: Mergeable,
}

/// What `GET /api/pulls/{id}` answers: the pull request, and what it brings (none once its branches are gone).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullView {
    pub pull: PullRequest,
    pub compare: Option<Compare>,
}

/// The version of a file a line of a patch belongs to: the one before the changes (a line removed), or the one after
/// them (a line added, or kept around the changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Old,
    New,
}

/// What a line of a patch does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Kept,
    Added,
    Removed,
}

/// A line of a patch, as a comment quotes it: what it does, its numbers before and after, and its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchLine {
    pub kind: LineKind,
    pub old: Option<i64>,
    pub new: Option<i64>,
    pub text: String,
}

/// Where a comment on a pull request's changes stands: a line of one of its files, in the version of the file it was
/// written on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineAnchor {
    pub pull_id: Id,
    /// The file's path in that version (before a rename, for a line removed).
    pub path: String,
    pub side: Side,
    pub line: i64,
    /// The commit whose version of the file holds the line: where the branches parted (`Old`), or the proposed
    /// branch's tip (`New`), as they stood.
    pub commit: String,
    /// The patch's lines up to it: a few before, then the line itself.
    pub excerpt: Vec<PatchLine>,
}

/// What a comment on a line says of its place: the changes it was written on (where the branches parted, and the tip
/// of the proposed one), the file there, and the line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAnchor {
    pub base: String,
    pub head: String,
    /// The file's path in the version holding the line (before a rename, for a line removed).
    pub path: String,
    pub side: Side,
    pub line: i64,
}

/// What `GET /api/pulls/{id}/comments?base=&head=` answers, for each comment on a line of the pull request's changes:
/// the comment, and its line in the changes asked about (same file, same side), which it followed through the later
/// commits; none if that line changed since it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineComment {
    pub message: Message,
    pub line: Option<i64>,
}

/// What `GET /api/pulls/{id}/conflicts` answers: the files that conflict when the target (at the commit `target`) is
/// merged into the pull request's branch (at `source`); none once it merges cleanly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullConflicts {
    pub target: String,
    pub source: String,
    pub files: Vec<ConflictFile>,
    /// What git said, when it stopped on what concerns no file in particular (a folder renamed two ways): the merge is
    /// then committed as git leaves it.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// A file that conflicts: its versions on the target, on the pull request's branch and where they part (none where the
/// file is not), and, when both versions are text, the two merged as far as git could, in pieces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictFile {
    pub path: String,
    pub base: Option<FileVersion>,
    pub target: Option<FileVersion>,
    pub source: Option<FileVersion>,
    pub pieces: Option<Vec<MergePiece>>,
    /// What git said of it, when the versions alone do not tell (the branches named in it).
    #[serde(default)]
    pub note: Option<String>,
}

/// A version of a file: its mode (`100644`, `100755`, `120000` a link, `160000` another repository) and its size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    pub mode: String,
    pub size: i64,
}

/// A piece of a file merged: lines both versions agree on, or a conflict between them (with the lines as they were
/// where the branches part, if any). Each text keeps its lines' ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MergePiece {
    Same { text: String },
    Conflict { target: String, source: String, base: String },
}

/// What `POST /api/pulls/{id}/resolve` takes: how each file that conflicts is resolved, for the commits the conflicts
/// were read at. The resolution is committed to the pull request's branch, as a merge of the target into it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvePull {
    pub target: String,
    pub source: String,
    pub files: Vec<Resolution>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub path: String,
    pub resolved: Resolved,
}

/// A file resolved: written with this text (a file both branches have), kept as one of its versions, or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "snake_case")]
pub enum Resolved {
    Text { text: String },
    Target,
    Source,
    Base,
    Deleted,
}

/// One change to a repository's files, made from Polybius (a phone has no git).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FileEdit {
    /// A file written, new or replaced: with its text, or with a file uploaded beforehand (`blob`, the id that
    /// `POST /api/channels/{id}/repository/blobs` answered).
    Write {
        path: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        blob: Option<String>,
        /// Whether it must be a new file: refused if one is there already (else it is replaced).
        #[serde(default)]
        new: bool,
    },
    Delete {
        path: String,
    },
    /// A file moved or renamed as it is.
    Move {
        from: String,
        to: String,
    },
}

/// What `POST /api/channels/{id}/repository/commits` takes: changes to files, committed as one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCommit {
    /// The branch the changes were made on.
    pub branch: String,
    /// The commit they were made on (the branch's tip when they began); none for the first commit of an empty
    /// repository. If the branch moved since, the commit goes on top of it, unless the same files changed meanwhile.
    pub base: Option<String>,
    /// A branch to make for them instead, from `branch` (to propose them in a pull request).
    #[serde(default)]
    pub new_branch: Option<String>,
    pub message: String,
    pub changes: Vec<FileEdit>,
}

/// What it answers: the commit made, and the branch it is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Committed {
    pub branch: String,
    pub commit: CommitSummary,
}

/// What `POST /api/channels/{id}/repository/blobs` answers: the uploaded file, kept in the repository until a commit
/// uses it (else git forgets it after a while).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedBlob {
    pub id: String,
}

/// A backup of the workspace: its folder's name (its date, in UTC), when it was made, and how much it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    pub name: String,
    pub made_at: Timestamp,
    pub size: i64,
}

/// What `GET /api/backups` answers (admins only): where backups go (none: no backups), how many are kept, the backups
/// there (newest first), whether one is being made, and what went wrong with the last attempt, if anything did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backups {
    pub folder: Option<String>,
    pub keep: i64,
    pub backups: Vec<Backup>,
    pub running: bool,
    pub problem: Option<String>,
}

/// What `PUT /api/backups` takes: where backups go (an empty one: no backups), and how many are kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditBackups {
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub keep: Option<i64>,
}

/// A tool that comes with Polybius, as the settings show it (Server → Settings → Tools): its name and title, whether it
/// is always on (Polybius needs it), from the system's packages, on (given to the agents' containers), there (installed,
/// or on the system), the version in use and those installed, whether it takes a key, and that key's hint (never the
/// key: it is used only outside the containers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolState {
    pub name: String,
    pub title: String,
    pub always: bool,
    pub system: bool,
    pub on: bool,
    pub installed: bool,
    pub version: Option<String>,
    #[serde(default)]
    pub versions: Vec<String>,
    pub takes_key: bool,
    pub key_hint: Option<String>,
}

/// What `GET /api/tools` answers (admins only): every tool, when their versions were last checked, whether they are
/// being updated, and what failed the last time, if anything did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    pub tools: Vec<ToolState>,
    pub checked_at: Option<Timestamp>,
    pub updating: bool,
    pub problem: Option<String>,
}

/// What `PUT /api/tools` takes, for the tool `name`: turned on or off, its key given (empty: removed), each if given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditTool {
    pub name: String,
    #[serde(default)]
    pub on: Option<bool>,
    #[serde(default)]
    pub key: Option<String>,
}

/// Where the archive is (`GET` and `PUT /api/archive-folder`, admins only): the folder of Polybius's own that files and
/// folders taken out of a channel's repository are kept in (none: no archive, and nothing can be archived).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveFolder {
    #[serde(default)]
    pub folder: Option<String>,
}

/// What `POST /api/channels/{id}/entry/archive?path=` answers: the path taken out of the repository, and where it is
/// kept in the archive, on the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archived {
    pub path: String,
    pub kept: String,
}

/// Whether an agent may archive files and folders of the channels its asker may change (`GET` and `PUT
/// /api/agents/{id}/archiving`, the heads; off until a head turns it on): its `archive` tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentArchiving {
    pub on: bool,
}

/// One of the build folders Polybius cleans (only those it builds in itself, each a Cargo target folder): its name (the
/// copy it builds, or `updates` for the folder updates build Polybius in), whether it is the updates' one, where it is
/// on the server (in the workspace's folder if it is there, `channels/notes/copies/claude@cache`, else in full), what
/// it holds now, and when it was last built in (none if it holds nothing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildFolder {
    pub name: String,
    pub updates: bool,
    pub path: String,
    pub size: i64,
    #[serde(default)]
    pub used_at: Option<Timestamp>,
}

/// A clean of the build folders: when it was, how much it freed, how many pieces it removed, whether it cleaned the
/// folder updates build in (the next update then takes longer), and whether someone asked for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildClean {
    pub at: Timestamp,
    pub freed: i64,
    pub removed: u32,
    #[serde(default)]
    pub updates: bool,
    #[serde(default)]
    pub asked: bool,
}

/// What `GET /api/builds` answers (the admins only): whether Polybius cleans its build folders by itself (once a day at
/// a quiet moment, and after each update), what it removes (what was not used for `unused_days`) and how large it lets
/// each folder grow (`limit_gb`), what the folders hold now (and in all), the last clean, and whether one is under way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Builds {
    pub on: bool,
    pub unused_days: u32,
    pub limit_gb: u32,
    pub size: i64,
    pub folders: Vec<BuildFolder>,
    #[serde(default)]
    pub last: Option<BuildClean>,
    #[serde(default)]
    pub cleaning: bool,
}

/// What `PUT /api/builds` takes (the admins only): each setting given.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditBuilds {
    #[serde(default)]
    pub on: Option<bool>,
    #[serde(default)]
    pub unused_days: Option<u32>,
    #[serde(default)]
    pub limit_gb: Option<u32>,
}

/// What the settings offer for the build folders: how many days unused before a piece goes, and how large a folder may
/// grow, in gigabytes (1,024³ bytes, as sizes are shown). The server takes any value within the bounds.
pub const BUILD_UNUSED_DAYS: [u32; 5] = [3, 7, 14, 30, 90];
pub const DEFAULT_BUILD_UNUSED_DAYS: u32 = 14;
pub const MAX_BUILD_UNUSED_DAYS: u32 = 365;
pub const BUILD_LIMITS_GB: [u32; 5] = [5, 10, 20, 50, 100];
pub const DEFAULT_BUILD_LIMIT_GB: u32 = 20;
pub const MAX_BUILD_LIMIT_GB: u32 = 10_000;

/// What `GET /api/agents/at-once` answers (the admins only): how many agents may be at work at once on the server, all
/// its workspaces together (`limit`: none, the default, for no limit), and how many are at work now. Changed, it applies
/// at once; lowered, it stops no work under way: the next one waits until fewer are at work, and says so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentsAtOnce {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub at_work: u32,
}

/// What `PUT /api/agents/at-once` takes (the admins only): the limit, or none for no limit.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct EditAgentsAtOnce {
    #[serde(default)]
    pub limit: Option<u32>,
}

/// A commit of Polybius's source, as the Updates card shows it: its id, its message's first line, its author and
/// when it was made (empty, or none, when they are not known yet).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCommit {
    pub id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub at: Option<Timestamp>,
}

/// Where an update (or a rollback) stands: nothing under way, a step of one (with the commit it brings and when it
/// started), or the last one failed (why, and the last lines of its log).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Running {
        commit: Option<String>,
        step: String,
        started_at: Timestamp,
        /// The step's words, for the reader's language (`step` is them in English); none from before they were kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<words::Words>,
    },
    Failed {
        commit: Option<String>,
        problem: String,
        log: String,
        at: Timestamp,
    },
}

/// The version running: the commit it was built from, what it followed (a version branch, `dev`, a tag), and when it
/// was built (else when it was put in place); each none when it is not known (a build made by hand).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningVersion {
    pub commit: Option<String>,
    pub follows: Option<String>,
    pub built_at: Option<Timestamp>,
}

/// The last thing said about an update or a rollback ("Updated to v1 · abc1234"), and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNotice {
    pub text: String,
    pub at: Timestamp,
    /// What it says, for the reader's language (`text` is it in English); none from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<words::Words>,
}

/// Where Polybius updates from: the project's signed releases (the default for a new installation: it downloads the
/// release's archive for its machine and checks its signature, building nothing), or developer mode (a git repository,
/// a folder on the server or any git address, whose branch or tag it builds on the server).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    #[default]
    Releases,
    Developer,
}

/// What `GET /api/updates` answers (the admins, and those an admin lets update): where Polybius updates from (its
/// releases, from the repository `releases`; or in developer mode the git source `source`) and what it follows there
/// (a version `vN`, a tag `vN-phase.i`, and in developer mode `dev` or another branch), the version running, the newest
/// commit (or release, `release`, its tag) of what it follows when the last check found it, whether that is an update,
/// the new commits (newest first, the first few; none for a release) and how many there are in all, the newer versions
/// out (newer versions when it follows one, newer tags when it follows a tag), what can be followed, the last check
/// (when, whether one runs now, why it failed), where an update stands, the last notice, why updates are managed
/// outside Polybius here (a package manager), the commit a rollback would put back and whether there is one, and why
/// an update cannot start, if it cannot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Updates {
    #[serde(default)]
    pub mode: UpdateMode,
    #[serde(default)]
    pub releases: String,
    #[serde(default)]
    pub release: Option<String>,
    pub source: String,
    pub follows: String,
    pub running: RunningVersion,
    pub target: Option<UpdateCommit>,
    pub available: bool,
    #[serde(default)]
    pub commits: Vec<UpdateCommit>,
    pub count: Option<i64>,
    /// The commit the running version was built from is not in the history of what is followed (that history was
    /// rewritten, say): no commits are listed, and an update installs what is followed.
    #[serde(default)]
    pub outside_history: bool,
    /// What is followed is in the running version's history, older than it: an update goes back to it.
    #[serde(default)]
    pub going_back: bool,
    #[serde(default)]
    pub newer: Vec<String>,
    #[serde(default)]
    pub choices: Vec<String>,
    pub checked_at: Option<Timestamp>,
    #[serde(default)]
    pub checking: bool,
    pub check_problem: Option<String>,
    pub state: UpdateState,
    pub notice: Option<UpdateNotice>,
    pub managed: Option<String>,
    pub previous: Option<String>,
    pub can_roll_back: bool,
    pub problem: Option<String>,
    /// How often Polybius checks what it follows, in minutes, as where it comes from calls for: a folder on the server
    /// every minute, a remote source every 2, the releases every 60. It only shows what it finds: an update starts only
    /// when asked.
    #[serde(default)]
    pub every_minutes: u32,
}

/// What `PUT /api/updates/grants/{user_id}` takes (the admins only): whether that party may update Polybius.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateGrant {
    pub may_update: bool,
}

/// What `PUT /api/updates` takes, each only if given: where Polybius updates from, its releases or developer mode, the
/// repository whose releases it installs, and developer mode's source (these three the admins' only; an address left
/// empty: the default), what is followed (empty: the default).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditUpdates {
    #[serde(default)]
    pub mode: Option<UpdateMode>,
    #[serde(default)]
    pub releases: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub follows: Option<String>,
}

/// One of a setting's choices: what is stored, and what people read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// A kind of model provider (see `AgentSetup`): what is stored, what people read, the address it has unless another is
/// given (none: one must be), and whether it needs an API key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderKind {
    pub id: String,
    pub label: String,
    pub url: Option<String>,
    pub needs_key: bool,
}

/// What an agent's requests to its models took in the last days (`GET /api/agents/{id}/usage`, a head; and its own,
/// in its `session` tool): each day's, and the places that took the most.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUsage {
    pub days: Vec<UsageDay>,
    pub places: Vec<UsagePlace>,
}

/// One day of an agent's requests (`2026-11-19`, UTC): how many, the tokens they read (anew, from the cache, into it),
/// of which from the cache, the tokens they wrote out, and how many were its subagents', with their tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageDay {
    pub day: String,
    pub requests: u64,
    pub read: u64,
    pub cache_read: u64,
    pub written: u64,
    pub subagent_requests: u64,
    pub subagent_tokens: u64,
}

/// One place's share of an agent's requests: the place as the agent names it (`@ada`, `#design`), its conversation and
/// thread, and what its requests took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsagePlace {
    pub place: String,
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    pub requests: u64,
    pub read: u64,
    pub written: u64,
    pub subagent_tokens: u64,
}

/// An agent's usage limits on the Claude account it is signed in with (`GET /api/agents/{id}/limits`, a head): each of
/// its windows, as Claude Code reports them for that account; none when it has none (an API key, an account without a
/// subscription), with what Claude Code said instead (`problem`). Asked of Claude Code at most every few minutes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLimits {
    pub limits: Vec<UsageLimit>,
    #[serde(default)]
    pub problem: Option<String>,
    /// When it was asked (milliseconds since 1970).
    #[serde(default)]
    pub asked: i64,
    /// The address of the Claude account it is signed in to, as Claude Code says it.
    #[serde(default)]
    pub account: Option<String>,
}

/// One window of an account's usage limit: the 5-hour one (`session`), the week's for all models (`week`), or the
/// week's for one model (`model`, its name in `model`); the share of it used, in percent, and when it starts again
/// (milliseconds since 1970), when Claude Code says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimit {
    pub window: String,
    #[serde(default)]
    pub model: Option<String>,
    pub used: u32,
    #[serde(default)]
    pub resets: Option<i64>,
}

/// One's suggestions in the message box (`GET /api/suggestions`): whether the person asking turned them off for
/// themselves (they are on for everyone otherwise).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestions {
    pub off_for_me: bool,
}

/// What `PUT /api/suggestions` changes, if given: whether the person asking turns them off for themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditSuggestions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_for_me: Option<bool>,
}

/// What `POST /api/channels/{id}/suggest` takes: the place (a thread's first message, else the conversation) and what
/// is written so far (up to the caret, which is at its end).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestFor {
    #[serde(default)]
    pub thread_root: Option<Id>,
    pub text: String,
}

/// What comes next, as suggested: the likeliest first, then the others, `SUGGESTED` at most (none: nothing to suggest).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    #[serde(default)]
    pub choices: Vec<SuggestedWord>,
}

/// One word suggested: as it shows (`word`: the word under way finished, or the next word), and what taking it adds
/// after the text as it is (`rest`: the rest of the word under way, or the next word after a space where it needs one).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedWord {
    pub word: String,
    pub rest: String,
}

/// How many words are suggested at once, at most.
pub const SUGGESTED: usize = 3;

/// What `GET /api/agents/{id}/models` answers: the models an agent's own provider lists, those of them its harness
/// cannot speak with yet (shown with why, never chosen), or why it could not be asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModels {
    pub models: Vec<Choice>,
    #[serde(default)]
    pub unspoken: Vec<UnspokenModel>,
    pub problem: Option<String>,
}

/// A model a provider lists that Polybius's harness cannot speak with yet: what is stored, what people read, and the
/// APIs it speaks (none of them the harness's), as its provider names them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnspokenModel {
    pub id: String,
    pub label: String,
    pub apis: Vec<String>,
}

/// A harness an agent can work through (see `AgentSetup`): what is stored, and what people read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessChoice {
    pub id: String,
    pub label: String,
}

/// What `GET /api/agents/{id}/setup` answers (heads only): the agent, what it answers through, the harness it works
/// through and
/// the harnesses (none when it does not work in the workspace), the model it uses and how hard it thinks (its effort:
/// none means the backend's own default), the choices for both (no models: any model the backend knows, written out),
/// and whether it can work in the workspace (if not, why).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSetup {
    pub name: String,
    pub username: String,
    pub backend: String,
    #[serde(default)]
    pub harness: String,
    #[serde(default)]
    pub harnesses: Vec<HarnessChoice>,
    /// Through Polybius's own harness, its own provider: its kind (one of `provider_kinds`), its address (shown for a
    /// kind that has none of its own), and a hint of its key (its last four characters; the key is never sent back).
    #[serde(default)]
    pub provider_kind: Option<String>,
    #[serde(default)]
    pub provider_kinds: Vec<ProviderKind>,
    #[serde(default)]
    pub provider_url: Option<String>,
    #[serde(default)]
    pub key_hint: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub models: Vec<Choice>,
    pub efforts: Vec<Choice>,
    pub works: bool,
    pub problem: Option<String>,
    /// Whether it is signed in to its harness's account on its own (always, for an API), whether an admin can sign it
    /// in here, and out; and that account's name (`Claude`, `ChatGPT`, `Google`; none for an API).
    pub signed_in: bool,
    pub can_sign_in: bool,
    #[serde(default)]
    pub can_sign_out: bool,
    #[serde(default)]
    pub account: Option<String>,
    /// What it says of a model or an effort chosen for it that its account no longer offers (it works with the default
    /// then), in the server's words.
    #[serde(default)]
    pub outdated: Option<words::Words>,
    /// Its account.
    pub id: Id,
    /// Whether it is the workspace's first agent, the one the server's configuration sets up: its handle is the
    /// configuration's, and it cannot be removed here.
    #[serde(default)]
    pub first: bool,
}

/// What `POST /api/agents` takes (a head): a new agent's name, its handle, and the harness it works through (none:
/// Claude Code).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAgent {
    pub name: String,
    pub username: String,
    #[serde(default)]
    pub harness: Option<String>,
}

/// What `PATCH /api/agents/{id}` takes (a head): an agent's new handle (its name is changed as any party's is).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameAgent {
    pub username: String,
}

/// What `POST /api/agents/{id}/remove` takes (a head): whether the agent's memory goes with it, or is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveAgent {
    #[serde(default)]
    pub erase_memory: bool,
}

/// What `POST /api/agents/{id}/sign-in` answers: the page where an admin signs the agent in to its harness's account
/// (Claude's and Google's give a code to paste back; OpenAI's takes Codex's `code`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSignIn {
    pub url: String,
    /// Codex's one-time code, to enter on OpenAI's page (the other pages give a code to paste back instead).
    #[serde(default)]
    pub code: Option<String>,
}

/// What `POST /api/agents/{id}/sign-in/code` takes: the code Claude's or Google's page gave (empty for Codex).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentCode {
    pub code: String,
}

/// Where a ticket is: waiting its turn in the list, being worked on, or held up (by a person, a card, another agent:
/// `Ticket::waiting_on` says what).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    #[default]
    Open,
    UnderWay,
    Waiting,
}

impl TicketState {
    /// As it is kept, and as the agents' tools say it.
    pub fn as_str(self) -> &'static str {
        match self {
            TicketState::Open => "open",
            TicketState::UnderWay => "under way",
            TicketState::Waiting => "waiting",
        }
    }
}

/// How a ticket left its list: its work done (landed), or dropped (no longer wanted, or not to be done).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketOutcome {
    Done,
    Dropped,
}

/// A ticket: something a person asked to be done, in a ranked list, a channel's or the workspace's (`GET /api/tickets`,
/// one by its identifier with `GET /api/tickets/{id}`, and `Event::TicketsChanged` as lists change). The open ones are
/// ranked from 1 (done first) to the list's length, with no gap; a new one goes last, unless a head (or, in a channel's
/// list, one of its leads) places it. A ticket done or dropped leaves the list (its rank is then 0) and is kept, with
/// how it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    /// Its identifier, made as it is added and never changed: twelve lowercase letters and digits, never a number, so
    /// that it never reads as its rank. Its link is `/?t=<id>`.
    pub id: Id,
    /// The channel whose list it is in; none for the workspace's list.
    pub channel_id: Option<Id>,
    pub rank: u32,
    pub title: String,
    /// What is asked, in full (Markdown); may be empty when the title says it all.
    pub text: String,
    /// Who asked for it.
    pub asked_by: Id,
    /// Who put it in the list: the person who asked, or an agent for them.
    pub added_by: Id,
    pub created_at: Timestamp,
    /// The message it was asked in, if any.
    pub message_id: Option<Id>,
    pub state: TicketState,
    /// The agent working on it (once one started it), and when it last took it up.
    pub agent_id: Option<Id>,
    pub started_at: Option<Timestamp>,
    /// What it waits for, while waiting.
    pub waiting_on: String,
    pub updated_at: Timestamp,
    /// Once it left the list: how, by whom, when, and what was said (what landed, or why it was dropped).
    pub outcome: Option<TicketOutcome>,
    pub closed_by: Option<Id>,
    pub closed_at: Option<Timestamp>,
    pub note: String,
    /// A temporary solution landed while the final one is still to come, if one did: the ticket stays in its list until
    /// the final one is done.
    #[serde(default)]
    pub patch: Option<TicketPatch>,
}

/// A temporary solution of a ticket (a fix for a bug, a partial version of a feature), landed while its final, clean
/// solution is still to come: what landed, what the final solution is, when and by whom (an agent, for the person it
/// worked for), and the message in which whoever asked for the ticket agreed to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketPatch {
    pub at: Timestamp,
    pub by: Id,
    pub landed: String,
    pub final_solution: String,
    #[serde(default)]
    pub agreed_in: Option<Id>,
}

/// What `POST /api/tickets` takes: a new ticket, in a channel's list (or the workspace's, with none), asked by the person
/// adding it. It goes last, unless `rank` is given by someone who may set the order.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewTicket {
    #[serde(default)]
    pub channel_id: Option<Id>,
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub rank: Option<u32>,
}

/// What `PATCH /api/tickets/{id}` takes (the ticket by its identifier): what changes (a field left out stays).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TicketChange {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// Its new rank (1: first), for someone who may set the order.
    #[serde(default)]
    pub rank: Option<u32>,
    /// It leaves the list: done or dropped, with a word on it (`note`).
    #[serde(default)]
    pub close: Option<TicketOutcome>,
    #[serde(default)]
    pub note: Option<String>,
}

/// What `PUT /api/tickets/order` takes: a list's open tickets in their new order (someone who may set it: a head, or one
/// of the channel's leads).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TicketOrder {
    #[serde(default)]
    pub channel_id: Option<Id>,
    pub ids: Vec<Id>,
}

/// An agent's piece of work under way in a conversation (or a thread in it), as its members see it (`GET
/// /api/agent/jobs`, and `Event::AgentJob` as it goes): who asked, when it started, and what it is doing now, in words
/// ("Running cargo test"; empty before its first step), or that it waits for another piece of work to finish first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentJob {
    /// The piece of work itself (two can be under way in one place: one working, one waiting its turn).
    pub id: u64,
    pub channel_id: Id,
    pub thread_root: Option<Id>,
    /// The agent.
    pub user_id: Id,
    pub asker_id: Id,
    pub started_at: Timestamp,
    pub step: String,
    pub waiting: bool,
    /// It waits for a place among the agents at work (as many are at work as the server's settings allow), not only
    /// for its turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
}

/// What `POST /api/agent/stop` takes: where the work to stop is (only a head may stop it).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StopAgent {
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    /// That piece of work only, if given (else every one there that one may stop).
    #[serde(default)]
    pub id: Option<u64>,
}

/// What `GET /api/agents/work` answers for each agent with work under way (the heads only): in how many places
/// (a channel's thread, a direct conversation, or a thread in one) it has work nobody has stopped yet, waiting ones
/// included, and in how many more its work is being stopped (it ends once what it did has come in).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWork {
    pub user_id: Id,
    pub places: u32,
    #[serde(default)]
    pub stopping: u32,
}

/// What an agent runs apart from its turns (`GET /api/agents/{id}/running`, the heads only, Settings → Agents, "What
/// runs"): its commands in the background of its sessions, and its jobs, each with what it is for, where it was
/// started (a conversation, a thread in it) and since when (ms).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub kind: RunningKind,
    /// Its id: a command's task, as its harness names it, or a job's number.
    pub id: String,
    pub what: String,
    pub channel_id: Id,
    #[serde(default)]
    pub thread: Option<Id>,
    /// Its conversation, as the agent's tools name it (`@ada`, `#design`); empty if it cannot be named.
    #[serde(default)]
    pub place: String,
    pub since: i64,
}

/// What kind of thing runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningKind {
    /// A command in the background of one of its sessions: it ends with the session.
    Command,
    /// A job (the agent's `job` tool): it outlives its sessions.
    Job,
}

/// What `POST /api/agents/{id}/running/stop` is given: which of the agent's commands or jobs a head stops. The agent is
/// told who stopped it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopRunning {
    pub kind: RunningKind,
    pub id: String,
    pub channel_id: Id,
    #[serde(default)]
    pub thread: Option<Id>,
}

/// What `POST /api/agents/{id}/stop` answers: in how many places the agent's work was stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedWork {
    pub places: u32,
}

/// What `PUT /api/agents/{id}/setup` takes: the harness, the model and the effort, each only if given (an empty one:
/// back to the default).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditAgent {
    #[serde(default)]
    pub harness: Option<String>,
    /// Through Polybius's own harness: its provider's kind, its address (empty: the kind's own), and its API key (empty:
    /// none any more), each only if given.
    #[serde(default)]
    pub provider_kind: Option<String>,
    #[serde(default)]
    pub provider_url: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

/// What `GET /api/address` answers (admins only): the address people open Polybius at, its port, and whether Tailscale
/// serves it (HTTPS on the port, passed on to Polybius) rather than Polybius listening on the port itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub url: String,
    pub port: u16,
    pub through_tailscale: bool,
}

/// What `PUT /api/address` takes: the new port.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditAddress {
    pub port: u16,
}

/// What `POST /api/channels/{id}/repository/import` takes: the address of a repository to bring into the channel's empty
/// one, once (over HTTPS), and a token if it is private (used for this import only, never kept).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportRepository {
    pub url: String,
    #[serde(default)]
    pub token: Option<String>,
}

/// A terminal on the server, for the admins (`GET /api/terminal/sessions` lists them; `POLYBIUS_TERMINAL=1`): open, or
/// ended (its shell exited, or the server stopped) and kept, read only, until an admin deletes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSession {
    pub id: Id,
    /// "Terminal 1", "Terminal 2"…
    pub name: String,
    /// Whether a command would run there now, as the server sees it when it answers: its shell at its prompt, nothing
    /// typed there but spaces, and no program running in front of it (a code block's Run offers only these). Never
    /// once it ended.
    #[serde(default)]
    pub ready: bool,
    /// Where its shell is (its current folder, `~` for its home), when the server can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Whether its shell ended: it shows what it printed last, read only, until an admin deletes it.
    #[serde(default)]
    pub ended: bool,
    /// When it ended (ms), once it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
}

/// An agent's browser tab, as people watching it see it (`GET /api/browser/tabs?agent=ID`: the heads see every agent's,
/// anyone else those opened for them).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTab {
    pub id: u32,
    /// The agent whose tab it is.
    pub agent: Id,
    /// Its name: the one its agent gave it, else its page's title, else its address.
    pub name: String,
    pub title: String,
    pub url: String,
    /// When it was last used (ms).
    pub used: i64,
    /// The agents it is shared with.
    #[serde(default)]
    pub shared_with: Vec<Id>,
    /// The person the agent opened it for (whose request it was working on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_for: Option<Id>,
}

/// What an agent did in a tab, as people watching it see it: where on the page (in the tab's 1280×800 window) for a
/// click or a field typed in, and what (an address, the text typed, a key).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserAction {
    /// When (ms).
    pub at: i64,
    pub kind: BrowserActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// The address opened, the text typed (a password's as dots), the key pressed, the way gone or scrolled, the
    /// element clicked.
    #[serde(default)]
    pub text: String,
}

/// The kinds of things an agent does in a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserActionKind {
    Opened,
    Read,
    Clicked,
    Typed,
    Pressed,
    Scrolled,
    Went,
    Looked,
    #[serde(other)]
    Other,
}

/// What the live connection of a tab watched carries (`GET /api/browser/tabs/{id}/live`, a WebSocket): first the tab
/// and its latest actions, then each picture of its page as the browser draws it, each action as the agent does it, the
/// tab again as it changes, until it closes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserWatch {
    Opening {
        tab: BrowserTab,
        actions: Vec<BrowserAction>,
    },
    /// A picture of the page (JPEG, in Base64), the size of the tab's window.
    Frame {
        data: String,
        width: u32,
        height: u32,
    },
    Action {
        action: BrowserAction,
    },
    Tab {
        tab: BrowserTab,
    },
    /// The tab closed (or may no longer be watched): the connection ends.
    Closed,
}

/// What `POST /api/terminal/sessions/{id}/run` takes: a command, typed into the terminal and run as if Enter was pressed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunCommand {
    pub command: String,
}

/// The body of every error answer: a sentence to show the person, in English, what kind of refusal it is, and, when
/// the sentence holds values, its words (its English with places, and those values) for the client to say it in the
/// person's language. A sentence without values is its own key: the client finds its translation by `error` itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub error: String,
    /// For programs: `unauthorized`, `forbidden`, `not_found`, `bad_request`, `conflict` or `internal`, as the status
    /// says; with `words.key` (else `error`), which names the refusal itself while its English stays the same.
    #[serde(default)]
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<words::Words>,
}

impl Problem {
    /// A refusal of `code`'s kind, said by `words`.
    pub fn new(code: &str, words: words::Words) -> Self {
        let error = words.english();
        Problem { error, code: code.to_owned(), words: (!words.is_plain()).then_some(words) }
    }
}

/// What a search of the workspace found (`GET /api/search?q=`), in what the person may see: the messages holding every
/// word (newest first), the files of the channels' repositories whose path or a line holds them, and the commits whose
/// message does. Parties and channels are looked for in the page itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    pub messages: Vec<Message>,
    pub files: Vec<FoundFile>,
    pub commits: Vec<FoundCommit>,
}

/// A search one made, kept for them alone (on the server, so that every device of theirs lists it): its words, and when
/// it was last made. `GET /api/search/history` lists them, the latest first (`RecentSearches`); `POST` keeps one,
/// `DELETE` forgets one or all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastSearch {
    pub id: Id,
    pub query: String,
    pub searched_at: Timestamp,
}

/// One's latest searches, the latest first: `RECENT_SEARCHES` at most, and whether older ones are kept beyond them.
/// `GET /api/search/history` gives them (with `?before=`, the next ones, older than that moment), as keeping or
/// forgetting one answers (`Event::SearchHistory` too). Every search is kept until its person forgets it: these are
/// only what is listed at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentSearches {
    pub searches: Vec<PastSearch>,
    #[serde(default)]
    pub more: bool,
}

/// How many of one's past searches are listed at a time (`RecentSearches`): the rest follow on asking.
pub const RECENT_SEARCHES: usize = 30;

/// A search to keep in one's history (`POST /api/search/history`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepSearch {
    pub query: String,
}

/// A file of a channel's repository found by a search: its path, and the first line holding the words, if its content
/// does (none when only its path does).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundFile {
    pub channel_id: Id,
    pub path: String,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub text: Option<String>,
}

/// A commit of a channel's repository found by a search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundCommit {
    pub channel_id: Id,
    pub commit: CommitSummary,
}

/// A repository file pinned or recently visited by a user (`GET /api/me/files`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserFile {
    pub channel_id: Id,
    pub channel_name: String,
    pub channel_display_name: String,
    pub path: String,
    pub at: Timestamp,
}

/// One's pinned and recently visited repository files across all channels (`GET /api/me/files`,
/// `Event::UserFiles`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserFiles {
    #[serde(default)]
    pub pinned: Vec<UserFile>,
    #[serde(default)]
    pub recent: Vec<UserFile>,
}

/// A repository file to pin, unpin, or record as recently visited (`PUT /api/me/files/pinned`,
/// `POST /api/me/files/recent`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserFileInput {
    pub channel_id: Id,
    pub path: String,
}
