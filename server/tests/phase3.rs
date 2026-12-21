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
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use tower::ServiceExt;

fn peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 53333)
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

async fn wait_job_done(app: &axum::Router, job_id: &str) -> Value {
    for _ in 0..120 {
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

#[tokio::test]
async fn real_ffmpeg_ingest_timing_cover_hls_and_analysis() {
    let dir = TempDir::new().unwrap();
    let sample_mp4 = dir.path().join("sample.mp4");
    // Generate a 2-second 320x240 H.264 + AAC test video via real ffmpeg.
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&sample_mp4)
        .status()
        .expect("ffmpeg must be installed");
    assert!(status.success());

    let settings = Settings {
        data_dir: dir.path().join("data"),
        local_no_auth: true,
        integrity_check: false,
        hls_enabled: true,
        ..Default::default()
    };
    let state = AppState::initialize(settings).unwrap();
    let caps = reelvault_server::media::ffmpeg::detect_capabilities("ffmpeg").await;
    state.jobs.encoding.update_compiled(&caps.encoders);
    *state.jobs.capabilities.write().unwrap() = caps;
    let dispatcher = state.jobs.spawn_dispatcher();
    let app = build_app(state.clone());

    // Upload the real MP4
    let raw = std::fs::read(&sample_mp4).unwrap();
    let (s, up) = req_json(
        &app,
        Method::POST,
        "/api/uploads",
        Some(json!({ "filename": "sample.mp4", "size": raw.len() })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let uid = up["id"].as_str().unwrap();

    let mut chunk_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/uploads/{uid}?offset=0"))
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::from(raw))
        .unwrap();
    chunk_req.extensions_mut().insert(ConnectInfo(peer()));
    assert_eq!(
        app.clone().oneshot(chunk_req).await.unwrap().status(),
        StatusCode::OK
    );

    let (s, video) = req_json(
        &app,
        Method::POST,
        &format!("/api/uploads/{uid}/complete"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let vid = video["id"].as_str().unwrap().to_string();

    // Wait for ingest job to succeed
    let (s, jobs) = req_json(
        &app,
        Method::GET,
        &format!("/api/jobs?video_id={vid}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let ingest_id = jobs[0]["id"].as_str().unwrap();
    let done = wait_job_done(&app, ingest_id).await;
    assert_eq!(done["status"], "succeeded", "ingest failed: {done}");

    // Verify video is ready with probed metadata, auto poster, preview, sprite, waveform
    let (s, ready_vid) = req_json(&app, Method::GET, &format!("/api/videos/{vid}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(ready_vid["status"], "ready");
    assert_eq!(ready_vid["width"], 320);
    assert_eq!(ready_vid["height"], 240);
    let poster_url = ready_vid["poster_url"]
        .as_str()
        .expect("ingest should automatically generate poster_url");
    assert!(
        ready_vid["media"]["auto_cover_time"].as_f64().is_some(),
        "ingest should record auto_cover_time: {ready_vid}"
    );
    let mut poster_req = Request::builder()
        .method(Method::GET)
        .uri(poster_url)
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::empty())
        .unwrap();
    poster_req.extensions_mut().insert(ConnectInfo(peer()));
    let poster_resp = app.clone().oneshot(poster_req).await.unwrap();
    assert_eq!(poster_resp.status(), StatusCode::OK);
    let poster_bytes = poster_resp.into_body().collect().await.unwrap().to_bytes();
    assert!(
        poster_bytes.starts_with(&[0xFF, 0xD8]),
        "expected JPEG header for auto-generated poster"
    );
    assert!(ready_vid["preview_url"].as_str().is_some());
    assert!(ready_vid["thumbnails_url"].as_str().is_some());
    assert!(ready_vid["waveform_url"].as_str().is_some());

    // Frame timing index via native Rust parser
    let (s, timing) = req_json(
        &app,
        Method::GET,
        &format!("/api/videos/{vid}/timing"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(timing["total_frames"].as_u64().unwrap() >= 45);
    assert!(!timing["keyframes"].as_array().unwrap().is_empty());

    // Set cover frame
    let (s, covered) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid}/cover"),
        Some(json!({ "time": 0.5 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(covered["poster_url"].as_str().is_some());

    // Crop detect analysis job
    let (s, crop_job) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{vid}/crop-detect"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let crop_done = wait_job_done(&app, crop_job["id"].as_str().unwrap()).await;
    assert_eq!(crop_done["status"], "succeeded");
    assert_eq!(crop_done["params"]["result"]["width"], 320);

    // HLS generation job
    let (s, hls_job) = req_json(&app, Method::POST, &format!("/api/videos/{vid}/hls"), None).await;
    assert_eq!(s, StatusCode::OK);
    let hls_done = wait_job_done(&app, hls_job["id"].as_str().unwrap()).await;
    assert_eq!(hls_done["status"], "succeeded");
    let (s, hls_info) = req_json(&app, Method::GET, &format!("/api/videos/{vid}/hls"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(hls_info["package"]["url"].as_str().is_some());

    // Duplicate scan job
    let (s, dup_job) = req_json(&app, Method::POST, "/api/duplicates/scan", None).await;
    assert_eq!(s, StatusCode::OK);
    let dup_done = wait_job_done(&app, dup_job["id"].as_str().unwrap()).await;
    assert_eq!(dup_done["status"], "succeeded");

    state.jobs.stop();
    dispatcher.abort();
}
