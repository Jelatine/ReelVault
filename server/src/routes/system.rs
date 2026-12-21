use axum::{
    Json, Router,
    extract::State,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::{
    AppState, VERSION,
    auth::AuthUser,
    backup::create_backup,
    cleanup::{inspect_cleanup, run_cleanup},
    error::{ApiError, ApiResult},
    locations::paths_overlap,
    storage::{storage_snapshot, upload_requirements},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/system/info", get(system_info))
        .route("/api/system/workers", get(worker_status).put(set_workers))
        .route("/api/system/backup", post(export_backup))
        .route(
            "/api/system/storage",
            get(storage_status).put(update_storage),
        )
        .route("/api/system/storage/estimate", post(storage_estimate))
        .route("/api/system/import", post(import_now))
        .route(
            "/api/system/import-watch",
            get(import_watch_status).put(configure_import_watch),
        )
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
        Ok((
            lib_count,
            lib_size,
            trash_count,
            trash_size,
            running,
            queued,
            paused,
        ))
    })?;

    let (features_val, tone_mapper_val) = {
        let caps = state.jobs.capabilities.read().expect("caps lock");
        let feat = if caps.filters.is_empty() && caps.encoders.is_empty() {
            Value::Null
        } else {
            json!(caps.status_map())
        };
        let tm = if caps.tone_mapper.is_empty() {
            Value::Null
        } else {
            json!(caps.tone_mapper)
        };
        (feat, tm)
    };

    Ok(Json(json!({
        "version": VERSION,
        "ffmpeg_version": state.ffmpeg_version,
        "ffmpeg_features": features_val,
        "hdr_tone_mapper": tone_mapper_val,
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

async fn export_backup(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    let path = tokio::task::spawn_blocking(move || create_backup(&settings, None, "manual"))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::bad_request(&e, "backup_failed"))?;
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("backup.zip")
        .to_string();
    let bytes = tokio::fs::read(&path).await?;
    let _ = tokio::fs::remove_file(&path).await;

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"reelvault-{filename}\""))
    {
        headers.insert(CONTENT_DISPOSITION, cd);
    }
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn storage_status(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let snap = state
        .db
        .read(|conn| storage_snapshot(conn, &settings, &HashMap::new()))?;
    Ok(Json(snap))
}

#[derive(Deserialize)]
struct StoragePref {
    warning_mb: u64,
    warning_percent: u8,
}

async fn update_storage(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<StoragePref>,
) -> ApiResult<Json<Value>> {
    if body.warning_mb > 1_048_576 || body.warning_percent > 100 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "存储预警阈值无效",
        ));
    }
    let payload = json!({
        "storage_warning_mb": body.warning_mb,
        "storage_warning_percent": body.warning_percent,
    })
    .to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('storage', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    let settings = {
        let mut guard = state.settings.write().expect("settings lock");
        guard.storage_warning_mb = body.warning_mb;
        guard.storage_warning_percent = body.warning_percent;
        guard.clone()
    };
    let snap = state
        .db
        .read(|conn| storage_snapshot(conn, &settings, &HashMap::new()))?;
    Ok(Json(snap))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StorageEstimateBody {
    upload_sizes: Vec<i64>,
    storage_id: Option<String>,
}

async fn storage_estimate(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<StorageEstimateBody>,
) -> ApiResult<Json<Value>> {
    if body.upload_sizes.iter().any(|&s| s <= 0) {
        return Err(ApiError::bad_request("文件大小无效", "upload_size_invalid"));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let loc = body
        .storage_id
        .unwrap_or_else(|| settings.storage_default.clone());
    let mut reqs: HashMap<String, u64> = HashMap::new();
    for size in body.upload_sizes {
        for (k, v) in upload_requirements(size as u64, &loc, &settings) {
            *reqs.entry(k).or_insert(0) += v;
        }
    }
    let snap = state
        .db
        .read(|conn| storage_snapshot(conn, &settings, &reqs))?;
    Ok(Json(snap))
}

async fn import_now(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let importer = state.importer.clone();
    let imported = tokio::task::spawn_blocking(move || importer.scan(false))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(|e| ApiError::bad_request(&e, "import_failed"))?;
    Ok(Json(json!({ "imported": imported })))
}

async fn import_watch_status(State(state): State<AppState>, _auth: AuthUser) -> Json<Value> {
    Json(state.importer.status())
}

#[derive(Deserialize)]
struct ImportWatchPref {
    enabled: bool,
    #[serde(default = "default_stable")]
    stable_seconds: u64,
}

fn default_stable() -> u64 {
    10
}

async fn configure_import_watch(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<ImportWatchPref>,
) -> ApiResult<Json<Value>> {
    if !(2..=3600).contains(&body.stable_seconds) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "稳定等待秒数须在 2 到 3600 之间",
        ));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    if body.enabled {
        let Some(ref root) = settings.import_dir else {
            return Err(ApiError::bad_request(
                "未配置可用的导入目录 REELVAULT_IMPORT_DIR",
                "import_directory_unavailable",
            ));
        };
        if !root.is_dir() {
            return Err(ApiError::bad_request(
                "未配置可用的导入目录 REELVAULT_IMPORT_DIR",
                "import_directory_unavailable",
            ));
        }
        let canon = root.canonicalize().unwrap_or_else(|_| root.clone());
        let data_canon = settings
            .data_dir
            .canonicalize()
            .unwrap_or_else(|_| settings.data_dir.clone());
        if paths_overlap(&canon, &data_canon)
            || settings
                .storage_locations
                .values()
                .any(|r| paths_overlap(&canon, &r.path))
        {
            return Err(ApiError::bad_request(
                "导入目录不能位于 ReelVault 数据目录内",
                "import_directory_inside_data",
            ));
        }
    }
    let payload = json!({
        "enabled": body.enabled,
        "stable_seconds": body.stable_seconds,
    })
    .to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('import_watch', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    state.importer.configure(body.enabled, body.stable_seconds);
    Ok(Json(state.importer.status()))
}

async fn cleanup_preview(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let preview = state
        .db
        .read(|conn| Ok(inspect_cleanup(conn, &settings)))??;
    Ok(Json(
        serde_json::to_value(preview).map_err(ApiError::internal)?,
    ))
}

async fn cleanup_execute(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let result = state.db.write(|conn| Ok(run_cleanup(conn, &settings)))??;
    Ok(Json(
        serde_json::to_value(result).map_err(ApiError::internal)?,
    ))
}
