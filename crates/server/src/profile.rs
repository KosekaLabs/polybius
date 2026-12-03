//! One's own account: the name shown, the username, the profile picture and the GitHub account linked.
//! Polybius never asks for an email address. A profile picture is kept on disk under the data folder's `avatars/`,
//! named by its owner's id; the account records its version (when it was set), so its address changes with it and
//! browsers may cache it for good.
//!
//! A GitHub account is linked by its login alone: the server looks it up in GitHub's public API (no token, no app to
//! register) and keeps its login and its number, which make GitHub's own address for the account, so the commits made
//! for the person (and the agent's, at their request) show as theirs on GitHub once a repository reaches it. Like git
//! itself, it takes the person's word that the account is theirs.

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::words::words;
use polybius_protocol::{EditProfile, Event, OldId, LinkGithub, User};

use crate::{
    AppState,
    auth::{CurrentUser, clean_username, user_by_id},
    db::now,
    error::{ApiError, ApiResult, to_completion},
    files::{SANDBOX, TempFile, store_body, temporary_name},
};

/// The largest profile picture accepted (the app shrinks one before sending it; this is for other clients).
const MAX_AVATAR: usize = 5 * 1024 * 1024;

/// The image type of a picture, from its first bytes: only these raster types are kept (never SVG, which can carry
/// scripts).
pub fn sniff_image(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The first bytes of a file, to recognise its type.
pub async fn head_of(path: &std::path::Path) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut head = vec![0u8; 16];
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let read = file.read(&mut head).await.ok()?;
    head.truncate(read);
    Some(head)
}

/// A name shown beside messages: 1 to 64 characters, no control characters.
pub fn clean_display_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("A name is 1 to 64 characters.".into()));
    }
    Ok(name.to_owned())
}

/// Copies `id`'s account, as the installation's accounts keep it now, into every workspace they are in and tells everyone
/// there it changed; returns it as the workspace `state` has it. The signers' list follows their handle and address
/// (see `signing::allowed_signers`).
pub async fn updated(state: &AppState, id: OldId) -> ApiResult<User> {
    state.install().mirror(id).await?;
    // (A workspace the installation does not serve, the command line's: its own copy too.)
    if state.install().by_id(state.workspace.id).is_none() {
        crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(id)).await?;
        if let Some(user) = user_by_id(&state.db, id).await? {
            state.live.send_all(Event::UserUpdated(user));
        }
    }
    crate::signing::write_allowed_signers(state).await;
    user_by_id(&state.db, id).await?.ok_or(ApiError::Internal)
}

/// Gives the person `person` the username `username` (as `clean_username` gives it), under the writes' gate: it is
/// the server's, so no one else, and no workspace's agent, has it. Their old one is free for anyone at once, and every
/// message mentioning them reads with the new one (see `mentions`). The workspaces' copies are written by the caller
/// (`updated`).
pub async fn rename(state: &AppState, person: &User, username: &str) -> ApiResult<()> {
    if username == person.username {
        return Ok(());
    }
    if crate::accounts::username_taken(&state.accounts, username, Some(person.id)).await? {
        return Err(ApiError::Conflict(words("The username {username} is taken.").with("username", username)));
    }
    let change = crate::accounts::Change { username: Some(username), ..Default::default() };
    crate::accounts::change(&state.accounts, person.id, change).await?;
    tracing::info!("@{} is now @{username}", person.username);
    Ok(())
}

/// A bio as it is kept (trimmed), or why it is refused.
pub fn clean_bio(raw: &str) -> ApiResult<String> {
    polybius_protocol::clean_bio(raw).map_err(|problem| ApiError::BadRequest(problem.into()))
}

/// The setting keeping the language a person chose for the interface (`EditProfile::language`), absent for the
/// browser's: kept with the installation's accounts, keyed by the person, as nothing else about the interface follows
/// a person from device to device (or from workspace to workspace).
pub fn language_key(user: OldId) -> String {
    format!("language:{user}")
}

/// The setting keeping the clock a person reads times on (`EditProfile::clock`: `24` or `12`), absent for their
/// language's own: kept as the language is.
pub fn clock_key(user: OldId) -> String {
    format!("clock:{user}")
}

