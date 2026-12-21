//! SQLite-backed priority job queue with dynamic workers, pause/resume/cancel,
//! ETA tracking, job logs, and SSE broadcast updates.

pub mod handlers;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

use crate::{
    auth::{format_sqlite_dt, parse_sqlite_dt},
    config::Settings,
    db::Db,
    error::{ApiError, ApiResult},
    media::ffmpeg::{EncodingRuntime, FfmpegCapabilities, JobControl},
};

#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub priority: i64,
    pub eta_seconds: Option<f64>,
    pub retry_of: Option<String>,
    pub params: Value,
    pub video_ids: Vec<String>,
    pub result_video_id: Option<String>,
    pub result_file: Option<String>,
    pub progress: f64,
    pub message: String,
    pub error: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

const JOB_SELECT_COLS: &str = "id, kind, status, priority, eta_seconds, retry_of, params, video_ids, result_video_id, result_file, progress, message, error, created_at, started_at, finished_at";

impl JobRow {
    pub fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let params_raw: String = r.get(6)?;
        let vids_raw: String = r.get(7)?;
        Ok(Self {
            id: r.get(0)?,
            kind: r.get(1)?,
            status: r.get(2)?,
            priority: r.get(3)?,
            eta_seconds: r.get(4)?,
            retry_of: r.get(5)?,
            params: serde_json::from_str(&params_raw).unwrap_or_else(|_| json!({})),
            video_ids: serde_json::from_str(&vids_raw).unwrap_or_default(),
            result_video_id: r.get(8)?,
            result_file: r.get(9)?,
            progress: r.get(10)?,
            message: r.get(11)?,
            error: r.get(12)?,
            created_at: r.get(13)?,
            started_at: r.get(14)?,
            finished_at: r.get(15)?,
        })
    }
}

#[derive(Clone)]
pub struct JobManager {
    pub db: Db,
    pub settings: Arc<RwLock<Settings>>,
    pub capabilities: Arc<RwLock<FfmpegCapabilities>>,
    pub encoding: EncodingRuntime,
    running: Arc<Mutex<HashMap<String, JobControl>>>,
    wake: Arc<Notify>,
    events: broadcast::Sender<String>,
    stopping: Arc<AtomicBool>,
}

