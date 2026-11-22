//! Accounts: invites, sign-up, sign-in and sessions. Polybius keeps its own accounts (a username and a password,
//! hashed with Argon2id), and joining takes an invite. A session is a random token in an HTTP-only cookie; the database
//! keeps only its SHA-256, so a stolen database opens no session.

use polybius_protocol::words::words;
use std::sync::OnceLock;

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    Json,
    extract::{FromRef, FromRequestParts, State},
    http::request::Parts,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use polybius_protocol::{Event, Id, Invite, Role, Session, SignIn, SignUp, User, access::Act};
use sha2::{Digest, Sha256};

use crate::{
    AppState,
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

const SESSION_COOKIE: &str = "polybius_session";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A session lasts thirty days from sign-in.
const SESSION_DAYS: i64 = 30;
/// An invite is valid for seven days.
const INVITE_DAYS: i64 = 7;

/// A new random token (32 bytes, URL-safe base64).
pub fn new_token() -> ApiResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        tracing::error!("No randomness from the system: {e}");
        ApiError::Internal
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The hash of the session token a request carries, if any.
pub fn session_hash(headers: &axum::http::HeaderMap) -> Option<String> {
    CookieJar::from_headers(headers).get(SESSION_COOKIE).map(|c| token_hash(c.value()))
}

/// Whether a session (by its token's hash) is still open (in the installation's accounts).
pub async fn session_open(accounts: &Db, hash: &str) -> bool {
    matches!(crate::accounts::session_user(accounts, hash).await, Ok(Some(_)))
}

/// The person a session (by its token's hash) is open for, as the workspace `state` knows them, if it is open and
/// they are in it.
pub async fn session_person(state: &AppState, hash: &str) -> ApiResult<Option<User>> {
    let Some(id) = crate::accounts::session_user(&state.accounts, hash).await? else { return Ok(None) };
    user_by_id(&state.db, id).await
}

/// What the database keeps of a token.
pub fn token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// How many passwords are hashed or checked at once. Each takes about 19 MB and a core for a moment, so anonymous
/// sign-in attempts queue here instead of exhausting the server's memory.
/// The permit goes into the blocking work itself, so a client that hangs up does not free a slot while Argon2 still runs.
fn hashing() -> std::sync::Arc<tokio::sync::Semaphore> {
    static HASHING: OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = OnceLock::new();
    std::sync::Arc::clone(HASHING.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2))))
}

/// The longest password accepted, in characters.
pub const MAX_PASSWORD: usize = 1_000;

/// Hashes a password with Argon2id (on a blocking thread: it is slow on purpose).
pub async fn hash_password(password: String) -> ApiResult<String> {
    let permit = hashing().acquire_owned().await.map_err(|_| ApiError::Internal)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string())
    })
    .await
    .map_err(|_| ApiError::Internal)?
    .map_err(|e| {
        tracing::error!("Could not hash a password: {e}");
        ApiError::Internal
    })
}

/// A hash of no one's password, checked when the username is unknown so that a wrong username takes as long as a
/// wrong password.
fn decoy_hash() -> &'static str {
    static DECOY: OnceLock<String> = OnceLock::new();
    DECOY.get_or_init(|| Argon2::default().hash_password(b"polybius-decoy-password").map(|h| h.to_string()).unwrap_or_default())
}

/// Whether `password` matches `hash` (the decoy when there is no account, so that both take as long).
pub async fn verify_password(password: String, hash: Option<String>) -> bool {
    let Ok(permit) = hashing().acquire_owned().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let hash = hash.unwrap_or_else(|| decoy_hash().to_owned());
        PasswordHash::new(&hash)
            .map(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

/// A username is 2 to 32 characters among lowercase letters, digits, dots, hyphens and underscores.
pub fn clean_username(raw: &str) -> ApiResult<String> {
    let username = raw.trim().to_lowercase();
    let valid_chars = username.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !(2..=32).contains(&username.chars().count()) || !valid_chars {
        return Err(ApiError::BadRequest(
            "A username is 2 to 32 characters: lowercase letters, digits, dots, hyphens and underscores.".into(),
        ));
    }
    // The agents' handles are theirs, so a mention of @claude always reaches Claude.
    if crate::agents::reserved(&username) {
        return Err(ApiError::Conflict(words("The username {username} is taken.").with("username", username)));
    }
    Ok(username)
}

fn session_cookie(token: String, secure: bool) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE, token))
        .path("/")
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .max_age(cookie::time::Duration::days(SESSION_DAYS))
        .build()
}

