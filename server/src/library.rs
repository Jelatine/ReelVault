//! Shared video library helpers: serialization, metadata parsing, tag sync, file cleanup,
//! and stream target resolution.

use chrono::{DateTime, Utc};
use pinyin::ToPinyin;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use crate::{
    auth::parse_sqlite_dt,
    config::Settings,
    db::udfs::latin,
    error::{ApiError, ApiResult},
};

pub const VIDEO_EXTENSIONS: &[&str] = &[
    ".mp4", ".m4v", ".mov", ".mkv", ".webm", ".avi", ".wmv", ".flv", ".ts", ".m2ts", ".mts",
    ".mpg", ".mpeg", ".3gp", ".ogv",
];

pub fn is_video_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

pub fn location_of(file_path: &str) -> String {
    if let Some(rest) = file_path.strip_prefix("volumes/")
        && let Some((id, _)) = rest.split_once('/')
    {
        return id.to_string();
    }
    "local".to_string()
}

pub fn ext_of(name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        ext
    } else {
        ".mp4".to_string()
    }
}

pub fn stem_of(name: &str) -> String {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video")
        .to_string()
}

pub fn normalize_pinyin_query(value: &str) -> Option<String> {
    let norm = latin(value);
    if !norm.is_empty()
        && norm.bytes().all(|b| b.is_ascii_alphanumeric())
        && norm.bytes().any(|b| b.is_ascii_alphabetic())
    {
        Some(norm)
    } else {
        None
    }
}

pub fn index_letter(name: &str) -> String {
    let trimmed = name.trim();
    let Some(first) = trimmed.chars().next() else {
        return "#".to_string();
    };
    let letter = if let Some(py) = first.to_pinyin() {
        latin(py.plain()).chars().next().unwrap_or('#')
    } else {
        latin(&first.to_string()).chars().next().unwrap_or('#')
    };
    if letter.is_ascii_alphabetic() {
        letter.to_ascii_uppercase().to_string()
    } else {
        "#".to_string()
    }
}

pub fn parse_iso_utc(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('Z', "+00:00");
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(naive.and_utc());
        }
    }
    None
}

fn parse_iso6709(location: &str) -> Option<Value> {
    let s = location.trim().trim_end_matches('/');
    let bytes = s.as_bytes();
    if bytes.is_empty() || !(bytes[0] == b'+' || bytes[0] == b'-') {
        return None;
    }
    let mut signs = Vec::new();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'+' || b == b'-' {
            signs.push(idx);
        }
    }
    if signs.len() < 2 || signs.len() > 3 {
        return None;
    }
    let lat: f64 = s[signs[0]..signs[1]].parse().ok()?;
    let lon_end = if signs.len() == 3 { signs[2] } else { s.len() };
    let lon: f64 = s[signs[1]..lon_end].parse().ok()?;
    let alt: Option<f64> = if signs.len() == 3 {
        let a: f64 = s[signs[2]..].parse().ok()?;
        if !a.is_finite() {
            return None;
        }
        Some(a)
    } else {
        None
    };
    if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
        Some(json!({ "latitude": lat, "longitude": lon, "altitude": alt }))
    } else {
        None
    }
}

