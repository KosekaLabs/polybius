//! The agents' tools for tickets (see `tickets`): `ticket` adds, edits, moves, starts, holds and closes one, for the person
//! the agent works for, as Polybius's rules let that person; `tickets` lists them.

use std::collections::HashMap;

use polybius_protocol::{Id, Named, Ticket, TicketOutcome, TicketState, User};
use serde_json::{Value, json};

use super::{Caller, Target, failed, target};
use crate::{
    AppState,
    error::ApiError,
    tickets::{self, List},
};

/// How long a ticket's text shows in a list, at most (`tickets` with `ticket` shows it whole).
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
            tickets::list_of(&state.db, Some(channel.id)).await.map_err(said)
        }
        _ => Err("A list of tickets is a channel's (`#name`) or the workspace's (`workspace`): a direct conversation's \
                  requests go into the workspace's (which everyone sees), or into the channel they are about."
            .into()),
    }
}

/// What `given` names: a ticket's identifier, in any case, or a link to it (`/?t=<id>`, as `cite` gives it, or the whole
/// address), as the identifier; digits alone (`31`, `#31`), or a number, as a number. Nothing, if it is empty or no
/// identifier.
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
    // (A number is never a ticket's name, but maybe one it had before tickets had identifiers: see `tickets::renumbered`.)
    Named::parse(name)
}

/// The ticket a tool names by its identifier, with its list, if the person the agent works for sees it: one they do not
/// see is answered as one there is not, as the web's route does. A number is refused: if a ticket had it before tickets had
/// identifiers (and they see it), citing that ticket whole, so an agent that meant a rank sees it is another ticket.
async fn ticket_named(state: &AppState, caller: &Caller, args: &Value) -> Result<(Ticket, List), String> {
    let no_id = "Give the ticket's ID (`ticket`), as `tickets` shows it: letters and digits, never its rank.";
    let seen = async |id: Id| -> Result<Option<(Ticket, List)>, String> {
        let Some(ticket) = tickets::ticket(&state.db, id).await.map_err(said)? else { return Ok(None) };
        let Ok(list) = tickets::list_of(&state.db, ticket.channel_id).await else { return Ok(None) };
        Ok(tickets::may_see(&caller.asker, &list).then_some((ticket, list)))
    };
    let id = match named(&args["ticket"]) {
        None => return Err(no_id.into()),
        Some(Named::Id(id)) => id,
        Some(Named::Number(number)) => {
            let Some(id) = tickets::renumbered(&state.db, number).await.map_err(said)? else { return Err(no_id.into()) };
            let Some((ticket, list)) = seen(id).await? else { return Err(no_id.into()) };
            return Err(format!(
                "Ticket {number} is now {}. That is the ticket numbered {number} before tickets had IDs, which may not be the \
                 one you mean: a number is never a rank, so \"ticket {number}\" never names the ticket at rank {number} of a \
                 list. A ticket is named by its ID only: give this one's (`ticket`: \"{id}\") if it is the one, or read the \
                 list with `tickets` and give the ID of the ticket you mean.",
                tickets::cite(&ticket, &list)
            ));
        }
    };
    let Some((ticket, list)) = seen(id).await? else { return Err(format!("There is no ticket {id}.")) };
    of_its_channel(state, caller, &list).await?;
    Ok((ticket, list))
}

/// Refuses to change a channel's list of tickets the agent no longer works in (see `agent_tools::working_in`); the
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

