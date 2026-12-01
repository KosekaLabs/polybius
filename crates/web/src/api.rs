//! Calls to the server's HTTP API (`/api/...`, same origin; `trunk serve` forwards them during development). Every call
//! answers the decoded value, or the sentence the server gave as its error.

use gloo_net::http::{Request, RequestBuilder, Response};
use polybius_protocol::Problem;
use serde::{Serialize, de::DeserializeOwned};

use crate::i18n::{tr, trf};

/// What went wrong, ready to show the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    /// Whether no answer came (the connection lost, or too slow): what was sent may have arrived.
    pub fn unanswered(&self) -> bool {
        self.status == 0
    }

    fn offline() -> Self {
        Self { status: 0, message: tr("The server cannot be reached. Check the connection and try again.").into() }
    }
}

async fn read<T: DeserializeOwned>(response: Response) -> ApiResult<T> {
    if response.ok() {
        // An empty answer (204) decodes as `()` through `null`.
        let text = response.text().await.map_err(|_| ApiError::offline())?;
        let text = if text.is_empty() { "null" } else { text.as_str() };
        return serde_json::from_str(text).map_err(|_| ApiError {
            status: response.status(),
            message: tr("The server answered something this version of the app does not understand. Reload it.").into(),
        });
    }
    let message = match response.json::<Problem>().await {
        Ok(problem) => problem_said(&problem),
        Err(_) => trf("The server answered with an error ({status}).", &[("status", &response.status())]),
    };
    if response.status() == 401
        && let Some(then) = SIGNED_OUT.with(|s| s.borrow().clone())
    {
        then();
    }
    Err(ApiError { status: response.status(), message })
}

/// What the server refused, in the language shown: by its words when its sentence holds values, else found by its
/// English (as it came, when it is not one of Polybius's sentences).
pub fn problem_said(problem: &Problem) -> String {
    match &problem.words {
        Some(words) => crate::i18n::said(words),
        None => crate::i18n::server(&problem.error),
    }
}

/// The header every change carries: only Polybius's own page sends it (no form, or a PDF's, can), and the server takes
/// no change without it.
pub const FROM_POLYBIUS: (&str, &str) = ("x-polybius", "1");

thread_local! {
    /// The workspace this page shows (its slug), once known: from the address (`?w=<slug>`), else the one this device
    /// showed last, else the one the server answers first. Every call to the API goes to it.
    static WORKSPACE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// What to do when the server answers that no one is signed in (see `when_signed_out`).
    static SIGNED_OUT: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

/// Calls `then` whenever the server answers a call that no one is signed in (the session ended: signed out on another
/// device, expired, or taken by another server on the same host). Every answer passes here, so no action fails without
/// a word, whatever the code that made it does with its error.
pub fn when_signed_out(then: impl Fn() + 'static) {
    SIGNED_OUT.with(|s| *s.borrow_mut() = Some(std::rc::Rc::new(then)));
}

/// Where this device keeps the workspace it showed last.
const LAST_WORKSPACE: &str = "polybius-workspace";

/// The workspace this page shows, if known.
pub fn workspace() -> Option<String> {
    WORKSPACE.with(|w| w.borrow().clone())
}

/// Shows `slug` from now on: the API's calls go to it, the address names it (`?w=<slug>`) and this device remembers
/// it.
pub fn set_workspace(slug: &str) {
    WORKSPACE.with(|w| *w.borrow_mut() = Some(slug.to_owned()));
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(LAST_WORKSPACE, slug);
    }
    name_in_address(slug);
}

/// The address with `?w=<slug>` in it (the rest kept), so a reload or a shared link opens the same workspace.
fn name_in_address(slug: &str) {
    let Some(window) = web_sys::window() else { return };
    let Ok(href) = window.location().href() else { return };
    let Ok(url) = web_sys::Url::new(&href) else { return };
    if url.search_params().get("w").as_deref() == Some(slug) {
        return;
    }
    url.search_params().set("w", slug);
    if let Ok(history) = window.history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url.href()));
    }
}

/// Reads the workspace the page is to show when it starts: the address's `?w=`, else the one this device showed last.
pub fn start_workspace() {
    let Some(window) = web_sys::window() else { return };
    let named = window
        .location()
        .search()
        .ok()
        .and_then(|search| web_sys::UrlSearchParams::new_with_str(&search).ok())
        .and_then(|params| params.get("w"))
        .filter(|slug| valid_slug(slug));
    let remembered = || {
        window.local_storage().ok().flatten().and_then(|s| s.get_item(LAST_WORKSPACE).ok().flatten()).filter(|s| valid_slug(s))
    };
    if let Some(slug) = named.or_else(remembered) {
        WORKSPACE.with(|w| *w.borrow_mut() = Some(slug));
    }
}

/// Forgets the workspace this device showed (one the person is not, or no longer, in), and opens Polybius without it.
pub fn forget_workspace() {
    WORKSPACE.with(|w| *w.borrow_mut() = None);
    let Some(window) = web_sys::window() else { return };
    if let Some(storage) = window.local_storage().ok().flatten() {
        let _ = storage.remove_item(LAST_WORKSPACE);
    }
    // (In place of this page, never after it: a phone's edge swipe has no page to go back to.)
    let _ = window.location().replace("/");
}

/// Asks the API with no workspace named (signing in: the person's own first one answers), and this device forgets
/// the one it showed (another person's, maybe).
pub fn unset_workspace() {
    WORKSPACE.with(|w| *w.borrow_mut() = None);
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.remove_item(LAST_WORKSPACE);
    }
}

