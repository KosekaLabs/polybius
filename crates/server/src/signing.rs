//! Signed commits. Polybius signs the commits it brings in from an agent's work (see `work::signed`), so that a host
//! such as GitHub shows them as verified: GitHub verifies an SSH signature only when the signing key belongs to the
//! account whose address is the commit's committer. So the commits an agent makes for a person come in authored and
//! committed by that person, signed with a key of their own; those it makes on its own initiative, committed by the
//! agent, signed with the agent's key. The agent stays visible in them through their trailers (`Asked-by`, and the
//! co-author line its harness writes).
//!
//! Each person and each agent has one ed25519 SSH key, made by the system's `ssh-keygen` (`POLYBIUS_SSH_KEYGEN`, else
//! `ssh-keygen` on the `PATH`) the first time it is needed: when a person turns signing on (at sign-up or later, and
//! it is on unless they turn it off), when an agent's commit is first signed. The keys stay in Polybius's own folder
//! (`Layout::signing_keys`: `<id>` the private half, mode 600, `<id>.pub` the public one, `retired/` the public halves
//! of the keys rotated away, `allowed_signers` to verify signatures), go into the backups like the push key, and are
//! never shown to an agent: its container holds none of them, and the server tools refuse the workspace's folder.
//!
//! Each person chooses, in their settings (`commit_name:<id>`, `commit_email:<id>`, `sign_commits:<id>`,
//! `agents_commit:<id>` in the settings table): the name and address on their commits (by default their name and the
//! address Polybius gives them, GitHub's own if they linked their GitHub account, see `Identity::of`), whether their
//! commits are signed (on), and whether the agents commit in their name (on; off, an agent's work for them is
//! committed in the agent's own name, signed with its key, and says who asked). Beside them, `agents_write:<id>`:
//! whether the agents may write messages in their name when they ask (on; see `chat::post_via`).
//!
//! Polybius never signs or rewrites a history: there is no command, setting or right for it, and none must be added.
//! Only the commits coming in from an agent's work are signed, once, as they come in. The one other place a key of
//! theirs signs is a channel's published copy (see `mirror`): another repository, made from the channel's, whose
//! commits (each the twin of one of the channel's, without the notes) are signed once as they are made, with the key
//! of whoever committed the one they copy, when it was signed; the channel's own history is never touched.

use std::path::{Path, PathBuf};

use axum::{Json, extract::State};
use polybius_protocol::{CommitSettings, EditCommits, Id, RetiredKey, SignUp, User};
use tokio::io::AsyncWriteExt;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult, to_completion},
    layout::Layout,
    repos::Identity,
};

/// The setting keeping the name on a person's commits (absent: their name shown).
fn name_key(user: Id) -> String {
    format!("commit_name:{user}")
}

/// The setting keeping the address on a person's commits (absent: the one Polybius gives them).
fn email_key(user: Id) -> String {
    format!("commit_email:{user}")
}

/// The setting saying a person's commits are not signed (`off`; absent: they are).
fn sign_key(user: Id) -> String {
    format!("sign_commits:{user}")
}

/// The setting saying the agents do not commit in a person's name (`off`; absent: they do).
fn agents_key(user: Id) -> String {
    format!("agents_commit:{user}")
}

/// The setting saying the agents do not write messages in a person's name (`off`; absent: they may, when asked).
fn writes_key(user: Id) -> String {
    format!("agents_write:{user}")
}

/// Whether the agents may write messages in `user`'s name when they ask (never in an agent's).
pub async fn agents_write(state: &AppState, user: &User) -> bool {
    if user.is_agent {
        return false;
    }
    crate::db::setting(&state.accounts, &writes_key(user.id)).await.ok().flatten().is_none_or(|v| v != "off")
}

/// How the commits made for someone are made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    /// The name and address on them.
    pub identity: Identity,
    /// Whether they are signed with the person's key, as committed by them.
    pub sign: bool,
    /// Whether the agents commit in the person's name.
    pub agents_commit: bool,
}

/// How the commits made for `user` are made, as they chose (an agent: in its own name, signed, as no one chooses
/// otherwise for it). An address they chose at the server's host is the one under their handle now: it follows them
/// when they are renamed, never staying on a handle someone else may take.
pub async fn choices(state: &AppState, user: &User) -> Choices {
    let derived = Identity::of(user, &state.public_origin);
    if user.is_agent {
        return Choices { identity: derived, sign: true, agents_commit: false };
    }
    let get = |key: String| async move { crate::db::setting(&state.accounts, &key).await.ok().flatten() };
    let name = get(name_key(user.id)).await.filter(|n| !n.is_empty()).unwrap_or(derived.name);
    let host = crate::repos::host_of(&state.public_origin);
    // (One kept before what an address may be was narrowed, which it no longer may be, is as if not chosen: it never
    // reaches the signers' list.)
    let chosen =
        get(email_key(user.id)).await.filter(|a| polybius_protocol::clean_commit_email(a).is_ok_and(|a| !a.is_empty()));
    let address = match chosen {
        Some(chosen) if at_host(&chosen, host).is_some() => format!("{}@{host}", user.username),
        Some(chosen) => chosen,
        None => derived.address,
    };
    let sign = get(sign_key(user.id)).await.is_none_or(|v| v != "off");
    let agents_commit = get(agents_key(user.id)).await.is_none_or(|v| v != "off");
    Choices { identity: Identity { name, address }, sign, agents_commit }
}

