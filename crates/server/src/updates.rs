//! Polybius's updates. Polybius updates from one of two places, as an admin chooses (`update_mode`):
//!
//! - **Its releases** (the default for a new installation whose build carries the release key): the signed releases
//!   of the project's repository on GitHub (`update_releases`, the project's own unless the admin chooses another). It
//!   downloads the archive built for its machine, checks its signature, and installs it: nothing is built on the server
//!   (see `releases`).
//! - **Developer mode**: a git source, as a project follows a dependency under Phased Versioning, built on the server.
//!   The source is any git address (`https://`, `ssh://`, `git://`, `file://`, `user@host:path`) or a folder on the
//!   server (`update_source`; `POLYBIUS_UPDATE_SOURCE` gives it at the first start, in developer mode). An installation
//!   from before the choice whose source is not the project's own repository stays in developer mode; one that
//!   followed the project's own repository moves to its releases. A build that carries no release key begins (or
//!   stays) in developer mode, as it could install no release (see `establish`).
//!
//! What it follows is a version (`v1`, `v2`…: fixes and features, never a breaking change: in developer mode the
//! version branch, from its releases the newest release tagged in that version), a tag (`v1-alameda.0`: one version,
//! kept), and in developer mode `dev` (for those who develop Polybius) or any other branch of the source. Unless someone
//! chooses, it follows the version the running build came from, else `v1`.
//!
//! Polybius never installs an update by itself, in either mode: it checks what it follows and shows what is new, and an
//! update starts only when asked (see "Who updates"). Otherwise whatever reached what is followed would go live with no
//! one having looked at it: in developer mode, an agent's work brought into the branch followed as its turn ends.
//!
//! A check is cheap: in developer mode `git ls-remote` of the source, every minute for a folder on the server and every
//! 2 minutes for a remote host (see `LOCAL_EVERY`); from releases, one request for the list of releases, every hour.
//! Also when the Updates card opens and when asked. It compares the commit of what is followed with the one the
//! running build came from; only when they differ does it fetch that commit into the build folder, to list the new
//! commits. It also tells when a newer version is out: a newer version branch than the one followed ("Polybius v2 is
//! out", never moved to by itself: a new version may need care), or newer tags than the one followed. Those who may
//! update see a quiet mark while there is something.
//!
//! An update is the machinery of `deploy`, fed with the source and the commit followed; what it says of how it goes
//! shows in the Updates card, never in a conversation (no message speaks for whoever started it). When Polybius cannot replace its own files (installed by a package manager: its binary's folder is not its
//! user's to change), or `POLYBIUS_UPDATES=notify` says so, it only says that an update is out, and how to get it.
//!
//! Who updates, the only way an update starts: people only from a terminal on the server (`polybius update apply`,
//! `polybius rollback`: no button in the app, 2026-11-22); an agent an admin lets (`may_update`), only when someone
//! with a terminal on the server asks it (`agent_tools::update`). Only an admin changes the source, and decides which
//! agents may (see `access`).

use polybius_protocol::words::words;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::{Path as UrlPath, State},
};
use polybius_protocol::{
    EditUpdates, Event, Id, Powers, RunningVersion, UpdateCommit, UpdateGrant, UpdateMode, UpdateState, Updates,
    User,
    access::{self, Act, Standing},
};
use tokio::process::Command;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{now, set_setting, setting},
    deploy::{self, Origin, Target, named, short},
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
};

/// Developer mode's source unless the admin chooses another: the project's public repository.
pub const DEFAULT_SOURCE: &str = "https://github.com/KosekaLabs/polybius";
/// The repository whose releases Polybius installs unless the admin chooses another: the project's own, on GitHub.
pub const DEFAULT_RELEASES: &str = "https://github.com/KosekaLabs/polybius";
/// The version branch followed when nothing says which.
const FIRST_VERSION: u32 = 1;
/// How often what is followed is checked, by where it comes from, so that what is new shows soon after it is out (in
/// developer mode each new commit is an update); a check is one `git ls-remote`, which only lists the source's branches
/// and tags. A folder on the server (or a `file://` address) is read on its disk: every minute costs nothing. A remote
/// host is asked over the network: every 2 minutes (720 small requests a day, as often as continuous integration
/// commonly polls a repository, and never more often), so no host is hammered and a commit shows within minutes.
/// Releases come from GitHub's API, which lets an address without a token ask 60 times an hour, shared with whatever
/// else on the machine asks: every hour. A check when the Updates card opens comes at most once a minute (`FRESH`).
const LOCAL_EVERY: Duration = Duration::from_secs(60);
const REMOTE_EVERY: Duration = Duration::from_secs(2 * 60);
const RELEASES_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long after the start the first check comes.
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// A check this recent (in milliseconds) is not made again when the Updates card opens.
const FRESH: i64 = 60_000;
/// How long the source may take to say what it has.
const LOOK_TIME: Duration = Duration::from_secs(60);
/// How long fetching what is followed into the build folder may take, to list its commits.
const FETCH_TIME: Duration = Duration::from_secs(10 * 60);
/// How many new commits are listed (the newest), and how many tags are offered to follow.
const LISTED: usize = 30;
const TAGS_OFFERED: usize = 30;
/// How many branches besides `dev` and the version branches are offered to follow.
const BRANCHES_OFFERED: usize = 30;

/// The settings: where Polybius updates from (`releases` or `developer`), the repository whose releases it installs,
/// developer mode's source, and what is followed.
const MODE: &str = "update_mode";
const RELEASES: &str = "update_releases";
const SOURCE: &str = "update_source";
const FOLLOWS: &str = "update_follows";
/// The settings of before, when updates could be installed by themselves: whether they were (`on`, set from a
/// terminal), and how often the source was checked. Read no more, and dropped as the server starts (see `establish`).
const RETIRED: [&str; 2] = ["update_automatic", "update_every"];

/// What is followed in the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Follow {
    /// A version branch, `vN`.
    Version(u32),
    /// A tag, `vN-phase.i`.
    Tag { generation: u32, phase: String, revision: u32 },
    /// Another branch: `dev`, or any other of the source's.
    Branch(String),
}

/// A number as Phased Versioning writes it: digits, without a leading zero.
fn number(text: &str) -> Option<u32> {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    plain.then(|| text.parse().ok()).flatten()
}

/// Whether a name can be a branch's, kept to plain characters: letters, digits, `-`, `_` and `.`, in parts joined by
/// `/`, as git allows them.
fn plain_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with(['-', '.', '/'])
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("/.")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

impl Follow {
    /// What a name follows: `vN` a version branch, `vN-phase.i` a tag, any other branch's name that branch. None if it
    /// can be neither.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim();
        if let Some(rest) = name.strip_prefix('v') {
            if let Some(generation) = number(rest).filter(|n| *n >= 1) {
                return Some(Self::Version(generation));
            }
            if let Some((generation, version)) = rest.split_once('-')
                && let Some((phase, revision)) = version.split_once('.')
                && let (Some(generation), Some(revision)) = (number(generation), number(revision))
                && generation >= 1
                && !phase.is_empty()
                && phase.bytes().all(|b| b.is_ascii_lowercase())
            {
                return Some(Self::Tag { generation, phase: phase.to_owned(), revision });
            }
        }
        plain_branch(name).then(|| Self::Branch(name.to_owned()))
    }

    /// Its name: `v1`, `v1-alameda.0`, `dev`.
    pub fn name(&self) -> String {
        match self {
            Self::Version(generation) => format!("v{generation}"),
            Self::Tag { generation, phase, revision } => format!("v{generation}-{phase}.{revision}"),
            Self::Branch(name) => name.clone(),
        }
    }

    /// Its reference in the source: `refs/heads/v1`, `refs/tags/v1-alameda.0`.
    pub fn reference(&self) -> String {
        match self {
            Self::Tag { .. } => format!("refs/tags/{}", self.name()),
            _ => format!("refs/heads/{}", self.name()),
        }
    }

    /// It in words: "branch v1", "tag v1-alameda.0".
    fn described(&self) -> String {
        match self {
            Self::Tag { .. } => format!("tag {}", self.name()),
            _ => format!("branch {}", self.name()),
        }
    }

    /// How tags are ordered: by generation, then by phase (by its first letter, as phases follow the alphabet; the loop
    /// back to `a` after `z` is not told apart), then by revision.
    pub(crate) fn order(&self) -> (u32, u8, String, u32) {
        match self {
            Self::Tag { generation, phase, revision } => {
                (*generation, phase.bytes().next().unwrap_or_default(), phase.clone(), *revision)
            }
            Self::Version(generation) => (*generation, 0, String::new(), 0),
            Self::Branch(_) => (0, 0, String::new(), 0),
        }
    }
}

/// A source as given, checked: a git address (`https://`, `http://`, `ssh://`, `git://`, `file://`, or `user@host:path`
/// as scp writes it) or a folder on the server (a full path). Else why not.
pub fn checked_source(given: &str) -> Result<String, String> {
    let source = given.trim();
    let wrong =
        || "A source is a git address (https://…, ssh://…, git@host:path) or a folder on the server (/path).".to_owned();
    if source.is_empty()
        || source.starts_with('-')
        || source.contains("::")
        || source.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(wrong());
    }
    let schemes = ["https://", "http://", "ssh://", "git://", "file://"];
    if source.starts_with('/') || schemes.iter().any(|s| source.len() > s.len() && source.starts_with(s)) {
        return Ok(source.to_owned());
    }
    if let Some((host, path)) = source.split_once(':')
        && !host.is_empty()
        && !host.contains('/')
        && !path.is_empty()
        && !path.starts_with("//")
    {
        return Ok(source.to_owned());
    }
    Err(wrong())
}

/// A repository whose releases Polybius installs, as given, checked: its address on GitHub (or on a server of GitHub's
/// own, as a company hosts one), `https://host/owner/name`, without `.git` or a trailing `/`; plain `http://` only on
/// the loopback. Else why not.
pub fn checked_repository(given: &str) -> Result<String, String> {
    let wrong = || "A repository's releases are at its address on GitHub: https://github.com/owner/name.".to_owned();
    let given = given.trim().trim_end_matches('/');
    let given = given.strip_suffix(".git").unwrap_or(given);
    let (scheme, rest) = given.split_once("://").ok_or_else(wrong)?;
    let parts: Vec<&str> = rest.split('/').collect();
    let [host, owner, name] = parts.as_slice() else { return Err(wrong()) };
    let plain = |part: &str| {
        !part.is_empty() && !part.starts_with('.') && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let host_name = host.rsplit_once(':').map_or(*host, |(name, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) && !port.is_empty() { name } else { "" }
    });
    let loopback = matches!(host_name, "localhost" | "127.0.0.1" | "[::1]");
    let host_ok = !host_name.is_empty() && host_name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.[]:".contains(&b));
    if !host_ok || !plain(owner) || !plain(name) || !(scheme == "https" || (scheme == "http" && loopback)) {
        return Err(wrong());
    }
    Ok(given.to_owned())
}

/// What git needs to reach a source, besides `Git::command`'s clean environment: only the usual transports (never one
/// that runs a command), never a question (ssh's included), and the server's ssh agent, proxies and certificates.
pub fn remote_env(command: &mut Command) {
    command.env("GIT_ALLOW_PROTOCOL", "https:http:ssh:git:file");
    for kept in [
        "USER",
        "SSH_AUTH_SOCK",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "all_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "GIT_SSL_CAINFO",
    ] {
        if let Some(value) = std::env::var_os(kept) {
            command.env(kept, value);
        }
    }
    let ssh = std::env::var("GIT_SSH_COMMAND").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "ssh".into());
    command.env("GIT_SSH_COMMAND", format!("{ssh} -o BatchMode=yes"));
}

/// The first line of what git said when it failed, without its "fatal: ".
fn git_said(stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    let line = said.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.strip_prefix("fatal: ").or_else(|| line.strip_prefix("error: ")).unwrap_or(line);
    line.trim_end_matches('.').chars().take(300).collect()
}

/// The branches and tags `git ls-remote` listed, by full name, with the commit each leads to (a tag's, peeled).
fn refs_in(listed: &str) -> BTreeMap<String, String> {
    let mut refs = BTreeMap::new();
    let mut peeled = Vec::new();
    for line in listed.lines() {
        let Some((id, name)) = line.split_once('\t') else { continue };
        if !crate::repos::is_object_id(id) {
            continue;
        }
        match name.strip_suffix("^{}") {
            Some(tag) => peeled.push((tag.to_owned(), id.to_owned())),
            None => {
                refs.insert(name.to_owned(), id.to_owned());
            }
        }
    }
    refs.extend(peeled);
    refs
}

/// The source's branches and tags, by full name, and the commit each leads to. Else why not.
pub(crate) async fn look(state: &AppState, source: &str) -> Result<BTreeMap<String, String>, String> {
    state.git.available().map_err(|e| e.to_string().trim_end_matches('.').to_owned())?;
    let mut command = state.git.command();
    command.args(["ls-remote", "--heads", "--tags", "--", source]);
    remote_env(&mut command);
    let output = match tokio::time::timeout(LOOK_TIME, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("git could not run ({e})")),
        Err(_) => return Err(format!("it did not answer within {} seconds", LOOK_TIME.as_secs())),
    };
    if !output.status.success() {
        let said = git_said(&output.stderr);
        return Err(if said.is_empty() { "git could not reach it".into() } else { said });
    }
    Ok(refs_in(&String::from_utf8_lossy(&output.stdout)))
}

