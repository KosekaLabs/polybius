//! Publishing a channel's code: Polybius pushes a filtered copy of a channel's repository to a public one (a GitHub
//! repository, say), by itself after each change to a branch it publishes, and by hand. What goes out:
//!
//! - only the branches chosen (`dev` and the version branches by default): no other branch, no tag;
//! - each commit's twin (see `export`): without the team's notes and anything else the settings or the branch's
//!   `.internal` leave out, its private addresses rewritten (the server's own, by default, become GitHub's address for
//!   the person, or a neutral one), the texts the settings replace replaced in its files and message, signed again
//!   with the key of whoever committed it when it was signed;
//! - only after a scan of everything the push would send (see `scan`) found nothing that must not go out (but what the
//!   settings and the branches' `.mirror-exempt` let through); a publication by itself also waits for an admin to
//!   publish by hand once whenever that file changed (`mirror_exempt:<channel>` keeps what an admin last published
//!   with);
//! - over SSH, with a deploy key Polybius makes for the channel and keeps with its other keys (`Layout::mirror_keys`,
//!   mode 600, never shown: only its public half, to add to the repository with write access), trusting only the host
//!   key it knows (GitHub's, pinned here) or the one a head or an admin gave;
//! - never forced: what the repository holds that Polybius did not publish there stays, and the push is refused.
//!
//! It is off until a head of the workspace, or an admin, turns it on for the channel, and the first publication to a
//! repository is never made by itself: one of them confirms it, with the number of commits a dry run said would go
//! out. The heads set the rest (where to, which branches, what is left out, how addresses are rewritten, the texts
//! replaced, the words that must not go out); a change of the repository turns it off again. Everything is in the
//! settings table (`mirror:<channel>`, `mirror_published:<channel>`, `mirror_last:<channel>`,
//! `mirror_exempt:<channel>`, `mirror_trying:<channel>`, `mirror_watched:<channel>`); the twins are made in a repository of the channel's own (`Layout::mirror_repository`),
//! which remembers what each commit became.
//!
//! **The workspace's base.** An organisation usually has one place on a git host, so the heads may give the workspace
//! a base (`mirror_base` in the settings table: `git@example.com:acme/`, `ssh://git@example.com/acme/`), checked as a
//! repository's address is, in its settings or with `polybius mirror base`. With a base, **every** channel is
//! published under it: its settings name only its repository there (`repository`; its name offers one, kept as it is
//! turned on, so a rename never moves it), never an address of its own, and it goes to the base followed by that name
//! and `.git` (`derived_remote`). Without one, each channel has its repository's whole address. Giving, changing or
//! clearing the base moves each channel's settings with it (`set_base`), and a channel turned on whose repository
//! changes with it is turned off until it is turned on again and its first publication there confirmed. The base's
//! host key (`mirror_base_host_key`) is trusted by the channels under it, with their own. The workspace may have a key
//! of its own too (`workspace-<workspace>` among the same keys, made on request, only its public half ever shown), for
//! an account on the host that writes to all its repositories: a channel under the base pushes with it when there is
//! one, else with its own deploy key, as a channel with an address of its own always does.

mod export;
mod rules;
mod scan;

use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Id, 
    Channel, ChannelKind,
    access::{self, Act, Standing},
    mirror::{
        AddressRewrite, CheckMirrorBase, DEFAULT_BRANCHES, DEFAULT_EXCLUDE, DEFAULT_FALLBACK, EXEMPT_FILE, EditMirror, EditMirrorBase, Finding,
        FindingKind, ForeignRef, GITHUB, GITHUB_OF, INTERNAL_FILE, Mirror, MirrorBase, MirrorPlan, MirrorRun, MirrorSettings, PlannedBranch,
        MirrorBaseCheck, MirrorWatch, PlannedCommit, PublishMirror, Published, PublishedBranch, derived_remote,
    },
    words::{Words, words},
};

use self::rules::{Exempt, Owner, Owners, Patterns, Replacer, Rewriter};
use crate::{
    AppState,
    access::Access,
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
    work::signed::person_in,
};

/// How long after a change to a branch it publishes Polybius waits before it publishes, so a run of changes goes out
/// in one push.
const SETTLE: Duration = Duration::from_secs(30);
/// How long a push may take.
const PUSH_TIME: Duration = Duration::from_secs(10 * 60);
/// How many of a branch's new commits a dry run lists.
const LISTED: usize = 100;
/// How many files a dry run lists.
const FILES: usize = 1000;

/// GitHub's host key, as GitHub publishes it (`https://api.github.com/meta`; its fingerprint is
/// `SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU`): the only key a push to `github.com` trusts.
pub const GITHUB_HOST_KEY: &str = "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

fn settings_key(channel: Id) -> String {
    format!("mirror:{channel}")
}

fn published_key(channel: Id) -> String {
    format!("mirror_published:{channel}")
}

fn last_key(channel: Id) -> String {
    format!("mirror_last:{channel}")
}

/// The setting that keeps what a publication is pushing, from before its push until what went out is recorded: found
/// still there, the push may have gone through unrecorded (see `own_after_all`).
fn trying_key(channel: Id) -> String {
    format!("mirror_trying:{channel}")
}

/// The setting that keeps what Polybius last found in the repository a channel publishes to (see `look`).
fn watched_key(channel: Id) -> String {
    format!("mirror_watched:{channel}")
}

fn exempt_key(channel: Id) -> String {
    format!("mirror_exempt:{channel}")
}

/// The setting that keeps the workspace's base, as text (absent: none).
const BASE: &str = "mirror_base";
/// The setting that keeps the base's host key, as `known_hosts` lines (absent: none).
const BASE_HOST_KEY: &str = "mirror_base_host_key";

/// The server's host, from the address people open (`host.example`).
fn host_of(origin: &str) -> String {
    crate::repos::host_of(origin).to_lowercase()
}

/// The settings a channel's publication has until a head changes them: nowhere yet, off, `dev` and the version
/// branches, the notes left out, the server's own addresses rewritten to GitHub's for each person.
pub fn defaults(state: &AppState) -> MirrorSettings {
    let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    MirrorSettings {
        remote: String::new(),
        repository: String::new(),
        branches: owned(&DEFAULT_BRANCHES),
        exclude: owned(&DEFAULT_EXCLUDE),
        rewrites: vec![AddressRewrite {
            from: format!("*@{}", host_of(&state.public_origin)),
            to: GITHUB.to_owned(),
            party: None,
        }],
        fallback: DEFAULT_FALLBACK.to_owned(),
        replacements: Vec::new(),
        words: Vec::new(),
        allow: Vec::new(),
        host_key: String::new(),
        on: false,
    }
}

/// A JSON value kept in the settings table, if it is there and can be read.
async fn read<T: serde::de::DeserializeOwned>(state: &AppState, key: &str) -> Option<T> {
    let kept = crate::db::setting(&state.db, key).await.ok().flatten()?;
    serde_json::from_str(&kept).ok()
}

/// Keeps a JSON value in the settings table.
async fn write<T: serde::Serialize>(state: &AppState, key: &str, value: &T) -> ApiResult<()> {
    let text = serde_json::to_string(value).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, key, Some(&text)).await
}

/// How a channel's code is published, as set (the defaults until a head changes them).
pub async fn settings_of(state: &AppState, channel: Id) -> MirrorSettings {
    read(state, &settings_key(channel)).await.unwrap_or_else(|| defaults(state))
}

/// Names, by their id, the party each `github:username` rule kept before rules named theirs means (see
/// `AddressRewrite::party`): whoever has that username now, as such a rule was read, so that from then on it follows
/// them through renames. At every start, before anyone is renamed; a workspace whose rules could not be read or kept
/// is tried again at the next.
pub async fn settle(install: &crate::workspaces::Installation) {
    for state in install.all() {
        match name_parties(&state).await {
            Ok(0) => {}
            Ok(changed) => tracing::info!("The publication rules of {changed} channels now name their parties by their id"),
            Err(problem) => tracing::warn!(
                "The publication rules of workspace {} could not name their parties (the next start tries again): {problem}",
                state.workspace.id
            ),
        }
    }
}

