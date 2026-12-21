use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::{
    AppState,
    auth::AuthUser,
    error::{ApiError, ApiResult},
    library::index_letter,
    search_syntax::rename_query_tag,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/tags", get(list_tags).post(create_tag))
        .route("/api/tags/groups", get(list_groups).post(create_group))
        .route(
            "/api/tags/groups/{group_id}",
            patch(rename_group).delete(delete_group),
        )
        .route("/api/tags/{tag_id}", patch(update_tag).delete(delete_tag))
        .route("/api/tags/{tag_id}/merge", post(merge_tag))
}

#[derive(Serialize)]
struct TagResponse {
    id: i64,
    name: String,
    initial: String,
    color: Option<String>,
    group_id: Option<i64>,
    group_name: Option<String>,
    count: i64,
    trash_count: i64,
}

#[derive(Deserialize)]
struct NamedBody {
    name: String,
}

#[derive(Deserialize)]
struct TagCreateBody {
    name: String,
    color: Option<String>,
    group_id: Option<i64>,
}

#[derive(Deserialize)]
struct TagPatchBody {
    name: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    color: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    group_id: Option<Option<i64>>,
}

#[derive(Deserialize)]
struct MergeBody {
    target_id: i64,
}

fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn validate_color(color: Option<String>) -> ApiResult<Option<String>> {
    let Some(c) = color else {
        return Ok(None);
    };
    let bytes = c.as_bytes();
    if bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(c.to_ascii_lowercase()))
    } else {
        Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "颜色格式需为 #RRGGBB",
        ))
    }
}

fn load_tag(conn: &rusqlite::Connection, tag_id: i64) -> ApiResult<TagResponse> {
    let row = conn
        .query_row(
            "SELECT t.id, t.name, t.color, t.group_id, g.name
             FROM tags t LEFT JOIN tag_groups g ON g.id = t.group_id
             WHERE t.id = ?1",
            [tag_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| ApiError::not_found("标签不存在", "tag_not_found"))?;

    let (count, trash_count): (i64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN v.deleted_at IS NULL THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN v.deleted_at IS NOT NULL THEN 1 ELSE 0 END), 0)
         FROM video_tags vt JOIN videos v ON v.id = vt.video_id
         WHERE vt.tag_id = ?1",
        [tag_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    Ok(TagResponse {
        id: row.0,
        initial: index_letter(&row.1),
        name: row.1,
        color: row.2,
        group_id: row.3,
        group_name: row.4,
        count,
        trash_count,
    })
}

fn rewrite_saved_tags(
    conn: &rusqlite::Connection,
    old: &str,
    new: Option<&str>,
) -> rusqlite::Result<()> {
    if let Some(new_name) = new {
        let mut stmt = conn.prepare("SELECT id, filters FROM smart_folders")?;
        let folders: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, raw) in folders {
            if let Ok(mut val) = serde_json::from_str::<Value>(&raw)
                && let Some(obj) = val.as_object_mut()
            {
                let mut changed = false;
                if obj.get("tag").and_then(|v| v.as_str()) == Some(old) {
                    obj.insert("tag".to_string(), Value::String(new_name.to_string()));
                    changed = true;
                }
                if let Some(q) = obj.get("q").and_then(|v| v.as_str()) {
                    let next_q = rename_query_tag(q, old, new_name);
                    if next_q != q {
                        obj.insert("q".to_string(), Value::String(next_q));
                        changed = true;
                    }
                }
                if changed {
                    conn.execute(
                        "UPDATE smart_folders SET filters = ?1 WHERE id = ?2",
                        params![val.to_string(), id],
                    )?;
                }
            }
        }
    }

    let mut stmt = conn.prepare("SELECT id, tags FROM uploads")?;
    let uploads: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, raw) in uploads {
        if let Ok(tags) = serde_json::from_str::<Vec<String>>(&raw)
            && tags.iter().any(|t| t == old)
        {
            let mut next = Vec::new();
            for t in tags {
                let candidate = if t == old {
                    match new {
                        Some(n) => n.to_string(),
                        None => continue,
                    }
                } else {
                    t
                };
                if !next.contains(&candidate) {
                    next.push(candidate);
                }
            }
            conn.execute(
                "UPDATE uploads SET tags = ?1 WHERE id = ?2",
                params![
                    serde_json::to_string(&next).unwrap_or_else(|_| "[]".into()),
                    id
                ],
            )?;
        }
    }
    Ok(())
}

