use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt, parse_sqlite_dt},
    error::{ApiError, ApiResult},
    library::get_video,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/playback", get(history))
        .route(
            "/api/videos/{video_id}/playback",
            get(get_playback).put(save_playback),
        )
        .route(
            "/api/videos/{video_id}/playback/start",
            post(start_playback),
        )
}

#[derive(Deserialize)]
struct PositionBody {
    position: f64,
}

fn playback_json(row: Option<(f64, i64, String)>) -> Value {
    match row {
        Some((pos, count, played)) => json!({
            "position": pos,
            "play_count": count,
            "last_played_at": parse_sqlite_dt(&played).to_rfc3339(),
        }),
        None => json!({
            "position": 0.0,
            "play_count": 0,
            "last_played_at": Value::Null,
        }),
    }
}

async fn history(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT p.video_id, p.position, p.play_count, p.last_played_at
             FROM playback p JOIN videos v ON v.id = p.video_id
             WHERE p.user_id = ?1 AND v.deleted_at IS NULL
             ORDER BY p.last_played_at DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([auth.user_id], |r| {
            let vid: String = r.get(0)?;
            let pos: f64 = r.get(1)?;
            let count: i64 = r.get(2)?;
            let played: String = r.get(3)?;
            Ok(json!({
                "video_id": vid,
                "position": pos,
                "play_count": count,
                "last_played_at": parse_sqlite_dt(&played).to_rfc3339(),
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn get_playback(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state.db.read(|conn| -> rusqlite::Result<ApiResult<Value>> {
        if let Err(e) = get_video(conn, &video_id, false) {
            return Ok(Err(e));
        }
        let row = conn
            .query_row(
                "SELECT position, play_count, last_played_at FROM playback WHERE user_id = ?1 AND video_id = ?2",
                params![auth.user_id, video_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(Ok(playback_json(row)))
    })??;
    Ok(Json(res))
}

fn record_playback(
    state: &AppState,
    user_id: i64,
    video_id: &str,
    position: Option<f64>,
    start: bool,
) -> ApiResult<Value> {
    if let Some(p) = position
        && (!p.is_finite() || p < 0.0)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "播放位置无效",
        ));
    }
    state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let video = match get_video(conn, video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let now = format_sqlite_dt(Utc::now());
        if let Some(p) = position {
            let clamped = if video.duration > 0.0 { p.min(video.duration) } else { p };
            conn.execute(
                "INSERT INTO playback (user_id, video_id, position, play_count, last_played_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(user_id, video_id) DO UPDATE SET
                    position = excluded.position,
                    last_played_at = excluded.last_played_at",
                params![user_id, video_id, clamped, if start { 1 } else { 0 }, now],
            )?;
        } else if start {
            conn.execute(
                "INSERT INTO playback (user_id, video_id, position, play_count, last_played_at)
                 VALUES (?1, ?2, 0.0, 1, ?3)
                 ON CONFLICT(user_id, video_id) DO UPDATE SET
                    play_count = playback.play_count + 1,
                    last_played_at = excluded.last_played_at",
                params![user_id, video_id, now],
            )?;
        }
        let row = conn
            .query_row(
                "SELECT position, play_count, last_played_at FROM playback WHERE user_id = ?1 AND video_id = ?2",
                params![user_id, video_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(Ok(playback_json(row)))
    })?
}

async fn start_playback(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(record_playback(
        &state,
        auth.user_id,
        &video_id,
        None,
        true,
    )?))
}

async fn save_playback(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(video_id): Path<String>,
    Json(body): Json<PositionBody>,
) -> ApiResult<Json<Value>> {
    Ok(Json(record_playback(
        &state,
        auth.user_id,
        &video_id,
        Some(body.position),
        false,
    )?))
}
