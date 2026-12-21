//! Edit submission, batch edit, edit presets CRUD, and edit-history replay (`/recreate`).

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
use std::collections::HashSet;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
    library::get_video,
    media::ops::{EditOp, OutputOptions},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/edit-presets", get(list_presets).post(create_preset))
        .route(
            "/api/edit-presets/{preset_id}",
            put(update_preset).delete(delete_preset),
        )
        .route("/api/videos/{video_id}/edit", post(submit_edit))
        .route("/api/jobs/batch", post(batch_edit))
        .route(
            "/api/videos/{video_id}/recreate",
            post(recreate_from_history),
        )
}

#[derive(Deserialize)]
struct PresetBody {
    name: String,
    edit: EditOp,
}

#[derive(Deserialize)]
struct EditBody {
    edit: EditOp,
    #[serde(default)]
    output: OutputOptions,
    #[serde(default = "default_priority")]
    priority: i64,
}

#[derive(Deserialize)]
struct BatchEditBody {
    video_ids: Vec<String>,
    edit: Option<EditOp>,
    preset_id: Option<i64>,
    #[serde(default)]
    output: OutputOptions,
    #[serde(default = "default_priority")]
    priority: i64,
}

fn default_priority() -> i64 {
    1
}

fn validate_edit_sources(state: &AppState, ids: &[String]) -> ApiResult<()> {
    state.db.read(|conn| -> rusqlite::Result<ApiResult<()>> {
        for vid in ids {
            let v = match get_video(conn, vid, false) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            if v.status == "error" {
                return Ok(Err(ApiError::bad_request(
                    &format!("视频「{}」无法处理", v.title),
                    "video_unprocessable",
                )
                .with_param("title", v.title)));
            }
        }
        Ok(Ok(()))
    })?
}

async fn list_presets(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare("SELECT id, name, edit FROM edit_presets ORDER BY name ASC")?;
        let mut out = Vec::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (id, name, raw) = row?;
            let edit: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            if edit.get("op").and_then(|v| v.as_str()) == Some("subtitle") {
                continue;
            }
            out.push(json!({ "id": id, "name": name, "edit": edit }));
        }
        Ok(out)
    })?;
    Ok(Json(items))
}

async fn create_preset(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<PresetBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "预设名称无效",
        ));
    }
    if body.edit.is_multi_source() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "此操作涉及多个源视频，请在对应编辑器中设置",
        ));
    }
    body.edit
        .validate()
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_error", e))?;
    let edit_val = serde_json::to_value(&body.edit).map_err(ApiError::internal)?;
    let now = format_sqlite_dt(Utc::now());
    let id = state
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO edit_presets (name, edit, created_at) VALUES (?1, ?2, ?3)",
                params![name, edit_val.to_string(), now],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .map_err(|err| {
            if let rusqlite::Error::SqliteFailure(ref f, _) = err
                && f.code == rusqlite::ErrorCode::ConstraintViolation
            {
                ApiError::conflict("同名预设已存在", "preset_name_conflict")
            } else {
                ApiError::from(err)
            }
        })?;
    Ok(Json(json!({ "id": id, "name": name, "edit": edit_val })))
}

async fn update_preset(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(preset_id): Path<i64>,
    Json(body): Json<PresetBody>,
) -> ApiResult<Json<Value>> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 128 || body.edit.is_multi_source() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "预设参数无效",
        ));
    }
    body.edit
        .validate()
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_error", e))?;
    let edit_val = serde_json::to_value(&body.edit).map_err(ApiError::internal)?;
    let updated = state
        .db
        .write(|conn| {
            conn.execute(
                "UPDATE edit_presets SET name = ?1, edit = ?2 WHERE id = ?3",
                params![name, edit_val.to_string(), preset_id],
            )
        })
        .map_err(|err| {
            if let rusqlite::Error::SqliteFailure(ref f, _) = err
                && f.code == rusqlite::ErrorCode::ConstraintViolation
            {
                ApiError::conflict("同名预设已存在", "preset_name_conflict")
            } else {
                ApiError::from(err)
            }
        })?;
    if updated == 0 {
        return Err(ApiError::not_found("预设不存在", "preset_not_found"));
    }
    Ok(Json(
        json!({ "id": preset_id, "name": name, "edit": edit_val }),
    ))
}

