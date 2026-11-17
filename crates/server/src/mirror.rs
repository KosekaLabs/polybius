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
//!   key it knows (GitHub's, pinned here) or the one an admin gave;
//! - never forced: what the repository holds that Polybius did not publish there stays, and the push is refused.
//!
//! It is off until an admin turns it on for the channel, and the first publication to a repository is never made by
//! itself: an admin confirms it, with the number of commits a dry run said would go out. The heads set the rest
//! (where to, which branches, what is left out, how addresses are rewritten, the texts replaced, the words that must not
//! go out); a change of the repository turns it off again. Everything is in the settings table (`mirror:<channel>`,
//! `mirror_published:<channel>`, `mirror_last:<channel>`, `mirror_exempt:<channel>`); the twins are made in a
//! repository of the channel's own (`Layout::mirror_repository`), which remembers what each commit became.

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
use polybius_protocol::{
    Channel, ChannelKind, Id, RepositoryKind,
    access::{self, Act, Standing},
    mirror::{
        AddressRewrite, DEFAULT_BRANCHES, DEFAULT_EXCLUDE, DEFAULT_FALLBACK, EXEMPT_FILE, EditMirror, Finding, FindingKind,
        GITHUB, INTERNAL_FILE, Mirror, MirrorPlan, MirrorRun, MirrorSettings, PlannedBranch, PlannedCommit, PublishMirror,
        Published, PublishedBranch,
    },
    words::words,
};