/// Whom an agent's work for `user` is authored by in its copies: the person, by the name and address they chose,
/// unless they would rather the agents commit in their own names (none then: the agent is the author).
pub async fn author_for(state: &AppState, user: &User) -> Option<Identity> {
    let choices = choices(state, user).await;
    choices.agents_commit.then_some(choices.identity)
}

// The keys.

/// One sign-in at a time makes or rotates a key, so no two make the same one.
static KEYS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The system's `ssh-keygen`.
pub(crate) fn program() -> PathBuf {
    std::env::var_os("POLYBIUS_SSH_KEYGEN").filter(|p| !p.is_empty()).map_or_else(|| PathBuf::from("ssh-keygen"), PathBuf::from)
}

/// `ssh-keygen` with a clean environment.
pub(crate) fn keygen() -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program());
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Where someone's private key is.
pub fn private_key(layout: &Layout, user: Id) -> PathBuf {
    layout.signing_keys().join(user.to_string())
}

/// Where someone's public key is.
fn public_path(layout: &Layout, user: Id) -> PathBuf {
    layout.signing_keys().join(format!("{user}.pub"))
}

/// Where the public halves of the keys rotated away are, each `<id>-<when, in milliseconds>.pub`.
fn retired_folder(layout: &Layout) -> PathBuf {
    layout.signing_keys().join("retired")
}

/// The file listing who signs with which key, for git to verify signatures (`gpg.ssh.allowedSignersFile`).
pub fn allowed_signers_file(layout: &Layout) -> PathBuf {
    layout.signing_keys().join("allowed_signers")
}

/// Makes a folder only the server's user may open (the keys' folders).
pub(crate) fn private_folder(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes the signing keys' folder, and the keys' folder holding it, both only the server's user may open.
fn keys_folder(layout: &Layout) -> std::io::Result<PathBuf> {
    private_folder(&layout.keys())?;
    private_folder(&layout.signing_keys())?;
    Ok(layout.signing_keys())
}

/// Sets a file's mode.
pub(crate) fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// Someone's public key (`ssh-ed25519 AAAA… polybius signing <username>`), if they have one.
pub fn public_key(layout: &Layout, user: Id) -> Option<String> {
    if !private_key(layout, user).is_file() {
        return None;
    }
    let text = std::fs::read_to_string(public_path(layout, user)).ok()?;
    let key = text.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

/// The keys someone rotated away, newest first.
pub fn retired(layout: &Layout, user: Id) -> Vec<RetiredKey> {
    let prefix = format!("{user}-");
    let mut found: Vec<RetiredKey> = std::fs::read_dir(retired_folder(layout))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let at = name.strip_prefix(&prefix)?.strip_suffix(".pub")?.parse::<i64>().ok()?;
            let key = std::fs::read_to_string(entry.path()).ok()?.trim().to_owned();
            (!key.is_empty()).then_some(RetiredKey { key, retired_at: at })
        })
        .collect();
    found.sort_by_key(|k| std::cmp::Reverse(k.retired_at));
    found
}

/// Makes a key for `user` in place of none (what a run cut short left is replaced).
async fn generate(layout: &Layout, user: &User) -> Result<(), String> {
    let folder = keys_folder(layout).map_err(|e| format!("could not make the keys' folder: {e}"))?;
    let new = folder.join(format!(".new-{}-{}", user.id, std::process::id()));
    let new_public = new.with_extension("pub");
    let _ = std::fs::remove_file(&new);
    let _ = std::fs::remove_file(&new_public);
    let comment = format!("polybius signing {}", user.username);
    let made = keygen()
        .args(["-q", "-t", "ed25519", "-N", "", "-C", &comment, "-f"])
        .arg(&new)
        .output()
        .await
        .map_err(|e| format!("{} could not run: {e}", program().display()))?;
    if !made.status.success() {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&new_public);
        return Err(format!("ssh-keygen failed: {}", String::from_utf8_lossy(&made.stderr).trim()));
    }
    let placed = (|| {
        set_mode(&new, 0o600)?;
        set_mode(&new_public, 0o644)?;
        // The public half first: a private key is only ever taken with its public half beside it.
        std::fs::rename(&new_public, public_path(layout, user.id))?;
        std::fs::rename(&new, private_key(layout, user.id))
    })();
    placed.map_err(|e| {
        let _ = std::fs::remove_file(&new);
        let _ = std::fs::remove_file(&new_public);
        format!("could not keep the new key: {e}")
    })
}

/// `user`'s private key, made first if they have none yet. Answers where it is.
pub async fn ensure_key(state: &AppState, user: &User) -> Result<PathBuf, String> {
    let made = {
        let _one = KEYS.lock().await;
        if public_key(&state.layout, user.id).is_some() {
            false
        } else {
            generate(&state.layout, user).await?;
            true
        }
    };
    if made {
        tracing::info!("Made a signing key for @{}", user.username);
        write_allowed_signers(state).await;
    }
    Ok(private_key(&state.layout, user.id))
}

/// Gives `user` a new key: the one before is retired (its public half kept, to verify what it signed; its private half
/// gone). Answers the new public key.
pub async fn rotate_key(state: &AppState, user: &User) -> Result<String, String> {
    {
        let _one = KEYS.lock().await;
        let layout = &state.layout;
        if let Some(old) = public_key(layout, user.id) {
            let folder = retired_folder(layout);
            private_folder(&folder).map_err(|e| format!("could not make the retired keys' folder: {e}"))?;
            let kept = folder.join(format!("{}-{}.pub", user.id, crate::db::now()));
            std::fs::write(&kept, format!("{old}\n")).map_err(|e| format!("could not keep the old key: {e}"))?;
            std::fs::remove_file(private_key(layout, user.id)).map_err(|e| format!("could not retire the old key: {e}"))?;
            let _ = std::fs::remove_file(public_path(layout, user.id));
        }
        generate(layout, user).await?;
    }
    tracing::info!("Rotated the signing key of @{}", user.username);
    write_allowed_signers(state).await;
    public_key(&state.layout, user.id).ok_or_else(|| "the new key is not where it should be".to_owned())
}

