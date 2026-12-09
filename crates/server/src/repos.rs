//! Repositories in channels. A channel's repository is either hosted here (a bare git repository in the workspace,
//! where its layout puts it, cloned, pulled and pushed over HTTPS with a Polybius account: see `githttp.rs`) or linked:
//! an address on GitHub, where the code stays. A hosted one is browsed from the channel (its folders, files, history
//! and commits), and every push to it is said in the conversation.
//!
//! Polybius runs the system's `git` for all of it, as other forges do, rather than linking git's code: git is GPL, and
//! a separate program it runs stays separate. Every command gets a clean environment (no system or global config, no
//! prompt) and only arguments checked here, so nothing a person types becomes an option.

use polybius_protocol::{Id, words::words};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::IpAddr,
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::{
    ChangeKind, Channel, ChannelKind, CommitDetail, CommitPage, CommitSummary, Compare, FileChange, GitRef,
    ImportRepository, Mergeable, Repository, RepositoryView, Tree, TreeEntry, TreeEntryKind, User,
};
use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{accessible_channel, channel_by_id},
    db::{RowIds, now},
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
};

/// The log format every list of commits is read in: id, author, time (seconds), first line; fields and records apart
/// by characters a commit's first line never holds.
pub(crate) const LOG_FORMAT: &str = "--format=%H%x1f%an%x1f%at%x1f%cn%x1f%ae%x1f%ce%x1f%ct%x1f%s%x1e";
/// How long a browsing command may run.
const COMMAND_TIME: Duration = Duration::from_secs(30);
/// The largest file shown or downloaded from the browser.
pub const MAX_BLOB: usize = 32 * 1024 * 1024;
/// How much of a commit's patch is read, and how much of one file's is shown.
const MAX_PATCH: usize = 3 * 1024 * 1024;
const MAX_FILE_PATCH: usize = 256 * 1024;
const MAX_FILE_LINES: usize = 3000;
/// How many files of a commit are listed at most.
const MAX_FILES: usize = 500;
/// How many commits a page of history holds.
const PAGE: usize = 30;
/// How many commits a comparison of branches lists.
const MAX_COMPARED: usize = 250;

/// What every hosted repository is set to, given to each git command: packing within a few threads and a bounded
/// memory; what an import brings checked object by object (git refuses a malformed tree, a `.git` or `..` name, a
/// dangerous `.gitmodules`); a log of every branch's changes (so a commit lost can be found again); and the names
/// Windows and macOS read as `.git` refused in what Polybius itself writes. Nothing is ever pushed to a repository:
/// it changes only from Polybius.
const SETTINGS: &[(&str, &str)] = &[
    ("core.protectNTFS", "true"),
    ("core.protectHFS", "true"),
    ("pack.threads", "2"),
    ("pack.windowMemory", "256m"),
    ("fetch.fsckObjects", "true"),
    ("fetch.fsck.zeroPaddedFilemode", "ignore"),
    ("fetch.fsck.badTimezone", "ignore"),
    ("core.logAllRefUpdates", "true"),
    // A hosted repository runs nothing of its own: no hook, ever (whatever a fetch might have written there).
    ("core.hooksPath", "/dev/null"),
];

/// How long an import may take, all told.
const IMPORT_TIME: Duration = Duration::from_secs(10 * 60);

/// The git program, and where the hosted repositories live.
pub struct Git {
    program: PathBuf,
    /// Where the workspace keeps everything, the hosted repositories among it.
    layout: Layout,
    /// Where each channel's hosted repository is, by the channel's id: placed at the start for every channel, and as
    /// each is made (see `place`).
    paths: std::sync::RwLock<HashMap<Id, PathBuf>>,
    /// Whether git runs on this server (repositories are hosted only if it does).
    available: bool,
    /// How many browsing commands run at once.
    browsing: Semaphore,
    /// One push at a time per repository, so what each push changed can be told apart.
    pushes: std::sync::Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>,
}

/// Who a commit made in Polybius is by. Git wants an email address; Polybius asks for none, so it is the person's
/// username at the server's host (`ada@host.example`), which names them without being a mailbox. Someone who
/// linked their GitHub account has GitHub's own address for it instead (`{number}+{login}@users.noreply.github.com`),
/// so GitHub shows their commits as theirs once a repository reaches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub address: String,
}

/// The server's host, as the addresses Polybius gives commits name it (`ada@host.example`): the host people open it
/// at, else `polybius`.
pub fn host_of(public_origin: &str) -> &str {
    let host = public_origin.split_once("://").map_or(public_origin, |(_, rest)| rest);
    host.split([':', '/']).next().filter(|h| !h.is_empty()).unwrap_or("polybius")
}

impl Identity {
    /// Polybius itself, for what it commits on its own, for no one (a channel's notes following other channels' new
    /// slugs, see `slugs`): `Polybius <polybius+notes@host>`, the name its own entries in the logs go by, at an address
    /// no username can make (none has a `+`), so that no account is ever credited with what it commits.
    pub fn polybius(public_origin: &str) -> Self {
        Self { name: "Polybius".to_owned(), address: format!("{}+notes@{}", crate::auth::OWN_HANDLE, host_of(public_origin)) }
    }

    pub fn of(user: &User, public_origin: &str) -> Self {
        let host = host_of(public_origin);
        // Git refuses a name with no letter or digit in it (or with control characters): the username stands in.
        let name: String = user.display_name.chars().filter(|c| !c.is_control() && !"<>".contains(*c)).collect();
        let name = if name.chars().any(char::is_alphanumeric) { name.trim().to_owned() } else { user.username.clone() };
        let address = match (&user.github_login, user.github_id) {
            (Some(login), Some(id)) => format!("{id}+{login}@users.noreply.github.com"),
            _ => format!("{}@{host}", user.username),
        };
        Self { name, address }
    }

    /// Who git writes as: the author and the committer.
    pub fn env(&self) -> Vec<(String, String)> {
        self.making(self)
    }

    /// Who git writes as when this one commits what `author` is the author of (the agent, for whoever asked).
    pub fn making(&self, author: &Identity) -> Vec<(String, String)> {
        vec![
            ("GIT_AUTHOR_NAME".into(), author.name.clone()),
            ("GIT_AUTHOR_EMAIL".into(), author.address.clone()),
            ("GIT_COMMITTER_NAME".into(), self.name.clone()),
            ("GIT_COMMITTER_EMAIL".into(), self.address.clone()),
        ]
    }

    /// Who git writes as in the agent's container: this one (the agent) as the committer, and as the author unless the
    /// repository's own settings name another (`author.name` and `author.email`, which git reads before `user.*`, and
    /// which Polybius sets in a copy for whoever asked). `user.*` is set too, so git never stops to ask who it is.
    pub fn committing(&self) -> Vec<(String, String)> {
        vec![
            ("GIT_COMMITTER_NAME".into(), self.name.clone()),
            ("GIT_COMMITTER_EMAIL".into(), self.address.clone()),
            ("GIT_CONFIG_COUNT".into(), "2".into()),
            ("GIT_CONFIG_KEY_0".into(), "user.name".into()),
            ("GIT_CONFIG_VALUE_0".into(), self.name.clone()),
            ("GIT_CONFIG_KEY_1".into(), "user.email".into()),
            ("GIT_CONFIG_VALUE_1".into(), self.address.clone()),
        ]
    }
}

/// What a git command printed, and whether it succeeded.
pub struct Ran {
    pub ok: bool,
    /// Git's exit code (none if it was stopped).
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    /// Whether `stdout` was cut at the limit asked for.
    pub truncated: bool,
    pub stderr: String,
}

/// An object of a repository, as `git cat-file --batch-check` says it: its id, its kind (`blob`, `tree`, `commit`) and
/// its size in bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub id: String,
    pub kind: String,
    pub size: usize,
}

impl Object {
    /// A line of `git cat-file --batch-check`: none for what it does not find (`missing`, `ambiguous`).
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let (Some(id), Some(kind), Some(size), None) = (fields.next(), fields.next(), fields.next(), fields.next()) else {
            return None;
        };
        if !is_object_id(id) {
            return None;
        }
        Some(Self { id: id.to_owned(), kind: kind.to_owned(), size: size.parse().unwrap_or(usize::MAX) })
    }
}

impl Ran {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Every branch and tag, by full name: the object it points to, and the commit that object leads to.
pub type Refs = BTreeMap<String, (String, String)>;

impl Git {
    /// Finds git (`POLYBIUS_GIT`, else `git` on the `PATH`) and makes the folder of the hosted repositories (where
    /// `layout` says).
    pub async fn start(program: PathBuf, layout: Layout) -> Self {
        let mut git = Self {
            program,
            layout,
            paths: std::sync::RwLock::default(),
            available: false,
            browsing: Semaphore::new(8),
            pushes: std::sync::Mutex::default(),
        };
        let root = git.layout.channels();
        if let Err(e) = std::fs::create_dir_all(&root) {
            tracing::error!("Repositories are off: could not create {}: {e}", root.display());
            return git;
        }
        match git.command().arg("--version").output().await {
            Ok(output) if output.status.success() => {
                git.available = true;
                tracing::info!("Repositories hosted with {}", String::from_utf8_lossy(&output.stdout).trim());
            }
            Ok(output) => tracing::error!("Repositories are off: git failed: {}", String::from_utf8_lossy(&output.stderr)),
            Err(e) => tracing::error!("Repositories are off: git could not run ({}): {e}", git.program.display()),
        }
        git
    }

    pub fn available(&self) -> ApiResult<()> {
        if self.available {
            Ok(())
        } else {
            Err(ApiError::BadRequest("Git is not installed on the server, so it cannot host repositories.".into()))
        }
    }

    /// A git command with a clean environment: no system or global configuration, never a prompt, paths taken as
    /// they are written (no wildcards), messages in English; and the settings every hosted repository has (`SETTINGS`).
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.env_clear();
        for kept in ["PATH", "HOME"] {
            if let Some(value) = std::env::var_os(kept) {
                command.env(kept, value);
            }
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LITERAL_PATHSPECS", "1")
            // (Never a fetch of missing objects from a promisor remote behind its back.)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_COUNT", SETTINGS.len().to_string());
        for (index, (key, value)) in SETTINGS.iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key).env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        command
    }

    /// Where the channel's hosted repository is (or would be).
    pub fn path_of(&self, channel_id: Id) -> PathBuf {
        let paths = self.paths.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        paths.get(&channel_id).cloned().unwrap_or_else(|| self.layout.repository(channel_id))
    }

