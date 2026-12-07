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
//! **Admin** is access to the server itself (its view of the resources and its terminals, the updates and where they
//! come from, backups, build folders, the address, the agent's server folders and graphics card, the agents' conduct);
//! several people may hold it, granted only by root on the server (`sudo polybius admin grant USER`). **May update**
//! lets someone who is not an admin update Polybius. Watching the server is an admin's alone.
//!
//! Every act has a scope: the installation's acts take a power, the workspace's take a head, a channel's take one of its
//! leads or a head. One act of the installation is a head's too, in their own workspace: publishing its channels' code
//! (`AllowMirror`). An agent never holds a role above its own, nor admin; what it does for someone is checked against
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
//! | `tools.rs` the tools: which are on, their keys, updating them now | `SetTools` | admins |
//! | `places.rs` how many agents may be at work at once | `SetAgentsAtOnce` | admins |
//! | `archiving.rs` the archive's folder | `SetArchive` | admins |
//! | `builds.rs` | `CleanBuilds` | admins |
//! | `address.rs` | `SetAddress` | admins |
//! | `access.rs` admins list; `cli.rs` `admin` | `GrantAdmin` | admins (making or unmaking one: root on the server alone, `sudo polybius admin grant`) |
//! | `agent_access.rs` folders and graphics card | `GiveAgentServerAccess` | admins |
//! | `server_read.rs` reading the server: the right and its calls (each read is for an admin, unless an admin lets anyone) | `GiveAgentServerAccess` | admins |
//! | `agents.rs` `claude_bin`, sign-in, sign-out | `SignInAgent` | admins |
//! | `channel_data.rs` `view` (the folder's path on the server) | `SeeServerPaths` | admins |
//! | `monitor.rs` view, live, still watching | `WatchServer` | admins |
//! | `mirror.rs` turning publishing on or off, the deploy key, what the scan lets through, the host key, a first publication, publishing by hand; `cli.rs` `mirror` | `AllowMirror` | the workspace's heads, and admins (the command line: the server's holder) |
//! | `workspaces.rs` make a workspace; `cli.rs` `workspace create` | `CreateWorkspace` | admins (the command line: the server's holder) |
//! | `transcribe.rs` view, choose the speech-to-text model | `SetTranscription` | admins |
//! | `space.rs` edit, icon | `EditWorkspace` | heads |
//! | `auth.rs` `invite` | `Invite` | heads |
//! | `parties.rs` `list` | `SeeParties` | heads |
//! | `parties.rs` someone else's handle (a person's; an agent's: `agents.rs` `rename`, `ManageAgent`) | `RenameParty` | heads |
//! | `access.rs` make or unmake a head; `cli.rs` `workspace head/unhead` | `MakeHead` | heads (the command line: the server's holder) |
//! | `chat.rs` `create_channel` | `CreateChannel` | heads |
//! | `order.rs` `reorder` | `OrderChannels` | heads |
//! | `mirror.rs` view, the settings, a dry run; the workspace's base, its host key and its key | `SetMirror` | heads |
//! | `archive.rs` list, unarchive | `SeeArchived`, `UnarchiveChannel` | heads |
//! | `archive.rs` delete | `DeleteChannel` | heads |
//! | `parties.rs` an agent's name and picture; `agents.rs` view, edit, archiving; `looks.rs`; `subagents.rs`; `bash_gate.rs`; `session_limit.rs`; `usage.rs`; `limits.rs`; `archive.rs` archived reading | `ManageAgent` | heads |
//! | `jobs.rs` stop, work, stop an agent; `running.rs` view, stop | `StopAgentWork` | heads |
//! | `approvals.rs` decide (the workspace's instructions, held commits), `propose`, `hold_commits`; `work.rs` the prompt | `DecideForHeads` | heads |
//! | `profiles.rs`; `agent_tools.rs` channels and `read`; `work.rs` copies; `archive.rs` archived reading; `drafting.rs`; `work/unmerged.rs`; `agent_access.rs` mounts; `approvals.rs` decide outside one's channels; `updates.rs` the announcing channel | `ReachEveryChannel` | heads |
//! | `chat.rs` edit, picture | `EditChannel` | its leads, heads |
//! | `chat.rs` invite, remove someone else | `ManageChannelMembers` | its leads, heads (only a head removes a head) |
//! | `access.rs` grant or take back the lead | `GrantLead` | its leads, heads |
//! | `archive.rs` archive | `ArchiveChannel` | its leads, heads |
//! | `chat.rs` delete someone's message (pushes included); `files.rs` correct someone's transcript; `pulls.rs` edit someone's pull request | `Moderate` | its leads, heads |
//! | `tickets.rs` place a ticket at a rank, move one, order a list; edit or drop someone else's ticket | `RankTickets` | its leads, heads (the workspace's list: heads) |
//! | `approvals.rs` decide a proposal for the channel's `AGENTS.md`, `propose_for_channel` | `DecideChannelInstructions` | its leads, heads |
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
}

