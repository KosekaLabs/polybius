//! What the admin lets each agent reach beyond its own folders, in the settings (Agents, for each agent): the server's
//! graphics cards (`agent_gpu_{agent}`, off until the admin turns it on). It is the admin's alone, on the server as in
//! the interface, and applies from the agent's next piece of work.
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
use polybius_protocol::{AgentGpu, Id, User};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

fn gpu_key(agent: Id) -> String {
    format!("agent_gpu_{agent}")
}

/// Whether the admin lets the agent `agent` use the server's graphics cards.
pub async fn gpu_on(state: &AppState, agent: Id) -> bool {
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

/// The agent `id`, for the admin: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id, what: &str) -> ApiResult<User> {
    if !me.is_admin || me.is_agent {
        return Err(ApiError::Forbidden(format!("Only the admin {what}.")));
    }
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/gpu`: whether an agent may use the server's graphics cards, and whether it has any (the admin
/// only).
pub async fn view_gpu(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentGpu>> {
    let agent = agent_for(&state, &me, id, "sees whether an agent may use the graphics cards").await?;
    Ok(Json(AgentGpu { on: gpu_on(&state, agent.id).await, found: gpu_found() }))
}

/// `PUT /api/agents/{id}/gpu`: the admin lets an agent use the server's graphics cards, or takes it back, from its next
/// piece of work.
pub async fn edit_gpu(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<AgentGpu>,
) -> ApiResult<Json<AgentGpu>> {
    let agent = agent_for(&state, &me, id, "lets an agent use the graphics cards").await?;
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

    #[tokio::test]
    async fn only_the_admin_lets_an_agent_use_the_cards() {
        let (state, root, users) = crate::agent_tools::tests::workspace("gpu").await;
        let (admin, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User, id: Id| view_gpu(State(state.clone()), CurrentUser(who.clone()), Path(id));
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
