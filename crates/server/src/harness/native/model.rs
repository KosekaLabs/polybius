//! The model, as Polybius's harness asks it: one request at a time, streamed, through Polybius's gateway (see
//! `gateway`), in any of the four APIs it speaks.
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
//! - **OpenAI's Responses** (`POST …/responses`, OpenCode Zen's GPT models): the system prompt as `instructions`, the
//!   conversation as items (messages, `function_call` and `function_call_output` paired by their call's id, pictures as
//!   `input_image`), nothing kept by the provider (`store` false); events of each output item (`response.output_item.
//!   added`/`.done`, `response.output_text.delta`, `response.function_call_arguments.delta`/`.done`,
//!   `response.reasoning_summary_text.delta`), then `response.completed` (or `response.incomplete`, cut short) with the
//!   usage, or `response.failed`/`error`. Its reasoning comes sealed (`include` `reasoning.encrypted_content`) and is
//!   given back as it came, with its summary.
//! - **Google's Gemini** (`POST …/models/{model}:streamGenerateContent?alt=sse`, OpenCode Zen's Gemini models): the
//!   system prompt as `systemInstruction`, the conversation as `contents` of the roles `user` and `model` (text,
//!   `inlineData` pictures, `functionCall`, and `functionResponse` paired with its call by the call's name and place,
//!   and by its id only for the model that named it), the tools as `functionDeclarations`, their schemas brought to the
//!   part of JSON Schema Gemini takes (`gemini_schema`); chunks of `candidates[0].content.parts`, a `finishReason`
//!   (`STOP`, or `MAX_TOKENS` when cut short; any other a failure by its name), `usageMetadata`. Each part's
//!   `thoughtSignature` is given back on that part, as Gemini needs with tools while it thinks.
//!
//! - **Thinking:** a model thinks as its catalog says it can (`Endpoint::thinking`): an Anthropic model adaptively for
//!   those that decide how much themselves (Claude 4.6 on), its thoughts summarized, or with a budget for those before;
//!   a model of OpenAI's Responses at its effort (`reasoning.effort`), its reasoning summarized; a Gemini model at the
//!   thinking level its effort names (or a budget, for one before levels), its thoughts summarized
//!   (`includeThoughts`). An OpenAI-compatible model is given back its thoughts in the field its catalog names
//!   (`reasoning_field`, Zen's `compatibility.reasoning_field`), and no other is (a server that does not know the field
//!   may refuse it). What a model sealed is given back to that model alone (`conversation::Seal`).
//! - **Failures:** a request that fails for a reason that passes (429, 5xx, Anthropic's `overloaded_error`, the
//!   connection, a stream cut short, an error inside the stream of the same kinds) is tried again after a while that
//!   grows (or the time `retry-after` says), up to `ATTEMPTS` and two minutes of waiting in all (`MOST_WAIT`); a
//!   context that no longer fits the model's window, whatever words or code its provider says it with (`overflow`;
//!   never a rate limit, a 429 or a server's error, whatever their words), is told as such (`Failure::Overflow`), so
//!   the harness compacts the conversation and tries again (see `compact`), and learns the window from the words when
//!   they say it (`stated_window`); a request refused for what the stored conversation holds (a picture the model does
//!   not take, tool uses' ids its API does not accept, a seal it cannot check) is mended and tried once more (`mend`);
//!   a tool call Gemini wrote ill (`Failure::Slip`) is asked again once; any other failure ends the turn with the
//!   provider's own words.
//! - **What it may write:** each request asks for no more than the room its window has left (`Endpoint::limit`, see
//!   `compact::Marks::room`), nor more than the model's most (`most_output`), in every API.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::conversation::{Block, Image, Message, Role, Seal};

/// The APIs the harness speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// OpenAI's chat completions (and every server compatible with it).
    #[default]
    OpenAi,
    Anthropic,
    /// OpenAI's Responses.
    Responses,
    /// Google's Gemini (its `generateContent`).
    Gemini,
}

