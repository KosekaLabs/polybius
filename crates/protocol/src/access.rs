//! Who may do what: the one place the server and the web client both ask, so a button shows exactly when its request
//! would be accepted.
//!
//! **Roles** are what a party is, and the badge beside their name: in a workspace, a **head** (who runs it), a
//! **member** or an **agent**; in a channel, a **lead** too (who runs that channel). A workspace has at least one head
//! and a channel at least one lead; there may be several of each. Heads make other heads and grant the lead of any
//! channel; leads grant it in their own channel. In a channel the badge is Lead, else Head, else Agent or Member
//! (`role_in`).
//!
//! **Powers** are not roles and show no badge: they are what a party was granted over the server Polybius runs on.
//! **Admin** is access to the server itself (a terminal, the updates and where they come from, backups, build folders,
//! the address, the agent's server folders and graphics card, the agents' conduct); several people may hold it, granted
//! from the server's command line (`polybius admin grant USER`), or in the app by an admin who types their password
//! again. **May update** lets someone who is not an admin update Polybius. **May monitor** lets someone watch the
//! server's resources: an admin grants it, and a head who holds it from an admin may pass it on to the workspace's
//! members and agents (one level: it lapses when that head no longer holds it, or is no longer a head).
//!
//! Every act has a scope: the installation's acts take a power, the workspace's take a head, a channel's take one of its
//! leads or a head. An agent never holds a role above its own, nor admin; what it does for someone is checked against
//! that person.
//!
//! What each check of the server is (the file, the act, who may):
//!
//! | Where (`crates/server/src/…`) | Act | Who |
//! | --- | --- | --- |
//! | `terminal.rs` (every route, the sessions' live check, `offered`) | `UseTerminal` | admins |
//! | `agent_tools/terminal_read.rs`, `approvals.rs` (the terminal card: put to whoever asked if an admin, else the first) | `UseTerminal` | admins |
//! | `updates.rs` `choose` (the source and what is followed) | `ChangeUpdateSource` | admins |
//! | `updates.rs` `may_update`, view, apply, check, rollback; the agent's `update` tool | `Update` | admins, and those granted it (an agent: it and its asker) |
//! | `updates.rs` `set_grant`, `cli.rs` `update allow/deny` | `GrantUpdate` | admins (the command line: the server's holder) |
//! | `backups.rs` | `SetBackups` | admins |
//! | `builds.rs` | `CleanBuilds` | admins |
//! | `address.rs` | `SetAddress` | admins |
//! | `access.rs` admins list; `cli.rs` `admin` | `GrantAdmin` | admins (making or unmaking one: root on the server alone, `sudo polybius admin grant`) |
//! | `agent_access.rs` folders and graphics card | `GiveAgentServerAccess` | admins |
//! | `server_read.rs` reading the server: the right and its calls (each read is for an admin, unless an admin lets anyone) | `GiveAgentServerAccess` | admins |
//! | `agents.rs` `claude_bin`, sign-in, sign-out | `SignInAgent` | admins |
//! | `channel_data.rs` `view` (the folder's path on the server) | `SeeServerPaths` | admins |
//! | `monitor.rs` view, live, still watching | `WatchServer` | admins, and those granted it |
//! | `monitor.rs` `set_grant` | `GrantMonitor` | admins; heads holding it from an admin, for members and agents |
//! | `conduct.rs` view, edit, reset (the agents' conduct, installation-wide); `cli.rs` `conduct` | `SetAgentConduct` | admins (the command line: the server's holder) |
//! | `mirror.rs` turning publishing on or off, the deploy key, what the scan lets through, the host key, a first publication; `cli.rs` `mirror` | `AllowMirror` | admins (the command line: the server's holder) |
//! | `workspaces.rs` make a workspace; `cli.rs` `workspace create` | `CreateWorkspace` | admins (the command line: the server's holder) |
//! | `providers.rs` adding, changing or removing a provider every workspace shares | `ShareProviders` | admins |
//! | `transcribe.rs` view, choose the speech-to-text model | `SetTranscription` | admins |
//! | `space.rs` edit, icon | `EditWorkspace` | heads |
//! | `auth.rs` `invite` | `Invite` | heads |
//! | `parties.rs` `list` | `SeeParties` | heads |
//! | `access.rs` make or unmake a head; `cli.rs` `workspace head/unhead` | `MakeHead` | heads (the command line: the server's holder) |
//! | `chat.rs` `create_channel` | `CreateChannel` | heads |
//! | `order.rs` `reorder` | `OrderChannels` | heads |
//! | `mirror.rs` view, the settings, a dry run, publishing again once published | `SetMirror` | heads |
//! | `providers.rs` the list, adding, changing or removing the workspace's own providers, listing a provider's models | `ManageProviders` | heads |
//! | `archive.rs` list, unarchive | `SeeArchived`, `UnarchiveChannel` | heads |
//! | `archive.rs` delete | `DeleteChannel` | heads |
//! | `parties.rs` an agent's name and picture; `agents.rs` view, edit; `looks.rs`; `subagents.rs`; `bash_gate.rs`; `session_limit.rs`; `archive.rs` archived reading | `ManageAgent` | heads |
//! | `jobs.rs` stop, work, stop an agent; `running.rs` view, stop | `StopAgentWork` | heads |
//! | `approvals.rs` decide (instructions, held commits, requests for heads), `post`, `hold_commits`; `work.rs` the prompt | `DecideForHeads` | heads |
//! | `profiles.rs`; `agent_tools.rs` channels and `read`; `work.rs` copies and the asker's channels; `archive.rs` archived reading; `drafting.rs`; `work/unmerged.rs`; `agent_access.rs` mounts; `approvals.rs` decide outside one's channels; `updates.rs` the announcing channel | `ReachEveryChannel` | heads |
//! | `chat.rs` edit, picture | `EditChannel` | its leads, heads |
//! | `chat.rs` invite, remove someone else | `ManageChannelMembers` | its leads, heads (only a head removes a head) |
//! | `access.rs` grant or take back the lead | `GrantLead` | its leads, heads |
//! | `archive.rs` archive | `ArchiveChannel` | its leads, heads |
//! | `chat.rs` delete someone's message (pushes included); `files.rs` correct someone's transcript; `pulls.rs` edit someone's pull request | `Moderate` | its leads, heads |
//! | `agents.rs` `wake_up` (whom a scheduled wake-up is for) | (the head who turned them on, else the first head) | |
//! | `cli.rs` the person a command acts as | (the first head) | |

