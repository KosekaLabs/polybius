//! Accounts: invites, sign-up, sign-in and sessions. Polybius keeps its own accounts (a username and a password,
//! hashed with Argon2id), and joining takes an invite. A session is a random token in an HTTP-only cookie; the database
//! keeps only its SHA-256, so a stolen database opens no session.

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
use polybius_protocol::{Event, Id, Invite, SignIn, SignUp, User};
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

/// Whether a session (by its token's hash) is still open.
pub async fn session_open(db: &Db, hash: &str) -> bool {
    let conn = db.conn().await;
    match conn.query("SELECT 1 FROM sessions WHERE token_hash = ?1 AND expires_at > ?2", (hash, now())).await {
        Ok(mut rows) => matches!(rows.next().await, Ok(Some(_))),
        Err(_) => false,
    }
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
        return Err(ApiError::Conflict(format!("The username {username} is taken.")));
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

/// Opens a session for `user_id` and returns the cookie that carries it.
async fn open_session(db: &Db, user_id: Id, secure: bool) -> ApiResult<Cookie<'static>> {
    let token = new_token()?;
    let created = now();
    db.conn()
        .await
        .execute(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            (token_hash(&token), user_id, created, created + SESSION_DAYS * DAY_MS),
        )
        .await?;
    Ok(session_cookie(token, secure))
}

/// The columns `user_from` reads, in order.
pub const USER_COLUMNS: &str =
    "id, username, display_name, is_admin, is_agent, avatar, may_deploy, github_login, github_id, bio";

/// How many columns `USER_COLUMNS` names.
const USER_COLUMN_COUNT: usize = 10;

/// A user from a row that starts with `USER_COLUMNS`. The admin always may update Polybius (the right is kept in
/// `may_deploy`, its name from when updates were called deploys).
pub fn user_from(row: &turso::Row) -> turso::Result<User> {
    let is_admin: bool = row.get(3)?;
    let granted: bool = row.get(6)?;
    Ok(User {
        id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        is_admin,
        is_agent: row.get(4)?,
        avatar: row.get(5)?,
        may_update: is_admin || granted,
        github_login: row.get(7)?,
        github_id: row.get(8)?,
        bio: row.get(9)?,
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
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                format!(
                    "SELECT {USER_COLUMNS} FROM users
                     WHERE id = (SELECT user_id FROM sessions WHERE token_hash = ?1 AND expires_at > ?2)"
                ),
                (token_hash(&token), now()),
            )
            .await?;
        let row = rows.next().await?.ok_or(ApiError::Unauthorized)?;
        Ok(CurrentUser(user_from(&row)?))
    }
}

/// `GET /api/session`: who is signed in.
pub async fn me(CurrentUser(user): CurrentUser) -> Json<User> {
    Json(user)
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
    let found = user_where(&state.db, "username = ?1", form.username.trim().to_lowercase()).await?;
    let hash = found.as_ref().map(|(_, hash)| hash.clone());
    let matches = verify_password(form.password, hash).await;
    let Some((user, _)) = found.filter(|_| matches) else {
        return Err(wrong());
    };
    let cookie = open_session(&state.db, user.id, state.secure_cookies).await?;
    Ok((jar.add(cookie), Json(user)))
}

/// `DELETE /api/session`: signs out.
pub async fn sign_out(State(state): State<AppState>, jar: CookieJar) -> ApiResult<CookieJar> {
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        state.db.conn().await.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash(cookie.value())]).await?;
    }
    Ok(jar.remove(Cookie::build(SESSION_COOKIE).path("/")))
}

