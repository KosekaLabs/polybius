//! An agent's context window, and how Polybius rolls a session over before it is full. This governs the harnesses that
//! do not compact their context themselves (`harness::Kind::compacts`): Claude Code, whose own compaction is turned
//! off (`DISABLE_AUTO_COMPACT`, which also turns off its compaction when a request is too long and while idle), so
//! Polybius is the one mechanism there, built on the agent's memory (see `memory`).
//!
//! A harness that compacts (Polybius's own, `harness::native::compact`) is never told the notice, never rolled over by
//! the safety net nor once idle: its session goes on for as long as its agent works, and the head's idle mark for the
//! agent is the mark it compacts at instead (`SessionSpec::compact_at`). Only the fallback holds for it: a turn whose
//! request did not fit even compacted (`overflowed`) rolls the session over (`force`), as for any harness. Its context
//! is measured all the same (its status, its usage), and each compaction it reports (`compacted`) sets what it was told
//! back, as a fresh session's.
//!
//! - **Measured.** Each request of a session's own (never its subagents') reports its usage in the harness's stream
//!   (`HarnessEvent::Usage`; for Claude Code, its input, cache read and cache creation tokens). The latest is kept for
//!   the place's session (one harness session id: a resident process that resumes it carries on the same count).
//! - **The window** is the heads' setting for the agent (`agent_context_window_<id>`, in tokens), or automatic: what the
//!   harness says for its model at a turn's end, else what the model's name says (`by_model`).
//! - **The notice.** Once the context passes `notice_at` (the window less 128,000 tokens, for windows of 400,000 and
//!   more; less a fifth below), the session is told once, in Polybius's voice, to save what matters with its memory
//!   tools, write a short handoff (an episode under the key `handoff`, kept for the place), and call `rollover`. It goes
//!   into the turn under way, or, if none runs, before the next input the session receives anyway: never a turn of its
//!   own. It is a directive, and the agent chooses when to roll over within the margin.
//! - **Rolling over.** `rollover` (or the safety net) ends the session once its turn ends: it takes no new messages
//!   meanwhile, its subagents still running have the session's overtime to finish (they live in its process, and end
//!   with it) unless a message waits for it to close (then it closes as soon as its turn ends), and the place's kept
//!   session is forgotten. The commands it left running in the background never end with it: it is drained (see
//!   `drain`), its harness ended and its container kept while they run, and the place's next session is told of them
//!   first (`carried`), then of each as it ends (a watch on its mark). Its agent shows "Regrouping…" meanwhile, and at
//!   work while a message waits. The next input
//!   there starts a fresh session, seeded with the memory's core (written for every session) and the handoff (`seed`);
//!   or at once, when the agent said work is in progress (`go_on`), as a piece of work of its own that carries it on.
//! - **Idle, past its agent's mark** (each turn reads the whole context again, so a long one costs on every message):
//!   once the context passes the mark a head set for the agent (`idle_setting`, 100,000 to 1,000,000 tokens by
//!   thousands, 250,000 until set; or the notice, if that comes first),
//!   the session is told once to keep its handoff current, and the first turn that then ends with nothing left running
//!   (no message waiting, no background task, no subagent) rolls it over by itself (`Rolling::Idle`): the next message
//!   there starts a fresh session from the memory's core and the handoff. A session at work keeps its whole window.
//! - **The safety net.** At `safety_at` (the window less 16,000 tokens) Polybius rolls the session over by itself, once
//!   the turn ends, with whatever handoff there is: the turn under way is told so at once.
//! - **A turn that failed for want of room** (its harness said the prompt is too long, `overflowed`; or it failed with
//!   its context measured near full) would fail again in that session, every time: the session rolls over (`force`).
//!   One whose harness said so is run again at once in the fresh session, given the handoff (`retry`: once for each
//!   request), so whoever asked sees an answer rather than an error. This holds without a measure too: a session
//!   resumed after a restart of Polybius is measured only from its first request that succeeds.
//!
//! What a session was told, and its state, are kept in memory: after a restart of Polybius, a session resumed past its
//! notice is told again once.

use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    Channel, ContextWindow, DEFAULT_IDLE_ROLLOVER, Id, IdleRollover, MAX_CONTEXT_WINDOW, MAX_IDLE_ROLLOVER, MIN_CONTEXT_WINDOW,
    MIN_IDLE_ROLLOVER, User,
    memory::{Memory, MemoryKind, MemoryStatus},
};
use serde_json::{Value, json};

use crate::{
    AppState,
    agent_tools::Caller,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    jobs::{Place, Seat},
};

/// A context window of a million tokens, as the current Claude models have.
pub const LONG_WINDOW: u64 = 1_000_000;
/// The window of a model Polybius does not know.
pub const DEFAULT_WINDOW: u64 = 200_000;
/// From this window on, the notice comes `NOTICE_MARGIN` before it is full; below, a fifth before.
const LARGE_WINDOW: u64 = 400_000;
/// How long before a large window is full the notice comes, in tokens.
pub const NOTICE_MARGIN: u64 = 128_000;
/// How long before the window is full Polybius rolls over by itself, in tokens.
pub const SAFETY_MARGIN: u64 = 16_000;
/// Past this context, a session rolls over by itself once a turn ends with nothing left running (`Rolling::Idle`),
/// unless a head set another for its agent (`idle_setting`).
#[cfg(test)]
const IDLE_AT: u64 = DEFAULT_IDLE_ROLLOVER;