use serde::{Deserialize, Serialize};

use crate::{
    Channel, ChannelKind, Id, User,
    words::{Words, words},
};

/// What a party is, shown in a badge beside their name. A party's role in the workspace is `Head`, `Member` or `Agent`;
/// `Lead` is a role in a channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Head,
    Lead,
    #[default]
    Member,
    Agent,
}

impl Role {
    /// The word shown in its badge, small and quiet beside a name: `head`, `lead`, `member`, `agent`.
    pub fn label(self) -> &'static str {
        self.id()
    }

    /// Its name, as a phrase opens with it: `Head`, `Lead`, `Member`, `Agent`.
    pub fn name(self) -> &'static str {
        match self {
            Role::Head => "Head",
            Role::Lead => "Lead",
            Role::Member => "Member",
            Role::Agent => "Agent",
        }
    }

    /// The role as it is kept: `head`, `lead`, `member`, `agent`.
    pub fn id(self) -> &'static str {
        match self {
            Role::Head => "head",
            Role::Lead => "lead",
            Role::Member => "member",
            Role::Agent => "agent",
        }
    }
}

/// What a party was granted over the server (none of it is a role, and none shows a badge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Powers {
    /// Access to the server itself: a terminal and the installation's settings.
    #[serde(default)]
    pub admin: bool,
    /// May update Polybius, and roll it back (an admin always may).
    #[serde(default)]
    pub may_update: bool,
    /// May watch the server's resources (an admin always may).
    #[serde(default)]
    pub may_monitor: bool,
    /// May let the workspace's members and agents watch them too: a head who holds it from an admin, or an admin.
    #[serde(default)]
    pub delegates_monitor: bool,
}

/// Where a party stands: who they are, their role in the workspace and their powers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: Id,
    pub role: Role,
    pub powers: Powers,
}

