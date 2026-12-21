//! Directory scanner and background watcher with zero-copy hardlink fallback
//! and automatic subdirectory-to-folder mapping.

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    auth::format_sqlite_dt,
    config::Settings,
    db::Db,
    library::{ext_of, is_video_ext, stem_of},
    locations::{encode_path, library_root, paths_overlap},
    storage::{check_budget, upload_bytes, upload_requirements},
};

#[derive(Clone)]
pub struct Importer {
    inner: Arc<Mutex<ImporterState>>,
    wake: Arc<Notify>,
    db: Db,
    settings: Arc<std::sync::RwLock<Settings>>,
}

struct ImporterState {
    enabled: bool,
    stable_seconds: u64,
    interval_seconds: f64,
    last_scan: Option<String>,
    imported: usize,
    error: Option<String>,
    scanning: bool,
    seen: HashMap<String, (u64, i128, Instant)>,
}

impl Importer {
    pub fn new(db: Db, settings: Arc<std::sync::RwLock<Settings>>) -> Self {
        let mut enabled = false;
        let mut stable_seconds = 10u64;
        if let Ok(Some(raw)) = db.read(|conn| {
            conn.query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'import_watch'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
        }) && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            enabled = val
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            stable_seconds = val
                .get("stable_seconds")
                .and_then(|v| v.as_u64())
                .unwrap_or(10)
                .clamp(2, 3600);
        }

