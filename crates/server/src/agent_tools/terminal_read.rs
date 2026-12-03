//! `terminal`: the agent reads one of the server's terminals, when an admin lets it. The terminals are the admins'
//! alone (see `crate::terminal`) and stay out of the agent's reach: whether the agent may read them is a setting of
//! its own, an admin's (see `server_read::reads_terminals_for`), with no card. Let, each call names a terminal, open or
//! ended (one whose shell ended, kept as it last was until an admin deletes it; the one used last, if it names none),
//! how many of its last lines and why, and answers one snapshot of them, as plain text as the terminal shows them, its
//! secret-looking values hidden as reading the server hides them (see `server_read::redact`): no live stream, no
//! keystroke; an ended terminal's says when it ended. Not let, or terminals off, or none kept, it is refused. 200 reads
//! at most in a piece of work. Each read is logged, never what the terminal showed, and kept among the agent's latest
//! calls (see `server_read`).

use std::sync::Arc;

use serde_json::{Value, json};

use super::{Caller, Calls, held, time};
use crate::{
    AppState,
    terminal::{Picked, READ_DEFAULT, READ_MAX, Snapshot, Terminals, Unpicked},
};

/// How many reads a piece of work may make.
const MAX_READS: usize = 200;

/// The longest reason recorded, in characters.
const MAX_REASON: usize = 500;

/// What the agent is told of the tool, when terminals are on.
pub(super) const TOLD: &str = " `terminal` reads one of the server's terminals, if an admin lets you (else it is \
    refused, and you ask in words for what you need): one read-only snapshot of its last lines at each call, its secret-looking values hidden, with no card. Say why (`reason`, which \
    is recorded). A terminal whose shell ended (it exited, or Polybius restarted) stays readable, as it last was, until \
    an admin deletes it. Read one only when the request needs what it shows, and never pass on a secret you read \
    there.";

