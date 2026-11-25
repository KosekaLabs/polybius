//! Suggestions in the message box: as someone writes, grey words after the caret say how their message might go on,
//! taken with Tab (or →), or a tap on them. A head turns them on for the workspace (Settings, Workspace, Suggestions),
//! choosing the model that writes them from the providers (`providers`): a model with no thinking, quick and small
//! (a server's own, through Ollama or llama.cpp, keeps every word on the server). Each person may turn them off for
//! themselves. The model is no party: it shows nowhere, posts nothing and reads only what is given to it here.
//!
//! - **What it is given:** the place's latest messages (a thread's, with its first message), the person's own latest
//!   messages elsewhere, for their style and language, their name and bio, and what they wrote so far (up to the
//!   caret, at its end).
//! - **What it answers:** at most the end of the sentence being written, or, after a finished sentence or in an empty
//!   box, the next sentence. Asked for the sentence whole (from its start), so that its words join the typed ones
//!   exactly; what follows the typed part is the suggestion.
//! - **Counted:** what it used of the provider is counted for the person it suggested to (`suggestion_usage` in
//!   `accounts.db`), shown with the providers' usage.
//! - **Kept a moment:** the same text in the same place, with no new message there, gets the same suggestion again
//!   without asking the provider (`CACHE`).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{
    ChannelKind, EditSuggestions, Id, Message, SuggestFor, Suggestion, Suggestions, User, access::Act, words::words,
};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, now, set_setting, setting},
    error::{ApiError, ApiResult},
    providers::{ANTHROPIC_VERSION, Stored, Style},
};

const ON: &str = "suggestions_on";
const PROVIDER: &str = "suggestions_provider";
const MODEL: &str = "suggestions_model";

/// The setting that says someone turned them off for themselves.
fn off_key(user: Id) -> String {
    format!("suggestions_off:{user}")
}

/// How long a provider may take to answer: past it, no suggestion.
const ANSWERING: Duration = Duration::from_secs(15);
/// The most the model may write.
const MAX_TOKENS: u32 = 80;
/// The longest suggestion shown, in characters.
const MAX_CHARS: usize = 240;
/// The longest text taken from the box, in characters (its end).
const MAX_TEXT: usize = 4000;
/// How many of the place's latest messages it reads, and how much of them at most (characters, the newest kept).
const PLACE_MESSAGES: i64 = 30;
const PLACE_CHARS: usize = 9000;
/// How many of the person's own latest messages elsewhere it reads, and how much of each.
const OWN_MESSAGES: i64 = 12;
const OWN_CHARS: usize = 300;
/// How much of one message of the place it reads.
const MESSAGE_CHARS: usize = 800;

/// The workspace's choice: on or off, the provider (its id, as text) and the model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub on: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// The workspace's choice, as kept.
pub async fn choice(db: &Db) -> Choice {
    let read = |key| async move { setting(db, key).await.ok().flatten().filter(|v| !v.trim().is_empty()) };
    Choice { on: read(ON).await.as_deref() == Some("1"), provider: read(PROVIDER).await, model: read(MODEL).await }
}

/// Whether the person `user` turned them off for themselves.
async fn off_for(db: &Db, user: Id) -> bool {
    setting(db, &off_key(user)).await.ok().flatten().as_deref() == Some("1")
}

/// Whether the workspace of `state` writes its suggestions with the provider `id` (it may not be removed meanwhile).
pub async fn uses(state: &AppState, id: Id) -> bool {
    let choice = choice(&state.db).await;
    choice.provider.as_deref().and_then(|p| p.trim().parse::<Id>().ok()) == Some(id)
}

/// `GET /api/suggestions`: whether they are on, and for the person asking; a head sees the choice and the providers.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Suggestions>> {
    Ok(Json(shown(&state, &me).await?))
}

async fn shown(state: &AppState, me: &User) -> ApiResult<Suggestions> {
    let choice = choice(&state.db).await;
    let standing = crate::access::standing(&state.db, me).await?;
    let manage = polybius_protocol::access::may(&standing, Act::SetSuggestions, None);
    let (provider, model, providers) = if manage {
        (choice.provider.clone(), choice.model.clone(), crate::providers::choices(state).await)
    } else {
        (None, None, Vec::new())
    };
    Ok(Suggestions { on: choice.on, off_for_me: off_for(&state.db, me.id).await, provider, model, manage, providers })
}