/// Opens a session for `user_id` (in the installation's accounts) and returns the cookie that carries it.
pub(crate) async fn open_session(accounts: &Db, user_id: Id, secure: bool) -> ApiResult<Cookie<'static>> {
    let token = new_token()?;
    let created = now();
    accounts
        .conn()
        .await
        .execute(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            (token_hash(&token), user_id, created, created + SESSION_DAYS * DAY_MS),
        )
        .await?;
    Ok(session_cookie(token, secure))
}

/// The columns `user_from` reads, in order (from `users`, unaliased: whether they may update is their grants, admin or
/// update, `access.rs`).
pub const USER_COLUMNS: &str = "id, username, display_name, role, is_agent, avatar,
    (SELECT COUNT(*) FROM grants g WHERE g.user_id = users.id AND g.power IN ('admin', 'update')),
    github_login, github_id, bio, removed_at IS NOT NULL";

/// How many columns `USER_COLUMNS` names.
const USER_COLUMN_COUNT: usize = 11;

/// A user from a row that starts with `USER_COLUMNS`. An admin always may update Polybius; an agent is never an admin,
/// whatever was kept.
pub fn user_from(row: &turso::Row) -> turso::Result<User> {
    let is_agent: bool = row.get(4)?;
    let role = if is_agent {
        Role::Agent
    } else if row.get::<String>(3)? == Role::Head.id() {
        Role::Head
    } else {
        Role::Member
    };
    Ok(User {
        id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        role,
        is_agent,
        avatar: row.get(5)?,
        may_update: row.get::<i64>(6)? > 0,
        github_login: row.get(7)?,
        github_id: row.get(8)?,
        bio: row.get(9)?,
        removed: row.get(10)?,
    })
}

/// Reads one user, and their password's hash, by a condition on the `users` table (`WHERE` clause with one
/// parameter).
pub async fn user_where(db: &Db, condition: &str, param: impl turso::params::IntoValue) -> ApiResult<Option<(User, String)>> {
    let conn = db.conn().await;
    let mut rows =
        conn.query(format!("SELECT {USER_COLUMNS}, password_hash FROM users WHERE {condition}"), [param.into_value()?]).await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some((user_from(&row)?, row.get(USER_COLUMN_COUNT)?)))
}

/// One user by id.
pub async fn user_by_id(db: &Db, id: Id) -> ApiResult<Option<User>> {
    Ok(user_where(db, "id = ?1", id).await?.map(|(user, _)| user))
}

/// Every account, in the order they joined.
pub async fn all_users(db: &Db) -> ApiResult<Vec<User>> {
    let conn = db.conn().await;
    let mut rows = conn.query(format!("SELECT {USER_COLUMNS} FROM users ORDER BY id"), ()).await?;
    let mut users = Vec::new();
    while let Some(row) = rows.next().await? {
        users.push(user_from(&row)?);
    }
    Ok(users)
}

/// The signed-in person, taken from the session cookie. A handler that takes it answers `401` to anyone else.
pub struct CurrentUser(pub User);

impl<S> FromRequestParts<S> for CurrentUser
where
    S: Send + Sync,
    AppState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let jar = CookieJar::from_headers(&parts.headers);
        let token = jar.get(SESSION_COOKIE).ok_or(ApiError::Unauthorized)?.value().to_owned();
        // (The session is the installation's; the person, the workspace's: someone not in it gets `404`.)
        let id = crate::accounts::session_user(&state.accounts, &token_hash(&token)).await?.ok_or(ApiError::Unauthorized)?;
        let user = user_by_id(&state.db, id).await?.ok_or_else(crate::accounts::not_in_workspace)?;
        Ok(CurrentUser(user))
    }
}