impl Standing {
    /// `user`'s standing, with the powers they hold (an agent's role is always `Agent`).
    pub fn new(user: &User, powers: Powers) -> Self {
        Standing { id: user.id, role: workspace_role(user), powers }
    }

    /// `user`'s standing as far as the workspace and its channels go, without powers: enough for those acts only (an act
    /// of the installation is then refused).
    pub fn of(user: &User) -> Self {
        Standing::new(user, Powers::default())
    }

    pub fn head(&self) -> bool {
        self.role == Role::Head
    }

    pub fn agent(&self) -> bool {
        self.role == Role::Agent
    }
}

/// How far an act reaches: the server Polybius runs on, the workspace, or one channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Installation,
    Workspace,
    Channel,
}

/// Everything someone may or may not do, beyond what anyone in a conversation may (`access.rs`'s table says where each
/// is checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Act {
    // The installation's.
    UseTerminal,
    ChangeUpdateSource,
    Update,
    GrantUpdate,
    SetBackups,
    CleanBuilds,
    SetAddress,
    GrantAdmin,
    GiveAgentServerAccess,
    SignInAgent,
    SeeServerPaths,
    WatchServer,
    GrantMonitor,
    SetAgentConduct,
    AllowMirror,
    CreateWorkspace,
    ShareProviders,
    SetTranscription,
    // The workspace's.
    EditWorkspace,
    Invite,
    SeeParties,
    MakeHead,
    CreateChannel,
    OrderChannels,
    SeeArchived,
    UnarchiveChannel,
    DeleteChannel,
    ManageAgent,
    StopAgentWork,
    DecideForHeads,
    ReachEveryChannel,
    SetMirror,
    ManageProviders,
    // A channel's.
    EditChannel,
    ManageChannelMembers,
    GrantLead,
    ArchiveChannel,
    Moderate,
}

impl Act {
    /// How far it reaches.
    pub fn scope(self) -> Scope {
        use Act::*;
        match self {
            UseTerminal
            | ChangeUpdateSource
            | Update
            | GrantUpdate
            | SetBackups
            | CleanBuilds
            | SetAddress
            | GrantAdmin
            | GiveAgentServerAccess
            | SignInAgent
            | SeeServerPaths
            | WatchServer
            | GrantMonitor
            | SetAgentConduct
            | AllowMirror
            | CreateWorkspace
            | ShareProviders
            | SetTranscription => Scope::Installation,
            EditWorkspace | Invite | SeeParties | MakeHead | CreateChannel | OrderChannels | SeeArchived | UnarchiveChannel
            | DeleteChannel | ManageAgent | StopAgentWork | DecideForHeads | ReachEveryChannel | SetMirror
            | ManageProviders => Scope::Workspace,
            EditChannel | ManageChannelMembers | GrantLead | ArchiveChannel | Moderate => Scope::Channel,
        }
    }

    /// What it is, as a refusal ends: "Only a head can {what}."
    pub fn what(self) -> Words {
        use Act::*;
        match self {
            UseTerminal => words("use a terminal on the server"),
            ChangeUpdateSource => words("change where updates come from"),
            Update => words("update Polybius"),
            GrantUpdate => words("let someone update Polybius"),
            SetBackups => words("see and set the backups"),
            CleanBuilds => words("see and clean the build folders"),
            SetAddress => words("change Polybius's address"),
            GrantAdmin => words("see who is an admin"),
            GiveAgentServerAccess => words("give an agent folders or the graphics card of the server"),
            SignInAgent => words("sign an agent in or out"),
            SeeServerPaths => words("see where things are on the server"),
            WatchServer => words("watch the server"),
            GrantMonitor => words("let someone watch the server"),
            SetAgentConduct => words("set the agents' conduct"),
            AllowMirror => words("turn publishing a channel's code on or off, hold its key, or publish it for the first time"),
            CreateWorkspace => words("make a workspace"),
            ShareProviders => words("add or change the model providers every workspace shares"),
            SetTranscription => words("choose how voice messages are transcribed"),
            EditWorkspace => words("change the workspace"),
            Invite => words("invite people"),
            SeeParties => words("see everyone's channels"),
            MakeHead => words("make someone a head, or no longer"),
            CreateChannel => words("make a channel"),
            OrderChannels => words("set the channels' order"),
            SeeArchived => words("see the archived channels"),
            UnarchiveChannel => words("bring back an archived channel"),
            DeleteChannel => words("delete a channel"),
            ManageAgent => words("change an agent's settings"),
            StopAgentWork => words("stop an agent's work"),
            DecideForHeads => words("decide this"),
            ReachEveryChannel => words("reach every channel"),
            SetMirror => words("set how a channel's code is published"),
            ManageProviders => words("add or change the workspace's model providers"),
            EditChannel => words("change this channel"),
            ManageChannelMembers => words("invite people into this channel, or remove them"),
            GrantLead => words("decide who leads this channel"),
            ArchiveChannel => words("archive this channel"),
            Moderate => words("change or delete what someone else wrote here"),
        }
    }
}

