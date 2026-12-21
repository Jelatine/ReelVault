use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    error::{ApiError, ApiResult},
    library::{
        VIDEO_SELECT_COLS, VideoRow, delete_video_files, folder_exists, get_video,
        load_tags_for_videos, normalize_pinyin_query, parse_iso_utc, set_video_tags, stream_path,
        video_json, videos_json,
    },
    search_syntax::{SearchFilter, auto_group_sql, parse_search},
    streaming::{guess_video_mime, stream_file_response},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/videos", get(list_videos))
        .route("/api/videos/batch", post(batch_videos))
        .route("/api/trash/empty", post(empty_trash))
        .route(
            "/api/videos/{video_id}",
            get(video_detail).patch(update_video).delete(delete_video),
        )
        .route("/api/videos/{video_id}/metadata", patch(edit_metadata))
        .route("/api/videos/{video_id}/restore", post(restore_video))
        .route("/api/videos/{video_id}/playlist", get(folder_playlist))
        .route("/api/videos/{video_id}/local-stream", post(local_stream))
        .route(
            "/api/videos/{video_id}/stream",
            get(stream_video).layer(axum::middleware::from_fn(log_stream)),
        )
        .route("/api/videos/{video_id}/download", get(download_video))
        .route("/api/videos/{video_id}/{name}", get(derived_file))
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ListVideosQuery {
    pub q: String,
    pub folder: String,
    pub tag: Option<String>,
    pub trash: bool,
    pub rating_min: i64,
    pub favorite: Option<bool>,
    pub duration_min: Option<f64>,
    pub duration_max: Option<f64>,
    pub size_min: Option<i64>,
    pub size_max: Option<i64>,
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub format: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub captured_after: Option<String>,
    pub captured_before: Option<String>,
    pub auto: Option<String>,
    pub include_children: bool,
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn query_videos(conn: &rusqlite::Connection, q: &ListVideosQuery) -> ApiResult<Value> {
    let page = q.page.unwrap_or(1).max(1);
    let page_size = q.page_size.unwrap_or(48).clamp(1, 500);
    let folder = if q.folder.is_empty() {
        "all"
    } else {
        q.folder.as_str()
    };
    let order = match q.order.as_deref() {
        Some("asc") => "ASC",
        _ => "DESC",
    };
    let sort = q.sort.as_deref().unwrap_or_else(|| {
        if q.q.trim().is_empty() {
            "captured"
        } else {
            "relevance"
        }
    });

    let parsed = parse_search(&q.q)?;
    let terms = parsed.terms;

    if let (Some(lo), Some(hi)) = (q.duration_min, q.duration_max)
        && lo > hi
    {
        return Err(ApiError::bad_request(
            "筛选范围的下限不能超过上限",
            "filter_range_invalid",
        ));
    }
    if let (Some(lo), Some(hi)) = (q.size_min, q.size_max)
        && lo > hi
    {
        return Err(ApiError::bad_request(
            "筛选范围的下限不能超过上限",
            "filter_range_invalid",
        ));
    }

    let parse_dt_bound = |raw: &Option<String>| -> ApiResult<Option<String>> {
        match raw.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(s) => {
                let dt = parse_iso_utc(s).ok_or_else(|| {
                    ApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "validation_error",
                        "日期格式无效",
                    )
                })?;
                Ok(Some(format_sqlite_dt(dt)))
            }
            None => Ok(None),
        }
    };
    let created_after = parse_dt_bound(&q.created_after)?;
    let created_before = parse_dt_bound(&q.created_before)?;
    let captured_after = parse_dt_bound(&q.captured_after)?;
    let captured_before = parse_dt_bound(&q.captured_before)?;
    if let (Some(lo), Some(hi)) = (&created_after, &created_before)
        && lo > hi
    {
        return Err(ApiError::bad_request(
            "筛选范围的下限不能超过上限",
            "filter_range_invalid",
        ));
    }
    if let (Some(lo), Some(hi)) = (&captured_after, &captured_before)
        && lo > hi
    {
        return Err(ApiError::bad_request(
            "筛选范围的下限不能超过上限",
            "filter_range_invalid",
        ));
    }

    let mut joins = String::new();
    let mut wheres: Vec<String> = Vec::new();
    let mut sql_params: Vec<SqlValue> = Vec::new();

    if q.trash {
        wheres.push("videos.deleted_at IS NOT NULL".to_string());
    } else {
        wheres.push("videos.deleted_at IS NULL".to_string());
    }
    if q.rating_min > 0 {
        wheres.push("videos.rating >= ?".to_string());
        sql_params.push(SqlValue::Integer(q.rating_min));
    }
    if let Some(fav) = q.favorite {
        wheres.push("videos.favorite = ?".to_string());
        sql_params.push(SqlValue::Integer(if fav { 1 } else { 0 }));
    }

    for filter in &parsed.filters {
        match filter {
            SearchFilter::Tag(name) => {
                wheres.push(
                    "EXISTS (SELECT 1 FROM video_tags vt JOIN tags t ON t.id = vt.tag_id WHERE vt.video_id = videos.id AND t.name = ?)"
                        .to_string(),
                );
                sql_params.push(SqlValue::Text(name.clone()));
            }
            SearchFilter::Rating(op, val) => {
                wheres.push(format!("videos.rating {} ?", op.as_sql()));
                sql_params.push(SqlValue::Real(*val));
            }
            SearchFilter::Duration(op, val) => {
                wheres.push(format!("videos.duration {} ?", op.as_sql()));
                sql_params.push(SqlValue::Real(*val));
            }
        }
    }

    if let Some(auto_key) = q.auto.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("videos.status = 'ready'".to_string());
        wheres.push("videos.deleted_at IS NULL".to_string());
        let cond = auto_group_sql(auto_key, &mut sql_params)?;
        wheres.push(cond);
    }

    if let Some(v) = q.duration_min {
        wheres.push("videos.duration >= ?".to_string());
        sql_params.push(SqlValue::Real(v));
    }
    if let Some(v) = q.duration_max {
        wheres.push("videos.duration <= ?".to_string());
        sql_params.push(SqlValue::Real(v));
    }
    if let Some(v) = q.size_min {
        wheres.push("videos.size >= ?".to_string());
        sql_params.push(SqlValue::Integer(v));
    }
    if let Some(v) = q.size_max {
        wheres.push("videos.size <= ?".to_string());
        sql_params.push(SqlValue::Integer(v));
    }
    if let Some(v) = created_after {
        wheres.push("videos.created_at >= ?".to_string());
        sql_params.push(SqlValue::Text(v));
    }
    if let Some(v) = created_before {
        wheres.push("videos.created_at <= ?".to_string());
        sql_params.push(SqlValue::Text(v));
    }
    if let Some(v) = captured_after {
        wheres.push("videos.captured_at >= ?".to_string());
        sql_params.push(SqlValue::Text(v));
    }
    if let Some(v) = captured_before {
        wheres.push("videos.captured_at <= ?".to_string());
        sql_params.push(SqlValue::Text(v));
    }

    if let Some(res) = q.resolution.as_deref().filter(|s| !s.is_empty()) {
        match res {
            "4k" => wheres.push("MIN(videos.width, videos.height) >= 2160".to_string()),
            "1080p" => wheres.push("MIN(videos.width, videos.height) >= 1080".to_string()),
            "720p" => wheres.push("MIN(videos.width, videos.height) >= 720".to_string()),
            "portrait" => wheres.push("videos.height > videos.width".to_string()),
            "landscape" => wheres.push("videos.width > videos.height".to_string()),
            _ => {}
        }
    }
    if let Some(codec) = q.codec.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("videos.video_codec = ?".to_string());
        sql_params.push(SqlValue::Text(codec.to_string()));
    }
    if let Some(fmt) = q.format.as_deref().filter(|s| !s.is_empty()) {
        wheres.push("videos.container = ?".to_string());
        sql_params.push(SqlValue::Text(fmt.to_string()));
    }

    if folder == "root" {
        wheres.push("videos.folder_id IS NULL".to_string());
    } else if folder != "all" {
        let fid: i64 = folder
            .parse()
            .map_err(|_| ApiError::bad_request("无效的文件夹", "folder_not_found"))?;
        if q.include_children {
            wheres.push(
                "videos.folder_id IN (
                    WITH RECURSIVE desc_folders(id) AS (
                        SELECT id FROM folders WHERE id = ?
                        UNION ALL
                        SELECT f.id FROM folders f JOIN desc_folders d ON f.parent_id = d.id
                    ) SELECT id FROM desc_folders
                )"
                .to_string(),
            );
            sql_params.push(SqlValue::Integer(fid));
        } else {
            wheres.push("videos.folder_id = ?".to_string());
            sql_params.push(SqlValue::Integer(fid));
        }
    }

    if let Some(tag) = q.tag.as_deref().filter(|s| !s.is_empty()) {
        wheres.push(
            "EXISTS (SELECT 1 FROM video_tags vt JOIN tags t ON t.id = vt.tag_id WHERE vt.video_id = videos.id AND t.name = ?)"
                .to_string(),
        );
        sql_params.push(SqlValue::Text(tag.to_string()));
    }

    let mut has_match = false;
    let normalized_terms: Vec<(String, Option<String>)> = terms
        .iter()
        .map(|t| (t.clone(), normalize_pinyin_query(t)))
        .collect();

    if !normalized_terms.is_empty() {
        joins.push_str(" JOIN video_search ON video_search.video_id = videos.id");
        let mut long_exprs = Vec::new();
        let mut short_terms = Vec::new();
        for (term, phonetic) in &normalized_terms {
            if term.chars().count() >= 3 && phonetic.as_ref().is_none_or(|p| p.len() >= 3) {
                let quoted = format!("\"{}\"", term.replace('"', "\"\""));
                let mut expr = format!("{{title description original_name tags}}:{quoted}");
                if let Some(p) = phonetic {
                    expr = format!("({expr} OR {{title_pinyin title_initials}}:\"{p}\")");
                }
                long_exprs.push(expr);
            } else {
                short_terms.push((term.clone(), phonetic.clone()));
            }
        }
        if !long_exprs.is_empty() {
            wheres.push("video_search MATCH ?".to_string());
            sql_params.push(SqlValue::Text(long_exprs.join(" AND ")));
            has_match = true;
        }
        for (term, phonetic) in short_terms {
            let pat = format!("%{}%", escape_like(&term));
            let mut ors = vec![
                "video_search.title LIKE ? ESCAPE '\\'".to_string(),
                "video_search.description LIKE ? ESCAPE '\\'".to_string(),
                "video_search.original_name LIKE ? ESCAPE '\\'".to_string(),
                "video_search.tags LIKE ? ESCAPE '\\'".to_string(),
            ];
            for _ in 0..4 {
                sql_params.push(SqlValue::Text(pat.clone()));
            }
            if let Some(p) = phonetic {
                let p_pat = format!("%{p}%");
                ors.push("video_search.title_pinyin LIKE ?".to_string());
                ors.push("video_search.title_initials LIKE ?".to_string());
                sql_params.push(SqlValue::Text(p_pat.clone()));
                sql_params.push(SqlValue::Text(p_pat));
            }
            wheres.push(format!("({})", ors.join(" OR ")));
        }
    }

    let where_clause = wheres.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM videos{joins} WHERE {where_clause}");
    let total: i64 = conn.query_row(&count_sql, params_from_iter(sql_params.iter()), |r| {
        r.get(0)
    })?;

    let order_clause = if sort == "relevance" && has_match {
        "bm25(video_search, 0, 8, 1, 3, 4, 2, 1) ASC, videos.id ASC".to_string()
    } else {
        let col = match sort {
            "created" => "videos.created_at",
            "captured" | "relevance" => "COALESCE(videos.captured_at, videos.created_at)",
            "updated" => "videos.updated_at",
            "title" => "videos.title",
            "size" => "videos.size",
            "duration" => "videos.duration",
            "rating" => "videos.rating",
            "favorite" => "videos.favorite",
            _ => "COALESCE(videos.captured_at, videos.created_at)",
        };
        format!("{col} {order}, videos.id ASC")
    };

    let offset = (page - 1) * page_size;
    let extra_select = if has_match {
        ", snippet(video_search, -1, '', '', '…', 32)"
    } else {
        ""
    };
    let list_sql = format!(
        "SELECT {VIDEO_SELECT_COLS}{extra_select} FROM videos{joins} WHERE {where_clause} ORDER BY {order_clause} LIMIT ? OFFSET ?"
    );
    let mut query_params = sql_params;
    query_params.push(SqlValue::Integer(page_size));
    query_params.push(SqlValue::Integer(offset));

    let mut stmt = conn.prepare(&list_sql)?;
    let rows_with_excerpt: Vec<(VideoRow, Option<String>)> = stmt
        .query_map(params_from_iter(query_params.iter()), |r| {
            let v = VideoRow::from_row(r)?;
            let excerpt: Option<String> = if has_match { r.get(37)? } else { None };
            Ok((v, excerpt))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let ids: Vec<String> = rows_with_excerpt
        .iter()
        .map(|(v, _)| v.id.clone())
        .collect();
    let mut tags_map = load_tags_for_videos(conn, &ids)?;

    let mut items = Vec::with_capacity(rows_with_excerpt.len());
    for (v, fts_excerpt) in rows_with_excerpt {
        let vtags = tags_map.remove(&v.id).unwrap_or_default();
        let mut obj = v.to_json(vtags.clone());
        if !terms.is_empty()
            && let Some(map) = obj.as_object_mut()
        {
            if let Some(ex) = fts_excerpt {
                map.insert("search_excerpt".to_string(), Value::String(ex));
            } else {
                let fields = [
                    v.title.as_str(),
                    &vtags.join(" "),
                    v.original_name.as_str(),
                    v.description.as_str(),
                ];
                let mut matched_literal = false;
                for field in fields {
                    let lower_f = field.to_lowercase();
                    if let Some(pos) = terms
                        .iter()
                        .filter_map(|t| lower_f.find(&t.to_lowercase()))
                        .min()
                    {
                        matched_literal = true;
                        let char_start = field[..pos].chars().count().saturating_sub(30);
                        let slice: String = field.chars().skip(char_start).take(120).collect();
                        let prefix = if char_start > 0 { "…" } else { "" };
                        map.insert(
                            "search_excerpt".to_string(),
                            Value::String(format!("{prefix}{slice}")),
                        );
                        break;
                    }
                }
                if !matched_literal {
                    map.insert("search_excerpt".to_string(), Value::String(v.title.clone()));
                    map.insert("search_pinyin".to_string(), Value::Bool(true));
                }
            }
        }
        items.push(obj);
    }

    Ok(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "search_terms": terms,
    }))
}

