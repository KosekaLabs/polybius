//! The model, as Polybius's harness asks it: one request at a time, streamed, through Polybius's gateway (see
//! `gateway`), in either of the two APIs it speaks.
//!
//! - **OpenAI's chat completions** (`POST …/chat/completions`), which most providers speak (OpenCode Zen's
//!   chat-completions models among them): server-sent events of `choices[0].delta` (its `content`, its
//!   `reasoning_content` or `reasoning`, its `tool_calls` by index), `usage` at the end (`stream_options.include_usage`).
//!   What the model thought is given back with its message (`reasoning_content`), as models that think between tool
//!   calls need.
//! - **Anthropic's messages** (`POST …/messages`): `message_start`, `content_block_start`/`_delta`/`_stop` (text,
//!   thinking with its signature, a tool use's input as JSON in parts), `message_delta` (the stop reason, the tokens
//!   written). Thinking blocks are given back as they came; the prompt is cached (`cache_control`, the top-level form,
//!   which puts the cache's mark on the last block).
//!
//! - **Thinking:** an Anthropic model thinks as its catalog says it can (`Endpoint::thinking`): adaptively for those that
//!   decide how much themselves (Claude 4.6 on), its thoughts summarized, or with a budget for those before; an
//!   OpenAI-compatible model is given back its thoughts in the field its catalog names (`reasoning_field`, Zen's
//!   `compatibility.reasoning_field`), and no other is (a server that does not know the field may refuse it).
//! - **Failures:** a request that fails for a reason that passes (429, 5xx, Anthropic's `overloaded_error`, the
//!   connection, a stream cut short, an error inside the stream of the same kinds) is tried again after a while that
//!   grows (or the time `retry-after` says), up to `ATTEMPTS` and two minutes of waiting in all (`MOST_WAIT`); a
//!   context that no longer fits the model's window, whatever words or code its provider says it with (`overflow`;
//!   never a rate limit, a 429 or a server's error, whatever their words), is told as such (`Failure::Overflow`), so
//!   the harness compacts the conversation and tries again (see `compact`), and learns the window from the words when
//!   they say it (`stated_window`); a request refused for what the stored conversation holds (a picture the model does
//!   not take, tool uses' ids its API does not accept) is mended and tried once more (`mend`); any other failure ends
//!   the turn with the provider's own words.
//! - **What it may write:** each request asks for no more than the room its window has left (`Endpoint::limit`, see
//!   `compact::Marks::room`), nor more than the model's most (`most_output`), in both APIs.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::conversation::{Block, Image, Message, Role};

/// The two APIs the harness speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// OpenAI's chat completions (and every server compatible with it).
    #[default]
    OpenAi,
    Anthropic,
}

/// Where the model is reached, and how: the gateway's address and the session's token for it (never a key), the API,
/// the model and its effort, and what is known of the model (its window, the most it writes, whether it reads pictures).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub url: String,
    pub token: String,
    pub api: Api,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub window: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
    #[serde(default)]
    pub images: bool,
    /// How an Anthropic model thinks, as its catalog says (`adaptive`, `budget`; none: it is not asked to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The field an OpenAI-compatible model is given its thoughts back in, when its catalog names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    /// Whether the most it may write is sent as `max_completion_tokens` (OpenAI's own API), not `max_tokens`.
    #[serde(default)]
    pub completion_tokens: bool,
    /// The most this one request may write, when less than the model's most: the room its window has left beside the
    /// conversation (see `compact::Marks::room`). Never told by the server: the harness sets it before each request.
    #[serde(skip)]
    pub limit: Option<u64>,
    /// Whether the model may use none of the tools it is shown (a request that summarises the conversation, see
    /// `compact`). OpenAI's API is told so (`tool_choice` `none`); Anthropic's is not, as a `tool_choice` changed would
    /// cost the conversation's cache, which is the reason the tools are shown at all: the request says it in words.
    #[serde(skip)]
    pub tools_barred: bool,
}

/// A tool, as the model is offered it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// What one request took, in tokens: read anew, read from the cache, written to the cache, and written out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Usage {
    /// Adds another request's.
    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
    }
}

/// The model's answer to one request: its message, its id, what it took, and whether it was cut short by its length.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub id: String,
    pub message: Message,
    pub usage: Usage,
    pub truncated: bool,
}

/// Why a request failed: for a while (it is tried again), or for good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Passing {
        why: String,
        after: Option<Duration>,
    },
    /// The token was refused: asked anew of the server, then tried again once.
    Token(String),
    /// The conversation no longer fits the model's window (see `overflow`).
    Overflow(String),
    /// Refused for good: with the status, when an HTTP one said it (a 400 may be mended, see `mend`).
    Final {
        why: String,
        status: Option<u16>,
    },
}

/// How many times a request is tried, at most, while it fails for a reason that passes, and the longest it waits in all
/// meanwhile (what `retry-after` says included).
pub const ATTEMPTS: u32 = 8;
pub const MOST_WAIT: Duration = Duration::from_secs(120);

/// How long to wait before the attempt after `attempt` (counting from 1): 2, 4, 8… seconds, a minute at most, or what
/// the provider said.
pub fn backoff(attempt: u32, said: Option<Duration>) -> Duration {
    let grown = Duration::from_secs(2u64.saturating_pow(attempt.min(6))).min(Duration::from_secs(60));
    said.map_or(grown, |said| said.min(MOST_WAIT))
}

/// How a turn whose conversation did not fit its model's window even compacted (see `compact`) is told, as Claude Code
/// tells it (the server rolls such a session over, see `rollover::overflowed`); and how one whose request its provider
/// refused even mended is told (a failed turn, the session going on as it is).
pub const OVERFLOW: &str = "Prompt is too long";
pub const UNREADABLE: &str = "The conversation can no longer be read by this model";

/// The window a model is taken to have when its catalog does not say it, in tokens: the smallest of today's models
/// that work with tools take as much.
pub const GUESSED_WINDOW: u64 = 128_000;

/// Whether a provider's error says the conversation no longer fits the model's window: by its code or type
/// (OpenAI's `context_length_exceeded`, Anthropic's `request_too_large`, others' alike), or its words (Anthropic's
/// "prompt is too long", OpenAI's "maximum context length", and the other providers' own, the Asian ones' among them).
pub fn overflow(code: &str, words: &str) -> bool {
    const CODES: [&str; 6] = [
        "context_length_exceeded",
        "request_too_large",
        "context_window_exceeded",
        "model_context_window_exceeded",
        "string_above_max_length",
        "tokens_limit_reached",
    ];
    const WORDS: [&str; 14] = [
        "prompt is too long",
        "maximum context length",
        "context length",
        "context window",
        "context_length_exceeded",
        "exceeds the maximum number of tokens",
        "exceed context limit",
        "too many tokens",
        "token limit",
        "input is too long",
        "input length",
        "prompt exceeds max length",
        "range of input length",
        "request too large",
    ];
    // (A rate limit counts tokens too, by the minute: it passes, and is never taken for a window too small.)
    const LIMITS: [&str; 4] = ["rate limit", "rate_limit", "per minute", "per day"];
    let (code, words) = (code.to_lowercase(), words.to_lowercase());
    if LIMITS.iter().any(|l| code.contains(l) || words.contains(l)) {
        return false;
    }
    CODES.iter().any(|c| code.contains(c)) || WORDS.iter().any(|w| words.contains(w))
}

