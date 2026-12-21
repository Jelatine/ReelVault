use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use reelvault_server::{AppState, backup, build_app, config::Settings};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tempfile::TempDir;
use tower::ServiceExt;

fn peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 52222)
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

#[tokio::test]
async fn chunked_upload_multi_storage_importer_backup_restore_and_font() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    let import_dir = dir.path().join("incoming");
    let extra_disk = dir.path().join("extra-drive");
    std::fs::create_dir_all(import_dir.join("2026/Trips")).unwrap();
    std::fs::create_dir_all(&extra_disk).unwrap();

    let settings = Settings {
        data_dir: data_dir.clone(),
        import_dir: Some(import_dir.clone()),
        local_no_auth: true,
        ..Default::default()
    };
    let state = AppState::initialize(settings).unwrap();
    let app = build_app(state.clone());

    // 1. Register extra storage location and set it as default
    let (s, locs) = req_json(
        &app,
        Method::POST,
        "/api/system/locations",
        Some(json!({ "name": "外接盘", "path": extra_disk.display().to_string() })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let extra_id = locs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] != "local")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (s, locs) = req_json(
        &app,
        Method::PUT,
        "/api/system/locations/default",
        Some(json!({ "location_id": extra_id })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(locs["default_id"], extra_id);

    // 2. Chunked resumable upload with nested relative_path & tags
    let payload = vec![0x42u8; 2048];
    let (s, up) = req_json(
        &app,
        Method::POST,
        "/api/uploads",
        Some(json!({
            "filename": "clip.mp4",
            "size": payload.len(),
            "relative_path": "假期/海边/clip.mp4",
            "tags": ["海边", "vlog"],
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let upload_id = up["id"].as_str().unwrap().to_string();

    // Out-of-order chunk returns 409 upload_offset_mismatch
    let mut bad_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/uploads/{upload_id}?offset=500"))
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::from(payload[..512].to_vec()))
        .unwrap();
    bad_req.extensions_mut().insert(ConnectInfo(peer()));
    let resp = app.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // Upload in two chunks
    for (offset, slice) in [(0usize, &payload[..1024]), (1024usize, &payload[1024..])] {
        let mut req = Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/uploads/{upload_id}?offset={offset}"))
            .header(header::HOST, "localhost:34123")
            .header("x-requested-with", "ReelVault")
            .body(Body::from(slice.to_vec()))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer()));
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let (s, video) = req_json(
        &app,
        Method::POST,
        &format!("/api/uploads/{upload_id}/complete"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(video["title"], "clip");
    assert_eq!(video["storage_id"], extra_id);
    assert_eq!(video["tags"], json!(["vlog", "海边"]));
    assert!(video["folder_id"].as_i64().is_some());

    // Cannot remove storage location while in use
    let (s, err) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/system/locations/{extra_id}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(err["code"], "storage_location_in_use");

    // 3. Directory importer scans nested files & preserves subfolders & deduplicates
    std::fs::write(import_dir.join("2026/Trips/sample.mp4"), vec![0x55u8; 512]).unwrap();
    let (s, imp1) = req_json(&app, Method::POST, "/api/system/import", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(imp1["imported"], 1);
    let (s, imp2) = req_json(&app, Method::POST, "/api/system/import", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(imp2["imported"], 0);

    // 4. Storage snapshot & estimate
    let (s, est) = req_json(
        &app,
        Method::POST,
        "/api/system/storage/estimate",
        Some(json!({ "upload_sizes": [1048576] })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(est["enough"], true);

    // 5. Online backup ZIP export + offline restore into a brand new dir
    let mut b_req = Request::builder()
        .method(Method::POST)
        .uri("/api/system/backup")
        .header(header::HOST, "localhost:34123")
        .header("x-requested-with", "ReelVault")
        .body(Body::empty())
        .unwrap();
    b_req.extensions_mut().insert(ConnectInfo(peer()));
    let b_resp = app.clone().oneshot(b_req).await.unwrap();
    assert_eq!(b_resp.status(), StatusCode::OK);
    let zip_bytes = b_resp.into_body().collect().await.unwrap().to_bytes();
    let archive_path = dir.path().join("exported.zip");
    std::fs::write(&archive_path, &zip_bytes).unwrap();

    let restore_dir = dir.path().join("restored");
    let cfg_path = backup::restore_backup(&archive_path, &restore_dir, false).unwrap();
    assert!(cfg_path.is_file());
    assert!(restore_dir.join("reelvault.db").is_file());
}
