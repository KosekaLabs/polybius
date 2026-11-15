//! How many subagents an agent may run at once, for all its work together: the admin sets it in the settings, for each
//! agent (`agent_subagents_{agent}`, 4 until set, 0 to 10). It binds: the agent is told it as each turn begins, and
//! Polybius refuses a subagent beyond it. Claude Code asks first, through a hook Polybius sets in its settings (a
//! `PreToolUse` hook on the subagent tool, `Agent`, once `Task`): the hook is this very program
//! (`polybius subagent-gate SOCKET`, read only in the container), which asks the server over the socket of the piece
//! of work (`agent_tools`) and refuses the call when the server says so. The server counts the subagents at work from
//! what Claude Code says as it works (the subagent tool's uses and results, and its background tasks' starts and ends):
//! each the gate let in, or that runs in the background, until it ends. A limit lowered stops none of those already
//! running; it only refuses new ones.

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
use polybius_protocol::{DEFAULT_SUBAGENTS, Id, MAX_SUBAGENTS, SubagentLimit, User};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    jobs::Place,
};

/// The names Claude Code has given its subagent tool.
const TOOLS: [&str; 2] = ["Agent", "Task"];

/// The settings Polybius gives Claude Code (over the agent's own, read only): the hook that asks before each subagent.
pub fn settings() -> String {
    let command = format!("{} subagent-gate {}", crate::approvals::RELAY_IN_CONTAINER, crate::agent_tools::SOCKET_IN_CONTAINER);
    let hook = json!({ "type": "command", "command": command, "timeout": 30 });
    let settings = json!({ "hooks": { "PreToolUse": [{ "matcher": TOOLS.join("|"), "hooks": [hook] }] } });
    format!("{settings}\n")
}

fn key(agent: Id) -> String {
    format!("agent_subagents_{agent}")
}

/// How many subagents `agent` may run at once.
pub async fn limit(state: &AppState, agent: Id) -> u32 {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.and_then(|n| n.parse::<u32>().ok()).map_or(DEFAULT_SUBAGENTS, |n| n.min(MAX_SUBAGENTS))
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
    /// Each subagent, by the id of the tool use that started it: its place and its stage.
    uses: HashMap<String, (Place, Stage)>,
    /// The background tasks of subagents, by task id, with their tool use's id (their ends may name only the task).
    tasks: HashMap<String, String>,
}