    /// Notes where the repository of the channel `id` is (see `Layout::repository`).
    pub fn place(&self, id: Id) {
        let path = self.layout.repository(id);
        self.paths.write().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, path);
    }

    /// The hosted repositories on disk, each with its channel's id: those of the channels placed (see `place`) that
    /// are there.
    pub fn repositories(&self) -> Vec<(Id, PathBuf)> {
        let paths = self.paths.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found: Vec<(Id, PathBuf)> =
            paths.iter().filter(|(_, path)| path.is_dir()).map(|(id, path)| (*id, path.clone())).collect();
        found.sort_by(|a, b| crate::ids::fixed_order(&a.0, &b.0));
        found
    }

    /// Removes what a commit or a merge left in each repository's folder when the server stopped (an index, versions to
    /// merge), once every channel's repository is placed (see `place_all`).
    pub fn clear_leftovers(&self) {
        for (_, repo) in self.repositories() {
            for entry in std::fs::read_dir(&repo).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("polybius-") && name.ends_with(".part") {
                    let path = entry.path();
                    let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
                }
            }
        }
    }

    /// The lock a push to the channel's repository holds.
    pub fn push_lock(&self, channel_id: Id) -> Arc<tokio::sync::Mutex<()>> {
        let mut pushes = self.pushes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(pushes.entry(channel_id).or_default())
    }

    /// Runs git on a repository with `args`, giving it `input`, and reads at most `limit` bytes of what it prints.
    pub async fn run(&self, repo: &FsPath, args: &[&str], input: Option<Vec<u8>>, limit: usize) -> ApiResult<Ran> {
        self.run_as(repo, args, input, limit, None).await
    }

    /// `run`, as someone: the author and committer of what the command writes (a commit, a branch's log).
    pub async fn run_as(
        &self,
        repo: &FsPath,
        args: &[&str],
        input: Option<Vec<u8>>,
        limit: usize,
        identity: Option<&Identity>,
    ) -> ApiResult<Ran> {
        self.run_with(repo, args, input, limit, &identity.map(Identity::env).unwrap_or_default()).await
    }

    /// `run`, with more of the environment set (an index of its own, who writes).
    pub async fn run_with(
        &self,
        repo: &FsPath,
        args: &[&str],
        input: Option<Vec<u8>>,
        limit: usize,
        env: &[(String, String)],
    ) -> ApiResult<Ran> {
        let _permit = self.browsing.acquire().await.map_err(|_| ApiError::Internal)?;
        let mut command = self.command();
        command.arg("--git-dir").arg(repo).args(args);
        command.envs(env.iter().map(|(key, value)| (key, value)));
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().map_err(|e| failed("start git", &e))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
            });
        }
        let (Some(mut stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(ApiError::Internal);
        };
        // What it says on stderr is read meanwhile, so it never blocks on a full pipe.
        let said = tokio::spawn(drain(stderr, 16 * 1024));
        let work = async {
            let mut out = Vec::new();
            let mut truncated = false;
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                if out.len() + n > limit {
                    out.extend_from_slice(&chunk[..limit - out.len()]);
                    truncated = true;
                    // Enough was read: git stops here, rather than wait for someone to read the rest.
                    let _ = child.start_kill();
                    break;
                }
                out.extend_from_slice(&chunk[..n]);
            }
            let status = child.wait().await?;
            let stderr = said.await.unwrap_or_default();
            // Stopped at the limit, it did not fail: what it printed until then stands.
            Ok::<_, std::io::Error>(Ran {
                ok: truncated || status.success(),
                code: status.code(),
                stdout: out,
                truncated,
                stderr,
            })
        };
        match tokio::time::timeout(COMMAND_TIME, work).await {
            Ok(Ok(ran)) => Ok(ran),
            Ok(Err(e)) => Err(failed("run git", &e)),
            Err(_) => {
                tracing::warn!("git {} took longer than {}s", args.first().unwrap_or(&""), COMMAND_TIME.as_secs());
                Err(ApiError::BadRequest("Git took too long to answer.".into()))
            }
        }
    }

    /// Makes a bare repository, its first branch `branch` (the workspace's default branch, see `default_branch`),
    /// keeping a log of every change to its branches (so a commit lost to a forced push can be found again).
    pub async fn init(&self, path: &FsPath, branch: &str) -> ApiResult<()> {
        let mut command = self.command();
        command.args(["init", "--bare", "--quiet"]).arg(format!("--initial-branch={branch}")).arg(path);
        let output = command.output().await.map_err(|e| failed("start git", &e))?;
        if !output.status.success() {
            tracing::error!("git init failed: {}", String::from_utf8_lossy(&output.stderr));
            return Err(ApiError::Internal);
        }
        Ok(())
    }

    /// Every branch and tag of a repository.
    pub async fn refs(&self, repo: &FsPath) -> ApiResult<Refs> {
        let ran = self
            .run(
                repo,
                &["for-each-ref", "--format=%(refname)%00%(objectname)%00%(*objectname)", "refs/heads", "refs/tags"],
                None,
                16 * 1024 * 1024,
            )
            .await?;
        if !ran.ok {
            tracing::error!("git for-each-ref failed: {}", ran.stderr);
            return Err(ApiError::Internal);
        }
        let mut refs = Refs::new();
        for line in ran.text().lines() {
            let mut fields = line.split('\0');
            let (Some(name), Some(object)) = (fields.next(), fields.next()) else { continue };
            let peeled = fields.next().filter(|p| !p.is_empty()).unwrap_or(object);
            refs.insert(name.to_owned(), (object.to_owned(), peeled.to_owned()));
        }
        Ok(refs)
    }

    /// The commit `rev` (a branch, a tag, a commit's id, `HEAD`) names.
    pub async fn resolve(&self, repo: &FsPath, rev: &str) -> ApiResult<String> {
        let rev = clean_rev(rev)?;
        let spec = format!("{rev}^{{commit}}");
        let ran = self.run(repo, &["rev-parse", "--verify", "--quiet", "--end-of-options", &spec], None, 1024).await?;
        let id = ran.text().trim().to_owned();
        if !ran.ok || !is_object_id(&id) {
            return Err(ApiError::NotFound("This branch, tag or commit does not exist.".into()));
        }
        Ok(id)
    }

    /// The commit the branch `name` points to (a branch only, never a tag of that name).
    pub async fn branch(&self, repo: &FsPath, name: &str) -> ApiResult<String> {
        let missing = || ApiError::NotFound(words("The branch {name} does not exist.").with("name", name));
        let name = clean_rev(name).map_err(|_| missing())?;
        // That ref exactly: never a tag or another ref git would find for the name.
        let full = format!("refs/heads/{name}");
        let ran = self.run(repo, &["show-ref", "--verify", "--hash", &full], None, 1024).await?;
        let id = ran.text().trim().to_owned();
        if !ran.ok || !is_object_id(&id) {
            return Err(missing());
        }
        Ok(id)
    }

    /// Whether `ancestor` is in the history of `descendant`: none if git could not tell.
    pub async fn contains(&self, repo: &FsPath, ancestor: &str, descendant: &str) -> Option<bool> {
        let ran = self.run(repo, &["merge-base", "--is-ancestor", ancestor, descendant], None, 1024).await.ok()?;
        match ran.code {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        }
    }

    /// The tree a commit holds (a tree: itself).
    pub async fn tree_of(&self, repo: &FsPath, commit: &str) -> Option<String> {
        if !is_object_id(commit) {
            return None;
        }
        let spec = format!("{commit}^{{tree}}");
        let ran = self.run(repo, &["rev-parse", "--verify", "--quiet", &spec], None, 1024).await.ok()?;
        let tree = ran.text().trim().to_owned();
        (ran.ok && is_object_id(&tree)).then_some(tree)
    }

    /// Where two commits' histories part (none if they have nothing in common).
    pub async fn merge_base(&self, repo: &FsPath, a: &str, b: &str) -> ApiResult<Option<String>> {
        let ran = self.run(repo, &["merge-base", a, b], None, 1024).await?;
        let base = ran.text().trim().to_owned();
        Ok((ran.ok && is_object_id(&base)).then_some(base))
    }

    /// The tree of `source` merged into `target`, written without a working tree (`git merge-tree`), or the files that
    /// conflict.
    pub async fn merge_tree(&self, repo: &FsPath, target: &str, source: &str) -> ApiResult<Result<String, Vec<String>>> {
        let ran = self
            .run(repo, &["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", target, source], None, 1 << 20)
            .await?;
        let text = ran.text();
        // With -z, the tree and each conflicting file end with a NUL.
        let mut parts = text.split('\0').map(|p| p.trim_matches('\n')).filter(|p| !p.is_empty());
        let tree = parts.next().unwrap_or_default().to_owned();
        // Clean only when git says so (exit 0); 1 is conflicts; a list too long to read in full is conflicts too.
        match ran.code {
            Some(0) if !ran.truncated && is_object_id(&tree) => Ok(Ok(tree)),
            Some(1) | None if is_object_id(&tree) => {
                let mut files: Vec<String> = parts.map(str::to_owned).collect();
                files.dedup();
                Ok(Err(files))
            }
            _ => {
                tracing::error!("git merge-tree failed: {}", ran.stderr);
                Err(ApiError::BadRequest("These branches cannot be merged by Polybius.".into()))
            }
        }
    }

    /// The files changed from `from` (none: from nothing) to `to`, with their patches, and whether some were left out.
    pub async fn changes(&self, repo: &FsPath, from: Option<&str>, to: &str) -> ApiResult<(Vec<FileChange>, bool)> {
        let compare: Vec<&str> = match from {
            Some(from) => vec![from, to],
            None => vec!["--root", to],
        };
        let mut listing_args = vec!["diff-tree", "-r", "-M", "-z", "--raw", "--numstat", "--no-commit-id"];
        listing_args.extend(&compare);
        let mut patch_args =
            vec!["diff-tree", "-r", "-M", "-p", "--no-color", "--no-ext-diff", "--no-textconv", "--no-commit-id"];
        patch_args.extend(&compare);
        let (listing, patch) =
            tokio::join!(self.run(repo, &listing_args, None, 8 * 1024 * 1024), self.run(repo, &patch_args, None, MAX_PATCH),);
        let (listing, patch) = (listing?, patch?);
        let mut truncated = listing.truncated || patch.truncated;
        let mut files = parse_changes(&listing.text());
        let mut patches = split_patches(&patch.text());
        if patch.truncated {
            // The last patch read was cut short: it is not shown.
            patches.pop();
        }
        if files.len() > MAX_FILES {
            files.truncate(MAX_FILES);
            truncated = true;
        }
        for (file, patch) in files.iter_mut().zip(patches) {
            match patch {
                Patch::Hunks(hunks) if hunks.len() <= MAX_FILE_PATCH && hunks.lines().count() <= MAX_FILE_LINES => {
                    file.patch = Some(hunks);
                }
                Patch::Hunks(_) => truncated = true,
                Patch::None => {}
            }
        }
        Ok((files, truncated))
    }

    /// What the commit `source` would bring to `target`: its commits, its changes from where they part, and whether it
    /// merges cleanly.
    pub async fn compare(
        &self,
        repo: &FsPath,
        target: &str,
        source: &str,
        authors: &crate::contributions::Authors,
    ) -> ApiResult<Compare> {
        let base = self
            .merge_base(repo, target, source)
            .await?
            .ok_or_else(|| ApiError::BadRequest("These branches have no history in common.".into()))?;
        let exclude = format!("^{target}");
        let count = (MAX_COMPARED + 1).to_string();
        let listed = self.run(repo, &["log", LOG_FORMAT, "-n", &count, source, &exclude, "--"], None, 1 << 20).await?;
        let mut commits = authors.name(parse_commits(&listed.text()));
        let more_commits = commits.len() > MAX_COMPARED;
        commits.truncate(MAX_COMPARED);
        let (files, truncated) = self.changes(repo, Some(&base), source).await?;
        let mergeable = if commits.is_empty() {
            Mergeable::Nothing
        } else {
            match self.merge_tree(repo, target, source).await? {
                Ok(_) => Mergeable::Clean,
                Err(files) => Mergeable::Conflicts { files },
            }
        };
        Ok(Compare { base, head: source.to_owned(), commits, more_commits, files, truncated, mergeable })
    }

    /// The commits `tip` brings that none of `known` leads to, newest first (at most twenty), and how many in all.
    pub async fn new_commits(&self, repo: &FsPath, tip: &str, known: &[String]) -> (Vec<Listed>, i64) {
        let mut revs = format!("{tip}\n");
        for old in known {
            revs.push_str(&format!("^{old}\n"));
        }
        let listed = self.run(repo, &["log", "--stdin", LOG_FORMAT, "-n", "20"], Some(revs.clone().into_bytes()), 1 << 20);
        let counted = self.run(repo, &["rev-list", "--stdin", "--count"], Some(revs.into_bytes()), 1024);
        let (listed, counted) = tokio::join!(listed, counted);
        let commits = listed.ok().filter(|r| r.ok).map(|r| parse_commits(&r.text())).unwrap_or_default();
        let total = counted.ok().and_then(|r| r.text().trim().parse().ok()).unwrap_or(commits.len() as i64);
        (commits, total)
    }

    /// Whether `ancestor` is in the history of `descendant`: not if the repository no longer has either (a commit gone,
    /// a branch deleted). An error if git cannot say: it failed or took too long, both there.
    pub async fn is_ancestor(&self, repo: &FsPath, ancestor: &str, descendant: &str) -> ApiResult<bool> {
        let ran = self.run(repo, &["merge-base", "--is-ancestor", ancestor, descendant], None, 4096).await?;
        match ran.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => {
                // (Git's answer 1 is no such commit; any other failure, that it cannot say.)
                for name in [ancestor, descendant] {
                    let object = format!("{name}^{{commit}}");
                    if self.run(repo, &["rev-parse", "--verify", "-q", &object], None, 4096).await?.code == Some(1) {
                        return Ok(false);
                    }
                }
                tracing::error!("git merge-base could not compare two commits: {}", ran.stderr.trim());
                Err(ApiError::Internal)
            }
        }
    }

    /// What `paths` hold in the commit `rev` (a branch, a commit), in their order, each none where the path holds
    /// nothing: one `git cat-file --batch-check` for them all. None when `rev` has no commit (a branch with none yet)
    /// or git could not read them all.
    pub async fn objects_at(&self, repo: &FsPath, rev: &str, paths: &[&str]) -> ApiResult<Option<Vec<Option<Object>>>> {
        // `rev` first: whether it is a commit at all, then each path in it, a line each, in order.
        let mut input = format!("{rev}\n");
        for path in paths {
            input.push_str(&format!("{rev}:{path}\n"));
        }
        let ran = self.run(repo, &["cat-file", "--batch-check"], Some(input.into_bytes()), 1 << 20).await?;
        let text = ran.text();
        let mut lines = text.lines().map(Object::parse);
        if !ran.ok || ran.truncated || !lines.next().flatten().is_some_and(|head| head.kind == "commit") {
            return Ok(None);
        }
        let found: Vec<Option<Object>> = lines.collect();
        Ok((found.len() == paths.len()).then_some(found))
    }

    /// Which of `paths` the commit `rev` (a branch, a commit) does not hold: none when `rev` has no commit yet, or
    /// git cannot tell (see `objects_at`).
    pub async fn missing_on<'a>(&self, repo: &FsPath, rev: &str, paths: &[&'a str]) -> Vec<&'a str> {
        match self.objects_at(repo, rev, paths).await {
            Ok(Some(found)) => paths.iter().zip(found).filter(|(_, object)| object.is_none()).map(|(path, _)| *path).collect(),
            _ => Vec::new(),
        }
    }

    /// What kind of object `id` is (`blob`, `tree`, `commit`, `tag`), if the repository has it.
    pub async fn kind_of(&self, repo: &FsPath, id: &str) -> Option<String> {
        if !is_object_id(id) {
            return None;
        }
        let ran = self.run(repo, &["cat-file", "-t", id], None, 1024).await.ok()?;
        ran.ok.then(|| ran.text().trim().to_owned())
    }

    /// Writes a file's bytes in the repository, as an object no commit uses yet, and answers its id.
    pub async fn write_blob(&self, repo: &FsPath, bytes: Vec<u8>) -> ApiResult<String> {
        let ran = self.run(repo, &["hash-object", "-w", "--no-filters", "--stdin"], Some(bytes), 1024).await?;
        self.blob_written(&ran)
    }

    /// `write_blob`, for a file on disk (an upload, streamed there).
    pub async fn write_blob_from(&self, repo: &FsPath, file: &FsPath) -> ApiResult<String> {
        let file = file.to_string_lossy();
        let ran = self.run(repo, &["hash-object", "-w", "--no-filters", "--", &file], None, 1024).await?;
        self.blob_written(&ran)
    }

    fn blob_written(&self, ran: &Ran) -> ApiResult<String> {
        let id = ran.text().trim().to_owned();
        if !ran.ok || !is_object_id(&id) {
            tracing::error!("git hash-object failed: {}", ran.stderr);
            return Err(ApiError::Internal);
        }
        Ok(id)
    }

    /// Whether `name` can be a new branch's name (git's own rules, and the characters any revision here may have).
    pub async fn valid_branch(&self, name: &str) -> bool {
        if clean_rev(name).is_err() {
            return false;
        }
        let full = format!("refs/heads/{name}");
        match self.command().args(["check-ref-format", &full]).output().await {
            Ok(output) => output.status.success(),
            Err(_) => false,
        }
    }

    /// Points `HEAD` (the repository's main branch, and the one shown first) at a branch that exists, when the one it
    /// names has none yet and branches come: `dev`, else `main`, else `master`, else the first one.
    pub async fn settle_head(&self, repo: &FsPath, refs: &Refs) {
        let head = match self.run(repo, &["symbolic-ref", "--quiet", "HEAD"], None, 1024).await {
            Ok(ran) => ran.text().trim().to_owned(),
            Err(_) => return,
        };
        if refs.contains_key(&head) {
            return;
        }
        let branches: Vec<&String> = refs.keys().filter(|r| r.starts_with("refs/heads/")).collect();
        let pick = ["refs/heads/dev", "refs/heads/main", "refs/heads/master"]
            .into_iter()
            .find(|wanted| branches.iter().any(|b| b == wanted))
            .map(str::to_owned)
            .or_else(|| branches.first().map(|b| (*b).clone()));
        if let Some(branch) = pick {
            let _ = self.run(repo, &["symbolic-ref", "HEAD", &branch], None, 1024).await;
        }
    }
}