/// The window a provider's words say the model has, when they say it, in tokens: OpenAI's (and most servers') "maximum
/// context length is 131072 tokens", Anthropic's "prompt is too long: 210000 tokens > 200000 maximum", and the like
/// ("context window of …", "context length of …").
pub fn stated_window(words: &str) -> Option<u64> {
    let words = words.to_lowercase();
    // A number written at the start of `text`, its digits grouped or not ("131,072", "131_072").
    let number = |text: &str| -> Option<u64> {
        let text = text.trim_start();
        let digits: String =
            text.chars().take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '_').filter(char::is_ascii_digit).collect();
        digits.parse::<u64>().ok().filter(|n| *n >= 1000)
    };
    const BEFORE: [&str; 5] =
        ["maximum context length is", "context window of", "context length of", "context window is", "context limit of"];
    for before in BEFORE {
        if let Some(found) = words.find(before).and_then(|at| number(&words[at + before.len()..])) {
            return Some(found);
        }
    }
    // Anthropic's: "… tokens > N maximum".
    let at = words.find(" maximum")?;
    let before = words[..at].rfind('>')?;
    number(&words[before + 1..at])
}

/// Whether a provider refused a request for the most it asked the model to write (a server whose model writes less
/// than asked): the harness then asks it with no such most (see `run`).
pub fn output_refused(words: &str) -> bool {
    let words = words.to_lowercase();
    ["max_tokens", "max_completion_tokens", "max_output_tokens", "maximum output"].iter().any(|w| words.contains(w))
}

/// What a provider's error says: its code (or type) and its words, from an answer's body or a stream's event.
fn error_parts(error: &Value) -> (String, String) {
    let error = if error["error"].is_object() { &error["error"] } else { error };
    let code = [&error["code"], &error["type"], &error["status"]]
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
        .collect::<Vec<_>>()
        .join(" ");
    let words = error["message"].as_str().or_else(|| error.as_str()).unwrap_or("the model failed").to_owned();
    (code, words)
}

/// How an error inside an answer's stream is taken, as its HTTP status would be: for a while if it says the provider is
/// busy or failed on its side (a rate limit, overloaded, a server error), a context that does not fit as such, anything
/// else for good.
fn stream_failure(error: &Value) -> Failure {
    let (code, words) = error_parts(error);
    let why = format!("API Error: {words}");
    // (A rate limit or a busy provider first: their words may speak of tokens, and they pass.)
    let lower = code.to_lowercase();
    let passing = [
        "rate_limit",
        "overloaded",
        "server_error",
        "api_error",
        "internal",
        "unavailable",
        "timeout",
        "429",
        "500",
        "502",
        "503",
        "504",
        "529",
    ];
    if passing.iter().any(|p| lower.contains(p)) || words.to_lowercase().contains("overloaded") {
        return Failure::Passing { why, after: None };
    }
    if overflow(&code, &words) {
        return Failure::Overflow(why);
    }
    Failure::Final { why, status: None }
}

