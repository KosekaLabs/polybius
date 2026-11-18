//! The commits that count as a party's, for the calendar on their profile. They are read from each project's hosted
//! repository, on its main branch (the commit its `HEAD` names, as GitHub reads a default branch), merges left out, and
//! kept per repository until its head moves.
//!
//! A commit counts for a person when they are its author (its address is the one Polybius gives their commits: their
//! GitHub account's, or their username at the server's host) or when its message names them as the one who asked
//! (`Asked-by: <their name>`, or their username, as older commits do). It counts for an agent when the agent committed
//! it (the agent is the committer of the work it does for others) or wrote it on its own. Each commit counts once,
//! across all projects.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use polybius_protocol::{Id, Timestamp, User};

use crate::{AppState, repos::Identity};

/// What each commit is read for: its id, its author's and committer's addresses, its author's time (seconds), and who
/// asked for it (each `Asked-by` trailer); fields and records apart by characters an address or a name never holds.
const FORMAT: &str = "--format=%H%x1f%ae%x1f%ce%x1f%at%x1f%(trailers:key=Asked-by,valueonly,separator=%x1d)%x1e";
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
            let asked_by = fields
                .next()
                .unwrap_or_default()
                .split(['\x1d', '\n'])
                .map(|name| name.trim().to_lowercase())
                .filter(|name| !name.is_empty())
                .collect();
            Some(Commit { id, time, author, committer, asked_by })
        })
        .collect()
}

/// Whom commits count for: the addresses their commits carry, the names that say they asked, and whether they are an
/// agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Whom {
    addresses: Vec<String>,
    names: Vec<String>,
    agent: bool,
}

impl Whom {
    /// The party `user`, on a server people open at `public_origin`.
    pub fn of(user: &User, public_origin: &str) -> Self {
        // Their username at the host, which their commits carried before they linked a GitHub account (or carry still).
        let unlinked = User { github_login: None, github_id: None, ..user.clone() };
        let mut addresses = vec![Identity::of(&unlinked, public_origin).address.to_lowercase()];
        if let Some(login) = &user.github_login {
            if let Some(id) = user.github_id {
                addresses.push(format!("{id}+{login}@users.noreply.github.com").to_lowercase());
            }
            // GitHub's older form of the same address.
            addresses.push(format!("{login}@users.noreply.github.com").to_lowercase());
        }
        let mut names = vec![user.display_name.trim().to_lowercase(), user.username.to_lowercase()];
        names.retain(|n| !n.is_empty());
        names.dedup();
        Self { addresses, names, agent: user.is_agent }
    }

    /// The same party, known by `address` too (the one they chose for their commits, see `signing`).
    pub fn with_address(mut self, address: &str) -> Self {
        let address = address.trim().to_lowercase();
        if !address.is_empty() && !self.addresses.contains(&address) {
            self.addresses.push(address);
        }
        self
    }

    /// Whether `commit` counts for them: an agent's when it committed or wrote it, a person's when they wrote it or
    /// asked for it.
    pub fn counts(&self, commit: &Commit) -> bool {
        if self.agent {
            return self.addresses.contains(&commit.committer) || self.addresses.contains(&commit.author);
        }
        self.addresses.contains(&commit.author) || commit.asked_by.iter().any(|name| self.names.contains(name))
    }
}

/// Which party each address belongs to, to tell who wrote a commit and who committed it: the addresses Polybius gives
/// each party's commits (their GitHub account's, in either of GitHub's forms, and their username at the server's
/// host). An address two parties would share names neither.
#[derive(Clone, Debug, Default)]
pub struct Authors(HashMap<String, Option<Id>>);

impl Authors {
    /// The parties `users`, on a server people open at `public_origin`.
    pub fn of(users: &[User], public_origin: &str) -> Self {
        let mut map: HashMap<String, Option<Id>> = HashMap::new();
        for user in users {
            for address in Whom::of(user, public_origin).addresses {
                map.entry(address).and_modify(|id| *id = id.filter(|id| *id == user.id)).or_insert(Some(user.id));
            }
        }
        Self(map)
    }

    /// The workspace's parties, as they are now, each known by the address they chose for their commits too (see
    /// `signing`).
    pub async fn load(state: &AppState) -> Self {
        match crate::auth::all_users(&state.db).await {
            Ok(users) => {
                let mut authors = Self::of(&users, &state.public_origin);
                for user in users.iter().filter(|u| !u.is_agent) {
                    let chosen = crate::signing::choices(state, user).await.identity.address.to_lowercase();
                    authors.0.entry(chosen).and_modify(|id| *id = id.filter(|id| *id == user.id)).or_insert(Some(user.id));
                }
                authors
            }
            Err(e) => {
                tracing::warn!("Could not read the parties, to tell who wrote the commits: {e}");
                Self::default()
            }
        }
    }

