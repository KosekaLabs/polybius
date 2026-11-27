//! The move of a server's folders to their identifiers, once (2026-11-27): each workspace's folder named by its slug
//! (`workspaces/<slug>/`) becomes `workspaces/<random identifier>/` (see `layout::random_folder`), each channel's
//! (`channels/<slug>/`, or `channels/<number>/`) becomes `channels/<its identifier>/` (`layout::channel_folder`), the
//! archive's folders follow, the update source too when it lies in one, the data folder's record names the first
//! workspace's new folder, and the names kept are tidied (`tidy_name`). Done before anything opens a workspace; a server
//! whose folders are named so already is left as it is. Removed once the servers it was written for have run it.

use std::path::{Path, PathBuf};

use mabe::{Context, Result};

use crate::{
    accounts,
    db::{Db, set_setting, setting},
    layout::{self, Layout},
};

/// Moves the folders of the installation laid out as `layout` to their identifiers: answers its layout after it.
pub async fn migrate(layout: Layout) -> Result<Layout> {
    let path = layout.accounts();
    if !path.is_file() {
        return Ok(layout);
    }
    let accounts = Db::open_with(&path.to_string_lossy(), accounts::ACCOUNT_MIGRATIONS).await?;
    let rows = accounts::workspaces(&accounts).await.context("Could not read the installation's workspaces.")?;
    let workspaces = layout.data().join("workspaces");
    let archive = archive_folder(&accounts).await;
    let mut source = setting(&accounts, "update_source").await.ok().flatten().filter(|s| !s.is_empty());
    let first_source = source.clone();
    let mut layout = layout;
    let mut taken: Vec<String> = rows.iter().map(|w| w.folder.clone()).collect();
    for row in &rows {
        // Its name, tidied.
        let tidy = polybius_protocol::tidy_name(&row.name);
        if tidy != row.name {
            accounts
                .conn()
                .await
                .execute("UPDATE workspaces SET name = ?1 WHERE id = ?2", (tidy.as_str(), row.id))
                .await
                .context("Could not tidy a workspace's name.")?;
        }
        // Its folder.
        let mut folder = row.folder.clone();
        if !layout::is_folder_id(&folder) {
            let new = loop {
                let new = layout::random_folder();
                if !taken.contains(&new) && layout::empty_or_absent(&workspaces.join(&new)) {
                    break new;
                }
            };
            let (old_path, new_path) = (workspaces.join(&folder), workspaces.join(&new));
            if old_path.exists() {
                std::fs::rename(&old_path, &new_path)
                    .context(format!("Could not move {} to {}.", old_path.display(), new_path.display()))?;
            }
            accounts
                .conn()
                .await
                .execute("UPDATE workspaces SET folder = ?1 WHERE id = ?2", (new.as_str(), row.id))
                .await
                .context("Could not note a workspace's new folder.")?;
            if let Some(archive) = &archive {
                moved_in(&archive.join(&folder), &archive.join(&new));
            }
            follow_source(&mut source, &old_path, &new_path);
            if layout.workspace() == folder {
                layout = Layout::new(layout.home(), layout.data(), &new, layout.first_agent());
                layout::write_record(layout.data(), &layout.record()).context("Could not write the data folder's record.")?;
            }
            tracing::info!("The workspace {}'s folder {} is {} now", row.slug, old_path.display(), new_path.display());
            taken.push(new.clone());
            folder = new;
        }
        // Its channels' folders, and their names tidied.
        let root = workspaces.join(&folder);
        let database = root.join("workspace.db");
        if !database.is_file() {
            continue;
        }
        let db = Db::open(&database.to_string_lossy()).await?;
        if let Some(name) = setting(&db, "space_name").await.ok().flatten() {
            let tidy = polybius_protocol::tidy_name(&name);
            if tidy != name {
                set_setting(&db, "space_name", Some(&tidy)).await.context("Could not tidy a workspace's name.")?;
            }
        }
        let mut channels: Vec<(polybius_protocol::Id, String, String)> = Vec::new();
        {
            let conn = db.conn().await;
            let mut found = conn
                .query("SELECT id, name, COALESCE(display_name, '') FROM channels WHERE kind = 'channel'", ())
                .await
                .context("Could not read the channels.")?;
            while let Some(row) = found.next().await.context("Could not read the channels.")? {
                channels.push((row.get(0)?, row.get(1)?, row.get(2)?));
            }
        }
        let place = root.join(crate::channel_data::CHANNELS);
        for (id, slug, shown) in channels {
            let tidy = polybius_protocol::tidy_name(&shown);
            if tidy != shown {
                db.conn()
                    .await
                    .execute("UPDATE channels SET display_name = ?1 WHERE id = ?2", (tidy.as_str(), id))
                    .await
                    .context("Could not tidy a channel's name.")?;
            }
            let new = layout::channel_folder(id);
            for old in [slug.clone(), id.to_string()] {
                if old.is_empty() || old.contains('/') || old.starts_with('.') || old == new {
                    continue;
                }
                let (old_path, new_path) = (place.join(&old), place.join(&new));
                if std::fs::symlink_metadata(&old_path).is_ok_and(|m| m.is_dir()) && !new_path.exists() {
                    std::fs::rename(&old_path, &new_path)
                        .context(format!("Could not move {} to {}.", old_path.display(), new_path.display()))?;
                    follow_source(&mut source, &old_path, &new_path);
                    tracing::info!("#{slug}'s folder {} is {} now", old_path.display(), new_path.display());
                }
                if let Some(archive) = &archive {
                    moved_in(&archive.join(&folder).join(&old), &archive.join(&folder).join(&new));
                }
            }
        }
        drop(db);
        // What is left in `channels/` that no channel has: said, never removed.
        for entry in std::fs::read_dir(&place).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !layout::is_folder_id(&name) {
                tracing::warn!("{} belongs to no channel: look into it.", entry.path().display());
            }
        }
    }
    if source != first_source
        && let Some(source) = &source
    {
        set_setting(&accounts, "update_source", Some(source)).await.context("Could not move the update source.")?;
        tracing::info!("The update source is {source} now");
    }
    Ok(layout)
}

