//! Background job handlers: ingest, sprite, playable, hls, integrity, probe, scenes,
//! duplicates, analysis (crop-detect / silence-detect), and edit dispatch hook.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{fs, path::Path};
use uuid::Uuid;

use crate::{
    auth::format_sqlite_dt,
    jobs::{JobManager, JobRow},
    library::{get_video, parse_iso_utc, source_metadata},
    media::{
        derive::{
            check_integrity, default_cover_time, detect_crop, detect_scenes, detect_silence,
            make_hls, make_playable, make_poster, make_preview, make_sprite, make_waveform,
            sha256_file,
        },
        ffmpeg::{FfmpegError, JobControl},
        probe::{MediaInfo, probe_file},
    },
    routes::bookmarks::video_signature,
    storage::MIB,
};

pub async fn dispatch(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    match job.kind.as_str() {
        "ingest" => handle_ingest(mgr, job, ctrl).await,
        "sprite" => handle_sprite(mgr, job, ctrl).await,
        "playable" => handle_playable(mgr, job, ctrl).await,
        "hls" => handle_hls(mgr, job, ctrl).await,
        "integrity" => handle_integrity(mgr, job, ctrl).await,
        "probe" => handle_probe(mgr, job).await,
        "scenes" => handle_scenes(mgr, job, ctrl).await,
        "duplicates" => handle_duplicates(mgr, job, ctrl).await,
        "analysis" => handle_analysis(mgr, job, ctrl).await,
        "edit" => crate::media::ops::exec::execute_edit(mgr, job, ctrl).await,
        other => Err(FfmpegError::Io(format!("未知任务类型：{other}"))),
    }
}