/// Where a session idle at a turn's end rolls over: its agent's mark (`idle`), or the notice if it comes first.
pub fn idle_at(window: u64, idle: u64) -> u64 {
    idle.min(notice_at(window))
}

/// Where the context is noticed: the window less `NOTICE_MARGIN` for large windows, less a fifth for the others.
pub fn notice_at(window: u64) -> u64 {
    if window >= LARGE_WINDOW { window - NOTICE_MARGIN } else { window - window / 5 }
}

/// Where Polybius rolls over by itself: the window less `SAFETY_MARGIN` (never before the notice).
pub fn safety_at(window: u64) -> u64 {
    window.saturating_sub(SAFETY_MARGIN).max(notice_at(window))
}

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

/// What the notice says of the work left running as a session rolls over.
const CARRIED_WORDS: &str = "Commands you run in the background go on through the rollover, and your next session is \
    told as each ends: never stop them for it. Subagents end with this session: let them finish first.";

/// The notice, in Polybius's voice (`polybius_memory`: the agent's memory is Polybius's, with its tools).
pub fn notice_words(tokens: u64, window: u64, polybius_memory: bool) -> String {
    let (holds, of, at) = (tokens_in_words(tokens), tokens_in_words(window), tokens_in_words(safety_at(window)));
    if polybius_memory {
        format!(
            "Your context holds about {holds} of {of} tokens. Save what matters with `remember` (episodes, facts, \
             skills), write a short handoff with `remember` kind `episode`, key `handoff` (Polybius keeps it for this \
             place), then call `rollover`. Polybius rolls over by itself at {at} tokens, once a turn ends. {CARRIED_WORDS}"
        )
    } else {
        format!(
            "Your context holds about {holds} of {of} tokens. Save what matters in your memory file, then call \
             `rollover` with a short handoff. Polybius rolls over by itself at {at} tokens, once a turn ends. \
             {CARRIED_WORDS}"
        )
    }
}

/// What a session is told once its context passes `idle_at`, below its notice (`polybius_memory`: as `notice_words`).
pub fn idle_words(tokens: u64, polybius_memory: bool) -> String {
    let holds = tokens_in_words(tokens);
    let save = if polybius_memory {
        "keep your handoff current (`remember` kind `episode`, key `handoff`)"
    } else {
        "keep your memory file and a handoff current (the handoff goes in `rollover`'s `handoff`, or is the last you gave)"
    };
    format!(
        "Your context holds about {holds} tokens, and every turn reads it all again. From now on, {save}: the first \
         time a turn of yours here ends with nothing left running (no background task, no subagent), Polybius rolls this \
         session over by itself, and the next message here starts a fresh one from your memory and that handoff. Work \
         under way goes on as it is."
    )
}

/// What the turn under way is told when the safety net comes.
pub fn urgent_words(tokens: u64, window: u64) -> String {
    format!(
        "Your context holds about {} of {} tokens: Polybius rolls this session over as soon as this turn ends. Write \
         your handoff now if you have not (`rollover` with `handoff`), then end the turn.",
        tokens_in_words(tokens),
        tokens_in_words(window)
    )
}

// The setting.

fn key(agent: Id) -> String {
    format!("agent_context_window_{agent}")
}

/// The heads' setting for the agent `agent`: a number of tokens, or none for automatic.
pub async fn setting(state: &AppState, agent: Id) -> Option<u64> {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok()).filter(|t| (MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(t))
}

fn idle_key(agent: Id) -> String {
    format!("agent_idle_rollover_{agent}")
}

/// Where the agent `agent`'s sessions roll over once idle: the heads' setting, else `DEFAULT_IDLE_ROLLOVER`.
pub async fn idle_setting(state: &AppState, agent: Id) -> u64 {
    let kept = crate::db::setting(&state.db, &idle_key(agent)).await.ok().flatten();
    kept.and_then(|k| k.trim().parse::<u64>().ok())
        .filter(|t| (MIN_IDLE_ROLLOVER..=MAX_IDLE_ROLLOVER).contains(t))
        .unwrap_or(DEFAULT_IDLE_ROLLOVER)
}

