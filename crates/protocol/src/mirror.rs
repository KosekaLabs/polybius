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
/// username: the one who had it when the rule was kept, through their renames, see `AddressRewrite::party`), else the
/// fallback address with their username: for addresses Polybius does not know as theirs (one they used before, say).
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
    /// The party a `github:username` names, by their id: the one who had that username when the rule was kept. It
    /// names them through their renames (shown by their username now), never whoever takes the one they gave up. None
    /// for any other target, and for a username no one had then: it names whoever has that username now, and the
    /// server names them by their id at its next start.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::id::user_if_kept")]
    pub party: Option<Id>,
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

/// Where a channel is published under the workspace's base `base` (which ends where a repository's name starts, in `/`
/// or `:`), its repository there named `repository`: the base, the name, `.git`. `git@example.com:acme/` and `site`
/// give `git@example.com:acme/site.git`.
pub fn derived_remote(base: &str, repository: &str) -> String {
    format!("{base}{repository}.git")
}

/// The name a channel's repository is offered under the workspace's base, from the channel's name as people see it:
/// its letters (their accents taken off) and digits in lowercase, with one hyphen for each run of anything else
/// (`Website Redesign` gives `website-redesign`); `repository` when that leaves nothing. Once published, it is kept as it
/// is: a rename of the channel never moves it.
pub fn repository_name_of(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ñ' | 'ń' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        };
        if plain.is_ascii_alphanumeric() {
            out.push(plain);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let out: String = out.chars().take(100).collect();
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() { "repository".to_owned() } else { out }
}

/// A repository's name under the base, checked: letters, digits, `-`, `_` and `.`, 100 at most, not `.` or `..`, and
/// without `.git` (Polybius adds it). Answers it trimmed, or what is wrong.
pub fn clean_repository_name(given: &str) -> Result<String, &'static str> {
    let name = given.trim().trim_end_matches(".git");
    if name.is_empty() {
        return Err("Give the repository's name.");
    }
    if name.len() > 100 || name == "." || name == ".." || name.starts_with('.') {
        return Err("A repository's name is letters, digits, `-`, `_` and `.` (100 at most), not starting with a dot.");
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err("A repository's name is letters, digits, `-`, `_` and `.` (100 at most), not starting with a dot.");
    }
    Ok(name.to_owned())
}

/// How a channel's code is published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorSettings {
    /// Where it goes while the workspace has no base: a git address over SSH (`git@github.com:Org/repo.git`,
    /// `ssh://git@host/repo.git`), or a folder on the server. Empty: nowhere yet. With a base, always empty: every
    /// channel goes under it (`repository`).
    #[serde(default)]
    pub remote: String,
    /// While the workspace has a base, the name of the channel's repository under it (`site`: see `derived_remote`).
    /// Empty: not chosen yet (`repository_name_of` its name is offered, and kept as it is turned on).
    #[serde(default)]
    pub repository: String,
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
    /// What it published to the repositories it published to before, each as it was left there (its own `earlier`
    /// empty), so that going back to one never takes what Polybius pushed there for someone else's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Published>,
}

/// How the last publication, or the last try, went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorRun {
    pub at: Timestamp,
    pub ok: bool,
    /// What it did or why it did not, in a sentence.
    pub said: String,
}

/// A branch or a tag of the repository a channel publishes to that is not as Polybius left it: someone pushed there
/// outside Polybius (or deleted what Polybius pushed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignRef {
    /// Its whole name there (`refs/heads/dev`, `refs/tags/v1`).
    pub name: String,
    /// The commit it is at there; empty: it is gone from there.
    pub commit: String,
    /// The commit Polybius left it at, if Polybius published it.
    #[serde(default)]
    pub published: Option<String>,
}

/// What Polybius last found in the repository a channel publishes to (or would publish to), looking at it at each
/// start, every hour and after each publication, whether its publication is on or off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorWatch {
    pub at: Timestamp,
    /// The repository looked at.
    pub remote: String,
    /// What it holds that Polybius did not push there (none: all it holds is what Polybius published, or it holds
    /// nothing Polybius can see).
    #[serde(default)]
    pub foreign: Vec<ForeignRef>,
    /// Why it could not be looked at this time, if it could not (what it found before is kept, and shown with it).
    #[serde(default)]
    pub problem: Option<String>,
    /// Nothing could be seen there: no repository, or a private one its key may not read (nothing public, then).
    #[serde(default)]
    pub unseen: bool,
    /// What it found could not be told to any head yet: it is told again at the next look.
    #[serde(default)]
    pub untold: bool,
}

/// What `GET /api/channels/{id}/mirror` answers (the workspace's heads, and the admins).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub channel_id: Id,
    pub settings: MirrorSettings,
    /// What the settings are by default, to go back to.
    pub defaults: MirrorSettings,
    /// The workspace's base, if it has one: every channel is published under it, its repository named by `settings`'
    /// `repository` (else `suggested`).
    #[serde(default)]
    pub base: Option<String>,
    /// The repository's name offered under the base while none is chosen (`repository_name_of` the channel's name).
    #[serde(default)]
    pub suggested: String,
    /// The channel's deploy key's public half, to add to the repository with write access (none until made).
    pub public_key: Option<String>,
    /// The workspace's key's public half, when this publication pushes with it instead of the channel's deploy key:
    /// the workspace has a base, and a key.
    #[serde(default)]
    pub workspace_key: Option<String>,
    /// Where it was last published, if ever.
    pub published: Option<Published>,
    pub last: Option<MirrorRun>,
    /// What Polybius last found in the repository, if it looked.
    #[serde(default)]
    pub watched: Option<MirrorWatch>,
    /// Whether the one asking may change the settings (a head).
    pub may_set: bool,
    /// Whether they may turn it on or off, set what the scan lets through, make the key and publish for the first time
    /// (a head, or an admin).
    pub may_allow: bool,
}