/// `PUT /api/suggestions`: a head turns them on or off for the workspace and chooses their provider and model; anyone
/// turns them off or on again for themselves.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<EditSuggestions>,
) -> ApiResult<Json<Suggestions>> {
    if me.is_agent {
        return Err(ApiError::Forbidden(words("An agent has no suggestions.")));
    }
    let before = choice(&state.db).await;
    if form.on.is_some() || form.provider.is_some() || form.model.is_some() {
        crate::access::require_of(&state.db, &me, Act::SetSuggestions).await?;
    }
    if let Some(provider) = form.provider.as_deref().map(str::trim) {
        if provider.is_empty() {
            set_setting(&state.db, PROVIDER, None).await?;
        } else {
            let id = provider.parse::<Id>().map_err(|_| ApiError::BadRequest("There is no such provider.".into()))?;
            crate::providers::get(&state, id).await?.ok_or_else(|| ApiError::BadRequest("There is no such provider.".into()))?;
            set_setting(&state.db, PROVIDER, Some(&id.to_string())).await?;
        }
    }
    if let Some(model) = form.model.as_deref().map(str::trim) {
        if model.chars().count() > 200 || model.chars().any(char::is_control) {
            return Err(ApiError::BadRequest("A model's name is at most 200 characters.".into()));
        }
        set_setting(&state.db, MODEL, (!model.is_empty()).then_some(model)).await?;
    }
    let now_chosen = choice(&state.db).await;
    match form.on {
        Some(true) if now_chosen.provider.is_none() || now_chosen.model.is_none() => {
            return Err(ApiError::BadRequest(words("Choose the provider and the model first.")));
        }
        Some(on) => set_setting(&state.db, ON, Some(if on { "1" } else { "0" })).await?,
        None if now_chosen.provider.is_none() || now_chosen.model.is_none() => set_setting(&state.db, ON, Some("0")).await?,
        None => {}
    }
    if choice(&state.db).await.on != before.on {
        // (Everyone's message boxes start or stop asking.)
        let space = crate::space::shown(&state).await?;
        state.live.send_all(polybius_protocol::Event::SpaceUpdated(space));
    }
    if let Some(off) = form.off_for_me {
        set_setting(&state.db, &off_key(me.id), off.then_some("1")).await?;
    }
    clear_cache();
    Ok(Json(shown(&state, &me).await?))
}