/// `POST /api/users`: creates an account with an invite, and signs it in. The first account is the space's admin. An
/// account joins no channel (the admin adds people to channels), and gets a direct conversation with the agent.
pub async fn sign_up(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(form): Json<SignUp>,
) -> ApiResult<(CookieJar, Json<User>)> {
    to_completion(async move {
        let username = clean_username(&form.username)?;
        if !(10..=MAX_PASSWORD).contains(&form.password.chars().count()) {
            return Err(ApiError::BadRequest("A password is 10 to 1,000 characters.".into()));
        }
        // A cheap check before the slow hashing (it is checked again, under the lock, before the account is created).
        if !invite_valid(&state.db, &token_hash(form.invite.trim())).await? {
            return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
        }
        let display_name = match form.display_name.trim() {
            "" => username.clone(),
            name if name.chars().count() > 64 || name.chars().any(char::is_control) => {
                return Err(ApiError::BadRequest("A name is at most 64 characters, none of them a control character.".into()));
            }
            name => name.to_owned(),
        };
        let password_hash = hash_password(form.password).await?;
        let invite_hash = token_hash(form.invite.trim());
        let user = create_account(&state.db, &username, &display_name, &password_hash, &invite_hash).await?;
        let cookie = open_session(&state.db, user.id, state.secure_cookies).await?;
        state.live.send_all(Event::UserJoined(user.clone()));
        crate::agents::open_direct_with(&state, user.id).await;
        Ok((jar.add(cookie), Json(user)))
    })
    .await
}

/// Makes the account `username` with the invite whose token hashes to `invite_hash`, and spends the invite, in one
/// transaction (the invite and the username are checked again, under the database's lock). The first account is the
/// workspace's admin, and the invites the server printed at its starts are then spent. No account joins a channel by
/// itself, the first one included: the admin makes the channels and adds people to them.
async fn create_account(
    db: &Db,
    username: &str,
    display_name: &str,
    password_hash: &str,
    invite_hash: &str,
) -> ApiResult<User> {
    let created = now();
    let conn = db.conn().await;
    let mut rows = conn
        .query("SELECT 1 FROM invites WHERE token_hash = ?1 AND used_by IS NULL AND expires_at > ?2", (invite_hash, created))
        .await?;
    if rows.next().await?.is_none() {
        return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
    }
    drop(rows);
    let mut rows = conn.query("SELECT 1 FROM users WHERE username = ?1", [username]).await?;
    if rows.next().await?.is_some() {
        return Err(ApiError::Conflict(format!("The username {username} is taken.")));
    }
    drop(rows);
    let mut rows = conn.query("SELECT COUNT(*) FROM users WHERE is_agent = 0", ()).await?;
    let first = rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0) == 0;
    drop(rows);

    conn.execute("BEGIN", ()).await?;
    let created_user = async {
        conn.execute(
            "INSERT INTO users (username, display_name, password_hash, is_admin, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (username, display_name, password_hash, first, created),
        )
        .await?;
        let id = conn.last_insert_rowid();
        conn.execute("UPDATE invites SET used_by = ?1 WHERE token_hash = ?2", (id, invite_hash)).await?;
        if first {
            // The admin exists: the invites the server printed at its starts are spent.
            conn.execute("DELETE FROM invites WHERE created_by IS NULL AND used_by IS NULL", ()).await?;
        }
        Ok::<_, turso::Error>(id)
    }
    .await;
    let id = match created_user {
        Ok(id) => {
            conn.execute("COMMIT", ()).await?;
            id
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e.into());
        }
    };
    Ok(User {
        id,
        username: username.to_owned(),
        display_name: display_name.to_owned(),
        is_admin: first,
        is_agent: false,
        avatar: None,
        may_update: first,
        github_login: None,
        github_id: None,
        bio: String::new(),
    })
}

/// Whether an invite (by its token's hash) can still create an account.
async fn invite_valid(db: &Db, hash: &str) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn
        .query("SELECT 1 FROM invites WHERE token_hash = ?1 AND used_by IS NULL AND expires_at > ?2", (hash, now()))
        .await?;
    Ok(rows.next().await?.is_some())
}

/// The setting that remembers the invite the server printed at its last start (its token's hash).
const STARTUP_INVITE: &str = "startup_invite";