pub fn source_metadata(meta: &Map<String, Value>) -> Map<String, Value> {
    let lower: HashMap<String, &Value> = meta.iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
    let first = |keys: &[&str]| -> Option<String> {
        for &k in keys {
            if let Some(Value::String(s)) = lower.get(k) {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
        None
    };

    let mut captured: Option<String> = None;
    for k in [
        "com.apple.quicktime.creationdate",
        "creationdate",
        "creation_time",
        "date_time_original",
    ] {
        if let Some(Value::String(raw)) = lower.get(k)
            && let Some(dt) = parse_iso_utc(raw)
        {
            captured = Some(dt.to_rfc3339());
            break;
        }
    }

    let gps = first(&[
        "com.apple.quicktime.location.iso6709",
        "location.iso6709",
        "location",
        "gpscoordinates",
    ])
    .and_then(|raw| parse_iso6709(&raw));

    let mut out = Map::new();
    out.insert(
        "captured_at".to_string(),
        captured.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert(
        "device_make".to_string(),
        first(&["com.apple.quicktime.make", "make", "manufacturer"])
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert(
        "device_model".to_string(),
        first(&[
            "com.apple.quicktime.model",
            "model",
            "camera_model",
            "device.model",
        ])
        .map(Value::String)
        .unwrap_or(Value::Null),
    );
    out.insert("gps".to_string(), gps.unwrap_or(Value::Null));
    out
}

pub fn metadata_values(
    meta: &Map<String, Value>,
    overrides: &Map<String, Value>,
    custom_fields: &Value,
) -> Value {
    let source = source_metadata(meta);
    let mut overridden: Vec<&String> = overrides.keys().collect();
    overridden.sort();
    json!({
        "device_make": overrides.get("device_make").cloned().unwrap_or_else(|| source.get("device_make").cloned().unwrap_or(Value::Null)),
        "device_model": overrides.get("device_model").cloned().unwrap_or_else(|| source.get("device_model").cloned().unwrap_or(Value::Null)),
        "gps": overrides.get("gps").cloned().unwrap_or_else(|| source.get("gps").cloned().unwrap_or(Value::Null)),
        "custom_fields": if custom_fields.is_object() { custom_fields.clone() } else { json!({}) },
        "overridden": overridden,
    })
}

pub fn media_details(meta: &Map<String, Value>) -> Value {
    const KEYS: &[&str] = &[
        "pix_fmt",
        "video_profile",
        "video_level",
        "video_bitrate",
        "color_transfer",
        "coded_width",
        "coded_height",
        "sample_rate",
        "channels",
        "channel_layout",
        "audio_bitrate",
        "variable_frame_rate",
        "nominal_fps",
        "auto_cover_time",
        "custom_cover",
        "dolby_vision_profile",
    ];
    let mut out = Map::new();
    for &k in KEYS {
        if let Some(v) = meta.get(k) {
            let truthy = match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(o) => !o.is_empty(),
            };
            if truthy {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

#[derive(Debug, Clone)]
pub struct VideoRow {
    pub id: String,
    pub title: String,
    pub description: String,
    pub rating: i64,
    pub favorite: bool,
    pub captured_at: Option<String>,
    pub original_name: String,
    pub file_path: String,
    pub playable_path: Option<String>,
    pub source_path: Option<String>,
    pub source_video_id: Option<String>,
    pub edit_params: Option<Value>,
    pub edited_at: Option<String>,
    pub edit_sources: Value,
    pub folder_id: Option<i64>,
    pub status: String,
    pub error: Option<String>,
    pub size: i64,
    pub duration: f64,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub bitrate: i64,
    pub container: String,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub meta: Map<String, Value>,
    pub metadata_overrides: Map<String, Value>,
    pub custom_fields: Value,
    pub has_poster: bool,
    pub has_preview: bool,
    pub has_sprite: bool,
    pub asset_version: i64,
    pub cover_time: Option<f64>,
    pub created_at: String,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

pub const VIDEO_SELECT_COLS: &str = "videos.id, videos.title, videos.description, videos.rating, videos.favorite, videos.captured_at, videos.original_name, videos.file_path, videos.playable_path, videos.source_path, videos.source_video_id, videos.edit_params, videos.edited_at, videos.edit_sources, videos.folder_id, videos.status, videos.error, videos.size, videos.duration, videos.width, videos.height, videos.fps, videos.bitrate, videos.container, videos.video_codec, videos.audio_codec, videos.meta, videos.metadata_overrides, videos.custom_fields, videos.has_poster, videos.has_preview, videos.has_sprite, videos.asset_version, videos.cover_time, videos.created_at, videos.updated_at, videos.deleted_at";

impl VideoRow {
    pub fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let edit_params_raw: Option<String> = r.get(11)?;
        let edit_sources_raw: Option<String> = r.get(13)?;
        let meta_raw: Option<String> = r.get(26)?;
        let overrides_raw: Option<String> = r.get(27)?;
        let custom_raw: Option<String> = r.get(28)?;

        Ok(Self {
            id: r.get(0)?,
            title: r.get(1)?,
            description: r.get(2)?,
            rating: r.get(3)?,
            favorite: r.get(4)?,
            captured_at: r.get(5)?,
            original_name: r.get(6)?,
            file_path: r.get(7)?,
            playable_path: r.get(8)?,
            source_path: r.get(9)?,
            source_video_id: r.get(10)?,
            edit_params: edit_params_raw.and_then(|s| serde_json::from_str(&s).ok()),
            edited_at: r.get(12)?,
            edit_sources: edit_sources_raw
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!([])),
            folder_id: r.get(14)?,
            status: r.get(15)?,
            error: r.get(16)?,
            size: r.get(17)?,
            duration: r.get(18)?,
            width: r.get(19)?,
            height: r.get(20)?,
            fps: r.get(21)?,
            bitrate: r.get(22)?,
            container: r.get(23)?,
            video_codec: r.get(24)?,
            audio_codec: r.get(25)?,
            meta: meta_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default(),
            metadata_overrides: overrides_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default(),
            custom_fields: custom_raw
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({})),
            has_poster: r.get(29)?,
            has_preview: r.get(30)?,
            has_sprite: r.get(31)?,
            asset_version: r.get(32)?,
            cover_time: r.get(33)?,
            created_at: r.get(34)?,
            updated_at: r.get(35)?,
            deleted_at: r.get(36)?,
        })
    }

    pub fn to_json(&self, tags: Vec<String>) -> Value {
        let base = format!("/api/videos/{}", self.id);
        let ver = self.asset_version;
        let poster_suffix = self
            .meta
            .get("poster_version")
            .and_then(|v| {
                v.as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            })
            .map(|p| format!("&p={p}"))
            .unwrap_or_default();
        let sprite_suffix = self
            .meta
            .get("sprite_version")
            .and_then(|v| {
                v.as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            })
            .map(|s| format!("&s={s}"))
            .unwrap_or_default();
        let waveform_url = self
            .meta
            .get("waveform_version")
            .and_then(|v| {
                v.as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            })
            .map(|w| format!("{base}/waveform.json?v={ver}&w={w}"));
        let rotation = self
            .meta
            .get("rotation")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let fmt_opt_dt = |opt: &Option<String>| -> Option<String> {
            opt.as_deref().map(|s| parse_sqlite_dt(s).to_rfc3339())
        };

        json!({
            "id": self.id,
            "storage_id": location_of(&self.file_path),
            "title": self.title,
            "description": self.description,
            "source_video_id": self.source_video_id,
            "edit_params": self.edit_params,
            "edited_at": fmt_opt_dt(&self.edited_at),
            "rating": self.rating,
            "favorite": self.favorite,
            "captured_at": fmt_opt_dt(&self.captured_at),
            "metadata": metadata_values(&self.meta, &self.metadata_overrides, &self.custom_fields),
            "original_name": self.original_name,
            "folder_id": self.folder_id,
            "status": self.status,
            "error": self.error,
            "size": self.size,
            "duration": self.duration,
            "width": self.width,
            "height": self.height,
            "fps": self.fps,
            "bitrate": self.bitrate,
            "container": self.container,
            "video_codec": self.video_codec,
            "audio_codec": self.audio_codec,
            "rotation": rotation,
            "media": media_details(&self.meta),
            "cover_time": self.cover_time,
            "integrity": self.meta.get("integrity").cloned().unwrap_or(Value::Null),
            "tags": tags,
            "created_at": parse_sqlite_dt(&self.created_at).to_rfc3339(),
            "updated_at": fmt_opt_dt(&self.updated_at),
            "deleted_at": fmt_opt_dt(&self.deleted_at),
            "stream_url": format!("{base}/stream?v={ver}"),
            "download_url": format!("{base}/download"),
            "poster_url": if self.has_poster { Some(format!("{base}/poster.jpg?v={ver}{poster_suffix}")) } else { None },
            "preview_url": if self.has_preview { Some(format!("{base}/preview.mp4?v={ver}")) } else { None },
            "thumbnails_url": if self.has_sprite { Some(format!("{base}/thumbnails.vtt?v={ver}{sprite_suffix}")) } else { None },
            "waveform_url": waveform_url,
        })
    }
}

pub fn load_tags_for_videos(
    conn: &Connection,
    video_ids: &[String],
) -> rusqlite::Result<HashMap<String, Vec<String>>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    if video_ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; video_ids.len()].join(",");
    let sql = format!(
        "SELECT vt.video_id, t.name FROM video_tags vt
         JOIN tags t ON t.id = vt.tag_id
         WHERE vt.video_id IN ({placeholders})
         ORDER BY t.name ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params = rusqlite::params_from_iter(video_ids.iter());
    let rows = stmt.query_map(params, |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (vid, tag) = row?;
        map.entry(vid).or_default().push(tag);
    }
    Ok(map)
}

pub fn get_video(conn: &Connection, video_id: &str, allow_deleted: bool) -> ApiResult<VideoRow> {
    let sql = format!("SELECT {VIDEO_SELECT_COLS} FROM videos WHERE id = ?1");
    let row = conn
        .query_row(&sql, [video_id], VideoRow::from_row)
        .optional()?;
    match row {
        Some(v) if allow_deleted || v.deleted_at.is_none() => Ok(v),
        _ => Err(ApiError::not_found("视频不存在", "video_not_found")),
    }
}

pub fn video_json(conn: &Connection, v: &VideoRow) -> rusqlite::Result<Value> {
    let mut map = load_tags_for_videos(conn, std::slice::from_ref(&v.id))?;
    Ok(v.to_json(map.remove(&v.id).unwrap_or_default()))
}

pub fn videos_json(conn: &Connection, rows: &[VideoRow]) -> rusqlite::Result<Vec<Value>> {
    let ids: Vec<String> = rows.iter().map(|v| v.id.clone()).collect();
    let mut map = load_tags_for_videos(conn, &ids)?;
    Ok(rows
        .iter()
        .map(|v| v.to_json(map.remove(&v.id).unwrap_or_default()))
        .collect())
}

pub fn folder_exists(conn: &Connection, folder_id: Option<i64>) -> rusqlite::Result<bool> {
    let Some(id) = folder_id else {
        return Ok(true);
    };
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM folders WHERE id = ?1)",
        [id],
        |r| r.get(0),
    )
}

pub fn set_video_tags(conn: &Connection, video_id: &str, names: &[String]) -> rusqlite::Result<()> {
    let clean: BTreeSet<String> = names
        .iter()
        .map(|n| n.trim().chars().take(64).collect::<String>())
        .filter(|n| !n.is_empty())
        .collect();

    conn.execute("DELETE FROM video_tags WHERE video_id = ?1", [video_id])?;
    for name in clean {
        conn.execute("INSERT OR IGNORE INTO tags (name) VALUES (?1)", [&name])?;
        let tag_id: i64 =
            conn.query_row("SELECT id FROM tags WHERE name = ?1", [&name], |r| r.get(0))?;
        conn.execute(
            "INSERT OR IGNORE INTO video_tags (video_id, tag_id) VALUES (?1, ?2)",
            params![video_id, tag_id],
        )?;
    }
    Ok(())
}

pub fn delete_video_files(settings: &Settings, video: &VideoRow) {
    let _ = fs::remove_file(settings.resolve_media_path(&video.file_path));
    if let Some(playable) = &video.playable_path {
        let _ = fs::remove_file(settings.resolve_media_path(playable));
    }
    let _ = fs::remove_dir_all(settings.derived_dir().join(&video.id));
}

pub fn stream_path(settings: &Settings, video: &VideoRow, hevc: bool) -> PathBuf {
    let is_hdr = matches!(
        video.meta.get("color_transfer").and_then(|v| v.as_str()),
        Some("smpte2084" | "arib-std-b67")
    );
    let dv_profile = video
        .meta
        .get("dolby_vision_profile")
        .and_then(|v| v.as_i64());
    if hevc && video.video_codec == "hevc" && !is_hdr && dv_profile != Some(5) {
        if let Some(hevc_rel) = video
            .meta
            .get("hevc_playable_path")
            .and_then(|v| v.as_str())
        {
            let candidate = settings.resolve_media_path(hevc_rel);
            if candidate.is_file() {
                return candidate;
            }
        }
        let orig = settings.resolve_media_path(&video.file_path);
        if matches!(video.container.as_str(), "mp4" | "mov") && orig.is_file() {
            return orig;
        }
    }
    if let Some(playable) = &video.playable_path {
        let candidate = settings.resolve_media_path(playable);
        if candidate.is_file() {
            return candidate;
        }
    }
    settings.resolve_media_path(&video.file_path)
}
