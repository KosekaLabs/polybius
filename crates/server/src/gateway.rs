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
    // Only the agent's models, named at the top of the request (in Gemini's path).
    if parts.method == Method::POST {
        let asked = serde_json::from_slice::<Value>(&body).ok();
        let model = match grant.style {
            Style::Gemini => gemini_call(rest).map(|(model, _)| model),
            _ => asked.as_ref().and_then(|asked| asked["model"].as_str()),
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
                let events = if gemini {
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":1200}}\n\n\
                     data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\".\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1200,\"cachedContentTokenCount\":1000,\"candidatesTokenCount\":20,\"thoughtsTokenCount\":10}}\n\n"
                } else {
                    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi.\"}\n\n\
                     event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":900,\"input_tokens_details\":{\"cached_tokens\":800},\"output_tokens\":40}}}\n\n"
                };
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
        let gemini =
            issue(&state.accounts, agent, 4, Style::Gemini, &url, key("goog-real-0000a1b2"), vec!["gemini-4-neon".into()]).unwrap();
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
        assert_eq!(seen.lock().unwrap().len(), 2);
        // Each counted from its own API's usage.
        let used = counted(&state.accounts, 2).await;
        assert_eq!(used, vec![(agent, 4, 1, 1200, 30), (agent, 5, 1, 900, 40)]);
        drop((gemini, responses));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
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
        usage.feed(br#"[{"usageMetadata":{"promptTokenCount":12}},{"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":3,"thoughtsTokenCount":4}}]"#);
        usage.finish();
        assert_eq!((usage.input, usage.output), (12, 7));
    }
}