impl Mirror {
    /// Where it goes now: under the workspace's base, if it has one, else the channel's own address; empty: nowhere
    /// yet.
    pub fn destination(&self) -> String {
        match &self.base {
            Some(base) => {
                let name = if self.settings.repository.is_empty() { &self.suggested } else { &self.settings.repository };
                derived_remote(base, name)
            }
            None => self.settings.remote.clone(),
        }
    }
}

/// What `PATCH /api/channels/{id}/mirror` takes: what changes. `on`, `allow` and `host_key` take a head or an admin,
/// the rest a head. Changing where it goes (its address; under a base, its repository's name) turns it off. `remote`
/// only while the workspace has no base, `repository` only while it has one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMirror {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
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
/// first, the first hundred), and how many in all; and how many things the scan found in what it would bring (any
/// holds that branch back, and that branch alone, once the repository was published to).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedBranch {
    pub name: String,
    pub from: Option<String>,
    pub to: String,
    pub commits: Vec<PlannedCommit>,
    pub total: u64,
    #[serde(default)]
    pub findings: u64,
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
    /// What the scan found (the first two hundred), and how many in all: anything found holds back the branches it is
    /// in (all of them for the first publication to a repository).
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

/// What `GET /api/mirror` answers (the workspace's heads): where the workspace's channels are published (with a base,
/// every one under it, each naming only its repository there), and the key they push with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorBase {
    /// The address the channels' repositories are under on the workspace's git host (`git@example.com:acme/`,
    /// `ssh://git@example.com/acme/`), ending where a repository's name starts. Empty: none, each channel names its own
    /// repository by its full address.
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
    /// The channels published under the base now (turned on): changing the base turns each off, until it is turned on
    /// and its first publication to the new repository confirmed.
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

/// What `POST /api/mirror/check` takes: a base as it is being written, to know before saving it whether it is right.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckMirrorBase {
    pub base: String,
}

/// What `POST /api/mirror/check` answers: whether the base's account is on its host, as far as the server can tell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MirrorBaseCheck {
    /// The account the base names is on the host (GitHub): its login, as the host writes it, and whether it is an
    /// organisation; its display name if it has one.
    Found { login: String, organization: bool, name: Option<String> },
    /// No account by that name on the host.
    Missing { login: String },
    /// The host is not one Polybius can ask (only GitHub), or it could not be asked now.
    Unknown { host: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::u;

    #[test]
    fn a_rewrite_kept_before_rewrites_named_their_party_is_read() {
        let kept: AddressRewrite = serde_json::from_str(r#"{"from":"*@old.example","to":"github:ada"}"#).unwrap();
        assert_eq!(kept, AddressRewrite { from: "*@old.example".into(), to: "github:ada".into(), party: None });
        // Written again, it is as it was.
        assert_eq!(serde_json::to_string(&kept).unwrap(), r#"{"from":"*@old.example","to":"github:ada"}"#);
        let named = AddressRewrite { party: Some(u(7)), ..kept };
        assert_eq!(serde_json::from_str::<AddressRewrite>(&serde_json::to_string(&named).unwrap()).unwrap(), named);
    }

    #[test]
    fn a_repository_is_named_from_its_channel_and_checked() {
        assert_eq!(repository_name_of("Website Redesign"), "website-redesign");
        assert_eq!(repository_name_of("  Équipe — R&D!  "), "equipe-r-d");
        assert_eq!(repository_name_of("---"), "repository");
        assert_eq!(clean_repository_name(" polybius.git ").unwrap(), "polybius");
        assert_eq!(clean_repository_name("my_repo.v2").unwrap(), "my_repo.v2");
        assert!(clean_repository_name("").is_err());
        assert!(clean_repository_name("a/b").is_err());
        assert!(clean_repository_name(".hidden").is_err());
        assert_eq!(derived_remote("git@github.com:KosekaLabs/", "polybius"), "git@github.com:KosekaLabs/polybius.git");
    }

    #[test]
    fn a_channel_without_an_address_goes_under_the_base() {
        assert_eq!(derived_remote("git@example.com:acme/", "site"), "git@example.com:acme/site.git");
        assert_eq!(
            derived_remote("ssh://git@example.com/acme/", "website-redesign"),
            "ssh://git@example.com/acme/website-redesign.git"
        );
        let settings = MirrorSettings {
            remote: String::new(),
            repository: String::new(),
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
            channel_id: crate::testing::c(1),
            settings: settings.clone(),
            defaults: settings,
            base: None,
            suggested: "site".into(),
            public_key: None,
            workspace_key: None,
            published: None,
            last: None,
            watched: None,
            may_set: true,
            may_allow: true,
        };
        assert_eq!(mirror.destination(), "", "nowhere yet");
        // Without a base, its own address.
        mirror.settings.remote = "git@example.com:elsewhere/site.git".into();
        assert_eq!(mirror.destination(), "git@example.com:elsewhere/site.git");
        // With one, under it, by the name offered, then by the name chosen.
        mirror.settings.remote.clear();
        mirror.base = Some("git@example.com:acme/".into());
        assert_eq!(mirror.destination(), "git@example.com:acme/site.git");
        mirror.settings.repository = "web".into();
        assert_eq!(mirror.destination(), "git@example.com:acme/web.git");
        // What a server from before sends still reads.
        let sent = serde_json::to_value(&mirror).unwrap();
        let mut older = sent.clone();
        older.as_object_mut().unwrap().remove("base");
        older.as_object_mut().unwrap().remove("suggested");
        older.as_object_mut().unwrap().remove("workspace_key");
        assert_eq!(serde_json::from_value::<Mirror>(older).unwrap().base, None);
    }
}
