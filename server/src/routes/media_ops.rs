//! Media operations routes: screenshots, covers, frame timing, reprocess, integrity,
//! sprites, media-probe backfill, playback-cache, HLS, encoding settings, scenes,
//! crop/silence analysis, and duplicates.

use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
};
use uuid::Uuid;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt, parse_sqlite_dt},
    error::{ApiError, ApiResult},
    jobs::JobRow,
    library::{VIDEO_SELECT_COLS, VideoRow, get_video, video_json, videos_json},
    media::derive::{extract_frame, load_or_build_timing},
    routes::bookmarks::video_signature,
    streaming::stream_file_response,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/system/encoding",
            get(encoding_status).put(select_encoding),
        )
        .route("/api/system/hls", get(hls_settings).put(set_hls_settings))
        .route("/api/system/hls/cache", delete(clear_all_hls))
        .route(
            "/api/system/media-probe",
            get(probe_status).post(probe_backfill),
        )
        .route("/api/videos/sprites", post(regenerate_many_sprites))
        .route("/api/videos/{video_id}/frame", get(frame_screenshot))
        .route("/api/videos/{video_id}/cover", post(set_cover))
        .route("/api/videos/{video_id}/cover/upload", post(upload_cover))
        .route("/api/videos/{video_id}/timing", get(video_timing))
        .route("/api/videos/{video_id}/reprocess", post(reprocess_video))
        .route("/api/videos/{video_id}/integrity", post(submit_integrity))
        .route("/api/videos/{video_id}/sprite", post(regenerate_sprite))
        .route(
            "/api/videos/{video_id}/crop-detect",
            post(submit_crop_detect),
        )
        .route(
            "/api/videos/{video_id}/silence",
            post(submit_silence_detect),
        )
        .route(
            "/api/videos/{video_id}/playback-cache",
            get(playback_cache_status)
                .post(submit_playback_cache)
                .delete(clear_playback_cache),
        )
        .route(
            "/api/videos/{video_id}/hls",
            get(get_hls).post(submit_hls).delete(clear_video_hls),
        )
        .route(
            "/api/videos/{video_id}/hls/{generation}/{*rest}",
            get(serve_hls_file),
        )
        .route(
            "/api/videos/{video_id}/scenes",
            get(get_scenes).post(submit_scenes),
        )
        .route("/api/duplicates", get(list_duplicates))
        .route("/api/duplicates/scan", post(scan_duplicates))
}

// ------------------------------------------------------------------ Encoding

async fn encoding_status(State(state): State<AppState>, _auth: AuthUser) -> Json<Value> {
    let selected = state
        .settings
        .read()
        .expect("settings lock")
        .encoder
        .clone();
    Json(state.jobs.encoding.status_json(&selected))
}

#[derive(Deserialize)]
struct EncodingPref {
    encoder: String,
}

async fn select_encoding(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<EncodingPref>,
) -> ApiResult<Json<Value>> {
    if !matches!(
        body.encoder.as_str(),
        "software" | "auto" | "videotoolbox" | "qsv" | "vaapi" | "nvenc"
    ) {
        return Err(ApiError::bad_request(
            "无效的编码器选项",
            "encoder_unsupported",
        ));
    }
    let payload = json!({ "encoder": body.encoder }).to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('encoding', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    state.settings.write().expect("settings lock").encoder = body.encoder.clone();
    Ok(Json(state.jobs.encoding.status_json(&body.encoder)))
}

// ------------------------------------------------------------------ Frame / Cover / Timing

#[derive(Deserialize)]
struct FrameQuery {
    t: f64,
}

async fn frame_screenshot(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(query): Query<FrameQuery>,
) -> ApiResult<Response> {
    if !query.t.is_finite() || query.t < 0.0 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "时间点无效",
        ));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let src = settings.resolve_media_path(&video.file_path);
    let out = settings
        .tmp_dir()
        .join(format!("frame-{}.jpg", Uuid::new_v4().simple()));
    extract_frame(&settings.ffmpeg, &src, query.t, &out, None)
        .await
        .map_err(|e| ApiError::bad_request(&e.to_string(), "frame_extract_failed"))?;
    let bytes = tokio::fs::read(&out).await?;
    let _ = tokio::fs::remove_file(&out).await;
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[derive(Deserialize)]
struct CoverBody {
    time: f64,
}

