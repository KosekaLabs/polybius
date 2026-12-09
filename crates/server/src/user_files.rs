//! Each person's pinned and recently visited repository files across all channels (`UserFiles`), synced across all
//! of their devices (`Event::UserFiles`). Agents can also pin, unpin, and list files for the person they work
//! for via the `files` tool (`agent_tools`).

use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{Query, State},
};
use polybius_protocol::{Channel, ChannelKind, Event, Id, User, UserFile, UserFileInput, UserFiles, words::words};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{RowIds, now},
    error::{ApiError, ApiResult},
};

/// How many recently opened files are kept per person (newest first). Recents gather by themselves as files are
/// opened, so the oldest go; pins are each one a person's own choice, kept until they unpin it, so none has a cap.
const MAX_RECENT: usize = 50;

/// A file's path in a channel's repository, as every repository path is cleaned (`repos::clean_path`); the
/// repository's top is not a file.
pub(crate) fn clean_path(raw: &str) -> Result<String, ApiError> {
    match crate::repos::clean_path(raw.trim()) {
        Ok(path) if !path.is_empty() => Ok(path),
        _ => Err(ApiError::BadRequest("Give a valid file path in the channel's repository.".into())),
    }
}

/// Checks that `user` may read `channel_id` and that it is a live channel with a repository.
async fn repo_channel(state: &AppState, channel_id: Id, user: &User) -> ApiResult<Channel> {
    let channel = crate::chat::accessible_channel(&state.db, channel_id, user).await?;
    if channel.kind != ChannelKind::Channel || channel.repository.is_none() {
        return Err(ApiError::BadRequest("Only files from a channel's repository can be pinned or opened here.".into()));
    }
    Ok(channel)
}

/// A row of `pinned_files` or `recent_files`: the channel, the path, and when it was pinned or opened.
type Row = (Id, String, i64);

/// Lists `user`'s pinned and recent repository files (filtered to channels they can currently read), newest first.
/// What no longer leads anywhere goes as it is read: a file of a channel deleted or left (an archived channel's former
/// members keep theirs, for when it comes back), and a file no longer on its channel's main branch (renamed, moved or
/// deleted since).
pub(crate) async fn list_for(state: &AppState, user: &User) -> ApiResult<UserFiles> {
    let channels = crate::chat::conversations_of(&state.db, user.id).await?;
    let by_id: HashMap<Id, &Channel> = channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Channel && c.repository.is_some())
        .map(|c| (c.id, c))
        .collect();
    // (`at` is when the file was pinned or opened; recents are kept to the newest `MAX_RECENT`.)
    let read = async |table: &str, at: &str, limit: usize| -> ApiResult<Vec<Row>> {
        let conn = state.db.conn().await;
        conn.execute(
            &format!(
                "DELETE FROM {table} WHERE user_id = ?1 AND channel_id NOT IN (
                    SELECT channel_id FROM members WHERE user_id = ?1
                    UNION SELECT channel_id FROM former_members WHERE user_id = ?1
                 )"
            ),
            [user.id],
        )
        .await?;
        let mut rows = conn
            .query(
                &format!("SELECT channel_id, path, {at} FROM {table} WHERE user_id = ?1 ORDER BY {at} DESC, path LIMIT ?2"),
                (user.id, i64::try_from(limit).unwrap_or(i64::MAX)),
            )
            .await?;
        let mut read = Vec::new();
        while let Some(row) = rows.next().await? {
            read.push((row.id(0)?, row.get(1)?, row.get(2)?));
        }
        Ok(read)
    };
    let mut pinned = read("pinned_files", "pinned_at", usize::MAX).await?;
    let mut recent = read("recent_files", "opened_at", MAX_RECENT).await?;
    pinned.retain(|(channel_id, ..)| by_id.contains_key(channel_id));
    recent.retain(|(channel_id, ..)| by_id.contains_key(channel_id));
    let gone = gone_from_main(state, pinned.iter().chain(&recent)).await;
    if !gone.is_empty() {
        let conn = state.db.conn().await;
        for (channel_id, path) in &gone {
            for table in ["pinned_files", "recent_files"] {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE user_id = ?1 AND channel_id = ?2 AND path = ?3"),
                    (user.id, *channel_id, path.as_str()),
                )
                .await?;
            }
        }
        pinned.retain(|(channel_id, path, _)| !gone.contains(&(*channel_id, path.clone())));
        recent.retain(|(channel_id, path, _)| !gone.contains(&(*channel_id, path.clone())));
    }
    let shown = |rows: Vec<Row>| {
        rows.into_iter()
            .filter_map(|(channel_id, path, at)| {
                let channel = by_id.get(&channel_id)?;
                Some(UserFile {
                    channel_id,
                    channel_name: channel.name.clone(),
                    channel_display_name: channel.display_name.clone(),
                    path,
                    at,
                })
            })
            .collect()
    };
    Ok(UserFiles { pinned: shown(pinned), recent: shown(recent) })
}

