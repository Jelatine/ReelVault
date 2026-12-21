//! Runtime configuration loaded from `REELVAULT_*` environment variables, `.env`,
//! optional `REELVAULT_CONFIG_FILE`, and SQLite `runtime_settings`.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageRoot {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub storage_locations: BTreeMap<String, StorageRoot>,
    pub storage_default: String,

    pub host: String,
    pub port: u16,
    pub local_no_auth: bool,
    pub local_player: String,

    pub admin_user: Option<String>,
    pub admin_password: Option<String>,

    pub workers: usize,
    pub job_nice: u32,
    pub ffmpeg_stall_timeout: u64,
    pub ffmpeg_threads: u32,
    pub edit_priority: bool,
    pub ffmpeg_hardware_scale: bool,
    pub ffmpeg_hardware_workers: usize,
    pub encoder: String,

    pub hls_enabled: bool,
    pub playable_eager_max_mb: u64,
    pub integrity_check: bool,
    pub prebuild_timing: bool,
    pub deinterlace_mode: String,
    pub hls_min_size_mb: u64,
    pub hls_max_cache_gb: u64,
    pub storage_warning_mb: u64,
    pub storage_warning_percent: u8,
    pub vaapi_device: String,

    pub session_idle_hours: i64,
    pub remember_days: i64,
    pub token_rotate_days: i64,
    pub secure_cookies: bool,

    pub login_max_failures: usize,
    pub login_lock_minutes: i64,

    pub static_dir: Option<PathBuf>,
    pub import_dir: Option<PathBuf>,
    pub ffmpeg: String,
    pub ffprobe: String,

    pub upload_chunk_size: usize,
    pub audio_upload_max_mb: u64,
    pub trash_retention_days: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./data"),
            storage_locations: BTreeMap::new(),
            storage_default: "local".to_string(),
            host: "0.0.0.0".to_string(),
            port: 34123,
            local_no_auth: false,
            local_player: String::new(),
            admin_user: None,
            admin_password: None,
            workers: 2,
            job_nice: 10,
            ffmpeg_stall_timeout: 600,
            ffmpeg_threads: 0,
            edit_priority: true,
            ffmpeg_hardware_scale: false,
            ffmpeg_hardware_workers: 2,
            encoder: "auto".to_string(),
            hls_enabled: false,
            playable_eager_max_mb: 256,
            integrity_check: true,
            prebuild_timing: false,
            deinterlace_mode: "frame".to_string(),
            hls_min_size_mb: 256,
            hls_max_cache_gb: 20,
            storage_warning_mb: 1024,
            storage_warning_percent: 5,
            vaapi_device: "/dev/dri/renderD128".to_string(),
            session_idle_hours: 12,
            remember_days: 30,
            token_rotate_days: 7,
            secure_cookies: false,
            login_max_failures: 5,
            login_lock_minutes: 5,
            static_dir: None,
            import_dir: None,
            ffmpeg: "ffmpeg".to_string(),
            ffprobe: "ffprobe".to_string(),
            upload_chunk_size: 8 * 1024 * 1024,
            audio_upload_max_mb: 128,
            trash_retention_days: 30,
        }
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl Settings {
    pub fn load() -> Result<Self, String> {
        let _ = dotenvy::dotenv();
        let mut settings = if let Ok(path) = env::var("REELVAULT_CONFIG_FILE") {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read REELVAULT_CONFIG_FILE {path}: {e}"))?;
            serde_json::from_str::<Self>(&text)
                .map_err(|e| format!("invalid REELVAULT_CONFIG_FILE {path}: {e}"))?
        } else {
            Self::default()
        };

        if let Ok(v) = env::var("REELVAULT_DATA_DIR") {
            settings.data_dir = PathBuf::from(v);
        }
        if let Ok(v) = env::var("REELVAULT_HOST") {
            settings.host = v;
        }
        if let Ok(v) = env::var("REELVAULT_PORT")
            && let Ok(p) = v.parse()
        {
            settings.port = p;
        }
        if let Ok(v) = env::var("REELVAULT_LOCAL_NO_AUTH")
            && let Some(b) = parse_bool(&v)
        {
            settings.local_no_auth = b;
        }
        if let Ok(v) = env::var("REELVAULT_LOCAL_PLAYER") {
            settings.local_player = v.trim().to_string();
        }
        if let Ok(v) = env::var("REELVAULT_ADMIN_USER")
            && !v.trim().is_empty()
        {
            settings.admin_user = Some(v);
        }
        if let Ok(v) = env::var("REELVAULT_ADMIN_PASSWORD")
            && !v.is_empty()
        {
            settings.admin_password = Some(v);
        }
        if let Ok(v) = env::var("REELVAULT_WORKERS")
            && let Ok(n) = v.parse::<usize>()
        {
            settings.workers = n.clamp(1, 32);
        }
        if let Ok(v) = env::var("REELVAULT_ENCODER") {
            settings.encoder = v;
        }
        if let Ok(v) = env::var("REELVAULT_SECURE_COOKIES")
            && let Some(b) = parse_bool(&v)
        {
            settings.secure_cookies = b;
        }
        if let Ok(v) = env::var("REELVAULT_SESSION_IDLE_HOURS")
            && let Ok(n) = v.parse()
        {
            settings.session_idle_hours = n;
        }
        if let Ok(v) = env::var("REELVAULT_REMEMBER_DAYS")
            && let Ok(n) = v.parse()
        {
            settings.remember_days = n;
        }
        if let Ok(v) = env::var("REELVAULT_TOKEN_ROTATE_DAYS")
            && let Ok(n) = v.parse()
        {
            settings.token_rotate_days = n;
        }
        if let Ok(v) = env::var("REELVAULT_LOGIN_MAX_FAILURES")
            && let Ok(n) = v.parse()
        {
            settings.login_max_failures = n;
        }
        if let Ok(v) = env::var("REELVAULT_LOGIN_LOCK_MINUTES")
            && let Ok(n) = v.parse()
        {
            settings.login_lock_minutes = n;
        }
        if let Ok(v) = env::var("REELVAULT_STATIC_DIR")
            && !v.trim().is_empty()
        {
            settings.static_dir = Some(PathBuf::from(v));
        }
        if let Ok(v) = env::var("REELVAULT_IMPORT_DIR")
            && !v.trim().is_empty()
        {
            settings.import_dir = Some(PathBuf::from(v));
        }
        if let Ok(v) = env::var("REELVAULT_FFMPEG")
            && !v.trim().is_empty()
        {
            settings.ffmpeg = v;
        }
        if let Ok(v) = env::var("REELVAULT_FFPROBE")
            && !v.trim().is_empty()
        {
            settings.ffprobe = v;
        }
        if let Ok(v) = env::var("REELVAULT_TRASH_RETENTION_DAYS")
            && let Ok(n) = v.parse()
        {
            settings.trash_retention_days = n;
        }

        if settings.storage_default == "s3" {
            settings.storage_default = "local".to_string();
        }
        Ok(settings)
    }

    pub fn library_dir(&self) -> PathBuf {
        self.data_dir.join("library")
    }

    pub fn derived_dir(&self) -> PathBuf {
        self.data_dir.join("derived")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.data_dir.join("exports")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.data_dir.join("assets")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("reelvault.db")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [
            self.library_dir(),
            self.derived_dir(),
            self.tmp_dir(),
            self.exports_dir(),
            self.assets_dir(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn resolve_static_dir(&self) -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Some(dir) = &self.static_dir {
            candidates.push(dir.clone());
        }
        if let Ok(exe) = env::current_exe()
            && let Some(parent) = exe.parent()
        {
            candidates.push(parent.join("static"));
        }
        candidates.push(PathBuf::from("frontend/dist"));
        candidates.push(PathBuf::from("../frontend/dist"));
        candidates.push(PathBuf::from("backend/reelvault/static"));
        candidates.push(PathBuf::from("../backend/reelvault/static"));
        candidates
            .into_iter()
            .find(|dir| dir.join("index.html").is_file())
    }

    /// Resolve a stored relative path (including multi-storage `volumes/<id>/<rel>` paths).
    pub fn resolve_media_path(&self, rel: &str) -> PathBuf {
        if let Some(rest) = rel.strip_prefix("volumes/")
            && let Some((id, sub)) = rest.split_once('/')
            && let Some(root) = self.storage_locations.get(id)
        {
            return root.path.join(sub);
        }
        self.data_dir.join(Path::new(rel))
    }

    pub fn resolve_font_path(&self) -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Ok(exe) = env::current_exe()
            && let Some(parent) = exe.parent()
        {
            candidates.push(parent.join("resources/fonts/NotoSansCJKsc-Regular.otf"));
        }
        candidates.push(PathBuf::from("server/resources/fonts/NotoSansCJKsc-Regular.otf"));
        candidates.push(PathBuf::from("resources/fonts/NotoSansCJKsc-Regular.otf"));
        candidates.push(PathBuf::from("backend/reelvault/resources/fonts/NotoSansCJKsc-Regular.otf"));
        candidates.into_iter().find(|p| p.is_file())
    }
}