async fn set_cover(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Json(body): Json<CoverBody>,
) -> ApiResult<Json<Value>> {
    if !body.time.is_finite() || body.time < 0.0 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "封面时间点无效",
        ));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let src = settings.resolve_media_path(&video.file_path);
    let derived = settings.derived_dir().join(&video_id);
    fs::create_dir_all(&derived)?;
    let tmp = derived.join(format!(".poster-{}.jpg", Uuid::new_v4().simple()));
    extract_frame(&settings.ffmpeg, &src, body.time, &tmp, None)
        .await
        .map_err(|e| ApiError::bad_request(&e.to_string(), "cover_failed"))?;
    fs::rename(&tmp, derived.join("poster.jpg"))?;

    let ver = Utc::now().timestamp();
    let updated = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let mut v = match get_video(conn, &video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        v.meta.insert("poster_version".into(), json!(ver));
        v.meta.insert("custom_cover".into(), json!(false));
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "UPDATE videos SET has_poster = 1, cover_time = ?1, meta = ?2, updated_at = ?3 WHERE id = ?4",
            params![body.time, Value::Object(v.meta).to_string(), now, video_id],
        )?;
        let refreshed = match get_video(conn, &video_id, false) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(video_json(conn, &refreshed)?))
    })??;
    Ok(Json(updated))
}

async fn upload_cover(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let mut data: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ApiError::bad_request("无效的封面表单", "bad_request"))?
    {
        if field.name() == Some("file") || field.file_name().is_some() {
            let bytes = field
                .bytes()
                .await
                .map_err(|_| ApiError::bad_request("无法读取封面", "bad_request"))?;
            data = Some(bytes.to_vec());
            break;
        }
    }
    let Some(bytes) = data.filter(|b| !b.is_empty()) else {
        return Err(ApiError::bad_request("封面图片为空", "image_empty"));
    };
    let derived = settings.derived_dir().join(&video_id);
    fs::create_dir_all(&derived)?;
    let tmp_in = settings
        .tmp_dir()
        .join(format!("cover-in-{}", Uuid::new_v4().simple()));
    let tmp_out = derived.join(format!(".poster-{}.jpg", Uuid::new_v4().simple()));
    tokio::fs::write(&tmp_in, &bytes).await?;
    let status = tokio::process::Command::new(&settings.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-y", "-i"])
        .arg(&tmp_in)
        .args(["-frames:v", "1", "-q:v", "2"])
        .arg(&tmp_out)
        .status()
        .await;
    let _ = fs::remove_file(&tmp_in);
    match status {
        Ok(s) if s.success() && tmp_out.is_file() => {}
        _ => {
            let _ = fs::remove_file(&tmp_out);
            return Err(ApiError::bad_request(
                "封面图片无法解码",
                "image_decode_failed",
            ));
        }
    }
    fs::rename(&tmp_out, derived.join("poster.jpg"))?;

    let ver = Utc::now().timestamp();
    let updated = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let mut v = match get_video(conn, &video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        v.meta.insert("poster_version".into(), json!(ver));
        v.meta.insert("custom_cover".into(), json!(true));
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "UPDATE videos SET has_poster = 1, cover_time = NULL, meta = ?1, updated_at = ?2 WHERE id = ?3",
            params![Value::Object(v.meta).to_string(), now, video_id],
        )?;
        let refreshed = match get_video(conn, &video_id, false) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(video_json(conn, &refreshed)?))
    })??;
    Ok(Json(updated))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TimingQuery {
    start: Option<f64>,
    end: Option<f64>,
    keyframes_only: bool,
}

async fn video_timing(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(query): Query<TimingQuery>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let sig = video_signature(&settings, &video)?;
    let src = settings.resolve_media_path(&video.file_path);
    let cache = settings.derived_dir().join(&video_id).join("timing.json");
    let (frames, keyframes) = load_or_build_timing(&settings.ffprobe, &src, &cache, &sig)
        .await
        .map_err(|e| ApiError::bad_request(&e.to_string(), "timing_failed"))?;

    if query.keyframes_only {
        return Ok(Json(json!({
            "frames": [],
            "keyframes": keyframes,
            "total_frames": frames.len(),
            "window_start": 0,
            "window_end": video.duration,
            "offset": 0,
        })));
    }
    if let (Some(ws), Some(we)) = (query.start, query.end) {
        let lo = frames.partition_point(|&t| t < ws);
        let hi = frames.partition_point(|&t| t <= we);
        return Ok(Json(json!({
            "frames": &frames[lo..hi],
            "keyframes": keyframes,
            "total_frames": frames.len(),
            "window_start": ws,
            "window_end": we,
            "offset": lo,
        })));
    }
    Ok(Json(json!({
        "frames": frames,
        "keyframes": keyframes,
        "total_frames": frames.len(),
        "offset": 0,
    })))
}

