//! One's own account: the name shown, the username, the password and the profile picture. Polybius never asks for an
//! email address. A profile picture is kept on disk under the data folder's `avatars/`, named by its owner's id; the
//! account records its version (when it was set), so its address changes with it and browsers may cache it for good.

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::{ChangePassword, EditProfile, Event, Id, User};

use crate::{
    AppState,
    auth::{CurrentUser, MAX_PASSWORD, clean_username, hash_password, user_by_id, user_where, verify_password},
    db::now,
    error::{ApiError, ApiResult, to_completion},
    files::{SANDBOX, store_body, temporary_name},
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

/// Tells everyone that `id`'s profile changed, and returns it.
pub async fn updated(state: &AppState, id: Id) -> ApiResult<User> {
    let user = user_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
    state.live.send_all(Event::UserUpdated(user.clone()));
    Ok(user)
}

/// `PATCH /api/me`: changes the name shown, the username, and whether one's drafts show live, each only if given.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditProfile>,
) -> ApiResult<Json<User>> {
    to_completion(async move {
        let display_name = form.display_name.as_deref().map(clean_display_name).transpose()?;
        let username = form.username.as_deref().map(clean_username).transpose()?;
        let _gate = state.writes.lock().await;
        {
            // One connection for the check and the change, so a sign-up cannot take the name in between.
            let conn = state.db.conn().await;
            if let Some(username) = username.as_deref().filter(|u| *u != me.username) {
                let mut rows = conn.query("SELECT 1 FROM users WHERE username = ?1", [username]).await?;
                if rows.next().await?.is_some() {
                    return Err(ApiError::Conflict(format!("The username {username} is taken.")));
                }
            }
            if let Some(name) = &display_name {
                conn.execute("UPDATE users SET display_name = ?1 WHERE id = ?2", (name.as_str(), me.id)).await?;
            }
            if let Some(username) = &username {
                conn.execute("UPDATE users SET username = ?1 WHERE id = ?2", (username.as_str(), me.id)).await?;
            }
        }
        if let Some(shared) = form.live_drafts {
            crate::drafts::share(&state, me.id, shared).await?;
        }
        Ok(Json(updated(&state, me.id).await?))
    })
    .await
}

/// `POST /api/me/password`: changes the password, given the current one. Every other session of the account is
/// closed (a password changed because it leaked should lock out whoever used it).
pub async fn change_password(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    headers: axum::http::HeaderMap,
    Json(form): Json<ChangePassword>,
) -> ApiResult<StatusCode> {
    to_completion(async move {
        if !(10..=MAX_PASSWORD).contains(&form.new.chars().count()) {
            return Err(ApiError::BadRequest("A password is 10 to 1,000 characters.".into()));
        }
        if form.current.chars().count() > MAX_PASSWORD {
            return Err(ApiError::Forbidden("The current password is wrong.".into()));
        }
        let hash = user_where(&state.db, "id = ?1", me.id).await?.map(|(_, hash)| hash);
        if !verify_password(form.current, hash).await {
            return Err(ApiError::Forbidden("The current password is wrong.".into()));
        }
        let new_hash = hash_password(form.new).await?;
        let session = crate::auth::session_hash(&headers).unwrap_or_default();
        let conn = state.db.conn().await;
        conn.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", (new_hash.as_str(), me.id)).await?;
        conn.execute("DELETE FROM sessions WHERE user_id = ?1 AND token_hash != ?2", (me.id, session.as_str())).await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Where someone's profile picture lives.
fn avatar_path(state: &AppState, id: Id) -> std::path::PathBuf {
    state.avatars.join(id.to_string())
}

/// Sets `id`'s profile picture from a request's body (a PNG, JPEG, GIF or WebP image), and tells everyone.
pub async fn put_avatar(state: AppState, id: Id, body: Body) -> ApiResult<Json<User>> {
    let (size, temporary) = store_body(body, &state.avatars.join(temporary_name("avatar")), MAX_AVATAR).await?;
    if size == 0 {
        return Err(ApiError::BadRequest("The picture is empty.".into()));
    }
    let head = head_of(temporary.path()).await.unwrap_or_default();
    if sniff_image(&head).is_none() {
        return Err(ApiError::BadRequest("A profile picture is a PNG, JPEG, GIF or WebP image.".into()));
    }
    to_completion(async move {
        let _gate = state.writes.lock().await;
        temporary.persist(&avatar_path(&state, id)).await.map_err(|e| {
            tracing::error!("Could not keep the profile picture of {id}: {e}");
            ApiError::Internal
        })?;
        state.db.conn().await.execute("UPDATE users SET avatar = ?1 WHERE id = ?2", (now(), id)).await?;
        Ok(Json(updated(&state, id).await?))
    })
    .await
}

/// Removes `id`'s profile picture, and tells everyone.
pub async fn drop_avatar(state: AppState, id: Id) -> ApiResult<Json<User>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        state.db.conn().await.execute("UPDATE users SET avatar = NULL WHERE id = ?1", [id]).await?;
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
pub async fn avatar(State(state): State<AppState>, CurrentUser(_): CurrentUser, Path(id): Path<Id>) -> ApiResult<Response> {
    let not_found = || ApiError::NotFound("This person has no profile picture.".into());
    user_by_id(&state.db, id).await?.and_then(|u| u.avatar).ok_or_else(not_found)?;
    let bytes = tokio::fs::read(avatar_path(&state, id)).await.map_err(|_| not_found())?;
    let kind = sniff_image(&bytes).ok_or_else(not_found)?;
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static(kind)),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX)),
        (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
    ];
    Ok((headers, bytes).into_response())
}