/// Names the parties of the rules of `state`'s channels that name none (see `settle`). How many channels' rules
/// changed.
async fn name_parties(state: &AppState) -> Result<usize, String> {
    let _one = CHANGES.lock().await;
    let users = crate::auth::all_users(&state.db).await.map_err(|e| format!("{e:?}"))?;
    let parties: Vec<(Id, &str)> = users.iter().map(|u| (u.id, u.username.as_str())).collect();
    let mut changed = 0;
    for channel in set_channels(state).await? {
        let key = settings_key(channel);
        let Some(mut settings) = read::<MirrorSettings>(state, &key).await else { continue };
        if rules::with_parties(&mut settings.rewrites, &parties) {
            write(state, &key, &settings).await.map_err(|e| format!("{e:?}"))?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// `settings` as shown: each rewrite naming someone by their id (see `AddressRewrite::party`) names them by their
/// username now, whatever they were called when it was kept.
async fn as_shown(state: &AppState, mut settings: MirrorSettings) -> MirrorSettings {
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    for rule in &mut settings.rewrites {
        if let Some(user) = rule.party.and_then(|party| users.iter().find(|u| u.id == party)) {
            rule.to = format!("{GITHUB_OF}{}", user.username.to_lowercase());
        }
    }
    settings
}

/// Where a channel's code was last published.
pub async fn published_of(state: &AppState, channel: Id) -> Option<Published> {
    read(state, &published_key(channel)).await
}

/// Keeps how the last publication, or the last try, went.
async fn keep_last(state: &AppState, channel: Id, ok: bool, said: &str) {
    let run = MirrorRun { at: crate::db::now(), ok, said: said.to_owned() };
    if let Err(e) = write(state, &last_key(channel), &run).await {
        tracing::warn!("Could not keep how publishing channel {channel} went: {e}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The deploy key.

/// One key is made at a time.
static KEYS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn deploy_key(layout: &Layout, channel: Id) -> PathBuf {
    layout.mirror_keys().join(channel.to_string())
}

/// The workspace's key, among the channels' deploy keys (a channel's is named by its identifier alone).
fn workspace_key(state: &AppState) -> PathBuf {
    state.layout.mirror_keys().join(format!("workspace-{}", state.workspace.id))
}

/// The public half of the key kept at `key` (beside it, `.pub`), if it is there.
fn public_half(key: &FsPath) -> Option<String> {
    if !key.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(key.with_extension("pub")).ok()?;
    Some(text.trim().to_owned()).filter(|k| !k.is_empty())
}

/// The public half of a channel's deploy key, if it has one.
pub fn public_key(layout: &Layout, channel: Id) -> Option<String> {
    public_half(&deploy_key(layout, channel))
}

/// The public half of the workspace's key, if it has one.
pub fn workspace_public_key(state: &AppState) -> Option<String> {
    public_half(&workspace_key(state))
}

/// Makes a new deploy key for `channel` (the one before, if any, goes: the repository needs the new one), as `by`
/// asks; the channel's log says so. Answers its public half.
pub async fn make_key(state: &AppState, channel: &Channel, by: &str) -> Result<String, String> {
    let key = deploy_key(&state.layout, channel.id);
    make_key_at(state, &key, &format!("polybius publishes {}", channel.name)).await?;
    note(state, channel, by, "Made a new deploy key: the repository needs it, the one before no longer works.".into()).await;
    public_key(&state.layout, channel.id).ok_or_else(|| "the new key is not where it should be".to_owned())
}

/// Makes a new key for the workspace (the one before, if any, goes: the account on the host needs the new one), as
/// `by` asks; the workspace's log says so. Answers its public half.
pub async fn make_workspace_key(state: &AppState, by: &str) -> Result<String, String> {
    let key = workspace_key(state);
    make_key_at(state, &key, &format!("polybius publishes for {}", state.workspace.slug())).await?;
    let text = "Made a new key for the workspace's publishing: the account on the host needs it, the one before no \
                longer works."
        .to_owned();
    crate::logbook::write_workspace(state, crate::logbook::Entry::new(crate::logbook::kind::PUBLISHING, by, text)).await;
    workspace_public_key(state).ok_or_else(|| "the new key is not where it should be".to_owned())
}

/// Makes a new key at `key` among the publishing keys (mode 600, its public half beside it), in place of the one there.
async fn make_key_at(state: &AppState, key: &FsPath, comment: &str) -> Result<(), String> {
    let _one = KEYS.lock().await;
    let layout = &state.layout;
    let folder = layout.mirror_keys();
    crate::signing::private_folder(&layout.keys())
        .and_then(|()| crate::signing::private_folder(&folder))
        .map_err(|e| format!("could not make the keys' folder: {e}"))?;
    let name = key.file_name().unwrap_or_default().to_string_lossy();
    let new = folder.join(format!(".new-{name}-{}", std::process::id()));
    let new_public = new.with_extension("pub");
    let _ = std::fs::remove_file(&new);
    let _ = std::fs::remove_file(&new_public);
    let made = crate::signing::keygen()
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(&new)
        .output()
        .await
        .map_err(|e| format!("{} could not run: {e}", crate::signing::program().display()))?;
    if !made.status.success() {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&new_public);
        return Err(format!("ssh-keygen failed: {}", String::from_utf8_lossy(&made.stderr).trim()));
    }
    let placed = (|| {
        crate::signing::set_mode(&new, 0o600)?;
        crate::signing::set_mode(&new_public, 0o644)?;
        std::fs::rename(&new_public, key.with_extension("pub"))?;
        std::fs::rename(&new, key)
    })();
    placed.map_err(|e| {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&new_public);
        format!("could not keep the new key: {e}")
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// Where it goes.

/// Where a publication goes: a host over SSH, or a folder on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Remote {
    Ssh(String),
    Folder(PathBuf),
}

/// What a remote's address is, checked: an SSH address or a folder outside Polybius's own.
fn remote_of(layout: &Layout, given: &str) -> Result<Remote, String> {
    let checked = crate::updates::checked_source(given)?;
    let over_ssh =
        || "Publishing goes over SSH, with the deploy key: give the repository's SSH address (git@github.com:Org/repo.git).";
    if let Some(path) = checked.strip_prefix("file://").or_else(|| checked.starts_with('/').then_some(checked.as_str())) {
        let path = PathBuf::from(path);
        if layout.overlaps(&path) {
            return Err("Polybius does not publish into its own folders.".into());
        }
        return Ok(Remote::Folder(path));
    }
    if let Some(rest) = checked.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = host.split(':').next().unwrap_or(host).trim_matches(['[', ']']);
        return if host.is_empty() { Err(over_ssh().into()) } else { Ok(Remote::Ssh(host.to_lowercase())) };
    }
    if checked.contains("://") {
        return Err(over_ssh().into());
    }
    // `user@host:path`.
    let (before, _) = checked.split_once(':').ok_or_else(over_ssh)?;
    let host = before.rsplit('@').next().unwrap_or(before);
    if host.is_empty() { Err(over_ssh().into()) } else { Ok(Remote::Ssh(host.to_lowercase())) }
}

/// A remote's address as kept (empty: nowhere).
pub fn clean_remote(layout: &Layout, given: &str) -> Result<String, String> {
    let given = given.trim();
    if given.is_empty() {
        return Ok(String::new());
    }
    remote_of(layout, given)?;
    Ok(given.to_owned())
}

/// A base's address as kept (empty: none): where the repositories of the workspace's channels are on a git host, up to
/// where a repository's name starts (it ends in `/` or `:`; a `/` is added to one that does not). Checked as the
/// address of a repository under it is.
pub fn clean_base(layout: &Layout, given: &str) -> Result<String, Words> {
    let given = given.trim();
    if given.is_empty() {
        return Ok(String::new());
    }
    if given.trim_end_matches('/').ends_with(".git") {
        return Err(words(
            "A base is where the workspace's repositories are, before a repository's name (git@example.com:acme/): this \
             is one repository's address.",
        ));
    }
    let base = if given.ends_with(['/', ':']) { given.to_owned() } else { format!("{given}/") };
    remote_of(layout, &derived_remote(&base, "repository")).map_err(Words::from)?;
    Ok(base)
}

/// The workspace's base, as kept (empty: none).
pub async fn base_of(state: &AppState) -> String {
    crate::db::setting(&state.db, BASE).await.ok().flatten().unwrap_or_default()
}

/// What the workspace gives the publications under its base: the base, its host key, and whether it has a key.
struct Base {
    address: String,
    host_key: String,
    has_key: bool,
}

async fn workspace_base(state: &AppState) -> Base {
    Base {
        address: base_of(state).await,
        host_key: crate::db::setting(&state.db, BASE_HOST_KEY).await.ok().flatten().unwrap_or_default(),
        has_key: workspace_public_key(state).is_some(),
    }
}

/// The name of a channel's repository under the workspace's base: the one chosen (kept as it is turned on), else the
/// one its name offers (`repository_name_of`).
fn repository_of(settings: &MirrorSettings, channel: &Channel) -> String {
    if settings.repository.is_empty() { suggested(channel) } else { settings.repository.clone() }
}

/// The repository's name a channel's name offers under the base.
fn suggested(channel: &Channel) -> String {
    let name = if channel.display_name.is_empty() { &channel.name } else { &channel.display_name };
    polybius_protocol::mirror::repository_name_of(name)
}

/// The key a publication pushes with: the channel's deploy key, or the workspace's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Channel,
    Workspace,
}

/// A channel's publication as it goes out: its settings with where it goes and the host keys it trusts settled (never
/// kept that way: what is kept is what the heads set), and the key it pushes with.
struct Going {
    settings: MirrorSettings,
    key: Key,
}

/// Settles where the publication of `channel` set as `settings` goes: with a base, under it (every channel: see
/// `repository_of`), trusting the base's host key too, with the workspace's key if it has one; without one, to its own
/// address with its own deploy key, or nowhere yet.
fn aim(mut settings: MirrorSettings, channel: &Channel, base: &Base) -> Going {
    let mut key = Key::Channel;
    if !base.address.is_empty() {
        settings.remote = derived_remote(&base.address, &repository_of(&settings, channel));
        if !base.host_key.is_empty() {
            settings.host_key = format!("{}\n{}", settings.host_key, base.host_key).trim().to_owned();
        }
        if base.has_key {
            key = Key::Workspace;
        }
    }
    Going { settings, key }
}

/// A channel's publication as it goes out now.
async fn going(state: &AppState, channel: &Channel) -> Going {
    aim(settings_of(state, channel.id).await, channel, &workspace_base(state).await)
}

/// A word for the shell: in single quotes.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The SSH command a push to `host` runs (`GIT_SSH_COMMAND`): with the channel's deploy key only, trusting only the
/// host key known for it, never asking anything. The hosts' keys are written next to the deploy key.
fn ssh_command(layout: &Layout, channel: Id, host: &str, settings: &MirrorSettings) -> Result<String, String> {
    let key = deploy_key(layout, channel);
    if !key.is_file() {
        return Err("This channel has no deploy key yet: a head or an admin makes it, then adds it to the repository.".into());
    }
    ssh_with(layout, channel, host, &key, &settings.host_key)
}

/// `ssh_command`, with the key at `key` (the channel's deploy key, or the workspace's) and the host keys given.
fn ssh_with(layout: &Layout, channel: Id, host: &str, key: &FsPath, host_keys: &str) -> Result<String, String> {
    if !key.is_file() {
        return Err("The key this channel is published with is gone: a head makes it again.".into());
    }
    let mut known: Vec<String> = host_keys.lines().map(str::to_owned).filter(|l| !l.trim().is_empty()).collect();
    if host == "github.com" {
        known.push(GITHUB_HOST_KEY.to_owned());
    }
    if known.is_empty() {
        return Err(format!("Polybius knows no host key for {host}: a head or an admin gives it (a line of known_hosts)."));
    }
    let hosts = layout.mirror_keys().join(format!("{channel}.known_hosts"));
    std::fs::write(&hosts, known.join("\n") + "\n").map_err(|e| format!("could not write the hosts' keys: {e}"))?;
    Ok(format!(
        "ssh -F /dev/null -i {} -o IdentitiesOnly=yes -o IdentityAgent=none -o UserKnownHostsFile={} \
         -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o BatchMode=yes \
         -o ConnectTimeout=30",
        quoted(&key.to_string_lossy()),
        quoted(&hosts.to_string_lossy())
    ))
}

// ---------------------------------------------------------------------------------------------------------------------
// Who is who.

/// Whom the addresses belong to, and whose keys sign: whose each address was when (see `contributions::Authors`), who
/// each party is (their username, GitHub's address for them if they linked their account), and the key of each party
/// who signs, if Polybius keeps one.
async fn people(state: &AppState) -> (Owners, HashMap<Id, PathBuf>) {
    let (users, mut authors) = crate::contributions::Authors::read(state).await;
    let mut parties = HashMap::new();
    let mut signers = HashMap::new();
    for user in users {
        let choices = crate::signing::choices(state, &user).await;
        authors.chose(&user, &choices);
        let github = match (&user.github_login, user.github_id) {
            (Some(login), Some(id)) => Some(format!("{id}+{login}@users.noreply.github.com")),
            _ => None,
        };
        parties.insert(user.id, Owner { username: user.username.clone(), github });
        if choices.sign && crate::signing::public_key(&state.layout, user.id).is_some() {
            signers.insert(user.id, crate::signing::private_key(&state.layout, user.id));
        }
    }
    (Owners::new(authors, parties), signers)
}

// ---------------------------------------------------------------------------------------------------------------------
// Making the copy.

/// One run at a time for each channel.
static RUNS: LazyLock<std::sync::Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

fn run_lock(channel: Id) -> Arc<tokio::sync::Mutex<()>> {
    let mut runs = RUNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(runs.entry(channel).or_default())
}

/// The channel `id`, if it is a channel whose repository is hosted here.
async fn hosted(state: &AppState, id: Id) -> ApiResult<Channel> {
    let channel = crate::chat::channel_by_id(&state.db, id)
        .await?
        .filter(|c| c.kind == ChannelKind::Channel)
        .ok_or_else(|| ApiError::NotFound("This channel does not exist.".into()))?;
    if channel.repository.is_none() {
        return Err(ApiError::NotFound("This channel has no repository hosted here.".into()));
    }
    Ok(channel)
}

/// Runs git in a repository, failing with what it said.
async fn git(state: &AppState, repo: &FsPath, args: &[&str], input: Option<Vec<u8>>) -> Result<String, String> {
    let ran = state.git.run(repo, args, input, 256 << 20).await.map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git {} failed: {}", args.first().unwrap_or(&""), ran.stderr.trim()));
    }
    Ok(ran.text())
}

/// A text, in short (what the branches' `.internal` said when the twins were made).
fn short_print(text: &str) -> String {
    crate::ids::sha256_hex(text)
}

/// What the twins are made from, in short: what is left out, how addresses are rewritten, the texts replaced, whose
/// each address is and which key signs for it.
fn fingerprint(settings: &MirrorSettings, owners: &Owners, signers: &HashMap<Id, PathBuf>) -> String {
    let owned = owners.print();
    let mut keys: Vec<String> = signers
        .iter()
        .map(|(a, key)| format!("{a} {}", std::fs::read_to_string(key.with_extension("pub")).unwrap_or_default().trim()))
        .collect();
    keys.sort();
    let mut given = serde_json::json!([settings.exclude, settings.rewrites, settings.fallback, owned, keys]);
    // (Without replacements, what it was before there were any.)
    if !settings.replacements.is_empty() {
        given.as_array_mut().into_iter().for_each(|a| a.push(serde_json::json!(settings.replacements)));
    }
    crate::ids::sha256_hex(given.to_string())
}

/// The copy made, ready to push: its repository, each branch published with its tip there, and with its tip in the
/// channel's repository.
struct Made {
    repo: PathBuf,
    branches: Vec<(String, String)>,
    sources: Vec<(String, String)>,
}

/// Whether what was published went to the repository the settings name now.
fn published_here<'a>(published: Option<&'a Published>, settings: &MirrorSettings) -> Option<&'a Published> {
    published.filter(|p| p.remote == settings.remote)
}

/// What was last published to `remote`, now or before another repository took its place.
fn published_to<'a>(published: Option<&'a Published>, remote: &str) -> Option<&'a Published> {
    let published = published?;
    if published.remote == remote { Some(published) } else { published.earlier.iter().find(|p| p.remote == remote) }
}