// ------------------------------------------------------------------ Reprocess / Integrity / Sprite / Probe

async fn reprocess_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    state.db.write(|conn| {
        conn.execute(
            "UPDATE videos SET status = 'processing', error = NULL WHERE id = ?1",
            [&video_id],
        )?;
        Ok(())
    })?;
    let job = state
        .jobs
        .submit("ingest", json!({}), vec![video_id], 1, "重新处理中")?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn submit_integrity(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let job = state
        .jobs
        .submit("integrity", json!({}), vec![video_id], 0, "排队检查完整性")?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn regenerate_sprite(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let job = state
        .jobs
        .submit("sprite", json!({}), vec![video_id], 1, "排队生成缩略图")?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BatchSpriteBody {
    video_ids: Option<Vec<String>>,
}

async fn regenerate_many_sprites(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<BatchSpriteBody>,
) -> ApiResult<Json<Value>> {
    let ids: Vec<String> = state.db.read(|conn| {
        let mut stmt =
            conn.prepare("SELECT id FROM videos WHERE deleted_at IS NULL AND status = 'ready'")?;
        let all: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(match body.video_ids {
            Some(wanted) => all.into_iter().filter(|id| wanted.contains(id)).collect(),
            None => all,
        })
    })?;
    for vid in &ids {
        let _ = state
            .jobs
            .submit("sprite", json!({}), vec![vid.clone()], 0, "排队生成缩略图");
    }
    Ok(Json(json!({ "submitted": ids.len(), "skipped": 0 })))
}

async fn probe_status(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let (missing, active) = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT meta FROM videos WHERE deleted_at IS NULL AND status = 'ready'",
        )?;
        let mut miss = 0usize;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let raw = row?;
            if !raw.contains("\"video_profile\"") {
                miss += 1;
            }
        }
        let act: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE kind = 'probe' AND status IN ('queued', 'running', 'paused')",
            [],
            |r| r.get(0),
        )?;
        Ok((miss, act as usize))
    })?;
    Ok(Json(json!({ "missing": missing, "active": active })))
}

async fn probe_backfill(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let ids: Vec<String> = state.db.read(|conn| {
        let mut stmt = conn
            .prepare("SELECT id, meta FROM videos WHERE deleted_at IS NULL AND status = 'ready'")?;
        let mut out = Vec::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, raw) = row?;
            if !raw.contains("\"video_profile\"") {
                out.push(id);
            }
        }
        Ok(out)
    })?;
    for vid in &ids {
        let _ = state
            .jobs
            .submit("probe", json!({}), vec![vid.clone()], 0, "补全媒体信息");
    }
    Ok(Json(json!({ "submitted": ids.len(), "skipped": 0 })))
}

// ------------------------------------------------------------------ Crop & Silence Analysis