/// `POST /api/channels/{id}/suggest`: how what the person is writing there might go on (empty: nothing to suggest).
pub async fn suggest(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<SuggestFor>,
) -> ApiResult<Json<Suggestion>> {
    let nothing = || Ok(Json(Suggestion::default()));
    if me.is_agent {
        return nothing();
    }
    let channel = crate::chat::accessible_channel(&state.db, id, &me).await?;
    let choice = choice(&state.db).await;
    let (true, Some(model)) = (choice.on, choice.model.as_deref()) else { return nothing() };
    if off_for(&state.db, me.id).await {
        return nothing();
    }
    let Some(provider) = crate::providers::named(&state, choice.provider.as_deref()).await else { return nothing() };
    let thread = match form.thread_root {
        Some(root) => match crate::chat::message_by_id(&state.db, root).await? {
            Some(message) if message.channel_id == channel.id => Some(message),
            _ => return Err(ApiError::NotFound("This thread does not exist.".into())),
        },
        None => None,
    };
    let text = tail(&form.text.replace('\u{FFFC}', "[file]"), MAX_TEXT);
    let mut messages = crate::chat::messages_in(&state.db, channel.id, form.thread_root, Some(PLACE_MESSAGES)).await?;
    // (A long thread's first message, past the newest read, is read too.)
    if let Some(root) = thread.filter(|root| messages.first().is_none_or(|m| m.id != root.id)) {
        messages.insert(0, root);
    }
    let last = messages.last().map_or(0, |m| m.id);
    let cached = format!("{}:{}:{}:{:?}:{last}:{text}", state.workspace.id, me.id, channel.id, form.thread_root);
    if let Some(known) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&cached).cloned() {
        return Ok(Json(Suggestion { text: known }));
    }
    let users = crate::auth::all_users(&state.db).await?;
    let name_of = |id: Id| {
        users.iter().find(|u| u.id == id).map_or_else(|| "someone".to_owned(), |u| format!("{} (@{})", u.display_name, u.username))
    };
    let place = match channel.kind {
        ChannelKind::Direct => {
            let others = channel.members.iter().filter(|m| **m != me.id).map(|m| name_of(*m)).collect::<Vec<_>>();
            if others.is_empty() {
                "their own notes, a conversation with themselves".to_owned()
            } else {
                format!("a direct conversation with {}", others.join(", "))
            }
        }
        ChannelKind::Channel if channel.topic.trim().is_empty() => format!("the channel #{}", channel.display_name),
        ChannelKind::Channel => format!("the channel #{} ({})", channel.display_name, channel.topic.trim()),
    };
    let place = if form.thread_root.is_some() { format!("a thread in {place}") } else { place };
    let lines = latest_lines(&messages, &name_of);
    let own = own_lines(&state.db, me.id, channel.id).await?;
    let space = crate::space::space(&state.db).await.map(|s| s.name).unwrap_or_default();
    let partial = unfinished(&text);
    let prompt = prompt(&Context {
        workspace: &space,
        place: &place,
        me: &me,
        language: form.language.as_deref(),
        lines: &lines,
        own: &own,
        text: &text,
        partial,
    });
    let key = match provider.key(&state.layout) {
        Ok(key) => key,
        Err(e) => {
            tracing::error!("Provider {}'s key could not be opened: {e}", provider.id);
            return nothing();
        }
    };
    let answer = match ask(&provider, key.as_deref(), model, SYSTEM, &prompt).await {
        Ok(answer) => answer,
        Err(problem) => {
            tracing::warn!("A suggestion could not be had from provider {}: {problem}", provider.id);
            return nothing();
        }
    };
    record(&state.accounts, state.workspace.id, me.id, provider.id, answer.input, answer.output).await;
    let suggestion = continuation(&text, partial, &answer.text);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= 500 {
        cache.clear();
    }
    cache.insert(cached, suggestion.clone());
    Ok(Json(Suggestion { text: suggestion }))
}

/// What was suggested lately, by who, where, after which message, for which text.
static CACHE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn clear_cache() {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// The end of `text`, `max` characters at most.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

/// The start of `text`, `max` characters at most (an ellipsis where it was cut).
fn head(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

/// A message as the model reads it: its words (a file's place said), and its voice messages' transcripts.
fn said(message: &Message, max: usize) -> String {
    let body = polybius_protocol::marks::replace(&message.body, |_| Some("[file]".to_owned()));
    let mut out = body.trim().to_owned();
    for attachment in &message.attachments {
        if let Some(transcript) = attachment.transcript.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&format!("[voice message: \"{transcript}\"]"));
        }
    }
    head(&out.replace('\n', " ⏎ "), max)
}

/// The place's latest messages, one a line, as many of the newest as fit, oldest first.
fn latest_lines(messages: &[Message], name_of: &impl Fn(Id) -> String) -> Vec<String> {
    let mut lines = Vec::new();
    let mut used = 0;
    for message in messages.iter().rev() {
        let words = said(message, MESSAGE_CHARS);
        if words.is_empty() {
            continue;
        }
        let line = format!("{}: {words}", name_of(message.author_id));
        used += line.chars().count();
        if used > PLACE_CHARS {
            break;
        }
        lines.push(line);
    }
    lines.reverse();
    lines
}

/// The person's own latest messages elsewhere than `here`, oldest first.
async fn own_lines(db: &Db, me: Id, here: Id) -> ApiResult<Vec<String>> {
    let ids = {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                "SELECT id FROM messages WHERE author_id = ?1 AND channel_id != ?2 ORDER BY id DESC LIMIT ?3",
                (me, here, OWN_MESSAGES),
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(row.get::<Id>(0)?);
        }
        ids
    };
    let mut messages = crate::chat::messages_by_ids(db, &ids).await?;
    messages.sort_by_key(|m| m.id);
    Ok(messages.iter().map(|m| said(m, OWN_CHARS)).filter(|s| !s.is_empty()).collect())
}