/// Signs `payload` (a commit without its signature) with the private key at `key`, as git does for SSH signatures
/// (namespace `git`). Answers the armored signature.
pub async fn sign(key: &Path, payload: &[u8]) -> Result<String, String> {
    let mut command = keygen();
    command.args(["-Y", "sign", "-n", "git", "-f"]).arg(key).stdin(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("{} could not run: {e}", program().display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload).await.map_err(|e| format!("could not hand ssh-keygen the commit: {e}"))?;
    }
    let out = child.wait_with_output().await.map_err(|e| format!("ssh-keygen failed: {e}"))?;
    let signature = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() || !signature.starts_with("-----BEGIN SSH SIGNATURE-----") {
        return Err(format!("ssh-keygen could not sign: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(signature)
}

/// Who signs with which key, as `ssh-keygen` reads it (`allowed_signers`, one for the installation): each party of
/// every workspace served, with their key and the keys they retired (what those signed still verifies), by each handle
/// they held at the server's host (`handle@host`) for the time they held it (`valid-after`, but when it was theirs
/// from the start, and `valid-before`, as `handle_history` says), the one they hold now included; and last by their
/// address on their commits, when it is another (GitHub's, one they chose elsewhere). Git verifies a commit at its
/// committer's time and names as its signer the first line with its key valid then: so what a party signed under a
/// handle names that handle, theirs then, and what the next holder signs under it names it only from when they took
/// it.
pub async fn allowed_signers(state: &AppState) -> String {
    let mut served = state.install().all();
    if !served.iter().any(|s| s.workspace.id == state.workspace.id) {
        served.insert(0, state.clone());
    }
    // (Each party once, as the first workspace they are a party of tells them.)
    let mut users: Vec<(&AppState, User)> = Vec::new();
    for here in &served {
        for user in crate::auth::all_users(&here.db).await.unwrap_or_default() {
            if !users.iter().any(|(_, known)| known.id == user.id) {
                users.push((here, user));
            }
        }
    }
    let history = crate::handle_history::all(&state.accounts).await.unwrap_or_default();
    let parties: Vec<(Id, &str)> = users.iter().map(|(_, u)| (u.id, u.username.as_str())).collect();
    let holders = crate::handle_history::Holders::of(&history, &parties);
    // (A time as `ssh-keygen` reads one, in UTC, to the second, as git gives a commit's: both bounds are kept to, so a
    // handle is valid from the first second it was held at its start, and until the last second it named its holder,
    // as `Holders::named` tells it: once given up, until someone took it.)
    let stamp = |second: i64| jiff::Timestamp::from_second(second).map(|t| t.strftime("%Y%m%d%H%M%SZ").to_string()).ok();
    let mut lines = String::new();
    for (here, user) in &users {
        let host = crate::repos::host_of(&here.public_origin);
        let address = choices(here, user).await.identity.address;
        let mut principals = Vec::new();
        // (Their address on their commits, when it is the one under the handle they hold now, is valid from when they
        // took it, as that handle is: before, it was someone else's.)
        let mut listed = false;
        // (Newest first: where a key verifies under two of their handles at once, one given up that no one took since
        // and the one they took after, `git` names the signer by the first, the one they took last.)
        for (held, first) in holders.of_user(user.id).into_iter().rev() {
            let mut at = format!("{}@{host}", held.handle);
            if held.until.is_none() && at.eq_ignore_ascii_case(&address) {
                at.clone_from(&address);
                listed = true;
            }
            let after = (held.since + 999).div_euclid(1000);
            let before = holders.named_until(held).map(|until| (until - 1).div_euclid(1000));
            if before.is_some_and(|before| before < after || before <= 0) {
                // (Held within one second, after a commit's of that second could tell, or only before 1970: never
                // theirs.)
                continue;
            }
            let mut options = String::new();
            // (`ssh-keygen` refuses a `valid-after` of 0, the epoch's: valid from then is valid from the start.)
            if let Some(after) = (!first && after > 0).then(|| stamp(after)).flatten() {
                options.push_str(&format!(",valid-after=\"{after}\""));
            }
            if let Some(before) = before.and_then(stamp) {
                options.push_str(&format!(",valid-before=\"{before}\""));
            }
            principals.push((at, options));
        }
        if !listed {
            principals.push((address, String::new()));
        }
        let keys =
            public_key(&state.layout, user.id).into_iter().chain(retired(&state.layout, user.id).into_iter().map(|k| k.key));
        for key in keys {
            // (The key's type and its base64, without its comment.)
            let bare: Vec<&str> = key.split_whitespace().take(2).collect();
            if bare.len() == 2 {
                for (principal, options) in &principals {
                    lines.push_str(&format!("{principal} namespaces=\"git\"{options} {} {}\n", bare[0], bare[1]));
                }
            }
        }
    }
    lines
}

/// One list is written at a time: it is the installation's, whichever workspace writes it.
static SIGNERS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Writes `allowed_signers` anew (after a key, an address or a handle changed, and at every start).
pub async fn write_allowed_signers(state: &AppState) {
    let _one = SIGNERS.lock().await;
    let text = allowed_signers(state).await;
    let path = allowed_signers_file(&state.layout);
    let written = keys_folder(&state.layout).and_then(|_| {
        let part = path.with_extension("part");
        std::fs::write(&part, text)?;
        set_mode(&part, 0o644)?;
        std::fs::rename(&part, &path)
    });
    if let Err(e) = written {
        tracing::warn!("Could not write the signers' list for verifying commits: {e}");
    }
}

// The settings.

/// How the commits made for `me` are made, with their key (made now if they sign and have none yet).
async fn settings_of(state: &AppState, me: &User) -> CommitSettings {
    let choices = choices(state, me).await;
    let derived = Identity::of(me, &state.public_origin);
    let key_problem = if choices.sign { ensure_key(state, me).await.err() } else { None };
    if let Some(problem) = &key_problem {
        tracing::error!("Could not make a signing key for @{}: {problem}", me.username);
    }
    CommitSettings {
        name: choices.identity.name,
        email: choices.identity.address,
        suggested_name: derived.name,
        suggested_email: derived.address,
        sign: choices.sign,
        agents_commit: choices.agents_commit,
        agents_write: agents_write(state, me).await,
        public_key: public_key(&state.layout, me.id),
        retired_keys: retired(&state.layout, me.id),
        key_problem: key_problem.map(|_| "The server could not make a signing key (is ssh-keygen installed?).".to_owned()),
    }
}

/// The handle an address at the server's host (`host`) is under, if it is at the host.
fn at_host<'a>(address: &'a str, host: &str) -> Option<&'a str> {
    address.rsplit_once('@').filter(|(_, at)| at.eq_ignore_ascii_case(host)).map(|(handle, _)| handle)
}

/// Why an address at the server's host is refused on someone's commits: it is another's handle's.
const OWN_HANDLE: &str = polybius_protocol::words::phrase("An address at this server on your commits is your own handle's.");

/// Keeps a person's choices, each only if given (an empty name or address: back to the suggested one). An address at
/// the server's host is only ever their own handle's (another's names someone else).
async fn keep(state: &AppState, me: &User, form: &EditCommits) -> ApiResult<()> {
    let bad = |problem: &'static str| ApiError::BadRequest(problem.into());
    let name = form.name.as_deref().map(polybius_protocol::clean_commit_name).transpose().map_err(bad)?;
    let email = form.email.as_deref().map(polybius_protocol::clean_commit_email).transpose().map_err(bad)?;
    let host = crate::repos::host_of(&state.public_origin);
    if let Some(handle) = email.as_deref().and_then(|email| at_host(email, host))
        && !handle.eq_ignore_ascii_case(&me.username)
    {
        return Err(bad(OWN_HANDLE));
    }
    let db = &state.accounts;
    if let Some(name) = &name {
        crate::db::set_setting(db, &name_key(me.id), (!name.is_empty()).then_some(name.as_str())).await?;
    }
    if let Some(email) = &email {
        crate::db::set_setting(db, &email_key(me.id), (!email.is_empty()).then_some(email.as_str())).await?;
    }
    if let Some(on) = form.sign {
        crate::db::set_setting(db, &sign_key(me.id), (!on).then_some("off")).await?;
    }
    if let Some(on) = form.agents_commit {
        crate::db::set_setting(db, &agents_key(me.id), (!on).then_some("off")).await?;
    }
    if let Some(on) = form.agents_write {
        crate::db::set_setting(db, &writes_key(me.id), (!on).then_some("off")).await?;
    }
    Ok(())
}

/// `GET /api/me/commits`: how the commits made for one are made, and one's public key.
pub async fn get(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<CommitSettings>> {
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent's commits are its own.".into()));
    }
    Ok(Json(settings_of(&state, &me).await))
}

/// `PATCH /api/me/commits`: changes how the commits made for one are made.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditCommits>,
) -> ApiResult<Json<CommitSettings>> {
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent's commits are its own.".into()));
    }
    to_completion(async move {
        keep(&state, &me, &form).await?;
        let settings = settings_of(&state, &me).await;
        // (The address in the signers' list follows the one on the commits.)
        if form.email.is_some() {
            write_allowed_signers(&state).await;
        }
        Ok(Json(settings))
    })
    .await
}