impl JobManager {
    pub fn new(db: Db, settings: Arc<RwLock<Settings>>) -> Self {
        let vaapi = settings.read().expect("settings lock").vaapi_device.clone();
        let (tx, _) = broadcast::channel(256);
        Self {
            db,
            settings,
            capabilities: Arc::new(RwLock::new(FfmpegCapabilities::default())),
            encoding: EncodingRuntime::new(vaapi),
            running: Arc::new(Mutex::new(HashMap::new())),
            wake: Arc::new(Notify::new()),
            events: tx,
            stopping: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.events.subscribe()
    }

    pub fn notify_workers(&self) {
        self.wake.notify_waiters();
    }

    pub fn is_running(&self, job_id: &str) -> bool {
        self.running
            .lock()
            .expect("running lock")
            .contains_key(job_id)
    }

    pub fn add_log(&self, job_id: &str, level: &str, message: &str) {
        let now = format_sqlite_dt(Utc::now());
        let _ = self.db.write(|conn| {
            conn.execute(
                "INSERT INTO job_logs (job_id, level, message, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![job_id, level, message, now],
            )?;
            Ok(())
        });
    }

    pub fn get_job(&self, job_id: &str) -> ApiResult<JobRow> {
        self.db
            .read(|conn| {
                let sql = format!("SELECT {JOB_SELECT_COLS} FROM jobs WHERE id = ?1");
                conn.query_row(&sql, [job_id], JobRow::from_row).optional()
            })?
            .ok_or_else(|| ApiError::not_found("任务不存在", "job_not_found"))
    }

    pub fn describe(&self, conn: &Connection, job: &JobRow) -> rusqlite::Result<Value> {
        let mut videos = Vec::new();
        for vid in &job.video_ids {
            if let Some((title, deleted)) = conn
                .query_row(
                    "SELECT title, deleted_at IS NOT NULL FROM videos WHERE id = ?1",
                    [vid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
                )
                .optional()?
            {
                videos.push(json!({ "id": vid, "title": title, "deleted": deleted }));
            }
        }
        let fmt_opt =
            |opt: &Option<String>| opt.as_deref().map(|s| parse_sqlite_dt(s).to_rfc3339());
        Ok(json!({
            "id": job.id,
            "kind": job.kind,
            "status": job.status,
            "priority": job.priority,
            "eta_seconds": job.eta_seconds,
            "retry_of": job.retry_of,
            "params": job.params,
            "video_ids": job.video_ids,
            "result_video_id": job.result_video_id,
            "has_result_file": job.result_file.is_some(),
            "progress": job.progress,
            "message": job.message,
            "error": job.error,
            "created_at": parse_sqlite_dt(&job.created_at).to_rfc3339(),
            "started_at": fmt_opt(&job.started_at),
            "finished_at": fmt_opt(&job.finished_at),
            "videos": videos,
        }))
    }

    pub fn publish_id(&self, job_id: &str) {
        if let Ok(Some(payload)) = self.db.read(|conn| {
            let sql = format!("SELECT {JOB_SELECT_COLS} FROM jobs WHERE id = ?1");
            if let Some(job) = conn
                .query_row(&sql, [job_id], JobRow::from_row)
                .optional()?
            {
                Ok(Some(self.describe(conn, &job)?.to_string()))
            } else {
                Ok(None)
            }
        }) {
            let _ = self.events.send(payload);
        }
    }

    pub fn submit(
        &self,
        kind: &str,
        params_val: Value,
        video_ids: Vec<String>,
        priority: i64,
        message: &str,
    ) -> ApiResult<JobRow> {
        let id = Uuid::new_v4().simple().to_string();
        let now = format_sqlite_dt(Utc::now());
        let p_str = params_val.to_string();
        let v_str = serde_json::to_string(&video_ids).unwrap_or_else(|_| "[]".into());
        self.db.write(|conn| {
            conn.execute(
                "INSERT INTO jobs (id, kind, status, params, video_ids, progress, message, created_at, priority)
                 VALUES (?1, ?2, 'queued', ?3, ?4, 0.0, ?5, ?6, ?7)",
                params![id, kind, p_str, v_str, message, now, priority],
            )?;
            Ok(())
        })?;
        self.publish_id(&id);
        self.notify_workers();
        self.get_job(&id)
    }

    pub fn cancel(&self, job_id: &str) -> ApiResult<JobRow> {
        if let Some(ctrl) = self.running.lock().expect("running lock").get(job_id) {
            ctrl.canceled.store(true, Ordering::Relaxed);
            ctrl.paused.store(false, Ordering::Relaxed);
        }
        let now = format_sqlite_dt(Utc::now());
        self.db.write(|conn| {
            conn.execute(
                "UPDATE jobs SET status = 'canceled', message = '已取消', finished_at = COALESCE(finished_at, ?1)
                 WHERE id = ?2 AND status IN ('queued', 'running', 'paused')",
                params![now, job_id],
            )?;
            Ok(())
        })?;
        self.publish_id(job_id);
        self.get_job(job_id)
    }

    pub fn pause(&self, job_id: &str) -> ApiResult<JobRow> {
        let job = self.get_job(job_id)?;
        if !matches!(job.status.as_str(), "queued" | "running") {
            return Err(ApiError::conflict(
                "仅排队或运行中的任务可暂停",
                "job_pause_conflict",
            ));
        }
        if let Some(ctrl) = self.running.lock().expect("running lock").get(job_id) {
            ctrl.paused.store(true, Ordering::Relaxed);
        }
        self.db.write(|conn| {
            conn.execute(
                "UPDATE jobs SET status = 'paused', message = '已暂停' WHERE id = ?1",
                [job_id],
            )?;
            Ok(())
        })?;
        self.publish_id(job_id);
        self.get_job(job_id)
    }

    pub fn resume(&self, job_id: &str) -> ApiResult<JobRow> {
        let job = self.get_job(job_id)?;
        if job.status != "paused" {
            return Err(ApiError::conflict(
                "仅已暂停的任务可恢复",
                "job_resume_conflict",
            ));
        }
        let is_live = {
            let map = self.running.lock().expect("running lock");
            if let Some(ctrl) = map.get(job_id) {
                ctrl.paused.store(false, Ordering::Relaxed);
                true
            } else {
                false
            }
        };
        let next_status = if is_live { "running" } else { "queued" };
        let next_msg = if is_live {
            "继续执行"
        } else {
            "等待处理"
        };
        self.db.write(|conn| {
            conn.execute(
                "UPDATE jobs SET status = ?1, message = ?2 WHERE id = ?3",
                params![next_status, next_msg, job_id],
            )?;
            Ok(())
        })?;
        self.publish_id(job_id);
        self.notify_workers();
        self.get_job(job_id)
    }

    pub fn update_progress(&self, job_id: &str, progress: f64, message: Option<&str>) {
        let clamped = progress.clamp(0.0, 1.0);
        let _ = self.db.write(|conn| {
            if let Some(msg) = message {
                conn.execute(
                    "UPDATE jobs SET progress = ?1, message = ?2 WHERE id = ?3 AND status = 'running'",
                    params![clamped, msg, job_id],
                )?;
            } else {
                conn.execute(
                    "UPDATE jobs SET progress = ?1 WHERE id = ?2 AND status = 'running'",
                    params![clamped, job_id],
                )?;
            }
            Ok(())
        });
        self.publish_id(job_id);
    }

    pub fn spawn_dispatcher(&self) -> tokio::task::JoinHandle<()> {
        // Recover any previously interrupted 'running' jobs as 'queued' on boot.
        let _ = self.db.write(|conn| {
            conn.execute(
                "UPDATE jobs SET status = 'queued', message = '服务重启后重新排队' WHERE status = 'running'",
                [],
            )?;
            Ok(())
        });

        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if me.stopping.load(Ordering::Relaxed) {
                    break;
                }
                let max_workers = me.settings.read().expect("settings lock").workers.max(1);
                let active_count = me.running.lock().expect("running lock").len();

                if active_count < max_workers {
                    let claimed = me.claim_next_job();
                    if let Some((job, ctrl)) = claimed {
                        let runner = me.clone();
                        tokio::spawn(async move {
                            runner.execute_job(job, ctrl).await;
                        });
                        continue;
                    }
                }
                let _ = tokio::time::timeout(Duration::from_millis(500), me.wake.notified()).await;
            }
        })
    }

    fn claim_next_job(&self) -> Option<(JobRow, JobControl)> {
        let now = format_sqlite_dt(Utc::now());
        let job = self
            .db
            .write(|conn| -> rusqlite::Result<Option<JobRow>> {
                let sql = format!(
                    "SELECT {JOB_SELECT_COLS} FROM jobs WHERE status = 'queued'
                     ORDER BY priority DESC, created_at ASC LIMIT 1"
                );
                let Some(mut job) = conn.query_row(&sql, [], JobRow::from_row).optional()? else {
                    return Ok(None);
                };
                conn.execute(
                    "UPDATE jobs SET status = 'running', started_at = COALESCE(started_at, ?1), message = '处理中'
                     WHERE id = ?2 AND status = 'queued'",
                    params![now, job.id],
                )?;
                job.status = "running".to_string();
                Ok(Some(job))
            })
            .ok()
            .flatten()?;

        let ctrl = JobControl::default();
        self.running
            .lock()
            .expect("running lock")
            .insert(job.id.clone(), ctrl.clone());
        self.publish_id(&job.id);
        Some((job, ctrl))
    }

    async fn execute_job(&self, job: JobRow, ctrl: JobControl) {
        let res = handlers::dispatch(self, &job, &ctrl).await;
        self.running.lock().expect("running lock").remove(&job.id);
        let now = format_sqlite_dt(Utc::now());
        match res {
            Ok(()) => {
                let _ = self.db.write(|conn| {
                    conn.execute(
                        "UPDATE jobs SET status = 'succeeded', progress = 1.0, message = '完成', finished_at = ?1, eta_seconds = 0
                         WHERE id = ?2 AND status IN ('running', 'paused')",
                        params![now, job.id],
                    )?;
                    Ok(())
                });
            }
            Err(crate::media::ffmpeg::FfmpegError::Canceled) => {
                let _ = self.db.write(|conn| {
                    conn.execute(
                        "UPDATE jobs SET status = 'canceled', message = '已取消', finished_at = ?1
                         WHERE id = ?2",
                        params![now, job.id],
                    )?;
                    Ok(())
                });
            }
            Err(err) => {
                let msg = err.to_string();
                self.add_log(&job.id, "error", &msg);
                let _ = self.db.write(|conn| {
                    conn.execute(
                        "UPDATE jobs SET status = 'failed', message = '失败', error = ?1, finished_at = ?2
                         WHERE id = ?3",
                        params![msg, now, job.id],
                    )?;
                    if job.kind == "ingest" && let Some(vid) = job.video_ids.first() {
                        conn.execute(
                            "UPDATE videos SET status = 'error', error = ?1 WHERE id = ?2",
                            params![msg, vid],
                        )?;
                    }
                    Ok(())
                });
            }
        }
        self.publish_id(&job.id);
        self.notify_workers();
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        for ctrl in self.running.lock().expect("running lock").values() {
            ctrl.canceled.store(true, Ordering::Relaxed);
        }
        self.wake.notify_waiters();
    }
}
