//! Disk space monitoring, reservation budgeting, and storage threshold warnings.

use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

use crate::{
    config::Settings,
    error::{ApiError, ApiResult},
    library::get_video,
    locations::library_root,
    media::ops::{CompressParams, EditOp},
};

pub const MIB: u64 = 1024 * 1024;
const SAFETY_HEADROOM: u64 = 64 * MIB;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DeviceId {
    #[cfg(unix)]
    Unix(u64),
    #[cfg(not(unix))]
    Volume(String),
}

fn device_id(path: &Path, fallback_key: &str) -> DeviceId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = fallback_key;
        let dev = fs::metadata(path).map(|m| m.dev()).unwrap_or(0);
        DeviceId::Unix(dev)
    }
    #[cfg(not(unix))]
    {
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let vol = match canon.components().next() {
            Some(std::path::Component::Prefix(p)) => {
                p.as_os_str().to_string_lossy().to_ascii_uppercase()
            }
            _ => fallback_key.to_string(),
        };
        DeviceId::Volume(vol)
    }
}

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

pub fn job_requirements(
    kind: &str,
    edit: Option<&EditOp>,
    target: &str,
    estimate: u64,
) -> HashMap<String, u64> {
    let mut requirements = HashMap::new();
    if estimate > 0 {
        requirements.insert("local".to_string(), estimate);
    }
    if kind == "edit"
        && target != "local"
        && edit.is_some_and(|op| !op.is_download_only())
        && estimate > 0
    {
        // Working files/derived media live on the primary disk; independently
        // reserve a conservative output allowance on the destination disk.
        requirements.insert(target.to_string(), estimate);
    }
    requirements
}

fn compress_target_estimate(
    compress: &CompressParams,
    duration: f64,
    width: &mut f64,
    height: &mut f64,
    fps: &mut f64,
) -> Option<u64> {
    if let Some(res) = compress.resolution {
        let min_dim = width.min(*height);
        if min_dim > 0.0 {
            let scale = (res as f64 / min_dim).min(1.0);
            *width = (*width * scale).ceil();
            *height = (*height * scale).ceil();
        }
    }
    if let Some(max_fps) = compress.max_fps {
        *fps = fps.min(max_fps);
    }
    let target_mb = compress.target_size_mb?;
    if !target_mb.is_finite() || target_mb <= 0.0 {
        return None;
    }
    let target = (target_mb.ceil() as u64).saturating_mul(MIB);
    let playable = if compress.codec == "h265" {
        ((duration * ((*width) * (*height) * (*fps) * 0.5 + 256_000.0) / 8.0 * 1.5).ceil().max(0.0))
            as u64
    } else {
        0
    };
    let a = target.saturating_mul(7) / 2;
    let b = (target.saturating_mul(3) / 2).saturating_add(playable);
    Some(a.max(b).saturating_add(32 * MIB))
}

