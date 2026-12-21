use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
    routes::videos::{ListVideosQuery, query_videos},
    search_syntax::{parse_auto_group, parse_search},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/smart-folders",
            get(list_smart_folders).post(create_smart_folder),
        )
        .route(
            "/api/smart-folders/{folder_id}",
            patch(update_smart_folder).delete(delete_smart_folder),
        )
        .route("/api/smart-folders/{folder_id}/videos", get(folder_videos))
}

#[derive(Deserialize)]
struct SmartFolderBody {
    name: String,
    filters: Value,
}

#[derive(Deserialize)]
struct SmartFolderPatch {
    name: Option<String>,
    filters: Option<Value>,
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<i64>,
    page_size: Option<i64>,
}

fn validate_filters(filters: &Value) -> ApiResult<()> {
    let Some(obj) = filters.as_object() else {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "筛选条件无效",
        ));
    };
    if let Some(q) = obj.get("q").and_then(|v| v.as_str()) {
        if q.chars().count() > 512 {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_error",
                "搜索词过长",
            ));
        }
        parse_search(q)?;
    }
    if let Some(auto) = obj.get("auto").and_then(|v| v.as_str())
        && !auto.is_empty()
    {
        parse_auto_group(auto)?;
    }
    Ok(())
}

fn map_conflict(err: rusqlite::Error) -> ApiError {
    if let rusqlite::Error::SqliteFailure(ref f, _) = err
        && f.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return ApiError::conflict("同名智能文件夹已存在", "smart_folder_name_conflict");
    }
    ApiError::from(err)
}

async fn list_smart_folders(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, filters FROM smart_folders WHERE user_id = ?1 ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([auth.user_id], |r| {
            let raw: String = r.get(2)?;
            let filters: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "name": r.get::<_, String>(1)?,
                "filters": filters,
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn create_smart_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<SmartFolderBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "名称无效",
        ));
    }
    validate_filters(&body.filters)?;
    let now = format_sqlite_dt(Utc::now());
    let id = state
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO smart_folders (user_id, name, filters, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![auth.user_id, name, body.filters.to_string(), now],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .map_err(map_conflict)?;
    Ok(Json(
        json!({ "id": id, "name": name, "filters": body.filters }),
    ))
}

async fn update_smart_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(folder_id): Path<i64>,
    Json(body): Json<SmartFolderPatch>,
) -> ApiResult<Json<Value>> {
    if let Some(ref f) = body.filters {
        validate_filters(f)?;
    }
    let next_name = match body.name {
        Some(n) => {
            let t = n.trim().to_string();
            if t.is_empty() || t.chars().count() > 128 {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation_error",
                    "名称无效",
                ));
            }
            Some(t)
        }
        None => None,
    };
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT name, filters FROM smart_folders WHERE id = ?1 AND user_id = ?2",
                params![folder_id, auth.user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((cur_name, cur_filters_raw)) = existing else {
            return Ok(Err(ApiError::not_found("智能文件夹不存在", "smart_folder_not_found")));
        };
        let final_name = next_name.unwrap_or(cur_name);
        let final_filters: Value = body
            .filters
            .unwrap_or_else(|| serde_json::from_str(&cur_filters_raw).unwrap_or_else(|_| json!({})));
        let now = format_sqlite_dt(Utc::now());
        if let Err(err) = conn.execute(
            "UPDATE smart_folders SET name = ?1, filters = ?2, updated_at = ?3 WHERE id = ?4 AND user_id = ?5",
            params![final_name, final_filters.to_string(), now, folder_id, auth.user_id],
        ) {
            return Ok(Err(map_conflict(err)));
        }
        Ok(Ok(json!({ "id": folder_id, "name": final_name, "filters": final_filters })))
    })??;
    Ok(Json(res))
}

async fn delete_smart_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(folder_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let deleted = state.db.write(|conn| {
        conn.execute(
            "DELETE FROM smart_folders WHERE id = ?1 AND user_id = ?2",
            params![folder_id, auth.user_id],
        )
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found(
            "智能文件夹不存在",
            "smart_folder_not_found",
        ));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn folder_videos(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(folder_id): Path<i64>,
    Query(paging): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT filters FROM smart_folders WHERE id = ?1 AND user_id = ?2",
                    params![folder_id, auth.user_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(raw) = raw else {
                return Ok(Err(ApiError::not_found(
                    "智能文件夹不存在",
                    "smart_folder_not_found",
                )));
            };
            let mut q: ListVideosQuery = serde_json::from_str(&raw).unwrap_or_default();
            q.trash = false;
            q.page = paging.page;
            q.page_size = paging.page_size;
            Ok(query_videos(conn, &q))
        })??;
    Ok(Json(res))
}
