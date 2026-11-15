//! The space everyone here belongs to: its name and its icon, which the admin sets, its first channel, the branch its
//! new repositories start on (`default_branch`, see `repos::default_branch`), and whether the agent reads only the
//! channels of the person asking (`agent_reads_own_channels`). Its icon is
//! kept beside the profile pictures (`avatars/workspace` in the data folder), its version in the `space_icon` setting;
//! without one, the app shows Polybius's own. Polybius ships its own fonts (Geist, and Geist Mono for code); a
//! workspace no longer uploads any. A workspace that did keeps its `fonts` table, its `space_font` setting and the
//! files in its data folder's `fonts/`, all unused.

use axum::{Json, body::Body, extract::State, response::Response};
use polybius_protocol::{EditSpace, Event, Id, Space};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The setting that holds the version of the workspace's icon.
const ICON_SETTING: &str = "space_icon";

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
    let icon = setting(db, ICON_SETTING).await?.and_then(|v| v.parse::<i64>().ok());
    let default_branch = crate::repos::default_branch(db).await;
    let agent_reads_own_channels = agent_reads_own(db).await;
    Ok(Space { name, home_channel, icon, default_branch, agent_reads_own_channels })
}

/// The setting that says whether the agent reads only the channels of the person asking (`1`) or every channel (`0`).
pub const AGENT_READS_OWN: &str = "agent_reads_own_channels";

/// Whether the agent reads only the channels of the person asking (the admin's requests read all): on unless the admin
/// turned it off.
pub async fn agent_reads_own(db: &Db) -> bool {
    !matches!(setting(db, AGENT_READS_OWN).await, Ok(Some(value)) if value == "0")
}

/// Gives the workspace its rule for what the agent reads at its first start with none: on for a new workspace (no one
/// has an account yet); off for one from before the setting, where the agent read every channel, so it goes on so.
pub async fn settle_agent_reading(db: &Db) {
    if !matches!(setting(db, AGENT_READS_OWN).await, Ok(None)) {
        return;
    }
    let existing = match crate::auth::all_users(db).await {
        Ok(users) => !users.is_empty(),
        Err(e) => {
            tracing::error!("Could not tell whether the workspace is new: {e:?}");
            return;
        }
    };
    if let Err(e) = set_setting(db, AGENT_READS_OWN, Some(if existing { "0" } else { "1" })).await {
        tracing::error!("Could not keep what the agent reads: {e:?}");
    }
}

/// Tells everyone the space changed, and returns it.
async fn updated(state: &AppState) -> ApiResult<Space> {
    let space = space(&state.db).await?;
    state.live.send_all(Event::SpaceUpdated(space.clone()));
    Ok(space)
}

/// `PATCH /api/space`: the admin renames the space, sets the branch new repositories start on, or what the agent reads.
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
        let branch = form.default_branch.as_deref().map(str::trim);
        if let Some(branch) = branch
            && (branch.is_empty() || branch.len() > 100 || !state.git.valid_branch(branch).await)
        {
            return Err(ApiError::BadRequest(format!("{branch} cannot be a branch's name.")));
        }
        let _gate = state.writes.lock().await;
        if let Some(name) = &name {
            set_setting(&state.db, "space_name", Some(name)).await?;
        }
        if let Some(branch) = branch {
            set_setting(&state.db, crate::repos::DEFAULT_BRANCH, Some(branch)).await?;
        }
        if let Some(own) = form.agent_reads_own_channels {
            set_setting(&state.db, AGENT_READS_OWN, Some(if own { "1" } else { "0" })).await?;
        }
        Ok(Json(updated(&state).await?))
    })
    .await
}

/// Where the workspace's icon lives.
fn icon_path(state: &AppState) -> std::path::PathBuf {
    state.avatars.join("workspace")
}

/// Only the admin changes the workspace.
fn admin_only(me: &polybius_protocol::User) -> ApiResult<()> {
    if me.is_admin { Ok(()) } else { Err(ApiError::Forbidden("Only the admin can change the workspace.".into())) }
}

/// `PUT /api/space/icon`: the admin sets the workspace's icon (the body: a PNG, JPEG, GIF or WebP image, made square
/// by the app).
pub async fn set_icon(State(state): State<AppState>, CurrentUser(me): CurrentUser, body: Body) -> ApiResult<Json<Space>> {
    admin_only(&me)?;
    let temporary = crate::profile::received_picture(&state, body, "A workspace's icon").await?;
    to_completion(async move {
        let _gate = state.writes.lock().await;
        temporary.persist(&icon_path(&state)).await.map_err(|e| {
            tracing::error!("Could not keep the workspace's icon: {e}");
            ApiError::Internal
        })?;
        set_setting(&state.db, ICON_SETTING, Some(&now().to_string())).await?;
        Ok(Json(updated(&state).await?))
    })
    .await
}

/// `DELETE /api/space/icon`: the admin removes the workspace's icon (Polybius's own shows again).
pub async fn remove_icon(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Space>> {
    admin_only(&me)?;
    to_completion(async move {
        let _gate = state.writes.lock().await;
        set_setting(&state.db, ICON_SETTING, None).await?;
        let _ = tokio::fs::remove_file(icon_path(&state)).await;
        Ok(Json(updated(&state).await?))
    })
    .await
}

/// `GET /api/space/icon?v=`: the workspace's icon, for anyone signed in.
pub async fn icon(State(state): State<AppState>, CurrentUser(_): CurrentUser) -> ApiResult<Response> {
    let not_found = || ApiError::NotFound("The workspace has no icon of its own.".into());
    space(&state.db).await?.icon.ok_or_else(not_found)?;
    crate::profile::picture_response(&icon_path(&state), not_found).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first bytes of a PNG: enough to be taken for one.
    fn picture() -> Body {
        Body::from(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13])
    }

    #[tokio::test]
    async fn only_the_admin_sets_the_workspaces_icon() {
        let (state, data, users) = crate::deploy::tests::people("space-icon").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        assert_eq!(space(&state.db).await.unwrap().icon, None);
        // A member or an agent may not.
        for who in [bo, claude] {
            let refused = set_icon(State(state.clone()), CurrentUser(who.clone()), picture()).await;
            assert!(matches!(refused, Err(ApiError::Forbidden(_))), "{}", who.username);
        }
        assert_eq!(space(&state.db).await.unwrap().icon, None);
        assert!(!icon_path(&state).exists());
        // Nor what is not a picture, from the admin.
        let text = set_icon(State(state.clone()), CurrentUser(ada.clone()), Body::from("<svg/>")).await;
        assert!(matches!(text, Err(ApiError::BadRequest(_))));
        // The admin may, and everyone sees it.
        let set = set_icon(State(state.clone()), CurrentUser(ada.clone()), picture()).await.unwrap().0;
        assert!(set.icon.is_some());
        assert!(icon(State(state.clone()), CurrentUser(bo.clone())).await.is_ok());
        // Only the admin removes it.
        let refused = remove_icon(State(state.clone()), CurrentUser(bo.clone())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(space(&state.db).await.unwrap().icon.is_some());
        let removed = remove_icon(State(state.clone()), CurrentUser(ada.clone())).await.unwrap().0;
        assert_eq!(removed.icon, None);
        assert!(!icon_path(&state).exists());
        assert!(matches!(icon(State(state.clone()), CurrentUser(bo.clone())).await, Err(ApiError::NotFound(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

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
