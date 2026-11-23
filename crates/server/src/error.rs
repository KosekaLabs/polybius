//! The errors the API answers with. Each becomes an HTTP status and a sentence for the person (`Problem`); anything
//! unexpected is logged with its whole chain and answered as `Internal`, so nothing of the server's insides leaks out.
//!
//! A refusal's sentence is Polybius's words (`polybius_protocol::words`): a literal (`"…".into()`) is its own key, and
//! one holding values is written `words("{path} does not exist.").with("path", path)`, so that the person's page says
//! it in their language. A sentence made otherwise (`format!`) is shown as it is, in English.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mabe::Error;
use polybius_protocol::{Problem, words::Words};

#[derive(Error)]
pub enum ApiError {
    #[error("Sign in to continue.")]
    Unauthorized,

    #[error("{0}")]
    Forbidden(Words),

    #[error("{0}")]
    NotFound(Words),

    #[error("{0}")]
    BadRequest(Words),

    #[error("{0}")]
    Conflict(Words),

    #[error("Something went wrong on the server. Try again in a moment.")]
    Internal,
}

/// What every handler returns.
pub type ApiResult<T> = std::result::Result<T, ApiError>;

impl ApiError {
    fn status(&self) -> StatusCode {
        match self {
            ApiError::Unauthorized => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden(_) => StatusCode::FORBIDDEN,
            ApiError::NotFound(_) => StatusCode::NOT_FOUND,
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Conflict(_) => StatusCode::CONFLICT,
            ApiError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Its sentence, as the person reads it.
    pub fn words(self) -> Words {
        self.said().1
    }

    /// Its code and its sentence.
    fn said(self) -> (&'static str, Words) {
        match self {
            ApiError::Unauthorized => ("unauthorized", Words::from("Sign in to continue.")),
            ApiError::Forbidden(words) => ("forbidden", words),
            ApiError::NotFound(words) => ("not_found", words),
            ApiError::BadRequest(words) => ("bad_request", words),
            ApiError::Conflict(words) => ("conflict", words),
            ApiError::Internal => ("internal", Words::from("Something went wrong on the server. Try again in a moment.")),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let (code, words) = self.said();
        (status, Json(Problem::new(code, words))).into_response()
    }
}

/// A database failure while answering: logged, answered as `Internal`. (Start-up failures go through Mabe instead.)
impl From<turso::Error> for ApiError {
    fn from(error: turso::Error) -> Self {
        tracing::error!("Database error: {error}");
        ApiError::Internal
    }
}

/// Runs a change to its end even if the client goes away: axum drops a handler's future when the connection closes,
/// which would otherwise leave half a change behind (or an open transaction on the shared database connection).
pub async fn to_completion<T: Send + 'static>(
    work: impl std::future::Future<Output = ApiResult<T>> + Send + 'static,
) -> ApiResult<T> {
    tokio::spawn(work).await.map_err(|e| {
        tracing::error!("A change stopped before its end: {e}");
        ApiError::Internal
    })?
}

#[cfg(test)]
mod tests {
    use polybius_protocol::words::words;

    use super::*;

    async fn answered(error: ApiError) -> (StatusCode, Problem) {
        let response = error.into_response();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn a_refusal_says_its_kind_its_english_and_its_words() {
        // A sentence with values: its English, and its words for the person's language.
        let (status, problem) = answered(ApiError::NotFound(words("{path} does not exist.").with("path", "a.md"))).await;
        assert_eq!(
            (status, problem.code.as_str(), problem.error.as_str()),
            (StatusCode::NOT_FOUND, "not_found", "a.md does not exist.")
        );
        assert_eq!(problem.words.map(|w| w.key).as_deref(), Some("{path} does not exist."));
        // A sentence without: its English is its key.
        let (_, problem) = answered(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into())).await;
        assert_eq!(
            (problem.code.as_str(), problem.error.as_str(), problem.words),
            ("forbidden", "This invite is not valid: it was used, or it expired.", None)
        );
        let (status, problem) = answered(ApiError::Internal).await;
        assert_eq!((status, problem.code.as_str()), (StatusCode::INTERNAL_SERVER_ERROR, "internal"));
    }
}