/// Reads all of a stream, keeping at most `cap` bytes of it (as text).
pub async fn drain(mut reader: impl AsyncRead + Unpin, cap: usize) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let room = cap.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..n.min(room)]);
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

fn failed(what: &str, error: &std::io::Error) -> ApiError {
    tracing::error!("Could not {what}: {error}");
    ApiError::Internal
}

pub fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A branch, a tag or a commit's id as git is given it: letters, digits and `._/-+`, never starting with `-` (an
/// option) and without `..` (a range) or `@{` (a reflog).
fn clean_rev(raw: &str) -> ApiResult<&str> {
    let valid = !raw.is_empty()
        && raw.len() <= 250
        && !raw.starts_with(['-', '/', '.'])
        && !raw.contains("..")
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-+".contains(&b));
    if !valid {
        return Err(ApiError::NotFound("This branch, tag or commit does not exist.".into()));
    }
    Ok(raw)
}

/// A path in a repository: names apart by `/`, no empty, `.` or `..` name, no control character (the top is empty).
pub fn clean_path(raw: &str) -> ApiResult<String> {
    let path = raw.trim_matches('/');
    if path.is_empty() {
        return Ok(String::new());
    }
    let valid = path.len() <= 4096
        && !path.chars().any(char::is_control)
        && path.split('/').all(|name| !name.is_empty() && name != "." && name != "..");
    if !valid {
        return Err(ApiError::NotFound("This path does not exist.".into()));
    }
    Ok(path.to_owned())
}

/// A commit as git lists it, before the parties who wrote and committed it are known (`contributions::Authors`
/// tells them from the addresses, which are never shown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub commit: CommitSummary,
    pub author_address: String,
    pub committer_address: String,
    /// When it was committed, in milliseconds (its author's time is the commit's).
    pub committed: i64,
}

/// Commits printed with `LOG_FORMAT`. A commit's committer is named only when not its author (another name or
/// address).
pub(crate) fn parse_commits(text: &str) -> Vec<Listed> {
    text.split('\x1e')
        .filter_map(|record| {
            let mut fields = record.trim_start_matches('\n').split('\x1f');
            let id = fields.next()?.trim().to_owned();
            if !is_object_id(&id) {
                return None;
            }
            let author = fields.next()?.to_owned();
            let time = fields.next()?.trim().parse::<i64>().ok()?.checked_mul(1000)?;
            let committer = fields.next()?.to_owned();
            let author_address = fields.next()?.trim().to_owned();
            let committer_address = fields.next()?.trim().to_owned();
            let committed = fields.next()?.trim().parse::<i64>().ok()?.checked_mul(1000)?;
            let another = committer != author || !committer_address.eq_ignore_ascii_case(&author_address);
            let committer = (!committer.is_empty() && another).then_some(committer);
            let summary = fields.next().unwrap_or_default().trim_end().chars().take(300).collect();
            let commit = CommitSummary { id, summary, author, time, committer, author_id: None, committer_id: None };
            Some(Listed { commit, author_address, committer_address, committed })
        })
        .collect()
}

/// A repository as a channel carries it, from its row's name.
pub fn repository_from(name: Option<String>) -> Option<Repository> {
    name.map(|name| Repository { name })
}

/// The channel `id`, its repository and where it is, if `me` is in the channel.
pub async fn hosted(state: &AppState, id: Id, me: &User) -> ApiResult<(Channel, Repository, PathBuf)> {
    let channel = accessible_channel(&state.db, id, me).await?;
    let repository = channel
        .repository
        .clone()
        .ok_or_else(|| ApiError::NotFound("This channel has no repository hosted here.".into()))?;
    state.git.available()?;
    Ok((channel, repository, state.git.path_of(id)))
}

