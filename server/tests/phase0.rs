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

fn test_state(local_no_auth: bool) -> (TempDir, AppState) {
    let dir = TempDir::new().unwrap();
    let static_dir = dir.path().join("static");
    std::fs::create_dir_all(static_dir.join("assets")).unwrap();
    std::fs::write(static_dir.join("index.html"), "<html>ReelVault</html>").unwrap();
    std::fs::write(static_dir.join("assets/app.js"), "console.log('ok')").unwrap();

    let settings = Settings {
        data_dir: dir.path().join("data"),
        static_dir: Some(static_dir),
        local_no_auth,
        ..Default::default()
    };

    let state = AppState::initialize(settings).unwrap();
    (dir, state)
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    peer: SocketAddr,
    host: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, header::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req_body = if let Some(val) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(val.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(req_body).unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, resp_headers, json)
}

fn loopback_peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 55555)
}

fn lan_peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 55555)
}

fn extract_cookie_pair(headers: &header::HeaderMap) -> String {
    headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn setup_login_csrf_sessions_and_cleanup_work() {
    let (_dir, state) = test_state(false);
    let app = build_app(state.clone());

    let (status, _, health) = send(
        &app,
        Method::GET,
        "/healthz",
        loopback_peer(),
        "localhost:34123",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["runtime"], "rust");

    // CSRF header required on state-changing API requests.
    let (status, _, err) = send(
        &app,
        Method::POST,
        "/api/auth/setup",
        loopback_peer(),
        "localhost:34123",
        &[],
        Some(json!({ "username": "admin", "password": "secret123" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(err["code"], "csrf_header_missing");

    // Initial setup succeeds and issues session cookie.
    let (status, headers, body) = send(
        &app,
        Method::POST,
        "/api/auth/setup",
        loopback_peer(),
        "localhost:34123",
        &[("x-requested-with", "ReelVault")],
        Some(json!({ "username": "admin", "password": "secret123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["username"], "admin");
    let cookie = extract_cookie_pair(&headers);

    // /api/auth/me works with session cookie.
    let (status, _, me) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        loopback_peer(),
        "localhost:34123",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["username"], "admin");

    // Insert a Chinese video directly to verify SQLite FTS5 + pinyin triggers work natively.
    state
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO videos (id, title, description, original_name, file_path, status, size, duration, width, height, fps, bitrate, container, video_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at)
                 VALUES ('vid001', '旅行日记', '', 'trip.mp4', 'library/vid001.mp4', 'ready', 1024, 10.0, 1920, 1080, 30.0, 1000, 'mp4', 'h264', '{}', 0, 0, 0, 1, '2026-12-21 00:00:00', '2026-12-21 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let (pinyin, initials): (String, String) = state
        .db
        .read(|conn| {
            conn.query_row(
                "SELECT title_pinyin, title_initials FROM video_search WHERE video_id = 'vid001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert!(pinyin.contains("lvxingriji"));
    assert_eq!(initials, "lxrj");

    // Manual cleanup removes orphan derived directory.
    let orphan = state
        .settings
        .read()
        .unwrap()
        .derived_dir()
        .join("deadbeef");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("poster.jpg"), vec![1u8; 256]).unwrap();

    let (status, _, preview) = send(
        &app,
        Method::GET,
        "/api/system/cleanup",
        loopback_peer(),
        "localhost:34123",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["orphan_items"], 1);
    assert_eq!(preview["reclaimable_bytes"], 256);

    let (status, _, cleaned) = send(
        &app,
        Method::POST,
        "/api/system/cleanup",
        loopback_peer(),
        "localhost:34123",
        &[("cookie", &cookie), ("x-requested-with", "ReelVault")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleaned["orphan_items"], 1);
    assert!(!orphan.exists());

    // System info reports 1 library video.
    let (status, _, info) = send(
        &app,
        Method::GET,
        "/api/system/info",
        loopback_peer(),
        "localhost:34123",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["library"]["count"], 1);
    assert_eq!(info["library"]["size"], 1024);
}

#[tokio::test]
async fn local_no_auth_only_allows_strict_loopback() {
    let (_dir, state) = test_state(true);
    let app = build_app(state);

    // Strict loopback succeeds without cookies or prior setup.
    let (status, _, auth_status) = send(
        &app,
        Method::GET,
        "/api/auth/status",
        loopback_peer(),
        "localhost:34123",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(auth_status["authenticated"], true);
    assert_eq!(auth_status["setup_required"], false);
    assert_eq!(auth_status["local_no_auth"], true);

    let (status, _, me) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        loopback_peer(),
        "127.0.0.1:34123",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["username"], "admin");
    assert_eq!(me["local_no_auth"], true);

    // Non-loopback peer is rejected with 401.
    let (status, _, err) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        lan_peer(),
        "localhost:34123",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["code"], "authentication_required");

    // Loopback peer behind proxy header is rejected with 401.
    let (status, _, err) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        loopback_peer(),
        "localhost:34123",
        &[("x-forwarded-for", "192.168.1.50")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["code"], "authentication_required");

    // Loopback peer with non-local Host header is rejected with 401.
    let (status, _, err) = send(
        &app,
        Method::GET,
        "/api/auth/me",
        loopback_peer(),
        "example.com",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["code"], "authentication_required");
}

#[tokio::test]
async fn spa_serves_assets_and_index_with_proper_cache_headers() {
    let (_dir, state) = test_state(false);
    let app = build_app(state);

    let req = Request::builder()
        .uri("/assets/app.js")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );

    let req = Request::builder()
        .uri("/videos/abc")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache"
    );

    let req = Request::builder()
        .uri("/api/does-not-exist")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}
