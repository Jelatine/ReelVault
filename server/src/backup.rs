//! Online SQLite metadata backup (ZIP archive with manifest + SHA256) and offline CLI restore.

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, backup::Backup};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{VERSION, config::Settings, db::LibraryLock, db::schema::SCHEMA_VERSION};

pub fn snapshot_sqlite(src_path: &Path, dst_path: &Path) -> Result<(), String> {
    if !src_path.is_file() {
        return Err("数据库不存在".to_string());
    }
    let src = Connection::open_with_flags(
        src_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("无法打开源数据库：{e}"))?;
    let mut dst = Connection::open(dst_path).map_err(|e| format!("无法创建快照文件：{e}"))?;
    {
        let backup =
            Backup::new(&src, &mut dst).map_err(|e| format!("无法启动 SQLite 备份：{e}"))?;
        backup
            .run_to_completion(256, Duration::from_millis(10), None)
            .map_err(|e| format!("SQLite 备份失败：{e}"))?;
    }
    Ok(())
}

pub fn validate_sqlite(path: &Path) -> Result<String, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("无法打开备份数据库：{e}"))?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|e| format!("数据库完整性检查失败：{e}"))?;
    if integrity != "ok" {
        return Err(format!("数据库完整性检查失败：{integrity}"));
    }
    let version: String = conn
        .query_row("SELECT version_num FROM alembic_version LIMIT 1", [], |r| {
            r.get(0)
        })
        .map_err(|_| "数据库迁移版本无效".to_string())?;
    Ok(version)
}

pub fn create_backup(
    settings: &Settings,
    output: Option<PathBuf>,
    reason: &str,
) -> Result<PathBuf, String> {
    settings.ensure_dirs().map_err(|e| e.to_string())?;
    let out_path = match output {
        Some(p) => p,
        None => {
            let dir = settings.data_dir.join("backups");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stamp = Utc::now().format("%Y%m%dT%H%M%S");
            let short = &Uuid::new_v4().simple().to_string()[..8];
            dir.join(format!("{reason}-{stamp}-{short}.zip"))
        }
    };
    if out_path.exists() {
        return Err("备份目标已存在，请使用新文件名".to_string());
    }
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let work_dir = settings
        .tmp_dir()
        .join(format!("backup-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;
    let res = (|| -> Result<PathBuf, String> {
        let db_copy = work_dir.join("reelvault.db");
        snapshot_sqlite(&settings.db_path(), &db_copy)?;
        let revision = validate_sqlite(&db_copy)?;

        let db_bytes = fs::read(&db_copy).map_err(|e| e.to_string())?;
        let db_sha = hex::encode(Sha256::digest(&db_bytes));

        let mut safe_settings = settings.clone();
        safe_settings.admin_password = None;
        let config_bytes = serde_json::to_vec_pretty(&safe_settings).map_err(|e| e.to_string())?;
        let config_sha = hex::encode(Sha256::digest(&config_bytes));

        let manifest = json!({
            "format": "reelvault-metadata",
            "version": 1,
            "app_version": VERSION,
            "alembic_revision": revision,
            "created_at": Utc::now().to_rfc3339(),
            "reason": reason,
            "files": {
                "reelvault.db": db_sha,
                "config.json": config_sha,
            },
        });
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;

        let file = File::create(&out_path).map_err(|e| e.to_string())?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in [
            ("manifest.json", manifest_bytes.as_slice()),
            ("reelvault.db", db_bytes.as_slice()),
            ("config.json", config_bytes.as_slice()),
        ] {
            zip.start_file(name, opts).map_err(|e| e.to_string())?;
            zip.write_all(data).map_err(|e| e.to_string())?;
        }
        zip.finish().map_err(|e| e.to_string())?;
        Ok(out_path.clone())
    })();
    let _ = fs::remove_dir_all(&work_dir);
    res
}

pub fn restore_backup(archive: &Path, data_dir: &Path, replace: bool) -> Result<PathBuf, String> {
    let _lock = LibraryLock::acquire(data_dir)?;
    let target_db = data_dir.join("reelvault.db");
    if target_db.exists() && !replace {
        return Err("目标目录已存在数据库，确认覆盖请传入 --replace".to_string());
    }

    let file = File::open(archive).map_err(|e| format!("无法打开备份文件：{e}"))?;
    let mut zip = ZipArchive::new(file).map_err(|e| format!("无效的 ZIP 备份包：{e}"))?;

    let read_entry = |z: &mut ZipArchive<File>, name: &str| -> Result<Vec<u8>, String> {
        let mut entry = z.by_name(name).map_err(|_| format!("备份缺少 {name}"))?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    };

    let manifest_raw = read_entry(&mut zip, "manifest.json")?;
    let manifest: Value =
        serde_json::from_slice(&manifest_raw).map_err(|_| "备份清单 JSON 无效".to_string())?;
    let db_bytes = read_entry(&mut zip, "reelvault.db")?;
    let config_bytes = read_entry(&mut zip, "config.json")?;

    if let Some(expected) = manifest
        .get("files")
        .and_then(|f| f.get("reelvault.db"))
        .and_then(|v| v.as_str())
    {
        let actual = hex::encode(Sha256::digest(&db_bytes));
        if actual != expected {
            return Err("数据库 SHA256 校验失败，备份已损坏".to_string());
        }
    }

    let tmp_dir = data_dir.join("tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let staged = tmp_dir.join(format!("restore-{}.db", Uuid::new_v4().simple()));
    fs::write(&staged, &db_bytes).map_err(|e| e.to_string())?;
    let rev = validate_sqlite(&staged)?;
    if rev != SCHEMA_VERSION {
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "不支持的数据库版本：{rev}（期望 {SCHEMA_VERSION}）"
        ));
    }

    // Clear stale sessions/uploads and mark active jobs failed inside staged DB.
    {
        let conn = Connection::open(&staged).map_err(|e| e.to_string())?;
        let _ = conn.execute("DELETE FROM sessions", []);
        let _ = conn.execute("DELETE FROM uploads", []);
        let _ = conn.execute(
            "UPDATE jobs SET status = 'failed', error = 'restored from backup'
             WHERE status IN ('queued', 'running', 'paused')",
            [],
        );
    }

    if target_db.exists() {
        let backup_dir = data_dir.join("backups");
        fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
        let stamp = Utc::now().format("%Y%m%dT%H%M%S");
        let _ = snapshot_sqlite(
            &target_db,
            &backup_dir.join(format!("pre-restore-{stamp}.db")),
        );
    }

    let _ = fs::remove_file(data_dir.join("reelvault.db-wal"));
    let _ = fs::remove_file(data_dir.join("reelvault.db-shm"));
    fs::rename(&staged, &target_db).map_err(|e| format!("无法替换数据库文件：{e}"))?;

    let mut cfg: Value = serde_json::from_slice(&config_bytes).unwrap_or_else(|_| json!({}));
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert(
            "data_dir".to_string(),
            Value::String(data_dir.display().to_string()),
        );
        obj.insert("static_dir".to_string(), Value::Null);
    }
    let restored_cfg = data_dir.join("restored-config.json");
    fs::write(
        &restored_cfg,
        serde_json::to_vec_pretty(&cfg).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(restored_cfg)
}
