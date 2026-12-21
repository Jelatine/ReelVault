use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use reelvault_server::{AppState, build_app, config::Settings};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use tower::ServiceExt;

fn peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 54444)
}

async fn req_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault");
    let req_body = if let Some(v) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(req_body).unwrap();
    req.extensions_mut().insert(ConnectInfo(peer()));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn req_bytes(app: &axum::Router, method: Method, uri: &str) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(peer()));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

async fn wait_job_done(app: &axum::Router, job_id: &str) -> Value {
    for _ in 0..200 {
        let (s, job) = req_json(app, Method::GET, &format!("/api/jobs/{job_id}"), None).await;
        assert_eq!(s, StatusCode::OK);
        let st = job["status"].as_str().unwrap_or("");
        if matches!(st, "succeeded" | "failed" | "canceled") {
            return job;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    panic!("job {job_id} did not finish in time");
}

fn generate_sample_mp4(path: &Path, freq: u32, color_src: &str) {
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            color_src,
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={freq}:duration=2"),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg must be installed");
    assert!(status.success(), "failed to generate sample mp4");
}

async fn upload_and_ingest(app: &axum::Router, path: &Path, filename: &str) -> String {
    let raw = std::fs::read(path).unwrap();
    let (s, up) = req_json(
        app,
        Method::POST,
        "/api/uploads",
        Some(json!({ "filename": filename, "size": raw.len() })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "upload init failed: {up}");
    let uid = up["id"].as_str().unwrap().to_string();

    let mut chunk_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/uploads/{uid}?offset=0"))
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::from(raw))
        .unwrap();
    chunk_req.extensions_mut().insert(ConnectInfo(peer()));
    let resp = app.clone().oneshot(chunk_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (s, video) = req_json(
        app,
        Method::POST,
        &format!("/api/uploads/{uid}/complete"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "upload complete failed: {video}");
    let vid = video["id"].as_str().unwrap().to_string();
    let (s, jobs) = req_json(app, Method::GET, &format!("/api/jobs?video_id={vid}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let job_id = jobs[0]["id"].as_str().unwrap().to_string();
    let done = wait_job_done(app, &job_id).await;
    assert_eq!(done["status"], "succeeded", "ingest failed: {done}");
    vid
}

#[tokio::test]
async fn real_ffmpeg_edits_presets_batch_replace_and_recreate() {
    let dir = TempDir::new().unwrap();
    let clip_a = dir.path().join("clip_a.mp4");
    let clip_b = dir.path().join("clip_b.mp4");
    generate_sample_mp4(&clip_a, 440, "testsrc=size=320x240:rate=25:duration=2");
    generate_sample_mp4(&clip_b, 660, "smptebars=size=320x240:rate=25:duration=2");

    let settings = Settings {
        data_dir: dir.path().join("data"),
        local_no_auth: true,
        integrity_check: false,
        hls_enabled: false,
        ..Default::default()
    };
    let state = AppState::initialize(settings).unwrap();
    let caps = reelvault_server::media::ffmpeg::detect_capabilities("ffmpeg").await;
    state.jobs.encoding.update_compiled(&caps.encoders);
    *state.jobs.capabilities.write().unwrap() = caps;
    let dispatcher = state.jobs.spawn_dispatcher();
    let app = build_app(state.clone());

    let vid_a = upload_and_ingest(&app, &clip_a, "clip_a.mp4").await;
    let vid_b = upload_and_ingest(&app, &clip_b, "clip_b.mp4").await;

    // 1. Edit presets CRUD
    let (s, preset) = req_json(
        &app,
        Method::POST,
        "/api/edit-presets",
        Some(json!({
            "name": "Quick Mute",
            "edit": { "op": "mute" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "create preset failed: {preset}");
    let preset_id = preset["id"].as_i64().unwrap();

    // Duplicate name -> 409
    let (s, _) = req_json(
        &app,
        Method::POST,
        "/api/edit-presets",
        Some(json!({ "name": "Quick Mute", "edit": { "op": "mute" } })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    let (s, presets) = req_json(&app, Method::GET, "/api/edit-presets", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(presets.as_array().unwrap().len(), 1);

    let (s, updated) = req_json(
        &app,
        Method::PUT,
        &format!("/api/edit-presets/{preset_id}"),
        Some(json!({
            "name": "Quick Mute v2",
            "edit": { "op": "rotate", "angle": 90, "mode": "auto" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(updated["name"], "Quick Mute v2");

    // 2. Precise Trim -> creates new video with edit lineage
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": { "op": "trim", "segments": [{ "start": 0.2, "end": 1.2 }], "mode": "precise" },
            "output": { "mode": "new", "title": "Trimmed A" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "submit trim failed: {job}");
    let trim_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(trim_done["status"], "succeeded", "trim failed: {trim_done}");
    let trimmed_id = trim_done["result_video_id"].as_str().unwrap().to_string();

    let (s, trimmed_v) = req_json(
        &app,
        Method::GET,
        &format!("/api/videos/{trimmed_id}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(trimmed_v["title"], "Trimmed A");
    assert_eq!(trimmed_v["source_video_id"], vid_a);
    assert!(trimmed_v["duration"].as_f64().unwrap() > 0.5);
    let trimmed_poster_url = trimmed_v["poster_url"]
        .as_str()
        .expect("new edited video should have auto-generated poster_url");
    let (s, trimmed_poster) = req_bytes(&app, Method::GET, trimmed_poster_url).await;
    assert_eq!(s, StatusCode::OK);
    assert!(trimmed_poster.starts_with(&[0xFF, 0xD8]));

    // 3. History + Recreate from history
    let (s, hist) = req_json(
        &app,
        Method::GET,
        &format!("/api/videos/{trimmed_id}/history"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "history failed: {hist}");

    let (s, replay_job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{trimmed_id}/recreate"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "recreate failed: {replay_job}");
    let replay_done = wait_job_done(&app, replay_job["id"].as_str().unwrap()).await;
    assert_eq!(
        replay_done["status"], "succeeded",
        "replay job failed: {replay_done}"
    );
    assert_ne!(replay_done["result_video_id"].as_str().unwrap(), trimmed_id);

    // 4. Compress with measure_quality=true (verifies SSIM/VMAF scoring)
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": { "op": "compress", "codec": "h264", "quality": "medium", "measure_quality": true },
            "output": { "mode": "new", "title": "Compressed A" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let comp_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        comp_done["status"], "succeeded",
        "compress failed: {comp_done}"
    );
    assert!(
        comp_done["params"]["quality"]["score"].is_number(),
        "expected quality metrics in params: {comp_done}"
    );

    // 5. Mixed edit (trim + crop + mute + compress)
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": {
                "op": "mixed",
                "trim": { "start": 0.0, "end": 1.0 },
                "crop": { "x": 16, "y": 16, "width": 160, "height": 120 },
                "mute": true,
                "compress": { "codec": "h264", "quality": "medium" }
            },
            "output": { "mode": "new", "title": "Mixed A" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let mixed_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        mixed_done["status"], "succeeded",
        "mixed failed: {mixed_done}"
    );
    let mixed_id = mixed_done["result_video_id"].as_str().unwrap();
    let (s, mixed_v) = req_json(&app, Method::GET, &format!("/api/videos/{mixed_id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(mixed_v["width"], 160);
    assert_eq!(mixed_v["height"], 120);

    // 6. Merge two clips
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": { "op": "merge", "video_ids": [vid_a, vid_b], "mode": "reencode" },
            "output": { "mode": "new", "title": "Merged AB" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let merge_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        merge_done["status"], "succeeded",
        "merge failed: {merge_done}"
    );
    let merged_id = merge_done["result_video_id"].as_str().unwrap();
    let (s, merged_v) =
        req_json(&app, Method::GET, &format!("/api/videos/{merged_id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(merged_v["duration"].as_f64().unwrap() > 3.0);

    // 7. Text Watermark (exercises bundled NotoSansCJKsc font)
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": {
                "op": "watermark",
                "mode": "text",
                "text": "测试水印 ReelVault",
                "position": "bottom-right",
                "font_size": 18
            },
            "output": { "mode": "new", "title": "Watermarked A" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let wm_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        wm_done["status"], "succeeded",
        "watermark failed: {wm_done}"
    );

    // 8. Extract Audio (mp3) + download endpoint
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": { "op": "extract_audio", "format": "mp3" },
            "output": { "mode": "new" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let aud_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        aud_done["status"], "succeeded",
        "extract_audio failed: {aud_done}"
    );
    let (s, aud_bytes) = req_bytes(
        &app,
        Method::GET,
        &format!("/api/jobs/{}/download", job["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(aud_bytes.len() > 1000, "expected non-empty mp3 export");

    // 9. Animation (gif) + download endpoint
    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_a}/edit"),
        Some(json!({
            "edit": { "op": "animation", "format": "gif", "start": 0.0, "end": 1.0, "fps": 10, "width": 160 },
            "output": { "mode": "new" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let gif_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        gif_done["status"], "succeeded",
        "animation failed: {gif_done}"
    );
    let (s, gif_bytes) = req_bytes(
        &app,
        Method::GET,
        &format!("/api/jobs/{}/download", job["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        gif_bytes.starts_with(b"GIF8"),
        "expected valid GIF magic header"
    );

    // 10. Batch edit using saved preset
    let (s, batch_jobs) = req_json(
        &app,
        Method::POST,
        "/api/jobs/batch",
        Some(json!({
            "video_ids": [vid_a, vid_b],
            "preset_id": preset_id,
            "output": { "mode": "new" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "batch failed: {batch_jobs}");
    let arr = batch_jobs.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    for bj in arr {
        let done = wait_job_done(&app, bj["id"].as_str().unwrap()).await;
        assert_eq!(done["status"], "succeeded", "batch job failed: {done}");
    }

    // 11. Replace mode (replaces vid_b in place and keeps previous original in trash)
    let (s, before_b) = req_json(&app, Method::GET, &format!("/api/videos/{vid_b}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let old_size = before_b["size"].as_i64().unwrap();

    let (s, job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid_b}/edit"),
        Some(json!({
            "edit": { "op": "mute" },
            "output": { "mode": "replace" }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let rep_done = wait_job_done(&app, job["id"].as_str().unwrap()).await;
    assert_eq!(
        rep_done["status"], "succeeded",
        "replace failed: {rep_done}"
    );
    assert_eq!(rep_done["result_video_id"].as_str().unwrap(), vid_b);

    let (s, after_b) = req_json(&app, Method::GET, &format!("/api/videos/{vid_b}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(after_b["size"].as_i64().unwrap() < old_size);
    let after_poster_url = after_b["poster_url"]
        .as_str()
        .expect("replaced edited video should keep/regenerate poster_url");
    let (s, after_poster) = req_bytes(&app, Method::GET, after_poster_url).await;
    assert_eq!(s, StatusCode::OK);
    assert!(after_poster.starts_with(&[0xFF, 0xD8]));
    let (s, trash) = req_json(&app, Method::GET, "/api/videos?trash=true", None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        trash["total"].as_i64().unwrap() >= 1,
        "expected replaced original to be saved in trash: {trash}"
    );

    // 12. Delete preset
    let (s, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/edit-presets/{preset_id}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    dispatcher.abort();
}