/// `POST /api/me/commits/key`: gives one a new signing key, the one before retired.
pub async fn rotate(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<CommitSettings>> {
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent's commits are its own.".into()));
    }
    to_completion(async move {
        rotate_key(&state, &me).await.map_err(|problem| {
            tracing::error!("Could not rotate the signing key of @{}: {problem}", me.username);
            ApiError::BadRequest("The server could not make a new signing key (is ssh-keygen installed?).".into())
        })?;
        Ok(Json(settings_of(&state, &me).await))
    })
    .await
}

/// Keeps what a new account chose at its sign-up (`form`, checked first by `check_sign_up`) about its commits, and
/// makes its key if it signs. What still cannot be kept (the database failing) is said in the log, not refused: the
/// account is made already, and the settings can change it.
pub async fn signed_up(state: &AppState, user: &User, form: &SignUp) {
    let choices = EditCommits {
        name: Some(form.commit_name.clone()),
        email: Some(form.commit_email.clone()),
        sign: Some(form.sign_commits),
        agents_commit: Some(form.agents_commit),
        agents_write: None,
    };
    if let Err(e) = keep(state, user, &choices).await {
        tracing::warn!("Could not keep how @{}'s commits are made: {e}", user.username);
    }
    if form.sign_commits
        && let Err(problem) = ensure_key(state, user).await
    {
        tracing::error!("Could not make a signing key for @{}: {problem}", user.username);
    }
}

