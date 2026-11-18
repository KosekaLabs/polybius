//! `terminal`: the agent reads one of the server's terminals, once, when an admin approves it. The terminals are the
//! admins' alone (see `crate::terminal`) and stay out of the agent's reach: this tool only asks. Each call names a
//! terminal, open or ended (one whose shell ended, kept as it last was until an admin deletes it; the one used last,
//! if it names none) and how many of its last lines, with the agent's reason, and puts them on a card for an admin
//! alone to decide (whoever asked, if an admin, else the first admin), whatever the approvals setting or the permission
//! mode, and whoever asked the agent's work (see `approvals::ask_terminal`; when someone else asked, the card says so,
//! since what the agent reads may reach them in its answer). The call waits a few minutes for the answer (`QUICK`), and
//! no longer than the work. Approved then, it answers one snapshot of those lines, taken then, as plain text as the
//! terminal shows them, for this request alone: no live stream, no keystroke; an ended terminal's says when it ended.
//! Denied, or the terminal closed or deleted meanwhile, it answers a refusal. No answer by then, the card stays open
//! until an admin decides, whenever: the call answers that it still waits, and once an admin decides, the agent is told
//! where it asked (approved, the snapshot is taken then, its secret-looking values hidden, and given in the notice:
//! see `approvals::late`). Terminals off, or none kept, it refuses without asking. One request waits at a time in a
//! call, and 20 at most are made in a piece of work. Each request and its outcome are logged, never what the terminal
//! showed, and kept among the agent's latest calls (see `server_read`); a snapshot approved is kept with its request,
//! its secret-looking values hidden, for the agent's `requests` tool.
//!
//! When an admin lets the agent read terminals without asking (see `server_read::reads_terminals_for`: for an admin's
//! requests, or anyone's if an admin lets it), the snapshot is given at once, with no card, its secrets hidden as
//! reading the server hides them (see `server_read::redact`), 200 such reads at most in a piece of work.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};

use super::{Caller, Calls, failed, held, time};
use crate::{
    AppState,
    approvals::{Place, TerminalAnswer, TerminalAsk, last_lines},
    terminal::{Picked, READ_DEFAULT, READ_MAX, Snapshot, Terminals, Unpicked},
};

/// How long a request's call waits for a quick answer from the admin: past that, the card waits on, and the agent is
/// told when an admin decides.
const QUICK: Duration = Duration::from_secs(3 * 60);

/// The longest a workspace tool's call waits for a person (Claude Code is told to wait that long, and a minute more).
pub const LONGEST_WAIT: Duration = QUICK;

/// How many requests a piece of work may make.
const MAX_ASKS: usize = 20;

/// How many reads without asking a piece of work may make.
const MAX_UNASKED: usize = 200;

/// The longest reason a card shows, in characters.
const MAX_REASON: usize = 500;

/// What the agent is told of the tool, when terminals are on.
pub(super) const TOLD: &str = " `terminal` asks an admin to let you read one of the server's terminals, once: \
    say why (`reason`); a card puts it to an admin alone, your call waits a few minutes for the answer, and an \
    approval gives you one read-only snapshot of its last lines. If no admin answers by then, the card stays open: do \
    not ask again, carry on, and Polybius tells you when one decides (an approval brings the snapshot with it). A \
    terminal whose shell ended (it exited, or Polybius restarted) stays readable, as it last was, until an admin deletes \
    it. Ask only when the request needs what a terminal shows, and never pass on a secret you read there.";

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
    terminal_with(state, caller, calls, arguments, terminals, QUICK).await
}

