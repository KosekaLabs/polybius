//! An agent's context: the window its model works in, the mark its harness compacts at, and how full its one session
//! is. Each harness compacts its own context as it fills (Claude Code by itself, Polybius's own harness with
//! `harness::native::compact`), so an agent's session goes on for as long as it works: nothing rolls it over.
//!
//! - **The window** is the heads' setting for the agent (`agent_context_window_<id>`, in tokens), or automatic: what the
//!   harness said for its model at a turn's end, else what the model's name says (`by_model`).
//! - **The mark** (`idle_setting`): each turn reads the whole context again, so a long one costs on every message. A
//!   head sets for each agent the context its harness compacts at (100,000 to 1,000,000 tokens by thousands, 250,000
//!   until set: `SessionSpec::compact_at`).
//! - **Measured.** Each request of the session's own reports its usage in the harness's stream; the latest is kept for
//!   the agent's session, with its compactions, for its `session` tool (`status`).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    ContextWindow, DEFAULT_IDLE_ROLLOVER, Id, IdleRollover, MAX_CONTEXT_WINDOW, MAX_IDLE_ROLLOVER, MIN_CONTEXT_WINDOW,
    MIN_IDLE_ROLLOVER, User,
};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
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
fn tokens_in_words(tokens: u64) -> String {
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

fn key(agent: Id) -> String {
    format!("agent_context_window_{agent}")
}

/// The heads' setting for the agent `agent`'s window: a number of tokens, or none for automatic.
pub async fn setting(state: &AppState, agent: Id) -> Option<u64> {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok()).filter(|t| (MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(t))
}

/// What automatic means for the agent `agent` now: what its harness said last, else what the model it is configured
/// with says.
async fn automatic(state: &AppState, agent: &User) -> u64 {
    if let Some(reported) = measures().get(&agent.id).and_then(|m| m.reported) {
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
            format!(
                "A context window is from {} to {} tokens, or automatic.",
                tokens_in_words(MIN_CONTEXT_WINDOW),
                tokens_in_words(MAX_CONTEXT_WINDOW)
            )
            .into(),
        ));
    }
    let kept = form.tokens.map(|t| t.to_string());
    crate::db::set_setting(&state.db, &key(agent.id), kept.as_deref()).await?;
    let tokens = setting(&state, agent.id).await;
    let said = tokens.map_or_else(|| "automatic".to_owned(), |t| format!("{} tokens", tokens_in_words(t)));
    tracing::info!("{} set the context window of {} to {said}", me.username, agent.username);
    Ok(Json(ContextWindow { tokens, automatic: automatic(&state, &agent).await }))
}

// The mark.

fn idle_key(agent: Id) -> String {
    format!("agent_idle_rollover_{agent}")
}

/// The context the agent `agent`'s harness compacts at: the heads' setting, else `DEFAULT_IDLE_ROLLOVER`.
pub async fn idle_setting(state: &AppState, agent: Id) -> u64 {
    let kept = crate::db::setting(&state.db, &idle_key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok())
        .filter(|t| (MIN_IDLE_ROLLOVER..=MAX_IDLE_ROLLOVER).contains(t))
        .unwrap_or(DEFAULT_IDLE_ROLLOVER)
}