/// Mends the conversation for a request its provider refused (a 400, its words `why`) for what the conversation holds,
/// if it can: a picture the model does not take, each replaced by a note; tool uses' ids its API does not accept, each
/// written anew in a form every API takes (nine letters and digits, the same for a use and its result). Whether it
/// changed anything (then the request is tried once more).
pub fn mend(messages: &mut [Message], why: &str) -> bool {
    let lower = why.to_lowercase();
    let mut changed = false;
    if lower.contains("image") || lower.contains("picture") || lower.contains("vision") {
        for message in messages.iter_mut() {
            for block in &mut message.content {
                if let Block::ToolResult { text, images, .. } = block
                    && !images.is_empty()
                {
                    images.clear();
                    text.push_str("\n\n(A picture was here, which this model refused.)");
                    changed = true;
                }
            }
        }
    }
    if lower.contains("tool") && (lower.contains("id") || lower.contains("pattern")) {
        for message in messages.iter_mut() {
            for block in &mut message.content {
                if let Block::ToolUse { id, .. } | Block::ToolResult { id, .. } = block {
                    let fresh = portable_id(id);
                    if *id != fresh {
                        *id = fresh;
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

/// A tool use's id in a form every API takes: nine letters and digits, from the id it had (so a use and its result stay
/// paired).
fn portable_id(id: &str) -> String {
    if id.len() == 9 && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return id.to_owned();
    }
    use sha2::Digest;
    let hash = sha2::Sha256::digest(id.as_bytes());
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    hash.iter().take(9).map(|b| LETTERS[usize::from(*b) % LETTERS.len()] as char).collect()
}

/// About how many tokens a request holds: its text's characters by four, a picture's as Anthropic counts one at its
/// most (about 1600), for a model whose window is known only so (see `run`'s use).
pub fn estimate(system: &str, tools: &[ToolSpec], messages: &[Message]) -> u64 {
    let mut chars = system.len();
    let mut pictures = 0u64;
    for tool in tools {
        chars += tool.name.len() + tool.description.len() + tool.schema.to_string().len();
    }
    for message in messages {
        for block in &message.content {
            chars += match block {
                Block::Text { text } | Block::Thinking { text, .. } => text.len(),
                Block::Redacted { data } => data.len(),
                Block::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
                Block::ToolResult { text, images, .. } => {
                    pictures += images.len() as u64;
                    text.len()
                }
            };
        }
    }
    (chars as u64).div_ceil(4) + pictures * 1600
}

/// The client the requests go through: no limit on a whole answer (a model may write for long), but one on the silence
/// between two of its parts.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(300))
        .build()
        .unwrap_or_default()
}

/// One request to the model, streamed: its answer, or why it failed.
pub async fn ask(
    client: &reqwest::Client,
    endpoint: &Endpoint,
    system: &str,
    tools: &[ToolSpec],
    messages: &[Message],
) -> Result<Answer, Failure> {
    let (path, body) = match endpoint.api {
        Api::OpenAi => ("chat/completions", openai_body(endpoint, system, tools, messages)),
        Api::Anthropic => ("messages", anthropic_body(endpoint, system, tools, messages)),
    };
    let url = format!("{}/{path}", endpoint.url.trim_end_matches('/'));
    let mut request = client.post(url).header("content-type", "application/json").header("accept", "text/event-stream");
    request = match endpoint.api {
        Api::OpenAi => request.bearer_auth(&endpoint.token),
        Api::Anthropic => request.header("x-api-key", &endpoint.token).header("anthropic-version", "2023-06-01"),
    };
    let mut response = match request.body(body.to_string()).send().await {
        Ok(response) => response,
        Err(e) => {
            return Err(Failure::Passing { why: format!("the model could not be reached ({})", e.without_url()), after: None });
        }
    };
    let status = response.status();
    if !status.is_success() {
        let after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(Duration::from_secs_f64);
        let text = response.text().await.unwrap_or_default();
        let why = format!("API Error: {status} {}", error_words(&text));
        let (code, words) = serde_json::from_str::<Value>(&text).map(|v| error_parts(&v)).unwrap_or_default();
        // (Never a 429, whatever its words: a rate limit passes. A server's error is no client's.)
        let refused = status.is_client_error() && status.as_u16() != 429;
        if status.as_u16() == 413 || (refused && overflow(&code, &format!("{words} {text}"))) {
            return Err(Failure::Overflow(why));
        }
        return Err(match status.as_u16() {
            401 => Failure::Token(why),
            408 | 409 | 429 | 500..=599 => Failure::Passing { why, after },
            other => Failure::Final { why, status: Some(other) },
        });
    }
    let mut reader = match endpoint.api {
        Api::OpenAi => Reader::OpenAi(OpenAiStream::default()),
        Api::Anthropic => Reader::Anthropic(AnthropicStream::default()),
    };
    // (A server that answers whole rather than streamed is read as one event.)
    let whole =
        response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
    if whole {
        let answer: Value = response.json().await.map_err(|e| Failure::Passing {
            why: format!("the model's answer could not be read ({})", e.without_url()),
            after: None,
        })?;
        reader.whole(&answer)?;
        return reader.finish();
    }
    let mut line = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                for byte in chunk {
                    if byte != b'\n' {
                        line.push(byte);
                        continue;
                    }
                    let taken = std::mem::take(&mut line);
                    if let Some(data) = taken.strip_prefix(b"data:") {
                        reader.event(data.trim_ascii())?;
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                return Err(Failure::Passing {
                    why: format!("the model's answer was cut short ({})", e.without_url()),
                    after: None,
                });
            }
        }
    }
    reader.finish()
}

/// The words of an error a provider answered: its `error.message` (or `message`), else its text, cut short.
fn error_words(text: &str) -> String {
    let said = serde_json::from_str::<Value>(text).ok().and_then(|v| {
        v["error"]["message"].as_str().or_else(|| v["message"].as_str()).or_else(|| v["error"].as_str()).map(str::to_owned)
    });
    let said = said.unwrap_or_else(|| text.trim().to_owned());
    said.chars().take(1000).collect()
}

/// What reads a streamed answer, in its API's events.
enum Reader {
    OpenAi(OpenAiStream),
    Anthropic(AnthropicStream),
}

impl Reader {
    fn event(&mut self, data: &[u8]) -> Result<(), Failure> {
        if data.is_empty() || data == b"[DONE]" {
            return Ok(());
        }
        let Ok(event) = serde_json::from_slice::<Value>(data) else { return Ok(()) };
        match self {
            Reader::OpenAi(stream) => stream.event(&event),
            Reader::Anthropic(stream) => stream.event(&event),
        }
    }

    /// An answer given whole, read as the events of its stream would be.
    fn whole(&mut self, answer: &Value) -> Result<(), Failure> {
        match self {
            Reader::OpenAi(stream) => {
                let choice = &answer["choices"][0];
                let event = json!({
                    "id": answer["id"],
                    "usage": answer["usage"],
                    "choices": [{ "delta": choice["message"], "finish_reason": choice["finish_reason"] }],
                });
                stream.event(&event)
            }
            Reader::Anthropic(stream) => {
                if answer["type"] == "error" {
                    return stream.event(answer);
                }
                stream
                    .event(&json!({ "type": "message_start", "message": { "id": answer["id"], "usage": answer["usage"] } }))?;
                for (index, block) in answer["content"].as_array().into_iter().flatten().enumerate() {
                    stream.event(&json!({ "type": "content_block_start", "index": index, "content_block": block }))?;
                }
                stream.event(&json!({ "type": "message_delta", "delta": { "stop_reason": answer["stop_reason"] }, "usage": { "output_tokens": answer["usage"]["output_tokens"] } }))
            }
        }
    }

    fn finish(self) -> Result<Answer, Failure> {
        match self {
            Reader::OpenAi(stream) => stream.finish(),
            Reader::Anthropic(stream) => stream.finish(),
        }
    }
}

// OpenAI's chat completions.

/// A request's body in OpenAI's chat completions: the system prompt first, the conversation's messages as its roles
/// have them (a tool's result as a `tool` message, the pictures tools gave after them in a user message when the model
/// reads pictures), the tools as functions.
pub fn openai_body(endpoint: &Endpoint, system: &str, tools: &[ToolSpec], messages: &[Message]) -> Value {
    let mut out = vec![json!({ "role": "system", "content": system })];
    for message in merged(messages) {
        match message.role {
            Role::Assistant => {
                let text = message.text();
                let thought: Vec<&str> = message
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        Block::Thinking { text, .. } if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let calls: Vec<Value> = message
                    .tool_uses()
                    .into_iter()
                    .map(|(id, name, input)| {
                        json!({ "id": id, "type": "function", "function": { "name": name, "arguments": input.to_string() } })
                    })
                    .collect();
                let content = match (text.is_empty(), calls.is_empty()) {
                    (true, false) => Value::Null,
                    _ => Value::String(text),
                };
                let mut said = json!({ "role": "assistant", "content": content });
                if !calls.is_empty() {
                    said["tool_calls"] = Value::Array(calls);
                }
                // (Only in the field its catalog names: another server may refuse a field it does not know.)
                if let Some(field) = &endpoint.reasoning_field
                    && !thought.is_empty()
                {
                    said[field.as_str()] = Value::String(thought.join("\n\n"));
                }
                out.push(said);
            }
            Role::User => {
                let mut pictures: Vec<Value> = Vec::new();
                for block in &message.content {
                    if let Block::ToolResult { id, text, is_error, images } = block {
                        let mut text = text.clone();
                        if *is_error && !text.starts_with("Error") {
                            text = format!("Error: {text}");
                        }
                        if !images.is_empty() && !endpoint.images {
                            text.push_str("\n\n(This tool gave a picture too, which this model cannot see.)");
                        }
                        out.push(json!({ "role": "tool", "tool_call_id": id, "content": text }));
                        if endpoint.images {
                            for image in images {
                                pictures.push(
                                    json!({ "type": "text", "text": format!("The picture that the tool use {id} gave:") }),
                                );
                                pictures.push(openai_image(image));
                            }
                        }
                    }
                }
                let text = message.text();
                if !pictures.is_empty() {
                    if !text.is_empty() {
                        pictures.push(json!({ "type": "text", "text": text }));
                    }
                    out.push(json!({ "role": "user", "content": pictures }));
                } else if !text.is_empty() {
                    out.push(json!({ "role": "user", "content": text }));
                }
            }
        }
    }
    let mut body = json!({
        "model": endpoint.model,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": out,
    });
    if !tools.is_empty() {
        let functions: Vec<Value> = tools
            .iter()
            .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.schema } }))
            .collect();
        body["tools"] = Value::Array(functions);
        if endpoint.tools_barred {
            body["tool_choice"] = json!("none");
        }
    }
    if let Some(effort) = &endpoint.effort {
        body["reasoning_effort"] = Value::String(effort.clone());
    }
    // The most it may write: what its catalog says, or the room its window has left, whichever is less (none when
    // neither is known: the server's own default).
    if endpoint.output.is_some() || endpoint.limit.is_some() {
        // (OpenAI's own API takes `max_completion_tokens`, and refuses `max_tokens` for its reasoning models; the
        // servers compatible with it take `max_tokens`.)
        let field = if endpoint.completion_tokens { "max_completion_tokens" } else { "max_tokens" };
        body[field] = json!(asked_output(endpoint));
    }
    body
}

