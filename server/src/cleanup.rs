//! Manual, on-demand cleanup for retired feature records and orphaned cache files.

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{config::Settings, db::Db, error::ApiResult};

#[derive(Debug, Serialize)]
pub struct CleanupPreview {
    pub legacy_audit_events: usize,
    pub legacy_subtitle_tracks: usize,
    pub legacy_subtitle_cues: usize,
    pub legacy_subtitle_assets: usize,
    pub orphan_items: usize,
    pub reclaimable_bytes: u64,
    pub skipped_active_jobs: bool,
}

#[derive(Debug, Serialize)]
pub struct CleanupResult {
    pub legacy_audit_events: usize,
    pub legacy_subtitle_tracks: usize,
    pub legacy_subtitle_cues: usize,
    pub legacy_subtitle_assets: usize,
    pub orphan_items: usize,
    pub reclaimed_bytes: u64,
    pub skipped_active_jobs: bool,
}

struct CleanupPlan {
    legacy_audit_events: usize,
    legacy_subtitle_tracks: usize,
    legacy_subtitle_cues: usize,
    legacy_subtitle_asset_ids: Vec<(String, PathBuf)>,
    orphan_dirs: Vec<PathBuf>,
    orphan_files: Vec<PathBuf>,
    reclaimable_bytes: u64,
    skipped_active_jobs: bool,
}

fn path_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        return meta.len();
    }
    if meta.is_dir() {
        let mut total = 0u64;
        let Ok(entries) = fs::read_dir(path) else {
            return 0;
        };
        for entry in entries.flatten() {
            total += path_size(&entry.path());
        }
        return total;
    }
    0
}

fn collect(conn: &Connection, settings: &Settings) -> ApiResult<CleanupPlan> {
    let legacy_audit_events = if Db::table_exists(conn, "audit_events")? {
        conn.query_row("SELECT COUNT(*) FROM audit_events", [], |r| {
            r.get::<_, i64>(0)
        })? as usize
    } else {
        0
    };
    let legacy_subtitle_tracks = if Db::table_exists(conn, "subtitle_tracks")? {
        conn.query_row("SELECT COUNT(*) FROM subtitle_tracks", [], |r| {
            r.get::<_, i64>(0)
        })? as usize
    } else {
        0
    };
    let legacy_subtitle_cues = if Db::table_exists(conn, "subtitle_cues")? {
        conn.query_row("SELECT COUNT(*) FROM subtitle_cues", [], |r| {
            r.get::<_, i64>(0)
        })? as usize
    } else {
        0
    };

    let mut legacy_subtitle_asset_ids = Vec::new();
    {
        let mut stmt =
            conn.prepare("SELECT id, file_path FROM media_assets WHERE kind = 'subtitle'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, rel) = row?;
            legacy_subtitle_asset_ids.push((id, settings.resolve_media_path(&rel)));
        }
    }

    let mut active_video_ids = HashSet::new();
    let mut has_active_jobs = false;
    {
        let mut stmt = conn.prepare(
            "SELECT video_ids FROM jobs WHERE status IN ('queued', 'running', 'paused')",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            has_active_jobs = true;
            if let Ok(ids) = serde_json::from_str::<Vec<String>>(&row?) {
                active_video_ids.extend(ids);
            }
        }
    }

    let mut video_ids = HashSet::new();
    let mut referenced_copies = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT id, playable_path, meta FROM videos")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, playable, meta_raw) = row?;
            video_ids.insert(id);
            if let Some(rel) = playable {
                referenced_copies.insert(settings.resolve_media_path(&rel));
            }
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&meta_raw)
                && let Some(Value::String(hevc)) = map.get("hevc_playable_path")
            {
                referenced_copies.insert(settings.resolve_media_path(hevc));
            }
        }
    }

    let mut keep_hls = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT video_id, generation FROM hls_packages")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (vid, generation) = row?;
            keep_hls.insert(
                settings
                    .derived_dir()
                    .join(vid)
                    .join("hls")
                    .join(generation),
            );
        }
    }

    let mut orphan_dirs = Vec::new();
    let mut orphan_files = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(entries) = fs::read_dir(settings.derived_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(vid) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if active_video_ids.contains(vid) {
                continue;
            }
            if !video_ids.contains(vid) {
                if seen.insert(path.clone()) {
                    orphan_dirs.push(path);
                }
                continue;
            }
            if let Ok(hls_entries) = fs::read_dir(path.join("hls")) {
                for generation in hls_entries.flatten() {
                    let gpath = generation.path();
                    if gpath.is_dir() && !keep_hls.contains(&gpath) && seen.insert(gpath.clone()) {
                        orphan_dirs.push(gpath);
                    }
                }
            }
            if let Ok(files) = fs::read_dir(&path) {
                for f in files.flatten() {
                    let fpath = f.path();
                    let Some(name) = fpath.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if (name.starts_with("playable-") || name.starts_with("hevc-"))
                        && name.ends_with(".mp4")
                        && !referenced_copies.contains(&fpath)
                        && seen.insert(fpath.clone())
                    {
                        orphan_files.push(fpath);
                    }
                }
            }
        }
    }

    if !has_active_jobs && let Ok(entries) = fs::read_dir(settings.tmp_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !(name.starts_with("job-")
                || name.starts_with("frame-")
                || name.starts_with("import-"))
            {
                continue;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            let is_dir = fs::symlink_metadata(&path)
                .map(|m| m.is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            if is_dir {
                orphan_dirs.push(path);
            } else {
                orphan_files.push(path);
            }
        }
    }

    let mut reclaimable_bytes = 0u64;
    for d in &orphan_dirs {
        reclaimable_bytes += path_size(d);
    }
    for f in &orphan_files {
        reclaimable_bytes += path_size(f);
    }
    for (_, p) in &legacy_subtitle_asset_ids {
        reclaimable_bytes += path_size(p);
    }

    Ok(CleanupPlan {
        legacy_audit_events,
        legacy_subtitle_tracks,
        legacy_subtitle_cues,
        legacy_subtitle_asset_ids,
        orphan_dirs,
        orphan_files,
        reclaimable_bytes,
        skipped_active_jobs: has_active_jobs,
    })
}

