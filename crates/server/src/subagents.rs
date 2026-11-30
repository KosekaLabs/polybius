//! How many subagents an agent may run at once, for all its work together: the admin sets it in the settings, for each agent
//! (`agent_subagents_{agent}`, `DEFAULT_SUBAGENTS` until set, at least `MIN_SUBAGENTS`: each task is reviewed by one
//! before it is closed, see `tasks`). It binds: the agent is told it as each turn begins, and Polybius refuses
//! a subagent beyond it. The harness asks first: Claude Code through a hook Polybius sets in its settings (a `PreToolUse` hook
//! on the subagent tool, see `harness::claude_code::settings`): the hook is this very program (`polybius subagent-gate SOCKET`,
//! read only in the container), which asks the server over the socket of the piece of work (`agent_tools`) and refuses the call
//! when the server says so. The server counts the subagents at work from what the harness says as it works (`HarnessEvent`: the
//! subagent tool's uses and results, and its background tasks' starts and ends): each the gate let in, or that runs in the
//! background, until it ends. A limit lowered stops none of those already running; it only refuses new ones.
//!
//! It keeps too, for each agent, its latest subagents that ran to their end (their tool's result, or their task's end,
//! no error's: one that failed or was stopped is none), where and when each began: the review a task needs before it is
//! closed (`review_for`, see `tasks`), kept through a restart with the subagents of the sessions carried on (`snapshot`,
//! `restore`). Polybius's own harness, which has no subagents yet, runs its reviewer through the same gate and tells it
//! as a subagent (see `harness::native`), so it counts the same.

use std::{
    collections::HashMap,
    io::{BufRead, Read, Write},
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{DEFAULT_SUBAGENTS, Id, MIN_SUBAGENTS, SubagentLimit, User};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::ApiResult,
    harness::{BackgroundTask, HarnessEvent, SubagentEvent, ToolKind},
    jobs::{Place, Seat},
};

fn key(agent: Id) -> String {
    format!("agent_subagents_{agent}")
}

/// How many subagents `agent` may run at once.
/// (At least `MIN_SUBAGENTS`, whatever was kept before there was a least: every agent runs the review a task needs
/// before it is closed, see `tasks`.)
pub async fn limit(state: &AppState, agent: Id) -> u32 {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.and_then(|n| n.parse::<u32>().ok()).unwrap_or(DEFAULT_SUBAGENTS).max(MIN_SUBAGENTS)
}

/// Where a subagent stands: seen asked for, let in by the gate (or seen running without it), or running in the
/// background (its tool answered at once, and it goes on until its task ends).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Asked,
    Running,
    Background,
}

#[derive(Default)]
struct Ledger {
    /// Each subagent, by the id of the tool use that started it: its seat (its agent and place) and its stage.
    uses: HashMap<String, (Seat, Stage)>,
    /// The background tasks of subagents, by task id, with their tool use's id (their ends may name only the task).
    tasks: HashMap<String, String>,
    /// What each was started for, as its tool use said (shown by the agent's `sessions` tool).
    descriptions: HashMap<String, String>,
    /// When each was first seen (ms).
    seen_at: HashMap<String, i64>,
    /// Each agent's subagents that ran to their end, by when each began, the latest last (at most `FINISHED_KEPT`):
    /// where each ran, when it began, what it was started for, and the task it was counted for as its review, if it was. A task is closed
    /// only once one ran since it began, in the place it is closed from, counted for no other (see `review_for`).
    finished: HashMap<Id, std::collections::VecDeque<Finished>>,
}

/// A subagent that ran to its end: its seat (its agent and place), when it began (ms), what it was started for, and the
/// task it reviewed, once counted for one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub seat: Seat,
    /// Its tool use's id, which tells it from any other (empty: kept before ids were, told by the rest).
    pub id: String,
    pub began: i64,
    pub description: String,
    pub reviewed: Option<Id>,
}

/// How many of an agent's finished subagents are kept.
const FINISHED_KEPT: usize = 32;

