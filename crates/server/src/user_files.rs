//! Each person's pinned and recently visited repository files across all channels (`UserFiles`), synced across all
//! of their devices (`Event::UserFilesChanged`). Agents can also pin, unpin, and list files for the person they work
//! for via the `files` tool (`agent_tools`).

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Query, State},
};
use polybius_protocol::{Channel, ChannelKind, Event, Id, User, UserFile, UserFileInput, UserFiles};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{RowIds, now},
    error::{ApiError, ApiResult},
};

/// How many recently opened files are kept per person (newest first). Recents gather by themselves as files are
/// opened, so the oldest go; pins are each one a person's own choice, kept until they unpin it, so none has a cap.
const MAX_RECENT: usize = 50;
/// Maximum length of a repository file path stored here.
const MAX_PATH: usize = 512;

/// Validates and normalizes a repository file path.
pub(crate) fn clean_path(raw: &str) -> Result<String, ApiError> {
    let path = raw.trim().trim_start_matches('/').trim_end_matches('/');
    if path.is_empty() || path.len() > MAX_PATH || path.contains('\0') {
        return Err(ApiError::BadRequest("Give a valid file path in the channel's repository.".into()));
    }
    if path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(ApiError::BadRequest("A file path cannot contain `.` or `..` segments.".into()));
    }
    Ok(path.to_owned())
}

/// Checks that `user` may read `channel_id` and that it is a live channel with a repository.
async fn repo_channel(state: &AppState, channel_id: Id, user: &User) -> ApiResult<Channel> {
    let channel = crate::chat::accessible_channel(&state.db, channel_id, user).await?;
    if channel.kind != ChannelKind::Channel || channel.repository.is_none() {
        return Err(ApiError::BadRequest("Only files from a channel's repository can be pinned or opened here.".into()));
    }
    Ok(channel)
}

/// Lists `user`'s pinned and recent repository files (filtered to channels they can currently read), newest first.
pub(crate) async fn list_for(state: &AppState, user: &User) -> ApiResult<UserFiles> {
    let channels = crate::chat::conversations_of(&state.db, user.id).await?;
    let by_id: HashMap<Id, &Channel> = channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Channel && c.repository.is_some())
        .map(|c| (c.id, c))
        .collect();
    let conn = state.db.conn().await;
    let mut pinned = Vec::new();
    {
        let mut rows = conn
            .query(
                "SELECT channel_id, path, pinned_at FROM pinned_files WHERE user_id = ?1 ORDER BY pinned_at DESC, path",
                [user.id],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let channel_id = row.id(0)?;
            let Some(channel) = by_id.get(&channel_id) else { continue };
            pinned.push(UserFile {
                channel_id,
                channel_name: channel.name.clone(),
                channel_display_name: channel.display_name.clone(),
                path: row.get(1)?,
                at: row.get(2)?,
            });
        }
    }
    let mut recent = Vec::new();
    {
        let mut rows = conn
            .query(
                "SELECT channel_id, path, opened_at FROM recent_files WHERE user_id = ?1 ORDER BY opened_at DESC, path LIMIT ?2",
                (user.id, i64::try_from(MAX_RECENT).unwrap_or(50)),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let channel_id = row.id(0)?;
            let Some(channel) = by_id.get(&channel_id) else { continue };
            recent.push(UserFile {
                channel_id,
                channel_name: channel.name.clone(),
                channel_display_name: channel.display_name.clone(),
                path: row.get(1)?,
                at: row.get(2)?,
            });
        }
    }
    Ok(UserFiles { pinned, recent })
}

async fn notify(state: &AppState, user: &User) -> ApiResult<UserFiles> {
    let files = list_for(state, user).await?;
    state.live.send(Some(vec![user.id]), Event::UserFilesChanged(files.clone()));
    Ok(files)
}

/// Pins `(channel_id, path)` for `user`, broadcasts the change to all their devices, and returns their updated lists.
pub(crate) async fn pin_for(state: &AppState, user: &User, channel_id: Id, raw_path: &str) -> ApiResult<UserFiles> {
    // (Whether the file is there is looked at only once the channel is known to be theirs to read.)
    let channel = repo_channel(state, channel_id, user).await?;
    let path = clean_path(raw_path)?;
    let repo = state.git.path_of(channel_id);
    let ran = async |args: &[&str]| state.git.run(&repo, args, None, 256).await.is_ok_and(|ran| ran.ok);
    if ran(&["rev-parse", "--verify", "--quiet", "HEAD"]).await && !ran(&["cat-file", "-e", &format!("HEAD:{path}")]).await {
        return Err(ApiError::BadRequest(format!("`{path}` was not found on #{}'s main branch.", channel.name).into()));
    }
    {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT COALESCE(MAX(pinned_at), 0) FROM pinned_files WHERE user_id = ?1", [user.id]).await?;
        let latest: i64 = match rows.next().await? {
            Some(row) => row.get(0)?,
            None => 0,
        };
        drop(rows);
        let at = now().max(latest + 1);
        conn.execute(
            "INSERT INTO pinned_files (user_id, channel_id, path, pinned_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id, channel_id, path) DO UPDATE SET pinned_at = excluded.pinned_at",
            (user.id, channel_id, path.as_str(), at),
        )
        .await?;
    }
    notify(state, user).await
}

/// Unpins `(channel_id, path)` for `user`, broadcasts the change to all their devices, and returns their updated lists.
pub(crate) async fn unpin_for(state: &AppState, user: &User, channel_id: Id, raw_path: &str) -> ApiResult<UserFiles> {
    let path = clean_path(raw_path)?;
    {
        let conn = state.db.conn().await;
        conn.execute(
            "DELETE FROM pinned_files WHERE user_id = ?1 AND channel_id = ?2 AND path = ?3",
            (user.id, channel_id, path.as_str()),
        )
        .await?;
    }
    notify(state, user).await
}