pub fn inspect_cleanup(conn: &Connection, settings: &Settings) -> ApiResult<CleanupPreview> {
    let plan = collect(conn, settings)?;
    Ok(CleanupPreview {
        legacy_audit_events: plan.legacy_audit_events,
        legacy_subtitle_tracks: plan.legacy_subtitle_tracks,
        legacy_subtitle_cues: plan.legacy_subtitle_cues,
        legacy_subtitle_assets: plan.legacy_subtitle_asset_ids.len(),
        orphan_items: plan.orphan_dirs.len() + plan.orphan_files.len(),
        reclaimable_bytes: plan.reclaimable_bytes,
        skipped_active_jobs: plan.skipped_active_jobs,
    })
}

pub fn run_cleanup(conn: &mut Connection, settings: &Settings) -> ApiResult<CleanupResult> {
    let plan = collect(conn, settings)?;

    let tx = conn.transaction()?;
    let audit_deleted = if plan.legacy_audit_events > 0 {
        tx.execute("DELETE FROM audit_events", [])?
    } else {
        0
    };
    let cues_deleted = if plan.legacy_subtitle_cues > 0 {
        tx.execute("DELETE FROM subtitle_cues", [])?
    } else {
        0
    };
    let tracks_deleted = if plan.legacy_subtitle_tracks > 0 {
        tx.execute("DELETE FROM subtitle_tracks", [])?
    } else {
        0
    };
    let mut assets_deleted = 0usize;
    for (id, _) in &plan.legacy_subtitle_asset_ids {
        assets_deleted += tx.execute("DELETE FROM media_assets WHERE id = ?1", [id])?;
    }
    tx.commit()?;

    let mut removed_items = 0usize;
    let mut reclaimed_bytes = 0u64;
    for (_, path) in &plan.legacy_subtitle_asset_ids {
        let size = path_size(path);
        if fs::remove_file(path).is_ok() {
            reclaimed_bytes += size;
        }
    }
    for dir in &plan.orphan_dirs {
        let size = path_size(dir);
        if fs::remove_dir_all(dir).is_ok() {
            removed_items += 1;
            reclaimed_bytes += size;
        }
    }
    for file in &plan.orphan_files {
        let size = path_size(file);
        if fs::remove_file(file).is_ok() {
            removed_items += 1;
            reclaimed_bytes += size;
        }
    }

    Ok(CleanupResult {
        legacy_audit_events: audit_deleted,
        legacy_subtitle_tracks: tracks_deleted,
        legacy_subtitle_cues: cues_deleted,
        legacy_subtitle_assets: assets_deleted,
        orphan_items: removed_items,
        reclaimed_bytes,
        skipped_active_jobs: plan.skipped_active_jobs,
    })
}