static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Mutex::default);

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ledger {
    /// How many subagents count against the limit (those let in or in the background), but `except`; only the agent
    /// `of`'s, if given (each agent's limit is for its own subagents).
    fn at_work(&self, except: Option<&str>, of: Option<Id>) -> usize {
        self.uses
            .iter()
            .filter(|(id, (_, stage))| *stage != Stage::Asked && Some(id.as_str()) != except)
            .filter(|(_, (seat, _))| of.is_none_or(|agent| seat.agent == agent))
            .count()
    }

    /// The subagent of the tool use `id` is gone: `finished` when it ran to its end (its tool answered, or its task
    /// ended), not when it was refused or cut with its session.
    fn end(&mut self, id: &str, finished: bool) {
        let used = self.uses.remove(id);
        self.tasks.retain(|_, use_id| use_id != id);
        let description = self.descriptions.remove(id).unwrap_or_default();
        let began = self.seen_at.remove(id);
        if let (true, Some((seat, stage)), Some(began)) = (finished, used, began)
            && stage != Stage::Asked
        {
            self.keep_finished(Finished { seat, id: id.to_owned(), began, description, reviewed: None });
        }
    }

    /// Keeps a subagent that ran to its end, among its agent's latest (at most `FINISHED_KEPT`), in its place by when
    /// it began (one that began earlier may end later, and several sessions' come back from a restart one after the
    /// other): the earliest begun goes first.
    fn keep_finished(&mut self, finished: Finished) {
        let kept = self.finished.entry(finished.seat.agent).or_default();
        // (The same subagent, its tool use's id the same: several begun in one message share their moment and may share
        // a description. One kept without an id is told by its seat, its moment and its description.)
        let same = |f: &Finished| match (f.id.is_empty(), finished.id.is_empty()) {
            (false, false) => f.id == finished.id,
            _ => f.seat == finished.seat && f.began == finished.began && f.description == finished.description,
        };
        if !kept.iter().any(same) {
            let at = kept.partition_point(|f| f.began <= finished.began);
            kept.insert(at, finished);
            while kept.len() > FINISHED_KEPT {
                kept.pop_front();
            }
        }
    }

    /// What one event of the harness's (in `seat`) says of its subagents.
    fn took(&mut self, seat: Seat, event: &HarnessEvent) {
        match event {
            // (A subagent's own tool uses start nothing: subagents have none.)
            HarnessEvent::Tool { id: Some(id), kind: ToolKind::Subagent { description }, own: true } => {
                self.uses.entry(id.clone()).or_insert((seat, Stage::Asked));
                self.seen_at.entry(id.clone()).or_insert_with(crate::db::now);
                if !description.is_empty() {
                    self.descriptions.insert(id.clone(), description.clone());
                }
            }
            // Its tool answered: a subagent in the foreground ended (ran to its end only when its result is no
            // error's: one refused or failed is no review); one in the background goes on.
            HarnessEvent::ToolDone { id: Some(id), is_error } => {
                if self.uses.get(id).is_some_and(|(_, stage)| *stage != Stage::Background) {
                    self.end(id, !is_error);
                }
            }
            HarnessEvent::Subagent(SubagentEvent::Started { id, task, background }) => {
                let stage = if *background { Stage::Background } else { Stage::Running };
                self.seen_at.entry(id.clone()).or_insert_with(crate::db::now);
                let entry = self.uses.entry(id.clone()).or_insert((seat, stage));
                if stage == Stage::Background || entry.1 == Stage::Asked {
                    entry.1 = stage;
                }
                if let Some(task) = task {
                    self.tasks.insert(task.clone(), id.clone());
                }
            }
            HarnessEvent::Subagent(SubagentEvent::Ended { id, task, failed }) => {
                let by_task = task.as_ref().and_then(|t| self.tasks.get(t).cloned());
                if let Some(id) = id.clone().or(by_task) {
                    self.end(&id, !failed);
                }
            }
            _ => {}
        }
    }
}

/// Takes one event of what the harness says as it works in `seat`.
pub fn took(seat: Seat, event: &HarnessEvent) {
    if let HarnessEvent::Tasks(listed) = event {
        let mut all = tasks();
        let before = all.remove(&seat).unwrap_or_default();
        let now = crate::db::now();
        let kept: Vec<(BackgroundTask, i64)> = listed
            .iter()
            .map(|task| {
                let since = before.iter().find(|(t, _)| t.id == task.id).map_or(now, |(_, since)| *since);
                (task.clone(), since)
            })
            .collect();
        if !kept.is_empty() {
            all.insert(seat, kept);
        }
        return;
    }
    ledger().took(seat, event);
}

/// Each session's background tasks, as its harness last listed them, with when each was first seen (ms).
type Tasks = HashMap<Seat, Vec<(BackgroundTask, i64)>>;
static TASKS: LazyLock<Mutex<Tasks>> = LazyLock::new(Mutex::default);

