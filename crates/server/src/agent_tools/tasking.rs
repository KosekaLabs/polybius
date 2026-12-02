//! The agents' tools for tasks (see `tasks`): `task` adds, edits, moves, starts, holds and closes one, for the person
//! the agent works for, as Polybius's rules let that person; `tasks` lists them.

use std::collections::HashMap;

use polybius_protocol::{Id, Task, TaskOutcome, TaskState, User};
use serde_json::{Value, json};

use super::{Caller, Target, failed, target};
use crate::{
    AppState,
    error::ApiError,
    tasks::{self, List},
};

/// How long a task's text shows in a list, at most (`tasks` with `task` shows it whole).
const TEXT_IN_LIST: usize = 600;

/// A refusal or a problem, as a tool says it.
fn said(e: ApiError) -> String {
    match e {
        ApiError::Internal | ApiError::Unauthorized => failed(e),
        e => e.to_string(),
    }
}

/// The list a tool names: `workspace`, or a channel (`#name`).
async fn list_named(state: &AppState, given: &str) -> Result<List, String> {
    let given = given.trim();
    if given.eq_ignore_ascii_case("workspace") {
        return Ok(List::Workspace);
    }
    match target(state, given).await? {
        Target::Channel(channel) if channel.kind == polybius_protocol::ChannelKind::Channel => {
            tasks::list_of(&state.db, channel.id).await.map_err(said)
        }
        _ => Err("A list of tasks is a channel's (`#name`) or the workspace's (`workspace`): a direct conversation's \
                  requests go into the workspace's (which everyone sees), or into the channel they are about."
            .into()),
    }
}

/// How a tool names a task (`task`).
#[derive(Debug, PartialEq, Eq)]
enum Named {
    /// By its identifier (lowercase).
    Id(String),
    /// By a number: never a task's name, but maybe one it had before tasks had identifiers (see `tasks::renumbered`).
    Number(i64),
}

/// What `given` names: a task's identifier, in any case, or a link to it (`/?t=<id>`, as `cite` gives it, or the whole
/// address), as the identifier; digits alone (`31`, `#31`), or a number, as a number. Nothing, if it is empty.
fn named(given: &Value) -> Option<Named> {
    if let Some(number) = given.as_i64() {
        return Some(Named::Number(number));
    }
    let given = given.as_str()?.trim();
    let alphanumeric = |c: char| c.is_ascii_alphanumeric();
    let link = given.match_indices("t=").find(|(at, _)| matches!(given[..*at].chars().last(), Some('?' | '&')));
    let name = match link {
        Some((at, _)) => given[at + 2..].split(|c: char| !alphanumeric(c)).next().unwrap_or_default(),
        None => given.trim_matches(|c: char| !alphanumeric(c)),
    };
    if name.is_empty() {
        return None;
    }
    Some(match name.parse::<i64>() {
        Ok(number) => Named::Number(number),
        Err(_) => Named::Id(name.to_ascii_lowercase()),
    })
}

/// The task a tool names by its identifier, with its list, if the person the agent works for sees it: one they do not
/// see is answered as one there is not, as the web's route does. A number is refused: if a task had it before tasks had
/// identifiers (and they see it), citing that task whole, so an agent that meant a rank sees it is another task.
async fn task_named(state: &AppState, caller: &Caller, args: &Value) -> Result<(Task, List), String> {
    let no_id = "Give the task's ID (`task`), as `tasks` shows it: letters and digits, never its rank.";
    let seen = async |id: &str| -> Result<Option<(Task, List)>, String> {
        let Some(task) = tasks::task(&state.db, id).await.map_err(said)? else { return Ok(None) };
        let Ok(list) = tasks::list_of(&state.db, task.channel_id.unwrap_or(0)).await else { return Ok(None) };
        Ok(tasks::may_see(&caller.asker, &list).then_some((task, list)))
    };
    let id = match named(&args["task"]) {
        None => return Err(no_id.into()),
        Some(Named::Id(id)) => id,
        Some(Named::Number(number)) => {
            let Some(id) = tasks::renumbered(&state.db, number).await.map_err(said)? else { return Err(no_id.into()) };
            let Some((task, list)) = seen(&id).await? else { return Err(no_id.into()) };
            return Err(format!(
                "Task {number} is now {}. That is the task numbered {number} before tasks had IDs, which may not be the \
                 one you mean: a number is never a rank, so \"task {number}\" never names the task at rank {number} of a \
                 list. A task is named by its ID only: give this one's (`task`: \"{id}\") if it is the one, or read the \
                 list with `tasks` and give the ID of the task you mean.",
                cited(&task, &list)
            ));
        }
    };
    let Some((task, list)) = seen(&id).await? else { return Err(format!("There is no task {id}.")) };
    of_its_channel(state, caller, &list).await?;
    Ok((task, list))
}

