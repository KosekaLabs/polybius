//! A folder of the server an admin gives Polybius to keep something in, outside everything else of its own: the
//! backups (`backups.rs`) and the archive (`archiving.rs`). Each is Polybius's own: an empty folder at first (`polybius`
//! in the server's folder for backups, or for archives), which then holds only what Polybius put there. The checks are
//! the same for both, and so is how the folder is made when it is not there yet.

use std::path::{Component, Path as FsPath, PathBuf};

use polybius_protocol::words::{Words, words};

use crate::{
    AppState,
    error::{ApiError, ApiResult},
};

/// What the folder is for, and what each refusal says of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    Backups,
    Archive,
}

impl Kept {
    fn full_path(self) -> Words {
        match self {
            Kept::Backups => words("Give the backups' folder as a full path (/var/backups/polybius, say)."),
            Kept::Archive => words("Give the archive's folder as a full path (/archive/polybius, say)."),
        }
    }

    fn inside(self) -> Words {
        match self {
            Kept::Backups => words("Backups go outside the workspace's own folder."),
            Kept::Archive => words("The archive goes outside the workspace's own folder."),
        }
    }

    fn web(self) -> Words {
        match self {
            Kept::Backups => words("Backups cannot go where the web client is served from."),
            Kept::Archive => words("The archive cannot go where the web client is served from."),
        }
    }

    fn not_own(self) -> Words {
        match self {
            Kept::Backups => words("Choose a folder of Polybius's own, empty at first: make a polybius folder in your backups' folder (/var/backups/polybius, say)."),
            Kept::Archive => words("Choose a folder of Polybius's own, empty at first: make a polybius folder in your archives' folder (/archive/polybius, say)."),
        }
    }
}

/// The folder `raw`, checked and made if it is not there yet (only its owner may enter one it makes): a full path,
/// outside the workspace's folders and the web client's, holding nothing but what `ours` says is Polybius's own (or
/// nothing), and one Polybius can write in. Answers it resolved (no link left in it).
pub async fn choose(state: &AppState, raw: &str, kept: Kept, ours: fn(&FsPath) -> bool) -> ApiResult<PathBuf> {
    let folder = PathBuf::from(raw.trim());
    if !folder.is_absolute() || folder.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(ApiError::BadRequest(kept.full_path()));
    }
    // Where it would be, checked before anything is made: its nearest folder that exists, resolved, and the rest.
    let mut existing = folder.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else { break };
        rest.push(name.to_owned());
        existing = parent;
    }
    let mut resolved =
        tokio::fs::canonicalize(existing).await.map_err(|_| ApiError::BadRequest("This folder cannot be used.".into()))?;
    resolved.extend(rest.iter().rev());
    if state.layout.overlaps(&resolved) {
        return Err(ApiError::BadRequest(kept.inside()));
    }
    // (Nor where the web client is served from: what is kept there is the workspace's own.)
    let web = std::fs::canonicalize(state.layout.web()).unwrap_or_else(|_| state.layout.web());
    if resolved.starts_with(&web) || web.starts_with(&resolved) {
        return Err(ApiError::BadRequest(kept.web()));
    }
    let made = !resolved.exists();
    if !made && !resolved.is_dir() {
        return Err(ApiError::BadRequest("This folder cannot be used.".into()));
    }
    tokio::fs::create_dir_all(&resolved)
        .await
        .map_err(|e| ApiError::BadRequest(format!("{} cannot be made: {e}.", resolved.display()).into()))?;
    if made {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(0o700)).await;
    }
    if !ours(&resolved) {
        return Err(ApiError::BadRequest(kept.not_own()));
    }
    let probe = resolved.join(PROBE);
    tokio::fs::write(&probe, b"")
        .await
        .map_err(|e| ApiError::BadRequest(format!("Polybius cannot write in {}: {e}.", resolved.display()).into()))?;
    let _ = tokio::fs::remove_file(&probe).await;
    Ok(resolved)
}

/// The file a check writes, to see that Polybius can write in the folder (removed at once; one left by a check cut short
/// is no one else's).
pub const PROBE: &str = ".polybius-probe";
