pub mod auth;
pub mod backup;
pub mod cleanup;
pub mod config;
pub mod db;
pub mod error;
pub mod importer;
pub mod jobs;
pub mod library;
pub mod locations;
pub mod maintenance;
pub mod media;
pub mod routes;
pub mod search_syntax;
pub mod storage;
pub mod streaming;

use axum::{Router, middleware};
use rusqlite::OptionalExtension;
use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, RwLock},
};
use tower_http::trace::TraceLayer;

use crate::{
    auth::{LoginLimiter, bootstrap_admin, csrf_middleware},
    config::{Settings, StorageRoot},
    db::Db,
    importer::Importer,
    jobs::JobManager,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct AppState {
    pub settings: Arc<RwLock<Settings>>,
    pub db: Db,
    pub login_limiter: LoginLimiter,
    pub importer: Importer,
    pub jobs: JobManager,
    pub static_dir: Option<PathBuf>,
    pub ffmpeg_version: String,
}

fn detect_ffmpeg_version(ffmpeg: &str) -> String {
    Command::new(ffmpeg)
        .arg("-version")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|s| s.lines().next().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

fn apply_runtime_settings(db: &Db, settings: &mut Settings) -> Result<(), String> {
    db.read(|conn| {
        if let Some(raw) = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'workers'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(n) = val.get("workers").and_then(|v| v.as_u64())
        {
            settings.workers = (n as usize).clamp(1, 32);
        }
        if let Some(raw) = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'local_play'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(p) = val.get("local_player").and_then(|v| v.as_str())
        {
            settings.local_player = p.trim().to_string();
        }
        if let Some(raw) = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'encoding'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(enc) = val.get("encoder").and_then(|v| v.as_str())
        {
            settings.encoder = enc.to_string();
        }
        if let Some(raw) = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'storage'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(mb) = val.get("storage_warning_mb").and_then(|v| v.as_u64()) {
                settings.storage_warning_mb = mb;
            }
            if let Some(pct) = val.get("storage_warning_percent").and_then(|v| v.as_u64()) {
                settings.storage_warning_percent = pct.min(100) as u8;
            }
        }
        if let Some(raw) = conn
            .query_row(
                "SELECT value FROM runtime_settings WHERE \"key\" = 'storage_locations'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(locs) = val.get("storage_locations").and_then(|v| {
                serde_json::from_value::<std::collections::BTreeMap<String, StorageRoot>>(v.clone())
                    .ok()
            }) {
                settings.storage_locations = locs;
            }
            if let Some(def) = val.get("storage_default").and_then(|v| v.as_str()) {
                settings.storage_default = if def == "s3" {
                    "local".to_string()
                } else {
                    def.to_string()
                };
            }
        }
        Ok(())
    })
    .map_err(|e| format!("failed loading runtime_settings: {e}"))
}

impl AppState {
    pub fn initialize(mut settings: Settings) -> Result<Self, String> {
        settings
            .ensure_dirs()
            .map_err(|e| format!("failed creating data dirs: {e}"))?;
        let db = Db::open(&settings.db_path())?;
        apply_runtime_settings(&db, &mut settings)?;
        db.write(|conn| {
            bootstrap_admin(conn, &settings).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::other(e)),
                )
            })
        })
        .map_err(|e| format!("failed bootstrapping admin: {e}"))?;

        let login_limiter = LoginLimiter::new(
            settings.login_max_failures,
            settings.login_lock_minutes * 60,
        );
        let static_dir = settings.resolve_static_dir();
        let ffmpeg_version = detect_ffmpeg_version(&settings.ffmpeg);
        let shared_settings = Arc::new(RwLock::new(settings));
        let importer = Importer::new(db.clone(), shared_settings.clone());
        let jobs = JobManager::new(db.clone(), shared_settings.clone());

        Ok(Self {
            settings: shared_settings,
            db,
            login_limiter,
            importer,
            jobs,
            static_dir,
            ffmpeg_version,
        })
    }
}

pub fn build_app(state: AppState) -> Router {
    routes::api_router()
        .fallback(routes::spa_fallback)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            csrf_middleware,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
