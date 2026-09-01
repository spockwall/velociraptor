//! Unified error type for handlers + its `IntoResponse` impl.
//!
//! Each variant maps to a specific HTTP status:
//!   - `NotFound`   → 404
//!   - `Unavailable` → 503 (required upstream integration not configured)
//!   - `BadRequest` → 400 (client sent a malformed / unknown request)
//!   - `Decode`     → 500 (we got bytes back but couldn't parse them)
//!   - `Redis`      → 500 (Redis itself errored)
//!   - `Network`    → 502 (upstream HTTP call failed)

use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Serialize;

pub enum ApiError {
    NotFound(String),
    /// A required upstream integration is not configured → 503.
    Unavailable(String),
    BadRequest(String),
    Decode(String),
    Redis(String),
    Network(String),
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            ApiError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            ApiError::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, m),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Decode(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
            ApiError::Redis(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
            ApiError::Network(m) => (StatusCode::BAD_GATEWAY, m),
        };
        (status, Json(ErrorBody { error: msg })).into_response()
    }
}