static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Mutex::default);

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ledger {
    /// How many subagents count against the limit (those let in or in the background), but `except`.
    fn at_work(&self, except: Option<&str>) -> usize {
        self.uses.iter().filter(|(id, (_, stage))| *stage != Stage::Asked && Some(id.as_str()) != except).count()
    }

    fn end(&mut self, id: &str) {
        self.uses.remove(id);
        self.tasks.retain(|_, use_id| use_id != id);
    }

    /// What one event of Claude Code's (in `place`) says of its subagents.
    fn saw(&mut self, place: Place, event: &Value) {
        // (A subagent's own events, which name the tool use that started it, start nothing: subagents have none.)
        let own = event["parent_tool_use_id"].is_null();
        let blocks = || event["message"]["content"].as_array().into_iter().flatten();
        match event["type"].as_str() {
            Some("assistant") if own => {
                for block in blocks().filter(|b| b["type"] == "tool_use" && TOOLS.iter().any(|t| b["name"] == *t)) {
                    if let Some(id) = block["id"].as_str() {
                        self.uses.entry(id.to_owned()).or_insert((place, Stage::Asked));
                    }
                }
            }
            // Its tool answered: a subagent in the foreground ended (or was refused); one in the background goes on.
            Some("user") if own => {
                for block in blocks().filter(|b| b["type"] == "tool_result") {
                    if let Some(id) = block["tool_use_id"].as_str()
                        && self.uses.get(id).is_some_and(|(_, stage)| *stage != Stage::Background)
                    {
                        self.end(id);
                    }
                }
            }
            Some("system") => match event["subtype"].as_str() {
                Some("task_started") if event["task_type"] == "local_agent" => {
                    let Some(id) = event["tool_use_id"].as_str() else { return };
                    let stage = if event["is_backgrounded"] == true { Stage::Background } else { Stage::Running };
                    let entry = self.uses.entry(id.to_owned()).or_insert((place, stage));
                    if stage == Stage::Background || entry.1 == Stage::Asked {
                        entry.1 = stage;
                    }
                    if let Some(task) = event["task_id"].as_str() {
                        self.tasks.insert(task.to_owned(), id.to_owned());
                    }
                }
                Some("task_notification") => {
                    let named = event["tool_use_id"].as_str().map(str::to_owned);
                    let by_task = event["task_id"].as_str().and_then(|t| self.tasks.get(t).cloned());
                    if let Some(id) = named.or(by_task) {
                        self.end(&id);
                    }
                }
                Some("task_updated") => {
                    let over = event["patch"]["status"].as_str().is_some_and(|s| s != "running" && s != "pending");
                    if over && let Some(id) = event["task_id"].as_str().and_then(|t| self.tasks.get(t).cloned()) {
                        self.end(&id);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// Takes one line of what Claude Code says as it works in `place`.
pub fn saw_line(place: Place, line: &str) {
    if !(line.contains("tool_use") || line.contains("task_")) {
        return;
    }
    if let Ok(event) = serde_json::from_str::<Value>(line) {
        saw(place, &event);
    }
}

/// Takes one event of what Claude Code says as it works in `place`.
pub fn saw(place: Place, event: &Value) {
    ledger().saw(place, event);
}

/// Claude Code stopped in `place`: its subagents went with it.
pub fn ended(place: Place) {
    let mut ledger = ledger();
    let gone: Vec<String> = ledger.uses.iter().filter(|(_, (at, _))| *at == place).map(|(id, _)| id.clone()).collect();
    for id in gone {
        ledger.end(&id);
    }
}

/// Lets the subagent of the tool use `id` (in `place`) start if fewer than `limit` are at work, counting it from then
/// on; else says how many are. Without an id, it is let in only if there is room, and not counted until it is seen.
fn admit(place: Place, id: Option<&str>, limit: u32) -> Result<(), usize> {
    let mut ledger = ledger();
    let at_work = ledger.at_work(id);
    if at_work >= usize::try_from(limit).unwrap_or(usize::MAX) {
        return Err(at_work);
    }
    if let Some(id) = id {
        ledger.uses.entry(id.to_owned()).or_insert((place, Stage::Running)).1 = Stage::Running;
    }
    Ok(())
}

/// How many subagents are at work now.
pub fn at_work() -> usize {
    ledger().at_work(None)
}

/// How many subagents are at work in `place`: what the sidebar and presence count, as the gate does.
pub fn at_work_in(place: Place) -> usize {
    ledger().uses.values().filter(|(at, stage)| *at == place && *stage != Stage::Asked).count()
}

/// What the agent is told of its limit as a turn begins.
pub async fn told(state: &AppState, agent: Id) -> String {
    let limit = limit(state, agent).await;
    let running = at_work();
    match limit {
        0 => "You may not start subagents (the admin's setting): do the work yourself, and Polybius refuses any.".to_owned(),
        n => format!(
            "You may run at most {n} subagent{} at once, for all your work together (the admin's setting); Polybius \
             refuses one more. {running} run{} now.",
            if n == 1 { "" } else { "s" },
            if running == 1 { "s" } else { "" }
        ),
    }
}

/// The gate's question, as the server answers it for the piece of work of `agent` in `place`: the hook's own input, as
/// Claude Code gave it.
pub async fn decide(state: &AppState, agent: Id, place: Option<Place>, request: &Value) -> Value {
    let Some(place) = place else { return json!({ "ok": true }) };
    let limit = limit(state, agent).await;
    match admit(place, request["tool_use_id"].as_str(), limit) {
        Ok(()) => json!({ "ok": true }),
        Err(_) if limit == 0 => json!({
            "ok": false,
            "text": "You may not start subagents here (the admin's setting): do this yourself.",
        }),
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

/// `polybius subagent-gate SOCKET`: the hook Claude Code runs before each subagent, in the agent's container. It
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

/// The agent `id`, for the admin: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    if !me.is_admin {
        return Err(ApiError::Forbidden("Only the admin sees and sets how many subagents an agent may run.".into()));
    }
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/subagents`: how many subagents an agent may run at once (the admin only).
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
    if form.max > MAX_SUBAGENTS {
        return Err(ApiError::BadRequest(format!("An agent runs {MAX_SUBAGENTS} subagents at once at most.")));
    }
    crate::db::set_setting(&state.db, &key(agent.id), Some(&form.max.to_string())).await?;
    Ok(Json(SubagentLimit { max: limit(&state, agent.id).await }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let here: Place = (1, None);
        // Three asked for at once, with a limit of two: the first two are let in, the third refused.
        ledger.saw(here, &uses(&["a", "b", "c"]));
        assert_eq!(ledger.at_work(None), 0);
        let mut admit = |id: &str, limit: usize| {
            let at_work = ledger.at_work(Some(id));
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
        assert_eq!(ledger.at_work(None), 1);
        // One in the background: its tool answers at once, and it runs until its task ends.
        ledger.saw(here, &uses(&["d"]));
        ledger.uses.insert("d".into(), (here, Stage::Running));
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"d","task_type":"local_agent","is_backgrounded":true}"#),
        );
        ledger.saw(here, &result("d"));
        assert_eq!(ledger.at_work(None), 2);
        // A command in the background is not a subagent.
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_started","task_id":"t2","tool_use_id":"e","task_type":"local_bash","is_backgrounded":true}"#),
        );
        assert_eq!(ledger.at_work(None), 2);
        // Its end, by its task alone.
        ledger.saw(here, &line(r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"status":"completed"}}"#));
        assert_eq!(ledger.at_work(None), 1);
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
        assert_eq!(ledger.at_work(None), 2);
        ledger.saw(
            here,
            &line(r#"{"type":"system","subtype":"task_notification","task_id":"t3","tool_use_id":"f","status":"completed"}"#),
        );
        assert_eq!(ledger.at_work(None), 1);
    }

    #[test]
    fn the_sidebar_counts_subagents_only() {
        let place: Place = (9_903, None);
        let other: Place = (9_903, Some(1));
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
    }

    #[tokio::test]
    async fn only_the_admin_sets_the_limit_and_the_gate_keeps_to_it() {
        let (state, data, users) = crate::deploy::tests::people("subagents").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let me = |u: &User| CurrentUser(u.clone());
        // Four until set.
        let Json(limit) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        assert_eq!(limit.max, DEFAULT_SUBAGENTS);
        let refused = edit(State(state.clone()), me(bo), Path(claude.id), Json(SubagentLimit { max: 2 })).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let too_many = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 11 })).await;
        assert!(matches!(too_many, Err(ApiError::BadRequest(_))));
        let not_an_agent = edit(State(state.clone()), me(ada), Path(bo.id), Json(SubagentLimit { max: 2 })).await;
        assert!(matches!(not_an_agent, Err(ApiError::NotFound(_))));
        let Json(limit) = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 1 })).await.unwrap();
        assert_eq!(limit.max, 1);
        assert!(told(&state, claude.id).await.starts_with("You may run at most 1 subagent at once"));
        // The gate, in a place of this test's own: one in, the next refused, in again once the first ends.
        let place: Place = (9_901, None);
        assert_eq!(decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g1" })).await["ok"], true);
        let no = decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g2" })).await;
        assert_eq!(no["ok"], false);
        assert!(no["text"].as_str().unwrap().starts_with("Not started: you may run at most 1 subagent at once"));
        saw(place, &result("g1"));
        assert_eq!(decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g2" })).await["ok"], true);
        ended(place);
        // None at all.
        let Json(none) = edit(State(state.clone()), me(ada), Path(claude.id), Json(SubagentLimit { max: 0 })).await.unwrap();
        assert_eq!(none.max, 0);
        assert_eq!(decide(&state, claude.id, Some(place), &json!({ "tool_use_id": "g3" })).await["ok"], false);
        assert!(told(&state, claude.id).await.starts_with("You may not start subagents"));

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
        ended((9_902, None));
        drop(tools);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
