//! The commits that count as a party's, for the calendar on their profile, and who wrote and committed each commit
//! shown (`Authors`). They are read from each project's hosted repository, on its main branch (the commit its `HEAD`
//! names, as GitHub reads a default branch), merges left out, and kept per repository until its head moves.
//!
//! A commit counts for a person when they are its author (its address is the one Polybius gives their commits: their
//! GitHub account's, the one they chose, or a handle of theirs at the server's host) or when its message names them as
//! the one who asked (`Asked-by: <their name>`, or a handle of theirs, with or without its `@`). It counts for an agent
//! when the agent committed it (the agent is the committer of the work it does for others) or wrote it on its own.
//! Each commit counts once, across all projects.
//!
//! A handle given up is free for anyone at once, so an address at the server's host (`handle@host`) and a handle in an
//! `Asked-by` line name whoever held that handle when the commit was made (see `handle_history`): its author's time
//! for its author and for its lines (written with it), its committer's time for its committer. The others (GitHub's,
//! those chosen elsewhere) name their party whenever.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use polybius_protocol::{Id, Timestamp, User};

use crate::{
    AppState,
    handle_history::{Held, Holders},
};

/// What each commit is read for: its id, its author's and committer's addresses, its author's and committer's times
/// (seconds), and who asked for it (each `Asked-by` trailer); fields and records apart by characters an address or a
/// name never holds.
const FORMAT: &str = "--format=%H%x1f%ae%x1f%ce%x1f%at%x1f%ct%x1f%(trailers:key=Asked-by,valueonly,separator=%x1d)%x1e";
/// How far back commits are read, in days: the calendar's 53 weeks and some.
const READ_DAYS: i64 = 400;
/// The most of a repository's history read at once.
const MAX_LOG: usize = 64 * 1024 * 1024;

/// A commit, as the calendar needs it. The addresses and names are in lowercase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    /// When its author made it, in milliseconds.
    pub time: Timestamp,
    /// When it was committed, in milliseconds.
    pub committed: Timestamp,
    pub author: String,
    pub committer: String,
    pub asked_by: Vec<String>,
}

/// The commits git listed in `FORMAT`.
pub fn parse(text: &str) -> Vec<Commit> {
    text.split('\x1e')
        .filter_map(|record| {
            let mut fields = record.trim_start_matches(['\n', '\r']).split('\x1f');
            let id = fields.next()?.trim().to_owned();
            if !crate::repos::is_object_id(&id) {
                return None;
            }
            let author = fields.next()?.trim().to_lowercase();
            let committer = fields.next()?.trim().to_lowercase();
            let time = fields.next()?.trim().parse::<i64>().ok()?.checked_mul(1000)?;
            let committed = fields.next()?.trim().parse::<i64>().ok()?.checked_mul(1000)?;
            let asked_by = fields
                .next()
                .unwrap_or_default()
                .split(['\x1d', '\n'])
                .map(|name| name.trim().to_lowercase())
                .filter(|name| !name.is_empty())
                .collect();
            Some(Commit { id, time, committed, author, committer, asked_by })
        })
        .collect()
}

/// Whom commits count for: the party, the name that says they asked, whether they are an agent, and whose each
/// address and handle was (the workspace's `Authors`).
#[derive(Clone, Debug)]
pub struct Whom {
    id: Id,
    names: Vec<String>,
    agent: bool,
    authors: Authors,
}

impl Whom {
    /// The party `user`, among the parties `authors` tells apart.
    pub fn of(user: &User, authors: Authors) -> Self {
        let name = user.display_name.trim().to_lowercase();
        Self { id: user.id, names: [name].into_iter().filter(|n| !n.is_empty()).collect(), agent: user.is_agent, authors }
    }

    /// The party `user`, among the workspace's parties as they are now.
    pub async fn load(state: &AppState, user: &User) -> Self {
        Self::of(user, Authors::load(state).await)
    }