/// The most a model of OpenAI's API is asked to write in one answer, when it may write more.
const OPENAI_OUTPUT: u64 = 64_000;

/// The most a model is asked to write in one answer, or may write when it is not asked (an OpenAI-compatible model
/// whose catalog says no most is taken to write as much as the most any is asked): what its window must keep room for
/// besides the conversation (see `compact::Marks`).
pub fn most_output(endpoint: &Endpoint) -> u64 {
    let ceiling = match endpoint.api {
        Api::OpenAi => OPENAI_OUTPUT,
        Api::Anthropic => ANTHROPIC_OUTPUT,
    };
    endpoint.output.map_or(ceiling, |output| output.min(ceiling))
}

/// The most one request asks the model to write: its most (`most_output`), or less, the room its window has left
/// (`Endpoint::limit`).
pub fn asked_output(endpoint: &Endpoint) -> u64 {
    let most = most_output(endpoint);
    endpoint.limit.map_or(most, |limit| limit.clamp(1, most))
}

fn openai_image(image: &Image) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", image.media_type, image.data) } })
}

/// The most tool calls an answer may hold (beyond, its index is taken as a fault).
const MOST_CALLS: usize = 128;

/// A streamed answer of OpenAI's API, as it comes.
#[derive(Default)]
struct OpenAiStream {
    id: String,
    text: String,
    thought: String,
    /// The tool calls, by their index: id, name, arguments as written so far.
    calls: Vec<(String, String, String)>,
    finish: Option<String>,
    usage: Usage,
}

impl OpenAiStream {
    fn event(&mut self, event: &Value) -> Result<(), Failure> {
        if event["error"].is_object() || event["error"].is_string() {
            return Err(stream_failure(&event["error"]));
        }
        if let Some(id) = event["id"].as_str().filter(|_| self.id.is_empty()) {
            self.id = id.to_owned();
        }
        if event["usage"].is_object() {
            let usage = &event["usage"];
            let n = |v: &Value| v.as_u64().unwrap_or(0);
            let prompt = n(&usage["prompt_tokens"]);
            let cached = n(&usage["prompt_tokens_details"]["cached_tokens"]).max(n(&usage["cached_tokens"]));
            self.usage = Usage {
                input: prompt.saturating_sub(cached),
                cache_read: cached,
                cache_write: 0,
                output: n(&usage["completion_tokens"]),
            };
        }
        let Some(choice) = event["choices"].get(0) else { return Ok(()) };
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str() {
            self.text.push_str(text);
        }
        if let Some(thought) = delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str()) {
            self.thought.push_str(thought);
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = call["index"].as_u64().map_or(self.calls.len(), |i| usize::try_from(i).unwrap_or(usize::MAX));
            if index >= MOST_CALLS {
                return Err(Failure::Final {
                    why: format!("API Error: the model's answer named tool call {index}, more than the {MOST_CALLS} taken"),
                    status: None,
                });
            }
            while self.calls.len() <= index {
                self.calls.push(Default::default());
            }
            let held = &mut self.calls[index];
            // (Its id and its name come once; some servers repeat them with each part, which is not taken twice.)
            if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty())
                && held.0.is_empty()
            {
                held.0.push_str(id);
            }
            if let Some(name) = call["function"]["name"].as_str().filter(|name| !name.is_empty())
                && held.1.is_empty()
            {
                held.1.push_str(name);
            }
            if let Some(arguments) = call["function"]["arguments"].as_str() {
                held.2.push_str(arguments);
            }
        }
        if let Some(finish) = choice["finish_reason"].as_str() {
            self.finish = Some(finish.to_owned());
        }
        Ok(())
    }

    fn finish(self) -> Result<Answer, Failure> {
        if self.finish.is_none() && self.text.is_empty() && self.calls.is_empty() {
            return Err(Failure::Passing { why: "the model's answer ended before it said anything".into(), after: None });
        }
        let mut content = Vec::new();
        if !self.thought.is_empty() {
            content.push(Block::Thinking { text: self.thought, signature: None });
        }
        if !self.text.is_empty() {
            content.push(Block::Text { text: self.text });
        }
        for (n, (id, name, arguments)) in self.calls.into_iter().enumerate() {
            let id = if id.is_empty() { format!("call_{n}") } else { id };
            content.push(Block::ToolUse { id, name, input: parsed_input(&arguments) });
        }
        let truncated = self.finish.as_deref() == Some("length");
        let id = if self.id.is_empty() { new_id() } else { self.id };
        Ok(Answer { id, message: Message { role: Role::Assistant, content }, usage: self.usage, truncated })
    }
}

/// A tool use's input, as the model wrote it: its object, or, when it is not one (cut short, or ill-formed), the text
/// it wrote, so the tool says what went wrong (see `tools::INVALID`).
fn parsed_input(written: &str) -> Value {
    if written.trim().is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(written) {
        Ok(value @ Value::Object(_)) => value,
        _ => json!({ super::tools::INVALID: written }),
    }
}