/// Where the model is reached, and how: the gateway's address and the session's token for it (never a key), the API,
/// the model and its effort, and what is known of the model (its window, the most it reads, the most it writes,
/// whether it reads pictures, the efforts it offers).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub url: String,
    pub token: String,
    pub api: Api,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    /// The efforts the model offers, as its catalog lists them (none when it lists none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub window: Option<u64>,
    /// The most the model reads in one request, when its catalog says it apart from its window (OpenAI's models, whose
    /// window holds what they write too): the conversation is kept within it (see `compact::Marks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
    #[serde(default)]
    pub images: bool,
    /// How the model thinks, as its catalog says (none: it is not asked to): an Anthropic model `adaptive` or with a
    /// `budget`; one of OpenAI's Responses `summarized` (its reasoning summarized, and given back sealed); a Gemini
    /// model at the thinking `level` its effort names, or with a `budget` (one before levels), its thoughts summarized.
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
    /// `compact`). OpenAI's APIs are told so (`tool_choice` `none`), as Gemini's is (`functionCallingConfig` `NONE`);
    /// Anthropic's is not, as a `tool_choice` changed would cost the conversation's cache, which is the reason the tools
    /// are shown at all: the request says it in words.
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
    /// The model slipped as it wrote (Gemini's tool call written ill, `MALFORMED_FUNCTION_CALL`): asked again at once,
    /// once at most, then failed for good.
    Slip(String),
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
/// tells it (the turn fails, its session going on, see `context::overflowed`); and how one whose request its provider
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
/// context length is 131072 tokens", Anthropic's "prompt is too long: 210000 tokens > 200000 maximum", Gemini's "exceeds
/// the maximum number of tokens allowed (1048576)", and the like ("context window of …", "context length of …").
pub fn stated_window(words: &str) -> Option<u64> {
    let words = words.to_lowercase();
    // A number written at the start of `text`, its digits grouped or not ("131,072", "131_072").
    let number = |text: &str| -> Option<u64> {
        let text = text.trim_start();
        let digits: String =
            text.chars().take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '_').filter(char::is_ascii_digit).collect();
        digits.parse::<u64>().ok().filter(|n| *n >= 1000)
    };
    const BEFORE: [&str; 6] = [
        "maximum context length is",
        "context window of",
        "context length of",
        "context window is",
        "context limit of",
        "maximum number of tokens allowed (",
    ];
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
/// written anew in a form every API takes (nine letters and digits, the same for a use and its result); seals its model
/// cannot check (OpenAI's Responses' sealed reasoning, Gemini's thought signatures, spoilt: another model's are never
/// given), each let go. Whether it changed anything (then the request is tried once more).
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
    if lower.contains("signature") || lower.contains("encrypted content") || lower.contains("encrypted_content") {
        for message in messages.iter_mut() {
            for block in &mut message.content {
                if let Block::Text { seal, .. } | Block::Thinking { seal, .. } | Block::ToolUse { seal, .. } = block
                    && seal.take().is_some()
                {
                    changed = true;
                }
            }
        }
    }
    if lower.contains("tool") && (lower.contains("id") || lower.contains("pattern")) {
        for message in messages.iter_mut() {
            for block in &mut message.content {
                let (id, named_by) = match block {
                    Block::ToolUse { id, named_by, .. } => (id, Some(named_by)),
                    Block::ToolResult { id, .. } => (id, None),
                    _ => continue,
                };
                let fresh = portable_id(id);
                if *id != fresh {
                    *id = fresh;
                    // (No longer the id its model named.)
                    if let Some(named_by) = named_by {
                        *named_by = None;
                    }
                    changed = true;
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
                Block::Text { text, .. } | Block::Thinking { text, .. } => text.len(),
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
        Api::OpenAi => ("chat/completions".to_owned(), openai_body(endpoint, system, tools, messages)),
        Api::Anthropic => ("messages".to_owned(), anthropic_body(endpoint, system, tools, messages)),
        Api::Responses => ("responses".to_owned(), responses_body(endpoint, system, tools, messages)),
        // (Gemini names the model in the path, not in the body.)
        Api::Gemini => {
            (format!("models/{}:streamGenerateContent?alt=sse", endpoint.model), gemini_body(endpoint, system, tools, messages))
        }
    };
    let url = format!("{}/{path}", endpoint.url.trim_end_matches('/'));
    let mut request = client.post(url).header("content-type", "application/json").header("accept", "text/event-stream");
    request = match endpoint.api {
        Api::OpenAi | Api::Responses => request.bearer_auth(&endpoint.token),
        Api::Anthropic => request.header("x-api-key", &endpoint.token).header("anthropic-version", "2023-06-01"),
        Api::Gemini => request.header("x-goog-api-key", &endpoint.token),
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
        Api::Responses => Reader::Responses(ResponsesStream { model: endpoint.model.clone(), ..Default::default() }),
        Api::Gemini => Reader::Gemini(GeminiStream { model: endpoint.model.clone(), ..Default::default() }),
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
    Responses(ResponsesStream),
    Gemini(GeminiStream),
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
            Reader::Responses(stream) => stream.event(&event),
            Reader::Gemini(stream) => stream.event(&event),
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
            Reader::Responses(stream) => {
                if answer["error"].is_object() && !answer["output"].is_array() {
                    return stream.event(&json!({ "type": "error", "error": answer["error"] }));
                }
                for (index, item) in answer["output"].as_array().into_iter().flatten().enumerate() {
                    stream.event(&json!({ "type": "response.output_item.done", "output_index": index, "item": item }))?;
                }
                let end = match answer["status"].as_str() {
                    Some("incomplete") => "response.incomplete",
                    Some("failed") => "response.failed",
                    _ => "response.completed",
                };
                stream.event(&json!({ "type": end, "response": answer }))
            }
            // (Gemini's stream, asked without `alt=sse`, comes as one list of its chunks.)
            Reader::Gemini(stream) => match answer.as_array() {
                Some(chunks) => chunks.iter().try_for_each(|chunk| stream.event(chunk)),
                None => stream.event(answer),
            },
        }
    }

    fn finish(self) -> Result<Answer, Failure> {
        match self {
            Reader::OpenAi(stream) => stream.finish(),
            Reader::Anthropic(stream) => stream.finish(),
            Reader::Responses(stream) => stream.finish(),
            Reader::Gemini(stream) => stream.finish(),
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

/// The most a model of OpenAI's APIs is asked to write in one answer, when it may write more.
const OPENAI_OUTPUT: u64 = 64_000;

/// The most a model is asked to write in one answer, or may write when it is not asked (an OpenAI-compatible model
/// whose catalog says no most is taken to write as much as the most any is asked): what its window must keep room for
/// besides the conversation (see `compact::Marks`).
pub fn most_output(endpoint: &Endpoint) -> u64 {
    let ceiling = match endpoint.api {
        Api::OpenAi | Api::Responses => OPENAI_OUTPUT,
        Api::Anthropic => ANTHROPIC_OUTPUT,
        Api::Gemini => GEMINI_OUTPUT,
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
            content.push(Block::Thinking { text: self.thought, signature: None, seal: None });
        }
        if !self.text.is_empty() {
            content.push(Block::Text { text: self.text, seal: None });
        }
        for (n, (id, name, arguments)) in self.calls.into_iter().enumerate() {
            let id = if id.is_empty() { format!("call_{n}") } else { id };
            content.push(Block::ToolUse { id, name, input: parsed_input(&arguments), seal: None, named_by: None });
        }
        let truncated = self.finish.as_deref() == Some("length");
        let id = if self.id.is_empty() { new_id("msg") } else { self.id };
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

/// An id for an answer (`msg`) or a tool call (`call`) its API gave none to.
fn new_id(kind: &str) -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom::fill(&mut bytes);
    format!("{kind}_{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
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
        Block::Text { text, .. } if text.is_empty() => return None,
        Block::Text { text, .. } => json!({ "type": "text", "text": text }),
        Block::Thinking { text, signature: Some(signature), .. } => {
            json!({ "type": "thinking", "thinking": text, "signature": signature })
        }
        Block::Thinking { signature: None, .. } => return None,
        Block::Redacted { data } => json!({ "type": "redacted_thinking", "data": data }),
        Block::ToolUse { id, name, input, .. } => json!({ "type": "tool_use", "id": id, "name": name, "input": input }),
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
                "text" => Some(Block::Text { text: b.text, seal: None }),
                "thinking" => Some(Block::Thinking {
                    text: b.text,
                    signature: (!b.signature.is_empty()).then_some(b.signature),
                    seal: None,
                }),
                "redacted_thinking" => Some(Block::Redacted { data: b.data }),
                "tool_use" => Some(Block::tool_use(b.id, b.name, parsed_input(&b.json))),
                _ => None,
            })
            .collect();
        let id = if self.id.is_empty() { new_id("msg") } else { self.id };
        Ok(Answer {
            id,
            message: Message { role: Role::Assistant, content },
            usage: self.usage,
            truncated: stop == "max_tokens",
        })
    }
}

// OpenAI's Responses.

/// A request's body in OpenAI's Responses: the system prompt as its `instructions`, the conversation as items (a
/// message's text, its tool calls and their outputs paired by the call's id, the pictures tools gave after the outputs
/// in a user message when the model reads pictures, its reasoning given back sealed as it came), the tools as
/// functions, its effort and reasoning as its catalog says, and nothing kept by the provider (`store` false: its
/// reasoning comes back sealed instead, `include` `reasoning.encrypted_content`).
pub fn responses_body(endpoint: &Endpoint, system: &str, tools: &[ToolSpec], messages: &[Message]) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for message in merged(messages) {
        match message.role {
            Role::Assistant => {
                for block in &message.content {
                    match block {
                        // (Only its own reasoning, sealed: another model's thoughts it could not check.)
                        Block::Thinking { text, seal, .. } => {
                            if let Some(sealed) = Seal::of(seal.as_ref(), Api::Responses, &endpoint.model) {
                                let summary: Vec<Value> = Some(text)
                                    .filter(|t| !t.is_empty())
                                    .map(|t| json!({ "type": "summary_text", "text": t }))
                                    .into_iter()
                                    .collect();
                                input.push(json!({ "type": "reasoning", "summary": summary, "encrypted_content": sealed }));
                            }
                        }
                        Block::Text { text, .. } if !text.is_empty() => {
                            input.push(json!({ "role": "assistant", "content": [{ "type": "output_text", "text": text }] }));
                        }
                        Block::ToolUse { id, name, input: arguments, .. } => input.push(
                            json!({ "type": "function_call", "call_id": id, "name": name, "arguments": arguments.to_string() }),
                        ),
                        _ => {}
                    }
                }
            }
            Role::User => {
                let mut content: Vec<Value> = Vec::new();
                for block in &message.content {
                    if let Block::ToolResult { id, text, is_error, images } = block {
                        let output = result_text(endpoint, text, *is_error, images);
                        input.push(json!({ "type": "function_call_output", "call_id": id, "output": output }));
                        if endpoint.images {
                            for image in images {
                                let said = format!("The picture that the tool use {id} gave:");
                                content.push(json!({ "type": "input_text", "text": said }));
                                let url = format!("data:{};base64,{}", image.media_type, image.data);
                                content.push(json!({ "type": "input_image", "image_url": url }));
                            }
                        }
                    }
                }
                let text = message.text();
                if !text.is_empty() {
                    content.push(json!({ "type": "input_text", "text": text }));
                }
                if !content.is_empty() {
                    input.push(json!({ "role": "user", "content": content }));
                }
            }
        }
    }
    let mut body = json!({
        "model": endpoint.model,
        "stream": true,
        "store": false,
        "instructions": system,
        "input": input,
    });
    if !tools.is_empty() {
        // (Not strict: the tools' schemas are not all of the form strict mode asks.)
        let functions: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.schema,
                    "strict": false,
                })
            })
            .collect();
        body["tools"] = Value::Array(functions);
        if endpoint.tools_barred {
            body["tool_choice"] = json!("none");
        }
    }
    // Its effort, and, for a model that reasons, its reasoning summarized and given back sealed.
    let mut reasoning = serde_json::Map::new();
    if let Some(effort) = &endpoint.effort {
        reasoning.insert("effort".into(), json!(effort));
    }
    if endpoint.thinking.is_some() {
        reasoning.insert("summary".into(), json!("auto"));
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if !reasoning.is_empty() {
        body["reasoning"] = Value::Object(reasoning);
    }
    if endpoint.output.is_some() || endpoint.limit.is_some() {
        body["max_output_tokens"] = json!(asked_output(endpoint));
    }
    body
}

/// A tool's result as text, as OpenAI's APIs and Gemini's take it: an error said as one, and a picture the model cannot
/// see said so.
fn result_text(endpoint: &Endpoint, text: &str, is_error: bool, images: &[Image]) -> String {
    let mut text = text.to_owned();
    if is_error && !text.starts_with("Error") {
        text = format!("Error: {text}");
    }
    if !images.is_empty() && !endpoint.images {
        text.push_str("\n\n(This tool gave a picture too, which this model cannot see.)");
    }
    text
}

/// A streamed answer of OpenAI's Responses, as it comes: its output items by index, and how it ended; the model it is of,
/// whose seals its reasoning's are.
#[derive(Default)]
struct ResponsesStream {
    model: String,
    id: String,
    items: Vec<Item>,
    /// Its end: `completed`, or `incomplete` with why.
    end: Option<(String, Option<String>)>,
    usage: Usage,
}

/// An output item as it comes in parts: what it is (`message`, `function_call`, `reasoning`), its text (a message's,
/// or a reasoning's summary), what it declined to write, its call (id, name, arguments), and its reasoning sealed.
#[derive(Default)]
struct Item {
    kind: String,
    text: String,
    refusal: String,
    call_id: String,
    name: String,
    arguments: String,
    sealed: String,
    /// The part of its summary being written (a new one starts a new paragraph).
    summary_part: Option<u64>,
}