    /// The party whose address `address` is.
    pub fn party(&self, address: &str) -> Option<Id> {
        self.0.get(&address.trim().to_lowercase()).copied().flatten()
    }

    /// Commits as git listed them, with the parties who wrote and committed them. A commit its author's party
    /// committed under another address (or name) is theirs alone.
    pub fn name(&self, listed: Vec<crate::repos::Listed>) -> Vec<polybius_protocol::CommitSummary> {
        listed.into_iter().map(|listed| self.name_one(listed)).collect()
    }

    pub fn name_one(&self, listed: crate::repos::Listed) -> polybius_protocol::CommitSummary {
        let mut commit = listed.commit;
        commit.author_id = self.party(&listed.author_address);
        if commit.committer.is_some() {
            commit.committer_id = self.party(&listed.committer_address);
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

    fn someone(username: &str, name: &str, agent: bool, github: Option<(&str, i64)>) -> User {
        User {
            id: 1,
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
        Commit {
            id: "a".repeat(40),
            time: 0,
            author: author.into(),
            committer: committer.into(),
            asked_by: asked_by.iter().map(|n| n.to_lowercase()).collect(),
        }
    }

    #[test]
    fn git_s_listing_is_read_back() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let text = format!(
            "{a}\x1fAda@Example.org\x1fclaude@host\x1f1700000000\x1fBo\x1dAda Lovelace\x1e\n\
             {b}\x1fbo@host\x1fbo@host\x1f1700000060\x1f\x1e\nnot a commit\x1e"
        );
        let commits = parse(&text);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].author, "ada@example.org");
        assert_eq!(commits[0].time, 1_700_000_000_000);
        assert_eq!(commits[0].asked_by, ["bo", "ada lovelace"]);
        assert!(commits[1].asked_by.is_empty());
    }

    #[test]
    fn a_person_counts_what_they_wrote_or_asked_for() {
        let ada = Whom::of(&someone("ada", "Ada Lovelace", false, Some(("AdaL", 42))), "https://host.example:3500");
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
        let claude = Whom::of(&someone("claude", "Claude", true, None), "https://host.example");
        // For someone, and on its own.
        assert!(claude.counts(&commit("ada@host.example", "claude@host.example", &["Ada"])));
        assert!(claude.counts(&commit("claude@host.example", "claude@host.example", &[])));
        // Not what someone else committed, even if asked by "Claude".
        assert!(!claude.counts(&commit("ada@host.example", "ada@host.example", &["Claude"])));
    }

    /// Git in a repository of a test's own, as a person or the agent.
    fn git(dir: &Path, args: &[&str], author: (&str, &str), committer: (&str, &str)) {
        let out = std::process::Command::new("git")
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
            .env("GIT_COMMITTER_EMAIL", committer.1)
            .output()
            .unwrap();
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
        for channel in [601, 602] {
            let bare = state.git.path_of(channel);
            let out =
                std::process::Command::new("git").args(["clone", "--quiet", "--bare"]).arg(&work).arg(&bare).output().unwrap();
            assert!(out.status.success());
        }

        let ada_whom = Whom::of(ada, &origin);
        let claude_whom = Whom::of(claude, &origin);
        assert_eq!(commits(&state, &ada_whom, &[601, 602], 0).await.len(), 2);
        assert_eq!(commits(&state, &claude_whom, &[601, 602], 0).await.len(), 1);
        assert_eq!(commits(&state, &Whom::of(&users[1], &origin), &[601], 0).await.len(), 1);
        // A channel with no repository has none; nothing before `from` counts.
        assert!(commits(&state, &ada_whom, &[603], 0).await.is_empty());
        assert!(commits(&state, &ada_whom, &[601], crate::db::now() + 86_400_000).await.is_empty());

        // The head moves: the repository is read again.
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "Ada's again"], ada_at, ada_at);
        let bare = state.git.path_of(601);
        let out = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["fetch", "--quiet"])
            .arg(&work)
            .arg("dev:dev")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(commits(&state, &ada_whom, &[601], 0).await.len(), 3);
        assert_eq!(commits(&state, &ada_whom, &[601, 602], 0).await.len(), 3);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