/// `GET /api/agents/{id}/idle-rollover`: where an agent's sessions roll over once idle (a head only).
pub async fn view_idle(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<IdleRollover>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(IdleRollover { tokens: idle_setting(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/idle-rollover`: a head sets where an agent's sessions roll over once idle, in thousands of
/// tokens. It applies at once, to the sessions running too.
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
                "Sessions roll over once idle from {} to {} tokens, by thousands.",
                tokens_in_words(MIN_IDLE_ROLLOVER),
                tokens_in_words(MAX_IDLE_ROLLOVER)
            )
            .into(),
        ));
    }
    crate::db::set_setting(&state.db, &idle_key(agent.id), Some(&form.tokens.to_string())).await?;
    for tracker in trackers().values_mut().filter(|t| t.agent == agent.id) {
        tracker.idle = form.tokens;
    }
    tracing::info!("{} set where {}'s sessions roll over once idle to {} tokens", me.username, agent.username, form.tokens);
    Ok(Json(IdleRollover { tokens: form.tokens }))
}

/// What automatic means for the agent `agent` now: what its harness said last for a session of its, else what the
/// model it is configured with says.
async fn automatic(state: &AppState, agent: &User) -> u64 {
    let reported =
        trackers().values().filter(|t| t.agent == agent.id).filter_map(|t| t.reported.map(|r| (t.began_at, r))).max();
    if let Some((_, reported)) = reported {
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
    for tracker in trackers().values_mut().filter(|t| t.agent == agent.id) {
        tracker.setting = tokens;
    }
    let said = tokens.map_or_else(|| "automatic".to_owned(), |t| format!("{} tokens", tokens_in_words(t)));
    tracing::info!("{} set the context window of {} to {said}", me.username, agent.username);
    Ok(Json(ContextWindow { tokens, automatic: automatic(&state, &agent).await }))
}

// The sessions' context.

/// Why a session rolls over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rolling {
    /// The agent asked (`rollover`); `go_on`: work is in progress, to carry on at once.
    Asked { go_on: bool },
    /// The safety net.
    Forced,
    /// Its context past `idle_at`, a turn ended with nothing left running.
    Idle,
}

/// Where the window comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Setting,
    Harness,
    Model,
}

impl Source {
    fn id(self) -> &'static str {
        match self {
            Source::Setting => "the heads' setting",
            Source::Harness => "what Claude Code says for the model",
            Source::Model => "the model's name",
        }
    }
}

/// What Polybius keeps of a place's session.
#[derive(Debug, Clone)]
struct Tracker {
    /// The harness's id for the session.
    session: String,
    agent: Id,
    setting: Option<u64>,
    /// Where it rolls over once idle (its agent's, see `idle_setting`).
    idle: u64,
    model: Option<String>,
    /// The window the harness said.
    reported: Option<u64>,
    /// The agent's memory is Polybius's.
    polybius_memory: bool,
    /// Its harness compacts its context itself (`harness::Kind::compacts`): only an overflow rolls it over.
    compacts: bool,
    /// The latest context, and when it was measured.
    tokens: Option<u64>,
    measured_at: Option<i64>,
    began_at: i64,
    /// Told it rolls over once idle (see `idle_words`).
    idle_noticed: bool,
    noticed: bool,
    urgent: bool,
    rolling: Option<Rolling>,
}

impl Tracker {
    fn window(&self) -> (u64, Source) {
        match (self.setting, self.reported) {
            (Some(window), _) => (window, Source::Setting),
            (None, Some(window)) => (window, Source::Harness),
            (None, None) => (by_model(self.model.as_deref()), Source::Model),
        }
    }
}

static TRACKERS: LazyLock<Mutex<HashMap<Seat, Tracker>>> = LazyLock::new(Default::default);
/// The seats whose session rolled over: the next fresh session there gets the handoff.
static SEEDS: LazyLock<Mutex<HashSet<Seat>>> = LazyLock::new(Default::default);
/// The requests run again in a fresh session after their turn failed for want of room (see `retry`).
static RETRIED: LazyLock<Mutex<HashSet<Id>>> = LazyLock::new(Default::default);
/// What a seat's piece of work run once is to be told before its next input (a notice that came during its run; a
/// resident session keeps its own with its other waiting notes).
static NOTES: LazyLock<Mutex<HashMap<Seat, String>>> = LazyLock::new(Default::default);

fn trackers() -> MutexGuard<'static, HashMap<Seat, Tracker>> {
    TRACKERS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn seeds() -> MutexGuard<'static, HashSet<Seat>> {
    SEEDS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notes() -> MutexGuard<'static, HashMap<Seat, String>> {
    NOTES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a session starting or resuming in `seat` is measured against: the session `session` of its agent, with its
/// heads' setting, its model, whether its memory is Polybius's, and whether its harness compacts its context itself
/// (`compacts`). The same session resumed goes on with what was measured and told; another starts anew.
pub async fn begin(state: &AppState, seat: Seat, session: &str, model: Option<&str>, compacts: bool) {
    let agent = seat.agent;
    let setting = setting(state, agent).await;
    let idle = idle_setting(state, agent).await;
    let polybius_memory = crate::memory::session::polybius(state, agent).await;
    let mut all = trackers();
    match all.get_mut(&seat) {
        Some(kept) if kept.session == session => {
            kept.agent = agent;
            kept.setting = setting;
            kept.idle = idle;
            kept.model = model.map(str::to_owned);
            kept.polybius_memory = polybius_memory;
            kept.compacts = compacts;
        }
        _ => {
            all.insert(
                seat,
                Tracker {
                    session: session.to_owned(),
                    agent,
                    setting,
                    idle,
                    model: model.map(str::to_owned),
                    reported: None,
                    polybius_memory,
                    compacts,
                    tokens: None,
                    measured_at: None,
                    began_at: crate::db::now(),
                    idle_noticed: false,
                    noticed: false,
                    urgent: false,
                    rolling: None,
                },
            );
            notes().remove(&seat);
        }
    }
}

/// What a measure asks of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    Nothing,
    /// The notice, to be given once.
    Notice(String),
    /// The safety net: the session rolls over once its turn ends, and the turn under way is told so.
    Urgent(String),
}

/// The context of `seat`'s session was measured at `tokens`: what it asks, each once.
pub fn measured(seat: Seat, tokens: u64) -> Due {
    let mut all = trackers();
    let Some(tracker) = all.get_mut(&seat) else { return Due::Nothing };
    tracker.tokens = Some(tokens);
    tracker.measured_at = Some(crate::db::now());
    // (A harness that compacts is told nothing and never rolled over for its size: it compacts.)
    if tracker.compacts {
        return Due::Nothing;
    }
    let (window, _) = tracker.window();
    if tokens >= safety_at(window) && !tracker.urgent {
        tracker.urgent = true;
        tracker.noticed = true;
        tracker.rolling.get_or_insert(Rolling::Forced);
        return Due::Urgent(urgent_words(tokens, window));
    }
    if tokens >= notice_at(window) && !tracker.noticed {
        tracker.noticed = true;
        tracker.idle_noticed = true;
        return Due::Notice(notice_words(tokens, window, tracker.polybius_memory));
    }
    if tokens >= idle_at(window, tracker.idle) && !tracker.idle_noticed {
        tracker.idle_noticed = true;
        return Due::Notice(idle_words(tokens, tracker.polybius_memory));
    }
    Due::Nothing
}

/// A turn of `seat`'s session ended with nothing left running: if its context is past `idle_at` (and it was told so),
/// it is to roll over now (`Rolling::Idle`, unless it rolls over already). Answers whether it is.
pub fn idle(seat: Seat) -> bool {
    let mut all = trackers();
    let Some(tracker) = all.get_mut(&seat) else { return false };
    if tracker.compacts {
        return false;
    }
    let past = tracker.idle_noticed && tracker.tokens.is_some_and(|tokens| tokens >= idle_at(tracker.window().0, tracker.idle));
    if !past {
        return false;
    }
    tracker.rolling.get_or_insert(Rolling::Idle);
    true
}

/// Whether `seat`'s session was last measured at its notice or past it (its context near full). Claude Code's own
/// compaction is off, so a turn that then fails may have failed for want of room, and would fail again in it: the
/// session rolls over (see `work::session`). Never for a harness that compacts: it says so itself when a request did
/// not fit even compacted (`overflowed`).
pub fn near_full(seat: Seat) -> bool {
    trackers().get(&seat).is_some_and(|tracker| {
        !tracker.compacts && tracker.tokens.is_some_and(|tokens| tokens >= notice_at(tracker.window().0))
    })
}

/// `seat`'s harness compacted its session's context: what the session was told of its size, and the safety net, are as
/// a fresh session's (its next measure says where it stands).
pub fn compacted(seat: Seat) {
    if let Some(tracker) = trackers().get_mut(&seat) {
        tracker.noticed = false;
        tracker.idle_noticed = false;
        tracker.urgent = false;
        tracker.tokens = None;
        tracker.measured_at = None;
    }
}

/// Whether a failed turn's words (`said`) say its prompt did not fit the model's window: Claude Code's "Prompt is too
/// long" (which Polybius's own harness says too, for a conversation that did not fit even compacted), or the models'
/// own words for it. Every next turn of that session would fail the same way. Nothing else is: a provider's other
/// refusal (Polybius's own harness's `model::UNREADABLE`, a request refused even mended) fails the turn, and the
/// session goes on as it is.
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

/// A turn of `seat`'s session failed for want of room: the session rolls over once its turn ends, as by the safety net
/// (see `rolled`). False if no session is measured there.
pub fn force(seat: Seat) -> bool {
    match trackers().get_mut(&seat) {
        Some(tracker) => {
            tracker.rolling.get_or_insert(Rolling::Forced);
            true
        }
        None => false,
    }
}

/// Whether the requests `messages`, whose turn failed for want of room, run again in a fresh session: once each (one
/// that fails so again there is said, as any failure, rather than run again and again). Marks them, if so.
pub fn retry(messages: &[Id]) -> bool {
    let mut retried = RETRIED.lock().unwrap_or_else(PoisonError::into_inner);
    if messages.is_empty() || messages.iter().any(|m| retried.contains(m)) {
        return false;
    }
    retried.extend(messages.iter().copied());
    true
}

/// The harness said `seat`'s session works in a window of `window` tokens.
pub fn reported(seat: Seat, window: u64) {
    if let Some(tracker) = trackers().get_mut(&seat) {
        tracker.reported = Some(window);
    }
}

/// The agent asked `seat`'s session to roll over (`go_on`: work is in progress, to carry on at once). False if no
/// session of its is measured there.
pub fn ask(seat: Seat, go_on: bool) -> bool {
    match trackers().get_mut(&seat) {
        Some(tracker) => {
            tracker.rolling = Some(Rolling::Asked { go_on });
            true
        }
        None => false,
    }
}

/// Whether `seat`'s session is to roll over, and why.
pub fn rolling(seat: Seat) -> Option<Rolling> {
    trackers().get(&seat).and_then(|t| t.rolling)
}

/// `seat`'s session rolled over (it closed, or its piece of work ended): what was kept of it goes, its kept session is
/// forgotten (the next one there starts fresh), and the next fresh session there gets the handoff. Answers why it rolled
/// over.
pub async fn rolled(state: &AppState, seat: Seat) -> Option<Rolling> {
    let rolling = trackers().remove(&seat).and_then(|t| t.rolling);
    notes().remove(&seat);
    crate::jobs::forget(&state.db, seat.place, seat.agent).await;
    seeds().insert(seat);
    tracing::info!("The agent's session in channel {} rolled over ({rolling:?})", seat.place.0);
    let agent = crate::auth::user_by_id(&state.db, seat.agent).await.ok().flatten();
    if let (Some(agent), Ok(Some(channel))) = (agent, crate::chat::channel_by_id(&state.db, seat.place.0).await) {
        let why = match rolling {
            Some(Rolling::Forced) => "Its session rolled over (its context was full, or a turn found no room).",
            Some(Rolling::Asked { .. }) => "Its session rolled over, as it asked.",
            Some(Rolling::Idle) => "Its session rolled over (idle, its context past its mark).",
            None => "Its session rolled over.",
        };
        let entry = crate::logbook::Entry::new(crate::logbook::kind::SESSION, &agent.display_name, why);
        crate::logbook::write_in(state, &channel, seat.place.1, entry).await;
    }
    rolling
}

/// The next session in `seat` starts fresh, with the handoff, rather than resume the one kept there (a scheduled
/// wake-up's: each a short session of its own, so none grows from one wake-up to the next). Only when one is kept and
/// none lives there: a live one (waiting on its background tasks) takes the next input as it is. Answers whether it
/// does.
pub async fn fresh(state: &AppState, seat: Seat) -> bool {
    if crate::resident::is_live(seat.agent) || crate::jobs::session(&state.db, seat.place, seat.agent).await.is_none() {
        return false;
    }
    trackers().remove(&seat);
    notes().remove(&seat);
    crate::jobs::forget(&state.db, seat.place, seat.agent).await;
    seeds().insert(seat);
    true
}

/// Whether the next fresh session in `seat` gets the handoff; it is taken then (see `put_seed` if it could not be
/// given).
pub fn take_seed(seat: Seat) -> bool {
    seeds().remove(&seat)
}

/// The handoff could not be given: the next fresh session gets it.
pub fn put_seed(seat: Seat) {
    seeds().insert(seat);
}

/// Keeps a notice for the next input to `seat`'s piece of work run once (one that came during its run).
pub fn queue_note(seat: Seat, words: &str) {
    notes().insert(seat, words.to_owned());
}

/// The notice the next input to `seat`'s piece of work run once carries, if any; taken then.
pub fn take_note(seat: Seat) -> Option<String> {
    notes().remove(&seat)
}

/// `input`, after the notice, when one is due.
pub fn with_note(note: Option<&str>, input: &str) -> String {
    match note {
        Some(note) => format!("A note from Polybius: {note}\n\n{input}"),
        None => input.to_owned(),
    }
}

/// Where `seat`'s session stands, as the `session` tool says it.
pub fn status(seat: Seat) -> Option<Value> {
    let all = trackers();
    let tracker = all.get(&seat)?;
    let (window, source) = tracker.window();
    if tracker.compacts {
        let mut shown = json!({
            "window": window,
            "window_from": source.id(),
            // (The mark its harness compacts at, as it reckons it: see `compact::Marks`.)
            "compacts_at": crate::harness::native::compact::Marks::new(window, Some(tracker.idle)).mark,
            "compaction": "Polybius's harness compacts your conversation itself as it fills (at the mark above): no \
                           rollover is due, unless a request does not fit even compacted.",
        });
        shown["tokens"] = tracker.tokens.map_or_else(|| json!("not measured since the session began or was compacted"), |t| json!(t));
        return Some(shown);
    }
    let mut shown = json!({
        "window": window,
        "window_from": source.id(),
        "notice_at": notice_at(window),
        "rolls_over_when_idle_at": idle_at(window, tracker.idle),
        "rolls_over_at": safety_at(window),
        "notice": if tracker.noticed { "given" } else { "not yet" },
        "compaction": "Claude Code's own compaction is off: Polybius rolls your session over instead.",
    });
    match tracker.tokens {
        Some(tokens) => {
            shown["tokens"] = json!(tokens);
            shown["full"] = json!(format!("{}%", tokens.saturating_mul(100) / window.max(1)));
            shown["left_before_rollover"] = json!(safety_at(window).saturating_sub(tokens));
        }
        None => shown["tokens"] = json!("not measured yet (after the first request of this session)"),
    }
    if let Some(rolling) = tracker.rolling {
        shown["rollover"] = json!(match rolling {
            Rolling::Asked { go_on: true } => "asked: once this turn ends, then a fresh session carries on at once",
            Rolling::Asked { go_on: false } => "asked: once this turn ends; a fresh session starts with the next input",
            Rolling::Forced => "due (the safety net): once this turn ends",
            Rolling::Idle => "due (idle past its mark): now; a fresh session starts with the next input",
        });
    }
    Some(shown)
}

// The handoff.

/// A place's handoff key: `handoff.<channel>`, or `handoff.<channel>.<thread>`.
pub fn handoff_key((channel, thread): Place) -> String {
    match thread {
        Some(thread) => format!("handoff.{channel}.{thread}"),
        None => format!("handoff.{channel}"),
    }
}

/// The latest handoff for `place` the agent `agent` may recall for `asker`, if any.
pub async fn latest_handoff(state: &AppState, agent: Id, asker: &User, place: Place) -> Option<Memory> {
    let memories = crate::memory::of_agent(&state.db, agent).await.ok()?;
    let viewer = crate::memory::Viewer::of(&state.db, asker).await.ok()?;
    let key = handoff_key(place);
    memories
        .into_iter()
        .filter(|m| m.kind == MemoryKind::Episode && m.status == MemoryStatus::Active && m.key.as_deref() == Some(&key))
        .filter(|m| crate::memory::recalls(m, &viewer))
        .max_by_key(|m| (m.updated_at, m.id))
}

/// What a fresh session after a rollover in `place` is given first (`agent` working for `asker`): that it rolled over,
/// where its memory is, and the latest handoff.
/// What the next session in each seat is told of what its session before left going (see `carried`).
static CARRIED: LazyLock<Mutex<HashMap<Seat, String>>> = LazyLock::new(Default::default);

/// The next session in `seat` is told `text` with its handoff, of what its session before left going through the
/// rollover (its background commands, drained: see `drain`).
pub fn carried(seat: Seat, text: String) {
    CARRIED.lock().unwrap_or_else(PoisonError::into_inner).insert(seat, text);
}

pub async fn seed(state: &AppState, agent: &User, asker: &User, place: Place) -> String {
    let memory = if crate::memory::session::polybius(state, agent.id).await {
        "Your memory's core is in your instructions (`recall` finds the rest)."
    } else {
        "Your memory file is in your instructions."
    };
    let handoff = match latest_handoff(state, agent.id, asker, place).await {
        Some(handoff) => format!(
            "Your handoff from the session before (written {} UTC):\n{}",
            &crate::db::utc(handoff.updated_at)[..16],
            handoff.text
        ),
        None => "The session before left no handoff here: `recall` what happened here lately.".to_owned(),
    };
    let carried = CARRIED.lock().unwrap_or_else(PoisonError::into_inner).remove(&Seat::new(place, agent.id));
    let carried = carried.map(|text| format!("\n\n{text}")).unwrap_or_default();
    format!(
        "A note from Polybius: your session here rolled over (its context was nearly full), so this is a fresh session. \
         {memory} Read the last messages here with `read` if you need them.\n\n{handoff}{carried}"
    )
}

// The tool.

/// `rollover { handoff?, go_on? }`: keeps the handoff (an episode for this place), and rolls the session over once its
/// turn ends (a piece of work run once, once it ends).
pub async fn tool(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let place = caller.place.ok_or("There is no session here to roll over.")?;
    let go_on = match &arguments["go_on"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => return Err("`go_on` is true or false.".into()),
    };
    let handoff = match &arguments["handoff"] {
        Value::Null => None,
        Value::String(text) if text.trim().is_empty() => None,
        Value::String(text) => Some(text.trim().to_owned()),
        _ => return Err("`handoff` is a text.".into()),
    };
    let seat = Seat::new(place, caller.agent.id);
    if crate::resident::is_live(seat.agent) && crate::resident::focus(seat.agent).map(|f| f.asker) != Some(caller.asker.id) {
        return Err("The session here works for someone else: it is not yours to roll over.".into());
    }
    if let Some(text) = &handoff {
        crate::memory::tools::keep_handoff(state, caller, text).await?;
    }
    let live = crate::resident::is_live(seat.agent);
    if !ask(seat, go_on) {
        return Err("No session of yours is measured here yet: nothing to roll over.".into());
    }
    if live {
        crate::work::roll_session(seat);
    }
    let latest = latest_handoff(state, caller.agent.id, &caller.asker, place).await;
    let mut answer = json!({
        "rolls_over": if live { "once this turn ends" } else { "once this piece of work ends" },
        "then": if go_on {
            "a fresh session starts at once and carries on with the work your handoff names"
        } else {
            "a fresh session starts with the next input here"
        },
        "subagents": "Subagents of this session still running have ten minutes after the turn ends to finish, then \
                      stop: their work, if unfinished, is for your handoff to name.",
    });
    match latest {
        Some(handoff) => {
            answer["handoff"] =
                json!({ "id": handoff.id, "written": format!("{} UTC", &crate::db::utc(handoff.updated_at)[..16]) });
        }
        None => answer["handoff"] = json!("none: the fresh session starts with only your memory"),
    }
    tracing::info!("The agent asked its session in channel {} to roll over (go on: {go_on})", place.0);
    Ok(answer)
}

/// After a rollover with work in progress, a fresh session in `place` carries it on at once, as a piece of work of its
/// own for `asker` (see `told`), given the handoff: once no other work is under way there, ten minutes at most. (Boxed:
/// the work it starts may roll over and carry on in turn.)
pub fn carry_on(
    state: AppState,
    agent: User,
    asker: User,
    channel: Channel,
    place: Place,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    const WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(10 * 60);
    Box::pin(async move {
        let what = "to carry on after its rollover";
        let Some((state, config)) = crate::told::as_agent(&state, &agent, what).await else { return };
        let seeded = seed(&state, &agent, &asker, place).await;
        let agent_id = agent.id;
        let carry = "Carry on with the work in progress your handoff names, here.";
        let words = move |_: bool| {
            if take_seed(Seat::new(place, agent_id)) { format!("{seeded}\n\n{carry}") } else { carry.to_owned() }
        };
        let at = crate::db::now();
        crate::told::deliver_as_work(&state, &config, &agent, &asker, &channel, place.1, at, &words, WAIT_AT_MOST, what).await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_scale_with_the_window() {
        assert_eq!((notice_at(1_000_000), safety_at(1_000_000)), (872_000, 984_000));
        assert_eq!((notice_at(400_000), safety_at(400_000)), (272_000, 384_000));
        assert_eq!((notice_at(200_000), safety_at(200_000)), (160_000, 184_000));
        // (A tiny window rolls over at its notice, never before.)
        assert_eq!(safety_at(10_000), notice_at(10_000));
    }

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

    #[tokio::test]
    async fn the_notice_comes_once_then_the_safety_net() {
        let (state, data, _users) = crate::agent_tools::tests::workspace("rollover-notice").await;
        // (An agent of its own: the trackers are the process's, and another test reads what its agent's sessions report.)
        let agent = 77_004;
        let place = Seat::new((77_001, None), agent);
        begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        assert_eq!(measured(place, 100_000), Due::Nothing);
        assert!(!near_full(place), "a turn failing now is no matter of room");
        let Due::Notice(words) = measured(place, 873_400) else { panic!("the notice") };
        assert!(near_full(place), "a turn failing now may be for want of room: the session rolls over");
        assert!(words.starts_with("Your context holds about 873,000 of 1,000,000 tokens."), "{words}");
        assert!(words.contains("key `handoff`") && words.contains("call `rollover`") && words.contains("at 984,000"));
        assert_eq!(measured(place, 900_000), Due::Nothing, "told once");
        assert_eq!(rolling(place), None);
        let Due::Urgent(words) = measured(place, 990_000) else { panic!("the safety net") };
        assert!(words.contains("rolls this session over as soon as this turn ends"), "{words}");
        assert_eq!(rolling(place), Some(Rolling::Forced));
        assert!(force(place), "a turn failing for want of room forces it too");
        assert_eq!(measured(place, 995_000), Due::Nothing, "told once too");
        // The agent may still say there is work to carry on.
        assert!(ask(place, true));
        assert_eq!(rolling(place), Some(Rolling::Asked { go_on: true }));
        // The same session resumed keeps what it was told; another starts anew, measured against its own window.
        begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        assert_eq!(measured(place, 996_000), Due::Nothing);
        // Another agent's session in the same place is measured apart.
        let other = Seat::new(place.place, agent + 1);
        begin(&state, other, "o1", Some("claude-opus-5-5"), false).await;
        assert_eq!((rolling(other), status(other).unwrap()["notice"].clone()), (None, json!("not yet")));
        assert_eq!(rolling(place), Some(Rolling::Asked { go_on: true }));
        begin(&state, place, "s2", Some("claude-haiku-4-5"), false).await;
        assert_eq!(rolling(place), None);
        assert!(matches!(measured(place, 170_000), Due::Notice(words) if words.contains("of 200,000 tokens")));
        // What the harness says beats the name; the heads' setting beats both.
        reported(place, 400_000);
        assert_eq!(status(place).unwrap()["rolls_over_at"], 384_000);
        crate::db::set_setting(&state.db, &key(agent), Some("300000")).await.unwrap();
        begin(&state, place, "s2", None, false).await;
        assert_eq!(status(place).unwrap()["window"], 300_000);
        assert_eq!(status(place).unwrap()["notice"], "given");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A harness that compacts its context itself is never told the notice nor rolled over for its size, never by
    /// the safety net nor once idle: only a request that did not fit even compacted rolls it over.
    #[tokio::test]
    async fn a_harness_that_compacts_is_rolled_over_only_when_a_request_does_not_fit() {
        let (state, data, _users) = crate::agent_tools::tests::workspace("rollover-compacts").await;
        let agent = 77_044;
        let place = Seat::new((77_041, None), agent);
        begin(&state, place, "n1", Some("kimi-k3.1-pro"), true).await;
        reported(place, 262_144);
        for tokens in [100_000, 240_000, 255_000, 262_000] {
            assert_eq!(measured(place, tokens), Due::Nothing, "{tokens}");
        }
        assert!(!near_full(place), "a turn failing is no matter of room unless its harness says so");
        assert!(!idle(place));
        assert_eq!(rolling(place), None);
        // (The mark its harness compacts at: the idle mark, or the window less the room it keeps when that is lower.)
        const { assert!(DEFAULT_IDLE_ROLLOVER > 262_144 - 36_000) };
        assert_eq!(status(place).unwrap()["compacts_at"], 262_144 - 36_000);
        let large = Seat::new((77_043, None), agent);
        begin(&state, large, "n2", Some("kimi-k3.1-pro"), true).await;
        reported(large, 1_000_000);
        assert_eq!(status(large).unwrap()["compacts_at"], DEFAULT_IDLE_ROLLOVER);
        // Its harness says a request did not fit even compacted: the fallback holds.
        assert!(overflowed("Prompt is too long: API Error: 413 (and it could not be compacted: the model wrote no summary)"));
        assert!(force(place));
        assert_eq!(rolling(place), Some(Rolling::Forced));
        // Claude Code's session, told the notice, is told it again after a compaction (once its compaction is on).
        let other = Seat::new((77_042, None), agent);
        begin(&state, other, "c1", Some("claude-opus-5-5"), false).await;
        assert!(matches!(measured(other, 873_400), Due::Notice(_)));
        assert_eq!(measured(other, 880_000), Due::Nothing);
        compacted(other);
        assert_eq!(status(other).unwrap()["notice"], "not yet");
        assert_eq!(measured(other, 200_000), Due::Nothing);
        assert!(matches!(measured(other, 873_400), Due::Notice(_)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn past_its_mark_a_session_rolls_over_once_a_turn_leaves_nothing_running() {
        let (state, data, _users) = crate::agent_tools::tests::workspace("rollover-idle").await;
        let agent = 77_014;
        let place = Seat::new((77_011, None), agent);
        begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        assert_eq!(idle_at(1_000_000, IDLE_AT), IDLE_AT);
        // Below its mark: nothing said, and idle it goes on.
        assert_eq!(measured(place, 150_000), Due::Nothing);
        assert!(!idle(place) && rolling(place).is_none());
        // Past it: told once to keep its handoff current, then rolled over at the first idle turn's end.
        let Due::Notice(words) = measured(place, 260_000) else { panic!("the idle notice") };
        assert!(words.starts_with("Your context holds about 260,000 tokens") && words.contains("key `handoff`"), "{words}");
        assert_eq!(measured(place, 280_000), Due::Nothing, "told once");
        assert!(idle(place));
        assert_eq!(rolling(place), Some(Rolling::Idle));
        // (One rolling over already for another reason keeps that reason.)
        assert!(ask(place, true) && idle(place));
        assert_eq!(rolling(place), Some(Rolling::Asked { go_on: true }));
        // A small window: its mark is its notice, said once as the notice.
        let small = Seat::new((77_012, None), agent);
        begin(&state, small, "h1", Some("claude-haiku-4-5"), false).await;
        assert_eq!(idle_at(200_000, IDLE_AT), 160_000);
        assert!(matches!(measured(small, 170_000), Due::Notice(words) if words.contains("of 200,000 tokens")));
        assert_eq!(measured(small, 175_000), Due::Nothing);
        assert!(idle(small));
        // An agent whose memory is a file keeps its handoff in `rollover`.
        assert!(idle_words(210_000, false).contains("`rollover`'s `handoff`"));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_wake_up_starts_fresh_from_the_handoff_unless_its_session_lives() {
        let (state, data, _users) = crate::agent_tools::tests::workspace("rollover-fresh").await;
        let seat = Seat::new((77_021, Some(5)), 77_024);
        // None kept: nothing to start afresh.
        assert!(!fresh(&state, seat).await);
        crate::jobs::keep(&state.db, seat.place, seat.agent, "w1", 0, 0).await;
        begin(&state, seat, "w1", None, false).await;
        assert!(fresh(&state, seat).await);
        assert!(crate::jobs::session(&state.db, seat.place, seat.agent).await.is_none(), "not resumed");
        assert!(status(seat).is_none() && take_seed(seat), "measured anew, given the handoff");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_turn_that_found_no_room_is_told_from_others_and_runs_again_once() {
        for full in [
            "Prompt is too long",
            "prompt is too long: 1012345 tokens > 1000000 maximum",
            "API Error: input length and `max_tokens` exceed context limit: 990000 + 32000 > 1000000",
            "This model's maximum context length is 128000 tokens.",
            "context_length_exceeded",
        ] {
            assert!(overflowed(full), "{full}");
        }
        let unreadable = format!("{}: 400 Bad Request: unknown parameter", crate::harness::native::model::UNREADABLE);
        for other in ["it broke", "API Error: 529 Overloaded", "Claude Code took too long", "", unreadable.as_str()] {
            assert!(!overflowed(other), "{other}");
        }
        // Forced only where a session is measured.
        let place = Seat::new((77_003, None), 77_004);
        assert!(!force(place));
        assert_eq!(rolling(place), None);
        // Each request runs again once; one among them run again already makes the whole turn's a failure.
        assert!(retry(&[77_101, 77_102]));
        assert!(!retry(&[77_102]));
        assert!(!retry(&[77_103, 77_101]));
        assert!(retry(&[77_103]));
        assert!(!retry(&[]), "nothing to run again");
    }

    #[test]
    fn a_notice_waits_for_the_next_input() {
        let place = Seat::new((77_002, Some(3)), 77_004);
        assert_eq!(take_note(place), None);
        queue_note(place, "Your context holds about 873,000 of 1,000,000 tokens.");
        let note = take_note(place);
        assert_eq!(
            with_note(note.as_deref(), "Bo wrote to you."),
            "A note from Polybius: Your context holds about 873,000 of 1,000,000 tokens.\n\nBo wrote to you."
        );
        assert_eq!(take_note(place), None, "carried once");
        assert_eq!(with_note(None, "Bo wrote to you."), "Bo wrote to you.");
    }

    #[tokio::test]
    async fn only_a_head_sets_the_window_and_it_is_checked() {
        let (state, data, users) = crate::agent_tools::tests::workspace("rollover-setting").await;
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
    async fn a_head_sets_where_an_agent_rolls_over_once_idle() {
        let (state, data, users) = crate::agent_tools::tests::workspace("rollover-idle-setting").await;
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
        // A session running takes it at once.
        let place = Seat::new((77_031, None), agent.id);
        begin(&state, place, "s1", Some("claude-opus-5-5"), false).await;
        assert_eq!(set(head, 123_000).await.unwrap().0.tokens, 123_000);
        assert_eq!(idle_setting(&state, agent.id).await, 123_000);
        assert!(matches!(measured(place, 124_000), Due::Notice(_)));
        assert!(idle(place));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