/// Brings what an import fetched (set apart as `refs/import/…`) into the channel's repository, the lock held: the
/// project's main branch (`remote_head`, its `HEAD`, if it is among them) becomes the repository's main branch, under
/// its own name, merged with what the channel holds on its main branch (both histories kept; files at the same paths
/// refused); its other branches and tags come in beside the channel's, and the set-apart refs go, in one transaction.
/// The channel's main branch by another name, merged into it, goes. `label` says where it came from (in the merge's
/// message).
async fn bring_in_fetched(
    state: &AppState,
    _id: Id,
    repo: &FsPath,
    before: &Refs,
    remote_head: Option<String>,
    label: &str,
    identity: &Identity,
) -> ApiResult<()> {
    let repo = repo.to_path_buf();
    let brought = state
        .git
        .run(&repo, &["for-each-ref", "--format=%(refname)%00%(objectname)", "refs/import"], None, 16 * 1024 * 1024)
        .await?;
    let brought: Vec<(String, String)> =
        brought.text().lines().filter_map(|l| l.split_once('\0').map(|(r, o)| (r.to_owned(), o.to_owned()))).collect();
    let branches: Vec<(&str, &str)> =
        brought.iter().filter_map(|(r, o)| Some((r.strip_prefix("refs/import/heads/")?, o.as_str()))).collect();
    if branches.is_empty() {
        forget_import(&state.git, &repo).await;
        return Err(ApiError::BadRequest("It has no branch to bring in.".into()));
    }
    let head = self_head(&state.git, &repo).await?;
    let main = head.strip_prefix("refs/heads/").unwrap_or(&head).to_owned();
    // (Without a HEAD to read, the channel's own main branch's name, else dev, else main, else master, else the first.)
    let shown_first = remote_head
        .filter(|h| branches.iter().any(|(b, _)| b == h))
        .or_else(|| {
            [main.as_str(), "dev", "main", "master"].iter().find(|w| branches.iter().any(|(b, _)| b == *w)).map(|w| (*w).to_owned())
        })
        .unwrap_or_else(|| branches[0].0.to_owned());
    let imported_tip =
        branches.iter().find(|(b, _)| *b == shown_first).map(|(_, o)| (*o).to_owned()).ok_or(ApiError::Internal)?;
    let local_tip = before.get(&head).map(|(_, commit)| commit.clone());
    // The project's main branch keeps its name: the repository's main branch is called so from now on.
    let target = format!("refs/heads/{shown_first}");
    let renamed = target != head;
    if renamed && before.contains_key(&target) {
        forget_import(&state.git, &repo).await;
        return Err(ApiError::Conflict(
            words(
                "The channel has a branch {shown_first} already, beside its main branch {main}: the project's main branch \
             cannot come in under its name. Delete or rename the channel's {shown_first}, then import again.",
            )
            .with("shown_first", shown_first)
            .with("main", main),
        ));
    }
    // The channel's main branch takes the project: as it is, if the channel had nothing yet; else merged with what the
    // channel holds (its notes), both histories kept.
    let seeded = match &local_tip {
        Some(local) => only_seeded(&state.git, &repo, local).await,
        None => false,
    };
    let main_commit = match &local_tip {
        None => imported_tip.clone(),
        // Holding only the `.gitignore` it began with: the project takes its place.
        Some(_) if seeded => imported_tip.clone(),
        // Already in it (imported before): nothing to merge.
        Some(local) if state.git.contains(&repo, &imported_tip, local).await == Some(true) => local.clone(),
        // Ahead of it (the project moved on since it came in): the branch follows, with no merge.
        Some(local) if state.git.contains(&repo, local, &imported_tip).await == Some(true) => imported_tip.clone(),
        Some(local) => {
            let merged = state
                .git
                .run(
                    &repo,
                    &[
                        "merge-tree",
                        "--write-tree",
                        "--allow-unrelated-histories",
                        "--name-only",
                        "--no-messages",
                        "-z",
                        local,
                        &imported_tip,
                    ],
                    None,
                    1 << 20,
                )
                .await?;
            let text = merged.text();
            let mut parts = text.split('\0').filter(|p| !p.is_empty());
            let tree = parts.next().unwrap_or_default().to_owned();
            if merged.code != Some(0) || merged.truncated || !is_object_id(&tree) {
                forget_import(&state.git, &repo).await;
                let clashing: Vec<&str> = parts.take(5).collect();
                return Err(ApiError::Conflict(if clashing.is_empty() {
                    "The project and the channel's files cannot be put together.".into()
                } else {
                    format!(
                        "The project and the channel's files both have {}: rename or move the channel's, then import again.",
                        clashing.join(", ")
                    )
                    .into()
                }));
            }
            let message = format!("Bring in {label}\n\nIts {shown_first} branch, with the channel's files.\n");
            let made = state
                .git
                .run_as(
                    &repo,
                    &["commit-tree", &tree, "-p", local, "-p", &imported_tip],
                    Some(message.into_bytes()),
                    1024,
                    Some(identity),
                )
                .await?;
            let commit = made.text().trim().to_owned();
            if !made.ok || !is_object_id(&commit) {
                tracing::error!("git commit-tree failed: {}", made.stderr);
                forget_import(&state.git, &repo).await;
                return Err(ApiError::Internal);
            }
            commit
        }
    };
    // One transaction: the main branch (under the project's name, the channel's former one gone), its other branches
    // and tags (those the channel does not have already), and the set-apart refs gone.
    let mut transaction = String::from("start\n");
    match &local_tip {
        Some(local) if *local == main_commit && !renamed => {}
        Some(local) if !renamed => transaction.push_str(&format!("update {head} {main_commit} {local}\n")),
        // (Its commits are in the new main branch: the former one goes, or follows the project's branch of its name.)
        Some(local) => {
            transaction.push_str(&format!("create {target} {main_commit}\n"));
            match branches.iter().find(|(b, _)| *b == main) {
                Some((_, object)) => transaction.push_str(&format!("update {head} {object} {local}\n")),
                None => transaction.push_str(&format!("delete {head} {local}\n")),
            }
        }
        None => transaction.push_str(&format!("create {target} {main_commit}\n")),
    }
    // The other branches come in beside it (the one taken into the main branch is not repeated); one the channel has
    // already follows the project when it only moved on.
    for (branch, object) in &branches {
        let full = format!("refs/heads/{branch}");
        if *branch == shown_first || (renamed && local_tip.is_some() && *branch == main) {
            continue;
        }
        match before.get(&full) {
            None => transaction.push_str(&format!("create {full} {object}\n")),
            Some((_, local)) if local != object && state.git.contains(&repo, local, object).await == Some(true) => {
                transaction.push_str(&format!("update {full} {object} {local}\n"));
            }
            Some(_) => {}
        }
    }
    for (name, object) in brought.iter().filter_map(|(r, o)| Some((r.strip_prefix("refs/import/tags/")?, o))) {
        let full = format!("refs/tags/{name}");
        if !before.contains_key(&full) {
            transaction.push_str(&format!("create {full} {object}\n"));
        }
    }
    for (name, object) in &brought {
        transaction.push_str(&format!("delete {name} {object}\n"));
    }
    transaction.push_str("prepare\ncommit\n");
    let moved =
        state.git.run_as(&repo, &["update-ref", "--stdin"], Some(transaction.into_bytes()), 4096, Some(identity)).await?;
    if !moved.ok {
        tracing::error!("git update-ref failed: {}", moved.stderr);
        forget_import(&state.git, &repo).await;
        return Err(ApiError::Conflict("The repository changed meanwhile: import again.".into()));
    }
    if renamed {
        let pointed = state.git.run(&repo, &["symbolic-ref", "HEAD", &target], None, 1024).await?;
        if !pointed.ok {
            tracing::error!("git symbolic-ref failed: {}", pointed.stderr);
            return Err(ApiError::Internal);
        }
    }
    Ok(())
}

/// Brings a project already on the server into a channel (`polybius import`): a git repository, from its folder or a
/// bundle file (its branches and tags, as an import from an address brings them, merged with what the channel holds;
/// imported again, the branches follow it), or a plain folder, whose files come in as one commit. Said in the channel as by `who`. Answers what came in, in words.
pub async fn import_local(state: &AppState, id: Id, folder: &FsPath, who: &User) -> ApiResult<String> {
    let channel = channel_by_id(&state.db, id)
        .await?
        .ok_or_else(|| ApiError::NotFound(words("There is no channel {id}.").with("id", id)))?;
    if channel.kind == ChannelKind::Direct {
        return Err(ApiError::BadRequest("A direct conversation has no repository.".into()));
    }
    let folder = tokio::fs::canonicalize(folder)
        .await
        .map_err(|e| ApiError::BadRequest(format!("{}: {e}.", folder.display()).into()))?;
    // Neither inside the workspace's folder nor holding it (its database, keys and repositories would come in).
    if state.layout.overlaps(&folder) {
        return Err(ApiError::BadRequest("That folder is the workspace's own, or holds it.".into()));
    }
    establish(state, id).await?;
    // A file is a git bundle (`git bundle create project.bundle --all`). A folder is a repository if it is one itself
    // (its `.git`, or a bare repository's own files), never because a folder above it is; else its files come in.
    let bundle = tokio::fs::metadata(&folder).await.is_ok_and(|m| m.is_file());
    let repository =
        !bundle && (folder.join(".git").exists() || (folder.join("HEAD").is_file() && folder.join("objects").is_dir()));
    let git_dir = if bundle {
        Some(folder.clone())
    } else if repository {
        let found = state
            .git
            .command()
            .arg("-C")
            .arg(&folder)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .await
            .map_err(|e| failed("read a repository", &e))?;
        if !found.status.success() {
            let said = String::from_utf8_lossy(&found.stderr);
            return Err(ApiError::BadRequest(
                format!("{} could not be read as a repository: {}", folder.display(), said.trim()).into(),
            ));
        }
        Some(PathBuf::from(String::from_utf8_lossy(&found.stdout).trim()))
    } else {
        None
    };
    let Some(git_dir) = git_dir else {
        let count = crate::folders::bring_in_files(state, id, &folder, who).await?;
        return Ok(format!("{count} files of {} came into {} as one commit.", folder.display(), channel.name));
    };
    let lock = state.git.push_lock(id);
    let Ok(_held) = tokio::time::timeout(Duration::from_secs(30), lock.lock()).await else {
        return Err(ApiError::Conflict("Someone is changing this repository: try again in a moment.".into()));
    };
    let repo = state.git.path_of(id);
    crate::folders::flush_drafts(state, id, &repo).await?;
    let before = state.git.refs(&repo).await?;
    // Its main branch: where its HEAD points (in a bundle, the branch at HEAD's commit, if it holds HEAD).
    let remote_head = if bundle {
        let heads = state.git.command().arg("--git-dir").arg(&repo).args(["bundle", "list-heads"]).arg(&git_dir).output().await;
        heads.ok().filter(|o| o.status.success()).and_then(|o| bundle_head(&String::from_utf8_lossy(&o.stdout)))
    } else {
        let head = state
            .git
            .command()
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .output()
            .await;
        head.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    // A local repository is read through git's file transport, for this fetch only.
    let mut command = state.git.command();
    let at = SETTINGS.len();
    command
        .env("GIT_CONFIG_COUNT", (at + 1).to_string())
        .env(format!("GIT_CONFIG_KEY_{at}"), "protocol.file.allow")
        .env(format!("GIT_CONFIG_VALUE_{at}"), "always")
        .arg("--git-dir")
        .arg(&repo)
        .args(["fetch", "--quiet", "--no-write-fetch-head", "--no-recurse-submodules"])
        .arg(&git_dir)
        .args(["+refs/heads/*:refs/import/heads/*", "+refs/tags/*:refs/import/tags/*"]);
    let output = command.output().await.map_err(|e| failed("import a repository", &e))?;
    if !output.status.success() {
        forget_import(&state.git, &repo).await;
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(ApiError::BadRequest(format!("It could not be imported: {}", said.trim()).into()));
    }
    let identity = Identity::of(who, &state.public_origin);
    // (Named by its folder or file, as people know the project: `engine`, not the bundle's path.)
    let label = folder.file_stem().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned());
    bring_in_fetched(state, id, &repo, &before, remote_head, &label, &identity).await?;
    crate::announce::said_in_channel(state, who, id, &channel.name, &repo, &before).await;
    Ok(format!("{} came into {} with its history.", folder.display(), channel.name))
}