/// The record of a publication to `remote` leaving `branches` there, after `before` (the record kept so far): what
/// went to another repository before is kept in its `earlier`.
fn recorded(before: Option<Published>, remote: &str, branches: Vec<PublishedBranch>) -> Published {
    let mut earlier = Vec::new();
    if let Some(mut before) = before {
        earlier = std::mem::take(&mut before.earlier);
        if before.remote != remote {
            earlier.push(before);
        }
    }
    earlier.retain(|p| p.remote != remote);
    Published { remote: remote.to_owned(), at: crate::db::now(), branches, earlier }
}

/// Makes the copy: brings the channel's branches into its repository, makes the twins of their commits that have none
/// (all of them anew while nothing was published to this repository yet, so a dry run always shows what would go out
/// from nothing), and points its branches at their tips' twins.
async fn make(
    state: &AppState,
    channel: &Channel,
    settings: &MirrorSettings,
    published: Option<&Published>,
) -> Result<Made, String> {
    let source = state.git.path_of(channel.id);
    if !source.join("HEAD").is_file() {
        return Err("This channel has no repository hosted here.".into());
    }
    let repo = state.layout.mirror_repository(channel).ok_or("This channel has no folder of its own.")?;
    if !repo.join("HEAD").is_file() {
        let format = git(state, &source, &["rev-parse", "--show-object-format"], None).await?;
        let parent = repo.parent().ok_or("This channel has no folder of its own.")?;
        std::fs::create_dir_all(parent).map_err(|e| format!("could not make the copy's folder: {e}"))?;
        let mut command = state.git.command();
        command.args(["init", "--bare", "--quiet", &format!("--object-format={}", format.trim())]).arg(&repo);
        let made = command.output().await.map_err(|e| format!("git could not start: {e}"))?;
        if !made.status.success() {
            return Err(format!("git init failed: {}", String::from_utf8_lossy(&made.stderr).trim()));
        }
        // (Its twins stay, whatever no branch points to any more.)
        git(state, &repo, &["config", "gc.auto", "0"], None).await?;
    }
    let source_path = source.to_string_lossy().into_owned();
    git(state, &repo, &["fetch", "--quiet", "--no-tags", "--prune", &source_path, "+refs/heads/*:refs/internal/*"], None)
        .await?;
    let listed = git(state, &repo, &["for-each-ref", "--format=%(refname)%00%(objectname)", "refs/internal"], None).await?;
    let chosen: Vec<(String, String)> = listed
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .filter_map(|(name, id)| Some((name.strip_prefix("refs/internal/")?.to_owned(), id.to_owned())))
        .filter(|(name, _)| rules::branch_chosen(&settings.branches, name))
        .collect();
    if chosen.is_empty() {
        return Err(format!("No branch of the repository is among those published ({}).", settings.branches.join(", ")));
    }
    // What the published branches' `.internal` name now is left out of every commit, those made before it named them
    // too (else an older version of a file it names would go out); each commit's own `.internal` adds to it.
    let mut internal = String::new();
    for (_, tip) in &chosen {
        let at = format!("{tip}:{}", polybius_protocol::mirror::INTERNAL_FILE);
        if let Ok(text) = git(state, &repo, &["cat-file", "blob", &at], None).await {
            internal.push_str(&text);
            internal.push('\n');
        }
    }
    let exclude = Patterns::parse(&settings.exclude)?.with(&Patterns::from_file(&internal));
    let replacer = Replacer::new(&settings.replacements)?;
    let (owners, signers) = people(state).await;
    // What the twins are made from: published, they stand whatever changes (the new rules apply to what comes next);
    // until then, they are made again whenever it changed.
    let made_from = format!("{}\n{}", fingerprint(settings, &owners, &signers), short_print(&internal));
    let kept = std::fs::read_to_string(repo.join("polybius-made-from")).unwrap_or_default();
    let twins = if published_here(published, settings).is_some() || kept.trim() == made_from {
        export::remembered(&repo)
    } else {
        export::Twins::new()
    };
    let rewriter = Rewriter::new(settings.rewrites.clone(), settings.fallback.clone(), owners);
    let tips: Vec<String> = chosen.iter().map(|(_, id)| id.clone()).collect();
    let sha256 = tips.first().is_some_and(|t| t.len() == 64);
    let mut exporter = export::Exporter::start(&state.git, &repo, &exclude, &rewriter, &replacer, &signers, twins, sha256)?;
    for (id, _) in export::in_order(&state.git, &repo, &tips).await? {
        if !exporter.twins.contains_key(&id) {
            exporter.export(&id).await?;
        }
    }
    export::remember(&repo, &exporter.twins).map_err(|e| format!("could not remember the twins: {e}"))?;
    std::fs::write(repo.join("polybius-made-from"), &made_from).map_err(|e| format!("could not remember the twins: {e}"))?;
    let mut branches = Vec::new();
    let mut updates = String::new();
    let sources = chosen.clone();
    for (name, tip) in chosen {
        if let Some(Some(twin)) = exporter.twins.get(&tip) {
            updates.push_str(&format!("update refs/heads/{name} {twin}\n"));
            branches.push((name, twin.clone()));
        }
    }
    // (The branches no longer published go.)
    let held = git(state, &repo, &["for-each-ref", "--format=%(refname)", "refs/heads"], None).await?;
    for gone in held.lines().filter(|r| !branches.iter().any(|(name, _)| r.strip_prefix("refs/heads/") == Some(name.as_str())))
    {
        updates.push_str(&format!("delete {gone}\n"));
    }
    git(state, &repo, &["update-ref", "--stdin"], Some(updates.into_bytes())).await?;
    Ok(Made { repo, branches, sources })
}

/// What the branches published let through the scan: the rules of their `.mirror-exempt` at their tips in the
/// channel's repository, together (see `rules::Exempt::rules`).
async fn exempt_rules(state: &AppState, made: &Made) -> Vec<String> {
    let mut text = String::new();
    for (_, tip) in &made.sources {
        let at = format!("{tip}:{EXEMPT_FILE}");
        if let Ok(ran) = state.git.run(&made.repo, &["cat-file", "blob", &at], None, 1 << 20).await
            && ran.ok
            && !ran.truncated
        {
            text.push_str(&ran.text());
            text.push('\n');
        }
    }
    Exempt::rules(&text)
}

/// The rules let through, in short (what an admin publishing by hand stands for).
fn exempt_print(rules: &[String]) -> String {
    crate::ids::sha256_hex(rules.join("\n"))
}

/// What publishing now would do, and the copy made for it.
async fn plan(state: &AppState, channel: &Channel, settings: &MirrorSettings) -> Result<(MirrorPlan, Made), String> {
    let published = published_of(state, channel.id).await;
    let made = make(state, channel, settings, published.as_ref()).await?;
    let here = published_here(published.as_ref(), settings);
    // What the repository holds already, of what was published there (and is still in the copy).
    let mut known = Vec::new();
    for branch in here.map(|p| p.branches.as_slice()).unwrap_or_default() {
        if state.git.kind_of(&made.repo, &branch.commit).await.as_deref() == Some("commit") && !known.contains(&branch.commit) {
            known.push(branch.commit.clone());
        }
    }
    let not_known: String = known.iter().map(|k| format!("^{k}\n")).collect();
    let mut objects = export::Objects::start(&state.git, &made.repo)?;
    let mut branches = Vec::new();
    for (name, tip) in &made.branches {
        let from = here.and_then(|p| p.branches.iter().find(|b| &b.name == name)).map(|b| b.commit.clone());
        if from.as_deref() == Some(tip.as_str()) {
            continue;
        }
        let input = format!("{tip}\n{not_known}");
        let total: u64 = git(state, &made.repo, &["rev-list", "--count", "--stdin"], Some(input.clone().into_bytes()))
            .await?
            .trim()
            .parse()
            .unwrap_or(0);
        let listed =
            git(state, &made.repo, &["rev-list", &format!("--max-count={LISTED}"), "--stdin"], Some(input.into_bytes()))
                .await?;
        let mut commits = Vec::new();
        for id in listed.lines() {
            let raw = objects.commit(id).await?;
            let message = String::from_utf8_lossy(&raw.message);
            let author = raw.field("author").unwrap_or_default();
            commits.push(PlannedCommit {
                id: id.to_owned(),
                summary: message.lines().next().unwrap_or_default().to_owned(),
                author: person_in(&author).map(|(name, _, _)| name.to_owned()).unwrap_or_default(),
                signed: raw.fields.iter().any(|(k, _)| k == "gpgsig" || k == "gpgsig-sha256"),
            });
        }
        branches.push(PlannedBranch { name: name.clone(), from, to: tip.clone(), commits, total, findings: 0 });
    }
    let moving: Vec<String> = branches.iter().map(|b| b.to.clone()).collect();
    let commits = if moving.is_empty() {
        0
    } else {
        let input: String = moving.iter().map(|t| format!("{t}\n")).collect::<String>() + &not_known;
        git(state, &made.repo, &["rev-list", "--count", "--stdin"], Some(input.into_bytes())).await?.trim().parse().unwrap_or(0)
    };
    let files_of = made.branches.iter().find(|(n, _)| n == "dev").or_else(|| made.branches.first()).cloned();
    let (files, files_total) = match &files_of {
        Some((_, tip)) => {
            let listed = git(state, &made.repo, &["ls-tree", "-r", "-z", "--name-only", tip], None).await?;
            let all: Vec<&str> = listed.split('\0').filter(|f| !f.is_empty()).collect();
            (all.iter().take(FILES).map(|f| (*f).to_owned()).collect(), all.len() as u64)
        }
        None => (Vec::new(), 0),
    };
    let (owners, _) = people(state).await;
    let exempt = exempt_rules(state, &made).await;
    let exempt_new = !exempt.is_empty()
        && crate::db::setting(&state.db, &exempt_key(channel.id)).await.ok().flatten() != Some(exempt_print(&exempt));
    let rules = scan::Rules {
        exclude: Patterns::parse(&settings.exclude)?,
        allow: Patterns::parse(&settings.allow)?,
        words: settings.words.clone(),
        rewriter: Rewriter::new(settings.rewrites.clone(), settings.fallback.clone(), owners),
        exempt: Exempt::parse(&exempt),
    };
    let found = if moving.is_empty() {
        scan::Found::default()
    } else {
        scan::scan(&state.git, &made.repo, &moving, &known, &rules).await?
    };
    // (Which branches what was found is in: each holds back only itself. One branch moving holds all that was found.)
    if found.total > 0 {
        if let [only] = branches.as_mut_slice() {
            only.findings = found.total;
        } else {
            for branch in &mut branches {
                let tip = std::slice::from_ref(&branch.to);
                branch.findings = scan::scan(&state.git, &made.repo, tip, &known, &rules).await?.total;
            }
        }
    }
    let plan = MirrorPlan {
        remote: settings.remote.clone(),
        first: here.is_none(),
        branches,
        commits,
        files_of: files_of.map(|(name, _)| name),
        files,
        files_total,
        findings: found.shown,
        findings_total: found.total,
        exempt,
        exempt_new,
    };
    Ok((plan, made))
}

/// A dry run: what publishing now would push, and the scan of it. Nothing leaves the server.
pub async fn dry_run(state: &AppState, channel: &Channel) -> Result<MirrorPlan, String> {
    let lock = run_lock(channel.id);
    let _one = lock.lock().await;
    let settings = going(state, channel).await.settings;
    if settings.remote.is_empty() {
        return Err("Give the repository's address first.".into());
    }
    plan(state, channel, &settings).await.map(|(plan, _)| plan)
}

/// A finding, in words, for a refusal.
fn finding_words(finding: &Finding) -> String {
    let place = match (&finding.path, finding.line, &finding.commit) {
        (Some(path), Some(line), _) => format!("{path}, line {line}"),
        (Some(path), None, _) => path.clone(),
        (None, _, Some(commit)) => format!("commit {}", &commit[..commit.len().min(7)]),
        _ => String::new(),
    };
    let what = finding.what.trim_end_matches('.');
    if place.is_empty() { what.to_owned() } else { format!("{what} ({place})") }
}

