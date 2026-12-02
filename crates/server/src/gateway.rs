//! The key gateway: how an agent's harness reaches a model provider without its key ever entering the agent's
//! container. The server listens on the loopback (`127.0.0.1`, the port `POLYBIUS_GATEWAY_PORT` names, else one the
//! system gives), which the containers reach because they share the server's network (`work::contained`). Polybius's
//! own harness asks its model there (`http://127.0.0.1:<port>/v1`, see `harness::native`) with a token in place of a
//! key.
//!
//! - **A token per session:** each session of a harness gets a random token (`issue`), valid only while its `Pass`
//!   lives (the session's workspace tools hold it: it goes when the session ends), only for that agent and that
//!   provider (at the address of the model's API), and only for the agent's models (a request naming another model, or
//!   none, is refused: by its body's `model`, or, in Gemini's API, which names it in the path, by its path's).
//!   The agent can read its token; it is worth nothing once the session ends, and never was a key.
//! - **Only a model's requests:** by its API (`allowed`), OpenAI's chat completions' `POST /chat/completions` and
//!   `GET /models`, Anthropic's `POST /messages`, `POST /messages/count_tokens` and `GET /models`, OpenAI's Responses'
//!   `POST /responses`, Gemini's `POST /models/{model}:streamGenerateContent` (with `alt=sse`, its only query) and
//!   `POST /models/{model}:generateContent`; the path read as it is written (`path_of`: no `..`, no character written in
//!   `%` form, no doubled slash; a `:` only in Gemini's form), so no other endpoint of the provider is reached with its
//!   key.
//! - **Only what a model's request holds:** its body a JSON object of its API's own fields alone (`FIELDS`: those
//!   Polybius's harness sends, and standard ones that change only how the model writes), so nothing is kept at the
//!   provider's or read from what it keeps (Responses' `store` only false, no `previous_response_id`, `conversation`,
//!   `prompt` or `background`; no Gemini `cachedContent`); its tools functions alone, which the harness runs, never one
//!   the provider runs itself (a search, files, code, a computer, an MCP server: `hosted`); and its content held in it
//!   alone, never named elsewhere (`elsewhere`): no file the provider keeps, named by its id or its address there, and
//!   nothing it would fetch from an address, a picture or a file given only as a `data:` URL, as inline base64 or as
//!   text. What is refused never reaches the provider.
//! - **The key added:** a request with a token the gateway knows (as `Authorization: Bearer`, Anthropic's `x-api-key`
//!   or Gemini's `x-goog-api-key`) goes to the provider's address, the token replaced by the provider's key in its
//!   API's way (see `providers::authorization`); the path after the gateway's `/v1` follows the provider's address
//!   (which holds its API's version). Only what a model's request needs is passed on: its body, and the headers that
//!   say what it is.
//! - **Streaming:** the answer comes back as it comes, chunk by chunk (server-sent events included).
//! - **Counted:** the tokens each answer reports (Anthropic's `usage.input_tokens` with its cache's, and
//!   `output_tokens`; OpenAI's chat completions' `usage.prompt_tokens` and `completion_tokens`; its Responses'
//!   `response.usage.input_tokens` and `output_tokens`; Gemini's `usageMetadata.promptTokenCount`, and
//!   `candidatesTokenCount` with `thoughtsTokenCount`; in a stream, the largest each event reports) are added to what
//!   the agent used of the provider that day (see `providers::record`).

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use polybius_protocol::Id;
use serde_json::{Value, json};

use crate::{db::Db, providers::Style};

/// The most a request's body may hold.
const MAX_BODY: usize = 32 * 1024 * 1024;

/// How much of an answer that is no stream is kept to read its usage.
const MAX_KEPT: usize = 4 * 1024 * 1024;

/// The headers of a request passed on to the provider (besides the key, which the gateway adds).
const PASSED: [&str; 5] = ["content-type", "accept", "anthropic-version", "anthropic-beta", "openai-beta"];

/// The headers of an answer passed back.
const PASSED_BACK: [&str; 6] =
    ["content-type", "cache-control", "retry-after", "x-request-id", "request-id", "openai-processing-ms"];

/// What a token stands for: whose session, which provider (its address, its API, its key), and which models.
struct Grant {
    agent: Id,
    provider: Id,
    style: Style,
    url: String,
    key: Option<String>,
    models: Vec<String>,
    /// The installation's accounts, where what it used is counted.
    accounts: Db,
}

static GRANTS: LazyLock<Mutex<HashMap<String, Arc<Grant>>>> = LazyLock::new(Mutex::default);

fn grants() -> std::sync::MutexGuard<'static, HashMap<String, Arc<Grant>>> {
    GRANTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the gateway listens, once it does.
static ADDRESS: OnceLock<SocketAddr> = OnceLock::new();

/// Where the gateway listens (none before it does).
pub fn address() -> Option<SocketAddr> {
    ADDRESS.get().copied()
}

/// A session's token: valid while this lives.
pub struct Pass {
    token: String,
}

impl Pass {
    /// The token, as the harness gives it in place of a key.
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        grants().remove(&self.token);
    }
}

/// A token for a session of the agent `agent`, for the provider `provider` (its API's `style`, at `url`, its key opened:
/// `key`) and its `models` alone; what it uses is counted in `accounts`.
pub fn issue(
    accounts: &Db,
    agent: Id,
    provider: Id,
    style: Style,
    url: &str,
    key: Option<String>,
    models: Vec<String>,
) -> Result<Pass, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "no randomness from the system".to_owned())?;
    let token = format!("polybius-{}", URL_SAFE_NO_PAD.encode(bytes));
    let grant = Grant {
        agent,
        provider,
        style,
        url: url.trim_end_matches('/').to_owned(),
        key,
        models,
        accounts: accounts.clone(),
    };
    grants().insert(token.clone(), Arc::new(grant));
    Ok(Pass { token })
}

/// Starts the gateway on the loopback (the port `POLYBIUS_GATEWAY_PORT` names, else one the system gives).
pub async fn start() -> Result<SocketAddr, String> {
    if let Some(at) = address() {
        return Ok(at);
    }
    let port = std::env::var("POLYBIUS_GATEWAY_PORT").ok().and_then(|p| p.trim().parse::<u16>().ok()).unwrap_or(0);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("the gateway could not listen on 127.0.0.1:{port} ({e})"))?;
    let at = listener.local_addr().map_err(|e| e.to_string())?;
    let _ = ADDRESS.set(at);
    let client = client().map_err(|e| format!("the gateway could not be set up ({e})"))?;
    let app = Router::new().fallback(move |request: Request| forward(client.clone(), request));
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("The gateway stopped: {e}");
        }
    });
    tracing::info!("The model gateway listens on http://{at}");
    Ok(at)
}

