//! The authorship guard: the agent never attributes commits to someone on its own, nor makes them for someone who may
//! not have them. The agent commits as itself, and each commit's `Asked-by:` line names whom it is for (see
//! `asked_by`), whose it becomes as it comes in when they asked for the work (see `signed`); but the agent could still
//! commit as anyone (`--author`, a history rewritten in its copy), or name anyone. So as its work comes in, every
//! commit that would be new to the channel's repository (on none of its branches yet, but those that hold commits for
//! this very reason) is checked on its own (see `check`): whom it is for must have asked the agent for that work and
//! may change the channel (a member of it, or a head; the agent's own work is its own); its author must be that
//! person, by either of their addresses (their username at the server's host, or a handle they held before, or
//! GitHub's for them if they linked their account, or the one they chose for their commits, see `signing`), or the
//! agent itself (by a handle it held before too: a session begun before it was renamed commits as it was then); and
//! its committer must be the agent, or that person when Polybius commits for them what it signs (see `signed`). A
//! handle in a commit (`Asked-by:`, `Author:`) names whoever held it when the commit was written (see `Named`).
//!
//! Anything else does not land, wherever it was going: the commits go onto a branch of their own
//! (`claude/authorship-…`), kept in the list of the agent's unmerged branches, said where the work was asked and in the
//! channel, but not told as pushed (a commit's notice would show it as from whom it names). Polybius puts them to the
//! heads on a card of its own (see `approvals::hold_commits`), which names the commits (short hash, subject, author) and
//! who asked. Only a head decides, and the card waits until one does.
//! Approved, they come in as they would have (onto the main branch, merged with it if it moved, or a branch of their own
//! if they clash or were unfinished); denied, they stay on their branch, flagged, and the agent is told to leave them.
//! Commits held again while a card holds them already, or after a head denied or withdrew them (the agent built on them, or
//! merged their branch in its copy), go onto a branch of their own without another card.
//!
//! A commit may credit someone else with the work, by a line `Author: @username` among its trailers (see `credit`):
//! the idea or the request was theirs, though someone else asked the agent for it. Asked by a head, the commit comes in
//! as that party's (a person or an agent of the workspace): authored and committed by them, by the name and address they
//! chose for their commits, and signed with their key (see `signed`), the line and `Asked-by` kept; so the agent never
//! types anyone's address. Asked by anyone else (or by no one), the line is an attribution like any other: the commit
//! waits for a head's card, and comes in as that party's once approved. A line that names no party of the workspace
//! (or several) is held the same way, and the notice says so.
//!
//! **A commit that changes an agent's instructions** (an `AGENTS.md`, a `CLAUDE.md` or a `CLAUDE.local.md`, at the
//! repository's root or in any folder, anything in a `.claude` folder, or the root's `.mcp.json`, whatever their case:
//! see `is_instructions`) is held the same way, whoever it is for and however it is attributed (see
//! `instructions_changed`): its card is decided by those who decide a proposal for the channel's instructions (its
//! leads and the workspace's heads), and sits in the channel. Approved, it comes in as above; denied, it stays out, and
//! the agent is told. Held for both reasons, the card is the heads' (they decide both). A proposal the agent makes with
//! its `propose` tool (see `approvals`) is another way, which this does not change.
//!
//! The guard is for the agent's work only: people's pushes, imports, merges from the web and pull requests keep their
//! own rules (people push their own commits).

use std::{collections::HashSet, path::Path as FsPath, sync::Arc};

use polybius_protocol::{
    HeldCommit, HeldCommits, Id, Timestamp, User,
    access::{Role, workspace_role},
    words::{Words, counted, words},
};
use serde::{Deserialize, Serialize};

use super::{Copy, Landed, Landing, SOMEONE_EARLIER, land_checked, side_branch, unmerged};
use crate::{
    AppState,
    handle_history::Holders,
    repos::{Identity, Refs, is_object_id},
};

/// Why a branch holds the agent's commits for their authorship (see `unmerged`): waiting for a head, denied, or
/// settled with no one left to decide them.
pub(crate) const HELD: &str = "authorship";
pub(crate) const DENIED: &str = "authorship-denied";
pub(crate) const OUTDATED: &str = "authorship-outdated";
/// Why a branch holds the agent's commits that change instructions (`is_instructions`; and nothing else held them):
/// waiting for the channel's leads or a head, denied, or settled with no one left to decide them.
pub(crate) const INSTRUCTIONS_HELD: &str = "instructions";
pub(crate) const INSTRUCTIONS_DENIED: &str = "instructions-denied";
pub(crate) const INSTRUCTIONS_OUTDATED: &str = "instructions-outdated";
/// The files that are an agent's instructions, at a repository's root or in any folder: a channel's own (`AGENTS.md`),
/// and those Claude Code reads (`CLAUDE.md`, and `CLAUDE.local.md`, its personal kind).
const INSTRUCTIONS_FILES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "CLAUDE.local.md"];
/// The folder whose every file Claude Code reads as its settings, commands, skills, hooks or agents, wherever it is.
const INSTRUCTIONS_FOLDER: &str = ".claude";
/// The file at a repository's root that gives Claude Code the servers of its tools (MCP), which act for it.
const INSTRUCTIONS_ROOT_FILE: &str = ".mcp.json";

/// Whether the file at `path` (in a repository) instructs an agent: an `AGENTS.md`, a `CLAUDE.md` or a
/// `CLAUDE.local.md` anywhere, anything in a `.claude` folder anywhere (or a `.claude` itself, a link to a folder, say),
/// or the root's `.mcp.json`. Names are matched whatever their case, as a file system that ignores it would read them
/// (`claude.md`, `.CLAUDE/`). A commit changing one is held for a card (see `instructions_changed`).
///
/// Only what is changed at those paths is seen. What they reach is not followed: a file a `CLAUDE.md` imports (`@path`)
/// can be anywhere, and so can the target of a link named as one of them, so a change made there instead is not held.
/// Following either would mean reading every new commit's whole tree and the files' words, for a guard that is about
/// the agent changing its instructions in plain sight, not a sandbox (the agent works unrestricted in its container).
fn is_instructions(path: &str) -> bool {
    let named = |part: &std::ffi::OsStr, name: &str| part.to_str().is_some_and(|part| part.eq_ignore_ascii_case(name));
    let path = FsPath::new(path);
    path.file_name().is_some_and(|name| INSTRUCTIONS_FILES.iter().any(|file| named(name, file)))
        || path.components().any(|part| named(part.as_os_str(), INSTRUCTIONS_FOLDER))
        || named(path.as_os_str(), INSTRUCTIONS_ROOT_FILE)
}
/// A branch held only for commits another card held, which a head approved since: the agent merges it as any other.
const RELEASED: &str = "approved";

/// How the commits are read: id, author, its time (seconds), committer, its time, subject, whole message (for its
/// trailers), one record each.
const FORMAT: &str = "--format=%H%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%s%x00%B%x1e";
/// The most git may say of the new commits, in bytes (more and the work does not come in).
const MAX_LOG: usize = 16 << 20;
/// How many held commits a card's text names (the others are counted).
const SHOWN: usize = 20;
/// The longest subject kept, in characters.
const SUBJECT: usize = 200;

/// Someone a commit may name: the names that are theirs (as git writes them), and their addresses.
#[derive(Clone, Debug)]
pub(crate) struct Person {
    names: Vec<String>,
    addresses: Vec<String>,
    /// Who they are among the handles held when (see `Named::person`): an address at the server's host is theirs only
    /// while they held its handle. None: by their addresses alone.
    hosted: Option<Hosted>,
}

/// A party among the handles held when: their account, the server's host, who held which handle when.
#[derive(Clone, Debug)]
struct Hosted {
    user: Id,
    host: String,
    holders: Arc<Holders>,
}

impl Person {
    /// A party of the workspace, as their commits name them: their name (or username), and their username at the
    /// server's host or GitHub's address for them, if they linked their account (see `Identity::of`).
    pub(crate) fn of(user: &User, public_origin: &str) -> Self {
        let named = Identity::of(user, public_origin);
        let own = Identity::of(&User { github_login: None, github_id: None, ..user.clone() }, public_origin);
        let mut names = vec![bare(&named.name).to_owned(), bare(&user.username).to_owned()];
        names.dedup();
        let mut addresses = vec![bare(&named.address).to_ascii_lowercase(), bare(&own.address).to_ascii_lowercase()];
        addresses.dedup();
        Person { names, addresses, hosted: None }
    }

    /// The same person, known by the name and address on their commits too (those they chose, see `signing`).
    pub(crate) fn also(mut self, identity: &Identity) -> Self {
        let (name, address) = (bare(&identity.name).to_owned(), bare(&identity.address).to_ascii_lowercase());
        if !self.names.contains(&name) {
            self.names.push(name);
        }
        if !self.addresses.contains(&address) {
            self.addresses.push(address);
        }
        self
    }

    /// Whether `name` and `address` (as a commit gives them, made at `at`) are this person's: an address at the
    /// server's host only if they held its handle then, or were its last holder before then and no one took it in
    /// between (a session begun before they were renamed still writes it).
    pub(crate) fn is(&self, name: &str, address: &str, at: Timestamp) -> bool {
        let address = bare(address);
        let at_host = self.hosted.as_ref().and_then(|hosted| {
            let (handle, host) = address.rsplit_once('@')?;
            let holders = &hosted.holders;
            let theirs = || holders.named(handle, at) == Some(hosted.user);
            host.eq_ignore_ascii_case(&hosted.host).then(theirs)
        });
        self.names.iter().any(|n| n == bare(name))
            && at_host.unwrap_or_else(|| self.addresses.iter().any(|a| a.eq_ignore_ascii_case(address)))
    }
}

