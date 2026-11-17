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
    // Said in the language shown: by its words when it holds values, else found by its English (as it came, when it
    // is not one of Polybius's sentences).
    let message = match response.json::<Problem>().await {
        Ok(Problem { words: Some(words), .. }) => crate::i18n::said(&words),
        Ok(problem) => crate::i18n::server(&problem.error),
        Err(_) => trf("The server answered with an error ({status}).", &[("status", &response.status())]),
    };
    Err(ApiError { status: response.status(), message })
}

/// The header every change carries: only Polybius's own page sends it (no form, or a PDF's, can), and the server takes
/// no change without it.
pub const FROM_POLYBIUS: (&str, &str) = ("x-polybius", "1");

async fn send<T: DeserializeOwned>(request: RequestBuilder, body: Option<&impl Serialize>) -> ApiResult<T> {
    let request = request.header(FROM_POLYBIUS.0, FROM_POLYBIUS.1);
    let request = match body {
        Some(body) => request.json(body).map_err(|_| ApiError::offline())?,
        None => request.build().map_err(|_| ApiError::offline())?,
    };
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}

const NO_BODY: Option<&()> = None;

pub async fn get<T: DeserializeOwned>(path: &str) -> ApiResult<T> {
    send(Request::get(path), NO_BODY).await
}

/// A file's bytes (a repository's file, say), or the sentence the server gave.
pub async fn get_bytes(path: &str) -> ApiResult<Vec<u8>> {
    let response = Request::get(path).send().await.map_err(|_| ApiError::offline())?;
    if !response.ok() {
        return read::<()>(response).await.map(|()| Vec::new());
    }
    response.binary().await.map_err(|_| ApiError::offline())
}

pub async fn post<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::post(path), Some(body)).await
}

pub async fn patch<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::patch(path), Some(body)).await
}

pub async fn delete<T: DeserializeOwned>(path: &str) -> ApiResult<T> {
    send(Request::delete(path), NO_BODY).await
}

/// DELETE with a body (what to forget).
pub async fn delete_with<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::delete(path), Some(body)).await
}

/// Uploads a file (a `Blob` or a `File`) to send with a message.
pub async fn upload(blob: &web_sys::Blob, name: &str, voice_ms: Option<i64>) -> ApiResult<polybius_protocol::Attachment> {
    let mut path = format!("/api/uploads?name={}", crate::markdown::encode(name));
    if let Some(ms) = voice_ms {
        path.push_str(&format!("&kind=voice&duration_ms={ms}"));
    }
    let mime = blob.type_();
    let request = Request::post(&path)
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
    let request = Request::post(&url)
        .header(FROM_POLYBIUS.0, FROM_POLYBIUS.1)
        .header("content-type", "application/octet-stream")
        .body(wasm_bindgen::JsValue::from(blob.clone()))
        .map_err(|_| ApiError::offline())?;
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}

/// PUT, for notes.
pub async fn put<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> ApiResult<T> {
    send(Request::put(path), Some(body)).await
}

/// Sends raw bytes (a picture) with `method`, and decodes the answer.
pub async fn send_blob<T: DeserializeOwned>(method: &str, path: &str, blob: &web_sys::Blob) -> ApiResult<T> {
    let mime = blob.type_();
    let builder = match method {
        "PUT" => Request::put(path),
        _ => Request::post(path),
    };
    let request = builder
        .header(FROM_POLYBIUS.0, FROM_POLYBIUS.1)
        .header("content-type", if mime.is_empty() { "application/octet-stream" } else { &mime })
        .body(wasm_bindgen::JsValue::from(blob.clone()))
        .map_err(|_| ApiError::offline())?;
    let response = request.send().await.map_err(|_| ApiError::offline())?;
    read(response).await
}