/// `terminal`, waiting `wait` at most for the admin's answer.
async fn terminal_with(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    arguments: &Value,
    terminals: &Arc<Terminals>,
    wait: Duration,
) -> Result<Value, String> {
    if !terminals.enabled() {
        return Err("There is no terminal on this server: terminals are not turned on.".into());
    }
    let reason = arguments["reason"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if reason.is_empty() {
        return Err("Say why you need to read the terminal (`reason`): the admin asked reads it on the card.".into());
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
    let picked = terminals.pick(session.as_deref()).map_err(|unpicked| match unpicked {
        Unpicked::NoneKept => "No terminal is open or kept on the server now, so there is nothing to read: an admin \
                               opens one in Polybius. Ask them in words if you need it."
            .to_owned(),
        Unpicked::NoSuch(kept) => {
            format!(
                "No terminal is called \"{}\". The server has: {}.",
                session.as_deref().unwrap_or_default(),
                kept.join(", ")
            )
        }
    })?;
    let (id, name, ended) = (picked.id, picked.name.clone(), picked.ended_at.is_some());
    let shown = format!("{name}{}, last {lines} lines: {reason}", if ended { " (ended)" } else { "" });
    // Without asking, when an admin lets it, for this asker.
    if crate::server_read::reads_terminals_for(state, &caller.agent, &caller.asker).await {
        return unasked(state, caller, calls, terminals, &picked, lines, &shown).await;
    }
    // One request waits at a time, and a piece of work makes so many.
    let waiting = {
        let mut asks = held(&calls.terminal_asks);
        if asks.1 {
            return Err("Your request to read a terminal is still waiting for an admin: wait for its answer.".into());
        }
        if asks.0 >= MAX_ASKS {
            return Err(format!("You asked to read a terminal {MAX_ASKS} times in this piece of work: go on without it."));
        }
        *asks = (asks.0 + 1, true);
        Waiting(calls)
    };
    let place = place(state, caller).await?;
    let ask = TerminalAsk { id, name: name.clone(), ended, lines, reason };
    let answer = crate::approvals::ask_terminal(state, &place, &ask, wait, calls.ending()).await;
    drop(waiting);
    let asker = &caller.asker.username;
    match answer {
        TerminalAnswer::Approved { request, by } => {
            let Some(snapshot) = terminals.snapshot(id, lines) else {
                tracing::info!("The agent's request {request} to read {name} was approved by {by}, but it was closed");
                return Err(format!("{name} was closed or deleted before {by} approved, so there is nothing to read."));
            };
            // (What it showed is never logged: it may hold a secret.)
            tracing::info!(
                "{} was given {} lines of {name} (terminal {id}, request {request}), approved by {by}, for {asker}",
                caller.agent.username,
                snapshot.lines
            );
            let outcome = format!("approved by {by}");
            crate::server_read::record_terminal(state, caller, &shown, &outcome, snapshot.text.len() as u64).await;
            // (Kept for its `requests` tool, its secret-looking values hidden.)
            let kept = format!(
                "{} ({}, taken {})\n{}",
                snapshot.name,
                last_lines(snapshot.lines),
                time(snapshot.at, true),
                crate::server_read::redact(&snapshot.text)
            );
            crate::approvals::keep_result(&state.db, request, &kept).await;
            let mut answer = json!({
                "terminal": snapshot.name,
                "taken": time(snapshot.at, true),
                "approved_by": by,
                "lines": snapshot.lines,
                "text": snapshot.text,
                "note": "One read-only snapshot, for this request: to read the terminal again, ask again. Never pass \
                         on a secret it shows.",
            });
            say_what_it_is(&mut answer, &snapshot);
            Ok(answer)
        }
        TerminalAnswer::Denied { request, by } => {
            tracing::info!("The agent's request {request} to read {name} was denied by {by}, for {asker}");
            crate::server_read::record_terminal(state, caller, &shown, &format!("denied by {by}"), 0).await;
            Err(format!(
                "{by} denied reading {name}. Go on without it and say so in your answer; do not ask again unless an \
                 admin asks you to."
            ))
        }
        TerminalAnswer::Waiting { request, admin } => {
            tracing::info!("The agent's request {request} to read {name} waits for {admin}, for {asker}");
            crate::server_read::record_terminal(state, caller, &shown, "waiting", 0).await;
            Err(format!(
                "Still waiting for {admin}: the card stays open (request {request}), and Polybius tells you when an admin \
                 decides; approved, the snapshot comes with it. Do not ask again: carry on with other work, or end your \
                 turn. Your `requests` tool shows where it stands: {{\"request\": {request}}}."
            ))
        }
        TerminalAnswer::Ended { request } => Err(format!(
            "Your work ended before an admin answered: the card stays open (request {request}), and Polybius tells you \
             when an admin decides."
        )),
        TerminalAnswer::Unposted => Err("The request could not be put to an admin, so the terminal was not read.".into()),
    }
}

/// The terminal `picked`, read at once, without asking: its last `lines` lines, its secrets hidden, recorded (`shown`:
/// what is recorded of the call).
async fn unasked(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    terminals: &Arc<Terminals>,
    picked: &Picked,
    lines: usize,
    shown: &str,
) -> Result<Value, String> {
    let (id, name) = (picked.id, &picked.name);
    {
        let mut read = held(&calls.terminal_reads);
        if *read >= MAX_UNASKED {
            return Err(format!("You read a terminal {MAX_UNASKED} times in this piece of work: go on without it."));
        }
        *read += 1;
    }
    let Some(snapshot) = terminals.snapshot(id, lines) else {
        return Err(format!("{name} was closed or deleted, so there is nothing to read."));
    };
    let text = crate::server_read::redact(&snapshot.text);
    // (What it showed is never logged: it may hold a secret.)
    tracing::info!(
        "{} was given {} lines of {name} (terminal {id}) without asking, as an admin lets it, for {}",
        caller.agent.username,
        snapshot.lines,
        caller.asker.username
    );
    crate::server_read::record_terminal(state, caller, shown, "read without asking", text.len() as u64).await;
    let mut answer = json!({
        "terminal": snapshot.name,
        "taken": time(snapshot.at, true),
        "without_asking": true,
        "lines": snapshot.lines,
        "text": text,
        "note": "One read-only snapshot, given without asking as an admin lets you: secret-looking values are hidden. \
                 Never pass on a secret it shows.",
    });
    say_what_it_is(&mut answer, &snapshot);
    Ok(answer)
}

/// Adds to a snapshot's answer what the agent should know of it: that the terminal ended, and when (what it showed
/// last), that it shows nothing, that older lines were left out, that a full-screen program's screen is not in it.
fn say_what_it_is(answer: &mut Value, snapshot: &Snapshot) {
    if let Some(at) = snapshot.ended_at {
        answer["ended"] = json!(time(at, true));
        answer["ended_note"] = json!(
            "This terminal has ended (its shell exited, or Polybius stopped or restarted): this is what it showed \
             last, kept until an admin deletes it. Nothing runs in it any more."
        );
    }
    if snapshot.text.is_empty() {
        answer["note"] = json!("The terminal shows nothing yet.");
        if snapshot.ended_at.is_some() {
            answer["note"] = json!("The terminal showed nothing before it ended.");
        }
    }
    if snapshot.cut {
        answer["cut"] = json!("Older lines were left out: a snapshot holds 64 KB of text at most.");
    }
    if snapshot.full_screen {
        answer["full_screen"] = json!(if snapshot.ended_at.is_some() {
            "A full-screen program (an editor, a pager, top…) was open in it when it ended: its screen is not in the \
             snapshot, only what was printed before it opened."
        } else {
            "A full-screen program (an editor, a pager, top…) is open in it now: its screen is not in the snapshot, \
             only what was printed before it opened."
        });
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

/// Where the agent works, for its card: the conversation of its piece of work (and its thread), or else the asked admin's own
/// conversation with it.
async fn place(state: &AppState, caller: &Caller) -> Result<Place, String> {
    let channel = match caller.place {
        Some((channel_id, _)) => crate::chat::channel_by_id(&state.db, channel_id).await.map_err(failed)?,
        None => None,
    };
    let (channel, thread_root) = match channel {
        Some(channel) => (channel, caller.place.and_then(|(_, thread)| thread)),
        None => {
            let admin = crate::approvals::admin_to_ask(state, &caller.asker)
                .await
                .map_err(failed)?
                .ok_or("This server has no admin to ask, so the terminal cannot be read.")?;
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

    /// Held by the tests that post cards (see `approvals::CARDS_IN_TESTS`).
    use crate::approvals::CARDS_IN_TESTS as CARDS;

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
        let _cards = CARDS.lock().await;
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
        assert!(refused.starts_with("No terminal is open or kept on the server now"), "{refused}");
        // Open: the call needs a reason, and a number of lines if it gives one.
        let id = on.open_running("printf 'build \\033[31mfailed\\033[0m: code %s\\n' $((40 + 2))", "code 42").await;
        let refused = terminal_with(&state, &ada_here, &calls, &json!({ "reason": "  " }), &on, quick).await.unwrap_err();
        assert!(refused.starts_with("Say why"), "{refused}");
        let zero = json!({ "reason": "x", "lines": 0 });
        assert!(terminal_with(&state, &ada_here, &calls, &zero, &on, quick).await.unwrap_err().contains("`lines`"));
        let nowhere = json!({ "reason": "x", "session": "Terminal 5" });
        let refused = terminal_with(&state, &ada_here, &calls, &nowhere, &on, quick).await.unwrap_err();
        assert_eq!(refused, "No terminal is called \"Terminal 5\". The server has: Terminal 1.");
        assert!(newest(&state).await.is_none(), "nobody was asked");

        let ask = |who: &Caller, arguments: Value| {
            let (state, who, calls, on) = (state.clone(), who.clone(), calls.clone(), on.clone());
            tokio::spawn(async move { terminal_with(&state, &who, &calls, &arguments, &on, Duration::from_secs(30)).await })
        };

        // For Bo in #general, where the admin is: the card there names the terminal, the lines and why, and for whom.
        let asking = ask(&bo_here, json!({ "reason": "To see   why\nthe build failed.", "lines": 5000 }));
        let (card, channel, body) = card_after(&state, 0).await;
        let bos_card = card;
        assert_eq!(channel, 1);
        assert_eq!(
            body,
            "@ada: Claude asks to read a terminal on the server (session \"Terminal 1\", last 2,000 lines), for Bo: To see \
             why the build failed.\nTerminal output may hold secrets (passwords, tokens, keys). What it reads may reach Bo in its \
             answer. Only an admin can approve or deny it, in Polybius."
        );
        let request = crate::chat::message_by_id(&state.db, card).await.unwrap().unwrap().permission.unwrap();
        assert_eq!(
            (request.deciders.as_str(), request.summary.as_str(), request.state.as_str(), request.decided_at),
            ("admin", "To see why the build failed.", "pending", None)
        );
        assert_eq!(request.terminal, Some(TerminalRead { session: "Terminal 1".into(), lines: 2000, ended: false }));
        // Neither Bo, who asked, nor the agent decides it; and one request waits at a time.
        assert!(matches!(decide(&state, bo, card, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(decide(&state, claude, card, true).await, Err(ApiError::Forbidden(_))));
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.contains("still waiting for an admin"), "{refused}");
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
                "@ada: Claude asks to read a terminal on the server (session \"Terminal 1\", last 200 lines): To see why \
                 the build failed.\nTerminal output may hold secrets (passwords, tokens, keys). Only an admin"
            ),
            "{body}"
        );
        assert_eq!(decide(&state, ada, card, false).await.unwrap().state, "denied");
        let refused = asking.await.unwrap().unwrap_err();
        assert!(refused.starts_with("Ada denied reading Terminal 1."), "{refused}");

        // No answer while the call waits: it is told the card stays open, and the card waits on.
        crate::approvals::late::told_in_tests().clear();
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        let (late, _, body, now) = newest(&state).await.unwrap();
        assert!(refused.starts_with(&format!("Still waiting for Ada: the card stays open (request {late})")), "{refused}");
        assert!(late > card && now == "pending" && !body.contains("Expired"), "{body}");
        // Its own `requests` shows it waiting.
        let mine = |who: &Caller, arguments: Value| {
            let (state, who, calls) = (state.clone(), who.clone(), calls.clone());
            async move { crate::agent_tools::call(&state, &who, &calls, "requests", &arguments).await }
        };
        let listed = mine(&ada_here, json!({ "open": true })).await.unwrap();
        assert_eq!(listed["requests"][0]["request"], late);
        assert_eq!(listed["requests"][0]["state"], "waiting");
        assert_eq!(listed["requests"][0]["kind"], "terminal");
        assert_eq!(listed["requests"][0]["what"], "read Terminal 1, its last 200 lines");
        // Approved later: the snapshot is taken then, its secret-looking values hidden, and given in a notice where it
        // was asked; the agent's `requests` gives it again, for that request alone.
        let decided = crate::approvals::decide_with(&state, ada, late, true, &on).await.unwrap().0;
        assert_eq!(decided.state, "allowed");
        let told =
            crate::approvals::late::told_in_tests().iter().find(|(_, _, s)| s.contains(&format!("request {late} "))).cloned();
        let (agent, at, said) = told.expect("the agent is told");
        assert_eq!((agent, at), (claude.id, (1, None)));
        assert!(said.starts_with(&format!("Ada approved your request {late} to read Terminal 1, after your call")), "{said}");
        assert!(said.contains("build failed: code 42") && !said.contains('\x1b'), "{said}");
        let one = mine(&ada_here, json!({ "request": late })).await.unwrap();
        let snapshot = one["requests"][0]["snapshot"].as_str().unwrap();
        assert!(
            snapshot.starts_with("Terminal 1 (last ")
                && snapshot.contains(", taken ")
                && snapshot.contains("build failed: code 42"),
            "{snapshot}"
        );
        assert_eq!(
            (one["requests"][0]["state"].as_str(), one["requests"][0]["decided_by"].as_str()),
            (Some("approved"), Some("Ada"))
        );
        let listed = mine(&ada_here, json!({})).await.unwrap();
        assert!(listed["requests"][0]["snapshot"].as_str().unwrap().starts_with("Kept: ask for this request alone"));
        // (The one approved while its call waited keeps its snapshot too.)
        let cy_here = Caller { place: Some((3, None)), ..caller(&users, 2) };
        let first = mine(&cy_here, json!({ "request": bos_card })).await;
        assert!(first.unwrap_err().starts_with(&format!("You have no request {bos_card} that Cy can see")), "Bo's, not Cy's");
        let bos = mine(&bo_here, json!({ "request": bos_card })).await.unwrap();
        assert!(bos["requests"][0]["snapshot"].as_str().unwrap().contains("build failed: code 42"));
        assert!(matches!(decide(&state, ada, late, true).await, Err(ApiError::Conflict(_))));
        let last = late;

        // For Bo in #team, where the admin is not: the card goes to the admin's own conversation with the agent, saying
        // where and for whom, and nothing is posted in #team.
        let bo_team = Caller { place: Some((3, None)), ..caller(&users, 1) };
        let asking = ask(&bo_team, json!({ "reason": "To check the server.", "session": "terminal 1", "lines": "1" }));
        let (card, channel, body) = card_after(&state, last).await;
        let direct = crate::chat::direct_of(&state.db, claude.id, ada.id).await.unwrap().unwrap();
        assert_eq!(channel, direct.id);
        assert_eq!(
            body,
            "Claude asks to read a terminal on the server (session \"Terminal 1\", last line), for Bo in #team: To check \
             the server.\nTerminal output may hold secrets (passwords, tokens, keys). What it reads may reach Bo in its \
             answer. Approve or deny it here."
        );
        let mut rows = state.db.conn().await.query("SELECT COUNT(*) FROM messages WHERE channel_id = 3", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 2, "nothing more in #team");
        // The work ends first: the call stops waiting, the card waits on; denied later, the agent is told, where it
        // asked.
        calls.end();
        let refused = asking.await.unwrap().unwrap_err();
        assert!(
            refused.starts_with(&format!("Your work ended before an admin answered: the card stays open (request {card})")),
            "{refused}"
        );
        assert_eq!(newest(&state).await.unwrap().3, "pending");
        assert_eq!(decide(&state, ada, card, false).await.unwrap().state, "denied");
        let told =
            crate::approvals::late::told_in_tests().iter().find(|(_, _, s)| s.contains(&format!("request {card} "))).cloned();
        let (_, at, said) = told.expect("the agent is told");
        assert_eq!(at, (3, None));
        assert!(said.starts_with(&format!("Ada denied your request {card} to read Terminal 1, its last line.")), "{said}");

        on.close_for_tests(id).await;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_agent_let_reads_a_terminal_without_asking() {
        let _cards = CARDS.lock().await;
        let (state, data, users) = workspace("terminal-unasked").await;
        let agent = users[3].id;
        let quick = Duration::from_millis(300);
        let calls = Arc::new(Calls::default());
        let ada_here = Caller { place: Some((1, None)), ..caller(&users, 0) };
        let bo_here = Caller { place: Some((1, None)), ..caller(&users, 1) };
        let reason = json!({ "reason": "To see the deploy's error.", "lines": 20 });
        let on = Terminals::for_tests(true);
        // (The token is put together as it prints, so the command shown does not hold it whole.)
        let id = on
            .open_running("printf 'GITHUB_TOKEN=ghp_%s%s\\nall %s\\n' abcdefghijklm nopqrstuvwxyz0123456789 done", "all done")
            .await;
        let set = |key: &str, on: bool| {
            let (state, key) = (state.clone(), format!("{key}_{agent}"));
            async move { crate::db::set_setting(&state.db, &key, on.then_some("1")).await.unwrap() }
        };

        // Off: the card flow, as before (no answer while the call waits here).
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("Still waiting for Ada"), "{refused}");
        let (asked, _, _, _) = newest(&state).await.unwrap();

        // On, for the admin: the snapshot at once, no card, its secrets hidden.
        set("agent_terminals_unasked", true).await;
        let got = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap();
        assert_eq!((got["terminal"].as_str(), got["without_asking"].as_bool()), (Some("Terminal 1"), Some(true)));
        let text = got["text"].as_str().unwrap();
        assert!(text.lines().any(|l| l == "all done"), "{text}");
        assert!(text.lines().any(|l| l == "GITHUB_TOKEN=ghp_[redacted]") && !text.contains("ghp_abcdefghijklmnop"), "{text}");
        assert_eq!(newest(&state).await.unwrap().0, asked, "no card was posted");

        // For a member: the card flow still, unless an admin lets the agent work for anyone.
        let refused = terminal_with(&state, &bo_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("Still waiting for Ada"), "{refused}");
        let (asked, _, _, _) = newest(&state).await.unwrap();
        set("agent_server_read_anyone", true).await;
        assert_eq!(terminal_with(&state, &bo_here, &calls, &reason, &on, quick).await.unwrap()["without_asking"], true);
        assert_eq!(newest(&state).await.unwrap().0, asked, "no card was posted");

        // Every read is kept among the agent's latest calls, newest first, never what it showed.
        let recorded = crate::server_read::tests::recent_calls(&state, agent).await;
        let seen: Vec<(&str, &str, Id)> = recorded.iter().map(|c| (c.tool.as_str(), c.outcome.as_str(), c.asked_by)).collect();
        assert_eq!(
            seen,
            [
                ("terminal", "read without asking", users[1].id),
                ("terminal", "waiting", users[1].id),
                ("terminal", "read without asking", users[0].id),
                ("terminal", "waiting", users[0].id),
            ]
        );
        assert_eq!(recorded[0].arguments, "Terminal 1, last 20 lines: To see the deploy's error.");
        assert!(recorded.iter().all(|c| !c.arguments.contains("ghp_")));

        on.close_for_tests(id).await;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_ended_terminal_is_read_as_an_open_one_until_it_is_deleted() {
        let _cards = CARDS.lock().await;
        let (state, data, users) = workspace("terminal-ended").await;
        let agent = users[3].id;
        let quick = Duration::from_millis(300);
        let calls = Arc::new(Calls::default());
        let ada_here = Caller { place: Some((1, None)), ..caller(&users, 0) };
        let reason = json!({ "reason": "To see the build." });
        let on = Terminals::for_tests(true);
        let id = on.open_running("echo build-$((40 + 2)) failed; exit", "build-42").await;
        on.ended_for_tests(id).await;

        // With a card: it says the terminal ended (no answer while the call waits here).
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("Still waiting for Ada"), "{refused}");
        let (card, _, body, _) = newest(&state).await.unwrap();
        assert!(body.contains("(session \"Terminal 1\", ended, last 200 lines): To see the build."), "{body}");
        let request = crate::chat::message_by_id(&state.db, card).await.unwrap().unwrap().permission.unwrap();
        assert_eq!(request.terminal, Some(TerminalRead { session: "Terminal 1".into(), lines: 200, ended: true }));

        // Without asking: its last lines, and when it ended; named as the agent was told it.
        crate::db::set_setting(&state.db, &format!("agent_terminals_unasked_{agent}"), Some("1")).await.unwrap();
        let named = json!({ "reason": "To see the build.", "session": "Terminal 1 (ended)" });
        let got = terminal_with(&state, &ada_here, &calls, &named, &on, quick).await.unwrap();
        assert!(got["text"].as_str().unwrap().lines().any(|l| l == "build-42 failed"), "{got}");
        assert!(got["ended"].as_str().unwrap().ends_with(" UTC"), "{got}");
        assert!(got["ended_note"].as_str().unwrap().contains("has ended"), "{got}");
        let recorded = crate::server_read::tests::recent_calls(&state, agent).await;
        assert_eq!(recorded[0].arguments, "Terminal 1 (ended), last 200 lines: To see the build.");
        assert_eq!(newest(&state).await.unwrap().0, card, "no card was posted");

        // Deleted by an admin: gone for the agent too, and no one is asked.
        on.close_for_tests(id).await;
        let refused = terminal_with(&state, &ada_here, &calls, &reason, &on, quick).await.unwrap_err();
        assert!(refused.starts_with("No terminal is open or kept on the server now"), "{refused}");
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