/// Where a party stands: who they are, their role in the workspace and their powers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    SetArchive,
    CleanBuilds,
    SetAddress,
    GrantAdmin,
    GiveAgentServerAccess,
    SignInAgent,
    SeeServerPaths,
    WatchServer,
    AllowMirror,
    CreateWorkspace,
    SetTranscription,
    SetTools,
    SetAgentsAtOnce,
    // The workspace's.
    EditWorkspace,
    Invite,
    SeeParties,
    RenameParty,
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
    // A channel's.
    EditChannel,
    ManageChannelMembers,
    GrantLead,
    ArchiveChannel,
    Moderate,
    RankTickets,
    DecideChannelInstructions,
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
            | SetArchive
            | CleanBuilds
            | SetAddress
            | GrantAdmin
            | GiveAgentServerAccess
            | SignInAgent
            | SeeServerPaths
            | WatchServer
            | AllowMirror
            | CreateWorkspace
            | SetTranscription
            | SetTools
            | SetAgentsAtOnce => Scope::Installation,
            EditWorkspace | Invite | SeeParties | RenameParty | MakeHead | CreateChannel | OrderChannels | SeeArchived
            | UnarchiveChannel | DeleteChannel | ManageAgent | StopAgentWork | DecideForHeads | ReachEveryChannel
            | SetMirror => Scope::Workspace,
            EditChannel | ManageChannelMembers | GrantLead | ArchiveChannel | Moderate | RankTickets
            | DecideChannelInstructions => Scope::Channel,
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
            SetArchive => words("see and set where the archive is"),
            CleanBuilds => words("see and clean the build folders"),
            SetAddress => words("change Polybius's address"),
            GrantAdmin => words("see who is an admin"),
            GiveAgentServerAccess => words("give an agent folders or the graphics card of the server"),
            SignInAgent => words("sign an agent in or out"),
            SeeServerPaths => words("see where things are on the server"),
            WatchServer => words("watch the server"),
            AllowMirror => words("turn publishing a channel's code on or off, hold its key, or publish it by hand"),
            CreateWorkspace => words("make a workspace"),
            SetTranscription => words("choose how voice messages are transcribed"),
            SetTools => words("choose the tools the agents are given"),
            SetAgentsAtOnce => words("choose how many agents may be at work at once"),
            EditWorkspace => words("change the workspace"),
            Invite => words("invite people"),
            SeeParties => words("see everyone's channels"),
            RenameParty => words("change someone else's handle"),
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
            EditChannel => words("change this channel"),
            ManageChannelMembers => words("invite people into this channel, or remove them"),
            GrantLead => words("decide who leads this channel"),
            ArchiveChannel => words("archive this channel"),
            Moderate => words("change or delete what someone else wrote here"),
            RankTickets => words("change the tickets' order"),
            DecideChannelInstructions => words("decide what this channel's AGENTS.md says"),
        }
    }
}

