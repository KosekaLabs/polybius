//! An agent's context: the window its model works in, the mark past which its one session is compacted, and what
//! stays through a compaction. Each harness compacts its own context as it fills (Claude Code, Codex and Antigravity by
//! themselves; Polybius's own, `harness::native::compact`), so an agent's session goes on for as long as it works:
//! nothing rolls it over. What is Polybius's is written here, once for every harness:
//!
//! - **The window** is the heads' setting for the agent (`agent_context_window_<id>`, in tokens), or automatic: what the
//!   harness said for its model at a turn's end (`reported`), else what the model's name says (`by_model`).
//! - **The compaction mark** (`mark`): each turn reads the whole context again, so a long one costs on every message. A
//!   head sets for each agent the context past which its session is compacted (100,000 to 1,000,000 tokens by
//!   thousands; until set, its harness's default, `default_mark`: 128,000 for Antigravity, 256,000 for Claude Code,
//!   250,000 for the others). Polybius's own harness compacts at it by itself (`SessionSpec::compact_at`), and
//!   Claude Code's automatic compaction is set to it (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`, see `harness::claude_code`),
//!   as Codex's is (`model_auto_compact_token_limit`, see `harness::bridge`); the bridge asks Antigravity to compact
//!   once a turn of its ends past it with nothing waiting (`/compact`, see `harness::bridge::acp`).
//!   When the session of a harness Polybius asks to compact (`harness::compact_command`: Claude Code) ends a turn
//!   with nothing left running and its context measured past the mark (`measured`), Polybius asks it to compact now
//!   (`idle_compaction`), while nobody waits on it, with what its summary must keep (`FOCUS`).
//! - **A compaction** (`HarnessEvent::Compacted`, Claude Code's `compact_boundary`, which Polybius's own harness writes
//!   too) is read alike from every harness (`compacted`; the bridge writes it for Codex, and for Antigravity when it
//!   asked for it, Antigravity telling none of its own): the log of the place it worked for keeps it, it is counted
//!   for the session (its `session` tool says how many, and when the last: `status`), and its agent shows
//!   "Compacting…" while it runs (see `harness::UnderWay`).
//! - **The requests open** for the agent, whatever place (its one session works on them all), as Polybius keeps them
//!   until each is answered (`pending`), are given back to its harness as it compacts (`{"gate":"requests"}` over the
//!   workspace tools' socket, answered by `requests`): Polybius's own harness adds them to its summary, Claude
//!   Code's `SessionStart` hook for a compaction (`polybius session-context SOCKET`, `session_context`) gives them back
//!   as context of the conversation that goes on, and the bridge gives them to Codex as a compaction ends
//!   (`requests_after_compaction`), as it gives them to Antigravity after a compaction it asked for, so no compaction
//!   loses which requests are open, where, and for whom (but Antigravity's own, of which it says nothing).
//! - **A new session** is only ever a head's doing (`new_session`): Polybius never starts one by itself.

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
use crate::harness::Kind;
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    jobs::Place,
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