/// Where Polybius updates from: as chosen, else as set the first time (see `establish`).
pub async fn mode(state: &AppState) -> ApiResult<UpdateMode> {
    if let Some(mode) = setting(&state.accounts, MODE).await?.and_then(|m| mode_named(&m)) {
        return Ok(mode);
    }
    establish(state).await?;
    Ok(setting(&state.accounts, MODE).await?.and_then(|m| mode_named(&m)).unwrap_or_default())
}

/// The mode a setting names.
fn mode_named(name: &str) -> Option<UpdateMode> {
    match name {
        "releases" => Some(UpdateMode::Releases),
        "developer" => Some(UpdateMode::Developer),
        _ => None,
    }
}

/// How the setting names a mode.
fn mode_name(mode: UpdateMode) -> &'static str {
    match mode {
        UpdateMode::Releases => "releases",
        UpdateMode::Developer => "developer",
    }
}

/// The repository whose releases Polybius installs: as chosen, else the project's own.
pub async fn releases(state: &AppState) -> ApiResult<String> {
    Ok(setting(&state.accounts, RELEASES).await?.filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_RELEASES.to_owned()))
}

/// Developer mode's source: as chosen (or given at the first start, see `establish`), else the project's own
/// repository.
pub async fn source(state: &AppState) -> ApiResult<String> {
    if let Some(source) = setting(&state.accounts, SOURCE).await?.filter(|s| !s.is_empty()) {
        return Ok(source);
    }
    establish(state).await?;
    Ok(setting(&state.accounts, SOURCE).await?.filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_SOURCE.to_owned()))
}

/// What is followed unless someone chooses: the version the running build came from, else `v1`.
fn default_follow() -> Follow {
    match deploy::FOLLOWED.and_then(Follow::parse) {
        Some(Follow::Version(generation) | Follow::Tag { generation, .. }) => Follow::Version(generation),
        _ => Follow::Version(FIRST_VERSION),
    }
}

/// What is followed: as chosen, else the default (from releases, a branch chosen in developer mode is not followed:
/// the default is).
pub async fn follows(state: &AppState) -> ApiResult<Follow> {
    let chosen = setting(&state.accounts, FOLLOWS).await?.and_then(|f| Follow::parse(&f));
    let releases = mode(state).await? == UpdateMode::Releases;
    Ok(chosen.filter(|f| !releases || !matches!(f, Follow::Branch(_))).unwrap_or_else(default_follow))
}

/// Sets where Polybius updates from the first time, kept from then on. `POLYBIUS_UPDATE_SOURCE`, given at the first
/// start, is developer mode's source, and the mode. Else an installation from before the choice keeps developer mode
/// when its source is not the project's own repository (a folder on the server, say), and moves to the releases when
/// it is; a new one installs the releases. Only a build that carries a key to check releases with installs them,
/// though (see `releases::keys`): one that carries none keeps developer mode (on the project's own repository, unless
/// another source was set), since it could install no release. The settings of before that are read no more
/// (`RETIRED`) go.
pub async fn establish(state: &AppState) -> ApiResult<()> {
    establish_with(state, !crate::releases::keys().is_empty()).await
}

/// `establish`, `keys` saying whether this build carries a key to check releases with.
async fn establish_with(state: &AppState, keys: bool) -> ApiResult<()> {
    let had_source = setting(&state.accounts, SOURCE).await?.filter(|s| !s.is_empty());
    let mut given = None;
    if had_source.is_none()
        && let Some(env) = std::env::var("POLYBIUS_UPDATE_SOURCE").ok().filter(|s| !s.trim().is_empty())
    {
        match checked_source(&env) {
            Ok(source) => {
                set_setting(&state.accounts, SOURCE, Some(&source)).await?;
                given = Some(source);
            }
            Err(why) => tracing::warn!("POLYBIUS_UPDATE_SOURCE is not taken: {why}"),
        }
    }
    if setting(&state.accounts, MODE).await?.and_then(|m| mode_named(&m)).is_none() {
        let own = |source: &str| source.trim_end_matches('/').trim_end_matches(".git") == DEFAULT_SOURCE;
        let developer = !keys || given.is_some() || had_source.is_some_and(|source| !own(&source));
        let mode = if developer { UpdateMode::Developer } else { UpdateMode::Releases };
        set_setting(&state.accounts, MODE, Some(mode_name(mode))).await?;
    }
    for retired in RETIRED {
        if setting(&state.accounts, retired).await?.is_some() {
            set_setting(&state.accounts, retired, None).await?;
        }
    }
    Ok(())
}

/// Whether Polybius can replace its own files with `access`: it is the server's user's to change.
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: access only reads the path it is given, a valid C string.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// Why updates are managed outside Polybius here, with how to get them, if they are: `POLYBIUS_UPDATES=notify`, or the
/// folder of its binary (or of its web client) is not its user's to change, as when a package manager installed it.
pub fn managed(layout: &Layout) -> Option<String> {
    if std::env::var("POLYBIUS_UPDATES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("notify")) {
        return Some(
            "Updates are managed outside Polybius here (POLYBIUS_UPDATES=notify): update it the way it was installed.".into(),
        );
    }
    let exe = layout.program()?;
    let mut folders = vec![exe.parent()?.to_path_buf()];
    let web = deploy::web(layout);
    if web.exists()
        && let Some(parent) = web.parent()
    {
        folders.push(parent.to_path_buf());
    }
    folders.into_iter().find(|folder| !writable(folder)).map(|folder| {
        format!(
            "Polybius cannot replace its own files here ({} is not its user's to change): update it the way it was \
             installed, with its package manager.",
            folder.display()
        )
    })
}

/// What the last check found.
#[derive(Clone, Default)]
struct Checked {
    /// When it was made.
    at: i64,
    /// What it checked: where from (the releases of a repository, or developer mode's source), and what was followed
    /// there; and the commit of the version running then.
    mode: UpdateMode,
    source: String,
    follows: String,
    running: Option<String>,
    /// Why it failed, if it did.
    problem: Option<String>,
    /// The commit of what is followed (described once fetched), the new commits (the newest first) and how many there
    /// are in all, the newer versions, and what can be followed.
    target: Option<UpdateCommit>,
    commits: Vec<UpdateCommit>,
    count: Option<i64>,
    newer: Vec<String>,
    choices: Vec<String>,
    /// The running version's commit is not in the history of what is followed (it was rewritten, say), or what is
    /// followed is older than the running version: then no commits are listed. From releases, the release is older
    /// than the version running (see `older_than_build` when that version is no release).
    outside_history: bool,
    going_back: bool,
    /// From releases: the tag of the release to install (`target` is then its commit, when the release names it, its
    /// name and when it was published), and the tag of the release running, if it is one.
    release: Option<String>,
    running_tag: Option<String>,
}

impl Checked {
    /// Whether what is followed has another commit than the one the running version was built from (from releases:
    /// another release than the one running, or, the version running being no release, another commit): an update.
    /// From releases, a release older than a version running that is no release (a developer build) is no update, but
    /// going back, unless its very tag is followed, chosen so (see `older_than_build`).
    fn update(&self) -> bool {
        if let Some(release) = &self.release {
            return match (&self.running_tag, &self.target, &self.running) {
                (Some(running), _, _) => running != release,
                (None, Some(target), Some(running)) => {
                    let other = target.id.is_empty() || !target.id.eq_ignore_ascii_case(running);
                    other && (!self.going_back || matches!(Follow::parse(&self.follows), Some(Follow::Tag { .. })))
                }
                _ => false,
            };
        }
        match (&self.target, &self.running) {
            (Some(target), Some(running)) => !target.id.eq_ignore_ascii_case(running),
            _ => false,
        }
    }

    /// Whether there is something for those who may update: an update, or a newer version.
    fn something(&self) -> bool {
        self.update() || !self.newer.is_empty()
    }
}

/// The last check, and whether one is under way (or about to start). Checks take turns.
static LAST: Mutex<Option<Checked>> = Mutex::new(None);
static UNDER_WAY: AtomicBool = AtomicBool::new(false);
static CHECKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn last() -> Option<Checked> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The last check, if it checked what is followed now, where it is followed.
fn last_of(place: &Place) -> Option<Checked> {
    last().filter(|c| c.mode == place.mode && c.source == place.source && c.follows == place.follow.name())
}

/// Where updates come from now: the mode, the place (the repository whose releases are installed, or developer
/// mode's source), and what is followed there.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    pub mode: UpdateMode,
    pub source: String,
    pub follow: Follow,
}

/// Where updates come from now (see `Place`).
pub(crate) async fn place(state: &AppState) -> ApiResult<Place> {
    let mode = mode(state).await?;
    let source = match mode {
        UpdateMode::Releases => releases(state).await?,
        UpdateMode::Developer => source(state).await?,
    };
    Ok(Place { mode, source, follow: follows(state).await? })
}

/// Whether a check is under way.
fn checking() -> bool {
    UNDER_WAY.load(Ordering::Relaxed) || CHECKING.try_lock().is_err()
}

/// Whether `user` sees the mark that something is out: they may update, and there is.
pub fn mark_for(user: &User) -> bool {
    may_update(user) && last().is_some_and(|c| c.something())
}

/// Tells those who may update, in every workspace, that an update or a rollback started (`Event::UpdateUnderWay`): the
/// Updates card open in their Server view follows it, whoever started it (an agent included).
pub async fn tell_under_way(state: &AppState) {
    tell_who_may_update(state, &Event::UpdateUnderWay).await;
}

/// Sends `event` to those who may update, in every workspace.
async fn tell_who_may_update(state: &AppState, event: &Event) {
    for workspace in state.install().all() {
        match crate::auth::all_users(&workspace.db).await {
            Ok(users) => {
                let told: Vec<Id> = users.iter().filter(|u| may_update(u)).map(|u| u.id).collect();
                workspace.live.send(Some(told), event.clone());
            }
            Err(e) => tracing::warn!("Could not tell who may update: {e}"),
        }
    }
}

/// Checks the source now (after a check under way, if any): what is followed and its commit, the newer versions, and,
/// when there is an update, the new commits. Those who may update are told when there comes to be something for them,
/// or no longer.
pub async fn check(state: &AppState) {
    check_of(state, deploy::COMMIT, deploy::FOLLOWED).await;
}

/// `check`, the version running built from `running` for `followed` (what it followed, if known).
async fn check_of(state: &AppState, running: Option<&str>, followed: Option<&str>) {
    let turn = CHECKING.lock().await;
    let checked = checked_with(state, running, followed).await;
    let before = last().is_some_and(|c| c.something());
    let now_something = checked.something();
    if let Some(problem) = &checked.problem {
        tracing::info!("Checked for updates: {problem}");
    }
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(checked);
    drop(turn);
    if before != now_something {
        tell_who_may_update(state, &Event::UpdateAvailable { available: now_something }).await;
    }
}

/// Starts a check in the background, unless one is under way.
pub fn check_soon(state: &AppState) {
    if UNDER_WAY.swap(true, Ordering::Relaxed) {
        return;
    }
    /// Says the check is over once it is, even when it never ends (its runtime stopped under it).
    struct Over;
    impl Drop for Over {
        fn drop(&mut self) {
            UNDER_WAY.store(false, Ordering::Relaxed);
        }
    }
    let state = state.clone();
    tokio::spawn(async move {
        let _over = Over;
        check(&state).await;
    });
}

/// At the start: sets the source the first time, then checks it a minute later, and then as often as where it comes
/// from calls for (see `LOCAL_EVERY`), each time a round of its own (see `round`).
pub async fn start(state: &AppState) {
    if let Err(e) = establish(state).await {
        tracing::warn!("Could not set where Polybius updates from: {e}");
    }
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            round(&state, deploy::COMMIT, deploy::FOLLOWED).await;
            // (Where it comes from may change meanwhile: how long to wait counts from the last check, looked at again
            // every minute.)
            let since = std::time::Instant::now();
            loop {
                tokio::time::sleep(LOCAL_EVERY).await;
                let every = place(&state).await.map_or(REMOTE_EVERY, |place| every(&place));
                if since.elapsed() >= every {
                    break;
                }
            }
        }
    });
}

/// One round of the checks Polybius makes as long as it runs (see `start`), the version running built from `running`
/// for `followed`: it checks what is followed, and that is all. It never starts an update: one starts only when asked
/// (see the module's docs).
async fn round(state: &AppState, running: Option<&str>, followed: Option<&str>) {
    check_of(state, running, followed).await;
}

/// How often what is followed at `place` is checked (see `LOCAL_EVERY`).
pub(crate) fn every(place: &Place) -> Duration {
    match place.mode {
        UpdateMode::Releases => RELEASES_EVERY,
        UpdateMode::Developer if on_this_server(&place.source) => LOCAL_EVERY,
        UpdateMode::Developer => REMOTE_EVERY,
    }
}

/// Whether a source is read on the server's own disk: a folder, or a `file://` address.
fn on_this_server(source: &str) -> bool {
    source.starts_with('/') || source.starts_with("file://")
}

/// How often, in words: "every minute", "every 2 minutes".
fn every_said(every: Duration) -> String {
    match every.as_secs() / 60 {
        0 | 1 => "every minute".to_owned(),
        minutes => format!("every {minutes} minutes"),
    }
}

/// The tag of the release running (what the build followed, when it is a tag), if it is one.
fn release_running(followed: Option<&str>) -> Option<Follow> {
    followed.and_then(Follow::parse).filter(|f| matches!(f, Follow::Tag { .. }))
}

