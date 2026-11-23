//! Publishing a channel's code (`/api/channels/{id}/mirror`): Polybius pushes a filtered copy of a channel's repository
//! to a public one (a GitHub repository, say), without the team's notes, with private addresses rewritten, only the
//! branches chosen, over SSH with a key Polybius holds. It is off until a head of the workspace (or an admin) turns it
//! on, and the first publication to a repository needs their explicit confirmation after a dry run.
//!
//! A workspace may have a base (`/api/mirror`, its heads): the address its channels' repositories are under on a git
//! host (`git@example.com:acme/`), and a key of its own for them. A channel with no address of its own then goes to
//! the base followed by its name (`derived_remote`).
//!
//! The patterns are written as a `.gitignore`'s are: a pattern without a `/` (but at its end) matches a file or a
//! folder of that name at any depth (`Log.md`, `*.excalidraw`); one with a `/` inside is from the repository's top
//! (`docs/team/*.md`, `/Base.md`); one ending in `/` matches folders only, and everything in them (`Development/`).
//! `*` matches any run of characters but `/`, `?` one, `[a-z]` one of a set (`[!a-z]` one outside it), and `**` as a
//! whole step any number of folders (`notes/**/draft.md`).

use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp};

/// The branches published unless a head chooses others: `dev` and the version branches (`v1`, `v2`…).
pub const DEFAULT_BRANCHES: [&str; 2] = ["dev", "v[0-9]*"];

/// What is left out unless a head chooses otherwise: the team's notes (the notes' folder, `.polybius`; and, where a
/// project keeps them elsewhere, its base, blueprint and log, the `Development` folder) and whiteboards.
pub const DEFAULT_EXCLUDE: [&str; 6] = [".polybius/", "Base.md", "Blueprint.md", "Log.md", "Development/", "*.excalidraw"];

/// A file at the top of a branch that marks more of it as internal, one pattern per line (`#` starts a comment): what
/// it names is left out of what is published, from the commit that names it on, and the file itself is never published.
pub const INTERNAL_FILE: &str = ".internal";

/// A file at the top of a branch that says what the scan lets through, one rule a line (`#` starts a comment): a
/// pattern alone, files not searched for secrets (test data, bundles of other projects' code); `text: pattern`, files
/// that may hold that text though it must not go out elsewhere (a word the heads listed, an internal address or host),
/// whatever its case (the text may be a pattern, as a rewrite's address is: `ada@*`). The rules of the branches published, at their tips, apply to everything a publication sends; the
/// file itself is never published. Until a head or an admin publishes by hand once after it changed, nothing goes out
/// by itself.
pub const EXEMPT_FILE: &str = ".mirror-exempt";

/// An address rewrite's target meaning: the address GitHub gives the person whose address it is, if they linked their
/// GitHub account (`{number}+{login}@users.noreply.github.com`), else the fallback address.
pub const GITHUB: &str = "github";

/// An address rewrite's target meaning the address GitHub gives the person named after it (`github:ada`, by their
/// username), else the fallback address with their username: for addresses Polybius does not know as theirs (one
/// they used before, say).
pub const GITHUB_OF: &str = "github:";

/// The address an internal one becomes when its person has no GitHub account linked (or is no one known), unless a head
/// chooses another: `{user}` is their username (or what is before the `@`). `.invalid` is a name no host ever has.
pub const DEFAULT_FALLBACK: &str = "{user}@users.noreply.invalid";

/// An address rewrite: the addresses matching `from` (a pattern, `*` for any run of characters, `?` for one: say
/// `*@host.example`), in each commit's author, committer and message, become `to`: `github` (see `GITHUB`),
/// `github:username` (see `GITHUB_OF`), or an address, where `{user}` is the person's username (or what is before the
/// `@`). The scan takes the addresses a rewrite names, and their hosts, as internal: no file may hold one, unless a
/// branch's `.mirror-exempt` lets it (see `EXEMPT_FILE`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressRewrite {
    pub from: String,
    pub to: String,
}

/// A text replaced in what is published: wherever `from` is in a file's text or a commit's message, it becomes `to`.
/// `from` is the text itself, as it is written (its case too), or with `regex` a regular expression (the `regex`
/// crate's syntax: `(?i)` for any case, `\b` for a word's edge), whose `to` may name its groups (`$1`, `${name}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regex: bool,
}

/// Where a channel named `channel` (its short name, which never changes: `website-redesign`) is published when it has
/// no address of its own and the workspace's base is `base` (which ends where a repository's name starts, in `/` or
/// `:`): the base, the channel's name, `.git`. `git@example.com:acme/` and `site` give `git@example.com:acme/site.git`.
pub fn derived_remote(base: &str, channel: &str) -> String {
    format!("{base}{channel}.git")
}