/// Whom a commit credits with the work, by the `Author:` line among its trailers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Credit {
    /// No such line: the commit is by whom git says.
    Nobody,
    /// `Author: @username`: that party, by their handle (lowercase).
    Named(String),
    /// A line that names no one plainly (no `@handle`, or several different ones), as written.
    Unclear(String),
}

/// Reads whom a commit's message credits with the work: the `Author:` lines (the key in any case) of its trailers,
/// its last paragraph (never its first: a subject alone holds no trailer). Both the guard and the signing read it here,
/// so what one honours the other checked.
pub(crate) fn credit(message: &str) -> Credit {
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let Some(blank) = lines.iter().rposition(|line| line.trim().is_empty()) else { return Credit::Nobody };
    let mut named: Vec<String> = Vec::new();
    for line in &lines[blank + 1..] {
        let Some((key, value)) = line.split_once(':') else { continue };
        if !key.trim().eq_ignore_ascii_case("author") {
            continue;
        }
        let value = value.trim();
        let handle = value.strip_prefix('@').map(str::to_ascii_lowercase).filter(|h| {
            (2..=32).contains(&h.chars().count())
                && h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        });
        match handle {
            Some(handle) if !named.contains(&handle) => named.push(handle),
            Some(_) => {}
            None => return Credit::Unclear(format!("Author: {value}")),
        }
    }
    match named.len() {
        0 => Credit::Nobody,
        1 => Credit::Named(named.remove(0)),
        _ => Credit::Unclear(named.iter().map(|h| format!("@{h}")).collect::<Vec<_>>().join(", ")),
    }
}

/// Reads for whom a commit's message says the work is: the values of its `Asked-by:` lines (the key in any case), among
/// its trailers as `credit` reads them, each once, as written. Polybius's own word for work kept from an unknown request
/// (`SOMEONE_EARLIER`) names no one.
pub(crate) fn asked_by(message: &str) -> Vec<String> {
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let Some(blank) = lines.iter().rposition(|line| line.trim().is_empty()) else { return Vec::new() };
    let mut named: Vec<String> = Vec::new();
    for line in &lines[blank + 1..] {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let new = !named.iter().any(|n| n == value);
        if key.trim().eq_ignore_ascii_case("asked-by") && !value.is_empty() && value != SOMEONE_EARLIER && new {
            named.push(value.to_owned());
        }
    }
    named
}

/// The party `Asked-by:` lines name (`written`, as `asked_by` reads them), in a commit written at `at`: each by the
/// handle they held then, or gave up last before then if no one took it in between (with or without its `@`, see
/// `Named::holder`), or their name, in any case. An error, as written, when they name no party, or several.
pub(crate) fn party_asking<'a>(written: &[String], named: &'a Named, at: Timestamp) -> Result<&'a User, String> {
    let mut found: Vec<&User> = Vec::new();
    for value in written {
        let handle = value.strip_prefix('@').unwrap_or(value);
        let party = named.holder(handle, at).or_else(|| {
            // (By name, a party who was here then: under a handle.)
            let mut by_name = named.parties.iter().filter(|p| {
                !p.removed && p.display_name.trim().eq_ignore_ascii_case(value) && named.holders.held_by(p.id, at).is_some()
            });
            by_name.next().filter(|_| by_name.next().is_none())
        });
        match party {
            Some(party) if !found.iter().any(|f| f.id == party.id) => found.push(party),
            Some(_) => {}
            None => return Err(value.clone()),
        }
    }
    match found.as_slice() {
        [one] => Ok(one),
        _ => Err(written.join(", ")),
    }
}

/// The workspace's parties as the commits name them: a handle given up is free for anyone at once, so a handle in a
/// commit (its `Asked-by:` or `Author:` line, an address at the server's host) names whoever held it when the commit
/// was written (see `handle_history`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Named {
    /// The parties as they are now.
    pub(crate) parties: Vec<User>,
    /// Who held which handle when.
    holders: Arc<Holders>,
    /// Where people open the server, and its host.
    origin: String,
    host: String,
}

impl Named {
    /// The workspace's parties as they are now, and who held which handle when.
    pub(crate) async fn load(state: &AppState) -> Result<Self, String> {
        let parties = crate::auth::all_users(&state.db).await.map_err(|e| e.to_string())?;
        let history = crate::handle_history::all(&state.accounts).await.map_err(|e| e.to_string())?;
        Ok(Self::of(parties, &history, &state.public_origin))
    }

    /// The parties `parties`, who held the handles `history` says, on a server people open at `public_origin`.
    pub(crate) fn of(parties: Vec<User>, history: &[crate::handle_history::Held], public_origin: &str) -> Self {
        let known: Vec<(Id, &str)> = parties.iter().map(|p| (p.id, p.username.as_str())).collect();
        let holders = Arc::new(Holders::of(history, &known));
        let host = crate::repos::host_of(public_origin).to_owned();
        Self { holders, origin: public_origin.to_owned(), host, parties }
    }

    /// The party `handle` (in any case) names in what was written at `at`, unless they were removed since: who held
    /// it then, or who gave it up last before then if no one took it in between (a session begun before they were
    /// renamed still writes it), as `Holders::named` tells it.
    pub(crate) fn holder(&self, handle: &str, at: Timestamp) -> Option<&User> {
        let id = self.holders.named(handle, at)?;
        self.parties.iter().find(|p| p.id == id && !p.removed)
    }

    /// How the commits of `user` name them (`Person::of`), by each handle they held too (as a name), and by an
    /// address at the server's host only while they held its handle: what they made under one before they gave it up,
    /// or in a session begun then, still comes from them, and nothing dated when another held it does.
    pub(crate) fn person(&self, user: &User) -> Person {
        let mut person = Person::of(user, &self.origin);
        for (held, _) in self.holders.of_user(user.id) {
            if !held.handle.contains('~') && !person.names.contains(&held.handle) {
                person.names.push(held.handle.clone());
            }
        }
        person.hosted = Some(Hosted { user: user.id, host: self.host.clone(), holders: Arc::clone(&self.holders) });
        person
    }

    /// `identity`, the name and address the commits of the party `user` carry now, as it was at `at`: an address at
    /// the server's host is the one under the handle they held then, as `Holders::holder` tells it (before their
    /// account was made, the one it was made with, if it was that handle's first). None when they held none then: no
    /// address at the host was theirs.
    pub(crate) fn then(&self, user: Id, identity: &Identity, at: Timestamp) -> Option<Identity> {
        let at_host = identity.address.rsplit_once('@').is_some_and(|(_, host)| host.eq_ignore_ascii_case(&self.host));
        if !at_host {
            return Some(identity.clone());
        }
        let handle = self.holders.held_by(user, at)?;
        Some(Identity { name: identity.name.clone(), address: format!("{handle}@{}", self.host) })
    }
}

/// A name or an address as git keeps it: without what it drops at either end (spaces and `.,:;<>"\'`).
fn bare(text: &str) -> &str {
    text.trim_matches(|c: char| c <= ' ' || ".,:;<>\"\\'".contains(c))
}

/// A commit as the guard reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Commit {
    id: String,
    author: (String, String),
    /// When its author wrote it, in milliseconds.
    written: Timestamp,
    committer: (String, String),
    /// When it was committed, in milliseconds.
    committed: Timestamp,
    subject: String,
    /// Whom its message credits with the work.
    credit: Credit,
    /// For whom its message says the work is, as written (see `asked_by`).
    asked_by: Vec<String>,
}

/// Reads git's list of commits (see `FORMAT`). Anything it cannot read is an error: no commit goes unchecked.
fn parse(text: &str) -> Result<Vec<Commit>, String> {
    let mut commits = Vec::new();
    for record in text.split('\x1e') {
        let record = record.trim_start_matches(['\n', '\r']);
        if record.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = record.splitn(9, '\0').collect();
        let unreadable = || "git's list of the new commits could not be read".to_owned();
        let &[id, author_name, author_address, written, committer_name, committer_address, committed, subject, message] =
            fields.as_slice()
        else {
            return Err(unreadable());
        };
        if !is_object_id(id) {
            return Err(unreadable());
        }
        let time =
            |seconds: &str| seconds.trim().parse::<i64>().ok().and_then(|at| at.checked_mul(1000)).ok_or_else(unreadable);
        let (written, committed) = (time(written)?, time(committed)?);
        commits.push(Commit {
            id: id.to_owned(),
            author: (author_name.to_owned(), author_address.to_owned()),
            written,
            committer: (committer_name.to_owned(), committer_address.to_owned()),
            committed,
            subject: subject.trim_end().to_owned(),
            credit: credit(message),
            asked_by: asked_by(message),
        });
    }
    Ok(commits)
}

/// What a revision list leaves out to keep only what is new to a repository: every branch's commit (`refs`), but those
/// holding commits for their authorship (`held`).
fn known(refs: &Refs, held: &HashSet<String>) -> String {
    refs.iter()
        .filter(|(name, _)| name.strip_prefix("refs/heads/").is_some_and(|branch| !held.contains(branch)))
        .map(|(_, (_, commit))| format!("^{commit}\n"))
        .collect()
}

/// What a revision list leaves out besides (`known`): the agent's commits of the channel `channel` that came in
/// before, signed, as the copy still holds them as it made them (see `signed`). Only commits still present as objects
/// in `repo` are emitted: unreachable unsigned objects are pruned once `git gc` runs, and passing a pruned hash to
/// `git log --stdin` / `git rev-list --stdin` would fail with `fatal: bad object`.
async fn came_in(state: &AppState, repo: &FsPath, channel: Id) -> Result<String, String> {
    let ids = super::signed::brought(state, channel).await;
    if ids.is_empty() {
        return Ok(String::new());
    }
    let query: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let ran = state
        .git
        .run(repo, &["cat-file", "--batch-check=%(objectname) %(objecttype)"], Some(query.into_bytes()), MAX_LOG)
        .await
        .map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        // (Without them, commits that came in before would count as new: better to stop than bring them in twice.)
        return Err(format!("could not tell which commits came in before: {}", ran.text().trim()));
    }
    Ok(ran
        .text()
        .lines()
        .filter_map(|line| {
            let (oid, kind) = line.split_once(' ')?;
            (kind == "commit" && is_object_id(oid)).then(|| format!("^{oid}\n"))
        })
        .collect())
}