/// `PATCH /api/me`: changes the name shown, the username, one's bio, whether one's drafts show live, and the language
/// of one's interface, each only if given.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditProfile>,
) -> ApiResult<Json<User>> {
    to_completion(async move {
        let display_name = form.display_name.as_deref().map(clean_display_name).transpose()?;
        let username = form.username.as_deref().map(clean_username).transpose()?;
        let bio = form.bio.as_deref().map(clean_bio).transpose()?;
        let language = form
            .language
            .as_deref()
            .map(|raw| polybius_protocol::clean_language(raw).map_err(|problem| ApiError::BadRequest(problem.into())))
            .transpose()?;
        let clock = form
            .clock
            .as_deref()
            .map(|raw| polybius_protocol::clean_clock(raw).map_err(|problem| ApiError::BadRequest(problem.into())))
            .transpose()?;
        let _gate = state.writes.lock().await;
        if let Some(username) = username.as_deref() {
            rename(&state, &me, username).await?;
        }
        let change =
            crate::accounts::Change { display_name: display_name.as_deref(), bio: bio.as_deref(), ..Default::default() };
        crate::accounts::change(&state.accounts, me.id, change).await?;
        if let Some(shared) = form.live_drafts {
            crate::drafts::share(&state, me.id, shared).await?;
        }
        if let Some(language) = &language {
            let kept = (!language.is_empty()).then_some(language.as_str());
            crate::db::set_setting(&state.accounts, &language_key(me.id), kept).await?;
        }
        if let Some(clock) = &clock {
            let kept = (!clock.is_empty()).then_some(clock.as_str());
            crate::db::set_setting(&state.accounts, &clock_key(me.id), kept).await?;
        }
        Ok(Json(updated(&state, me.id).await?))
    })
    .await
}

/// Where GitHub's public API answers who an account is (`/users/{login}`).
const GITHUB_API: &str = "https://api.github.com";

/// How long GitHub has to answer.
const GITHUB_TIME: std::time::Duration = std::time::Duration::from_secs(10);

/// A GitHub login as GitHub allows it: 1 to 39 letters, digits and single hyphens, never at either end. A leading `@`,
/// or the account's address on GitHub, is taken off first.
fn clean_github_login(raw: &str) -> ApiResult<String> {
    let login = raw.trim();
    let login = login.strip_prefix("https://github.com/").or_else(|| login.strip_prefix("github.com/")).unwrap_or(login);
    let login = login.trim_end_matches('/').trim_start_matches('@');
    let fits = (1..=39).contains(&login.len())
        && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !login.starts_with('-')
        && !login.ends_with('-')
        && !login.contains("--");
    if !fits {
        return Err(ApiError::BadRequest(
            "A GitHub username is 1 to 39 letters, digits and single hyphens, never at either end.".into(),
        ));
    }
    Ok(login.to_owned())
}

/// The account GitHub's API describes (`GET /users/{login}`): its login, as GitHub writes it, and its number. Only a
/// person's account (an organisation never authors a commit).
fn github_account(answer: &serde_json::Value) -> ApiResult<(String, i64)> {
    let login = answer["login"].as_str().filter(|l| clean_github_login(l).is_ok_and(|clean| clean == *l));
    let id = answer["id"].as_i64().filter(|id| *id > 0);
    let (Some(login), Some(id)) = (login, id) else {
        return Err(ApiError::BadRequest("GitHub's answer could not be read. Try again in a moment.".into()));
    };
    if answer["type"].as_str().is_some_and(|kind| kind != "User") {
        return Err(ApiError::BadRequest(words("{login} is not a person's account on GitHub.").with("login", login)));
    }
    Ok((login.to_owned(), id))
}

