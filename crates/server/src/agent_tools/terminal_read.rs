//! `terminal`: the agent reads one of the admin's terminals, once, when the admin approves it. The terminals are the
//! admin's alone (see `crate::terminal`) and stay out of the agent's reach: this tool only asks. Each call names a
//! terminal (the one the admin used last, if it names none) and how many of its last lines, with the agent's reason,
//! and puts them on a card for the admin alone to decide, whatever the approvals setting or the permission mode, and
//! whoever asked the agent's work (see `approvals::ask_terminal`; when someone else asked, the card says so, since what
//! the agent reads may reach them in its answer). The call waits for the answer, 10 minutes at most and no longer than
//! the work. Approved, it answers one snapshot of those lines, taken then, as plain text as the terminal shows them, for
//! this request alone: no live stream, no keystroke, nothing kept. Denied, unanswered, or the terminal closed meanwhile,
//! it answers a refusal. Terminals off, or none open, it refuses without asking. One request waits at a time in a piece
//! of work, and 20 at most are made in it. Each request and its outcome are logged, never what the terminal showed.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};

use super::{Caller, Calls, failed, held, time};
use crate::{
    AppState,
    approvals::{Place, TerminalAnswer, TerminalAsk},
    terminal::{READ_DEFAULT, READ_MAX, Terminals, Unpicked},
};

/// How long a request waits for the admin.
const WAIT: Duration = Duration::from_secs(10 * 60);

/// The longest a workspace tool's call waits for a person (Claude Code is told to wait that long, and a minute more).
pub const LONGEST_WAIT: Duration = WAIT;

/// How many requests a piece of work may make.
const MAX_ASKS: usize = 20;

/// The longest reason a card shows, in characters.
const MAX_REASON: usize = 500;

/// What the agent is told of the tool, when terminals are on.
pub(super) const TOLD: &str = " `terminal` asks the admin to let you read one of their terminals on the server, once: \
    say why (`reason`); a card puts it to the admin alone, your call waits for the answer (10 minutes at most), and an \
    approval gives you one read-only snapshot of its last lines. Ask only when the request needs what a terminal \
    shows, and never pass on a secret you read there.";

/// A request waiting for the admin, in a piece of work: forgotten when its call ends, however it ends.
struct Waiting<'a>(&'a Calls);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        held(&self.0.terminal_asks).1 = false;
    }
}

/// `terminal`: asks the admin to let the agent read a terminal of `terminals`, and answers its snapshot if they do.
pub(super) async fn terminal(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    arguments: &Value,
    terminals: &Arc<Terminals>,
) -> Result<Value, String> {
    terminal_with(state, caller, calls, arguments, terminals, WAIT).await
}

