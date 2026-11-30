//! An agent's context: the window its model works in, the mark past which its session is compacted, and what stays
//! through a compaction. Each harness compacts its own context as it fills (Claude Code by itself; Polybius's own,
//! `harness::native::compact`), so a session goes on for as long as its agent works. What is Polybius's is written
//! here, once for both:
//!
//! - **The window** is the heads' setting for the agent (`agent_context_window_<id>`, in tokens), or automatic: what the
//!   harness says for its model at a turn's end, else what the model's name says (`by_model`).
//! - **The compaction mark** (`mark`): each turn reads the whole context again, so a long one costs on every message. A
//!   head sets for each agent the context past which its session is compacted (100,000 to 1,000,000 tokens by
//!   thousands, 250,000 until set). Polybius's own harness compacts at it by itself (`SessionSpec::compact_at`), and
//!   Claude Code's automatic compaction is set to it (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`, see `harness::claude_code`).
//!   When a session of a harness Polybius asks to compact (`harness::Kind::compact_command`: Claude Code) ends a turn
//!   with nothing left running and its context measured past the mark, Polybius asks it to compact now
//!   (`idle_compaction`), while nobody waits on it, with what its summary must keep (`FOCUS`).
//! - **A compaction** (`HarnessEvent::Compacted`, Claude Code's `compact_boundary`, which Polybius's own harness writes
//!   too) is read alike from both harnesses (`compacted`): the place's log keeps it, it is counted for the session
//!   (its `session` tool says how many, and when the last), and its agent shows "Compacting…" while it runs (see
//!   `harness::UnderWay`).
//! - **The requests open** for the session, as Polybius keeps them until each is answered (`pending`), are given back to
//!   its harness as it compacts (`{"gate":"requests"}` over the workspace tools' socket, answered by `requests` for the
//!   session the socket is): Polybius's own harness adds them to its summary, and Claude Code's `SessionStart` hook for
//!   a compaction (`polybius session-context SOCKET`, `session_context`) gives them back as context of the conversation
//!   that goes on, so no compaction loses which requests are open, where, and for whom.

use std::{
    collections::HashMap,
    io::{BufRead, Read, Write},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    ContextWindow, DEFAULT_IDLE_COMPACT, Id, IdleCompact, MAX_CONTEXT_WINDOW, MAX_IDLE_COMPACT, MIN_CONTEXT_WINDOW,
    MIN_IDLE_COMPACT, User, words::words,
};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    jobs::Seat,
};

/// A context window of a million tokens, as the current Claude models have.
pub const LONG_WINDOW: u64 = 1_000_000;
/// The window of a model Polybius does not know.
pub const DEFAULT_WINDOW: u64 = 200_000;

/// The window a model's name says: a million tokens for the current Claude models (Fable, Mythos; Opus and Sonnet from
/// 4.6; Haiku from 5; an alias such as `opus`; none, which is Claude Code's default; any `[1m]`), else 200,000.
pub fn by_model(model: Option<&str>) -> u64 {
    let Some(model) = model.map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty()) else { return LONG_WINDOW };
    if model.contains("[1m]") {
        return LONG_WINDOW;
    }
    let name = match model.find("claude-") {
        Some(at) => &model[at + "claude-".len()..],
        None => model.as_str(),
    };
    if ["opus", "sonnet", "haiku", "fable", "mythos", "best", "default", "opusplan"].contains(&name) {
        return LONG_WINDOW;
    }
    // A family, then its version: `opus-4-6`, `sonnet-5`, `haiku-4-5-20251001` (a date is no minor version).
    let version = |rest: &str| -> (u64, u64) {
        let mut parts = rest.split('-').map(|p| p.parse::<u64>().ok());
        let major = parts.next().flatten().unwrap_or(0);
        let minor = parts.next().flatten().filter(|m| *m < 100).unwrap_or(0);
        (major, minor)
    };
    let long = if name.starts_with("fable") || name.starts_with("mythos") {
        true
    } else if let Some(rest) = name.strip_prefix("opus-").or_else(|| name.strip_prefix("sonnet-")) {
        version(rest) >= (4, 6)
    } else if let Some(rest) = name.strip_prefix("haiku-") {
        version(rest) >= (5, 0)
    } else {
        false
    };
    if long { LONG_WINDOW } else { DEFAULT_WINDOW }
}

