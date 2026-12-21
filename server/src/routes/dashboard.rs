use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, header::CACHE_CONTROL},
    response::IntoResponse,
    routing::get,
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::{AuthUser, parse_sqlite_dt},
    error::ApiResult,
    library::{VIDEO_SELECT_COLS, VideoRow, load_tags_for_videos, videos_json},
};

pub fn router() -> Router<AppState> {
    Router::new().route("/api/dashboard", get(dashboard))
}

#[derive(Deserialize)]
struct DashboardQuery {
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    8
}

async fn dashboard(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<DashboardQuery>,
) -> ApiResult<impl IntoResponse> {
    let limit = query.limit.clamp(1, 24);
    let data_dir = state
        .settings
        .read()
        .expect("settings lock")
        .data_dir
        .clone();
    let total_disk = fs2::total_space(&data_dir).unwrap_or(0);
    let free_disk = fs2::available_space(&data_dir).unwrap_or(0);
    let used_disk = total_disk.saturating_sub(free_disk);

    let payload = state.db.read(|conn| {
        let watching_sql = format!(
            "SELECT {VIDEO_SELECT_COLS}, p.position, p.last_played_at
             FROM videos JOIN playback p ON p.video_id = videos.id
             WHERE videos.deleted_at IS NULL AND videos.status = 'ready'
               AND p.user_id = ?1 AND p.last_played_at IS NOT NULL
               AND p.position > 1 AND p.position < videos.duration - 1
             ORDER BY p.last_played_at DESC, videos.id ASC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&watching_sql)?;
        let watching_rows: Vec<(VideoRow, f64, String)> = stmt
            .query_map(params![auth.user_id, limit], |r| {
                Ok((VideoRow::from_row(r)?, r.get(37)?, r.get(38)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let watching_ids: Vec<String> =
            watching_rows.iter().map(|(v, _, _)| v.id.clone()).collect();
        let mut watching_tags = load_tags_for_videos(conn, &watching_ids)?;
        let continue_watching: Vec<Value> = watching_rows
            .into_iter()
            .map(|(v, pos, played)| {
                let mut obj = v.to_json(watching_tags.remove(&v.id).unwrap_or_default());
                if let Some(map) = obj.as_object_mut() {
                    map.insert("position".to_string(), json!(pos));
                    map.insert(
                        "last_played_at".to_string(),
                        json!(parse_sqlite_dt(&played).to_rfc3339()),
                    );
                }
                obj
            })
            .collect();

        let fetch_section = |where_extra: &str, order_by: &str| -> rusqlite::Result<Vec<Value>> {
            let sql = format!(
                "SELECT {VIDEO_SELECT_COLS} FROM videos
                 WHERE deleted_at IS NULL {where_extra}
                 ORDER BY {order_by}, id ASC LIMIT ?1"
            );
            let mut s = conn.prepare(&sql)?;
            let rows: Vec<VideoRow> = s
                .query_map([limit], VideoRow::from_row)?
                .collect::<rusqlite::Result<_>>()?;
            videos_json(conn, &rows)
        };

        let recent_added = fetch_section("", "created_at DESC")?;
        let recent_edited = fetch_section("AND edited_at IS NOT NULL", "edited_at DESC")?;
        let favorites = fetch_section("AND favorite = 1", "created_at DESC")?;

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
        let hls_size: i64 =
            conn.query_row("SELECT COALESCE(SUM(size), 0) FROM hls_packages", [], |r| {
                r.get(0)
            })?;

        Ok(json!({
            "continue_watching": continue_watching,
            "recent_added": recent_added,
            "recent_edited": recent_edited,
            "favorites": favorites,
            "storage": {
                "library": { "count": lib_count, "size": lib_size },
                "trash": { "count": trash_count, "size": trash_size },
                "hls_size": hls_size,
                "disk": { "total": total_disk, "used": used_disk, "free": free_disk },
            },
        }))
    })?;

    let mut headers = HeaderMap::new();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok((headers, Json(payload)))
}