/// Checks a sign-up's choices about commits before the account is made (as `username`, on a server people open at
/// `public_origin`), so a missing or bad name or address is refused first, as is what `keep` would not keep: every
/// account says the name and the address its commits carry (the address need not receive mail), and an address at the
/// server's host is only ever their own handle's.
pub fn check_sign_up(form: &SignUp, username: &str, public_origin: &str) -> ApiResult<()> {
    let bad = |problem: &'static str| ApiError::BadRequest(problem.into());
    if form.commit_name.trim().is_empty() {
        return Err(bad(polybius_protocol::words::phrase("Give the name your commits will carry.")));
    }
    if form.commit_email.trim().is_empty() {
        return Err(bad(polybius_protocol::words::phrase("Give the address your commits will carry (it need not receive mail).")));
    }
    polybius_protocol::clean_commit_name(&form.commit_name).map_err(bad)?;
    let email = polybius_protocol::clean_commit_email(&form.commit_email).map_err(bad)?;
    if let Some(handle) = at_host(&email, crate::repos::host_of(public_origin))
        && !handle.eq_ignore_ascii_case(username)
    {
        return Err(bad(OWN_HANDLE));
    }
    Ok(())
}

// The command line.

/// Everyone's public signing keys, people first then agents (`polybius keys`).
pub async fn listing(state: &AppState) -> Result<String, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for agents in [false, true] {
        for user in users.iter().filter(|u| u.is_agent == agents) {
            let address = choices(state, user).await.identity.address;
            let kind = if agents { "agent" } else { "person" };
            let key = public_key(&state.layout, user.id).unwrap_or_else(|| "no key yet".to_owned());
            lines.push(format!("@{} ({kind}, commits as {address}): {key}", user.username));
        }
    }
    Ok(if lines.is_empty() { "No one is here yet.".to_owned() } else { lines.join("\n") })
}

/// The name and address each person's commits carry (`polybius commits`).
pub async fn identities(state: &AppState) -> Result<String, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for user in users.iter().filter(|u| !u.is_agent) {
        let Identity { name, address } = choices(state, user).await.identity;
        lines.push(format!("@{}: {name} <{address}>", user.username));
    }
    Ok(if lines.is_empty() { "No one is here yet.".to_owned() } else { lines.join("\n") })
}

/// Sets the name and address on a person's commits (`sudo polybius commits USERNAME NAME ADDRESS`), as they would in
/// their own settings: the server's admin, for someone who has not yet.
pub async fn set_identity(state: &AppState, username: &str, name: &str, address: &str) -> Result<String, String> {
    let person = crate::access::person_named(state, username).await.map_err(|e| e.to_string())?;
    let form = EditCommits { name: Some(name.to_owned()), email: Some(address.to_owned()), ..EditCommits::default() };
    keep(state, &person, &form).await.map_err(|e| e.to_string())?;
    let Identity { name, address } = choices(state, &person).await.identity;
    Ok(format!("@{}'s commits carry {name} <{address}> from now on.", person.username))
}