/// Withdraws the invite the server printed at its last start, if no one used it, before it prints another.
pub async fn forget_startup_invite(db: &Db) -> ApiResult<()> {
    let Some(hash) = crate::db::setting(db, STARTUP_INVITE).await? else { return Ok(()) };
    db.conn().await.execute("DELETE FROM invites WHERE token_hash = ?1 AND used_by IS NULL", [hash.as_str()]).await?;
    crate::db::set_setting(db, STARTUP_INVITE, None).await
}

/// Makes the invite the server prints at its start while there is no account, and remembers it.
pub async fn startup_invite(db: &Db) -> ApiResult<Invite> {
    let invite = create_invite(db, None).await?;
    crate::db::set_setting(db, STARTUP_INVITE, Some(&token_hash(&invite.token))).await?;
    Ok(invite)
}

/// Creates an invite on behalf of `created_by` (none for the one the server makes at its first start).
pub async fn create_invite(db: &Db, created_by: Option<Id>) -> ApiResult<Invite> {
    let token = new_token()?;
    let created = now();
    let expires_at = created + INVITE_DAYS * DAY_MS;
    db.conn()
        .await
        .execute(
            "INSERT INTO invites (token_hash, created_by, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            (token_hash(&token), created_by, created, expires_at),
        )
        .await?;
    Ok(Invite { token, expires_at })
}

/// `POST /api/invites`: an admin invites someone.
pub async fn invite(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> ApiResult<Json<Invite>> {
    if !user.is_admin {
        return Err(ApiError::Forbidden("Only the admin can invite people.".into()));
    }
    Ok(Json(create_invite(&state.db, Some(user.id)).await?))
}

/// Whether the workspace has no account yet (the server then prints an invite for the first one).
pub async fn is_empty(db: &Db) -> ApiResult<bool> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT COUNT(*) FROM users WHERE is_agent = 0", ()).await?;
    Ok(rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0) == 0)
}

/// The workspace's admin, if it has one yet. There is only ever one (the database holds to it).
pub async fn admin(db: &Db) -> ApiResult<Option<User>> {
    Ok(user_where(db, "is_admin = ?1 AND is_agent = 0", 1).await?.map(|(user, _)| user))
}

/// A party's role: everyone in the workspace, person or agent, is a party, and is the admin (exactly one), an agent, or
/// a member.
pub fn role(user: &User) -> &'static str {
    if user.is_agent {
        "agent"
    } else if user.is_admin {
        "admin"
    } else {
        "member"
    }
}