/// The sentence still being written at the end of `text` (empty after a finished sentence, a line's end, or nothing).
fn unfinished(text: &str) -> &str {
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let ends = match c {
            '\n' => true,
            '.' | '!' | '?' | '…' | '。' | '！' | '？' => chars.peek().is_some_and(|(_, next)| next.is_whitespace()),
            _ => false,
        };
        if ends {
            start = at + c.len_utf8();
        }
    }
    let rest = text[start..].trim_start();
    // (A sentence just ended, without its space yet: none under way.)
    if rest.ends_with(['.', '!', '?', '…']) && rest.chars().count() > 1 { "" } else { rest }
}

/// What the model is told every time.
const SYSTEM: &str = "You suggest how a person's chat message goes on while they write it, in their team's chat. \
You write as that person, in their voice, their language and their style, never as an assistant, and never to the \
reader. Answer with the suggested words only: no quotes, no explanation, no notes, no markup around them. Keep it \
short: at most the rest of the sentence being written, or, when nothing of a sentence is written yet, one sentence \
that would plausibly come next. Never more than one sentence. When you have no good guess, answer with nothing at all.";

struct Context<'a> {
    workspace: &'a str,
    place: &'a str,
    me: &'a User,
    language: Option<&'a str>,
    lines: &'a [String],
    own: &'a [String],
    text: &'a str,
    partial: &'a str,
}