/// The commits of `tip` that bringing it into the repository of `channel` would add: those on none of its branches,
/// but the branches holding commits for their authorship (`held`), and that did not come in before, signed; newest
/// first.
async fn new_commits(
    state: &AppState,
    repo: &FsPath,
    channel: Id,
    tip: &str,
    held: &HashSet<String>,
) -> Result<Vec<Commit>, String> {
    let refs = state.git.refs(repo).await.map_err(|e| e.to_string())?;
    let revs = format!("{tip}\n{}{}", known(&refs, held), came_in(state, repo, channel).await?);
    let ran =
        state.git.run(repo, &["log", "--stdin", FORMAT], Some(revs.into_bytes()), MAX_LOG).await.map_err(|e| e.to_string())?;
    if !ran.ok {
        return Err(format!("git log failed: {}", ran.stderr.trim()));
    }
    if ran.truncated {
        return Err("there are too many new commits to check who they are by".into());
    }
    parse(&ran.text())
}

/// Which of the commits `ids` none of the repository's branches holds, but those holding commits for their authorship
/// (`held`), nor came in made again, signed, as what they became (see `signed`).
async fn unknown(
    state: &AppState,
    repo: &FsPath,
    channel: Id,
    ids: &[String],
    held: &HashSet<String>,
) -> Result<Vec<String>, String> {
    let refs = state.git.refs(repo).await.map_err(|e| e.to_string())?;
    let mut revs: String = ids.iter().filter(|id| is_object_id(id)).map(|id| format!("{id}\n")).collect();
    if revs.is_empty() {
        return Ok(Vec::new());
    }
    revs.push_str(&known(&refs, held));
    revs.push_str(&came_in(state, repo, channel).await?);
    let ran =
        state.git.run(repo, &["rev-list", "--stdin"], Some(revs.into_bytes()), MAX_LOG).await.map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git rev-list failed: {}", ran.stderr.trim()));
    }
    let listed: HashSet<String> = ran.text().lines().map(str::to_owned).collect();
    Ok(ids.iter().filter(|id| listed.contains(*id)).cloned().collect())
}

/// The instructions (`is_instructions`) that `commit` changes against `parent` (none: the empty tree).
/// (Every file it changes is listed, then those kept: Polybius runs git with its pathspecs literal, never globbed.)
async fn instructions_between(state: &AppState, repo: &FsPath, parent: Option<&str>, commit: &str) -> Result<Vec<String>, String> {
    let args: Vec<&str> = match parent {
        Some(parent) => vec!["diff", "--no-renames", "--name-only", "-z", parent, commit],
        None => vec!["diff-tree", "-r", "--root", "--no-commit-id", "--no-renames", "--name-only", "-z", commit],
    };
    let ran = state.git.run(repo, &args, None, MAX_LOG).await.map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git could not say which files a commit changes: {}", ran.stderr.trim()));
    }
    let text = ran.text();
    Ok(text
        .split('\0')
        .filter(|path| is_instructions(path))
        .map(str::to_owned)
        .collect())
}

/// Which of the commits `new` (those bringing the work in would add) change instructions (`is_instructions`), with the
/// files each changes: a commit against its parent; a merge against each of its parents the
/// repository has already (what it would change in the channel), or, when every parent is new too, the files it changes
/// against all of them (what the merge itself wrote).
async fn instructions_changed(
    state: &AppState,
    repo: &FsPath,
    new: &[String],
) -> Result<std::collections::HashMap<String, Vec<String>>, String> {
    let mut changed = std::collections::HashMap::new();
    if new.is_empty() {
        return Ok(changed);
    }
    let ids: String = new.iter().map(|id| format!("{id}\n")).collect();
    let ran = state
        .git
        .run(repo, &["rev-list", "--no-walk=unsorted", "--parents", "--stdin"], Some(ids.into_bytes()), MAX_LOG)
        .await
        .map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git could not read the new commits' parents: {}", ran.stderr.trim()));
    }
    let fresh: HashSet<&str> = new.iter().map(String::as_str).collect();
    for line in ran.text().lines() {
        let mut ids = line.split_whitespace();
        let Some(commit) = ids.next() else { continue };
        let parents: Vec<&str> = ids.collect();
        let files = match parents.as_slice() {
            [] => instructions_between(state, repo, None, commit).await?,
            [parent] => instructions_between(state, repo, Some(*parent), commit).await?,
            parents => {
                let known: Vec<&str> = parents.iter().copied().filter(|p| !fresh.contains(p)).collect();
                let mut each = Vec::new();
                for parent in if known.is_empty() { parents } else { &known[..] } {
                    each.push(instructions_between(state, repo, Some(*parent), commit).await?);
                }
                if known.is_empty() {
                    let first = each.first().cloned().unwrap_or_default();
                    first.into_iter().filter(|f| each.iter().all(|files| files.contains(f))).collect()
                } else {
                    let mut all: Vec<String> = each.concat();
                    all.sort();
                    all.dedup();
                    all
                }
            }
        };
        if !files.is_empty() {
            changed.insert(commit.to_owned(), files);
        }
    }
    Ok(changed)
}

/// Someone as a card names them: `Name (address)`.
fn written((name, address): &(String, String)) -> String {
    format!("{name} ({address})")
}

/// What a check found: the commits attributed to someone they may not be, to whom (each `Name (address)`, in order),
/// made for someone who may not change the channel, and how many other new commits come with them.
#[derive(Debug, Default)]
pub(super) struct Hold {
    commits: Vec<HeldCommit>,
    attributed_to: Vec<String>,
    others: usize,
    /// What `Author:` lines name that is no party of the workspace (a handle no one has, or several), as written.
    unknown: Vec<String>,
    /// What `Asked-by:` lines name that is no party of the workspace (or several), as written.
    unknown_asked: Vec<String>,
    /// For whom commits were made who may not change the channel (each `Name (@username)`, in order).
    not_allowed: Vec<String>,
    /// The instructions (`is_instructions`) the held commits change (in order, each once).
    instructions: Vec<String>,
    /// The held commits dated later than they came, by their short ids.
    ahead: Vec<String>,
}

/// Someone an `Author:` line credits, as a card names them: `Name (@username)`.
fn credited_as(user: &User) -> String {
    format!("{} (@{})", user.display_name, user.username)
}

/// Adds `who` to `list`, once.
fn add_once(list: &mut Vec<String>, who: &str) {
    if !list.iter().any(|w| w == who) {
        list.push(who.to_owned());
    }
}