/// Makes the person `username` the workspace's admin in place of the one before, in one transaction, so there is
/// always strictly one. Answers the admin before (if any) and the new one.
pub async fn transfer_admin(db: &Db, username: &str) -> ApiResult<(Option<User>, User)> {
    let username = username.trim().trim_start_matches('@');
    let Some((to, _)) = user_where(db, "username = ?1 AND is_agent = 0", username).await? else {
        return Err(ApiError::NotFound(format!("No one in the workspace is called @{username}.")));
    };
    let before = admin(db).await?;
    if to.is_admin {
        return Err(ApiError::BadRequest(format!("@{username} is the admin already.")));
    }
    {
        let conn = db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let moved = async {
            conn.execute("UPDATE users SET is_admin = 0 WHERE is_admin = 1", ()).await?;
            conn.execute("UPDATE users SET is_admin = 1 WHERE id = ?1 AND is_agent = 0", [to.id]).await
        }
        .await;
        match moved {
            Ok(1) => conn.execute("COMMIT", ()).await?,
            Ok(_) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(ApiError::NotFound(format!("@{username} left the workspace.")));
            }
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e.into());
            }
        };
    }
    let before = match before {
        Some(before) => user_by_id(db, before.id).await?,
        None => None,
    };
    let to = user_by_id(db, to.id).await?.ok_or(ApiError::Internal)?;
    Ok((before, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database of its own, in a folder of its own, removed when the test ends.
    async fn database(name: &str) -> (Db, std::path::PathBuf) {
        let folder = std::env::temp_dir().join(format!("polybius-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        (Db::open(&folder.join("polybius.db").to_string_lossy()).await.unwrap(), folder)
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

    #[tokio::test]
    async fn there_is_only_ever_one_admin() {
        let (db, folder) = database("one-admin").await;
        add(&db, "ada", true, false).await.unwrap();
        add(&db, "bo", false, false).await.unwrap();
        add(&db, "claude", false, true).await.unwrap();
        // A second admin, a person or an agent, is refused by the database itself.
        assert!(add(&db, "cy", true, false).await.is_err());
        assert!(add(&db, "bot", true, true).await.is_err());
        assert!(db.conn().await.execute("UPDATE users SET is_admin = 1 WHERE username = 'bo'", ()).await.is_err());
        assert_eq!(admin(&db).await.unwrap().map(|u| u.username), Some("ada".into()));

        // The role moves whole, in one go.
        let (before, now) = transfer_admin(&db, "@bo").await.unwrap();
        assert_eq!(before.map(|u| (u.username, u.is_admin)), Some(("ada".into(), false)));
        assert_eq!((now.username.as_str(), now.is_admin), ("bo", true));
        let admins: Vec<String> =
            all_users(&db).await.unwrap().into_iter().filter(|u| u.is_admin).map(|u| u.username).collect();
        assert_eq!(admins, ["bo"]);
        // Never to an agent, to no one, or to the admin already.
        assert!(matches!(transfer_admin(&db, "claude").await, Err(ApiError::NotFound(_))));
        assert!(matches!(transfer_admin(&db, "nobody").await, Err(ApiError::NotFound(_))));
        assert!(matches!(transfer_admin(&db, "bo").await, Err(ApiError::BadRequest(_))));
        assert_eq!(admin(&db).await.unwrap().map(|u| u.username), Some("bo".into()));

        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();

        // A workspace from before with two admins, and an agent marked so, keeps the first of them.
        let (_, folder) = database("one-admin-before").await;
        let path = folder.join("older.db").to_string_lossy().into_owned();
        let db = Db::open_before(&path, 14).await.unwrap();
        for (username, agent) in [("ada", false), ("claude", true), ("bo", false)] {
            add(&db, username, true, agent).await.unwrap();
        }
        drop(db);
        let db = Db::open(&path).await.unwrap();
        let admins: Vec<String> =
            all_users(&db).await.unwrap().into_iter().filter(|u| u.is_admin).map(|u| u.username).collect();
        assert_eq!(admins, ["ada"]);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// What a query counting rows answers.
    async fn count(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    #[tokio::test]
    async fn a_new_account_joins_no_channel() {
        let (db, folder) = database("no-channel").await;
        // The first account is the admin's, with no channel made for it; the other invite the server printed is spent.
        let printed = [create_invite(&db, None).await.unwrap(), create_invite(&db, None).await.unwrap()];
        let ada = create_account(&db, "ada", "Ada", "!", &token_hash(&printed[0].token)).await.unwrap();
        assert!(ada.is_admin && ada.may_update);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM channels").await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 0);
        let spent = create_account(&db, "bob", "Bob", "!", &token_hash(&printed[1].token)).await;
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
        let invite = create_invite(&db, Some(ada.id)).await.unwrap();
        let bo = create_account(&db, "bo", "Bo", "!", &token_hash(&invite.token)).await.unwrap();
        assert!(!bo.is_admin && !bo.may_update);
        assert_eq!(count(&db, &format!("SELECT COUNT(*) FROM members WHERE user_id = {}", bo.id)).await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 1);
        // An invite makes one account, and a username is one person's.
        let again = create_account(&db, "cy", "Cy", "!", &token_hash(&invite.token)).await;
        assert!(matches!(again, Err(ApiError::Forbidden(_))));
        let other = create_invite(&db, Some(ada.id)).await.unwrap();
        let taken = create_account(&db, "bo", "Bo", "!", &token_hash(&other.token)).await;
        assert!(matches!(taken, Err(ApiError::Conflict(_))));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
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
