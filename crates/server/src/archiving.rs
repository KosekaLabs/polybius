//! The archive: where files and folders taken out of a channel's repository are kept, outside the workspace. An admin
//! gives Polybius a folder of its own for it (`polybius` in the server's folder for archives: `/archive/polybius`, say),
//! in the settings or with `polybius archive folder DIR` (else `POLYBIUS_ARCHIVE`), checked as the backups' is
//! (`kept_folder`). Archiving a path (`folders::archive_entry`, the Repo pane's ⋯ → Archive; an agent's `archive` tool,
//! when the heads let it) copies it as the main branch holds it into
//! `<archive>/<workspace>/<channel>/<moment>/<path>` (the workspace and the channel by their folders' identifiers, which
//! never change: see `layout`), with `<moment>.json` beside it saying what it was, from which channel, and who archived
//! it, then removes it from the repository in a commit (its history keeps it too). Nothing is ever taken out of the
//! archive by Polybius: it is the admins' to keep, look into or clear.

use std::path::{Path as FsPath, PathBuf};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentArchiving, ArchiveFolder, Channel, OldId, User};
use serde::Serialize;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{set_setting, setting},
    error::{ApiError, ApiResult},
    kept_folder::{Kept, PROBE},
};

/// The setting that holds the archive's folder (in the installation's accounts; empty: none).
const KEY: &str = "archive_folder";

/// Where the archive is: the folder an admin chose (empty: none), else `POLYBIUS_ARCHIVE`, else none.
pub async fn folder(state: &AppState) -> ApiResult<Option<PathBuf>> {
    let chosen = match setting(&state.accounts, KEY).await? {
        Some(chosen) => chosen,
        None => std::env::var("POLYBIUS_ARCHIVE").unwrap_or_default(),
    };
    Ok(Some(chosen.trim().to_owned()).filter(|f| !f.is_empty()).map(PathBuf::from))
}

/// Sets where the archive is (an empty folder: none). Answers where it is now.
pub async fn set(state: &AppState, raw: &str) -> ApiResult<Option<PathBuf>> {
    if raw.trim().is_empty() {
        set_setting(&state.accounts, KEY, Some("")).await?;
    } else {
        let folder = crate::kept_folder::choose(state, raw, Kept::Archive, holds_only_archive).await?;
        set_setting(&state.accounts, KEY, Some(&folder.to_string_lossy())).await?;
    }
    folder(state).await
}

/// Whether a folder holds nothing but an archive's workspaces (folders), or nothing: one the archive may be kept in.
fn holds_only_archive(folder: &FsPath) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    entries.flatten().all(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name == PROBE || (!name.starts_with('.') && e.file_type().is_ok_and(|t| t.is_dir()))
    })
}

/// `me` is an admin, or `403`.
async fn admin_only(state: &AppState, me: &User) -> ApiResult<()> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::SetArchive).await
}

async fn overview(state: &AppState) -> ApiResult<ArchiveFolder> {
    Ok(ArchiveFolder { folder: folder(state).await?.map(|f| f.to_string_lossy().into_owned()) })
}

/// `GET /api/archive-folder`: where the archive is (admins only).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<ArchiveFolder>> {
    admin_only(&state, &me).await?;
    Ok(Json(overview(&state).await?))
}

/// `PUT /api/archive-folder`: where the archive is, an empty folder for none (admins only).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<ArchiveFolder>,
) -> ApiResult<Json<ArchiveFolder>> {
    admin_only(&state, &me).await?;
    set(&state, form.folder.as_deref().unwrap_or_default()).await?;
    tracing::info!("{} set the archive's folder", me.username);
    // (The Repo pane offers to archive once there is an archive, and no longer when there is none.)
    crate::space::updated(&state).await?;
    Ok(Json(overview(&state).await?))
}

/// What an archived path says of itself (`<moment>.json` beside it).
#[derive(Serialize)]
struct About<'a> {
    path: &'a str,
    channel: &'a str,
    /// The commit it was copied from (the main branch's, then), and the one that took it out.
    copied_from: &'a str,
    removed_in: &'a str,
    /// Who archived it (an agent's username, for whom it worked), and when (UTC).
    by: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    for_whom: Option<&'a str>,
    at: String,
}

/// A copy of `path` made in the archive, not yet said complete (see `Copy::done`).
pub struct Copy {
    part: PathBuf,
    kept: PathBuf,
    moment: String,
}

impl Copy {
    /// The copy is complete, and the path taken out of the repository in `removed_in`: it takes its place in the
    /// archive, with what it was beside it.
    pub async fn done(
        self,
        channel: &Channel,
        path: &str,
        copied_from: &str,
        removed_in: &str,
        by: &User,
        for_whom: Option<&User>,
    ) -> ApiResult<PathBuf> {
        let about = About {
            path,
            channel: &channel.name,
            copied_from,
            removed_in,
            by: &by.username,
            for_whom: for_whom.map(|u| u.username.as_str()),
            at: format!("{} UTC", crate::db::utc(crate::db::now())),
        };
        let json = serde_json::to_vec_pretty(&about).map_err(|_| ApiError::Internal)?;
        let beside = self.kept.with_file_name(format!("{}.json", self.moment));
        tokio::fs::write(&beside, json).await.map_err(|e| failed("write what an archived path is", &e))?;
        tokio::fs::rename(&self.part, &self.kept).await.map_err(|e| failed("put an archived path in its place", &e))?;
        Ok(self.kept)
    }