/// A ticket as the tools show it (its text cut short in a list, unless `whole`).
fn shown(ticket: &Ticket, list: &List, who: &HashMap<Id, String>, whole: bool) -> Value {
    let name = |id: Id| who.get(&id).cloned().unwrap_or_else(|| "someone no longer here".to_owned());
    let mut text = ticket.text.clone();
    let cut = !whole && text.chars().count() > TEXT_IN_LIST;
    if cut {
        text = text.chars().take(TEXT_IN_LIST).collect::<String>() + "…";
    }
    let mut shown = json!({
        "ticket": ticket.id,
        "cite": tickets::cite(ticket, list),
        "list": list.name(),
        "title": ticket.title,
        "asked_by": name(ticket.asked_by),
        "asked": format!("{} UTC", crate::db::utc(ticket.created_at)),
    });
    if ticket.outcome.is_none() {
        shown["rank"] = json!(ticket.rank);
        shown["state"] = json!(ticket.state.as_str());
    }
    if !text.is_empty() {
        shown["text"] = json!(text);
    }
    if cut {
        shown["cut"] = json!(true);
    }
    if ticket.added_by != ticket.asked_by {
        shown["added_by"] = json!(name(ticket.added_by));
    }
    if let Some(message) = ticket.message_id {
        shown["message"] = json!(message);
    }
    if let Some(agent) = ticket.agent_id {
        shown["agent"] = json!(name(agent));
    }
    if ticket.state == TicketState::Waiting && ticket.outcome.is_none() {
        shown["waiting_on"] = json!(ticket.waiting_on);
    }
    if let Some(patch) = &ticket.patch {
        shown["patch"] = json!({
            "landed": patch.landed,
            "final": patch.final_solution,
            "by": name(patch.by),
            "at": format!("{} UTC", crate::db::utc(patch.at)),
            "agreed_in": patch.agreed_in,
        });
    }
    if let Some(outcome) = ticket.outcome {
        shown["outcome"] = json!(match outcome {
            TicketOutcome::Done => "done",
            TicketOutcome::Dropped => "dropped",
        });
        shown["closed_by"] = json!(ticket.closed_by.map(name));
        shown["closed"] = json!(ticket.closed_at.map(|at| format!("{} UTC", crate::db::utc(at))));
        if !ticket.note.is_empty() {
            shown["note"] = json!(ticket.note);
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

/// `ticket`: one ticket added, edited, moved, started, held, opened again, done or dropped.
pub async fn ticket(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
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
            if !tickets::may_see(person, &list) {
                return Err(format!("{} cannot see {}, so you cannot add to it for them.", person.display_name, list.name()));
            }
            of_its_channel(state, caller, &list).await?;
            let title = text("title").unwrap_or_default();
            let body = text("text").unwrap_or_default();
            // (The message it was asked in, only one the person sees.)
            let message = super::id_in(args, "message")?;
            if let Some(id) = message {
                super::lookups::message_for(state, caller, id).await?;
            }
            let adding = tickets::Adding {
                list: &list,
                title: &title,
                text: &body,
                rank: rank_of(args)?,
                message,
            };
            let added = tickets::add(state, person, agent, adding).await.map_err(said)?;
            (added, list)
        }
        "edit" => {
            let (ticket, list) = ticket_named(state, caller, args).await?;
            if args["title"].is_null() && args["text"].is_null() {
                return Err("Give its new `title`, its new `text`, or both.".into());
            }
            let (title, body) = (text("title"), text("text"));
            let edited =
                tickets::edit(state, person, agent, &list, &ticket, title.as_deref(), body.as_deref()).await.map_err(said)?;
            (edited, list)
        }
        "move" => {
            let (ticket, list) = ticket_named(state, caller, args).await?;
            let Some(rank) = rank_of(args)? else { return Err("Give its new rank (`rank`, 1: first).".into()) };
            let moved = tickets::move_to(state, person, agent, &list, &ticket, rank).await.map_err(said)?;
            (moved, list)
        }
        "start" | "wait" | "open" => {
            let (ticket, list) = ticket_named(state, caller, args).await?;
            let to = match action {
                "start" => TicketState::UnderWay,
                "wait" => TicketState::Waiting,
                _ => TicketState::Open,
            };
            let waiting_on = text("waiting_on").unwrap_or_default();
            let now_is = tickets::set_state(state, person, agent, &list, &ticket, to, &waiting_on).await.map_err(said)?;
            (now_is, list)
        }
        "patch" => {
            let (ticket, list) = ticket_named(state, caller, args).await?;
            let (landed, final_solution) = (text("note").unwrap_or_default(), text("final").unwrap_or_default());
            let agreed_in = super::id_in(args, "agreed")?;
            let patching = tickets::Patching { landed: &landed, final_solution: &final_solution, agreed_in };
            let patched = tickets::patch(state, person, agent, &list, &ticket, patching).await.map_err(said)?;
            (patched, list)
        }
        "done" | "drop" => {
            let (ticket, list) = ticket_named(state, caller, args).await?;
            let outcome = if action == "done" { TicketOutcome::Done } else { TicketOutcome::Dropped };
            let note = text("note").unwrap_or_default();
            if note.trim().is_empty() {
                return Err(match outcome {
                    TicketOutcome::Done => "Say what landed (`note`): the commits, where it is, what is left.".into(),
                    TicketOutcome::Dropped => "Say why it is dropped, and who decided (`note`).".into(),
                });
            }
            let review = text("review");
            let closed = tickets::close(
                state,
                person,
                agent,
                &list,
                &ticket,
                tickets::Closing { outcome, note: &note, review: review.as_deref(), place: caller.place },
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
    let (ticket, list) = changed;
    let who = handles(state).await?;
    let open = tickets::open(&state.db, &list).await.map_err(failed)?;
    Ok(json!({
        "ticket": shown(&ticket, &list, &who, false),
        "list": list.name(),
        "open_in_list": open.len(),
        "first": open.first().map(|t| json!({ "ticket": t.id, "rank": t.rank, "title": t.title, "cite": tickets::cite(t, &list) })),
    }))
}

/// `tickets`: the open tickets of a list in their order, or of every list the person the agent works for sees; the latest
/// closed ones with `closed`; one ticket whole with `ticket`.
pub async fn tickets(state: &AppState, caller: &Caller, args: &Value) -> Result<Value, String> {
    let who = handles(state).await?;
    if !args["ticket"].is_null() {
        let (ticket, list) = ticket_named(state, caller, args).await?;
        return Ok(json!({ "ticket": shown(&ticket, &list, &who, true) }));
    }
    let closed = args["closed"].as_bool().unwrap_or(false);
    let lists = match args["list"].as_str().map(str::trim).filter(|l| !l.is_empty()) {
        Some(given) => {
            let list = list_named(state, given).await?;
            if !tickets::may_see(&caller.asker, &list) {
                return Err(format!("{} cannot see {}, so neither can you for them.", caller.asker.display_name, list.name()));
            }
            vec![list]
        }
        None => tickets::lists_for(&state.db, &caller.asker).await.map_err(failed)?,
    };
    let limit = args["limit"].as_u64().map_or(tickets::CLOSED_SHOWN, |n| n.clamp(1, 200) as usize);
    let mut shown_lists = Vec::new();
    for list in &lists {
        let found = if closed {
            tickets::closed(&state.db, list, limit).await.map_err(failed)?
        } else {
            tickets::open(&state.db, list).await.map_err(failed)?
        };
        // (Every list asked for by name shows, empty or not; of all lists, those with tickets.)
        if found.is_empty() && lists.len() > 1 && list.channel().is_some() {
            continue;
        }
        shown_lists.push(json!({
            "list": list.name(),
            "may_rank": tickets::may_rank(&caller.asker, list),
            "tickets": found.iter().map(|t| shown(t, list, &who, false)).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({ "closed": closed, "lists": shown_lists }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use polybius_protocol::{Id, Named};

    use super::named;

    #[test]
    fn a_ticket_is_named_by_its_identifier_in_any_case_or_its_link_and_a_number_is_said_as_one() {
        let id = || Some(Named::Id(Id::constant("k3j9x0aq2m7b")));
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
        for nothing in [json!(""), json!("  "), json!(null), json!(true), json!("/?t="), json!("no-such-ticket")] {
            assert_eq!(named(&nothing), None, "{nothing}");
        }
    }
}