/// `GET /api/session`: who is signed in (as this workspace knows them), the powers they hold, and their workspaces.
pub async fn me(State(state): State<AppState>, access: crate::access::Access) -> ApiResult<Json<Session>> {
    let workspaces = crate::workspaces::entries_for(&state.install, access.me.id).await?;
    Ok(Json(Session { me: access.me, powers: access.standing.powers, workspaces }))
}

/// `POST /api/session`: signs in.
pub async fn sign_in(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(form): Json<SignIn>,
) -> ApiResult<(CookieJar, Json<User>)> {
    let wrong = || ApiError::Unauthorized;
    if form.password.chars().count() > MAX_PASSWORD {
        return Err(wrong());
    }
    let found = crate::accounts::person_by_username(&state.accounts, &form.username.trim().to_lowercase()).await?;
    let hash = found.as_ref().map(|(_, hash)| hash.clone());
    let matches = verify_password(form.password, hash).await;
    let Some((id, _)) = found.filter(|_| matches) else {
        return Err(wrong());
    };
    let user = match user_by_id(&state.db, id).await? {
        Some(user) => user,
        None => crate::accounts::user(&state.accounts, None, id).await?.ok_or(ApiError::Internal)?,
    };
    let cookie = open_session(&state.accounts, user.id, state.secure_cookies).await?;
    Ok((jar.add(cookie), Json(user)))
}

/// `DELETE /api/session`: signs out.
pub async fn sign_out(State(state): State<AppState>, jar: CookieJar) -> ApiResult<CookieJar> {
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        state.accounts.conn().await.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash(cookie.value())]).await?;
    }
    Ok(jar.remove(Cookie::build(SESSION_COOKIE).path("/")))
}

/// `DELETE /api/sessions`: signs the person out of every device, this one too. Every session of theirs ends (each page
/// asks them to sign in again, its live connection closing within a minute), and no device of theirs gets a
/// notification until it signs in again (each gives its subscription again then).
pub async fn sign_out_everywhere(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    jar: CookieJar,
) -> ApiResult<CookieJar> {
    let conn = state.accounts.conn().await;
    conn.execute("DELETE FROM sessions WHERE user_id = ?1", [me.id]).await?;
    conn.execute("DELETE FROM push_subscriptions WHERE user_id = ?1", [me.id]).await?;
    tracing::info!("{} signed out of every device", me.username);
    Ok(jar.remove(Cookie::build(SESSION_COOKIE).path("/")))
}

/// `POST /api/users`: creates an account with an invite, and signs it in. It joins the invite's workspace (whichever
/// workspace's router took the request): its first person is its head, and the installation's first person an admin
/// too. An account joins no channel (heads and leads add people to channels), and gets a direct conversation with the
/// workspace's agent. What it chose about its commits and its language is kept with it (see `signing`).
pub async fn sign_up(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(mut form): Json<SignUp>,
) -> ApiResult<(CookieJar, Json<User>)> {
    to_completion(async move {
        let username = clean_username(&form.username)?;
        // An account is made with its passkey (Polybius has no passwords for new accounts).
        let Some(answer) = form.passkey.take() else {
            return Err(ApiError::BadRequest("An account is made with a passkey.".into()));
        };
        // A cheap check before the slow hashing (it is checked again, under the lock, before the account is created).
        let Some(workspace) = crate::accounts::open_invite(&state.accounts, &token_hash(form.invite.trim())).await? else {
            return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
        };
        // (The invite's workspace answers from here on.)
        let state =
            state.install.by_id(workspace).ok_or_else(|| ApiError::NotFound("This workspace does not exist.".into()))?;
        crate::signing::check_sign_up(&form)?;
        let language =
            polybius_protocol::clean_language(&form.language).map_err(|problem| ApiError::BadRequest(problem.into()))?;
        let display_name = match form.display_name.trim() {
            "" => username.clone(),
            name if name.chars().count() > 64 || name.chars().any(char::is_control) => {
                return Err(ApiError::BadRequest("A name is at most 64 characters, none of them a control character.".into()));
            }
            name => name.to_owned(),
        };
        let (handle, made) = crate::passkeys::sign_up_passkey(&username, &answer)?;
        let invite_hash = token_hash(form.invite.trim());
        let passkey = Some((handle.as_str(), &made, answer.name.as_str()));
        let user = create_account(&state, &username, &display_name, passkey, &invite_hash).await?;
        // What it chose besides: its language, and how its commits are made (its signing key made if it signs).
        if !language.is_empty() {
            crate::db::set_setting(&state.accounts, &crate::profile::language_key(user.id), Some(&language)).await?;
        }
        crate::signing::signed_up(&state, &user, &form).await;
        let cookie = open_session(&state.accounts, user.id, state.secure_cookies).await?;
        state.live.send_all(Event::UserJoined(user.clone()));
        crate::agents::open_direct_with(&state, user.id).await;
        // (The agent is told at their first connection, to welcome them.)
        crate::joined::joined(&state, user.id).await;
        Ok((jar.add(cookie), Json(user)))
    })
    .await
}