/// What git said when a push with `key` failed, in words.
fn push_failed(said: &str, key: Key) -> String {
    let lower = said.to_lowercase();
    if (lower.contains("permission denied") || lower.contains("publickey")) && key == Key::Workspace {
        "The repository refused the workspace's key: the account that holds it on the host needs write access to the \
         repository."
            .into()
    } else if lower.contains("permission denied") || lower.contains("publickey") {
        "The repository refused the deploy key: add it to the repository with write access (on GitHub: Settings, Deploy \
         keys, Add deploy key, Allow write access)."
            .into()
    } else if lower.contains("host key verification failed") || lower.contains("host key") {
        "The repository's host did not show the host key Polybius knows for it: nothing was pushed.".into()
    } else if lower.contains("rejected") || lower.contains("fetch first") || lower.contains("non-fast-forward") {
        "The repository holds commits Polybius did not publish there, and Polybius never overwrites them: nothing was \
         pushed. Empty the repository, or publish to another."
            .into()
    } else {
        let last = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it gave no reason");
        format!("The push failed: {}", last.trim())
    }
}

/// Sets how git reaches the remote a publication goes to: over SSH with its key, trusting only the host keys known
/// for it; a folder on the server, never over SSH.
fn reach(state: &AppState, channel: Id, going: &Going, command: &mut tokio::process::Command) -> Result<(), String> {
    let settings = &going.settings;
    match remote_of(&state.layout, &settings.remote)? {
        Remote::Ssh(host) => {
            let ssh = match going.key {
                Key::Channel => ssh_command(&state.layout, channel, &host, settings)?,
                Key::Workspace => ssh_with(&state.layout, channel, &host, &workspace_key(state), &settings.host_key)?,
            };
            command.env("GIT_SSH_COMMAND", ssh);
        }
        Remote::Folder(_) => {
            command.env("GIT_SSH_COMMAND", "false");
        }
    }
    Ok(())
}

/// Pushes the copy's branches that move to the remote, never forced.
async fn push(state: &AppState, channel: Id, going: &Going, made: &Made, moving: &[String]) -> Result<(), String> {
    let settings = &going.settings;
    let mut command = state.git.command();
    command.arg("--git-dir").arg(&made.repo).args(["push", "--porcelain", "--quiet", &settings.remote]);
    for name in moving {
        command.arg(format!("refs/heads/{name}:refs/heads/{name}"));
    }
    reach(state, channel, going, &mut command)?;
    let output = match tokio::time::timeout(PUSH_TIME, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Err(format!("git could not start: {e}")),
        Err(_) => return Err("The push took too long, and was stopped.".into()),
    };
    if output.status.success() {
        return Ok(());
    }
    let said = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    tracing::warn!("Publishing channel {channel} failed: {}", said.trim());
    Err(push_failed(&said, going.key))
}

/// Who publishes: a person, by hand in the app; someone at the server's command line; or Polybius on its own, once
/// commits came in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By<'a> {
    Person(&'a str),
    CommandLine,
    Itself,
}

impl By<'_> {
    /// Who, as the channel's log names them.
    fn who(self) -> String {
        match self {
            By::Person(name) => name.to_owned(),
            By::CommandLine => COMMAND_LINE.to_owned(),
            By::Itself => "Polybius".to_owned(),
        }
    }

    /// How, in a few words.
    fn how(self) -> &'static str {
        match self {
            By::Person(_) => "by hand, in the app",
            By::CommandLine => "from the server's command line (`polybius mirror publish`)",
            By::Itself => "on its own, once commits came in",
        }
    }
}

/// Who the channel's log names for what was done at the server's command line.
const COMMAND_LINE: &str = "The server's command line";

/// Writes in the channel's log (and the server's own) what was done to its publication.
async fn note(state: &AppState, channel: &Channel, who: &str, text: String) {
    tracing::info!("#{} ({who}): {text}", channel.name);
    let entry = crate::logbook::Entry::new(crate::logbook::kind::PUBLISHING, who, text);
    crate::logbook::write(state, &crate::logbook::Book::of(channel), entry).await;
}

/// Publishes a channel's code now: refused while it is off, for the first publication to a repository unless a head or
/// an admin confirms it (`admin`: one of them asks, and `confirmed` the number of commits the dry run said), and if the
/// scan finds anything. Answers what it did; what it did or why it did not is kept as the last run, and written in the
/// channel's log (every push, and every refusal but one Polybius met on its own for the same reason as the last time).
/// Once it pushed, it looks at the repository (see `look`).
pub async fn publish(state: &AppState, channel: &Channel, by: By<'_>, admin: bool, confirmed: Option<u64>) -> Result<String, String> {
    if crate::inert() {
        return Err("This server runs inert (a rehearsal): it publishes nothing.".into());
    }
    let lock = run_lock(channel.id);
    let one = lock.lock().await;
    let before: Option<MirrorRun> = read(state, &last_key(channel.id)).await;
    let record = published_of(state, channel.id).await;
    let done = publish_now(state, channel, admin, confirmed).await;
    match &done {
        Ok(said) => keep_last(state, channel.id, true, said).await,
        Err(said) => keep_last(state, channel.id, false, said).await,
    }
    let pushed = published_of(state, channel.id).await != record;
    let again = matches!((&before, &done), (Some(b), Err(said)) if !b.ok && refusal(&b.said) == refusal(said));
    if pushed || (done.is_err() && !(by == By::Itself && again)) {
        let said = match &done {
            Ok(said) | Err(said) => said,
        };
        let how = by.how();
        let text = if pushed { format!("Published {how}. {said}") } else { format!("Not published ({how}): {said}") };
        note(state, channel, &by.who(), text).await;
    }
    drop(one);
    if pushed {
        look(state, channel).await;
    }
    done
}

async fn publish_now(state: &AppState, channel: &Channel, admin: bool, confirmed: Option<u64>) -> Result<String, String> {
    let going = going(state, channel).await;
    let settings = &going.settings;
    if !settings.on {
        return Err("Publishing is off for this channel: a head or an admin turns it on first.".into());
    }
    if settings.remote.is_empty() {
        return Err("Give the repository's address first.".into());
    }
    let published = published_of(state, channel.id).await;
    let first = published_here(published.as_ref(), settings).is_none();
    if first && !admin {
        return Err("The first publication to a repository is a head's or an admin's to confirm.".into());
    }
    let (plan, made) = plan(state, channel, settings).await?;
    if first {
        match confirmed {
            Some(n) if n == plan.commits => {}
            Some(n) => {
                return Err(format!(
                    "The dry run said {n} commits, and {} would go out now: look at the dry run again.",
                    plan.commits
                ));
            }
            None => {
                return Err(format!(
                    "This is the first publication to {}: it pushes {} commits. Confirm it with that number.",
                    settings.remote, plan.commits
                ));
            }
        }
    }
    // (What the scan found holds back the branches it is in; the first publication goes out whole or not at all.)
    let held: Vec<&PlannedBranch> = plan.branches.iter().filter(|b| first || b.findings > 0).collect();
    let refused = (plan.findings_total > 0).then(|| {
        let first_found = plan.findings.first().map(finding_words).unwrap_or_default();
        let names: Vec<&str> = held.iter().map(|b| b.name.as_str()).collect();
        format!(
            "the scan found {} things that must not go out (in {}), the first: {first_found}. A dry run lists them.",
            plan.findings_total,
            names.join(", ")
        )
    });
    // (A scan that found something without telling in which branch holds them all back.)
    if let Some(refused) = &refused
        && (held.len() == plan.branches.len() || held.is_empty())
    {
        return Err(format!("Nothing was published: {refused}"));
    }
    if plan.exempt_new && !admin {
        return Err(format!(
            "Nothing was published: what a branch's {EXEMPT_FILE} lets through the scan changed, and a head or an admin \
             publishes by hand once after a dry run."
        ));
    }
    // (What a head or an admin published with, they let through.)
    let approve = async || {
        if !admin {
            return Ok(());
        }
        let print = exempt_print(&plan.exempt);
        crate::db::set_setting(&state.db, &exempt_key(channel.id), Some(&print)).await.map_err(|e| e.to_string())
    };
    if plan.branches.is_empty() {
        approve().await?;
        return Ok(format!("Nothing new to publish to {}.", settings.remote));
    }
    let going_out: Vec<&PlannedBranch> = plan.branches.iter().filter(|b| refused.is_none() || b.findings == 0).collect();
    let moving: Vec<String> = going_out.iter().map(|b| b.name.clone()).collect();
    let pushing: Vec<PublishedBranch> =
        going_out.iter().map(|b| PublishedBranch { name: b.name.clone(), commit: b.to.clone() }).collect();
    // (Turned off, or sent elsewhere, while it was made ready: nothing goes out.)
    let still = self::going(state, channel).await.settings;
    if !still.on || still.remote != settings.remote {
        return Err("Its publication was turned off, or sent elsewhere, while it was made ready: nothing was pushed.".into());
    }
    // (What is being pushed is kept first: a push the host took though git did not say so, or whose record could not be
    // written, is then known as Polybius's own when the repository is looked at.)
    let trying = Published { remote: settings.remote.clone(), at: crate::db::now(), branches: pushing.clone(), earlier: Vec::new() };
    write(state, &trying_key(channel.id), &trying).await.map_err(|e| e.to_string())?;
    push(state, channel.id, &going, &made, &moving).await?;
    // (Branches held back for what the scan found leave what they let through approved all the same: it was shown in
    // the dry run the head or admin published after, and held back, it stops nothing by itself later.)
    approve().await?;
    let mut branches: Vec<PublishedBranch> = published_here(published.as_ref(), settings)
        .map(|p| p.branches.iter().filter(|b| !moving.contains(&b.name)).cloned().collect())
        .unwrap_or_default();
    branches.extend(pushing);
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    let record = recorded(published, &settings.remote, branches);
    write(state, &published_key(channel.id), &record).await.map_err(|e| e.to_string())?;
    if let Err(e) = crate::db::set_setting(&state.db, &trying_key(channel.id), None).await {
        tracing::warn!("Could not forget what was being pushed for #{}: {e:?}", channel.name);
    }
    let commits = if refused.is_none() { plan.commits } else { going_out.iter().map(|b| b.total).sum() };
    let count = match commits {
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    };
    let published = format!("Published {count} to {} ({}).", settings.remote, moving.join(", "));
    match refused {
        None => Ok(published),
        Some(refused) => Err(format!("{published}{HELD_BACK}{refused}")),
    }
}

/// What a partial publication's refusal says between what went out and what was held back (see `publish_now`).
const HELD_BACK: &str = " Held back: ";

/// What a refusal says of why it refused: for a partial publication, only what it held back and why, not what went out
/// beside it (its commits, its branches), which changes at each push while the refusal stands.
fn refusal(said: &str) -> &str {
    said.split_once(HELD_BACK).map_or(said, |(_, held)| held)
}

// ---------------------------------------------------------------------------------------------------------------------
// By itself.

/// Whether a file of the channel's repository, by its path, is one its publication publishes, as the commit `tip` has
/// it: the publication is on, and neither its rules nor what `.internal` names at `tip` leave the file out, whichever
/// branches it publishes (a commit on one it leaves out may reach one it takes, by a merge). Rules that cannot be read
/// leave nothing out, so a file is never taken for unpublished when it might be published.
pub async fn publishes(state: &AppState, channel: Id, tip: &str) -> impl Fn(&str) -> bool + use<> {
    let settings = read::<MirrorSettings>(state, &settings_key(channel)).await;
    let exclude = match settings.filter(|s| s.on) {
        None => None,
        Some(settings) => {
            let at = format!("{tip}:{INTERNAL_FILE}");
            let shown = state.git.run(&state.git.path_of(channel), &["cat-file", "blob", &at], None, 1024 * 1024).await;
            let internal = shown.ok().filter(|shown| shown.ok).map(|shown| shown.text()).unwrap_or_default();
            Some(Patterns::parse(&settings.exclude).map(|p| p.with(&Patterns::from_file(&internal))).unwrap_or_default())
        }
    };
    move |path: &str| exclude.as_ref().is_some_and(|ex| ![INTERNAL_FILE, EXEMPT_FILE].contains(&path) && !ex.file(path))
}

/// The channels whose publication waits for changes to settle.
static WAITING: LazyLock<std::sync::Mutex<HashSet<Id>>> = LazyLock::new(Default::default);