/// The gateway's client to the providers: it follows no redirect, so a key reaches only its provider's address (see
/// `providers::client`). A redirect comes back to the harness as the provider's answer, its status and body, without
/// its `Location` (not among the headers passed back, `PASSED_BACK`): nothing follows it, and the harness reads it as
/// the provider's error. Nothing of it is counted (only an answer that succeeded is).
fn client() -> reqwest::Result<reqwest::Client> {
    crate::providers::client().connect_timeout(Duration::from_secs(15)).build()
}

/// An error, as every API's clients read one.
fn refused(status: StatusCode, message: &str) -> Response {
    let body = json!({ "type": "error", "error": { "type": "polybius_gateway", "message": message } });
    (status, axum::Json(body)).into_response()
}

/// The token a request carries, if any.
fn token_of(headers: &HeaderMap) -> Option<String> {
    let bearer = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let key = ["x-api-key", "x-goog-api-key"].iter().find_map(|name| headers.get(*name).and_then(|v| v.to_str().ok()));
    bearer.or(key).map(|t| t.trim().to_owned())
}

/// The path to follow the provider's address with, if the request may take it: the request's, as written (refused with
/// a `..`, a `.` alone, a character in `%` form, a backslash or a doubled slash), without the gateway's `/v1` (once or
/// more: a harness that adds its API's version itself may write it twice).
fn path_of(path: &str) -> Option<&str> {
    let plain = path.starts_with('/')
        && !path.contains("//")
        && !path.contains('%')
        && !path.contains('\\')
        && path.split('/').all(|part| part != ".." && part != ".");
    plain.then(|| rest_of(path))
}

/// Whether a request may go to the provider: the API's own endpoints for a model (see the module), and a `:` only in
/// Gemini's.
fn allowed(style: Style, method: &Method, rest: &str) -> bool {
    match style {
        Style::OpenAi => matches!((method, rest), (&Method::POST, "/chat/completions") | (&Method::GET, "/models")),
        Style::Anthropic => matches!(
            (method, rest),
            (&Method::POST, "/messages") | (&Method::POST, "/messages/count_tokens") | (&Method::GET, "/models")
        ),
        Style::Responses => matches!((method, rest), (&Method::POST, "/responses")),
        Style::Gemini => method == Method::POST && gemini_call(rest).is_some(),
    }
}

/// The model a Gemini request names in its path, and whether it asks for a stream: `/models/{model}:generateContent`
/// or `:streamGenerateContent`, the model one segment with no `:` (none for any other path).
fn gemini_call(rest: &str) -> Option<(&str, bool)> {
    let (model, call) = rest.strip_prefix("/models/")?.split_once(':')?;
    let stream = match call {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => return None,
    };
    (!model.is_empty() && !model.contains(['/', ':'])).then_some((model, stream))
}

/// The path without the gateway's `/v1` (see `path_of`).
fn rest_of(path: &str) -> &str {
    let mut rest = path;
    while let Some(after) = rest.strip_prefix("/v1") {
        if !(after.is_empty() || after.starts_with('/')) {
            break;
        }
        rest = after;
    }
    rest
}

/// The top-level fields a model's request may hold, by its API: those Polybius's harness sends (see
/// `harness::native::model`), and standard ones that change only how the model writes (sampling, stop words, the
/// answer's format, a cache's key); none that keeps anything at the provider's, reads what it keeps, or has it fetch or
/// run anything.
const FIELDS: [(Style, &[&str]); 4] = [
    (
        Style::OpenAi,
        &[
            "model",
            "messages",
            "stream",
            "stream_options",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "reasoning_effort",
            "max_tokens",
            "max_completion_tokens",
            "temperature",
            "top_p",
            "stop",
            "seed",
            "presence_penalty",
            "frequency_penalty",
            "response_format",
            "logprobs",
            "top_logprobs",
            "user",
        ],
    ),
    (
        Style::Anthropic,
        &[
            "model",
            "messages",
            "system",
            "max_tokens",
            "stream",
            "tools",
            "tool_choice",
            "thinking",
            "output_config",
            "cache_control",
            "metadata",
            "temperature",
            "top_p",
            "top_k",
            "stop_sequences",
        ],
    ),
    (
        Style::Responses,
        &[
            "model",
            "input",
            "instructions",
            "stream",
            "store",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "reasoning",
            "include",
            "max_output_tokens",
            "temperature",
            "top_p",
            "text",
            "truncation",
            "user",
            "safety_identifier",
            "prompt_cache_key",
        ],
    ),
    (Style::Gemini, &["contents", "systemInstruction", "tools", "toolConfig", "generationConfig", "safetySettings"]),
];

/// What a request of OpenAI's Responses may ask to be given back besides the answer: its reasoning sealed (as the
/// harness asks, nothing being kept at the provider's), and the likelihoods of what it wrote.
const INCLUDED: [&str; 2] = ["reasoning.encrypted_content", "message.output_text.logprobs"];

/// Why a model's request may not go to its provider with the body `asked` (none: it may): see the module.
fn refusal(style: Style, asked: &Value) -> Option<String> {
    let Some(fields) = asked.as_object() else {
        return Some("The request's body is not a JSON object.".to_owned());
    };
    let own = FIELDS.iter().find(|(api, _)| *api == style).map_or(&[][..], |(_, own)| own);
    if let Some(field) = fields.keys().find(|field| !own.contains(&field.as_str())) {
        return Some(format!(
            "The gateway passes no `{field}`: only what a model's request needs, nothing kept, fetched or run at the \
             provider's."
        ));
    }
    if style == Style::Responses && asked.get("store").is_some_and(|store| store != false) {
        return Some("Nothing is kept at the provider's: `store` is false, or not said.".to_owned());
    }
    if list(&asked["tools"]).iter().any(|tool| hosted(style, tool)) {
        return Some(
            "Only functions go through the gateway as tools, which the harness runs: none the provider runs itself."
                .to_owned(),
        );
    }
    if style == Style::Responses
        && let Some(other) = list(&asked["include"]).iter().find(|i| !i.as_str().is_some_and(|i| INCLUDED.contains(&i)))
    {
        return Some(format!("The gateway passes no `include` of {other}."));
    }
    // (The parts a request's content is made of, where a file the provider keeps could be named.)
    let parts: Vec<&Value> = match style {
        Style::OpenAi => list(&asked["messages"]).iter().flat_map(|m| list(&m["content"])).collect(),
        Style::Anthropic => list(&asked["messages"])
            .iter()
            .flat_map(|m| list(&m["content"]))
            .flat_map(|block| std::iter::once(block).chain(list(&block["content"])))
            .collect(),
        Style::Responses => list(&asked["input"])
            .iter()
            .flat_map(|item| std::iter::once(item).chain(list(&item["content"])).chain(list(&item["output"])))
            .collect(),
        Style::Gemini => list(&asked["contents"])
            .iter()
            .chain(std::iter::once(&asked["systemInstruction"]))
            .flat_map(|content| list(&content["parts"]))
            .collect(),
    };
    let why = "Only what the request holds itself goes through the gateway: no file kept at the provider's, and nothing \
               it would fetch from an address (a picture or a file only as a `data:` URL, inline base64 or text).";
    parts.into_iter().any(elsewhere).then(|| why.to_owned())
}