/// Refuses to change a channel's list of tasks the agent no longer works in (see `agent_tools::working_in`); the
/// workspace's is everyone's.
async fn of_its_channel(state: &AppState, caller: &Caller, list: &List) -> Result<(), String> {
    match list {
        List::Channel(channel) => super::working_in(state, caller.agent.id, channel.id).await,
        List::Workspace => Ok(()),
    }
}

/// Everyone, by id, to say who is who.
async fn handles(state: &AppState) -> Result<HashMap<Id, String>, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    Ok(users.into_iter().map(|u: User| (u.id, format!("@{}", u.username))).collect())
}

/// How a task is cited to people (see `tasks::link`): its ID as a link, its rank in its list (or how it left it) and
/// its title.
fn cited(task: &Task, list: &List) -> String {
    let place = match task.outcome {
        None => format!("rank {} in {}", task.rank, list.name()),
        Some(TaskOutcome::Done) => format!("done, in {}", list.name()),
        Some(TaskOutcome::Dropped) => format!("dropped, in {}", list.name()),
    };
    format!("{}, {place}: {}", tasks::link(&task.id), task.title)
}

/// A task as the tools show it (its text cut short in a list, unless `whole`).
fn shown(task: &Task, list: &List, who: &HashMap<Id, String>, whole: bool) -> Value {
    let name = |id: Id| who.get(&id).cloned().unwrap_or_else(|| "someone no longer here".to_owned());
    let mut text = task.text.clone();
    let cut = !whole && text.chars().count() > TEXT_IN_LIST;
    if cut {
        text = text.chars().take(TEXT_IN_LIST).collect::<String>() + "…";
    }
    let mut shown = json!({
        "task": task.id,
        "cite": cited(task, list),
        "list": list.name(),
        "title": task.title,
        "asked_by": name(task.asked_by),
        "asked": format!("{} UTC", crate::db::utc(task.created_at)),
    });
    if task.outcome.is_none() {
        shown["rank"] = json!(task.rank);
        shown["state"] = json!(task.state.as_str());
    }
    if !text.is_empty() {
        shown["text"] = json!(text);
    }
    if cut {
        shown["cut"] = json!(true);
    }
    if task.added_by != task.asked_by {
        shown["added_by"] = json!(name(task.added_by));
    }
    if let Some(message) = task.message_id {
        shown["message"] = json!(message);
    }
    if let Some(agent) = task.agent_id {
        shown["agent"] = json!(name(agent));
    }
    if task.state == TaskState::Waiting && task.outcome.is_none() {
        shown["waiting_on"] = json!(task.waiting_on);
    }
    if let Some(patch) = &task.patch {
        shown["patch"] = json!({
            "landed": patch.landed,
            "final": patch.final_solution,
            "by": name(patch.by),
            "at": format!("{} UTC", crate::db::utc(patch.at)),
            "agreed_in": patch.agreed_in,
        });
    }
    if let Some(outcome) = task.outcome {
        shown["outcome"] = json!(match outcome {
            TaskOutcome::Done => "done",
            TaskOutcome::Dropped => "dropped",
        });
        shown["closed_by"] = json!(task.closed_by.map(name));
        shown["closed"] = json!(task.closed_at.map(|at| format!("{} UTC", crate::db::utc(at))));
        if !task.note.is_empty() {
            shown["note"] = json!(task.note);
        }
    }
    shown
}