/// Makes the account `username` with the invite whose token hashes to `invite_hash`, and spends the invite, in one
/// transaction of the installation's accounts (the invite and the username are checked again, under its lock); then
/// the workspace's copy of its parties takes them in. The workspace's first person is its head; the installation's
/// first, an admin too, and the invites the server printed at its starts are then spent. No account joins a channel by
/// itself, the first one included: heads make the channels and add people to them.
async fn create_account(
    state: &AppState,
    username: &str,
    display_name: &str,
    passkey: Option<(&str, &crate::passkeys::Made, &str)>,
    invite_hash: &str,
) -> ApiResult<User> {
    let created = now();
    let workspace = state.workspace.id;
    let (id, first) = {
        let conn = state.accounts.conn().await;
        let mut rows = conn
            .query(
                "SELECT 1 FROM invites WHERE token_hash = ?1 AND workspace_id = ?2 AND used_by IS NULL AND expires_at > ?3",
                (invite_hash, workspace, created),
            )
            .await?;
        if rows.next().await?.is_none() {
            return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
        }
        drop(rows);
        let mut rows = conn.query("SELECT 1 FROM users WHERE username = ?1", [username]).await?;
        if rows.next().await?.is_some() {
            return Err(ApiError::Conflict(words("The username {username} is taken.").with("username", username)));
        }
        drop(rows);
        let mut rows = conn.query("SELECT COUNT(*) FROM users WHERE is_agent = 0", ()).await?;
        let first = rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0) == 0;
        drop(rows);
        let mut rows = conn
            .query(
                "SELECT COUNT(*) FROM workspace_members m JOIN users u ON u.id = m.user_id
                 WHERE m.workspace_id = ?1 AND u.is_agent = 0",
                [workspace],
            )
            .await?;
        let first_here = rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0) == 0;
        drop(rows);

        conn.execute("BEGIN", ()).await?;
        let created_user = async {
            let role = if first_here { Role::Head } else { Role::Member };
            let id = crate::accounts::add_person(&conn, username, display_name, "", workspace, role, created).await?;
            conn.execute("UPDATE invites SET used_by = ?1 WHERE token_hash = ?2", (id, invite_hash)).await?;
            if let Some((handle, made, name)) = passkey {
                crate::passkeys::keep_sign_up(&conn, id, handle, made, name).await?;
            }
            if first {
                conn.execute(
                    "INSERT INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, 'admin', NULL, ?2)",
                    (id, created),
                )
                .await?;
                // The first person exists: the invites the server printed at its starts are spent.
                conn.execute("DELETE FROM invites WHERE created_by IS NULL AND used_by IS NULL", ()).await?;
            }
            Ok::<_, ApiError>(id)
        }
        .await;
        match created_user {
            Ok(id) => {
                conn.execute("COMMIT", ()).await?;
                (id, first)
            }
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e);
            }
        }
    };
    crate::accounts::mirror_parties(&state.accounts, &state.db, workspace, Some(id)).await?;
    if first {
        state.install.mirror_grants().await?;
    }
    user_by_id(&state.db, id).await?.ok_or(ApiError::Internal)
}

