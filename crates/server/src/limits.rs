//! The usage limits of the Claude account each agent working through Claude Code is signed in with, for the heads (who
//! set up the agents), in its card of Settings → Agents: the 5-hour window, the week's for all models and the week's
//! for a model, each with the share used and when it starts again. Claude Code reports them itself (its `/usage`, which
//! asks Anthropic and never the model, so it costs nothing), contained in the agent's folder as for signing in (see
//! `work::claude_with_folder`): Polybius never reads the agent's sign-in. An answer is kept a few minutes, so a page
//! opened again does not ask anew.

use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentLimits, Id, UsageLimit, access::Act};
use serde_json::Value;

use crate::{
    AppState,
    agents::{Backend, agent_by_id, config_of, state_for},
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult},
};

/// How long an answer is kept.
const KEPT: Duration = Duration::from_secs(5 * 60);

/// The answers kept, by agent: when each was asked, and what it said.
static KEPT_ANSWERS: LazyLock<tokio::sync::Mutex<HashMap<Id, (Instant, AgentLimits)>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

/// Forgets what was kept of the agent's limits (signed in or out: its account may be another).
pub async fn forget(agent: Id) {
    KEPT_ANSWERS.lock().await.remove(&agent);
}

/// `GET /api/agents/{id}/limits`: the usage limits of the agent's Claude account (a head).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<AgentLimits>> {
    crate::access::require_role(&me, Act::ManageAgent)?;
    let agent = agent_by_id(&state, id).await?;
    let kind = crate::harness::setting::of(&state.db, Some(agent.id)).await.kind();
    let backend = config_of(&state.db, &agent).await.map(|a| a.backend).filter(|_| kind == crate::harness::Kind::ClaudeCode);
    let Some(Backend::ClaudeCode { bin, .. }) = backend else {
        return Err(ApiError::BadRequest(
            "The agent does not work through Claude Code: it has no Claude account's limits.".into(),
        ));
    };
    // (One question at a time: a page opened twice waits for the first answer, and takes it.)
    let mut kept = KEPT_ANSWERS.lock().await;
    if let Some((at, limits)) = kept.get(&agent.id)
        && at.elapsed() < KEPT
    {
        return Ok(Json(limits.clone()));
    }
    let own = state_for(&state, agent.id).await;
    let (mut limits, account) =
        tokio::join!(ask(&bin, &own.layout, &agent.username), crate::work::claude_account(&bin, &own.layout, &agent.username));
    limits.account = account;
    kept.insert(agent.id, (Instant::now(), limits.clone()));
    Ok(Json(limits))
}

/// Asks Claude Code, contained in the agent's folder, for its account's usage (`/usage`, which never asks the model).
async fn ask(bin: &str, layout: &crate::layout::Layout, agent: &str) -> AgentLimits {
    let asked = now();
    let args = ["-p", "/usage", "--output-format", "json", "--no-session-persistence", "--strict-mcp-config"];
    let command = crate::work::claude_with_folder(bin, layout, agent, &args);
    let answer = match command {
        Ok(mut command) => match tokio::time::timeout(Duration::from_secs(45), command.output()).await {
            Ok(Ok(output)) => serde_json::from_slice::<Value>(&output.stdout).map_err(|_| {
                last_line(&String::from_utf8_lossy(&output.stderr)).unwrap_or("Claude Code gave no answer.").to_owned()
            }),
            Ok(Err(e)) => Err(format!("Claude Code could not be started ({e}).")),
            Err(_) => Err("Claude Code did not answer in time.".to_owned()),
        },
        Err(e) => Err(e),
    };
    match answer {
        Ok(answer) => {
            let text = answer["result"].as_str().unwrap_or_default();
            let limits = read_limits(text, asked);
            let problem =
                limits.is_empty().then(|| last_line(text).unwrap_or("Claude Code reports no usage limits.").to_owned());
            AgentLimits { limits, problem, asked, account: None }
        }
        Err(problem) => AgentLimits { limits: Vec::new(), problem: Some(problem), asked, account: None },
    }
}

/// A text's last line that says something.
fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|l| !l.is_empty())
}

/// The limits in what Claude Code's `/usage` says, one a line: `Current session: 2% used · resets Nov 27, 4:59pm (UTC)`,
/// `Current week (all models): 26% used · resets Nov 30, 8:59am (UTC)`, `Current week (Fable): 0% used · …`. `now`
/// places a date given without its year.
fn read_limits(text: &str, now: i64) -> Vec<UsageLimit> {
    static LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^Current (session|week)(?: \(([^)]+)\))?: (\d+(?:\.\d+)?)% used(?: · resets (.+))?$")
            .expect("a pattern")
    });
    text.lines()
        .filter_map(|line| {
            let found = LINE.captures(line.trim())?;
            let scope = found.get(2).map(|m| m.as_str().trim());
            let (window, model) = match (&found[1], scope) {
                ("session", _) => ("session", None),
                ("week", None | Some("all models")) => ("week", None),
                ("week", Some(model)) => ("model", Some(model.to_owned())),
                _ => return None,
            };
            let used: f64 = found[3].parse().ok()?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let used = used.round().clamp(0.0, 1000.0) as u32;
            let resets = found.get(4).and_then(|m| reset_time(m.as_str(), now));
            Some(UsageLimit { window: window.to_owned(), model, used, resets })
        })
        .collect()
}