/// Tells the channel's publication that `branches` moved: if it is on, was published to its repository before, and
/// publishes one of them, it publishes once changes settle. The first publication is never made by itself.
pub async fn moved(state: &AppState, channel: Id, branches: &[String]) {
    // (Inert, nothing is published: see `serve`.)
    if crate::inert() {
        return;
    }
    let Some(settings) = read::<MirrorSettings>(state, &settings_key(channel)).await else { return };
    if !settings.on || !branches.iter().any(|b| rules::branch_chosen(&settings.branches, b)) {
        return;
    }
    // (Where it goes now: under the workspace's base, without an address of its own.)
    let Ok(found) = hosted(state, channel).await else { return };
    let settings = aim(settings, &found, &workspace_base(state).await).settings;
    if published_here(published_of(state, channel).await.as_ref(), &settings).is_none() {
        return;
    }
    if !WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(channel) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&channel);
        by_itself(&state, channel).await;
    });
}

/// Publishes by itself; if it cannot, tells the heads (once for each new reason).
async fn by_itself(state: &AppState, channel_id: Id) {
    let Ok(channel) = hosted(state, channel_id).await else { return };
    let before: Option<MirrorRun> = read(state, &last_key(channel_id)).await;
    let record = published_of(state, channel_id).await;
    match publish(state, &channel, By::Itself, false, None).await {
        Ok(_) => {}
        Err(problem) => {
            // (The same refusal as the last run's, the same branches held back for the same reason: told already.)
            if before.is_some_and(|b| !b.ok && refusal(&b.said) == refusal(&problem)) {
                return;
            }
            let heads: Vec<Id> = crate::access::heads(&state.db).await.unwrap_or_default().iter().map(|h| h.id).collect();
            // (Some branches went out, others were held back: it published part of it.)
            let partly = published_of(state, channel_id).await != record;
            let said = if partly {
                words("Polybius published only part of {channel}'s code: {problem}")
            } else {
                words("Polybius did not publish {channel}'s code: {problem}")
            };
            let said = said.with("channel", channel.shown_name()).with("problem", problem);
            crate::access::tell_people(state, &heads, &said.into()).await;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Watching the repositories published to.

/// How often Polybius looks at the repositories its channels publish to, or would under the workspace's base.
pub const WATCH_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long after a start it first looks.
const WATCH_FIRST: Duration = Duration::from_secs(2 * 60);
/// How long a look may take before it is given up.
const LOOK_TIME: Duration = Duration::from_secs(60);

/// Looks at every workspace's repositories published to, once soon after the start, then every `WATCH_EVERY`, so a
/// push Polybius did not make (by hand, from anywhere, its publication on or off) never goes unnoticed: see `look`.
pub fn watch(install: &Arc<crate::workspaces::Installation>) {
    if crate::inert() {
        return;
    }
    let install = Arc::downgrade(install);
    tokio::spawn(async move {
        tokio::time::sleep(WATCH_FIRST).await;
        loop {
            let Some(held) = install.upgrade() else { return };
            let workspaces = held.all();
            drop(held);
            for state in workspaces {
                watch_workspace(&state).await;
            }
            tokio::time::sleep(WATCH_EVERY).await;
        }
    });
}

/// The channels whose repository on a host Polybius watches: each whose publication was ever set, and with a base,
/// every channel with a repository (each would go under it).
async fn watched_channels(state: &AppState) -> Vec<Id> {
    let mut ids = set_channels(state).await.unwrap_or_default();
    if !base_of(state).await.is_empty() {
        let all = crate::chat::all_channels(&state.db).await.unwrap_or_default();
        ids.extend(all.into_iter().filter(|c| c.kind == ChannelKind::Channel && c.repository.is_some()).map(|c| c.id));
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
    ids
}

/// Looks at each repository of a workspace's channels on a host.
async fn watch_workspace(state: &AppState) {
    for id in watched_channels(state).await {
        if let Ok(channel) = hosted(state, id).await {
            look(state, &channel).await;
        }
    }
}

/// What a look at a repository on its host saw.
enum Seen {
    /// Its refs, each its full name and commit.
    Refs(Vec<(String, String)>),
    /// Nothing: there is no repository there, or none this look may see.
    Nothing,
    /// The look failed, as git or Polybius said.
    Failed(String),
}

/// The refs the repository a publication goes to holds (each its full name and commit), as its key sees them; or, for a
/// repository on GitHub its key cannot look at, as anyone sees it (over HTTPS, signed in as no one), since what matters
/// most is what is public. `None`: nothing there could be seen, by its key or by anyone.
async fn remote_refs(state: &AppState, channel: Id, going: &Going) -> Result<Option<Vec<(String, String)>>, String> {
    let failed = |said: &str| {
        push_failed(said, going.key).replace("The push failed", "Looking failed").replace("nothing was pushed", "it was not looked at")
    };
    let mut command = state.git.command();
    command.args(["ls-remote", &going.settings.remote]);
    // (A key it does not have yet, or cannot use, sees nothing: anyone may still see what is public.)
    let by_key = match reach(state, channel, going, &mut command) {
        Ok(()) => ls_remote(command).await,
        Err(_) => Seen::Nothing,
    };
    let by_key = match by_key {
        Seen::Refs(refs) => return Ok(Some(refs)),
        Seen::Nothing => None,
        Seen::Failed(said) => Some(failed(&said)),
    };
    let Some(public) = github_https(&going.settings.remote) else {
        return by_key.map_or(Ok(None), Err);
    };
    let mut command = state.git.command();
    command.args(["ls-remote", &public]).env("GIT_TERMINAL_PROMPT", "0").env("GIT_ASKPASS", "false");
    match ls_remote(command).await {
        Seen::Refs(refs) => Ok(Some(refs)),
        Seen::Nothing => by_key.map_or(Ok(None), Err),
        Seen::Failed(said) => Err(format!("Looking at {public} failed: {}", said.trim().lines().last().unwrap_or_default())),
    }
}

/// Runs `git ls-remote` as `command` says, and keeps the refs anyone may have pushed: all but `HEAD` and the host's own
/// read-only pull requests.
async fn ls_remote(mut command: tokio::process::Command) -> Seen {
    command.kill_on_drop(true);
    let output = match tokio::time::timeout(LOOK_TIME, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return Seen::Failed(format!("git could not start: {e}")),
        Err(_) => return Seen::Failed("Looking at the repository took too long, and was stopped.".into()),
    };
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        let lower = said.to_lowercase();
        let none = ["repository not found", "does not appear to be a git repository", "could not read username"];
        return if none.iter().any(|n| lower.contains(n)) { Seen::Nothing } else { Seen::Failed(said) };
    }
    Seen::Refs(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(commit, name)| (name.trim().to_owned(), commit.trim().to_owned()))
            .filter(|(name, _)| name != "HEAD" && !name.ends_with("^{}") && !name.starts_with("refs/pull/"))
            .collect(),
    )
}

/// The address anyone reads a repository on GitHub at, for its SSH address (`git@github.com:owner/name.git`).
fn github_https(remote: &str) -> Option<String> {
    let rest = remote.strip_prefix("git@github.com:").or_else(|| remote.strip_prefix("ssh://git@github.com/"))?;
    Some(format!("https://github.com/{rest}"))
}

/// What the remote holds that Polybius did not push there: a branch whose tip is not the commit it published (or one
/// it never published), any other ref (it pushes only branches), and a branch it published that is gone.
fn foreign(refs: &[(String, String)], published: Option<&Published>) -> Vec<ForeignRef> {
    let ours = |branch: &str| published.and_then(|p| p.branches.iter().find(|b| b.name == branch)).map(|b| b.commit.clone());
    let mut found: Vec<ForeignRef> = refs
        .iter()
        .filter_map(|(name, commit)| {
            let ours = name.strip_prefix("refs/heads/").and_then(ours);
            (ours.as_ref() != Some(commit)).then(|| ForeignRef { name: name.clone(), commit: commit.clone(), published: ours })
        })
        .collect();
    for branch in published.map(|p| p.branches.as_slice()).unwrap_or_default() {
        let name = format!("refs/heads/{}", branch.name);
        if !refs.iter().any(|(held, _)| *held == name) {
            found.push(ForeignRef { name, commit: String::new(), published: Some(branch.commit.clone()) });
        }
    }
    found
}

/// A ref found, in words.
fn foreign_words(found: &ForeignRef) -> String {
    let name = found.name.strip_prefix("refs/heads/").map(|b| format!("branch {b}"));
    let name = name.or_else(|| found.name.strip_prefix("refs/tags/").map(|t| format!("tag {t}"))).unwrap_or_else(|| found.name.clone());
    let short = |commit: &str| commit.chars().take(12).collect::<String>();
    match (&found.published, found.commit.is_empty()) {
        (Some(ours), true) => format!("{name} is gone (Polybius published {})", short(ours)),
        (Some(ours), false) => format!("{name} is at {} (Polybius published {})", short(&found.commit), short(ours)),
        (None, _) => format!("{name} at {} (Polybius never published it)", short(&found.commit)),
    }
}

/// How many refs found are named in a sentence: the rest are counted.
const NAMED: usize = 20;

/// Refs found, in words: the first `NAMED`, then how many more.
fn foreign_list(found: &[ForeignRef]) -> String {
    let mut listed: Vec<String> = found.iter().take(NAMED).map(foreign_words).collect();
    if found.len() > NAMED {
        listed.push(format!("and {} more", found.len() - NAMED));
    }
    listed.join("; ")
}

/// What Polybius last found in a repository published to, in words.
fn watched_words(watched: &MirrorWatch) -> String {
    let when = crate::backups::age(watched.at);
    let found = if watched.foreign.is_empty() {
        String::new()
    } else {
        format!("it holds what Polybius did not push there: {}", foreign_list(&watched.foreign))
    };
    match (&watched.problem, found.is_empty()) {
        (Some(problem), true) => format!("Last look at {}, {when}: it could not look ({problem}).", watched.remote),
        (Some(problem), false) => {
            format!("Last look at {}, {when}: it could not look ({problem}); when it last could, {found}.", watched.remote)
        }
        (None, false) => format!("Last look at {}, {when}: {found}.", watched.remote),
        (None, true) if watched.unseen => format!(
            "Last look at {}, {when}: nothing there can be seen (no repository, or a private one its key may not read).",
            watched.remote
        ),
        (None, true) => format!("Last look at {}, {when}: it holds only what Polybius published there.", watched.remote),
    }
}

/// Takes what the repository holds of what Polybius was pushing there when it last could not tell whether the push went
/// through (see `publish_now`) for Polybius's own, and records it as published.
async fn own_after_all(state: &AppState, channel: &Channel, remote: &str, refs: &[(String, String)]) {
    let Some(trying) = read::<Published>(state, &trying_key(channel.id)).await.filter(|t| t.remote == remote) else { return };
    let landed: Vec<&PublishedBranch> = trying
        .branches
        .iter()
        .filter(|b| refs.iter().any(|(name, commit)| *name == format!("refs/heads/{}", b.name) && *commit == b.commit))
        .collect();
    if landed.is_empty() {
        return;
    }
    let published = published_of(state, channel.id).await;
    let mut branches: Vec<PublishedBranch> = published_to(published.as_ref(), remote)
        .map(|p| p.branches.iter().filter(|b| !landed.iter().any(|l| l.name == b.name)).cloned().collect())
        .unwrap_or_default();
    branches.extend(landed.iter().map(|b| (*b).clone()));
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    // (Kept as the record of this repository, where it is: the one published to now, or an earlier one.)
    let record = match published {
        Some(mut record) if record.remote != remote => {
            record.earlier.retain(|p| p.remote != remote);
            record.earlier.push(Published { remote: remote.to_owned(), at: trying.at, branches, earlier: Vec::new() });
            record
        }
        before => {
            let mut record = recorded(before, remote, branches);
            record.at = trying.at;
            record
        }
    };
    let names: Vec<&str> = landed.iter().map(|b| b.name.as_str()).collect();
    match write(state, &published_key(channel.id), &record).await {
        Ok(()) => {
            note(state, channel, "Polybius", format!("{remote} took Polybius's push of {} after all.", names.join(", "))).await;
            if let Err(e) = crate::db::set_setting(&state.db, &trying_key(channel.id), None).await {
                tracing::warn!("Could not forget what was being pushed for #{}: {e:?}", channel.name);
            }
        }
        Err(e) => tracing::error!("Could not record what #{}'s publication pushed: {e:?}", channel.name),
    }
}

/// Looks at the repository a channel publishes to (or would, under the workspace's base), whether its publication is
/// on or off, and keeps what it found: what it holds that Polybius did not push there. When that is new, the heads
/// are told at once (again at the next look, if none could be told) and the channel's log says so; when it is gone,
/// the log says that too. A repository Polybius published to that no one can see any more is a problem, not a push.
pub async fn look(state: &AppState, channel: &Channel) {
    let lock = run_lock(channel.id);
    let _one = lock.lock().await;
    let going = going(state, channel).await;
    if going.settings.remote.is_empty() {
        return;
    }
    let remote = going.settings.remote.clone();
    let before: Option<MirrorWatch> = read(state, &watched_key(channel.id)).await;
    let before = before.filter(|b| b.remote == remote);
    let kept = before.as_ref().map(|b| b.foreign.clone()).unwrap_or_default();
    // (What no head could be told of is new again.)
    let was = if before.as_ref().is_some_and(|b| b.untold) { Vec::new() } else { kept.clone() };
    let at = crate::db::now();
    let seen = match remote_refs(state, channel.id, &going).await {
        Ok(Some(refs)) => {
            own_after_all(state, channel, &remote, &refs).await;
            let published = published_of(state, channel.id).await;
            Ok((foreign(&refs, published_to(published.as_ref(), &remote)), false))
        }
        Ok(None) => match published_to(published_of(state, channel.id).await.as_ref(), &remote) {
            Some(p) if !p.branches.is_empty() => Err(
                "Polybius published there, and neither its key nor anyone can see it now: it was deleted or made \
                 private, or its key lost access"
                    .to_owned(),
            ),
            _ => Ok((Vec::new(), true)),
        },
        Err(problem) => Err(problem),
    };
    let mut now = match seen {
        Ok((foreign, unseen)) => MirrorWatch { at, remote: remote.clone(), foreign, problem: None, unseen, untold: false },
        Err(problem) => {
            if before.as_ref().and_then(|b| b.problem.as_ref()) != Some(&problem) {
                note(state, channel, "Polybius", format!("Could not look at {remote}: {problem}")).await;
            }
            let untold = before.as_ref().is_some_and(|b| b.untold);
            MirrorWatch { at, remote: remote.clone(), foreign: kept.clone(), problem: Some(problem), unseen: false, untold }
        }
    };
    if now.problem.is_none() {
        let new: Vec<ForeignRef> = now.foreign.iter().filter(|f| !was.contains(f)).cloned().collect();
        if !new.is_empty() {
            let listed = foreign_list(&new);
            // (Written in the log once each: what was found before, though no head could be told of it, was written.)
            let unwritten: Vec<ForeignRef> = new.iter().filter(|f| !kept.contains(f)).cloned().collect();
            if !unwritten.is_empty() {
                let unwritten = foreign_list(&unwritten);
                note(state, channel, "Polybius", format!("{remote} holds what Polybius did not push there: {unwritten}.")).await;
            }
            let heads: Vec<Id> = crate::access::heads(&state.db).await.unwrap_or_default().iter().map(|h| h.id).collect();
            let said = if going.settings.on {
                words(
                    "{channel}'s repository on its host, {remote}, holds what Polybius did not push there, though its \
                     publication is on: {listed}. Someone pushed to it outside Polybius, or deleted what it pushed: \
                     check who, and whether the code should be there.",
                )
            } else {
                words(
                    "{channel}'s repository on its host, {remote}, holds what Polybius did not push there, and its \
                     publication is off: {listed}. Someone pushed to it outside Polybius, or deleted what it pushed: \
                     check who, and whether the code should be there.",
                )
            };
            let said = said.with("channel", channel.shown_name()).with("remote", remote.as_str()).with("listed", listed);
            // (A workspace with no head at all has no one to tell: the log says it.)
            if !heads.is_empty() && crate::access::tell_people(state, &heads, &said.into()).await == 0 {
                tracing::error!("No head could be told what #{}'s repository on its host holds: told at the next look", channel.name);
                now.untold = true;
            }
        } else if now.foreign.is_empty() && !kept.is_empty() {
            note(state, channel, "Polybius", format!("{remote} holds only what Polybius published there again.")).await;
        }
    }
    if let Err(e) = write(state, &watched_key(channel.id), &now).await {
        tracing::error!("Could not keep what Polybius found in #{}'s repository: {e:?}", channel.name);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The routes.

/// What the one standing as `standing` sees of a channel's publication.
async fn view_of(state: &AppState, channel: &Channel, standing: &Standing) -> Mirror {
    let may_allow = access::may(standing, Act::AllowMirror, None);
    let settings = settings_of(state, channel.id).await;
    let base = workspace_base(state).await;
    let with_workspace_key = aim(settings.clone(), channel, &base).key == Key::Workspace;
    Mirror {
        channel_id: channel.id,
        settings: as_shown(state, settings).await,
        defaults: defaults(state),
        base: (!base.address.is_empty()).then(|| base.address.clone()),
        suggested: suggested(channel),
        public_key: if may_allow { public_key(&state.layout, channel.id) } else { None },
        workspace_key: if may_allow && with_workspace_key { workspace_public_key(state) } else { None },
        published: published_of(state, channel.id).await,
        last: read(state, &last_key(channel.id)).await,
        watched: read(state, &watched_key(channel.id)).await,
        may_set: access::may(standing, Act::SetMirror, None),
        may_allow,
    }
}

/// One change of the settings at a time, a channel's or the workspace's base: each reads what is kept, then writes.
static CHANGES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The heads see a channel's publication, and the admins.
fn may_see(access: &Access) -> ApiResult<()> {
    if access::may(&access.standing, Act::SetMirror, None) || access::may(&access.standing, Act::AllowMirror, None) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(access::refusal(Act::SetMirror)))
    }
}

/// `GET /api/channels/{id}/mirror`: how the channel's code is published.
pub async fn view(State(state): State<AppState>, access: Access, Path(id): Path<polybius_protocol::Named>) -> ApiResult<Json<Mirror>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    Ok(Json(view_of(&state, &channel, &access.standing).await))
}

/// Changes the settings as `form` says (each checked), as `standing` may.
async fn change(state: &AppState, id: Id, standing: &Standing, form: &EditMirror) -> ApiResult<()> {
    let heads = form.remote.is_some()
        || form.repository.is_some()
        || form.branches.is_some()
        || form.exclude.is_some()
        || form.rewrites.is_some()
        || form.fallback.is_some()
        || form.replacements.is_some()
        || form.words.is_some();
    let admins = form.on.is_some() || form.allow.is_some() || form.host_key.is_some();
    if heads {
        crate::access::require(standing, Act::SetMirror)?;
    }
    if admins {
        crate::access::require(standing, Act::AllowMirror)?;
    }
    let bad = |problem: String| ApiError::BadRequest(problem.into());
    let channel = hosted(state, id).await?;
    let _one = CHANGES.lock().await;
    let mut settings = settings_of(state, id).await;
    let kept = settings.clone();
    let base = base_of(state).await;
    if let Some(remote) = &form.remote {
        let remote = clean_remote(&state.layout, remote).map_err(bad)?;
        if !base.is_empty() && !remote.is_empty() {
            return Err(bad(format!(
                "The workspace publishes every channel under its base, {base}: give only the repository's name there."
            )));
        }
        // Somewhere else, it waits to be turned on again.
        if remote != settings.remote {
            settings.on = false;
        }
        settings.remote = remote;
    }
    if let Some(repository) = &form.repository {
        if base.is_empty() {
            return Err(bad("The workspace has no base: give the repository's whole address.".into()));
        }
        let repository = polybius_protocol::mirror::clean_repository_name(repository).map_err(|p| bad(p.to_owned()))?;
        if repository != settings.repository {
            settings.on = false;
        }
        settings.repository = repository;
    }
    if let Some(branches) = &form.branches {
        settings.branches = rules::clean_branches(branches).map_err(bad)?;
        if settings.branches.is_empty() {
            return Err(bad("Choose one branch at least.".into()));
        }
    }
    if let Some(exclude) = &form.exclude {
        settings.exclude = rules::clean_patterns(exclude).map_err(bad)?;
    }
    if let Some(rewrites) = &form.rewrites {
        let users = crate::auth::all_users(&state.db).await?;
        let parties: Vec<(Id, &str)> = users.iter().map(|u| (u.id, u.username.as_str())).collect();
        settings.rewrites = rules::clean_rewrites(rewrites, &settings.rewrites, &parties).map_err(bad)?;
    }
    if let Some(fallback) = &form.fallback {
        settings.fallback = rules::clean_fallback(fallback).map_err(bad)?;
    }
    if let Some(replacements) = &form.replacements {
        settings.replacements = rules::clean_replacements(replacements).map_err(bad)?;
    }
    if let Some(words) = &form.words {
        settings.words = rules::clean_words(words).map_err(bad)?;
    }
    if let Some(allow) = &form.allow {
        settings.allow = rules::clean_patterns(allow).map_err(bad)?;
    }
    if let Some(host_key) = &form.host_key {
        settings.host_key = rules::clean_host_key(host_key).map_err(bad)?;
    }
    if let Some(on) = form.on {
        if on {
            // (Where it would go, and with which key: its own address and deploy key, or the workspace's.)
            let channel = hosted(state, id).await?;
            let going = aim(settings.clone(), &channel, &workspace_base(state).await);
            // (Under the base, the name offered is kept as it is turned on: a rename of the channel never moves it.)
            if !base.is_empty() && settings.repository.is_empty() {
                settings.repository = suggested(&channel);
            }
            match remote_of(&state.layout, &going.settings.remote) {
                _ if going.settings.remote.is_empty() => return Err(bad("Give the repository's address first.".into())),
                Ok(Remote::Ssh(_)) if going.key == Key::Channel && public_key(&state.layout, id).is_none() => {
                    return Err(bad("Make the deploy key first, and add it to the repository.".into()));
                }
                Err(problem) => return Err(bad(problem)),
                Ok(_) => {}
            }
        }
        settings.on = on;
    }
    write(state, &settings_key(id), &settings).await?;
    // (Kept: from here on, nothing fails the change, which is made.)
    let who = match crate::auth::user_by_id(&state.db, standing.id).await {
        Ok(Some(user)) => user.display_name,
        _ => format!("Party {}", standing.id),
    };
    let said = changes_words(&kept, &settings, &channel, &workspace_base(state).await);
    if !said.is_empty() {
        note(state, &channel, &who, said).await;
    }
    Ok(())
}

/// What changed in a channel's publication, from `was` to `now`, in words (empty: nothing).
fn changes_words(was: &MirrorSettings, now: &MirrorSettings, channel: &Channel, base: &Base) -> String {
    let from = aim(was.clone(), channel, base).settings.remote;
    let to = aim(now.clone(), channel, base).settings.remote;
    let shown = |remote: &str| if remote.is_empty() { "nowhere".to_owned() } else { remote.to_owned() };
    let mut said = Vec::new();
    match (was.on, now.on) {
        (false, true) => said.push(format!("Turned its publication on, to {}.", shown(&to))),
        (true, false) => said.push("Turned its publication off.".to_owned()),
        _ => {}
    }
    if from != to {
        said.push(format!("It would publish to {} now (it was {}).", shown(&to), shown(&from)));
    }
    let fields = [
        ("the branches", was.branches != now.branches),
        ("what is left out", was.exclude != now.exclude),
        ("the authors' rewrites", was.rewrites != now.rewrites),
        ("the fallback author", was.fallback != now.fallback),
        ("the replacements", was.replacements != now.replacements),
        ("the words looked for", was.words != now.words),
        ("what the scan allows", was.allow != now.allow),
        ("the host key", was.host_key != now.host_key),
    ];
    let changed: Vec<&str> = fields.iter().filter(|(_, changed)| *changed).map(|(name, _)| *name).collect();
    if !changed.is_empty() {
        said.push(format!("Changed {}.", changed.join(", ")));
    }
    said.join(" ")
}

/// `PATCH /api/channels/{id}/mirror`: changes how the channel's code is published.
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<EditMirror>,
) -> ApiResult<Json<Mirror>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    to_completion(async move {
        change(&state, id, &access.standing, &form).await?;
        Ok(Json(view_of(&state, &channel, &access.standing).await))
    })
    .await
}