pub fn edit_bytes(conn: &Connection, edit: &EditOp, ids: &[String]) -> ApiResult<u64> {
    let mut seen = HashSet::new();
    let unique_ids: Vec<&String> = ids.iter().filter(|id| seen.insert((*id).clone())).collect();
    if unique_ids.is_empty() {
        return Err(ApiError::not_found("源视频不存在", "source_video_not_found"));
    }
    let mut videos = Vec::with_capacity(unique_ids.len());
    for vid in unique_ids {
        let v = get_video(conn, vid, false)
            .map_err(|_| ApiError::not_found("源视频不存在", "source_video_not_found"))?;
        videos.push(v);
    }

    let first = &videos[0];
    let durations: Vec<f64> = videos.iter().map(|v| v.duration.max(1.0)).collect();
    let mut duration = durations[0];
    let mut width = if first.width > 0 {
        first.width as f64
    } else {
        1920.0
    };
    let mut height = if first.height > 0 {
        first.height as f64
    } else {
        1080.0
    };
    let mut fps = if first.fps > 0.0 { first.fps } else { 30.0 };

    let mut is_merge = false;
    let mut is_effect = false;
    let mut crf: u8 = 20;

    match edit {
        EditOp::Mixed {
            trim,
            crop,
            rotate,
            speed,
            compress,
            ..
        } => {
            if let Some(seg) = trim {
                duration = (seg.end.min(first.duration) - seg.start).max(0.0);
            }
            if let Some(c) = crop {
                width = c.width as f64;
                height = c.height as f64;
            }
            if let Some(r) = rotate
                && matches!(r.angle, 90 | 270)
            {
                std::mem::swap(&mut width, &mut height);
            }
            if let Some(sp) = speed {
                if !sp.factor.is_finite() || sp.factor <= 0.0 {
                    return Err(ApiError::bad_request(
                        "编辑参数必须是有限数值",
                        "edit_estimate_invalid",
                    ));
                }
                duration /= sp.factor;
            }
            if let Some(est) =
                compress_target_estimate(compress, duration, &mut width, &mut height, &mut fps)
            {
                return Ok(est);
            }
        }
        EditOp::Merge {
            width: w,
            height: h,
            fps: f,
            crf: c,
            ..
        } => {
            is_merge = true;
            crf = *c;
            duration = durations.iter().sum();
            if let Some(w) = w {
                width = *w as f64;
            }
            if let Some(h) = h {
                height = *h as f64;
            }
            if let Some(f) = f {
                fps = *f;
            }
        }
        EditOp::Composite {
            width: w,
            height: h,
            fps: f,
            duration_mode,
            crf: c,
            ..
        } => {
            crf = *c;
            duration = match duration_mode.as_str() {
                "longest" => durations.iter().copied().fold(0.0_f64, f64::max),
                "shortest" => durations.iter().copied().fold(f64::INFINITY, f64::min),
                _ => durations[0],
            };
            width = *w as f64;
            height = *h as f64;
            fps = *f;
        }
        EditOp::Trim { segments, crf: c, .. } => {
            crf = *c;
            duration = segments
                .iter()
                .map(|s| (s.end.min(durations[0]) - s.start).max(0.0))
                .sum();
        }
        EditOp::Speed { factor, crf: c } => {
            crf = *c;
            if !factor.is_finite() || *factor <= 0.0 {
                return Err(ApiError::bad_request(
                    "编辑参数必须是有限数值",
                    "edit_estimate_invalid",
                ));
            }
            duration /= *factor;
        }
        EditOp::Crop {
            width: w,
            height: h,
            crf: c,
            ..
        } => {
            crf = *c;
            width = *w as f64;
            height = *h as f64;
        }
        EditOp::Effect {
            mode,
            start,
            end,
            duration: freeze_dur,
            factor,
            crf: c,
        } => {
            is_effect = true;
            crf = *c;
            match mode.as_str() {
                "freeze" => {
                    duration += *freeze_dur;
                }
                "slow" => {
                    if !factor.is_finite() || *factor <= 0.0 {
                        return Err(ApiError::bad_request(
                            "编辑参数必须是有限数值",
                            "edit_estimate_invalid",
                        ));
                    }
                    let span = (end.unwrap_or(duration).min(duration) - *start).max(0.0);
                    duration += span * (1.0 / *factor - 1.0);
                }
                _ => {
                    let span = (end.unwrap_or(duration).min(duration) - *start).max(0.0);
                    duration += span;
                }
            }
        }
        EditOp::Animation {
            start,
            end,
            width: w,
            fps: f,
            ..
        } => {
            let anim_dur = (end.min(duration) - *start).max(0.0);
            if !anim_dur.is_finite() || width <= 0.0 {
                return Err(ApiError::bad_request(
                    "编辑参数必须是有限数值",
                    "edit_estimate_invalid",
                ));
            }
            let anim_h = (height * (*w as f64) / width).ceil().max(1.0);
            let est = (anim_dur * (*w as f64) * anim_h * (*f as f64) * 4.0).ceil();
            if !est.is_finite() {
                return Err(ApiError::bad_request(
                    "编辑参数必须是有限数值",
                    "edit_estimate_invalid",
                ));
            }
            return Ok((est.max(0.0) as u64).saturating_add(32 * MIB));
        }
        EditOp::ExtractAudio { .. } => {
            let est = (duration * 320_000.0 / 8.0 * 1.2).ceil().max(0.0) as u64;
            return Ok(est.saturating_add(8 * MIB));
        }
        EditOp::Compress {
            codec,
            quality,
            resolution,
            max_fps,
            target_size_mb,
            audio_bitrate,
            preset,
            measure_quality,
        } => {
            let params = CompressParams {
                codec: codec.clone(),
                quality: quality.clone(),
                resolution: *resolution,
                max_fps: *max_fps,
                target_size_mb: *target_size_mb,
                audio_bitrate: *audio_bitrate,
                preset: preset.clone(),
                measure_quality: *measure_quality,
            };
            if let Some(est) =
                compress_target_estimate(&params, duration, &mut width, &mut height, &mut fps)
            {
                return Ok(est);
            }
        }
        EditOp::Rotate { crf: c, .. }
        | EditOp::Watermark { crf: c, .. }
        | EditOp::Adjust { crf: c, .. } => {
            crf = *c;
        }
        EditOp::Mute {}
        | EditOp::Convert { .. }
        | EditOp::EmbedCover {}
        | EditOp::Audio { .. }
        | EditOp::Repair {} => {}
    }

    if !duration.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || !fps.is_finite()
        || duration < 0.0
        || width <= 0.0
        || height <= 0.0
        || fps <= 0.0
    {
        return Err(ApiError::bad_request(
            "编辑参数必须是有限数值",
            "edit_estimate_invalid",
        ));
    }

    let pixel_bits = if crf == 0 {
        12.0
    } else {
        (0.5 * 2.0_f64.powf((20.0 - crf as f64) / 6.0)).max(0.2)
    };
    let source_bitrate = videos
        .iter()
        .zip(durations.iter())
        .map(|(v, &d)| {
            if v.bitrate > 0 {
                v.bitrate as f64
            } else {
                (v.size.max(0) as f64) * 8.0 / d
            }
        })
        .fold(0.0_f64, f64::max);
    let bitrate = source_bitrate.max(width * height * fps * pixel_bits) + 256_000.0;
    let output = (duration * bitrate / 8.0 * 1.25).ceil().max(0.0) as u64;
    let lossless_staging = if is_effect {
        ((durations[0] + duration) * (width * height * fps * 2.0 + 192_000.0))
            .ceil()
            .max(0.0) as u64
    } else {
        0
    };
    let multiplier = if is_merge { 4 } else { 3 };
    Ok(output
        .saturating_mul(multiplier)
        .saturating_add(lossless_staging)
        .saturating_add(32 * MIB))
}