async fn list_videos(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(query): Query<ListVideosQuery>,
) -> ApiResult<Json<Value>> {
    let res = state.db.read(|conn| Ok(query_videos(conn, &query)))??;
    Ok(Json(res))
}

async fn video_detail(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<Value>> {
            match get_video(conn, &video_id, true) {
                Ok(v) => Ok(Ok(video_json(conn, &v)?)),
                Err(e) => Ok(Err(e)),
            }
        })??;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct VideoPatch {
    rating: Option<i64>,
    favorite: Option<bool>,
    title: Option<String>,
    description: Option<String>,
    folder_id: Option<i64>,
    #[serde(default, rename = "move")]
    move_flag: bool,
    tags: Option<Vec<String>>,
}

async fn update_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Json(body): Json<VideoPatch>,
) -> ApiResult<Json<Value>> {
    if let Some(r) = body.rating
        && !(0..=5).contains(&r)
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "评分须在 0 到 5 之间",
        ));
    }
    if let Some(ref t) = body.title {
        let trimmed = t.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 255 {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_error",
                "标题无效",
            ));
        }
    }
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let mut video = match get_video(conn, &video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        if body.move_flag && !folder_exists(conn, body.folder_id)? {
            return Ok(Err(ApiError::bad_request("文件夹不存在", "folder_not_found")));
        }
        if let Some(r) = body.rating {
            video.rating = r;
        }
        if let Some(f) = body.favorite {
            video.favorite = f;
        }
        if let Some(t) = body.title {
            video.title = t.trim().to_string();
        }
        if let Some(d) = body.description {
            video.description = d;
        }
        if body.move_flag {
            video.folder_id = body.folder_id;
        }
        let now = format_sqlite_dt(Utc::now());
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE videos SET title = ?1, description = ?2, rating = ?3, favorite = ?4, folder_id = ?5, updated_at = ?6 WHERE id = ?7",
            params![video.title, video.description, video.rating, video.favorite, video.folder_id, now, video.id],
        )?;
        if let Some(ref tags) = body.tags {
            set_video_tags(&tx, &video.id, tags)?;
        }
        tx.commit()?;
        let refreshed = match get_video(conn, &video.id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(video_json(conn, &refreshed)?))
    })??;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct MetadataPatch {
    captured_at: Option<Value>,
    device_make: Option<Value>,
    device_model: Option<Value>,
    gps: Option<Value>,
    custom_fields: Option<HashMap<String, String>>,
    #[serde(default)]
    reset: bool,
}