/// `GET /api/agents/{id}/idle-rollover`: the context an agent's harness compacts at (a head only).
pub async fn view_idle(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<IdleRollover>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(IdleRollover { tokens: idle_setting(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/idle-rollover`: a head sets the context an agent's harness compacts at, in thousands of
/// tokens. Its harness takes it as it next starts.
pub async fn edit_idle(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<IdleRollover>,
) -> ApiResult<Json<IdleRollover>> {
    let agent = agent_for(&state, &me, id).await?;
    if !(MIN_IDLE_ROLLOVER..=MAX_IDLE_ROLLOVER).contains(&form.tokens) || form.tokens % 1_000 != 0 {
        return Err(ApiError::BadRequest(
            format!(
                "Sessions are compacted from {} to {} tokens, by thousands.",
                tokens_in_words(MIN_IDLE_ROLLOVER),
                tokens_in_words(MAX_IDLE_ROLLOVER)
            )
            .into(),
        ));
    }
    crate::db::set_setting(&state.db, &idle_key(agent.id), Some(&form.tokens.to_string())).await?;
    tracing::info!("{} set the context {}'s sessions are compacted at to {} tokens", me.username, agent.username, form.tokens);
    Ok(Json(IdleRollover { tokens: form.tokens }))
}

// A new session.

/// `POST /api/agents/{id}/session/new`: a head starts the agent's session anew (it keeps failing, or its conversation
/// is broken). Its conversation is let go: its process closes once idle, and its next input starts a new conversation,
/// seeded once from its memory and the requests it has open. Nothing else ever starts one.
pub async fn new_session(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<axum::http::StatusCode> {
    let agent = agent_for(&state, &me, id).await?;
    let own = crate::agents::state_for(&state, agent.id).await;
    crate::jobs::forget_agent_session(&own.db, agent.id).await;
    crate::resident::renew_when_idle(agent.id);
    measures().remove(&agent.id);
    tracing::info!("{} started {}'s session anew", me.username, agent.username);
    Ok(axum::http::StatusCode::NO_CONTENT)
}

// The session's measure.

/// What is known of an agent's session's context.
#[derive(Debug, Clone, Default)]
struct Measure {
    /// The latest request's context, none since it began or was compacted.
    tokens: Option<u64>,
    /// The window its harness said, at a turn's end.
    reported: Option<u64>,
    /// How many times it was compacted since the server started, and when last.
    compactions: u32,
    compacted_at: Option<i64>,
}

static MEASURES: LazyLock<Mutex<HashMap<Id, Measure>>> = LazyLock::new(Default::default);

fn measures() -> MutexGuard<'static, HashMap<Id, Measure>> {
    MEASURES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The agent `agent`'s session's latest request held `tokens` of context.
pub fn measured(agent: Id, tokens: u64) {
    measures().entry(agent).or_default().tokens = Some(tokens);
}

/// The agent `agent`'s harness said its model's window is `window`.
pub fn reported(agent: Id, window: u64) {
    measures().entry(agent).or_default().reported = Some(window);
}

/// The agent `agent`'s harness compacted its session's context: it is measured anew from its next request.
pub fn compacted(agent: Id) {
    let mut measures = measures();
    let measure = measures.entry(agent).or_default();
    measure.tokens = None;
    measure.compactions += 1;
    measure.compacted_at = Some(crate::db::now());
}

/// How full the agent `agent`'s session is, as its `session` tool says it.
pub async fn status(state: &AppState, agent: &User) -> Value {
    let window = match setting(state, agent.id).await {
        Some(set) => (set, "the heads' setting"),
        None => (automatic(state, agent).await, "automatic"),
    };
    let measure = measures().get(&agent.id).cloned().unwrap_or_default();
    let mut shown = json!({
        "window": window.0,
        "window_from": window.1,
        "compacts_at": idle_setting(state, agent.id).await.min(window.0),
        "compaction": "Your harness compacts your conversation itself as it fills: your session goes on.",
        "compactions_since_polybius_started": measure.compactions,
    });
    shown["tokens"] = match measure.tokens {
        Some(tokens) => json!(tokens),
        None => json!("not measured since the session began or was compacted"),
    };
    if let Some(at) = measure.compacted_at {
        shown["last_compacted"] = json!(at);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn a_turn_that_did_not_fit_is_told_from_others() {
        assert!(overflowed("Prompt is too long"));
        assert!(overflowed("Error: maximum context length exceeded"));
        assert!(!overflowed("The model refused the request."));
    }

    #[tokio::test]
    async fn only_a_head_sets_the_window_and_it_is_checked() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-setting").await;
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
        crate::jobs::keep_agent_session(&state.db, agent.id, "s1").await;
        let start = |who: &User| new_session(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        assert!(matches!(start(member).await, Err(ApiError::Forbidden(_))));
        assert_eq!(crate::jobs::agent_session(&state.db, agent.id).await.as_deref(), Some("s1"));
        assert_eq!(start(head).await.unwrap(), axum::http::StatusCode::NO_CONTENT);
        assert_eq!(crate::jobs::agent_session(&state.db, agent.id).await, None, "its next request begins a new one");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_sets_where_an_agents_harness_compacts() {
        let (state, data, users) = crate::agent_tools::tests::workspace("context-mark").await;
        let (head, member, agent) = (&users[0], &users[1], &users[3]);
        let get = |who: &User| view_idle(State(state.clone()), CurrentUser(who.clone()), Path(agent.id));
        assert_eq!(get(head).await.unwrap().0.tokens, DEFAULT_IDLE_ROLLOVER);
        assert!(matches!(get(member).await, Err(ApiError::Forbidden(_))));
        let set = |who: &User, tokens: u64| {
            edit_idle(State(state.clone()), CurrentUser(who.clone()), Path(agent.id), Json(IdleRollover { tokens }))
        };
        assert!(matches!(set(member, 300_000).await, Err(ApiError::Forbidden(_))));
        for wrong in [99_000, 1_001_000, 300_500] {
            assert!(matches!(set(head, wrong).await, Err(ApiError::BadRequest(_))), "{wrong}");
        }
        assert_eq!(set(head, 123_000).await.unwrap().0.tokens, 123_000);
        assert_eq!(idle_setting(&state, agent.id).await, 123_000);
        // Measured, then compacted: measured anew.
        measured(agent.id, 124_000);
        assert_eq!(status(&state, agent).await["tokens"], 124_000);
        compacted(agent.id);
        let shown = status(&state, agent).await;
        assert!(shown["tokens"].is_string() && shown["compactions_since_polybius_started"] == 1, "{shown}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