/// A bundle's main branch, from what `git bundle list-heads` says: the branch at its `HEAD`'s commit (`dev`, else
/// `main`, else `master`, when several are), if it holds one.
fn bundle_head(listed: &str) -> Option<String> {
    let heads: Vec<(&str, &str)> = listed.lines().filter_map(|l| l.trim().split_once(' ')).collect();
    let (at, _) = heads.iter().find(|(_, name)| *name == "HEAD")?;
    let there: Vec<&str> =
        heads.iter().filter(|(object, _)| object == at).filter_map(|(_, name)| name.strip_prefix("refs/heads/")).collect();
    ["dev", "main", "master"].into_iter().find(|w| there.contains(w)).or_else(|| there.first().copied()).map(str::to_owned)
}

/// Where a repository's `HEAD` points (`refs/heads/…`): its main branch, whatever it is called.
pub(crate) async fn self_head(git: &Git, repo: &FsPath) -> ApiResult<String> {
    let head = git.run(repo, &["symbolic-ref", "--quiet", "HEAD"], None, 1024).await?;
    let head = head.text().trim().to_owned();
    if head.starts_with("refs/heads/") && head.len() > "refs/heads/".len() {
        Ok(head)
    } else {
        tracing::error!("The repository {} has no main branch: its HEAD names none", repo.display());
        Err(ApiError::Internal)
    }
}

/// The setting that holds the branch a new repository starts on.
pub const DEFAULT_BRANCH: &str = "default_branch";

/// The branch a new repository starts on, as a head set it (`dev` until then).
pub async fn default_branch(db: &crate::db::Db) -> String {
    match crate::db::setting(db, DEFAULT_BRANCH).await {
        Ok(Some(branch)) if !branch.trim().is_empty() => branch,
        _ => "dev".to_owned(),
    }
}

/// Forgets what an import set apart (`refs/import/…`), when it does not come in.
async fn forget_import(git: &Git, repo: &FsPath) {
    let Ok(listed) =
        git.run(repo, &["for-each-ref", "--format=delete %(refname)", "refs/import"], None, 16 * 1024 * 1024).await
    else {
        return;
    };
    let lines = listed.text();
    if !lines.trim().is_empty() {
        let _ = git.run(repo, &["update-ref", "--stdin"], Some(lines.into_bytes()), 4096).await;
    }
}

/// A repository's name, from its conversation's: lowercase letters, digits and hyphens (`direct` for a direct
/// conversation), unique in the workspace (the conversation's number added if another has it).
async fn repository_name(state: &AppState, channel: &Channel) -> ApiResult<String> {
    let mut taken = HashSet::new();
    {
        let conn = state.db.conn().await;
        let sql = "SELECT name FROM repositories WHERE name IS NOT NULL AND channel_id != ?1";
        let mut rows = conn.query(sql, [channel.id]).await?;
        while let Some(row) = rows.next().await? {
            taken.insert(row.get::<String>(0)?);
        }
    }
    repository_name_among(&channel.name, channel.kind, channel.id, &taken).ok_or(ApiError::Internal)
}

/// The name a repository takes from its conversation's slug `slug` (its kind `kind`, its identifier `id`), when the other
/// repositories have the names `taken`: the slug as letters, digits and hyphens, else with the conversation's identifier,
/// else with a counter after that, the first that is free. None when none is.
pub(crate) fn repository_name_among(slug: &str, kind: ChannelKind, id: Id, taken: &HashSet<String>) -> Option<String> {
    let mut name = String::new();
    for c in slug.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.ends_with('-') && !name.is_empty() {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-').chars().take(48).collect::<String>();
    let name = if kind == ChannelKind::Direct || name.is_empty() { "direct".to_owned() } else { name };
    std::iter::once(name.clone())
        .chain(std::iter::once(format!("{name}-{id}")))
        .chain((2..1000).map(|n| format!("{name}-{id}-{n}")))
        .find(|candidate| !taken.contains(candidate))
}

/// Makes sure a channel is a repository: its row (named after the channel) and its bare repository on disk, on the
/// workspace's default branch until something is written there. Every channel is one, made with it. A direct
/// conversation is a chat only: it has none.
pub async fn establish(state: &AppState, id: Id) -> ApiResult<()> {
    state.git.available()?;
    let channel =
        channel_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("This conversation does not exist.".into()))?;
    if channel.kind == ChannelKind::Direct {
        return Ok(());
    }
    let there = {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT 1 FROM repositories WHERE channel_id = ?1", [id]).await?;
        rows.next().await?.is_some()
    };
    if !there {
        let name = repository_name(state, &channel).await?;
        let inserted = state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO repositories (channel_id, name, created_by, created_at) VALUES (?1, ?2, ?3, ?4)",
                (id, name.as_str(), channel.created_by, now()),
            )
            .await;
        // Made meanwhile by another request for the same conversation: that one stands.
        if let Err(e) = inserted {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT 1 FROM repositories WHERE channel_id = ?1", [id]).await?;
            if rows.next().await?.is_none() {
                return Err(e.into());
            }
        }
    }
    state.git.place(id);
    let path = state.git.path_of(id);
    if !path.exists() {
        let branch = default_branch(&state.db).await;
        state.git.init(&path, &branch).await?;
        seed(state, &channel, &path, &branch).await;
    }
    Ok(())
}

/// What a new channel's repository holds from the start: a `.gitignore` for what a repository never holds (builds,
/// caches, secrets, editors' files, logs: the channel's log and large files live in its data folder), which its people
/// change freely.
pub const DEFAULT_GITIGNORE: &str = include_str!("templates/gitignore");

/// The first commit's message: an import into a repository holding only it takes its place (see `bring_in_fetched`).
const SEEDED: &str = "chore: start with a .gitignore";

/// Makes a new channel's first commit, by whoever made the channel: its `.gitignore`. (Should it fail, the repository
/// stays empty, as before.)
async fn seed(state: &AppState, channel: &Channel, repo: &FsPath, branch: &str) {
    let Ok(Some(maker)) = crate::auth::user_by_id(&state.db, channel.created_by).await else { return };
    let identity = Identity::of(&maker, &state.public_origin);
    let files = [(".gitignore", DEFAULT_GITIGNORE)];
    if let Err(e) = crate::edits::first_commit(&state.git, repo, branch, &files, SEEDED, &identity).await {
        tracing::warn!("#{}'s repository starts empty: {e:?}", channel.name);
    }
}

/// Whether `commit` is a channel's first commit and nothing else (see `seed`): an import takes its place.
async fn only_seeded(git: &Git, repo: &FsPath, commit: &str) -> bool {
    let Ok(ran) = git.run(repo, &["log", "-1", "--format=%P%x00%s", commit], None, 4096).await else { return false };
    let text = ran.text();
    let (parents, subject) = text.trim_end().split_once('\0').unwrap_or(("x", ""));
    ran.ok && parents.trim().is_empty() && subject == SEEDED
}

/// Notes where every channel's repository is (see `Git::place`), as the workspace opens, before anything looks for one.
pub async fn place_all(db: &crate::db::Db, git: &Git) -> ApiResult<()> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT id FROM channels", ()).await?;
    while let Some(row) = rows.next().await? {
        git.place(row.id(0)?);
    }
    Ok(())
}

/// Makes sure every channel has its repository, at the server's start.
pub async fn establish_all(state: &AppState) -> ApiResult<()> {
    if state.git.available().is_err() {
        return Ok(());
    }
    let ids: Vec<Id> = {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT id FROM channels", ()).await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(row.id(0)?);
        }
        ids
    };
    // One conversation's trouble is told in the log: the others, and the server, go on.
    for id in ids {
        if let Err(e) = establish(state, id).await {
            tracing::error!("Conversation {id} has no repository: {e:?}");
        }
    }
    Ok(())
}

/// Whether an address is one an import may reach: on the internet, never this server, its network or the tailnet.
fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                // Shared addresses (100.64.0.0/10), the tailnet's among them, and the benchmarking range.
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_public(IpAddr::V4(v4)),
            None => {
                let first = v6.segments()[0];
                !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    // Unique local (fc00::/7, the tailnet's among them) and link-local (fe80::/10).
                    || (first & 0xfe00) == 0xfc00
                    || (first & 0xffc0) == 0xfe80)
            }
        },
    }
}

/// The host and port of an address to import from: HTTPS only, without a user or password in it (a token is given
/// apart), nor anything git could read as something else.
fn import_source(raw: &str) -> ApiResult<(String, String, u16)> {
    let refused = || ApiError::BadRequest("Give the repository's HTTPS address (https://github.com/team/project, say).".into());
    let url = raw.trim();
    let rest = url.strip_prefix("https://").ok_or_else(refused)?;
    if url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(refused());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(refused());
    }
    let port = |text: &str| text.parse::<u16>().map_err(|_| refused());
    let (host, port) = match authority.strip_prefix('[') {
        // An IPv6 address, in brackets, perhaps with a port after them.
        Some(inside) => {
            let (host, after) = inside.split_once(']').ok_or_else(refused)?;
            (host, if after.is_empty() { 443 } else { port(after.strip_prefix(':').ok_or_else(refused)?)? })
        }
        None => match authority.split_once(':') {
            Some((host, after)) => (host, port(after)?),
            None => (authority, 443),
        },
    };
    let host = host.to_lowercase();
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')) {
        return Err(refused());
    }
    Ok((url.to_owned(), host, port))
}