async fn edit_metadata(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Json(body): Json<MetadataPatch>,
) -> ApiResult<Json<Value>> {
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let video = match get_video(conn, &video_id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let mut overrides = if body.reset {
            Map::new()
        } else {
            video.metadata_overrides.clone()
        };
        let mut captured_at = video.captured_at.clone();
        if body.reset {
            let src = crate::library::source_metadata(&video.meta);
            captured_at = src
                .get("captured_at")
                .and_then(|v| v.as_str())
                .and_then(parse_iso_utc)
                .map(format_sqlite_dt);
        }
        if let Some(val) = body.captured_at {
            if val.is_null() {
                overrides.insert("captured_at".to_string(), Value::Null);
                captured_at = None;
            } else if let Some(s) = val.as_str()
                && let Some(dt) = parse_iso_utc(s)
            {
                overrides.insert("captured_at".to_string(), Value::String(dt.to_rfc3339()));
                captured_at = Some(format_sqlite_dt(dt));
            }
        }
        if let Some(val) = body.device_make {
            overrides.insert("device_make".to_string(), val);
        }
        if let Some(val) = body.device_model {
            overrides.insert("device_model".to_string(), val);
        }
        if let Some(val) = body.gps {
            overrides.insert("gps".to_string(), val);
        }
        let custom = if body.reset {
            json!({})
        } else if let Some(cf) = body.custom_fields {
            serde_json::to_value(cf).unwrap_or_else(|_| json!({}))
        } else {
            video.custom_fields.clone()
        };
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "UPDATE videos SET captured_at = ?1, metadata_overrides = ?2, custom_fields = ?3, updated_at = ?4 WHERE id = ?5",
            params![captured_at, Value::Object(overrides).to_string(), custom.to_string(), now, video.id],
        )?;
        let refreshed = match get_video(conn, &video.id, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(video_json(conn, &refreshed)?))
    })??;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    permanent: bool,
}