/// Whether the party standing as `standing` may do `act` (in `channel`, for a channel's act: without one, only a head
/// may). An agent may only update Polybius or watch the server, when granted (and what it does for someone is checked
/// against them too).
pub fn may(standing: &Standing, act: Act, channel: Option<&Channel>) -> bool {
    let powers = standing.powers;
    if standing.agent() {
        return match act {
            Act::Update => powers.may_update,
            Act::WatchServer => powers.may_monitor,
            _ => false,
        };
    }
    match act.scope() {
        Scope::Installation => match act {
            Act::Update => powers.admin || powers.may_update,
            Act::WatchServer => powers.admin || powers.may_monitor,
            Act::GrantMonitor => powers.admin || (standing.head() && powers.delegates_monitor),
            _ => powers.admin,
        },
        Scope::Workspace => standing.head(),
        Scope::Channel => standing.head() || channel.is_some_and(|c| c.kind == ChannelKind::Channel && leads(c, standing.id)),
    }
}

/// Why `act` was refused, in a sentence (for each reader's language: see `words`).
pub fn refusal(act: Act) -> Words {
    let said = match act {
        Act::Update => words("Only an admin, and those an admin lets, can {what}."),
        Act::WatchServer => words("Only an admin, and those granted it, can {what}."),
        Act::GrantMonitor => words("Only an admin, or a head an admin let watch the server, can {what}."),
        _ => match act.scope() {
            Scope::Installation => words("Only an admin can {what}."),
            Scope::Workspace => words("Only a head can {what}."),
            Scope::Channel => words("Only the channel's leads and the workspace's heads can {what}."),
        },
    };
    said.with("what", act.what())
}

/// Whether `user` leads `channel`: one of its leads, and in it.
pub fn leads(channel: &Channel, user: Id) -> bool {
    channel.archived_at.is_none() && channel.leads.contains(&user) && channel.members.contains(&user)
}

/// `user`'s role in the workspace: `Head`, `Member` or `Agent`.
pub fn workspace_role(user: &User) -> Role {
    if user.is_agent {
        Role::Agent
    } else if user.role == Role::Head {
        Role::Head
    } else {
        Role::Member
    }
}