/// Looks an account up on GitHub, by its login.
async fn find_on_github(login: &str) -> ApiResult<(String, i64)> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| reqwest::Client::builder().timeout(GITHUB_TIME).build().unwrap_or_default());
    let unreachable = |e: reqwest::Error| {
        tracing::warn!("GitHub could not be reached to link an account: {e}");
        ApiError::BadRequest("GitHub could not be reached. Try again in a moment.".into())
    };
    let response = client
        .get(format!("{GITHUB_API}/users/{login}"))
        .header(header::USER_AGENT, "Polybius")
        .header(header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(unreachable)?;
    match response.status() {
        StatusCode::NOT_FOUND => Err(ApiError::NotFound("No GitHub account has that name.".into())),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => Err(ApiError::BadRequest(
            "GitHub is not answering this server for now (it limits how often it is asked). Try again later.".into(),
        )),
        status if !status.is_success() => Err(ApiError::BadRequest(
            words("GitHub answered with an error ({status}). Try again in a moment.").with("status", status.as_u16()),
        )),
        _ => github_account(&response.json().await.map_err(unreachable)?),
    }
}

/// `PUT /api/me/github`: links one's GitHub account, given its login (looked up on GitHub first).
pub async fn link_github(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<LinkGithub>,
) -> ApiResult<Json<User>> {
    let login = clean_github_login(&form.login)?;
    let (login, id) = find_on_github(&login).await?;
    to_completion(async move {
        let _gate = state.writes.lock().await;
        // One account for one person on the server, so nobody's commits show as another's.
        if crate::accounts::github_taken(&state.accounts, id, me.id).await? {
            return Err(ApiError::Conflict(
                words("Someone here has linked the GitHub account {login} already.").with("login", login),
            ));
        }
        let change = crate::accounts::Change { github: Some(Some((login.as_str(), id))), ..Default::default() };
        crate::accounts::change(&state.accounts, me.id, change).await?;
        Ok(Json(updated(&state, me.id).await?))
    })
    .await
}

/// `DELETE /api/me/github`: unlinks one's GitHub account.
pub async fn unlink_github(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<User>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        crate::accounts::change(&state.accounts, me.id, crate::accounts::Change { github: Some(None), ..Default::default() })
            .await?;
        Ok(Json(updated(&state, me.id).await?))
    })
    .await
}

/// Where someone's profile picture lives: in the installation's pictures.
fn avatar_path(state: &AppState, id: OldId) -> std::path::PathBuf {
    state.layout.people_avatars().join(id.to_string())
}

/// A picture sent in a request's body, kept aside in the pictures' folder until it is put in its place: a PNG, JPEG, GIF
/// or WebP image, not empty. `what` names it in the problem (`A profile picture`).
pub async fn received_picture(state: &AppState, body: Body, what: polybius_protocol::words::Words) -> ApiResult<TempFile> {
    let (size, temporary) = store_body(body, &state.layout.avatars().join(temporary_name("avatar")), MAX_AVATAR).await?;
    if size == 0 {
        return Err(ApiError::BadRequest("The picture is empty.".into()));
    }
    let head = head_of(temporary.path()).await.unwrap_or_default();
    if sniff_image(&head).is_none() {
        return Err(ApiError::BadRequest(words("{what} is a PNG, JPEG, GIF or WebP image.").with("what", what)));
    }
    Ok(temporary)
}

/// A picture kept on disk, answered with its type and cached for good (its address carries its version).
pub async fn picture_response(path: &std::path::Path, not_found: impl Fn() -> ApiError) -> ApiResult<Response> {
    let bytes = tokio::fs::read(path).await.map_err(|_| not_found())?;
    let kind = sniff_image(&bytes).ok_or_else(&not_found)?;
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static(kind)),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX)),
        (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
    ];
    Ok((headers, bytes).into_response())
}

/// Sets `id`'s profile picture from a request's body (a PNG, JPEG, GIF or WebP image), and tells everyone.
pub async fn put_avatar(state: AppState, id: OldId, body: Body) -> ApiResult<Json<User>> {
    let temporary = received_picture(&state, body, words("A profile picture")).await?;
    to_completion(async move {
        let _gate = state.writes.lock().await;
        temporary.persist(&avatar_path(&state, id)).await.map_err(|e| {
            tracing::error!("Could not keep the profile picture of {id}: {e}");
            ApiError::Internal
        })?;
        let change = crate::accounts::Change { avatar: Some(Some(now())), ..Default::default() };
        crate::accounts::change(&state.accounts, id, change).await?;
        Ok(Json(updated(&state, id).await?))
    })
    .await
}