/// Makes a check (see `check`), the version running built from `running` for `followed` (what it followed, if known).
async fn checked_with(state: &AppState, running: Option<&str>, followed: Option<&str>) -> Checked {
    let at = now();
    let running = running.map(str::to_owned);
    let Ok(Place { mode, source, follow }) = place(state).await else {
        return Checked { at, running, problem: Some("Its settings could not be read".into()), ..Checked::default() };
    };
    let mut checked = Checked { at, mode, source: source.clone(), follows: follow.name(), running, ..Checked::default() };
    if mode == UpdateMode::Releases {
        let built_at = deploy::built_at(&state.layout);
        checked_releases(state, &mut checked, &follow, release_running(followed), built_at).await;
        return checked;
    }
    let refs = match look(state, &source).await {
        Ok(refs) => refs,
        Err(why) => {
            checked.problem = Some(format!("The source could not be reached: {why}"));
            checked.choices = vec![follow.name()];
            return checked;
        }
    };
    let named_in = |prefix: &str| -> Vec<Follow> {
        refs.keys().filter_map(|r| r.strip_prefix(prefix)).filter_map(Follow::parse).collect::<Vec<_>>()
    };
    let mut versions: Vec<u32> =
        named_in("refs/heads/").into_iter().filter_map(|f| if let Follow::Version(n) = f { Some(n) } else { None }).collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    let mut tags: Vec<Follow> = named_in("refs/tags/").into_iter().filter(|f| matches!(f, Follow::Tag { .. })).collect();
    tags.sort_by_key(|t| std::cmp::Reverse(t.order()));
    checked.newer = match &follow {
        Follow::Version(followed) => versions.iter().filter(|v| *v > followed).map(|v| format!("v{v}")).collect(),
        Follow::Tag { .. } => tags.iter().filter(|t| t.order() > follow.order()).take(LISTED).map(Follow::name).collect(),
        Follow::Branch(_) => Vec::new(),
    };
    // (Every branch of the source may be followed: `dev` first, then the others but the version branches, by name.)
    let mut choices = Vec::new();
    if refs.contains_key("refs/heads/dev") {
        choices.push("dev".to_owned());
    }
    let others = named_in("refs/heads/").into_iter().filter_map(|f| match f {
        Follow::Branch(name) if name != "dev" => Some(name),
        _ => None,
    });
    choices.extend(others.take(BRANCHES_OFFERED));
    choices.extend(versions.iter().map(|v| format!("v{v}")));
    choices.extend(tags.iter().take(TAGS_OFFERED).map(Follow::name));
    if !choices.contains(&follow.name()) {
        choices.insert(0, follow.name());
    }
    checked.choices = choices;
    let Some(target) = refs.get(&follow.reference()).cloned() else {
        checked.problem = Some(format!("The source has no {}", follow.described()));
        return checked;
    };
    checked.target = Some(UpdateCommit { id: target, summary: String::new(), author: String::new(), at: None });
    list(state, &source, &follow, &mut checked).await;
    checked
}

/// Checks the releases of the repository `checked.source`: the release to install for what is followed, the newer
/// versions (or the newer tags, following one), and what can be followed (the versions released, and the tags);
/// `running` is the release running, if it is one, else `checked.running` the commit running, built at `built_at`.
async fn checked_releases(
    state: &AppState,
    checked: &mut Checked,
    follow: &Follow,
    running: Option<Follow>,
    built_at: Option<i64>,
) {
    checked.choices = vec![follow.name()];
    let listed = match crate::releases::api_of(&checked.source) {
        Ok(api) => crate::releases::list(&api).await,
        Err(why) => Err(why),
    };
    let releases = match listed {
        Ok(releases) => releases,
        Err(why) => {
            checked.problem = Some(format!("The releases could not be read: {why}"));
            return;
        }
    };
    let tags: Vec<Follow> = releases.iter().map(crate::releases::Release::follow).collect();
    let mut versions: Vec<u32> =
        tags.iter().filter_map(|t| if let Follow::Tag { generation, .. } = t { Some(*generation) } else { None }).collect();
    versions.dedup();
    checked.newer = match follow {
        Follow::Version(followed) => versions.iter().filter(|v| *v > followed).map(|v| format!("v{v}")).collect(),
        Follow::Tag { .. } => tags.iter().filter(|t| t.order() > follow.order()).take(LISTED).map(Follow::name).collect(),
        Follow::Branch(_) => Vec::new(),
    };
    let mut choices: Vec<String> = versions.iter().map(|v| format!("v{v}")).collect();
    choices.extend(tags.iter().take(TAGS_OFFERED).map(Follow::name));
    if !choices.contains(&follow.name()) {
        choices.insert(0, follow.name());
    }
    checked.choices = choices;
    let Some(release) = crate::releases::newest(&releases, follow) else {
        checked.problem = Some(format!("The repository has no release of {}", follow.name()));
        return;
    };
    checked.release = Some(release.tag.clone());
    checked.target = Some(UpdateCommit {
        id: release.commit.clone().unwrap_or_default(),
        summary: release.name.clone(),
        author: String::new(),
        at: release.published_at,
    });
    if let Some(running) = running {
        checked.going_back = release.follow().order() < running.order();
        checked.running_tag = Some(running.name());
    } else if let Some(commit) = checked.running.clone()
        && release.commit.as_deref().is_none_or(|c| !c.eq_ignore_ascii_case(&commit))
    {
        checked.going_back = older_than_build(state, release, &commit, built_at).await;
    }
}

/// Whether `release` is older than the version running when that version is no release (a developer build, from a
/// branch), built from the commit `running` at `built_at`: installing it would go back. Its commit an ancestor of the
/// running one, as the build folder knows them (it holds every commit before the running one when that one was built
/// there): older; any other, it is not (newer, or on another line). When the build folder does not know the running
/// commit, or the release names no commit: older if it was published before the running version was built.
async fn older_than_build(state: &AppState, release: &crate::releases::Release, running: &str, built_at: Option<i64>) -> bool {
    let published_before = || release.published_at.zip(built_at).is_some_and(|(published, built)| published < built);
    let Ok(build) = deploy::usable_build_folder(&state.layout) else { return published_before() };
    let repo = build.join(".git");
    if !repo.is_dir() {
        return published_before();
    }
    let _folder = deploy::FOLDER.lock().await;
    let git = |args: Vec<String>| {
        let repo = repo.clone();
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            state.git.run(&repo, &args, None, 1024).await.is_ok_and(|r| r.ok)
        }
    };
    let has = |id: &str| git(vec!["cat-file".into(), "-e".into(), format!("{id}^{{commit}}")]);
    let (Some(commit), true) = (release.commit.as_deref(), has(running).await) else { return published_before() };
    has(commit).await && git(vec!["merge-base".into(), "--is-ancestor".into(), commit.into(), running.into()]).await
}

/// Fills in what the build folder can say of an update: what its commit is (fetched there first when there is an
/// update, or when the running version's commit is not known, unless updates are managed outside Polybius), and the new
/// commits since the running version.
async fn list(state: &AppState, source: &str, follow: &Follow, checked: &mut Checked) {
    let Some(target) = checked.target.as_ref().map(|t| t.id.clone()) else { return };
    let Ok(build) = deploy::usable_build_folder(&state.layout) else { return };
    let repo = build.join(".git");
    let _folder = deploy::FOLDER.lock().await;
    let has = |id: String| {
        let repo = repo.clone();
        async move {
            let object = format!("{id}^{{commit}}");
            repo.is_dir() && state.git.run(&repo, &["cat-file", "-e", &object], None, 64).await.is_ok_and(|r| r.ok)
        }
    };
    // (Where Polybius does not install its own updates, it fetches nothing: it only says what is out.)
    let wanted = (checked.update() || checked.running.is_none()) && managed(&state.layout).is_none();
    if wanted && !has(target.clone()).await {
        if let Err(e) = deploy::prepare_build_folder(state, &build, None).await {
            tracing::info!("The new commits cannot be listed: {e}");
            return;
        }
        let spec = format!("+{}:{}", follow.reference(), deploy::fetched_as(&follow.name()));
        let mut fetch = state.git.command();
        fetch.arg("-C").arg(&build).args(["fetch", "--quiet", "--no-tags", "--force", source, &spec]);
        remote_env(&mut fetch);
        match tokio::time::timeout(FETCH_TIME, fetch.output()).await {
            Ok(Ok(output)) if output.status.success() => {}
            Ok(Ok(output)) => {
                tracing::info!("The new commits cannot be listed: {}", git_said(&output.stderr));
                return;
            }
            Ok(Err(e)) => {
                tracing::info!("The new commits cannot be listed: git could not run ({e})");
                return;
            }
            Err(_) => {
                tracing::info!("The new commits cannot be listed: fetching them took too long");
                return;
            }
        }
    }
    if !has(target.clone()).await {
        return;
    }
    let format = "--format=%H%x1f%s%x1f%an%x1f%ct";
    let read = |args: Vec<String>| {
        let repo = repo.clone();
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            state.git.run(&repo, &args, None, 256 * 1024).await.ok().filter(|r| r.ok).map(|r| r.text())
        }
    };
    if let Some(text) = read(vec!["log".into(), "-1".into(), format.into(), "--end-of-options".into(), target.clone()]).await
        && let Some(described) = commits_in(&text).pop()
    {
        checked.target = Some(described);
    }
    let Some(running) = checked.running.clone().filter(|r| !r.eq_ignore_ascii_case(&target)) else { return };
    // A running commit the source never had, or no longer has (its history rewritten, or force-pushed): nothing to
    // list, and an update installs what is followed. Listing `running..target` then would list all its history.
    let in_history = |ancestor: String, descendant: String| {
        let repo = repo.clone();
        async move {
            let ran = state.git.run(&repo, &["merge-base", "--is-ancestor", &ancestor, &descendant], None, 1024).await;
            ran.is_ok_and(|r| r.ok)
        }
    };
    if !has(running.clone()).await {
        checked.outside_history = true;
        return;
    }
    if !in_history(running.clone(), target.clone()).await {
        if in_history(target.clone(), running.clone()).await {
            checked.going_back = true;
        } else {
            checked.outside_history = true;
        }
        return;
    }
    let range = format!("{running}..{target}");
    let listed = format!("-{LISTED}");
    if let Some(text) = read(vec!["log".into(), listed, format.into(), "--end-of-options".into(), range.clone()]).await {
        checked.commits = commits_in(&text);
    }
    if let Some(text) = read(vec!["rev-list".into(), "--count".into(), "--end-of-options".into(), range]).await {
        checked.count = text.trim().parse().ok();
    }
}

/// The commits `git log --format=%H%x1f%s%x1f%an%x1f%ct` printed.
fn commits_in(text: &str) -> Vec<UpdateCommit> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\u{1f}');
            let id = parts.next()?.trim();
            crate::repos::is_object_id(id).then(|| UpdateCommit {
                id: id.to_owned(),
                summary: parts.next().unwrap_or_default().to_owned(),
                author: parts.next().unwrap_or_default().to_owned(),
                at: parts.next().and_then(|t| t.trim().parse::<i64>().ok()).map(|seconds| seconds * 1000),
            })
        })
        .collect()
}

/// The updates, as those who may update see them.
pub async fn overview(state: &AppState) -> ApiResult<Updates> {
    let place = place(state).await?;
    let follow = place.follow.clone();
    let checked = last_of(&place);
    let managed = managed(&state.layout);
    let can_roll_back = managed.is_none() && deploy::can_roll_back(&state.layout);
    let checked_ref = checked.as_ref();
    Ok(Updates {
        mode: place.mode,
        releases: releases(state).await?,
        release: checked_ref.and_then(|c| c.release.clone()),
        follows: follow.name(),
        running: RunningVersion {
            commit: deploy::COMMIT.map(str::to_owned),
            follows: deploy::FOLLOWED.map(str::to_owned),
            built_at: deploy::built_at(&state.layout),
        },
        target: checked_ref.and_then(|c| c.target.clone()),
        available: checked_ref.is_some_and(Checked::update),
        commits: checked_ref.map(|c| c.commits.clone()).unwrap_or_default(),
        count: checked_ref.and_then(|c| c.count),
        outside_history: checked_ref.is_some_and(|c| c.update() && c.outside_history),
        going_back: checked_ref.is_some_and(|c| c.update() && c.going_back),
        newer: checked_ref.map(|c| c.newer.clone()).unwrap_or_default(),
        choices: checked_ref.map_or_else(|| vec![follow.name()], |c| c.choices.clone()),
        checked_at: checked_ref.map(|c| c.at),
        checking: checking(),
        check_problem: checked_ref.and_then(|c| c.problem.clone()),
        state: deploy::phase(),
        notice: deploy::last_notice(&state.layout),
        previous: if can_roll_back { deploy::previous(&state.layout) } else { None },
        can_roll_back,
        problem: if managed.is_some() { None } else { deploy::cannot_start(state, place.mode).await },
        managed,
        source: source(state).await?,
        every_minutes: u32::try_from(every(&place).as_secs() / 60).unwrap_or(u32::MAX).max(1),
    })
}