async fn delete_preset(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(preset_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let deleted = state
        .db
        .write(|conn| conn.execute("DELETE FROM edit_presets WHERE id = ?1", [preset_id]))?;
    if deleted == 0 {
        return Err(ApiError::not_found("预设不存在", "preset_not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn submit_edit(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Json(mut body): Json<EditBody>,
) -> ApiResult<Json<Value>> {
    body.edit
        .validate()
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_error", e))?;
    if body.edit.is_download_only() && body.output.mode == "replace" {
        return Err(ApiError::bad_request(
            "动图为下载文件，不能替换原视频",
            "animation_cannot_replace",
        ));
    }
    if matches!(body.edit, EditOp::Composite { .. }) && body.output.mode == "replace" {
        return Err(ApiError::bad_request(
            "多源拼接必须另存为新视频",
            "composite_must_save_as",
        ));
    }

    let ids = match &mut body.edit {
        EditOp::Merge { video_ids, .. } | EditOp::Composite { video_ids, .. } => {
            if !video_ids.contains(&video_id) {
                video_ids.insert(0, video_id.clone());
            }
            video_ids.clone()
        }
        _ => vec![video_id],
    };
    validate_edit_sources(&state, &ids)?;

    let params_val = json!({
        "edit": serde_json::to_value(&body.edit).map_err(ApiError::internal)?,
        "output": serde_json::to_value(&body.output).map_err(ApiError::internal)?,
    });
    let job = state.jobs.submit(
        "edit",
        params_val,
        ids,
        body.priority.clamp(0, 2),
        "排队等待编辑",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn batch_edit(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<BatchEditBody>,
) -> ApiResult<Json<Vec<Value>>> {
    if body.video_ids.is_empty() || body.video_ids.len() > 1000 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "视频数量无效",
        ));
    }
    let edit = match (body.edit, body.preset_id) {
        (Some(e), None) => e,
        (None, Some(pid)) => {
            let raw: Option<String> = state.db.read(|conn| {
                conn.query_row("SELECT edit FROM edit_presets WHERE id = ?1", [pid], |r| {
                    r.get(0)
                })
                .optional()
            })?;
            let Some(raw) = raw else {
                return Err(ApiError::not_found("预设不存在", "preset_not_found"));
            };
            serde_json::from_str::<EditOp>(&raw)
                .map_err(|_| ApiError::not_found("预设不存在", "preset_not_found"))?
        }
        _ => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_error",
                "请提供编辑参数或选择一个预设",
            ));
        }
    };
    edit.validate()
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_error", e))?;
    if edit.is_multi_source() {
        return Err(ApiError::bad_request(
            "多源操作不能用于每视频独立批处理",
            "batch_multi_source_unsupported",
        ));
    }
    if edit.is_download_only() && body.output.mode == "replace" {
        return Err(ApiError::bad_request(
            "动图为下载文件，不能替换原视频",
            "animation_cannot_replace",
        ));
    }

    let mut seen = HashSet::new();
    let ids: Vec<String> = body
        .video_ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    validate_edit_sources(&state, &ids)?;

    let edit_val = serde_json::to_value(&edit).map_err(ApiError::internal)?;
    let out_val = serde_json::to_value(&body.output).map_err(ApiError::internal)?;
    let mut submitted = Vec::with_capacity(ids.len());
    for vid in ids {
        let job = state.jobs.submit(
            "edit",
            json!({ "edit": edit_val, "output": out_val }),
            vec![vid],
            body.priority.clamp(0, 2),
            "批量编辑排队中",
        )?;
        let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
        submitted.push(desc);
    }
    Ok(Json(submitted))
}

async fn recreate_from_history(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, true)))??;
    let Some(edit_val) = video.edit_params else {
        return Err(ApiError::bad_request(
            "该视频没有可重新生成的编辑记录",
            "history_missing",
        ));
    };
    let edit: EditOp = serde_json::from_value(edit_val.clone())
        .map_err(|_| ApiError::bad_request("该编辑记录不再受支持", "history_missing"))?;
    let source_ids: Vec<String> = video
        .edit_sources
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .or_else(|| video.source_video_id.map(|id| vec![id]))
        .ok_or_else(|| {
            ApiError::bad_request("该视频没有可重新生成的编辑记录", "history_missing")
        })?;

    let job = state.jobs.submit(
        "edit",
        json!({
            "edit": serde_json::to_value(&edit).map_err(ApiError::internal)?,
            "output": { "mode": "new" },
            "history_replay": true,
        }),
        source_ids,
        1,
        "按历史参数重新生成",
    )?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}
