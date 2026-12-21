use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use reelvault_server::{AppState, build_app, config::Settings};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tempfile::TempDir;
use tower::ServiceExt;

fn setup_app() -> (TempDir, AppState, axum::Router) {
    let dir = TempDir::new().unwrap();
    let settings = Settings {
        data_dir: dir.path().join("data"),
        local_no_auth: true,
        ..Default::default()
    };
    let state = AppState::initialize(settings).unwrap();
    let app = build_app(state.clone());
    (dir, state, app)
}

fn peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 51111)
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

fn seed_video(
    state: &AppState,
    id: &str,
    title: &str,
    folder_id: Option<i64>,
    rating: i64,
    size: usize,
) {
    let settings = state.settings.read().unwrap().clone();
    let rel = format!("library/{id}.mp4");
    let path = settings.resolve_media_path(&rel);
    std::fs::write(&path, vec![b'A'; size]).unwrap();
    state
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO videos (id, title, description, original_name, file_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, audio_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at, rating, favorite, captured_at)
                 VALUES (?1, ?2, 'demo desc', ?3, ?4, ?5, 'ready', ?6, 120.0, 3840, 2160, 30.0, 5000000, 'mp4', 'h264', 'aac', '{\"com.apple.quicktime.make\":\"Apple\",\"com.apple.quicktime.model\":\"iPhone 16\"}', 0, 0, 0, 1, '2026-12-01 10:00:00', '2026-12-01 10:00:00', ?7, 0, '2026-11-15 08:00:00')",
                rusqlite::params![id, title, format!("{title}.mp4"), rel, folder_id, size as i64, rating],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn folders_tags_videos_search_collections_bookmarks_playback_and_streaming() {
    let (_dir, state, app) = setup_app();

    // 1. Folders CRUD + cycle protection
    let (s, parent) = req_json(
        &app,
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "旅行" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let pid = parent["id"].as_i64().unwrap();
    let (s, child) = req_json(
        &app,
        Method::POST,
        "/api/folders",
        Some(json!({ "name": "日本", "parent_id": pid })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let cid = child["id"].as_i64().unwrap();

    let (s, err) = req_json(
        &app,
        Method::PATCH,
        &format!("/api/folders/{pid}"),
        Some(json!({ "parent_id": cid, "move": true })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(err["code"], "folder_cycle");

    // Seed two videos
    let v1 = "11111111111111111111111111111111";
    let v2 = "22222222222222222222222222222222";
    seed_video(&state, v1, "东京旅行日记", Some(cid), 5, 1024 * 64);
    seed_video(&state, v2, "家庭聚会", Some(pid), 3, 1024 * 32);

    // 2. Tags + update video + merge tag
    let (s, t1) = req_json(
        &app,
        Method::POST,
        "/api/tags",
        Some(json!({ "name": "精选", "color": "#ff00aa" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t1["initial"], "J");
    let (s, t2) = req_json(
        &app,
        Method::POST,
        "/api/tags",
        Some(json!({ "name": "年度精选" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, updated) = req_json(
        &app,
        Method::PATCH,
        &format!("/api/videos/{v1}"),
        Some(json!({ "tags": ["精选"], "favorite": true })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(updated["tags"], json!(["精选"]));
    assert_eq!(updated["favorite"], true);

    let (s, merged) = req_json(
        &app,
        Method::POST,
        &format!("/api/tags/{}/merge", t1["id"].as_i64().unwrap()),
        Some(json!({ "target_id": t2["id"].as_i64().unwrap() })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(merged["updated"], 1);

    // 3. List videos with recursive folder, pinyin search, and search syntax
    let (s, list) = req_json(
        &app,
        Method::GET,
        &format!("/api/videos?folder={pid}&include_children=true&q=rating%3A%3E%3D4+djlxrj"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], v1);

    // Suggestions + recent search
    let (s, _) = req_json(
        &app,
        Method::POST,
        "/api/search/recent",
        Some(json!({ "query": "tag:年度精选" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, sugg) = req_json(&app, Method::GET, "/api/search/suggestions?q=djlx", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(sugg["videos"][0]["id"], v1);

    // 4. Smart folders
    let (s, sf) = req_json(
        &app,
        Method::POST,
        "/api/smart-folders",
        Some(json!({ "name": "高分", "filters": { "rating_min": 4, "folder": "all" } })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, sf_vids) = req_json(
        &app,
        Method::GET,
        &format!("/api/smart-folders/{}/videos", sf["id"].as_i64().unwrap()),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(sf_vids["total"], 1);

    // 5. Collections CRUD + reorder
    let (s, col) = req_json(
        &app,
        Method::POST,
        "/api/collections",
        Some(json!({ "name": "合集一", "video_ids": [v1, v2] })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let col_id = col["id"].as_i64().unwrap();
    let (s, reordered) = req_json(
        &app,
        Method::PUT,
        &format!("/api/collections/{col_id}/order"),
        Some(json!({ "video_ids": [v2, v1] })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(reordered["items"][0]["id"], v2);

    // 6. Auto-groups
    let (s, ag) = req_json(&app, Method::GET, "/api/auto-groups", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(ag["total"], 2);
    assert_eq!(ag["devices"][0]["device_make"], "Apple");

    // 7. Bookmarks + chapters
    let (s, bm) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{v1}/bookmarks"),
        Some(json!({ "position": 15.0, "title": "开头", "kind": "chapter" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(bm["kind"], "chapter");
    let (s, bms) = req_json(
        &app,
        Method::GET,
        &format!("/api/videos/{v1}/bookmarks"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(bms["chapters"].as_array().unwrap().len(), 1);

    // 8. Playback + dashboard continue_watching
    let (s, _) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{v1}/playback/start"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, pb) = req_json(
        &app,
        Method::PUT,
        &format!("/api/videos/{v1}/playback"),
        Some(json!({ "position": 42.5 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pb["play_count"], 1);
    assert_eq!(pb["position"], 42.5);

    let (s, dash) = req_json(&app, Method::GET, "/api/dashboard", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(dash["continue_watching"][0]["id"], v1);
    assert_eq!(dash["favorites"][0]["id"], v1);

    // 9. Native Range streaming (206 Partial Content & 416)
    let mut req = Request::builder()
        .uri(format!("/api/videos/{v1}/stream"))
        .header(header::HOST, "localhost:34123")
        .header(header::RANGE, "bytes=100-199")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(peer()));
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 100-199/65536"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.len(), 100);

    // 10. Local play settings on loopback
    let (s, lp) = req_json(
        &app,
        Method::PUT,
        "/api/local-play/settings",
        Some(json!({ "player": "mpv" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(lp["supports_seek"], true);

    // 11. Trash + restore + batch delete + empty trash
    let (s, _) = req_json(&app, Method::DELETE, &format!("/api/videos/{v2}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = req_json(
        &app,
        Method::POST,
        &format!("/api/videos/{v2}/restore"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, b) = req_json(
        &app,
        Method::POST,
        "/api/videos/batch",
        Some(json!({ "ids": [v2], "action": "delete" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["updated"], 1);
    let (s, emptied) = req_json(&app, Method::POST, "/api/trash/empty", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(emptied["deleted"], 1);
}

#[tokio::test(flavor = "current_thread")]
async fn range_requests_do_not_block_runtime_while_writer_is_busy() {
    let (_dir, state, app) = setup_app();
    seed_video(&state, "burst", "Burst", None, 0, 65536);
    let (locked, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let writer = tokio::task::spawn_blocking(move || {
        state
            .db
            .write(|_| {
                locked.send(()).unwrap();
                // Bound the wait so a regression fails instead of hanging the suite.
                let released = wait.recv_timeout(std::time::Duration::from_secs(3)).is_ok();
                Ok(released)
            })
            .unwrap()
    });
    ready.await.unwrap();
    let mut requests = Vec::new();
    for offset in 0..16 {
        let mut req = Request::builder()
            .uri("/api/videos/burst/stream")
            .header(header::HOST, "localhost:34123")
            .header(header::RANGE, format!("bytes={offset}-"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer()));
        requests.push(tokio::spawn(app.clone().oneshot(req)));
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    release.send(()).expect("runtime stalled behind the writer");
    assert!(writer.await.unwrap());
    for request in requests {
        assert_eq!(
            request.await.unwrap().unwrap().status(),
            StatusCode::PARTIAL_CONTENT
        );
    }
}