fn rank_of(args: &Value) -> Result<Option<u32>, String> {
    match &args["rank"] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .filter(|r| *r >= 1)
            .and_then(|r| u32::try_from(r).ok())
            .map(Some)
            .ok_or_else(|| "A rank is a whole number from 1 (first).".into()),
    }
}

/// `task`: one task added, edited, moved, started, held, opened again, done or dropped.
pub async fn task(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let person = &caller.asker;
    let agent = Some(&caller.agent);
    let action = args["action"].as_str().map(str::trim).unwrap_or_default();
    let text = |key: &str| args[key].as_str().map(str::to_owned);
    let changed = match action {
        "add" => {
            let Some(given) = args["list"].as_str() else {
                return Err("Say which list it goes in (`list`): `#channel`, or `workspace`.".into());
            };
            let list = list_named(state, given).await?;
            if !tasks::may_see(person, &list) {
                return Err(format!("{} cannot see {}, so you cannot add to it for them.", person.display_name, list.name()));
            }
            of_its_channel(state, caller, &list).await?;
            let title = text("title").unwrap_or_default();
            let body = text("text").unwrap_or_default();
            // (The message it was asked in, only one the person sees.)
            if let Some(id) = args["message"].as_i64() {
                super::lookups::message_for(state, caller, id).await?;
            }
            let adding = tasks::Adding {
                list: &list,
                title: &title,
                text: &body,
                rank: rank_of(args)?,
                message: args["message"].as_i64(),
            };
            let added = tasks::add(state, person, agent, adding).await.map_err(said)?;
            (added, list)
        }
        "edit" => {
            let (task, list) = task_named(state, caller, args).await?;
            if args["title"].is_null() && args["text"].is_null() {
                return Err("Give its new `title`, its new `text`, or both.".into());
            }
            let (title, body) = (text("title"), text("text"));
            let edited =
                tasks::edit(state, person, agent, &list, &task, title.as_deref(), body.as_deref()).await.map_err(said)?;
            (edited, list)
        }
        "move" => {
            let (task, list) = task_named(state, caller, args).await?;
            let Some(rank) = rank_of(args)? else { return Err("Give its new rank (`rank`, 1: first).".into()) };
            let moved = tasks::move_to(state, person, agent, &list, &task, rank).await.map_err(said)?;
            (moved, list)
        }
        "start" | "wait" | "open" => {
            let (task, list) = task_named(state, caller, args).await?;
            let to = match action {
                "start" => TaskState::UnderWay,
                "wait" => TaskState::Waiting,
                _ => TaskState::Open,
            };
            let waiting_on = text("waiting_on").unwrap_or_default();
            let now_is = tasks::set_state(state, person, agent, &list, &task, to, &waiting_on).await.map_err(said)?;
            (now_is, list)
        }
        "patch" => {
            let (task, list) = task_named(state, caller, args).await?;
            let (landed, final_solution) = (text("note").unwrap_or_default(), text("final").unwrap_or_default());
            let patching =
                tasks::Patching { landed: &landed, final_solution: &final_solution, agreed_in: args["agreed"].as_i64() };
            let patched = tasks::patch(state, person, agent, &list, &task, patching).await.map_err(said)?;
            (patched, list)
        }
        "done" | "drop" => {
            let (task, list) = task_named(state, caller, args).await?;
            let outcome = if action == "done" { TaskOutcome::Done } else { TaskOutcome::Dropped };
            let note = text("note").unwrap_or_default();
            if note.trim().is_empty() {
                return Err(match outcome {
                    TaskOutcome::Done => "Say what landed (`note`): the commits, where it is, what is left.".into(),
                    TaskOutcome::Dropped => "Say why it is dropped, and who decided (`note`).".into(),
                });
            }
            let review = text("review");
            let closed = tasks::close(
                state,
                person,
                agent,
                &list,
                &task,
                tasks::Closing { outcome, note: &note, review: review.as_deref(), place: caller.place },
            )
            .await
            .map_err(said)?;
            (closed, list)
        }
        "" => return Err("Say what to do (`action`): add, edit, move, start, wait, open, patch, done or drop.".into()),
        other => {
            return Err(format!("There is no action {other}: add, edit, move, start, wait, open, patch, done or drop."));
        }
    };
    let (task, list) = changed;
    let who = handles(state).await?;
    let open = tasks::open(&state.db, &list).await.map_err(failed)?;
    Ok(json!({
        "task": shown(&task, &list, &who, false),
        "list": list.name(),
        "open_in_list": open.len(),
        "first": open.first().map(|t| json!({ "task": t.id, "rank": t.rank, "title": t.title, "cite": cited(t, &list) })),
    }))
}

