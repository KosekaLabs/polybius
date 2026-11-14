//! The space everyone here belongs to: its name (Koseka's is "Koseka") and its fonts. Anyone may upload a font, which
//! everyone may then choose in their settings; an admin names the space and sets the font everyone sees by default.
//! Fonts are kept on disk under the data folder's `fonts/`, each named by its id, which is never reused, so a font's
//! address always serves the same file and browsers cache it for good.

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use polybius_protocol::{EditSpace, Event, Font, Id, Space};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
    files::{SANDBOX, store_body, temporary_name},
    profile::head_of,
};

/// The largest font accepted.
const MAX_FONT: usize = 10 * 1024 * 1024;
/// The workspace's name until an admin sets one, unless `POLYBIUS_WORKSPACE_NAME` (or, as it was first called,
/// `POLYBIUS_SPACE_NAME`) says otherwise.
const DEFAULT_NAME: &str = "Polybius";

/// The font type of a file, from its first bytes: WOFF2, WOFF, TrueType or OpenType.
fn sniff_font(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"wOF2") {
        Some("font/woff2")
    } else if head.starts_with(b"wOFF") {
        Some("font/woff")
    } else if head.starts_with(b"OTTO") {
        Some("font/otf")
    } else if head.starts_with(&[0x00, 0x01, 0x00, 0x00]) || head.starts_with(b"true") {
        Some("font/ttf")
    } else {
        None
    }
}

/// A name: trimmed, 1 to `max` characters, no control characters.
fn clean_name(raw: &str, max: usize, what: &str) -> ApiResult<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > max || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest(format!("{what} is 1 to {max} characters.")));
    }
    Ok(name.to_owned())
}

/// The workspace as it is now.
pub async fn space(db: &Db) -> ApiResult<Space> {
    let name = match setting(db, "space_name").await? {
        Some(name) => name,
        None => std::env::var("POLYBIUS_WORKSPACE_NAME")
            .or_else(|_| std::env::var("POLYBIUS_SPACE_NAME"))
            .ok()
            .and_then(|n| clean_name(&n, 64, "A workspace's name").ok())
            .unwrap_or_else(|| DEFAULT_NAME.to_owned()),
    };
    let mut fonts = Vec::new();
    {
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT id, name, size, uploaded_by FROM fonts ORDER BY name, id", ()).await?;
        while let Some(row) = rows.next().await? {
            fonts.push(Font { id: row.get(0)?, name: row.get(1)?, size: row.get(2)?, uploaded_by: row.get(3)? });
        }
    }
    let font =
        setting(db, "space_font").await?.and_then(|v| v.parse::<Id>().ok()).filter(|id| fonts.iter().any(|f| f.id == *id));
    let home_channel = setting(db, crate::auth::HOME_CHANNEL).await?.and_then(|v| v.parse::<Id>().ok());
    Ok(Space { name, font, fonts, home_channel })
}

/// Tells everyone the space changed, and returns it.
async fn updated(state: &AppState) -> ApiResult<Space> {
    let space = space(&state.db).await?;
    state.live.send_all(Event::SpaceUpdated(space.clone()));
    Ok(space)
}

/// `PATCH /api/space`: an admin renames the space or sets its font.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditSpace>,
) -> ApiResult<Json<Space>> {
    if !me.is_admin {
        return Err(ApiError::Forbidden("Only the admin can change the workspace.".into()));
    }
    to_completion(async move {
        let name = form.name.as_deref().map(|n| clean_name(n, 64, "A workspace's name")).transpose()?;
        let _gate = state.writes.lock().await;
        if let Some(name) = &name {
            set_setting(&state.db, "space_name", Some(name)).await?;
        }
        match form.font {
            Some(0) => set_setting(&state.db, "space_font", None).await?,
            Some(id) => {
                if !space(&state.db).await?.fonts.iter().any(|f| f.id == id) {
                    return Err(ApiError::NotFound("This font does not exist.".into()));
                }
                set_setting(&state.db, "space_font", Some(&id.to_string())).await?;
            }
            None => {}
        }
        Ok(Json(updated(&state).await?))
    })
    .await
}

#[derive(Deserialize)]
pub struct FontQuery {
    name: String,
}

/// `POST /api/fonts?name=`: uploads a font (the body: a WOFF2, WOFF, TrueType or OpenType file).
pub async fn upload(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(query): Query<FontQuery>,
    body: Body,
) -> ApiResult<(StatusCode, Json<Space>)> {
    let base = query.name.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
    let name = clean_name(stem, 80, "A font's name")?;
    let (size, temporary) = store_body(body, &state.fonts.join(temporary_name("font")), MAX_FONT).await?;
    let head = head_of(temporary.path()).await.unwrap_or_default();
    let Some(mime) = sniff_font(&head) else {
        return Err(ApiError::BadRequest("A font is a WOFF2, WOFF, TTF or OTF file.".into()));
    };
    to_completion(async move {
        let id = {
            let conn = state.db.conn().await;
            conn.execute(
                "INSERT INTO fonts (name, mime, size, uploaded_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                (name.as_str(), mime, i64::try_from(size).unwrap_or(i64::MAX), me.id, now()),
            )
            .await?;
            conn.last_insert_rowid()
        };
        if let Err(e) = temporary.persist(&state.fonts.join(id.to_string())).await {
            tracing::error!("Could not keep the font {id}: {e}");
            state.db.conn().await.execute("DELETE FROM fonts WHERE id = ?1", [id]).await?;
            return Err(ApiError::Internal);
        }
        Ok((StatusCode::CREATED, Json(updated(&state).await?)))
    })
    .await
}

/// `DELETE /api/fonts/{id}`: whoever uploaded a font (or an admin) removes it.
pub async fn remove(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<Id>) -> ApiResult<Json<Space>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        let font = space(&state.db).await?.fonts.into_iter().find(|f| f.id == id);
        let font = font.ok_or_else(|| ApiError::NotFound("This font does not exist.".into()))?;
        if font.uploaded_by != me.id && !me.is_admin {
            return Err(ApiError::Forbidden("Only whoever uploaded a font, or the admin, can remove it.".into()));
        }
        state.db.conn().await.execute("DELETE FROM fonts WHERE id = ?1", [id]).await?;
        if setting(&state.db, "space_font").await?.as_deref() == Some(id.to_string().as_str()) {
            set_setting(&state.db, "space_font", None).await?;
        }
        let _ = tokio::fs::remove_file(state.fonts.join(id.to_string())).await;
        Ok(Json(updated(&state).await?))
    })
    .await
}

/// `GET /api/fonts/{id}`: a font's file, for anyone signed in.
pub async fn serve(State(state): State<AppState>, CurrentUser(_): CurrentUser, Path(id): Path<Id>) -> ApiResult<Response> {
    let not_found = || ApiError::NotFound("This font does not exist.".into());
    let bytes = tokio::fs::read(state.fonts.join(id.to_string())).await.map_err(|_| not_found())?;
    let mime = sniff_font(&bytes).ok_or_else(not_found)?;
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static(mime)),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX)),
        (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
    ];
    Ok((headers, bytes).into_response())
}