/// `POST /api/channels/{id}/repository/import`: brings a project into the channel's repository, once, from its HTTPS
/// address (with a token if it is private, used for this import only and never kept): its main branch (where its
/// `HEAD` points) becomes the repository's main branch, keeping its name (merged with the channel's own files, if it
/// has some, both histories kept), and its other branches and tags come in beside those of the channel. Said in the
/// channel as the branches it moved, by whoever imported it.
pub async fn import(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<ImportRepository>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let (url, host, port) = import_source(&form.url)?;
        let token = form.token.as_deref().map(str::trim).filter(|t| !t.is_empty());
        if token.is_some_and(|t| t.len() > 1024 || !t.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(ApiError::BadRequest("This token cannot be right: paste it again.".into()));
        }
        hosted(&state, id, &me).await?;
        // Where the host is, checked here and pinned for git (so no second answer can send it elsewhere).
        let addresses: Vec<IpAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| ApiError::BadRequest(words("{host} cannot be found.").with("host", &host)))?
            .map(|a| a.ip())
            .collect();
        if addresses.is_empty() || !addresses.iter().all(|a| is_public(*a)) {
            return Err(ApiError::BadRequest(
                words("{host} is not on the internet: Polybius imports only from there.").with("host", host),
            ));
        }
        let pinned = addresses
            .iter()
            .map(|a| match a {
                IpAddr::V6(v6) => format!("[{v6}]"),
                IpAddr::V4(v4) => v4.to_string(),
            })
            .collect::<Vec<_>>()
            .join(",");

        // Nothing else changes the repository meanwhile.
        let lock = state.git.push_lock(id);
        let Ok(_push) = tokio::time::timeout(Duration::from_secs(30), lock.lock()).await else {
            return Err(ApiError::Conflict("Someone is changing this repository: try again in a moment.".into()));
        };
        let (_, repository, repo) = hosted(&state, id, &me).await?;
        crate::folders::flush_drafts(&state, id, &repo).await?;
        let before = state.git.refs(&repo).await?;
        let mut extra = vec![
            ("protocol.allow".to_owned(), "never".to_owned()),
            ("protocol.https.allow".to_owned(), "always".to_owned()),
            ("http.followRedirects".to_owned(), "false".to_owned()),
            ("http.curloptResolve".to_owned(), format!("{host}:{port}:{pinned}")),
            ("http.lowSpeedLimit".to_owned(), "1000".to_owned()),
            ("http.lowSpeedTime".to_owned(), "60".to_owned()),
            ("credential.helper".to_owned(), String::new()),
        ];
        if let Some(token) = token {
            use base64::Engine;
            let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
            extra.push(("http.extraHeader".to_owned(), format!("Authorization: Basic {basic}")));
        }
        // Git, held to the address checked and to HTTPS, with the token (if any) in its environment, never its arguments.
        let reach = |args: &[&str]| {
            let mut command = state.git.command();
            command.env("GIT_CONFIG_COUNT", (SETTINGS.len() + extra.len()).to_string());
            for (index, (key, value)) in extra.iter().enumerate() {
                let at = SETTINGS.len() + index;
                command.env(format!("GIT_CONFIG_KEY_{at}"), key).env(format!("GIT_CONFIG_VALUE_{at}"), value);
            }
            command.arg("--git-dir").arg(&repo).args(args).process_group(0);
            command
        };
        // Its branch shown first (where its HEAD points), then all it has, set apart until it is brought in.
        let head = reach(&["ls-remote", "--symref", &url, "HEAD"]).output();
        let remote_head = match tokio::time::timeout(Duration::from_secs(60), head).await {
            Ok(Ok(output)) => String::from_utf8_lossy(&output.stdout)
                .lines()
                .find_map(|l| l.strip_prefix("ref: refs/heads/").and_then(|r| r.split_once('\t')).map(|(b, _)| b.to_owned())),
            _ => None,
        };
        let child = reach(&[
            "fetch",
            "--quiet",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            &url,
            "+refs/heads/*:refs/import/heads/*",
            "+refs/tags/*:refs/import/tags/*",
        ])
        .spawn()
        .map_err(|e| failed("start git", &e))?;
        let group = child.id();
        let output = match tokio::time::timeout(IMPORT_TIME, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| failed("import a repository", &e))?,
            Err(_) => {
                // Git and the helper it started (`git-remote-https`) stop together.
                if let Some(group) = group.and_then(|g| i32::try_from(g).ok()) {
                    unsafe { libc::killpg(group, libc::SIGKILL) };
                }
                forget_import(&state.git, &repo).await;
                return Err(ApiError::BadRequest("The import took too long: the repository may be too large.".into()));
            }
        };
        if !output.status.success() {
            forget_import(&state.git, &repo).await;
            let said = String::from_utf8_lossy(&output.stderr);
            tracing::info!("An import from {host} failed: {said}");
            // A host answers the same for a repository that does not exist and for one it keeps private.
            let refused = ["could not read Username", "Authentication failed", "terminal prompts disabled", " 403"]
                .iter()
                .any(|sign| said.contains(sign));
            if refused {
                return Err(ApiError::BadRequest(
                    if token.is_some() {
                        "The token was refused, or no repository is at this address."
                    } else {
                        "No repository is at this address, or it is private: a private one needs a token."
                    }
                    .into(),
                ));
            }
            let reason = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("git could not reach it").trim();
            let reason = reason.strip_prefix("fatal: ").unwrap_or(reason);
            return Err(ApiError::BadRequest(words("It could not be imported: {reason}").with("reason", reason)));
        }
        let identity = Identity::of(&me, &state.public_origin);
        bring_in_fetched(&state, id, &repo, &before, remote_head, &url, &identity).await?;
        crate::announce::said_in_channel(&state, &me, id, &repository.name, &repo, &before).await;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// `GET /api/channels/{id}/repository`: the channel's hosted repository: its address, branches and tags.
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<RepositoryView>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, repository, path) = hosted(&state, id, &me).await?;
    let ran = state
        .git
        .run(
            &path,
            &[
                "for-each-ref",
                "--sort=-creatordate",
                "--count=1000",
                "--format=%(refname)%1f%(objectname)%1f%(*objectname)%1f%(creatordate:unix)%1f%(contents:subject)",
                "refs/heads",
                "refs/tags",
            ],
            None,
            8 * 1024 * 1024,
        )
        .await?;
    let (mut branches, mut tags) = (Vec::new(), Vec::new());
    for line in ran.text().lines() {
        let fields: Vec<&str> = line.split('\x1f').collect();
        let [name, object, peeled, time, summary] = fields[..] else { continue };
        let commit = if peeled.is_empty() { object } else { peeled }.to_owned();
        let time = time.parse::<i64>().unwrap_or(0) * 1000;
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            branches.push(GitRef { name: branch.to_owned(), commit, time, summary: summary.to_owned() });
        } else if let Some(tag) = name.strip_prefix("refs/tags/") {
            tags.push(GitRef { name: tag.to_owned(), commit, time, summary: summary.to_owned() });
        }
    }
    let head = state.git.run(&path, &["symbolic-ref", "--quiet", "--short", "HEAD"], None, 1024).await?.text();
    let head = head.trim();
    let default_branch = branches.iter().find(|b| b.name == head).or_else(|| branches.first()).map(|b| b.name.clone());
    let head = (!head.is_empty()).then(|| head.to_owned());
    Ok(Json(RepositoryView { repository, default_branch, head, branches, tags }))
}

#[derive(Deserialize)]
pub struct At {
    rev: Option<String>,
    path: Option<String>,
    #[serde(default)]
    download: bool,
}

/// `GET /api/channels/{id}/repository/tree?rev=&path=`: a folder of the repository at a commit (`rev`: a branch, a
/// tag or a commit, else the default branch), and the latest commit that changed it.
pub async fn tree(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(at): Query<At>,
) -> ApiResult<Json<Tree>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    let commit = state.git.resolve(&repo, at.rev.as_deref().unwrap_or("HEAD")).await?;
    let path = clean_path(at.path.as_deref().unwrap_or_default())?;
    let spec = if path.is_empty() { commit.clone() } else { format!("{commit}:{path}") };
    let listing = state.git.run(&repo, &["ls-tree", "-z", "--long", &spec], None, 16 * 1024 * 1024).await?;
    if !listing.ok {
        return Err(ApiError::NotFound("This folder does not exist.".into()));
    }
    let mut entries: Vec<TreeEntry> = listing
        .text()
        .split('\0')
        .filter_map(|line| {
            let (meta, name) = line.split_once('\t')?;
            let mut meta = meta.split_whitespace();
            let (mode, kind, _object, size) = (meta.next()?, meta.next()?, meta.next()?, meta.next()?);
            let kind = match kind {
                "tree" => TreeEntryKind::Folder,
                "commit" => TreeEntryKind::Submodule,
                _ if mode == "120000" => TreeEntryKind::Link,
                _ => TreeEntryKind::File,
            };
            Some(TreeEntry { name: name.to_owned(), kind, size: size.parse().ok() })
        })
        .collect();
    entries.sort_by_key(|e| (e.kind != TreeEntryKind::Folder, e.name.to_lowercase()));
    let mut args = vec!["log", LOG_FORMAT, "-n", "1", commit.as_str()];
    if !path.is_empty() {
        args.extend(["--", path.as_str()]);
    }
    let last = state.git.run(&repo, &args, None, 64 * 1024).await?;
    let last = parse_commits(&last.text()).into_iter().next();
    let last = match last {
        Some(listed) => Some(crate::contributions::Authors::load(&state).await.name_one(listed)),
        None => None,
    };
    Ok(Json(Tree { commit, path, last, entries }))
}

/// `GET /api/channels/{id}/repository/blob?rev=&path=&download=`: a file of the repository at a commit. Images show
/// as images and text as plain text, under the same sandbox as attachments; anything else downloads, as a file does
/// when asked to (a file, never the whole repository).
pub async fn blob(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(at): Query<At>,
) -> ApiResult<Response> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    let commit = state.git.resolve(&repo, at.rev.as_deref().unwrap_or("HEAD")).await?;
    let path = clean_path(at.path.as_deref().unwrap_or_default())?;
    let not_found = || ApiError::NotFound("This file does not exist.".into());
    if path.is_empty() {
        return Err(not_found());
    }
    let found = state.git.objects_at(&repo, &commit, &[&path]).await?.and_then(|found| found.into_iter().next().flatten());
    let Some(object) = found.filter(|object| object.kind == "blob") else {
        return Err(not_found());
    };
    if object.size > MAX_BLOB {
        return Err(ApiError::BadRequest("This file is too large to show here.".into()));
    }
    let ran = state.git.run(&repo, &["cat-file", "blob", &object.id], None, MAX_BLOB).await?;
    if !ran.ok {
        return Err(not_found());
    }
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let head = &ran.stdout[..ran.stdout.len().min(8000)];
    let text = !head.contains(&0);
    let content_type = match crate::profile::sniff_image(head) {
        Some(image) => image,
        None if text && name.to_lowercase().ends_with(".svg") => "image/svg+xml",
        None if text => "text/plain; charset=utf-8",
        None => "application/octet-stream",
    };
    let mut response = ran.stdout.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_DISPOSITION, crate::files::disposition(!at.download, &name));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(crate::files::SANDBOX));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    Ok(response)
}

#[derive(Deserialize)]
pub struct History {
    rev: Option<String>,
    path: Option<String>,
    skip: Option<usize>,
}

/// `GET /api/channels/{id}/repository/commits?rev=&path=&skip=`: a page of history, newest first (of one path, if
/// given).
pub async fn commits(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(history): Query<History>,
) -> ApiResult<Json<CommitPage>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    let commit = state.git.resolve(&repo, history.rev.as_deref().unwrap_or("HEAD")).await?;
    let path = clean_path(history.path.as_deref().unwrap_or_default())?;
    let skip = format!("--skip={}", history.skip.unwrap_or(0).min(10_000_000));
    let count = (PAGE + 1).to_string();
    let mut args = vec!["log", LOG_FORMAT, skip.as_str(), "-n", count.as_str(), commit.as_str()];
    if !path.is_empty() {
        args.extend(["--", path.as_str()]);
    }
    let ran = state.git.run(&repo, &args, None, 1 << 20).await?;
    let mut listed = parse_commits(&ran.text());
    let more = listed.len() > PAGE;
    listed.truncate(PAGE);
    let commits = crate::contributions::Authors::load(&state).await.name(listed);
    Ok(Json(CommitPage { commits, more }))
}

