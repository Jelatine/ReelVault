use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/folders", get(list_folders).post(create_folder))
        .route(
            "/api/folders/{folder_id}",
            patch(update_folder).delete(delete_folder),
        )
}

#[derive(Serialize)]
struct FolderResponse {
    id: i64,
    name: String,
    parent_id: Option<i64>,
    count: i64,
}

#[derive(Deserialize)]
struct FolderBody {
    name: String,
    parent_id: Option<i64>,
}

#[derive(Deserialize)]
struct FolderPatch {
    name: Option<String>,
    parent_id: Option<i64>,
    #[serde(default)]
    move_folder: Option<bool>,
    #[serde(default, rename = "move")]
    move_flag: bool,
}

fn get_folder(
    conn: &rusqlite::Connection,
    folder_id: i64,
) -> ApiResult<(i64, String, Option<i64>)> {
    conn.query_row(
        "SELECT id, name, parent_id FROM folders WHERE id = ?1",
        [folder_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?
    .ok_or_else(|| ApiError::not_found("文件夹不存在", "folder_not_found"))
}

fn check_name_conflict(
    conn: &rusqlite::Connection,
    name: &str,
    parent_id: Option<i64>,
    exclude: Option<i64>,
) -> ApiResult<()> {
    let existing: Option<i64> = match parent_id {
        Some(pid) => conn
            .query_row(
                "SELECT id FROM folders WHERE name = ?1 AND parent_id = ?2 LIMIT 1",
                params![name, pid],
                |r| r.get(0),
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT id FROM folders WHERE name = ?1 AND parent_id IS NULL LIMIT 1",
                [name],
                |r| r.get(0),
            )
            .optional()?,
    };
    if let Some(id) = existing
        && Some(id) != exclude
    {
        return Err(ApiError::conflict(
            "同名文件夹已存在",
            "folder_name_conflict",
        ));
    }
    Ok(())
}

async fn list_folders(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<FolderResponse>>> {
    let items = state.db.read(|conn| {
        let mut counts: HashMap<Option<i64>, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT folder_id, COUNT(*) FROM videos WHERE deleted_at IS NULL GROUP BY folder_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (fid, cnt) = row?;
                counts.insert(fid, cnt);
            }
        }
        let mut stmt = conn.prepare("SELECT id, name, parent_id FROM folders ORDER BY name ASC")?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            Ok(FolderResponse {
                id,
                name: r.get(1)?,
                parent_id: r.get(2)?,
                count: *counts.get(&Some(id)).unwrap_or(&0),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn create_folder(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<FolderBody>,
) -> ApiResult<Json<FolderResponse>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "文件夹名称不能为空且不超过 255 字符",
        ));
    }
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<FolderResponse>> {
            if let Some(pid) = body.parent_id
                && let Err(e) = get_folder(conn, pid)
            {
                return Ok(Err(e));
            }
            if let Err(e) = check_name_conflict(conn, &name, body.parent_id, None) {
                return Ok(Err(e));
            }
            let now = format_sqlite_dt(Utc::now());
            conn.execute(
                "INSERT INTO folders (name, parent_id, created_at) VALUES (?1, ?2, ?3)",
                params![name, body.parent_id, now],
            )?;
            let id = conn.last_insert_rowid();
            Ok(Ok(FolderResponse {
                id,
                name,
                parent_id: body.parent_id,
                count: 0,
            }))
        })??;
    Ok(Json(res))
}

async fn update_folder(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(folder_id): Path<i64>,
    Json(body): Json<FolderPatch>,
) -> ApiResult<Json<FolderResponse>> {
    let should_move = body.move_flag || body.move_folder.unwrap_or(false);
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<FolderResponse>> {
            let (_, cur_name, mut parent_id) = match get_folder(conn, folder_id) {
                Ok(f) => f,
                Err(e) => return Ok(Err(e)),
            };
            if should_move {
                let mut cursor = body.parent_id;
                while let Some(cid) = cursor {
                    if cid == folder_id {
                        return Ok(Err(ApiError::bad_request(
                            "不能移动到自身或子文件夹",
                            "folder_cycle",
                        )));
                    }
                    cursor = match get_folder(conn, cid) {
                        Ok((_, _, p)) => p,
                        Err(e) => return Ok(Err(e)),
                    };
                }
                parent_id = body.parent_id;
            }
            let next_name = match body.name {
                Some(n) => {
                    let t = n.trim().to_string();
                    if t.is_empty() || t.chars().count() > 255 {
                        return Ok(Err(ApiError::new(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "validation_error",
                            "文件夹名称不能为空",
                        )));
                    }
                    t
                }
                None => cur_name,
            };
            if let Err(e) = check_name_conflict(conn, &next_name, parent_id, Some(folder_id)) {
                return Ok(Err(e));
            }
            conn.execute(
                "UPDATE folders SET name = ?1, parent_id = ?2 WHERE id = ?3",
                params![next_name, parent_id, folder_id],
            )?;
            Ok(Ok(FolderResponse {
                id: folder_id,
                name: next_name,
                parent_id,
                count: 0,
            }))
        })??;
    Ok(Json(res))
}

async fn delete_folder(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(folder_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    state.db.write(|conn| -> rusqlite::Result<ApiResult<()>> {
        let (_, _, parent_id) = match get_folder(conn, folder_id) {
            Ok(f) => f,
            Err(e) => return Ok(Err(e)),
        };
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE folders SET parent_id = ?1 WHERE parent_id = ?2",
            params![parent_id, folder_id],
        )?;
        tx.execute(
            "UPDATE videos SET folder_id = ?1 WHERE folder_id = ?2",
            params![parent_id, folder_id],
        )?;
        tx.execute("DELETE FROM folders WHERE id = ?1", [folder_id])?;
        tx.commit()?;
        Ok(Ok(()))
    })??;
    Ok(Json(json!({ "ok": true })))
}