/// Opens another workspace: the page loads again, showing it.
pub fn open_workspace(slug: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(LAST_WORKSPACE, slug);
    }
    if let Some(window) = web_sys::window() {
        // (In place of this page, never after it: a phone's edge swipe has no page to go back to.)
        let _ = window.location().replace(&format!("/?w={}", crate::markdown::encode(slug)));
    }
}

/// Whether a workspace's slug could be one (what the server makes them of), before any is sent.
fn valid_slug(slug: &str) -> bool {
    (2..=32).contains(&slug.len()) && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A path of the API (`/api/...`) as this page asks it: in the workspace it shows (`/api/w/<slug>/...`), once known.
/// Anything else is left as it is.
pub fn ws_path(path: &str) -> String {
    match (path.strip_prefix("/api/"), workspace()) {
        (Some(rest), Some(slug)) if !rest.starts_with("w/") => format!("/api/w/{slug}/{rest}"),
        _ => path.to_owned(),
    }
}

async fn send<T: DeserializeOwned>(request: RequestBuilder, body: Option<&impl Serialize>) -> ApiResult<T> {
    // (The path was put in the workspace by the functions below.)
    let request = request.header(FROM_POLYBIUS.0, FROM_POLYBIUS.1);
    // The device it comes from (what a message is sent from, see `SentFrom`).
    let request = match crate::live::device_key() {
        Some(key) => request.header(polybius_protocol::DEVICE_HEADER, &key),
        None => request,
    };
    let request = match body {
        Some(body) => request.json(body).map_err(|_| ApiError::offline())?,
        None => request.build().map_err(|_| ApiError::offline())?,
    };
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}

const NO_BODY: Option<&()> = None;

pub async fn get<T: DeserializeOwned>(path: &str) -> ApiResult<T> {
    send(Request::get(&ws_path(path)), NO_BODY).await
}

/// A file's bytes (a repository's file, say), or the sentence the server gave.
pub async fn get_bytes(path: &str) -> ApiResult<Vec<u8>> {
    let response = Request::get(&ws_path(path)).send().await.map_err(|_| ApiError::offline())?;
    if !response.ok() {
        return read::<()>(response).await.map(|()| Vec::new());
    }
    response.binary().await.map_err(|_| ApiError::offline())
}

pub async fn post<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::post(&ws_path(path)), Some(body)).await
}

/// POST that gives up after `ms` milliseconds without a whole answer (as the connection being lost), with a sending
/// key (`SEND_KEY_HEADER`): sent again with the same key, the server posts nothing new and answers what it posted.
pub async fn post_keyed_within<T: DeserializeOwned>(path: &str, body: &impl Serialize, ms: u32, key: &str) -> ApiResult<T> {
    let controller = web_sys::AbortController::new().map_err(|_| ApiError::offline())?;
    let request = Request::post(&ws_path(path))
        .abort_signal(Some(&controller.signal()))
        .header(polybius_protocol::SEND_KEY_HEADER, key);
    let _deadline = gloo_timers::callback::Timeout::new(ms, move || controller.abort());
    send(request, Some(body)).await
}

pub async fn patch<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::patch(&ws_path(path)), Some(body)).await
}

pub async fn delete<T: DeserializeOwned>(path: &str) -> ApiResult<T> {
    send(Request::delete(&ws_path(path)), NO_BODY).await
}

/// DELETE with a body (what to forget).
pub async fn delete_with<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::delete(&ws_path(path)), Some(body)).await
}

/// Uploads a file (a `Blob` or a `File`) to send with a message.
pub async fn upload(
    blob: &web_sys::Blob,
    name: &str,
    voice_ms: Option<i64>,
    live: Option<&str>,
) -> ApiResult<polybius_protocol::Attachment> {
    let mut path = format!("/api/uploads?name={}", crate::markdown::encode(name));
    if let Some(ms) = voice_ms {
        path.push_str(&format!("&kind=voice&duration_ms={ms}"));
    }
    // (The recording's pieces went to the server as it was made: their transcript is under way.)
    if let Some(key) = live {
        path.push_str(&format!("&live={}", crate::markdown::encode(key)));
    }
    let mime = blob.type_();
    let request = Request::post(&ws_path(&path))
        .header(FROM_POLYBIUS.0, FROM_POLYBIUS.1)
        .header("content-type", if mime.is_empty() { "application/octet-stream" } else { &mime })
        .body(wasm_bindgen::JsValue::from(blob.clone()))
        .map_err(|_| ApiError::offline())?;
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}

/// Adds a file to a conversation's project folder.
pub async fn upload_to_folder(channel_id: i64, path: &str, blob: &web_sys::Blob) -> ApiResult<()> {
    let url = format!("/api/channels/{channel_id}/raw?path={}", crate::markdown::encode(path));
    let request = Request::post(&ws_path(&url))
        .header(FROM_POLYBIUS.0, FROM_POLYBIUS.1)
        .header("content-type", "application/octet-stream")
        .body(wasm_bindgen::JsValue::from(blob.clone()))
        .map_err(|_| ApiError::offline())?;
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}

/// PUT, for notes.
pub async fn put<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::put(&ws_path(path)), Some(body)).await
}

/// Sends raw bytes (a picture) with `method`, and decodes the answer.
pub async fn send_blob<T: DeserializeOwned>(method: &str, path: &str, blob: &web_sys::Blob) -> ApiResult<T> {
    let mime = blob.type_();
    let path = ws_path(path);
    let builder = match method {
        "PUT" => Request::put(&path),
        _ => Request::post(&path),
    };
    let request = builder
        .header(FROM_POLYBIUS.0, FROM_POLYBIUS.1)
        .header("content-type", if mime.is_empty() { "application/octet-stream" } else { &mime })
        .body(wasm_bindgen::JsValue::from(blob.clone()))
        .map_err(|_| ApiError::offline())?;
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}