/// `tasks`: the open tasks of a list in their order, or of every list the person the agent works for sees; the latest
/// closed ones with `closed`; one task whole with `task`.
pub async fn tasks(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let who = handles(state).await?;
    if !args["task"].is_null() {
        let (task, list) = task_named(state, caller, args).await?;
        return Ok(json!({ "task": shown(&task, &list, &who, true) }));
    }
    let closed = args["closed"].as_bool().unwrap_or(false);
    let lists = match args["list"].as_str().map(str::trim).filter(|l| !l.is_empty()) {
        Some(given) => {
            let list = list_named(state, given).await?;
            if !tasks::may_see(&caller.asker, &list) {
                return Err(format!("{} cannot see {}, so neither can you for them.", caller.asker.display_name, list.name()));
            }
            vec![list]
        }
        None => tasks::lists_for(&state.db, &caller.asker).await.map_err(failed)?,
    };
    let limit = args["limit"].as_u64().map_or(tasks::CLOSED_SHOWN, |n| n.clamp(1, 200) as usize);
    let mut shown_lists = Vec::new();
    for list in &lists {
        let found = if closed {
            tasks::closed(&state.db, list, limit).await.map_err(failed)?
        } else {
            tasks::open(&state.db, list).await.map_err(failed)?
        };
        // (Every list asked for by name shows, empty or not; of all lists, those with tasks.)
        if found.is_empty() && lists.len() > 1 && list.channel().is_some() {
            continue;
        }
        shown_lists.push(json!({
            "list": list.name(),
            "may_rank": tasks::may_rank(&caller.asker, list),
            "tasks": found.iter().map(|t| shown(t, list, &who, false)).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({ "closed": closed, "lists": shown_lists }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Named, named};

    #[test]
    fn a_task_is_named_by_its_identifier_in_any_case_or_its_link_and_a_number_is_said_as_one() {
        let id = || Some(Named::Id("k3j9x0aq2m7b".to_owned()));
        for given in [
            "k3j9x0aq2m7b",
            " K3J9X0AQ2M7B ",
            "`k3j9x0aq2m7b`",
            "/?t=k3j9x0aq2m7b",
            "[k3j9x0aq2m7b](/?t=k3j9x0aq2m7b), rank 2 in #team: The search",
            "https://polybius.example/?w=team&t=K3J9X0AQ2M7B#top",
        ] {
            assert_eq!(named(&json!(given)), id(), "{given}");
        }
        for (given, number) in [(json!(31), 31), (json!("31"), 31), (json!("#31"), 31), (json!("/?t=7"), 7)] {
            assert_eq!(named(&given), Some(Named::Number(number)), "{given}");
        }
        for nothing in [json!(""), json!("  "), json!(null), json!(true), json!("/?t=")] {
            assert_eq!(named(&nothing), None, "{nothing}");
        }
    }
}