/// Removes `id`'s profile picture, and tells everyone.
pub async fn drop_avatar(state: AppState, id: OldId) -> ApiResult<Json<User>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        crate::accounts::change(&state.accounts, id, crate::accounts::Change { avatar: Some(None), ..Default::default() })
            .await?;
        let _ = tokio::fs::remove_file(avatar_path(&state, id)).await;
        Ok(Json(updated(&state, id).await?))
    })
    .await
}

/// `PUT /api/me/avatar`: sets the profile picture (the body: a PNG, JPEG, GIF or WebP image).
pub async fn set_avatar(State(state): State<AppState>, CurrentUser(me): CurrentUser, body: Body) -> ApiResult<Json<User>> {
    put_avatar(state, me.id, body).await
}

/// `DELETE /api/me/avatar`: removes the profile picture.
pub async fn remove_avatar(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<User>> {
    drop_avatar(state, me.id).await
}

/// `GET /api/users/{id}/avatar?v=`: someone's profile picture, for anyone signed in. Its address carries its version,
/// so it is cached for good.
pub async fn avatar(State(state): State<AppState>, CurrentUser(_): CurrentUser, Path(id): Path<OldId>) -> ApiResult<Response> {
    let not_found = || ApiError::NotFound("This person has no profile picture.".into());
    user_by_id(&state.db, id).await?.and_then(|u| u.avatar).ok_or_else(not_found)?;
    picture_response(&avatar_path(&state, id), not_found).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ones_bio_is_kept_within_its_limits() {
        let (state, data, users) = crate::deploy::tests::people("bio").await;
        let bo = &users[1];
        let me = || async { CurrentUser(user_by_id(&state.db, bo.id).await.unwrap().unwrap()) };
        let with_bio = |bio: &str| Json(EditProfile { bio: Some(bio.into()), ..EditProfile::default() });
        let mut heard = state.live.listen();
        let Json(saved) =
            edit(State(state.clone()), me().await, with_bio("  Builds the engine.\r\nLikes tea.  ")).await.unwrap();
        assert_eq!(saved.bio, "Builds the engine.\nLikes tea.");
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::UserUpdated(saved.clone())));
        // Too long, too many lines, or with control characters: refused, and the bio stays.
        for refused in ["a".repeat(301), "a\nb\nc\nd\ne\nf".to_owned(), "a\u{7}b".to_owned()] {
            let result = edit(State(state.clone()), me().await, with_bio(&refused)).await;
            assert!(matches!(result, Err(ApiError::BadRequest(_))), "{refused:?}");
        }
        assert!(edit(State(state.clone()), me().await, with_bio(&"é".repeat(300))).await.is_ok());
        // Changing something else leaves it; emptied, it is gone.
        let renamed = Json(EditProfile { display_name: Some("Bo B".into()), ..EditProfile::default() });
        assert_eq!(edit(State(state.clone()), me().await, renamed).await.unwrap().0.bio, "é".repeat(300));
        assert_eq!(edit(State(state.clone()), me().await, with_bio(" ")).await.unwrap().0.bio, "");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn ones_clock_follows_one_and_only_one() {
        let (state, data, users) = crate::deploy::tests::people("clock").await;
        let (ada, bo) = (&users[0], &users[1]);
        let current = |id: OldId| {
            let state = state.clone();
            async move { CurrentUser(user_by_id(&state.db, id).await.unwrap().unwrap()) }
        };
        let with_clock = |code: &str| Json(EditProfile { clock: Some(code.into()), ..EditProfile::default() });
        let clock_of = |id: OldId| {
            let state = state.clone();
            async move { crate::chat::workspace(State(state), current(id).await).await.unwrap().0.clock }
        };
        assert_eq!(clock_of(bo.id).await, None);
        let _ = edit(State(state.clone()), current(bo.id).await, with_clock(" 24 ")).await.unwrap();
        assert_eq!(clock_of(bo.id).await.as_deref(), Some("24"));
        assert_eq!(clock_of(ada.id).await, None);
        for refused in ["13", "24h", "am"] {
            let result = edit(State(state.clone()), current(bo.id).await, with_clock(refused)).await;
            assert!(matches!(result, Err(ApiError::BadRequest(_))), "{refused:?}");
        }
        assert_eq!(clock_of(bo.id).await.as_deref(), Some("24"));
        let _ = edit(State(state.clone()), current(bo.id).await, with_clock("12")).await.unwrap();
        assert_eq!(clock_of(bo.id).await.as_deref(), Some("12"));
        let _ = edit(State(state.clone()), current(bo.id).await, with_clock("")).await.unwrap();
        assert_eq!(clock_of(bo.id).await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn ones_language_follows_one_and_only_one() {
        let (state, data, users) = crate::deploy::tests::people("language").await;
        let (ada, bo) = (&users[0], &users[1]);
        let current = |id: OldId| {
            let state = state.clone();
            async move { CurrentUser(user_by_id(&state.db, id).await.unwrap().unwrap()) }
        };
        let with_language = |code: &str| Json(EditProfile { language: Some(code.into()), ..EditProfile::default() });
        let language_of = |id: OldId| {
            let state = state.clone();
            async move { crate::chat::workspace(State(state), current(id).await).await.unwrap().0.language }
        };
        assert_eq!(language_of(bo.id).await, None);
        let _ = edit(State(state.clone()), current(bo.id).await, with_language(" fr ")).await.unwrap();
        assert_eq!(language_of(bo.id).await.as_deref(), Some("fr"));
        assert_eq!(language_of(ada.id).await, None);
        // A language a newer page offers is kept too; a malformed one is refused, and the choice stays.
        let _ = edit(State(state.clone()), current(bo.id).await, with_language("pt-BR")).await.unwrap();
        for refused in ["f", "fr_FR", "-fr", "fr-", "12", "fr--x", "a-very-long-language-tag"] {
            let result = edit(State(state.clone()), current(bo.id).await, with_language(refused)).await;
            assert!(matches!(result, Err(ApiError::BadRequest(_))), "{refused:?}");
        }
        assert_eq!(language_of(bo.id).await.as_deref(), Some("pt-BR"));
        // Changing something else leaves it; emptied, the browser's language is back.
        let renamed = Json(EditProfile { display_name: Some("Bo B".into()), ..EditProfile::default() });
        let _ = edit(State(state.clone()), current(bo.id).await, renamed).await.unwrap();
        assert_eq!(language_of(bo.id).await.as_deref(), Some("pt-BR"));
        let _ = edit(State(state.clone()), current(bo.id).await, with_language("")).await.unwrap();
        assert_eq!(language_of(bo.id).await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn github_logins_are_taken_as_github_allows_them() {
        for (given, login) in [
            ("ada", "ada"),
            (" @Ada-L ", "Ada-L"),
            ("https://github.com/ada-l/", "ada-l"),
            ("github.com/a1", "a1"),
            (&"a".repeat(39), &"a".repeat(39)),
        ] {
            assert_eq!(clean_github_login(given).unwrap(), login, "{given}");
        }
        for refused in ["", "@", "-ada", "ada-", "a--da", "ada lovelace", "ada_l", "ada/x", "../x", "adà", &"a".repeat(40)] {
            assert!(clean_github_login(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn githubs_answer_gives_the_login_and_number() {
        let answer = serde_json::json!({ "login": "AdaL", "id": 1234567, "type": "User", "name": "Ada" });
        assert_eq!(github_account(&answer).unwrap(), ("AdaL".to_owned(), 1_234_567));
        // An organisation never authors a commit.
        let org = serde_json::json!({ "login": "Engines", "id": 99, "type": "Organization" });
        assert!(matches!(github_account(&org), Err(ApiError::BadRequest(m)) if m.english().contains("Engines")));
        // What is not an account's description is refused.
        for odd in [
            serde_json::json!({ "message": "Not Found" }),
            serde_json::json!({ "login": "AdaL" }),
            serde_json::json!({ "login": "Ada L", "id": 1 }),
            serde_json::json!({ "login": "AdaL", "id": -1 }),
            serde_json::json!({ "login": "AdaL", "id": "1" }),
        ] {
            assert!(github_account(&odd).is_err(), "{odd}");
        }
    }
}
