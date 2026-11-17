//! The errors the API answers with. Each becomes an HTTP status and a sentence for the person (`Problem`); anything
//! unexpected is logged with its whole chain and answered as `Internal`, so nothing of the server's insides leaks out.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mabe::Error;
use polybius_protocol::Problem;

#[derive(Error)]
pub enum ApiError {
    #[error("Sign in to continue.")]
    Unauthorized,

    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    BadRequest(String),

    #[error("{0}")]
    Conflict(String),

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
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = match self {
            ApiError::Unauthorized => "unauthorized",
            ApiError::Forbidden(_) => "forbidden",
            ApiError::NotFound(_) => "not_found",
            ApiError::BadRequest(_) => "bad_request",
            ApiError::Conflict(_) => "conflict",
            ApiError::Internal => "internal",
        };
        (self.status(), Json(Problem::new(code, self.to_string().into()))).into_response()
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