/// `POST /api/channels/{id}/mirror/key`: makes the channel's deploy key (a new one, if it had one).
pub async fn new_key(State(state): State<AppState>, access: Access, Path(id): Path<polybius_protocol::Named>) -> ApiResult<Json<Mirror>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    access.require(Act::AllowMirror)?;
    let channel = hosted(&state, id).await?;
    to_completion(async move {
        make_key(&state, &channel, &access.me.display_name).await.map_err(|problem| {
            tracing::error!("Could not make a deploy key for #{}: {problem}", channel.name);
            ApiError::BadRequest("The server could not make a deploy key (is ssh-keygen installed?).".into())
        })?;
        Ok(Json(view_of(&state, &channel, &access.standing).await))
    })
    .await
}

/// `POST /api/channels/{id}/mirror/dry-run`: what publishing now would push, and the scan of it.
pub async fn dry_run_now(State(state): State<AppState>, access: Access, Path(id): Path<polybius_protocol::Named>) -> ApiResult<Json<MirrorPlan>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    to_completion(async move { dry_run(&state, &channel).await.map(Json).map_err(|e| ApiError::BadRequest(e.into())) }).await
}

/// `POST /api/channels/{id}/mirror/publish`: publishes the channel's code now (the first time, a head or an admin
/// confirming the number of commits).
pub async fn publish_by_hand(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<PublishMirror>,
) -> ApiResult<Json<Mirror>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    let admin = access::may(&access.standing, Act::AllowMirror, None);
    to_completion(async move {
        publish(&state, &channel, By::Person(&access.me.display_name), admin, form.commits).await.map_err(|e| ApiError::BadRequest(e.into()))?;
        Ok(Json(view_of(&state, &channel, &access.standing).await))
    })
    .await
}