/// Records `(channel_id, path)` as recently opened by `user`, trims older recents beyond `MAX_RECENT`, broadcasts, and
/// returns their updated lists.
pub(crate) async fn record_recent_for(state: &AppState, user: &User, channel_id: Id, raw_path: &str) -> ApiResult<UserFiles> {
    let _channel = repo_channel(state, channel_id, user).await?;
    let path = clean_path(raw_path)?;
    {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT COALESCE(MAX(opened_at), 0) FROM recent_files WHERE user_id = ?1", [user.id]).await?;
        let latest: i64 = match rows.next().await? {
            Some(row) => row.get(0)?,
            None => 0,
        };
        drop(rows);
        let at = now().max(latest + 1);
        conn.execute(
            "INSERT INTO recent_files (user_id, channel_id, path, opened_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id, channel_id, path) DO UPDATE SET opened_at = excluded.opened_at",
            (user.id, channel_id, path.as_str(), at),
        )
        .await?;
        conn.execute(
            "DELETE FROM recent_files WHERE user_id = ?1 AND (channel_id, path) NOT IN (
                SELECT channel_id, path FROM recent_files WHERE user_id = ?1 ORDER BY opened_at DESC, path LIMIT ?2
             )",
            (user.id, i64::try_from(MAX_RECENT).unwrap_or(50)),
        )
        .await?;
    }
    notify(state, user).await
}

/// `GET /api/me/files`: the signed-in person's pinned and recent repository files across all channels.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<UserFiles>> {
    Ok(Json(list_for(&state, &me).await?))
}

/// `PUT /api/me/pinned-files`: pins a repository file for the signed-in person.
pub async fn pin(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(input): Json<UserFileInput>,
) -> ApiResult<Json<UserFiles>> {
    Ok(Json(pin_for(&state, &me, input.channel_id, &input.path).await?))
}

/// `DELETE /api/me/pinned-files?channel_id=...&path=...`: unpins a repository file for the signed-in person.
pub async fn unpin(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(input): Query<UserFileInput>,
) -> ApiResult<Json<UserFiles>> {
    Ok(Json(unpin_for(&state, &me, input.channel_id, &input.path).await?))
}

/// `POST /api/me/recent-files`: records a repository file as recently opened by the signed-in person.
pub async fn record_recent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(input): Json<UserFileInput>,
) -> ApiResult<Json<UserFiles>> {
    Ok(Json(record_recent_for(&state, &me, input.channel_id, &input.path).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    #[test]
    fn clean_path_rejects_traversal_and_normalizes_slashes() {
        assert_eq!(clean_path("/.polybius/Base.md").unwrap(), ".polybius/Base.md");
        assert_eq!(clean_path("  src/main.rs/ ").unwrap(), "src/main.rs");
        assert!(clean_path("").is_err());
        assert!(clean_path("../secret").is_err());
        assert!(clean_path("a/../b").is_err());
        assert!(clean_path("./a").is_err());
    }

    #[tokio::test]
    async fn pins_and_recents_are_per_user_and_filtered_by_channel_access() {
        let data = std::env::temp_dir().join(format!("polybius-user-files-{}", crate::ids::new()));
        let _ = std::fs::remove_dir_all(&data);
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        let (ada_id, bo_id, chan_a, chan_b) = (u(1), u(2), c(1), c(2));
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at) VALUES
                     ('{ada_id}', 'ada', 'Ada', 'head', 0, 1),
                     ('{bo_id}', 'bo', 'Bo', 'member', 0, 2);
                 INSERT INTO channels (id, kind, name, display_name, created_by, created_at) VALUES
                     ('{chan_a}', 'channel', 'site', 'Site', '{ada_id}', 1),
                     ('{chan_b}', 'channel', 'secret', 'Secret', '{ada_id}', 2);
                 INSERT INTO repositories (channel_id, name, created_by, created_at) VALUES
                     ('{chan_a}', 'site', '{ada_id}', 1),
                     ('{chan_b}', 'secret', '{ada_id}', 2);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES
                     ('{chan_a}', '{ada_id}', 1),
                     ('{chan_b}', '{ada_id}', 1),
                     ('{chan_a}', '{bo_id}', 1);"
            ))
            .await
            .unwrap();
        let ada = crate::auth::user_by_id(&state.db, ada_id).await.unwrap().unwrap();
        let bo = crate::auth::user_by_id(&state.db, bo_id).await.unwrap().unwrap();

        let files = pin_for(&state, &ada, chan_a, ".polybius/Base.md").await.unwrap();
        assert_eq!(files.pinned.len(), 1);
        assert_eq!(files.pinned[0].path, ".polybius/Base.md");
        assert_eq!(files.pinned[0].channel_name, "site");

        let files = pin_for(&state, &ada, chan_b, "README.md").await.unwrap();
        assert_eq!(files.pinned.len(), 2);
        assert_eq!(files.pinned[0].path, "README.md");

        // Bo cannot pin a file in a channel he cannot read, and never sees Ada's pins.
        assert!(pin_for(&state, &bo, chan_b, "README.md").await.is_err());
        assert!(list_for(&state, &bo).await.unwrap().pinned.is_empty());

        let rec = record_recent_for(&state, &bo, chan_a, "src/main.rs").await.unwrap();
        assert_eq!(rec.recent.len(), 1);
        assert_eq!(rec.recent[0].path, "src/main.rs");

        let after_unpin = unpin_for(&state, &ada, chan_b, "README.md").await.unwrap();
        assert_eq!(after_unpin.pinned.len(), 1);
        assert_eq!(after_unpin.pinned[0].path, ".polybius/Base.md");

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
