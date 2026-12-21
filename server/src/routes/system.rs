use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::get,
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState, VERSION,
    auth::AuthUser,
    cleanup::{inspect_cleanup, run_cleanup},
    error::{ApiError, ApiResult},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/system/info", get(system_info))
        .route("/api/system/workers", get(worker_status).put(set_workers))
        .route(
            "/api/system/cleanup",
            get(cleanup_preview).post(cleanup_execute),
        )
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok", "version": VERSION, "runtime": "rust" }))
}

async fn system_info(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let total_disk = fs2::total_space(&settings.data_dir).unwrap_or(0);
    let free_disk = fs2::available_space(&settings.data_dir).unwrap_or(0);
    let used_disk = total_disk.saturating_sub(free_disk);

    let stats = state.db.read(|conn| {
        let (lib_count, lib_size): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM videos WHERE deleted_at IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (trash_count, trash_size): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM videos WHERE deleted_at IS NOT NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let running: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status = 'running'",
            [],
            |r| r.get(0),
        )?;
        let queued: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status = 'queued'",
            [],
            |r| r.get(0),
        )?;
        let paused: i64 = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status = 'paused'",
            [],
            |r| r.get(0),
        )?;
        Ok((lib_count, lib_size, trash_count, trash_size, running, queued, paused))
    })?;

    Ok(Json(json!({
        "version": VERSION,
        "ffmpeg_version": state.ffmpeg_version,
        "ffmpeg_features": Value::Null,
        "hdr_tone_mapper": Value::Null,
        "workers": settings.workers,
        "running_jobs": stats.4,
        "queued_jobs": stats.5,
        "paused_jobs": stats.6,
        "disk": { "total": total_disk, "used": used_disk, "free": free_disk },
        "library": { "count": stats.0, "size": stats.1 },
        "trash": { "count": stats.2, "size": stats.3 },
        "trash_retention_days": settings.trash_retention_days,
        "import_dir": settings.import_dir.as_ref().map(|p| p.display().to_string()),
    })))
}

async fn worker_status(State(state): State<AppState>, _auth: AuthUser) -> Json<Value> {
    let workers = state.settings.read().expect("settings lock").workers;
    Json(json!({ "workers": workers }))
}

#[derive(Deserialize)]
struct WorkerBody {
    workers: usize,
}

async fn set_workers(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<WorkerBody>,
) -> ApiResult<Json<Value>> {
    if !(1..=32).contains(&body.workers) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "并发任务数须在 1 到 32 之间",
        ));
    }
    let payload = json!({ "workers": body.workers }).to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('workers', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    state.settings.write().expect("settings lock").workers = body.workers;
    Ok(Json(json!({ "workers": body.workers })))
}

async fn cleanup_preview(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let preview = state.db.read(|conn| Ok(inspect_cleanup(conn, &settings)))??;
    Ok(Json(serde_json::to_value(preview).map_err(ApiError::internal)?))
}

async fn cleanup_execute(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let result = state.db.write(|conn| Ok(run_cleanup(conn, &settings)))??;
    Ok(Json(serde_json::to_value(result).map_err(ApiError::internal)?))
}