/// What the model is asked, with all it is given.
fn prompt(c: &Context) -> String {
    let who = format!("{} (@{})", c.me.display_name, c.me.username);
    let mut out = format!("Workspace: {}\nWhere they write: {}\nThe person writing: {who}\n", c.workspace, c.place);
    if !c.me.bio.trim().is_empty() {
        out.push_str(&format!("Their bio: {}\n", head(c.me.bio.trim(), 400)));
    }
    if let Some(language) = c.language.filter(|l| !l.trim().is_empty()) {
        out.push_str(&format!("Their app is shown in the language: {language}\n"));
    }
    out.push_str("\nThe latest messages here, oldest first:\n");
    if c.lines.is_empty() {
        out.push_str("(none yet)\n");
    }
    for line in c.lines {
        out.push_str(line);
        out.push('\n');
    }
    if !c.own.is_empty() {
        out.push_str(&format!("\nSome of {who}'s own latest messages elsewhere, for their style:\n"));
        for line in c.own {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
    }
    if c.text.trim().is_empty() {
        out.push_str(&format!(
            "\n{who} has written nothing yet. Answer with the first sentence they would most likely write here, or with \
             nothing if no message from them is likely now."
        ));
    } else if c.partial.is_empty() {
        out.push_str(&format!(
            "\nWhat {who} has written so far:\n<<<\n{}\n>>>\nAnswer with the one sentence they would most likely write next.",
            c.text
        ));
    } else {
        out.push_str(&format!(
            "\nWhat {who} has written so far:\n<<<\n{}\n>>>\nThe sentence they are writing starts \"{}\". Answer with that \
             sentence whole, from its first word to its end, exactly as typed where it is typed.",
            c.text, c.partial
        ));
    }
    out
}

/// A provider's answer: its words and what it used.
struct Answer {
    text: String,
    input: u64,
    output: u64,
}

/// Asks the provider for the words, in its API's way, with no thinking.
async fn ask(provider: &Stored, key: Option<&str>, model: &str, system: &str, prompt: &str) -> Result<Answer, String> {
    let client = reqwest::Client::builder().timeout(ANSWERING).build().map_err(|e| e.to_string())?;
    let style = provider.kind().style;
    let (path, body) = match style {
        Style::Anthropic => (
            "messages",
            json!({
                "model": model,
                "max_tokens": MAX_TOKENS,
                "system": system,
                "messages": [{ "role": "user", "content": prompt }],
            }),
        ),
        Style::OpenAi => {
            let mut body = json!({
                "model": model,
                "messages": [{ "role": "system", "content": system }, { "role": "user", "content": prompt }],
            });
            match provider.kind().id {
                // (OpenAI's newer models take only this, and refuse a temperature other than theirs.)
                "openai" => body["max_completion_tokens"] = json!(MAX_TOKENS),
                kind => {
                    body["max_tokens"] = json!(MAX_TOKENS);
                    body["temperature"] = json!(0.3);
                    match kind {
                        "openrouter" => body["reasoning"] = json!({ "enabled": false }),
                        "ollama" => {
                            body["reasoning_effort"] = json!("none");
                            body["think"] = json!(false);
                        }
                        _ => body["chat_template_kwargs"] = json!({ "enable_thinking": false }),
                    }
                }
            }
            ("chat/completions", body)
        }
    };
    let mut request = client.post(format!("{}/{path}", provider.url)).json(&body);
    if let Some(key) = key {
        for (name, value) in crate::providers::authorization(style, key) {
            request = request.header(name, value);
        }
    }
    if style == Style::Anthropic {
        request = request.header("anthropic-version", ANTHROPIC_VERSION);
    }
    let answer = request.send().await.map_err(|e| e.without_url().to_string())?;
    let status = answer.status();
    if !status.is_success() {
        let said = answer.text().await.unwrap_or_default();
        return Err(format!("it answered {status}: {}", head(&said, 300)));
    }
    let body: Value = answer.json().await.map_err(|_| "its answer was not JSON".to_owned())?;
    let count = |v: &Value| v.as_u64().unwrap_or(0);
    Ok(match style {
        Style::Anthropic => Answer {
            text: body["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<String>(),
            input: count(&body["usage"]["input_tokens"]),
            output: count(&body["usage"]["output_tokens"]),
        },
        Style::OpenAi => Answer {
            text: body["choices"][0]["message"]["content"].as_str().unwrap_or_default().to_owned(),
            input: count(&body["usage"]["prompt_tokens"]),
            output: count(&body["usage"]["completion_tokens"]),
        },
    })
}

/// What to show after `text` from the model's `answer`: the rest of the sentence `partial` (the end of `text`) when
/// the answer starts with it, else the answer as what comes next, a space before it where words would run together.
fn continuation(text: &str, partial: &str, answer: &str) -> String {
    let mut answer = answer.to_owned();
    // (A model that thinks aloud anyway: its thoughts are not the answer.)
    while let (Some(start), Some(end)) = (answer.find("<think>"), answer.find("</think>")) {
        if end < start {
            break;
        }
        answer.replace_range(start..end + "</think>".len(), "");
    }
    let answer = answer.trim().trim_start_matches("<<<").trim_end_matches(">>>").trim();
    let answer = answer.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let answer = strip_quotes(answer);
    if answer.is_empty() {
        return String::new();
    }
    let rest = match after_prefix(answer, partial) {
        Some(rest) => rest.to_owned(),
        None => {
            let joins = text.chars().last().is_some_and(|c| !c.is_whitespace())
                && answer.chars().next().is_some_and(char::is_alphanumeric);
            if joins { format!(" {answer}") } else { answer.to_owned() }
        }
    };
    let rest = if text.ends_with(char::is_whitespace) { rest.trim_start().to_owned() } else { rest };
    let cut = head(&rest, MAX_CHARS);
    if cut.trim().is_empty() { String::new() } else { cut }
}

/// The answer without quotes around it all.
fn strip_quotes(answer: &str) -> &str {
    for (open, close) in [('"', '"'), ('“', '”'), ('«', '»')] {
        let quotes =
            if open == close { answer.matches(open).count() } else { answer.matches(open).count() + answer.matches(close).count() };
        if answer.chars().count() > 2 && answer.starts_with(open) && answer.ends_with(close) && quotes == 2 {
            return answer[open.len_utf8()..answer.len() - close.len_utf8()].trim();
        }
    }
    answer
}

/// What follows `prefix` at the start of `answer`, letters' case and runs of spaces aside (none if it does not start
/// with it; an empty prefix gives nothing either, the answer being a new sentence).
fn after_prefix<'a>(answer: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.trim().is_empty() {
        return None;
    }
    let mut rest = answer.char_indices().peekable();
    let mut wanted = prefix.chars().peekable();
    while let Some(want) = wanted.next() {
        if want.is_whitespace() {
            while wanted.peek().is_some_and(|c| c.is_whitespace()) {
                wanted.next();
            }
            if !rest.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                // (A space typed last, which the answer may hold or not.)
                if wanted.peek().is_none() {
                    break;
                }
                return None;
            }
            while rest.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                rest.next();
            }
            continue;
        }
        let (_, got) = rest.next()?;
        if !got.to_lowercase().eq(want.to_lowercase()) {
            return None;
        }
    }
    let at = rest.peek().map_or(answer.len(), |(at, _)| *at);
    Some(&answer[at..])
}