use self::rules::{Exempt, Owner, Patterns, Replacer, Rewriter};
use crate::{
    AppState,
    access::Access,
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
    repos::Identity,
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

fn exempt_key(channel: Id) -> String {
    format!("mirror_exempt:{channel}")
}

/// The server's host, from the address people open (`host.example`).
fn host_of(origin: &str) -> String {
    let host = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    host.split([':', '/']).next().filter(|h| !h.is_empty()).unwrap_or("polybius").to_lowercase()
}

/// The settings a channel's publication has until a head changes them: nowhere yet, off, `dev` and the version
/// branches, the notes left out, the server's own addresses rewritten to GitHub's for each person.
pub fn defaults(state: &AppState) -> MirrorSettings {
    let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    MirrorSettings {
        remote: String::new(),
        branches: owned(&DEFAULT_BRANCHES),
        exclude: owned(&DEFAULT_EXCLUDE),
        rewrites: vec![AddressRewrite { from: format!("*@{}", host_of(&state.public_origin)), to: GITHUB.to_owned() }],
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

fn deploy_public(layout: &Layout, channel: Id) -> PathBuf {
    layout.mirror_keys().join(format!("{channel}.pub"))
}

/// The public half of a channel's deploy key, if it has one.
pub fn public_key(layout: &Layout, channel: Id) -> Option<String> {
    if !deploy_key(layout, channel).is_file() {
        return None;
    }
    let text = std::fs::read_to_string(deploy_public(layout, channel)).ok()?;
    Some(text.trim().to_owned()).filter(|k| !k.is_empty())
}

/// Makes a new deploy key for `channel` (the one before, if any, goes: the repository needs the new one). Answers its
/// public half.
pub async fn make_key(state: &AppState, channel: &Channel) -> Result<String, String> {
    let _one = KEYS.lock().await;
    let layout = &state.layout;
    let folder = layout.mirror_keys();
    crate::signing::private_folder(&layout.keys())
        .and_then(|()| crate::signing::private_folder(&folder))
        .map_err(|e| format!("could not make the keys' folder: {e}"))?;
    let new = folder.join(format!(".new-{}-{}", channel.id, std::process::id()));
    let new_public = new.with_extension("pub");
    let _ = std::fs::remove_file(&new);
    let _ = std::fs::remove_file(&new_public);
    let comment = format!("polybius publishes {}", channel.name);
    let made = crate::signing::keygen()
        .args(["-q", "-t", "ed25519", "-N", "", "-C", &comment, "-f"])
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
        std::fs::rename(&new_public, deploy_public(layout, channel.id))?;
        std::fs::rename(&new, deploy_key(layout, channel.id))
    })();
    placed.map_err(|e| {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&new_public);
        format!("could not keep the new key: {e}")
    })?;
    tracing::info!("Made a deploy key to publish #{}", channel.name);
    public_key(layout, channel.id).ok_or_else(|| "the new key is not where it should be".to_owned())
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

/// A word for the shell: in single quotes.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The SSH command a push to `host` runs (`GIT_SSH_COMMAND`): with the channel's deploy key only, trusting only the
/// host key known for it, never asking anything. The hosts' keys are written next to the deploy key.
fn ssh_command(layout: &Layout, channel: Id, host: &str, settings: &MirrorSettings) -> Result<String, String> {
    let key = deploy_key(layout, channel);
    if !key.is_file() {
        return Err("This channel has no deploy key yet: an admin makes it, then adds it to the repository.".into());
    }
    let mut known: Vec<String> = settings.host_key.lines().map(str::to_owned).filter(|l| !l.trim().is_empty()).collect();
    if host == "github.com" {
        known.push(GITHUB_HOST_KEY.to_owned());
    }
    if known.is_empty() {
        return Err(format!("Polybius knows no host key for {host}: an admin gives it (a line of known_hosts)."));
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

/// Whom each known address belongs to, and whose keys sign: every party's addresses (their username at the server's
/// host, the address Polybius gives them, the one they chose for their commits), each with them; and those addresses
/// of the parties who sign, each with their key, if Polybius keeps one.
async fn people(state: &AppState) -> (HashMap<String, Owner>, HashMap<String, PathBuf>) {
    let host = host_of(&state.public_origin);
    let mut owners = HashMap::new();
    let mut signers = HashMap::new();
    for user in crate::auth::all_users(&state.db).await.unwrap_or_default() {
        let choices = crate::signing::choices(state, &user).await;
        let github = match (&user.github_login, user.github_id) {
            (Some(login), Some(id)) => Some(format!("{id}+{login}@users.noreply.github.com")),
            _ => None,
        };
        let owner = Owner { username: user.username.clone(), github };
        let key = (choices.sign && crate::signing::public_key(&state.layout, user.id).is_some())
            .then(|| crate::signing::private_key(&state.layout, user.id));
        let derived = Identity::of(&user, &state.public_origin).address;
        for address in [format!("{}@{host}", user.username), derived, choices.identity.address] {
            let address = address.to_lowercase();
            owners.entry(address.clone()).or_insert_with(|| owner.clone());
            if let Some(key) = &key {
                signers.entry(address).or_insert_with(|| key.clone());
            }
        }
    }
    (owners, signers)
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
    if !channel.repository.as_ref().is_some_and(|r| r.kind == RepositoryKind::Hosted) {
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
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// What the twins are made from, in short: what is left out, how addresses are rewritten, the texts replaced, whose
/// each address is and which key signs for it.
fn fingerprint(settings: &MirrorSettings, owners: &HashMap<String, Owner>, signers: &HashMap<String, PathBuf>) -> String {
    use sha2::{Digest, Sha256};
    let mut owned: Vec<String> = owners.iter().map(|(a, o)| format!("{a} {} {:?}", o.username, o.github)).collect();
    owned.sort();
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
    Sha256::digest(given.to_string().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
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
    use sha2::{Digest, Sha256};
    Sha256::digest(rules.join("\n").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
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
        branches.push(PlannedBranch { name: name.clone(), from, to: tip.clone(), commits, total });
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
    let settings = settings_of(state, channel.id).await;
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

/// What git said when a push failed, in words.
fn push_failed(said: &str) -> String {
    let lower = said.to_lowercase();
    if lower.contains("permission denied") || lower.contains("publickey") {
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

/// Pushes the copy's branches that move to the remote, never forced.
async fn push(state: &AppState, channel: Id, settings: &MirrorSettings, made: &Made, moving: &[String]) -> Result<(), String> {
    let mut command = state.git.command();
    command.arg("--git-dir").arg(&made.repo).args(["push", "--porcelain", "--quiet", &settings.remote]);
    for name in moving {
        command.arg(format!("refs/heads/{name}:refs/heads/{name}"));
    }
    match remote_of(&state.layout, &settings.remote)? {
        Remote::Ssh(host) => {
            command.env("GIT_SSH_COMMAND", ssh_command(&state.layout, channel, &host, settings)?);
        }
        Remote::Folder(_) => {
            // (Nothing goes over SSH.)
            command.env("GIT_SSH_COMMAND", "false");
        }
    }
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
    Err(push_failed(&said))
}

/// Publishes a channel's code now: refused while it is off, for the first publication to a repository unless an admin
/// confirms it (`admin`, and `confirmed` the number of commits the dry run said), and if the scan finds anything.
/// Answers what it did; what it did or why it did not is kept as the last run.
pub async fn publish(state: &AppState, channel: &Channel, admin: bool, confirmed: Option<u64>) -> Result<String, String> {
    let lock = run_lock(channel.id);
    let _one = lock.lock().await;
    let done = publish_now(state, channel, admin, confirmed).await;
    match &done {
        Ok(said) => keep_last(state, channel.id, true, said).await,
        Err(said) => keep_last(state, channel.id, false, said).await,
    }
    done
}

async fn publish_now(state: &AppState, channel: &Channel, admin: bool, confirmed: Option<u64>) -> Result<String, String> {
    let settings = settings_of(state, channel.id).await;
    if !settings.on {
        return Err("Publishing is off for this channel: an admin turns it on first.".into());
    }
    if settings.remote.is_empty() {
        return Err("Give the repository's address first.".into());
    }
    let published = published_of(state, channel.id).await;
    let first = published_here(published.as_ref(), &settings).is_none();
    if first && !admin {
        return Err("The first publication to a repository is an admin's to confirm.".into());
    }
    let (plan, made) = plan(state, channel, &settings).await?;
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
    if plan.findings_total > 0 {
        let first_found = plan.findings.first().map(finding_words).unwrap_or_default();
        return Err(format!(
            "Nothing was published: the scan found {} things that must not go out, the first: {first_found}. A dry run \
             lists them.",
            plan.findings_total
        ));
    }
    if plan.exempt_new && !admin {
        return Err(format!(
            "Nothing was published: what a branch's {EXEMPT_FILE} lets through the scan changed, and an admin publishes \
             by hand once after a dry run."
        ));
    }
    // (What an admin published with, they let through.)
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
    let moving: Vec<String> = plan.branches.iter().map(|b| b.name.clone()).collect();
    push(state, channel.id, &settings, &made, &moving).await?;
    approve().await?;
    let mut branches: Vec<PublishedBranch> = published_here(published.as_ref(), &settings)
        .map(|p| p.branches.iter().filter(|b| !moving.contains(&b.name)).cloned().collect())
        .unwrap_or_default();
    branches.extend(plan.branches.iter().map(|b| PublishedBranch { name: b.name.clone(), commit: b.to.clone() }));
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    let record = Published { remote: settings.remote.clone(), at: crate::db::now(), branches };
    write(state, &published_key(channel.id), &record).await.map_err(|e| e.to_string())?;
    let count = match plan.commits {
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    };
    Ok(format!("Published {count} to {} ({}).", settings.remote, moving.join(", ")))
}

// ---------------------------------------------------------------------------------------------------------------------
// By itself.

/// The channels whose publication waits for changes to settle.
static WAITING: LazyLock<std::sync::Mutex<HashSet<Id>>> = LazyLock::new(Default::default);

/// Tells the channel's publication that `branches` moved: if it is on, was published to its repository before, and
/// publishes one of them, it publishes once changes settle. The first publication is never made by itself.
pub async fn moved(state: &AppState, channel: Id, branches: &[String]) {
    let Some(settings) = read::<MirrorSettings>(state, &settings_key(channel)).await else { return };
    if !settings.on || !branches.iter().any(|b| rules::branch_chosen(&settings.branches, b)) {
        return;
    }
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
    match publish(state, &channel, false, None).await {
        Ok(said) => tracing::info!("#{}: {said}", channel.name),
        Err(problem) => {
            if before.is_some_and(|b| !b.ok && b.said == problem) {
                return;
            }
            let heads: Vec<Id> = crate::access::heads(&state.db).await.unwrap_or_default().iter().map(|h| h.id).collect();
            let said = words("Polybius did not publish {channel}'s code: {problem}")
                .with("channel", channel.shown_name())
                .with("problem", problem);
            crate::access::tell_people(state, &heads, &said.into()).await;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The routes.

/// What the one standing as `standing` sees of a channel's publication.
async fn view_of(state: &AppState, channel: Id, standing: &Standing) -> Mirror {
    let may_allow = access::may(standing, Act::AllowMirror, None);
    Mirror {
        channel_id: channel,
        settings: settings_of(state, channel).await,
        defaults: defaults(state),
        public_key: if may_allow { public_key(&state.layout, channel) } else { None },
        published: published_of(state, channel).await,
        last: read(state, &last_key(channel)).await,
        may_set: access::may(standing, Act::SetMirror, None),
        may_allow,
    }
}

/// The heads see a channel's publication, and the admins.
fn may_see(access: &Access) -> ApiResult<()> {
    if access::may(&access.standing, Act::SetMirror, None) || access::may(&access.standing, Act::AllowMirror, None) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(access::refusal(Act::SetMirror)))
    }
}

/// `GET /api/channels/{id}/mirror`: how the channel's code is published.
pub async fn view(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<Mirror>> {
    may_see(&access)?;
    hosted(&state, id).await?;
    Ok(Json(view_of(&state, id, &access.standing).await))
}

/// Changes the settings as `form` says (each checked), as `standing` may.
async fn change(state: &AppState, id: Id, standing: &Standing, form: &EditMirror) -> ApiResult<()> {
    let heads = form.remote.is_some()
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
    let mut settings = settings_of(state, id).await;
    if let Some(remote) = &form.remote {
        let remote = clean_remote(&state.layout, remote).map_err(bad)?;
        // Somewhere else, it waits for an admin to turn it on again.
        if remote != settings.remote {
            settings.on = false;
        }
        settings.remote = remote;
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
        settings.rewrites = rules::clean_rewrites(rewrites).map_err(bad)?;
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
            match remote_of(&state.layout, &settings.remote) {
                _ if settings.remote.is_empty() => return Err(bad("Give the repository's address first.".into())),
                Ok(Remote::Ssh(_)) if public_key(&state.layout, id).is_none() => {
                    return Err(bad("Make the deploy key first, and add it to the repository.".into()));
                }
                Err(problem) => return Err(bad(problem)),
                Ok(_) => {}
            }
        }
        settings.on = on;
    }
    write(state, &settings_key(id), &settings).await
}

/// `PATCH /api/channels/{id}/mirror`: changes how the channel's code is published.
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<EditMirror>,
) -> ApiResult<Json<Mirror>> {
    may_see(&access)?;
    hosted(&state, id).await?;
    to_completion(async move {
        change(&state, id, &access.standing, &form).await?;
        Ok(Json(view_of(&state, id, &access.standing).await))
    })
    .await
}

/// `POST /api/channels/{id}/mirror/key`: makes the channel's deploy key (a new one, if it had one).
pub async fn new_key(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<Mirror>> {
    access.require(Act::AllowMirror)?;
    let channel = hosted(&state, id).await?;
    to_completion(async move {
        make_key(&state, &channel).await.map_err(|problem| {
            tracing::error!("Could not make a deploy key for #{}: {problem}", channel.name);
            ApiError::BadRequest("The server could not make a deploy key (is ssh-keygen installed?).".into())
        })?;
        Ok(Json(view_of(&state, id, &access.standing).await))
    })
    .await
}

/// `POST /api/channels/{id}/mirror/dry-run`: what publishing now would push, and the scan of it.
pub async fn dry_run_now(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<MirrorPlan>> {
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    to_completion(async move { dry_run(&state, &channel).await.map(Json).map_err(|e| ApiError::BadRequest(e.into())) }).await
}

/// `POST /api/channels/{id}/mirror/publish`: publishes the channel's code now (the first time, an admin confirming the
/// number of commits).
pub async fn publish_by_hand(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<PublishMirror>,
) -> ApiResult<Json<Mirror>> {
    may_see(&access)?;
    let channel = hosted(&state, id).await?;
    let admin = access::may(&access.standing, Act::AllowMirror, None);
    to_completion(async move {
        publish(&state, &channel, admin, form.commits).await.map_err(|e| ApiError::BadRequest(e.into()))?;
        Ok(Json(view_of(&state, id, &access.standing).await))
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
    let conn = state.db.conn().await;
    let mut rows =
        conn.query("SELECT key FROM settings WHERE key LIKE 'mirror:%' ORDER BY key", ()).await.map_err(|e| e.to_string())?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(|e| e.to_string())? {
        let key: String = row.get(0).map_err(|e| e.to_string())?;
        if let Some(id) = key.strip_prefix("mirror:").and_then(|i| i.parse::<Id>().ok()) {
            ids.push(id);
        }
    }
    drop(rows);
    drop(conn);
    let mut lines = Vec::new();
    for id in ids {
        let Ok(channel) = hosted(state, id).await else { continue };
        let settings = settings_of(state, id).await;
        lines.push(format!("{} ({id}): {}.", channel.name, standing_words(&settings, published_of(state, id).await.as_ref())));
    }
    Ok(if lines.is_empty() { "No channel's code is published: each is set in its settings.".into() } else { lines.join("\n") })
}

/// `polybius mirror show CHANNEL`: how a channel's code is published, and its deploy key's public half (made first if
/// it has none).
pub async fn shown(state: &AppState, id: Id) -> Result<String, String> {
    let channel = hosted(state, id).await.map_err(|e| e.to_string())?;
    let settings = settings_of(state, id).await;
    let key = match public_key(&state.layout, id) {
        Some(key) => key,
        None => make_key(state, &channel).await?,
    };
    let rewrites: Vec<String> = settings.rewrites.iter().map(|r| format!("{} → {}", r.from, r.to)).collect();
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
        format!("Deploy key (add it to the repository, with write access): {key}"),
    ];
    if let Some(last) = read::<MirrorRun>(state, &last_key(id)).await {
        lines.push(format!("Last run, {}: {}", crate::backups::age(last.at), last.said));
    }
    Ok(lines.join("\n"))
}

/// A dry run, in words.
fn plan_words(channel: &Channel, plan: &MirrorPlan) -> String {
    let mut lines = vec![format!(
        "Publishing {} to {}{}.",
        channel.name,
        plan.remote,
        if plan.first { " (the first publication there: an admin confirms it)" } else { "" }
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
            lines.push("  (Changed since an admin last published: an admin publishes by hand once.)".into());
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
    publish(state, &channel, true, confirmed).await
}

#[cfg(test)]
mod tests;
