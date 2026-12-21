use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, patch, put},
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

use crate::{
    AppState,
    auth::AuthUser,
    config::{Settings, StorageRoot},
    error::{ApiError, ApiResult},
    locations::{describe_locations, library_root, paths_overlap, register_root},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/system/locations",
            get(list_locations).post(add_location),
        )
        .route("/api/system/locations/default", put(set_default))
        .route(
            "/api/system/locations/{location_id}",
            patch(update_location).delete(remove_location),
        )
}

#[derive(Deserialize)]
struct LocationBody {
    name: String,
    path: String,
}

#[derive(Deserialize)]
struct DefaultBody {
    location_id: String,
}

fn persist_locations(conn: &rusqlite::Connection, settings: &Settings) -> rusqlite::Result<()> {
    let payload = json!({
        "storage_locations": settings.storage_locations,
        "storage_default": settings.storage_default,
    })
    .to_string();
    conn.execute(
        "INSERT INTO runtime_settings (\"key\", value) VALUES ('storage_locations', ?1)
         ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
        params![payload],
    )?;
    Ok(())
}

async fn list_locations(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.read(|conn| describe_locations(conn, &settings))?;
    Ok(Json(res))
}

async fn add_location(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<LocationBody>,
) -> ApiResult<Json<Value>> {
    let mut updated = state.settings.read().expect("settings lock").clone();
    if updated.storage_locations.len() >= 32 {
        return Err(ApiError::bad_request(
            "最多支持 32 个附加存储位置",
            "storage_location_limit",
        ));
    }
    let (id, root) = register_root(&updated, &PathBuf::from(&body.path), &body.name)
        .map_err(|e| ApiError::bad_request(&e, "storage_location_invalid"))?;
    updated.storage_locations.insert(id, root);

    let res = state.db.write(|conn| {
        persist_locations(conn, &updated)?;
        describe_locations(conn, &updated)
    })?;
    {
        let mut guard = state.settings.write().expect("settings lock");
        guard.storage_locations = updated.storage_locations;
        guard.storage_default = updated.storage_default;
    }
    Ok(Json(res))
}

async fn update_location(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(location_id): Path<String>,
    Json(body): Json<LocationBody>,
) -> ApiResult<Json<Value>> {
    let mut updated = state.settings.read().expect("settings lock").clone();
    if !updated.storage_locations.contains_key(&location_id) {
        return Err(ApiError::not_found(
            "存储位置不存在",
            "storage_location_not_found",
        ));
    }
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(ApiError::bad_request(
            "存储位置名称无效",
            "storage_location_invalid",
        ));
    }
    let candidate = PathBuf::from(&body.path);
    let meta = std::fs::symlink_metadata(&candidate)
        .map_err(|_| ApiError::bad_request("请选择已存在的绝对目录", "storage_location_invalid"))?;
    if !candidate.is_absolute() || meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ApiError::bad_request(
            "请选择已存在的绝对目录",
            "storage_location_invalid",
        ));
    }
    let resolved = candidate
        .canonicalize()
        .map_err(|_| ApiError::bad_request("请选择已存在的绝对目录", "storage_location_invalid"))?;
    let data_canon = updated
        .data_dir
        .canonicalize()
        .unwrap_or_else(|_| updated.data_dir.clone());
    if paths_overlap(&resolved, &data_canon)
        || updated
            .storage_locations
            .iter()
            .filter(|(k, _)| k.as_str() != location_id)
            .any(|(_, r)| paths_overlap(&resolved, &r.path))
    {
        return Err(ApiError::bad_request(
            "存储目录不能重叠或包含主数据目录",
            "storage_location_invalid",
        ));
    }

    updated.storage_locations.insert(
        location_id.clone(),
        StorageRoot {
            name,
            path: resolved,
        },
    );
    if library_root(&updated, &location_id).is_err() {
        return Err(ApiError::bad_request(
            "挂载目录的存储标识不匹配，未改变配置",
            "storage_location_identity_mismatch",
        ));
    }

    let res = state.db.write(|conn| {
        persist_locations(conn, &updated)?;
        describe_locations(conn, &updated)
    })?;
    {
        let mut guard = state.settings.write().expect("settings lock");
        guard.storage_locations = updated.storage_locations;
    }
    Ok(Json(res))
}

async fn set_default(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<DefaultBody>,
) -> ApiResult<Json<Value>> {
    let mut updated = state.settings.read().expect("settings lock").clone();
    library_root(&updated, &body.location_id)?;
    updated.storage_default = body.location_id;

    let res = state.db.write(|conn| {
        persist_locations(conn, &updated)?;
        describe_locations(conn, &updated)
    })?;
    state
        .settings
        .write()
        .expect("settings lock")
        .storage_default = updated.storage_default;
    Ok(Json(res))
}

async fn remove_location(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(location_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut updated = state.settings.read().expect("settings lock").clone();
    if !updated.storage_locations.contains_key(&location_id) {
        return Err(ApiError::not_found(
            "存储位置不存在",
            "storage_location_not_found",
        ));
    }
    let prefix = format!("volumes/{location_id}/%");
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let has_video: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM videos WHERE file_path LIKE ?1)",
                [&prefix],
                |r| r.get(0),
            )?;
            let has_upload: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM uploads WHERE storage_id = ?1)",
                [&location_id],
                |r| r.get(0),
            )?;
            if has_video || has_upload {
                return Ok(Err(ApiError::conflict(
                    "存储位置仍有视频或未完成任务，不能移除",
                    "storage_location_in_use",
                )));
            }
            updated.storage_locations.remove(&location_id);
            if updated.storage_default == location_id {
                updated.storage_default = "local".to_string();
            }
            persist_locations(conn, &updated)?;
            Ok(Ok(describe_locations(conn, &updated)?))
        })??;
    {
        let mut guard = state.settings.write().expect("settings lock");
        guard.storage_locations = updated.storage_locations;
        guard.storage_default = updated.storage_default;
    }
    Ok(Json(res))
}
