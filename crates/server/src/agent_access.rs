//! What the admin lets each agent reach beyond its own folders, in the settings (Agents, for each agent): folders of the
//! server (`agent_folders_{agent}`) and its graphics cards (`agent_gpu_{agent}`, off until the admin turns it on). Both
//! are the admin's alone, on the server as in the interface, and apply from the agent's next piece of work.
//!
//! **Server folders.** Each is bound into the agent's container at its own path (its real one, links resolved): read
//! only, or written to, for the admin's requests (and the scheduled wake-ups, which work for the admin), or for those of
//! anyone who may change a channel the admin names. A session is the agent's, whoever writes to it (see
//! `work::session`), so its container cannot tell one request from another: a folder written to is bound so, and the
//! agent is told whose requests it is written for, and writes there only for them (its own rights, as everywhere: see
//! `work`). Nested folders are bound parents first,
//! so a read-only folder may sit inside one written to; Polybius's backups folder shows empty inside them. Never the
//! root, the server's home or a folder holding it, a hidden folder of the home (keys, settings), the workspace's own
//! folder or anything in it or holding it, nor where the agent's container has something of its own (`/workspace`, its
//! home, `/opt/polybius`, `/run/polybius` and the like: see `work::view::reserved`), in it or holding it: refused when
//! the admin adds one, and left out (with a warning in the log) should one become so later. `POLYBIUS_AGENT_MOUNTS`
//! gives the list its first value, once: the first time an agent's folders are read, if none are kept for it, and from
//! then on the settings rule and the variable is ignored.
//!
//! **Graphics cards.** Turned on, the agent's container gets the cards' devices (`/dev/nvidia*` for NVIDIA's cards,
//! `/dev/dri` for those Linux drives itself, `/dev/kfd` for AMD's compute), and, read only, the parts of `/sys` the
//! drivers read to find them (`/sys/bus`, `/sys/class`, `/sys/dev` and `/sys/devices`, as Flatpak gives its apps). The
//! drivers' libraries, their Vulkan and OpenGL files and `nvidia-smi` are in `/usr` and `/etc`, which every container
//! has, read only, and `/proc/driver/nvidia` is in the container's own `/proc`: nothing else changes, and the container
//! is as strict as it is without. The cards are shared with whatever else runs on the server, which the admin decides;
//! a project may keep a lock of its own for them.

use std::{
    ffi::OsString,
    path::{Path as FsPath, PathBuf},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentFolder, AgentFolders, AgentGpu, Channel, ChannelKind, Id, MAX_AGENT_FOLDERS, OldId, User, access::Act};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    layout::Layout,
};

fn folders_key(agent: OldId) -> String {
    format!("agent_folders_{agent}")
}

/// The setting that says `POLYBIUS_AGENT_MOUNTS` has given an agent its first server folders (it is read only once).
const FOLDERS_FROM_ENV: &str = "agent_folders_from_env";

/// A server folder bound into the agent's container, as a piece of work may use it.
pub struct Mount {
    pub path: PathBuf,
    pub writable: bool,
    /// For whose requests it is written to, in words for the agent ("an admin's requests"), when it is.
    pub only_for: Option<String>,
}

/// The server's home, with its links resolved, if it has one.
fn server_home() -> Option<PathBuf> {
    std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok())
}

/// Why the folder `path` (its links resolved) may not be given to an agent, if it may not: `layout` says where the
/// workspace's own folders are, `home` is the server's home (both with their links resolved), and `reserved` where the
/// agent's container has something of its own (see `work::view::reserved`).
fn refusal(path: &FsPath, layout: &Layout, home: Option<&FsPath>, reserved: &[PathBuf]) -> Option<&'static str> {
    let hidden = home
        .and_then(|h| path.strip_prefix(h).ok())
        .and_then(|rest| rest.components().next())
        .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.'));
    if !path.is_dir() {
        Some("is not a folder")
    } else if path.parent().is_none() {
        Some("is the server's root")
    } else if layout.overlaps(path) {
        Some("is the workspace's own folder, holds it or lies in it")
    } else if reserved.iter().any(|own| path.starts_with(own) || own.starts_with(path)) {
        Some("is where the agent's container keeps something of its own (its workspace, its home), holds it or lies in it")
    } else if home.is_some_and(|h| h.starts_with(path)) {
        Some("is the server's home, or holds it")
    } else if hidden {
        Some("is a hidden folder of the server's home, where its keys and settings are")
    } else {
        None
    }
}