async fn delete_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    state.db.write(|conn| -> rusqlite::Result<ApiResult<()>> {
        let video = match get_video(conn, &video_id, true) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        if query.permanent || video.deleted_at.is_some() {
            delete_video_files(&settings, &video);
            conn.execute("DELETE FROM videos WHERE id = ?1", [&video.id])?;
        } else {
            let now = format_sqlite_dt(Utc::now());
            conn.execute(
                "UPDATE videos SET deleted_at = ?1 WHERE id = ?2",
                params![now, video.id],
            )?;
        }
        Ok(Ok(()))
    })??;
    Ok(Json(json!({ "ok": true })))
}

async fn restore_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let video = match get_video(conn, &video_id, true) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            let fid = if folder_exists(conn, video.folder_id)? {
                video.folder_id
            } else {
                None
            };
            conn.execute(
                "UPDATE videos SET deleted_at = NULL, folder_id = ?1 WHERE id = ?2",
                params![fid, video.id],
            )?;
            let refreshed = match get_video(conn, &video.id, false) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            Ok(Ok(video_json(conn, &refreshed)?))
        })??;
    Ok(Json(res))
}

async fn empty_trash(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let deleted = state.db.write(|conn| {
        let sql = format!("SELECT {VIDEO_SELECT_COLS} FROM videos WHERE deleted_at IS NOT NULL");
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<VideoRow> = stmt
            .query_map([], VideoRow::from_row)?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let count = rows.len();
        for v in &rows {
            delete_video_files(&settings, v);
            conn.execute("DELETE FROM videos WHERE id = ?1", [&v.id])?;
        }
        Ok(count)
    })?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct BatchBody {
    ids: Vec<String>,
    action: String,
    folder_id: Option<i64>,
    #[serde(default)]
    tags: Vec<String>,
}

async fn batch_videos(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<BatchBody>,
) -> ApiResult<Json<Value>> {
    if body.ids.is_empty() || body.ids.len() > 1000 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "批量操作视频数量无效",
        ));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let updated = state
        .db
        .write(|conn| -> rusqlite::Result<ApiResult<usize>> {
            if body.action == "move" && !folder_exists(conn, body.folder_id)? {
                return Ok(Err(ApiError::bad_request(
                    "文件夹不存在",
                    "folder_not_found",
                )));
            }
            let placeholders = vec!["?"; body.ids.len()].join(",");
            let sql =
                format!("SELECT {VIDEO_SELECT_COLS} FROM videos WHERE id IN ({placeholders})");
            let mut stmt = conn.prepare(&sql)?;
            let rows: Vec<VideoRow> = stmt
                .query_map(params_from_iter(body.ids.iter()), VideoRow::from_row)?
                .collect::<rusqlite::Result<_>>()?;
            drop(stmt);

            let now = format_sqlite_dt(Utc::now());
            let tx = conn.transaction()?;
            for v in &rows {
                match body.action.as_str() {
                    "move" => {
                        tx.execute(
                            "UPDATE videos SET folder_id = ?1 WHERE id = ?2",
                            params![body.folder_id, v.id],
                        )?;
                    }
                    "delete" => {
                        if v.deleted_at.is_none() {
                            tx.execute(
                                "UPDATE videos SET deleted_at = ?1 WHERE id = ?2",
                                params![now, v.id],
                            )?;
                        }
                    }
                    "restore" => {
                        tx.execute("UPDATE videos SET deleted_at = NULL WHERE id = ?1", [&v.id])?;
                    }
                    "purge" => {
                        delete_video_files(&settings, v);
                        tx.execute("DELETE FROM videos WHERE id = ?1", [&v.id])?;
                    }
                    "add_tags" => {
                        let mut cur = load_tags_for_videos(&tx, std::slice::from_ref(&v.id))?
                            .remove(&v.id)
                            .unwrap_or_default();
                        cur.extend(body.tags.iter().cloned());
                        set_video_tags(&tx, &v.id, &cur)?;
                    }
                    "remove_tags" => {
                        let cur = load_tags_for_videos(&tx, std::slice::from_ref(&v.id))?
                            .remove(&v.id)
                            .unwrap_or_default();
                        let next: Vec<String> =
                            cur.into_iter().filter(|t| !body.tags.contains(t)).collect();
                        set_video_tags(&tx, &v.id, &next)?;
                    }
                    _ => {
                        return Ok(Err(ApiError::new(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "validation_error",
                            "不支持的批量操作",
                        )));
                    }
                }
            }
            tx.commit()?;
            Ok(Ok(rows.len()))
        })??;
    Ok(Json(json!({ "updated": updated })))
}