fn tasks() -> std::sync::MutexGuard<'static, Tasks> {
    TASKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The background tasks of the session in `seat` (its commands and its subagents), with when each was first seen: for
/// the agent's `sessions` tool, which shows them from any of its sessions.
pub fn tasks_in(seat: Seat) -> Vec<(BackgroundTask, i64)> {
    tasks().get(&seat).cloned().unwrap_or_default()
}

/// The background tasks of all of `agent`'s sessions, each with its seat and when it was first seen: for a head's view
/// of what it runs (see `running`).
pub fn tasks_of(agent: Id) -> Vec<(Seat, BackgroundTask, i64)> {
    tasks()
        .iter()
        .filter(|(seat, _)| seat.agent == agent)
        .flat_map(|(seat, listed)| listed.iter().map(|(task, since)| (*seat, task.clone(), *since)))
        .collect()
}

/// The subagents at work in `seat`, and those that ran there to their end (the reviews a task may still need, see
/// `review_for`), as the ledger has them, for a session its keeper holds through a restart (see `restore`).
pub fn snapshot(seat: Seat) -> Value {
    let ledger = ledger();
    let finished: Vec<Value> = ledger
        .finished
        .get(&seat.agent)
        .into_iter()
        .flatten()
        .filter(|f| f.seat == seat)
        .map(|f| json!({ "id": f.id, "began": f.began, "description": f.description, "reviewed": f.reviewed }))
        .collect();
    let uses: Vec<Value> = ledger
        .uses
        .iter()
        .filter(|(_, (at, _))| *at == seat)
        .map(|(id, (_, stage))| {
            let stage = match stage {
                Stage::Asked => "asked",
                Stage::Running => "running",
                Stage::Background => "background",
            };
            let tasks: Vec<&String> = ledger.tasks.iter().filter(|(_, use_id)| *use_id == id).map(|(t, _)| t).collect();
            json!({
                "id": id,
                "stage": stage,
                "tasks": tasks,
                "description": ledger.descriptions.get(id),
                "began": ledger.seen_at.get(id),
            })
        })
        .collect();
    json!({ "uses": uses, "finished": finished })
}

/// Puts back the subagents at work in `seat` as `snapshot` kept them, and those that ran there to their end: the
/// server back from a restart counts them, knows when they end, and still has the reviews they gave. (A snapshot from
/// before the finished were kept is the list of those at work alone.)
pub fn restore(seat: Seat, kept: &Value) {
    let mut ledger = ledger();
    let uses = kept.as_array().or_else(|| kept["uses"].as_array());
    for finished in kept["finished"].as_array().into_iter().flatten() {
        let Some(began) = finished["began"].as_i64() else { continue };
        let description = finished["description"].as_str().unwrap_or_default().to_owned();
        let id = finished["id"].as_str().unwrap_or_default().to_owned();
        ledger.keep_finished(Finished { seat, id, began, description, reviewed: finished["reviewed"].as_i64() });
    }
    for kept in uses.into_iter().flatten() {
        let Some(id) = kept["id"].as_str() else { continue };
        let stage = match kept["stage"].as_str() {
            Some("background") => Stage::Background,
            Some("running") => Stage::Running,
            _ => Stage::Asked,
        };
        ledger.uses.insert(id.to_owned(), (seat, stage));
        let began = kept["began"].as_i64().unwrap_or_else(crate::db::now);
        ledger.seen_at.insert(id.to_owned(), began);
        for task in kept["tasks"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            ledger.tasks.insert(task.to_owned(), id.to_owned());
        }
        if let Some(description) = kept["description"].as_str() {
            ledger.descriptions.insert(id.to_owned(), description.to_owned());
        }
    }
}

/// The harness stopped in `seat`: its subagents went with it.
pub fn ended(seat: Seat) {
    // (Its commands still running in the background were cut with it: its next turn there is told, see `bash_gate`.)
    let gone = tasks().remove(&seat);
    if let Some(gone) = gone {
        crate::bash_gate::cut(seat, gone);
    }
    let mut ledger = ledger();
    let gone: Vec<String> = ledger.uses.iter().filter(|(_, (at, _))| *at == seat).map(|(id, _)| id.clone()).collect();
    for id in gone {
        ledger.end(&id, false);
    }
}