/// How a channel's code is published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorSettings {
    /// Where it goes: a git address over SSH (`git@github.com:Org/repo.git`, `ssh://git@host/repo.git`), or a folder on
    /// the server. Empty: no address of its own (under the workspace's base if it has one, see `derived_remote`; else
    /// nowhere yet).
    #[serde(default)]
    pub remote: String,
    /// The branches published, by name or pattern (`dev`, `v[0-9]*`).
    pub branches: Vec<String>,
    /// What is left out, as patterns (see the module's notes), besides what a branch's `.internal` names.
    pub exclude: Vec<String>,
    /// The addresses rewritten, in order (the first matching applies).
    pub rewrites: Vec<AddressRewrite>,
    /// What an address rewritten to `github` becomes for someone with no GitHub account linked (`{user}` their name).
    pub fallback: String,
    /// The texts replaced, in order, each in what those before it left: in every text file of each commit published
    /// (not in paths, nor in binary files) and in its message (after its addresses are rewritten), once what is left out
    /// is taken out and before the scan. None by default.
    #[serde(default)]
    pub replacements: Vec<Replacement>,
    /// Words that must never go out (a project's internal names): the scan refuses what holds one, in a file, a path or
    /// a message, whatever its case, as a whole word.
    #[serde(default)]
    pub words: Vec<String>,
    /// Files the scan does not search for secrets, as patterns (test data made to look like keys or tokens). A head or
    /// an admin sets them.
    #[serde(default)]
    pub allow: Vec<String>,
    /// The remote's host key, as a `known_hosts` line, for a host other than GitHub (whose key Polybius knows). A
    /// channel published under the workspace's base trusts the base's host key too.
    #[serde(default)]
    pub host_key: String,
    /// Whether it is published: off until a head or an admin turns it on.
    #[serde(default)]
    pub on: bool,
}

/// A branch as last published: its name and the commit it was at, there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedBranch {
    pub name: String,
    pub commit: String,
}

/// Where the code was last published: to which repository, when, the branches as they were left there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub remote: String,
    pub at: Timestamp,
    pub branches: Vec<PublishedBranch>,
}

/// How the last publication, or the last try, went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorRun {
    pub at: Timestamp,
    pub ok: bool,
    /// What it did or why it did not, in a sentence.
    pub said: String,
}

/// What `GET /api/channels/{id}/mirror` answers (the workspace's heads, and the admins).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub channel_id: Id,
    pub settings: MirrorSettings,
    /// What the settings are by default, to go back to.
    pub defaults: MirrorSettings,
    /// Where it goes while the channel has no address of its own: under the workspace's base (see `derived_remote`).
    /// None if the workspace has no base.
    #[serde(default)]
    pub default_remote: Option<String>,
    /// The channel's deploy key's public half, to add to the repository with write access (none until made).
    pub public_key: Option<String>,
    /// The workspace's key's public half, when this publication pushes with it instead of the channel's deploy key:
    /// the channel has no address of its own, the workspace has a base, and a key.
    #[serde(default)]
    pub workspace_key: Option<String>,
    /// Where it was last published, if ever.
    pub published: Option<Published>,
    pub last: Option<MirrorRun>,
    /// Whether the one asking may change the settings (a head).
    pub may_set: bool,
    /// Whether they may turn it on or off, set what the scan lets through, make the key and publish for the first time
    /// (a head, or an admin).
    pub may_allow: bool,
}

impl Mirror {
    /// Where it goes now: the channel's own address, else under the workspace's base; empty: nowhere yet.
    pub fn destination(&self) -> &str {
        match self.settings.remote.as_str() {
            "" => self.default_remote.as_deref().unwrap_or_default(),
            own => own,
        }
    }
}

/// What `PATCH /api/channels/{id}/mirror` takes: what changes. `on`, `allow` and `host_key` take a head or an admin,
/// the rest a head. Changing the remote turns it off (an empty one: back under the workspace's base).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMirror {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrites: Option<Vec<AddressRewrite>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacements: Option<Vec<Replacement>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
}

/// One commit that would go out: its id as published, its first line, its author and whether it is signed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedCommit {
    pub id: String,
    pub summary: String,
    pub author: String,
    pub signed: bool,
}

/// One branch that would move: from where it was published (none: new there), to where; its new commits (the newest
/// first, the first hundred), and how many in all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedBranch {
    pub name: String,
    pub from: Option<String>,
    pub to: String,
    pub commits: Vec<PlannedCommit>,
    pub total: u64,
}