/// A folder named for an agent, with its links resolved, if it may be given to it: else why not, in words (`reserved`:
/// where its container has something of its own).
fn checked(raw: &str, layout: &Layout, home: Option<&FsPath>, reserved: &[PathBuf]) -> Result<PathBuf, String> {
    if !raw.starts_with('/') {
        return Err(format!("{raw} is not a full path (it starts with /)."));
    }
    let path = std::fs::canonicalize(raw).map_err(|_| format!("{raw} is not on the server."))?;
    match refusal(&path, layout, home, reserved) {
        Some(why) => Err(format!("{raw} {why}, so no agent may be given it.")),
        None => Ok(path),
    }
}

/// A folder's path as it is kept: trimmed, without the slashes at its end.
fn kept_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let bare = trimmed.trim_end_matches('/');
    if bare.is_empty() { trimmed.to_owned() } else { bare.to_owned() }
}

/// The folders the admin lists for an agent, as they are kept, if they may be: each a full path to a folder of the
/// server that may be given to an agent, listed once, written to for a channel only when that channel exists (`data`:
/// the workspace's folder and `home` the server's home, links resolved; `channels`: the workspace's channels;
/// `reserved`: where the agent's container has something of its own).
fn cleaned(
    folders: Vec<AgentFolder>,
    already: &[AgentFolder],
    channels: &[Channel],
    layout: &Layout,
    home: Option<&FsPath>,
    reserved: &[PathBuf],
) -> Result<Vec<AgentFolder>, String> {
    if folders.len() > MAX_AGENT_FOLDERS {
        return Err(format!("An agent reaches {MAX_AGENT_FOLDERS} server folders at most."));
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut kept = Vec::new();
    for folder in folders {
        let path = kept_path(&folder.path);
        let real = match checked(&path, layout, home, reserved) {
            Ok(real) => real,
            // A folder given before that may no longer be given (it moved, went, or now leads into the workspace) is
            // let go rather than refusing the whole list: the admin saving it may be removing it, or another.
            Err(why) if already.iter().any(|f| kept_path(&f.path) == path) => {
                tracing::warn!("{why} It was given before, and is no longer");
                continue;
            }
            Err(why) => return Err(why),
        };
        if seen.contains(&real) {
            return Err(format!("{path} is listed twice."));
        }
        seen.push(real);
        let channel = match folder.channel.filter(|_| folder.writable) {
            Some(id) if !channels.iter().any(|c| c.id == id && c.kind == ChannelKind::Channel) => {
                return Err("A folder is written to for a channel that does not exist.".into());
            }
            channel => channel,
        };
        kept.push(AgentFolder { path, writable: folder.writable, channel });
    }
    Ok(kept)
}

/// The folders `POLYBIUS_AGENT_MOUNTS` lists (`spec`): entries separated by commas, each `PATH` (read only), `PATH:rw`
/// (written to for the admin's requests) or `PATH:rw:CHANNEL` (written to when the person asking may change the channel
/// of that slug, read only if there is none). Those that may not be given to an agent are left out, with a warning.
fn from_env(
    spec: &str,
    channels: &[Channel],
    layout: &Layout,
    home: Option<&FsPath>,
    reserved: &[PathBuf],
) -> Vec<AgentFolder> {
    let mut found: Vec<AgentFolder> = Vec::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let mut parts = entry.splitn(3, ':');
        let path = kept_path(parts.next().unwrap_or_default());
        let mut writable = parts.next() == Some("rw");
        let channel = match parts.next().map(|name| name.trim().trim_start_matches('#')) {
            Some(name) if writable => match channels.iter().find(|c| c.kind == ChannelKind::Channel && c.name == name) {
                Some(channel) => Some(channel.id),
                None => {
                    tracing::warn!("POLYBIUS_AGENT_MOUNTS names #{name}, which is not a channel: {path} is read only");
                    writable = false;
                    None
                }
            },
            _ => None,
        };
        match checked(&path, layout, home, reserved) {
            Ok(_) if found.iter().any(|f| f.path == path) => {}
            Ok(_) => found.push(AgentFolder { path, writable, channel }),
            Err(why) => tracing::warn!("POLYBIUS_AGENT_MOUNTS: {why} It is left out."),
        }
    }
    found
}