    /// Whether `commit` counts for them: an agent's when it committed or wrote it, a person's when they wrote it or
    /// asked for it.
    pub fn counts(&self, commit: &Commit) -> bool {
        let me = Some(self.id);
        if self.authors.party(&commit.author, commit.time) == me {
            return true;
        }
        if self.agent {
            return self.authors.party(&commit.committer, commit.committed) == me;
        }
        commit.asked_by.iter().any(|name| self.names.contains(name) || self.authors.holder(name, commit.time) == me)
    }
}

/// Which party each address belongs to, to tell who wrote a commit and who committed it: the addresses Polybius gives
/// each party's commits. One at the server's host (`handle@host`) is the party's who held that handle at the time, or
/// gave it up last before then, if no one took it in between (see `handle_history::Holders::named`); the others (their
/// GitHub account's, in either of GitHub's forms, and the one a person chose for their commits) are theirs whenever,
/// and one two parties would share names neither.
#[derive(Clone, Debug, Default)]
pub struct Authors {
    /// The server's host, in lowercase.
    host: String,
    /// Who held each handle when.
    holders: Holders,
    /// The other addresses, in lowercase, each with whose (none: shared).
    fixed: HashMap<String, Option<Id>>,
}

impl Authors {
    /// The parties `users`, who held the handles `history` says, on a server people open at `public_origin`.
    pub fn of(users: &[User], history: &[Held], public_origin: &str) -> Self {
        let parties: Vec<(Id, &str)> = users.iter().map(|u| (u.id, u.username.as_str())).collect();
        let mut authors = Self {
            host: crate::repos::host_of(public_origin).to_lowercase(),
            holders: Holders::of(history, &parties),
            fixed: HashMap::new(),
        };
        for user in users {
            if let Some(login) = &user.github_login {
                if let Some(id) = user.github_id {
                    authors.add(&format!("{id}+{login}@users.noreply.github.com"), user.id);
                }
                // GitHub's older form of the same address.
                authors.add(&format!("{login}@users.noreply.github.com"), user.id);
            }
        }
        authors
    }

    /// Knows `user` by `address` too (the one they chose for their commits, see `signing`).
    pub fn add(&mut self, address: &str, user: Id) {
        let address = address.trim().to_lowercase();
        if !address.is_empty() {
            self.fixed.entry(address).and_modify(|id| *id = id.filter(|id| *id == user)).or_insert(Some(user));
        }
    }

    /// The workspace's parties, as they are now and as they were (the handles they held), each person known by the
    /// address they chose for their commits too (see `signing`).
    pub async fn load(state: &AppState) -> Self {
        let (users, mut authors) = Self::read(state).await;
        for user in &users {
            authors.chose(user, &crate::signing::choices(state, user).await);
        }
        authors
    }

    /// The workspace's parties as they are now, and what tells them apart, as they are now and as they were (the
    /// handles they held), before the addresses they chose are known (see `chose`).
    pub async fn read(state: &AppState) -> (Vec<User>, Self) {
        let users = match crate::auth::all_users(&state.db).await {
            Ok(users) => users,
            Err(e) => {
                tracing::warn!("Could not read the parties, to tell who wrote the commits: {e}");
                return (Vec::new(), Self::default());
            }
        };
        let history = crate::handle_history::all(&state.accounts).await.unwrap_or_else(|e| {
            tracing::warn!("Could not read who held which handle, to tell who wrote the commits: {e}");
            Vec::new()
        });
        let authors = Self::of(&users, &history, &state.public_origin);
        (users, authors)
    }

    /// Knows `user` by the address their commits carry, as `choices` says (a person's, which they may choose).
    pub fn chose(&mut self, user: &User, choices: &crate::signing::Choices) {
        if !user.is_agent {
            self.add(&choices.identity.address, user.id);
        }
    }

    /// The party whose address `address` was at `at` (one at the server's host, as `Holders::named` tells it).
    pub fn party(&self, address: &str, at: Timestamp) -> Option<Id> {
        let address = address.trim().to_lowercase();
        if let Some(handle) = address.strip_suffix(self.host.as_str()).and_then(|a| a.strip_suffix('@'))
            && self.holders.known(handle)
        {
            return self.holders.named(handle, at);
        }
        self.fixed.get(&address).copied().flatten()
    }