/// `GET /api/channels/{id}/repository/commits/{rev}`: a commit, its whole message and what it changed (compared with
/// its first parent).
pub async fn commit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((id, rev)): Path<(polybius_protocol::Named, String)>,
) -> ApiResult<Json<CommitDetail>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    let commit = state.git.resolve(&repo, &rev).await?;
    let meta = state
        .git
        .run(&repo, &["show", "-s", "--format=%H%x00%P%x00%an%x00%at%x00%cn%x00%ae%x00%ce%x00%ct%x00%B", &commit], None, 1 << 20)
        .await?
        .text();
    let fields: Vec<&str> = meta.splitn(9, '\0').collect();
    let [_, parents, author, time, committer, author_address, committer_address, committed, message] = fields[..] else {
        return Err(ApiError::Internal);
    };
    let parents: Vec<String> = parents.split_whitespace().map(str::to_owned).collect();
    let message = message.trim_end();
    let (summary, body) = message.split_once('\n').unwrap_or((message, ""));
    let (files, truncated) = state.git.changes(&repo, parents.first().map(String::as_str), &commit).await?;
    // Who wrote and committed it, told as for a list of commits.
    let another = committer != author || !committer_address.eq_ignore_ascii_case(author_address);
    // (A time git did not give, which it always does: as at the epoch for the author, the author's for the committer.)
    let ms = |seconds: &str| seconds.trim().parse::<i64>().ok().and_then(|at| at.checked_mul(1000));
    let time = ms(time).unwrap_or(0);
    let listed = Listed {
        commit: CommitSummary {
            id: commit.clone(),
            summary: String::new(),
            author: author.to_owned(),
            time,
            committer: (!committer.is_empty() && another).then(|| committer.to_owned()),
            author_id: None,
            committer_id: None,
        },
        author_address: author_address.to_owned(),
        committer_address: committer_address.to_owned(),
        committed: ms(committed).unwrap_or(time),
    };
    let named = crate::contributions::Authors::load(&state).await.name_one(listed);
    Ok(Json(CommitDetail {
        id: commit,
        summary: summary.to_owned(),
        body: body.trim().to_owned(),
        author: named.author,
        time: named.time,
        committer: named.committer,
        author_id: named.author_id,
        committer_id: named.committer_id,
        parents,
        files,
        truncated,
    }))
}

#[derive(Deserialize)]
pub struct Branches {
    target: String,
    source: String,
}

/// `GET /api/channels/{id}/repository/compare?target=&source=`: what the branch `source` would bring to `target`.
pub async fn compare(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(branches): Query<Branches>,
) -> ApiResult<Json<Compare>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let (_, _, repo) = hosted(&state, id, &me).await?;
    let target = state.git.branch(&repo, &branches.target).await?;
    let source = state.git.branch(&repo, &branches.source).await?;
    let authors = crate::contributions::Authors::load(&state).await;
    Ok(Json(state.git.compare(&repo, &target, &source, &authors).await?))
}

/// The files `git diff-tree -z --raw --numstat` lists: the raw entries (how each changed) then the counts, in the
/// same order.
fn parse_changes(text: &str) -> Vec<FileChange> {
    let tokens: Vec<&str> = text.split('\0').collect();
    let (mut files, mut counts) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].trim_start_matches('\n');
        if token.is_empty() {
            i += 1;
            continue;
        }
        if let Some(meta) = token.strip_prefix(':') {
            let status = meta.split(' ').nth(4).unwrap_or("M");
            let letter = status.chars().next().unwrap_or('M');
            let kind = match letter {
                'A' => ChangeKind::Added,
                'D' => ChangeKind::Deleted,
                'R' => ChangeKind::Renamed,
                'C' => ChangeKind::Copied,
                'T' => ChangeKind::Retyped,
                _ => ChangeKind::Modified,
            };
            let (path, old_path, used) = if matches!(letter, 'R' | 'C') {
                (tokens.get(i + 2).copied(), tokens.get(i + 1).map(|p| (*p).to_owned()), 3)
            } else {
                (tokens.get(i + 1).copied(), None, 2)
            };
            let Some(path) = path else { break };
            files.push(FileChange { path: path.to_owned(), old_path, kind, additions: None, deletions: None, patch: None });
            i += used;
        } else {
            let mut parts = token.splitn(3, '\t');
            let (added, removed, rest) = (parts.next(), parts.next(), parts.next().unwrap_or_default());
            counts.push((added.and_then(|n| n.parse().ok()), removed.and_then(|n| n.parse().ok())));
            i += if rest.is_empty() { 3 } else { 1 };
        }
    }
    for (file, (added, removed)) in files.iter_mut().zip(counts) {
        file.additions = added;
        file.deletions = removed;
    }
    files
}

/// One file's part of a patch.
enum Patch {
    /// Its hunks, from the first `@@`.
    Hunks(String),
    /// Binary, or no change to the content (a mode, an empty file).
    None,
}