async fn store_folders(state: &AppState, agent: OldId, folders: &[AgentFolder]) -> ApiResult<()> {
    let json = serde_json::to_string(folders).map_err(|_| ApiError::Internal)?;
    crate::db::set_setting(&state.db, &folders_key(agent), Some(&json)).await
}

/// The server folders the admin lets the agent `agent` reach. The first time any agent's are read with none kept for
/// it, `spec` (`POLYBIUS_AGENT_MOUNTS`) gives them their first value; any other agent starts with none.
async fn folders_with(state: &AppState, agent: OldId, spec: Option<&str>) -> ApiResult<Vec<AgentFolder>> {
    if let Some(json) = crate::db::setting(&state.db, &folders_key(agent)).await? {
        return Ok(serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("The server folders kept for agent {agent} cannot be read ({e}): it reaches none");
            Vec::new()
        }));
    }
    let first = crate::db::setting(&state.db, FOLDERS_FROM_ENV).await?.is_none();
    let folders = match spec.filter(|_| first) {
        Some(spec) => {
            let layout = state.layout.resolved().unwrap_or_else(|_| state.layout.clone());
            let channels = crate::chat::all_channels(&state.db).await?;
            let username = crate::auth::user_by_id(&state.db, agent).await?.map(|u| u.username).unwrap_or_default();
            let reserved = crate::work::view::reserved(&layout, &username);
            let folders = from_env(spec, &channels, &layout, server_home().as_deref(), &reserved);
            tracing::info!(
                "Agent {agent}'s server folders start from POLYBIUS_AGENT_MOUNTS ({} of them); the settings set them from \
                 now on, and the variable is ignored",
                folders.len()
            );
            folders
        }
        None => Vec::new(),
    };
    store_folders(state, agent, &folders).await?;
    crate::db::set_setting(&state.db, FOLDERS_FROM_ENV, Some("1")).await?;
    Ok(folders)
}

/// The server folders the admin lets the agent `agent` reach (see `folders_with`).
pub async fn folders(state: &AppState, agent: OldId) -> Vec<AgentFolder> {
    let spec = std::env::var("POLYBIUS_AGENT_MOUNTS").ok();
    folders_with(state, agent, spec.as_deref()).await.unwrap_or_else(|e| {
        tracing::warn!("The server folders of agent {agent} could not be read: {e}");
        Vec::new()
    })
}

/// The server folders bound into the agent's container, from those the admins let it reach (`folders`), parents first:
/// each with its links resolved, written to when the admins let it write there, for their own requests or for those of
/// the people of a channel of `channels` (read only once that channel is gone), and saying for whose. Those that may
/// not be given to an agent (any more) are left out, with a warning. `layout` says where the workspace's own folders
/// are; `agent` is the agent's username.
pub fn mounts(layout: &Layout, agent: &str, channels: &[Channel], folders: &[AgentFolder]) -> Vec<Mount> {
    let layout = layout.resolved().unwrap_or_else(|_| layout.clone());
    let home = server_home();
    let reserved = crate::work::view::reserved(&layout, agent);
    let mut found: Vec<Mount> = Vec::new();
    for folder in folders {
        let path = match checked(&folder.path, &layout, home.as_deref(), &reserved) {
            Ok(path) => path,
            Err(why) => {
                tracing::warn!("An agent's server folder is left out: {why}");
                continue;
            }
        };
        let only_for = match (folder.writable, folder.channel) {
            (false, _) => None,
            (true, None) => Some("an admin's requests".to_owned()),
            (true, Some(id)) => channels
                .iter()
                .find(|c| c.id == id && c.kind == ChannelKind::Channel)
                .map(|c| format!("the requests of someone who may change #{}", c.name)),
        };
        if !found.iter().any(|m| m.path == path) {
            found.push(Mount { path, writable: only_for.is_some(), only_for });
        }
    }
    found.sort_by_key(|m| m.path.components().count());
    found
}