fn map_conflict(err: rusqlite::Error, is_group: bool) -> ApiError {
    if let rusqlite::Error::SqliteFailure(ref f, _) = err
        && f.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return if is_group {
            ApiError::conflict("同名标签分组已存在", "tag_group_name_conflict")
        } else {
            ApiError::conflict(
                "同名标签已存在，请选择其他名称或合并标签",
                "tag_name_conflict",
            )
        };
    }
    ApiError::from(err)
}

async fn list_tags(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<TagResponse>>> {
    let items = state.db.read(|conn| {
        let mut counts: HashMap<i64, (i64, i64)> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT vt.tag_id,
                    COALESCE(SUM(CASE WHEN v.deleted_at IS NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN v.deleted_at IS NOT NULL THEN 1 ELSE 0 END), 0)
                 FROM video_tags vt JOIN videos v ON v.id = vt.video_id
                 GROUP BY vt.tag_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (id, active, trash) = row?;
                counts.insert(id, (active, trash));
            }
        }
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.color, t.group_id, g.name
             FROM tags t LEFT JOIN tag_groups g ON g.id = t.group_id
             ORDER BY t.name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            let name: String = r.get(1)?;
            let (count, trash_count) = counts.get(&id).copied().unwrap_or((0, 0));
            Ok(TagResponse {
                id,
                initial: index_letter(&name),
                name,
                color: r.get(2)?,
                group_id: r.get(3)?,
                group_name: r.get(4)?,
                count,
                trash_count,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn list_groups(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut counts: HashMap<i64, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT group_id, COUNT(*) FROM tags WHERE group_id IS NOT NULL GROUP BY group_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (gid, c) = row?;
                counts.insert(gid, c);
            }
        }
        let mut stmt = conn.prepare("SELECT id, name FROM tag_groups ORDER BY name ASC")?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            let name: String = r.get(1)?;
            Ok(json!({ "id": id, "name": name, "count": counts.get(&id).copied().unwrap_or(0) }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn create_group(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<NamedBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "分组名称无效",
        ));
    }
    let id = state
        .db
        .write(|conn| {
            conn.execute("INSERT INTO tag_groups (name) VALUES (?1)", [&name])?;
            Ok(conn.last_insert_rowid())
        })
        .map_err(|e| map_conflict(e, true))?;
    Ok(Json(json!({ "id": id, "name": name, "count": 0 })))
}

async fn rename_group(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(group_id): Path<i64>,
    Json(body): Json<NamedBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "分组名称无效",
        ));
    }
    let updated = state
        .db
        .write(|conn| {
            conn.execute(
                "UPDATE tag_groups SET name = ?1 WHERE id = ?2",
                params![name, group_id],
            )
        })
        .map_err(|e| map_conflict(e, true))?;
    if updated == 0 {
        return Err(ApiError::not_found("标签分组不存在", "tag_group_not_found"));
    }
    Ok(Json(json!({ "id": group_id, "name": name })))
}

async fn delete_group(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(group_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .write(|conn| conn.execute("DELETE FROM tag_groups WHERE id = ?1", [group_id]))?;
    if deleted == 0 {
        return Err(ApiError::not_found("标签分组不存在", "tag_group_not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn create_tag(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<TagCreateBody>,
) -> ApiResult<Json<TagResponse>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "标签名称无效",
        ));
    }
    let color = validate_color(body.color)?;
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<TagResponse>> {
            if let Some(gid) = body.group_id {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tag_groups WHERE id = ?1)",
                    [gid],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Ok(Err(ApiError::not_found(
                        "标签分组不存在",
                        "tag_group_not_found",
                    )));
                }
            }
            if let Err(err) = conn.execute(
                "INSERT INTO tags (name, color, group_id) VALUES (?1, ?2, ?3)",
                params![name, color, body.group_id],
            ) {
                return Ok(Err(map_conflict(err, false)));
            }
            let id = conn.last_insert_rowid();
            Ok(load_tag(conn, id))
        })??;
    Ok(Json(res))
}

