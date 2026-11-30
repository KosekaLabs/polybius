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
//! A request that fails for a reason that passes (429, 5xx, Anthropic's `overloaded_error`, the connection, a stream
//! cut short) is tried again after a while that grows (or the time `retry-after` says), up to `ATTEMPTS`; any other
//! failure ends the turn with the provider's own words (so a context that no longer fits reads as such, see
//! `rollover::overflowed`).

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
    /// The token was refused: asked again of the server, then tried again once.
    Token(String),
    Final(String),
}

/// How many times a request is tried, at most, while it fails for a reason that passes.
pub const ATTEMPTS: u32 = 8;

/// How long to wait before the attempt after `attempt` (counting from 1): 2, 4, 8… seconds, a minute at most, or what
/// the provider said.
pub fn backoff(attempt: u32, said: Option<Duration>) -> Duration {
    let grown = Duration::from_secs(2u64.saturating_pow(attempt.min(6))).min(Duration::from_secs(60));
    said.map_or(grown, |said| said.min(Duration::from_secs(300)))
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
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let text = response.text().await.unwrap_or_default();
        let why = format!("API Error: {status} {}", error_words(&text));
        return Err(match status.as_u16() {
            401 => Failure::Token(why),
            408 | 409 | 429 | 500..=599 => Failure::Passing { why, after },
            _ => Failure::Final(why),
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
                if !thought.is_empty() {
                    said["reasoning_content"] = Value::String(thought.join("\n\n"));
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
    }
    if let Some(effort) = &endpoint.effort {
        body["reasoning_effort"] = Value::String(effort.clone());
    }
    if let Some(output) = endpoint.output {
        body["max_tokens"] = json!(output.min(OPENAI_OUTPUT));
    }
    body
}

/// The most a model of OpenAI's API is asked to write in one answer, when it may write more.
const OPENAI_OUTPUT: u64 = 64_000;

fn openai_image(image: &Image) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", image.media_type, image.data) } })
}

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
        if event["error"].is_object() {
            let why = event["error"]["message"].as_str().unwrap_or("the model failed").to_owned();
            return Err(Failure::Passing { why: format!("API Error: {why}"), after: None });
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
            let index = call["index"].as_u64().map_or(self.calls.len(), |i| usize::try_from(i).unwrap_or(0));
            while self.calls.len() <= index {
                self.calls.push(Default::default());
            }
            let held = &mut self.calls[index];
            if let Some(id) = call["id"].as_str() {
                held.0.push_str(id);
            }
            if let Some(name) = call["function"]["name"].as_str() {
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
    let mut body = json!({
        "model": endpoint.model,
        "max_tokens": endpoint.output.map_or(ANTHROPIC_OUTPUT, |o| o.min(ANTHROPIC_OUTPUT)),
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
            "error" => {
                let error = &event["error"];
                let why = format!("API Error: {}", error["message"].as_str().unwrap_or("the model failed"));
                return Err(match error["type"].as_str() {
                    Some("overloaded_error" | "api_error" | "rate_limit_error") => Failure::Passing { why, after: None },
                    _ => Failure::Final(why),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Answer, Failure> {
        let Some(stop) = self.stop else {
            return Err(Failure::Passing { why: "the model's answer ended before it was whole".into(), after: None });
        };
        if stop == "refusal" {
            return Err(Failure::Final("API Error: the model declined to answer this request (refusal)".into()));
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
        let at = endpoint("http://x/v1", Api::OpenAi);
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
        let Err(Failure::Final(why)) = asked().await else { panic!() };
        assert_eq!(why, "API Error: 400 Bad Request failed with 400");
        assert!(matches!(asked().await, Err(Failure::Token(_))));
        assert!(matches!(asked().await, Err(Failure::Passing { .. })));
        // Nothing there: for a while.
        let gone = Endpoint { url: "http://127.0.0.1:9/v1".into(), ..at.clone() };
        assert!(matches!(ask(&client(), &gone, "S", &[], &[]).await, Err(Failure::Passing { .. })));
        assert_eq!(backoff(1, None), Duration::from_secs(2));
        assert_eq!(backoff(9, None), Duration::from_secs(60));
        assert_eq!(backoff(1, Some(Duration::from_secs(7))), Duration::from_secs(7));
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

    async fn ask_once(at: &Endpoint) -> Result<Answer, Failure> {
        ask(&client(), at, "S", &[], &[Message::user("x")]).await
    }
}
