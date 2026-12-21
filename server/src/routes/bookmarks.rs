use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    config::Settings,
    error::{ApiError, ApiResult},
    library::{VideoRow, get_video},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/videos/{video_id}/bookmarks",
            get(list_bookmarks).post(create_bookmark),
        )
        .route(
            "/api/videos/{video_id}/bookmarks/import-chapters",
            post(import_chapters),
        )
        .route(
            "/api/videos/{video_id}/bookmarks/{bookmark_id}",
            put(update_bookmark).delete(delete_bookmark),
        )
}

#[derive(Deserialize)]
struct BookmarkBody {
    position: f64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    note: String,
    #[serde(default = "default_kind")]
    kind: String,
}

fn default_kind() -> String {
    "bookmark".to_string()
}

pub fn video_signature(settings: &Settings, video: &VideoRow) -> ApiResult<Value> {
    let path = settings.resolve_media_path(&video.file_path);
    let meta =
        std::fs::metadata(&path).map_err(|_| ApiError::conflict("源文件缺失", "file_not_found"))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    Ok(json!([video.file_path, meta.len(), mtime_ns]))
}

fn ready_video(conn: &rusqlite::Connection, video_id: &str) -> ApiResult<VideoRow> {
    let video = get_video(conn, video_id, false)?;
    if video.status != "ready" {
        return Err(ApiError::conflict("视频尚未就绪", "video_not_ready"));
    }
    Ok(video)
}

fn combine_chapters(
    duration: f64,
    embedded: &[Value],
    scenes: &[(f64, String)],
    manual: &[(f64, String)],
) -> Vec<Value> {
    if duration <= 0.0 {
        return Vec::new();
    }
    let mut starts: BTreeMap<i64, (f64, String)> = BTreeMap::new();
    for ch in embedded {
        if let Some(s) = ch.get("start").and_then(|v| v.as_f64())
            && s >= 0.0
            && s < duration
        {
            let title = ch
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("章节")
                .to_string();
            starts.insert((s * 1000.0).round() as i64, (s, title));
        }
    }
    for (s, title) in scenes {
        if *s >= 0.0 && *s < duration {
            starts.insert((*s * 1000.0).round() as i64, (*s, title.clone()));
        }
    }
    for (s, title) in manual {
        if *s >= 0.0 && *s < duration {
            starts.insert((*s * 1000.0).round() as i64, (*s, title.clone()));
        }
    }
    let ordered: Vec<(f64, String)> = starts.into_values().collect();
    let mut out = Vec::with_capacity(ordered.len());
    for i in 0..ordered.len() {
        let (start, ref title) = ordered[i];
        let end = if i + 1 < ordered.len() {
            ordered[i + 1].0
        } else {
            duration
        };
        if end > start {
            out.push(json!({ "start": start, "end": end, "title": title }));
        }
    }
    out
}

async fn list_bookmarks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let video = match ready_video(conn, &video_id) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            let current = match video_signature(&settings, &video) {
                Ok(s) => s,
                Err(e) => return Ok(Err(e)),
            };
            let embedded = video
                .meta
                .get("chapters")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let scene_row: Option<(i64, String, String)> = conn
                .query_row(
                    "SELECT asset_version, signature, cuts FROM scene_analyses WHERE video_id = ?1",
                    [&video_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let mut scenes = Vec::new();
            let mut stale = false;
            if let Some((ver, sig_raw, cuts_raw)) = scene_row {
                let sig_val: Value = serde_json::from_str(&sig_raw).unwrap_or(Value::Null);
                if ver == video.asset_version && sig_val == current {
                    scenes.push((0.0, "场景 1".to_string()));
                    if let Ok(cuts) = serde_json::from_str::<Vec<Value>>(&cuts_raw) {
                        for (idx, cut) in cuts.iter().enumerate() {
                            if let Some(t) = cut.get("time").and_then(|v| v.as_f64()) {
                                scenes.push((t, format!("场景 {}", idx + 2)));
                            }
                        }
                    }
                } else {
                    stale = true;
                }
            }

            let mut stmt = conn.prepare(
                "SELECT id, position, title, note, kind, signature
             FROM bookmarks WHERE video_id = ?1 AND user_id = ?2
             ORDER BY position ASC, created_at ASC",
            )?;
            let mut bookmarks = Vec::new();
            let mut manual = Vec::new();
            let rows = stmt.query_map(params![video_id, auth.user_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row in rows {
                let (id, pos, title, note, kind, sig_raw) = row?;
                let sig_val: Value = serde_json::from_str(&sig_raw).unwrap_or(Value::Null);
                let is_stale = sig_val != current;
                if kind == "chapter" && !is_stale && pos < video.duration {
                    manual.push((pos, title.clone()));
                }
                bookmarks.push(json!({
                    "id": id,
                    "position": pos,
                    "title": title,
                    "note": note,
                    "kind": kind,
                    "stale": is_stale,
                }));
            }

            let chapters = combine_chapters(video.duration, &embedded, &scenes, &manual);
            Ok(Ok(json!({
                "bookmarks": bookmarks,
                "chapters": chapters,
                "embedded_chapters": embedded,
                "chapters_stale": stale,
            })))
        })??;
    Ok(Json(res))
}

async fn import_chapters(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let created = state.db.write(|conn| -> rusqlite::Result<ApiResult<usize>> {
        let video = match ready_video(conn, &video_id) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let current = match video_signature(&settings, &video) {
            Ok(s) => s,
            Err(e) => return Ok(Err(e)),
        };
        let embedded = video
            .meta
            .get("chapters")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut stmt = conn.prepare(
            "SELECT position, kind FROM bookmarks WHERE video_id = ?1 AND user_id = ?2",
        )?;
        let existing: Vec<(f64, String)> = stmt
            .query_map(params![video_id, auth.user_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let mut taken: HashSet<i64> = existing
            .iter()
            .filter(|(_, k)| k == "chapter")
            .map(|(p, _)| (p * 1000.0).round() as i64)
            .collect();
        let existing_len = existing.len();
        let mut count = 0usize;
        let sig_str = current.to_string();
        let now = format_sqlite_dt(Utc::now());

        let tx = conn.transaction()?;
        for ch in embedded {
            let Some(start) = ch.get("start").and_then(|v| v.as_f64()) else {
                continue;
            };
            let key = (start * 1000.0).round() as i64;
            if taken.contains(&key) || start < 0.0 || start >= video.duration {
                continue;
            }
            if existing_len + count >= 1000 {
                return Ok(Err(ApiError::conflict(
                    "每个视频最多保存 1000 个书签与手动章节",
                    "bookmark_limit",
                )));
            }
            let title: String = ch
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("章节")
                .chars()
                .take(128)
                .collect();
            let title = if title.is_empty() { "章节".to_string() } else { title };
            let id = Uuid::new_v4().simple().to_string();
            tx.execute(
                "INSERT INTO bookmarks (id, video_id, user_id, position, title, note, kind, signature, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', 'chapter', ?6, ?7)",
                params![id, video_id, auth.user_id, start, title, sig_str, now],
            )?;
            taken.insert(key);
            count += 1;
        }
        tx.commit()?;
        Ok(Ok(count))
    })??;
    Ok(Json(json!({ "created": created })))
}

fn validate_bookmark(body: &BookmarkBody, duration: f64) -> ApiResult<(String, String)> {
    if !matches!(body.kind.as_str(), "bookmark" | "chapter")
        || !body.position.is_finite()
        || body.position < 0.0
        || body.title.chars().count() > 128
        || body.note.chars().count() > 2000
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "书签参数无效",
        ));
    }
    if body.position > duration || (body.kind == "chapter" && body.position >= duration) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bookmark_time_invalid",
            "书签时间不能超过视频时长，章节须在结尾之前",
        ));
    }
    let title = {
        let t = body.title.trim();
        if t.is_empty() {
            if body.kind == "chapter" {
                "章节"
            } else {
                "书签"
            }
            .to_string()
        } else {
            t.to_string()
        }
    };
    Ok((title, body.kind.clone()))
}