/// Counts what a suggestion used of a provider, for the person it was for, in the workspace (by day).
async fn record(accounts: &Db, workspace: Id, user: Id, provider: Id, input: u64, output: u64) {
    let day = now() / 86_400_000;
    let (input, output) = (i64::try_from(input).unwrap_or(i64::MAX), i64::try_from(output).unwrap_or(i64::MAX));
    let conn = accounts.conn().await;
    let counted = conn
        .execute(
            "INSERT INTO suggestion_usage (workspace_id, user_id, provider_id, day, requests, input_tokens, output_tokens)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)
             ON CONFLICT (workspace_id, user_id, provider_id, day) DO UPDATE SET requests = requests + 1,
                 input_tokens = input_tokens + excluded.input_tokens, output_tokens = output_tokens + excluded.output_tokens",
            (workspace, user, provider, day, input, output),
        )
        .await;
    if let Err(e) = counted {
        tracing::warn!("What a suggestion used of provider {provider} could not be counted: {e}");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{Router, routing};
    use polybius_protocol::NewProvider;

    use super::*;

    /// A stand-in for a provider's API on the loopback, answering `/v1/chat/completions` with `answer`, and keeping
    /// the requests it got.
    async fn fake_chat(answer: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let chat = move |Json(body): Json<Value>| {
            let kept = kept.clone();
            async move {
                kept.lock().unwrap().push(body);
                Json(json!({
                    "choices": [{ "message": { "role": "assistant", "content": answer } }],
                    "usage": { "prompt_tokens": 120, "completion_tokens": 9 },
                }))
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/v1/chat/completions", routing::post(chat))).await });
        (format!("http://{at}/v1"), seen)
    }

    async fn put(state: &AppState, me: &User, form: EditSuggestions) -> ApiResult<Suggestions> {
        edit(State(state.clone()), CurrentUser(me.clone()), Json(form)).await.map(|Json(s)| s)
    }

    async fn ask_as(state: &AppState, me: &User, channel: Id, text: &str) -> ApiResult<String> {
        let form = SuggestFor { thread_root: None, text: text.into(), language: Some("en-GB".into()) };
        suggest(State(state.clone()), CurrentUser(me.clone()), Path(channel), Json(form)).await.map(|Json(s)| s.text)
    }

    #[tokio::test]
    async fn a_head_turns_suggestions_on_and_they_finish_the_sentence() {
        let (state, data, users) = crate::agent_tools::tests::workspace("suggestions").await;
        let (ada, bo) = (&users[0], &users[1]);
        let (url, seen) = fake_chat("I think we should ship it today.").await;
        let form = NewProvider {
            kind: "llama-cpp".into(),
            name: "Local".into(),
            url: Some(url),
            key: None,
            shared: false,
        };
        let added = crate::providers::tests::add(&state, ada, form).await.unwrap();
        let provider = added.providers[0].id;
        let team = crate::chat::all_channels(&state.db).await.unwrap().into_iter().find(|c| c.name == "team").unwrap();
        // Off: nothing, and nothing asked.
        assert_eq!(ask_as(&state, bo, team.id, "I thin").await.unwrap(), "");
        // A member may not turn them on; a head may not without a provider and a model.
        let on = EditSuggestions { on: Some(true), ..EditSuggestions::default() };
        assert!(matches!(put(&state, bo, on.clone()).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(put(&state, ada, on.clone()).await, Err(ApiError::BadRequest(_))));
        let choose = EditSuggestions {
            provider: Some(provider.to_string()),
            model: Some("small".into()),
            on: Some(true),
            ..EditSuggestions::default()
        };
        let shown = put(&state, ada, choose).await.unwrap();
        assert!(shown.on && shown.manage);
        assert!(crate::space::space(&state.db).await.unwrap().suggestions);
        // The rest of the sentence, from the place's messages and the person's own.
        assert_eq!(ask_as(&state, bo, team.id, "I thin").await.unwrap(), "k we should ship it today.");
        {
            let seen = seen.lock().unwrap();
            let [asked] = &seen[..] else { panic!("{seen:?}") };
            assert_eq!(asked["model"], "small");
            assert_eq!(asked["chat_template_kwargs"]["enable_thinking"], false);
            let prompt = asked["messages"][1]["content"].as_str().unwrap();
            assert!(prompt.contains("Bo (@bo): Lunch?"), "{prompt}");
            assert!(prompt.contains("starts \"I thin\""), "{prompt}");
        }
        // The same again: kept, not asked twice. Counted for Bo.
        assert_eq!(ask_as(&state, bo, team.id, "I thin").await.unwrap(), "k we should ship it today.");
        assert_eq!(seen.lock().unwrap().len(), 1);
        let Json(listed) = crate::providers::list(State(state.clone()), CurrentUser(ada.clone())).await.unwrap();
        let [used] = &listed.usage[..] else { panic!("{:?}", listed.usage) };
        assert_eq!((used.agent.as_str(), used.requests, used.input_tokens, used.suggestions), ("bo", 1, 120, true));
        // The provider cannot be removed while they use it.
        let removed = crate::providers::remove(State(state.clone()), CurrentUser(ada.clone()), Path(provider)).await;
        assert!(matches!(removed, Err(ApiError::Conflict(_))));
        // Bo turns them off for himself: nothing for him.
        let off = EditSuggestions { off_for_me: Some(true), ..EditSuggestions::default() };
        let mine = put(&state, bo, off).await.unwrap();
        assert!(mine.off_for_me && !mine.manage && mine.providers.is_empty());
        assert_eq!(ask_as(&state, bo, team.id, "I thin").await.unwrap(), "");
        // Never in a place one is not in, nor for an agent.
        let general = crate::chat::all_channels(&state.db).await.unwrap().into_iter().find(|c| c.name == "general").unwrap();
        assert!(ask_as(&state, &users[2], general.id, "Hi").await.is_err());
        assert_eq!(ask_as(&state, &users[3], team.id, "Hi").await.unwrap(), "");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_sentence_under_way_is_found() {
        assert_eq!(unfinished(""), "");
        assert_eq!(unfinished("I think we sh"), "I think we sh");
        assert_eq!(unfinished("Done. Then we"), "Then we");
        assert_eq!(unfinished("Done.\nThen  "), "Then  ");
        assert_eq!(unfinished("Done. "), "");
        assert_eq!(unfinished("Done."), "");
        assert_eq!(unfinished("Version 1.2 is"), "Version 1.2 is");
    }

    #[test]
    fn the_answer_joins_what_is_typed() {
        // The sentence whole: the rest of it.
        assert_eq!(continuation("I thin", "I thin", "I think we should ship it."), "k we should ship it.");
        assert_eq!(continuation("Ok. i think ", "i think ", "I think  so."), "so.");
        // Not starting with it: what comes next, a space where words would run together.
        assert_eq!(continuation("Hello", "Hello", "there, how are you?"), " there, how are you?");
        assert_eq!(continuation("Hello ", "Hello ", "there"), "there");
        // A new sentence after a finished one.
        assert_eq!(continuation("Done.", "", "Shall we test it?"), " Shall we test it?");
        assert_eq!(continuation("", "", "\"Good morning!\""), "Good morning!");
        // Thoughts, more lines, nothing.
        assert_eq!(continuation("", "", "<think>hm</think>\nSure.\nAnd more."), "Sure.");
        assert_eq!(continuation("Hi", "Hi", "   "), "");
        assert_eq!(continuation("I think", "I think", "I think"), "");
    }

    #[test]
    fn a_long_answer_is_cut() {
        let long = "word ".repeat(100);
        assert!(continuation("", "", &long).chars().count() <= MAX_CHARS + 1);
    }
}
