use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get},
};
use chrono::Utc;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt, parse_sqlite_dt},
    error::{ApiError, ApiResult},
    library::normalize_pinyin_query,
    search_syntax::parse_search,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/search/recent",
            get(recent).post(remember).delete(clear_recent),
        )
        .route("/api/search/recent/{search_id}", delete(forget))
        .route("/api/search/suggestions", get(suggestions))
}

#[derive(Deserialize)]
struct SearchBody {
    query: String,
}

#[derive(Deserialize)]
struct SuggestQuery {
    #[serde(default)]
    q: String,
}

fn escaped_like(value: &str) -> String {
    format!(
        "%{}%",
        value
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

async fn recent(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<Vec<Value>>> {
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, \"query\", used_at FROM recent_searches
             WHERE user_id = ?1 ORDER BY used_at DESC, id DESC LIMIT 20",
        )?;
        let rows = stmt.query_map([auth.user_id], |r| {
            let used: String = r.get(2)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "query": r.get::<_, String>(1)?,
                "used_at": parse_sqlite_dt(&used).to_rfc3339(),
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn remember(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<SearchBody>,
) -> ApiResult<Json<Value>> {
    let q = body.query.trim().to_string();
    if q.is_empty() {
        return Err(ApiError::bad_request(
            "搜索内容不能为空",
            "search_query_empty",
        ));
    }
    if q.chars().count() > 512 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "搜索内容不能超过 512 字符",
        ));
    }
    parse_search(&q)?;

    let now = Utc::now();
    let now_s = format_sqlite_dt(now);
    let item = state.db.write(|conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO recent_searches (user_id, \"query\", used_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(user_id, \"query\") DO UPDATE SET used_at = excluded.used_at",
            params![auth.user_id, q, now_s],
        )?;
        let id: i64 = tx.query_row(
            "SELECT id FROM recent_searches WHERE user_id = ?1 AND \"query\" = ?2",
            params![auth.user_id, q],
            |r| r.get(0),
        )?;
        tx.execute(
            "DELETE FROM recent_searches WHERE user_id = ?1 AND id NOT IN (
                SELECT id FROM recent_searches WHERE user_id = ?1
                ORDER BY used_at DESC, id DESC LIMIT 20
             )",
            [auth.user_id],
        )?;
        tx.commit()?;
        Ok(json!({
            "id": id,
            "query": q,
            "used_at": now.to_rfc3339(),
        }))
    })?;
    Ok(Json(item))
}

async fn clear_recent(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<Value>> {
    state.db.write(|conn| {
        conn.execute(
            "DELETE FROM recent_searches WHERE user_id = ?1",
            [auth.user_id],
        )?;
        Ok(())
    })?;
    Ok(Json(json!({ "ok": true })))
}

async fn forget(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(search_id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let deleted = state.db.write(|conn| {
        conn.execute(
            "DELETE FROM recent_searches WHERE id = ?1 AND user_id = ?2",
            params![search_id, auth.user_id],
        )
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found(
            "最近搜索不存在",
            "recent_search_not_found",
        ));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn suggestions(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(query): Query<SuggestQuery>,
) -> ApiResult<Json<Value>> {
    let term = query.q.trim().to_string();
    if term.is_empty() {
        return Ok(Json(json!({ "videos": [], "tags": [], "folders": [] })));
    }
    let phonetic = normalize_pinyin_query(&term);
    let like_term = escaped_like(&term.to_lowercase());

    let res = state.db.read(|conn| {
        let videos: Vec<Value> =
            if term.chars().count() >= 3 && phonetic.as_ref().is_none_or(|p| p.len() >= 3) {
                let mut expr = format!("title:\"{}\"", term.replace('"', "\"\""));
                if let Some(ref p) = phonetic {
                    expr = format!("({expr} OR {{title_pinyin title_initials}}:\"{p}\")");
                }
                let mut stmt = conn.prepare(
                    "SELECT v.id, v.title, (reelvault_casefold(v.title) LIKE ?1 ESCAPE '\\') AS lit
                 FROM videos v JOIN video_search vs ON vs.video_id = v.id
                 WHERE v.deleted_at IS NULL AND v.status = 'ready' AND video_search MATCH ?2
                 ORDER BY lit DESC, v.title ASC, v.id ASC LIMIT 6",
                )?;
                stmt.query_map(params![like_term, expr], |r| {
                    Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)? }))
                })?
                .collect::<rusqlite::Result<_>>()?
            } else if let Some(ref p) = phonetic {
                let p_like = format!("%{p}%");
                let mut stmt = conn.prepare(
                    "SELECT v.id, v.title, (reelvault_casefold(v.title) LIKE ?1 ESCAPE '\\') AS lit
                 FROM videos v JOIN video_search vs ON vs.video_id = v.id
                 WHERE v.deleted_at IS NULL AND v.status = 'ready'
                   AND (reelvault_casefold(v.title) LIKE ?1 ESCAPE '\\'
                        OR vs.title_pinyin LIKE ?2 OR vs.title_initials LIKE ?2)
                 ORDER BY lit DESC, v.title ASC, v.id ASC LIMIT 6",
                )?;
                stmt.query_map(params![like_term, p_like], |r| {
                    Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)? }))
                })?
                .collect::<rusqlite::Result<_>>()?
            } else {
                let mut stmt = conn.prepare(
                    "SELECT v.id, v.title FROM videos v
                 WHERE v.deleted_at IS NULL AND v.status = 'ready'
                   AND reelvault_casefold(v.title) LIKE ?1 ESCAPE '\\'
                 ORDER BY v.title ASC, v.id ASC LIMIT 6",
                )?;
                stmt.query_map([&like_term], |r| {
                    Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)? }))
                })?
                .collect::<rusqlite::Result<_>>()?
            };

        let tags: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, name FROM tags
                 WHERE reelvault_casefold(name) LIKE ?1 ESCAPE '\\'
                 ORDER BY name ASC, id ASC LIMIT 6",
            )?;
            stmt.query_map([&like_term], |r| {
                Ok(json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)? }))
            })?
            .collect::<rusqlite::Result<_>>()?
        };

        let folders: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, name, parent_id FROM folders
                 WHERE reelvault_casefold(name) LIKE ?1 ESCAPE '\\'
                 ORDER BY name ASC, id ASC LIMIT 6",
            )?;
            stmt.query_map([&like_term], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "parent_id": r.get::<_, Option<i64>>(2)?,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?
        };

        Ok(json!({ "videos": videos, "tags": tags, "folders": folders }))
    })?;
    Ok(Json(res))
}