/// The badge `user` shows: in a channel, `Lead` if they lead it, else their role in the workspace; elsewhere (the
/// sidebar, one's own element, a direct conversation), their role in the workspace.
pub fn role_in(user: &User, channel: Option<&Channel>) -> Role {
    let role = workspace_role(user);
    match channel {
        Some(c) if role != Role::Agent && c.kind == ChannelKind::Channel && leads(c, user.id) => Role::Lead,
        _ => role,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(id: Id, role: Role) -> User {
        User {
            id,
            username: format!("u{id}"),
            display_name: format!("U{id}"),
            role,
            is_agent: role == Role::Agent,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        }
    }

    fn channel(members: &[Id], leads: &[Id]) -> Channel {
        Channel {
            id: 9,
            kind: ChannelKind::Channel,
            name: "plans".into(),
            display_name: "Plans".into(),
            topic: String::new(),
            members: members.to_vec(),
            last_message_id: None,
            icon: None,
            has_folder: false,
            created_by: 1,
            repository: None,
            leads: leads.to_vec(),
            picture: None,
            archived_at: None,
        }
    }

    const INSTALLATION: [Act; 18] = [
        Act::UseTerminal,
        Act::ChangeUpdateSource,
        Act::Update,
        Act::GrantUpdate,
        Act::SetBackups,
        Act::CleanBuilds,
        Act::SetAddress,
        Act::GrantAdmin,
        Act::GiveAgentServerAccess,
        Act::SignInAgent,
        Act::SeeServerPaths,
        Act::WatchServer,
        Act::GrantMonitor,
        Act::SetAgentConduct,
        Act::AllowMirror,
        Act::CreateWorkspace,
        Act::ShareProviders,
        Act::SetTranscription,
    ];
    const WORKSPACE: [Act; 15] = [
        Act::EditWorkspace,
        Act::Invite,
        Act::SeeParties,
        Act::MakeHead,
        Act::CreateChannel,
        Act::OrderChannels,
        Act::SeeArchived,
        Act::UnarchiveChannel,
        Act::DeleteChannel,
        Act::ManageAgent,
        Act::StopAgentWork,
        Act::DecideForHeads,
        Act::ReachEveryChannel,
        Act::SetMirror,
        Act::ManageProviders,
    ];
    const CHANNEL: [Act; 5] = [Act::EditChannel, Act::ManageChannelMembers, Act::GrantLead, Act::ArchiveChannel, Act::Moderate];

    #[test]
    fn each_act_has_its_scope() {
        assert!(INSTALLATION.iter().all(|a| a.scope() == Scope::Installation));
        assert!(WORKSPACE.iter().all(|a| a.scope() == Scope::Workspace));
        assert!(CHANNEL.iter().all(|a| a.scope() == Scope::Channel));
    }

    #[test]
    fn the_installation_takes_a_power() {
        let admin = Powers { admin: true, ..Powers::default() };
        // A head is no admin, a member who is an admin is one: roles and powers are apart.
        let head = Standing::new(&party(1, Role::Head), Powers::default());
        let member_admin = Standing::new(&party(2, Role::Member), admin);
        for act in INSTALLATION {
            assert!(!may(&head, act, None), "{act:?}");
            assert!(may(&member_admin, act, None), "{act:?}");
        }
        // Updating and watching take their own grant; a head passes watching on only once an admin let them watch.
        let updater = Standing::new(&party(3, Role::Member), Powers { may_update: true, ..Powers::default() });
        assert!(may(&updater, Act::Update, None) && !may(&updater, Act::ChangeUpdateSource, None));
        assert!(!may(&updater, Act::GrantUpdate, None));
        let watcher = Standing::new(&party(3, Role::Member), Powers { may_monitor: true, ..Powers::default() });
        assert!(may(&watcher, Act::WatchServer, None) && !may(&watcher, Act::GrantMonitor, None));
        let passer =
            Standing::new(&party(1, Role::Head), Powers { may_monitor: true, delegates_monitor: true, ..Powers::default() });
        assert!(may(&passer, Act::GrantMonitor, None) && !may(&passer, Act::UseTerminal, None));
        // (A member never passes it on, whatever they were told.)
        let member = Standing::new(&party(3, Role::Member), Powers { delegates_monitor: true, ..Powers::default() });
        assert!(!may(&member, Act::GrantMonitor, None));
    }

    #[test]
    fn the_workspace_takes_a_head() {
        let head = Standing::of(&party(1, Role::Head));
        let member = Standing::of(&party(2, Role::Member));
        let admin = Standing::new(&party(3, Role::Member), Powers { admin: true, ..Powers::default() });
        for act in WORKSPACE {
            assert!(may(&head, act, None), "{act:?}");
            assert!(!may(&member, act, None), "{act:?}");
            assert!(!may(&admin, act, None), "{act:?}");
        }
    }

    #[test]
    fn a_channel_takes_one_of_its_leads_or_a_head() {
        let plans = channel(&[1, 2, 3, 4], &[2]);
        let head = Standing::of(&party(1, Role::Head));
        let lead = Standing::of(&party(2, Role::Member));
        let member = Standing::of(&party(3, Role::Member));
        let agent = Standing::new(&party(4, Role::Agent), Powers { admin: true, ..Powers::default() });
        let mut elsewhere = channel(&[1, 2, 3], &[3]);
        elsewhere.id = 10;
        for act in CHANNEL {
            assert!(may(&head, act, Some(&plans)) && may(&head, act, Some(&elsewhere)), "{act:?}");
            assert!(may(&lead, act, Some(&plans)), "{act:?}");
            // A lead leads their own channel only, and no channel without being in it.
            assert!(!may(&lead, act, Some(&elsewhere)), "{act:?}");
            assert!(!may(&lead, act, None), "{act:?}");
            assert!(!may(&member, act, Some(&plans)), "{act:?}");
            assert!(!may(&agent, act, Some(&plans)), "{act:?}");
        }
        let mut left = plans.clone();
        left.members.retain(|m| *m != 2);
        assert!(!may(&lead, Act::EditChannel, Some(&left)));
        let mut direct = plans.clone();
        direct.kind = ChannelKind::Direct;
        assert!(!may(&lead, Act::Moderate, Some(&direct)));
    }

    #[test]
    fn an_agent_only_updates_or_watches_when_granted() {
        let agent = Standing::new(
            &party(4, Role::Agent),
            Powers { admin: true, may_update: true, may_monitor: true, delegates_monitor: true },
        );
        for act in INSTALLATION.into_iter().chain(WORKSPACE).chain(CHANNEL) {
            assert_eq!(may(&agent, act, None), matches!(act, Act::Update | Act::WatchServer), "{act:?}");
        }
        // Even marked a head, an agent stands as one.
        let marked = party(5, Role::Head);
        let mut marked = marked;
        marked.is_agent = true;
        assert!(!may(&Standing::of(&marked), Act::EditWorkspace, None));
    }

    #[test]
    fn the_badge_is_lead_then_head_then_the_rest() {
        let plans = channel(&[1, 2, 3, 4], &[2, 4]);
        assert_eq!(role_in(&party(1, Role::Head), Some(&plans)), Role::Head);
        assert_eq!(role_in(&party(1, Role::Head), None), Role::Head);
        assert_eq!(role_in(&party(2, Role::Member), Some(&plans)), Role::Lead);
        assert_eq!(role_in(&party(2, Role::Member), None), Role::Member);
        assert_eq!(role_in(&party(3, Role::Member), Some(&plans)), Role::Member);
        assert_eq!(role_in(&party(4, Role::Agent), Some(&plans)), Role::Agent);
        let led_by_head = channel(&[1], &[1]);
        assert_eq!(role_in(&party(1, Role::Head), Some(&led_by_head)), Role::Lead);
        // No one shows as a workspace's lead, whatever was kept.
        assert_eq!(role_in(&party(6, Role::Lead), None), Role::Member);
    }

    #[test]
    fn a_party_still_says_is_admin_to_the_pages_before_roles() {
        let sent = serde_json::to_value(party(1, Role::Head)).unwrap();
        assert_eq!((sent["role"].as_str(), sent["is_admin"].as_bool()), (Some("head"), Some(true)));
        assert_eq!(serde_json::to_value(party(2, Role::Member)).unwrap()["is_admin"], false);
        // Read back, it counts for nothing; a party from before roles reads as a member.
        let read: User =
            serde_json::from_value(serde_json::json!({ "id": 3, "username": "u3", "display_name": "U3", "is_admin": true }))
                .unwrap();
        assert_eq!(read.role, Role::Member);
        assert_eq!(serde_json::from_value::<User>(sent).unwrap(), party(1, Role::Head));
        // And a session says who it is and its powers side by side.
        let session = crate::Session {
            me: party(1, Role::Head),
            powers: Powers { admin: true, ..Powers::default() },
            workspaces: Vec::new(),
        };
        let said = serde_json::to_value(&session).unwrap();
        assert_eq!((said["username"].as_str(), said["powers"]["admin"].as_bool()), (Some("u1"), Some(true)));
        assert_eq!(serde_json::from_value::<crate::Session>(said).unwrap(), session);
    }

    #[test]
    fn a_refusal_says_who_may() {
        assert_eq!(refusal(Act::UseTerminal).english(), "Only an admin can use a terminal on the server.");
        assert_eq!(refusal(Act::CreateChannel).english(), "Only a head can make a channel.");
        assert_eq!(
            refusal(Act::EditChannel).english(),
            "Only the channel's leads and the workspace's heads can change this channel."
        );
    }
}
