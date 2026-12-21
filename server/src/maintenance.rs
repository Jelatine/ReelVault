//! Periodic trash retention cleanup, protecting media referenced by active jobs.

use chrono::{Duration, Utc};
use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
    time::Duration as StdDuration,
};

use crate::{
    auth::format_sqlite_dt,
    config::Settings,
    db::Db,
    library::{VIDEO_SELECT_COLS, VideoRow, delete_video_files},
};

pub fn purge_expired_trash(db: &Db, settings: &Settings) -> usize {
    if settings.trash_retention_days == 0 {
        return 0;
    }
    let cutoff =
        format_sqlite_dt(Utc::now() - Duration::days(settings.trash_retention_days as i64));
    db.write(|conn| {
        let mut active_ids = HashSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT video_ids FROM jobs WHERE status IN ('queued', 'running', 'paused')",
            )?;
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                if let Ok(ids) = serde_json::from_str::<Vec<String>>(&row?) {
                    active_ids.extend(ids);
                }
            }
        }
        let sql = format!(
            "SELECT {VIDEO_SELECT_COLS} FROM videos WHERE deleted_at IS NOT NULL AND deleted_at < ?1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let expired: Vec<VideoRow> = stmt
            .query_map([&cutoff], VideoRow::from_row)?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let mut deleted = 0usize;
        for video in expired {
            if active_ids.contains(&video.id) {
                continue;
            }
            delete_video_files(settings, &video);
            conn.execute("DELETE FROM videos WHERE id = ?1", [&video.id])?;
            deleted += 1;
        }
        Ok(deleted)
    })
    .unwrap_or(0)
}

pub fn spawn_maintenance(db: Db, settings: Arc<RwLock<Settings>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let db_clone = db.clone();
            let cfg = settings.read().expect("settings lock").clone();
            let _ = tokio::task::spawn_blocking(move || {
                let count = purge_expired_trash(&db_clone, &cfg);
                if count > 0 {
                    tracing::info!("purged {count} expired videos from trash");
                }
            })
            .await;
            tokio::time::sleep(StdDuration::from_secs(3600)).await;
        }
    })
}