/// Whether the party standing as `standing` may do `act` (in `channel`, for a channel's act: without one, only a head
/// may). An agent may only update Polybius, when granted (and what it does for someone is checked against them too).
pub fn may(standing: &Standing, act: Act, channel: Option<&Channel>) -> bool {
    let powers = standing.powers;
    if standing.agent() {
        return match act {
            Act::Update => powers.may_update,
            _ => false,
        };
    }
    match act.scope() {
        Scope::Installation => match act {
            Act::Update => powers.admin || powers.may_update,
            // (A workspace's head publishes its channels' code; an admin, any workspace's.)
            Act::AllowMirror => powers.admin || standing.head(),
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
        Act::AllowMirror => words("Only the workspace's heads and the admins can {what}."),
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
    use crate::testing::u;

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
            id: crate::testing::c(9),
            kind: ChannelKind::Channel,
            name: "plans".into(),
            display_name: "Plans".into(),
            topic: String::new(),
            members: members.to_vec(),
            icon: None,
            created_by: u(1),
            repository: None,
            leads: leads.to_vec(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        }
    }

    const INSTALLATION: [Act; 18] = [
        Act::UseTerminal,
        Act::ChangeUpdateSource,
        Act::Update,
        Act::GrantUpdate,
        Act::SetBackups,
        Act::SetArchive,
        Act::CleanBuilds,
        Act::SetAddress,
        Act::GrantAdmin,
        Act::GiveAgentServerAccess,
        Act::SignInAgent,
        Act::SeeServerPaths,
        Act::WatchServer,
        Act::AllowMirror,
        Act::CreateWorkspace,
        Act::SetTranscription,
        Act::SetTools,
        Act::SetAgentsAtOnce,
    ];
    const WORKSPACE: [Act; 15] = [
        Act::EditWorkspace,
        Act::Invite,
        Act::SeeParties,
        Act::RenameParty,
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
    ];
    const CHANNEL: [Act; 7] = [
        Act::EditChannel,
        Act::ManageChannelMembers,
        Act::GrantLead,
        Act::ArchiveChannel,
        Act::Moderate,
        Act::RankTickets,
        Act::DecideChannelInstructions,
    ];

    #[test]
    fn each_act_has_its_scope() {
        assert!(INSTALLATION.iter().all(|a| a.scope() == Scope::Installation));
        assert!(WORKSPACE.iter().all(|a| a.scope() == Scope::Workspace));
        assert!(CHANNEL.iter().all(|a| a.scope() == Scope::Channel));
    }

    #[test]
    fn the_installation_takes_a_power() {
        let admin = Powers { admin: true, ..Powers::default() };
        // A head is no admin, a member who is an admin is one: roles and powers are apart. (But for publishing a
        // channel's code, which a head does in their workspace as an admin does.)
        let head = Standing::new(&party(u(1), Role::Head), Powers::default());
        let member_admin = Standing::new(&party(u(2), Role::Member), admin);
        let member = Standing::new(&party(u(6), Role::Member), Powers::default());
        for act in INSTALLATION {
            assert_eq!(may(&head, act, None), act == Act::AllowMirror, "{act:?}");
            assert!(may(&member_admin, act, None), "{act:?}");
            assert!(!may(&member, act, None), "{act:?}");
        }
        // Updating takes its own grant; watching the server is an admin's alone.
        let updater = Standing::new(&party(u(3), Role::Member), Powers { may_update: true, ..Powers::default() });
        assert!(may(&updater, Act::Update, None) && !may(&updater, Act::ChangeUpdateSource, None));
        assert!(!may(&updater, Act::GrantUpdate, None) && !may(&updater, Act::WatchServer, None));
    }

    #[test]
    fn the_workspace_takes_a_head() {
        let head = Standing::of(&party(u(1), Role::Head));
        let member = Standing::of(&party(u(2), Role::Member));
        let admin = Standing::new(&party(u(3), Role::Member), Powers { admin: true, ..Powers::default() });
        for act in WORKSPACE {
            assert!(may(&head, act, None), "{act:?}");
            assert!(!may(&member, act, None), "{act:?}");
            assert!(!may(&admin, act, None), "{act:?}");
        }
    }

    #[test]
    fn a_channel_takes_one_of_its_leads_or_a_head() {
        let plans = channel(&[u(1), u(2), u(3), u(4)], &[u(2)]);
        let head = Standing::of(&party(u(1), Role::Head));
        let lead = Standing::of(&party(u(2), Role::Member));
        let member = Standing::of(&party(u(3), Role::Member));
        let agent = Standing::new(&party(u(4), Role::Agent), Powers { admin: true, ..Powers::default() });
        let mut elsewhere = channel(&[u(1), u(2), u(3)], &[u(3)]);
        elsewhere.id = crate::testing::c(10);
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
        left.members.retain(|m| *m != u(2));
        assert!(!may(&lead, Act::EditChannel, Some(&left)));
        let mut direct = plans.clone();
        direct.kind = ChannelKind::Direct;
        assert!(!may(&lead, Act::Moderate, Some(&direct)));
    }

    #[test]
    fn an_agent_only_updates_when_granted() {
        let agent = Standing::new(
            &party(u(4), Role::Agent),
            Powers { admin: true, may_update: true },
        );
        for act in INSTALLATION.into_iter().chain(WORKSPACE).chain(CHANNEL) {
            assert_eq!(may(&agent, act, None), matches!(act, Act::Update), "{act:?}");
        }
        // Even marked a head, an agent stands as one.
        let marked = party(u(5), Role::Head);
        let mut marked = marked;
        marked.is_agent = true;
        assert!(!may(&Standing::of(&marked), Act::EditWorkspace, None));
    }

    #[test]
    fn the_badge_is_lead_then_head_then_the_rest() {
        let plans = channel(&[u(1), u(2), u(3), u(4)], &[u(2), u(4)]);
        assert_eq!(role_in(&party(u(1), Role::Head), Some(&plans)), Role::Head);
        assert_eq!(role_in(&party(u(1), Role::Head), None), Role::Head);
        assert_eq!(role_in(&party(u(2), Role::Member), Some(&plans)), Role::Lead);
        assert_eq!(role_in(&party(u(2), Role::Member), None), Role::Member);
        assert_eq!(role_in(&party(u(3), Role::Member), Some(&plans)), Role::Member);
        assert_eq!(role_in(&party(u(4), Role::Agent), Some(&plans)), Role::Agent);
        let led_by_head = channel(&[u(1)], &[u(1)]);
        assert_eq!(role_in(&party(u(1), Role::Head), Some(&led_by_head)), Role::Lead);
        // No one shows as a workspace's lead, whatever was kept.
        assert_eq!(role_in(&party(u(6), Role::Lead), None), Role::Member);
    }

    #[test]
    fn a_party_says_its_role_and_a_session_its_powers() {
        let sent = serde_json::to_value(party(u(1), Role::Head)).unwrap();
        assert_eq!(sent["role"].as_str(), Some("head"));
        assert_eq!(serde_json::from_value::<User>(sent).unwrap(), party(u(1), Role::Head));
        // A session says who it is and its powers side by side.
        let session = crate::Session {
            me: party(u(1), Role::Head),
            powers: Powers { admin: true, ..Powers::default() },
            workspaces: Vec::new(),
        };
        let said = serde_json::to_value(&session).unwrap();
        let handle = format!("u{}", u(1));
        assert_eq!((said["username"].as_str(), said["powers"]["admin"].as_bool()), (Some(handle.as_str()), Some(true)));
        assert_eq!(serde_json::from_value::<crate::Session>(said).unwrap(), session);
    }

    #[test]
    fn a_refusal_says_who_may() {
        assert_eq!(refusal(Act::UseTerminal).english(), "Only an admin can use a terminal on the server.");
        assert_eq!(refusal(Act::CreateChannel).english(), "Only a head can make a channel.");
        assert_eq!(
            refusal(Act::AllowMirror).english(),
            "Only the workspace's heads and the admins can turn publishing a channel's code on or off, hold its key, or \
             publish it by hand."
        );
        assert_eq!(
            refusal(Act::EditChannel).english(),
            "Only the channel's leads and the workspace's heads can change this channel."
        );
    }
}