// ---------------------------------------------------------------------------------------------------------------------
// The workspace's base.

/// The channels whose publication was ever set (those with settings kept).
async fn set_channels(state: &AppState) -> Result<Vec<Id>, String> {
    let conn = state.db.conn().await;
    let mut rows =
        conn.query("SELECT key FROM settings WHERE key LIKE 'mirror:%' ORDER BY key", ()).await.map_err(|e| e.to_string())?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(|e| e.to_string())? {
        let key: String = row.get(0).map_err(|e| e.to_string())?;
        if let Some(id) = key.strip_prefix("mirror:").and_then(Id::parse) {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// The channels published now (turned on): with a base, all under it.
async fn turned_on(state: &AppState) -> Result<Vec<Id>, String> {
    let mut on = Vec::new();
    for id in set_channels(state).await? {
        if read::<MirrorSettings>(state, &settings_key(id)).await.is_some_and(|s| s.on) {
            on.push(id);
        }
    }
    Ok(on)
}

/// Sets the workspace's base (empty: none), checked. With a base, every channel goes under it, each naming only its
/// repository there; without one, each has its whole address. So each channel's settings move with it:
///
/// - a base given where there was none: a channel's address becomes its repository's name under it (the rest of its
///   address, when it was under it already; else the name its own name offers) and its address is cleared;
/// - the base cleared: a channel's repository under it becomes its whole address;
/// - one base for another: each keeps its repository's name.
///
/// Where a channel turned on goes changes with it (but when its address was already that one), which is a change of
/// its repository: it is turned off, and waits to be turned on again, its first publication there confirmed. Answers
/// the base as kept, and the channels turned off.
pub async fn set_base(state: &AppState, given: &str, by: &str) -> ApiResult<(String, Vec<Id>)> {
    let base = clean_base(&state.layout, given).map_err(ApiError::BadRequest)?;
    let _one = CHANGES.lock().await;
    let before = workspace_base(state).await;
    if base == before.address {
        return Ok((base, Vec::new()));
    }
    let channels = set_channels(state).await.map_err(|problem| {
        tracing::error!("Could not tell which channels' publication was set: {problem}");
        ApiError::Internal
    })?;
    let after = Base { address: base.clone(), host_key: before.host_key.clone(), has_key: before.has_key };
    let mut off = Vec::new();
    for id in channels {
        let Ok(channel) = hosted(state, id).await else { continue };
        let kept = settings_of(state, id).await;
        let was = aim(kept.clone(), &channel, &before).settings.remote;
        let settings = moved_with_base(kept, &channel, &before.address, &base);
        let now = aim(settings.clone(), &channel, &after).settings.remote;
        let mut settings = settings;
        if settings.on && now != was {
            settings.on = false;
            off.push(id);
            note(state, &channel, by, format!("Turned its publication off: with the workspace's new base, it would publish to {now}.")).await;
        }
        write(state, &settings_key(id), &settings).await?;
    }
    crate::db::set_setting(&state.db, BASE, Some(base.as_str()).filter(|b| !b.is_empty())).await?;
    let shown = if base.is_empty() { "none".to_owned() } else { base.clone() };
    let text = format!("The workspace's publishing base is {shown} now (it was {}); {} channels were turned off.",
        if before.address.is_empty() { "none" } else { &before.address }, off.len());
    tracing::info!("{text}");
    crate::logbook::write_workspace(state, crate::logbook::Entry::new(crate::logbook::kind::PUBLISHING, by, text)).await;
    Ok((base, off))
}

/// A channel's settings as the workspace's base goes from `from` to `to` (see `set_base`).
fn moved_with_base(mut settings: MirrorSettings, channel: &Channel, from: &str, to: &str) -> MirrorSettings {
    match (from.is_empty(), to.is_empty()) {
        (true, false) => {
            if settings.repository.is_empty() {
                let rest = settings
                    .remote
                    .strip_prefix(to)
                    .and_then(|rest| rest.strip_suffix(".git"))
                    .and_then(|rest| polybius_protocol::mirror::clean_repository_name(rest).ok());
                settings.repository = rest.unwrap_or_else(|| suggested(channel));
            }
            settings.remote.clear();
        }
        (false, true) => {
            settings.remote = derived_remote(from, &repository_of(&settings, channel));
            settings.repository.clear();
        }
        _ => {}
    }
    settings
}

/// Sets the host key the channels under the workspace's base trust (empty: none), checked as a channel's is, as `by`
/// asks; the workspace's log says so when it changed.
pub async fn set_base_host_key(state: &AppState, given: &str, by: &str) -> ApiResult<String> {
    let host_key = rules::clean_host_key(given).map_err(|problem| ApiError::BadRequest(problem.into()))?;
    if workspace_base(state).await.host_key == host_key {
        return Ok(host_key);
    }
    crate::db::set_setting(&state.db, BASE_HOST_KEY, Some(host_key.as_str()).filter(|k| !k.is_empty())).await?;
    let text = if host_key.is_empty() {
        "The workspace's base has no host key of its own any more.".to_owned()
    } else {
        format!("The channels under the workspace's base now trust the host key {host_key}.")
    };
    crate::logbook::write_workspace(state, crate::logbook::Entry::new(crate::logbook::kind::PUBLISHING, by, text)).await;
    Ok(host_key)
}

/// The workspace's publishing, as its heads see it.
async fn base_view_of(state: &AppState) -> MirrorBase {
    let base = workspace_base(state).await;
    let channels = if base.address.is_empty() { Vec::new() } else { turned_on(state).await.unwrap_or_default() };
    MirrorBase { base: base.address, host_key: base.host_key, public_key: workspace_public_key(state), channels }
}

/// `GET /api/mirror`: where the workspace's channels are published (with a base, all under it), and its key (its heads).
pub async fn base_view(State(state): State<AppState>, access: Access) -> ApiResult<Json<MirrorBase>> {
    access.require(Act::SetMirror)?;
    Ok(Json(base_view_of(&state).await))
}

/// `PATCH /api/mirror`: a head changes the workspace's base, or its host key (both checked before either changes).
pub async fn edit_base(
    State(state): State<AppState>,
    access: Access,
    Json(form): Json<EditMirrorBase>,
) -> ApiResult<Json<MirrorBase>> {
    access.require(Act::SetMirror)?;
    to_completion(async move {
        if let Some(base) = &form.base {
            clean_base(&state.layout, base).map_err(ApiError::BadRequest)?;
        }
        if let Some(host_key) = &form.host_key {
            set_base_host_key(&state, host_key, &access.me.display_name).await?;
        }
        if let Some(base) = &form.base {
            set_base(&state, base, &access.me.display_name).await?;
        }
        Ok(Json(base_view_of(&state).await))
    })
    .await
}

/// The account a base names on GitHub (`git@github.com:Org/`, `ssh://git@github.com/Org/`): its login, or why it names
/// none; `None` for another host.
fn github_owner(base: &str) -> Option<Result<String, Words>> {
    let path = if let Some(rest) = base.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority.rsplit('@').next().unwrap_or(authority).split(':').next().unwrap_or_default();
        if !is_github(host) {
            return None;
        }
        path
    } else {
        let (before, path) = base.split_once(':')?;
        if !is_github(before.rsplit('@').next().unwrap_or(before)) {
            return None;
        }
        path
    };
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let valid = |login: &str| {
        !login.is_empty()
            && login.len() <= 39
            && login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !login.starts_with('-')
    };
    Some(match parts.as_slice() {
        [login] if valid(login) => Ok((*login).to_owned()),
        _ => Err(words("On GitHub, a base is an account or an organisation: git@github.com:Org/")),
    })
}

fn is_github(host: &str) -> bool {
    matches!(host.to_ascii_lowercase().as_str(), "github.com" | "ssh.github.com")
}

/// Whether `login` is an account on GitHub, asked of its public API (no sign-in): its login as GitHub writes it,
/// whether it is an organisation, and its name; `None` when GitHub could not be asked or did not say.
async fn github_account(login: &str) -> Option<MirrorBaseCheck> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("Polybius/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default()
    });
    let response = client
        .get(format!("https://api.github.com/users/{login}"))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .ok()?;
    match response.status().as_u16() {
        404 => Some(MirrorBaseCheck::Missing { login: login.to_owned() }),
        200 => {
            let account: serde_json::Value = response.json().await.ok()?;
            let field = |name: &str| account.get(name).and_then(|v| v.as_str()).map(str::to_owned);
            Some(MirrorBaseCheck::Found {
                login: field("login").unwrap_or_else(|| login.to_owned()),
                organization: field("type").as_deref() == Some("Organization"),
                name: field("name").filter(|n| !n.trim().is_empty()),
            })
        }
        status => {
            tracing::info!("GitHub answered {status} when asked about a base's account");
            None
        }
    }
}

/// `POST /api/mirror/check`: a head writing a base learns, before saving it, whether it is an address a base can be
/// and, on GitHub, whether its account is there.
pub async fn check_base(
    State(state): State<AppState>,
    access: Access,
    Json(form): Json<CheckMirrorBase>,
) -> ApiResult<Json<MirrorBaseCheck>> {
    access.require(Act::SetMirror)?;
    let base = clean_base(&state.layout, &form.base).map_err(ApiError::BadRequest)?;
    let host = match remote_of(&state.layout, &derived_remote(&base, "repository")) {
        Ok(Remote::Ssh(host)) => host,
        Ok(Remote::Folder(path)) => path.display().to_string(),
        Err(problem) => return Err(ApiError::BadRequest(problem.into())),
    };
    match github_owner(&base) {
        Some(Ok(login)) => {
            Ok(Json(github_account(&login).await.unwrap_or(MirrorBaseCheck::Unknown { host })))
        }
        Some(Err(problem)) => Err(ApiError::BadRequest(problem)),
        None => Ok(Json(MirrorBaseCheck::Unknown { host })),
    }
}

/// `POST /api/mirror/key`: a head makes the workspace's key (a new one, if it had one).
pub async fn new_base_key(State(state): State<AppState>, access: Access) -> ApiResult<Json<MirrorBase>> {
    access.require(Act::SetMirror)?;
    to_completion(async move {
        make_workspace_key(&state, &access.me.display_name).await.map_err(|problem| {
            tracing::error!("Could not make the workspace's publishing key: {problem}");
            ApiError::BadRequest("The server could not make a key (is ssh-keygen installed?).".into())
        })?;
        Ok(Json(base_view_of(&state).await))
    })
    .await
}