/// Which of `files` are no longer on their channel's main branch: one `git cat-file --batch-check` per channel, as the
/// Repo pane looks a file up before opening it. A repository with no commit yet, or that git cannot read, drops none.
async fn gone_from_main<'a>(state: &AppState, files: impl Iterator<Item = &'a Row>) -> HashSet<(Id, String)> {
    let mut by_channel: HashMap<Id, Vec<&str>> = HashMap::new();
    for (channel_id, path, _) in files {
        let paths = by_channel.entry(*channel_id).or_default();
        if !paths.contains(&path.as_str()) {
            paths.push(path);
        }
    }
    let mut gone = HashSet::new();
    for (channel_id, paths) in by_channel {
        // `HEAD` first: whether the main branch has a commit at all, then each path on it, a line each, in order.
        let mut input = String::from("HEAD\n");
        for path in &paths {
            input.push_str(&format!("HEAD:{path}\n"));
        }
        let repo = state.git.path_of(channel_id);
        let Ok(ran) = state.git.run(&repo, &["cat-file", "--batch-check"], Some(input.into_bytes()), 64 * 1024).await
        else {
            continue;
        };
        let text = ran.text();
        let mut lines = text.lines();
        if !ran.ok || ran.truncated || lines.next().is_none_or(|head| head.ends_with(" missing")) {
            continue;
        }
        for (path, line) in paths.iter().zip(lines) {
            if line.ends_with(" missing") {
                gone.insert((channel_id, (*path).to_owned()));
            }
        }
    }
    gone
}

/// Forgets `user`'s pinned and recent files of `channel_id`, as they leave it or are taken out of it, and tells their
/// devices.
pub(crate) async fn left(state: &AppState, channel_id: Id, user: &User) -> ApiResult<()> {
    {
        let conn = state.db.conn().await;
        for table in ["pinned_files", "recent_files"] {
            conn.execute(&format!("DELETE FROM {table} WHERE user_id = ?1 AND channel_id = ?2"), (user.id, channel_id))
                .await?;
        }
    }
    notify(state, user).await.map(drop)
}

async fn notify(state: &AppState, user: &User) -> ApiResult<UserFiles> {
    let files = list_for(state, user).await?;
    state.live.send(Some(vec![user.id]), Event::UserFiles(files.clone()));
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
        let refusal = words("`{path}` was not found on #{channel}'s main branch.").with("path", &path);
        return Err(ApiError::BadRequest(refusal.with("channel", &channel.name)));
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

/// `PUT /api/me/files/pinned`: pins a repository file for the signed-in person.
pub async fn pin(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(input): Json<UserFileInput>,
) -> ApiResult<Json<UserFiles>> {
    Ok(Json(pin_for(&state, &me, input.channel_id, &input.path).await?))
}

/// `DELETE /api/me/files/pinned?channel_id=...&path=...`: unpins a repository file for the signed-in person.
pub async fn unpin(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(input): Query<UserFileInput>,
) -> ApiResult<Json<UserFiles>> {
    Ok(Json(unpin_for(&state, &me, input.channel_id, &input.path).await?))
}

/// `POST /api/me/files/recent`: records a repository file as recently opened by the signed-in person.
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

    #[tokio::test]
    async fn files_that_lead_nowhere_go_as_the_lists_are_read() {
        let (state, data, users) = crate::agent_tools::tests::workspace("user-files-gone").await;
        let (ada, bo) = (&users[0], &users[1]);
        crate::repos::establish(&state, c(1)).await.unwrap();
        crate::repos::establish(&state, c(3)).await.unwrap();
        // Only what is on the main branch is pinned: a new channel's repository holds its `.gitignore`.
        pin_for(&state, ada, c(1), ".gitignore").await.unwrap();
        assert!(pin_for(&state, ada, c(1), "missing.md").await.is_err());
        let count = async |table: &str, user: Id| -> i64 {
            let conn = state.db.conn().await;
            let mut rows = conn.query(&format!("SELECT COUNT(*) FROM {table} WHERE user_id = ?1"), [user]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        // A file moved or deleted since, one of a channel Ada is not in, one of a channel deleted, and one of a
        // channel archived while she was in it.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO pinned_files (user_id, channel_id, path, pinned_at) VALUES
                     ('{ada}', '{c1}', 'moved.md', 1), ('{ada}', '{c2}', 'design.md', 2),
                     ('{ada}', '{gone}', 'old.md', 3), ('{ada}', '{c3}', 'kept.md', 4);
                 INSERT INTO recent_files (user_id, channel_id, path, opened_at) VALUES
                     ('{ada}', '{c1}', 'moved.md', 1), ('{ada}', '{c1}', '.gitignore', 2), ('{ada}', '{gone}', 'old.md', 3);
                 INSERT INTO former_members (channel_id, user_id, joined_at, archived_at) VALUES ('{c3}', '{ada}', 0, 5);",
                ada = ada.id,
                c1 = c(1),
                c2 = c(2),
                c3 = c(3),
                gone = c(9),
            ))
            .await
            .unwrap();
        let files = list_for(&state, ada).await.unwrap();
        let paths = |files: &[UserFile]| files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&files.pinned), [".gitignore"]);
        assert_eq!(paths(&files.recent), [".gitignore"]);
        // Their rows went too, but the archived channel's, kept for when it comes back (shown only once she is in it).
        assert_eq!(count("pinned_files", ada.id).await, 2);
        assert_eq!(count("recent_files", ada.id).await, 1);

        // Leaving a channel takes its files out of the lists.
        pin_for(&state, bo, c(1), ".gitignore").await.unwrap();
        record_recent_for(&state, bo, c(1), ".gitignore").await.unwrap();
        record_recent_for(&state, bo, c(3), ".gitignore").await.unwrap();
        left(&state, c(1), bo).await.unwrap();
        assert_eq!(count("pinned_files", bo.id).await, 0);
        assert_eq!(count("recent_files", bo.id).await, 1);

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
