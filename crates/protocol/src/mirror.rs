//! Publishing a channel's code (`/api/channels/{id}/mirror`): Polybius pushes a filtered copy of a channel's repository
//! to a public one (a GitHub repository, say), without the team's notes, with private addresses rewritten, only the
//! branches chosen, over SSH with a deploy key Polybius holds. It is off until an admin turns it on, and the first
//! publication to a repository needs an admin's explicit confirmation after a dry run.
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
/// file itself is never published. Until an admin publishes by hand once after it changed, nothing goes out by itself.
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

/// How a channel's code is published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorSettings {
    /// Where it goes: a git address over SSH (`git@github.com:Org/repo.git`, `ssh://git@host/repo.git`), or a folder on
    /// the server. Empty: nowhere yet.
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
    /// Files the scan does not search for secrets, as patterns (test data made to look like keys or tokens). An admin
    /// sets them.
    #[serde(default)]
    pub allow: Vec<String>,
    /// The remote's host key, as a `known_hosts` line, for a host other than GitHub (whose key Polybius knows).
    #[serde(default)]
    pub host_key: String,
    /// Whether it is published: off until an admin turns it on.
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
    /// The deploy key's public half, to add to the repository with write access (admins only; none until made).
    pub public_key: Option<String>,
    /// Where it was last published, if ever.
    pub published: Option<Published>,
    pub last: Option<MirrorRun>,
    /// Whether the one asking may change the settings (a head).
    pub may_set: bool,
    /// Whether they may turn it on or off, set what the scan lets through, make the key and publish for the first time
    /// (an admin).
    pub may_allow: bool,
}

/// What `PATCH /api/channels/{id}/mirror` takes: what changes. `on`, `allow` and `host_key` take an admin. Changing
/// the remote while it is on turns it off.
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
    /// Whether it would be the first publication to this repository (an admin confirms it, with `commits`).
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
    /// Whether that changed since an admin last published: nothing goes out by itself until an admin publishes by hand.
    #[serde(default)]
    pub exempt_new: bool,
}

/// What `POST /api/channels/{id}/mirror/publish` takes: for the first publication to a repository, how many commits the
/// admin confirms go out (as the dry run said); refused if that changed since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishMirror {
    #[serde(default)]
    pub commits: Option<u64>,
}