    /// The copy is not wanted (the path could not be taken out): nothing of it stays.
    pub async fn drop_it(self) {
        let _ = tokio::fs::remove_dir_all(&self.part).await;
    }
}

fn failed(what: &str, e: &std::io::Error) -> ApiError {
    tracing::error!("Could not {what}: {e}");
    ApiError::Internal
}

/// Copies the files `files` (paths in the repository, under `path`) as the commit `tip` holds them, into a new place
/// for them in the archive (refused when there is no archive). Done with an index of its own beside the copy, never
/// the repository's.
pub async fn copy(state: &AppState, channel: &Channel, repo: &FsPath, tip: &str, files: &[&String]) -> ApiResult<Copy> {
    let Some(archive) = folder(state).await? else {
        return Err(ApiError::BadRequest(
            "There is no archive yet: an admin chooses its folder in the settings (Server, Archive).".into(),
        ));
    };
    let place = archive.join(state.layout.workspace()).join(crate::layout::channel_folder(channel.id));
    tokio::fs::create_dir_all(&place).await.map_err(|e| failed("make a channel's folder in the archive", &e))?;
    let now = crate::db::now();
    let mut moment = crate::backups::stamp(now);
    let mut again = 1;
    while place.join(&moment).exists() || place.join(format!("{moment}.json")).exists() {
        again += 1;
        moment = format!("{}-{again}", crate::backups::stamp(now));
    }
    let part = place.join(format!(".{moment}.part"));
    let kept = place.join(&moment);
    tokio::fs::create_dir_all(&part).await.map_err(|e| failed("make an archived path's folder", &e))?;
    let index = place.join(format!(".{moment}.index"));
    let env = [
        ("GIT_INDEX_FILE".to_owned(), index.to_string_lossy().into_owned()),
        ("GIT_WORK_TREE".to_owned(), part.to_string_lossy().into_owned()),
    ];
    let listed: Vec<u8> = files.iter().flat_map(|f| f.as_bytes().iter().copied().chain([0])).collect();
    let mut ran = state.git.run_with(repo, &["read-tree", tip], None, 64 * 1024, &env).await;
    if ran.as_ref().is_ok_and(|r| r.ok) {
        ran = state.git.run_with(repo, &["checkout-index", "--force", "-z", "--stdin"], Some(listed), 64 * 1024, &env).await;
    }
    let _ = tokio::fs::remove_file(&index).await;
    match ran {
        Ok(ran) if ran.ok => Ok(Copy { part, kept, moment }),
        Ok(ran) => {
            let _ = tokio::fs::remove_dir_all(&part).await;
            tracing::error!("Could not copy into the archive: {}", ran.stderr);
            Err(ApiError::Internal)
        }
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&part).await;
            Err(e)
        }
    }
}

/// What the agent is told when the heads let it archive.
pub const TOLD: &str = "\n\nThe heads let you archive: `archive` takes a file or a folder out of a channel's \
    repository and keeps it in the server's archive, outside the workspace (copied as the channel's main branch holds \
    it, then removed in a commit, and the channel's log says where it is kept), for someone who may change that \
    channel. Archive what is done with but worth keeping (old notes, a folder replaced) when you are asked to, or when \
    the work clearly calls for it; delete only what is not worth keeping, and never archive to get round a rule.";

/// The setting that lets an agent archive (`1`; off until a head turns it on).
fn agent_key(agent: OldId) -> String {
    format!("agent_archiving_{agent}")
}

/// Whether the heads let the agent `agent` archive files and folders (its `archive` tool), for the channels whoever it
/// works for may change.
pub async fn agent_may(state: &AppState, agent: OldId) -> bool {
    setting(&state.db, &agent_key(agent)).await.ok().flatten().is_some_and(|on| on.trim() == "1")
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: OldId) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    crate::agents::agent_by_id(state, id).await
}

/// `GET /api/agents/{id}/archiving`: whether an agent may archive (a head only).
pub async fn view_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<AgentArchiving>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(AgentArchiving { on: agent_may(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/archiving`: a head lets an agent archive, or no longer, from its next call.
pub async fn edit_agent(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<AgentArchiving>,
) -> ApiResult<Json<AgentArchiving>> {
    let agent = agent_for(&state, &me, id).await?;
    set_setting(&state.db, &agent_key(agent.id), form.on.then_some("1")).await?;
    let on = agent_may(&state, agent.id).await;
    tracing::info!("{} {} {} archive", me.username, if on { "lets" } else { "no longer lets" }, agent.username);
    Ok(Json(AgentArchiving { on }))
}
