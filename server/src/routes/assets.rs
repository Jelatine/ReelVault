//! Media assets (audio tracks, watermark images, bundled CJK font, and 1D/3D LUT .cube files).

use axum::{
    Json, Router,
    extract::{Multipart, Path, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path as FsPath, process::Command};
use uuid::Uuid;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
    streaming::stream_file_response,
};

const AUDIO_EXTS: &[&str] = &[
    ".mp3", ".wav", ".m4a", ".aac", ".flac", ".ogg", ".opus", ".aif", ".aiff", ".wma", ".webm",
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/audio-assets", get(list_audio).post(upload_audio))
        .route("/api/audio-assets/{asset_id}/stream", get(stream_audio))
        .route("/api/audio-assets/{asset_id}", delete(delete_audio))
        .route("/api/image-assets", get(list_images).post(upload_image))
        .route("/api/image-assets/font", get(bundled_font))
        .route("/api/image-assets/{asset_id}/stream", get(stream_image))
        .route("/api/image-assets/{asset_id}", delete(delete_image))
        .route("/api/lut-assets", get(list_luts).post(upload_lut))
        .route("/api/lut-assets/{asset_id}", delete(delete_lut))
}

fn asset_in_use(conn: &rusqlite::Connection, asset_id: &str) -> rusqlite::Result<bool> {
    let pat = format!("%{asset_id}%");
    let used_job: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM jobs WHERE params LIKE ?1)",
        [&pat],
        |r| r.get(0),
    )?;
    if used_job {
        return Ok(true);
    }
    let used_video: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM videos WHERE edit_params LIKE ?1)",
        [&pat],
        |r| r.get(0),
    )?;
    if used_video {
        return Ok(true);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM edit_presets WHERE edit LIKE ?1)",
        [&pat],
        |r| r.get(0),
    )
}

async fn read_multipart_file(
    mut multipart: Multipart,
    max_bytes: usize,
) -> ApiResult<(String, Vec<u8>)> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ApiError::bad_request("无效的上传表单", "bad_request"))?
    {
        if field.name() == Some("file") || field.file_name().is_some() {
            let filename = field.file_name().unwrap_or("asset").replace('\\', "/");
            let name = FsPath::new(&filename)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("asset")
                .chars()
                .take(255)
                .collect::<String>();
            let bytes = field
                .bytes()
                .await
                .map_err(|_| ApiError::bad_request("无法读取上传文件", "bad_request"))?;
            if bytes.len() > max_bytes {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    "文件大小超出限制",
                ));
            }
            return Ok((name, bytes.to_vec()));
        }
    }
    Err(ApiError::bad_request("缺少上传文件", "bad_request"))
}

// ------------------------------------------------------------------ Audio

async fn list_audio(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, size, duration FROM media_assets WHERE kind = 'audio' ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "size": r.get::<_, i64>(2)?,
                "duration": r.get::<_, f64>(3)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn upload_audio(
    State(state): State<AppState>,
    _auth: AuthUser,
    multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let max_bytes = (settings.audio_upload_max_mb * 1024 * 1024) as usize;
    let (name, bytes) = read_multipart_file(multipart, max_bytes).await?;
    let ext = FsPath::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if !AUDIO_EXTS.contains(&ext.as_str()) {
        return Err(ApiError::bad_request(
            "请选择 MP3、WAV、M4A、AAC、FLAC、OGG 等音频文件",
            "audio_format_unsupported",
        ));
    }
    if bytes.is_empty() {
        return Err(ApiError::bad_request("音频文件为空", "audio_empty"));
    }

    let asset_id = Uuid::new_v4().simple().to_string();
    let tmp = settings.tmp_dir().join(format!("audio-{asset_id}{ext}"));
    let target = settings.assets_dir().join(format!("{asset_id}{ext}"));
    tokio::fs::write(&tmp, &bytes).await?;

    let probe = Command::new(&settings.ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(&tmp)
        .output();

    let Ok(out) = probe else {
        let _ = fs::remove_file(&tmp);
        return Err(ApiError::bad_request(
            "音频文件无法读取",
            "audio_unreadable",
        ));
    };
    if !out.status.success() {
        let _ = fs::remove_file(&tmp);
        return Err(ApiError::bad_request(
            "音频文件无法读取",
            "audio_unreadable",
        ));
    }
    let data: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        ApiError::bad_request("音频文件无法读取", "audio_unreadable")
    })?;
    let audio_stream = data
        .get("streams")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"))
        });
    let Some(audio_stream) = audio_stream else {
        let _ = fs::remove_file(&tmp);
        return Err(ApiError::bad_request(
            "文件中没有音轨",
            "audio_track_missing",
        ));
    };
    let duration = data
        .get("format")
        .and_then(|f| f.get("duration"))
        .or_else(|| audio_stream.get("duration"))
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        })
        .unwrap_or(0.0);
    if !duration.is_finite() || duration <= 0.0 {
        let _ = fs::remove_file(&tmp);
        return Err(ApiError::bad_request(
            "无法获取音频时长",
            "audio_duration_unavailable",
        ));
    }
    let stream_index = audio_stream
        .get("index")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);

    fs::rename(&tmp, &target)?;
    let sha = hex::encode(Sha256::digest(&bytes));
    let rel = format!("assets/{asset_id}{ext}");
    let now = format_sqlite_dt(Utc::now());
    let size = bytes.len() as i64;
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO media_assets (id, kind, name, file_path, sha256, size, duration, stream_index, created_at, meta)
             VALUES (?1, 'audio', ?2, ?3, ?4, ?5, ?6, ?7, ?8, '{}')",
            params![asset_id, name, rel, sha, size, duration, stream_index, now],
        )?;
        Ok(())
    })?;

    Ok(Json(json!({
        "id": asset_id,
        "name": name,
        "size": size,
        "duration": duration,
    })))
}