/// Changes, each if given: where Polybius updates from, the repository whose releases it installs, developer mode's
/// source (an address left empty: the project's own; for these three `who`, if given, must be an admin), what is
/// followed (empty: the default; from releases, a version or a tag).
pub async fn choose(state: &AppState, who: Option<&User>, form: &EditUpdates) -> ApiResult<()> {
    if (form.mode.is_some() || form.releases.is_some() || form.source.is_some())
        && let Some(who) = who
    {
        crate::access::require_of(&state.db, who, Act::ChangeUpdateSource).await?;
    }
    // (Where it updates from is settled first, from the settings as they were: a source given alone changes no mode.)
    establish(state).await?;
    // Everything given is checked first, and only then written: a change refused changes nothing, not even the rest.
    let repository = match form.releases.as_deref().map(str::trim) {
        Some("") => Some(DEFAULT_RELEASES.to_owned()),
        Some(given) => Some(checked_repository(given).map_err(|e| ApiError::BadRequest(e.into()))?),
        None => None,
    };
    let source = match form.source.as_deref().map(str::trim) {
        Some("") => Some(DEFAULT_SOURCE.to_owned()),
        Some(given) => Some(checked_source(given).map_err(|e| ApiError::BadRequest(e.into()))?),
        None => None,
    };
    // (Some(None): the default followed.)
    let follows = match form.follows.as_deref().map(str::trim) {
        Some("") => Some(None),
        Some(given) => Some(Some(Follow::parse(given).ok_or_else(|| {
            ApiError::BadRequest(
                format!("{given} is neither a version branch (v1), dev, another branch, nor a tag (v1-alameda.0).").into(),
            )
        })?)),
        None => None,
    };
    // (What may be followed is the mode's as it will be: the one given, else the one there is.)
    let mode_then = match form.mode {
        Some(mode) => mode,
        None => mode(state).await?,
    };
    if let Some(Some(follow @ Follow::Branch(_))) = &follows
        && mode_then == UpdateMode::Releases
    {
        return Err(ApiError::BadRequest(
            format!(
                "Polybius installs releases: it follows a version (v1) or a tag (v1-alameda.0), not {}. A branch is \
                 followed in developer mode.",
                follow.name()
            )
            .into(),
        ));
    }
    if let Some(repository) = &repository {
        set_setting(&state.accounts, RELEASES, Some(repository)).await?;
    }
    if let Some(source) = &source {
        set_setting(&state.accounts, SOURCE, Some(source)).await?;
    }
    if let Some(mode) = form.mode {
        set_setting(&state.accounts, MODE, Some(mode_name(mode))).await?;
    }
    if let Some(follows) = &follows {
        set_setting(&state.accounts, FOLLOWS, follows.as_ref().map(Follow::name).as_deref()).await?;
    }
    Ok(())
}

/// Starts an update to what is followed, by `who` (for `asker`, when the agent updates, from its session at `from`,
/// woken there if it fails): asks the source for its commit now, then builds it in the background. Answers the commit.
/// Who may update is checked before.
pub async fn apply(
    state: &AppState,
    who: &User,
    asker: Option<&User>,
    from: Option<crate::jobs::Seat>,
) -> ApiResult<String> {
    if let Some(why) = managed(&state.layout) {
        return Err(ApiError::BadRequest(why.into()));
    }
    let Place { mode, source, follow } = place(state).await?;
    let target = match mode {
        UpdateMode::Releases => {
            let built_at = deploy::built_at(&state.layout);
            let running = Running { commit: deploy::COMMIT, followed: deploy::FOLLOWED, built_at };
            release_target(state, &source, &follow, &running).await?
        }
        UpdateMode::Developer => {
            let refs = look(state, &source)
                .await
                .map_err(|why| ApiError::BadRequest(words("The source could not be reached: {why}.").with("why", why)))?;
            let commit = refs
                .get(&follow.reference())
                .cloned()
                .ok_or_else(|| ApiError::BadRequest(format!("The source has no {}.", follow.described()).into()))?;
            if deploy::COMMIT.is_some_and(|running| running.eq_ignore_ascii_case(&commit)) {
                return Err(ApiError::BadRequest(
                    words("Polybius runs {version} already: there is nothing to update.")
                        .with("version", named(Some(&follow.name()), &commit)),
                ));
            }
            if asker.is_some() {
                require_pre_live_log(state, &source, &commit).await?;
            }
            let origin = Origin::Source { source, reference: follow.reference() };
            Target { origin, followed: follow.name(), commit }
        }
    };
    let text = format!(
        "Started an update to {}{}.",
        named(Some(&target.followed), &target.commit),
        asker.map(|a| format!(", for {}", a.display_name)).unwrap_or_default()
    );
    // (Written once it started: one refused, an update under way already say, started nothing.)
    let started = deploy::start(state, who, asker, target, from).await?;
    let entry = crate::logbook::Entry::new(crate::logbook::kind::SERVER, &who.display_name, text);
    crate::logbook::write_workspace(state, entry).await;
    Ok(started)
}

/// The version running, as an update from releases compares a release with it: the commit it was built from, what it
/// followed (a tag, when it is a release), and when it was built, each if known.
struct Running<'a> {
    commit: Option<&'a str>,
    followed: Option<&'a str>,
    built_at: Option<i64>,
}

/// What an update from the releases of `repository` installs, for what is followed: its newest release (asked now),
/// named by its commit when the release names one, else by its tag. Unless it runs already, or it is older than the
/// version `running` when that is no release (see `older_than_build`) and was not chosen by its tag: an update never
/// goes back to it unasked (following its tag asks it).
async fn release_target(state: &AppState, repository: &str, follow: &Follow, running: &Running<'_>) -> ApiResult<Target> {
    let api = crate::releases::api_of(repository).map_err(|e| ApiError::BadRequest(e.into()))?;
    let releases = crate::releases::list(&api)
        .await
        .map_err(|why| ApiError::BadRequest(words("The releases could not be read: {why}.").with("why", why)))?;
    let release = crate::releases::newest(&releases, follow)
        .cloned()
        .ok_or_else(|| ApiError::BadRequest(format!("The repository has no release of {}.", follow.name()).into()))?;
    let tag_running = release_running(running.followed);
    let runs_it = match &tag_running {
        Some(running) => running.name() == release.tag,
        None => release.commit.as_deref().is_some_and(|c| running.commit.is_some_and(|r| r.eq_ignore_ascii_case(c))),
    };
    if runs_it {
        return Err(ApiError::BadRequest(
            words("Polybius runs {version} already: there is nothing to update.").with("version", &release.tag),
        ));
    }
    if tag_running.is_none()
        && !matches!(follow, Follow::Tag { .. })
        && let Some(commit) = running.commit
        && older_than_build(state, &release, commit, running.built_at).await
    {
        return Err(ApiError::BadRequest(
            words(
                "Polybius runs a build newer than {release}, the newest release of {version}: installing it would go \
                 back. To go back to it all the same, follow its tag (`polybius update follow {release}`), then update.",
            )
            .with("release", &release.tag)
            .with("version", follow.name()),
        ));
    }
    let commit = release.commit.clone().unwrap_or_else(|| release.tag.clone());
    Ok(Target { followed: release.tag.clone(), commit, origin: Origin::Release(release) })
}

/// The pre-live steps the update runs itself, so a channel's log need not record them: it starts the new version on
/// copies of every workspace's data from the backup it has just made, and stops before anything is replaced if that
/// fails (see `deploy`, its migration rehearsal).
const RUN_BY_THE_UPDATE: &[&str] = &["Migration rehearsal"];

/// The steps an update waits for, as Polybius's default rules name them ("Before a change goes live" in
/// `conduct/default.md`): each numbered step but the last, which comes after going live, and but those it runs itself
/// (`RUN_BY_THE_UPDATE`). One list, so a step added to the rules is one the update waits for.
fn pre_live_steps() -> Vec<String> {
    let section = crate::conduct::DEFAULT.split("## Before a change goes live").nth(1).unwrap_or_default();
    let section = section.split("\n## ").next().unwrap_or_default();
    let mut names: Vec<String> = section
        .lines()
        .filter_map(|line| {
            let (number, rest) = line.split_once(". **")?;
            number.trim().parse::<u32>().ok()?;
            Some(rest.split_once(":**")?.0.trim().to_owned())
        })
        .collect();
    names.pop();
    names.retain(|name| !RUN_BY_THE_UPDATE.contains(&name.as_str()));
    names
}

/// The workspace and live channel whose bare repository `source` points to, if any (local developer-mode sources,
/// plain paths or `file://` addresses, across every served workspace of the installation).
async fn channel_for_source(state: &AppState, source: &str) -> Option<(AppState, polybius_protocol::Channel)> {
    let trimmed = source.trim();
    let local = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))
        .unwrap_or(trimmed);
    let source_path = Path::new(local);
    if !source_path.is_dir() {
        return None;
    }
    let want = std::fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
    let mut workspaces = state.install().all();
    if state.install().by_id(state.workspace.id).is_none() {
        workspaces.push(state.clone());
    }
    for workspace in workspaces {
        let Ok(channels) = crate::chat::all_channels(&workspace.db).await else { continue };
        for channel in channels {
            if channel.kind != polybius_protocol::ChannelKind::Channel {
                continue;
            }
            let repo = workspace.git.path_of(channel.id);
            let have = std::fs::canonicalize(&repo).unwrap_or(repo);
            if have == want {
                return Some((workspace, channel));
            }
        }
    }
    None
}

/// Whether `text` cites any full lowercase commit hash in `hashes` by a hex token of at least 7 characters.
fn entry_cites_any(text: &str, hashes: &[String]) -> bool {
    let mut token = String::new();
    let check = |tok: &str| -> bool {
        if !(7..=40).contains(&tok.len()) || !tok.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        }
        let lower = tok.to_ascii_lowercase();
        hashes.iter().any(|h| h.starts_with(&lower))
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            token.push(ch);
        } else if !token.is_empty() {
            if check(&token) {
                return true;
            }
            token.clear();
        }
    }
    !token.is_empty() && check(&token)
}

/// The steps of `steps` an entry's text records as passed on one of the commits `hashes`: each on a line of its own,
/// `<step>: passed on <commit>` (the step as the rules name it, any case; a list's dash and bold marks aside). A line
/// saying anything else of a step (failed, pending, mentioned in passing) records nothing.
fn passed_in_entry<'a>(text: &str, steps: &'a [String], hashes: &[String]) -> Vec<&'a str> {
    let mut passed = Vec::new();
    for line in text.lines() {
        let line = line.replace(['*', '`'], "");
        let line = line.trim().trim_start_matches(['-', '\u{2022}']).trim().to_lowercase();
        for step in steps {
            let Some(rest) = line.strip_prefix(&step.to_lowercase()).and_then(|rest| rest.strip_prefix(": passed on ")) else {
                continue;
            };
            let cited = rest.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
            if entry_cites_any(cited, hashes) && !passed.contains(&step.as_str()) {
                passed.push(step.as_str());
            }
        }
    }
    passed
}

/// Which pre-live steps are still missing from `entries` for any of the commit hashes in `hashes`.
fn missing_pre_live_steps(entries: &[crate::logbook::Entry], hashes: &[String]) -> Vec<String> {
    let steps = pre_live_steps();
    let passed: Vec<&str> = entries.iter().flat_map(|e| passed_in_entry(&e.text, &steps, hashes)).collect();
    steps.iter().filter(|step| !passed.contains(&step.as_str())).cloned().collect()
}

/// Refuses an agent's update in developer mode when `source` is a live channel's repository and that channel's log
/// lacks a `note` recording each pre-live step as passed (`pre_live_steps`, `passed_in_entry`) on `commit` (or the
/// agent's pre-signing copy commit that became `commit`). People who update decide for themselves, from their
/// terminal: the rules it checks are the agents'.
async fn require_pre_live_log(state: &AppState, source: &str, commit: &str) -> ApiResult<()> {
    let Some((owner, channel)) = channel_for_source(state, source).await else {
        return Ok(());
    };
    let mut hashes = vec![commit.to_ascii_lowercase()];
    if let Some(original) = crate::work::signed::came_from(&owner, channel.id, commit).await {
        let lower = original.to_ascii_lowercase();
        if !hashes.contains(&lower) {
            hashes.push(lower);
        }
    }
    let now = crate::db::now();
    let kinds = [crate::logbook::kind::NOTE.to_owned()];
    let span = crate::logbook::Span {
        from: now.saturating_sub(30 * 24 * 60 * 60 * 1000),
        to: now.saturating_add(60 * 1000),
        kinds: &kinds,
        last: 500,
    };
    let entries = crate::logbook::read(&owner, &crate::logbook::Book::Channel(channel.clone()), &span, |_| true).await;
    let missing = missing_pre_live_steps(&entries, &hashes);
    if !missing.is_empty() {
        return Err(ApiError::BadRequest(
            words(
                "Update to {commit} refused: #{channel}'s log does not record these pre-live steps as passed on this \
                 commit: {missing}. Run them on this commit and record each in #{channel}'s log with `log`, on a line of \
                 its own: `<step>: passed on {commit}`.",
            )
            .with("commit", short(commit))
            .with("channel", &channel.name)
            .with("missing", missing.join(", ")),
        ));
    }
    Ok(())
}

/// The updates asked for once a turn ends (`update` with `after_turn`), by the agent's seat: the agent, and whom it
/// asked for. Its commits come in when its turn ends; the update then starts from them, so an agent updates to its own
/// fresh work without a second session waiting for it to land.
static AFTER_TURN: LazyLock<Mutex<HashMap<crate::jobs::Seat, (User, User)>>> = LazyLock::new(Mutex::default);

/// Asks for an update once the turn at `seat` ends and its changes are in.
pub fn after_turn(seat: crate::jobs::Seat, agent: User, asker: User) {
    AFTER_TURN.lock().unwrap_or_else(PoisonError::into_inner).insert(seat, (agent, asker));
}

/// Whether an update waits for the turn at `seat` to end.
pub fn after_turn_pending(seat: crate::jobs::Seat) -> bool {
    AFTER_TURN.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&seat)
}

/// The update asked for once the turn at `seat` ends, if any (taken: it starts once).
pub fn take_after_turn(seat: crate::jobs::Seat) -> Option<(User, User)> {
    AFTER_TURN.lock().unwrap_or_else(PoisonError::into_inner).remove(&seat)
}