/// The review the task `task` needs before it is closed from `seat` (see `tasks`): the latest begun of the agent's
/// subagents that ran there to its end, began at `since` or later (when the task began), and was counted for no other
/// task; counted for this one from now on (see `unreview` should the task not close after all), which the caller writes
/// into the session's kept record at once (`work::reviews_kept`), so a crash never makes it count again. None if there
/// is none.
pub fn review_for(seat: Seat, since: i64, task: Id) -> Option<Finished> {
    let mut ledger = ledger();
    let found = ledger
        .finished
        .get_mut(&seat.agent)?
        .iter_mut()
        .rev()
        .find(|f| f.seat == seat && f.began >= since && f.reviewed.is_none_or(|t| t == task))?;
    found.reviewed = Some(task);
    Some(found.clone())
}

/// The task `task` did not close after all: the review counted for it may count for it, or another, again.
pub fn unreview(agent: Id, task: Id) {
    let mut ledger = ledger();
    for finished in ledger.finished.get_mut(&agent).into_iter().flatten().filter(|f| f.reviewed == Some(task)) {
        finished.reviewed = None;
    }
}

/// Says that a subagent ran to its end in `seat`, from `began` (in tests, which have no harness).
#[cfg(test)]
pub fn finished(seat: Seat, began: i64, description: &str) {
    ledger().keep_finished(Finished { seat, id: String::new(), began, description: description.to_owned(), reviewed: None });
}

/// Lets the subagent of the tool use `id` (in `seat`) start if fewer than `limit` of its agent's are at work, counting
/// it from then on; else says how many are. Without an id, it is let in only if there is room, and not counted until it
/// is seen.
fn admit(seat: Seat, id: Option<&str>, limit: u32) -> Result<(), usize> {
    let mut ledger = ledger();
    let at_work = ledger.at_work(id, Some(seat.agent));
    if at_work >= usize::try_from(limit).unwrap_or(usize::MAX) {
        return Err(at_work);
    }
    if let Some(id) = id {
        ledger.uses.entry(id.to_owned()).or_insert((seat, Stage::Running)).1 = Stage::Running;
        ledger.seen_at.entry(id.to_owned()).or_insert_with(crate::db::now);
    }
    Ok(())
}

/// How many subagents are at work now, every agent's.
pub fn at_work() -> usize {
    ledger().at_work(None, None)
}

/// How many of the agent `agent`'s subagents are at work now, wherever it works.
pub fn at_work_of(agent: Id) -> usize {
    ledger().at_work(None, Some(agent))
}

/// How many subagents are at work in `seat`: what the sidebar and presence count, as the gate does.
pub fn at_work_in(seat: Seat) -> usize {
    ledger().uses.values().filter(|(at, stage)| *at == seat && *stage != Stage::Asked).count()
}

/// The subagents at work in `seat` (let in, or in the background), each with what it was started for and whether it
/// runs in the background: for the agent's `sessions` tool.
pub fn in_place(seat: Seat) -> Vec<(String, bool)> {
    let ledger = ledger();
    let mut found: Vec<(String, bool)> = ledger
        .uses
        .iter()
        .filter(|(_, (at, stage))| *at == seat && *stage != Stage::Asked)
        .map(|(id, (_, stage))| {
            let description = ledger.descriptions.get(id).cloned().unwrap_or_else(|| "a subagent".to_owned());
            (description, *stage == Stage::Background)
        })
        .collect();
    found.sort();
    found
}

/// What the agent is told of its limit as a turn begins.
pub async fn told(state: &AppState, agent: Id) -> String {
    let limit = limit(state, agent).await;
    let running = at_work_of(agent);
    format!(
        "You may run at most {limit} subagent{} at once, for all your work together (the admin's setting); Polybius \
         refuses one more. {running} run{} now.",
        if limit == 1 { "" } else { "s" },
        if running == 1 { "s" } else { "" }
    )
}

/// The gate's question, as the server answers it for the piece of work of `agent` in `place`: the hook's own input, as
/// the harness gave it (the id of the subagent tool's use).
pub async fn decide(state: &AppState, agent: Id, place: Option<Place>, request: &Value) -> Value {
    let Some(place) = place else { return json!({ "ok": true }) };
    let limit = limit(state, agent).await;
    // (Only its own count: each agent's limit is for its subagents, whatever other agents run in the same place.)
    match admit(Seat::new(place, agent), request["tool_use_id"].as_str(), limit) {
        Ok(()) => json!({ "ok": true }),
        Err(running) => json!({
            "ok": false,
            "text": format!(
                "Not started: you may run at most {limit} subagent{} at once (the admin's setting), and {running} \
                 run{} now. Wait for one to finish, or do this yourself.",
                if limit == 1 { "" } else { "s" },
                if running == 1 { "s" } else { "" }
            ),
        }),
    }
}

