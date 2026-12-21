use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
    library::{VIDEO_SELECT_COLS, VideoRow, videos_json},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/collections",
            get(list_collections).post(create_collection),
        )
        .route(
            "/api/collections/{collection_id}",
            get(collection_detail)
                .put(update_collection)
                .delete(delete_collection),
        )
        .route("/api/collections/{collection_id}/items", post(add_items))
        .route(
            "/api/collections/{collection_id}/items/{video_id}",
            delete(remove_item),
        )
        .route("/api/collections/{collection_id}/order", put(reorder))
}

#[derive(Deserialize)]
struct CollectionCreate {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    video_ids: Vec<String>,
}

#[derive(Deserialize)]
struct CollectionUpdate {
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct MembersBody {
    video_ids: Vec<String>,
}

fn get_collection(conn: &rusqlite::Connection, id: i64) -> ApiResult<(i64, String, String)> {
    conn.query_row(
        "SELECT id, name, description FROM collections WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("合集不存在", "collection_not_found"))
}

fn collection_detail_json(conn: &rusqlite::Connection, id: i64) -> ApiResult<Value> {
    let (cid, name, description) = get_collection(conn, id)?;
    let sql = format!(
        "SELECT {VIDEO_SELECT_COLS} FROM videos
         JOIN collection_items ci ON ci.video_id = videos.id
         WHERE ci.collection_id = ?1 AND videos.deleted_at IS NULL
         ORDER BY ci.position ASC, ci.video_id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<VideoRow> = stmt
        .query_map([cid], VideoRow::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    let items = videos_json(conn, &rows)?;
    Ok(json!({
        "id": cid,
        "name": name,
        "description": description,
        "count": items.len(),
        "items": items,
    }))
}

fn dedup(ids: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

async fn list_collections(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut counts: HashMap<i64, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT ci.collection_id, COUNT(*)
                 FROM collection_items ci JOIN videos v ON v.id = ci.video_id
                 WHERE v.deleted_at IS NULL
                 GROUP BY ci.collection_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (id, c) = row?;
                counts.insert(id, c);
            }
        }
        let mut stmt =
            conn.prepare("SELECT id, name, description FROM collections ORDER BY name ASC")?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            Ok(json!({
                "id": id,
                "name": r.get::<_, String>(1)?,
                "description": r.get::<_, String>(2)?,
                "count": counts.get(&id).copied().unwrap_or(0),
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn create_collection(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<CollectionCreate>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 || body.description.chars().count() > 10_000 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "合集名称或描述无效",
        ));
    }
    let ids = dedup(body.video_ids);
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        if !ids.is_empty() {
            let placeholders = vec!["?"; ids.len()].join(",");
            let sql = format!("SELECT COUNT(*) FROM videos WHERE id IN ({placeholders}) AND deleted_at IS NULL");
            let found: i64 = conn.query_row(&sql, rusqlite::params_from_iter(ids.iter()), |r| r.get(0))?;
            if found as usize != ids.len() {
                return Ok(Err(ApiError::not_found("部分视频不存在或已删除", "collection_videos_missing")));
            }
        }
        let tx = conn.transaction()?;
        let now = format_sqlite_dt(Utc::now());
        if let Err(err) = tx.execute(
            "INSERT INTO collections (name, description, created_at) VALUES (?1, ?2, ?3)",
            params![name, body.description, now],
        ) {
            if let rusqlite::Error::SqliteFailure(ref f, _) = err
                && f.code == rusqlite::ErrorCode::ConstraintViolation
            {
                return Ok(Err(ApiError::conflict("同名合集已存在", "collection_name_conflict")));
            }
            return Err(err);
        }
        let cid = tx.last_insert_rowid();
        for (idx, vid) in ids.iter().enumerate() {
            tx.execute(
                "INSERT INTO collection_items (collection_id, video_id, position) VALUES (?1, ?2, ?3)",
                params![cid, vid, idx as i64],
            )?;
        }
        tx.commit()?;
        Ok(collection_detail_json(conn, cid))
    })??;
    Ok(Json(res))
}

async fn collection_detail(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(collection_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .read(|conn| Ok(collection_detail_json(conn, collection_id)))??;
    Ok(Json(res))
}

async fn update_collection(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(collection_id): Path<i64>,
    Json(body): Json<CollectionUpdate>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "合集名称无效",
        ));
    }
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<Value>> {
            if let Err(e) = get_collection(conn, collection_id) {
                return Ok(Err(e));
            }
            if let Err(err) = conn.execute(
                "UPDATE collections SET name = ?1, description = ?2 WHERE id = ?3",
                params![name, body.description, collection_id],
            ) {
                if let rusqlite::Error::SqliteFailure(ref f, _) = err
                    && f.code == rusqlite::ErrorCode::ConstraintViolation
                {
                    return Ok(Err(ApiError::conflict(
                        "同名合集已存在或合集内容已变化，请刷新后重试",
                        "collection_conflict",
                    )));
                }
                return Err(err);
            }
            Ok(collection_detail_json(conn, collection_id))
        })??;
    Ok(Json(res))
}