/// What the scan found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A path that is left out (the filter missed it).
    Excluded,
    /// An internal address (one a rewrite names).
    Address,
    /// Something shaped like a secret (a key, a token, a password).
    Secret,
    /// One of the words that must not go out.
    Word,
}

/// Something the scan found: what, in which file (and line) or commit; never the secret itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub commit: Option<String>,
    pub what: String,
}

/// What `POST /api/channels/{id}/mirror/dry-run` answers: exactly what publishing now would push, and the scan of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorPlan {
    pub remote: String,
    /// Whether it would be the first publication to this repository (a head or an admin confirms it, with `commits`).
    pub first: bool,
    pub branches: Vec<PlannedBranch>,
    /// How many commits would go out, all branches together.
    pub commits: u64,
    /// The branch whose files are listed (`dev` if it is published, else the first).
    pub files_of: Option<String>,
    /// The files at its tip, as published (the first thousand), and how many in all.
    pub files: Vec<String>,
    pub files_total: u64,
    /// What the scan found (the first two hundred), and how many in all: anything found refuses the publication.
    pub findings: Vec<Finding>,
    pub findings_total: u64,
    /// What the branches' `.mirror-exempt` lets through the scan, one rule each as written there (see `EXEMPT_FILE`).
    #[serde(default)]
    pub exempt: Vec<String>,
    /// Whether that changed since it was last published by hand: nothing goes out by itself until a head or an admin
    /// publishes by hand.
    #[serde(default)]
    pub exempt_new: bool,
}

/// What `POST /api/channels/{id}/mirror/publish` takes: for the first publication to a repository, how many commits the
/// one publishing confirms go out (as the dry run said); refused if that changed since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishMirror {
    #[serde(default)]
    pub commits: Option<u64>,
}

/// What `GET /api/mirror` answers (the workspace's heads): where the workspace's channels are published unless a
/// channel says otherwise, and the key they push with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorBase {
    /// The address the channels' repositories are under on the workspace's git host (`git@example.com:acme/`,
    /// `ssh://git@example.com/acme/`), ending where a repository's name starts. Empty: none, each channel names its own
    /// repository.
    #[serde(default)]
    pub base: String,
    /// The base's host key, as `known_hosts` lines, for a host other than GitHub (whose key Polybius knows): every
    /// channel published under the base trusts it.
    #[serde(default)]
    pub host_key: String,
    /// The workspace's key's public half, for an account on the host that may write to the repositories (none until
    /// made). The channels published under the base push with it; without one, each with its own deploy key.
    #[serde(default)]
    pub public_key: Option<String>,
    /// The channels published under the base now (no address of their own, turned on): changing the base turns each
    /// off, until it is turned on and its first publication to the new repository confirmed.
    #[serde(default)]
    pub channels: Vec<Id>,
}

/// What `PATCH /api/mirror` takes: what changes (an empty base: none).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMirrorBase {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_without_an_address_goes_under_the_base() {
        assert_eq!(derived_remote("git@example.com:acme/", "site"), "git@example.com:acme/site.git");
        assert_eq!(
            derived_remote("ssh://git@example.com/acme/", "website-redesign"),
            "ssh://git@example.com/acme/website-redesign.git"
        );
        let settings = MirrorSettings {
            remote: String::new(),
            branches: Vec::new(),
            exclude: Vec::new(),
            rewrites: Vec::new(),
            fallback: String::new(),
            replacements: Vec::new(),
            words: Vec::new(),
            allow: Vec::new(),
            host_key: String::new(),
            on: false,
        };
        let mut mirror = Mirror {
            channel_id: 1,
            settings: settings.clone(),
            defaults: settings,
            default_remote: None,
            public_key: None,
            workspace_key: None,
            published: None,
            last: None,
            may_set: true,
            may_allow: true,
        };
        assert_eq!(mirror.destination(), "", "nowhere yet");
        mirror.default_remote = Some("git@example.com:acme/site.git".into());
        assert_eq!(mirror.destination(), "git@example.com:acme/site.git");
        // Its own address comes first.
        mirror.settings.remote = "git@example.com:elsewhere/site.git".into();
        assert_eq!(mirror.destination(), "git@example.com:elsewhere/site.git");
        // What a server from before the base sends still reads.
        let sent = serde_json::to_value(&mirror).unwrap();
        let mut older = sent.clone();
        older.as_object_mut().unwrap().remove("default_remote");
        older.as_object_mut().unwrap().remove("workspace_key");
        assert_eq!(serde_json::from_value::<Mirror>(older).unwrap().default_remote, None);
    }
}