impl ResponsesStream {
    fn event(&mut self, event: &Value) -> Result<(), Failure> {
        let kind = event["type"].as_str().unwrap_or_default();
        let part = |key: &str| event[key].as_str().unwrap_or_default();
        match kind {
            "error" => return Err(stream_failure(if event["error"].is_object() { &event["error"] } else { event })),
            "response.failed" => {
                let error = &event["response"]["error"];
                return Err(if error.is_object() {
                    stream_failure(error)
                } else {
                    Failure::Final { why: "API Error: the model failed".into(), status: None }
                });
            }
            "response.created" | "response.in_progress" | "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                if let Some(id) = response["id"].as_str().filter(|_| self.id.is_empty()) {
                    self.id = id.to_owned();
                }
                if kind == "response.completed" || kind == "response.incomplete" {
                    let why = response["incomplete_details"]["reason"].as_str().map(str::to_owned);
                    self.end = Some((kind.trim_start_matches("response.").to_owned(), why));
                    let usage = &response["usage"];
                    let n = |v: &Value| v.as_u64().unwrap_or(0);
                    let cached = n(&usage["input_tokens_details"]["cached_tokens"]);
                    self.usage = Usage {
                        input: n(&usage["input_tokens"]).saturating_sub(cached),
                        cache_read: cached,
                        cache_write: 0,
                        output: n(&usage["output_tokens"]),
                    };
                }
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = &event["item"];
                let held = self.item(event)?;
                held.kind = item["type"].as_str().unwrap_or_default().to_owned();
                if let Some(id) = item["call_id"].as_str() {
                    held.call_id = id.to_owned();
                }
                if let Some(name) = item["name"].as_str() {
                    held.name = name.to_owned();
                }
                // (Whole once done: what came in parts is replaced by it.)
                if kind == "response.output_item.done" {
                    // (The parts of a list of the kind `kind`, their `field` joined by `between`.)
                    let parts = |list: &str, kind: &str, field: &str, between: &str| -> Option<String> {
                        let parts: Vec<&str> = item[list]
                            .as_array()?
                            .iter()
                            .filter(|p| p["type"] == kind)
                            .filter_map(|p| p[field].as_str())
                            .collect();
                        (!parts.is_empty()).then(|| parts.join(between))
                    };
                    match held.kind.as_str() {
                        "message" => {
                            if let Some(written) = parts("content", "output_text", "text", "") {
                                held.text = written;
                            }
                            if let Some(refused) = parts("content", "refusal", "refusal", "") {
                                held.refusal = refused;
                            }
                        }
                        "reasoning" => {
                            if let Some(summary) = parts("summary", "summary_text", "text", "\n\n") {
                                held.text = summary;
                            }
                            if let Some(sealed) = item["encrypted_content"].as_str() {
                                held.sealed = sealed.to_owned();
                            }
                        }
                        "function_call" => {
                            if let Some(arguments) = item["arguments"].as_str() {
                                held.arguments = arguments.to_owned();
                            }
                        }
                        _ => {}
                    }
                }
            }
            "response.output_text.delta" => self.item(event)?.text.push_str(part("delta")),
            "response.refusal.delta" => self.item(event)?.refusal.push_str(part("delta")),
            "response.function_call_arguments.delta" => self.item(event)?.arguments.push_str(part("delta")),
            "response.function_call_arguments.done" => {
                if let Some(arguments) = event["arguments"].as_str() {
                    self.item(event)?.arguments = arguments.to_owned();
                }
            }
            "response.reasoning_summary_text.delta" => {
                let at = event["summary_index"].as_u64();
                let held = self.item(event)?;
                if held.summary_part != at && !held.text.is_empty() {
                    held.text.push_str("\n\n");
                }
                held.summary_part = at;
                held.text.push_str(part("delta"));
            }
            _ => {}
        }
        Ok(())
    }

    /// The item an event is of, by its `output_index`.
    fn item(&mut self, event: &Value) -> Result<&mut Item, Failure> {
        let last = self.items.len().max(1) - 1;
        let index = event["output_index"].as_u64().map_or(last, |i| usize::try_from(i).unwrap_or(usize::MAX));
        if index >= MOST_CALLS {
            return Err(Failure::Final {
                why: format!("API Error: the model's answer named output item {index}, more than the {MOST_CALLS} taken"),
                status: None,
            });
        }
        while self.items.len() <= index {
            self.items.push(Item::default());
        }
        Ok(&mut self.items[index])
    }

    fn finish(self) -> Result<Answer, Failure> {
        let Some((end, why)) = self.end else {
            return Err(Failure::Passing { why: "the model's answer ended before it was whole".into(), after: None });
        };
        if why.as_deref() == Some("content_filter") {
            return Err(Failure::Final {
                why: "API Error: the model declined to answer this request (content_filter)".into(),
                status: None,
            });
        }
        let mut content = Vec::new();
        let mut refusal = String::new();
        for item in self.items {
            match item.kind.as_str() {
                "reasoning" if !item.text.is_empty() || !item.sealed.is_empty() => {
                    let seal = (!item.sealed.is_empty())
                        .then(|| Seal { api: Api::Responses, model: self.model.clone(), data: item.sealed });
                    content.push(Block::Thinking { text: item.text, signature: None, seal });
                }
                "message" => {
                    if !item.text.is_empty() {
                        content.push(Block::Text { text: item.text, seal: None });
                    }
                    refusal.push_str(&item.refusal);
                }
                "function_call" => {
                    let id = if item.call_id.is_empty() { new_id("call") } else { item.call_id };
                    content.push(Block::tool_use(id, item.name, parsed_input(&item.arguments)));
                }
                _ => {}
            }
        }
        if !refusal.is_empty() && !content.iter().any(|b| matches!(b, Block::Text { .. } | Block::ToolUse { .. })) {
            return Err(Failure::Final {
                why: format!("API Error: the model declined to answer this request (refusal: {refusal})"),
                status: None,
            });
        }
        let truncated = end == "incomplete" && why.as_deref() == Some("max_output_tokens");
        let id = if self.id.is_empty() { new_id("msg") } else { self.id };
        Ok(Answer { id, message: Message { role: Role::Assistant, content }, usage: self.usage, truncated })
    }
}

// Google's Gemini.

/// The most a Gemini model writes in one answer.
const GEMINI_OUTPUT: u64 = 65_536;

/// What Gemini takes as a thought signature for a tool call it did not see made (one of another API's, or whose seal
/// was let go, see `mend`), so that a model that thinks takes the conversation on.
const UNSEALED_CALL: &str = "skip_thought_signature_validator";