/// Whether a failed turn's words (`said`) say its prompt did not fit the model's window, even compacted: Claude Code's
/// "Prompt is too long" (which Polybius's own harness says too), or the models' own words for it. Only to say why the
/// turn failed: the session goes on, its harness compacting it.
pub fn overflowed(said: &str) -> bool {
    const FULL: [&str; 5] = [
        "prompt is too long",
        "exceed context limit",
        "exceeds the context window",
        "maximum context length",
        "context_length_exceeded",
    ];
    let said = said.to_lowercase();
    FULL.iter().any(|full| said.contains(full))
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

/// What automatic means for the agent `agent` now: what its harness said last, else what the model it is configured
/// with says (never leaking `POLYBIUS_AGENT_MODEL` into non-Claude harnesses).
async fn automatic(state: &AppState, agent: &User) -> u64 {
    if let Some(reported) = sessions().get(&agent.id).and_then(|s| s.reported) {
        return reported;
    }
    let choice = crate::harness::setting::of(&state.db, Some(agent.id)).await;
    let model = if choice.kind() == crate::harness::Kind::ClaudeCode {
        choice.model.filter(|m| !m.trim().is_empty()).or(match crate::agents::config_of(&state.db, agent).await {
            Some(config) => match config.backend {
                crate::agents::Backend::ClaudeCode { model, .. } => model,
                crate::agents::Backend::Anthropic { model, .. } | crate::agents::Backend::OpenAi { model, .. } => Some(model),
            },
            _ => None,
        })
    } else {
        choice.model.filter(|m| !m.trim().is_empty())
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

/// `PUT /api/agents/{id}/context-window`: a head sets how large an agent's context window is, or automatic.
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
    let said = tokens.map_or_else(|| "automatic".to_owned(), |t| format!("{} tokens", tokens_in_words(t)));
    tracing::info!("{} set the context window of {} to {said}", me.username, agent.username);
    Ok(Json(ContextWindow { tokens, automatic: automatic(&state, &agent).await }))
}

// The compaction mark.

/// Where the heads' mark is kept for the agent `agent`. (Its key is the one it had as an earlier mark, which meant the
/// same context: kept as it was.)
fn mark_key(agent: Id) -> String {
    format!("agent_idle_rollover_{agent}")
}

/// The mark of an Antigravity session until a head sets one.
pub const ANTIGRAVITY_IDLE_COMPACT: u64 = 128_000;
/// The mark of a Claude Code session until a head sets one.
pub const CLAUDE_CODE_IDLE_COMPACT: u64 = 256_000;

/// Past how many tokens of context a session of the harness `kind` is compacted until a head sets it: 128,000 for
/// Antigravity, 256,000 for Claude Code, `DEFAULT_IDLE_COMPACT` for the others.
pub fn default_mark(kind: Kind) -> u64 {
    match kind {
        Kind::Antigravity => ANTIGRAVITY_IDLE_COMPACT,
        Kind::ClaudeCode => CLAUDE_CODE_IDLE_COMPACT,
        _ => DEFAULT_IDLE_COMPACT,
    }
}

/// Past how many tokens of context the agent `agent`'s session is compacted: the heads' setting, else its harness's
/// default (`default_mark`).
pub async fn mark(state: &AppState, agent: Id) -> u64 {
    let kept = crate::db::setting(&state.db, &mark_key(agent)).await.ok().flatten();
    let set = kept.and_then(|k| k.trim().parse::<u64>().ok()).filter(|t| (MIN_IDLE_COMPACT..=MAX_IDLE_COMPACT).contains(t));
    match set {
        Some(tokens) => tokens,
        None => default_mark(crate::harness::setting::of(&state.db, Some(agent)).await.kind()),
    }
}

/// Lets go of the mark a head set for the agent `agent`: its harness's default applies (its harness changed, say).
pub async fn forget_mark(db: &crate::db::Db, agent: Id) {
    if let Err(e) = crate::db::set_setting(db, &mark_key(agent), None).await {
        tracing::warn!("The compaction mark of the agent {agent} could not be let go: {e:?}");
    }
}

/// Whether the marks set before the defaults went by harness were let go (`marks_by_harness`).
const MARKS_BY_HARNESS: &str = "idle_compact_by_harness_v1";

/// As the server starts, once: every mark the heads had set is let go, so each agent's session is compacted at its
/// harness's default (`default_mark`); a head may set another since. Answers how many were let go.
pub async fn marks_by_harness(db: &crate::db::Db) -> u64 {
    if crate::db::setting(db, MARKS_BY_HARNESS).await.ok().flatten().is_some() {
        return 0;
    }
    let let_go = {
        let conn = db.conn().await;
        conn.execute("DELETE FROM settings WHERE key LIKE 'agent_idle_rollover_%'", ()).await
    };
    match let_go {
        Ok(let_go) => {
            if let Err(e) = crate::db::set_setting(db, MARKS_BY_HARNESS, Some("1")).await {
                tracing::warn!("Whether the compaction marks were let go could not be kept: {e:?}");
            }
            if let_go > 0 {
                tracing::info!("{let_go} compaction marks were let go: each agent's harness's default applies");
            }
            let_go
        }
        Err(e) => {
            tracing::warn!("The compaction marks could not be let go: {e:?}");
            0
        }
    }
}

/// `GET /api/agents/{id}/idle-compact`: past how many tokens an agent's session is compacted (a head only).
pub async fn view_mark(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<IdleCompact>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(IdleCompact { tokens: mark(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/idle-compact`: a head sets past how many tokens an agent's session is compacted, by
/// thousands. It applies to its session running at its next idle turn's end, and to its harness as it next starts.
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
    tracing::info!(
        "{} set the context {}'s session is compacted past to {} tokens",
        me.username,
        agent.username,
        form.tokens
    );
    Ok(Json(IdleCompact { tokens: form.tokens }))
}

// A new session.

/// Lets go of the agent's session: forgets its kept id, retires any live process once idle (taking no new messages),
/// and clears its measured context. Its next input starts a new conversation, seeded once from its memory and open
/// requests. Used when a head starts a session anew (`new_session`) or switches the agent's harness
/// (`agents::choose_harness`).
pub async fn reset_session(state: &AppState, agent: Id) {
    crate::jobs::forget_agent_session(&state.db, agent).await;
    crate::resident::retire_soon(agent);
    sessions().remove(&agent);
}

/// `POST /api/agents/{id}/session/new`: a head starts the agent's session anew (it keeps failing, or its conversation
/// is broken). Its conversation is let go: its process closes once idle, and its next input starts a new conversation,
/// seeded once from its memory and the requests it has open. Nothing else ever starts one.
pub async fn new_session(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<axum::http::StatusCode> {
    let agent = agent_for(&state, &me, id).await?;
    reset_session(&state, agent.id).await;
    tracing::info!("{} started {}'s session anew", me.username, agent.username);
    Ok(axum::http::StatusCode::NO_CONTENT)
}

// The session's measure and compactions.

/// What is known of an agent's one session: its harness, how full it is, and how its compactions went.
#[derive(Debug, Clone, Default)]
struct Session {
    /// The harness's id for the session, and which harness it is (none until it began): the same session resumed keeps
    /// what was kept of it.
    id: Option<String>,
    kind: Option<crate::harness::Kind>,
    /// The latest request's context, none since it began or was compacted.
    tokens: Option<u64>,
    /// The window its harness said, at a turn's end.
    reported: Option<u64>,
    /// How many times its context was compacted since the server started, and when last.
    count: u32,
    last_at: Option<i64>,
    /// The context it held when Polybius last asked it to compact, idle, until it compacts (see `idle_compaction`).
    asked_at: Option<u64>,
}

static SESSIONS: LazyLock<Mutex<HashMap<Id, Session>>> = LazyLock::new(Default::default);

fn sessions() -> MutexGuard<'static, HashMap<Id, Session>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How much more the context must hold than when Polybius last asked for a compaction that did not come, before it is
/// asked again (so a compaction that fails is not asked again at every turn's end: the harness's own compaction at the
/// mark stays).
const ASK_AGAIN_AFTER: u64 = 16_000;

/// The agent `agent`'s session starts or resumes, with a harness of `kind`, as its harness's session `session`: the
/// same session resumed goes on with what was kept of it; another starts anew.
pub fn began(agent: Id, session: &str, kind: crate::harness::Kind) {
    let mut all = sessions();
    let kept = all.entry(agent).or_default();
    if kept.id.as_deref() != Some(session) {
        let reported = kept.reported;
        *kept = Session { id: Some(session.to_owned()), reported, ..Session::default() };
    }
    kept.kind = Some(kind);
}

/// The agent `agent`'s session's latest request held `tokens` of context.
pub fn measured(agent: Id, tokens: u64) {
    sessions().entry(agent).or_default().tokens = Some(tokens);
}

/// The agent `agent`'s harness said its model's window is `window`.
pub fn reported(agent: Id, window: u64) {
    sessions().entry(agent).or_default().reported = Some(window);
}

/// The agent `agent`'s harness compacted its session's context (`trigger`: `auto` by itself, `manual` as asked), which
/// held about `before_tokens` tokens, while it worked for `place` (if known): counted, kept in that place's log and the
/// server's, and measured anew from its next request. Both harnesses' compactions come here.
pub async fn compacted(state: &AppState, agent: Id, place: Option<Place>, trigger: &str, before_tokens: u64) {
    {
        let mut all = sessions();
        let session = all.entry(agent).or_default();
        session.tokens = None;
        session.count += 1;
        session.last_at = Some(crate::db::now());
        session.asked_at = None;
    }
    tracing::info!("The agent {agent}'s session compacted its context ({trigger}, about {before_tokens} tokens before)");
    let Some(place) = place else { return };
    let agent = crate::auth::user_by_id(&state.db, agent).await.ok().flatten();
    if let (Some(agent), Ok(Some(channel))) = (agent, crate::chat::channel_by_id(&state.db, place.0).await) {
        let entry = crate::logbook::Entry::new(
            crate::logbook::kind::SESSION,
            &agent.display_name,
            compacted_words(trigger, before_tokens),
        );
        crate::logbook::write_in(state, &channel, place.1, entry).await;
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

/// What a session asked to compact is told to keep in its summary, besides what its harness keeps by itself.
pub const FOCUS: &str = "Keep, for the work to go on: every request still open (who asked, where, the message's id, \
    what you promised), the decisions taken and why, the files and branches you touched, the commands and jobs running \
    in the background (and how to check on them), the step you are at and the next one.";

/// A turn of the agent `agent`'s session ended with nothing left running, its agent's mark at `mark`: what to send it
/// so that it compacts now, if its harness is one Polybius asks to compact and its context was last measured past the
/// mark (and it was not asked already at about that context). Marks it asked, if so.
pub fn idle_compaction(agent: Id, mark: u64) -> Option<String> {
    let mut all = sessions();
    let session = all.get_mut(&agent)?;
    let tokens = session.tokens.filter(|t| *t >= mark)?;
    if session.asked_at.is_some_and(|asked| tokens < asked + ASK_AGAIN_AFTER) {
        return None;
    }
    let command = crate::harness::compact_command(session.kind?, FOCUS)?;
    session.asked_at = Some(tokens);
    Some(command)
}

/// What `idle_compaction` asked of the agent `agent`'s session could not be sent: it may be asked again at its next idle
/// turn's end.
pub fn unasked(agent: Id) {
    if let Some(session) = sessions().get_mut(&agent) {
        session.asked_at = None;
    }
}

/// How full the agent `agent`'s session is, and how its compactions went, as its `session` tool says it.
pub async fn status(state: &AppState, agent: &User) -> Value {
    let window = match setting(state, agent.id).await {
        Some(set) => (set, "the heads' setting"),
        None => (automatic(state, agent).await, "automatic"),
    };
    let session = sessions().get(&agent.id).cloned().unwrap_or_default();
    let mut shown = json!({
        "window": window.0,
        "window_from": window.1,
        "compacts_at": mark(state, agent.id).await.min(window.0),
        "compaction": "Your harness compacts your conversation itself as it fills: your session goes on.",
        "compactions_since_polybius_started": session.count,
    });
    shown["tokens"] = match session.tokens {
        Some(tokens) => json!(tokens),
        None => json!("not measured since the session began or was compacted"),
    };
    shown["last_compacted"] = match session.last_at {
        Some(at) => json!(format!("{} UTC", &crate::db::utc(at)[..16])),
        None => json!("none yet"),
    };
    shown
}

// The requests open.

/// What the server answers a harness over the workspace tools' socket (`{"gate":"requests"}`), for the session of
/// `caller`'s agent (its one session, whichever place it is asked from): the requests it took that are not answered yet
/// (see `pending`), whatever place, oldest first, each with its message's id, its place as the tools name it, who asked
/// (`@username`), and since when (the server's time, as everything put into an agent's context is stamped).
pub async fn requests(state: &AppState, caller: &crate::agent_tools::Caller) -> Value {
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let zone = jiff::tz::TimeZone::system();
    let mut listed = Vec::new();
    for pending in crate::pending::of_agent(&state.db, caller.agent.id).await {
        let (channel_id, thread) = pending.place;
        let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
        let name = match &channel {
            Some(channel) => crate::agent_tools::place_name(state, channel, caller.agent.id).await,
            None => None,
        };
        let name = name.unwrap_or_else(|| format!("channel {channel_id}"));
        let place = match thread {
            Some(thread) => format!("{name}, thread {thread}"),
            None => name,
        };
        let asker = users
            .iter()
            .find(|u| u.id == pending.asker)
            .map_or_else(|| format!("user {}", pending.asker), |u| format!("@{}", u.username));
        listed.push(json!({
            "message": pending.message,
            "place": place,
            "asker": asker,
            "since": crate::whereabouts::in_zone(pending.at, &zone),
        }));
    }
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
    let said = requests_words(answer);
    json!({ "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": said } }).to_string()
}

/// What a compacted session is told, from the server's answer (`{"gate":"requests"}`), if it came.
fn requests_words(answer: Option<&Value>) -> String {
    match answer.filter(|a| a["ok"] == true) {
        Some(answer) => format!(
            "Your context was just compacted. The requests open for you, as Polybius lists them (answer each where it \
             was asked):\n{}",
            open_requests(answer["requests"].as_array().map(Vec::as_slice).unwrap_or_default())
        ),
        None => "Your context was just compacted, and Polybius could not list the requests open for you: read the \
                 latest messages where you work (`read`) to find those not answered yet."
            .to_owned(),
    }
}

/// `polybius session-context SOCKET`: the hook Claude Code runs as a compaction ends (`SessionStart`, matcher
/// `compact`), in the agent's container. It asks the server for the requests open for the agent over its session's
/// workspace tools' socket (`{"gate":"requests"}`), and answers Claude Code with them as context (`hook_output`).
pub fn session_context(socket: Option<&String>) -> mabe::Result<()> {
    // (What Claude Code says of the session, on the input, is not needed: the socket is the session's.)
    let mut input = String::new();
    let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut input);
    let answer = ask_requests(socket.map(std::path::Path::new));
    println!("{}", hook_output(answer.as_ref()));
    Ok(())
}

/// What a compacted session is told of the requests open for it, asked of the server over its workspace tools'
/// socket (`{"gate":"requests"}`): Claude Code's hook (`session_context`) and the bridge's harnesses (see
/// `harness::bridge`) give it the same words.
pub fn requests_after_compaction(socket: Option<&std::path::Path>) -> String {
    requests_words(ask_requests(socket).as_ref())
}

/// The server's answer for the requests open for the session whose workspace tools' socket is `socket`, if it came.
fn ask_requests(socket: Option<&std::path::Path>) -> Option<Value> {
    socket.and_then(|socket| {
        (|| -> std::io::Result<Value> {
            let mut stream = crate::sockets::connect_sync(socket)?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            writeln!(stream, "{}", json!({ "gate": "requests" }))?;
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line)?;
            serde_json::from_str(&line).map_err(std::io::Error::other)
        })()
        .ok()
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, m, u};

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

    #[test]
    fn a_turn_that_did_not_fit_is_told_from_others() {
        assert!(overflowed("Prompt is too long"));
        assert!(overflowed("Error: maximum context length exceeded"));
        assert!(!overflowed("The model refused the request."));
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
    async fn only_a_head_starts_an_agents_session_anew() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-new-session").await;
        let (head, member, agent) = (&users[0], &users[1], &users[3]);
        crate::jobs::keep_agent_session(&state.db, agent.id, "s1", Some(crate::harness::Kind::ClaudeCode)).await;
        let start = |who: &User| new_session(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        assert!(matches!(start(member).await, Err(ApiError::Forbidden(_))));
        assert_eq!(crate::jobs::agent_session(&state.db, agent.id).await.as_deref(), Some("s1"));
        assert_eq!(start(head).await.unwrap(), axum::http::StatusCode::NO_CONTENT);
        assert_eq!(crate::jobs::agent_session(&state.db, agent.id).await, None, "its next request begins a new one");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_sets_the_mark_its_session_is_compacted_past() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-mark").await;
        let (head, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User| view_mark(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        let default = default_mark(crate::harness::setting::of(&state.db, Some(agent.id)).await.kind());
        assert_eq!(get(head).await.unwrap().0.tokens, default);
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
        // A mark kept before under the same key keeps its value.
        crate::db::set_setting(&state.db, &format!("agent_idle_rollover_{}", agent.id), Some("400000")).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, 400_000);
        // A value out of bounds kept somehow reads as the default.
        crate::db::set_setting(&state.db, &mark_key(agent.id), Some("5")).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, default);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Until a head sets it, an agent's mark is its harness's: 128,000 tokens for Antigravity, 256,000 for Claude
    /// Code, 250,000 for the others; another harness chosen lets go of the one set.
    #[tokio::test]
    async fn an_agents_mark_is_its_harnesss_until_set() {
        assert_eq!(default_mark(Kind::Antigravity), 128_000);
        assert_eq!(default_mark(Kind::ClaudeCode), 256_000);
        assert_eq!(default_mark(Kind::Codex), DEFAULT_IDLE_COMPACT);
        assert_eq!(default_mark(Kind::Polybius), DEFAULT_IDLE_COMPACT);
        let (state, data, users) = crate::agent_tools::tests::workspace("context-mark-harness").await;
        let agent = &users[3];
        let choose = |kind: Kind| {
            crate::harness::setting::change(&state.db, &agent.username, move |c| c.harness = Some(kind.id().to_owned()))
        };
        choose(Kind::Antigravity).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, 128_000);
        choose(Kind::ClaudeCode).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, 256_000);
        crate::db::set_setting(&state.db, &mark_key(agent.id), Some("300000")).await.unwrap();
        assert_eq!(mark(&state, agent.id).await, 300_000, "a head's mark holds");
        forget_mark(&state.db, agent.id).await;
        assert_eq!(mark(&state, agent.id).await, 256_000);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The marks set before the defaults went by harness are let go once; one a head sets since holds.
    #[tokio::test]
    async fn the_marks_set_before_are_let_go_once() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-marks-let-go").await;
        let (one, two) = (&users[2], &users[3]);
        // (The workspace's start let go of none, there being none.)
        crate::db::set_setting(&state.db, MARKS_BY_HARNESS, None).await.unwrap();
        for agent in [one, two] {
            crate::db::set_setting(&state.db, &mark_key(agent.id), Some("600000")).await.unwrap();
        }
        crate::db::set_setting(&state.db, "agent_context_window_x", Some("500000")).await.unwrap();
        assert_eq!(marks_by_harness(&state.db).await, 2);
        for agent in [one, two] {
            assert_eq!(crate::db::setting(&state.db, &mark_key(agent.id)).await.unwrap(), None);
        }
        assert_eq!(crate::db::setting(&state.db, "agent_context_window_x").await.unwrap().as_deref(), Some("500000"));
        crate::db::set_setting(&state.db, &mark_key(two.id), Some("400000")).await.unwrap();
        assert_eq!(marks_by_harness(&state.db).await, 0, "once only");
        assert_eq!(mark(&state, two.id).await, 400_000);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Claude Code is asked to compact once idle past the mark, once for about that context; Polybius's own harness
    /// compacts at the mark by itself, and is never asked.
    #[test]
    fn an_idle_session_past_its_mark_is_asked_to_compact_once() {
        let agent = u(78_004);
        measured(u(78_000), 300_000);
        assert_eq!(idle_compaction(u(78_000), 250_000), None, "no harness known: it never began");
        assert_eq!(idle_compaction(u(78_003), 250_000), None, "no session kept");
        began(agent, "c1", Kind::ClaudeCode);
        assert_eq!(idle_compaction(agent, 250_000), None, "not measured");
        measured(agent, 200_000);
        assert_eq!(idle_compaction(agent, 250_000), None, "below its mark");
        measured(agent, 260_000);
        let command = idle_compaction(agent, 250_000).expect("past its mark");
        assert_eq!(command, format!("/compact {FOCUS}"));
        assert!(command.contains("request still open") && command.contains("background"));
        measured(agent, 265_000);
        assert_eq!(idle_compaction(agent, 250_000), None, "asked already");
        measured(agent, 260_000 + ASK_AGAIN_AFTER);
        assert!(idle_compaction(agent, 250_000).is_some(), "asked again once it grew");
        // Not sent (the session was busy after all): asked again at its next idle turn's end.
        unasked(agent);
        measured(agent, 270_000);
        assert!(idle_compaction(agent, 250_000).is_some());
        // The same session resumed keeps that; another starts anew (measured anew too).
        began(agent, "c1", Kind::ClaudeCode);
        measured(agent, 280_000);
        assert_eq!(idle_compaction(agent, 250_000), None);
        began(agent, "c2", Kind::ClaudeCode);
        assert_eq!(idle_compaction(agent, 250_000), None, "not measured since it began");
        measured(agent, 280_000);
        assert!(idle_compaction(agent, 250_000).is_some());
        let native = u(78_005);
        began(native, "n1", Kind::Polybius);
        measured(native, 900_000);
        assert_eq!(idle_compaction(native, 250_000), None, "it compacts at the mark by itself");
    }

    #[tokio::test]
    async fn a_compaction_is_counted_and_logged() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-compacted").await;
        let agent = &users[3];
        began(agent.id, "c1", Kind::ClaudeCode);
        let shown = status(&state, agent).await;
        assert_eq!((shown["compactions_since_polybius_started"].clone(), shown["last_compacted"].clone()), (json!(0), json!("none yet")));
        measured(agent.id, 300_000);
        assert_eq!(status(&state, agent).await["tokens"], 300_000);
        assert!(idle_compaction(agent.id, 250_000).is_some());
        compacted(&state, agent.id, Some((c(1), None)), "manual", 300_000).await;
        compacted(&state, agent.id, None, "auto", 880_400).await;
        compacted(&state, agent.id, Some((c(1), None)), "auto", 880_400).await;
        let shown = status(&state, agent).await;
        assert_eq!(shown["compactions_since_polybius_started"], 3);
        assert!(shown["last_compacted"].as_str().unwrap().ends_with(" UTC"), "{shown}");
        assert!(shown["tokens"].is_string(), "measured anew: {shown}");
        // Compacted, it may be asked again at the mark.
        measured(agent.id, 300_000);
        assert!(idle_compaction(agent.id, 250_000).is_some());
        let channel = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        let folder = crate::logbook::Book::of(&channel).folder(&state).unwrap();
        let logged: String =
            std::fs::read_dir(&folder).unwrap().map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap()).collect();
        assert!(logged.contains("as Polybius asked once it was idle past its mark (it held about 300,000 tokens)"), "{logged}");
        assert!(logged.contains("by its harness as it filled (it held about 880,000 tokens)"), "{logged}");
        assert!(logged.contains("· session · Claude"), "{logged}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The gate answers every request open for the agent, whatever place the session is asked from, and never another
    /// agent's; the hook gives them back as Claude Code reads a `SessionStart` hook's context.
    #[tokio::test]
    async fn the_gate_lists_the_agents_open_requests_and_the_hook_gives_them_back() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-requests").await;
        let (ada, bo) = (&users[0], &users[1]);
        let agent = users[3].id;
        crate::pending::accept(&state.db, m(41), (c(1), None), bo.id, agent).await;
        crate::pending::accept(&state.db, m(42), (c(1), None), ada.id, agent).await;
        crate::pending::accept(&state.db, m(43), (c(1), Some(m(7))), bo.id, agent).await;
        // Another agent's is not this session's.
        crate::pending::accept(&state.db, m(44), (c(1), None), bo.id, ada.id).await;
        let caller = crate::agent_tools::Caller { place: Some((c(1), None)), ..crate::agent_tools::tests::caller(&users, 1) };
        let answer = requests(&state, &caller).await;
        assert_eq!(answer["ok"], true);
        let listed = answer["requests"].as_array().unwrap();
        let messages: Vec<&str> = listed.iter().map(|r| r["message"].as_str().unwrap()).collect();
        assert_eq!(messages, [m(41).as_str(), m(42).as_str(), m(43).as_str()]);
        assert_eq!((listed[0]["place"].as_str(), listed[0]["asker"].as_str()), (Some("#general"), Some("@bo")));
        assert_eq!(listed[1]["asker"], "@ada");
        assert_eq!(listed[2]["place"], format!("#general, thread {}", m(7)));
        assert!(listed[0]["since"].as_str().is_some_and(|s| !s.is_empty()));
        // From wherever the session is asked, or no place at all: the same.
        let elsewhere = crate::agent_tools::Caller { place: Some((c(1), Some(m(7)))), ..caller.clone() };
        assert_eq!(requests(&state, &elsewhere).await["requests"], answer["requests"]);
        let nowhere = crate::agent_tools::Caller { place: None, ..caller.clone() };
        assert_eq!(requests(&state, &nowhere).await["requests"], answer["requests"]);
        // The hook's answer, as Claude Code reads it.
        let output: Value = serde_json::from_str(&hook_output(Some(&answer))).unwrap();
        assert_eq!(output["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let context = output["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(context.starts_with("Your context was just compacted."), "{context}");
        assert!(context.contains(&format!("- message {} in #general, from @bo, open since ", m(41))), "{context}");
        assert!(context.contains(&format!("- message {} in #general, from @ada, open since ", m(42))), "{context}");
        let in_thread = format!("- message {} in #general, thread {}, from @bo, open since ", m(43), m(7));
        assert!(context.contains(&in_thread), "{context}");
        let none: Value = serde_json::from_str(&hook_output(Some(&json!({ "ok": true, "requests": [] })))).unwrap();
        assert!(none["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("None: Polybius lists no request"));
        let unasked: Value = serde_json::from_str(&hook_output(None)).unwrap();
        assert!(unasked["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("could not list"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