async fn update_tag(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(tag_id): Path<i64>,
    Json(body): Json<TagPatchBody>,
) -> ApiResult<Json<TagResponse>> {
    let next_color = match body.color {
        Some(c) => Some(validate_color(c)?),
        None => None,
    };
    let next_name = match body.name {
        Some(n) => {
            let t = n.trim().to_string();
            if t.is_empty() || t.chars().count() > 64 {
                return Err(ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation_error",
                    "标签名称无效",
                ));
            }
            Some(t)
        }
        None => None,
    };

    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<TagResponse>> {
            let current = match load_tag(conn, tag_id) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            let target_group = match body.group_id {
                Some(Some(gid)) => {
                    let exists: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM tag_groups WHERE id = ?1)",
                        [gid],
                        |r| r.get(0),
                    )?;
                    if !exists {
                        return Ok(Err(ApiError::not_found(
                            "标签分组不存在",
                            "tag_group_not_found",
                        )));
                    }
                    Some(gid)
                }
                Some(None) => None,
                None => current.group_id,
            };
            let final_name = next_name.clone().unwrap_or_else(|| current.name.clone());
            let final_color = next_color.unwrap_or(current.color);

            let tx = conn.transaction()?;
            if let Err(err) = tx.execute(
                "UPDATE tags SET name = ?1, color = ?2, group_id = ?3 WHERE id = ?4",
                params![final_name, final_color, target_group, tag_id],
            ) {
                return Ok(Err(map_conflict(err, false)));
            }
            if let Some(ref renamed) = next_name
                && renamed != &current.name
            {
                rewrite_saved_tags(&tx, &current.name, Some(renamed))?;
            }
            tx.commit()?;
            Ok(load_tag(conn, tag_id))
        })??;
    Ok(Json(res))
}

async fn merge_tag(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(tag_id): Path<i64>,
    Json(body): Json<MergeBody>,
) -> ApiResult<Json<Value>> {
    if tag_id == body.target_id {
        return Err(ApiError::bad_request(
            "不能将标签合并到自身",
            "tag_self_merge",
        ));
    }
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let source = match load_tag(conn, tag_id) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            let target = match load_tag(conn, body.target_id) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            let tx = conn.transaction()?;
            let updated: i64 = tx.query_row(
                "SELECT COUNT(*) FROM video_tags WHERE tag_id = ?1",
                [source.id],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO video_tags (video_id, tag_id)
             SELECT video_id, ?1 FROM video_tags WHERE tag_id = ?2",
                params![target.id, source.id],
            )?;
            rewrite_saved_tags(&tx, &source.name, Some(&target.name))?;
            tx.execute("DELETE FROM video_tags WHERE tag_id = ?1", [source.id])?;
            tx.execute("DELETE FROM tags WHERE id = ?1", [source.id])?;
            tx.commit()?;
            let refreshed = match load_tag(conn, target.id) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            Ok(Ok(json!({ "tag": refreshed, "updated": updated })))
        })??;
    Ok(Json(res))
}

async fn delete_tag(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(tag_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    state.db.write(|conn| -> rusqlite::Result<ApiResult<()>> {
        let tag = match load_tag(conn, tag_id) {
            Ok(t) => t,
            Err(e) => return Ok(Err(e)),
        };
        let tx = conn.transaction()?;
        rewrite_saved_tags(&tx, &tag.name, None)?;
        tx.execute("DELETE FROM video_tags WHERE tag_id = ?1", [tag_id])?;
        tx.execute("DELETE FROM tags WHERE id = ?1", [tag_id])?;
        tx.commit()?;
        Ok(Ok(()))
    })??;
    Ok(Json(json!({ "ok": true })))
}