/// A number of tokens as the agent reads it, rounded to the thousand: `873,000`.
pub fn tokens_in_words(tokens: u64) -> String {
    let rounded = (tokens + 500) / 1000 * 1000;
    let digits = rounded.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// The window.

fn window_key(agent: Id) -> String {
    format!("agent_context_window_{agent}")
}

/// The heads' setting for the agent `agent`'s window: a number of tokens, or none for automatic.
pub async fn setting(state: &AppState, agent: Id) -> Option<u64> {
    let kept = crate::db::setting(&state.db, &window_key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok()).filter(|t| (MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(t))
}

/// What automatic means for the agent `agent` now: what its harness said last for a session of its, else what the
/// model it is configured with says.
async fn automatic(state: &AppState, agent: &User) -> u64 {
    if let Some(reported) = crate::rollover::reported_for(agent.id) {
        return reported;
    }
    let model = match crate::agents::config_of(&state.db, agent).await {
        Some(config) => match config.backend {
            crate::agents::Backend::ClaudeCode { model, .. } => model,
            crate::agents::Backend::Anthropic { model, .. } | crate::agents::Backend::OpenAi { model, .. } => Some(model),
        },
        _ => None,
    };
    by_model(model.as_deref())
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/context-window`: how large an agent's context window is (a head only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<ContextWindow>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(ContextWindow { tokens: setting(&state, agent.id).await, automatic: automatic(&state, &agent).await }))
}

/// `PUT /api/agents/{id}/context-window`: a head sets how large an agent's context window is, or automatic. It applies
/// at once, to the sessions running too.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<ContextWindow>,
) -> ApiResult<Json<ContextWindow>> {
    let agent = agent_for(&state, &me, id).await?;
    if form.tokens.is_some_and(|t| !(MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(&t)) {
        return Err(ApiError::BadRequest(
            words("A context window is from {min} to {max} tokens, or automatic.")
                .with("min", tokens_in_words(MIN_CONTEXT_WINDOW))
                .with("max", tokens_in_words(MAX_CONTEXT_WINDOW)),
        ));
    }
    let kept = form.tokens.map(|t| t.to_string());
    crate::db::set_setting(&state.db, &window_key(agent.id), kept.as_deref()).await?;
    let tokens = setting(&state, agent.id).await;
    crate::rollover::window_set(agent.id, tokens);
    let said = tokens.map_or_else(|| "automatic".to_owned(), |t| format!("{} tokens", tokens_in_words(t)));
    tracing::info!("{} set the context window of {} to {said}", me.username, agent.username);
    Ok(Json(ContextWindow { tokens, automatic: automatic(&state, &agent).await }))
}

// The compaction mark.

/// Where the heads' mark is kept for the agent `agent`. (Its key is the one it had as the mark its sessions rolled over
/// at once idle: the value means the same context, so it carried over as it was.)
fn mark_key(agent: Id) -> String {
    format!("agent_idle_rollover_{agent}")
}

/// Past how many tokens of context the agent `agent`'s sessions are compacted: the heads' setting, else
/// `DEFAULT_IDLE_COMPACT`.
pub async fn mark(state: &AppState, agent: Id) -> u64 {
    let kept = crate::db::setting(&state.db, &mark_key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok())
        .filter(|t| (MIN_IDLE_COMPACT..=MAX_IDLE_COMPACT).contains(t))
        .unwrap_or(DEFAULT_IDLE_COMPACT)
}

/// `GET /api/agents/{id}/idle-compact`: past how many tokens an agent's sessions are compacted (a head only).
pub async fn view_mark(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<IdleCompact>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(IdleCompact { tokens: mark(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/idle-compact`: a head sets past how many tokens an agent's sessions are compacted, by
/// thousands. It applies to the sessions running at their next idle turn's end, and to each harness as it next starts.
pub async fn edit_mark(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<IdleCompact>,
) -> ApiResult<Json<IdleCompact>> {
    let agent = agent_for(&state, &me, id).await?;
    if !(MIN_IDLE_COMPACT..=MAX_IDLE_COMPACT).contains(&form.tokens) || form.tokens % 1_000 != 0 {
        return Err(ApiError::BadRequest(
            words("Sessions are compacted from {min} to {max} tokens, by thousands.")
                .with("min", tokens_in_words(MIN_IDLE_COMPACT))
                .with("max", tokens_in_words(MAX_IDLE_COMPACT)),
        ));
    }
    crate::db::set_setting(&state.db, &mark_key(agent.id), Some(&form.tokens.to_string())).await?;
    crate::rollover::mark_set(agent.id, form.tokens);
    tracing::info!(
        "{} set the context {}'s sessions are compacted past to {} tokens",
        me.username,
        agent.username,
        form.tokens
    );
    Ok(Json(IdleCompact { tokens: form.tokens }))
}

// The sessions' compactions.

/// What Polybius keeps of a session's compactions: its harness, and how its compactions went.
#[derive(Debug, Clone)]
struct Session {
    /// The harness's id for the session: the same session resumed keeps what was kept of it.
    id: String,
    kind: crate::harness::Kind,
    /// How many times its context was compacted, and when last.
    count: u32,
    last_at: Option<i64>,
    /// The context it held when Polybius last asked it to compact, idle, until it compacts (see `idle_compaction`).
    asked_at: Option<u64>,
}

static SESSIONS: LazyLock<Mutex<HashMap<Seat, Session>>> = LazyLock::new(Default::default);

fn sessions() -> MutexGuard<'static, HashMap<Seat, Session>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How much more the context must hold than when Polybius last asked for a compaction that did not come, before it is
/// asked again (so a compaction that fails is not asked again at every turn's end: the harness's own compaction at the
/// mark stays).
const ASK_AGAIN_AFTER: u64 = 16_000;

/// A session of `kind` starts or resumes in `seat`, as its harness's session `session`: the same session resumed goes
/// on with what was kept of its compactions; another starts anew.
pub fn began(seat: Seat, session: &str, kind: crate::harness::Kind) {
    let mut all = sessions();
    match all.get_mut(&seat) {
        Some(kept) if kept.id == session => kept.kind = kind,
        _ => {
            all.insert(seat, Session { id: session.to_owned(), kind, count: 0, last_at: None, asked_at: None });
        }
    }
}

/// `seat`'s harness compacted its session's context (`trigger`: `auto` by itself, `manual` as asked), which held about
/// `before_tokens` tokens: counted, kept in the place's log and the server's, and what the session was told of its size
/// starts anew (see `rollover::compacted`). Both harnesses' compactions, resident or run once, come here.
pub async fn compacted(state: &AppState, seat: Seat, trigger: &str, before_tokens: u64) {
    crate::rollover::compacted(seat);
    if let Some(session) = sessions().get_mut(&seat) {
        session.count += 1;
        session.last_at = Some(crate::db::now());
        session.asked_at = None;
    }
    tracing::info!(
        "The agent {}'s session in channel {} compacted its context ({trigger}, about {before_tokens} tokens before)",
        seat.agent,
        seat.place.0
    );
    let agent = crate::auth::user_by_id(&state.db, seat.agent).await.ok().flatten();
    if let (Some(agent), Ok(Some(channel))) = (agent, crate::chat::channel_by_id(&state.db, seat.place.0).await) {
        let entry = crate::logbook::Entry::new(
            crate::logbook::kind::SESSION,
            &agent.display_name,
            compacted_words(trigger, before_tokens),
        );
        crate::logbook::write_in(state, &channel, seat.place.1, entry).await;
    }
}

/// What the log says of a compaction.
fn compacted_words(trigger: &str, before_tokens: u64) -> String {
    let before = tokens_in_words(before_tokens);
    if trigger == "manual" {
        format!(
            "Its session's context was compacted, as Polybius asked once it was idle past its mark (it held about {before} tokens)."
        )
    } else {
        format!("Its session's context was compacted by its harness as it filled (it held about {before} tokens).")
    }
}

/// What the `session` tool says of `seat`'s session's compactions: how many, and when the last (the server's time).
pub fn compactions(seat: Seat) -> Option<Value> {
    let all = sessions();
    let session = all.get(&seat)?;
    let last = session.last_at.map_or_else(|| json!("none yet"), |at| json!(format!("{} UTC", &crate::db::utc(at)[..16])));
    Some(json!({ "compactions": session.count, "last_compacted": last }))
}

/// What a session asked to compact is told to keep in its summary, besides what its harness keeps by itself.
pub const FOCUS: &str = "Keep, for the work to go on: every request still open (who asked, where, the message's id, \
    what you promised), the decisions taken and why, the files and branches you touched, the commands and jobs running \
    in the background (and how to check on them), the step you are at and the next one.";

/// A turn of `seat`'s session ended with nothing left running, its context last measured at `tokens` (none: not
/// measured since it began or compacted) and its agent's mark at `mark`: what to send it so that it compacts now, if
/// its harness is one Polybius asks to compact and it is past the mark (and was not asked already at about that
/// context). Marks it asked, if so.
pub fn idle_compaction(seat: Seat, tokens: Option<u64>, mark: u64) -> Option<String> {
    let mut all = sessions();
    let session = all.get_mut(&seat)?;
    let tokens = tokens.filter(|t| *t >= mark)?;
    if session.asked_at.is_some_and(|asked| tokens < asked + ASK_AGAIN_AFTER) {
        return None;
    }
    let command = session.kind.compact_command(FOCUS)?;
    session.asked_at = Some(tokens);
    Some(command)
}

/// What `idle_compaction` asked of `seat`'s session could not be sent: it may be asked again at its next idle turn's end.
pub fn unasked(seat: Seat) {
    if let Some(session) = sessions().get_mut(&seat) {
        session.asked_at = None;
    }
}

// The requests open.

/// What the server answers a harness over the workspace tools' socket (`{"gate":"requests"}`), for the session the
/// socket is (`caller`: its agent, its place): the requests it took that are not answered yet (see `pending`), oldest
/// first, each with its message's id, its place as the tools name it, who asked (`@username`), and since when (the
/// server's time, as everything put into an agent's context is stamped).
pub async fn requests(state: &AppState, caller: &crate::agent_tools::Caller) -> Value {
    let Some(place) = caller.place else { return json!({ "ok": true, "requests": [] }) };
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let channel = crate::chat::channel_by_id(&state.db, place.0).await.ok().flatten();
    let name = match &channel {
        Some(channel) => crate::agent_tools::place_name(state, channel, caller.agent.id).await,
        None => None,
    };
    let name = name.unwrap_or_else(|| format!("channel {}", place.0));
    let place_words = match place.1 {
        Some(thread) => format!("{name}, thread {thread}"),
        None => name,
    };
    let zone = jiff::tz::TimeZone::system();
    let listed: Vec<Value> = crate::pending::of(&state.db, caller.agent.id, place)
        .await
        .into_iter()
        .map(|pending| {
            let asker = users
                .iter()
                .find(|u| u.id == pending.asker)
                .map_or_else(|| format!("user {}", pending.asker), |u| format!("@{}", u.username));
            json!({
                "message": pending.message,
                "place": place_words,
                "asker": asker,
                "since": crate::whereabouts::in_zone(pending.at, &zone),
            })
        })
        .collect();
    json!({ "ok": true, "requests": listed })
}

/// The requests open, as the server lists them (`requests`: each with its message, its place, who asked and since
/// when), written for the agent: one line each.
pub fn open_requests(listed: &[Value]) -> String {
    if listed.is_empty() {
        return "None: Polybius lists no request open for you.".to_owned();
    }
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Null => "?".to_owned(),
        other => other.to_string(),
    };
    listed
        .iter()
        .map(|r| {
            format!(
                "- message {} in {}, from {}, open since {}",
                text(&r["message"]),
                text(&r["place"]),
                text(&r["asker"]),
                text(&r["since"])
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What Claude Code's `SessionStart` hook for a compaction answers, from the server's answer to `{"gate":"requests"}`
/// (none: it could not be asked): the requests open, as context of the conversation that goes on.
pub fn hook_output(answer: Option<&Value>) -> String {
    let said = match answer.filter(|a| a["ok"] == true) {
        Some(answer) => format!(
            "Your context was just compacted. The requests open for you, as Polybius lists them (answer each where it \
             was asked):\n{}",
            open_requests(answer["requests"].as_array().map(Vec::as_slice).unwrap_or_default())
        ),
        None => "Your context was just compacted, and Polybius could not list the requests open for you: read the \
                 latest messages where you work (`read`) to find those not answered yet."
            .to_owned(),
    };
    json!({ "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": said } }).to_string()
}

/// `polybius session-context SOCKET`: the hook Claude Code runs as a compaction ends (`SessionStart`, matcher
/// `compact`), in the agent's container. It asks the server for the requests open for the session over its workspace
/// tools' socket (`{"gate":"requests"}`), and answers Claude Code with them as context (`hook_output`).
pub fn session_context(socket: Option<&String>) -> mabe::Result<()> {
    // (What Claude Code says of the session, on the input, is not needed: the socket is the session's.)
    let mut input = String::new();
    let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut input);
    let answer = socket.and_then(|socket| {
        (|| -> std::io::Result<Value> {
            let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            writeln!(stream, "{}", json!({ "gate": "requests" }))?;
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line)?;
            serde_json::from_str(&line).map_err(std::io::Error::other)
        })()
        .ok()
    });
    println!("{}", hook_output(answer.as_ref()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Kind;

    #[test]
    fn a_models_name_says_its_window() {
        for long in [
            None,
            Some("claude-opus-5-5"),
            Some("claude-opus-4-6"),
            Some("claude-sonnet-4-6"),
            Some("claude-sonnet-5"),
            Some("claude-haiku-5-5"),
            Some("claude-fable-5-1"),
            Some("opus"),
            Some("sonnet[1m]"),
            Some("us.anthropic.claude-sonnet-5-5"),
        ] {
            assert_eq!(by_model(long), LONG_WINDOW, "{long:?}");
        }
        for short in [Some("claude-haiku-4-5"), Some("claude-opus-4-5-20251101"), Some("claude-3-5-sonnet"), Some("llama")] {
            assert_eq!(by_model(short), DEFAULT_WINDOW, "{short:?}");
        }
        assert_eq!(tokens_in_words(873_400), "873,000");
        assert_eq!(tokens_in_words(1_000_000), "1,000,000");
    }

    #[tokio::test]
    async fn only_a_head_sets_the_window_and_it_is_checked() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-window").await;
        let (head, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User, id: Id| view(State(state.clone()), CurrentUser(who.clone()), Path(id));
        let got = get(head, agent.id).await.unwrap().0;
        assert_eq!(got.tokens, None);
        assert!(got.automatic == LONG_WINDOW || got.automatic == DEFAULT_WINDOW);
        assert!(matches!(get(member, agent.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(get(head, member.id).await, Err(ApiError::NotFound(_))));
        let set = |who: &User, tokens: Option<u64>| {
            edit(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(ContextWindow { tokens, automatic: 0 }))
        };
        assert!(matches!(set(member, Some(500_000)).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(set(head, Some(50_000)).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(set(head, Some(2_000_000)).await, Err(ApiError::BadRequest(_))));
        assert_eq!(set(head, Some(370_000)).await.unwrap().0.tokens, Some(370_000));
        assert_eq!(set(head, Some(500_000)).await.unwrap().0.tokens, Some(500_000));
        assert_eq!(setting(&state, agent.id).await, Some(500_000));
        assert_eq!(set(head, None).await.unwrap().0.tokens, None);
        assert_eq!(setting(&state, agent.id).await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_sets_the_mark_its_sessions_are_compacted_past() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-mark").await;
        let (head, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User| view_mark(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        assert_eq!(get(head).await.unwrap().0.tokens, DEFAULT_IDLE_COMPACT);
        assert!(matches!(get(member).await, Err(ApiError::Forbidden(_))));
        let set = |who: &User, tokens: u64| {
            edit_mark(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(IdleCompact { tokens }))
        };
        assert!(matches!(set(member, 300_000).await, Err(ApiError::Forbidden(_))));
        for wrong in [99_000, 1_001_000, 300_500] {
            assert!(matches!(set(head, wrong).await, Err(ApiError::BadRequest(_))), "{wrong}");
        }
        assert_eq!(set(head, 123_000).await.unwrap().0.tokens, 123_000);
        assert_eq!(mark(&state, agent.id).await, 123_000);
        assert_eq!(get(head).await.unwrap().0.tokens, 123_000);
        // Kept where the mark its sessions rolled over at once idle was kept: a mark set before keeps its value.
        crate::db::set_setting(&state.db, &format!("agent_idle_rollover_{}", agent.id), Some("400000")).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, 400_000);
        // A value out of bounds kept somehow reads as the default.
        crate::db::set_setting(&state.db, &mark_key(agent.id), Some("5")).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, DEFAULT_IDLE_COMPACT);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Claude Code is asked to compact once idle past the mark, once for about that context; Polybius's own harness
    /// compacts at the mark by itself, and is never asked.
    #[test]
    fn an_idle_session_past_its_mark_is_asked_to_compact_once() {
        let seat = Seat::new((78_001, None), 78_004);
        assert_eq!(idle_compaction(seat, Some(300_000), 250_000), None, "no session kept there");
        began(seat, "c1", Kind::ClaudeCode);
        assert_eq!(idle_compaction(seat, None, 250_000), None, "not measured");
        assert_eq!(idle_compaction(seat, Some(200_000), 250_000), None, "below its mark");
        let command = idle_compaction(seat, Some(260_000), 250_000).expect("past its mark");
        assert_eq!(command, format!("/compact {FOCUS}"));
        assert!(command.contains("request still open") && command.contains("background"));
        assert_eq!(idle_compaction(seat, Some(265_000), 250_000), None, "asked already");
        assert!(idle_compaction(seat, Some(260_000 + ASK_AGAIN_AFTER), 250_000).is_some(), "asked again once it grew");
        // Not sent (the session was busy after all): asked again at its next idle turn's end.
        unasked(seat);
        assert!(idle_compaction(seat, Some(270_000), 250_000).is_some());
        // The same session resumed keeps that; another starts anew.
        began(seat, "c1", Kind::ClaudeCode);
        assert_eq!(idle_compaction(seat, Some(280_000), 250_000), None);
        began(seat, "c2", Kind::ClaudeCode);
        assert!(idle_compaction(seat, Some(280_000), 250_000).is_some());
        let native = Seat::new((78_002, None), 78_004);
        began(native, "n1", Kind::Polybius);
        assert_eq!(idle_compaction(native, Some(900_000), 250_000), None, "it compacts at the mark by itself");
    }

    #[tokio::test]
    async fn a_compaction_is_counted_and_logged() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-compacted").await;
        let seat = Seat::new((1, None), users[3].id);
        began(seat, "c1", Kind::ClaudeCode);
        assert_eq!(compactions(seat).unwrap()["compactions"], 0);
        assert_eq!(compactions(seat).unwrap()["last_compacted"], "none yet");
        assert!(idle_compaction(seat, Some(300_000), 250_000).is_some());
        compacted(&state, seat, "manual", 300_000).await;
        compacted(&state, seat, "auto", 880_400).await;
        let kept = compactions(seat).unwrap();
        assert_eq!(kept["compactions"], 2);
        assert!(kept["last_compacted"].as_str().unwrap().ends_with(" UTC"));
        // Compacted, it may be asked again at the mark.
        assert!(idle_compaction(seat, Some(300_000), 250_000).is_some());
        let channel = crate::chat::channel_by_id(&state.db, 1).await.unwrap().unwrap();
        let folder = crate::logbook::Book::of(&channel).folder(&state).unwrap();
        let logged: String =
            std::fs::read_dir(&folder).unwrap().map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap()).collect();
        assert!(logged.contains("as Polybius asked once it was idle past its mark (it held about 300,000 tokens)"), "{logged}");
        assert!(logged.contains("by its harness as it filled (it held about 880,000 tokens)"), "{logged}");
        assert!(logged.contains("· session · Claude"), "{logged}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The gate answers the requests open for the session the socket is (its agent, its place), and the hook gives
    /// them back as Claude Code reads a `SessionStart` hook's context.
    #[tokio::test]
    async fn the_gate_lists_the_sessions_open_requests_and_the_hook_gives_them_back() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-requests").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        crate::pending::accept(&state.db, 41, (1, None), bo.id, agent.id).await;
        crate::pending::accept(&state.db, 42, (1, None), ada.id, agent.id).await;
        // Another place's, and another agent's, are not this session's.
        crate::pending::accept(&state.db, 43, (3, None), bo.id, agent.id).await;
        crate::pending::accept(&state.db, 44, (1, None), bo.id, ada.id).await;
        let caller = crate::agent_tools::Caller { place: Some((1, None)), ..crate::agent_tools::tests::caller(&users, 1) };
        let answer = requests(&state, &caller).await;
        assert_eq!(answer["ok"], true);
        let listed = answer["requests"].as_array().unwrap();
        assert_eq!(listed.iter().map(|r| r["message"].as_i64().unwrap()).collect::<Vec<_>>(), [41, 42]);
        assert_eq!((listed[0]["place"].as_str(), listed[0]["asker"].as_str()), (Some("#general"), Some("@bo")));
        assert_eq!(listed[1]["asker"], "@ada");
        assert!(listed[0]["since"].as_str().is_some_and(|s| !s.is_empty()));
        // In a thread, the thread is named; with no place, nothing is open.
        let threaded = crate::agent_tools::Caller { place: Some((1, Some(7))), ..caller.clone() };
        crate::pending::accept(&state.db, 45, (1, Some(7)), bo.id, agent.id).await;
        assert_eq!(requests(&state, &threaded).await["requests"][0]["place"], "#general, thread 7");
        let nowhere = crate::agent_tools::Caller { place: None, ..caller.clone() };
        assert_eq!(requests(&state, &nowhere).await["requests"], json!([]));
        // The hook's answer, as Claude Code reads it.
        let output: Value = serde_json::from_str(&hook_output(Some(&answer))).unwrap();
        assert_eq!(output["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let context = output["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(context.starts_with("Your context was just compacted."), "{context}");
        assert!(context.contains("- message 41 in #general, from @bo, open since "), "{context}");
        assert!(context.contains("- message 42 in #general, from @ada, open since "), "{context}");
        let none: Value = serde_json::from_str(&hook_output(Some(&json!({ "ok": true, "requests": [] })))).unwrap();
        assert!(none["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("None: Polybius lists no request"));
        let unasked: Value = serde_json::from_str(&hook_output(None)).unwrap();
        assert!(unasked["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("could not list"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