/// The values of a list (none when it is not one).
fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Whether a request's tool is one its provider would run itself, not a function the harness runs: OpenAI's own
/// (`web_search`, `file_search`, `code_interpreter`, `mcp`, `computer_use_preview`…), Anthropic's (whose types name
/// their version, `web_search_20250305`…; a function has none, or `custom`), Gemini's (`googleSearch`,
/// `codeExecution`, `urlContext`…, beside its `functionDeclarations`).
fn hosted(style: Style, tool: &Value) -> bool {
    match style {
        Style::OpenAi | Style::Responses => tool["type"] != "function",
        Style::Anthropic => tool.get("type").is_some_and(|kind| kind != "custom"),
        Style::Gemini => !tool.as_object().is_some_and(|tool| tool.keys().all(|key| key == "functionDeclarations")),
    }
}

/// Whether a part of a request's content is not held in it, but named elsewhere:
///
/// - a file its provider keeps, by its id (OpenAI's `file_id`, a chat's `file.file_id`, Anthropic's source of the type
///   `file`), by its address there (Gemini's `fileData`), or as an item kept (Responses' `item_reference`,
///   Anthropic's `container_upload`);
/// - or what the provider would fetch from an address: a picture's `image_url` (a chat's `image_url.url`, Responses'
///   `input_image`) that is no `data:` URL, Responses' `input_file` without its `file_data` (by its `file_url`), an
///   Anthropic source that is no `base64`, `text` or `content` of its own (a `url`).
fn elsewhere(part: &Value) -> bool {
    let image_url = match &part["image_url"] {
        Value::Object(image) => image.get("url"),
        Value::Null => None,
        url => Some(url),
    };
    let source = part["source"].as_object().map(|source| source.get("type").and_then(Value::as_str).unwrap_or_default());
    part.get("file_id").is_some()
        || part["file"].get("file_id").is_some()
        || part["file"].get("file_url").is_some()
        || part["source"].get("file_id").is_some()
        || part.get("fileData").is_some()
        || part["type"] == "item_reference"
        || part["type"] == "container_upload"
        || image_url.is_some_and(|url| !data_url(url))
        || ((part["type"] == "image_url" || part["type"] == "input_image") && image_url.is_none())
        || part.get("file_url").is_some()
        || (part["type"] == "input_file" && part.get("file_data").is_none())
        || source.is_some_and(|kind| !matches!(kind, "base64" | "text" | "content"))
}