    /// The party `handle` (`@handle` too) names at `at`: who held it then, or gave it up last before then if no one took
    /// it in between (see `Holders::named`).
    pub fn holder(&self, handle: &str, at: Timestamp) -> Option<Id> {
        self.holders.named(handle.trim().trim_start_matches('@'), at)
    }

    /// Everything it tells apart, in a stable order (what the published copies are made from: see `mirror`).
    pub fn print(&self) -> String {
        let mut fixed: Vec<String> = self.fixed.iter().map(|(a, id)| format!("{a} {id:?}")).collect();
        fixed.sort();
        format!("{}\n{}\n{}", self.host, fixed.join("\n"), self.holders.print().join("\n"))
    }

    /// Commits as git listed them, with the parties who wrote and committed them. A commit its author's party
    /// committed under another address (or name) is theirs alone.
    pub fn name(&self, listed: Vec<crate::repos::Listed>) -> Vec<polybius_protocol::CommitSummary> {
        listed.into_iter().map(|listed| self.name_one(listed)).collect()
    }

    pub fn name_one(&self, listed: crate::repos::Listed) -> polybius_protocol::CommitSummary {
        let mut commit = listed.commit;
        commit.author_id = self.party(&listed.author_address, commit.time);
        if commit.committer.is_some() {
            commit.committer_id = self.party(&listed.committer_address, listed.committed);
            if commit.author_id.is_some() && commit.committer_id == commit.author_id {
                commit.committer = None;
                commit.committer_id = None;
            }
        }
        commit
    }
}

/// The commits read from each repository (by where it is), with the head they were read at.
type Cache = Mutex<HashMap<PathBuf, (String, Arc<Vec<Commit>>)>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Cache::default)
}

/// The commits of the last 400 days on the main branch of the channel's hosted repository, merges left out (none if it
/// has no hosted repository, or no commit yet). Read again only once its head moved.
pub async fn of_repository(state: &AppState, channel_id: Id) -> Arc<Vec<Commit>> {
    let repo = state.git.path_of(channel_id);
    if state.git.available().is_err() || !repo.exists() {
        return Arc::default();
    }
    let Ok(head) = state.git.resolve(&repo, "HEAD").await else { return Arc::default() };
    let known = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&repo).cloned();
    if let Some((at, commits)) = known
        && at == head
    {
        return commits;
    }
    let since = format!("--since={}", crate::db::now() / 1000 - READ_DAYS * 86_400);
    let ran = state.git.run(&repo, &["log", "--no-merges", &since, FORMAT, &head, "--"], None, MAX_LOG).await;
    let commits = match ran {
        Ok(ran) if ran.ok => Arc::new(parse(&String::from_utf8_lossy(&ran.stdout))),
        Ok(ran) => {
            tracing::warn!("Could not read the history of repository {channel_id}: {}", ran.stderr.trim());
            return Arc::default();
        }
        Err(_) => return Arc::default(),
    };
    cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(repo, (head, commits.clone()));
    commits
}

