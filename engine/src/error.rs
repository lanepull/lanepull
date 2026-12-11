use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Download not found: {0}")]
    NotFound(String),

    #[error("Invalid request: {0}")]
    InvalidRequest(String),

    #[error("Invalid URL: {0}")]
    InvalidUrl(String),

    #[error("Invalid state transition: {0}")]
    InvalidState(String),

    #[error("Network error: {0}")]
    Network(String),

    #[error("HTTP error {status}: {message}")]
    HttpStatus { status: u16, message: String },

    #[error("File changed on server (ETag/Last-Modified mismatch). Restart required.")]
    RemoteFileChanged,

    #[error("Checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("Cancelled")]
    Cancelled,

    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<reqwest::Error> for EngineError {
    fn from(err: reqwest::Error) -> Self {
        EngineError::Network(err.to_string())
    }
}

impl From<url::ParseError> for EngineError {
    fn from(err: url::ParseError) -> Self {
        EngineError::InvalidUrl(err.to_string())
    }
}

impl IntoResponse for EngineError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            EngineError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            EngineError::InvalidRequest(_) | EngineError::InvalidUrl(_) => {
                (StatusCode::BAD_REQUEST, "BAD_REQUEST")
            }
            EngineError::InvalidState(_) => (StatusCode::CONFLICT, "INVALID_STATE"),
            EngineError::HttpStatus { status, .. } => (
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY),
                "UPSTREAM_HTTP_ERROR",
            ),
            EngineError::RemoteFileChanged => (StatusCode::CONFLICT, "REMOTE_FILE_CHANGED"),
            EngineError::ChecksumMismatch { .. } => {
                (StatusCode::UNPROCESSABLE_ENTITY, "CHECKSUM_MISMATCH")
            }
            EngineError::Network(_) => (StatusCode::BAD_GATEWAY, "NETWORK_ERROR"),
            EngineError::Cancelled => (StatusCode::REQUEST_TIMEOUT, "CANCELLED"),
            EngineError::Io(_) | EngineError::Database(_) | EngineError::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR")
            }
        };

        let body = Json(json!({
            "error": {
                "code": code,
                "message": self.to_string(),
            }
        }));
        (status, body).into_response()
    }
}

pub type EngineResult<T> = Result<T, EngineError>;