/// `polybius subagent-gate SOCKET`: the hook the harness runs before each subagent, in the agent's container. It
/// passes the hook's input to the server over the socket; refused, it says why (Claude Code tells the agent) and exits
/// with 2, which stops the call. When the server cannot be reached, it lets the call go.
pub fn gate(socket: Option<&String>) -> mabe::Result<()> {
    let Some(socket) = socket else { mabe::bail!("Usage: polybius subagent-gate SOCKET") };
    let mut input = String::new();
    let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut input);
    let hook: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let request = json!({ "gate": "subagent", "tool_use_id": hook["tool_use_id"] });
    let answered = (|| -> std::io::Result<Value> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        writeln!(stream, "{request}")?;
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(std::io::Error::other)
    })();
    match answered {
        Ok(answer) if answer["ok"] == false => {
            eprintln!("{}", answer["text"].as_str().unwrap_or("Polybius refused this subagent."));
            std::process::exit(2);
        }
        Ok(_) => Ok(()),
        Err(e) => {
            eprintln!("Polybius could not be asked about this subagent ({e}): it starts.");
            Ok(())
        }
    }
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    // (Not one a head removed.)
    crate::agents::agent_by_id(state, id).await
}

/// `GET /api/agents/{id}/subagents`: how many subagents an agent may run at once (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<SubagentLimit>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(SubagentLimit { max: limit(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/subagents`: the admin sets how many subagents an agent may run at once. It applies to the next
/// subagent asked for; those running go on.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<SubagentLimit>,
) -> ApiResult<Json<SubagentLimit>> {
    let agent = agent_for(&state, &me, id).await?;
    if form.max < MIN_SUBAGENTS {
        return Err(crate::error::ApiError::BadRequest(
            "An agent runs at least one subagent: the review each task needs before it is closed.".into(),
        ));
    }
    crate::db::set_setting(&state.db, &key(agent.id), Some(&form.max.to_string())).await?;
    Ok(Json(SubagentLimit { max: limit(&state, agent.id).await }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_session_s_background_tasks_are_kept_with_when_each_began() {
        use crate::harness::BackgroundTask;
        let seat = Seat::new((88_001, None), 88_002);
        let task = |id: &str, kind: &str| BackgroundTask { id: id.into(), kind: kind.into(), description: id.into() };
        took(seat, &HarnessEvent::Tasks(vec![task("b1", "local_bash")]));
        let first = tasks_in(seat);
        assert_eq!(first.len(), 1);
        took(seat, &HarnessEvent::Tasks(vec![task("b1", "local_bash"), task("a1", "local_agent")]));
        let both = tasks_in(seat);
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].1, first[0].1, "the first keeps when it began");
        took(seat, &HarnessEvent::Tasks(Vec::new()));
        assert!(tasks_in(seat).is_empty());
        took(seat, &HarnessEvent::Tasks(vec![task("b2", "local_bash")]));
        ended(seat);
        assert!(tasks_in(seat).is_empty(), "gone with the session");
    }

    use super::*;
    use crate::error::ApiError;

    impl Ledger {
        /// What one event of Claude Code's says of its subagents (read through its driver, see `harness::claude_code`).
        fn saw(&mut self, place: Seat, event: &Value) {
            for event in crate::harness::claude_code::events(event) {
                self.took(place, &event);
            }
        }
    }

    /// Takes one event of what Claude Code says as it works in `place`.
    fn saw(place: Seat, event: &Value) {
        ledger().saw(place, event);
    }

    /// The settings Polybius gives Claude Code (see `harness::claude_code::settings`).
    fn settings() -> String {
        crate::harness::claude_code::settings()
    }

    fn line(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn uses(ids: &[&str]) -> Value {
        let blocks: Vec<Value> =
            ids.iter().map(|id| json!({ "type": "tool_use", "id": id, "name": "Agent", "input": {} })).collect();
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": blocks } })
    }

    fn result(id: &str) -> Value {
        json!({ "type": "user", "parent_tool_use_id": null, "message": { "content": [
            { "type": "tool_result", "tool_use_id": id, "content": "done" }
        ] } })
    }

    #[test]
    fn subagents_are_let_in_up_to_the_limit_and_counted_until_they_end() {
        let mut ledger = Ledger::default();
        let here = Seat::new((1, None), 7);
        // Three asked for at once, with a limit of two: the first two are let in, the third refused.
        ledger.saw(here, &uses(&["a", "b", "c"]));
        assert_eq!(ledger.at_work(None, None), 0);
        let mut admit = |id: &str, limit: usize| {
            let at_work = ledger.at_work(Some(id), None);
            if at_work >= limit {
                return Err(at_work);
            }
            ledger.uses.insert(id.to_owned(), (here, Stage::Running));
            Ok(())
        };
        assert_eq!(admit("a", 2), Ok(()));
        assert_eq!(admit("b", 2), Ok(()));
        assert_eq!(admit("c", 2), Err(2));
        // The refused one's answer ends it; a foreground one's answer ends it.
        ledger.saw(here, &result("c"));
        ledger.saw(here, &result("a"));
        assert_eq!(ledger.at_work(None, None), 1);
        // One in the background: its tool answers at once, and it runs until its task ends.
        ledger.saw(here, &uses(&["d"]));
        ledger.uses.insert("d".into(), (here, Stage::Running));
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"d","task_type":"local_agent","is_backgrounded":true}"#),
        );
        ledger.saw(here, &result("d"));
        assert_eq!(ledger.at_work(None, None), 2);
        // A command in the background is not a subagent.
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_started","task_id":"t2","tool_use_id":"e","task_type":"local_bash","is_backgrounded":true}"#),
        );
        assert_eq!(ledger.at_work(None, None), 2);
        // Its end, by its task alone.
        ledger.saw(here, &line(r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"status":"completed"}}"#));
        assert_eq!(ledger.at_work(None, None), 1);
        // A subagent's own events start nothing.
        let nested = json!({ "type": "assistant", "parent_tool_use_id": "b", "message": { "content": [
            { "type": "tool_use", "id": "x", "name": "Agent", "input": {} }
        ] } });
        ledger.saw(here, &nested);
        assert!(!ledger.uses.contains_key("x"));
        // A background one ended by its notification, by its tool use.
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_started","task_id":"t3","tool_use_id":"f","task_type":"local_agent","is_backgrounded":true}"#),
        );
        assert_eq!(ledger.at_work(None, None), 2);
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_notification","task_id":"t3","tool_use_id":"f","status":"completed"}"#),
        );
        assert_eq!(ledger.at_work(None, None), 1);
        // Each agent's limit counts its own, another agent's in the same place apart.
        let there = Seat::new((1, None), 8);
        ledger.uses.insert("g".into(), (there, Stage::Running));
        assert_eq!((ledger.at_work(None, Some(7)), ledger.at_work(None, Some(8))), (1, 1));
        assert_eq!(ledger.at_work(None, None), 2);
    }

    #[test]
    fn only_a_subagent_that_ran_to_its_end_without_error_is_kept_finished() {
        let mut ledger = Ledger::default();
        let here = Seat::new((9_904, None), 7);
        let failed = |id: &str| {
            json!({ "type": "user", "parent_tool_use_id": null, "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "content": "API Error", "is_error": true }
            ] } })
        };
        let started = |task: &str, id: &str| {
            line(&format!(
                r#"{{"type":"system","subtype":"task_started","task_id":"{task}","tool_use_id":"{id}","task_type":"local_agent","is_backgrounded":true}}"#
            ))
        };
        let kept = |ledger: &Ledger| ledger.finished.get(&7).map_or(0, std::collections::VecDeque::len);
        // (All for the same thing, begun in one message, in the same millisecond: each is told by its own id.)
        let uses = |ids: &[&str]| {
            let blocks: Vec<Value> = ids
                .iter()
                .map(|id| json!({ "type": "tool_use", "id": id, "name": "Agent", "input": { "description": "A review" } }))
                .collect();
            json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": blocks } })
        };
        // In the foreground: its tool's error ends it, unfinished; its result ends it, finished.
        ledger.saw(here, &uses(&["a", "b"]));
        ledger.uses.insert("a".into(), (here, Stage::Running));
        ledger.uses.insert("b".into(), (here, Stage::Running));
        ledger.saw(here, &failed("a"));
        assert_eq!((ledger.at_work(None, None), kept(&ledger)), (1, 0));
        ledger.saw(here, &result("b"));
        assert_eq!((ledger.at_work(None, None), kept(&ledger)), (0, 1));
        // In the background: a task that failed, or was stopped, ends it unfinished; one completed, finished.
        ledger.saw(here, &uses(&["c", "d", "e"]));
        ledger.saw(here, &started("t1", "c"));
        ledger.saw(here, &started("t2", "d"));
        ledger.saw(here, &started("t3", "e"));
        ledger.saw(here, &line(r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"c","status":"failed"}"#));
        ledger.saw(here, &line(r#"{"type":"system","subtype":"task_updated","task_id":"t2","patch":{"status":"killed"}}"#));
        assert_eq!((ledger.at_work(None, None), kept(&ledger)), (1, 1));
        ledger.saw(here, &line(r#"{"type":"system","subtype":"task_notification","task_id":"t3","tool_use_id":"e","status":"completed"}"#));
        assert_eq!((ledger.at_work(None, None), kept(&ledger)), (0, 2));
        // Two in the foreground, begun together for the same thing, both run to their end: both are kept.
        ledger.saw(here, &uses(&["f", "g"]));
        ledger.uses.insert("f".into(), (here, Stage::Running));
        ledger.uses.insert("g".into(), (here, Stage::Running));
        ledger.seen_at.insert("g".into(), ledger.seen_at["f"]);
        ledger.saw(here, &result("f"));
        ledger.saw(here, &result("g"));
        assert_eq!((ledger.at_work(None, None), kept(&ledger)), (0, 4));
    }

    #[test]
    fn the_sidebar_counts_subagents_only() {
        let place = Seat::new((9_903, None), 7);
        let other = Seat::new((9_903, Some(1)), 7);
        let started = |task: &str, id: &str, kind: &str| {
            json!({ "type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": id, "task_type": kind,
                    "is_backgrounded": true })
        };
        // A subagent in the background and a command in the background: only the subagent counts.
        saw(place, &uses(&["p1", "p2"]));
        saw(place, &started("t1", "p1", "local_agent"));
        saw(place, &started("t2", "p2", "local_bash"));
        saw(place, &result("p1"));
        saw(place, &result("p2"));
        // A subagent asked for but not let in yet does not count; one let in elsewhere counts there.
        saw(other, &uses(&["p3"]));
        assert_eq!((at_work_in(place), at_work_in(other)), (1, 0));
        assert_eq!(admit(other, Some("p3"), 10), Ok(()));
        assert_eq!(at_work_in(other), 1);
        saw(
            place,
            &line(r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"p1","status":"completed"}"#),
        );
        assert_eq!(at_work_in(place), 0);
        ended(other);
        assert_eq!(at_work_in(other), 0);
    }

    #[test]
    fn the_hook_asks_before_each_subagent() {
        let settings: Value = serde_json::from_str(&settings()).unwrap();
        let hook = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "Agent|Task");
        assert_eq!(
            hook["hooks"][0]["command"],
            format!("{} subagent-gate {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER)
        );
        // Before each shell command, the bash gate.
        let bash = &settings["hooks"]["PreToolUse"][1];
        assert_eq!(bash["matcher"], "Bash");
        assert_eq!(
            bash["hooks"][0]["command"],
            format!("{} bash-gate {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER)
        );
        // And after each tool, its result stamped with the server's time.
        let after = &settings["hooks"]["PostToolUse"][0];
        assert_eq!(after["matcher"], "*");
        assert_eq!(after["hooks"][0]["command"], format!("{} tool-time", crate::approvals::RELAY_IN_CONTAINER));
    }

    #[tokio::test]
    async fn only_the_admin_sets_the_limit_and_the_gate_keeps_to_it() {
        let (state, data, users) = crate::deploy::tests::people("subagents").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let me = |u: &User| CurrentUser(u.clone());
        // `DEFAULT_SUBAGENTS` until set.
        let Json(limit) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        assert_eq!(limit.max, DEFAULT_SUBAGENTS);
        let refused = edit(State(state.clone()), me(bo), Path(claude.id), Json(SubagentLimit { max: 2 })).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        // No upper limit: a head may let an agent run as many as they like.
        let Json(many) = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 64 })).await.unwrap();
        assert_eq!(many.max, 64);
        let not_an_agent = edit(State(state.clone()), me(ada), Path(bo.id), Json(SubagentLimit { max: 2 })).await;
        assert!(matches!(not_an_agent, Err(ApiError::NotFound(_))));
        let Json(limit) = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 1 })).await.unwrap();
        assert_eq!(limit.max, 1);
        assert!(told(&state, claude.id).await.starts_with("You may run at most 1 subagent at once"));
        // The gate, in a place of this test's own: one in, the next refused, in again once the first ends.
        let place: Place = (9_901, None);
        let seat = Seat::new(place, claude.id);
        assert_eq!(decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g1" })).await["ok"], true);
        let no = decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g2" })).await;
        assert_eq!(no["ok"], false);
        assert!(no["text"].as_str().unwrap().starts_with("Not started: you may run at most 1 subagent at once"));
        saw(seat, &result("g1"));
        assert_eq!(decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g2" })).await["ok"], true);
        ended(seat);
        // The one that ran to its end counts as a review since it began (a task's, see `tasks`), in its place, for one
        // task; the one cut with its session does not.
        assert!(review_for(seat, crate::db::now() + 60_000, 1).is_none());
        assert!(review_for(Seat::new((9_909, None), claude.id), 0, 1).is_none(), "another place's");
        assert!(review_for(seat, 0, 1).is_some());
        assert!(review_for(seat, 0, 1).is_some(), "the same task may ask again");
        assert!(review_for(seat, 0, 2).is_none(), "counted for one task only");
        unreview(claude.id, 1);
        assert!(review_for(seat, 0, 2).is_some(), "free again once its task did not close");
        // Kept through a restart with its session's subagents.
        let kept = snapshot(seat);
        ledger().finished.remove(&claude.id);
        assert!(review_for(seat, 0, 2).is_none());
        restore(seat, &kept);
        assert_eq!(review_for(seat, 0, 2).map(|f| f.reviewed), Some(Some(2)));
        assert!(review_for(seat, 0, 3).is_none());
        // Several sessions' come back one after the other: they are kept by when each began, the latest begun counted
        // first, the earliest dropped first.
        let other = Seat::new((9_902, None), claude.id);
        let earlier = json!({ "finished": [{ "began": 10, "description": "earlier" }] });
        let later = json!({ "finished": [{ "began": 30, "description": "later" }, { "began": 20, "description": "between" }] });
        ledger().finished.remove(&claude.id);
        restore(other, &later);
        restore(seat, &earlier);
        let began: Vec<i64> = ledger().finished[&claude.id].iter().map(|f| f.began).collect();
        assert_eq!(began, [10, 20, 30]);
        assert_eq!(review_for(other, 0, 4).map(|f| f.description), Some("later".into()));
        for n in 0..FINISHED_KEPT {
            finished(other, 100 + i64::try_from(n).unwrap(), "more");
        }
        assert!(review_for(seat, 0, 5).is_none(), "the earliest begun dropped first");
        ledger().finished.remove(&claude.id);
        // (A snapshot from before: those at work alone.)
        restore(seat, &json!([{ "id": "old1", "stage": "running", "began": 5 }]));
        assert_eq!(at_work_in(seat), 1);
        ended(seat);
        // Never below one: none is refused, and a none kept from before reads as one.
        let none = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 0 })).await;
        assert!(matches!(none, Err(ApiError::BadRequest(_))));
        crate::db::set_setting(&state.db, &key(claude.id), Some("0")).await.unwrap();
        assert_eq!(super::limit(&state, claude.id).await, 1);

        // The hook's question, through the socket of a piece of work, as the gate asks it.
        let Json(_) = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 1 })).await.unwrap();
        let caller = crate::agent_tools::Caller {
            asker: ada.clone(),
            agent: claude.clone(),
            folders: crate::agent_tools::Folders::default(),
            place: Some((9_902, None)),
        };
        let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
        let ask = |id: &'static str| {
            let socket = tools.socket().to_path_buf();
            async move {
                let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
                let request = json!({ "gate": "subagent", "tool_use_id": id });
                tokio::io::AsyncWriteExt::write_all(&mut stream, format!("{request}\n").as_bytes()).await.unwrap();
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut tokio::io::BufReader::new(stream), &mut line).await.unwrap();
                serde_json::from_str::<Value>(&line).unwrap()
            }
        };
        assert_eq!(ask("s1").await["ok"], true);
        assert_eq!(ask("s2").await["ok"], false);
        ended(Seat::new((9_902, None), claude.id));
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
