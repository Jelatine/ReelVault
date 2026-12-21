//! Multi-storage location registry with identity markers (`.reelvault-location`) to prevent
//! writing to unmounted external drives.

use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::{
    config::{Settings, StorageRoot},
    error::{ApiError, ApiResult},
};

const MARKER_FILE: &str = ".reelvault-location";

pub fn library_root(settings: &Settings, location_id: &str) -> ApiResult<PathBuf> {
    if location_id == "local" {
        let dir = settings.library_dir();
        fs::create_dir_all(&dir)?;
        return Ok(dir);
    }
    let Some(entry) = settings.storage_locations.get(location_id) else {
        return Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "storage_location_unavailable",
            "存储位置不可用",
        )
        .with_param("location_id", location_id));
    };
    let marker = entry.path.join(MARKER_FILE);
    let recorded = fs::read_to_string(&marker).unwrap_or_default();
    if recorded.trim() != location_id {
        return Err(ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "storage_location_unavailable",
            "外接存储位置未挂载或标识不匹配",
        )
        .with_param("location_id", location_id));
    }
    let dir = entry.path.join("library");
    fs::create_dir_all(&dir).map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "storage_location_unavailable",
            "无法访问存储位置目录",
        )
        .with_param("location_id", location_id)
    })?;
    Ok(dir)
}

pub fn encode_path(settings: &Settings, path: &Path, storage_id: &str) -> String {
    if storage_id == "local" {
        if let Ok(rel) = path.strip_prefix(&settings.data_dir) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    } else if let Some(entry) = settings.storage_locations.get(storage_id)
        && let Ok(rel) = path.strip_prefix(&entry.path)
    {
        return format!(
            "volumes/{storage_id}/{}",
            rel.to_string_lossy().replace('\\', "/")
        );
    }
    path.to_string_lossy().replace('\\', "/")
}

pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

pub fn register_root(
    settings: &Settings,
    candidate: &Path,
    name: &str,
) -> Result<(String, StorageRoot), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 128 {
        return Err("存储位置名称无效".to_string());
    }
    if !candidate.is_absolute() {
        return Err("请选择已存在的绝对目录".to_string());
    }
    let meta = fs::symlink_metadata(candidate).map_err(|_| "请选择已存在的绝对目录".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("请选择已存在的绝对目录".to_string());
    }
    let resolved = candidate
        .canonicalize()
        .map_err(|_| "无法解析目录路径".to_string())?;
    let data_canon = settings
        .data_dir
        .canonicalize()
        .unwrap_or_else(|_| settings.data_dir.clone());
    if paths_overlap(&resolved, &data_canon) {
        return Err("存储目录不能重叠或包含主数据目录".to_string());
    }
    for existing in settings.storage_locations.values() {
        let ex_canon = existing
            .path
            .canonicalize()
            .unwrap_or_else(|_| existing.path.clone());
        if paths_overlap(&resolved, &ex_canon) {
            return Err("存储目录不能与已有位置重叠".to_string());
        }
    }

    let marker = resolved.join(MARKER_FILE);
    let id = if marker.is_file() {
        let existing_id = fs::read_to_string(&marker)
            .unwrap_or_default()
            .trim()
            .to_string();
        if existing_id.len() == 32
            && existing_id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            if settings.storage_locations.contains_key(&existing_id) {
                return Err("该存储位置已注册".to_string());
            }
            existing_id
        } else {
            return Err("目录中的存储标识文件损坏".to_string());
        }
    } else {
        let new_id = Uuid::new_v4().simple().to_string();
        fs::write(&marker, &new_id).map_err(|e| format!("无法写入存储标识文件：{e}"))?;
        new_id
    };

    fs::create_dir_all(resolved.join("library"))
        .map_err(|e| format!("无法创建 library 子目录：{e}"))?;

    Ok((
        id,
        StorageRoot {
            name: trimmed.to_string(),
            path: resolved,
        },
    ))
}

pub fn describe_locations(conn: &Connection, settings: &Settings) -> rusqlite::Result<Value> {
    let mut items = Vec::new();
    let mut roots: Vec<(String, String, PathBuf)> = vec![(
        "local".to_string(),
        "主存储".to_string(),
        settings.library_dir(),
    )];
    for (id, entry) in &settings.storage_locations {
        roots.push((id.clone(), entry.name.clone(), entry.path.clone()));
    }

    for (key, name, path) in roots {
        let prefix = if key == "local" {
            "library/%".to_string()
        } else {
            format!("volumes/{key}/%")
        };
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM videos WHERE file_path LIKE ?1",
            [&prefix],
            |r| r.get(0),
        )?;
        let (available, total, free, used) = match library_root(settings, &key) {
            Ok(root) => {
                let t = fs2::total_space(&root).ok();
                let f = fs2::available_space(&root).ok();
                let u = match (t, f) {
                    (Some(tv), Some(fv)) => Some(tv.saturating_sub(fv)),
                    _ => None,
                };
                (t.is_some() && f.is_some(), t, f, u)
            }
            Err(_) => (false, None, None, None),
        };
        items.push(json!({
            "id": key,
            "name": name,
            "path": path.display().to_string(),
            "video_count": count,
            "available": available,
            "total": total,
            "free": free,
            "used": used,
        }));
    }

    Ok(json!({
        "default_id": settings.storage_default,
        "items": items,
    }))
}