/// The archive's folder, as `archiving::folder` finds it.
async fn archive_folder(accounts: &Db) -> Option<PathBuf> {
    let chosen = match setting(accounts, "archive_folder").await.ok().flatten() {
        Some(chosen) => chosen,
        None => std::env::var("POLYBIUS_ARCHIVE").unwrap_or_default(),
    };
    Some(chosen.trim().to_owned()).filter(|f| !f.is_empty()).map(PathBuf::from)
}

/// A folder of the archive moved to its new name, when it is there and nothing has that name yet.
fn moved_in(old: &Path, new: &Path) {
    if old.is_dir() && std::fs::symlink_metadata(new).is_err() {
        match std::fs::rename(old, new) {
            Ok(()) => tracing::info!("The archive's {} is {} now", old.display(), new.display()),
            Err(e) => tracing::error!("Could not move {} to {} in the archive: {e}", old.display(), new.display()),
        }
    }
}

/// The update source follows a folder moved from `from` to `to`, when it lies in it.
fn follow_source(source: &mut Option<String>, from: &Path, to: &Path) {
    let Some(given) = source.as_deref() else { return };
    let (scheme, path) = match given.strip_prefix("file://") {
        Some(path) => ("file://", path),
        None => ("", given),
    };
    if let Ok(inside) = Path::new(path).strip_prefix(from) {
        *source = Some(format!("{scheme}{}", to.join(inside).to_string_lossy()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_server_s_folders_move_to_their_identifiers_once() {
        let data = std::env::temp_dir().join(format!("polybius-id-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        // A server as it was: its workspace in `workspaces/atlas/`, a channel in `channels/general/`.
        let old = Layout::new(data.join(".polybius"), &data, "atlas", "claude");
        let state = crate::open_workspace(old.clone()).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute("INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0)", ())
            .await
            .unwrap();
        let general = crate::chat::all_channels(&state.db).await.unwrap().into_iter().find(|c| c.name == "general").unwrap();
        state.db.conn().await.execute("UPDATE channels SET display_name = '  Gen   eral ' WHERE id = ?1", [general.id]).await.unwrap();
        let repo = old.root().join("channels/general/repository.git");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        set_setting(&state.accounts, "update_source", Some(&format!("file://{}", repo.display()))).await.unwrap();
        layout::write_record(&data, &old.record()).unwrap();
        drop(state);
        let moved = migrate(old.clone()).await.unwrap();
        // The workspace's folder: an identifier, recorded; the channel's: its own.
        assert!(layout::is_folder_id(moved.workspace()), "{}", moved.workspace());
        assert!(!old.root().exists());
        assert_eq!(layout::read_record(&data).unwrap().workspace, moved.workspace());
        let own = moved.root().join("channels").join(layout::channel_folder(general.id));
        assert!(own.join("repository.git/HEAD").is_file());
        assert!(!moved.root().join("channels/general").exists());
        // The update source follows; the names are tidied.
        let state = crate::open_workspace(moved.clone()).await.unwrap();
        let source = setting(&state.accounts, "update_source").await.unwrap().unwrap();
        assert_eq!(source, format!("file://{}", own.join("repository.git").display()));
        let channel = crate::chat::channel_by_id(&state.db, general.id).await.unwrap().unwrap();
        assert_eq!(channel.display_name, "Gen eral");
        assert_eq!(accounts::workspaces(&state.accounts).await.unwrap()[0].folder, moved.workspace());
        drop(state);
        // Once: run again, nothing moves.
        assert_eq!(migrate(moved.clone()).await.unwrap(), moved);
        assert!(own.join("repository.git/HEAD").is_file());
        let _ = std::fs::remove_dir_all(&data);
    }
}
