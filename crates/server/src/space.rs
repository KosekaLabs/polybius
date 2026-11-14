//! The space everyone here belongs to: its name, which an admin sets, and its first channel. Polybius ships its own
//! fonts (Geist, and Geist Mono for code); a workspace no longer uploads any. A workspace that did keeps its `fonts`
//! table, its `space_font` setting and the files in its data folder's `fonts/`, all unused.

use axum::{Json, extract::State};
use polybius_protocol::{EditSpace, Event, Id, Space};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The workspace's name until an admin sets one, unless `POLYBIUS_WORKSPACE_NAME` (or, as it was first called,
/// `POLYBIUS_SPACE_NAME`) says otherwise.
const DEFAULT_NAME: &str = "Polybius";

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
    let home_channel = setting(db, crate::auth::HOME_CHANNEL).await?.and_then(|v| v.parse::<Id>().ok());
    Ok(Space { name, home_channel })
}

/// Tells everyone the space changed, and returns it.
async fn updated(state: &AppState) -> ApiResult<Space> {
    let space = space(&state.db).await?;
    state.live.send_all(Event::SpaceUpdated(space.clone()));
    Ok(space)
}

/// `PATCH /api/space`: an admin renames the space.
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
        Ok(Json(updated(&state).await?))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fonts_uploaded_before_are_left_unused() {
        // A workspace from before, with a font uploaded and made its default.
        let folder = std::env::temp_dir().join(format!("polybius-fonts-unused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(&folder.join("polybius.db").to_string_lossy()).await.unwrap();
        {
            let conn = db.conn().await;
            conn.execute(
                "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, created_at)
                 VALUES ('ada', 'Ada', '!', 1, 0, 0)",
                (),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO fonts (name, mime, size, uploaded_by, created_at) VALUES ('Sans', 'font/woff2', 4, 1, 0)",
                (),
            )
            .await
            .unwrap();
        }
        set_setting(&db, "space_name", Some("Team")).await.unwrap();
        set_setting(&db, "space_font", Some("1")).await.unwrap();

        // The space reads as before, without them; they stay where they are.
        assert_eq!(space(&db).await.unwrap().name, "Team");
        assert_eq!(setting(&db, "space_font").await.unwrap().as_deref(), Some("1"));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
