//! Language-independent API error contract matching `{ detail, code, params }`.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};

#[derive(Debug)]
struct ApiErrorInner {
    status: StatusCode,
    detail: Value,
    code: &'static str,
    params: Map<String, Value>,
    headers: HeaderMap,
}

#[derive(Debug)]
pub struct ApiError(Box<ApiErrorInner>);

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, detail: impl Into<Value>) -> Self {
        Self(Box::new(ApiErrorInner {
            status,
            detail: detail.into(),
            code,
            params: Map::new(),
            headers: HeaderMap::new(),
        }))
    }

    pub fn with_param(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.params.insert(key.into(), value.into());
        self
    }

    pub fn unauthorized(detail: &str, code: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, detail)
    }

    pub fn bad_request(detail: &str, code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, detail)
    }

    pub fn forbidden(detail: &str, code: &'static str) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, detail)
    }

    pub fn not_found(detail: &str, code: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, detail)
    }

    pub fn conflict(detail: &str, code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code, detail)
    }

    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!("internal server error: {err}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal server error",
        )
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(err: rusqlite::Error) -> Self {
        Self::internal(err)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        Self::internal(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let inner = *self.0;
        let body = json!({
            "detail": inner.detail,
            "code": inner.code,
            "params": inner.params,
        });
        (inner.status, inner.headers, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