/// Starts the update asked for once the turn at `seat` ended (its changes now in), unless the turn failed or was
/// stopped: then it is dropped. When it does not start, the session is woken to hear why (`wake_seat`), which this
/// answers too.
pub async fn start_after_turn(state: &AppState, seat: crate::jobs::Seat, failed: bool) -> Option<String> {
    let (agent, asker) = take_after_turn(seat)?;
    let said = if failed {
        "The update you asked for once your turn ended did not start: the turn failed or was stopped. Call `update` \
         again if it is still wanted."
            .to_owned()
    } else {
        match apply(state, &agent, Some(&asker), Some(seat)).await {
            Ok(commit) => {
                tracing::info!("The agent updates Polybius to {commit} once its turn ended, for {}", asker.username);
                return None;
            }
            Err(problem) => {
                tracing::warn!("The update the agent asked for once its turn ended could not start: {problem}");
                format!("The update you asked for once your turn ended could not start: {problem}")
            }
        }
    };
    wake_seat(state, agent, asker, seat, format!("A note from Polybius: {said}"));
    Some(said)
}

/// Wakes the agent `agent`'s session at `seat` (for `asker`) to tell it `said` of an update it asked for, which it
/// ended its turn waiting for: into its turn, else waking it, else in a session that starts there. (Spawned, its future
/// boxed: it reaches the sessions, which reach the updates.)
pub(crate) fn wake_seat(state: &AppState, agent: User, asker: User, seat: crate::jobs::Seat, said: String) {
    let state = state.clone();
    let task: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(async move {
        let (channel_id, thread) = seat.place;
        let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, channel_id).await else { return };
        match crate::agent_tools::wake(&state, &agent, &asker, &channel, thread, said, "note").await {
            Ok(how) => tracing::info!("{} is told of its update: {how}", agent.username),
            Err(why) => tracing::warn!("{} could not be told of its update: {why}", agent.username),
        }
    });
    tokio::spawn(task);
}

/// The updates in words, for the command line.
pub async fn described(state: &AppState) -> ApiResult<String> {
    let u = overview(state).await?;
    let about = |c: &polybius_protocol::UpdateCommit| {
        let mut said = short(&c.id);
        if !c.summary.is_empty() {
            said.push_str(&format!(" {}", c.summary));
        }
        match (c.author.is_empty(), c.at) {
            (false, Some(at)) => said.push_str(&format!(" ({}, {})", c.author, crate::db::utc(at).get(..10).unwrap_or(""))),
            (false, None) => said.push_str(&format!(" ({})", c.author)),
            _ => {}
        }
        said
    };
    let mut lines = vec![match u.mode {
        UpdateMode::Releases => format!("Polybius installs the releases of {}, following {}.", u.releases, u.follows),
        UpdateMode::Developer => format!("Polybius is in developer mode: it builds {} of {}.", u.follows, u.source),
    }];
    lines.push(match &u.running.commit {
        Some(commit) => format!("It runs {}.", named(u.running.follows.as_deref(), commit)),
        None => "It runs a version built by hand: which commit is not known.".to_owned(),
    });
    match (&u.target, &u.check_problem) {
        (_, Some(problem)) => lines.push(format!("The check failed: {problem}.")),
        (None, None) => lines.push("Not checked yet.".to_owned()),
        (Some(target), None) if u.available => {
            let count = match u.count {
                Some(1) => ", 1 new commit".to_owned(),
                Some(n) => format!(", {n} new commits"),
                None => String::new(),
            };
            let version = match &u.release {
                Some(tag) => named(Some(tag), &target.id),
                None => named(Some(&u.follows), &target.id),
            };
            lines.push(format!("An update is out: {version}{count}."));
            if u.outside_history {
                lines.push(
                    "This build's commit is not in the source's history (the history may have been rewritten): \
                     updating installs the source's latest."
                        .to_owned(),
                );
            }
            if u.going_back {
                lines.push(format!("This build is newer than {}: updating goes back to it.", u.follows));
            }
            lines.extend(u.commits.iter().map(|c| format!("  {}", about(c))));
            if let Some(n) = u.count.and_then(|n| usize::try_from(n).ok()).filter(|n| *n > u.commits.len()) {
                lines.push(format!("  and {} more", n - u.commits.len()));
            }
            if u.managed.is_none() {
                lines.push("`polybius update apply` installs it.".to_owned());
            }
        }
        (Some(target), None) if u.running.commit.is_none() => match &u.release {
            Some(tag) => lines.push(format!("The newest release of {} is {tag}: `polybius update apply` installs it.", u.follows)),
            None => lines.push(format!("{} is {}: `polybius update apply` installs it.", u.follows, about(target))),
        },
        (Some(_), None) => match older_release(state).await {
            Some(tag) => lines.push(format!(
                "This build is newer than {tag}, the newest release of {}: it is not offered, as installing it would go \
                 back (`polybius update follow {tag}` goes back to it all the same).",
                u.follows
            )),
            None => lines.push("It is up to date.".to_owned()),
        },
    }
    if !u.newer.is_empty() {
        let newest = &u.newer[0];
        lines.push(if matches!(Follow::parse(&u.follows), Some(Follow::Tag { .. })) {
            format!("Newer versions are out: {}. `polybius update follow {newest}` moves to the newest.", u.newer.join(", "))
        } else {
            format!("Polybius {newest} is out: `polybius update follow {newest}` moves to it.")
        });
    }
    if let Some(managed) = &u.managed {
        lines.push(managed.clone());
    }
    if u.managed.is_none() {
        let every = every_said(Duration::from_secs(u64::from(u.every_minutes) * 60));
        let checked = match u.mode {
            UpdateMode::Developer => "its source",
            UpdateMode::Releases => "the releases",
        };
        lines.push(format!(
            "It checks {checked} {every} and shows what is new: an update starts only when asked (`polybius update \
             apply`), never by itself. Its restart waits for the calls under way to end, and for the agents."
        ));
    }
    match &u.state {
        UpdateState::Idle => {
            if let Some(problem) = &u.problem {
                lines.push(format!("It cannot update: {problem}"));
            }
        }
        UpdateState::Running { commit, step, started_at, .. } => {
            let minutes = (now() - started_at).max(0) / 60_000;
            let what = commit.as_deref().map(short).unwrap_or_default();
            lines.push(format!("Updating to {what}: {}, for {minutes} min so far.", step.to_lowercase()));
        }
        UpdateState::Failed { commit, problem, log, .. } => {
            let what = commit.as_deref().map(short).unwrap_or_default();
            lines.push(format!("The last attempt ({what}) failed: {problem}."));
            if !log.is_empty() {
                lines.push(log.clone());
            }
        }
    }
    if let Some(notice) = &u.notice {
        lines.push(format!("Last said: {}", notice.text));
    }
    if u.can_roll_back {
        let version = match &u.previous {
            Some(commit) => short(commit),
            None => "the version before".to_owned(),
        };
        lines.push(match deploy::rollback_moment(&state.layout) {
            Some(at) => format!(
                "`polybius rollback` puts {version} back, with the data as it was at {at} (the update's backup): what \
                 is written since is set aside first, in a backup of its own."
            ),
            None => format!("`polybius rollback` puts {version} back, on the data as it is (the update made no backup for it)."),
        });
    }
    let users = crate::auth::all_users(&state.db).await?;
    let admins: Vec<Id> = crate::access::admins(&state.db).await?.iter().map(|a| a.id).collect();
    let granted: Vec<String> =
        users.iter().filter(|u| u.may_update && !admins.contains(&u.id)).map(|u| format!("@{}", u.username)).collect();
    lines.push(if granted.is_empty() {
        "Only the admins update (`polybius update allow USERNAME` lets someone).".to_owned()
    } else {
        format!("The admins update, and so may {}.", granted.join(", "))
    });
    lines.push(format!("The log: {}", state.layout.update_log().display()));
    Ok(lines.join("\n"))
}

/// The release the last check found older than the build running, which is no release, and so did not offer (see
/// `Checked::update`), if it did.
async fn older_release(state: &AppState) -> Option<String> {
    let checked = last_of(&place(state).await.ok()?)?;
    checked.release.clone().filter(|_| checked.going_back && !checked.update())
}

/// Whether a party may update Polybius (and roll it back): an admin always, anyone else once an admin lets them (as
/// read with the party: `User::may_update` holds both).
pub fn may_update(user: &User) -> bool {
    access::may(&Standing::new(user, Powers { may_update: user.may_update, ..Powers::default() }), Act::Update, None)
}

async fn updaters_only(state: &AppState, me: &User) -> ApiResult<()> {
    crate::access::require_of(&state.db, me, Act::Update).await
}

/// Lets a party (a member or an agent) update Polybius, or no longer, as the admin `by` decides (none: the server's
/// command line); an admin always may. Answers the party as it is now, and tells everyone.
pub async fn grant(state: &AppState, user_id: Id, on: bool, by: Option<Id>) -> ApiResult<User> {
    let user = crate::auth::user_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    if crate::access::powers(&state.db, &user).await?.admin {
        return Err(ApiError::BadRequest("An admin always may update.".into()));
    }
    crate::access::set_grant(state, user_id, crate::access::UPDATE, on, by).await?;
    let user = crate::auth::user_by_id(&state.db, user_id).await?.ok_or(ApiError::Internal)?;
    tracing::info!("@{} {} update Polybius", user.username, if on { "may now" } else { "may no longer" });
    // (Their updated record, powers, and Server pill's mark follow in every workspace.)
    crate::access::tell_powers(state, user.id).await;
    Ok(user)
}

/// `PUT /api/updates/grants/{id}`: lets a party update, or no longer (the admin only).
pub async fn set_grant(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    UrlPath(id): UrlPath<Id>,
    Json(form): Json<UpdateGrant>,
) -> ApiResult<Json<User>> {
    crate::access::require_of(&state.db, &me, Act::GrantUpdate).await?;
    to_completion(async move { Ok(Json(grant(&state, id, form.may_update, Some(me.id)).await?)) }).await
}

/// `GET /api/updates`: the updates (those who may update); a check starts when the last one is not recent, or checked
/// something else.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Updates>> {
    updaters_only(&state, &me).await?;
    check_if_stale(&state).await;
    Ok(Json(overview(&state).await?))
}

/// Starts a check of the source when the last one is not recent, or checked something else (it runs on its own).
pub async fn check_if_stale(state: &AppState) {
    let Ok(place) = place(state).await else { return };
    if last_of(&place).is_none_or(|c| now() - c.at > FRESH) {
        check_soon(state);
    }
}

/// `PUT /api/updates`: changes the source (the admin), or what is followed (those who may update); the source is
/// checked again.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditUpdates>,
) -> ApiResult<Json<Updates>> {
    updaters_only(&state, &me).await?;
    to_completion(async move {
        choose(&state, Some(&me), &form).await?;
        if form.mode.is_some() || form.releases.is_some() || form.source.is_some() || form.follows.is_some() {
            check_soon(&state);
        }
        Ok(Json(overview(&state).await?))
    })
    .await
}