/// Checks the commits that bringing `tip` in from `copy` would add (`me`: the agent), each on its own. For whom each
/// is: the party its `Asked-by:` line names (see `asked_by`), else whom the work was for when it was for one person
/// (else the agent's own). That party must have asked the agent in this work (`Copy::askers`; or be the agent itself,
/// whose own work is its own decision), and may change the channel (`access::may_change_channel`; never for another
/// agent: the agent names the person a request came from). Its author must be the agent or that party, and its committer the agent (or that party, when
/// Polybius commits for them what it signs); a commit crediting someone else by its `Author:` line (see `credit`) must
/// have been asked for by a head, or credit that party or the agent. A commit that changes instructions is held
/// whatever else holds it (see `instructions_changed`). What was found, if anything is held.
pub(super) async fn check(state: &AppState, repo: &FsPath, copy: &Copy, me: &User, tip: &str) -> Result<Option<Hold>, String> {
    let held: HashSet<String> = unmerged::held(state, copy.channel.id).await.into_iter().map(|u| u.branch).collect();
    let commits = new_commits(state, repo, copy.channel.id, tip, &held).await?;
    if commits.is_empty() {
        return Ok(None);
    }
    let ids: Vec<String> = commits.iter().map(|c| c.id.clone()).collect();
    let instructions = instructions_changed(state, repo, &ids).await?;
    // No commit is dated later than now: an address at the server's host names whoever holds its handle at a commit's
    // date, and no one knows who that will be. No drift is allowed for: the copies are on the server's own machine
    // and read its one clock, and git dates in whole seconds, rounded down, so a commit made before it came is never
    // dated after; one that is was dated by hand, and is held for a head, who knows who it is for. Any allowance
    // would let a commit dated just before a rename be read as the new holder's.
    // Taken before the holders are read: a rename they do not show was made after it, so after every commit let
    // through.
    let latest = crate::db::now();
    // The parties as they are now (their roles, not as when the work began), and the channel's members now; a handle in
    // a commit names whoever held it when the commit was written.
    let named = Named::load(state).await?;
    let parties = named.parties.as_slice();
    // (The agent by the handles it held too: a session begun before it was renamed commits as it was then.)
    let agent = named.person(me);
    let channel = crate::chat::channel_by_id(&state.db, copy.channel.id)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| copy.channel.clone());
    let now_of = |user: &User| parties.iter().find(|p| p.id == user.id).cloned().unwrap_or_else(|| user.clone());
    let me_now = now_of(me);
    // Whom the work was for, when it was for one person: whose commits name no one.
    let only = match copy.askers.as_slice() {
        [one] => parties.iter().find(|p| p.id == *one).cloned(),
        [] => copy.asked_for.as_ref().map(now_of),
        _ => None,
    };
    // Each party a commit is for, by name and addresses (as they chose for their commits), and whether Polybius
    // commits for them (they sign, and let the agents commit in their name).
    let mut known: std::collections::HashMap<Id, (Person, bool)> = std::collections::HashMap::new();
    let mut hold = Hold::default();
    for commit in commits {
        // For whom it is.
        let asked: Result<User, String> = match commit.asked_by.as_slice() {
            [] => Ok(only.clone().unwrap_or_else(|| me_now.clone())),
            written => party_asking(written, &named, commit.written).cloned(),
        };
        let party = asked.as_ref().ok();
        if let Some(party) = party
            && !known.contains_key(&party.id)
        {
            let chosen = crate::signing::choices(state, party).await;
            let person = named.person(party).also(&chosen.identity);
            known.insert(party.id, (person, !party.is_agent && chosen.sign && chosen.agents_commit));
        }
        let (person, commits_for) = match party {
            Some(party) if party.id != me.id => known.get(&party.id).map_or((None, false), |(p, c)| (Some(p), *c)),
            _ => (None, false),
        };
        // Asked for by that party in this work (or the agent's own), and they may change the channel.
        let asked_here = party.is_some_and(|p| {
            p.id == me.id || copy.askers.contains(&p.id) || copy.asked_for.as_ref().is_some_and(|a| a.id == p.id)
        });
        let allowed = party.is_some_and(|p| p.id == me.id || (!p.is_agent && crate::access::may_change_channel(p, &channel)));
        let asked_by_head = party.is_some_and(|p| p.id != me.id && workspace_role(p) == Role::Head);
        // Whom it credits, if anyone: the party (and how their commits name them), or what names no one, as written.
        let credited: Result<Option<(&User, Person)>, String> = match &commit.credit {
            Credit::Nobody => Ok(None),
            Credit::Named(handle) => match named.holder(handle, commit.written) {
                Some(user) => {
                    let chosen = crate::signing::choices(state, user).await;
                    Ok(Some((user, named.person(user).also(&chosen.identity))))
                }
                None => Err(format!("@{handle}")),
            },
            Credit::Unclear(written) => Err(written.clone()),
        };
        // (A head asked, or it credits whom it is for or the agent itself: it stands without a card.)
        let credit_fits = match &credited {
            Ok(None) => true,
            Ok(Some((user, _))) => asked_by_head || user.id == me.id || party.is_some_and(|p| p.id == user.id),
            Err(_) => false,
        };
        // (Each by their name and address when it was written, or committed: an address at the server's host is whoever
        // held its handle then.)
        let ((name, address), at) = (&commit.author, commit.written);
        let is_party = |name: &str, address: &str, at| person.is_some_and(|p| p.is(name, address, at));
        let is_credited =
            |name: &str, address: &str| credit_fits && matches!(&credited, Ok(Some((_, p))) if p.is(name, address, at));
        // (Dated later than now, it names no one yet.)
        let author_fits =
            at <= latest && (agent.is(name, address, at) || is_party(name, address, at) || is_credited(name, address));
        // (Committed by the agent, or by whom it is for, as Polybius commits what it signs for them.)
        let ((committer_name, committer_address), at) = (&commit.committer, commit.committed);
        let committer_fits = at <= latest
            && (agent.is(committer_name, committer_address, at)
                || (commits_for && is_party(committer_name, committer_address, at)));
        if commit.written.max(commit.committed) > latest {
            add_once(&mut hold.ahead, &commit.id.chars().take(7).collect::<String>());
        }
        // (Each instructions file it changes holds it, whatever else.)
        let changes = instructions.get(&commit.id);
        for file in changes.into_iter().flatten() {
            add_once(&mut hold.instructions, file);
        }
        if author_fits && committer_fits && credit_fits && asked_here && allowed {
            match changes {
                Some(_) => {
                    let subject: String = commit.subject.chars().take(SUBJECT).collect();
                    let author = written(&commit.author);
                    hold.commits.push(HeldCommit { id: commit.id, subject, author, committer: None });
                }
                None => hold.others += 1,
            }
            continue;
        }
        let credit = match &credited {
            Ok(Some((user, _))) => Some(credited_as(user)),
            Ok(None) => None,
            Err(written) => {
                add_once(&mut hold.unknown, written);
                Some(written.clone())
            }
        };
        let credit = credit.filter(|_| !credit_fits);
        let (author, committer) = (written(&commit.author), written(&commit.committer));
        for (fits, who) in
            [(credit.is_none(), credit.as_ref()), (author_fits, Some(&author)), (committer_fits, Some(&committer))]
        {
            if let Some(who) = who.filter(|_| !fits) {
                add_once(&mut hold.attributed_to, who);
            }
        }
        match (&asked, asked_here, allowed) {
            (Err(written), ..) => add_once(&mut hold.unknown_asked, written),
            // (Named by someone who did not ask: it would come in as theirs.)
            (Ok(party), false, _) => add_once(&mut hold.attributed_to, &credited_as(party)),
            (Ok(party), true, false) => add_once(&mut hold.not_allowed, &credited_as(party)),
            _ => {}
        }
        let subject: String = commit.subject.chars().take(SUBJECT).collect();
        // (Shown as by whom it credits, when that is what holds it.)
        let author = credit.unwrap_or(author);
        hold.commits.push(HeldCommit { id: commit.id, subject, author, committer: (!committer_fits).then_some(committer) });
    }
    Ok((!hold.commits.is_empty()).then_some(hold))
}

/// Commits held for their authorship, as their card keeps them: what it shows, and what bringing them in needs (the
/// branch they wait on and its commit, where the work started, where it was going, for whom and by which agent, and
/// where it was asked).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Held {
    #[serde(deserialize_with = "polybius_protocol::id::channel_as_kept")]
    pub channel: Id,
    pub channel_name: String,
    pub branch: String,
    pub tip: String,
    pub base: String,
    /// Where they were going: `main`, or the reason of a branch of their own (`stopped`, `kept`).
    pub landing: String,
    /// Who asked, as the merge's message and the notices say it.
    pub asked_by: String,
    /// Who asked, as the card names them (none: the agent did it on its own, a scheduled wake-up say).
    pub asked: Option<String>,
    /// Whose name, besides the agent's, their commits could carry: the person the work was for (both as cards kept
    /// before people had identifiers name them, too).
    #[serde(default, deserialize_with = "polybius_protocol::id::user_if_kept")]
    pub author: Option<Id>,
    #[serde(deserialize_with = "polybius_protocol::id::user_as_kept")]
    pub agent: Id,
    #[serde(default, deserialize_with = "polybius_protocol::id::place_if_kept")]
    pub place: Option<(Id, Option<Id>)>,
    pub attributed_to: Vec<String>,
    /// The commits attributed to someone they may not be, every one (full ids).
    pub commits: Vec<HeldCommit>,
    /// How many other commits of the same work wait with them.
    pub others: usize,
    /// What their `Author:` lines name that is no party of the workspace, as written.
    #[serde(default)]
    pub unknown: Vec<String>,
    /// What their `Asked-by:` lines name that is no party of the workspace (or several), as written.
    #[serde(default)]
    pub unknown_asked: Vec<String>,
    /// For whom they were made who may not change the channel (`Name (@username)`).
    #[serde(default)]
    pub not_allowed: Vec<String>,
    /// The instructions (`AGENTS.md`, `CLAUDE.md`, `.claude/…`, see `is_instructions`) they change (each held for it).
    #[serde(default)]
    pub instructions: Vec<String>,
    /// Those dated later than they came, by their short ids.
    #[serde(default)]
    pub ahead: Vec<String>,
    /// Once approved, where they went.
    #[serde(default)]
    pub outcome: Option<String>,
}

impl Held {
    /// What their card shows.
    pub(crate) fn shown(&self) -> HeldCommits {
        let short = |c: &HeldCommit| HeldCommit { id: c.id.chars().take(7).collect(), ..c.clone() };
        HeldCommits {
            channel: format!("#{}", self.channel_name),
            branch: self.branch.clone(),
            asked_by: self.asked.clone(),
            attributed_to: self.attributed_to.clone(),
            commits: self.commits.iter().take(SHOWN).map(short).collect(),
            more: u32::try_from(self.commits.len().saturating_sub(SHOWN)).unwrap_or(u32::MAX),
            others: u32::try_from(self.others).unwrap_or(u32::MAX),
            outcome: self.outcome.clone(),
            not_allowed: self.not_allowed.clone(),
            instructions: self.instructions.clone(),
        }
    }

    /// Whether they are held only for the instructions they change: the channel's leads and the heads decide them,
    /// in the channel, as a proposal for its instructions. (Held for their authorship too, the heads decide.)
    pub(crate) fn for_instructions_only(&self) -> bool {
        !self.instructions.is_empty()
            && self.attributed_to.is_empty()
            && self.not_allowed.is_empty()
            && self.unknown_asked.is_empty()
    }

    /// Where they were going.
    fn landing(&self) -> Landing {
        match self.landing.as_str() {
            "main" => Landing::Main,
            "kept" => Landing::Branch("kept"),
            _ => Landing::Branch("stopped"),
        }
    }

    /// Who asked, for each reader's language.
    fn asked_said(&self) -> Words {
        match self.asked.as_deref() {
            Some(asked) => words("asked by {name}").with("name", asked),
            None => words("on its own"),
        }
    }

    /// Who asked, in words.
    fn asked_in_words(&self) -> String {
        self.asked.as_deref().map_or_else(|| "on its own".to_owned(), |asked| format!("asked by {asked}"))
    }

    /// Why they are held, in words: `attributed to A`, `for B, who may not change it`, or `for no one known`, then
    /// `changing AGENTS.md` (each that applies, joined).
    fn why_in_words(&self) -> String {
        let mut why = Vec::new();
        if !self.attributed_to.is_empty() {
            why.push(format!("attributed to {}", names_in_words(&self.attributed_to)));
        }
        if !self.not_allowed.is_empty() {
            why.push(format!("for {}, who may not change it", names_in_words(&self.not_allowed)));
        }
        if why.is_empty() && !self.for_instructions_only() {
            why.push("for no one known".to_owned());
        }
        if !self.instructions.is_empty() {
            why.push(format!("changing {}", names_in_words(&self.instructions)));
        }
        match why.as_slice() {
            [one] => one.clone(),
            [first @ .., last] => format!("{}, and {last}", first.join(", ")),
            [] => "for no one known".to_owned(),
        }
    }