/// One person's or agent's public signing key (`polybius keys show USERNAME`), made first for an agent, or for a
/// person who signs, if they have none yet.
pub async fn shown(state: &AppState, username: &str) -> Result<String, String> {
    let username = username.trim().trim_start_matches('@').to_lowercase();
    let found = crate::auth::user_where(&state.db, "username = ?1", username.as_str()).await.map_err(|e| e.to_string())?;
    let Some(user) = found else { return Err(format!("No one in the workspace is called @{username}.")) };
    if let Some(key) = public_key(&state.layout, user.id) {
        return Ok(key);
    }
    if !choices(state, &user).await.sign {
        return Err(format!("{} (@{}) does not sign their commits, and has no key.", user.display_name, user.username));
    }
    ensure_key(state, &user).await?;
    public_key(&state.layout, user.id).ok_or_else(|| "the key is not where it should be".to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Keeps a person's choices, as their settings do.
    #[tokio::test]
    async fn the_server_admin_sets_the_name_and_address_on_someones_commits() {
        let (state, data, _) = crate::agent_tools::tests::workspace("commit-identities").await;
        let said = set_identity(&state, "@Bo", "Bo Brown", "bo@example.com").await.unwrap();
        assert_eq!(said, "@bo's commits carry Bo Brown <bo@example.com> from now on.");
        let listed = identities(&state).await.unwrap();
        assert!(listed.contains("@bo: Bo Brown <bo@example.com>"), "{listed}");
        assert!(!listed.contains("@claude"), "{listed}");
        assert!(set_identity(&state, "bo", "Bo", "not an address").await.is_err());
        assert!(set_identity(&state, "claude", "Claude", "claude@example.com").await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    pub(crate) async fn keep_for_tests(state: &AppState, user: &User, form: &EditCommits) {
        keep(state, user, form).await.unwrap();
    }

    /// Runs git as a test does, with nothing of the machine's own settings.
    pub(crate) fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("LC_ALL", "C")
            .args(args)
            .output()
            .unwrap()
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[tokio::test]
    async fn keys_are_made_once_kept_private_and_rotated() {
        let (state, data, users) = crate::deploy::tests::people("signing-keys").await;
        let ada = &users[0];
        assert!(public_key(&state.layout, ada.id).is_none());
        let key = ensure_key(&state, ada).await.unwrap();
        assert_eq!(key, state.layout.signing_keys().join(ada.id.to_string()));
        let public = public_key(&state.layout, ada.id).unwrap();
        assert!(public.starts_with("ssh-ed25519 ") && public.ends_with(" polybius signing ada"), "{public}");
        #[cfg(unix)]
        {
            assert_eq!(mode(&key), 0o600);
            assert_eq!(mode(&state.layout.signing_keys()), 0o700);
            assert_eq!(mode(&state.layout.keys()), 0o700);
        }
        // Made once: asked again, the same key.
        ensure_key(&state, ada).await.unwrap();
        assert_eq!(public_key(&state.layout, ada.id).unwrap(), public);
        // The signers' list names her address with it.
        let listed = std::fs::read_to_string(allowed_signers_file(&state.layout)).unwrap();
        let bare: Vec<&str> = public.split_whitespace().take(2).collect();
        let address = Identity::of(ada, &state.public_origin).address;
        assert!(listed.contains(&format!("{address} namespaces=\"git\" {} {}\n", bare[0], bare[1])), "{listed}");

        // Rotated: a new key, the old one retired and still listed, to verify what it signed.
        let rotated = rotate_key(&state, ada).await.unwrap();
        assert_ne!(rotated, public);
        let retired = retired(&state.layout, ada.id);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].key, public);
        #[cfg(unix)]
        assert_eq!(mode(&private_key(&state.layout, ada.id)), 0o600);
        let listed = std::fs::read_to_string(allowed_signers_file(&state.layout)).unwrap();
        assert!(listed.contains(bare[1]) && listed.contains(rotated.split_whitespace().nth(1).unwrap()), "{listed}");

        // A signature git verifies with the list.
        let work = data.join("verify");
        std::fs::create_dir_all(&work).unwrap();
        assert!(git(&work, &["init", "--quiet"]).status.success());
        let signed = git(
            &work,
            &[
                "-c",
                "user.name=Ada",
                "-c",
                &format!("user.email={address}"),
                "-c",
                "gpg.format=ssh",
                "-c",
                &format!("user.signingkey={}", private_key(&state.layout, ada.id).display()),
                "commit",
                "--quiet",
                "--allow-empty",
                "-S",
                "-m",
                "signed",
            ],
        );
        assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
        let signers = format!("gpg.ssh.allowedSignersFile={}", allowed_signers_file(&state.layout).display());
        let verified = git(&work, &["-c", &signers, "verify-commit", "HEAD"]);
        assert!(verified.status.success(), "{}", String::from_utf8_lossy(&verified.stderr));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn what_was_signed_under_a_handle_names_its_holder_then_as_its_signer() {
        let (state, data, users) = crate::deploy::tests::people("signing-renamed").await;
        let (ada, bo) = (&users[0], &users[1]);
        ensure_key(&state, ada).await.unwrap();
        ensure_key(&state, bo).await.unwrap();
        let host = crate::repos::host_of(&state.public_origin);
        let work = data.join("renamed");
        std::fs::create_dir_all(&work).unwrap();
        assert!(git(&work, &["init", "--quiet"]).status.success());
        // A commit signed with `whose` key, committed as `handle@host` at `at` (seconds).
        let commit = |whose: Id, handle: &str, at: i64, message: &str| {
            let date = format!("@{at} +0000");
            let out = std::process::Command::new("git")
                .current_dir(&work)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .args(["-c", "user.name=Someone", "-c", &format!("user.email={handle}@{host}"), "-c", "gpg.format=ssh"])
                .args(["-c", &format!("user.signingkey={}", private_key(&state.layout, whose).display())])
                .args(["commit", "--quiet", "--allow-empty", "-S", "-m", message])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(git(&work, &["rev-parse", "HEAD"]).stdout).unwrap().trim().to_owned()
        };
        let now = crate::db::now() / 1000;
        let before = commit(ada.id, "ada", now - 86_400, "Ada's, as @ada");
        // Ada becomes @ade, and Bo takes @ada.
        for (user, handle) in [(ada, "ade"), (bo, "ada")] {
            let change = crate::accounts::Change { username: Some(handle), ..Default::default() };
            crate::accounts::change(&state.accounts, user.id, change).await.unwrap();
            crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(user.id)).await.unwrap();
        }
        // Bo took @ada an hour after Ada gave it up, not at once: no one held it in between.
        for change in [
            "UPDATE handle_history SET until = until + ?2 WHERE user_id = ?1 AND handle = 'bo'",
            "UPDATE handle_history SET since = since + ?2 WHERE user_id = ?1 AND handle = 'ada'",
        ] {
            state.accounts.conn().await.execute(change, (bo.id, 3_600_000_i64)).await.unwrap();
        }
        write_allowed_signers(&state).await;
        let bo_s = commit(bo.id, "ada", now + 86_400, "Bo's, as @ada");
        let ada_s = commit(ada.id, "ade", now + 86_400, "Ada's, as @ade");
        let signers = format!("gpg.ssh.allowedSignersFile={}", allowed_signers_file(&state.layout).display());
        // Each verifies, its signer named by the handle it was made under, its signer's then.
        // At the second of the rename, as `Holders::holder` tells it (a commit's time is to the second): the last second
        // Ada held @ada names it, the next her new handle, whatever the millisecond she was renamed at.
        let history = crate::handle_history::all(&state.accounts).await.unwrap();
        let given_up = history.iter().find(|h| h.user == ada.id && h.handle == "ada").and_then(|h| h.until).unwrap();
        let last = (given_up - 1).div_euclid(1000);
        let at_last = commit(ada.id, "ada", last, "Ada's, in her last second as @ada");
        let after = commit(ada.id, "ada", last + 1, "Ada's, a second later");
        // What Ada still made as @ada once Bo took it is hers, not his: it verifies under her handle then.
        let taken = history.iter().find(|h| h.user == bo.id && h.handle == "ada").map(|h| h.since).unwrap();
        let once_taken = commit(ada.id, "ada", taken.div_euclid(1000) + 1, "Ada's, as @ada once Bo took it");
        // Before he did, both of her lines are valid for her key (@ada until he took it, @ade from her rename): the
        // newest, listed first, names her signer.
        assert!(taken - given_up >= 3_600_000);
        let in_between = commit(ada.id, "ada", given_up.div_euclid(1000) + 1800, "Ada's, as @ada before anyone took it");
        let checks = [
            (&before, "ada"),
            (&bo_s, "ada"),
            (&ada_s, "ade"),
            (&at_last, "ada"),
            (&after, "ade"),
            (&in_between, "ade"),
            (&once_taken, "ade"),
        ];
        for (id, handle) in checks {
            let out = git(&work, &["-c", &signers, "log", "-1", "--format=%G? %GS", id]);
            let shown = String::from_utf8_lossy(&out.stdout);
            assert_eq!(shown.trim(), format!("G {handle}@{host}"), "{}", String::from_utf8_lossy(&out.stderr));
        }
        // Bo's address on his commits is the one under the handle he holds now: valid only from when he took it, not
        // while it was Ada's. Her @ada is valid for her key until then, as what she made under it after she gave it up
        // is still hers; his @bo, which no one took, stays valid for his.
        let stamp = |second: i64| jiff::Timestamp::from_second(second).unwrap().strftime("%Y%m%d%H%M%SZ").to_string();
        let after = stamp((taken + 999).div_euclid(1000));
        let text = std::fs::read_to_string(allowed_signers_file(&state.layout)).unwrap();
        let key_of = |user: Id| {
            let key = public_key(&state.layout, user).unwrap();
            key.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
        };
        let lines = |at: &str, key: &str| -> Vec<String> {
            text.lines().filter(|l| l.starts_with(&format!("{at}@{host} ")) && l.ends_with(key)).map(str::to_owned).collect()
        };
        let (ada_key, bo_key) = (key_of(ada.id), key_of(bo.id));
        let bo_s_line = format!("ada@{host} namespaces=\"git\",valid-after=\"{after}\" {bo_key}");
        assert_eq!(lines("ada", &bo_key), [bo_s_line], "{text}");
        let until = stamp((taken - 1).div_euclid(1000));
        // (Each held from the second their account was made, the first: the fixture made them at its first moments.)
        let born = stamp(1);
        let ada_s_line = format!("ada@{host} namespaces=\"git\",valid-after=\"{born}\",valid-before=\"{until}\" {ada_key}");
        assert_eq!(lines("ada", &ada_key), [ada_s_line], "{text}");
        let bo_line = format!("bo@{host} namespaces=\"git\",valid-after=\"{born}\" {bo_key}");
        assert_eq!(lines("bo", &bo_key), [bo_line], "{text}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_signers_list_holds_every_workspace_s_parties() {
        let two = crate::workspaces::tests::two("signers").await;
        for (state, user) in [(&two.first, &two.bo), (&two.second, &two.cy), (&two.first, &two.ada)] {
            ensure_key(state, user).await.unwrap();
        }
        // Written for either workspace, it is the one list of the installation, the same: Bo (only in the first) and
        // Cy (only in the second) are both in it, and Ada (in both) once, each by their address on their commits.
        let mut written = Vec::new();
        for state in [&two.first, &two.second] {
            write_allowed_signers(state).await;
            written.push(std::fs::read_to_string(allowed_signers_file(&state.layout)).unwrap());
        }
        assert_eq!(written[0], written[1]);
        let text = &written[0];
        for (state, user) in [(&two.first, &two.bo), (&two.second, &two.cy), (&two.first, &two.ada)] {
            let key = public_key(&state.layout, user.id).unwrap();
            let bare: Vec<&str> = key.split_whitespace().take(2).collect();
            let address = choices(state, user).await.identity.address;
            let theirs: Vec<&str> = text.lines().filter(|line| line.ends_with(&bare.join(" "))).collect();
            let by_address = theirs.iter().filter(|line| line.starts_with(&format!("{address} "))).count();
            assert_eq!(by_address, 1, "{}: {text}", user.username);
        }
        let mut lines: Vec<&str> = text.lines().collect();
        let all = lines.len();
        lines.sort_unstable();
        lines.dedup();
        assert_eq!(lines.len(), all, "{text}");
    }

    #[tokio::test]
    async fn agents_of_two_workspaces_sign_under_one_handle_each_with_its_own_key() {
        let two = crate::workspaces::tests::two("same-agent").await;
        // Each workspace's agent made @aria (as each workspace's first agent is), each with its own key.
        let mut agents = Vec::new();
        for state in [&two.first, &two.second] {
            let id = crate::accounts::add_agent(&state.accounts, state.workspace.id, "aria", "Aria").await.unwrap();
            crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await.unwrap();
            let aria = crate::auth::user_by_id(&state.db, id).await.unwrap().unwrap();
            ensure_key(state, &aria).await.unwrap();
            agents.push((state, aria));
        }
        write_allowed_signers(&two.first).await;
        let text = std::fs::read_to_string(allowed_signers_file(&two.first.layout)).unwrap();
        let work = two.root.join("same-agent");
        std::fs::create_dir_all(&work).unwrap();
        assert!(git(&work, &["init", "--quiet"]).status.success());
        let signers = format!("gpg.ssh.allowedSignersFile={}", allowed_signers_file(&two.first.layout).display());
        for (state, aria) in &agents {
            let host = crate::repos::host_of(&state.public_origin);
            // Its line names its address, valid from the start (each the first to hold @aria in its workspace), with
            // its own key.
            let key = public_key(&state.layout, aria.id).unwrap();
            let bare = key.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
            let lines: Vec<&str> = text.lines().filter(|l| l.ends_with(&bare)).collect();
            assert_eq!(lines, [format!("aria@{host} namespaces=\"git\" {bare}")], "{text}");
            // And what it signs verifies, its signer named by that address.
            let out = std::process::Command::new("git")
                .current_dir(&work)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=Aria", "-c", &format!("user.email=aria@{host}"), "-c", "gpg.format=ssh"])
                .args(["-c", &format!("user.signingkey={}", private_key(&state.layout, aria.id).display())])
                .args(["commit", "--quiet", "--allow-empty", "-S", "-m", "Aria's"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let out = git(&work, &["-c", &signers, "log", "-1", "--format=%G? %GS"]);
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), format!("G aria@{host}"));
        }
    }

    #[tokio::test]
    async fn a_person_chooses_how_their_commits_are_made() {
        let (state, data, users) = crate::deploy::tests::people("signing-choices").await;
        let (ada, claude) = (&users[0], &users[3]);
        let host = crate::repos::host_of(&state.public_origin).to_owned();
        // By default: their name and Polybius's address for them, signed, the agents committing in their name.
        let settings = settings_of(&state, ada).await;
        let derived = Identity::of(ada, &state.public_origin);
        assert_eq!((settings.name.as_str(), settings.email.as_str()), (derived.name.as_str(), derived.address.as_str()));
        assert_eq!((settings.suggested_name, settings.suggested_email), (derived.name.clone(), derived.address.clone()));
        assert!(settings.sign && settings.agents_commit && settings.key_problem.is_none());
        assert!(settings.public_key.as_deref().is_some_and(|k| k.starts_with("ssh-ed25519 ")));
        // Changed, each alone; an empty name goes back to the suggested one.
        let form =
            EditCommits { name: Some(" Ada L. ".into()), email: Some("ada@example.com".into()), ..EditCommits::default() };
        keep(&state, ada, &form).await.unwrap();
        let chosen = choices(&state, ada).await;
        assert_eq!(chosen.identity, Identity { name: "Ada L.".into(), address: "ada@example.com".into() });
        keep(&state, ada, &EditCommits { sign: Some(false), agents_commit: Some(false), ..EditCommits::default() })
            .await
            .unwrap();
        let chosen = choices(&state, ada).await;
        assert!(!chosen.sign && !chosen.agents_commit);
        assert_eq!(author_for(&state, ada).await, None);
        keep(&state, ada, &EditCommits { name: Some(String::new()), agents_commit: Some(true), ..EditCommits::default() })
            .await
            .unwrap();
        assert_eq!(
            author_for(&state, ada).await,
            Some(Identity { name: derived.name.clone(), address: "ada@example.com".into() })
        );
        // What is refused.
        for bad in [
            EditCommits { name: Some("<x>".into()), ..EditCommits::default() },
            EditCommits { email: Some("not an address".into()), ..EditCommits::default() },
            EditCommits { email: Some("a,b@example.com".into()), ..EditCommits::default() },
            EditCommits { email: Some("*@example.com".into()), ..EditCommits::default() },
            EditCommits { email: Some("!ada@example.com".into()), ..EditCommits::default() },
            // (Someone else's handle at this server.)
            EditCommits { email: Some(format!("bo@{host}")), ..EditCommits::default() },
        ] {
            assert!(keep(&state, ada, &bad).await.is_err());
        }
        // Her own at this server, chosen: it follows her handle when she is renamed (never left on one another takes).
        keep(&state, ada, &EditCommits { email: Some(format!("ADA@{host}")), ..EditCommits::default() }).await.unwrap();
        assert_eq!(choices(&state, ada).await.identity.address, format!("ada@{host}"));
        let renamed = User { username: "adele".into(), ..ada.clone() };
        assert_eq!(choices(&state, &renamed).await.identity.address, format!("adele@{host}"));
        // One kept before wildcards were refused is as if not chosen: it never names a signer.
        crate::db::set_setting(&state.accounts, &email_key(ada.id), Some("*@example.com")).await.unwrap();
        assert_eq!(choices(&state, ada).await.identity.address, derived.address);
        crate::db::set_setting(&state.accounts, &email_key(ada.id), None).await.unwrap();
        // An agent's are its own, signed.
        let agent = choices(&state, claude).await;
        assert!(agent.sign && !agent.agents_commit);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_command_line_lists_and_shows_the_keys() {
        let (state, data, users) = crate::deploy::tests::people("signing-cli").await;
        let (ada, claude) = (&users[0], &users[3]);
        let listed = listing(&state).await.unwrap();
        assert!(listed.contains("@ada (person, commits as ") && listed.contains(": no key yet"), "{listed}");
        // Shown, an agent's key is made first.
        let key = shown(&state, "claude").await.unwrap();
        assert_eq!(Some(key.clone()), public_key(&state.layout, claude.id));
        assert!(listing(&state).await.unwrap().contains("@claude (agent, commits as "));
        assert!(listing(&state).await.unwrap().contains(&key));
        // A person who does not sign has none to show.
        keep(&state, ada, &EditCommits { sign: Some(false), ..EditCommits::default() }).await.unwrap();
        assert!(shown(&state, "ada").await.unwrap_err().contains("does not sign their commits"));
        assert!(shown(&state, "nobody").await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