/// Whether a value is a `data:` URL (the scheme in any case), which holds what it names.
fn data_url(url: &Value) -> bool {
    url.as_str().and_then(|url| url.get(..5)).is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// One request through the gateway.
async fn forward(client: reqwest::Client, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Some(grant) = token_of(&parts.headers).and_then(|token| grants().get(&token).cloned()) else {
        return refused(StatusCode::UNAUTHORIZED, "This token is not valid (any more): it lives only as long as its session.");
    };
    // Only a model's requests, by the path as written.
    let Some(rest) = path_of(parts.uri.path()) else {
        return refused(StatusCode::BAD_REQUEST, "This path is not one the gateway takes.");
    };
    if !allowed(grant.style, &parts.method, rest) {
        return refused(StatusCode::NOT_FOUND, "Only a model's requests go through the gateway.");
    }
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large.");
    };
    // Only the agent's models, named at the top of the request (in Gemini's path), and only what a model's request
    // holds.
    if parts.method == Method::POST {
        let asked = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        let model = match grant.style {
            Style::Gemini => gemini_call(rest).map(|(model, _)| model),
            _ => asked["model"].as_str(),
        };
        match model {
            Some(model) if grant.models.iter().any(|m| m == model) => {}
            Some(model) => {
                return refused(
                    StatusCode::FORBIDDEN,
                    &format!("The model {model} is not the agent's: it may use {}.", grant.models.join(", ")),
                );
            }
            None => return refused(StatusCode::BAD_REQUEST, "The request names no model."),
        }
        if let Some(why) = refusal(grant.style, &asked) {
            return refused(StatusCode::BAD_REQUEST, &why);
        }
    }
    // (A query only for the list of models, of plain words, and Gemini's stream's `alt=sse`.)
    let query = match parts.uri.query() {
        Some(q) if parts.method == Method::GET && q.chars().all(|c| c.is_ascii_alphanumeric() || "=&_-".contains(c)) => {
            format!("?{q}")
        }
        Some("alt=sse") if grant.style == Style::Gemini && gemini_call(rest).is_some_and(|(_, stream)| stream) => {
            "?alt=sse".to_owned()
        }
        Some(_) => return refused(StatusCode::BAD_REQUEST, "This query is not one the gateway takes."),
        None => String::new(),
    };
    let mut upstream = client.request(parts.method.clone(), format!("{}{rest}{query}", grant.url));
    for name in PASSED {
        if let Some(value) = parts.headers.get(name) {
            upstream = upstream.header(name, value.clone());
        }
    }
    if grant.style == Style::Anthropic && !parts.headers.contains_key("anthropic-version") {
        upstream = upstream.header("anthropic-version", crate::providers::ANTHROPIC_VERSION);
    }
    if let Some(key) = &grant.key {
        for (name, value) in crate::providers::authorization(grant.style, key) {
            upstream = upstream.header(name, value);
        }
    }
    let answer = match upstream.body(body).send().await {
        Ok(answer) => answer,
        Err(e) => {
            let why = if e.is_connect() { "nothing answered at its address".to_owned() } else { e.without_url().to_string() };
            return refused(StatusCode::BAD_GATEWAY, &format!("The provider could not be reached: {why}."));
        }
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    for name in PASSED_BACK {
        if let Some(value) = answer.headers().get(name).and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok()) {
            headers.insert(name, value);
        }
    }
    let stream = headers.get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/event-stream"));
    let counted = status.is_success();
    let state = (answer, Usage::new(stream), Some(grant), counted);
    let chunks = futures_util::stream::unfold(state, |(mut answer, mut usage, mut grant, counted)| async move {
        match answer.chunk().await {
            Ok(Some(chunk)) => {
                usage.feed(&chunk);
                Some((Ok::<Bytes, std::io::Error>(chunk), (answer, usage, grant, counted)))
            }
            end => {
                // Its end (or a break in it): what it reported is counted, once.
                if let Some(grant) = grant.take().filter(|_| counted) {
                    usage.finish();
                    let (input, output) = (usage.input, usage.output);
                    tokio::spawn(async move {
                        crate::providers::record(&grant.accounts, grant.agent, grant.provider, input, output).await
                    });
                }
                match end {
                    Err(e) => Some((Err(std::io::Error::other(e)), (answer, usage, None, counted))),
                    _ => None,
                }
            }
        }
    });
    let mut response = Response::new(Body::from_stream(chunks));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// The tokens an answer reports, read as it passes.
struct Usage {
    stream: bool,
    line: Vec<u8>,
    kept: Vec<u8>,
    input: u64,
    output: u64,
}

impl Usage {
    fn new(stream: bool) -> Usage {
        Usage { stream, line: Vec::new(), kept: Vec::new(), input: 0, output: 0 }
    }

    fn feed(&mut self, chunk: &[u8]) {
        if !self.stream {
            if self.kept.len() + chunk.len() <= MAX_KEPT {
                self.kept.extend_from_slice(chunk);
            }
            return;
        }
        for &byte in chunk {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                if let Some(data) = line.strip_prefix(b"data:")
                    && let Ok(event) = serde_json::from_slice::<Value>(data.trim_ascii())
                {
                    self.read(&event);
                }
            } else if self.line.len() < MAX_KEPT {
                self.line.push(byte);
            }
        }
    }

    fn finish(&mut self) {
        if !self.stream
            && let Ok(answer) = serde_json::from_slice::<Value>(&self.kept)
        {
            // (Gemini's stream asked without `alt=sse` comes as one list of its chunks.)
            match answer.as_array() {
                Some(chunks) => chunks.iter().for_each(|chunk| self.read(chunk)),
                None => self.read(&answer),
            }
        }
    }

    /// What one answer or event reports (Anthropic's stream reports its input in `message_start`'s message, OpenAI's
    /// Responses' in its `response`'s, Gemini's in each chunk's `usageMetadata`).
    fn read(&mut self, event: &Value) {
        for usage in [&event["usage"], &event["message"]["usage"], &event["response"]["usage"], &event["usageMetadata"]] {
            let n = |key: &str| usage[key].as_u64().unwrap_or(0);
            let input = n("input_tokens")
                + n("cache_read_input_tokens")
                + n("cache_creation_input_tokens")
                + n("prompt_tokens")
                + n("promptTokenCount");
            let output = n("output_tokens") + n("completion_tokens") + n("candidatesTokenCount") + n("thoughtsTokenCount");
            self.input = self.input.max(input);
            self.output = self.output.max(output);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::{Json, routing::post};

    use super::*;

    /// A stand-in for a provider on the loopback: `/v1/chat/completions` answers in a stream of three events if the
    /// real key came (and no token), else 401; what it was asked is kept.
    async fn fake_provider() -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let chat = move |headers: HeaderMap, Json(asked): Json<Value>| {
            let kept = kept.clone();
            async move {
                kept.lock().unwrap().push((headers.clone(), asked));
                if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer sk-real-0000a1b2") {
                    return (StatusCode::UNAUTHORIZED, "no").into_response();
                }
                let events = [
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":7}}\n\ndata: [DONE]\n\n",
                ];
                let chunks = futures_util::stream::iter(events.map(|e| Ok::<_, std::io::Error>(Bytes::from(e))));
                let mut response = Response::new(Body::from_stream(chunks));
                response.headers_mut().insert("content-type", HeaderValue::from_static("text/event-stream"));
                response
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/v1/chat/completions", post(chat))).await });
        (format!("http://{at}/v1"), seen)
    }

    /// The gateway, for every test: on a runtime of its own, which outlives each test's (the gateway is the process's,
    /// started once).
    pub(crate) fn started() -> SocketAddr {
        static AT: OnceLock<SocketAddr> = OnceLock::new();
        *AT.get_or_init(|| {
            let (sent, at) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async move {
                    sent.send(start().await.unwrap()).unwrap();
                    std::future::pending::<()>().await
                });
            });
            at.recv().unwrap()
        })
    }

    #[tokio::test]
    async fn the_key_never_follows_a_redirect() {
        let (state, data, users) = crate::agent_tools::tests::workspace("gateway-redirect").await;
        let (url, reached) = crate::providers::tests::redirecting().await;
        let key = Some("sk-ant-secret-0000a1b2".to_owned());
        let pass = issue(&state.accounts, users[3].id, 3, Style::Anthropic, &url, key, vec!["claude-x".into()]).unwrap();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/v1/messages")
            .header("x-api-key", pass.token())
            .body(Body::from(r#"{"model":"claude-x","max_tokens":1,"messages":[]}"#))
            .unwrap();
        let answer = forward(client().unwrap(), request).await;
        assert_eq!(answer.status(), StatusCode::TEMPORARY_REDIRECT, "passed back as it came");
        assert!(!reached.load(std::sync::atomic::Ordering::SeqCst), "the key went nowhere else");
        drop(pass);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn only_a_models_requests_by_a_plain_path_go_through() {
        for path in ["/v1/../admin", "/v1/%2e%2e/x", "/v1//chat/completions", "/v1/./messages", "/v1/a\\b", "v1/models"] {
            assert_eq!(path_of(path), None, "{path}");
        }
        assert_eq!(path_of("/v1/chat/completions"), Some("/chat/completions"));
        assert!(allowed(Style::OpenAi, &Method::POST, "/chat/completions"));
        assert!(allowed(Style::OpenAi, &Method::GET, "/models"));
        assert!(!allowed(Style::OpenAi, &Method::POST, "/files"));
        assert!(!allowed(Style::OpenAi, &Method::GET, "/chat/completions"));
        assert!(!allowed(Style::OpenAi, &Method::POST, "/messages"));
        assert!(allowed(Style::Anthropic, &Method::POST, "/messages/count_tokens"));
        assert!(!allowed(Style::Anthropic, &Method::POST, "/messages/batches"));
        assert!(!allowed(Style::Anthropic, &Method::DELETE, "/models"));
        assert!(allowed(Style::Responses, &Method::POST, "/responses"));
        assert!(!allowed(Style::Responses, &Method::GET, "/responses"));
        assert!(!allowed(Style::Responses, &Method::POST, "/responses/resp_1/cancel"));
        assert!(!allowed(Style::Responses, &Method::POST, "/chat/completions"));
        assert!(allowed(Style::Gemini, &Method::POST, "/models/gemini-4-neon:streamGenerateContent"));
        assert!(allowed(Style::Gemini, &Method::POST, "/models/gemini-4-neon:generateContent"));
        assert!(!allowed(Style::Gemini, &Method::GET, "/models/gemini-4-neon:generateContent"));
        let refused = [
            "/models/gemini-4-neon:countTokens",
            "/models/:generateContent",
            "/models/a/b:generateContent",
            "/models/a:b:generateContent",
            "/files",
            "/models",
        ];
        for refused in refused {
            assert!(!allowed(Style::Gemini, &Method::POST, refused), "{refused}");
        }
        assert_eq!(gemini_call("/models/gemini-3.5-flash:streamGenerateContent"), Some(("gemini-3.5-flash", true)));
        assert_eq!(gemini_call("/models/gemini-3.5-flash:generateContent"), Some(("gemini-3.5-flash", false)));
        // (No `:` reaches another API's provider.)
        assert!(!allowed(Style::OpenAi, &Method::POST, "/chat/completions:x"));
    }

    #[test]
    fn the_gateways_version_is_left_out_of_the_path() {
        assert_eq!(rest_of("/v1/chat/completions"), "/chat/completions");
        assert_eq!(rest_of("/v1/v1/messages"), "/messages");
        assert_eq!(rest_of("/messages"), "/messages");
        assert_eq!(rest_of("/v1models"), "/v1models");
        assert_eq!(rest_of("/v1"), "");
    }

    #[tokio::test]
    async fn the_key_is_added_the_token_lives_with_its_session_and_streams_pass() {
        let (state, data, users) = crate::agent_tools::tests::workspace("gateway").await;
        let (url, seen) = fake_provider().await;
        let at = started();
        let provider = crate::providers::Stored {
            id: 3,
            kind: "openai-compatible".into(),
            url,
            sealed: None,
            hint: None,
        };
        let key = Some("sk-real-0000a1b2".to_owned());
        let pass = issue(&state.accounts, users[3].id, provider.id, Style::OpenAi, &provider.url, key, vec!["qwen3:8b".into()])
            .unwrap();
        let token = pass.token().to_owned();
        assert!(!token.contains("sk-real"));
        let client = reqwest::Client::new();
        let ask = |model: &str, token: &str| {
            client
                .post(format!("http://{at}/v1/chat/completions"))
                .bearer_auth(token)
                .json(&json!({ "model": model, "stream": true, "messages": [{ "role": "user", "content": "Hi" }] }))
                .send()
        };
        // Streamed back, chunk by chunk, as the provider sent it.
        let answer = ask("qwen3:8b", &token).await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()["content-type"], "text/event-stream");
        let text = answer.text().await.unwrap();
        assert!(text.contains("\"Hel\"") && text.contains("\"lo\"") && text.ends_with("data: [DONE]\n\n"), "{text}");
        // The provider got the key, never the token.
        let (headers, asked) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["authorization"], "Bearer sk-real-0000a1b2");
        assert!(!format!("{headers:?}").contains(&token));
        assert_eq!(asked["model"], "qwen3:8b");
        // Counted for the agent.
        let mut used = Vec::new();
        for _ in 0..50 {
            used = crate::providers::tests::used(&state.accounts).await;
            if !used.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(used, vec![(users[3].id, 3, 1, 42, 7)]);
        // Another model is refused, and nothing reaches the provider; so is a request naming none, or another endpoint.
        let other = ask("gpt-huge", &token).await.unwrap();
        assert_eq!(other.status(), 403);
        let unnamed = client.post(format!("http://{at}/v1/chat/completions")).bearer_auth(&token).json(&json!({})).send();
        assert_eq!(unnamed.await.unwrap().status(), 400);
        let files = client.post(format!("http://{at}/v1/files")).bearer_auth(&token).json(&json!({ "model": "qwen3:8b" }));
        assert_eq!(files.send().await.unwrap().status(), 404);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // A token it never gave, and the session's once it ended.
        assert_eq!(ask("qwen3:8b", "polybius-made-up").await.unwrap().status(), 401);
        drop(pass);
        let after = ask("qwen3:8b", &token).await.unwrap();
        assert_eq!(after.status(), 401);
        assert!(after.text().await.unwrap().contains("not valid"));
        assert_eq!(seen.lock().unwrap().len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A stand-in for a provider of OpenAI's Responses and Gemini's API on the loopback: each answers in a stream with
    /// its usage if the real key came in its API's way, else 401; what it was asked is kept (its path and query, its
    /// headers).
    async fn fake_responses_and_gemini() -> (String, Arc<Mutex<Vec<(String, HeaderMap)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let answer = move |uri: axum::http::Uri, headers: HeaderMap| {
            let kept = kept.clone();
            async move {
                let asked = uri.path_and_query().map(ToString::to_string).unwrap_or_default();
                kept.lock().unwrap().push((asked.clone(), headers.clone()));
                let gemini = asked.starts_with("/v1/models/");
                let (header, key) = if gemini {
                    ("x-goog-api-key", "goog-real-0000a1b2")
                } else {
                    ("authorization", "Bearer sk-real-0000a1b2")
                };
                if headers.get(header).and_then(|v| v.to_str().ok()) != Some(key) {
                    return (StatusCode::UNAUTHORIZED, "no").into_response();
                }
                let events: Vec<(&str, Value)> = if gemini {
                    let usage = json!({
                        "promptTokenCount": 1200,
                        "cachedContentTokenCount": 1000,
                        "candidatesTokenCount": 20,
                        "thoughtsTokenCount": 10,
                    });
                    let first = json!({ "content": { "parts": [{ "text": "Hi" }] } });
                    let last = json!({ "content": { "parts": [{ "text": "." }] }, "finishReason": "STOP" });
                    vec![
                        ("", json!({ "candidates": [first], "usageMetadata": { "promptTokenCount": 1200 } })),
                        ("", json!({ "candidates": [last], "usageMetadata": usage })),
                    ]
                } else {
                    let usage =
                        json!({ "input_tokens": 900, "input_tokens_details": { "cached_tokens": 800 }, "output_tokens": 40 });
                    vec![
                        ("response.output_text.delta", json!({ "type": "response.output_text.delta", "delta": "Hi." })),
                        ("response.completed", json!({ "type": "response.completed", "response": { "usage": usage } })),
                    ]
                };
                // (Server-sent events: Gemini's data alone, Responses' each with its name.)
                let events: String = events
                    .into_iter()
                    .map(|(name, data)| match name {
                        "" => format!("data: {data}\n\n"),
                        name => format!("event: {name}\ndata: {data}\n\n"),
                    })
                    .collect();
                ([("content-type", "text/event-stream")], events).into_response()
            }
        };
        let app = Router::new().route("/v1/responses", post(answer.clone())).route("/v1/models/{call}", post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{at}/v1"), seen)
    }

    /// The counts of what the agent used, once they are written (they are written after the answer has gone).
    async fn counted(accounts: &Db, rows: usize) -> Vec<(Id, Id, i64, i64, i64)> {
        let mut used = Vec::new();
        for _ in 0..50 {
            used = crate::providers::tests::used(accounts).await;
            if used.len() >= rows {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        used
    }

    #[tokio::test]
    async fn responses_and_gemini_requests_go_through_with_the_key_in_their_apis_way() {
        let (state, data, users) = crate::agent_tools::tests::workspace("gateway-apis").await;
        let (url, seen) = fake_responses_and_gemini().await;
        let at = started();
        let agent = users[3].id;
        let key = |key: &str| Some(key.to_owned());
        let neon = vec!["gemini-4-neon".into()];
        let gemini = issue(&state.accounts, agent, 4, Style::Gemini, &url, key("goog-real-0000a1b2"), neon).unwrap();
        let responses =
            issue(&state.accounts, agent, 5, Style::Responses, &url, key("sk-real-0000a1b2"), vec!["gpt-5.5".into()]).unwrap();
        let client = reqwest::Client::new();
        let body = json!({ "contents": [{ "role": "user", "parts": [{ "text": "Hi" }] }] });
        let ask_gemini = |path: &str| {
            client.post(format!("http://{at}/v1{path}")).header("x-goog-api-key", gemini.token()).json(&body).send()
        };
        // Gemini's stream, its model named in the path, its token as its key's header: the key put in its place.
        let answer = ask_gemini("/models/gemini-4-neon:streamGenerateContent?alt=sse").await.unwrap();
        assert_eq!(answer.status(), 200);
        assert!(answer.text().await.unwrap().contains("\"finishReason\":\"STOP\""));
        let (asked, headers) = seen.lock().unwrap()[0].clone();
        assert_eq!(asked, "/v1/models/gemini-4-neon:streamGenerateContent?alt=sse");
        assert_eq!(headers["x-goog-api-key"], "goog-real-0000a1b2");
        assert!(!format!("{headers:?}").contains(gemini.token()));
        // Another model in the path, another of its calls, another query, a path with its `:` elsewhere: refused,
        // nothing reaching the provider.
        assert_eq!(ask_gemini("/models/gemini-ultra:streamGenerateContent?alt=sse").await.unwrap().status(), 403);
        assert_eq!(ask_gemini("/models/gemini-4-neon:countTokens").await.unwrap().status(), 404);
        assert_eq!(ask_gemini("/models/gemini-4-neon:streamGenerateContent?alt=sse&key=x").await.unwrap().status(), 400);
        assert_eq!(ask_gemini("/models/gemini-4-neon:generateContent?alt=sse").await.unwrap().status(), 400);
        assert_eq!(ask_gemini("/models:x/gemini-4-neon:generateContent").await.unwrap().status(), 404);
        assert_eq!(ask_gemini("/chat/completions").await.unwrap().status(), 404);
        // A body of what Gemini keeps or runs itself: refused too.
        let searching = json!({ "contents": body["contents"], "tools": [{ "googleSearch": {} }] });
        let asked = client
            .post(format!("http://{at}/v1/models/gemini-4-neon:generateContent"))
            .header("x-goog-api-key", gemini.token());
        let refused = asked.json(&searching).send().await.unwrap();
        assert_eq!(refused.status(), 400);
        assert!(refused.text().await.unwrap().contains("Only functions"));
        assert_eq!(seen.lock().unwrap().len(), 1);
        // OpenAI's Responses: its one endpoint, the agent's model named in the body, the key as a bearer's.
        let ask_responses = |path: &str, model: &str| {
            client
                .post(format!("http://{at}/v1{path}"))
                .bearer_auth(responses.token())
                .json(&json!({ "model": model, "input": "Hi", "stream": true }))
                .send()
        };
        let answer = ask_responses("/responses", "gpt-5.5").await.unwrap();
        assert_eq!(answer.status(), 200);
        assert!(answer.text().await.unwrap().contains("response.completed"));
        let (asked, headers) = seen.lock().unwrap()[1].clone();
        assert_eq!((asked.as_str(), headers["authorization"].to_str().unwrap()), ("/v1/responses", "Bearer sk-real-0000a1b2"));
        assert_eq!(ask_responses("/responses", "gpt-6").await.unwrap().status(), 403);
        assert_eq!(ask_responses("/chat/completions", "gpt-5.5").await.unwrap().status(), 404);
        assert_eq!(ask_responses("/responses/resp_1", "gpt-5.5").await.unwrap().status(), 404);
        let kept = json!({ "model": "gpt-5.5", "input": "Hi", "previous_response_id": "resp_1" });
        let refused = client.post(format!("http://{at}/v1/responses")).bearer_auth(responses.token()).json(&kept).send().await;
        assert_eq!(refused.unwrap().status(), 400);
        assert_eq!(seen.lock().unwrap().len(), 2);
        // Each counted from its own API's usage.
        let used = counted(&state.accounts, 2).await;
        assert_eq!(used, vec![(agent, 4, 1, 1200, 30), (agent, 5, 1, 900, 40)]);
        drop((gemini, responses));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_harnesss_own_requests_pass_and_no_other_kind() {
        use crate::harness::native::{
            conversation::{Block, Image, Message, Role, Seal},
            model::{self, Api, Endpoint, ToolSpec},
        };
        // Every API's request as Polybius's harness writes it, with all it may hold: thinking given back sealed, tool
        // calls and their results with a picture, the tools (barred, as for a summary), an effort, the most to write.
        let picture = Image { media_type: "image/png".into(), data: "AAAA".into() };
        let conversation = |api: Api| {
            let seal = Some(Seal { api, model: "m".into(), data: "sealed".into() });
            vec![
                Message::user("Look."),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        Block::Thinking { text: "Hm.".into(), signature: Some("sig".into()), seal: seal.clone() },
                        Block::Text { text: "I look.".into(), seal: None },
                        Block::ToolUse {
                            id: "c1".into(),
                            name: "Read".into(),
                            input: json!({ "file_id": 7 }),
                            seal,
                            named_by: Some("m".into()),
                        },
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![Block::ToolResult {
                        id: "c1".into(),
                        text: "a".into(),
                        is_error: true,
                        images: vec![picture.clone()],
                    }],
                },
            ]
        };
        let schema = json!({ "type": "object", "properties": { "file_id": { "type": "string" } } });
        let tools = [ToolSpec { name: "Read".into(), description: "Reads.".into(), schema }];
        for (api, style, thinking) in [
            (Api::OpenAi, Style::OpenAi, None),
            (Api::Anthropic, Style::Anthropic, Some("adaptive")),
            (Api::Responses, Style::Responses, Some("summarized")),
            (Api::Gemini, Style::Gemini, Some("level")),
        ] {
            let at = Endpoint {
                api,
                model: "m".into(),
                effort: Some("high".into()),
                output: Some(64_000),
                images: true,
                thinking: thinking.map(str::to_owned),
                reasoning_field: (api == Api::OpenAi).then(|| "reasoning_content".into()),
                completion_tokens: true,
                tools_barred: true,
                ..Endpoint::default()
            };
            let messages = conversation(api);
            let body = match api {
                Api::OpenAi => model::openai_body(&at, "S", &tools, &messages),
                Api::Anthropic => model::anthropic_body(&at, "S", &tools, &messages),
                Api::Responses => model::responses_body(&at, "S", &tools, &messages),
                Api::Gemini => model::gemini_body(&at, "S", &tools, &messages),
            };
            assert_eq!(refusal(style, &body), None, "{api:?}: {body}");
            // (And as it asks for a summary written out.)
            let summarising = Endpoint { thinking: None, tools_barred: false, efforts: vec!["low".into()], ..at };
            let body = match api {
                Api::OpenAi => model::openai_body(&summarising, "S", &[], &messages),
                Api::Anthropic => model::anthropic_body(&summarising, "S", &[], &messages),
                Api::Responses => model::responses_body(&summarising, "S", &[], &messages),
                Api::Gemini => model::gemini_body(&summarising, "S", &[], &messages),
            };
            assert_eq!(refusal(style, &body), None, "{api:?}: {body}");
        }
        // What keeps anything at the provider's, or reads what it keeps.
        let responses = |more: Value| {
            let mut body = json!({ "model": "m", "input": "Hi", "stream": true, "store": false });
            body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            refusal(Style::Responses, &body)
        };
        assert_eq!(responses(json!({})), None);
        for kept in [
            json!({ "store": true }),
            json!({ "previous_response_id": "resp_1" }),
            json!({ "conversation": "conv_1" }),
            json!({ "prompt": { "id": "pmpt_1" } }),
            json!({ "background": true }),
            json!({ "include": ["file_search_call.results"] }),
            json!({ "input": [{ "type": "item_reference", "id": "msg_1" }] }),
            json!({ "input": [{ "role": "user", "content": [{ "type": "input_file", "file_id": "file-1" }] }] }),
            json!({ "input": [{ "role": "user", "content": [{ "type": "input_image", "file_id": "file-1" }] }] }),
        ] {
            assert!(responses(kept.clone()).is_some(), "{kept}");
        }
        let gemini = |more: Value| {
            let mut body = json!({ "contents": [{ "role": "user", "parts": [{ "text": "Hi" }] }] });
            body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            refusal(Style::Gemini, &body)
        };
        assert_eq!(gemini(json!({ "safetySettings": [] })), None);
        let kept_there = "https://generativelanguage.googleapis.com/v1beta/files/f";
        let file = json!({ "fileData": { "mimeType": "application/pdf", "fileUri": kept_there } });
        for kept in [
            json!({ "cachedContent": "cachedContents/c1" }),
            json!({ "model": "gemini-ultra" }),
            json!({ "contents": [{ "role": "user", "parts": [file.clone()] }] }),
            json!({ "systemInstruction": { "parts": [file] } }),
        ] {
            assert!(gemini(kept.clone()).is_some(), "{kept}");
        }
        // Tools the provider runs itself.
        let function = json!({ "type": "function", "function": { "name": "f", "parameters": {} } });
        let with_tools = |style: Style, tools: Value| {
            let mut body = match style {
                Style::Gemini => json!({ "contents": [] }),
                Style::Responses => json!({ "model": "m", "input": [] }),
                _ => json!({ "model": "m", "messages": [] }),
            };
            body["tools"] = tools;
            refusal(style, &body)
        };
        assert_eq!(with_tools(Style::OpenAi, json!([function])), None);
        let custom = json!({ "type": "custom", "name": "g", "input_schema": {} });
        assert_eq!(with_tools(Style::Anthropic, json!([{ "name": "f", "input_schema": {} }, custom])), None);
        assert_eq!(with_tools(Style::Responses, json!([{ "type": "function", "name": "f", "parameters": {} }])), None);
        assert_eq!(with_tools(Style::Gemini, json!([{ "functionDeclarations": [{ "name": "f" }] }])), None);
        let hosted = [
            (Style::Responses, json!([{ "type": "web_search" }])),
            (Style::Responses, json!([{ "type": "file_search", "vector_store_ids": ["vs_1"] }])),
            (Style::Responses, json!([{ "type": "code_interpreter", "container": { "type": "auto" } }])),
            (Style::Responses, json!([{ "type": "mcp", "server_label": "x", "server_url": "https://x" }])),
            (Style::Responses, json!([{ "type": "computer_use_preview" }])),
            (Style::OpenAi, json!([function, { "type": "web_search" }])),
            (Style::Anthropic, json!([{ "type": "web_search_20250305", "name": "web_search" }])),
            (Style::Anthropic, json!([{ "type": "code_execution_20250825", "name": "code_execution" }])),
            (Style::Gemini, json!([{ "googleSearch": {} }])),
            (Style::Gemini, json!([{ "codeExecution": {} }])),
            (Style::Gemini, json!([{ "urlContext": {} }])),
            (Style::Gemini, json!([{ "functionDeclarations": [], "googleSearch": {} }])),
        ];
        for (style, tools) in hosted {
            assert!(with_tools(style, tools.clone()).is_some(), "{style:?}: {tools}");
        }
        // Fields of no model's request, and files kept, in the other APIs; a body that is no object.
        let kept = json!({ "type": "file", "file": { "file_id": "file-1" } });
        let chat = json!({ "model": "m", "messages": [{ "role": "user", "content": [kept] }] });
        assert!(refusal(Style::OpenAi, &chat).is_some());
        assert!(refusal(Style::OpenAi, &json!({ "model": "m", "messages": [], "web_search_options": {} })).is_some());
        assert!(refusal(Style::OpenAi, &json!({ "model": "m", "messages": [], "store": true })).is_some());
        let document = json!({ "type": "document", "source": { "type": "file", "file_id": "file_1" } });
        let nested = json!({ "type": "tool_result", "tool_use_id": "t", "content": [document.clone()] });
        for block in [document, nested, json!({ "type": "container_upload", "file_id": "file_1" })] {
            let body = json!({ "model": "m", "max_tokens": 1, "messages": [{ "role": "user", "content": [block.clone()] }] });
            assert!(refusal(Style::Anthropic, &body).is_some(), "{block}");
        }
        // What the provider would fetch from an address, in every API; the same held in the request goes through.
        let (picture, pdf) = ("data:image/png;base64,AAAA", "data:application/pdf;base64,AAAA");
        let base64 = json!({ "type": "base64", "media_type": "image/png", "data": "AAAA" });
        let text = json!({ "type": "text", "media_type": "text/plain", "data": "Hi" });
        let said = json!({ "type": "text", "text": "Hi" });
        let inline = json!({ "mimeType": "image/png", "data": "AAAA" });
        let in_chat = |part: Value| json!({ "model": "m", "messages": [{ "role": "user", "content": [part] }] });
        let in_responses = |part: Value| {
            let output = json!({ "type": "function_call_output", "call_id": "c", "output": [part.clone()] });
            json!({ "model": "m", "input": [{ "role": "user", "content": [part] }, output] })
        };
        let in_anthropic = |block: Value| {
            let nested = json!({ "type": "tool_result", "tool_use_id": "t", "content": [block.clone()] });
            json!({ "model": "m", "max_tokens": 1, "messages": [{ "role": "user", "content": [block, nested] }] })
        };
        let held = [
            (Style::OpenAi, in_chat(json!({ "type": "image_url", "image_url": { "url": picture } }))),
            (Style::OpenAi, in_chat(json!({ "type": "image_url", "image_url": { "url": "DATA:image/png;base64,AAAA" } }))),
            (Style::OpenAi, in_chat(json!({ "type": "file", "file": { "filename": "a.pdf", "file_data": pdf } }))),
            (Style::OpenAi, in_chat(json!({ "type": "input_audio", "input_audio": { "data": "AAAA", "format": "wav" } }))),
            (Style::Responses, in_responses(json!({ "type": "input_image", "image_url": picture }))),
            (Style::Responses, in_responses(json!({ "type": "input_file", "filename": "a.pdf", "file_data": pdf }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "image", "source": base64 }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "document", "source": text }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "document", "source": { "type": "content", "content": [said] } }))),
            (Style::Gemini, json!({ "contents": [{ "role": "user", "parts": [{ "inlineData": inline }] }] })),
        ];
        for (style, body) in held {
            assert_eq!(refusal(style, &body), None, "{style:?}: {body}");
        }
        let address = "https://example.com/a.png";
        let fetched = [
            (Style::OpenAi, in_chat(json!({ "type": "image_url", "image_url": { "url": address } }))),
            (Style::OpenAi, in_chat(json!({ "type": "image_url", "image_url": address }))),
            (Style::OpenAi, in_chat(json!({ "type": "image_url", "image_url": {} }))),
            (Style::OpenAi, in_chat(json!({ "type": "file", "file": { "file_url": address } }))),
            (Style::Responses, in_responses(json!({ "type": "input_image", "image_url": address }))),
            (Style::Responses, in_responses(json!({ "type": "input_image", "detail": "auto" }))),
            (Style::Responses, in_responses(json!({ "type": "input_file", "file_url": address }))),
            (Style::Responses, in_responses(json!({ "type": "input_file", "filename": "a.pdf" }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "image", "source": { "type": "url", "url": address } }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "document", "source": { "type": "url", "url": address } }))),
            (Style::Anthropic, in_anthropic(json!({ "type": "image", "source": { "url": address } }))),
            (Style::Gemini, json!({ "contents": [{ "role": "user", "parts": [{ "fileData": { "fileUri": address } }] }] })),
        ];
        for (style, body) in fetched {
            assert!(refusal(style, &body).is_some_and(|why| why.contains("fetch")), "{style:?}: {body}");
        }
        assert!(refusal(Style::Anthropic, &json!({ "model": "m", "messages": [], "mcp_servers": [] })).is_some());
        assert!(refusal(Style::Anthropic, &json!({ "model": "m", "messages": [], "container": "c" })).is_some());
        assert!(refusal(Style::OpenAi, &json!(["model"])).is_some());
    }

    #[test]
    fn usage_is_read_from_every_api() {
        let mut usage = Usage::new(true);
        usage.feed(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":90,\"output_tokens\":1}}}\n\n");
        usage.feed(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tok");
        usage.feed(b"ens\":33}}\n\n");
        usage.finish();
        assert_eq!((usage.input, usage.output), (100, 33));
        let mut usage = Usage::new(false);
        usage.feed(br#"{"usage":{"prompt_tokens":5,"#);
        usage.feed(br#""completion_tokens":2}}"#);
        usage.finish();
        assert_eq!((usage.input, usage.output), (5, 2));
        // OpenAI's Responses, whole; Gemini's chunks given as one list (asked without `alt=sse`).
        let mut usage = Usage::new(false);
        usage.feed(br#"{"id":"resp_1","usage":{"input_tokens":70,"output_tokens":8}}"#);
        usage.finish();
        assert_eq!((usage.input, usage.output), (70, 8));
        let mut usage = Usage::new(false);
        let last = r#"{"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":3,"thoughtsTokenCount":4}}"#;
        usage.feed(format!(r#"[{{"usageMetadata":{{"promptTokenCount":12}}}},{last}]"#).as_bytes());
        usage.finish();
        assert_eq!((usage.input, usage.output), (12, 7));
    }
}