/// A request's body in Gemini's `generateContent`: the system prompt as its `systemInstruction`, the conversation as
/// `contents` (the model's parts with the seals it put on them, a tool's result as a `functionResponse` by the call's
/// name, and by its id only where the model named it, the pictures tools gave after them when the model reads
/// pictures), the tools as `functionDeclarations` (their schemas brought to what Gemini takes, `gemini_schema`), its
/// thinking as its catalog says (or as little as its lowest level, its thoughts not shown, for a summary: see
/// `compact::summarising`), and the most it may write.
///
/// A call's id is Gemini's own, which only the model that named it is given back (`Block::ToolUse::named_by`); a
/// call the harness named (Gemini gave it none, or it was another model's) goes without one, and its result is paired
/// with it by its name and its place, as Gemini pairs them.
pub fn gemini_body(endpoint: &Endpoint, system: &str, tools: &[ToolSpec], messages: &[Message]) -> Value {
    let own = |named_by: &Option<String>| named_by.as_deref() == Some(endpoint.model.as_str());
    // (Each call's name, and whether its id is the model's own.)
    let calls: std::collections::HashMap<&str, (&str, bool)> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            Block::ToolUse { id, name, named_by, .. } => Some((id.as_str(), (name.as_str(), own(named_by)))),
            _ => None,
        })
        .collect();
    let sealed = |seal: &Option<Seal>| Seal::of(seal.as_ref(), Api::Gemini, &endpoint.model).map(str::to_owned);
    let thinks = endpoint.thinking.is_some();
    let contents: Vec<Value> = merged(messages)
        .iter()
        .map(|message| {
            let mut parts: Vec<Value> = Vec::new();
            let signed = |mut part: Value, seal: &Option<Seal>| {
                if let Some(sealed) = sealed(seal) {
                    part["thoughtSignature"] = json!(sealed);
                }
                part
            };
            match message.role {
                Role::Assistant => {
                    for block in &message.content {
                        match block {
                            // (Only its own thoughts, sealed: another model's it could not check.)
                            Block::Thinking { text, seal, .. } if sealed(seal).is_some() => {
                                parts.push(signed(json!({ "text": text, "thought": true }), seal));
                            }
                            Block::Text { text, seal } if !text.is_empty() || sealed(seal).is_some() => {
                                parts.push(signed(json!({ "text": text }), seal));
                            }
                            Block::ToolUse { id, name, input, seal, named_by } => {
                                let mut call = json!({ "name": name, "args": input });
                                if own(named_by) {
                                    call["id"] = json!(id);
                                }
                                let mut part = signed(json!({ "functionCall": call }), seal);
                                if thinks && part.get("thoughtSignature").is_none() {
                                    part["thoughtSignature"] = json!(UNSEALED_CALL);
                                }
                                parts.push(part);
                            }
                            _ => {}
                        }
                    }
                }
                Role::User => {
                    let mut pictures: Vec<Value> = Vec::new();
                    for block in &message.content {
                        if let Block::ToolResult { id, text, is_error, images } = block {
                            let (name, own_id) = calls.get(id.as_str()).copied().unwrap_or(("tool", false));
                            let output = result_text(endpoint, text, *is_error, images);
                            let mut said = json!({ "name": name, "response": { "name": name, "content": output } });
                            if own_id {
                                said["id"] = json!(id);
                            }
                            parts.push(json!({ "functionResponse": said }));
                            if endpoint.images {
                                for image in images {
                                    pictures.push(json!({ "text": format!("The picture that the tool use {id} gave:") }));
                                    let data = json!({ "mimeType": image.media_type, "data": image.data });
                                    pictures.push(json!({ "inlineData": data }));
                                }
                            }
                        }
                    }
                    parts.extend(pictures);
                    let text = message.text();
                    if !text.is_empty() {
                        parts.push(json!({ "text": text }));
                    }
                }
            }
            if parts.is_empty() {
                parts.push(json!({ "text": "…" }));
            }
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "model",
            };
            json!({ "role": role, "parts": parts })
        })
        .collect();
    let mut body = json!({
        "systemInstruction": { "parts": [{ "text": system }] },
        "contents": contents,
    });
    if !tools.is_empty() {
        let declarations: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut declared = json!({ "name": t.name, "description": t.description });
                if let Some(parameters) = gemini_schema(&t.schema, true) {
                    declared["parameters"] = parameters;
                }
                declared
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
        if endpoint.tools_barred {
            body["toolConfig"] = json!({ "functionCallingConfig": { "mode": "NONE" } });
        }
    }
    let mut config = serde_json::Map::new();
    if endpoint.output.is_some() || endpoint.limit.is_some() {
        config.insert("maxOutputTokens".into(), json!(asked_output(endpoint)));
    }
    // Its thinking, as its catalog says: at the level its effort names (Gemini 3 on), or with a budget its effort sets
    // (those before; the model's own when none is), its thoughts summarized. Asked to think not (a summary, see
    // `compact::summarising`), a model of levels thinks at the one its effort names, its thoughts not shown: Gemini 3
    // cannot be asked not to think at all, and would think at its own level, the highest.
    let budget = |effort: Option<&str>| match effort {
        Some("minimal") => 512,
        Some("low") => 2048,
        Some("medium") => 8192,
        Some("high") => 24_576,
        _ => -1,
    };
    let thinking = match (endpoint.thinking.as_deref(), endpoint.effort.as_deref()) {
        (Some("budget"), effort) => Some(json!({ "includeThoughts": true, "thinkingBudget": budget(effort) })),
        (Some(_), Some(effort)) => Some(json!({ "includeThoughts": true, "thinkingLevel": effort })),
        (Some(_), None) => Some(json!({ "includeThoughts": true })),
        (None, Some(effort)) => Some(json!({ "includeThoughts": false, "thinkingLevel": effort })),
        (None, None) => None,
    };
    if let Some(thinking) = thinking {
        config.insert("thinkingConfig".into(), thinking);
    }
    if !config.is_empty() {
        body["generationConfig"] = Value::Object(config);
    }
    body
}

/// A tool's schema in the part of JSON Schema (OpenAPI's) Gemini takes, as the Vercel AI SDK's Google provider brings
/// it: the words it knows kept (a `format` only of those it knows), a type that may be null made `nullable`, several
/// types made `anyOf`, `oneOf` read as `anyOf`, `allOf`'s schemas merged, `const` an `enum` of one; anything else
/// (`$schema`, `additionalProperties`, `default`, examples…) left out. An object with no properties is an object alone,
/// or, as a tool's whole schema (`root`), none: the tool takes no parameters.
pub fn gemini_schema(schema: &Value, root: bool) -> Option<Value> {
    const KEPT: [&str; 13] = [
        "description",
        "title",
        "enum",
        "required",
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minimum",
        "maximum",
        "pattern",
        "minProperties",
        "maxProperties",
    ];
    const FORMATS: [&str; 6] = ["float", "double", "int32", "int64", "enum", "date-time"];
    let Some(object) = schema.as_object() else {
        // (`true`, any value: Gemini has no such schema; a text holds any.)
        return Some(json!({ "type": "string" }));
    };
    let mut out = serde_json::Map::new();
    let mut nullable = object.get("nullable") == Some(&Value::Bool(true));
    match object.get("type") {
        Some(Value::String(kind)) if kind == "null" => nullable = true,
        Some(Value::String(kind)) => {
            out.insert("type".into(), json!(kind));
        }
        Some(Value::Array(kinds)) => {
            let others: Vec<&Value> = kinds.iter().filter(|k| k.as_str() != Some("null")).collect();
            nullable |= others.len() < kinds.len();
            match others.as_slice() {
                [] => {}
                [one] => {
                    out.insert("type".into(), (*one).clone());
                }
                many => {
                    out.insert("anyOf".into(), many.iter().map(|k| json!({ "type": k })).collect());
                }
            }
        }
        _ => {}
    }
    for key in KEPT {
        if let Some(value) = object.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(format) = object.get("format").and_then(Value::as_str).filter(|f| FORMATS.contains(f)) {
        out.insert("format".into(), json!(format));
    }
    if let Some(value) = object.get("const") {
        out.insert("enum".into(), json!([value]));
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        let converted: serde_json::Map<String, Value> =
            properties.iter().filter_map(|(name, p)| gemini_schema(p, false).map(|p| (name.clone(), p))).collect();
        out.insert("properties".into(), Value::Object(converted));
    }
    if let Some(items) = object.get("items") {
        // (A tuple's items: as the first of them.)
        let items = items.as_array().and_then(|i| i.first()).unwrap_or(items);
        if let Some(items) = gemini_schema(items, false) {
            out.insert("items".into(), items);
        }
    }
    let alternatives: Vec<&Value> =
        ["anyOf", "oneOf"].iter().filter_map(|k| object.get(*k).and_then(Value::as_array)).flatten().collect();
    if !alternatives.is_empty() {
        let mut kept = Vec::new();
        for alternative in alternatives {
            if alternative.get("type").and_then(Value::as_str) == Some("null") {
                nullable = true;
            } else if let Some(converted) = gemini_schema(alternative, false) {
                kept.push(converted);
            }
        }
        match kept.len() {
            0 => {}
            1 => {
                if let Some(Value::Object(only)) = kept.pop() {
                    out.extend(only);
                }
            }
            _ => {
                out.insert("anyOf".into(), Value::Array(kept));
            }
        }
    }
    for part in object.get("allOf").and_then(Value::as_array).into_iter().flatten() {
        if let Some(Value::Object(part)) = gemini_schema(part, false) {
            for (key, value) in part {
                match (out.get_mut(&key), value) {
                    (Some(Value::Object(held)), Value::Object(more)) => held.extend(more),
                    (_, value) => {
                        out.insert(key, value);
                    }
                }
            }
        }
    }
    if nullable {
        out.insert("nullable".into(), json!(true));
    }
    let empty_object = out.get("type").and_then(Value::as_str) == Some("object")
        && out.get("properties").and_then(Value::as_object).is_none_or(serde_json::Map::is_empty);
    if empty_object {
        if root {
            return None;
        }
        out.remove("properties");
        out.remove("required");
    }
    Some(Value::Object(out))
}

/// A streamed answer of Gemini's, as it comes: its parts made blocks (the parts of a text or a thought in a row made
/// one, each with the seal it came with), why it finished, what it took; the model it is of, whose seals they are.
#[derive(Default)]
struct GeminiStream {
    model: String,
    id: String,
    blocks: Vec<Block>,
    finish: Option<String>,
    /// Why the prompt was refused whole, when it was (`promptFeedback.blockReason`).
    blocked: Option<String>,
    usage: Usage,
}

impl GeminiStream {
    fn event(&mut self, chunk: &Value) -> Result<(), Failure> {
        if chunk["error"].is_object() {
            return Err(stream_failure(&chunk["error"]));
        }
        if let Some(id) = chunk["responseId"].as_str().filter(|_| self.id.is_empty()) {
            self.id = id.to_owned();
        }
        let usage = &chunk["usageMetadata"];
        if usage.is_object() {
            let n = |v: &Value| v.as_u64().unwrap_or(0);
            let cached = n(&usage["cachedContentTokenCount"]);
            self.usage = Usage {
                input: n(&usage["promptTokenCount"]).saturating_sub(cached),
                cache_read: cached,
                cache_write: 0,
                output: n(&usage["candidatesTokenCount"]) + n(&usage["thoughtsTokenCount"]),
            };
        }
        if let Some(blocked) = chunk["promptFeedback"]["blockReason"].as_str() {
            self.blocked = Some(blocked.to_owned());
        }
        let Some(candidate) = chunk["candidates"].get(0) else { return Ok(()) };
        for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
            self.part(part);
        }
        // (None, or an empty one, while it streams on.)
        if let Some(finish) = candidate["finishReason"].as_str().filter(|f| !f.is_empty()) {
            self.finish = Some(finish.to_owned());
        }
        Ok(())
    }

    /// One part: a tool call a block of its own (its id kept as Gemini's when Gemini gave one, see `gemini_body`), a
    /// text or a thought added to the one before it of its kind while that one has no seal yet (text after a sealed
    /// part begins a block of its own), a seal alone (an empty text, as a stream ends) put on the block before.
    fn part(&mut self, part: &Value) {
        let sealed = |data: &str| Seal { api: Api::Gemini, model: self.model.clone(), data: data.to_owned() };
        let seal = part["thoughtSignature"].as_str().map(sealed);
        if let Some(call) = part.get("functionCall") {
            let given = call["id"].as_str().filter(|id| !id.is_empty());
            let id = given.map_or_else(|| new_id("call"), str::to_owned);
            let named_by = given.map(|_| self.model.clone());
            let name = call["name"].as_str().unwrap_or_default().to_owned();
            let input = call["args"].as_object().map_or_else(|| json!({}), |args| Value::Object(args.clone()));
            self.blocks.push(Block::ToolUse { id, name, input, seal, named_by });
            return;
        }
        let Some(text) = part["text"].as_str() else { return };
        let thought = part["thought"] == true;
        if text.is_empty() && !thought {
            if let Some(seal) = seal {
                match self.blocks.last_mut() {
                    Some(
                        Block::Text { seal: held @ None, .. }
                        | Block::Thinking { seal: held @ None, .. }
                        | Block::ToolUse { seal: held @ None, .. },
                    ) => *held = Some(seal),
                    _ => self.blocks.push(Block::Text { text: String::new(), seal: Some(seal) }),
                }
            }
            return;
        }
        let same = match self.blocks.last_mut() {
            Some(Block::Thinking { text: held, seal: kept, .. }) if thought => Some((held, kept)),
            Some(Block::Text { text: held, seal: kept }) if !thought => Some((held, kept)),
            _ => None,
        };
        match same {
            Some((held, kept @ None)) => {
                held.push_str(text);
                *kept = seal;
            }
            _ if thought => self.blocks.push(Block::Thinking { text: text.to_owned(), signature: None, seal }),
            _ => self.blocks.push(Block::Text { text: text.to_owned(), seal }),
        }
    }

    fn finish(self) -> Result<Answer, Failure> {
        let declined = |why: &str| Failure::Final {
            why: format!("API Error: the model declined to answer this request ({why})"),
            status: None,
        };
        if let Some(blocked) = self.blocked.filter(|_| self.blocks.is_empty()) {
            return Err(declined(&blocked));
        }
        let Some(finish) = self.finish else {
            return Err(Failure::Passing { why: "the model's answer ended before it was whole".into(), after: None });
        };
        // (It finished, or wrote all it was let write; any other end is a failure, by its name: for good, but for a
        // tool call written ill, which another try may write well.)
        match finish.as_str() {
            "STOP" | "MAX_TOKENS" => {}
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "IMAGE_SAFETY" | "LANGUAGE" => {
                return Err(declined(&finish));
            }
            "MALFORMED_FUNCTION_CALL" => {
                return Err(Failure::Slip(format!("API Error: the model wrote a tool call it could not make ({finish})")));
            }
            "UNEXPECTED_TOOL_CALL" => {
                let why = format!("API Error: the model called a tool it may not use in this request ({finish})");
                return Err(Failure::Final { why, status: None });
            }
            other => {
                let why = format!("API Error: the model's answer ended without finishing ({other})");
                return Err(Failure::Final { why, status: None });
            }
        }
        let content = self
            .blocks
            .into_iter()
            .filter(|b| match b {
                Block::Text { text, seal } | Block::Thinking { text, seal, .. } => !text.is_empty() || seal.is_some(),
                _ => true,
            })
            .collect();
        let id = if self.id.is_empty() { new_id("msg") } else { self.id };
        Ok(Answer {
            id,
            message: Message { role: Role::Assistant, content },
            usage: self.usage,
            truncated: finish == "MAX_TOKENS",
        })
    }
}