async fn delete_collection(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(collection_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .write(|conn| conn.execute("DELETE FROM collections WHERE id = ?1", [collection_id]))?;
    if deleted == 0 {
        return Err(ApiError::not_found("合集不存在", "collection_not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn add_items(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(collection_id): Path<i64>,
    Json(body): Json<MembersBody>,
) -> ApiResult<Json<Value>> {
    let ids = dedup(body.video_ids);
    if ids.is_empty() || ids.len() > 1000 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "视频列表无效",
        ));
    }
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        if let Err(e) = get_collection(conn, collection_id) {
            return Ok(Err(e));
        }
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT COUNT(*) FROM videos WHERE id IN ({placeholders}) AND deleted_at IS NULL");
        let found: i64 = conn.query_row(&sql, rusqlite::params_from_iter(ids.iter()), |r| r.get(0))?;
        if found as usize != ids.len() {
            return Ok(Err(ApiError::not_found("部分视频不存在或已删除", "collection_videos_missing")));
        }
        let max_pos: Option<i64> = conn.query_row(
            "SELECT MAX(position) FROM collection_items WHERE collection_id = ?1",
            [collection_id],
            |r| r.get(0),
        )?;
        let start_pos = max_pos.map(|m| m + 1).unwrap_or(0);
        let tx = conn.transaction()?;
        for (pos, vid) in (start_pos..).zip(ids) {
            tx.execute(
                "INSERT OR IGNORE INTO collection_items (collection_id, video_id, position) VALUES (?1, ?2, ?3)",
                params![collection_id, vid, pos],
            )?;
        }
        tx.commit()?;
        Ok(collection_detail_json(conn, collection_id))
    })??;
    Ok(Json(res))
}

async fn remove_item(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path((collection_id, video_id)): Path<(i64, String)>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<Value>> {
            if let Err(e) = get_collection(conn, collection_id) {
                return Ok(Err(e));
            }
            conn.execute(
                "DELETE FROM collection_items WHERE collection_id = ?1 AND video_id = ?2",
                params![collection_id, video_id],
            )?;
            Ok(collection_detail_json(conn, collection_id))
        })??;
    Ok(Json(res))
}

async fn reorder(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(collection_id): Path<i64>,
    Json(body): Json<MembersBody>,
) -> ApiResult<Json<Value>> {
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        if let Err(e) = get_collection(conn, collection_id) {
            return Ok(Err(e));
        }
        let mut stmt = conn.prepare(
            "SELECT ci.video_id, v.deleted_at IS NULL
             FROM collection_items ci JOIN videos v ON v.id = ci.video_id
             WHERE ci.collection_id = ?1
             ORDER BY ci.position ASC",
        )?;
        let rows: Vec<(String, bool)> = stmt
            .query_map([collection_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let visible: HashSet<&String> = rows.iter().filter(|(_, v)| *v).map(|(id, _)| id).collect();
        let req_set: HashSet<&String> = body.video_ids.iter().collect();
        if req_set.len() != body.video_ids.len() || req_set != visible {
            return Ok(Err(ApiError::conflict(
                "排序必须包含全部当前可见成员，请刷新后重试",
                "collection_order_changed",
            )));
        }
        let hidden: Vec<String> = rows.into_iter().filter(|(_, v)| !*v).map(|(id, _)| id).collect();
        let tx = conn.transaction()?;
        for (idx, vid) in body.video_ids.iter().chain(hidden.iter()).enumerate() {
            tx.execute(
                "UPDATE collection_items SET position = ?1 WHERE collection_id = ?2 AND video_id = ?3",
                params![idx as i64, collection_id, vid],
            )?;
        }
        tx.commit()?;
        Ok(collection_detail_json(conn, collection_id))
    })??;
    Ok(Json(res))
}