/// `terminal`, waiting `wait` at most for the admin.
async fn terminal_with(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    arguments: &Value,
    terminals: &Arc<Terminals>,
    wait: Duration,
) -> Result<Value, String> {
    if !terminals.enabled() {
        return Err("There is no terminal on this server: the admin has not turned terminals on.".into());
    }
    let reason = arguments["reason"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if reason.is_empty() {
        return Err("Say why you need to read the terminal (`reason`): the admin reads it on the card.".into());
    }
    let reason = if reason.chars().count() > MAX_REASON {
        format!("{}…", reason.chars().take(MAX_REASON - 1).collect::<String>())
    } else {
        reason
    };
    let lines = lines_in(&arguments["lines"])?;
    let session = match &arguments["session"] {
        Value::Null => None,
        Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => return Err("`session` names a terminal: its name (`Terminal 2`), its number or its id.".into()),
    };
    let (id, name) = terminals.pick(session.as_deref()).map_err(|unpicked| match unpicked {
        Unpicked::NoneOpen => "No terminal is open on the server now, so there is nothing to read: the admin opens one in \
                               Polybius. Ask them in words if you need it."
            .to_owned(),
        Unpicked::NoSuch(open) => {
            format!("No terminal called \"{}\" is open. Open now: {}.", session.as_deref().unwrap_or_default(), open.join(", "))
        }
    })?;
    // One request waits at a time, and a piece of work makes so many.
    let waiting = {
        let mut asks = held(&calls.terminal_asks);
        if asks.1 {
            return Err("Your request to read a terminal is still waiting for the admin: wait for its answer.".into());
        }
        if asks.0 >= MAX_ASKS {
            return Err(format!("You asked to read a terminal {MAX_ASKS} times in this piece of work: go on without it."));
        }
        *asks = (asks.0 + 1, true);
        Waiting(calls)
    };
    let place = place(state, caller).await?;
    let ask = TerminalAsk { id, name: name.clone(), lines, reason };
    let answer = crate::approvals::ask_terminal(state, &place, &ask, wait, calls.ending()).await;
    drop(waiting);
    let asker = &caller.asker.username;
    match answer {
        TerminalAnswer::Approved { request, by } => {
            let Some(snapshot) = terminals.snapshot(id, lines) else {
                tracing::info!("The agent's request {request} to read {name} was approved by {by}, but it was closed");
                return Err(format!("{name} was closed before {by} approved, so there is nothing to read."));
            };
            // (What it showed is never logged: it may hold a secret.)
            tracing::info!(
                "The agent was given {} lines of {name} (terminal {id}, request {request}), approved by {by}, for {asker}",
                snapshot.lines
            );
            let mut answer = json!({
                "terminal": snapshot.name,
                "taken": time(snapshot.at, true),
                "approved_by": by,
                "lines": snapshot.lines,
                "text": snapshot.text,
                "note": "One read-only snapshot, for this request: to read the terminal again, ask again. Never pass \
                         on a secret it shows.",
            });
            if snapshot.text.is_empty() {
                answer["note"] = json!("The terminal shows nothing yet.");
            }
            if snapshot.cut {
                answer["cut"] = json!("Older lines were left out: a snapshot holds 64 KB of text at most.");
            }
            if snapshot.full_screen {
                answer["full_screen"] = json!(
                    "A full-screen program (an editor, a pager, top…) is open in it now: its screen is not in the \
                     snapshot, only what was printed before it opened."
                );
            }
            Ok(answer)
        }
        TerminalAnswer::Denied { request, by } => {
            tracing::info!("The agent's request {request} to read {name} was denied by {by}, for {asker}");
            Err(format!(
                "{by} denied reading {name}. Go on without it and say so in your answer; do not ask again unless the \
                 admin asks you to."
            ))
        }
        TerminalAnswer::Expired => {
            tracing::info!("The agent's request to read {name} expired, for {asker}");
            Err(format!("The admin did not answer in time, so {name} was not read. Go on without it, or ask them in words."))
        }
        TerminalAnswer::Ended => Err("Your work ended before the admin answered, so the terminal was not read.".into()),
        TerminalAnswer::Unposted => Err("The request could not be put to the admin, so the terminal was not read.".into()),
    }
}

/// How many lines a call asks for: `READ_DEFAULT` when it does not say, `READ_MAX` at most.
fn lines_in(given: &Value) -> Result<usize, String> {
    let wrong = || "`lines` is a number of lines, 1 or more.".to_owned();
    let lines = match given {
        Value::Null => return Ok(READ_DEFAULT),
        Value::Number(n) => n.as_u64().ok_or_else(wrong)?,
        Value::String(s) => s.trim().parse::<u64>().map_err(|_| wrong())?,
        _ => return Err(wrong()),
    };
    if lines == 0 {
        return Err(wrong());
    }
    Ok(usize::try_from(lines).unwrap_or(READ_MAX).min(READ_MAX))
}

/// Where the agent works, for its card: the conversation of its piece of work (and its thread), or else the admin's own
/// conversation with it.
async fn place(state: &AppState, caller: &Caller) -> Result<Place, String> {
    let channel = match caller.place {
        Some((channel_id, _)) => crate::chat::channel_by_id(&state.db, channel_id).await.map_err(failed)?,
        None => None,
    };
    let (channel, thread_root) = match channel {
        Some(channel) => (channel, caller.place.and_then(|(_, thread)| thread)),
        None => {
            let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
            let admin = users
                .iter()
                .find(|u| u.is_admin && !u.is_agent)
                .ok_or("This workspace has no admin to ask, so the terminal cannot be read.")?;
            let _gate = state.writes.lock().await;
            (crate::chat::direct_between(state, admin.id, caller.agent.id).await.map_err(failed)?.0, None)
        }
    };
    Ok(Place { channel, thread_root, asker: caller.asker.clone(), agent: caller.agent.clone() })
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        extract::{Path, State},
    };
    use polybius_protocol::{Decide, Id, TerminalRead, User};

    use super::*;
    use crate::{
        agent_tools::tests::{caller, workspace},
        auth::CurrentUser,
        error::ApiError,
    };

    /// The newest request's card: its id, its conversation, its text and its state.
    async fn newest(state: &AppState) -> Option<(Id, Id, String, String)> {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT r.message_id, m.channel_id, m.body, r.state FROM agent_requests r JOIN messages m ON m.id = r.message_id
                 ORDER BY r.message_id DESC LIMIT 1",
                (),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap()?;
        Some((row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap(), row.get(3).unwrap()))
    }

    /// Waits for a new card waiting for an answer (newer than `after`): its id, its conversation and its text.
    async fn card_after(state: &AppState, after: Id) -> (Id, Id, String) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some((id, channel, body, now)) = newest(state).await
                && id > after
                && now == "pending"
            {
                return (id, channel, body);
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for a card");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn decide(
        state: &AppState,
        who: &User,
        id: Id,
        allow: bool,
    ) -> Result<polybius_protocol::PermissionRequest, ApiError> {
        crate::approvals::decide(State(state.clone()), CurrentUser(who.clone()), Path(id), Json(Decide { allow }))
            .await
            .map(|Json(request)| request)
    }

    #[tokio::test]
    async fn the_admin_alone_lets_the_agent_read_a_terminal_once() {
        let (state, data, users) = workspace("terminal").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let quick = Duration::from_millis(300);
        let calls = Arc::new(Calls::default());
        let ada_here = Caller { place: Some((1, None)), ..caller(&users, 0) };
        let bo_here = Caller { place: Some((1, None)), ..caller(&users, 1) };
        let reason = json!({ "reason": "To see why the build failed." });

        // Off: refused, and nobody is asked.
        let off = Terminals::for_tests(false);
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &off, quick).await.unwrap_err();
        assert!(refused.starts_with("There is no terminal on this server"), "{refused}");
        // On, with none open: said, without asking.
        let on = Terminals::for_tests(true);
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("No terminal is open on the server now"), "{refused}");
        // Open: the call needs a reason, and a number of lines if it gives one.
        let id = on.open_running("printf 'build \\033[31mfailed\\033[0m: code %s\\n' $((40 + 2))", "code 42").await;
        let refused = terminal_with(&state, &ada_here, &calls, &json!({ "reason": "  " }), &on, quick).await.unwrap_err();
        assert!(refused.starts_with("Say why"), "{refused}");
        let zero = json!({ "reason": "x", "lines": 0 });
        assert!(terminal_with(&state, &ada_here, &calls, &zero, &on, quick).await.unwrap_err().contains("`lines`"));
        let nowhere = json!({ "reason": "x", "session": "Terminal 5" });
        let refused = terminal_with(&state, &ada_here, &calls, &nowhere, &on, quick).await.unwrap_err();
        assert_eq!(refused, "No terminal called \"Terminal 5\" is open. Open now: Terminal 1.");
        assert!(newest(&state).await.is_none(), "nobody was asked");

        let ask = |who: &Caller, arguments: Value| {
            let (state, who, calls, on) = (state.clone(), who.clone(), calls.clone(), on.clone());
            tokio::spawn(async move { terminal_with(&state, &who, &calls, &arguments, &on, Duration::from_secs(30)).await })
        };

        // For Bo in #general, where the admin is: the card there names the terminal, the lines and why, and for whom.
        let asking = ask(&bo_here, json!({ "reason": "To see   why\nthe build failed.", "lines": 5000 }));
        let (card, channel, body) = card_after(&state, 0).await;
        assert_eq!(channel, 1);
        assert_eq!(
            body,
            "@ada: Claude asks to read your terminal (session \"Terminal 1\", last 2,000 lines), for Bo: To see why the \
             build failed.\nTerminal output may hold secrets (passwords, tokens, keys). What it reads may reach Bo in its \
             answer. Only the admin can approve or deny it, in Polybius."
        );
        let request = crate::chat::message_by_id(&state.db, card).await.unwrap().unwrap().permission.unwrap();
        assert_eq!(
            (request.deciders.as_str(), request.summary.as_str(), request.state.as_str(), request.decided_at),
            ("admin", "To see why the build failed.", "pending", None)
        );
        assert_eq!(request.terminal, Some(TerminalRead { session: "Terminal 1".into(), lines: 2000 }));
        // Neither Bo, who asked, nor the agent decides it; and one request waits at a time.
        assert!(matches!(decide(&state, bo, card, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(decide(&state, claude, card, true).await, Err(ApiError::Forbidden(_))));
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.contains("still waiting for the admin"), "{refused}");
        // The admin approves: the agent is given the terminal's end, once, as plain text.
        let decided = decide(&state, ada, card, true).await.unwrap();
        assert_eq!((decided.state.as_str(), decided.decided_by.as_deref()), ("allowed", Some("Ada")));
        assert!(decided.decided_at.is_some());
        let got = asking.await.unwrap().unwrap();
        assert_eq!((got["terminal"].as_str(), got["approved_by"].as_str()), (Some("Terminal 1"), Some("Ada")));
        let text = got["text"].as_str().unwrap();
        assert!(text.lines().any(|l| l == "build failed: code 42") && !text.contains('\x1b'), "{text}");
        assert!(got["taken"].as_str().unwrap().ends_with(" UTC") && got["note"].as_str().unwrap().contains("ask again"));
        assert!(matches!(decide(&state, ada, card, false).await, Err(ApiError::Conflict(_))));

        // For the admin, denied: a refusal.
        let asking = ask(&ada_here, reason.clone());
        let (card, _, body) = card_after(&state, card).await;
        assert!(
            body.starts_with(
                "@ada: Claude asks to read your terminal (session \"Terminal 1\", last 200 lines): To see why the build \
                 failed.\nTerminal output may hold secrets (passwords, tokens, keys). Only the admin"
            ),
            "{body}"
        );
        assert_eq!(decide(&state, ada, card, false).await.unwrap().state, "denied");
        let refused = asking.await.unwrap().unwrap_err();
        assert!(refused.starts_with("Ada denied reading Terminal 1."), "{refused}");

        // Unanswered in time: a refusal, and the card says it expired.
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("The admin did not answer in time"), "{refused}");
        let (expired, _, body, now) = newest(&state).await.unwrap();
        assert!(expired > card && now == "expired" && body.ends_with("Expired: nobody answered in time."), "{body}");
        assert!(matches!(decide(&state, ada, expired, true).await, Err(ApiError::Conflict(_))));

        // For Bo in #team, where the admin is not: the card goes to the admin's own conversation with the agent, saying
        // where and for whom, and nothing is posted in #team.
        let bo_team = Caller { place: Some((3, None)), ..caller(&users, 1) };
        let asking = ask(&bo_team, json!({ "reason": "To check the server.", "session": "terminal 1", "lines": "1" }));
        let (card, channel, body) = card_after(&state, expired).await;
        let direct = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap();
        assert_eq!(channel, direct.id);
        assert_eq!(
            body,
            "Claude asks to read your terminal (session \"Terminal 1\", last line), for Bo in #team: To check the \
             server.\nTerminal output may hold secrets (passwords, tokens, keys). What it reads may reach Bo in its \
             answer. Approve or deny it here."
        );
        let mut rows = state.db.conn().await.query("SELECT COUNT(*) FROM messages WHERE channel_id = 3", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 2, "nothing more in #team");
        // The work ends first: the request stops waiting, and expires.
        calls.end();
        let refused = asking.await.unwrap().unwrap_err();
        assert!(refused.starts_with("Your work ended before the admin answered"), "{refused}");
        assert_eq!(newest(&state).await.unwrap().3, "expired");
        assert!(matches!(decide(&state, ada, card, true).await, Err(ApiError::Conflict(_))));

        on.close_for_tests(id).await;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn lines_are_counted_within_bounds() {
        assert_eq!(lines_in(&Value::Null), Ok(READ_DEFAULT));
        assert_eq!(lines_in(&json!(50)), Ok(50));
        assert_eq!(lines_in(&json!("7")), Ok(7));
        assert_eq!(lines_in(&json!(1_000_000)), Ok(READ_MAX));
        assert!(lines_in(&json!(0)).is_err() && lines_in(&json!(-3)).is_err() && lines_in(&json!(true)).is_err());
    }
}