async fn submit_crop_detect(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let job = state.jobs.submit(
        "analysis",
        json!({ "analysis": "crop_detect" }),
        vec![video_id],
        2,
        "正在检测黑边",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SilenceBody {
    noise_db: Option<f64>,
    min_duration: Option<f64>,
    padding: Option<f64>,
}

async fn submit_silence_detect(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    body: Option<Json<SilenceBody>>,
) -> ApiResult<Json<Value>> {
    let _ = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let b = body.map(|Json(v)| v).unwrap_or_default();
    let job = state.jobs.submit(
        "analysis",
        json!({
            "analysis": "silence",
            "noise_db": b.noise_db.unwrap_or(-35.0),
            "min_duration": b.min_duration.unwrap_or(0.5),
            "padding": b.padding.unwrap_or(0.15),
        }),
        vec![video_id],
        2,
        "正在检测静音",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

// ------------------------------------------------------------------ Playback Cache

#[derive(Deserialize, Default)]
#[serde(default)]
struct HevcQuery {
    hevc: bool,
}

fn needs_playable_copy(video: &VideoRow, hevc: bool) -> bool {
    let is_hdr = matches!(
        video.meta.get("color_transfer").and_then(|v| v.as_str()),
        Some("smpte2084" | "arib-std-b67")
    );
    let ok_container = matches!(video.container.as_str(), "mp4" | "mov" | "webm");
    let ok_video = matches!(video.video_codec.as_str(), "h264" | "vp8" | "vp9" | "av1")
        || (hevc
            && video.video_codec == "hevc"
            && !is_hdr
            && matches!(video.container.as_str(), "mp4" | "mov"));
    !(ok_container && ok_video && !is_hdr)
}

async fn playback_cache_status(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(q): Query<HevcQuery>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let is_hevc = q.hevc && video.video_codec == "hevc";
    let kind = if is_hevc { "hevc" } else { "h264" };
    let rel = if is_hevc {
        video
            .meta
            .get("hevc_playable_path")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    } else {
        video.playable_path.clone()
    };
    let copy_path = rel
        .as_deref()
        .map(|r| settings.resolve_media_path(r))
        .filter(|p| p.is_file());
    let size = copy_path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let required = needs_playable_copy(&video, q.hevc);

    let latest_job = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, kind, status, priority, eta_seconds, retry_of, params, video_ids, result_video_id, result_file, progress, message, error, created_at, started_at, finished_at
             FROM jobs WHERE kind = 'playable' ORDER BY created_at DESC LIMIT 20",
        )?;
        let rows: Vec<JobRow> = stmt.query_map([], JobRow::from_row)?.collect::<rusqlite::Result<_>>()?;
        if let Some(j) = rows.into_iter().find(|j| j.video_ids.contains(&video_id)) {
            Ok(Some(state.jobs.describe(conn, &j)?))
        } else {
            Ok(None)
        }
    })?;

    Ok(Json(json!({
        "variant": kind,
        "required": required,
        "ready": !required || copy_path.is_some(),
        "cached": copy_path.is_some(),
        "size": size,
        "stale": rel.is_some() && copy_path.is_none(),
        "job": latest_job,
    })))
}

async fn submit_playback_cache(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(q): Query<HevcQuery>,
) -> ApiResult<Json<Value>> {
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let kind = if q.hevc && video.video_codec == "hevc" {
        "hevc"
    } else {
        "h264"
    };
    let job = state.jobs.submit(
        "playable",
        json!({ "variant": kind }),
        vec![video_id],
        1,
        "排队生成兼容播放缓存",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn clear_playback_cache(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    state.db.write(|conn| -> rusqlite::Result<ApiResult<()>> {
        let mut v = match get_video(conn, &video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        if let Some(rel) = &v.playable_path {
            let _ = fs::remove_file(settings.resolve_media_path(rel));
        }
        if let Some(hevc) = v.meta.remove("hevc_playable_path").and_then(|val| val.as_str().map(str::to_string)) {
            let _ = fs::remove_file(settings.resolve_media_path(&hevc));
        }
        v.meta.remove("playable_signature");
        v.meta.remove("hevc_playable_signature");
        conn.execute(
            "UPDATE videos SET playable_path = NULL, meta = ?1, asset_version = asset_version + 1 WHERE id = ?2",
            params![Value::Object(v.meta).to_string(), video_id],
        )?;
        Ok(Ok(()))
    })??;
    Ok(Json(json!({ "cleared": true })))
}

// ------------------------------------------------------------------ HLS

fn hls_prefs_json(
    conn: &rusqlite::Connection,
    settings: &crate::config::Settings,
) -> rusqlite::Result<Value> {
    let (count, size): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM hls_packages",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(json!({
        "enabled": settings.hls_enabled,
        "min_size_mb": settings.hls_min_size_mb,
        "max_cache_gb": settings.hls_max_cache_gb,
        "cache_size": size,
        "cache_count": count,
    }))
}

async fn hls_settings(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.read(|conn| hls_prefs_json(conn, &settings))?;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct HlsPrefBody {
    enabled: bool,
    min_size_mb: u64,
    max_cache_gb: u64,
}

async fn set_hls_settings(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<HlsPrefBody>,
) -> ApiResult<Json<Value>> {
    let payload = json!({
        "hls_enabled": body.enabled,
        "hls_min_size_mb": body.min_size_mb,
        "hls_max_cache_gb": body.max_cache_gb,
    })
    .to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('hls', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    let settings = {
        let mut g = state.settings.write().expect("settings lock");
        g.hls_enabled = body.enabled;
        g.hls_min_size_mb = body.min_size_mb;
        g.hls_max_cache_gb = body.max_cache_gb;
        g.clone()
    };
    let res = state.db.read(|conn| hls_prefs_json(conn, &settings))?;
    Ok(Json(res))
}

async fn clear_all_hls(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let cleared = state.db.write(|conn| {
        let mut stmt = conn.prepare("SELECT video_id FROM hls_packages")?;
        let vids: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let n = vids.len();
        conn.execute("DELETE FROM hls_packages", [])?;
        for vid in vids {
            let _ = fs::remove_dir_all(settings.derived_dir().join(vid).join("hls"));
        }
        Ok(n)
    })?;
    Ok(Json(json!({ "cleared": cleared })))
}

async fn get_hls(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let sig = video_signature(&settings, &video)?;

    let res = state.db.read(|conn| {
        let mut base = hls_prefs_json(conn, &settings)?;
        let pkg: Option<(String, String, String, i64)> = conn
            .query_row(
                "SELECT generation, signature, renditions, size FROM hls_packages WHERE video_id = ?1",
                [&video_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let mut stale = false;
        let mut pkg_json = Value::Null;
        if let Some((generation, sig_raw, rend_raw, size)) = pkg {
            let saved_sig: Value = serde_json::from_str(&sig_raw).unwrap_or(Value::Null);
            let master = settings
                .derived_dir()
                .join(&video_id)
                .join("hls")
                .join(&generation)
                .join("master.m3u8");
            if saved_sig == sig && master.is_file() {
                let rends: Value = serde_json::from_str(&rend_raw).unwrap_or_else(|_| json!([]));
                pkg_json = json!({
                    "url": format!("/api/videos/{video_id}/hls/{generation}/master.m3u8"),
                    "size": size,
                    "renditions": rends,
                });
            } else {
                stale = true;
            }
        }
        if let Some(map) = base.as_object_mut() {
            map.insert("stale".into(), json!(stale));
            map.insert("job".into(), Value::Null);
            map.insert("job_stale".into(), json!(false));
            map.insert("package".into(), pkg_json);
        }
        Ok(base)
    })?;
    Ok(Json(res))
}

async fn submit_hls(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    if !settings.hls_enabled {
        return Err(ApiError::conflict("HLS 自适应播放未启用", "hls_disabled"));
    }
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let sig = video_signature(&settings, &video)?;
    let job = state.jobs.submit(
        "hls",
        json!({ "signature": sig }),
        vec![video_id],
        1,
        "排队生成 HLS",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn clear_video_hls(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let cleared = state.db.write(|conn| {
        let n = conn.execute("DELETE FROM hls_packages WHERE video_id = ?1", [&video_id])?;
        let _ = fs::remove_dir_all(settings.derived_dir().join(&video_id).join("hls"));
        Ok(n)
    })?;
    Ok(Json(json!({ "cleared": cleared })))
}

async fn serve_hls_file(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path((video_id, generation, rest)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if rest.contains("..") || rest.contains('\\') {
        return Err(ApiError::not_found("Not Found", "not_found"));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let file = settings
        .derived_dir()
        .join(&video_id)
        .join("hls")
        .join(&generation)
        .join(&rest);
    if !file.is_file() {
        return Err(ApiError::not_found("HLS 分片不存在", "not_found"));
    }
    let mime = if rest.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if rest.ends_with(".m4s") || rest.ends_with(".mp4") {
        "video/mp4"
    } else {
        "video/mp2t"
    };
    stream_file_response(
        &file,
        &headers,
        mime,
        "private, max-age=31536000, immutable",
        None,
        false,
    )
    .await
}

// ------------------------------------------------------------------ Scenes

async fn get_scenes(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let sig = video_signature(&settings, &video)?;

    let res = state.db.read(|conn| {
        let row: Option<(i64, String, f64, f64, f64, String, String)> = conn
            .query_row(
                "SELECT asset_version, signature, threshold, min_interval, duration, cuts, detected_at
                 FROM scene_analyses WHERE video_id = ?1",
                [&video_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let (analysis, stale) = match row {
            Some((ver, sig_raw, threshold, min_interval, _dur, cuts_raw, detected_at)) => {
                let saved_sig: Value = serde_json::from_str(&sig_raw).unwrap_or(Value::Null);
                let is_stale = ver != video.asset_version || saved_sig != sig;
                if is_stale {
                    (Value::Null, true)
                } else {
                    let cuts: Value = serde_json::from_str(&cuts_raw).unwrap_or_else(|_| json!([]));
                    (
                        json!({
                            "threshold": threshold,
                            "min_interval": min_interval,
                            "cuts": cuts,
                            "chapters": [],
                            "detected_at": parse_sqlite_dt(&detected_at).to_rfc3339(),
                        }),
                        false,
                    )
                }
            }
            None => (Value::Null, false),
        };
        Ok(json!({ "job": Value::Null, "analysis": analysis, "stale": stale }))
    })?;
    Ok(Json(res))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SceneBody {
    threshold: Option<f64>,
    min_interval: Option<f64>,
}

async fn submit_scenes(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    body: Option<Json<SceneBody>>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, false)))??;
    let b = body.map(|Json(v)| v).unwrap_or_default();
    let job = state.jobs.submit(
        "scenes",
        json!({
            "threshold": b.threshold.unwrap_or(0.35),
            "min_interval": b.min_interval.unwrap_or(2.0),
            "asset_version": video.asset_version,
            "signature": video_signature(&settings, &video)?,
        }),
        vec![video_id],
        1,
        "排队检测场景",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

// ------------------------------------------------------------------ Duplicates

#[derive(Deserialize, Default)]
#[serde(default)]
struct DupQuery {
    page: Option<usize>,
    page_size: Option<usize>,
}

async fn list_duplicates(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(query): Query<DupQuery>,
) -> ApiResult<Json<Value>> {
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(24).clamp(1, 100);
    let res = state.db.read(|conn| {
        let ready: i64 = conn.query_row(
            "SELECT COUNT(*) FROM videos WHERE deleted_at IS NULL AND status = 'ready'",
            [],
            |r| r.get(0),
        )?;
        let sql = format!(
            "SELECT {VIDEO_SELECT_COLS}, fp.sha256
             FROM videos JOIN video_fingerprints fp ON fp.video_id = videos.id
             WHERE videos.deleted_at IS NULL AND videos.status = 'ready'
             ORDER BY videos.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut groups: BTreeMap<String, Vec<VideoRow>> = BTreeMap::new();
        let mut hash_map: HashMap<String, String> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((VideoRow::from_row(r)?, r.get::<_, String>(37)?))
        })?;
        let mut fingerprinted = 0usize;
        for row in rows {
            let (v, sha) = row?;
            fingerprinted += 1;
            hash_map.insert(v.id.clone(), sha.clone());
            groups.entry(sha).or_default().push(v);
        }
        let mut dup_groups = Vec::new();
        for (sha, vids) in groups {
            if vids.len() > 1 {
                let keep_id = vids
                    .iter()
                    .min_by_key(|v| (-(v.width * v.height), -v.bitrate, -v.size, v.id.clone()))
                    .map(|v| v.id.clone())
                    .unwrap_or_default();
                let mut json_vids = videos_json(conn, &vids)?;
                for jv in &mut json_vids {
                    if let Some(obj) = jv.as_object_mut()
                        && let Some(id) = obj.get("id").and_then(|x| x.as_str())
                        && let Some(h) = hash_map.get(id)
                    {
                        obj.insert("sha256".into(), json!(h));
                    }
                }
                dup_groups.push(json!({
                    "kind": "exact",
                    "key": sha,
                    "score": 1.0,
                    "keep_id": keep_id,
                    "videos": json_vids,
                }));
            }
        }
        let total = dup_groups.len();
        let offset = (page - 1) * page_size;
        let items: Vec<Value> = dup_groups
            .into_iter()
            .skip(offset)
            .take(page_size)
            .collect();
        Ok(json!({
            "items": items,
            "total": total,
            "page": page,
            "page_size": page_size,
            "ready": ready,
            "fingerprinted": fingerprinted,
            "unscanned": (ready as usize).saturating_sub(fingerprinted),
            "unavailable": 0,
            "visual_failed": 0,
            "job": Value::Null,
        }))
    })?;
    Ok(Json(res))
}

async fn scan_duplicates(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let ids: Vec<String> = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id FROM videos WHERE status = 'ready' AND deleted_at IS NULL ORDER BY id ASC",
        )?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()
    })?;
    let job = state
        .jobs
        .submit("duplicates", json!({}), ids, 0, "排队扫描重复视频")?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}
