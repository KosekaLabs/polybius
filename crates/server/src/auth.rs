//! Accounts: invites, sign-up and sessions. Polybius keeps its own accounts (a username, and the passkeys that sign
//! it in: `passkeys.rs`), and joining takes an invite. A session is a random token in an HTTP-only cookie; the database
//! keeps only its SHA-256, so a stolen database opens no session.

use polybius_protocol::words::words;

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, State},
    http::request::Parts,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use polybius_protocol::{Event, Id, Invite, Role, Session, SignUp, User, access::Act};
use sha2::{Digest, Sha256};

use crate::{db::RowIds, 
    AppState,
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

/// The session cookie's plain name: where the address people open shows no port, or Polybius's default one (3500).
const SESSION_COOKIE: &str = "polybius_session";
/// Polybius's own handle, which no one may take, the name of its own entries in the logs and of its own commits (whose
/// address no username can make, so that no account, even one named so before, is ever credited with them: see
/// `repos::Identity::polybius`).
pub const OWN_HANDLE: &str = "polybius";

/// The session cookie's name for the address people open (`url`): `polybius_session`, with the port after it when the
/// address shows one other than the default (`polybius_session_8443`). Browsers send a host's cookies to every port, so
/// two servers on one host (a test server beside the live one) sharing one name would sign each other's people out at
/// each sign-in. The plain name stays the one of an address with no port (or the default one), so the sessions opened
/// before names followed the port live on. Each installation keeps its own (`Installation::session_cookie`), named as
/// it opens and when its port changes (`address::change`).
pub fn session_cookie_for(url: &str) -> String {
    let default = crate::address::own_default_port();
    match crate::address::shown_port(url).filter(|port| *port != default) {
        Some(port) => format!("{SESSION_COOKIE}_{port}"),
        None => SESSION_COOKIE.to_owned(),
    }
}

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

/// The hash of the session token a request carries, if any (in the installation `install`'s cookie).
pub fn session_hash(install: &crate::workspaces::Installation, headers: &axum::http::HeaderMap) -> Option<String> {
    CookieJar::from_headers(headers).get(&install.session_cookie()).map(|c| token_hash(c.value()))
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

/// A username is 2 to 32 characters among lowercase letters, digits, dots, hyphens and underscores.
pub fn clean_username(raw: &str) -> ApiResult<String> {
    let username = raw.trim().to_lowercase();
    let valid_chars = username.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !(2..=32).contains(&username.chars().count()) || !valid_chars {
        return Err(ApiError::BadRequest(
            "A username is 2 to 32 characters: lowercase letters, digits, dots, hyphens and underscores.".into(),
        ));
    }
    // The agents' handles are theirs, so a mention of @claude always reaches Claude; and Polybius's own is its own.
    if crate::agents::reserved(&username) || username == OWN_HANDLE {
        return Err(ApiError::Conflict(words("The username {username} is taken.").with("username", username)));
    }
    Ok(username)
}

fn session_cookie(name: String, token: String, secure: bool) -> Cookie<'static> {
    Cookie::build((name, token))
        .path("/")
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .max_age(cookie::time::Duration::days(SESSION_DAYS))
        .build()
}

/// The cookie that carries the open session `token` under the name the installation gives it now: after the port
/// changed (`address::edit`), the admin who moved it stays signed in at the new address.
pub(crate) fn session_cookie_now(state: &AppState, token: &str) -> Cookie<'static> {
    session_cookie(state.install().session_cookie(), token.to_owned(), state.secure_cookies)
}

/// Opens a session for `user_id` (in the installation's accounts) and returns the cookie that carries it (named as the
/// installation names it, marked secure when people open Polybius over HTTPS).
pub(crate) async fn open_session(state: &AppState, user_id: Id) -> ApiResult<Cookie<'static>> {
    let token = new_token()?;
    let created = now();
    state
        .accounts
        .conn()
        .await
        .execute(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            (token_hash(&token), user_id, created, created + SESSION_DAYS * DAY_MS),
        )
        .await?;
    Ok(session_cookie(state.install().session_cookie(), token, state.secure_cookies))
}