/// When a window starts again, from Claude Code's words (`Nov 30, 8:59am (UTC)`, `4:59pm (Europe/Paris)`, the date left
/// out for today), in milliseconds since 1970: the next such moment from `now` when no year is given.
fn reset_time(words: &str, now: i64) -> Option<i64> {
    static WORDS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:([A-Z][a-z]{2}) (\d{1,2}),? )?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(([^)]+)\)$")
            .expect("a pattern")
    });
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let found = WORDS.captures(words.trim())?;
    let zone = jiff::tz::TimeZone::get(found[6].trim()).ok()?;
    let today = jiff::Timestamp::from_millisecond(now).ok()?.to_zoned_datetime(zone.clone());
    let mut hour: i8 = found[3].parse().ok()?;
    if !(1..=12).contains(&hour) {
        return None;
    }
    hour = hour % 12 + if &found[5] == "pm" { 12 } else { 0 };
    let minute: i8 = found.get(4).map_or(Some(0), |m| m.as_str().parse().ok())?;
    let at = |date: jiff::civil::Date| -> Option<i64> {
        let time = jiff::civil::Time::new(hour, minute, 0, 0).ok()?;
        Some(date.to_datetime(time).to_zoned_datetime(zone.clone()).ok()?.timestamp().as_millisecond())
    };
    match (found.get(1), found.get(2)) {
        (Some(month), Some(day)) => {
            let month = i8::try_from(MONTHS.iter().position(|m| *m == month.as_str())? + 1).ok()?;
            let day: i8 = day.as_str().parse().ok()?;
            // (This year's, or next year's when this year's is long past: a reset is never far behind.)
            let this = at(jiff::civil::Date::new(today.year(), month, day).ok()?)?;
            if this < now - 31 * 86_400_000 {
                at(jiff::civil::Date::new(today.year() + 1, month, day).ok()?)
            } else {
                Some(this)
            }
        }
        _ => {
            let this = at(today.date())?;
            if this < now { at(today.date().tomorrow().ok()?) } else { Some(this) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-27 12:13 UTC.
    const NOW: i64 = 1_795_781_580_000;

    fn ms(text: &str) -> i64 {
        text.parse::<jiff::Timestamp>().expect("a moment").as_millisecond()
    }

    #[test]
    fn the_windows_are_read_from_what_claude_code_says() {
        let said = "You are currently using your subscription to power your Claude Code usage\n\n\
                    Current session: 2% used · resets Nov 27, 4:59pm (UTC)\n\
                    Current week (all models): 26% used · resets Nov 30, 8:59am (UTC)\n\
                    Current week (Fable): 0% used · resets Nov 30, 9am (UTC)\n\n\
                    What's contributing to your usage?\n  83%  Start fresh when you switch tasks";
        assert_eq!(
            read_limits(said, NOW),
            [
                UsageLimit { window: "session".into(), model: None, used: 2, resets: Some(ms("2026-11-27T16:59:00Z")) },
                UsageLimit { window: "week".into(), model: None, used: 26, resets: Some(ms("2026-11-30T08:59:00Z")) },
                UsageLimit {
                    window: "model".into(),
                    model: Some("Fable".into()),
                    used: 0,
                    resets: Some(ms("2026-11-30T09:00:00Z")),
                },
            ]
        );
        assert!(read_limits("/usage is only available for subscription plans.", NOW).is_empty());
    }

    #[test]
    fn a_reset_is_placed_after_now() {
        // (Without a date: today, or tomorrow once past; a date early in the year, next year's.)
        assert_eq!(reset_time("4:59pm (UTC)", NOW), Some(ms("2026-11-27T16:59:00Z")));
        assert_eq!(reset_time("9am (UTC)", NOW), Some(ms("2026-11-28T09:00:00Z")));
        assert_eq!(reset_time("Jan 2, 12am (UTC)", NOW), Some(ms("2027-01-02T00:00:00Z")));
        assert_eq!(reset_time("Nov 30, 12pm (Europe/Paris)", NOW), Some(ms("2026-11-30T11:00:00Z")));
        assert_eq!(reset_time("soon", NOW), None);
    }
}