/// The setting that remembers the invite the server printed at its last start (its token's hash).
const STARTUP_INVITE: &str = "startup_invite";

/// Withdraws the invite the server printed at its last start, if no one used it, before it prints another.
pub async fn forget_startup_invite(accounts: &Db) -> ApiResult<()> {
    let Some(hash) = crate::db::setting(accounts, STARTUP_INVITE).await? else { return Ok(()) };
    accounts.conn().await.execute("DELETE FROM invites WHERE token_hash = ?1 AND used_by IS NULL", [hash.as_str()]).await?;
    crate::db::set_setting(accounts, STARTUP_INVITE, None).await
}

/// Makes the invite the server prints at its start while there is no account (to the workspace `state`, the
/// installation's first), and remembers it.
pub async fn startup_invite(state: &AppState) -> ApiResult<Invite> {
    let invite = create_invite(state, None).await?;
    crate::db::set_setting(&state.accounts, STARTUP_INVITE, Some(&token_hash(&invite.token))).await?;
    Ok(invite)
}

/// Creates an invite to the workspace `state` on behalf of `created_by` (none for the one the server makes at its first
/// start).
pub async fn create_invite(state: &AppState, created_by: Option<Id>) -> ApiResult<Invite> {
    let token = new_token()?;
    let created = now();
    let expires_at = created + INVITE_DAYS * DAY_MS;
    state
        .accounts
        .conn()
        .await
        .execute(
            "INSERT INTO invites (token_hash, workspace_id, created_by, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            (token_hash(&token), state.workspace.id, created_by, created, expires_at),
        )
        .await?;
    Ok(Invite { token, expires_at })
}