/// An id for an answer its API gave none to.
fn new_id() -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom::fill(&mut bytes);
    format!("msg_{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

// Anthropic's messages.

/// The most a model of Anthropic's API is asked to write in one answer, unless its own most is known to be less.
const ANTHROPIC_OUTPUT: u64 = 64_000;

/// A request's body in Anthropic's messages: the system prompt apart, the conversation's messages with their blocks
/// (thinking given back as it came, a tool's pictures in its result), the tools, the cache's mark, the effort.
pub fn anthropic_body(endpoint: &Endpoint, system: &str, tools: &[ToolSpec], messages: &[Message]) -> Value {
    let out: Vec<Value> = merged(messages)
        .into_iter()
        .map(|message| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let mut blocks: Vec<Value> = message.content.iter().filter_map(anthropic_block).collect();
            // (Tool results come first in a user message, as the API asks.)
            blocks.sort_by_key(|b| b["type"] != "tool_result");
            if blocks.is_empty() {
                blocks.push(json!({ "type": "text", "text": "…" }));
            }
            json!({ "role": role, "content": blocks })
        })
        .collect();
    let max_tokens = asked_output(endpoint);
    let mut body = json!({
        "model": endpoint.model,
        "max_tokens": max_tokens,
        "stream": true,
        "system": [{ "type": "text", "text": system }],
        "messages": out,
        "cache_control": { "type": "ephemeral" },
    });
    if !tools.is_empty() {
        let tools: Vec<Value> =
            tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.schema })).collect();
        body["tools"] = Value::Array(tools);
    }
    if let Some(effort) = &endpoint.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    // Its thinking, as its catalog says it thinks: adaptively (it decides how much, its thoughts summarized, as they
    // are omitted unless asked), or with a budget (half of what it may write, 1024 tokens at least, always less).
    match endpoint.thinking.as_deref() {
        Some("adaptive") => body["thinking"] = json!({ "type": "adaptive", "display": "summarized" }),
        Some("budget") if max_tokens > 2048 => {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": (max_tokens / 2).clamp(1024, 32_000) });
        }
        _ => {}
    }
    body
}

/// A block as Anthropic's API takes it back (none for a thought of another API's, which it could not check).
fn anthropic_block(block: &Block) -> Option<Value> {
    Some(match block {
        Block::Text { text } if text.is_empty() => return None,
        Block::Text { text } => json!({ "type": "text", "text": text }),
        Block::Thinking { text, signature: Some(signature) } => {
            json!({ "type": "thinking", "thinking": text, "signature": signature })
        }
        Block::Thinking { signature: None, .. } => return None,
        Block::Redacted { data } => json!({ "type": "redacted_thinking", "data": data }),
        Block::ToolUse { id, name, input } => json!({ "type": "tool_use", "id": id, "name": name, "input": input }),
        Block::ToolResult { id, text, is_error, images } => {
            let mut content = vec![json!({ "type": "text", "text": if text.is_empty() { "(nothing)" } else { text } })];
            for image in images {
                content.push(json!({ "type": "image", "source": { "type": "base64", "media_type": image.media_type, "data": image.data } }));
            }
            json!({ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error })
        }
    })
}

/// A streamed answer of Anthropic's API, as it comes: its blocks by index.
#[derive(Default)]
struct AnthropicStream {
    id: String,
    blocks: Vec<Pending>,
    stop: Option<String>,
    usage: Usage,
}

/// A block as it comes in parts.
#[derive(Default)]
struct Pending {
    kind: String,
    text: String,
    signature: String,
    id: String,
    name: String,
    json: String,
    data: String,
}

impl AnthropicStream {
    fn event(&mut self, event: &Value) -> Result<(), Failure> {
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let message = &event["message"];
                self.id = message["id"].as_str().unwrap_or_default().to_owned();
                let usage = &message["usage"];
                self.usage = Usage {
                    input: n(&usage["input_tokens"]),
                    cache_read: n(&usage["cache_read_input_tokens"]),
                    cache_write: n(&usage["cache_creation_input_tokens"]),
                    output: n(&usage["output_tokens"]),
                };
            }
            "content_block_start" => {
                let index = usize::try_from(n(&event["index"])).unwrap_or(0);
                while self.blocks.len() <= index {
                    self.blocks.push(Pending::default());
                }
                let block = &event["content_block"];
                let text = |key: &str| block[key].as_str().unwrap_or_default().to_owned();
                self.blocks[index] = Pending {
                    kind: text("type"),
                    text: block["text"].as_str().or_else(|| block["thinking"].as_str()).unwrap_or_default().to_owned(),
                    signature: text("signature"),
                    id: text("id"),
                    name: text("name"),
                    // (Its input comes in parts when streamed; whole in an answer given whole.)
                    json: block["input"]
                        .as_object()
                        .filter(|i| !i.is_empty())
                        .map(|i| Value::Object(i.clone()).to_string())
                        .unwrap_or_default(),
                    data: text("data"),
                };
            }
            "content_block_delta" => {
                let index = usize::try_from(n(&event["index"])).unwrap_or(0);
                let Some(block) = self.blocks.get_mut(index) else { return Ok(()) };
                let delta = &event["delta"];
                let part = |key: &str| delta[key].as_str().unwrap_or_default();
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => block.text.push_str(part("text")),
                    "thinking_delta" => block.text.push_str(part("thinking")),
                    "signature_delta" => block.signature.push_str(part("signature")),
                    "input_json_delta" => block.json.push_str(part("partial_json")),
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(stop) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(stop.to_owned());
                }
                let usage = &event["usage"];
                if usage["output_tokens"].is_u64() {
                    self.usage.output = n(&usage["output_tokens"]);
                }
                // (Some report the input at the end too.)
                if usage["input_tokens"].is_u64() {
                    self.usage.input = n(&usage["input_tokens"]);
                }
            }
            "error" => return Err(stream_failure(&event["error"])),
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Answer, Failure> {
        let Some(stop) = self.stop else {
            return Err(Failure::Passing { why: "the model's answer ended before it was whole".into(), after: None });
        };
        if stop == "refusal" {
            return Err(Failure::Final {
                why: "API Error: the model declined to answer this request (refusal)".into(),
                status: None,
            });
        }
        let content = self
            .blocks
            .into_iter()
            .filter_map(|b| match b.kind.as_str() {
                "text" => Some(Block::Text { text: b.text }),
                "thinking" => {
                    Some(Block::Thinking { text: b.text, signature: (!b.signature.is_empty()).then_some(b.signature) })
                }
                "redacted_thinking" => Some(Block::Redacted { data: b.data }),
                "tool_use" => Some(Block::ToolUse { id: b.id, name: b.name, input: parsed_input(&b.json) }),
                _ => None,
            })
            .collect();
        let id = if self.id.is_empty() { new_id() } else { self.id };
        Ok(Answer {
            id,
            message: Message { role: Role::Assistant, content },
            usage: self.usage,
            truncated: stop == "max_tokens",
        })
    }
}