        Self {
            inner: Arc::new(Mutex::new(ImporterState {
                enabled,
                stable_seconds,
                interval_seconds: 5.0,
                last_scan: None,
                imported: 0,
                error: None,
                scanning: false,
                seen: HashMap::new(),
            })),
            wake: Arc::new(Notify::new()),
            db,
            settings,
        }
    }

    pub fn status(&self) -> Value {
        let settings = self.settings.read().expect("settings lock").clone();
        let st = self.inner.lock().expect("importer lock");
        let available = settings.import_dir.as_ref().is_some_and(|p| p.is_dir());
        json!({
            "directory": settings.import_dir.as_ref().map(|p| p.display().to_string()),
            "available": available,
            "enabled": st.enabled,
            "stable_seconds": st.stable_seconds,
            "interval_seconds": st.interval_seconds,
            "last_scan": st.last_scan,
            "imported": st.imported,
            "error": st.error,
            "scanning": st.scanning,
        })
    }

    pub fn configure(&self, enabled: bool, stable_seconds: u64) {
        {
            let mut st = self.inner.lock().expect("importer lock");
            st.enabled = enabled;
            st.stable_seconds = stable_seconds.clamp(2, 3600);
        }
        self.wake.notify_one();
    }

    pub fn spawn_watcher(&self) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let enabled = me.inner.lock().expect("importer lock").enabled;
                if enabled {
                    let clone = me.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = clone.scan(true);
                    })
                    .await;
                }
                let _ = tokio::time::timeout(Duration::from_secs(5), me.wake.notified()).await;
            }
        })
    }

    pub fn scan(&self, watch: bool) -> Result<usize, String> {
        let settings = self.settings.read().expect("settings lock").clone();
        let Some(root) = settings.import_dir.as_ref() else {
            return Err("未配置可用的导入目录 REELVAULT_IMPORT_DIR".to_string());
        };
        if !root.is_dir() {
            return Err("未配置可用的导入目录 REELVAULT_IMPORT_DIR".to_string());
        }
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let data_canon = settings
            .data_dir
            .canonicalize()
            .unwrap_or_else(|_| settings.data_dir.clone());
        let mut managed_roots = vec![data_canon];
        for entry in settings.storage_locations.values() {
            managed_roots.push(
                entry
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| entry.path.clone()),
            );
        }
        if managed_roots.iter().any(|m| root.starts_with(m)) {
            return Err("导入目录不能位于 ReelVault 数据目录内".to_string());
        }

        {
            let mut st = self.inner.lock().expect("importer lock");
            if st.scanning {
                return Ok(0);
            }
            st.scanning = true;
            st.error = None;
        }

        let res = self.scan_inner(&root, &managed_roots, &settings, watch);
        let mut st = self.inner.lock().expect("importer lock");
        st.scanning = false;
        st.last_scan = Some(Utc::now().to_rfc3339());
        if let Err(ref err) = res {
            st.error = Some(err.clone());
        }
        res
    }

    fn scan_inner(
        &self,
        root: &Path,
        managed_roots: &[PathBuf],
        settings: &Settings,
        watch: bool,
    ) -> Result<usize, String> {
        let mut known: HashSet<String> = self
            .db
            .read(|conn| {
                let mut set = HashSet::new();
                let mut stmt = conn.prepare("SELECT path FROM import_sources")?;
                for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    set.insert(row?);
                }
                let mut stmt2 =
                    conn.prepare("SELECT source_path FROM videos WHERE source_path IS NOT NULL")?;
                for row in stmt2.query_map([], |r| r.get::<_, String>(0))? {
                    set.insert(row?);
                }
                Ok(set)
            })
            .map_err(|e| e.to_string())?;

        let mut files = Vec::new();
        walk_dir(root, managed_roots, &mut files);

        let stable_secs = self.inner.lock().expect("importer lock").stable_seconds;
        let mut present = HashSet::new();
        let mut imported = 0usize;

        for path in files {
            if watch && !self.inner.lock().expect("importer lock").enabled {
                break;
            }
            let key = path.display().to_string();
            if known.contains(&key) || !is_video_ext(&path) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i128)
                .unwrap_or(0);
            let sig = (meta.len(), mtime_ns);
            present.insert(key.clone());

            let now = Instant::now();
            {
                let mut st = self.inner.lock().expect("importer lock");
                match st.seen.get(&key).copied() {
                    Some((sz, mt, first_seen)) if (sz, mt) == sig => {
                        if watch && now.duration_since(first_seen).as_secs() < stable_secs {
                            continue;
                        }
                    }
                    _ => {
                        st.seen.insert(key.clone(), (sig.0, sig.1, now));
                        if watch {
                            continue;
                        }
                    }
                }
            }

            let storage_id = settings.storage_default.clone();
            let reqs = upload_requirements(meta.len(), &storage_id, settings);
            let lib_dir = match library_root(settings, &storage_id) {
                Ok(d) => d,
                Err(_) => continue,
            };
            let vid = Uuid::new_v4().simple().to_string();
            let orig_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("video.mp4")
                .to_string();
            let dest = lib_dir.join(format!("{vid}{}", ext_of(&orig_name)));

            // Try zero-copy hardlink first; fall back to copy if cross-device.
            if fs::hard_link(&path, &dest).is_err()
                && let Err(err) = fs::copy(&path, &dest)
            {
                let _ = fs::remove_file(&dest);
                self.inner.lock().expect("importer lock").error =
                    Some(format!("{orig_name}: {err}"));
                continue;
            }

            // Preserve relative subdirectories under import_dir as folders.
            let rel_parts: Vec<String> = path
                .strip_prefix(root)
                .ok()
                .and_then(|r| r.parent())
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            let file_path = encode_path(settings, &dest, &storage_id);
            let title = stem_of(&orig_name);
            let size = meta.len() as i64;
            let now_s = format_sqlite_dt(Utc::now());
            let storage_extra = upload_bytes(meta.len(), settings).saturating_sub(meta.len());

            let db_res = self.db.write(|conn| -> rusqlite::Result<Result<(), String>> {
                if let Err(err) = check_budget(conn, settings, &reqs, None) {
                    return Ok(Err(format!("{err:?}")));
                }
                let tx = conn.transaction()?;
                let folder_id = ensure_folder_chain(&tx, None, &rel_parts, &now_s)?;
                tx.execute(
                    "INSERT INTO videos (id, title, description, original_name, file_path, source_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at)
                     VALUES (?1, ?2, '', ?3, ?4, ?5, ?6, 'processing', ?7, 0, 0, 0, 0, 0, '', '', '{}', 0, 0, 0, 1, ?8, ?8)",
                    params![vid, title, orig_name, file_path, key, folder_id, size, now_s],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO import_sources (path, imported_at) VALUES (?1, ?2)",
                    params![key, now_s],
                )?;
                let job_id = Uuid::new_v4().simple().to_string();
                let job_params = json!({ "storage_bytes": storage_extra }).to_string();
                let video_ids_json = json!([vid]).to_string();
                tx.execute(
                    "INSERT INTO jobs (id, kind, status, params, video_ids, progress, message, created_at, priority)
                     VALUES (?1, 'ingest', 'queued', ?2, ?3, 0.0, '等待处理', ?4, 1)",
                    params![job_id, job_params, video_ids_json, now_s],
                )?;
                tx.commit()?;
                Ok(Ok(()))
            });

            match db_res {
                Ok(Ok(())) => {
                    known.insert(key.clone());
                    let mut st = self.inner.lock().expect("importer lock");
                    st.seen.remove(&key);
                    st.imported += 1;
                    imported += 1;
                }
                _ => {
                    let _ = fs::remove_file(&dest);
                }
            }
        }

        let mut st = self.inner.lock().expect("importer lock");
        st.seen.retain(|k, _| present.contains(k));
        Ok(imported)
    }
}

pub fn ensure_folder_chain(
    conn: &Connection,
    mut parent_id: Option<i64>,
    names: &[String],
    now_s: &str,
) -> rusqlite::Result<Option<i64>> {
    for name in names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let existing: Option<i64> = match parent_id {
            Some(pid) => conn
                .query_row(
                    "SELECT id FROM folders WHERE name = ?1 AND parent_id = ?2 LIMIT 1",
                    params![trimmed, pid],
                    |r| r.get(0),
                )
                .optional()?,
            None => conn
                .query_row(
                    "SELECT id FROM folders WHERE name = ?1 AND parent_id IS NULL LIMIT 1",
                    [trimmed],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let fid = match existing {
            Some(id) => id,
            None => {
                conn.execute(
                    "INSERT INTO folders (name, parent_id, created_at) VALUES (?1, ?2, ?3)",
                    params![trimmed, parent_id, now_s],
                )?;
                conn.last_insert_rowid()
            }
        };
        parent_id = Some(fid);
    }
    Ok(parent_id)
}

fn walk_dir(dir: &Path, managed_roots: &[PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Ok(canon) = path.canonicalize()
                && managed_roots.iter().any(|m| paths_overlap(&canon, m))
            {
                continue;
            }
            walk_dir(&path, managed_roots, out);
        } else if meta.is_file() {
            out.push(path);
        }
    }
}
