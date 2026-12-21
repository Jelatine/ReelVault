//! Disk space monitoring, reservation budgeting, and storage threshold warnings.

use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::{
    config::Settings,
    error::{ApiError, ApiResult},
    locations::library_root,
};

pub const MIB: u64 = 1024 * 1024;

pub fn upload_bytes(size: u64, settings: &Settings) -> u64 {
    let copies = if size <= settings.playable_eager_max_mb * MIB {
        4
    } else {
        1
    };
    size.saturating_mul(copies).saturating_add(32 * MIB)
}

pub fn upload_requirements(
    size: u64,
    storage_id: &str,
    settings: &Settings,
) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    map.insert("local".to_string(), upload_bytes(size, settings));
    if storage_id != "local" {
        map.insert(storage_id.to_string(), size);
    }
    map
}

pub fn reserved_by_location(
    conn: &Connection,
    settings: &Settings,
    exclude_upload: Option<&str>,
) -> rusqlite::Result<HashMap<String, u64>> {
    let mut reserved: HashMap<String, u64> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, size, received, storage_id FROM uploads")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, size, received, storage_id) = row?;
            if exclude_upload == Some(id.as_str()) {
                continue;
            }
            let sz = size.max(0) as u64;
            let rec = received.max(0) as u64;
            let local_need = upload_bytes(sz, settings).saturating_sub(rec);
            *reserved.entry("local".to_string()).or_insert(0) += local_need;
            if storage_id != "local" {
                *reserved.entry(storage_id).or_insert(0) += sz;
            }
        }
    }
    {
        let mut stmt = conn
            .prepare("SELECT params FROM jobs WHERE status IN ('queued', 'running', 'paused')")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            if let Ok(val) = serde_json::from_str::<Value>(&row?) {
                if let Some(plan) = val.get("storage_plan").and_then(|v| v.as_object()) {
                    for (loc, bytes) in plan {
                        if let Some(b) = bytes.as_u64() {
                            *reserved.entry(loc.clone()).or_insert(0) += b;
                        }
                    }
                } else if let Some(b) = val.get("storage_bytes").and_then(|v| v.as_u64()) {
                    *reserved.entry("local".to_string()).or_insert(0) += b;
                }
            }
        }
    }
    Ok(reserved)
}

pub fn check_budget(
    conn: &Connection,
    settings: &Settings,
    requirements: &HashMap<String, u64>,
    exclude_upload: Option<&str>,
) -> ApiResult<()> {
    let reserved = reserved_by_location(conn, settings, exclude_upload)?;
    for (loc, need) in requirements {
        let root = library_root(settings, loc)?;
        let free = fs2::available_space(&root).unwrap_or(0);
        let already = reserved.get(loc).copied().unwrap_or(0);
        let available = free.saturating_sub(already);
        if *need > available {
            return Err(ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "insufficient_storage",
                "磁盘剩余空间不足，请清理空间或更换存储位置",
            )
            .with_param("location_id", loc.clone())
            .with_param("required_bytes", *need)
            .with_param("available_bytes", available));
        }
    }
    Ok(())
}

pub fn storage_snapshot(
    conn: &Connection,
    settings: &Settings,
    extra: &HashMap<String, u64>,
) -> rusqlite::Result<Value> {
    let reserved = reserved_by_location(conn, settings, None)?;
    let total = fs2::total_space(&settings.data_dir).unwrap_or(0);
    let free = fs2::available_space(&settings.data_dir).unwrap_or(0);
    let used = total.saturating_sub(free);
    let local_reserved = reserved.get("local").copied().unwrap_or(0);
    let local_extra = extra.get("local").copied().unwrap_or(0);
    let effective_free = free.saturating_sub(local_reserved);
    let projected_free = effective_free.saturating_sub(local_extra);

    let pct_free = if total > 0 {
        (effective_free as f64 / total as f64) * 100.0
    } else {
        100.0
    };
    let warn_bytes = settings.storage_warning_mb * MIB;
    let low = (warn_bytes > 0 && effective_free < warn_bytes)
        || (settings.storage_warning_percent > 0
            && pct_free < settings.storage_warning_percent as f64);

    let mut locations = Vec::new();
    let mut keys = vec!["local".to_string()];
    keys.extend(settings.storage_locations.keys().cloned());
    for key in keys {
        let name = if key == "local" {
            "主存储".to_string()
        } else {
            settings
                .storage_locations
                .get(&key)
                .map(|r| r.name.clone())
                .unwrap_or_else(|| key.clone())
        };
        let (available, loc_total, loc_free) = match library_root(settings, &key) {
            Ok(root) => (
                true,
                fs2::total_space(&root).unwrap_or(0),
                fs2::available_space(&root).unwrap_or(0),
            ),
            Err(_) => (false, 0, 0),
        };
        let loc_res = reserved.get(&key).copied().unwrap_or(0);
        let loc_req = extra.get(&key).copied().unwrap_or(0);
        let loc_avail = loc_free.saturating_sub(loc_res);
        let enough = available && loc_req <= loc_avail;
        locations.push(json!({
            "id": key,
            "name": name,
            "available": available,
            "total": loc_total,
            "free": loc_free,
            "reserved": loc_res,
            "required": loc_req,
            "projected_free": loc_avail.saturating_sub(loc_req),
            "enough": enough,
        }));
    }

    let enough = locations.iter().all(|l| {
        l.get("required").and_then(|v| v.as_u64()).unwrap_or(0) == 0
            || l.get("enough").and_then(|v| v.as_bool()).unwrap_or(false)
    });

    Ok(json!({
        "disk": { "total": total, "used": used, "free": free },
        "reserved_bytes": local_reserved,
        "required_bytes": local_extra,
        "available_bytes": effective_free,
        "projected_free_bytes": projected_free,
        "warning_mb": settings.storage_warning_mb,
        "warning_percent": settings.storage_warning_percent,
        "warning": low,
        "enough": enough,
        "locations": locations,
    }))
}