async fn create_bookmark(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
    Json(body): Json<BookmarkBody>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let video = match ready_video(conn, &video_id) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let (title, kind) = match validate_bookmark(&body, video.duration) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM bookmarks WHERE video_id = ?1 AND user_id = ?2",
            params![video_id, auth.user_id],
            |r| r.get(0),
        )?;
        if count >= 1000 {
            return Ok(Err(ApiError::conflict(
                "每个视频最多保存 1000 个书签与手动章节",
                "bookmark_limit",
            )));
        }
        let sig = match video_signature(&settings, &video) {
            Ok(s) => s,
            Err(e) => return Ok(Err(e)),
        };
        let id = Uuid::new_v4().simple().to_string();
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "INSERT INTO bookmarks (id, video_id, user_id, position, title, note, kind, signature, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, video_id, auth.user_id, body.position, title, body.note, kind, sig.to_string(), now],
        )?;
        Ok(Ok(json!({
            "id": id,
            "position": body.position,
            "title": title,
            "note": body.note,
            "kind": kind,
            "stale": false,
        })))
    })??;
    Ok(Json(res))
}

async fn update_bookmark(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((video_id, bookmark_id)): Path<(String, String)>,
    Json(body): Json<BookmarkBody>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let video = match ready_video(conn, &video_id) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let (title, kind) = match validate_bookmark(&body, video.duration) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let sig = match video_signature(&settings, &video) {
            Ok(s) => s,
            Err(e) => return Ok(Err(e)),
        };
        let updated = conn.execute(
            "UPDATE bookmarks SET position = ?1, title = ?2, note = ?3, kind = ?4, signature = ?5
             WHERE id = ?6 AND video_id = ?7 AND user_id = ?8",
            params![body.position, title, body.note, kind, sig.to_string(), bookmark_id, video_id, auth.user_id],
        )?;
        if updated == 0 {
            return Ok(Err(ApiError::not_found("书签不存在", "bookmark_not_found")));
        }
        Ok(Ok(json!({
            "id": bookmark_id,
            "position": body.position,
            "title": title,
            "note": body.note,
            "kind": kind,
            "stale": false,
        })))
    })??;
    Ok(Json(res))
}

async fn delete_bookmark(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((video_id, bookmark_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    state.db.write(|conn| -> rusqlite::Result<ApiResult<()>> {
        if let Err(e) = ready_video(conn, &video_id) {
            return Ok(Err(e));
        }
        let deleted = conn.execute(
            "DELETE FROM bookmarks WHERE id = ?1 AND video_id = ?2 AND user_id = ?3",
            params![bookmark_id, video_id, auth.user_id],
        )?;
        if deleted == 0 {
            return Ok(Err(ApiError::not_found("书签不存在", "bookmark_not_found")));
        }
        Ok(Ok(()))
    })??;
    Ok(Json(json!({ "ok": true })))
}