    /// What their card says (`agent`: the agent's name): that the agent made them, attributed to whom, where and for
    /// whom, then each (the first few), and the branch they wait on. What the agent wrote in them never mentions
    /// anyone.
    fn text(&self, agent: &str) -> String {
        let n = self.commits.len();
        let them = if n == 1 { "it" } else { "them" };
        let mut text = format!(
            "{agent} made {} {} in #{} ({}): approve to bring {them} in, or deny.",
            count(n),
            self.why_in_words(),
            self.channel_name,
            self.asked_in_words()
        );
        for commit in self.commits.iter().take(SHOWN) {
            let short: String = commit.id.chars().take(7).collect();
            let committed = commit.committer.as_ref().map(|by| format!(", committed by {}", unmention(by))).unwrap_or_default();
            text.push_str(&format!(
                "\n- `{short}` {}, by {}{committed}",
                unmention(&commit.subject),
                unmention(&commit.author)
            ));
        }
        if n > SHOWN {
            text.push_str(&format!("\n- and {} more", n - SHOWN));
        }
        match self.others {
            0 => {}
            1 => text.push_str(&format!("\n1 more commit of the same work waits with {them}.")),
            more => text.push_str(&format!("\n{more} more commits of the same work wait with {them}.")),
        }
        if !self.unknown.is_empty() {
            let named = names_in_words(&self.unknown);
            text.push_str(&format!("\nAn `Author:` line names {named}: no party of the workspace goes by that."));
        }
        if !self.unknown_asked.is_empty() {
            let named = names_in_words(&self.unknown_asked);
            text.push_str(&format!("\nAn `Asked-by:` line names {named}: no party of the workspace goes by that."));
        }
        if !self.ahead.is_empty() {
            let (ids, verb) = (ahead_in_words(&self.ahead), if self.ahead.len() == 1 { "is" } else { "are" });
            text.push_str(&format!(
                "\n{ids} {verb} dated later than now: an address at this server names whoever holds its handle at a commit's date."
            ));
        }
        let wait = if n + self.others == 1 { "It waits" } else { "They wait" };
        text.push_str(&format!("\n{wait} on the branch {}.", self.branch));
        text
    }
}

/// Commits by their short ids, in words: `` `abc1234` ``, `` `abc1234` and `def5678` ``…
fn ahead_in_words(ids: &[String]) -> String {
    names_in_words(&ids.iter().map(|id| format!("`{id}`")).collect::<Vec<_>>())
}

/// `1 commit`, `2 commits`.
fn count(n: usize) -> String {
    if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") }
}

