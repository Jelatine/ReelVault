use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

use crate::{
    AppState,
    auth::AuthUser,
    config::Settings,
    error::ApiResult,
    library::{VIDEO_SELECT_COLS, VideoRow, get_video},
};

pub fn router() -> Router<AppState> {
    Router::new().route("/api/videos/{video_id}/history", get(history))
}

fn sources_of(video: &VideoRow) -> Vec<Value> {
    if let Some(arr) = video.edit_sources.as_array()
        && !arr.is_empty()
    {
        return arr.clone();
    }
    if let Some(params) = &video.edit_params
        && let Some(ids) = params.get("video_ids").and_then(|v| v.as_array())
    {
        return ids
            .iter()
            .filter_map(|v| v.as_str())
            .map(|id| json!({ "id": id, "title": id }))
            .collect();
    }
    if let Some(src_id) = &video.source_video_id {
        return vec![json!({ "id": src_id, "title": src_id })];
    }
    Vec::new()
}

fn source_state(
    source: &Value,
    conn: &rusqlite::Connection,
    settings: &Settings,
) -> rusqlite::Result<Value> {
    let src_id = source.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let src_file_path = source.get("file_path").and_then(|v| v.as_str());
    let src_size = source.get("size").and_then(|v| v.as_i64());
    let src_title = source
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(src_id);

    let sql = format!("SELECT {VIDEO_SELECT_COLS} FROM videos WHERE id = ?1");
    let mut video = conn
        .query_row(&sql, [src_id], VideoRow::from_row)
        .optional()?;

    if let Some(fp) = src_file_path
        && video.as_ref().is_none_or(|v| v.file_path != fp)
        && let Some(sz) = src_size
    {
        let fallback_sql = format!(
            "SELECT {VIDEO_SELECT_COLS} FROM videos WHERE file_path = ?1 AND size = ?2 LIMIT 1"
        );
        if let Some(saved) = conn
            .query_row(&fallback_sql, params![fp, sz], VideoRow::from_row)
            .optional()?
        {
            video = Some(saved);
        }
    }

    let reason: Option<&str> = match &video {
        None => Some("源视频已彻底删除"),
        Some(v) => {
            if src_file_path.is_none() {
                Some("旧记录未保存源文件版本")
            } else if Some(v.file_path.as_str()) != src_file_path || Some(v.size) != src_size {
                Some("源文件版本已变化")
            } else if v.status != "ready" {
                Some("源视频尚未就绪")
            } else if !settings.resolve_media_path(&v.file_path).is_file() {
                Some("源文件缺失")
            } else if let Some(expected_sha) = source.get("cover_sha256").and_then(|v| v.as_str()) {
                let cover = settings.derived_dir().join(&v.id).join("poster.jpg");
                match std::fs::read(&cover) {
                    Ok(bytes) if hex::encode(Sha256::digest(&bytes)) == expected_sha => None,
                    _ => Some("源封面已变化或缺失"),
                }
            } else {
                None
            }
        }
    };

    Ok(json!({
        "id": video.as_ref().map(|v| v.id.as_str()).unwrap_or(src_id),
        "title": src_title,
        "exists": video.is_some(),
        "deleted": video.as_ref().is_some_and(|v| v.deleted_at.is_some()),
        "available": reason.is_none(),
        "reason": reason,
    }))
}

async fn history(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let first = match get_video(conn, &video_id, true) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            let mut pending = VecDeque::from([first]);
            let mut seen = HashSet::new();
            let mut nodes = Vec::new();

            while let Some(video) = pending.pop_front() {
                if seen.len() >= 1000 {
                    pending.push_front(video);
                    break;
                }
                if !seen.insert(video.id.clone()) {
                    continue;
                }
                let raw_sources = sources_of(&video);
                let mut sources = Vec::with_capacity(raw_sources.len());
                for s in &raw_sources {
                    sources.push(source_state(s, conn, &settings)?);
                }
                let asset_error = if video
                    .edit_params
                    .as_ref()
                    .and_then(|p| p.get("op"))
                    .and_then(|v| v.as_str())
                    == Some("subtitle")
                {
                    Some("该编辑类型已停用")
                } else {
                    None
                };
                let can_recreate = video.edit_params.is_some()
                    && !sources.is_empty()
                    && sources
                        .iter()
                        .all(|s| s.get("available").and_then(|v| v.as_bool()) == Some(true))
                    && asset_error.is_none();

                for s in &sources {
                    if let Some(pid) = s.get("id").and_then(|v| v.as_str())
                        && !seen.contains(pid)
                        && let Ok(parent) = get_video(conn, pid, true)
                    {
                        pending.push_back(parent);
                    }
                }

                nodes.push(json!({
                    "id": video.id,
                    "title": video.title,
                    "deleted": video.deleted_at.is_some(),
                    "edit": video.edit_params,
                    "asset_error": asset_error,
                    "sources": sources,
                    "can_recreate": can_recreate,
                }));
            }

            Ok(Ok(json!({
                "nodes": nodes,
                "truncated": !pending.is_empty(),
            })))
        })??;
    Ok(Json(res))
}