/// `terminal`: the agent reads a terminal of `terminals`, if an admin lets it.
pub(super) async fn terminal(
    state: &AppState,
    caller: &Caller,
    calls: &Calls,
    arguments: &Value,
    terminals: &Arc<Terminals>,
) -> Result<Value, String> {
    if !terminals.enabled() {
        return Err("There is no terminal on this server: terminals are not turned on.".into());
    }
    if !crate::server_read::reads_terminals_for(state, &caller.agent, &caller.asker).await {
        return Err("An admin does not let you read the server's terminals. If you need what one shows, ask the person \
                    you work for to paste it, or an admin to let you read terminals in your settings."
            .into());
    }
    let reason = arguments["reason"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if reason.is_empty() {
        return Err("Say why you need to read the terminal (`reason`): it is recorded with the read.".into());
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
    let ended = picked.ended_at.is_some();
    let shown = format!("{}{}, last {lines} lines: {reason}", picked.name, if ended { " (ended)" } else { "" });
    read(state, caller, calls, terminals, &picked, lines, &shown).await
}

/// The terminal `picked`, read: its last `lines` lines, its secrets hidden, recorded (`shown`: what is recorded of the
/// call).
async fn read(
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
        if *read >= MAX_READS {
            return Err(format!("You read a terminal {MAX_READS} times in this piece of work: go on without it."));
        }
        *read += 1;
    }
    let Some(snapshot) = terminals.snapshot(id, lines) else {
        return Err(format!("{name} was closed or deleted, so there is nothing to read."));
    };
    let text = crate::server_read::redact(&snapshot.text);
    // (What it showed is never logged: it may hold a secret.)
    tracing::info!(
        "{} was given {} lines of {name} (terminal {id}), as an admin lets it, for {}",
        caller.agent.username,
        snapshot.lines,
        caller.asker.username
    );
    crate::server_read::record_terminal(state, caller, shown, "read", text.len() as u64).await;
    let mut answer = json!({
        "terminal": snapshot.name,
        "taken": time(snapshot.at, true),
        "lines": snapshot.lines,
        "text": text,
        "note": "One read-only snapshot, as an admin lets you: secret-looking values are hidden. Never pass on a \
                 secret it shows.",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;
    use polybius_protocol::Id;
    use crate::agent_tools::tests::{caller, workspace};

    #[tokio::test]
    async fn an_agent_reads_a_terminal_only_when_an_admin_lets_it() {
        let (state, data, users) = workspace("terminal").await;
        let agent = users[3].id;
        let calls = Arc::new(Calls::default());
        let ada_here = Caller { place: Some((c(1), None)), ..caller(&users, 0) };
        let bo_here = Caller { place: Some((c(1), None)), ..caller(&users, 1) };
        let reason = json!({ "reason": "To see the deploy's error.", "lines": 20 });
        let let_it = |on: bool| {
            let (state, key) = (state.clone(), format!("agent_terminals_unasked_{agent}"));
            async move { crate::db::set_setting(&state.db, &key, on.then_some("1")).await.unwrap() }
        };
        let cards = || {
            let state = state.clone();
            async move {
                let conn = state.db.conn().await;
                let mut rows = conn.query("SELECT COUNT(*) FROM agent_requests", ()).await.unwrap();
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
            }
        };

        // Terminals off: refused.
        let off = Terminals::for_tests(false);
        let refused = terminal(&state, &ada_here, &calls, &reason, &off).await.unwrap_err();
        assert!(refused.starts_with("There is no terminal on this server"), "{refused}");
        // On, but not let: refused, with no card, whoever asks.
        let on = Terminals::for_tests(true);
        // (The token is put together as it prints, so the command shown does not hold it whole.)
        let id = on
            .open_running("printf 'GITHUB_TOKEN=ghp_%s%s\\nall %s\\n' abcdefghijklm nopqrstuvwxyz0123456789 done", "all done")
            .await;
        for who in [&ada_here, &bo_here] {
            let refused = terminal(&state, who, &calls, &reason, &on).await.unwrap_err();
            assert!(refused.starts_with("An admin does not let you read the server's terminals"), "{refused}");
        }
        assert_eq!(cards().await, 0, "nobody was asked");

        // Let: the call needs a reason, and a number of lines if it gives one.
        let_it(true).await;
        let refused = terminal(&state, &ada_here, &calls, &json!({ "reason": "  " }), &on).await.unwrap_err();
        assert!(refused.starts_with("Say why"), "{refused}");
        let zero = json!({ "reason": "x", "lines": 0 });
        assert!(terminal(&state, &ada_here, &calls, &zero, &on).await.unwrap_err().contains("`lines`"));
        let nowhere = json!({ "reason": "x", "session": "Terminal 5" });
        let refused = terminal(&state, &ada_here, &calls, &nowhere, &on).await.unwrap_err();
        assert_eq!(refused, "No terminal is called \"Terminal 5\". The server has: Terminal 1.");
        // The snapshot at once, its secrets hidden, with no card, whoever asks.
        for who in [&ada_here, &bo_here] {
            let got = terminal(&state, who, &calls, &reason, &on).await.unwrap();
            assert_eq!(got["terminal"].as_str(), Some("Terminal 1"));
            let text = got["text"].as_str().unwrap();
            assert!(text.lines().any(|l| l == "all done"), "{text}");
            assert!(text.lines().any(|l| l == "GITHUB_TOKEN=ghp_[redacted]") && !text.contains("ghp_abcdefghijklmnop"), "{text}");
        }
        assert_eq!(cards().await, 0, "no card was posted");
        // Every read is kept among the agent's latest calls, newest first, never what it showed.
        let recorded = crate::server_read::tests::recent_calls(&state, agent).await;
        let seen: Vec<(&str, &str, Id)> = recorded.iter().map(|c| (c.tool.as_str(), c.outcome.as_str(), c.asked_by)).collect();
        assert_eq!(seen, [("terminal", "read", users[1].id), ("terminal", "read", users[0].id)]);
        assert_eq!(recorded[0].arguments, "Terminal 1, last 20 lines: To see the deploy's error.");
        assert!(recorded.iter().all(|c| !c.arguments.contains("ghp_")));
        // Not let any more: refused again.
        let_it(false).await;
        assert!(terminal(&state, &ada_here, &calls, &reason, &on).await.is_err());

        on.close_for_tests(id).await;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_ended_terminal_is_read_as_an_open_one_until_it_is_deleted() {
        let (state, data, users) = workspace("terminal-ended").await;
        let agent = users[3].id;
        let calls = Arc::new(Calls::default());
        let ada_here = Caller { place: Some((c(1), None)), ..caller(&users, 0) };
        let reason = json!({ "reason": "To see the build." });
        let on = Terminals::for_tests(true);
        let id = on.open_running("echo build-$((40 + 2)) failed; exit", "build-42").await;
        on.ended_for_tests(id).await;
        crate::db::set_setting(&state.db, &format!("agent_terminals_unasked_{agent}"), Some("1")).await.unwrap();

        // Its last lines, and when it ended; named as the agent was told it.
        let named = json!({ "reason": "To see the build.", "session": "Terminal 1 (ended)" });
        let got = terminal(&state, &ada_here, &calls, &named, &on).await.unwrap();
        assert!(got["text"].as_str().unwrap().lines().any(|l| l == "build-42 failed"), "{got}");
        assert!(got["ended"].as_str().unwrap().ends_with(" UTC"), "{got}");
        assert!(got["ended_note"].as_str().unwrap().contains("has ended"), "{got}");
        let recorded = crate::server_read::tests::recent_calls(&state, agent).await;
        assert_eq!(recorded[0].arguments, "Terminal 1 (ended), last 200 lines: To see the build.");

        // Deleted by an admin: gone for the agent too.
        on.close_for_tests(id).await;
        let refused = terminal(&state, &ada_here, &calls, &reason, &on).await.unwrap_err();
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
