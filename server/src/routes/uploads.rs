use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::Utc;
use futures_util::StreamExt;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::SeekFrom,
    path::{Path as FsPath, PathBuf},
};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    AppState,
    auth::{AuthUser, format_sqlite_dt},
    config::Settings,
    error::{ApiError, ApiResult},
    importer::ensure_folder_chain,
    library::{
        ext_of, folder_exists, get_video, is_video_ext, set_video_tags, stem_of, video_json,
    },
    locations::{encode_path, library_root},
    storage::{check_budget, upload_bytes, upload_requirements},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/uploads", post(init_upload))
        .route(
            "/api/uploads/{upload_id}",
            get(get_upload).put(upload_chunk).delete(abort_upload),
        )
        .route("/api/uploads/{upload_id}/complete", post(complete_upload))
}

#[derive(Deserialize)]
struct UploadInit {
    storage_id: Option<String>,
    filename: String,
    size: i64,
    folder_id: Option<i64>,
    relative_path: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct ChunkQuery {
    offset: u64,
}

fn upload_part_path(settings: &Settings, upload_id: &str) -> PathBuf {
    settings.tmp_dir().join(format!("upload-{upload_id}.part"))
}

fn upload_json(
    id: &str,
    filename: &str,
    size: i64,
    received: i64,
    folder_id: Option<i64>,
    storage_id: &str,
    settings: &Settings,
) -> Value {
    json!({
        "id": id,
        "filename": filename,
        "size": size,
        "received": received,
        "folder_id": folder_id,
        "storage_id": storage_id,
        "chunk_size": settings.upload_chunk_size,
    })
}

fn validate_upload_init(body: &UploadInit) -> ApiResult<Vec<String>> {
    if body.filename.is_empty()
        || body.filename.chars().count() > 255
        || body.filename.contains('/')
        || body.size <= 0
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "上传文件名或大小无效",
        ));
    }
    if !is_video_ext(FsPath::new(&body.filename)) {
        return Err(ApiError::bad_request(
            "不支持的视频格式",
            "video_format_unsupported",
        ));
    }
    let rel = body.relative_path.as_deref().unwrap_or(&body.filename);
    if rel.chars().count() > 2048 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "路径过长",
        ));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() > 33
        || parts.last().copied() != Some(body.filename.as_str())
        || parts.iter().any(|p| {
            p.trim().is_empty()
                || matches!(*p, "." | "..")
                || p.chars().count() > 255
                || p.contains(['\\', '\0', ':'])
        })
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "无效的上传目录或文件名",
        ));
    }
    let tags: BTreeSet<String> = body
        .tags
        .iter()
        .take(100)
        .map(|t| t.trim().chars().take(64).collect::<String>())
        .filter(|t| !t.is_empty())
        .collect();
    Ok(tags.into_iter().collect())
}

async fn init_upload(
    State(state): State<AppState>,
    _auth: AuthUser,
    Json(body): Json<UploadInit>,
) -> ApiResult<Json<Value>> {
    let tags = validate_upload_init(&body)?;
    let settings = state.settings.read().expect("settings lock").clone();
    let storage_id = body
        .storage_id
        .clone()
        .unwrap_or_else(|| settings.storage_default.clone());
    if storage_id != "local" && !settings.storage_locations.contains_key(&storage_id) {
        return Err(ApiError::bad_request(
            "无效的存储位置",
            "storage_location_not_found",
        ));
    }
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        if !folder_exists(conn, body.folder_id)? {
            return Ok(Err(ApiError::bad_request("文件夹不存在", "folder_not_found")));
        }
        if let Err(e) = library_root(&settings, &storage_id) {
            return Ok(Err(e));
        }
        let reqs = upload_requirements(body.size as u64, &storage_id, &settings);
        if let Err(e) = check_budget(conn, &settings, &reqs, None) {
            return Ok(Err(e));
        }
        let id = Uuid::new_v4().simple().to_string();
        let now = format_sqlite_dt(Utc::now());
        let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO uploads (id, filename, size, received, folder_id, created_at, relative_path, tags, storage_id)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8)",
            params![id, body.filename, body.size, body.folder_id, now, body.relative_path, tags_json, storage_id],
        )?;
        let part = upload_part_path(&settings, &id);
        let _ = fs::File::create(&part);
        Ok(Ok(upload_json(
            &id,
            &body.filename,
            body.size,
            0,
            body.folder_id,
            &storage_id,
            &settings,
        )))
    })??;
    Ok(Json(res))
}