/// Splits a patch (`git diff-tree -p`) into its files, in order.
fn split_patches(text: &str) -> Vec<Patch> {
    let mut patches = Vec::new();
    let mut current: Option<(String, bool, bool)> = None; // hunks, in hunks, binary
    let finish = |current: Option<(String, bool, bool)>, patches: &mut Vec<Patch>| {
        if let Some((hunks, _, binary)) = current {
            patches.push(if binary || hunks.is_empty() { Patch::None } else { Patch::Hunks(hunks) });
        }
    };
    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            finish(current.take(), &mut patches);
            current = Some((String::new(), false, false));
            continue;
        }
        let Some((hunks, in_hunks, binary)) = current.as_mut() else { continue };
        if !*in_hunks {
            if line.starts_with("@@") {
                *in_hunks = true;
            } else {
                if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                    *binary = true;
                }
                continue;
            }
        }
        if hunks.len() <= MAX_FILE_PATCH {
            hunks.push_str(line);
        } else if !hunks.ends_with('\u{0}') {
            // Past the limit: kept just over it, so the file is known to be too long to show.
            hunks.push('\u{0}');
        }
    }
    finish(current, &mut patches);
    patches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::u;

    #[test]
    fn imports_reach_only_the_internet() {
        for public in ["140.82.112.3", "2606:50c0:8000::153"] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.9",
            "172.16.0.1",
            "100.101.102.103",
            "169.254.1.1",
            "0.0.0.0",
            "::1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        assert_eq!(import_source(" https://github.com/team/project.git ").unwrap().1, "github.com");
        assert_eq!(import_source("https://git.example.org:8443/x").unwrap().2, 8443);
        assert_eq!(import_source("https://[2606:50c0:8000::153]/x").unwrap().1, "2606:50c0:8000::153");
        for refused in [
            "http://github.com/x",
            "https://user:secret@github.com/x",
            "ssh://github.com/x",
            "https://",
            "https://exa mple.com/x",
            "https://github.com:x/y",
            "file:///etc",
        ] {
            assert!(import_source(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn revisions_and_paths_never_become_options() {
        assert!(clean_rev("dev").is_ok());
        assert!(clean_rev("v1-alpha.0").is_ok());
        assert!(clean_rev("feature/new-thing").is_ok());
        assert!(clean_rev("--output=/tmp/x").is_err());
        assert!(clean_rev("dev..main").is_err());
        assert!(clean_rev("HEAD@{1}").is_err());
        assert!(clean_rev("a b").is_err());
        assert!(clean_path("src/main.rs").unwrap() == "src/main.rs");
        assert!(clean_path("/src/").unwrap() == "src");
        assert!(clean_path("src/../../etc").is_err());
        assert!(clean_path("a\nb").is_err());
    }

    #[test]
    fn changes_and_patches_line_up() {
        let listing = ":100644 100644 aaa bbb M\0src/a.rs\0:000000 100644 000 ccc A\0new file.txt\0\
                       :100644 100644 ddd eee R087\0old.rs\0moved.rs\0\
                       3\t1\tsrc/a.rs\0-\t-\tnew file.txt\0\
                       2\t2\t\0old.rs\0moved.rs\0";
        let files = parse_changes(listing);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!((files[0].additions, files[0].deletions), (Some(3), Some(1)));
        assert_eq!(files[1].kind, ChangeKind::Added);
        assert_eq!(files[1].additions, None);
        assert_eq!(files[2].kind, ChangeKind::Renamed);
        assert_eq!(files[2].old_path.as_deref(), Some("old.rs"));
        assert_eq!(files[2].path, "moved.rs");
        assert_eq!((files[2].additions, files[2].deletions), (Some(2), Some(2)));

        let patch = "diff --git a/src/a.rs b/src/a.rs\nindex aaa..bbb 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                     @@ -1,2 +1,4 @@\n-old\n+new\n+more\n+lines\n ctx\n\
                     diff --git a/new file.txt b/new file.txt\nnew file mode 100644\nBinary files /dev/null and b/new file.txt differ\n\
                     diff --git a/old.rs b/moved.rs\nsimilarity index 87%\nrename from old.rs\nrename to moved.rs\n@@ -1 +1 @@\n-a\n+b\n";
        let patches = split_patches(patch);
        assert_eq!(patches.len(), 3);
        assert!(matches!(&patches[0], Patch::Hunks(h) if h.starts_with("@@ -1,2 +1,4 @@") && h.ends_with(" ctx\n")));
        assert!(matches!(patches[1], Patch::None));
        assert!(matches!(&patches[2], Patch::Hunks(h) if h == "@@ -1 +1 @@\n-a\n+b\n"));
    }

    #[test]
    fn commits_are_read_back() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let c = "c".repeat(40);
        let text = format!(
            "{a}\x1fAda Lovelace\x1f1700000000\x1fAda Lovelace\x1fada@host\x1fada@host\x1f1700000000\x1fFirst: the engine\x1e\n\
             {b}\x1fAda Lovelace\x1f1700000060\x1fClaude\x1fada@host\x1fclaude@host\x1f1700000090\x1fSecond: the notes\x1e\n\
             {c}\x1fAda Lovelace\x1f1700000120\x1fAda Lovelace\x1fada@host\x1f1+adal@users.noreply.github.com\x1f1700000120\x1fThird\x1e"
        );
        let listed = parse_commits(&text);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[1].author_address, "ada@host");
        assert_eq!(listed[1].committer_address, "claude@host");
        assert_eq!(listed[1].committed, 1_700_000_090_000);
        let commits: Vec<CommitSummary> = listed.into_iter().map(|l| l.commit).collect();
        assert_eq!(commits[0].author, "Ada Lovelace");
        assert_eq!(commits[0].time, 1_700_000_000_000);
        assert_eq!(commits[0].summary, "First: the engine");
        // Its committer only when not its author (another name, or another address).
        assert_eq!(commits[0].committer, None);
        assert_eq!(commits[1].committer.as_deref(), Some("Claude"));
        assert_eq!(commits[2].committer.as_deref(), Some("Ada Lovelace"));
    }

    fn someone(github: Option<(&str, i64)>) -> User {
        User {
            id: u(7),
            username: "ada".into(),
            display_name: "Ada <Lovelace>".into(),
            role: polybius_protocol::Role::Member,
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: github.map(|(login, _)| login.to_owned()),
            github_id: github.map(|(_, id)| id),
            bio: String::new(),
            removed: false,
        }
    }

    #[test]
    fn a_linked_github_account_gives_the_commits_its_address() {
        let plain = Identity::of(&someone(None), "https://host.example:3500");
        assert_eq!(plain, Identity { name: "Ada Lovelace".into(), address: "ada@host.example".into() });
        let linked = Identity::of(&someone(Some(("AdaL", 1_234_567))), "https://host.example:3500");
        assert_eq!(linked.name, "Ada Lovelace");
        assert_eq!(linked.address, "1234567+AdaL@users.noreply.github.com");
        // A login without its number (or the other way round) is no link.
        let mut half = someone(Some(("AdaL", 1)));
        half.github_id = None;
        assert_eq!(Identity::of(&half, "https://host.example").address, "ada@host.example");
    }

    /// Git, in a repository of a test's own, with nothing of the machine's own settings and the environment given.
    fn git_in(dir: &FsPath, args: &[&str], env: &[(String, String)]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn the_agent_commits_as_whoever_asked_with_itself_as_the_committer() {
        let dir = std::env::temp_dir().join(format!("polybius-authors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let agent = Identity { name: "Claude".into(), address: "claude@host.example".into() };
        let ada = Identity::of(&someone(Some(("AdaL", 1_234_567))), "https://host.example");
        let who = |commit: &str| git_in(&dir, &["log", "-1", "--format=%an <%ae> / %cn <%ce>", commit], &[]);
        git_in(&dir, &["init", "--quiet", "--initial-branch=dev"], &[]);
        // In a copy with no author set (the agent's own work), git takes the agent for both, and never asks who it is.
        git_in(&dir, &["commit", "--quiet", "--allow-empty", "-m", "own"], &agent.committing());
        assert_eq!(who("HEAD"), "Claude <claude@host.example> / Claude <claude@host.example>");
        // With the asker set as the copy's author, git takes them as the author, the agent still the committer.
        git_in(&dir, &["config", "author.name", &ada.name], &[]);
        git_in(&dir, &["config", "author.email", &ada.address], &[]);
        git_in(&dir, &["commit", "--quiet", "--allow-empty", "-m", "asked"], &agent.committing());
        assert_eq!(who("HEAD"), "Ada Lovelace <1234567+AdaL@users.noreply.github.com> / Claude <claude@host.example>");
        // What it commits on its own initiative, in its own name.
        let own = format!("--author={} <{}>", agent.name, agent.address);
        git_in(&dir, &["commit", "--quiet", "--allow-empty", "-m", "mine", &own], &agent.committing());
        assert_eq!(who("HEAD"), "Claude <claude@host.example> / Claude <claude@host.example>");
        // What Polybius commits for it names the asker and the agent whatever the copy says.
        git_in(&dir, &["config", "author.name", "Someone Else"], &[]);
        git_in(&dir, &["commit", "--quiet", "--allow-empty", "-m", "left"], &agent.making(&ada));
        assert_eq!(who("HEAD"), "Ada Lovelace <1234567+AdaL@users.noreply.github.com> / Claude <claude@host.example>");
        // And the notices read both.
        let listed = git_in(&dir, &["log", LOG_FORMAT, "-n", "2"], &[]);
        let commits = parse_commits(&listed);
        assert_eq!(commits[0].commit.committer.as_deref(), Some("Claude"));
        assert_eq!(commits[1].commit.committer, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A fresh workspace in a folder of its own, with its admin, Ada.
    async fn workspace(name: &str) -> (AppState, User) {
        let data = std::env::temp_dir().join(format!("polybius-branches-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES (?1, 'ada', 'Ada', 'head', 0, 1)",
                [u(1)],
            )
            .await
            .unwrap();
        let ada = crate::auth::user_by_id(&state.db, u(1)).await.unwrap().unwrap();
        (state, ada)
    }

    /// A channel, its repository made.
    async fn channel(state: &AppState, name: &str) -> Id {
        let conn = state.db.conn().await;
        let made = "INSERT INTO channels (id, kind, name, created_by, created_at) VALUES (?1, 'channel', ?2, ?3, 0)";
        conn.execute(made, (crate::ids::new(), name, u(1))).await.unwrap();
        let mut rows = conn.query("SELECT id FROM channels WHERE name = ?1", [name]).await.unwrap();
        let id = rows.next().await.unwrap().unwrap().id(0).unwrap();
        drop(rows);
        drop(conn);
        establish(state, id).await.unwrap();
        id
    }

    /// A project's repository elsewhere, on `main` (with a file per branch), its other branches beside it.
    fn project(name: &str, branches: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("polybius-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let me = Identity { name: "Bo".into(), address: "bo@host.example".into() }.env();
        git_in(&dir, &["init", "--quiet", "--initial-branch=main"], &[]);
        std::fs::write(dir.join("README.md"), "# Project\n").unwrap();
        git_in(&dir, &["add", "README.md"], &[]);
        git_in(&dir, &["commit", "--quiet", "-m", "first"], &me);
        for branch in branches {
            git_in(&dir, &["checkout", "--quiet", "-b", branch, "main"], &[]);
            std::fs::write(dir.join(format!("{branch}.txt")), branch).unwrap();
            git_in(&dir, &["add", "--all"], &[]);
            git_in(&dir, &["commit", "--quiet", "-m", branch], &me);
        }
        git_in(&dir, &["checkout", "--quiet", "main"], &[]);
        dir
    }

    /// Where a bare repository's `HEAD` points, and its branches.
    fn head_and_branches(repo: &FsPath) -> (String, Vec<String>) {
        let head = git_in(repo, &["symbolic-ref", "--short", "HEAD"], &[]);
        let branches = git_in(repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"], &[]);
        (head, branches.lines().map(str::to_owned).collect())
    }

    #[tokio::test]
    async fn a_new_workspace_starts_its_repositories_on_dev_until_a_head_chooses_another() {
        let (state, _) = workspace("new").await;
        assert_eq!(default_branch(&state.db).await, "dev");
        let id = channel(&state, "design").await;
        // (Its first commit, the default .gitignore, on dev.)
        assert_eq!(head_and_branches(&state.git.path_of(id)), ("dev".to_owned(), vec!["dev".to_owned()]));
        // The admin chooses another for the repositories to come; those made keep theirs.
        crate::db::set_setting(&state.db, DEFAULT_BRANCH, Some("trunk")).await.unwrap();
        let next = channel(&state, "engine").await;
        assert_eq!(head_and_branches(&state.git.path_of(next)).0, "trunk");
        assert_eq!(head_and_branches(&state.git.path_of(id)).0, "dev");
        assert_eq!(crate::space::space(&state.db).await.unwrap().default_branch, "trunk");
        std::fs::remove_dir_all(state.layout.root()).unwrap();
    }

    #[tokio::test]
    async fn what_a_branch_holds_is_looked_up_at_once() {
        let (state, _) = workspace("objects").await;
        let repo = state.git.path_of(channel(&state, "site").await);
        // A new channel's repository holds its `.gitignore` on its main branch.
        assert_eq!(state.git.missing_on(&repo, "HEAD", &[".gitignore", "missing.md"]).await, ["missing.md"]);
        let found = state.git.objects_at(&repo, "HEAD", &[".gitignore", "missing.md"]).await.unwrap().unwrap();
        assert_eq!(found[0].as_ref().map(|object| object.kind.as_str()), Some("blob"));
        assert_eq!(found[1], None);
        // A branch with no commit yet tells nothing missing.
        assert_eq!(state.git.objects_at(&repo, "nothing-yet", &["missing.md"]).await.unwrap(), None);
        assert!(state.git.missing_on(&repo, "nothing-yet", &["missing.md"]).await.is_empty());
        std::fs::remove_dir_all(state.layout.root()).unwrap();
    }

    #[tokio::test]
    async fn an_import_keeps_the_projects_own_main_branch() {
        let (state, ada) = workspace("import").await;
        let one = project("one", &["feature"]);
        // Into an empty repository (on dev, this workspace's default): the project's main stays main, HEAD with it.
        let empty = channel(&state, "empty").await;
        import_local(&state, empty, &one, &ada).await.unwrap();
        let repo = state.git.path_of(empty);
        assert_eq!(head_and_branches(&repo), ("main".to_owned(), vec!["feature".to_owned(), "main".to_owned()]));
        // Brought in again: nothing moves.
        import_local(&state, empty, &one, &ada).await.unwrap();
        assert_eq!(head_and_branches(&repo).0, "main");

        // Into a channel with notes on its main branch, dev: the project's main takes them in, with a merge, and is
        // the main branch from then on; dev, all in it, goes.
        let notes = channel(&state, "notes").await;
        let repo = state.git.path_of(notes);
        let tree = state.layout.root().join("notes-tree");
        std::fs::create_dir_all(&tree).unwrap();
        let me = Identity { name: "Ada".into(), address: "ada@host.example".into() }.env();
        git_in(&tree, &["init", "--quiet", "--initial-branch=dev"], &[]);
        std::fs::write(tree.join("Notes.md"), "notes").unwrap();
        git_in(&tree, &["add", "Notes.md"], &[]);
        git_in(&tree, &["commit", "--quiet", "-m", "notes"], &me);
        // (In place of its first commit, the default .gitignore.)
        git_in(&tree, &["push", "--quiet", "--force", &repo.to_string_lossy(), "dev"], &[]);
        import_local(&state, notes, &one, &ada).await.unwrap();
        assert_eq!(head_and_branches(&repo), ("main".to_owned(), vec!["feature".to_owned(), "main".to_owned()]));
        let files = git_in(&repo, &["ls-tree", "--name-only", "main"], &[]);
        assert_eq!(files.lines().collect::<Vec<_>>(), ["Notes.md", "README.md"]);
        assert_eq!(git_in(&repo, &["rev-list", "--count", "--merges", "main"], &[]), "1");

        // A project with a dev branch of its own beside main: dev follows it, the notes being in main.
        let both = project("both", &["dev"]);
        let other = channel(&state, "other").await;
        let repo = state.git.path_of(other);
        git_in(&tree, &["push", "--quiet", "--force", &repo.to_string_lossy(), "dev"], &[]);
        import_local(&state, other, &both, &ada).await.unwrap();
        assert_eq!(head_and_branches(&repo), ("main".to_owned(), vec!["dev".to_owned(), "main".to_owned()]));
        assert_eq!(git_in(&repo, &["show", "dev:dev.txt"], &[]), "dev");

        // A bundle says its main branch by its HEAD.
        let bundle = std::env::temp_dir().join(format!("polybius-project-{}.bundle", std::process::id()));
        git_in(&one, &["bundle", "create", "--quiet", &bundle.to_string_lossy(), "--all"], &[]);
        let bundled = channel(&state, "bundled").await;
        import_local(&state, bundled, &bundle, &ada).await.unwrap();
        assert_eq!(head_and_branches(&state.git.path_of(bundled)).0, "main");
        for dir in [state.layout.root(), &one, &both] {
            std::fs::remove_dir_all(dir).unwrap();
        }
        std::fs::remove_file(bundle).unwrap();
    }

    #[test]
    fn a_bundles_main_branch_is_the_one_at_its_head() {
        let listed = "aaa refs/heads/feature\nbbb refs/heads/trunk\nbbb refs/tags/v1\nbbb HEAD\n";
        assert_eq!(bundle_head(listed).as_deref(), Some("trunk"));
        let both = "bbb refs/heads/next\nbbb refs/heads/main\nbbb HEAD\n";
        assert_eq!(bundle_head(both).as_deref(), Some("main"));
        let three = "bbb refs/heads/main\nbbb refs/heads/dev\nbbb HEAD\n";
        assert_eq!(bundle_head(three).as_deref(), Some("dev"));
        assert_eq!(bundle_head("aaa refs/heads/main\n"), None);
    }
}