/// The columns `user_from` reads, in order (from `users`, unaliased: whether they may update is their grants, admin or
/// update, `access.rs`).
pub const USER_COLUMNS: &str = "id, username, display_name, role, is_agent, avatar,
    (SELECT COUNT(*) FROM grants g WHERE g.user_id = users.id AND g.power IN ('admin', 'update')),
    github_login, github_id, bio, removed_at IS NOT NULL";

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
        id: row.id(0)?,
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

/// Reads one user by a condition on the `users` table (`WHERE` clause with one parameter).
pub async fn user_where(db: &Db, condition: &str, param: impl turso::params::IntoValue) -> ApiResult<Option<User>> {
    let conn = db.conn().await;
    let mut rows = conn.query(format!("SELECT {USER_COLUMNS} FROM users WHERE {condition}"), [param.into_value()?]).await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some(user_from(&row)?))
}

/// One user by id.
pub async fn user_by_id(db: &Db, id: Id) -> ApiResult<Option<User>> {
    user_where(db, "id = ?1", id).await
}

/// Every account, in the order they joined.
pub async fn all_users(db: &Db) -> ApiResult<Vec<User>> {
    let conn = db.conn().await;
    let mut rows = conn.query(format!("SELECT {USER_COLUMNS} FROM users ORDER BY created_at, id"), ()).await?;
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
        let token = jar.get(&state.install().session_cookie()).ok_or(ApiError::Unauthorized)?.value().to_owned();
        // (The session is the installation's; the person, the workspace's: someone not in it gets `404`.)
        let id = crate::accounts::session_user(&state.accounts, &token_hash(&token)).await?.ok_or(ApiError::Unauthorized)?;
        let user = user_by_id(&state.db, id).await?.ok_or_else(crate::accounts::not_in_workspace)?;
        Ok(CurrentUser(user))
    }
}

/// `GET /api/session`: who is signed in (as this workspace knows them), the powers they hold, and their workspaces.
pub async fn me(State(state): State<AppState>, access: crate::access::Access) -> ApiResult<Json<Session>> {
    let workspaces = crate::workspaces::entries_for(&state.install(), access.me.id).await?;
    Ok(Json(Session { me: access.me, powers: access.standing.powers, workspaces }))
}

/// Whether a cookie's name is one a session of Polybius goes by: `polybius_session`, or it with a port after it.
fn names_a_session(name: &str) -> bool {
    name.strip_prefix(SESSION_COOKIE).is_some_and(|rest| {
        rest.is_empty() || rest.strip_prefix('_').is_some_and(|port| port.parse::<u16>().is_ok_and(|port| port != 0))
    })
}