/// The conversation's messages with those of the same role in a row made one (a message sent in while the last was
/// not answered yet, after a stop), as every API prefers.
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

    /// A stand-in for a model's API on the loopback, in each API the harness speaks, which answers each request with
    /// the next of `answers` (each a list of server-sent events' data, or a status to fail with), and keeps what it was
    /// asked (the path and query asked kept as the header `x-asked`).
    pub(crate) async fn fake_model(answers: Vec<Result<Vec<Value>, u16>>) -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(answers)));
        let kept = seen.clone();
        let answer = move |uri: axum::http::Uri, mut headers: HeaderMap, Json(asked): Json<Value>| {
            let (kept, queue) = (kept.clone(), queue.clone());
            async move {
                let path = uri.path_and_query().map(ToString::to_string).unwrap_or_default();
                headers.insert("x-asked", path.parse().unwrap());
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
        let app = Router::new()
            .route("/v1/chat/completions", post(answer.clone()))
            .route("/v1/messages", post(answer.clone()))
            .route("/v1/responses", post(answer.clone()))
            .route("/v1/models/{call}", post(answer));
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
                Block::Thinking { text: "Let me see.".into(), signature: None, seal: None },
                Block::Text { text: "I look.".into(), seal: None },
                Block::tool_use("call_1", "Read", json!({ "file_path": "/workspace/a.rs" })),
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
                    Block::Thinking { text: "Hm.".into(), signature: None, seal: None },
                    Block::tool_use("c1", "Bash", json!({ "command": "ls" })),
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
                Block::Thinking { text: "Edit it.".into(), signature: Some("sig==".into()), seal: None },
                Block::tool_use("toolu_1", "Edit", json!({ "file_path": "/a" })),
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
                    Block::Thinking { text: "Hm.".into(), signature: None, seal: None },
                    Block::Thinking { text: "Ok.".into(), signature: Some("s".into()), seal: None },
                    Block::tool_use("t1", "Read", json!({ "file_path": "/a" })),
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
                content: vec![Block::tool_use("toolu_01:x/y", "Read", json!({}))],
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

    /// OpenAI's Responses' events for an answer: its reasoning (summarized in two parts, sealed), its text, then each
    /// tool call with its arguments in two parts, then its end with the usage (`completed`, or `incomplete` for
    /// `why`).
    pub(crate) fn responses_events(text: &str, calls: &[(&str, &str, Value)], incomplete: Option<&str>) -> Vec<Value> {
        let summary_delta = |part: u32, delta: &str| {
            json!({ "type": "response.reasoning_summary_text.delta", "output_index": 0, "summary_index": part, "delta": delta })
        };
        let mut events = vec![
            json!({ "type": "response.created", "response": { "id": "resp_1", "status": "in_progress" } }),
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": { "type": "reasoning", "id": "rs_1", "summary": [] },
            }),
            summary_delta(0, "Let me"),
            summary_delta(0, " see."),
            summary_delta(1, "Then act."),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": {
                "type": "reasoning",
                "id": "rs_1",
                "encrypted_content": "sealed==",
                "summary": [{ "type": "summary_text", "text": "Let me see." }, { "type": "summary_text", "text": "Then act." }],
            } }),
        ];
        let mut at = 1;
        if !text.is_empty() {
            let message = json!({ "type": "message", "id": "msg_1", "role": "assistant", "content": [] });
            events.push(json!({ "type": "response.output_item.added", "output_index": at, "item": message }));
            events.push(json!({ "type": "response.output_text.delta", "output_index": at, "content_index": 0, "delta": text }));
            at += 1;
        }
        for (id, name, input) in calls {
            let arguments = input.to_string();
            let (first, rest) = arguments.split_at(arguments.len() / 2);
            let call = json!({ "type": "function_call", "id": "fc_x", "call_id": id, "name": name, "arguments": "" });
            events.push(json!({ "type": "response.output_item.added", "output_index": at, "item": call }));
            events.push(json!({ "type": "response.function_call_arguments.delta", "output_index": at, "delta": first }));
            events.push(json!({ "type": "response.function_call_arguments.delta", "output_index": at, "delta": rest }));
            events.push(json!({ "type": "response.function_call_arguments.done", "output_index": at, "arguments": arguments }));
            at += 1;
        }
        let usage = json!({ "input_tokens": 1200, "input_tokens_details": { "cached_tokens": 1000 }, "output_tokens": 30 });
        events.push(match incomplete {
            None => json!({
                "type": "response.completed",
                "response": { "id": "resp_1", "status": "completed", "usage": usage },
            }),
            Some(why) => json!({
                "type": "response.incomplete",
                "response": { "id": "resp_1", "status": "incomplete", "incomplete_details": { "reason": why }, "usage": usage },
            }),
        });
        events
    }

    /// Gemini's chunks for an answer: its thought in two parts, its text, then each tool call (its id and its seal as
    /// Gemini 3 gives them), the last with why it finished (`finish`) and the usage.
    pub(crate) fn gemini_chunks(text: &str, calls: &[(&str, &str, Value)], finish: &str) -> Vec<Value> {
        let parts = |parts: Value| {
            json!({ "candidates": [{ "content": { "role": "model", "parts": parts }, "index": 0 }], "responseId": "gem_1" })
        };
        let mut chunks = vec![
            parts(json!([{ "text": "Let me", "thought": true }])),
            parts(json!([{ "text": " see.", "thought": true }])),
        ];
        if !text.is_empty() {
            chunks.push(parts(json!([{ "text": text }])));
        }
        for (n, (id, name, input)) in calls.iter().enumerate() {
            let mut part = json!({ "functionCall": { "id": id, "name": name, "args": input } });
            if n == 0 {
                part["thoughtSignature"] = json!("sig-gemini==");
            }
            chunks.push(parts(json!([part])));
        }
        let mut last = parts(json!([{ "text": "" }]));
        last["candidates"][0]["finishReason"] = json!(finish);
        last["usageMetadata"] = json!({
            "promptTokenCount": 1200,
            "cachedContentTokenCount": 1000,
            "candidatesTokenCount": 20,
            "thoughtsTokenCount": 10,
        });
        chunks.push(last);
        chunks
    }

    #[tokio::test]
    async fn a_responses_answer_streams_in_with_its_reasoning_sealed_and_its_tool_calls() {
        let events = responses_events("I look.", &[("call_1", "Read", json!({ "file_path": "/workspace/a.rs" }))], None);
        let (url, seen) = fake_model(vec![Ok(events)]).await;
        let at = Endpoint {
            model: "gpt-5.5".into(),
            effort: Some("high".into()),
            thinking: Some("summarized".into()),
            output: Some(128_000),
            ..endpoint(&url, Api::Responses)
        };
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema: json!({ "type": "object" }) }];
        let answer = ask(&client(), &at, "Be good.", &tools, &[Message::user("Look.")]).await.unwrap();
        // (Its reasoning sealed by the model that wrote it.)
        let sealed = Some(Seal { api: Api::Responses, model: "gpt-5.5".into(), data: "sealed==".into() });
        assert_eq!(
            answer.message.content,
            [
                Block::Thinking { text: "Let me see.\n\nThen act.".into(), signature: None, seal: sealed },
                Block::Text { text: "I look.".into(), seal: None },
                Block::ToolUse {
                    id: "call_1".into(),
                    name: "Read".into(),
                    input: json!({ "file_path": "/workspace/a.rs" }),
                    seal: None,
                    named_by: None,
                },
            ]
        );
        assert_eq!(answer.usage, Usage { input: 200, cache_read: 1000, cache_write: 0, output: 30 });
        assert_eq!((answer.id.as_str(), answer.truncated), ("resp_1", false));
        let (headers, asked) = seen.lock().unwrap()[0].clone();
        let header = |name: &str| headers[name].to_str().unwrap().to_owned();
        assert_eq!((header("authorization"), header("x-asked")), ("Bearer polybius-token".into(), "/v1/responses".into()));
        let (store, stream) = (asked["store"].as_bool(), asked["stream"].as_bool());
        assert_eq!((asked["instructions"].as_str(), store, stream), (Some("Be good."), Some(false), Some(true)));
        assert_eq!(asked["input"], json!([{ "role": "user", "content": [{ "type": "input_text", "text": "Look." }] }]));
        assert_eq!(asked["reasoning"], json!({ "effort": "high", "summary": "auto" }));
        assert_eq!(asked["include"], json!(["reasoning.encrypted_content"]));
        let read = json!({
            "type": "function",
            "name": "Read",
            "description": "Reads.",
            "parameters": { "type": "object" },
            "strict": false,
        });
        assert_eq!(asked["tools"][0], read);
        assert_eq!(asked["max_output_tokens"], OPENAI_OUTPUT);
        assert!(asked.get("messages").is_none() && asked.get("tool_choice").is_none());
    }

    #[test]
    fn a_conversation_in_responses_items() {
        let at = Endpoint { model: "gpt-5.5".into(), ..endpoint("http://x/v1", Api::Responses) };
        let picture = Image { media_type: "image/png".into(), data: "AAAA".into() };
        let sealed = |api: Api, model: &str, data: &str| Some(Seal { api, model: model.into(), data: data.into() });
        let messages = [
            Message::user("Look."),
            Message {
                role: Role::Assistant,
                content: vec![
                    // (Its own reasoning given back sealed; another model's thoughts are not, even of the same API,
                    // nor a seal kept before seals named their model.)
                    Block::Thinking { text: "Hm.".into(), signature: None, seal: sealed(Api::Responses, "gpt-5.5", "enc") },
                    Block::Thinking { text: "Ok.".into(), signature: Some("s".into()), seal: None },
                    Block::Thinking { text: "So.".into(), signature: None, seal: sealed(Api::Gemini, "gpt-5.5", "g") },
                    Block::Thinking { text: "Grok's.".into(), signature: None, seal: sealed(Api::Responses, "grok-4.7", "x") },
                    Block::Thinking { text: "Old.".into(), signature: None, seal: sealed(Api::Responses, "", "o") },
                    Block::Text { text: "I list.".into(), seal: None },
                    Block::tool_use("c1", "Bash", json!({ "command": "ls" })),
                ],
            },
            Message {
                role: Role::User,
                content: vec![Block::ToolResult {
                    id: "c1".into(),
                    text: "a.rs".into(),
                    is_error: true,
                    images: vec![picture],
                }],
            },
            Message::user("Also b."),
        ];
        let body = responses_body(&at, "S", &[], &messages);
        assert_eq!(
            body["input"],
            json!([
                { "role": "user", "content": [{ "type": "input_text", "text": "Look." }] },
                { "type": "reasoning", "summary": [{ "type": "summary_text", "text": "Hm." }], "encrypted_content": "enc" },
                { "role": "assistant", "content": [{ "type": "output_text", "text": "I list." }] },
                { "type": "function_call", "call_id": "c1", "name": "Bash", "arguments": "{\"command\":\"ls\"}" },
                {
                    "type": "function_call_output",
                    "call_id": "c1",
                    "output": "Error: a.rs\n\n(This tool gave a picture too, which this model cannot see.)",
                },
                { "role": "user", "content": [{ "type": "input_text", "text": "Also b." }] },
            ])
        );
        // No effort, no reasoning asked; nor the most it writes, when neither its catalog nor its room says it.
        assert!(body.get("reasoning").is_none() && body.get("include").is_none() && body.get("max_output_tokens").is_none());
        // A model that reads pictures is shown them, after the outputs; the tools barred are said so; the room left.
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema: json!({ "type": "object" }) }];
        let seeing = Endpoint { images: true, tools_barred: true, limit: Some(12_000), effort: Some("low".into()), ..at };
        let body = responses_body(&seeing, "S", &tools, &messages);
        let shown = &body["input"][5]["content"];
        assert_eq!(shown[0]["text"], "The picture that the tool use c1 gave:");
        assert_eq!(shown[1], json!({ "type": "input_image", "image_url": "data:image/png;base64,AAAA" }));
        assert_eq!(shown[2]["text"], "Also b.");
        assert_eq!((body["tool_choice"].as_str(), body["max_output_tokens"].as_u64()), (Some("none"), Some(12_000)));
        assert_eq!(body["reasoning"], json!({ "effort": "low" }));
    }

    #[tokio::test]
    async fn a_responses_answer_cut_short_failed_or_too_long_is_told_as_such() {
        let failed = vec![
            json!({ "type": "response.created", "response": { "id": "resp_2" } }),
            json!({ "type": "response.failed", "response": { "id": "resp_2", "status": "failed", "error": {
                "code": "context_length_exceeded",
                "message": "Your input exceeds the context window of this model.",
            } } }),
        ];
        let limited = vec![json!({ "type": "error", "code": "rate_limit_exceeded", "message": "Rate limit reached." })];
        let wrong =
            vec![json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "Unknown parameter." } })];
        let unfinished = responses_events("Half", &[], None)[..7].to_vec();
        let answers = vec![
            Ok(responses_events("A long", &[], Some("max_output_tokens"))),
            Ok(failed),
            Ok(limited),
            Ok(wrong),
            Ok(unfinished),
            Ok(responses_events("", &[], Some("content_filter"))),
        ];
        let (url, _) = fake_model(answers).await;
        let at = endpoint(&url, Api::Responses);
        let cut = ask_once(&at).await.unwrap();
        assert!(cut.truncated && cut.message.text() == "A long");
        assert!(matches!(ask_once(&at).await, Err(Failure::Overflow(_))));
        assert!(matches!(ask_once(&at).await, Err(Failure::Passing { .. })));
        assert!(matches!(ask_once(&at).await, Err(Failure::Final { .. })));
        assert!(matches!(ask_once(&at).await, Err(Failure::Passing { .. })), "a stream that never ended");
        let Err(Failure::Final { why, .. }) = ask_once(&at).await else { panic!() };
        assert!(why.contains("declined"), "{why}");
        // An answer given whole reads as its stream would.
        let mut reader = Reader::Responses(ResponsesStream::default());
        let whole = json!({
            "id": "resp_9",
            "status": "completed",
            "usage": { "input_tokens": 9, "output_tokens": 2 },
            "output": [
                { "type": "message", "content": [{ "type": "output_text", "text": "Hi." }] },
                { "type": "function_call", "call_id": "t1", "name": "Read", "arguments": "{\"file_path\":\"/a\"}" },
            ],
        });
        reader.whole(&whole).unwrap();
        let answer = reader.finish().unwrap();
        assert_eq!((answer.id.as_str(), answer.message.text(), answer.usage.input), ("resp_9", "Hi.".to_owned(), 9));
        assert_eq!(answer.message.tool_uses(), [("t1", "Read", &json!({ "file_path": "/a" }))]);
    }

    #[tokio::test]
    async fn a_gemini_answer_streams_in_with_its_thoughts_and_its_seals() {
        let chunks = gemini_chunks(
            "I look.",
            &[("fc_1", "Read", json!({ "file_path": "/workspace/a.rs" })), ("fc_2", "Glob", json!({ "pattern": "*" }))],
            "STOP",
        );
        let (url, seen) = fake_model(vec![Ok(chunks)]).await;
        let at = Endpoint {
            model: "gemini-4-neon".into(),
            effort: Some("high".into()),
            thinking: Some("level".into()),
            output: Some(65_536),
            ..endpoint(&url, Api::Gemini)
        };
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "additionalProperties": false,
            "properties": { "file_path": { "type": "string", "description": "The file." } },
            "required": ["file_path"],
        });
        let tools = [
            ToolSpec { name: "Read".into(), description: "Reads.".into(), schema },
            ToolSpec {
                name: "Now".into(),
                description: "Says when.".into(),
                schema: json!({ "type": "object", "properties": {} }),
            },
        ];
        let answer = ask(&client(), &at, "Be good.", &tools, &[Message::user("Look.")]).await.unwrap();
        assert_eq!(
            answer.message.content,
            [
                Block::Thinking { text: "Let me see.".into(), signature: None, seal: None },
                Block::Text { text: "I look.".into(), seal: None },
                Block::ToolUse {
                    id: "fc_1".into(),
                    name: "Read".into(),
                    input: json!({ "file_path": "/workspace/a.rs" }),
                    seal: Some(Seal { api: Api::Gemini, model: "gemini-4-neon".into(), data: "sig-gemini==".into() }),
                    named_by: Some("gemini-4-neon".into()),
                },
                Block::ToolUse {
                    id: "fc_2".into(),
                    name: "Glob".into(),
                    input: json!({ "pattern": "*" }),
                    seal: None,
                    named_by: Some("gemini-4-neon".into()),
                },
            ]
        );
        assert_eq!(answer.usage, Usage { input: 200, cache_read: 1000, cache_write: 0, output: 30 });
        assert_eq!((answer.id.as_str(), answer.truncated), ("gem_1", false));
        let (headers, asked) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["x-goog-api-key"], "polybius-token");
        assert!(headers.get("authorization").is_none());
        assert_eq!(headers["x-asked"], "/v1/models/gemini-4-neon:streamGenerateContent?alt=sse");
        assert_eq!(asked["systemInstruction"], json!({ "parts": [{ "text": "Be good." }] }));
        assert_eq!(asked["contents"], json!([{ "role": "user", "parts": [{ "text": "Look." }] }]));
        assert_eq!(
            asked["generationConfig"],
            json!({ "maxOutputTokens": 65_536, "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "high" } })
        );
        // The tools' schemas as Gemini takes them: what it does not know left out; one with no parameters, none.
        assert_eq!(
            asked["tools"],
            json!([{ "functionDeclarations": [
                { "name": "Read", "description": "Reads.", "parameters": { "type": "object", "required": ["file_path"],
                    "properties": { "file_path": { "type": "string", "description": "The file." } } } },
                { "name": "Now", "description": "Says when." },
            ] }])
        );
        assert!(asked.get("model").is_none() && asked.get("toolConfig").is_none());
    }

    #[test]
    fn a_conversation_in_gemini_contents() {
        let at = Endpoint {
            model: "gemini-4-neon".into(),
            thinking: Some("level".into()),
            images: true,
            ..endpoint("http://x/v1", Api::Gemini)
        };
        let picture = Image { media_type: "image/png".into(), data: "AAAA".into() };
        let sealed = |api: Api, model: &str, data: &str| Some(Seal { api, model: model.into(), data: data.into() });
        let neon = |data: &str| sealed(Api::Gemini, "gemini-4-neon", data);
        let messages = [
            Message::user("Look."),
            Message {
                role: Role::Assistant,
                content: vec![
                    // (Its own thought and seals given back; another API's or another Gemini's thoughts and seals are
                    // not.)
                    Block::Thinking { text: "Hm.".into(), signature: None, seal: neon("t") },
                    Block::Thinking { text: "Ok.".into(), signature: Some("s".into()), seal: None },
                    Block::Thinking { text: "So.".into(), signature: None, seal: sealed(Api::Responses, "gemini-4-neon", "e") },
                    Block::Thinking {
                        text: "Flash's.".into(),
                        signature: None,
                        seal: sealed(Api::Gemini, "gemini-3.5-flash", "f"),
                    },
                    Block::Text { text: "I list.".into(), seal: None },
                    // (Its own call, by the id it named.)
                    Block::ToolUse {
                        id: "c1".into(),
                        name: "Bash".into(),
                        input: json!({ "command": "ls" }),
                        seal: neon("u"),
                        named_by: Some("gemini-4-neon".into()),
                    },
                    // (Calls it did not see made: another API's, another Gemini's, by no id, told so for a model
                    // that thinks to go on.)
                    Block::tool_use("toolu_2", "Read", json!({ "file_path": "/a" })),
                    Block::ToolUse {
                        id: "fc_3".into(),
                        name: "Glob".into(),
                        input: json!({}),
                        seal: sealed(Api::Gemini, "gemini-3.5-flash", "v"),
                        named_by: Some("gemini-3.5-flash".into()),
                    },
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    Block::ToolResult { id: "c1".into(), text: "a.rs".into(), is_error: false, images: vec![picture] },
                    Block::ToolResult { id: "toolu_2".into(), text: "gone".into(), is_error: true, images: Vec::new() },
                    Block::ToolResult { id: "fc_3".into(), text: "b.rs".into(), is_error: false, images: Vec::new() },
                ],
            },
            Message::user("Also b."),
        ];
        let body = gemini_body(&at, "S", &[], &messages);
        assert_eq!(
            body["contents"],
            json!([
                { "role": "user", "parts": [{ "text": "Look." }] },
                { "role": "model", "parts": [
                    { "text": "Hm.", "thought": true, "thoughtSignature": "t" },
                    { "text": "I list." },
                    { "functionCall": { "id": "c1", "name": "Bash", "args": { "command": "ls" } }, "thoughtSignature": "u" },
                    { "functionCall": { "name": "Read", "args": { "file_path": "/a" } }, "thoughtSignature": UNSEALED_CALL },
                    { "functionCall": { "name": "Glob", "args": {} }, "thoughtSignature": UNSEALED_CALL },
                ] },
                { "role": "user", "parts": [
                    { "functionResponse": { "id": "c1", "name": "Bash", "response": { "name": "Bash", "content": "a.rs" } } },
                    { "functionResponse": { "name": "Read", "response": { "name": "Read", "content": "Error: gone" } } },
                    { "functionResponse": { "name": "Glob", "response": { "name": "Glob", "content": "b.rs" } } },
                    { "text": "The picture that the tool use c1 gave:" },
                    { "inlineData": { "mimeType": "image/png", "data": "AAAA" } },
                    { "text": "Also b." },
                ] },
            ])
        );
        // No thinking asked, no effort, no most known: no configuration; a model that does not think is told nothing
        // of a call it did not see made.
        let plain = Endpoint { thinking: None, ..at.clone() };
        let body = gemini_body(&plain, "S", &[], &messages);
        assert!(body.get("generationConfig").is_none());
        assert!(body["contents"][1]["parts"][3].get("thoughtSignature").is_none());
        // Asked to think not (a summary), a model of levels thinks at the one its effort names, its thoughts not shown.
        let levels = Endpoint { efforts: vec!["low".into(), "high".into()], ..at.clone() };
        let summary = super::super::compact::summarising(&levels, 9000);
        let body = gemini_body(&summary, "S", &[], &messages);
        assert_eq!(
            body["generationConfig"],
            json!({ "maxOutputTokens": 9000, "thinkingConfig": { "includeThoughts": false, "thinkingLevel": "low" } })
        );
        // A model of thinking budgets: its budget from its effort; the tools barred are said so.
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema: json!({ "type": "object" }) }];
        let budget = Endpoint {
            thinking: Some("budget".into()),
            effort: Some("medium".into()),
            tools_barred: true,
            limit: Some(9000),
            ..at
        };
        let body = gemini_body(&budget, "S", &tools, &[Message::user("Hi.")]);
        assert_eq!(
            body["generationConfig"],
            json!({ "maxOutputTokens": 9000, "thinkingConfig": { "includeThoughts": true, "thinkingBudget": 8192 } })
        );
        assert_eq!(body["toolConfig"], json!({ "functionCallingConfig": { "mode": "NONE" } }));
    }

    #[tokio::test]
    async fn a_gemini_answer_cut_short_failed_refused_or_too_long_is_told_as_such() {
        let too_long = "The input token count (1200000) exceeds the maximum number of tokens allowed (1048576).";
        let overflowed = vec![json!({ "error": { "code": 400, "message": too_long, "status": "INVALID_ARGUMENT" } })];
        let exhausted = json!({ "code": 429, "message": "Resource has been exhausted.", "status": "RESOURCE_EXHAUSTED" });
        let exhausted = vec![json!({ "error": exhausted })];
        let unfinished = gemini_chunks("Half", &[], "STOP")[..3].to_vec();
        let blocked = vec![json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } })];
        let answers = vec![
            Ok(gemini_chunks("A long", &[], "MAX_TOKENS")),
            Ok(overflowed),
            Ok(exhausted),
            Ok(unfinished),
            Ok(gemini_chunks("", &[], "SAFETY")),
            Ok(blocked),
            Ok(gemini_chunks("", &[("", "Read", json!({}))], "MALFORMED_FUNCTION_CALL")),
            Ok(gemini_chunks("", &[("", "Read", json!({}))], "UNEXPECTED_TOOL_CALL")),
            Ok(gemini_chunks("Hal", &[], "OTHER")),
            Ok(gemini_chunks("Hal", &[], "TOO_MANY_TOOL_CALLS")),
            Err(503),
        ];
        let (url, _) = fake_model(answers).await;
        let at = endpoint(&url, Api::Gemini);
        let cut = ask_once(&at).await.unwrap();
        assert!(cut.truncated && cut.message.text() == "A long");
        let Err(Failure::Overflow(why)) = ask_once(&at).await else { panic!() };
        assert_eq!(stated_window(&why), Some(1_048_576));
        assert!(matches!(ask_once(&at).await, Err(Failure::Passing { .. })));
        assert!(matches!(ask_once(&at).await, Err(Failure::Passing { .. })), "a stream that never finished");
        for _ in 0..2 {
            let Err(Failure::Final { why, .. }) = ask_once(&at).await else { panic!() };
            assert!(why.contains("declined"), "{why}");
        }
        assert!(matches!(ask_once(&at).await, Err(Failure::Slip(_))), "a tool call written ill: asked again once");
        let Err(Failure::Final { why, .. }) = ask_once(&at).await else { panic!() };
        assert!(why.contains("UNEXPECTED_TOOL_CALL"), "a tool called where none may be: for good ({why})");
        // Any other end is a failure, by its name, for good.
        for reason in ["OTHER", "TOO_MANY_TOOL_CALLS"] {
            let Err(Failure::Final { why, status: None }) = ask_once(&at).await else { panic!() };
            assert!(why.contains(reason), "{why}");
        }
        assert!(matches!(ask_once(&at).await, Err(Failure::Passing { .. })));
        // A seal alone, as a stream ends, goes on the part before it; a call without an id is given one (its own, not
        // Gemini's), one with an id keeps Gemini's; text after a sealed part begins a block of its own; an answer
        // given whole (a list of its chunks) reads as its stream would.
        let mut reader = Reader::Gemini(GeminiStream { model: "gemini-4-neon".into(), ..GeminiStream::default() });
        let chunk = |parts: Value| json!({ "candidates": [{ "content": { "parts": parts } }] });
        let mut last = chunk(json!([{ "text": "", "thoughtSignature": "end" }]));
        last["candidates"][0]["finishReason"] = json!("STOP");
        last["usageMetadata"] = json!({ "promptTokenCount": 9 });
        let whole = json!([
            chunk(json!([{ "text": "Hi" }])),
            chunk(json!([{ "text": " there.", "thoughtSignature": "said" }, { "text": " And" }])),
            chunk(json!([{ "text": " more." }, { "functionCall": { "name": "Read", "args": { "file_path": "/a" } } }])),
            chunk(json!([{ "functionCall": { "id": "fc_9", "name": "Glob", "args": {} } }])),
            last,
        ]);
        reader.whole(&whole).unwrap();
        let answer = reader.finish().unwrap();
        let neon = |data: &str| Some(Seal { api: Api::Gemini, model: "gemini-4-neon".into(), data: data.into() });
        let content = &answer.message.content;
        assert_eq!(content[0], Block::Text { text: "Hi there.".into(), seal: neon("said") });
        assert_eq!(content[1], Block::Text { text: " And more.".into(), seal: None });
        let Block::ToolUse { id, seal: None, named_by: None, .. } = &content[2] else { panic!("{:?}", content[2]) };
        assert!(id.starts_with("call_"), "{id}");
        let Block::ToolUse { id, seal, named_by, .. } = &content[3] else { panic!() };
        assert_eq!((id.as_str(), seal, named_by.as_deref()), ("fc_9", &neon("end"), Some("gemini-4-neon")));
        assert_eq!(answer.usage.input, 9);
    }

    #[test]
    fn a_tools_schema_is_brought_to_what_gemini_takes() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "file": { "type": ["integer", "string"], "description": "Its id or its name." },
                "since": { "type": ["string", "null"], "default": "now", "format": "date-time" },
                "address": { "type": "string", "format": "uri", "pattern": "^https://" },
                "kind": { "const": "plain" },
                "either": { "oneOf": [{ "type": "string" }, { "type": "null" }] },
                "loose": { "type": "object", "properties": {}, "additionalProperties": true },
                "both": { "allOf": [
                    { "type": "object", "properties": { "a": { "type": "string" } } },
                    { "properties": { "b": { "type": "number" } }, "required": ["b"] },
                ] },
                "list": {
                    "type": "array",
                    "items": { "type": "object", "properties": { "n": { "type": "integer", "minimum": 1 } }, "examples": [] },
                },
            },
            "required": ["file"],
        });
        assert_eq!(
            gemini_schema(&schema, true).unwrap(),
            json!({
                "type": "object",
                "required": ["file"],
                "properties": {
                    "file": { "anyOf": [{ "type": "integer" }, { "type": "string" }], "description": "Its id or its name." },
                    "since": { "type": "string", "format": "date-time", "nullable": true },
                    "address": { "type": "string", "pattern": "^https://" },
                    "kind": { "enum": ["plain"] },
                    "either": { "type": "string", "nullable": true },
                    "loose": { "type": "object" },
                    "both": {
                        "type": "object",
                        "properties": { "a": { "type": "string" }, "b": { "type": "number" } },
                        "required": ["b"],
                    },
                    "list": {
                        "type": "array",
                        "items": { "type": "object", "properties": { "n": { "type": "integer", "minimum": 1 } } },
                    },
                },
            })
        );
        assert_eq!(gemini_schema(&json!({ "type": "object", "properties": {} }), true), None);
        assert_eq!(gemini_schema(&json!({ "type": "object" }), true), None);
    }

    #[test]
    fn a_seal_its_api_cannot_check_is_let_go() {
        let mut messages = vec![Message {
            role: Role::Assistant,
            content: vec![
                Block::Thinking {
                    text: "Hm.".into(),
                    signature: None,
                    seal: Some(Seal { api: Api::Responses, model: "gpt-5.5".into(), data: "e".into() }),
                },
                Block::ToolUse {
                    id: "c1".into(),
                    name: "Read".into(),
                    input: json!({}),
                    seal: Some(Seal { api: Api::Gemini, model: "gemini-4-neon".into(), data: "g".into() }),
                    named_by: Some("gemini-4-neon".into()),
                },
            ],
        }];
        assert!(mend(&mut messages, "API Error: 400 The encrypted content for item rs_1 could not be verified."));
        let is_sealed = |b: &Block| matches!(b, Block::Thinking { seal: Some(_), .. } | Block::ToolUse { seal: Some(_), .. });
        assert!(!messages[0].content.iter().any(is_sealed));
        assert!(!mend(&mut messages, "API Error: 400 Corrupted thought signature."), "nothing left to let go");
        // A call's id written anew is no longer the one its model named.
        assert!(mend(&mut messages, "API Error: 400 tool_use.id: String should match pattern '^[a-zA-Z0-9_-]+$'"));
        let Block::ToolUse { id, named_by, .. } = &messages[0].content[1] else { panic!() };
        assert!(id.len() == 9 && named_by.is_none(), "{id} {named_by:?}");
        // A seal kept before seals named their model is read, and given back to none.
        let kept = json!({ "type": "thinking", "text": "Hm.", "seal": { "api": "responses", "data": "e" } });
        let kept: Block = serde_json::from_value(kept).unwrap();
        let Block::Thinking { seal, .. } = &kept else { panic!() };
        assert_eq!(seal.as_ref().map(|s| s.model.as_str()), Some(""));
        assert_eq!(Seal::of(seal.as_ref(), Api::Responses, "gpt-5.5"), None);
        assert_eq!(Seal::of(seal.as_ref(), Api::Responses, ""), None);
    }

    async fn ask_once(at: &Endpoint) -> Result<Answer, Failure> {
        ask(&client(), at, "S", &[], &[Message::user("x")]).await
    }
}