/// The conversation's messages with those of the same role in a row made one (a message sent in while the last was
/// not answered yet, after a stop), as both APIs prefer.
fn merged(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for message in messages {
        match out.last_mut() {
            Some(last) if last.role == message.role => last.content.extend(message.content.iter().cloned()),
            _ => out.push(message.clone()),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};

    use super::*;

    /// A stand-in for a model's API on the loopback, which answers each request with the next of `answers` (each a
    /// list of server-sent events' data, or a status to fail with), and keeps what it was asked.
    pub(crate) async fn fake_model(answers: Vec<Result<Vec<Value>, u16>>) -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(answers)));
        let kept = seen.clone();
        let answer = move |headers: HeaderMap, Json(asked): Json<Value>| {
            let (kept, queue) = (kept.clone(), queue.clone());
            async move {
                kept.lock().unwrap().push((headers, asked));
                match queue.lock().unwrap().pop_front() {
                    Some(Ok(events)) => {
                        let body: String =
                            events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n";
                        ([("content-type", "text/event-stream")], body).into_response()
                    }
                    Some(Err(status)) => (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        Json(json!({ "error": { "message": format!("failed with {status}") } })),
                    )
                        .into_response(),
                    None => (axum::http::StatusCode::GONE, "no more answers").into_response(),
                }
            }
        };
        let app = Router::new().route("/v1/chat/completions", post(answer.clone())).route("/v1/messages", post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{at}/v1"), seen)
    }

    /// OpenAI's events for an answer: its text, then each tool call in two parts, then its usage.
    pub(crate) fn openai_events(text: &str, calls: &[(&str, &str, Value)]) -> Vec<Value> {
        let mut events =
            vec![json!({ "id": "chatcmpl-1", "choices": [{ "index": 0, "delta": { "reasoning_content": "Let me see." } }] })];
        if !text.is_empty() {
            events.push(json!({ "id": "chatcmpl-1", "choices": [{ "index": 0, "delta": { "content": text } }] }));
        }
        for (n, (id, name, input)) in calls.iter().enumerate() {
            let arguments = input.to_string();
            let (first, rest) = arguments.split_at(arguments.len() / 2);
            events.push(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": n, "id": id, "type": "function", "function": { "name": name, "arguments": first } }] } }] }));
            events.push(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [{ "index": n, "function": { "arguments": rest } }] } }] }));
        }
        let finish = if calls.is_empty() { "stop" } else { "tool_calls" };
        events.push(json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }] }));
        events.push(json!({ "choices": [], "usage": { "prompt_tokens": 1200, "completion_tokens": 30, "prompt_tokens_details": { "cached_tokens": 1000 } } }));
        events
    }

    fn endpoint(url: &str, api: Api) -> Endpoint {
        Endpoint { url: url.into(), token: "polybius-token".into(), api, model: "kimi-k3.1-pro".into(), ..Endpoint::default() }
    }

    #[tokio::test]
    async fn an_openai_answer_streams_in_with_its_tool_calls_and_usage() {
        let events = openai_events("I look.", &[("call_1", "Read", json!({ "file_path": "/workspace/a.rs" }))]);
        let (url, seen) = fake_model(vec![Ok(events)]).await;
        let mut at = endpoint(&url, Api::OpenAi);
        at.effort = Some("high".into());
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema: json!({ "type": "object" }) }];
        let answer = ask(&client(), &at, "Be good.", &tools, &[Message::user("Look.")]).await.unwrap();
        assert_eq!(
            answer.message.content,
            [
                Block::Thinking { text: "Let me see.".into(), signature: None },
                Block::Text { text: "I look.".into() },
                Block::ToolUse { id: "call_1".into(), name: "Read".into(), input: json!({ "file_path": "/workspace/a.rs" }) },
            ]
        );
        assert_eq!(answer.usage, Usage { input: 200, cache_read: 1000, cache_write: 0, output: 30 });
        assert_eq!((answer.id.as_str(), answer.truncated), ("chatcmpl-1", false));
        let (headers, asked) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["authorization"], "Bearer polybius-token");
        assert_eq!(asked["messages"][0], json!({ "role": "system", "content": "Be good." }));
        assert_eq!(asked["reasoning_effort"], "high");
        assert_eq!(asked["tools"][0]["function"]["name"], "Read");
        assert_eq!(asked["stream"], true);
    }

    #[test]
    fn a_conversation_in_openai_messages() {
        let at = Endpoint { reasoning_field: Some("reasoning_content".into()), ..endpoint("http://x/v1", Api::OpenAi) };
        let picture = Image { media_type: "image/png".into(), data: "AAAA".into() };
        let messages = [
            Message::user("Look."),
            Message {
                role: Role::Assistant,
                content: vec![
                    Block::Thinking { text: "Hm.".into(), signature: None },
                    Block::ToolUse { id: "c1".into(), name: "Bash".into(), input: json!({ "command": "ls" }) },
                ],
            },
            Message {
                role: Role::User,
                content: vec![Block::ToolResult {
                    id: "c1".into(),
                    text: "a.rs".into(),
                    is_error: false,
                    images: vec![picture],
                }],
            },
            // (Sent in during the turn: one message with the result.)
            Message::user("Also b."),
        ];
        let body = openai_body(&at, "S", &[], &messages);
        let said = body["messages"].as_array().unwrap();
        assert_eq!(said.len(), 5, "{said:?}");
        assert_eq!(said[2]["reasoning_content"], "Hm.");
        assert_eq!(said[2]["content"], Value::Null);
        assert_eq!(said[2]["tool_calls"][0]["function"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(said[3]["role"], "tool");
        assert!(said[3]["content"].as_str().unwrap().contains("cannot see"));
        assert_eq!(said[4], json!({ "role": "user", "content": "Also b." }));
        // A model whose catalog names no field for its thoughts is not given them back.
        let plain = openai_body(&Endpoint { reasoning_field: None, ..at.clone() }, "S", &[], &messages);
        assert!(plain["messages"][2].get("reasoning_content").is_none());
        // A model that reads pictures is shown it, after the results.
        let body = openai_body(&Endpoint { images: true, ..at }, "S", &[], &messages);
        let said = body["messages"].as_array().unwrap();
        assert_eq!(said[4]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
        assert_eq!(said[4]["content"][2]["text"], "Also b.");
    }

    #[tokio::test]
    async fn an_anthropic_answer_streams_in_with_its_thinking_kept() {
        let events = vec![
            json!({ "type": "message_start", "message": { "id": "msg_1", "usage": { "input_tokens": 10, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 90, "output_tokens": 1 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Edit it." } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "sig==" } }),
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "toolu_1", "name": "Edit", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":" } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "\"/a\"}" } }),
            json!({ "type": "content_block_stop", "index": 1 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": { "output_tokens": 42 } }),
            json!({ "type": "message_stop" }),
        ];
        let (url, seen) = fake_model(vec![Err(529), Ok(events)]).await;
        let mut at = endpoint(&url, Api::Anthropic);
        at.effort = Some("xhigh".into());
        // The first attempt fails for a while: said so, to try again.
        let failed = ask(&client(), &at, "S", &[], &[Message::user("Go.")]).await;
        assert!(matches!(failed, Err(Failure::Passing { .. })), "{failed:?}");
        let answer = ask(&client(), &at, "S", &[], &[Message::user("Go.")]).await.unwrap();
        assert_eq!(
            answer.message.content,
            [
                Block::Thinking { text: "Edit it.".into(), signature: Some("sig==".into()) },
                Block::ToolUse { id: "toolu_1".into(), name: "Edit".into(), input: json!({ "file_path": "/a" }) },
            ]
        );
        assert_eq!(answer.usage, Usage { input: 10, cache_read: 900, cache_write: 90, output: 42 });
        let (headers, asked) = seen.lock().unwrap()[1].clone();
        assert_eq!(headers["x-api-key"], "polybius-token");
        assert_eq!(asked["output_config"]["effort"], "xhigh");
        assert_eq!(asked["cache_control"]["type"], "ephemeral");
        assert_eq!(asked["system"][0]["text"], "S");
    }

    #[test]
    fn a_conversation_in_anthropic_messages() {
        let at = endpoint("http://x/v1", Api::Anthropic);
        let messages = [
            Message::user("Look."),
            Message {
                role: Role::Assistant,
                content: vec![
                    // (Another API's thought is left out; Anthropic's is given back.)
                    Block::Thinking { text: "Hm.".into(), signature: None },
                    Block::Thinking { text: "Ok.".into(), signature: Some("s".into()) },
                    Block::ToolUse { id: "t1".into(), name: "Read".into(), input: json!({ "file_path": "/a" }) },
                ],
            },
            Message::user("Wait."),
            Message {
                role: Role::User,
                content: vec![Block::ToolResult { id: "t1".into(), text: "x".into(), is_error: true, images: Vec::new() }],
            },
        ];
        let body = anthropic_body(&at, "S", &[], &messages);
        let said = body["messages"].as_array().unwrap();
        assert_eq!(said.len(), 3);
        assert_eq!(said[1]["content"].as_array().unwrap().len(), 2);
        assert_eq!(said[1]["content"][0]["signature"], "s");
        // The result first, then what was sent in.
        assert_eq!(said[2]["content"][0]["type"], "tool_result");
        assert_eq!(said[2]["content"][0]["is_error"], true);
        assert_eq!(said[2]["content"][1]["text"], "Wait.");
        assert_eq!(body["max_tokens"], 64_000);
    }

    #[tokio::test]
    async fn failures_are_told_apart() {
        let (url, _) = fake_model(vec![Err(400), Err(401), Err(429)]).await;
        let at = endpoint(&url, Api::OpenAi);
        let asked = || ask_once(&at);
        let Err(Failure::Final { why, status }) = asked().await else { panic!() };
        assert_eq!((why.as_str(), status), ("API Error: 400 Bad Request failed with 400", Some(400)));
        assert!(matches!(asked().await, Err(Failure::Token(_))));
        assert!(matches!(asked().await, Err(Failure::Passing { .. })));
        // Nothing there: for a while.
        let gone = Endpoint { url: "http://127.0.0.1:9/v1".into(), ..at.clone() };
        assert!(matches!(ask(&client(), &gone, "S", &[], &[]).await, Err(Failure::Passing { .. })));
        assert_eq!(backoff(1, None), Duration::from_secs(2));
        assert_eq!(backoff(9, None), Duration::from_secs(60));
        assert_eq!(backoff(1, Some(Duration::from_secs(7))), Duration::from_secs(7));
        assert_eq!(backoff(1, Some(Duration::from_secs(900))), MOST_WAIT);
        // A tool call written ill is kept as written, for the tool to say so.
        assert_eq!(parsed_input("{\"a\":"), json!({ super::super::tools::INVALID: "{\"a\":" }));
    }

    #[test]
    fn an_answer_given_whole_reads_as_its_stream_would() {
        let mut reader = Reader::OpenAi(OpenAiStream::default());
        let whole = json!({ "id": "c9", "choices": [{ "message": { "content": "Hi.", "tool_calls": [
            { "id": "t1", "type": "function", "function": { "name": "Read", "arguments": "{\"file_path\":\"/a\"}" } }] },
            "finish_reason": "tool_calls" }], "usage": { "prompt_tokens": 9, "completion_tokens": 2 } });
        reader.whole(&whole).unwrap();
        let answer = reader.finish().unwrap();
        assert_eq!(answer.message.tool_uses(), [("t1", "Read", &json!({ "file_path": "/a" }))]);
        assert_eq!((answer.id.as_str(), answer.usage.input), ("c9", 9));
        let mut reader = Reader::Anthropic(AnthropicStream::default());
        let whole = json!({ "id": "m9", "type": "message", "stop_reason": "tool_use", "usage": { "input_tokens": 5, "output_tokens": 3 },
            "content": [{ "type": "text", "text": "Hm." }, { "type": "tool_use", "id": "u1", "name": "Bash", "input": { "command": "ls" } }] });
        reader.whole(&whole).unwrap();
        let answer = reader.finish().unwrap();
        assert_eq!(answer.message.text(), "Hm.");
        assert_eq!(answer.message.tool_uses(), [("u1", "Bash", &json!({ "command": "ls" }))]);
        assert_eq!(answer.usage.output, 3);
    }

    #[test]
    fn errors_in_a_stream_and_overflows_are_told_apart() {
        let busy = json!({ "type": "overloaded_error", "message": "Overloaded" });
        assert!(matches!(stream_failure(&busy), Failure::Passing { .. }));
        assert!(matches!(stream_failure(&json!({ "code": 429, "message": "slow down" })), Failure::Passing { .. }));
        assert!(matches!(stream_failure(&json!({ "type": "invalid_request_error", "message": "bad" })), Failure::Final { .. }));
        let full = json!({ "code": "context_length_exceeded", "message": "This model's context is full." });
        assert!(matches!(stream_failure(&full), Failure::Overflow(_)));
        let long =
            json!({ "type": "invalid_request_error", "message": "prompt is too long: 1050000 tokens > 1000000 maximum" });
        assert!(matches!(stream_failure(&long), Failure::Overflow(_)));
        // In the events of either API.
        let mut stream = OpenAiStream::default();
        assert!(matches!(
            stream.event(&json!({ "error": { "message": "Internal error", "type": "server_error" } })),
            Err(Failure::Passing { .. })
        ));
        let mut stream = AnthropicStream::default();
        assert!(matches!(
            stream.event(&json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "nope" } })),
            Err(Failure::Final { .. })
        ));
        assert!(overflow("", "Range of input length should be [1, 98304]") && overflow("1261", "Prompt exceeds max length"));
        assert!(!overflow("invalid_request_error", "messages: roles must alternate"));
    }

    #[test]
    fn a_tool_calls_parts_take_its_id_and_name_once() {
        let mut stream = OpenAiStream::default();
        let part = |args: &str| json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "call_1", "function": { "name": "Read", "arguments": args } }] } }] });
        stream.event(&part("{\"a\":")).unwrap();
        stream.event(&part("1}")).unwrap();
        stream.event(&json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] })).unwrap();
        let answer = stream.finish().unwrap();
        assert_eq!(answer.message.tool_uses(), [("call_1", "Read", &json!({ "a": 1 }))]);
        let mut stream = OpenAiStream::default();
        let far = json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 100_000, "id": "x" }] } }] });
        assert!(matches!(stream.event(&far), Err(Failure::Final { .. })));
    }

    #[test]
    fn thinking_and_tokens_as_each_catalog_says() {
        let anthropic = Endpoint { thinking: Some("adaptive".into()), ..endpoint("http://x/v1", Api::Anthropic) };
        let body = anthropic_body(&anthropic, "S", &[], &[Message::user("Hi.")]);
        assert_eq!(body["thinking"], json!({ "type": "adaptive", "display": "summarized" }));
        let older = Endpoint { thinking: Some("budget".into()), output: Some(32_000), ..anthropic.clone() };
        assert_eq!(anthropic_body(&older, "S", &[], &[])["thinking"], json!({ "type": "enabled", "budget_tokens": 16_000 }));
        assert!(anthropic_body(&Endpoint { thinking: None, ..anthropic }, "S", &[], &[])["thinking"].is_null());
        // OpenAI's own API: `max_completion_tokens`; the others: `max_tokens`.
        let openai = Endpoint { output: Some(8000), completion_tokens: true, ..endpoint("http://x/v1", Api::OpenAi) };
        let body = openai_body(&openai, "S", &[], &[]);
        assert_eq!((body["max_completion_tokens"].as_u64(), body["max_tokens"].as_u64()), (Some(8000), None));
        let other = Endpoint { completion_tokens: false, ..openai };
        assert_eq!(openai_body(&other, "S", &[], &[])["max_tokens"], 8000);
    }

    #[test]
    fn a_conversation_refused_for_what_it_holds_is_mended() {
        let picture = Image { media_type: "image/png".into(), data: "AAAA".into() };
        let mut messages = vec![
            Message {
                role: Role::Assistant,
                content: vec![Block::ToolUse { id: "toolu_01:x/y".into(), name: "Read".into(), input: json!({}) }],
            },
            Message {
                role: Role::User,
                content: vec![Block::ToolResult {
                    id: "toolu_01:x/y".into(),
                    text: "p".into(),
                    is_error: false,
                    images: vec![picture],
                }],
            },
        ];
        assert!(mend(&mut messages, "API Error: 400 This model does not support image input"));
        let Block::ToolResult { images, text, .. } = &messages[1].content[0] else { panic!() };
        assert!(images.is_empty() && text.contains("picture was here"));
        assert!(mend(&mut messages, "API Error: 400 messages.0.content.0.tool_use.id: String should match pattern"));
        let (used, answered) = (&messages[0].tool_uses()[0].0.to_owned(), &messages[1].content[0]);
        assert!(used.len() == 9 && used.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(matches!(answered, Block::ToolResult { id, .. } if id == used), "the pair kept");
        assert!(!mend(&mut messages, "API Error: 400 roles must alternate"));
        // An estimate: by characters, and pictures.
        assert_eq!(estimate("abcd", &[], &[Message::user("efgh")]), 2);
    }

    /// A 429 or a server's error is never an overflow, whatever its words say of tokens; a rate limit in a stream
    /// neither.
    #[tokio::test]
    async fn a_rate_limit_is_never_an_overflow() {
        let limited = || async {
            let words = json!({ "error": { "type": "rate_limit_error", "message": "This request would exceed the rate limit: too many tokens per minute (context length counted)" } });
            (axum::http::StatusCode::TOO_MANY_REQUESTS, Json(words))
        };
        let failing = || async {
            let words = json!({ "error": { "message": "maximum context length exceeded while the server restarted" } });
            (axum::http::StatusCode::BAD_GATEWAY, Json(words))
        };
        let app = Router::new().route("/v1/chat/completions", post(limited)).route("/v2/chat/completions", post(failing));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let asked = ask_once(&endpoint(&format!("http://{at}/v1"), Api::OpenAi)).await;
        assert!(matches!(asked, Err(Failure::Passing { .. })), "{asked:?}");
        let asked = ask_once(&endpoint(&format!("http://{at}/v2"), Api::OpenAi)).await;
        assert!(matches!(asked, Err(Failure::Passing { .. })), "{asked:?}");
        let streamed = json!({ "type": "rate_limit_error", "message": "Number of request tokens has exceeded your per-minute rate limit" });
        assert!(matches!(stream_failure(&streamed), Failure::Passing { .. }));
        assert!(!overflow("", "Too many tokens per minute: rate limit reached"));
    }

    #[test]
    fn a_window_is_learnt_from_the_words_that_say_it() {
        let openai = "This model's maximum context length is 131,072 tokens. However, your messages resulted in 140000 tokens.";
        assert_eq!(stated_window(openai), Some(131_072));
        assert_eq!(stated_window("API Error: prompt is too long: 210000 tokens > 200000 maximum"), Some(200_000));
        assert_eq!(stated_window("Input exceeds the context window of 32768 tokens"), Some(32_768));
        assert_eq!(stated_window("API Error: the context is full"), None);
        assert!(output_refused("Invalid max_tokens value, the valid range of max_tokens is [1, 8192]"));
        assert!(!output_refused("messages: roles must alternate"));
    }

    #[test]
    fn a_request_asks_for_no_more_than_the_room_left() {
        // OpenAI's: the room left is asked for even when the catalog says no most; tools shown, none to be used.
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema: json!({ "type": "object" }) }];
        let roomy = Endpoint { limit: Some(12_000), tools_barred: true, ..endpoint("http://x/v1", Api::OpenAi) };
        let body = openai_body(&roomy, "S", &tools, &[Message::user("Hi.")]);
        assert_eq!((body["max_tokens"].as_u64(), body["tool_choice"].as_str()), (Some(12_000), Some("none")));
        let most = Endpoint { output: Some(8_000), ..roomy.clone() };
        assert_eq!(openai_body(&most, "S", &tools, &[])["max_tokens"], 8_000);
        let neither = Endpoint { limit: None, tools_barred: false, ..roomy };
        let body = openai_body(&neither, "S", &tools, &[]);
        assert!(body.get("max_tokens").is_none() && body.get("tool_choice").is_none());
        // Anthropic's: its `max_tokens` the room left; no `tool_choice` ever (the cache would be lost).
        let anthropic = Endpoint { limit: Some(20_000), tools_barred: true, ..endpoint("http://x/v1", Api::Anthropic) };
        let body = anthropic_body(&anthropic, "S", &tools, &[Message::user("Hi.")]);
        assert_eq!(body["max_tokens"], 20_000);
        assert!(body.get("tool_choice").is_none());
        assert_eq!(anthropic_body(&Endpoint { limit: None, ..anthropic }, "S", &tools, &[])["max_tokens"], 64_000);
    }

    async fn ask_once(at: &Endpoint) -> Result<Answer, Failure> {
        ask(&client(), at, "S", &[], &[Message::user("x")]).await
    }
}