async fn folder_playlist(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let res = state
        .db
        .read(|conn| -> rusqlite::Result<ApiResult<Value>> {
            let video = match get_video(conn, &video_id, false) {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            };
            let folder_name: String = match video.folder_id {
                Some(fid) => conn
                    .query_row("SELECT name FROM folders WHERE id = ?1", [fid], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .unwrap_or_else(|| "未分类".to_string()),
                None => "未分类".to_string(),
            };
            let rows: Vec<VideoRow> = match video.folder_id {
                Some(fid) => {
                    let sql = format!(
                        "SELECT {VIDEO_SELECT_COLS} FROM videos
                     WHERE folder_id = ?1 AND status = 'ready' AND deleted_at IS NULL
                     ORDER BY created_at ASC, id ASC"
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    stmt.query_map([fid], VideoRow::from_row)?
                        .collect::<rusqlite::Result<_>>()?
                }
                None => {
                    let sql = format!(
                        "SELECT {VIDEO_SELECT_COLS} FROM videos
                     WHERE folder_id IS NULL AND status = 'ready' AND deleted_at IS NULL
                     ORDER BY created_at ASC, id ASC"
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    stmt.query_map([], VideoRow::from_row)?
                        .collect::<rusqlite::Result<_>>()?
                }
            };
            let items = videos_json(conn, &rows)?;
            Ok(Ok(json!({ "name": folder_name, "items": items })))
        })??;
    Ok(Json(res))
}

/// Native Rust Axum already streams `/stream` directly at native speed, so no separate
/// loopback media subprocess URL is needed; returning `{ url: null }` lets Player.tsx use `/stream` directly.
async fn local_stream(_auth: AuthUser) -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (headers, Json(json!({ "url": Value::Null })))
}

#[derive(Deserialize)]
struct StreamQuery {
    codec: Option<String>,
}

async fn log_stream(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let start = std::time::Instant::now();
    tracing::info!(id, method = %req.method(), path = req.uri().path(), range = ?req.headers().get("range"), "stream request");
    let response = next.run(req).await;
    tracing::info!(id, status = response.status().as_u16(), range = ?response.headers().get("content-range"), elapsed_ms = start.elapsed().as_millis(), "stream headers ready");
    response
}

async fn stream_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    Query(query): Query<StreamQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    // Both SQLite and filesystem probes in stream_path can block on slow storage.
    let path = tokio::task::spawn_blocking(move || -> ApiResult<_> {
        let video = state
            .db
            .read(|conn| Ok(get_video(conn, &video_id, true)))??;
        Ok(stream_path(
            &settings,
            &video,
            query.codec.as_deref() == Some("hevc"),
        ))
    })
    .await
    .map_err(ApiError::internal)??;
    let mime = guess_video_mime(&path);
    stream_file_response(&path, &headers, mime, "private", None, true).await
}

async fn download_video(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(video_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, &video_id, true)))??;
    let path = settings.resolve_media_path(&video.file_path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let filename = format!("{}{}", video.title, ext);
    let mime = guess_video_mime(&path);
    stream_file_response(&path, &headers, mime, "private", Some(&filename), false).await
}

