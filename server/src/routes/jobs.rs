use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post, put},
};
use futures_util::stream::Stream;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{convert::Infallible, fs, time::Duration};
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

use crate::{
    AppState,
    auth::{AuthUser, parse_sqlite_dt},
    error::{ApiError, ApiResult},
    jobs::JobRow,
    streaming::{guess_video_mime, stream_file_response},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/jobs", get(list_jobs).delete(clear_finished))
        .route("/api/jobs/events", get(job_events))
        .route("/api/jobs/{job_id}", get(job_detail))
        .route("/api/jobs/{job_id}/logs", get(job_logs))
        .route("/api/jobs/{job_id}/cancel", post(cancel_job))
        .route("/api/jobs/{job_id}/pause", post(pause_job))
        .route("/api/jobs/{job_id}/resume", post(resume_job))
        .route("/api/jobs/{job_id}/priority", put(set_priority))
        .route("/api/jobs/{job_id}/retry", post(retry_job))
        .route("/api/jobs/{job_id}/download", get(job_download))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListJobsQuery {
    status: Option<String>,
    video_id: Option<String>,
    limit: Option<i64>,
}

async fn list_jobs(
    State(state): State<AppState>,
    _auth: AuthUser,
    Query(query): Query<ListJobsQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let statuses: Option<Vec<String>> = query.status.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    });
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, kind, status, priority, eta_seconds, retry_of, params, video_ids, result_video_id, result_file, progress, message, error, created_at, started_at, finished_at
             FROM jobs ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows: Vec<JobRow> = stmt
            .query_map([limit], JobRow::from_row)?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for job in rows {
            if let Some(ref wanted) = statuses
                && !wanted.contains(&job.status)
            {
                continue;
            }
            if let Some(ref vid) = query.video_id
                && !job.video_ids.contains(vid)
                && job.result_video_id.as_deref() != Some(vid.as_str())
            {
                continue;
            }
            out.push(state.jobs.describe(conn, &job)?);
        }
        Ok(out)
    })?;
    Ok(Json(items))
}

async fn job_events(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.jobs.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(payload) => Some(Ok(Event::default().event("job").data(payload))),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

async fn job_detail(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let job = state.jobs.get_job(&job_id)?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn job_logs(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    let _ = state.jobs.get_job(&job_id)?;
    let logs = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT level, message, created_at FROM job_logs WHERE job_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([&job_id], |r| {
            let created: String = r.get(2)?;
            Ok(json!({
                "level": r.get::<_, String>(0)?,
                "message": r.get::<_, String>(1)?,
                "created_at": parse_sqlite_dt(&created).to_rfc3339(),
            }))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(logs))
}

async fn cancel_job(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let job = state.jobs.cancel(&job_id)?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn pause_job(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let job = state.jobs.pause(&job_id)?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

async fn resume_job(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let job = state.jobs.resume(&job_id)?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &job))?;
    Ok(Json(desc))
}

#[derive(Deserialize)]
struct PriorityBody {
    priority: i64,
}

async fn set_priority(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
    Json(body): Json<PriorityBody>,
) -> ApiResult<Json<Value>> {
    if !(0..=2).contains(&body.priority) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "优先级须为 0–2",
        ));
    }
    let job = state.jobs.get_job(&job_id)?;
    if !matches!(job.status.as_str(), "queued" | "paused") || job.started_at.is_some() {
        return Err(ApiError::conflict(
            "只能调整尚未启动的任务优先级",
            "job_priority_locked",
        ));
    }
    state.db.write(|conn| {
        conn.execute(
            "UPDATE jobs SET priority = ?1 WHERE id = ?2",
            params![body.priority, job_id],
        )?;
        Ok(())
    })?;
    state.jobs.publish_id(&job_id);
    let updated = state.jobs.get_job(&job_id)?;
    let desc = state.db.read(|conn| state.jobs.describe(conn, &updated))?;
    Ok(Json(desc))
}

async fn retry_job(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let old = state.jobs.get_job(&job_id)?;
    if old.status != "failed" {
        return Err(ApiError::conflict(
            "只有失败任务可以重试",
            "job_retry_requires_failure",
        ));
    }
    if old.result_video_id.is_some() || old.result_file.is_some() {
        return Err(ApiError::conflict(
            "该任务已保存输出，请查看结果，避免重复修改",
            "job_output_already_saved",
        ));
    }
    let already: bool = state.db.read(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE retry_of = ?1 AND status IN ('queued', 'running', 'paused'))",
            [&old.id],
            |r| r.get(0),
        )
    })?;
    if already {
        return Err(ApiError::conflict(
            "该任务已有未结束的重试",
            "job_retry_pending",
        ));
    }
    if old.kind == "ingest"
        && let Some(vid) = old.video_ids.first()
    {
        let _ = state.db.write(|conn| {
            conn.execute(
                "UPDATE videos SET status = 'processing', error = NULL WHERE id = ?1",
                [vid],
            )?;
            Ok(())
        });
    }
    let new_job = state.jobs.submit(
        &old.kind,
        old.params.clone(),
        old.video_ids.clone(),
        old.priority,
        "重试排队中",
    )?;
    let _ = state.db.write(|conn| {
        conn.execute(
            "UPDATE jobs SET retry_of = ?1 WHERE id = ?2",
            params![old.id, new_job.id],
        )?;
        Ok(())
    });
    state.jobs.add_log(
        &new_job.id,
        "info",
        &format!("重试失败任务 {}", &old.id[..8.min(old.id.len())]),
    );
    state.jobs.publish_id(&new_job.id);
    let refreshed = state.jobs.get_job(&new_job.id)?;
    let desc = state
        .db
        .read(|conn| state.jobs.describe(conn, &refreshed))?;
    Ok(Json(desc))
}

async fn job_download(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(job_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let job = state.jobs.get_job(&job_id)?;
    let Some(rel) = job.result_file else {
        return Err(ApiError::not_found(
            "该任务没有可下载的文件",
            "job_download_unavailable",
        ));
    };
    let settings = state.settings.read().expect("settings lock").clone();
    let abs = settings.resolve_media_path(&rel);
    if !abs.is_file() {
        return Err(ApiError::not_found("文件已被清理", "job_file_removed"));
    }
    let filename = job
        .params
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| abs.file_name().and_then(|s| s.to_str()).map(str::to_string));
    let mime = guess_video_mime(&abs);
    stream_file_response(&abs, &headers, mime, "private", filename.as_deref(), false).await
}

async fn clear_finished(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let deleted = state.db.write(|conn| {
        let mut stmt = conn.prepare(
            "SELECT result_file FROM jobs WHERE status IN ('succeeded', 'failed', 'canceled') AND result_file IS NOT NULL",
        )?;
        let files: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for rel in files {
            let _ = fs::remove_file(settings.resolve_media_path(&rel));
        }
        let n = conn.execute(
            "DELETE FROM jobs WHERE status IN ('succeeded', 'failed', 'canceled')",
            [],
        )?;
        Ok(n)
    })?;
    Ok(Json(json!({ "deleted": deleted })))
}