/// `POST /api/updates/check`: checks the source now (those who may update), in the background.
pub async fn check_now(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Updates>> {
    updaters_only(&state, &me).await?;
    check_soon(&state);
    Ok(Json(overview(&state).await?))
}

/// Rolls back to the version before, with the data as the update's backup holds it, by `who`, unless updates are
/// managed outside Polybius here.
pub async fn roll_back(state: &AppState, who: &User) -> ApiResult<String> {
    if let Some(why) = managed(&state.layout) {
        return Err(ApiError::BadRequest(why.into()));
    }
    deploy::roll_back(state, who).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::u;
    use crate::deploy::tests::{as_now, one_update_at_a_time, people};

    #[test]
    fn what_can_be_followed() {
        assert_eq!(Follow::parse("v1"), Some(Follow::Version(1)));
        assert_eq!(Follow::parse(" v12 "), Some(Follow::Version(12)));
        let tag = Follow::parse("v1-alameda.0");
        assert_eq!(tag, Some(Follow::Tag { generation: 1, phase: "alameda".into(), revision: 0 }));
        assert_eq!(
            Follow::parse("v2-bravo.29").map(|f| (f.name(), f.reference())),
            Some(("v2-bravo.29".into(), "refs/tags/v2-bravo.29".into()))
        );
        assert_eq!(Follow::parse("v1").map(|f| f.reference()), Some("refs/heads/v1".into()));
        assert_eq!(Follow::parse("dev"), Some(Follow::Branch("dev".into())));
        // Other names are other branches.
        for other in ["v0", "v01", "v1-alameda.01", "v1-Alameda.0", "release/2026"] {
            assert_eq!(Follow::parse(other), Some(Follow::Branch(other.into())), "{other}");
        }
        for wrong in ["", "-x", "../x", "a..b", "x.lock", "a b", "x/", "a//b", "a@{1}", ".x", "a/.b"] {
            assert_eq!(Follow::parse(wrong), None, "{wrong}");
        }
        // Tags in order: generation, phase, revision.
        let mut tags =
            ["v1-alameda.3", "v2-atlas.0", "v1-bravo.0", "v1-alameda.0", "v1-cyrus.12"].map(|t| Follow::parse(t).unwrap());
        tags.sort_by_key(Follow::order);
        assert_eq!(tags.map(|t| t.name()), ["v1-alameda.0", "v1-alameda.3", "v1-bravo.0", "v1-cyrus.12", "v2-atlas.0"]);
        // (A test is not built by an update: nothing says which version branch it came from.)
        assert_eq!(default_follow(), Follow::Version(1));
    }

    #[test]
    fn sources_are_git_addresses_or_folders() {
        for good in [
            "https://github.com/KosekaLabs/polybius",
            "ssh://git@example.org/polybius.git",
            "git@github.com:KosekaLabs/polybius.git",
            "git://example.org/polybius",
            "file:///srv/polybius.git",
            "/srv/polybius.git",
        ] {
            assert_eq!(checked_source(&format!(" {good} ")), Ok(good.to_owned()), "{good}");
        }
        for wrong in
            ["", "polybius", "./polybius", "ext::sh -c touch% /tmp/x", "-uhttps://x", "https://", "https://x y", "x://y"]
        {
            assert!(checked_source(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn listed_refs_peel_their_tags() {
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let listed = format!("{a}\trefs/heads/dev\n{b}\trefs/tags/v1-alameda.0\n{c}\trefs/tags/v1-alameda.0^{{}}\nnonsense\n");
        let refs = refs_in(&listed);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs["refs/heads/dev"], a);
        assert_eq!(refs["refs/tags/v1-alameda.0"], c);
        assert_eq!(
            git_said(b"\nfatal: '/x' does not appear to be a git repository\nfatal: Could not read\n"),
            "'/x' does not appear to be a git repository"
        );
    }

    /// Runs git in `dir` for a test, as Ada, and answers what it printed.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.org")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.org")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// Sets developer mode's source and what is followed, each if given, in developer mode.
    async fn set(state: &AppState, source: Option<&str>, follows: Option<&str>) {
        let form = EditUpdates {
            mode: Some(UpdateMode::Developer),
            source: source.map(str::to_owned),
            follows: follows.map(str::to_owned),
            ..EditUpdates::default()
        };
        choose(state, None, &form).await.unwrap();
    }

    #[tokio::test]
    async fn a_check_finds_updates_and_newer_versions() {
        let _one = one_update_at_a_time().await;
        let (state, data, users) = people("updates-check").await;
        // A source: dev, v1 cut from it with two more commits, tags on v1, then a breaking change on dev cut as v2.
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=dev"]);
        let commit = |message: &str| {
            git(&source, &["commit", "--quiet", "--allow-empty", "-m", message]);
            git(&source, &["rev-parse", "HEAD"])
        };
        let one = commit("feat: one");
        commit("feat: two");
        let three = commit("fix: three");
        git(&source, &["branch", "v1"]);
        git(&source, &["tag", "-a", "v1-alameda.0", "-m", "First stable version", &one]);
        git(&source, &["tag", "v1-bravo.1", &three]);
        let four = commit("feat!: four");
        git(&source, &["branch", "v2"]);
        set(&state, Some(&source.to_string_lossy()), None).await;
        // Following v1 (the default), from its first commit: an update, its new commits listed, and v2 is out.
        let found = checked_with(&state, Some(&one), None).await;
        assert_eq!(found.problem, None);
        let target = found.target.clone().unwrap();
        assert_eq!(
            (target.id.as_str(), target.summary.as_str(), target.author.as_str()),
            (three.as_str(), "fix: three", "Ada")
        );
        assert!(target.at.is_some());
        assert!(found.update());
        assert_eq!(found.commits.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["fix: three", "feat: two"]);
        assert_eq!(found.count, Some(2));
        assert_eq!(found.newer, ["v2"]);
        assert_eq!(found.choices, ["dev", "v2", "v1", "v1-bravo.1", "v1-alameda.0"]);
        // Running v1's newest: no update, but still something (v2), never moved to by itself.
        let found = checked_with(&state, Some(&three), None).await;
        assert!(!found.update() && found.something() && found.commits.is_empty());
        assert_eq!(follows(&state).await.unwrap(), Follow::Version(1));
        // Following a tag: its commit (peeled), and the newer tags.
        set(&state, None, Some("v1-alameda.0")).await;
        let found = checked_with(&state, Some(&one), None).await;
        assert_eq!(found.target.as_ref().map(|t| t.id.as_str()), Some(one.as_str()));
        assert!(!found.update());
        assert_eq!(found.newer, ["v1-bravo.1"]);
        // Following dev: every new commit is an update.
        set(&state, None, Some("dev")).await;
        let found = checked_with(&state, Some(&three), None).await;
        assert_eq!(found.target.as_ref().map(|t| t.id.as_str()), Some(four.as_str()));
        assert!(found.update() && found.newer.is_empty());
        assert_eq!(found.count, Some(1));
        // What the source does not have, and a source that cannot be reached: why, quietly.
        set(&state, None, Some("v3")).await;
        assert_eq!(checked_with(&state, Some(&three), None).await.problem.as_deref(), Some("The source has no branch v3"));
        set(&state, Some(&data.join("nowhere.git").to_string_lossy()), None).await;
        let unreached = checked_with(&state, Some(&three), None).await;
        assert!(
            unreached.problem.as_deref().is_some_and(|p| p.starts_with("The source could not be reached: ")),
            "{:?}",
            unreached.problem
        );
        assert!(unreached.target.is_none() && !unreached.something());
        // The section shows the last check, and those who may update see the mark while there is something.
        set(&state, Some(&source.to_string_lossy()), Some("")).await;
        check(&state).await;
        let shown = overview(&state).await.unwrap();
        assert_eq!((shown.follows.as_str(), shown.target.clone().map(|t| t.id)), ("v1", Some(three.clone())));
        assert_eq!(shown.newer, ["v2"]);
        assert!(shown.checked_at.is_some() && shown.check_problem.is_none() && !shown.checking, "{shown:?}");
        assert_eq!(shown.running, RunningVersion { commit: None, follows: None, built_at: deploy::built_at(&state.layout) });
        assert!(mark_for(&users[0]) && !mark_for(&users[1]));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(deploy::usable_build_folder(&Layout::within("/nonexistent")).unwrap_or_default());
    }

    #[tokio::test]
    async fn a_build_outside_the_sources_history_still_updates() {
        let _one = one_update_at_a_time().await;
        let (state, data, _) = people("updates-rewritten").await;
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=dev"]);
        let commit = |message: &str| {
            git(&source, &["commit", "--quiet", "--allow-empty", "-m", message]);
            git(&source, &["rev-parse", "HEAD"])
        };
        let one = commit("feat: one");
        let two = commit("feat: two");
        git(&source, &["branch", "v1", &one]);
        set(&state, Some(&source.to_string_lossy()), Some("dev")).await;
        // Before: running the first commit, the second is listed (and both are now in the build folder).
        let found = checked_with(&state, Some(&one), None).await;
        assert_eq!((found.count, found.outside_history, found.going_back), (Some(1), false, false));
        // Following what is older than the running version: an update goes back to it, nothing listed.
        set(&state, None, Some("v1")).await;
        let found = checked_with(&state, Some(&two), None).await;
        assert!(found.update() && found.going_back && !found.outside_history && found.commits.is_empty());
        // The source's history is rewritten (every commit is another): the running commit is in it no longer.
        git(&source, &["checkout", "--quiet", "--orphan", "rewritten"]);
        let again = commit("feat: one and two, again");
        git(&source, &["branch", "--force", "dev", &again]);
        set(&state, None, Some("dev")).await;
        let found = checked_with(&state, Some(&two), None).await;
        assert_eq!(found.problem, None);
        assert_eq!(found.target.as_ref().map(|t| t.summary.as_str()), Some("feat: one and two, again"));
        assert!(found.update() && found.outside_history && !found.going_back);
        assert!(found.commits.is_empty() && found.count.is_none(), "never its whole history as new commits");
        // A running commit the source never had: the same, and checking again fetches nothing more (no loop).
        let unknown = "0123456789abcdef0123456789abcdef01234567";
        for _ in 0..2 {
            let found = checked_with(&state, Some(unknown), None).await;
            assert!(found.update() && found.outside_history && found.commits.is_empty());
        }
        // The section says it, and the update stays offered.
        *LAST.lock().unwrap() = Some(checked_with(&state, Some(&two), None).await);
        let shown = overview(&state).await.unwrap();
        assert!(shown.available && shown.outside_history && shown.commits.is_empty());
        assert_eq!(shown.target.map(|t| t.id), Some(again));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_new_installation_installs_the_projects_own_releases() {
        let (state, data, _) = people("updates-new").await;
        // (A build that carries the release key.)
        establish_with(&state, true).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Releases);
        assert_eq!(releases(&state).await.unwrap(), DEFAULT_RELEASES);
        assert_eq!(follows(&state).await.unwrap(), Follow::Version(1));
        // (Developer mode's source, were it chosen: the project's own repository.)
        assert_eq!(source(&state).await.unwrap(), DEFAULT_SOURCE);
        let shown = overview(&state).await.unwrap();
        assert_eq!((shown.mode, shown.releases.as_str()), (UpdateMode::Releases, DEFAULT_RELEASES));
        assert!(described(&state).await.unwrap().starts_with(&format!(
            "Polybius installs the releases of {DEFAULT_RELEASES}, following v1."
        )));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        // A build that carries no key could install no release: developer mode, on the project's own repository.
        let (state, data, _) = people("updates-new-no-key").await;
        establish_with(&state, false).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        assert_eq!(source(&state).await.unwrap(), DEFAULT_SOURCE);
        assert_eq!(follows(&state).await.unwrap(), Follow::Version(1));
        // (Kept from then on, whatever a later start carries: the mode, once set, is the admin's to change.)
        establish_with(&state, true).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_installation_from_before_the_choice_keeps_its_way() {
        // Its source a repository on the server: developer mode, as it was, following what it followed.
        let (state, data, _) = people("updates-before-local").await;
        set_setting(&state.accounts, SOURCE, Some("/srv/ada/polybius.git")).await.unwrap();
        set_setting(&state.accounts, FOLLOWS, Some("dev")).await.unwrap();
        establish(&state).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        assert_eq!(source(&state).await.unwrap(), "/srv/ada/polybius.git");
        assert_eq!(follows(&state).await.unwrap(), Follow::Branch("dev".into()));
        // A source given alone changes no mode; the mode, once chosen, stays.
        set(&state, Some("https://github.com/KosekaLabs/polybius"), None).await;
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        // Its source the project's own repository: it installs its releases now (a branch followed falls back to the
        // version it runs).
        let (state, data, _) = people("updates-before-own").await;
        set_setting(&state.accounts, SOURCE, Some("https://github.com/KosekaLabs/polybius.git")).await.unwrap();
        set_setting(&state.accounts, FOLLOWS, Some("dev")).await.unwrap();
        establish_with(&state, true).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Releases);
        assert_eq!(follows(&state).await.unwrap(), Follow::Version(1));
        // From releases, a branch is not followed; a version or a tag is.
        let branch = EditUpdates { follows: Some("dev".into()), ..EditUpdates::default() };
        assert!(matches!(choose(&state, None, &branch).await, Err(ApiError::BadRequest(_))));
        let tag = EditUpdates { follows: Some("v1-alameda.2".into()), ..EditUpdates::default() };
        choose(&state, None, &tag).await.unwrap();
        assert_eq!(follows(&state).await.unwrap().name(), "v1-alameda.2");
        // Another repository's releases: its address on GitHub, checked.
        let elsewhere = EditUpdates { releases: Some(" https://github.com/ada/polybius.git/ ".into()), ..EditUpdates::default() };
        choose(&state, None, &elsewhere).await.unwrap();
        assert_eq!(releases(&state).await.unwrap(), "https://github.com/ada/polybius");
        let wrong = EditUpdates { releases: Some("http://example.com/ada/polybius".into()), ..EditUpdates::default() };
        assert!(matches!(choose(&state, None, &wrong).await, Err(ApiError::BadRequest(_))));
        let default = EditUpdates { releases: Some(String::new()), ..EditUpdates::default() };
        choose(&state, None, &default).await.unwrap();
        assert_eq!(releases(&state).await.unwrap(), DEFAULT_RELEASES);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        // The same, from a build that carries no release key: it keeps developer mode, and its source.
        let (state, data, _) = people("updates-before-own-no-key").await;
        set_setting(&state.accounts, SOURCE, Some("https://github.com/KosekaLabs/polybius.git")).await.unwrap();
        set_setting(&state.accounts, FOLLOWS, Some("dev")).await.unwrap();
        establish_with(&state, false).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        assert_eq!(source(&state).await.unwrap(), "https://github.com/KosekaLabs/polybius.git");
        assert_eq!(follows(&state).await.unwrap(), Follow::Branch("dev".into()));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_change_refused_changes_nothing() {
        let (state, data, _) = people("updates-refused").await;
        let local = "/srv/ada/polybius.git";
        set(&state, Some(local), Some("dev")).await;
        let settings = || async {
            let mut all = Vec::new();
            for key in [MODE, RELEASES, SOURCE, FOLLOWS] {
                all.push(setting(&state.accounts, key).await.unwrap());
            }
            all
        };
        let before = settings().await;
        // To the releases, still following a branch: refused, and the mode stays developer mode.
        let to_releases = EditUpdates {
            mode: Some(UpdateMode::Releases),
            releases: Some("https://github.com/ada/polybius".into()),
            follows: Some("dev".into()),
            ..EditUpdates::default()
        };
        assert!(matches!(choose(&state, None, &to_releases).await, Err(ApiError::BadRequest(_))));
        assert_eq!(settings().await, before);
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Developer);
        // A follow that names nothing, or a repository or a source that is not one: nothing written either.
        for wrong in [
            EditUpdates { source: Some("/srv/bo/polybius.git".into()), follows: Some("a..b".into()), ..EditUpdates::default() },
            EditUpdates { mode: Some(UpdateMode::Releases), releases: Some("ftp://x/y/z".into()), ..EditUpdates::default() },
            EditUpdates { follows: Some("v2".into()), source: Some("ext::sh".into()), ..EditUpdates::default() },
        ] {
            assert!(matches!(choose(&state, None, &wrong).await, Err(ApiError::BadRequest(_))), "{wrong:?}");
            assert_eq!(settings().await, before, "{wrong:?}");
        }
        // The same move, following a version: all of it is written.
        let to_releases = EditUpdates { follows: Some("v1".into()), ..to_releases };
        choose(&state, None, &to_releases).await.unwrap();
        assert_eq!(mode(&state).await.unwrap(), UpdateMode::Releases);
        assert_eq!(releases(&state).await.unwrap(), "https://github.com/ada/polybius");
        assert_eq!(follows(&state).await.unwrap(), Follow::Version(1));
        assert_eq!(source(&state).await.unwrap(), local);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_installation_on_a_repository_of_its_own_updates_as_before() {
        let _one = one_update_at_a_time().await;
        let (state, data, _) = people("updates-developer-as-before").await;
        // A repository on the server, followed on dev, as an installation from before the choice has it in its
        // settings (no mode among them).
        let source = data.join("polybius.git");
        std::fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=dev"]);
        git(&source, &["commit", "--quiet", "--allow-empty", "-m", "feat: one"]);
        let one = git(&source, &["rev-parse", "HEAD"]);
        git(&source, &["commit", "--quiet", "--allow-empty", "-m", "fix: two"]);
        let two = git(&source, &["rev-parse", "HEAD"]);
        set_setting(&state.accounts, SOURCE, Some(&source.to_string_lossy())).await.unwrap();
        set_setting(&state.accounts, FOLLOWS, Some("dev")).await.unwrap();
        // At the start, nothing changes: developer mode, the same source, the same branch.
        establish(&state).await.unwrap();
        let place = place(&state).await.unwrap();
        assert_eq!((place.mode, place.source.as_str()), (UpdateMode::Developer, source.to_string_lossy().as_ref()));
        assert_eq!(place.follow, Follow::Branch("dev".into()));
        // A check reads the repository as before: the new commit, listed; no release asked for.
        let found = checked_with(&state, Some(&one), Some("dev")).await;
        assert_eq!(found.problem, None);
        assert_eq!(found.target.as_ref().map(|t| t.id.as_str()), Some(two.as_str()));
        assert!(found.update() && found.release.is_none());
        assert_eq!(found.commits.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["fix: two"]);
        // An update builds it, as before: what it needs is a build's (never a release key).
        let shown = overview(&state).await.unwrap();
        assert_eq!((shown.mode, shown.source.as_str()), (UpdateMode::Developer, source.to_string_lossy().as_ref()));
        if let Some(problem) = deploy::cannot_start(&state, UpdateMode::Developer).await {
            assert!(!problem.contains("key"), "{problem}");
        }
        assert!(described(&state).await.unwrap().starts_with(&format!(
            "Polybius is in developer mode: it builds dev of {}.",
            source.display()
        )));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(deploy::usable_build_folder(&Layout::within("/nonexistent")).unwrap_or_default());
    }

    #[tokio::test]
    async fn a_new_commit_a_check_finds_is_shown_and_never_installed() {
        let _one = one_update_at_a_time().await;
        let (state, data, users) = people("updates-never-by-itself").await;
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=dev"]);
        let commit = |message: &str| {
            git(&source, &["commit", "--quiet", "--allow-empty", "-m", message]);
            git(&source, &["rev-parse", "HEAD"])
        };
        let one = commit("feat: one");
        let two = commit("feat: two");
        set(&state, Some(&source.to_string_lossy()), Some("dev")).await;
        // A folder on the server is checked every minute, a remote source every 2 minutes, the releases every hour.
        let place = place(&state).await.unwrap();
        assert_eq!(every(&place), LOCAL_EVERY);
        assert_eq!(every(&Place { source: "https://example.com/ada/polybius".into(), ..place.clone() }), REMOTE_EVERY);
        assert_eq!(every(&Place { mode: UpdateMode::Releases, ..place.clone() }), RELEASES_EVERY);
        assert_eq!(overview(&state).await.unwrap().every_minutes, 1);
        // Everything an update needs is here (cargo and trunk among the server's tools: stand-ins that build nothing),
        // so only someone asking for one is missing.
        for (tool, program) in [("rust", "cargo/bin/cargo"), ("trunk", "bin/trunk")] {
            let at = crate::tools::version_folder(&state.layout, tool, "0.0.0");
            let program = at.join(program);
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            std::fs::write(at.join(crate::tools::MARKER), b"{}").unwrap();
            crate::tools::make_current(&state.layout, tool, "0.0.0").unwrap();
        }
        assert_eq!(deploy::cannot_start(&state, UpdateMode::Developer).await, None);
        let (phase, record) = (deploy::phase(), std::fs::read(state.layout.update_record()).ok());
        // Running the first commit, a round of the checks finds the second: an update, shown with its commit to those
        // who may update, who see the mark. And nothing more: no update starts, the update record stays as it was.
        round(&state, Some(&one), Some("dev")).await;
        let shown = overview(&state).await.unwrap();
        assert!(shown.available && shown.target.as_ref().is_some_and(|t| t.id == two), "{shown:?}");
        assert_eq!(shown.commits.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["feat: two"]);
        assert!(mark_for(&users[0]) && !mark_for(&users[1]));
        assert_eq!(deploy::phase(), phase);
        assert_eq!(std::fs::read(state.layout.update_record()).ok(), record);
        let said = described(&state).await.unwrap();
        assert!(said.contains("It checks its source every minute and shows what is new: an update starts only when asked"), "{said}");
        *LAST.lock().unwrap() = None;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(deploy::usable_build_folder(&Layout::within("/nonexistent")).unwrap_or_default());
    }

    #[tokio::test]
    async fn the_settings_of_before_updates_installed_by_themselves_go() {
        let (state, data, _) = people("updates-retired").await;
        set_setting(&state.accounts, "update_automatic", Some("on")).await.unwrap();
        set_setting(&state.accounts, "update_every", Some("15")).await.unwrap();
        establish(&state).await.unwrap();
        for retired in RETIRED {
            assert_eq!(setting(&state.accounts, retired).await.unwrap(), None, "{retired}");
        }
        assert!(overview(&state).await.is_ok());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn release_repositories_are_addresses_on_github() {
        for (given, kept) in [
            ("https://github.com/KosekaLabs/polybius", "https://github.com/KosekaLabs/polybius"),
            ("https://github.com/ada/polybius.git", "https://github.com/ada/polybius"),
            ("https://git.example.com/ada/polybius/", "https://git.example.com/ada/polybius"),
            ("http://127.0.0.1:8123/ada/polybius", "http://127.0.0.1:8123/ada/polybius"),
            ("http://localhost/ada/polybius", "http://localhost/ada/polybius"),
        ] {
            assert_eq!(checked_repository(given).as_deref(), Ok(kept), "{given}");
        }
        for wrong in [
            "",
            "github.com/ada/polybius",
            "http://github.com/ada/polybius",
            "https://github.com/ada",
            "https://github.com/ada/polybius/releases",
            "https://github.com/../polybius",
            "git@github.com:ada/polybius.git",
            "https://github.com/ada/poly bius",
            "file:///srv/polybius",
        ] {
            assert!(checked_repository(wrong).is_err(), "{wrong}");
        }
    }

    #[tokio::test]
    async fn from_releases_the_newest_release_of_the_version_followed_is_offered() {
        use crate::releases::tests::{listed, stand_in};
        let _one = one_update_at_a_time().await;
        let (state, data, _) = people("updates-releases").await;
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let releases = serde_json::json!([
            listed("v1-alameda.0", &a, &[]),
            listed("v2-alameda.0", &c, &[]),
            listed("v1-bravo.2", &b, &[]),
        ]);
        let repository = stand_in(releases, Vec::new()).await;
        let form = EditUpdates { mode: Some(UpdateMode::Releases), releases: Some(repository.clone()), ..EditUpdates::default() };
        choose(&state, None, &form).await.unwrap();
        // Running v1-alameda.0: v1's newest release is offered; v2 is said to be out, never followed by itself.
        let found = checked_with(&state, Some(&a), Some("v1-alameda.0")).await;
        assert_eq!(found.problem, None);
        assert_eq!(found.release.as_deref(), Some("v1-bravo.2"));
        let target = found.target.clone().unwrap();
        assert_eq!((target.id.as_str(), target.summary.as_str()), (b.as_str(), "Polybius v1-bravo.2"));
        assert!(found.update() && !found.going_back);
        assert_eq!(found.newer, ["v2"]);
        assert_eq!(found.choices, ["v2", "v1", "v2-alameda.0", "v1-bravo.2", "v1-alameda.0"]);
        // Running it: up to date, v2 still out.
        let found = checked_with(&state, Some(&b), Some("v1-bravo.2")).await;
        assert!(!found.update() && found.something());
        // A build of a branch (developer mode before): its commit tells (see also
        // `a_developer_build_is_never_offered_an_older_release`).
        assert!(!checked_with(&state, Some(&b), Some("dev")).await.update());
        // Following v2, once chosen: its release.
        let to = |follows: &str| EditUpdates { follows: Some(follows.into()), ..EditUpdates::default() };
        choose(&state, None, &to("v2")).await.unwrap();
        let found = checked_with(&state, Some(&b), Some("v1-bravo.2")).await;
        assert_eq!(found.release.as_deref(), Some("v2-alameda.0"));
        assert!(found.update() && found.newer.is_empty());
        // Following an older tag: an update goes back to it; the newer tags are said.
        choose(&state, None, &to("v1-alameda.0")).await.unwrap();
        let found = checked_with(&state, Some(&b), Some("v1-bravo.2")).await;
        assert!(found.update() && found.going_back);
        assert_eq!(found.newer, ["v2-alameda.0", "v1-bravo.2"]);
        // A version with no release.
        choose(&state, None, &to("v3")).await.unwrap();
        let found = checked_with(&state, Some(&b), Some("v1-bravo.2")).await;
        assert_eq!(found.problem.as_deref(), Some("The repository has no release of v3"));
        // The section and the command line say it.
        choose(&state, None, &to("")).await.unwrap();
        *LAST.lock().unwrap() = Some(checked_with(&state, Some(&a), Some("v1-alameda.0")).await);
        let shown = overview(&state).await.unwrap();
        assert_eq!((shown.mode, shown.release.as_deref(), shown.available), (UpdateMode::Releases, Some("v1-bravo.2"), true));
        assert!(shown.commits.is_empty());
        let said = described(&state).await.unwrap();
        assert!(said.contains("An update is out: v1-bravo.2 · bbbbbbb."), "{said}");
        *LAST.lock().unwrap() = None;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_developer_build_is_never_offered_an_older_release() {
        use crate::releases::tests::{listed, stand_in};
        let _one = one_update_at_a_time().await;
        let (state, data, _) = people("updates-developer-build").await;
        // A source on the server, three commits on dev; running a developer build of the second, which a check in
        // developer mode brings into the build folder with all that comes before it.
        let source = data.join("source");
        std::fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet", "--initial-branch=dev"]);
        let commit = |message: &str| {
            git(&source, &["commit", "--quiet", "--allow-empty", "-m", message]);
            git(&source, &["rev-parse", "HEAD"])
        };
        let (one, two, three) = (commit("feat: one"), commit("feat: two"), commit("feat: three"));
        set(&state, Some(&source.to_string_lossy()), Some("dev")).await;
        assert!(checked_with(&state, Some(&two), Some("dev")).await.update());
        // A release, published at `at`.
        let release = |tag: &str, commit: &str, at: &str| {
            let mut release = listed(tag, commit, &[]);
            release["published_at"] = serde_json::Value::from(at);
            release
        };
        let (long_ago, far_ahead) = ("2000-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
        let from = |releases: serde_json::Value| {
            let state = &state;
            async move {
                let repository = stand_in(releases, Vec::new()).await;
                let form = EditUpdates {
                    mode: Some(UpdateMode::Releases),
                    releases: Some(repository),
                    follows: Some(String::new()),
                    ..EditUpdates::default()
                };
                choose(state, None, &form).await.unwrap();
            }
        };
        let to = |follows: &str| EditUpdates { follows: Some(follows.into()), ..EditUpdates::default() };
        // The developer build running, of `commit`, built at `built_at`.
        fn running(commit: &str, built_at: Option<i64>) -> Running<'_> {
            Running { commit: Some(commit), followed: Some("dev"), built_at }
        }
        let built = Some(now());
        let follow = |name: &str| Follow::parse(name).unwrap();
        // v1's newest release is the first commit, an ancestor of the one running: going back, never an update, though
        // it was published after the build (the history tells first).
        from(serde_json::json!([release("v1-alameda.0", &one, far_ahead)])).await;
        let found = checked_with(&state, Some(&two), Some("dev")).await;
        assert_eq!(found.release.as_deref(), Some("v1-alameda.0"));
        assert!(found.going_back && !found.update() && !found.something());
        *LAST.lock().unwrap() = Some(found.clone());
        let shown = overview(&state).await.unwrap();
        assert!(!shown.available && !shown.going_back);
        // (The command line says it, a build of a known commit running: see `described`.)
        assert_eq!(older_release(&state).await.as_deref(), Some("v1-alameda.0"));
        *LAST.lock().unwrap() = None;
        let refused = release_target(&state, &found.source, &follow("v1"), &running(&two, built)).await;
        assert!(
            matches!(&refused, Err(ApiError::BadRequest(said)) if said.english().contains("installing it would go back")),
            "{:?}",
            refused.err()
        );
        // Its very tag followed, chosen so: an update that goes back to it, as asked.
        choose(&state, None, &to("v1-alameda.0")).await.unwrap();
        let found = checked_with(&state, Some(&two), Some("dev")).await;
        assert!(found.going_back && found.update());
        let target = release_target(&state, &found.source, &follow("v1-alameda.0"), &running(&two, built)).await.unwrap();
        assert_eq!(target.followed, "v1-alameda.0");
        // A release of a commit after the one running is an update, though it was published before the build.
        from(serde_json::json!([release("v1-bravo.0", &three, long_ago)])).await;
        let found = checked_with(&state, Some(&two), Some("dev")).await;
        assert!(!found.going_back && found.update());
        assert!(release_target(&state, &found.source, &follow("v1"), &running(&two, built)).await.is_ok());
        // A running commit the build folder does not know: the release's date tells, against when the build was made.
        let unknown = "0123456789abcdef0123456789abcdef01234567";
        from(serde_json::json!([release("v1-bravo.0", &one, long_ago)])).await;
        let found = checked_with(&state, Some(unknown), Some("dev")).await;
        assert!(found.going_back && !found.update(), "published before this build");
        assert!(release_target(&state, &found.source, &follow("v1"), &running(unknown, built)).await.is_err());
        // (Not known when it was built: nothing says it is older, and the update stays offered.)
        assert!(release_target(&state, &found.source, &follow("v1"), &running(unknown, None)).await.is_ok());
        from(serde_json::json!([release("v1-bravo.0", &one, far_ahead)])).await;
        let found = checked_with(&state, Some(unknown), Some("dev")).await;
        assert!(!found.going_back && found.update(), "published after this build");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(deploy::usable_build_folder(&Layout::within("/nonexistent")).unwrap_or_default());
    }

    #[tokio::test]
    async fn releases_that_cannot_be_read_leave_the_version_in_place() {
        let _one = one_update_at_a_time().await;
        let (state, data, users) = people("updates-unreached").await;
        // Nothing listens there.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let form = EditUpdates {
            mode: Some(UpdateMode::Releases),
            releases: Some(format!("http://{closed}/ada/polybius")),
            ..EditUpdates::default()
        };
        choose(&state, None, &form).await.unwrap();
        let found = checked_with(&state, None, None).await;
        assert_eq!(found.problem.as_deref(), Some("The releases could not be read: it could not be reached"));
        assert!(found.target.is_none() && !found.something());
        let before = deploy::phase();
        let refused = apply(&state, &as_now(&state, &users[0]).await.0, None, None).await;
        assert!(
            matches!(&refused, Err(ApiError::BadRequest(said)) if said.english().starts_with("The releases could not be read")),
            "{:?}",
            refused.err()
        );
        assert_eq!(deploy::phase(), before);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_the_admin_decides_who_may_update() {
        let (state, data, users) = people("grants").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        assert!(ada.may_update && !bo.may_update && !cy.may_update && !claude.may_update);
        let form = |on| Json(UpdateGrant { may_update: on });
        // Not a member, even one who may update.
        let refused = set_grant(State(state.clone()), as_now(&state, bo).await, UrlPath(cy.id), form(true)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let mut heard = state.live.listen();
        let Json(granted) =
            set_grant(State(state.clone()), as_now(&state, ada).await, UrlPath(bo.id), form(true)).await.unwrap();
        assert!(granted.may_update);
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::UserUpdated(granted.clone())));
        let refused = set_grant(State(state.clone()), as_now(&state, bo).await, UrlPath(cy.id), form(true)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(!as_now(&state, cy).await.0.may_update);
        // The agent too; the admin always may; no one else.
        grant(&state, claude.id, true, None).await.unwrap();
        assert!(as_now(&state, claude).await.0.may_update);
        assert!(matches!(grant(&state, ada.id, false, None).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(grant(&state, u(99), true, None).await, Err(ApiError::NotFound(_))));
        // Taken back.
        let Json(taken) =
            set_grant(State(state.clone()), as_now(&state, ada).await, UrlPath(bo.id), form(false)).await.unwrap();
        assert!(!taken.may_update);
        assert!(!as_now(&state, bo).await.0.may_update);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_admin_and_those_let_update() {
        let _one = one_update_at_a_time().await;
        let (state, data, users) = people("updaters").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        // A source that is not there: an update stops at it.
        set(&state, Some(&data.join("nowhere.git").to_string_lossy()), None).await;
        grant(&state, bo.id, true, None).await.unwrap();
        let forbidden = |r: &ApiResult<Json<Updates>>| matches!(r, Err(ApiError::Forbidden(_)));
        let edit_as = |who: &User, form: EditUpdates| {
            let state = state.clone();
            let who = who.clone();
            async move { edit(State(state.clone()), as_now(&state, &who).await, Json(form)).await }
        };
        for who in [ada, bo] {
            assert!(view(State(state.clone()), as_now(&state, who).await).await.is_ok());
            assert!(check_now(State(state.clone()), as_now(&state, who).await).await.is_ok());
            let updated = apply(&state, &as_now(&state, who).await.0, None, None).await;
            assert!(
                matches!(&updated, Err(ApiError::BadRequest(said)) if said.english().starts_with("The source could not be reached")),
                "{:?}",
                updated.err()
            );
            let rolled = roll_back(&state, &as_now(&state, who).await.0).await;
            assert!(matches!(rolled, Err(ApiError::BadRequest(_))));
            let follows = EditUpdates { follows: Some("dev".into()), ..EditUpdates::default() };
            let Json(chosen) = edit_as(who, follows).await.unwrap();
            assert_eq!(chosen.follows, "dev");
        }
        // Only the admin changes the source.
        let elsewhere = data.join("elsewhere.git").to_string_lossy().into_owned();
        let moved = EditUpdates { source: Some(elsewhere.clone()), ..EditUpdates::default() };
        let to_releases = EditUpdates { mode: Some(UpdateMode::Releases), ..EditUpdates::default() };
        assert!(forbidden(&edit_as(bo, to_releases).await));
        let repository = EditUpdates { releases: Some("https://example.com/ada/polybius".into()), ..EditUpdates::default() };
        assert!(forbidden(&edit_as(bo, repository).await));
        assert!(forbidden(&edit_as(bo, moved.clone()).await));
        assert_eq!(edit_as(ada, moved).await.unwrap().0.source, elsewhere);
        let wrong = EditUpdates { source: Some("ext::sh".into()), ..EditUpdates::default() };
        assert!(matches!(edit_as(ada, wrong).await, Err(ApiError::BadRequest(_))));
        // Cy (not let): nothing.
        assert!(forbidden(&view(State(state.clone()), as_now(&state, cy).await).await));
        assert!(forbidden(&check_now(State(state.clone()), as_now(&state, cy).await).await));
        assert!(forbidden(&edit_as(cy, EditUpdates { follows: Some("v1".into()), ..EditUpdates::default() }).await));
        // Who may update is said in the updates' words.
        assert!(described(&state).await.unwrap().contains("The admins update, and so may @bo."));
        grant(&state, bo.id, false, None).await.unwrap();
        assert!(described(&state).await.unwrap().contains("Only the admins update"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_pre_live_steps_are_the_rules_own_and_count_only_as_passed_on_the_commit() {
        // The steps are read from the default rules: every numbered step before going live, the last left out.
        assert_eq!(
            pre_live_steps(),
            ["CI", "Speed against the live version", "Rehearsal", "Cleanup", "Harmonization"]
        );
        // (The migration rehearsal is left out: the update runs it itself, on the backup's copies.)
        assert!(crate::conduct::DEFAULT.contains("**Migration rehearsal:**") && RUN_BY_THE_UPDATE == ["Migration rehearsal"]);
        let target = "a1b2c3d4e5f6789012345678901234567890abcd".to_owned();
        let copy = "deadbeef12345678901234567890123456789012".to_owned();
        let hashes = vec![target.clone(), copy.clone()];
        let note = |text: &str| crate::logbook::Entry::new(crate::logbook::kind::NOTE, "Claude", text);

        // Another commit counts for nothing, nor does prose naming the steps, nor a step that failed or is pending.
        let other = note("CI: passed on 9999999\nCI, speed, migration rehearsal, rehearsal, cleanup all passed on a1b2c3d.");
        let failed = note("Rehearsal: failed on a1b2c3d (two findings)\nCleanup: pending on a1b2c3d");
        assert_eq!(missing_pre_live_steps(&[other, failed], &hashes).len(), 5);

        // "Migration rehearsal" never stands for the rehearsal, and records nothing the update waits for.
        let partial = note("Round 7, steps 1 and 3:\n- **CI: passed on `a1b2c3d`** (all green)\n- migration rehearsal: passed on a1b2c3d4.");
        assert_eq!(
            missing_pre_live_steps(std::slice::from_ref(&partial), &hashes),
            ["Speed against the live version", "Rehearsal", "Cleanup", "Harmonization"]
        );

        // The copy's commit from before it was signed counts as the commit, across entries.
        let rest = note(
            "Speed against the live version: passed on deadbeef1\nRehearsal: passed on deadbeef1\nCleanup: passed on deadbeef1",
        );
        assert_eq!(missing_pre_live_steps(&[partial.clone(), rest.clone()], &hashes), ["Harmonization"]);
        let last = note("Harmonization: passed on a1b2c3d");
        assert!(missing_pre_live_steps(&[partial, rest, last], &hashes).is_empty());
    }

    #[tokio::test]
    async fn an_agents_update_from_a_channels_repository_requires_pre_live_steps_in_its_log() {
        let _one = one_update_at_a_time().await;
        let (state, data, users) = people("updates-prelive-gate").await;
        let (ada, claude) = (&users[0], &users[3]);
        // Create a channel with a real bare git repository and make it the developer-mode update source.
        let form = Json(polybius_protocol::NewChannel {
            display_name: "Polybius".into(),
            topic: String::new(),
            icon: None,
            members: Vec::new(),
            versioning: Default::default(),
        });
        let (_, Json(channel)) =
            crate::chat::create_channel(State(state.clone()), crate::auth::CurrentUser(ada.clone()), form).await.unwrap();
        let repo = state.git.path_of(channel.id);
        let work = data.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "--quiet", "--initial-branch=dev"]);
        let push_commit = |msg: &str| {
            git(&work, &["commit", "--quiet", "--allow-empty", "-m", msg]);
            let id = git(&work, &["rev-parse", "HEAD"]);
            git(&work, &["push", "--quiet", "--force", &repo.to_string_lossy(), "dev"]);
            id
        };
        let commit1 = push_commit("feat: first");
        set(&state, Some(&repo.to_string_lossy()), Some("dev")).await;

        // Without log entries, an agent update is refused naming every step, and the line that records one.
        let refused = apply(&state, claude, Some(ada), None).await.unwrap_err();
        let ApiError::BadRequest(said) = refused else { panic!("expected BadRequest, got {refused:?}") };
        let msg = said.english();
        assert!(pre_live_steps().iter().all(|step| msg.contains(step.as_str())), "{msg}");
        assert!(msg.contains("<step>: passed on"), "{msg}");

        // CI recorded on commit1 (and a migration rehearsal, which the update runs itself): still refused for the others.
        let book = crate::logbook::Book::Channel(channel.clone());
        let record = async |text: String| {
            crate::logbook::write(&state, &book, crate::logbook::Entry::new(crate::logbook::kind::NOTE, "Claude for Ada", text))
                .await
        };
        record(format!("CI: passed on {}\nMigration rehearsal: passed on {}", &commit1[..9], &commit1[..9])).await;
        let refused = require_pre_live_log(&state, &repo.to_string_lossy(), &commit1).await.unwrap_err();
        let ApiError::BadRequest(said) = refused else { panic!("expected BadRequest, got {refused:?}") };
        let msg = said.english();
        assert!(msg.contains("these pre-live steps as passed on this commit: Speed against the live version, Rehearsal, Cleanup, Harmonization."), "{msg}");

        // The rest recorded on the copy's commit from before it was signed, which became commit1.
        let pre_signed = "cafebabe0123456789abcdef0123456789abcdef".to_owned();
        crate::work::signed::remember(&state, channel.id, &[(pre_signed.clone(), commit1.clone())]).await;
        assert_eq!(crate::work::signed::came_from(&state, channel.id, &commit1[..9]).await.as_deref(), Some(pre_signed.as_str()));
        let short = &pre_signed[..9];
        record(format!(
            "Speed against the live version: passed on {short}\nRehearsal: passed on {short}\nCleanup: passed on {short}\nHarmonization: failed on {short}"
        ))
        .await;
        assert!(require_pre_live_log(&state, &repo.to_string_lossy(), &commit1).await.is_err());
        record(format!("Harmonization: passed on {short}")).await;
        require_pre_live_log(&state, &repo.to_string_lossy(), &commit1).await.unwrap();

        // A newer commit without its own records is refused again, whether the source is a bare path or a file:// URL.
        let commit2 = push_commit("feat: second");
        assert!(require_pre_live_log(&state, &repo.to_string_lossy(), &commit2).await.is_err());
        assert!(require_pre_live_log(&state, &format!("file://{}", repo.display()), &commit2).await.is_err());
        assert!(require_pre_live_log(&state, &format!("file://localhost{}", repo.display()), &commit2).await.is_err());
        require_pre_live_log(&state, &format!("file://{}", repo.display()), &commit1).await.unwrap();

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