/// When each commit of the channels' repositories that counts for `whom` was made, from `from` on: oldest first, each
/// commit once whatever repositories hold it.
pub async fn commits(state: &AppState, whom: &Whom, channels: &[Id], from: Timestamp) -> Vec<Timestamp> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut times = Vec::new();
    for channel in channels {
        for commit in of_repository(state, *channel).await.iter() {
            if commit.time >= from && whom.counts(commit) && seen.insert(commit.id.clone()) {
                times.push(commit.time);
            }
        }
    }
    times.sort_unstable();
    times
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::ids::u;
    use crate::repos::Identity;

    fn someone(username: &str, name: &str, agent: bool, github: Option<(&str, i64)>) -> User {
        User {
            id: u(1),
            username: username.into(),
            display_name: name.into(),
            role: if agent { polybius_protocol::Role::Agent } else { polybius_protocol::Role::Member },
            is_agent: agent,
            avatar: None,
            may_update: false,
            github_login: github.map(|(login, _)| login.to_owned()),
            github_id: github.map(|(_, id)| id),
            bio: String::new(),
            removed: false,
        }
    }

    fn commit(author: &str, committer: &str, asked_by: &[&str]) -> Commit {
        commit_at(0, author, committer, asked_by)
    }

    fn commit_at(time: Timestamp, author: &str, committer: &str, asked_by: &[&str]) -> Commit {
        Commit {
            id: "a".repeat(40),
            time,
            committed: time,
            author: author.into(),
            committer: committer.into(),
            asked_by: asked_by.iter().map(|n| n.to_lowercase()).collect(),
        }
    }

    #[test]
    fn git_s_listing_is_read_back() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let text = format!(
            "{a}\x1fAda@Example.org\x1fclaude@host\x1f1700000000\x1f1700000030\x1fBo\x1dAda Lovelace\x1e\n\
             {b}\x1fbo@host\x1fbo@host\x1f1700000060\x1f1700000060\x1f\x1e\nnot a commit\x1e"
        );
        let commits = parse(&text);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].author, "ada@example.org");
        assert_eq!(commits[0].time, 1_700_000_000_000);
        assert_eq!(commits[0].committed, 1_700_000_030_000);
        assert_eq!(commits[0].asked_by, ["bo", "ada lovelace"]);
        assert!(commits[1].asked_by.is_empty());
    }

    #[test]
    fn a_person_counts_what_they_wrote_or_asked_for() {
        let ada = someone("ada", "Ada Lovelace", false, Some(("AdaL", 42)));
        let claude = User { id: u(2), ..someone("claude", "Claude", true, None) };
        let bo = User { id: u(3), ..someone("bo", "Bo", false, None) };
        let authors = Authors::of(&[ada.clone(), claude, bo], &[], "https://host.example:3500");
        let ada = Whom::of(&ada, authors);
        // Written by them, before and after they linked GitHub, in either of GitHub's forms.
        assert!(ada.counts(&commit("ada@host.example", "ada@host.example", &[])));
        assert!(ada.counts(&commit("42+adal@users.noreply.github.com", "claude@host.example", &[])));
        assert!(ada.counts(&commit("adal@users.noreply.github.com", "x@y", &[])));
        // Asked for, by their name or their username.
        assert!(ada.counts(&commit("claude@host.example", "claude@host.example", &["Ada Lovelace"])));
        assert!(ada.counts(&commit("claude@host.example", "claude@host.example", &["ada"])));
        // Not someone else's, nor what they only committed.
        assert!(!ada.counts(&commit("bo@host.example", "bo@host.example", &["Bo"])));
        assert!(!ada.counts(&commit("bo@host.example", "ada@host.example", &[])));
        assert!(!ada.counts(&commit("ada@elsewhere.example", "ada@elsewhere.example", &["Lovelace"])));
    }

    #[test]
    fn an_agent_counts_what_it_committed() {
        let ada = User { id: u(2), ..someone("ada", "Ada", false, None) };
        let claude = someone("claude", "Claude", true, None);
        let claude = Whom::of(&claude, Authors::of(&[claude.clone(), ada], &[], "https://host.example"));
        // For someone, and on its own.
        assert!(claude.counts(&commit("ada@host.example", "claude@host.example", &["Ada"])));
        assert!(claude.counts(&commit("claude@host.example", "claude@host.example", &[])));
        // Not what someone else committed, even if asked by "Claude".
        assert!(!claude.counts(&commit("ada@host.example", "ada@host.example", &["Claude"])));
    }

    #[test]
    fn a_handle_s_commits_stay_with_whoever_held_it_then() {
        let held = |user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>| Held {
            user,
            handle: handle.into(),
            since,
            until,
            at_creation: since == 0,
            workspace: None,
        };
        // The agent Aria (1) was @aria until 1000 s, then @ari; a new agent (2) is @aria from 2000 s. Bo (3) was @bo
        // until 1000 s, then @bob; Cy (4) is @bo from 1500 s.
        let history = [
            held(u(1), "aria", 0, Some(1_000_000)),
            held(u(1), "ari", 1_000_000, None),
            held(u(2), "aria", 2_000_000, None),
            held(u(3), "bo", 0, Some(1_000_000)),
            held(u(3), "bob", 1_000_000, None),
            held(u(4), "bo", 1_500_000, None),
        ];
        let ari = User { id: u(1), ..someone("ari", "Aria", true, None) };
        let aria = User { id: u(2), ..someone("aria", "Aria", true, None) };
        let bob = User { id: u(3), ..someone("bob", "Bo", false, None) };
        let cy = User { id: u(4), ..someone("bo", "Cy", false, Some(("cy-gh", 9))) };
        let authors = Authors::of(&[ari.clone(), aria.clone(), bob.clone(), cy.clone()], &history, "https://host.example");
        assert_eq!(authors.party("Aria@Host.example", 500_000), Some(u(1)));
        // (Given up, and no one took it before 1500 s: still Aria's, as a session begun before writes it.)
        assert_eq!(authors.party("aria@host.example", 1_500_000), Some(u(1)));
        assert_eq!(authors.party("aria@host.example", 2_500_000), Some(u(2)));
        assert_eq!(authors.party("9+cy-gh@users.noreply.github.com", 0), Some(u(4)));
        assert_eq!(authors.holder("@bo", 500_000), Some(u(3)));
        assert_eq!(authors.holder("bo", 1_600_000), Some(u(4)));

        // In a list of commits: by their author's time for the author, their committer's for the committer.
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let listed = crate::repos::parse_commits(&format!(
            "{a}\x1fBo\x1f500\x1fAria\x1fbo@host.example\x1faria@host.example\x1f600\x1fOld\x1e\n\
             {b}\x1fCy\x1f1600\x1fAria\x1fbo@host.example\x1faria@host.example\x1f2100\x1fNew\x1e"
        ));
        let named = authors.name(listed);
        assert_eq!((named[0].author_id, named[0].committer_id), (Some(u(3)), Some(u(1))));
        assert_eq!((named[1].author_id, named[1].committer_id), (Some(u(4)), Some(u(2))));

        // On the calendars.
        let whom = |user: &User| Whom::of(user, authors.clone());
        let old = commit_at(500_000, "bo@host.example", "aria@host.example", &[]);
        let new = commit_at(2_500_000, "bo@host.example", "aria@host.example", &[]);
        assert!(whom(&ari).counts(&old) && !whom(&ari).counts(&new));
        assert!(whom(&aria).counts(&new) && !whom(&aria).counts(&old));
        assert!(whom(&bob).counts(&old) && !whom(&bob).counts(&new));
        assert!(whom(&cy).counts(&new) && !whom(&cy).counts(&old));
        // And who asked, by the handle held when it was written (its author's time: committed again later, it says
        // the same).
        let asked_then =
            Commit { committed: 1_600_000, ..commit_at(500_000, "x@elsewhere.example", "aria@host.example", &["bo"]) };
        let asked_now = commit_at(1_600_000, "x@elsewhere.example", "aria@host.example", &["@bo"]);
        assert!(whom(&bob).counts(&asked_then) && !whom(&cy).counts(&asked_then));
        assert!(whom(&cy).counts(&asked_now) && !whom(&bob).counts(&asked_now));
    }

    #[test]
    fn each_workspace_s_agent_keeps_its_commits_though_another_s_shares_its_handle() {
        // This workspace's agent Aria (1) was made @aria at 1000 s, and is @ari since 3000 s; another workspace's (9)
        // was made @aria at 500 s, under the same handle (each workspace's first agent is made under one), and holds it
        // still.
        let agent = |user: i64, workspace: i64, handle: &str, since: Timestamp, until: Option<Timestamp>| Held {
            user: u(user),
            handle: handle.into(),
            since,
            until,
            at_creation: handle == "aria",
            workspace: Some(crate::ids::w(workspace)),
        };
        let history = vec![
            agent(1, 1, "aria", 1_000_000, Some(3_000_000)),
            agent(1, 1, "ari", 3_000_000, None),
            agent(9, 2, "aria", 500_000, None),
        ];
        let aria = User { id: u(1), ..someone("ari", "Aria", true, None) };
        let other = User { id: u(9), ..someone("aria", "Aria", true, None) };
        let here = Authors::of(std::slice::from_ref(&aria), &history, "https://host.example");
        let there = Authors::of(std::slice::from_ref(&other), &history, "https://host.example");
        let party = |authors: &Authors, at: Timestamp| authors.party("aria@host.example", at);
        // Before Aria was made, though the other workspace's agent held @aria then: Aria's, as the handle its account
        // was made with (the other's row could be held at once).
        assert_eq!((party(&here, 700_000), party(&there, 700_000)), (Some(u(1)), Some(u(9))));
        // While both held it, each workspace's its own agent's.
        assert_eq!((party(&here, 2_000_000), party(&there, 2_000_000)), (Some(u(1)), Some(u(9))));
        // Once Aria gave it up, what a session begun before still makes under it is Aria's, in an address as in an
        // `Asked-by:` line: the other workspace's agent holding it takes nothing from it.
        assert_eq!((party(&here, 4_000_000), party(&there, 4_000_000)), (Some(u(1)), Some(u(9))));
        assert_eq!(here.holder("@aria", 4_000_000), Some(u(1)));
        let (made_before, given_up) = (
            commit_at(700_000, "aria@host.example", "aria@host.example", &[]),
            commit_at(4_000_000, "aria@host.example", "aria@host.example", &[]),
        );
        let whom = |authors: &Authors| Whom::of(&aria, authors.clone());
        assert!(whom(&here).counts(&made_before) && whom(&here).counts(&given_up));
        assert!(Whom::of(&other, there.clone()).counts(&given_up));
        // A person (5) taking @aria, at 5000 s, takes nothing it made before then (whose a commit is never changes
        // after it was made), but no one's in this workspace from then.
        let mut retaken = history.clone();
        retaken.push(Held { workspace: None, at_creation: false, ..agent(5, 0, "aria", 5_000_000, None) });
        let here = Authors::of(std::slice::from_ref(&aria), &retaken, "https://host.example");
        assert_eq!(
            (party(&here, 4_000_000), party(&here, 6_000_000), here.holder("aria", 4_000_000)),
            (Some(u(1)), None, Some(u(1)))
        );
        let taken = commit_at(6_000_000, "aria@host.example", "aria@host.example", &[]);
        assert!(whom(&here).counts(&made_before) && whom(&here).counts(&given_up) && !whom(&here).counts(&taken));
    }

    /// Git in a repository of a test's own, as a person or the agent.
    fn git(dir: &Path, args: &[&str], author: (&str, &str), committer: (&str, &str)) {
        git_at(dir, args, author, committer, None);
    }

    /// `git`, its commits made at `date` (seconds), if given.
    fn git_at(dir: &Path, args: &[&str], author: (&str, &str), committer: (&str, &str), date: Option<i64>) {
        let mut command = std::process::Command::new("git");
        command
            .current_dir(dir)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", author.0)
            .env("GIT_AUTHOR_EMAIL", author.1)
            .env("GIT_COMMITTER_NAME", committer.0)
            .env("GIT_COMMITTER_EMAIL", committer.1);
        if let Some(date) = date {
            command.env("GIT_AUTHOR_DATE", format!("@{date} +0000")).env("GIT_COMMITTER_DATE", format!("@{date} +0000"));
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn the_calendar_counts_each_commit_once_without_merges() {
        let (state, data, users) = crate::deploy::tests::people("calendar").await;
        let (ada, claude) = (&users[0], &users[3]);
        let origin = state.public_origin.clone();
        let ada_at = (ada.display_name.as_str(), Identity::of(ada, &origin).address);
        let claude_at = (claude.display_name.as_str(), Identity::of(claude, &origin).address);
        let bo_at = ("Bo", Identity::of(&users[1], &origin).address);
        let (ada_at, claude_at, bo_at) =
            ((ada_at.0, ada_at.1.as_str()), (claude_at.0, claude_at.1.as_str()), (bo_at.0, bo_at.1.as_str()));

        // A project's history: Ada's commit, one the agent made for her, Bo's own, and a merge.
        let work = data.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "--quiet", "--initial-branch=dev"], ada_at, ada_at);
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Ada's"], ada_at, ada_at);
        git(&work, &["checkout", "--quiet", "-b", "side"], ada_at, ada_at);
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "For Ada\n\nAsked-by: Ada"], ada_at, claude_at);
        git(&work, &["checkout", "--quiet", "dev"], ada_at, ada_at);
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Bo's"], bo_at, bo_at);
        git(&work, &["merge", "--quiet", "--no-ff", "-m", "Merge", "side"], ada_at, ada_at);
        // Hosted twice (a second project holds the same history): each commit still counts once.
        for channel in [crate::ids::c(601), crate::ids::c(602)] {
            let bare = state.git.path_of(channel);
            let out =
                std::process::Command::new("git").args(["clone", "--quiet", "--bare"]).arg(&work).arg(&bare).output().unwrap();
            assert!(out.status.success());
        }

        let ada_whom = Whom::load(&state, ada).await;
        let claude_whom = Whom::load(&state, claude).await;
        assert_eq!(commits(&state, &ada_whom, &[crate::ids::c(601), crate::ids::c(602)], 0).await.len(), 2);
        assert_eq!(commits(&state, &claude_whom, &[crate::ids::c(601), crate::ids::c(602)], 0).await.len(), 1);
        assert_eq!(commits(&state, &Whom::load(&state, &users[1]).await, &[crate::ids::c(601)], 0).await.len(), 1);
        // A channel with no repository has none; nothing before `from` counts.
        assert!(commits(&state, &ada_whom, &[crate::ids::c(603)], 0).await.is_empty());
        assert!(commits(&state, &ada_whom, &[crate::ids::c(601)], crate::db::now() + 86_400_000).await.is_empty());

        // The head moves: the repository is read again.
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Ada's again"], ada_at, ada_at);
        let bare = state.git.path_of(crate::ids::c(601));
        let out = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["fetch", "--quiet"])
            .arg(&work)
            .arg("dev:dev")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(commits(&state, &ada_whom, &[crate::ids::c(601)], 0).await.len(), 3);
        assert_eq!(commits(&state, &ada_whom, &[crate::ids::c(601), crate::ids::c(602)], 0).await.len(), 3);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn renamed_handles_keep_their_commits_and_new_holders_get_theirs() {
        let (state, data, users) = crate::deploy::tests::people("handle-reuse").await;
        let (bo, claude) = (&users[1], &users[3]);
        let origin = state.public_origin.clone();
        let at = |user: &User| (user.display_name.clone(), Identity::of(user, &origin).address);
        let (bo_at, claude_at) = (at(bo), at(claude));
        let now = crate::db::now() / 1000;

        // A day ago: the agent @claude committed one authored by @bo, then made one @bo asked for.
        let work = data.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let as_ = |who: &(String, String)| (who.0.clone(), who.1.clone());
        let (b, c) = (as_(&bo_at), as_(&claude_at));
        let (b, c) = ((b.0.as_str(), b.1.as_str()), (c.0.as_str(), c.1.as_str()));
        git(&work, &["init", "--quiet", "--initial-branch=dev"], b, b);
        git_at(&work, &["commit", "--quiet", "--allow-empty", "-m", "Old"], b, c, Some(now - 86_400));
        git_at(&work, &["commit", "--quiet", "--allow-empty", "-m", "Old, asked\n\nAsked-by: @bo"], c, c, Some(now - 86_300));

        // Bo becomes @bob and the agent @cl; a new person takes @bo, a new agent @claude.
        let rename = |id: Id, handle: &'static str| {
            let state = state.clone();
            async move {
                let change = crate::accounts::Change { username: Some(handle), ..Default::default() };
                crate::accounts::change(&state.accounts, id, change).await.unwrap();
                crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await.unwrap();
            }
        };
        rename(bo.id, "bob").await;
        rename(claude.id, "cl").await;
        let new_bo = {
            let conn = state.accounts.conn().await;
            let made = crate::accounts::add_person(
                &conn,
                "bo",
                "Bo Two",
                state.workspace.id,
                polybius_protocol::Role::Member,
                crate::db::now(),
            );
            made.await.unwrap()
        };
        let new_claude = crate::accounts::add_agent(&state.accounts, state.workspace.id, "claude", "Claude Two").await.unwrap();
        for id in [new_bo, new_claude] {
            crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await.unwrap();
        }

        // In a day: the same again by the new @claude and the new @bo, under the same addresses and handle.
        git_at(&work, &["commit", "--quiet", "--allow-empty", "-m", "New"], b, c, Some(now + 86_400));
        git_at(&work, &["commit", "--quiet", "--allow-empty", "-m", "New, asked\n\nAsked-by: @bo"], c, c, Some(now + 86_500));
        let bare = state.git.path_of(crate::ids::c(611));
        let out =
            std::process::Command::new("git").args(["clone", "--quiet", "--bare"]).arg(&work).arg(&bare).output().unwrap();
        assert!(out.status.success());

        // The list of commits names each one's makers as they were then.
        let listed = state.git.run(&bare, &["log", crate::repos::LOG_FORMAT, "dev"], None, 1 << 20).await.unwrap();
        let named = Authors::load(&state).await.name(crate::repos::parse_commits(&listed.text()));
        let ids: Vec<(String, Option<Id>, Option<Id>)> =
            named.iter().map(|c| (c.summary.clone(), c.author_id, c.committer_id)).collect();
        let expected = [
            ("New, asked", Some(new_claude), None),
            ("New", Some(new_bo), Some(new_claude)),
            ("Old, asked", Some(claude.id), None),
            ("Old", Some(bo.id), Some(claude.id)),
        ];
        assert_eq!(ids, expected.map(|(summary, author, committer)| (summary.to_owned(), author, committer)));

        // So do the calendars: each commit once, for whoever made it or asked for it then.
        let counted = |id: Id| {
            let state = state.clone();
            async move {
                let user = crate::auth::user_by_id(&state.db, id).await.unwrap().unwrap();
                commits(&state, &Whom::load(&state, &user).await, &[crate::ids::c(611)], 0).await
            }
        };
        let (old, new) = ([(now - 86_400) * 1000, (now - 86_300) * 1000], [(now + 86_400) * 1000, (now + 86_500) * 1000]);
        assert_eq!(counted(bo.id).await, old);
        assert_eq!(counted(claude.id).await, old);
        assert_eq!(counted(new_bo).await, new);
        assert_eq!(counted(new_claude).await, new);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// An account named as Polybius is (one made before the name was kept for Polybius) is credited with its own commits,
    /// never with Polybius's: their address is one no username makes.
    #[test]
    fn no_account_is_credited_with_polybius_s_own_commits() {
        let named = someone(crate::auth::OWN_HANDLE, "Polybius", false, None);
        let history = [Held {
            user: named.id,
            handle: named.username.clone(),
            since: 0,
            until: None,
            at_creation: true,
            workspace: None,
        }];
        let authors = Authors::of(std::slice::from_ref(&named), &history, "https://host.example");
        let own = crate::repos::Identity::polybius("https://host.example");
        assert_eq!(own.address, "polybius+notes@host.example");
        assert_eq!(authors.party(&own.address, 1_000), None);
        assert_eq!(authors.party("polybius@host.example", 1_000), Some(named.id));
    }
}
