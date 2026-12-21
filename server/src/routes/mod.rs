pub mod auth;
pub mod system;

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header::{CACHE_CONTROL, CONTENT_TYPE}},
    response::{IntoResponse, Response},
};
use std::path::PathBuf;

use crate::{AppState, error::ApiError};

pub fn api_router() -> Router<AppState> {
    Router::new()
        .merge(auth::router())
        .merge(system::router())
}

pub async fn spa_fallback(State(state): State<AppState>, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") || path == "api" || matches!(path.trim_end_matches('/'), "docs" | "redoc") {
        return ApiError::not_found("Not Found", "not_found").into_response();
    }
    let Some(root) = state.static_dir.as_ref() else {
        return ApiError::not_found("Frontend static assets not found", "not_found").into_response();
    };

    let candidate: Option<PathBuf> = if path.is_empty() {
        None
    } else {
        let joined = root.join(path);
        match (joined.canonicalize(), root.canonicalize()) {
            (Ok(canon), Ok(canon_root)) if canon.is_file() && canon.starts_with(&canon_root) => {
                Some(canon)
            }
            _ => None,
        }
    };

    let (target, cache_header) = match candidate {
        Some(file) => {
            let cache = if path.starts_with("assets/") {
                Some("public, max-age=31536000, immutable")
            } else if matches!(path, "sw.js" | "manifest.webmanifest" | "offline.html") {
                Some("no-cache")
            } else {
                None
            };
            (file, cache)
        }
        None => (root.join("index.html"), Some("no-cache")),
    };

    match tokio::fs::read(&target).await {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            let mime = mime_guess::from_path(&target).first_or_octet_stream();
            if let Ok(val) = HeaderValue::from_str(mime.as_ref()) {
                headers.insert(CONTENT_TYPE, val);
            }
            if let Some(cache) = cache_header {
                headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
            }
            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(_) => ApiError::not_found("Not Found", "not_found").into_response(),
    }
}