/// People, in words: `A`, `A and B`, `A, B and C`, `A, B, C and 2 more`.
fn names_in_words(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| unmention(n)).collect();
    match names.as_slice() {
        [] => "someone else".to_owned(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= 4 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

/// People, for each reader's language: `A`, `A and B`, `A, B and C`, `A, B, C and 2 more`.
fn names_said(names: &[String]) -> Words {
    let names: Vec<String> = names.iter().map(|n| unmention(n)).collect();
    match names.as_slice() {
        [] => words("someone else"),
        [one] => Words::from(one.as_str()),
        [first @ .., last] if names.len() <= 4 => {
            words("{names} and {last}").with("names", first.join(", ")).with("last", last)
        }
        _ => counted(names.len() - 3, "{names} and {n} more", "{names} and {n} more").with("names", names[..3].join(", ")),
    }
}

/// Text written by the agent, made safe to post: an `@` that would start a mention (not inside an address) is shown as
/// a full-width ＠.
fn unmention(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before: Option<char> = None;
    for c in text.chars() {
        let mentions = c == '@' && before.is_none_or(|b| !b.is_alphanumeric());
        out.push(if mentions { '\u{FF20}' } else { c });
        before = Some(c);
    }
    out
}

/// The cards of held commits in a channel: each one's request, state, and what it keeps.
async fn cards(state: &AppState, channel: Id) -> Vec<(Id, String, Held)> {
    match crate::approvals::held_commits_cards(&state.db).await {
        Ok(cards) => cards
            .into_iter()
            .filter_map(|(id, decided, summary)| Some((id, decided, serde_json::from_str::<Held>(&summary).ok()?)))
            .filter(|(_, _, held)| held.channel == channel)
            .collect(),
        Err(e) => {
            tracing::error!("Could not read the cards of the agent's held commits: {e}");
            Vec::new()
        }
    }
}

/// Holds the commits a check found (`hold`, in what bringing `tip` in from `copy` would add) on a branch of their own,
/// and puts them to the heads on a card, unless a card holds them already or a head denied or withdrew them. Answers where they
/// went, in words for the place and for the channel.
#[allow(clippy::too_many_arguments)]
pub(super) async fn hold(
    state: &AppState,
    repo: &FsPath,
    copy: &Copy,
    me: &User,
    asked_by: &str,
    identity: &Identity,
    tip: &str,
    landing: Landing,
    hold: Hold,
) -> Result<Landed, String> {
    let cards = cards(state, copy.channel.id).await;
    // (A card withdrawn, deleted while it waited, refused them as a denial does: they stay out.)
    let decided = |wanted: &[&str]| -> HashSet<String> {
        let wanted = |d: &String| wanted.contains(&d.as_str());
        cards.iter().filter(|(_, d, _)| wanted(d)).flat_map(|(_, _, h)| h.commits.iter().map(|c| c.id.clone())).collect()
    };
    let (waiting, denied) = (decided(&["pending"]), decided(&["denied", "withdrawn"]));
    let ids: Vec<String> = hold.commits.iter().map(|c| c.id.clone()).collect();
    let again = ids.iter().all(|id| waiting.contains(id) || denied.contains(id));
    let refused = again && ids.iter().any(|id| denied.contains(id));
    // (Held only for the instructions they change: the channel's leads and the heads decide.)
    let instructions_only = !hold.instructions.is_empty()
        && hold.attributed_to.is_empty()
        && hold.not_allowed.is_empty()
        && hold.unknown_asked.is_empty();
    let why = match (refused, instructions_only) {
        (false, false) => HELD,
        (true, false) => DENIED,
        (false, true) => INSTRUCTIONS_HELD,
        (true, true) => INSTRUCTIONS_DENIED,
    };
    // The same tip held again (a lane brought in at every session's end, say) stays on the branch that holds it already,
    // rather than on a new one each time.
    let holding = if again { holding_branch(state, repo, &cards, tip).await } else { None };
    let side = match holding {
        Some(branch) => {
            unmerged::Unmerged { channel: copy.channel.id, branch, why: why.to_owned(), files: ids, place: copy.place }
        }
        None => side_branch(state, repo, copy, me, identity, tip, why, ids).await?,
    };
    // Who asked: the people the work was for (a session's, all of them), else whom its copy names.
    let mut askers = Vec::new();
    for id in &copy.askers {
        if let Ok(Some(user)) = crate::auth::user_by_id(&state.db, *id).await
            && user.id != me.id
        {
            askers.push(user.display_name);
        }
    }
    let asked = match (&copy.asked_for, askers.is_empty()) {
        (_, false) => Some(names_in_words(&askers)),
        (Some(asker), true) => Some(asker.display_name.clone()),
        (None, true) if asked_by == SOMEONE_EARLIER => Some(SOMEONE_EARLIER.to_owned()),
        (None, true) => None,
    };
    let held = Held {
        channel: copy.channel.id,
        channel_name: copy.channel.name.clone(),
        branch: side.branch.clone(),
        tip: tip.to_owned(),
        base: copy.base.clone(),
        landing: match landing {
            Landing::Main => "main".to_owned(),
            Landing::Branch(why) => why.to_owned(),
        },
        asked_by: asked_by.to_owned(),
        asked,
        author: copy.asked_for.as_ref().map(|u| u.id),
        agent: me.id,
        place: copy.place,
        attributed_to: hold.attributed_to,
        commits: hold.commits,
        others: hold.others,
        unknown: hold.unknown,
        unknown_asked: hold.unknown_asked,
        not_allowed: hold.not_allowed,
        instructions: hold.instructions,
        ahead: hold.ahead,
        outcome: None,
    };
    // Said where the work was asked and in the channel, in Polybius's words, of the agent in the third person.
    let (a, main, branch) = (&me.display_name, &copy.main, &side.branch);
    let (n, total) = (held.commits.len(), held.commits.len() + held.others);
    // Why, first: attributed to someone else; else made for someone who may not change the channel; else for no one
    // known (an `Asked-by:` line naming no party).
    let attributed = !held.attributed_to.is_empty();
    let whom =
        if attributed || held.not_allowed.is_empty() { names_said(&held.attributed_to) } else { names_said(&held.not_allowed) };
    let files = names_said(&held.instructions);
    let what = |at: Words| {
        let what = match (attributed, held.not_allowed.is_empty(), held.others) {
            _ if instructions_only && held.others == 0 => {
                counted(n, "{agent}'s {n} commit {at} changes {files}", "{agent}'s {n} commits {at} change {files}")
            }
            _ if instructions_only => words("{agent}'s {total} {at} include {count} that change {files}"),
            (true, _, 0) => counted(
                n,
                "{agent}'s {n} commit {at} is attributed to {whom}",
                "{agent}'s {n} commits {at} are attributed to {whom}",
            ),
            (true, _, _) => words("{agent}'s {total} {at} include {count} attributed to {whom}"),
            (false, false, 0) => counted(
                n,
                "{agent}'s {n} commit {at} is for {whom}, who may not change that channel",
                "{agent}'s {n} commits {at} are for {whom}, who may not change that channel",
            ),
            (false, false, _) => words("{agent}'s {total} {at} include {count} for {whom}, who may not change that channel"),
            (false, true, 0) => {
                counted(n, "{agent}'s {n} commit {at} is for no one known", "{agent}'s {n} commits {at} are for no one known")
            }
            (false, true, _) => words("{agent}'s {total} {at} include {count} for no one known"),
        };
        let what = what.with("total", counted(total, "{n} commit", "{n} commits")).with("count", n);
        what.with("agent", a).with("at", at).with("whom", whom.clone()).with("files", files.clone())
    };
    let then = if instructions_only && refused {
        counted(total, ", which was denied or withdrawn, so it is on the branch {branch}", ", which were denied or withdrawn, so they are on the branch {branch}")
    } else if instructions_only && again {
        counted(
            total,
            ", which wait for a decision already, so it is on the branch {branch} too",
            ", which wait for a decision already, so they are on the branch {branch} too",
        )
    } else if instructions_only {
        counted(
            total,
            ", so it is on the branch {branch} until the channel's leads or a head approve or deny it",
            ", so they are on the branch {branch} until the channel's leads or a head approve or deny them",
        )
    } else if refused {
        counted(
            total,
            ", which a head denied or withdrew, so it is on the branch {branch}",
            ", which a head denied or withdrew, so they are on the branch {branch}",
        )
    } else if again {
        counted(
            total,
            ", which wait for a head's decision already, so it is on the branch {branch} too",
            ", which wait for a head's decision already, so they are on the branch {branch} too",
        )
    } else {
        counted(
            total,
            ", so it is on the branch {branch} until a head approves or denies it",
            ", so they are on the branch {branch} until a head approves or denies them",
        )
    };
    let then = then.with("branch", branch);
    let here = what(words("in #{channel}").with("channel", &copy.channel.name));
    let there = what(words("({asked})").with("asked", held.asked_said()));
    // (An `Author:` or `Asked-by:` line naming no party is said plainly, for the agent to correct it; and who may not
    // change the channel, when that is not said first.)
    let not_on = |what: Words| {
        let said = match held.unknown.as_slice() {
            [] => words("**Not on {main}:** {what}{then}: it is not on {main}."),
            names => words(
                "**Not on {main}:** {what}{then}: it is not on {main}. An `Author:` line names {names}: no party of the \
                 workspace goes by that.",
            )
            .with("names", names_said(names)),
        };
        let mut said = said.with("main", main).with("what", what).with("then", then.clone());
        if attributed && !held.not_allowed.is_empty() {
            let more = words("{whom} may not change that channel.").with("whom", names_said(&held.not_allowed));
            said = words("{said} {more}").with("said", said).with("more", more);
        }
        if !held.unknown_asked.is_empty() {
            let more = words("An `Asked-by:` line names {names}: no party of the workspace goes by that.")
                .with("names", names_said(&held.unknown_asked));
            said = words("{said} {more}").with("said", said).with("more", more);
        }
        if !instructions_only && !held.instructions.is_empty() {
            let more = words("The work also changes {files}.").with("files", files.clone());
            said = words("{said} {more}").with("said", said).with("more", more);
        }
        if !held.ahead.is_empty() {
            let more = counted(
                held.ahead.len(),
                "{commits} is dated later than now: an address at this server names whoever holds its handle at a commit's date.",
                "{commits} are dated later than now: an address at this server names whoever holds its handle at a commit's date.",
            )
            .with("commits", ahead_in_words(&held.ahead));
            said = words("{said} {more}").with("said", said).with("more", more);
        }
        said
    };
    let landed = Landed { said: not_on(here), onto_main: false, notice: Some(not_on(there)), held: true, tip: tip.to_owned() };
    if again {
        return Ok(landed);
    }
    // The agent is told, where the work was asked (its notice, beside the card and `requests`, `unmerged`).
    if let Some(at) = copy.place {
        let listed: Vec<String> = held
            .commits
            .iter()
            .take(SHOWN)
            .map(|c| format!("`{}` {}", c.id.chars().take(7).collect::<String>(), unmention(&c.subject)))
            .collect();
        let deciders =
            if instructions_only { "The channel's leads or a head approve or deny them" } else { "A head approves or denies them" };
        let told = format!(
            "{} The commits: {}. {deciders} on a card (your `requests` tool shows how it stands; \
             `unmerged` lists the branch): do not build on them meanwhile.",
            landed.said.english(),
            listed.join("; ")
        );
        let asker = copy.askers.last().copied().or(copy.asked_for.as_ref().map(|u| u.id)).unwrap_or(me.id);
        super::note_for(state, at, me.id, asker, &told).await;
    }
    let summary = serde_json::to_string(&held).map_err(|e| e.to_string())?;
    let action = format!("Bring in {} {}", count(n), held.why_in_words());
    let place = card_place(state, copy, me).await;
    // (Decided as what is the channel's they are held in: by its leads and the heads for its instructions alone.)
    let channel = crate::chat::channel_by_id(&state.db, copy.channel.id).await.ok().flatten();
    let channel = channel.unwrap_or_else(|| copy.channel.clone());
    let posted = if instructions_only {
        crate::approvals::hold_instructions_commits(state, &place, &channel, &action, &summary, &held.text(a)).await
    } else {
        crate::approvals::hold_commits(state, &place, &channel, &action, &summary, &held.text(a)).await
    };
    match posted {
        Ok(id) => tracing::info!("The agent's commits on {branch} wait for a head (request {id})"),
        Err(e) => tracing::error!("The card of the agent's held commits on {branch} could not be posted: {e}"),
    }
    Ok(landed)
}

/// The branch of a card of the channel (`cards`, waiting, denied or withdrawn) that is at `tip` still, if one is.
async fn holding_branch(state: &AppState, repo: &FsPath, cards: &[(Id, String, Held)], tip: &str) -> Option<String> {
    let refs = state.git.refs(repo).await.ok()?;
    cards
        .iter()
        .filter(|(_, decided, held)| matches!(decided.as_str(), "pending" | "denied" | "withdrawn") && held.tip == tip)
        .map(|(_, _, held)| &held.branch)
        .find(|branch| refs.get(&format!("refs/heads/{branch}")).is_some_and(|(_, at)| at == tip))
        .cloned()
}

/// Where a held commits' card says the work was asked (where the agent is told what became of it): where it was, else
/// the channel itself.
async fn card_place(state: &AppState, copy: &Copy, me: &User) -> crate::approvals::Place {
    let asked_in = match copy.place {
        Some((id, thread_root)) => crate::chat::channel_by_id(&state.db, id).await.ok().flatten().map(|c| (c, thread_root)),
        None => None,
    };
    let (channel, thread_root) = asked_in.unwrap_or_else(|| (copy.channel.clone(), None));
    crate::approvals::Place {
        channel,
        thread_root,
        asker: copy.asked_for.clone().unwrap_or_else(|| me.clone()),
        agent: me.clone(),
    }
}

/// What came of approving held commits.
pub(crate) enum Approved {
    /// Their branch changed or is gone since (or their channel): nothing came in.
    Outdated,
    /// They came in: where they went, in words.
    Landed(Words),
}

/// A head approved held commits: they come in as they would have, from where their branch is (which must not have
/// moved), and are told in the channel as pushed. Their branch goes (they are on the main branch, or a branch of their
/// own now); the branches held only for commits that came in so are let go.
pub(crate) async fn approve(state: &AppState, held: &Held) -> Result<Approved, String> {
    let said = |e: crate::error::ApiError| e.to_string();
    let Some(channel) = crate::chat::channel_by_id(&state.db, held.channel).await.map_err(said)? else {
        return Ok(Approved::Outdated);
    };
    let agent = crate::auth::user_by_id(&state.db, held.agent).await.map_err(said)?.ok_or("the agent is gone")?;
    let author = match held.author {
        Some(id) => crate::auth::user_by_id(&state.db, id).await.map_err(said)?,
        None => None,
    };
    let repo = state.git.path_of(channel.id);
    if !repo.is_dir() {
        return Ok(Approved::Outdated);
    }
    let identity = Identity::of(&agent, &state.public_origin);
    let lock = state.git.push_lock(channel.id);
    let _held = lock.lock().await;
    crate::folders::flush_drafts(state, channel.id, &repo).await.map_err(|e| e.to_string())?;
    let refs = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
    let full = format!("refs/heads/{}", held.branch);
    if refs.get(&full).map(|(_, commit)| commit.as_str()) != Some(held.tip.as_str()) {
        return Ok(Approved::Outdated);
    }
    let head = crate::repos::self_head(&state.git, &repo).await.map_err(|e| e.to_string())?;
    let now = refs.get(&head).map(|(_, commit)| commit.clone()).ok_or("the main branch is gone")?;
    let main = head.strip_prefix("refs/heads/").unwrap_or(&head).to_owned();
    // Their branch goes first, so what comes in is told as new; it comes back if they cannot come in.
    let gone = state
        .git
        .run_as(&repo, &["update-ref", "-d", &full, &held.tip], None, 1024, Some(&identity))
        .await
        .map_err(|e| e.to_string())?;
    if !gone.ok {
        return Ok(Approved::Outdated);
    }
    let before = state.git.refs(&repo).await.map_err(|e| e.to_string())?;
    let copy = Copy {
        channel: channel.clone(),
        repo: repo.clone(),
        path: repo.clone(),
        name: super::view::name(&channel),
        main: main.clone(),
        base: held.base.clone(),
        writable: true,
        author: match &author {
            Some(user) => crate::signing::author_for(state, user).await,
            None => None,
        },
        asked_for: author,
        askers: Vec::new(),
        in_their_name: true,
        place: held.place,
        own: None,
    };
    let landed = if state.git.contains(&repo, &held.tip, &now).await == Some(true) {
        let already = words("{agent}'s commits were on {main} already.").with("agent", &agent.display_name).with("main", &main);
        Ok(Landed { said: already, onto_main: true, notice: None, held: false, tip: held.tip.clone() })
    } else {
        land_checked(state, &repo, &copy, &agent, &held.asked_by, &identity, &now, &held.tip, held.landing()).await
    };
    let landed = match landed {
        Ok(landed) => landed,
        Err(problem) => {
            let back = state.git.run_as(&repo, &["update-ref", &full, &held.tip, ""], None, 1024, Some(&identity)).await;
            if !back.is_ok_and(|ran| ran.ok) {
                tracing::error!("The agent's held branch {} could not come back", held.branch);
            }
            return Err(problem);
        }
    };
    unmerged::forget(state, channel.id, &held.branch).await;
    // Told in the channel as the agent's push (each commit's notice as from whom it is attributed to, now approved).
    crate::announce::said_in_channel(state, &agent, channel.id, &channel.name, &repo, &before).await;
    if let Some(notice) = &landed.notice {
        crate::ended::notice(state, &channel, &agent, None, &notice.clone().into()).await;
    }
    if landed.onto_main {
        unmerged::sweep(state, Some(channel.id)).await;
    }
    release(state, &repo, channel.id).await;
    Ok(Approved::Landed(landed.said))
}

/// After a head approved held commits: a branch held only for commits a card held already, with no card of its own,
/// is let go once none of its commits waits any more (each is on a branch that holds none for its authorship): the
/// agent merges it then, as its other branches.
async fn release(state: &AppState, repo: &FsPath, channel: Id) {
    let carded: HashSet<String> =
        cards(state, channel).await.into_iter().filter(|(_, d, _)| d == "pending").map(|(_, _, h)| h.branch).collect();
    let held = unmerged::held(state, channel).await;
    let names: HashSet<String> = held.iter().map(|u| u.branch.clone()).collect();
    for branch in held.iter().filter(|u| (u.why == HELD || u.why == INSTRUCTIONS_HELD) && !carded.contains(&u.branch)) {
        match unknown(state, repo, channel, &branch.files, &names).await {
            Ok(left) if left.is_empty() => unmerged::set_why(state, channel, &branch.branch, RELEASED).await,
            Ok(_) => {}
            Err(problem) => tracing::warn!("Could not tell whether {} may be let go: {problem}", branch.branch),
        }
    }
}

/// A head denied held commits: their branch stays, flagged, and so does any branch held only for some of them, with
/// no card of its own.
pub(crate) async fn deny(state: &AppState, held: &Held) {
    flag(state, held, (DENIED, INSTRUCTIONS_DENIED)).await;
}

/// Held commits were settled with no one left to decide them (see `approvals::relocate`): their branch stays, flagged
/// so, and so does any branch held only for some of them, with no card of its own.
pub(crate) async fn outdated(state: &AppState, held: &Held) {
    flag(state, held, (OUTDATED, INSTRUCTIONS_OUTDATED)).await;
}

/// Flags the branch of held commits no longer waiting, and any branch still waiting only for some of them with no card
/// of its own, with why each stays (`whys`: held for their authorship, and held only for the instructions they change).
async fn flag(state: &AppState, held: &Held, whys: (&str, &str)) {
    let (for_authorship, for_instructions) = whys;
    let own_why = if held.for_instructions_only() { for_instructions } else { for_authorship };
    unmerged::set_why(state, held.channel, &held.branch, own_why).await;
    let settled: HashSet<&str> = held.commits.iter().map(|c| c.id.as_str()).collect();
    let carded: HashSet<String> = cards(state, held.channel)
        .await
        .into_iter()
        .filter(|(_, d, other)| d == "pending" && other.branch != held.branch)
        .map(|(_, _, other)| other.branch)
        .collect();
    for branch in unmerged::held(state, held.channel).await {
        let waiting = branch.why == HELD || branch.why == INSTRUCTIONS_HELD;
        let along = waiting && branch.branch != held.branch && !carded.contains(&branch.branch);
        if along && branch.files.iter().any(|id| settled.contains(id.as_str())) {
            let why = if branch.why == HELD { for_authorship } else { for_instructions };
            unmerged::set_why(state, held.channel, &branch.branch, why).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::u;

    fn user(username: &str, name: &str, github: Option<(&str, i64)>) -> User {
        serde_json::from_value(serde_json::json!({
            "id": u(7), "username": username, "display_name": name,
            "github_login": github.map(|g| g.0), "github_id": github.map(|g| g.1),
        }))
        .unwrap()
    }

    #[test]
    fn a_person_is_known_by_their_name_and_either_address() {
        let ada = Person::of(&user("ada", "Ada", Some(("adagh", 42))), "https://chat.example.com:4444");
        assert!(ada.is("Ada", "42+adagh@users.noreply.github.com", 0));
        assert!(ada.is("Ada", "ada@chat.example.com", 0));
        assert!(ada.is("ada", "ADA@chat.example.com", 0));
        // As git writes them: what it drops at either end is no difference.
        assert!(ada.is(" Ada.", "<ada@chat.example.com>", 0));
        // Her name with another address, or another name with hers: not her.
        assert!(!ada.is("Ada", "ada@elsewhere.example", 0));
        assert!(!ada.is("Bo", "ada@chat.example.com", 0));
        // Without a GitHub account linked, only her username at the host.
        let bo = Person::of(&user("bo", "Bo", None), "https://chat.example.com");
        assert!(bo.is("Bo", "bo@chat.example.com", 0));
        assert!(!bo.is("Bo", "42+adagh@users.noreply.github.com", 0));
    }

    #[test]
    fn an_agents_instructions_are_its_md_files_claude_folders_and_mcp_servers_whatever_their_case() {
        let held = [
            "AGENTS.md",
            "docs/AGENTS.md",
            "CLAUDE.md",
            "a/b/CLAUDE.md",
            "CLAUDE.local.md",
            "web/CLAUDE.local.md",
            ".claude/settings.json",
            "web/.claude/agents/x.md",
            ".claude",
            ".mcp.json",
            // (Whatever the case, as a file system that ignores it reads them.)
            "agents.md",
            "docs/Claude.md",
            "claude.LOCAL.md",
            ".CLAUDE/commands/x.md",
            ".MCP.json",
        ];
        for path in held {
            assert!(is_instructions(path), "{path}");
        }
        let free = ["README.md", "src/claude.rs", "x/.claudeignore", "my.claude/a", "web/.mcp.json", "CLAUDE.md.bak"];
        for path in free {
            assert!(!is_instructions(path), "{path}");
        }
    }

    #[test]
    fn git_s_list_is_read_whole_or_not_at_all() {
        let id = "a".repeat(40);
        let text = format!(
            "{id}\0Ada\0ada@x\x001700000000\0Claude\0claude@x\x001700000002\0fix: one\0fix: one\n\nAuthor: @bo\n\x1e\n{id}\0Bo\0\
             bo@x\x001700000001\0Claude\0claude@x\x001700000003\0\0\x1e\n"
        );
        let commits = parse(&text).unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].author, ("Ada".to_owned(), "ada@x".to_owned()));
        assert_eq!((commits[0].written, commits[1].written), (1_700_000_000_000, 1_700_000_001_000));
        assert_eq!(commits[0].committer, ("Claude".to_owned(), "claude@x".to_owned()));
        assert_eq!((commits[0].committed, commits[1].committed), (1_700_000_002_000, 1_700_000_003_000));
        assert_eq!((commits[0].subject.as_str(), commits[1].subject.as_str()), ("fix: one", ""));
        assert_eq!((commits[0].credit.clone(), commits[1].credit.clone()), (Credit::Named("bo".into()), Credit::Nobody));
        assert!(parse("").unwrap().is_empty());
        assert!(parse(&format!("{id}\0Ada\0ada@x\x1e\n")).is_err());
        assert!(parse("nope\0Ada\0ada@x\x001\0Claude\0claude@x\0s\0s\x1e").is_err());
        assert!(parse(&format!("{id}\0Ada\0ada@x\0soon\0Claude\0claude@x\0s\0s\x1e")).is_err());
    }

    #[test]
    fn an_author_line_among_the_trailers_credits_whom_it_names() {
        assert_eq!(credit("feat: a\n\nBody.\n\nAuthor: @Cy\nAsked-by: Ada\n"), Credit::Named("cy".into()));
        assert_eq!(credit("feat: a\n\nauthor:@bo\nAuthor: @bo"), Credit::Named("bo".into()));
        // Only among the trailers (the last paragraph), never in the subject or the body.
        assert_eq!(credit("Author: @bo"), Credit::Nobody);
        assert_eq!(credit("feat: a\n\nAuthor: @bo\n\nAsked-by: Ada"), Credit::Nobody);
        assert_eq!(credit("feat: a\n\nCo-Authored-By: Claude <c@example.com>"), Credit::Nobody);
        // Naming no one plainly.
        assert_eq!(credit("feat: a\n\nAuthor: Bo <bo@x>"), Credit::Unclear("Author: Bo <bo@x>".into()));
        assert_eq!(credit("feat: a\n\nAuthor: @bo\nAuthor: @cy"), Credit::Unclear("@bo, @cy".into()));
        assert_eq!(credit("feat: a\n\nAuthor: @b"), Credit::Unclear("Author: @b".into()));
    }

    #[test]
    fn asked_by_lines_name_whom_a_commit_is_for() {
        assert_eq!(asked_by("feat: a\n\nBody.\n\nAuthor: @cy\nAsked-by: Ada\n"), ["Ada"]);
        assert_eq!(asked_by("feat: a\n\nasked-by:  @bo \nAsked-by: @bo"), ["@bo"]);
        // Only among the trailers, and never Polybius's word for an unknown request.
        assert!(asked_by("Asked-by: Ada").is_empty());
        assert!(asked_by("feat: a\n\nAsked-by: Ada\n\nCo-Authored-By: C <c@x>").is_empty());
        assert!(asked_by(&format!("chore: left\n\nAsked-by: {SOMEONE_EARLIER}")).is_empty());
        let mut ada = user("ada", "Ada Lovelace", None);
        ada.id = crate::ids::u(1);
        let mut bo = user("bo", "Bo", None);
        bo.id = crate::ids::u(2);
        // (Neither has a row: each has always had their handle.)
        let parties = Named::of(vec![ada, bo], &[], "https://chat.example.com");
        let named = |written: &[&str]| {
            let written: Vec<String> = written.iter().map(|w| (*w).to_owned()).collect();
            party_asking(&written, &parties, 0).map(|u| u.username.clone())
        };
        // By name or handle, in any case, with or without the @.
        assert_eq!(named(&["ada lovelace"]), Ok("ada".to_owned()));
        assert_eq!(named(&["@Bo"]), Ok("bo".to_owned()));
        assert_eq!(named(&["Bo", "bo"]), Ok("bo".to_owned()));
        // No one, or several.
        assert_eq!(named(&["Cy"]), Err("Cy".to_owned()));
        assert_eq!(named(&["Ada Lovelace", "Bo"]), Err("Ada Lovelace, Bo".to_owned()));
    }

    #[test]
    fn a_handle_in_a_commit_names_whoever_held_it_when_it_was_written() {
        // Ada (1), made @bo at 0, is @ada since 1000; Bo (2) took @bo at 2000; the agent Cy (3), made @cy at 0, is
        // @cyd since 1500; the agent Eve (4) was made @eve at 3000; Di (5) was made @zo at 3000, which Gil (6, not
        // here) held from 100 to 200.
        let held = |user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>| crate::handle_history::Held {
            user,
            handle: handle.into(),
            since,
            until,
            at_creation: since == 0,
            workspace: None,
        };
        let history = [
            held(crate::ids::u(1), "bo", 0, Some(1000)),
            held(crate::ids::u(1), "ada", 1000, None),
            held(crate::ids::u(2), "bo", 2000, None),
            held(crate::ids::u(3), "cy", 0, Some(1500)),
            held(crate::ids::u(3), "cyd", 1500, None),
            crate::handle_history::Held { at_creation: true, ..held(crate::ids::u(4), "eve", 3000, None) },
            held(crate::ids::u(6), "zo", 100, Some(200)),
            crate::handle_history::Held { at_creation: true, ..held(crate::ids::u(5), "zo", 3000, None) },
        ];
        let (mut ada, mut bo, mut cy) = (user("ada", "Ada", None), user("bo", "Bo", None), user("cyd", "Cy", None));
        let (mut eve, mut di) = (user("eve", "Eve", None), user("zo", "Di", None));
        (ada.id, bo.id, cy.id, cy.is_agent, eve.id, eve.is_agent, di.id) = (u(1), u(2), u(3), true, u(4), true, u(5));
        let parties = vec![ada.clone(), bo, cy.clone(), eve.clone(), di.clone()];
        let named = Named::of(parties, &history, "https://chat.example.com");
        let asking = |written: &str, at: Timestamp| {
            party_asking(&[written.to_owned()], &named, at).map(|u| u.id).map_err(|_| written.to_owned())
        };
        assert_eq!(asking("@bo", 500), Ok(crate::ids::u(1)));
        assert_eq!(asking("@BO", 2500), Ok(crate::ids::u(2)));
        // (Between, the handle names Ada still, its last holder, though Bo took it since: whose a commit is never
        // changes after it was made.)
        assert_eq!(asking("@bo", 1500), Ok(crate::ids::u(1)));
        assert_eq!(asking("bo", 1500), Ok(crate::ids::u(1)));
        assert_eq!(named.holder("cy", 1000).map(|u| u.id), Some(crate::ids::u(3)));
        // (Given up, and no one took it since: still Cy's, in an `Author:` or `Asked-by:` line as in an address, as a
        // session begun before its rename writes it.)
        assert_eq!(named.holder("cy", 1600).map(|u| u.id), Some(crate::ids::u(3)));
        assert_eq!(asking("@cy", 1600), Ok(crate::ids::u(3)));
        // The agent's commits by the handles it held too (a session begun before its rename commits as it was then),
        // and an address at the host as it was when a commit was written.
        let agent = named.person(&cy);
        assert!(agent.is("Cy", "cy@chat.example.com", 1000) && agent.is("Cy", "cyd@chat.example.com", 1600));
        // Each address at the host only while its handle was theirs, or since they gave it up until another took it
        // (a session begun before their rename): a commit dated when another held it, before they took it, or once
        // another took it after them, is not theirs, backdated or not.
        assert!(agent.is("Cy", "cy@chat.example.com", 1600) && !agent.is("Cy", "cyd@chat.example.com", 1000));
        let (ada_s, bo_s) = (named.person(&ada), named.person(&named.parties[1]));
        assert!(ada_s.is("Ada", "bo@chat.example.com", 500) && ada_s.is("Ada", "bo@chat.example.com", 1500));
        assert!(!ada_s.is("Ada", "bo@chat.example.com", 2500) && !ada_s.is("Ada", "ada@chat.example.com", 500));
        assert!(bo_s.is("Bo", "bo@chat.example.com", 2500) && !bo_s.is("Bo", "bo@chat.example.com", 500));
        let now = Identity::of(&cy, "https://chat.example.com");
        assert_eq!(named.then(crate::ids::u(3), &now, 1000).map(|i| i.address), Some("cy@chat.example.com".to_owned()));
        assert_eq!(named.then(crate::ids::u(3), &now, 1600).map(|i| i.address), Some("cyd@chat.example.com".to_owned()));
        let chosen = Identity { name: "Ada".into(), address: "ada@example.com".into() };
        assert_eq!(named.then(crate::ids::u(1), &chosen, 500), Some(chosen));
        let ada_now = Identity::of(&ada, "https://chat.example.com");
        assert_eq!(named.then(crate::ids::u(1), &ada_now, 500).map(|i| i.address), Some("bo@chat.example.com".to_owned()));
        // Bo held no handle before 2000: no address at the host was his then.
        assert_eq!(named.then(crate::ids::u(2), &Identity::of(&named.parties[1], "https://chat.example.com"), 1500), None);
        // A commit dated before an account was made (brought in from elsewhere) is its own under the handle it was
        // made with, if no one held that handle before: Eve's, and signed as such; not Di's, @zo once Gil's.
        assert_eq!(named.holder("eve", 2500).map(|u| u.id), Some(crate::ids::u(4)));
        assert!(named.person(&eve).is("Eve", "eve@chat.example.com", 2500));
        let eve_now = Identity::of(&eve, "https://chat.example.com");
        assert_eq!(named.then(crate::ids::u(4), &eve_now, 2500).map(|i| i.address), Some("eve@chat.example.com".to_owned()));
        assert!(named.holder("zo", 2500).is_none() && !named.person(&di).is("Di", "zo@chat.example.com", 2500));
        assert_eq!(named.then(crate::ids::u(5), &Identity::of(&di, "https://chat.example.com"), 2500), None);
        assert_eq!(
            named.then(crate::ids::u(5), &Identity::of(&di, "https://chat.example.com"), 3500).map(|i| i.address),
            Some("zo@chat.example.com".to_owned())
        );
    }

    #[test]
    fn what_the_agent_wrote_mentions_no_one() {
        assert_eq!(unmention("ping @ada about bo@example.com"), "ping \u{FF20}ada about bo@example.com");
        assert_eq!(unmention("x.@ada"), "x.\u{FF20}ada");
        assert_eq!(names_in_words(&["A".into(), "B".into()]), "A and B");
        assert_eq!(names_in_words(&["A".into(), "B".into(), "C".into()]), "A, B and C");
        let five: Vec<String> = ["A", "B", "C", "D", "E"].iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(names_in_words(&five), "A, B, C and 2 more");
    }

    #[tokio::test]
    async fn came_in_skips_pruned_unsigned_commits_without_breaking_git_log() {
        let (state, data, users) = crate::agent_tools::tests::workspace("came-in-pruned").await;
        let ada = &users[0];
        let channel = crate::chat::make_channel(&state, ada, "proj", "", None, Vec::new()).await.unwrap();
        let repo = state.git.path_of(channel.id);
        let tip = state.git.refs(&repo).await.unwrap().get("refs/heads/dev").unwrap().1.clone();
        // Record a fake pruned unsigned object ID as remembered, just as git gc pruning leaves behind.
        let pruned = "01f1636f0963ceca8a780889b7117d7f1a9733c4".to_owned();
        super::super::signed::remember(&state, channel.id, &[(pruned, tip.clone())]).await;
        let held = HashSet::new();
        assert!(new_commits(&state, &repo, channel.id, &tip, &held).await.is_ok());
        assert!(unknown(&state, &repo, channel.id, std::slice::from_ref(&tip), &held).await.is_ok());
        // One that came in before and is still there, on none of its branches, stays left out (only the pruned go).
        let made = std::process::Command::new("git")
            .args(["-c", "user.name=Tester", "-c", "user.email=tester@example.com", "commit-tree", &format!("{tip}^{{tree}}")])
            .args(["-p", &tip, "-m", "came in before"])
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let before = String::from_utf8_lossy(&made.stdout).trim().to_owned();
        assert_eq!(new_commits(&state, &repo, channel.id, &before, &held).await.unwrap().len(), 1, "new until it came in");
        super::super::signed::remember(&state, channel.id, &[(before.clone(), tip.clone())]).await;
        assert_eq!(came_in(&state, &repo, channel.id).await.unwrap().matches('^').count(), 1, "the pruned one is left out");
        assert!(new_commits(&state, &repo, channel.id, &before, &held).await.unwrap().is_empty());
        assert!(unknown(&state, &repo, channel.id, std::slice::from_ref(&before), &held).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