async fn get_upload(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(upload_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.read(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let row = conn
            .query_row(
                "SELECT id, filename, size, received, folder_id, storage_id FROM uploads WHERE id = ?1",
                [&upload_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((id, filename, size, received, folder_id, storage_id)) => Ok(Ok(upload_json(
                &id,
                &filename,
                size,
                received,
                folder_id,
                &storage_id,
                &settings,
            ))),
            None => Ok(Err(ApiError::not_found("上传不存在", "upload_not_found"))),
        }
    })??;
    Ok(Json(res))
}

async fn upload_chunk(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(upload_id): Path<String>,
    Query(query): Query<ChunkQuery>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let (filename, size, folder_id, storage_id, part_path) =
        state.db.write(|conn| -> rusqlite::Result<ApiResult<_>> {
            let row = conn
                .query_row(
                    "SELECT filename, size, received, folder_id, storage_id FROM uploads WHERE id = ?1",
                    [&upload_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((filename, size, db_received, folder_id, storage_id)) = row else {
                return Ok(Err(ApiError::not_found("上传不存在", "upload_not_found")));
            };
            let part = upload_part_path(&settings, &upload_id);
            let on_disk = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            let received = (db_received.max(0) as u64).min(on_disk);
            if query.offset > received {
                if db_received as u64 != received {
                    let _ = conn.execute(
                        "UPDATE uploads SET received = ?1 WHERE id = ?2",
                        params![received as i64, upload_id],
                    );
                }
                return Ok(Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "upload_offset_mismatch",
                    json!({ "message": "偏移量不匹配", "received": received }),
                )
                .with_param("received", received)));
            }
            let mut reqs = upload_requirements(size as u64, &storage_id, &settings);
            if let Some(loc) = reqs.get_mut("local") {
                *loc = loc.saturating_sub(on_disk);
            }
            if let Err(e) = check_budget(conn, &settings, &reqs, Some(&upload_id)) {
                return Ok(Err(e));
            }
            Ok(Ok((filename, size, folder_id, storage_id, part)))
        })??;

    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&part_path)
        .await?;
    file.seek(SeekFrom::Start(query.offset)).await?;

    let mut written: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| ApiError::bad_request(&e.to_string(), "bad_request"))?;
        if query.offset + written + (chunk.len() as u64) > size as u64 {
            return Err(ApiError::bad_request(
                "数据超出文件大小",
                "upload_size_exceeded",
            ));
        }
        file.write_all(&chunk).await?;
        written += chunk.len() as u64;
    }
    let new_received = query.offset + written;
    file.set_len(new_received).await?;
    file.flush().await?;

    state.db.write(|conn| {
        conn.execute(
            "UPDATE uploads SET received = ?1 WHERE id = ?2",
            params![new_received as i64, upload_id],
        )?;
        Ok(())
    })?;

    Ok(Json(upload_json(
        &upload_id,
        &filename,
        size,
        new_received as i64,
        folder_id,
        &storage_id,
        &settings,
    )))
}

async fn complete_upload(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(upload_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let res = state.db.write(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let row = conn
            .query_row(
                "SELECT filename, size, received, folder_id, relative_path, tags, storage_id
                 FROM uploads WHERE id = ?1",
                [&upload_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((filename, size, received, folder_id, rel_path, tags_raw, storage_id)) = row else {
            return Ok(Err(ApiError::not_found("上传不存在", "upload_not_found")));
        };
        let part = upload_part_path(&settings, &upload_id);
        let on_disk = fs::metadata(&part).map(|m| m.len() as i64).unwrap_or(0);
        if received != size || on_disk != size {
            let _ = conn.execute(
                "UPDATE uploads SET received = ?1 WHERE id = ?2",
                params![received.min(on_disk), upload_id],
            );
            return Ok(Err(ApiError::bad_request("文件尚未上传完成", "upload_incomplete")));
        }
        if !folder_exists(conn, folder_id)? {
            return Ok(Err(ApiError::conflict(
                "目标文件夹已删除，请取消并重新选择上传位置",
                "upload_folder_deleted",
            )));
        }
        let lib_dir = match library_root(&settings, &storage_id) {
            Ok(d) => d,
            Err(e) => return Ok(Err(e)),
        };

        let vid = Uuid::new_v4().simple().to_string();
        let dest = lib_dir.join(format!("{vid}{}", ext_of(&filename)));
        if fs::rename(&part, &dest).is_err() {
            if let Err(err) = fs::copy(&part, &dest) {
                let _ = fs::remove_file(&dest);
                return Ok(Err(ApiError::internal(err)));
            }
            let _ = fs::remove_file(&part);
        }

        let now = format_sqlite_dt(Utc::now());
        let dir_parts: Vec<String> = {
            let r = rel_path.as_deref().unwrap_or(&filename);
            let mut segs: Vec<String> = r.split('/').map(str::to_string).collect();
            segs.pop();
            segs
        };
        let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
        let encoded_path = encode_path(&settings, &dest, &storage_id);
        let title = stem_of(&filename);
        let storage_extra = upload_bytes(size as u64, &settings).saturating_sub(size as u64);

        let tx = conn.transaction()?;
        let final_folder = ensure_folder_chain(&tx, folder_id, &dir_parts, &now)?;
        tx.execute(
            "INSERT INTO videos (id, title, description, original_name, file_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at)
             VALUES (?1, ?2, '', ?3, ?4, ?5, 'processing', ?6, 0, 0, 0, 0, 0, '', '', '{}', 0, 0, 0, 1, ?7, ?7)",
            params![vid, title, filename, encoded_path, final_folder, size, now],
        )?;
        if !tags.is_empty() {
            set_video_tags(&tx, &vid, &tags)?;
        }
        tx.execute("DELETE FROM uploads WHERE id = ?1", [&upload_id])?;
        let job_id = Uuid::new_v4().simple().to_string();
        let job_params = json!({ "storage_bytes": storage_extra }).to_string();
        let video_ids_json = json!([vid]).to_string();
        tx.execute(
            "INSERT INTO jobs (id, kind, status, params, video_ids, progress, message, created_at, priority)
             VALUES (?1, 'ingest', 'queued', ?2, ?3, 0.0, '等待处理', ?4, 1)",
            params![job_id, job_params, video_ids_json, now],
        )?;
        tx.commit()?;

        let video = match get_video(conn, &vid, false) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(video_json(conn, &video)?))
    })??;
    state.jobs.notify_workers();
    Ok(Json(res))
}

async fn abort_upload(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(upload_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    state.db.write(|conn| {
        conn.execute("DELETE FROM uploads WHERE id = ?1", [&upload_id])?;
        Ok(())
    })?;
    let _ = fs::remove_file(upload_part_path(&settings, &upload_id));
    Ok(Json(json!({ "ok": true })))
}
