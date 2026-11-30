//! What an agent runs apart from its turns, for the heads (Settings → Agents, "What runs"): its commands in the
//! background of its sessions (as its harness lists them, see `subagents::tasks_in`) and its jobs (`agent_jobs`), each
//! with what it is for, where and since when; and a head's Stop for one of them. A job stops as the agent's own `jobs`
//! stops it, through its keeper. A command is stopped where it runs: its processes are found on the server by the
//! output they write (Claude Code points each background command's output at `…/<session>/tasks/<task>.output`), and
//! ended with their descendants, gently first. Either way the agent is told who stopped what, into its session there.

use std::{
    collections::{HashMap, HashSet},
    path::Path as FsPath,
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{Id, Running, RunningKind, StopRunning, User};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// How long a command's processes have to end once asked, before they are killed.
const GRACE: Duration = Duration::from_secs(3);

/// The agent `id`, for a head who may stop agents' work: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::StopAgentWork)?;
    crate::agents::agent_by_id(state, id).await
}

/// What `agent` runs now, oldest first, each with its conversation named.
async fn running_of(state: &AppState, agent: Id) -> Vec<Running> {
    // (Its session's commands, shown where it works now.)
    let at = crate::resident::focus(agent).map_or((0, None), |focus| focus.place);
    let commands = crate::subagents::tasks_of(agent).into_iter().filter(|(task, _)| task.kind != "local_agent").map(
        |(task, since)| Running {
            kind: RunningKind::Command,
            what: if task.description.is_empty() { task.id.clone() } else { task.description },
            id: task.id,
            channel_id: at.0,
            thread: at.1,
            place: String::new(),
            since,
        },
    );
    let jobs = crate::agent_jobs::running_jobs(agent).into_iter().map(|(id, what, place, since)| Running {
        kind: RunningKind::Job,
        id: id.to_string(),
        what,
        channel_id: place.0,
        thread: place.1,
        place: String::new(),
        since,
    });
    // (And those that went on through a rollover before sessions stopped rolling over, drained: see `drain`.)
    let agent_state = crate::agents::state_for(state, agent).await;
    let drains = agent_state.layout.agent_tmp().join(crate::drain::FOLDER);
    let drained = crate::drain::still_running(&drains, crate::db::now()).into_iter().map(|(noted, id, what)| Running {
        kind: RunningKind::Command,
        what: if what.is_empty() { id.clone() } else { what },
        id,
        channel_id: noted.channel,
        thread: noted.thread,
        place: String::new(),
        since: noted.since,
    });
    let mut all: Vec<Running> = commands.chain(drained).chain(jobs).collect();
    all.sort_by_key(|r| r.since);
    for running in &mut all {
        if let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, running.channel_id).await {
            running.place = crate::agent_tools::place_name(state, &channel, agent).await.unwrap_or_default();
        }
    }
    all
}

/// `GET /api/agents/{id}/running`: what the agent runs apart from its turns (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<Vec<Running>>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(running_of(&state, agent.id).await))
}

/// `POST /api/agents/{id}/running/stop`: a head stops one of the agent's commands or jobs; the agent is told so where it
/// runs. Answers what runs now.
pub async fn stop(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<StopRunning>,
) -> ApiResult<Json<Vec<Running>>> {
    let agent = agent_for(&state, &me, id).await?;
    let place = (form.channel_id, form.thread);
    match form.kind {
        RunningKind::Job => {
            let number = form.id.parse::<i64>().map_err(|_| ApiError::NotFound("It no longer runs.".into()))?;
            if !crate::agent_jobs::stop_job(agent.id, number, &me.display_name).await {
                return Err(ApiError::NotFound("It no longer runs.".into()));
            }
            tracing::info!("{} stopped job {number} of {}", me.username, agent.username);
        }
        RunningKind::Command => {
            let live = crate::subagents::tasks_of(agent.id)
                .into_iter()
                .map(|(task, _)| task)
                .find(|task| task.id == form.id && task.kind != "local_agent");
            // (Or one that went on through a rollover, drained: its session is the one before, its task id its own.)
            let drains = crate::agents::state_for(&state, agent.id).await.layout.agent_tmp().join(crate::drain::FOLDER);
            let drained = || {
                crate::drain::still_running(&drains, crate::db::now())
                    .into_iter()
                    .find(|(noted, id, _)| *id == form.id && (noted.channel, noted.thread) == place)
                    .map(|(_, id, description)| crate::harness::BackgroundTask { id, kind: "local_bash".into(), description })
            };
            let (task, session) = match live {
                Some(task) => (task, crate::jobs::session(&state.db, place, agent.id).await.map(|s| s.id)),
                None => (drained().ok_or_else(|| ApiError::NotFound("It no longer runs.".into()))?, None),
            };
            let processes = processes_of(FsPath::new("/proc"), session.as_deref(), &task.id);
            if processes.is_empty() {
                return Err(ApiError::NotFound("Its processes could not be found: it may have just ended.".into()));
            }
            end(processes);
            let what = if task.description.is_empty() { "a command".to_owned() } else { format!("\"{}\"", task.description) };
            let text = format!(
                "{} stopped your command running in the background, {what} ({}), from the settings. Its end comes as \
                 usual.",
                me.display_name, task.id
            );
            crate::work::note_for(&state, place, agent.id, me.id, &text).await;
            tracing::info!("{} stopped the background command {} of {}", me.username, task.id, agent.username);
        }
    }
    Ok(Json(running_of(&state, agent.id).await))
}