async fn stream_audio(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    let rel = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<String>> {
            let path: Option<String> = conn
                .query_row(
                    "SELECT file_path FROM media_assets WHERE id = ?1 AND kind = 'audio'",
                    [&asset_id],
                    |r| r.get(0),
                )
                .optional()?;
            match path {
                Some(p) => Ok(Ok(p)),
                None => Ok(Err(ApiError::not_found(
                    "音频素材不存在",
                    "audio_asset_not_found",
                ))),
            }
        })??;
    let abs = settings.resolve_media_path(&rel);
    let mime = mime_guess::from_path(&abs).first_or_octet_stream();
    stream_file_response(&abs, &headers, mime.as_ref(), "private", None, false).await
}

async fn delete_audio(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(asset_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let rel = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<String>> {
            let path: Option<String> = conn
                .query_row(
                    "SELECT file_path FROM media_assets WHERE id = ?1 AND kind = 'audio'",
                    [&asset_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(p) = path else {
                return Ok(Err(ApiError::not_found(
                    "音频素材不存在",
                    "audio_asset_not_found",
                )));
            };
            if asset_in_use(conn, &asset_id)? {
                return Ok(Err(ApiError::conflict(
                    "素材被任务、编辑历史或预设引用，不能删除",
                    "asset_in_use",
                )));
            }
            conn.execute("DELETE FROM media_assets WHERE id = ?1", [&asset_id])?;
            Ok(Ok(p))
        })??;
    let _ = fs::remove_file(settings.resolve_media_path(&rel));
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ Images & Font

async fn list_images(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, size FROM media_assets WHERE kind = 'image' ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            Ok(json!({
                "id": id,
                "name": r.get::<_, String>(1)?,
                "size": r.get::<_, i64>(2)?,
                "url": format!("/api/image-assets/{id}/stream"),
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn bundled_font(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    let Some(font) = settings.resolve_font_path() else {
        return Err(ApiError::not_found(
            "内置中文字体缺失",
            "bundled_font_missing",
        ));
    };
    let bytes = tokio::fs::read(&font).await?;
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("font/otf"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn upload_image(
    State(state): State<AppState>,
    _auth: AuthUser,
    multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let (name, bytes) = read_multipart_file(multipart, 10 * 1024 * 1024).await?;
    let ext = FsPath::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    let fmt = match ext.as_str() {
        ".png" => "png_pipe",
        ".jpg" | ".jpeg" => "jpeg_pipe",
        ".webp" => "webp_pipe",
        _ => {
            return Err(ApiError::bad_request(
                "请选择 PNG、JPEG 或静态 WebP 图片",
                "image_format_unsupported",
            ));
        }
    };
    if bytes.is_empty() {
        return Err(ApiError::bad_request("图片文件为空", "image_empty"));
    }

    let asset_id = Uuid::new_v4().simple().to_string();
    let tmp = settings.tmp_dir().join(format!("image-{asset_id}{ext}"));
    let target = settings.assets_dir().join(format!("{asset_id}.png"));
    tokio::fs::write(&tmp, &bytes).await?;

    let status = Command::new(&settings.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-y", "-f", fmt, "-i"])
        .arg(&tmp)
        .args(["-frames:v", "1", "-c:v", "png", "-pix_fmt", "rgba"])
        .arg(&target)
        .status();
    let _ = fs::remove_file(&tmp);
    match status {
        Ok(s) if s.success() && target.is_file() => {}
        _ => {
            let _ = fs::remove_file(&target);
            return Err(ApiError::bad_request("图片无法解码", "image_decode_failed"));
        }
    }

    let normalized = fs::read(&target)?;
    let sha = hex::encode(Sha256::digest(&normalized));
    let size = normalized.len() as i64;
    let rel = format!("assets/{asset_id}.png");
    let now = format_sqlite_dt(Utc::now());
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO media_assets (id, kind, name, file_path, sha256, size, duration, stream_index, created_at, meta)
             VALUES (?1, 'image', ?2, ?3, ?4, ?5, 0, 0, ?6, '{}')",
            params![asset_id, name, rel, sha, size, now],
        )?;
        Ok(())
    })?;

    Ok(Json(json!({
        "id": asset_id,
        "name": name,
        "size": size,
        "url": format!("/api/image-assets/{asset_id}/stream"),
    })))
}

async fn stream_image(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    let rel = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<String>> {
            let path: Option<String> = conn
                .query_row(
                    "SELECT file_path FROM media_assets WHERE id = ?1 AND kind = 'image'",
                    [&asset_id],
                    |r| r.get(0),
                )
                .optional()?;
            match path {
                Some(p) => Ok(Ok(p)),
                None => Ok(Err(ApiError::not_found(
                    "图片素材不存在",
                    "image_asset_not_found",
                ))),
            }
        })??;
    let abs = settings.resolve_media_path(&rel);
    stream_file_response(&abs, &headers, "image/png", "private", None, false).await
}

async fn delete_image(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(asset_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let rel = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<String>> {
            let path: Option<String> = conn
                .query_row(
                    "SELECT file_path FROM media_assets WHERE id = ?1 AND kind = 'image'",
                    [&asset_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(p) = path else {
                return Ok(Err(ApiError::not_found(
                    "图片素材不存在",
                    "image_asset_not_found",
                )));
            };
            if asset_in_use(conn, &asset_id)? {
                return Ok(Err(ApiError::conflict(
                    "图片被任务、编辑历史或预设引用，不能删除",
                    "asset_in_use",
                )));
            }
            conn.execute("DELETE FROM media_assets WHERE id = ?1", [&asset_id])?;
            Ok(Ok(p))
        })??;
    let _ = fs::remove_file(settings.resolve_media_path(&rel));
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ LUT (.cube)

fn parse_cube_meta(data: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(data).map_err(|_| "LUT 文件编码无效".to_string())?;
    let mut dim = 0u32;
    let mut size = 0u32;
    let mut title: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("TITLE") {
            title = Some(rest.trim().trim_matches('"').to_string());
        } else if let Some(rest) = line.strip_prefix("LUT_3D_SIZE") {
            dim = 3;
            size = rest
                .trim()
                .parse()
                .map_err(|_| "LUT_3D_SIZE 无效".to_string())?;
        } else if let Some(rest) = line.strip_prefix("LUT_1D_SIZE") {
            dim = 1;
            size = rest
                .trim()
                .parse()
                .map_err(|_| "LUT_1D_SIZE 无效".to_string())?;
        }
    }
    if dim == 0 || size < 2 {
        return Err("缺少有效的 LUT_1D_SIZE 或 LUT_3D_SIZE".to_string());
    }
    Ok(json!({ "dimension": dim, "size": size, "title": title }))
}

async fn list_luts(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, size, meta FROM media_assets WHERE kind = 'lut' ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let meta_raw: String = r.get(3)?;
            let meta: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "size": r.get::<_, i64>(2)?,
                "meta": meta,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn upload_lut(
    State(state): State<AppState>,
    _auth: AuthUser,
    multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let (name, bytes) = read_multipart_file(multipart, 20 * 1024 * 1024).await?;
    let ext = FsPath::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if ext != ".cube" {
        return Err(ApiError::bad_request(
            "请选择 .cube 格式的 1D 或 3D LUT",
            "lut_format_unsupported",
        ));
    }
    let meta = parse_cube_meta(&bytes).map_err(|e| ApiError::bad_request(&e, "lut_invalid"))?;
    let asset_id = Uuid::new_v4().simple().to_string();
    let target = settings.assets_dir().join(format!("{asset_id}.cube"));
    tokio::fs::write(&target, &bytes).await?;

    let sha = hex::encode(Sha256::digest(&bytes));
    let size = bytes.len() as i64;
    let rel = format!("assets/{asset_id}.cube");
    let now = format_sqlite_dt(Utc::now());
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO media_assets (id, kind, name, file_path, sha256, size, duration, stream_index, created_at, meta)
             VALUES (?1, 'lut', ?2, ?3, ?4, ?5, 0, 0, ?6, ?7)",
            params![asset_id, name, rel, sha, size, now, meta.to_string()],
        )?;
        Ok(())
    })?;

    Ok(Json(json!({
        "id": asset_id,
        "name": name,
        "size": size,
        "meta": meta,
    })))
}

async fn delete_lut(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(asset_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let rel = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<String>> {
            let path: Option<String> = conn
                .query_row(
                    "SELECT file_path FROM media_assets WHERE id = ?1 AND kind = 'lut'",
                    [&asset_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(p) = path else {
                return Ok(Err(ApiError::not_found(
                    "LUT 素材不存在",
                    "lut_asset_not_found",
                )));
            };
            if asset_in_use(conn, &asset_id)? {
                return Ok(Err(ApiError::conflict(
                    "LUT 被任务、编辑历史或预设引用，不能删除",
                    "asset_in_use",
                )));
            }
            conn.execute("DELETE FROM media_assets WHERE id = ?1", [&asset_id])?;
            Ok(Ok(p))
        })??;
    let _ = fs::remove_file(settings.resolve_media_path(&rel));
    Ok(Json(json!({ "ok": true })))
}