/// Takes a deleted channel out of the agents' server folders: a folder written to for its people becomes read only (its
/// number may come again, for another channel).
pub async fn forget_channel(state: &AppState, channel: Id) {
    let keys: Vec<String> = {
        let conn = state.db.conn().await;
        let Ok(mut rows) = conn.query("SELECT key FROM settings WHERE key LIKE 'agent_folders_%'", ()).await else {
            return;
        };
        let mut keys = Vec::new();
        while let Ok(Some(row)) = rows.next().await {
            if let Ok(key) = row.get::<String>(0) {
                keys.push(key);
            }
        }
        keys
    };
    for key in keys {
        let Some(agent) = key.strip_prefix("agent_folders_").and_then(|a| a.parse::<OldId>().ok()) else { continue };
        let mut folders = folders_with(state, agent, None).await.unwrap_or_default();
        if !folders.iter().any(|f| f.channel == Some(channel)) {
            continue;
        }
        for folder in folders.iter_mut().filter(|f| f.channel == Some(channel)) {
            folder.writable = false;
            folder.channel = None;
        }
        if let Err(e) = store_folders(state, agent, &folders).await {
            tracing::error!("Could not take the deleted channel {channel} out of agent {agent}'s server folders: {e:?}");
        }
    }
}

/// `GET /api/agents/{id}/folders`: the server folders an agent reaches (the admin only).
pub async fn view_folders(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<AgentFolders>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(AgentFolders { folders: folders(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/folders`: the admin sets the server folders an agent reaches, from its next piece of work.
/// Refused whole if a folder newly listed may not be given to an agent; one given before that may no longer be is let go.
pub async fn edit_folders(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<AgentFolders>,
) -> ApiResult<Json<AgentFolders>> {
    let agent = agent_for(&state, &me, id).await?;
    let layout = state.layout.resolved().unwrap_or_else(|_| state.layout.clone());
    let channels = crate::chat::all_channels(&state.db).await?;
    let reserved = crate::work::view::reserved(&layout, &agent.username);
    // (Read first, so the variable never gives a first value over what the admin sets.)
    let already = folders_with(&state, agent.id, None).await?;
    let folders = cleaned(form.folders, &already, &channels, &layout, server_home().as_deref(), &reserved)
        .map_err(|e| ApiError::BadRequest(e.into()))?;
    store_folders(&state, agent.id, &folders).await?;
    tracing::info!("{} set the server folders {} reaches ({} of them)", me.username, agent.username, folders.len());
    Ok(Json(AgentFolders { folders }))
}

fn gpu_key(agent: OldId) -> String {
    format!("agent_gpu_{agent}")
}

/// Whether the admin lets the agent `agent` use the server's graphics cards.
pub async fn gpu_on(state: &AppState, agent: OldId) -> bool {
    crate::db::setting(&state.db, &gpu_key(agent)).await.ok().flatten().is_some_and(|on| on.trim() == "1")
}

/// The devices of the graphics cards in the folder `dev` (the server's `/dev`), by name: NVIDIA's (`nvidia0`,
/// `nvidiactl`, `nvidia-uvm`, `nvidia-modeset`, the folder `nvidia-caps`…), `dri` (the cards Linux drives itself, and
/// their render nodes) and `kfd` (AMD's compute).
fn gpu_devices(dev: &FsPath) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(dev)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("nvidia") || name == "dri" || name == "kfd")
        .collect();
    found.sort();
    found
}

/// The parts of `/sys` the drivers read to find the cards, given read only.
const GPU_SYS: [&str; 4] = ["bus", "class", "dev", "devices"];

/// What gives a container the graphics cards (after its own `/dev` is made): each card's device bound with its device
/// access, from the server's `dev` (`/dev`) to its place in the container's, and the parts of the server's `sys`
/// (`/sys`) the drivers read, read only. Nothing when the server has no card.
pub fn gpu_args(dev: &FsPath, sys: &FsPath) -> Vec<OsString> {
    let devices = gpu_devices(dev);
    if devices.is_empty() {
        return Vec::new();
    }
    let mut args: Vec<OsString> = Vec::new();
    for name in devices {
        args.extend(["--dev-bind".into(), dev.join(&name).into_os_string(), FsPath::new("/dev").join(&name).into_os_string()]);
    }
    for part in GPU_SYS {
        let from = sys.join(part);
        if from.is_dir() {
            args.extend(["--ro-bind".into(), from.into_os_string(), FsPath::new("/sys").join(part).into_os_string()]);
        }
    }
    args
}

/// Whether the server has a graphics card a container could be given.
fn gpu_found() -> bool {
    !gpu_devices(FsPath::new("/dev")).is_empty()
}

/// The agent `id`, for an admin: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: OldId) -> ApiResult<User> {
    crate::access::require_of(&state.db, me, Act::GiveAgentServerAccess).await?;
    // (Not one a head removed.)
    crate::agents::agent_by_id(state, id).await
}

/// `GET /api/agents/{id}/gpu`: whether an agent may use the server's graphics cards, and whether it has any (the admin
/// only).
pub async fn view_gpu(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<AgentGpu>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(AgentGpu { on: gpu_on(&state, agent.id).await, found: gpu_found() }))
}

/// `PUT /api/agents/{id}/gpu`: the admin lets an agent use the server's graphics cards, or takes it back, from its next
/// piece of work.
pub async fn edit_gpu(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<AgentGpu>,
) -> ApiResult<Json<AgentGpu>> {
    let agent = agent_for(&state, &me, id).await?;
    crate::db::set_setting(&state.db, &gpu_key(agent.id), form.on.then_some("1")).await?;
    let on = gpu_on(&state, agent.id).await;
    tracing::info!("{} {} {} the graphics cards", me.username, if on { "lets" } else { "keeps" }, agent.username);
    Ok(Json(AgentGpu { on, found: gpu_found() }))
}

/// The devices a container is given for the graphics cards, as paths in it (for the agent's instructions).
fn gpu_shown(args: &[OsString]) -> Vec<PathBuf> {
    args.chunks(3)
        .filter(|a| a.first().is_some_and(|f| f == "--dev-bind"))
        .filter_map(|a| a.get(2))
        .map(PathBuf::from)
        .collect()
}

/// What the agent is told when the admin lets it use the graphics cards (`args`: what gives them to its container,
/// see `gpu_args`; `instructions`: the name of the workspace's instructions).
pub fn gpu_told(args: &[OsString], instructions: &str) -> String {
    let devices: Vec<String> = gpu_shown(args).iter().map(|d| d.display().to_string()).collect();
    if devices.is_empty() {
        return "\n\nThe workspace's admin lets you use the server's graphics cards, but the server has none that could be \
                given to you."
            .to_owned();
    }
    format!(
        "\n\nThe server's graphics cards are yours to use, as the workspace's admin set it: {} in your container, where \
         CUDA, Vulkan and wgpu programs run on them (`nvidia-smi` shows NVIDIA's, and what runs on them). They are shared \
         with whatever else runs on the server: use them only as the workspace's {instructions} lets you, and follow any \
         lock a project keeps for them.",
        devices.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    #[test]
    fn the_cards_devices_and_what_drivers_read_are_given() {
        let root = std::env::temp_dir().join(format!("polybius-gpu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dev, sys) = (root.join("dev"), root.join("sys"));
        // A server with no card: nothing is given.
        for name in ["null", "tty0", "shm"] {
            std::fs::create_dir_all(dev.join(name)).unwrap();
        }
        std::fs::create_dir_all(sys.join("bus")).unwrap();
        assert!(gpu_args(&dev, &sys).is_empty());
        // NVIDIA's devices (files and the caps folder), the cards Linux drives, AMD's compute; not the rest of /dev.
        for name in ["nvidia0", "nvidiactl", "nvidia-uvm", "nvidia-uvm-tools", "nvidia-modeset"] {
            std::fs::write(dev.join(name), b"").unwrap();
        }
        for name in ["nvidia-caps", "dri", "kfd"] {
            std::fs::create_dir_all(dev.join(name)).unwrap();
        }
        for part in ["class", "devices", "dev"] {
            std::fs::create_dir_all(sys.join(part)).unwrap();
        }
        std::fs::create_dir_all(sys.join("kernel")).unwrap();
        let args = gpu_args(&dev, &sys);
        let text: Vec<String> = args.iter().map(|a| a.to_string_lossy().replace(&*root.to_string_lossy(), "")).collect();
        let expected = [
            "--dev-bind /dev/dri /dev/dri",
            "--dev-bind /dev/kfd /dev/kfd",
            "--dev-bind /dev/nvidia-caps /dev/nvidia-caps",
            "--dev-bind /dev/nvidia-modeset /dev/nvidia-modeset",
            "--dev-bind /dev/nvidia-uvm /dev/nvidia-uvm",
            "--dev-bind /dev/nvidia-uvm-tools /dev/nvidia-uvm-tools",
            "--dev-bind /dev/nvidia0 /dev/nvidia0",
            "--dev-bind /dev/nvidiactl /dev/nvidiactl",
            "--ro-bind /sys/bus /sys/bus",
            "--ro-bind /sys/class /sys/class",
            "--ro-bind /sys/dev /sys/dev",
            "--ro-bind /sys/devices /sys/devices",
        ];
        assert_eq!(text.chunks(3).map(|a| a.join(" ")).collect::<Vec<_>>(), expected);
        // (The sources are the server's own, the places the container's.)
        assert_eq!(args[1], dev.join("dri").into_os_string());
        assert_eq!(args[2], OsString::from("/dev/dri"));
        assert_eq!(gpu_shown(&args).len(), 8);
        assert_eq!(gpu_shown(&args)[6], PathBuf::from("/dev/nvidia0"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Folders of a server of their own: a home with a hidden folder, the workspace's folder, and folders to give.
    fn server(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("polybius-folders-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["home/.ssh", "home/projects", "workspace/agent", "srv/runs/models", "srv/tools"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("srv/notes.txt"), b"").unwrap();
        std::os::unix::fs::symlink(root.join("srv/runs"), root.join("srv/latest")).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    fn folder(path: &FsPath, writable: bool, channel: Option<Id>) -> AgentFolder {
        AgentFolder { path: path.display().to_string(), writable, channel }
    }

    #[test]
    fn some_folders_are_never_given() {
        let root = server("refused");
        let (data, home) = (Layout::within(root.join("workspace")), root.join("home"));
        let reserved = [root.join("srv/runs/models")];
        let check = |path: &FsPath| checked(&path.display().to_string(), &data, Some(&home), &[]);
        assert_eq!(check(&root.join("srv/runs")), Ok(root.join("srv/runs")));
        assert_eq!(check(&root.join("home/projects")), Ok(root.join("home/projects")));
        // (A link is followed to where it leads, which is what is bound.)
        assert_eq!(check(&root.join("srv/latest")), Ok(root.join("srv/runs")));
        for refused in [
            PathBuf::from("/"),
            root.join("home"),
            root.clone(),
            root.join("home/.ssh"),
            root.join("workspace"),
            root.join("workspace/agent"),
            root.join("srv/notes.txt"),
            root.join("srv/gone"),
        ] {
            assert!(check(&refused).is_err(), "{} is refused", refused.display());
        }
        assert!(checked("srv/runs", &data, Some(&home), &[]).is_err(), "a path that is not full");
        // Nor where the agent's container has something of its own, in it or holding it.
        std::fs::create_dir_all(root.join("srv/runs/models")).unwrap();
        let mine = |path: &FsPath| checked(&path.display().to_string(), &data, Some(&home), &reserved);
        assert!(mine(&root.join("srv/runs")).unwrap_err().contains("something of its own"));
        assert!(mine(&root.join("srv/runs/models")).is_err());
        assert_eq!(mine(&root.join("home/projects")), Ok(root.join("home/projects")));
        let own = crate::work::view::reserved(&data, "claude");
        for held in ["/run", "/opt"].map(FsPath::new).into_iter().filter(|p| p.is_dir()) {
            let refused = checked(&held.display().to_string(), &data, Some(&home), &own).unwrap_err();
            assert!(refused.contains("something of its own"), "{refused}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_admin_lists_the_folders_and_each_request_gets_its_rights() {
        let (state, data, users) = crate::agent_tools::tests::workspace("folders").await;
        let (admin, bo, agent) = (&users[0], &users[1], &users[3]);
        let root = server("rights");
        let home = root.join("home");
        let channels = crate::chat::all_channels(&state.db).await.unwrap();
        let id_of = |name: &str| channels.iter().find(|c| c.name == name).map(|c| c.id).unwrap();
        let (general, design) = (id_of("general"), id_of("design"));
        // What the admin sets is kept as given (trimmed), and checked whole.
        let given = vec![
            folder(&root.join("srv/runs/models"), false, None),
            AgentFolder { path: format!("{}/", root.join("srv/runs").display()), writable: true, channel: Some(general) },
            folder(&root.join("srv/tools"), true, None),
            folder(&root.join("home/projects"), false, Some(design)),
        ];
        let kept = cleaned(given.clone(), &[], &channels, &state.layout, Some(&home), &[]).unwrap();
        assert_eq!(kept[1].path, root.join("srv/runs").display().to_string());
        assert_eq!(kept[3].channel, None, "read only, it needs no channel");
        let twice = vec![folder(&root.join("srv/runs"), false, None), folder(&root.join("srv/latest"), true, None)];
        assert!(cleaned(twice, &[], &channels, &state.layout, Some(&home), &[]).unwrap_err().contains("twice"));
        let nowhere = vec![folder(&root.join("srv/runs"), true, Some(c(4)))];
        assert!(cleaned(nowhere, &[], &channels, &state.layout, Some(&home), &[]).is_err(), "a direct conversation is no channel");
        assert!(cleaned(vec![folder(&data, false, None)], &[], &channels, &state.layout, Some(&home), &[]).is_err());
        // A folder given before that may no longer be given (here the workspace's own, as a folder that moved into it
        // would be) is let go when the list is saved again, not refused with the rest; a new one is still refused.
        let before = vec![folder(&data, false, None), folder(&root.join("srv/tools"), true, None)];
        let again = cleaned(before.clone(), &before, &channels, &state.layout, Some(&home), &[]).unwrap();
        assert_eq!(again.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), vec![root.join("srv/tools").display().to_string()]);
        let gone = vec![folder(&root.join("srv/nowhere-now"), false, None)];
        assert!(cleaned(gone.clone(), &gone, &channels, &state.layout, Some(&home), &[]).unwrap().is_empty());
        assert!(cleaned(gone, &[], &channels, &state.layout, Some(&home), &[]).is_err());
        let many = vec![folder(&root.join("srv/runs"), false, None); MAX_AGENT_FOLDERS + 1];
        assert!(cleaned(many, &[], &channels, &state.layout, Some(&home), &[]).is_err());
        // What the container gets, whoever asks (its session is everyone's): written to where the admin lets it, each
        // saying for whose requests (the admins', #general's people's), read only elsewhere. Parents first, whatever
        // the order they were listed in.
        let rights = || -> Vec<(PathBuf, bool, Option<String>)> {
            mounts(&state.layout, &agent.username, &channels, &kept)
                .into_iter()
                .map(|m| (m.path, m.writable, m.only_for))
                .collect()
        };
        let (runs, models, tools, projects) =
            (root.join("srv/runs"), root.join("srv/runs/models"), root.join("srv/tools"), root.join("home/projects"));
        let (deep, flat) = (models.components().count(), runs.components().count());
        assert!(deep > flat);
        assert_eq!(
            rights(),
            [
                (runs.clone(), true, Some("the requests of someone who may change #general".to_owned())),
                (tools.clone(), true, Some("an admin's requests".to_owned())),
                (projects.clone(), false, None),
                (models.clone(), false, None)
            ]
        );
        // A folder that can no longer be given is left out at its use.
        std::fs::remove_dir_all(root.join("srv/runs")).unwrap();
        assert_eq!(rights().len(), 2);
        // Through the settings: the admin only.
        let get = |who: &User| view_folders(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        let set = |who: &User, folders: Vec<AgentFolder>| {
            edit_folders(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(AgentFolders { folders }))
        };
        let tools_rw = vec![folder(&root.join("srv/tools"), true, Some(general))];
        assert!(matches!(get(bo).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(bo, tools_rw.clone()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(agent, tools_rw.clone()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(admin, vec![folder(FsPath::new("/"), false, None)]).await, Err(ApiError::BadRequest(_))));
        assert_eq!(set(admin, tools_rw.clone()).await.unwrap().0.folders, tools_rw);
        assert_eq!(get(admin).await.unwrap().0.folders, tools_rw);
        // A channel deleted: its folders are read only from then on.
        forget_channel(&state, general).await;
        assert_eq!(folders(&state, agent.id).await, [folder(&root.join("srv/tools"), false, None)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_variable_gives_the_first_folders_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("folders-env").await;
        let agent = &users[3];
        let root = server("env");
        let (runs, tools) = (root.join("srv/runs").display().to_string(), root.join("srv/tools").display().to_string());
        let channels = crate::chat::all_channels(&state.db).await.unwrap();
        let canonical = Layout::within(std::fs::canonicalize(&data).unwrap());
        let home = root.join("home");
        // Read only, written for the admin, written for a channel by its slug (read only when there is none); what may
        // not be given is left out.
        let spec = format!(
            "{runs}:rw:general, {tools}:rw ,{}, {}:rw:nowhere, {}, {runs}",
            root.join("srv/runs/models").display(),
            root.join("home/projects").display(),
            home.join(".ssh").display()
        );
        let found = from_env(&spec, &channels, &canonical, Some(&home), &[]);
        let expected = vec![
            AgentFolder {
                path: runs.clone(),
                writable: true,
                channel: channels.iter().find(|c| c.name == "general").map(|c| c.id),
            },
            AgentFolder { path: tools.clone(), writable: true, channel: None },
            folder(&root.join("srv/runs/models"), false, None),
            folder(&root.join("home/projects"), false, None),
        ];
        assert_eq!(found, expected);
        // The first agent read takes them, once; from then on the settings rule.
        let spec = format!("{tools}:rw");
        assert_eq!(folders_with(&state, agent.id, Some(&spec)).await.unwrap().len(), 1);
        assert_eq!(folders_with(&state, agent.id, Some(&format!("{runs},{tools}"))).await.unwrap().len(), 1);
        assert!(folders_with(&state, 99, Some(&spec)).await.unwrap().is_empty(), "another agent starts with none");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn only_the_admin_lets_an_agent_use_the_cards() {
        let (state, root, users) = crate::agent_tools::tests::workspace("gpu").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User, id: OldId| view_gpu(State(state.clone()), CurrentUser(who.clone()), Path(id));
        let set = |who: &User, on: bool| {
            edit_gpu(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(AgentGpu { on, found: false }))
        };
        // Off until the admin says so.
        assert!(!get(admin, agent.id).await.unwrap().0.on);
        assert!(matches!(get(member, agent.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(get(admin, member.id).await, Err(ApiError::NotFound(_))));
        assert!(matches!(set(member, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(agent, true).await, Err(ApiError::Forbidden(_))));
        assert!(!gpu_on(&state, agent.id).await);
        assert!(set(admin, true).await.unwrap().0.on);
        assert!(gpu_on(&state, agent.id).await);
        assert!(!set(admin, false).await.unwrap().0.on);
        assert_eq!(crate::db::setting(&state.db, &gpu_key(agent.id)).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }
}
