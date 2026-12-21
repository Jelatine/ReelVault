use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path as FsPath, PathBuf},
    process::Command,
};

use crate::{
    AppState,
    auth::{AuthUser, PeerIp, is_loopback_request},
    error::{ApiError, ApiResult},
    library::{get_video, is_video_ext},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/local-play", get(capability))
        .route(
            "/api/local-play/settings",
            get(get_settings).put(update_settings),
        )
        .route("/api/videos/{video_id}/local-play", post(play))
        .route("/api/videos/{video_id}/reveal", post(reveal_file))
}

#[derive(Deserialize)]
struct LocalPlayBody {
    position: Option<f64>,
}

#[derive(Deserialize)]
struct LocalPlayerPref {
    #[serde(default)]
    player: String,
}

fn platform_can_open() -> bool {
    #[cfg(target_os = "macos")]
    {
        FsPath::new("/usr/bin/open").exists()
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
            && Command::new("which")
                .arg("xdg-open")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
    }
}

fn player_kind(player: &str) -> &'static str {
    let trimmed = player.trim();
    if trimmed.is_empty() {
        return "default";
    }
    let mut name = FsPath::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Some(s) = name.strip_suffix(".exe") {
        name = s.to_string();
    }
    if let Some(s) = name.strip_suffix(".app") {
        name = s.to_string();
    }
    if name.contains("iina") {
        "iina"
    } else if name.contains("mpv") {
        "mpv"
    } else if name.contains("vlc") {
        "vlc"
    } else if name.contains("potplayer") {
        "potplayer"
    } else {
        "custom"
    }
}

pub fn player_supports_seek(player: &str) -> bool {
    matches!(player_kind(player), "mpv" | "iina" | "vlc" | "potplayer")
}

fn format_hms(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

pub fn build_player_command(
    player: &str,
    path: &FsPath,
    position: Option<f64>,
) -> Option<Vec<String>> {
    let exe = player.trim();
    if exe.is_empty() {
        return None;
    }
    let kind = player_kind(exe);
    let pos = position.filter(|p| p.is_finite() && *p > 0.0);
    let path_str = path.to_string_lossy().to_string();

    match kind {
        "iina" => {
            let app_cli = FsPath::new("/Applications/IINA.app/Contents/MacOS/iina-cli");
            let lower = exe.to_ascii_lowercase();
            let bin = if matches!(
                lower.as_str(),
                "iina" | "iina-cli" | "/applications/iina.app"
            ) && app_cli.is_file()
            {
                app_cli.to_string_lossy().to_string()
            } else if cfg!(target_os = "macos")
                && matches!(lower.as_str(), "iina" | "/applications/iina.app")
            {
                return Some(vec![
                    "/usr/bin/open".into(),
                    "-a".into(),
                    "IINA".into(),
                    path_str,
                ]);
            } else {
                exe.to_string()
            };
            let mut cmd = vec![bin];
            if let Some(p) = pos {
                cmd.push(format!("--mpv-start={p:.2}"));
            }
            cmd.push(path_str);
            Some(cmd)
        }
        "mpv" => {
            let mut cmd = vec![exe.to_string()];
            if let Some(p) = pos {
                cmd.push(format!("--start={p:.2}"));
            }
            cmd.push(path_str);
            Some(cmd)
        }
        "vlc" => {
            let app_bin = FsPath::new("/Applications/VLC.app/Contents/MacOS/VLC");
            let lower = exe.to_ascii_lowercase();
            let bin = if cfg!(target_os = "macos")
                && matches!(lower.as_str(), "vlc" | "/applications/vlc.app")
                && app_bin.is_file()
            {
                app_bin.to_string_lossy().to_string()
            } else {
                exe.to_string()
            };
            let mut cmd = vec![bin];
            if let Some(p) = pos {
                cmd.push(format!("--start-time={p:.2}"));
            }
            cmd.push(path_str);
            Some(cmd)
        }
        "potplayer" => {
            let mut cmd = vec![exe.to_string(), path_str];
            if let Some(p) = pos {
                cmd.push(format!("/seek={}", format_hms(p)));
            }
            Some(cmd)
        }
        _ => Some(vec![exe.to_string(), path_str]),
    }
}

fn available(peer: Option<std::net::IpAddr>, headers: &HeaderMap) -> bool {
    is_loopback_request(peer, headers) && platform_can_open()
}

async fn capability(_auth: AuthUser, PeerIp(peer): PeerIp, headers: HeaderMap) -> Json<bool> {
    Json(available(peer, &headers))
}

async fn get_settings(
    State(state): State<AppState>,
    _auth: AuthUser,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    if !available(peer, &headers) {
        return Err(ApiError::forbidden("Forbidden", "forbidden"));
    }
    let player = state
        .settings
        .read()
        .expect("settings lock")
        .local_player
        .clone();
    Ok(Json(json!({
        "player": player,
        "supports_seek": player_supports_seek(&player),
    })))
}

async fn update_settings(
    State(state): State<AppState>,
    _auth: AuthUser,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
    Json(body): Json<LocalPlayerPref>,
) -> ApiResult<Json<Value>> {
    if !available(peer, &headers) {
        return Err(ApiError::forbidden("Forbidden", "forbidden"));
    }
    let cleaned = body.player.trim().to_string();
    if cleaned.len() > 512 || cleaned.chars().any(|c| (c as u32) < 32) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "播放器路径无效",
        ));
    }
    let payload = json!({ "local_player": cleaned }).to_string();
    state.db.write(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (\"key\", value) VALUES ('local_play', ?1)
             ON CONFLICT(\"key\") DO UPDATE SET value = excluded.value",
            params![payload],
        )?;
        Ok(())
    })?;
    state.settings.write().expect("settings lock").local_player = cleaned.clone();
    Ok(Json(json!({
        "player": cleaned,
        "supports_seek": player_supports_seek(&cleaned),
    })))
}

