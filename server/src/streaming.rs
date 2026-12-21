//! Native Rust HTTP Range file streaming directly inside Axum (replaces the separate
//! Python -> Rust subprocess media server while preserving bounded open-ended reads
//! for instant seeking on large 10–50 GB files).

use axum::{
    body::Body,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{
            ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
            CONTENT_TYPE, RANGE,
        },
    },
    response::{IntoResponse, Response},
};
use std::{io::SeekFrom, path::Path};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::error::{ApiError, ApiResult};

/// Cap open-ended `bytes=start-` range responses at 4 MiB so rapid browser seeks on
/// multi-gigabyte videos cancel immediately without reading hundreds of megabytes ahead.
const OPEN_RANGE_CAP: u64 = 4 * 1024 * 1024;
const STREAM_BUF_SIZE: usize = 64 * 1024;

pub fn guess_video_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("avi") => "video/x-msvideo",
        Some("ts" | "m2ts" | "mts") => "video/mp2t",
        Some("ogv") => "video/ogg",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

enum ParsedRange {
    Single { start: u64, end: u64 },
    Unsatisfiable,
}

fn parse_range(header: &str, size: u64, cap_open_end: bool) -> Option<ParsedRange> {
    let spec = header.trim().strip_prefix("bytes=")?;
    // Handle single range; ignore multi-range by falling back to full file if comma present.
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if size == 0 {
        return Some(ParsedRange::Unsatisfiable);
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return Some(ParsedRange::Unsatisfiable);
        }
        let start = size.saturating_sub(suffix);
        return Some(ParsedRange::Single {
            start,
            end: size - 1,
        });
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= size {
        return Some(ParsedRange::Unsatisfiable);
    }
    let end = if end_s.trim().is_empty() {
        if cap_open_end {
            (start + OPEN_RANGE_CAP - 1).min(size - 1)
        } else {
            size - 1
        }
    } else {
        let parsed: u64 = end_s.trim().parse().ok()?;
        if parsed < start {
            return Some(ParsedRange::Unsatisfiable);
        }
        parsed.min(size - 1)
    };
    Some(ParsedRange::Single { start, end })
}

fn encode_filename_header(filename: &str) -> String {
    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in filename.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~') {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{:02X}", b));
        }
    }
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
}

pub async fn stream_file_response(
    path: &Path,
    req_headers: &HeaderMap,
    media_type: &str,
    cache_control: &str,
    download_filename: Option<&str>,
    cap_open_end: bool,
) -> ApiResult<Response> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|_| ApiError::not_found("媒体文件不存在", "file_not_found"))?;
    if !meta.is_file() {
        return Err(ApiError::not_found("媒体文件不存在", "file_not_found"));
    }
    let size = meta.len();

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(ct) = HeaderValue::from_str(media_type) {
        headers.insert(CONTENT_TYPE, ct);
    }
    if let Ok(cc) = HeaderValue::from_str(cache_control) {
        headers.insert(CACHE_CONTROL, cc);
    }
    if let Some(name) = download_filename
        && let Ok(cd) = HeaderValue::from_str(&encode_filename_header(name))
    {
        headers.insert(CONTENT_DISPOSITION, cd);
    }

    let range_header = req_headers.get(RANGE).and_then(|v| v.to_str().ok());
    if let Some(raw) = range_header
        && let Some(parsed) = parse_range(raw, size, cap_open_end)
    {
        match parsed {
            ParsedRange::Unsatisfiable => {
                headers.insert(
                    CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{size}")).unwrap(),
                );
                return Ok(
                    (StatusCode::RANGE_NOT_SATISFIABLE, headers, Body::empty()).into_response()
                );
            }
            ParsedRange::Single { start, end } => {
                let len = end - start + 1;
                let mut file = tokio::fs::File::open(path).await?;
                file.seek(SeekFrom::Start(start)).await?;
                let stream = ReaderStream::with_capacity(file.take(len), STREAM_BUF_SIZE);
                headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
                headers.insert(
                    CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")).unwrap(),
                );
                return Ok((
                    StatusCode::PARTIAL_CONTENT,
                    headers,
                    Body::from_stream(stream),
                )
                    .into_response());
            }
        }
    }

    let file = tokio::fs::File::open(path).await?;
    let stream = ReaderStream::with_capacity(file, STREAM_BUF_SIZE);
    headers.insert(CONTENT_LENGTH, HeaderValue::from(size));
    Ok((StatusCode::OK, headers, Body::from_stream(stream)).into_response())
}