// ---------------------------------------------------------------------------------------------------------------------
// The command line (as the server's holder: an admin and a head).

/// Where a publication stands, in a line.
fn standing_words(settings: &MirrorSettings, published: Option<&Published>) -> String {
    let to = if settings.remote.is_empty() { "nowhere yet".to_owned() } else { settings.remote.clone() };
    let on = if settings.on { "on" } else { "off" };
    let last = match published_here(published, settings) {
        Some(p) => {
            let tips: Vec<String> =
                p.branches.iter().map(|b| format!("{} at {}", b.name, &b.commit[..b.commit.len().min(7)])).collect();
            format!("; published {}, {}", crate::backups::age(p.at), tips.join(", "))
        }
        None => "; never published there".to_owned(),
    };
    format!("{on}, to {to}{last}")
}

/// `polybius mirror list`: the channels whose publication was set, and where each stands.
pub async fn listing(state: &AppState) -> Result<String, String> {
    let mut lines = Vec::new();
    for id in set_channels(state).await? {
        let Ok(channel) = hosted(state, id).await else { continue };
        let settings = going(state, &channel).await.settings;
        lines.push(format!("{} ({id}): {}.", channel.name, standing_words(&settings, published_of(state, id).await.as_ref())));
    }
    if lines.is_empty() {
        lines.push("No channel's code is published: each is set in its settings.".into());
    }
    let base = base_of(state).await;
    if !base.is_empty() {
        lines.push(format!("The workspace's base: {base} (every channel goes under it)."));
    }
    Ok(lines.join("\n"))
}

/// A list of channels, by name.
async fn named(state: &AppState, channels: &[Id]) -> String {
    let mut names = Vec::new();
    for id in channels {
        names.push(hosted(state, *id).await.map_or_else(|_| id.to_string(), |c| c.name));
    }
    names.join(", ")
}

/// `polybius mirror repository CHANNEL NAME`: names the channel's repository under the workspace's base, as a head
/// does in its settings.
pub async fn repository_words(state: &AppState, id: Id, name: &str) -> Result<String, String> {
    let channel = hosted(state, id).await.map_err(|e| e.to_string())?;
    {
        let _one = CHANGES.lock().await;
        if base_of(state).await.is_empty() {
            return Err("The workspace has no base (`polybius mirror base ADDRESS`): a channel has its whole address.".into());
        }
        let name = polybius_protocol::mirror::clean_repository_name(name)?;
        let mut settings = settings_of(state, id).await;
        if name != settings.repository {
            let was = settings.clone();
            settings.on = false;
            settings.repository = name;
            write(state, &settings_key(id), &settings).await.map_err(|e| e.to_string())?;
            let said = changes_words(&was, &settings, &channel, &workspace_base(state).await);
            if !said.is_empty() {
                note(state, &channel, COMMAND_LINE, said).await;
            }
        }
    }
    let going = going(state, &channel).await;
    let on = if going.settings.on { "on" } else { "off until turned on again" };
    Ok(format!("{} goes to {} ({on}).", channel.name, going.settings.remote))
}

/// `polybius mirror base [ADDRESS|none]`: says the workspace's base, or sets it (`none`: no base any more).
pub async fn base_words(state: &AppState, given: Option<&str>) -> Result<String, String> {
    let Some(given) = given else {
        let base = workspace_base(state).await;
        if base.address.is_empty() {
            return Ok("The workspace has no base: each channel has its repository's whole address. Give one with \
                       `polybius mirror base ADDRESS` (git@example.com:acme/): every channel then goes under it."
                .into());
        }
        let mut lines = vec![format!(
            "The workspace's base: {}. Every channel is published under it, to {} (`polybius mirror repository CHANNEL \
             NAME` names it).",
            base.address,
            derived_remote(&base.address, "<its repository's name>")
        )];
        let under = turned_on(state).await?;
        if !under.is_empty() {
            lines.push(format!("Published under it now: {}.", named(state, &under).await));
        }
        if !base.host_key.is_empty() {
            lines.push(format!("Its host key: {}", base.host_key.replace('\n', "; ")));
        }
        lines.push(match workspace_public_key(state) {
            Some(_) => "The channels under it push with the workspace's key (`polybius mirror key`).".into(),
            None => "The workspace has no key: each channel under it pushes with its own deploy key (`polybius mirror key` \
                     makes the workspace's)."
                .to_owned(),
        });
        return Ok(lines.join("\n"));
    };
    let given = if given == "none" { "" } else { given };
    let (base, off) = set_base(state, given, COMMAND_LINE).await.map_err(|e| e.to_string())?;
    let mut said = match base.as_str() {
        "" => "The workspace has no base any more.".to_owned(),
        base => format!("The workspace's base is {base} now."),
    };
    if !off.is_empty() {
        said.push_str(&format!(
            "\nTurned off, where they go having changed: {}. Each is turned on again in its settings, and its first \
             publication there confirmed.",
            named(state, &off).await
        ));
    }
    Ok(said)
}

/// `polybius mirror host-key [LINE|none]`: says the host key the channels under the workspace's base trust, or sets it.
pub async fn base_host_key_words(state: &AppState, given: Option<&str>) -> Result<String, String> {
    let Some(given) = given else {
        let kept = workspace_base(state).await.host_key;
        return Ok(if kept.is_empty() {
            "The workspace's base has no host key of its own: GitHub's is known, another host's is given with `polybius \
             mirror host-key LINE` (its line of known_hosts)."
                .into()
        } else {
            kept
        });
    };
    let kept =
        set_base_host_key(state, if given == "none" { "" } else { given }, COMMAND_LINE).await.map_err(|e| e.to_string())?;
    Ok(match kept.as_str() {
        "" => "The workspace's base has no host key of its own any more.".into(),
        kept => format!("Kept: {kept}"),
    })
}

/// `polybius mirror key [new]`: prints the workspace's key's public half, made first if it has none (`new`: made
/// anew, the one before going).
pub async fn key_words(state: &AppState, new: bool) -> Result<String, String> {
    let key = match workspace_public_key(state).filter(|_| !new) {
        Some(key) => key,
        None => make_workspace_key(state, COMMAND_LINE).await?,
    };
    Ok(format!(
        "The workspace's key (give it to an account on the host that may write to the workspace's repositories; the \
         channels under the base push with it): {key}"
    ))
}

/// `polybius mirror show CHANNEL`: how a channel's code is published, and its deploy key's public half (made first if
/// it has none).
pub async fn shown(state: &AppState, id: Id) -> Result<String, String> {
    let channel = hosted(state, id).await.map_err(|e| e.to_string())?;
    let Going { settings, key: with } = going(state, &channel).await;
    let key = match (with, public_key(&state.layout, id)) {
        (Key::Workspace, _) => workspace_public_key(state).ok_or("the workspace's key is not where it should be")?,
        (Key::Channel, Some(key)) => key,
        (Key::Channel, None) => make_key(state, &channel, COMMAND_LINE).await?,
    };
    let key_line = match with {
        Key::Workspace => format!("Workspace key (its account on the host writes to the repository): {key}"),
        Key::Channel => format!("Deploy key (add it to the repository, with write access): {key}"),
    };
    let rewrites: Vec<String> =
        as_shown(state, settings.clone()).await.rewrites.iter().map(|r| format!("{} → {}", r.from, r.to)).collect();
    let replacements: Vec<String> =
        settings.replacements.iter().map(|r| format!("{}{} → {}", if r.regex { "re:" } else { "" }, r.from, r.to)).collect();
    let none = |list: &[String]| if list.is_empty() { "none".to_owned() } else { list.join(", ") };
    let mut lines = vec![
        format!("{}: {}.", channel.name, standing_words(&settings, published_of(state, id).await.as_ref())),
        format!("Branches: {}.", none(&settings.branches)),
        format!("Left out: {} (and what a branch's {INTERNAL_FILE} names).", none(&settings.exclude)),
        format!("Addresses: {} (else {}).", none(&rewrites), settings.fallback),
        format!("Replaced: {}.", none(&replacements)),
        format!("Words that must not go out: {}.", none(&settings.words)),
        format!("Not searched for secrets: {} (and what a branch's {EXEMPT_FILE} names).", none(&settings.allow)),
        key_line,
    ];
    if settings.remote.is_empty() {
        lines.insert(1, "It has no address yet, and the workspace no base (`polybius mirror base`).".into());
    } else if !base_of(state).await.is_empty() {
        lines.insert(
            1,
            "It goes under the workspace's base (`polybius mirror base`), its repository's name set in its settings or \
             with `polybius mirror repository CHANNEL NAME`."
                .into(),
        );
    }
    if let Some(last) = read::<MirrorRun>(state, &last_key(id)).await {
        lines.push(format!("Last run, {}: {}", crate::backups::age(last.at), last.said));
    }
    if let Some(watched) = read::<MirrorWatch>(state, &watched_key(id)).await {
        lines.push(watched_words(&watched));
    }
    Ok(lines.join("\n"))
}

/// A dry run, in words.
fn plan_words(channel: &Channel, plan: &MirrorPlan) -> String {
    let mut lines = vec![format!(
        "Publishing {} to {}{}.",
        channel.name,
        plan.remote,
        if plan.first { " (the first publication there: a head or an admin confirms it)" } else { "" }
    )];
    if plan.branches.is_empty() {
        lines.push("Nothing new would go out.".into());
    }
    for branch in &plan.branches {
        let from = match &branch.from {
            Some(from) => format!("from {} to {}", &from[..from.len().min(7)], &branch.to[..branch.to.len().min(7)]),
            None => "new there".to_owned(),
        };
        lines.push(format!("{}: {} commits, {from}.", branch.name, branch.total));
        for commit in &branch.commits {
            let signed = if commit.signed { ", signed" } else { "" };
            lines.push(format!("  {} {} ({}{signed})", &commit.id[..commit.id.len().min(7)], commit.summary, commit.author));
        }
        if branch.total > branch.commits.len() as u64 {
            lines.push(format!("  … and {} more.", branch.total - branch.commits.len() as u64));
        }
    }
    lines.push(format!("In all: {} commits.", plan.commits));
    if let Some(branch) = &plan.files_of {
        lines.push(format!("The files at the tip of {branch} ({}):", plan.files_total));
        lines.extend(plan.files.iter().map(|f| format!("  {f}")));
        if plan.files_total > plan.files.len() as u64 {
            lines.push(format!("  … and {} more.", plan.files_total - plan.files.len() as u64));
        }
    }
    if !plan.exempt.is_empty() {
        lines.push(format!("Let through the scan by the branches' {EXEMPT_FILE}:"));
        lines.extend(plan.exempt.iter().map(|r| format!("  {r}")));
        if plan.exempt_new {
            lines.push("  (Changed since it was last published by hand: a head or an admin publishes by hand once.)".into());
        }
    }
    if plan.findings_total == 0 {
        lines.push("The scan found nothing that must not go out.".into());
    } else {
        lines.push(format!(
            "The scan found {} things that must not go out (nothing is published until none is left):",
            plan.findings_total
        ));
        for finding in &plan.findings {
            let kind = match finding.kind {
                FindingKind::Excluded => "left out",
                FindingKind::Address => "address",
                FindingKind::Secret => "secret",
                FindingKind::Word => "word",
            };
            lines.push(format!("  [{kind}] {}", finding_words(finding)));
        }
    }
    lines.join("\n")
}

/// `polybius mirror dry-run CHANNEL`.
pub async fn dry_run_words(state: &AppState, id: Id) -> Result<String, String> {
    let channel = hosted(state, id).await.map_err(|e| e.to_string())?;
    let plan = dry_run(state, &channel).await?;
    let mut said = plan_words(&channel, &plan);
    if plan.first && plan.findings_total == 0 && plan.commits > 0 {
        said.push_str(&format!(
            "\nTo publish it (once it is on): polybius mirror publish {} --confirm {}",
            channel.name, plan.commits
        ));
    }
    Ok(said)
}

/// `polybius mirror publish CHANNEL [--confirm N]`.
pub async fn publish_words(state: &AppState, id: Id, confirmed: Option<u64>) -> Result<String, String> {
    let channel = hosted(state, id).await.map_err(|e| e.to_string())?;
    publish(state, &channel, By::CommandLine, true, confirmed).await
}

#[cfg(test)]
mod tests;