fn ready_video_path(state: &AppState, video_id: &str) -> ApiResult<PathBuf> {
    let settings = state.settings.read().expect("settings lock").clone();
    let video = state
        .db
        .read(|conn| Ok(get_video(conn, video_id, false)))??;
    let path = settings.resolve_media_path(&video.file_path);
    if video.status != "ready" || !path.is_file() || !is_video_ext(&path) {
        return Err(ApiError::conflict("视频尚未就绪", "video_not_ready"));
    }
    Ok(path.canonicalize().unwrap_or(path))
}

async fn play(
    State(state): State<AppState>,
    _auth: AuthUser,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
    Path(video_id): Path<String>,
    body: Option<Json<LocalPlayBody>>,
) -> ApiResult<Json<Value>> {
    if !available(peer, &headers) {
        return Err(ApiError::forbidden("Forbidden", "forbidden"));
    }
    let path = ready_video_path(&state, &video_id)?;
    let position = body.and_then(|Json(b)| b.position);
    let player = state
        .settings
        .read()
        .expect("settings lock")
        .local_player
        .clone();

    let seek_applied = if let Some(cmd) = build_player_command(&player, &path, position) {
        if cmd[0] == "/usr/bin/open" {
            let status = Command::new(&cmd[0])
                .args(&cmd[1..])
                .status()
                .map_err(|_| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "local_play_failed",
                        "无法启动本地播放器",
                    )
                })?;
            if !status.success() {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "local_play_failed",
                    "无法启动本地播放器",
                ));
            }
            false
        } else {
            Command::new(&cmd[0]).args(&cmd[1..]).spawn().map_err(|_| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "local_play_failed",
                    "无法启动本地播放器",
                )
            })?;
            position.is_some_and(|p| p > 0.0) && player_supports_seek(&player)
        }
    } else {
        #[cfg(target_os = "macos")]
        let res = Command::new("/usr/bin/open").arg(&path).status();
        #[cfg(target_os = "windows")]
        let res = Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .status();
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let res = Command::new("xdg-open").arg(&path).status();

        match res {
            Ok(s) if s.success() => false,
            _ => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "local_play_failed",
                    "无法启动本地播放器",
                ));
            }
        }
    };

    Ok(Json(json!({ "ok": true, "seek_applied": seek_applied })))
}

async fn reveal_file(
    State(state): State<AppState>,
    _auth: AuthUser,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
    Path(video_id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !available(peer, &headers) {
        return Err(ApiError::forbidden("Forbidden", "forbidden"));
    }
    let path = ready_video_path(&state, &video_id)?;

    #[cfg(target_os = "macos")]
    let ok = Command::new("/usr/bin/open")
        .args(["-R", &path.to_string_lossy()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    #[cfg(target_os = "windows")]
    let ok = Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .is_ok();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let ok = path
        .parent()
        .and_then(|p| Command::new("xdg-open").arg(p).status().ok())
        .map(|s| s.success())
        .unwrap_or(false);

    if !ok {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "local_reveal_failed",
            "无法打开文件所在目录",
        ));
    }
    Ok(Json(json!({ "ok": true })))
}