async fn derived_file(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path((video_id, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (media_type, filename) = match name.as_str() {
        "poster.jpg" => ("image/jpeg", "poster.jpg"),
        "preview.mp4" => ("video/mp4", "preview.mp4"),
        "sprite.jpg" => ("image/jpeg", "sprite.jpg"),
        "thumbnails.vtt" => ("text/vtt; charset=utf-8", "thumbnails.vtt"),
        "waveform.json" => ("application/json", "waveform.json"),
        _ => return Err(ApiError::not_found("Not Found", "derived_file_not_found")),
    };
    if video_id.len() != 32 || !video_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ApiError::not_found("Not Found", "derived_file_not_found"));
    }
    let path = state
        .settings
        .read()
        .expect("settings lock")
        .derived_dir()
        .join(&video_id)
        .join(filename);
    if !path.is_file() {
        return Err(ApiError::not_found("文件尚未生成", "derived_file_pending"));
    }
    if filename == "poster.jpg" {
        let bytes = tokio::fs::read(&path).await?;
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(CONTENT_TYPE, HeaderValue::from_static(media_type));
        resp_headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
        return Ok((StatusCode::OK, resp_headers, bytes).into_response());
    }
    stream_file_response(
        &path,
        &headers,
        media_type,
        "private, max-age=31536000, immutable",
        None,
        false,
    )
    .await
}