fn by_device(
    plan: &HashMap<String, u64>,
    devices: &HashMap<String, DeviceId>,
) -> HashMap<DeviceId, u64> {
    let mut amounts: HashMap<DeviceId, u64> = HashMap::new();
    for (key, &amount) in plan {
        if key != "local"
            && let Some(dev) = devices.get(key)
        {
            *amounts.entry(dev.clone()).or_insert(0) =
                amounts.get(dev).copied().unwrap_or(0).saturating_add(amount);
        }
    }
    if let Some(&local_amount) = plan.get("local")
        && let Some(local_dev) = devices.get("local")
    {
        let entry = amounts.entry(local_dev.clone()).or_insert(0);
        *entry = (*entry).max(local_amount);
    }
    amounts
}

fn dir_written_bytes(root: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return 0;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(m) = fs::symlink_metadata(&path) else {
                continue;
            };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                stack.push(path);
            } else if m.is_file() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn storage_snapshot_for(
    conn: &Connection,
    settings: &Settings,
    extra: Option<&HashMap<String, u64>>,
    exclude_upload: Option<&str>,
    exclude_job: Option<&str>,
) -> rusqlite::Result<Value> {
    let mut keys = vec!["local".to_string()];
    keys.extend(settings.storage_locations.keys().cloned());

    let mut devices: HashMap<String, DeviceId> = HashMap::new();
    let mut usages: HashMap<DeviceId, (u64, u64)> = HashMap::new();

    for key in &keys {
        let root_opt = if key == "local" {
            let _ = fs::create_dir_all(&settings.data_dir);
            Some(settings.data_dir.clone())
        } else {
            library_root(settings, key).ok()
        };
        if let Some(root) = root_opt
            && let (Ok(total), Ok(free)) = (fs2::total_space(&root), fs2::available_space(&root))
        {
            let dev = device_id(&root, key);
            devices.insert(key.clone(), dev.clone());
            usages.entry(dev).or_insert((total, free));
        } else if key == "local" {
            let dev = device_id(&settings.data_dir, "local");
            devices.insert("local".to_string(), dev.clone());
            usages.entry(dev).or_insert((0, 0));
        }
    }

    let mut reserved: HashMap<DeviceId, u64> = HashMap::new();
    let local_dev = devices.get("local").cloned();

    let mut reserve_plan = |plan: &HashMap<String, u64>, written: u64| {
        let mut amounts = by_device(plan, &devices);
        if let Some(ref ldev) = local_dev
            && let Some(val) = amounts.get_mut(ldev)
        {
            *val = val.saturating_sub(written);
        }
        for (dev, amount) in amounts {
            *reserved.entry(dev).or_insert(0) =
                reserved.get(&dev).copied().unwrap_or(0).saturating_add(amount);
        }
    };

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
            let part_path = settings.tmp_dir().join(format!("upload-{id}.part"));
            let written = fs::metadata(&part_path)
                .map(|m| m.len())
                .unwrap_or_else(|_| received.max(0) as u64);
            let plan = upload_requirements(sz, &storage_id, settings);
            reserve_plan(&plan, written);
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT id, kind, params FROM jobs WHERE status IN ('queued', 'running', 'paused')",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, kind, raw_params) = row?;
            if exclude_job == Some(id.as_str()) {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(&raw_params) else {
                continue;
            };
            let mut plan: HashMap<String, u64> = HashMap::new();
            if let Some(obj) = val.get("storage_plan").and_then(|v| v.as_object()) {
                for (loc, bytes) in obj {
                    if let Some(b) = bytes.as_u64() {
                        *plan.entry(loc.clone()).or_insert(0) += b;
                    }
                }
            } else if let Some(b) = val
                .get("storage_bytes")
                .or_else(|| val.get("estimated_bytes"))
                .and_then(|v| v.as_u64())
            {
                let target = val
                    .get("output")
                    .and_then(|o| o.get("storage_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("local");
                let edit = val
                    .get("edit")
                    .and_then(|e| serde_json::from_value::<EditOp>(e.clone()).ok());
                plan = job_requirements(&kind, edit.as_ref(), target, b);
            }
            if !plan.is_empty() {
                let written = dir_written_bytes(&settings.tmp_dir().join(format!("job-{id}")));
                reserve_plan(&plan, written);
            }
        }
    }

    let default_requested: HashMap<String, u64>;
    let requested = match extra {
        Some(map) => map,
        None => {
            default_requested = HashMap::from([("local".to_string(), 0u64)]);
            &default_requested
        }
    };
    let requested_devices = by_device(requested, &devices);

    let mut sufficient = true;
    for (key, &amount) in requested {
        if amount > 0 && !devices.contains_key(key) {
            sufficient = false;
        }
    }
    for (dev, &amount) in &requested_devices {
        if let Some(&(_total, free)) = usages.get(dev) {
            let res = reserved.get(dev).copied().unwrap_or(0);
            let avail = free.saturating_sub(res);
            if avail < amount.saturating_add(SAFETY_HEADROOM) {
                sufficient = false;
            }
        }
    }

    let mut locations = Vec::with_capacity(keys.len());
    for key in &keys {
        let Some(dev) = devices.get(key) else {
            locations.push(json!({
                "id": key,
                "available": false,
                "free": Value::Null,
                "total": Value::Null,
                "reserved_bytes": Value::Null,
                "available_bytes": Value::Null,
                "warning_bytes": Value::Null,
                "low_space": false,
                "required_bytes": requested.get(key).copied().unwrap_or(0),
            }));
            continue;
        };
        let &(loc_total, loc_free) = usages.get(dev).unwrap_or(&(0, 0));
        let loc_res = reserved.get(dev).copied().unwrap_or(0);
        let loc_avail = loc_free.saturating_sub(loc_res);
        let pct_bytes = if settings.storage_warning_percent > 0 {
            ((loc_total as u128 * settings.storage_warning_percent as u128).div_ceil(100)) as u64
        } else {
            0
        };
        let threshold = settings
            .storage_warning_mb
            .saturating_mul(MIB)
            .max(pct_bytes);
        let loc_low = loc_avail < threshold;
        let loc_req = requested_devices.get(dev).copied().unwrap_or(0);
        locations.push(json!({
            "id": key,
            "available": true,
            "free": loc_free,
            "total": loc_total,
            "reserved_bytes": loc_res,
            "available_bytes": loc_avail,
            "warning_bytes": threshold,
            "low_space": loc_low,
            "required_bytes": loc_req,
        }));
    }

    let low_space = locations
        .iter()
        .any(|item| item.get("low_space").and_then(|v| v.as_bool()).unwrap_or(false));
    let primary = &locations[0];

    Ok(json!({
        "id": primary["id"],
        "available": primary["available"],
        "total": primary["total"],
        "free": primary["free"],
        "reserved_bytes": primary["reserved_bytes"],
        "available_bytes": primary["available_bytes"],
        "required_bytes": primary["required_bytes"],
        "warning_bytes": primary["warning_bytes"],
        "low_space": low_space,
        "sufficient": sufficient,
        "warning_mb": settings.storage_warning_mb,
        "warning_percent": settings.storage_warning_percent,
        "locations": locations,
    }))
}

pub fn check_budget(
    conn: &Connection,
    settings: &Settings,
    requirements: &HashMap<String, u64>,
    exclude_upload: Option<&str>,
) -> ApiResult<()> {
    for (loc, &need) in requirements {
        if need > 0 && loc != "local" {
            library_root(settings, loc)?;
        }
    }
    let state = storage_snapshot_for(conn, settings, Some(requirements), exclude_upload, None)?;
    if !state
        .get("sufficient")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let mut err = ApiError::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage_budget_exceeded",
            "磁盘可用空间不足，请清理空间或取消未完成任务后重试",
        );
        if let Some(obj) = state.as_object() {
            for (k, v) in obj {
                err = err.with_param(k.clone(), v.clone());
            }
        }
        return Err(err);
    }
    Ok(())
}

pub fn storage_snapshot(
    conn: &Connection,
    settings: &Settings,
    extra: Option<&HashMap<String, u64>>,
) -> rusqlite::Result<Value> {
    storage_snapshot_for(conn, settings, extra, None, None)
}