/// `POST /api/invites`: a head invites someone into their workspace.
pub async fn invite(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> ApiResult<Json<Invite>> {
    crate::access::require(&polybius_protocol::access::Standing::of(&user), Act::Invite)?;
    Ok(Json(create_invite(&state, Some(user.id)).await?))
}

/// Whether the installation has no person yet (the server then prints an invite for the first one).
pub async fn is_empty(accounts: &Db) -> ApiResult<bool> {
    Ok(crate::accounts::people_count(accounts).await? == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database of its own, in a folder of its own, removed when the test ends.
    async fn database(name: &str) -> (Db, std::path::PathBuf) {
        let folder = std::env::temp_dir().join(format!("polybius-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        (Db::open(&folder.join("workspace.db").to_string_lossy()).await.unwrap(), folder)
    }

    async fn add(db: &Db, username: &str, admin: bool, agent: bool) -> turso::Result<u64> {
        db.conn()
            .await
            .execute(
                "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, created_at)
                 VALUES (?1, ?1, '!', ?2, ?3, 0)",
                (username, admin, agent),
            )
            .await
    }

    /// What a query counting rows answers.
    async fn count(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    #[tokio::test]
    async fn a_new_account_joins_no_channel() {
        let folder = std::env::temp_dir().join(format!("polybius-no-channel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&folder)).await.unwrap();
        let db = state.db.clone();
        // The first account is the admin's, with no channel made for it; the other invite the server printed is spent.
        let printed = [create_invite(&state, None).await.unwrap(), create_invite(&state, None).await.unwrap()];
        let ada = create_account(&state, "ada", "Ada", None, &token_hash(&printed[0].token)).await.unwrap();
        assert!(ada.role == Role::Head && ada.may_update);
        assert!(crate::access::powers(&db, &ada).await.unwrap().admin);
        assert_eq!(user_by_id(&db, ada.id).await.unwrap().as_ref(), Some(&ada));
        assert_eq!(count(&db, "SELECT COUNT(*) FROM channels").await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 0);
        let spent = create_account(&state, "bob", "Bob", None, &token_hash(&printed[1].token)).await;
        assert!(matches!(spent, Err(ApiError::Forbidden(_))));

        // The admin makes a channel: someone invited then joins it only once the admin adds them.
        db.conn()
            .await
            .execute_batch(
                "INSERT INTO channels (kind, name, display_name, created_by, created_at)
                 VALUES ('channel', 'design', 'Design', 1, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0);",
            )
            .await
            .unwrap();
        let invite = create_invite(&state, Some(ada.id)).await.unwrap();
        let bo = create_account(&state, "bo", "Bo", None, &token_hash(&invite.token)).await.unwrap();
        assert!(bo.role == Role::Member && !bo.may_update);
        assert!(!crate::access::powers(&db, &bo).await.unwrap().admin);
        assert_eq!(user_by_id(&db, bo.id).await.unwrap().as_ref(), Some(&bo));
        assert_eq!(count(&db, &format!("SELECT COUNT(*) FROM members WHERE user_id = {}", bo.id)).await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 1);
        // An invite makes one account, and a username is one person's.
        let again = create_account(&state, "cy", "Cy", None, &token_hash(&invite.token)).await;
        assert!(matches!(again, Err(ApiError::Forbidden(_))));
        let other = create_invite(&state, Some(ada.id)).await.unwrap();
        let taken = create_account(&state, "bo", "Bo", None, &token_hash(&other.token)).await;
        assert!(matches!(taken, Err(ApiError::Conflict(_))));
        // The accounts are the installation's: each in it, with their role in the workspace; the invites spent there.
        let in_it = crate::accounts::memberships(&state.accounts, bo.id).await.unwrap();
        assert_eq!(in_it.iter().map(|(w, role)| (w.id, *role)).collect::<Vec<_>>(), vec![(1, Role::Member)]);
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM invites WHERE used_by IS NOT NULL").await, 2);
        drop((db, state));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn signing_out_everywhere_ends_every_session_and_notification() {
        use axum::extract::State;
        let folder = std::env::temp_dir().join(format!("polybius-everywhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&folder)).await.unwrap();
        let first = create_invite(&state, None).await.unwrap();
        let ada = create_account(&state, "ada", "Ada", None, &token_hash(&first.token)).await.unwrap();
        let other = create_invite(&state, Some(ada.id)).await.unwrap();
        let bo = create_account(&state, "bo", "Bo", None, &token_hash(&other.token)).await.unwrap();
        // Ada on two devices (one with notifications), Bo on one.
        let (phone, computer, bos) = (
            open_session(&state.accounts, ada.id, false).await.unwrap(),
            open_session(&state.accounts, ada.id, false).await.unwrap(),
            open_session(&state.accounts, bo.id, false).await.unwrap(),
        );
        state
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO push_subscriptions (endpoint, user_id, p256dh, auth, created_at) VALUES ('e', ?1, 'k', 'a', 0)",
                [ada.id],
            )
            .await
            .unwrap();
        let jar = CookieJar::new().add(computer.clone());
        let jar = sign_out_everywhere(State(state.clone()), CurrentUser(ada.clone()), jar).await.unwrap();
        assert!(jar.get(SESSION_COOKIE).is_none_or(|c| c.value().is_empty()));
        for (cookie, open) in [(&phone, false), (&computer, false), (&bos, true)] {
            assert_eq!(session_open(&state.accounts, &token_hash(cookie.value())).await, open);
        }
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM push_subscriptions").await, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_sign_up_keeps_how_its_commits_are_made_and_its_language() {
        use axum::{Json, extract::State};
        let data = std::env::temp_dir().join(format!("polybius-signup-commits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        let invite = create_invite(&state, None).await.unwrap();
        // A client from before these were asked: the defaults (signed, the agents committing in one's name).
        let mut older: SignUp = serde_json::from_value(serde_json::json!({
            "invite": invite.token, "username": "ada", "display_name": "Ada", "password": "",
        }))
        .unwrap();
        assert!(older.sign_commits && older.agents_commit && older.commit_name.is_empty() && older.language.is_empty());
        // (No account without its passkey.)
        let without = sign_up(State(state.clone()), CookieJar::new(), Json(older.clone())).await;
        assert!(matches!(without, Err(ApiError::BadRequest(_))));
        crate::passkeys::device::passkey_for(&state, &mut older, &crate::passkeys::device::Device::new(1)).await;
        let (_, Json(ada)) = sign_up(State(state.clone()), CookieJar::new(), Json(older)).await.unwrap();
        let settings = crate::signing::get(State(state.clone()), CurrentUser(ada.clone())).await.unwrap().0;
        let derived = crate::repos::Identity::of(&ada, &state.public_origin);
        assert_eq!((settings.name, settings.email), (derived.name, derived.address));
        assert!(settings.sign && settings.agents_commit && settings.public_key.is_some());
        assert!(crate::db::setting(&state.accounts, &crate::profile::language_key(ada.id)).await.unwrap().is_none());

        // One who chose: their name and address on commits, unsigned, the agents in their own names, in French.
        let invite = create_invite(&state, Some(ada.id)).await.unwrap();
        let mut form = SignUp {
            invite: invite.token,
            username: "bo".into(),
            display_name: "Bo".into(),
            password: String::new(),
            commit_name: "Bo B.".into(),
            commit_email: "bo@example.com".into(),
            sign_commits: false,
            agents_commit: false,
            language: "fr".into(),
            passkey: None,
        };
        crate::passkeys::device::passkey_for(&state, &mut form, &crate::passkeys::device::Device::new(2)).await;
        let (_, Json(bo)) = sign_up(State(state.clone()), CookieJar::new(), Json(form)).await.unwrap();
        let settings = crate::signing::get(State(state.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        assert_eq!((settings.name.as_str(), settings.email.as_str()), ("Bo B.", "bo@example.com"));
        assert!(!settings.sign && !settings.agents_commit && settings.public_key.is_none());
        assert_eq!(
            crate::db::setting(&state.accounts, &crate::profile::language_key(bo.id)).await.unwrap().as_deref(),
            Some("fr")
        );
        // Signing turned on later makes the key; a bad address is refused, at sign-up too.
        let on = polybius_protocol::EditCommits { sign: Some(true), ..Default::default() };
        let settings = crate::signing::edit(State(state.clone()), CurrentUser(bo.clone()), Json(on)).await.unwrap().0;
        assert!(settings.sign && settings.public_key.is_some());
        let bad = polybius_protocol::EditCommits { email: Some("nope".into()), ..Default::default() };
        assert!(crate::signing::edit(State(state.clone()), CurrentUser(bo.clone()), Json(bad)).await.is_err());
        let rotated = crate::signing::rotate(State(state.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        assert_ne!(rotated.public_key, settings.public_key);
        assert_eq!(rotated.retired_keys.len(), 1);
        let invite = create_invite(&state, Some(ada.id)).await.unwrap();
        let refused: SignUp = serde_json::from_value(serde_json::json!({
            "invite": invite.token, "username": "cy", "display_name": "Cy", "password": "",
            "commit_email": "not an address",
        }))
        .unwrap();
        // (Refused before its passkey is even asked for.)
        let asked = crate::passkeys::sign_up_start(State(state.clone()), axum::http::HeaderMap::new(), Json(refused.clone())).await;
        assert!(matches!(asked, Err(ApiError::BadRequest(_))));
        assert!(matches!(sign_up(State(state.clone()), CookieJar::new(), Json(refused)).await, Err(ApiError::BadRequest(_))));
        assert!(user_where(&state.db, "username = ?1", "cy").await.unwrap().is_none());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn accounts_from_before_have_no_github_link_until_one_is_made() {
        let (_, folder) = database("github-before").await;
        let path = folder.join("older.db").to_string_lossy().into_owned();
        let db = Db::open_before(&path, 22).await.unwrap();
        add(&db, "ada", true, false).await.unwrap();
        drop(db);
        let db = Db::open(&path).await.unwrap();
        let (ada, hash) = user_where(&db, "username = ?1", "ada").await.unwrap().unwrap();
        assert_eq!((ada.github_login, ada.github_id, hash.as_str()), (None, None, "!"));
        db.conn()
            .await
            .execute("UPDATE users SET github_login = 'AdaL', github_id = 1234567 WHERE id = ?1", [ada.id])
            .await
            .unwrap();
        let (ada, hash) = user_where(&db, "id = ?1", ada.id).await.unwrap().unwrap();
        assert_eq!((ada.github_login.as_deref(), ada.github_id, hash.as_str()), (Some("AdaL"), Some(1_234_567), "!"));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