fn apply_probe_to_db(
    mgr: &JobManager,
    video_id: &str,
    info: &MediaInfo,
    size: u64,
) -> Result<(), FfmpegError> {
    mgr.db
        .write(|conn| {
            let cur_meta_raw: Option<String> = conn
                .query_row("SELECT meta FROM videos WHERE id = ?1", [video_id], |r| r.get(0))
                .optional()?;
            let mut merged = cur_meta_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            merged.remove("integrity");
            for (k, v) in info.to_meta() {
                merged.insert(k, v);
            }
            let overrides_raw: Option<String> = conn
                .query_row(
                    "SELECT metadata_overrides FROM videos WHERE id = ?1",
                    [video_id],
                    |r| r.get(0),
                )
                .optional()?;
            let has_cap_override = overrides_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.as_object().cloned())
                .is_some_and(|m| m.contains_key("captured_at"));
            let captured_at = if !has_cap_override {
                source_metadata(&merged)
                    .get("captured_at")
                    .and_then(|v| v.as_str())
                    .and_then(parse_iso_utc)
                    .map(format_sqlite_dt)
            } else {
                None
            };
            let now = format_sqlite_dt(Utc::now());
            if let Some(cap) = captured_at {
                conn.execute(
                    "UPDATE videos SET size=?1, duration=?2, width=?3, height=?4, fps=?5, bitrate=?6,
                     container=?7, video_codec=?8, audio_codec=?9, meta=?10, captured_at=?11, updated_at=?12
                     WHERE id=?13",
                    params![
                        size as i64,
                        info.duration,
                        info.width,
                        info.height,
                        info.fps,
                        info.bitrate,
                        info.container,
                        info.video_codec,
                        info.audio_codec,
                        Value::Object(merged).to_string(),
                        cap,
                        now,
                        video_id,
                    ],
                )?;
            } else {
                conn.execute(
                    "UPDATE videos SET size=?1, duration=?2, width=?3, height=?4, fps=?5, bitrate=?6,
                     container=?7, video_codec=?8, audio_codec=?9, meta=?10, updated_at=?11
                     WHERE id=?12",
                    params![
                        size as i64,
                        info.duration,
                        info.width,
                        info.height,
                        info.fps,
                        info.bitrate,
                        info.container,
                        info.video_codec,
                        info.audio_codec,
                        Value::Object(merged).to_string(),
                        now,
                        video_id,
                    ],
                )?;
            }
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

async fn handle_ingest(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, true)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);

    mgr.update_progress(&job.id, 0.1, Some("正在探测媒体信息"));
    let info = probe_file(&settings.ffprobe, &src).await?;
    apply_probe_to_db(mgr, vid, &info, size)?;

    let derived = settings.derived_dir().join(vid);
    fs::create_dir_all(&derived).map_err(|e| FfmpegError::Io(e.to_string()))?;

    let poster_path = derived.join("poster.jpg");
    let custom_cover = video
        .meta
        .get("custom_cover")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut auto_cover_time: Option<f64> = None;
    let mut poster_updated = false;
    let has_poster = if custom_cover {
        poster_path.is_file()
    } else {
        if ctrl.is_canceled() {
            return Err(FfmpegError::Canceled);
        }
        mgr.update_progress(&job.id, 0.2, Some("正在生成封面"));
        let target_time = video.cover_time.unwrap_or_else(|| default_cover_time(&info));
        match make_poster(&settings.ffmpeg, &src, target_time, &poster_path, &info).await {
            Ok(actual_time) => {
                if video.cover_time.is_none() {
                    auto_cover_time = Some(actual_time);
                }
                poster_updated = true;
                true
            }
            Err(FfmpegError::Canceled) => return Err(FfmpegError::Canceled),
            Err(e) => {
                mgr.add_log(&job.id, "warning", &format!("封面生成跳过：{e}"));
                poster_path.is_file()
            }
        }
    };

    if poster_updated {
        let poster_ver = Utc::now().timestamp();
        let _ = mgr.db.write(|conn| {
            if let Some(raw) = conn
                .query_row("SELECT meta FROM videos WHERE id = ?1", [vid], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                && let Ok(mut val) = serde_json::from_str::<Value>(&raw)
                && let Some(map) = val.as_object_mut()
            {
                map.insert("poster_version".into(), json!(poster_ver));
                if let Some(t) = auto_cover_time {
                    map.insert("auto_cover_time".into(), json!(t));
                }
                conn.execute(
                    "UPDATE videos SET meta = ?1 WHERE id = ?2",
                    params![val.to_string(), vid],
                )?;
            }
            Ok(())
        });
    }

    mgr.update_progress(&job.id, 0.35, Some("正在生成悬停预览"));
    let preview_path = derived.join("preview.mp4");
    let has_preview = match make_preview(&settings.ffmpeg, &src, &info, &preview_path, ctrl).await {
        Ok(()) => true,
        Err(FfmpegError::Canceled) => return Err(FfmpegError::Canceled),
        Err(e) => {
            mgr.add_log(&job.id, "warning", &format!("预览生成跳过：{e}"));
            false
        }
    };

    mgr.update_progress(&job.id, 0.55, Some("正在生成进度条缩略图"));
    let sprite_path = derived.join("sprite.jpg");
    let vtt_path = derived.join("thumbnails.vtt");
    let sprite_url = format!("/api/videos/{vid}/sprite.jpg?v={}", video.asset_version);
    let has_sprite = match make_sprite(
        &settings.ffmpeg,
        &src,
        &info,
        &sprite_path,
        &vtt_path,
        &sprite_url,
    )
    .await
    {
        Ok(()) => true,
        Err(FfmpegError::Canceled) => return Err(FfmpegError::Canceled),
        Err(e) => {
            mgr.add_log(&job.id, "warning", &format!("缩略图生成跳过：{e}"));
            false
        }
    };

    if info.has_audio {
        mgr.update_progress(&job.id, 0.72, Some("正在提取音频波形"));
        let wave_path = derived.join("waveform.json");
        if make_waveform(&settings.ffmpeg, &src, info.duration, &wave_path)
            .await
            .is_ok()
        {
            let _ = mgr.db.write(|conn| {
                if let Some(raw) = conn
                    .query_row("SELECT meta FROM videos WHERE id = ?1", [vid], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    && let Ok(mut val) = serde_json::from_str::<Value>(&raw)
                    && let Some(map) = val.as_object_mut()
                {
                    map.insert("waveform_version".into(), json!(Utc::now().timestamp()));
                    conn.execute(
                        "UPDATE videos SET meta = ?1 WHERE id = ?2",
                        params![val.to_string(), vid],
                    )?;
                }
                Ok(())
            });
        }
    }

    let mut playable_rel: Option<String> = None;
    let eager_limit = settings.playable_eager_max_mb * MIB;
    if !info.is_browser_playable() && info.video_codec != "hevc" && size <= eager_limit {
        mgr.update_progress(&job.id, 0.82, Some("正在生成兼容播放副本"));
        let copy_name = format!("playable-{}.mp4", &job.id[..8]);
        let copy_path = derived.join(&copy_name);
        if make_playable(
            &settings.ffmpeg,
            &src,
            &info,
            &copy_path,
            false,
            &mgr.encoding,
            &settings.encoder,
            settings.ffmpeg_stall_timeout,
            ctrl,
            |_| {},
        )
        .await
        .is_ok()
        {
            playable_rel = Some(format!("derived/{vid}/{copy_name}"));
        }
    }

    let now = format_sqlite_dt(Utc::now());
    mgr.db
        .write(|conn| {
            conn.execute(
                "UPDATE videos SET status = 'ready', error = NULL, has_poster = ?1, has_preview = ?2, has_sprite = ?3, playable_path = COALESCE(?4, playable_path), updated_at = ?5 WHERE id = ?6",
                params![has_poster, has_preview, has_sprite, playable_rel, now, vid],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))?;

    if settings.integrity_check {
        let _ = mgr.submit(
            "integrity",
            json!({}),
            vec![vid.clone()],
            0,
            "排队检查完整性",
        );
    }
    Ok(())
}

async fn handle_sprite(
    mgr: &JobManager,
    job: &JobRow,
    _ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let info = probe_file(&settings.ffprobe, &src).await?;
    let derived = settings.derived_dir().join(vid);
    fs::create_dir_all(&derived).map_err(|e| FfmpegError::Io(e.to_string()))?;

    let sprite_ver = Utc::now().timestamp();
    let sprite_url = format!(
        "/api/videos/{vid}/sprite.jpg?v={}&s={sprite_ver}",
        video.asset_version
    );
    mgr.update_progress(&job.id, 0.3, Some("正在生成雪碧图"));
    make_sprite(
        &settings.ffmpeg,
        &src,
        &info,
        &derived.join("sprite.jpg"),
        &derived.join("thumbnails.vtt"),
        &sprite_url,
    )
    .await?;

    if info.has_audio {
        mgr.update_progress(&job.id, 0.75, Some("正在生成音频波形"));
        let _ = make_waveform(
            &settings.ffmpeg,
            &src,
            info.duration,
            &derived.join("waveform.json"),
        )
        .await;
    }

    mgr.db
        .write(|conn| {
            let raw: String =
                conn.query_row("SELECT meta FROM videos WHERE id = ?1", [vid], |r| r.get(0))?;
            let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            if let Some(map) = val.as_object_mut() {
                map.insert("sprite_version".into(), json!(sprite_ver));
                if info.has_audio {
                    map.insert("waveform_version".into(), json!(sprite_ver));
                }
            }
            conn.execute(
                "UPDATE videos SET has_sprite = 1, meta = ?1 WHERE id = ?2",
                params![val.to_string(), vid],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

async fn handle_playable(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let info = probe_file(&settings.ffprobe, &src).await?;
    let derived = settings.derived_dir().join(vid);
    fs::create_dir_all(&derived).map_err(|e| FfmpegError::Io(e.to_string()))?;

    let is_hevc = job.params.get("variant").and_then(|v| v.as_str()) == Some("hevc");
    let prefix = if is_hevc { "hevc" } else { "playable" };
    let filename = format!("{prefix}-{}.mp4", &job.id[..8]);
    let out = derived.join(&filename);
    let rel = format!("derived/{vid}/{filename}");
    let sig = video_signature(&settings, &video).unwrap_or(Value::Null);

    make_playable(
        &settings.ffmpeg,
        &src,
        &info,
        &out,
        is_hevc,
        &mgr.encoding,
        &settings.encoder,
        settings.ffmpeg_stall_timeout,
        ctrl,
        |p| mgr.update_progress(&job.id, p, Some("正在生成兼容播放副本")),
    )
    .await?;

    mgr.db
        .write(|conn| {
            let raw: String = conn.query_row("SELECT meta FROM videos WHERE id = ?1", [vid], |r| r.get(0))?;
            let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            if let Some(map) = val.as_object_mut() {
                if is_hevc {
                    map.insert("hevc_playable_path".into(), json!(rel));
                    map.insert("hevc_playable_signature".into(), sig);
                } else {
                    map.insert("playable_signature".into(), sig);
                }
            }
            if is_hevc {
                conn.execute(
                    "UPDATE videos SET meta = ?1, asset_version = asset_version + 1 WHERE id = ?2",
                    params![val.to_string(), vid],
                )?;
            } else {
                conn.execute(
                    "UPDATE videos SET playable_path = ?1, meta = ?2, asset_version = asset_version + 1 WHERE id = ?3",
                    params![rel, val.to_string(), vid],
                )?;
            }
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                total += dir_size(&p);
            } else if let Ok(m) = p.metadata() {
                total += m.len();
            }
        }
    }
    total
}

async fn handle_hls(mgr: &JobManager, job: &JobRow, ctrl: &JobControl) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let info = probe_file(&settings.ffprobe, &src).await?;
    let sig = video_signature(&settings, &video).unwrap_or(Value::Null);
    let generation = Uuid::new_v4().simple().to_string();
    let out_dir = settings
        .derived_dir()
        .join(vid)
        .join("hls")
        .join(&generation);

    let renditions = make_hls(
        &settings.ffmpeg,
        &src,
        &info,
        &out_dir,
        settings.ffmpeg_stall_timeout,
        ctrl,
        |p| mgr.update_progress(&job.id, p, Some("正在生成 HLS 分片")),
    )
    .await?;

    let size = dir_size(&out_dir) as i64;
    let now = format_sqlite_dt(Utc::now());
    let rend_json = Value::Array(renditions).to_string();
    mgr.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO hls_packages (video_id, generation, signature, renditions, size, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(video_id) DO UPDATE SET
                    generation = excluded.generation,
                    signature = excluded.signature,
                    renditions = excluded.renditions,
                    size = excluded.size,
                    created_at = excluded.created_at",
                params![vid, generation, sig.to_string(), rend_json, size, now],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

async fn handle_integrity(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let report = check_integrity(&settings.ffmpeg, &src, video.duration, ctrl).await?;

    mgr.db
        .write(|conn| {
            let raw: String =
                conn.query_row("SELECT meta FROM videos WHERE id = ?1", [vid], |r| r.get(0))?;
            let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            if let Some(map) = val.as_object_mut() {
                map.insert("integrity".into(), report);
            }
            conn.execute(
                "UPDATE videos SET meta = ?1 WHERE id = ?2",
                params![val.to_string(), vid],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

async fn handle_probe(mgr: &JobManager, job: &JobRow) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let size = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
    let info = probe_file(&settings.ffprobe, &src).await?;
    apply_probe_to_db(mgr, vid, &info, size)
}

async fn handle_scenes(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);
    let threshold = job
        .params
        .get("threshold")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.35);
    let min_interval = job
        .params
        .get("min_interval")
        .and_then(|v| v.as_f64())
        .unwrap_or(2.0);
    let sig = video_signature(&settings, &video).unwrap_or(Value::Null);

    let cuts = detect_scenes(
        &settings.ffmpeg,
        &src,
        video.duration,
        threshold,
        min_interval,
        ctrl,
    )
    .await?;
    let now = format_sqlite_dt(Utc::now());
    mgr.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO scene_analyses (video_id, asset_version, signature, threshold, min_interval, duration, cuts, detected_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(video_id) DO UPDATE SET
                    asset_version = excluded.asset_version,
                    signature = excluded.signature,
                    threshold = excluded.threshold,
                    min_interval = excluded.min_interval,
                    duration = excluded.duration,
                    cuts = excluded.cuts,
                    detected_at = excluded.detected_at",
                params![
                    vid,
                    video.asset_version,
                    sig.to_string(),
                    threshold,
                    min_interval,
                    video.duration,
                    Value::Array(cuts).to_string(),
                    now,
                ],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}

async fn handle_duplicates(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let settings = mgr.settings.read().expect("settings lock").clone();
    let total = job.video_ids.len().max(1);
    let mut scanned = 0usize;
    let now = format_sqlite_dt(Utc::now());

    for (idx, vid) in job.video_ids.iter().enumerate() {
        if ctrl.is_canceled() {
            return Err(FfmpegError::Canceled);
        }
        let Ok(Ok(video)) = mgr.db.read(|conn| Ok(get_video(conn, vid, false))) else {
            continue;
        };
        let src = settings.resolve_media_path(&video.file_path);
        let Ok(sig) = video_signature(&settings, &video) else {
            continue;
        };
        let Ok(digest) = sha256_file(&src) else {
            continue;
        };
        let _ = mgr.db.write(|conn| {
            conn.execute(
                "INSERT INTO video_fingerprints (video_id, asset_version, signature, sha256, visual, visual_error, algorithm, detected_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1, ?5)
                 ON CONFLICT(video_id) DO UPDATE SET
                    asset_version = excluded.asset_version,
                    signature = excluded.signature,
                    sha256 = excluded.sha256,
                    detected_at = excluded.detected_at",
                params![vid, video.asset_version, sig.to_string(), digest, now],
            )?;
            Ok(())
        });
        scanned += 1;
        mgr.update_progress(
            &job.id,
            (idx + 1) as f64 / total as f64,
            Some("正在扫描重复视频"),
        );
    }

    let mut params_val = job.params.clone();
    if let Some(obj) = params_val.as_object_mut() {
        obj.insert(
            "summary".into(),
            json!({
                "total": job.video_ids.len(),
                "scanned": scanned,
                "cached": 0,
                "visual_failed": 0,
                "similar_pairs": 0,
                "errors": [],
            }),
        );
    }
    let _ = mgr.db.write(|conn| {
        conn.execute(
            "UPDATE jobs SET params = ?1 WHERE id = ?2",
            params![params_val.to_string(), job.id],
        )?;
        Ok(())
    });
    Ok(())
}

async fn handle_analysis(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let vid = job
        .video_ids
        .first()
        .ok_or_else(|| FfmpegError::Io("缺少视频 ID".into()))?;
    let settings = mgr.settings.read().expect("settings lock").clone();
    let video = mgr
        .db
        .read(|conn| Ok(get_video(conn, vid, false)))
        .map_err(|e| FfmpegError::Io(e.to_string()))?
        .map_err(|_| FfmpegError::Io("视频不存在".into()))?;
    let src = settings.resolve_media_path(&video.file_path);

    let kind = job
        .params
        .get("analysis")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let result = match kind {
        "crop_detect" => detect_crop(&settings.ffmpeg, &src, video.duration).await?,
        "silence" => {
            let noise_db = job
                .params
                .get("noise_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(-35.0);
            let min_dur = job
                .params
                .get("min_duration")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.5);
            let padding = job
                .params
                .get("padding")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.15);
            detect_silence(
                &settings.ffmpeg,
                &src,
                video.duration,
                noise_db,
                min_dur,
                padding,
                ctrl,
            )
            .await?
        }
        _ => return Err(FfmpegError::Io("不支持的分析类型".into())),
    };

    let mut params_val = job.params.clone();
    if let Some(obj) = params_val.as_object_mut() {
        obj.insert("result".into(), result);
    }
    mgr.db
        .write(|conn| {
            conn.execute(
                "UPDATE jobs SET params = ?1 WHERE id = ?2",
                params![params_val.to_string(), job.id],
            )?;
            Ok(())
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))
}
