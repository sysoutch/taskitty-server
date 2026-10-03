//! Shared API error type and status helpers used by every route handler.

use axum::{Json, http::{StatusCode, header::RETRY_AFTER}, response::{IntoResponse, Response}};
use serde_json::json;

pub(crate) type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
pub(crate) struct ApiError(pub(crate) StatusCode, pub(crate) String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.0;
        let mut response = (status, Json(json!({"error": self.1}))).into_response();
        // A bounded, conservative retry delay lets clients apply backpressure
        // without retrying non-idempotent writes immediately. Route-specific
        // admission still decides when a request receives 429.
        if status == StatusCode::TOO_MANY_REQUESTS {
            response.headers_mut().insert(RETRY_AFTER, "60".parse().expect("static Retry-After value"));
        }
        response
    }
}

pub(crate) fn bad(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}

pub(crate) fn forbidden(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_errors_include_a_retry_delay() {
        let response = ApiError(StatusCode::TOO_MANY_REQUESTS, "busy".into()).into_response();
        assert_eq!(response.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok()), Some("60"));
    }
}