/// The processes (under `proc`) that write the output of the command `task` of the harness session `session` (any
/// session's, when it is not known), with all their descendants.
fn processes_of(proc: &FsPath, session: Option<&str>, task: &str) -> Vec<i32> {
    if task.is_empty() || !task.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Vec::new();
    }
    let ending = match session {
        Some(session) => format!("/{session}/tasks/{task}.output"),
        None => format!("/tasks/{task}.output"),
    };
    let mut parents: HashMap<i32, i32> = HashMap::new();
    let mut writers: HashSet<i32> = HashSet::new();
    let Ok(entries) = std::fs::read_dir(proc) else { return Vec::new() };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if let Some(parent) = std::fs::read_to_string(entry.path().join("stat")).ok().as_deref().and_then(parent_in) {
            parents.insert(pid, parent);
        }
        let writes = std::fs::read_link(entry.path().join("fd/1")).is_ok_and(|out| out.to_string_lossy().ends_with(&ending));
        if writes {
            writers.insert(pid);
        }
    }
    // Their descendants too (what a build starts writes elsewhere, or nowhere).
    let mut found: HashSet<i32> = writers;
    loop {
        let more: Vec<i32> = parents
            .iter()
            .filter(|(pid, parent)| found.contains(parent) && !found.contains(pid))
            .map(|(pid, _)| *pid)
            .collect();
        if more.is_empty() {
            break;
        }
        found.extend(more);
    }
    let mut found: Vec<i32> = found.into_iter().collect();
    found.sort_unstable();
    found
}

/// A process's parent, from its `stat` (`pid (name) state ppid …`; the name may hold spaces and brackets).
fn parent_in(stat: &str) -> Option<i32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// Asks `processes` to end, then kills those still there after `GRACE`.
fn end(processes: Vec<i32>) {
    for pid in &processes {
        // SAFETY: a signal to a process of the server's own user, found just now.
        unsafe { libc::kill(*pid, libc::SIGTERM) };
    }
    tokio::spawn(async move {
        tokio::time::sleep(GRACE).await;
        for pid in processes {
            if FsPath::new(&format!("/proc/{pid}")).exists() {
                // SAFETY: as above.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_s_processes_are_found_by_its_output_with_their_descendants() {
        let root = std::env::temp_dir().join(format!("polybius-running-{}", std::process::id()));
        let fake = |pid: i32, parent: i32, out: &str| {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            std::fs::write(dir.join("stat"), format!("{pid} (b a) sh) S {parent} {pid} 0")).unwrap();
            std::os::unix::fs::symlink(out, dir.join("fd/1")).unwrap();
        };
        fake(10, 1, "/tmp/claude-1/-w/s-1/tasks/bx1.output");
        fake(11, 10, "/tmp/claude-1/-w/s-1/tasks/bx1.output");
        fake(12, 11, "/dev/null");
        fake(13, 12, "pipe:[1]");
        fake(20, 1, "/tmp/claude-1/-w/s-2/tasks/bx1.output");
        fake(21, 1, "/tmp/claude-1/-w/s-1/tasks/by2.output");
        assert_eq!(processes_of(&root, Some("s-1"), "bx1"), vec![10, 11, 12, 13]);
        assert_eq!(processes_of(&root, None, "bx1"), vec![10, 11, 12, 13, 20]);
        assert_eq!(processes_of(&root, Some("s-1"), "../bx1"), Vec::<i32>::new());
        assert_eq!(processes_of(&root, Some("s-1"), "none"), Vec::<i32>::new());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(parent_in("7 (a) b) c) S 3 7"), Some(3));
    }

    #[tokio::test]
    async fn only_a_head_sees_and_stops_what_an_agent_runs() {
        let (state, _data, users) = crate::deploy::tests::people("running").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let me = |u: &User| CurrentUser(u.clone());
        let seat = claude.id;
        crate::subagents::took(
            seat,
            &crate::harness::HarnessEvent::Tasks(vec![crate::harness::BackgroundTask {
                id: "bz9".into(),
                kind: "local_bash".into(),
                description: "Run the tests".into(),
            }]),
        );
        let refused = view(State(state.clone()), me(bo), Path(claude.id)).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let Json(listed) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        let command = listed.iter().find(|r| r.id == "bz9").unwrap();
        // (Its session's, shown where it works now: no session lives here, so nowhere.)
        assert_eq!((command.kind, command.what.as_str(), command.channel_id), (RunningKind::Command, "Run the tests", 0));
        // A command whose processes are not on this machine, and one that does not run, are not found.
        let form = |kind, id: &str| StopRunning { kind, id: id.into(), channel_id: 9_921, thread: None };
        let gone = stop(State(state.clone()), me(ada), Path(claude.id), Json(form(RunningKind::Command, "bz9"))).await;
        assert!(matches!(gone, Err(ApiError::NotFound(_))));
        let other = stop(State(state.clone()), me(ada), Path(claude.id), Json(form(RunningKind::Command, "nope"))).await;
        assert!(matches!(other, Err(ApiError::NotFound(_))));
        let job = stop(State(state.clone()), me(ada), Path(claude.id), Json(form(RunningKind::Job, "42"))).await;
        assert!(matches!(job, Err(ApiError::NotFound(_))));
        let refused = stop(State(state.clone()), me(bo), Path(claude.id), Json(form(RunningKind::Job, "42"))).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        crate::subagents::ended(seat);
    }
}