/// `DELETE /api/session`: signs out. Every session the request carries ends, under any of the names a session goes by:
/// one opened before the port changed (`address::change`) is under the name of then, and stays in the browser. (A
/// session of another server on the same host is unknown here, and stays open.) The cookie under the current name is
/// cleared; the others are left, since they may be another server's.
pub async fn sign_out(State(state): State<AppState>, jar: CookieJar) -> ApiResult<CookieJar> {
    let conn = state.accounts.conn().await;
    for cookie in jar.iter().filter(|cookie| names_a_session(cookie.name())) {
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash(cookie.value())]).await?;
    }
    Ok(jar.remove(Cookie::build(state.install().session_cookie()).path("/")))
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
    Ok(jar.remove(Cookie::build(state.install().session_cookie()).path("/")))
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
        // An account is made with its passkey.
        let Some(answer) = form.passkey.take() else {
            return Err(ApiError::BadRequest("An account is made with a passkey.".into()));
        };
        // A first check (it is checked again, under the lock, before the account is created).
        let Some(workspace) = crate::accounts::open_invite(&state.accounts, &token_hash(form.invite.trim())).await? else {
            return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
        };
        // (The invite's workspace answers from here on.)
        let state =
            state.install().by_id(workspace).ok_or_else(|| ApiError::NotFound("This workspace does not exist.".into()))?;
        crate::signing::check_sign_up(&form, &username, &state.public_origin)?;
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
        let cookie = open_session(&state, user.id).await?;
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
pub(crate) async fn create_account(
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
            let id = crate::accounts::add_person(&conn, username, display_name, workspace, role, created).await?;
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
        state.install().mirror_grants().await?;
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

    /// Signing out knows a session's cookie under any of its names, and no other cookie.
    #[test]
    fn the_names_a_session_goes_by() {
        for name in ["polybius_session", "polybius_session_3501", "polybius_session_8443"] {
            assert!(names_a_session(name), "{name}");
        }
        for name in ["polybius_sessions", "polybius_session_", "polybius_session_0", "polybius_session_x", "other", "theme"] {
            assert!(!names_a_session(name), "{name}");
        }
    }

    /// Two servers on one host, the live one and a test server beside it, keep their sign-ins apart: the cookie is
    /// named after the port the address shows, and an address without one (or with the default one) keeps the plain
    /// name.
    #[test]
    fn the_session_cookie_is_named_after_the_port() {
        assert_eq!(session_cookie_for("https://server.example.net"), "polybius_session");
        assert_eq!(session_cookie_for("https://server.example.net:443/"), "polybius_session");
        assert_eq!(session_cookie_for("https://server.example.net:8443"), "polybius_session_8443");
        assert_eq!(session_cookie_for("http://127.0.0.1:3500"), "polybius_session");
        assert_eq!(session_cookie_for("http://127.0.0.1:3501"), "polybius_session_3501");
    }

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
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, display_name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'design', 'Design', '{ada}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{ada}', 0);",
                c1 = crate::ids::c(1),
                ada = ada.id,
            ))
            .await
            .unwrap();
        let invite = create_invite(&state, Some(ada.id)).await.unwrap();
        let bo = create_account(&state, "bo", "Bo", None, &token_hash(&invite.token)).await.unwrap();
        assert!(bo.role == Role::Member && !bo.may_update);
        assert!(!crate::access::powers(&db, &bo).await.unwrap().admin);
        assert_eq!(user_by_id(&db, bo.id).await.unwrap().as_ref(), Some(&bo));
        assert_eq!(count(&db, &format!("SELECT COUNT(*) FROM members WHERE user_id = '{}'", bo.id)).await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM members").await, 1);
        // An invite makes one account, and a username is one person's.
        let again = create_account(&state, "cy", "Cy", None, &token_hash(&invite.token)).await;
        assert!(matches!(again, Err(ApiError::Forbidden(_))));
        let other = create_invite(&state, Some(ada.id)).await.unwrap();
        let taken = create_account(&state, "bo", "Bo", None, &token_hash(&other.token)).await;
        assert!(matches!(taken, Err(ApiError::Conflict(_))));
        // The accounts are the installation's: each in it, with their role in the workspace; the invites spent there.
        let in_it = crate::accounts::memberships(&state.accounts, bo.id).await.unwrap();
        assert_eq!(in_it.iter().map(|(w, role)| (w.id, *role)).collect::<Vec<_>>(), vec![(crate::ids::w(1), Role::Member)]);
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
            open_session(&state, ada.id).await.unwrap(),
            open_session(&state, ada.id).await.unwrap(),
            open_session(&state, bo.id).await.unwrap(),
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
        assert!(jar.get(&state.install().session_cookie()).is_none_or(|c| c.value().is_empty()));
        for (cookie, open) in [(&phone, false), (&computer, false), (&bos, true)] {
            assert_eq!(session_open(&state.accounts, &token_hash(cookie.value())).await, open);
        }
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM push_subscriptions").await, 0);
        drop(state);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Signing out ends the session under the current name, and the one kept under the name of before the port
    /// changed; another person's stays open.
    #[tokio::test]
    async fn signing_out_ends_the_sessions_under_every_name() {
        use axum::extract::State;
        let folder = std::env::temp_dir().join(format!("polybius-sign-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&folder)).await.unwrap();
        let first = create_invite(&state, None).await.unwrap();
        let ada = create_account(&state, "ada", "Ada", None, &token_hash(&first.token)).await.unwrap();
        let other = create_invite(&state, Some(ada.id)).await.unwrap();
        let bo = create_account(&state, "bo", "Bo", None, &token_hash(&other.token)).await.unwrap();
        let (now, before, bos) = (
            open_session(&state, ada.id).await.unwrap(),
            open_session(&state, ada.id).await.unwrap(),
            open_session(&state, bo.id).await.unwrap(),
        );
        let old_name = format!("{SESSION_COOKIE}_9999");
        assert_ne!(old_name, state.install().session_cookie());
        let jar = CookieJar::new()
            .add(now.clone())
            .add(Cookie::new(old_name.clone(), before.value().to_owned()))
            .add(Cookie::new("theme", "dark"));
        let jar = sign_out(State(state.clone()), jar).await.unwrap();
        assert!(jar.get(&state.install().session_cookie()).is_none_or(|c| c.value().is_empty()));
        for (cookie, open) in [(&now, false), (&before, false), (&bos, true)] {
            assert_eq!(session_open(&state.accounts, &token_hash(cookie.value())).await, open);
        }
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
        // The name and the address on one's commits are required: a form without them is refused, before any passkey.
        for missing in [serde_json::json!({}), serde_json::json!({ "commit_name": "Ada" }), serde_json::json!({ "commit_email": "ada@example.com" })] {
            let mut form = serde_json::json!({ "invite": invite.token, "username": "ada", "display_name": "Ada" });
            form.as_object_mut().unwrap().extend(missing.as_object().unwrap().clone());
            let form: SignUp = serde_json::from_value(form).unwrap();
            let asked = crate::passkeys::sign_up_start(State(state.clone()), axum::http::HeaderMap::new(), Json(form.clone())).await;
            assert!(matches!(asked, Err(ApiError::BadRequest(_))), "{missing}");
            assert!(matches!(sign_up(State(state.clone()), CookieJar::new(), Json(form)).await, Err(ApiError::BadRequest(_))));
        }
        // A form that says only those: the other defaults (signed, the agents committing in one's name).
        let mut plain: SignUp = serde_json::from_value(serde_json::json!({
            "invite": invite.token, "username": "ada", "display_name": "Ada",
            "commit_name": " Ada L. ", "commit_email": "ada@example.com",
        }))
        .unwrap();
        assert!(plain.sign_commits && plain.agents_commit && plain.language.is_empty());
        // (No account without its passkey.)
        let without = sign_up(State(state.clone()), CookieJar::new(), Json(plain.clone())).await;
        assert!(matches!(without, Err(ApiError::BadRequest(_))));
        crate::passkeys::device::passkey_for(&state, &mut plain, &crate::passkeys::device::Device::new(1)).await;
        let (_, Json(ada)) = sign_up(State(state.clone()), CookieJar::new(), Json(plain)).await.unwrap();
        let settings = crate::signing::get(State(state.clone()), CurrentUser(ada.clone())).await.unwrap().0;
        assert_eq!((settings.name.as_str(), settings.email.as_str()), ("Ada L.", "ada@example.com"));
        assert!(settings.sign && settings.agents_commit && settings.public_key.is_some());
        assert!(crate::db::setting(&state.accounts, &crate::profile::language_key(ada.id)).await.unwrap().is_none());

        // One who chose: their name and address on commits, unsigned, the agents in their own names, in French.
        let invite = create_invite(&state, Some(ada.id)).await.unwrap();
        let mut form = SignUp {
            invite: invite.token,
            username: "bo".into(),
            display_name: "Bo".into(),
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
            "invite": invite.token, "username": "cy", "display_name": "Cy",
            "commit_name": "Cy", "commit_email": "not an address",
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
        let ada = user_where(&db, "username = ?1", "ada").await.unwrap().unwrap();
        assert_eq!((ada.github_login, ada.github_id), (None, None));
        db.conn()
            .await
            .execute("UPDATE users SET github_login = 'AdaL', github_id = 1234567 WHERE id = ?1", [ada.id])
            .await
            .unwrap();
        let ada = user_where(&db, "id = ?1", ada.id).await.unwrap().unwrap();
        assert_eq!((ada.github_login.as_deref(), ada.github_id), (Some("AdaL"), Some(1_234_567)));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
