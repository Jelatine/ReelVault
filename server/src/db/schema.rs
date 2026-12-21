//! SQLite schema initialization compatible with existing Alembic revision `0038`.

use rusqlite::Connection;

pub const SCHEMA_VERSION: &str = "0038";

const FRESH_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS alembic_version (
    version_num VARCHAR(32) NOT NULL PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS users (
    id INTEGER NOT NULL PRIMARY KEY,
    username VARCHAR(64) NOT NULL UNIQUE,
    password_hash VARCHAR(255) NOT NULL,
    created_at DATETIME NOT NULL,
    password_changed_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash VARCHAR(64) NOT NULL UNIQUE,
    prev_token_hash VARCHAR(64),
    device_name VARCHAR(128) NOT NULL,
    user_agent VARCHAR(512) NOT NULL,
    ip VARCHAR(64) NOT NULL,
    remember BOOLEAN NOT NULL,
    created_at DATETIME NOT NULL,
    last_seen_at DATETIME NOT NULL,
    expires_at DATETIME NOT NULL,
    rotated_at DATETIME NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_sessions_user_id ON sessions (user_id);
CREATE INDEX IF NOT EXISTS ix_sessions_prev_token_hash ON sessions (prev_token_hash);

CREATE TABLE IF NOT EXISTS folders (
    id INTEGER NOT NULL PRIMARY KEY,
    name VARCHAR(255) NOT NULL,
    parent_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    created_at DATETIME NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_folders_parent_id ON folders (parent_id);

CREATE TABLE IF NOT EXISTS tag_groups (
    id INTEGER NOT NULL PRIMARY KEY,
    name VARCHAR(64) NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS tags (
    id INTEGER NOT NULL PRIMARY KEY,
    name VARCHAR(64) NOT NULL UNIQUE,
    color VARCHAR(7),
    group_id INTEGER REFERENCES tag_groups(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS videos (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    title VARCHAR(255) NOT NULL,
    description TEXT NOT NULL,
    original_name VARCHAR(255) NOT NULL,
    file_path VARCHAR(512) NOT NULL,
    playable_path VARCHAR(512),
    source_path VARCHAR(1024),
    folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    status VARCHAR(16) NOT NULL,
    error TEXT,
    size INTEGER NOT NULL,
    duration FLOAT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    fps FLOAT NOT NULL,
    bitrate INTEGER NOT NULL,
    container VARCHAR(64) NOT NULL,
    video_codec VARCHAR(32) NOT NULL,
    audio_codec VARCHAR(32),
    meta JSON NOT NULL,
    has_poster BOOLEAN NOT NULL,
    has_preview BOOLEAN NOT NULL,
    has_sprite BOOLEAN NOT NULL,
    asset_version INTEGER NOT NULL,
    cover_time FLOAT,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    deleted_at DATETIME,
    rating INTEGER DEFAULT '0' NOT NULL,
    favorite BOOLEAN DEFAULT '0' NOT NULL,
    captured_at DATETIME,
    source_video_id VARCHAR(32),
    edit_params JSON,
    edit_sources JSON DEFAULT '[]' NOT NULL,
    edited_at DATETIME,
    metadata_overrides JSON DEFAULT '{}' NOT NULL,
    custom_fields JSON DEFAULT '{}' NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_videos_folder_id ON videos (folder_id);
CREATE INDEX IF NOT EXISTS ix_videos_created_at ON videos (created_at);
CREATE INDEX IF NOT EXISTS ix_videos_deleted_at ON videos (deleted_at);
CREATE INDEX IF NOT EXISTS ix_videos_edited_at ON videos (edited_at);
CREATE INDEX IF NOT EXISTS ix_videos_source_path ON videos (source_path);
CREATE INDEX IF NOT EXISTS ix_videos_source_video_id ON videos (source_video_id);
CREATE INDEX IF NOT EXISTS ix_videos_library_order
    ON videos (deleted_at, coalesce(captured_at, created_at) DESC, id, rating);

CREATE TABLE IF NOT EXISTS video_tags (
    video_id VARCHAR(32) NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (video_id, tag_id)
);

CREATE TABLE IF NOT EXISTS smart_folders (
    id INTEGER NOT NULL PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(128) NOT NULL,
    filters JSON NOT NULL,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    UNIQUE (user_id, name)
);
CREATE INDEX IF NOT EXISTS ix_smart_folders_user_id ON smart_folders (user_id);

CREATE TABLE IF NOT EXISTS recent_searches (
    id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    "query" VARCHAR(512) NOT NULL,
    used_at DATETIME NOT NULL,
    UNIQUE (user_id, "query")
);
CREATE INDEX IF NOT EXISTS ix_recent_searches_user_id ON recent_searches (user_id);

CREATE TABLE IF NOT EXISTS collections (
    id INTEGER NOT NULL PRIMARY KEY,
    name VARCHAR(128) NOT NULL UNIQUE,
    description TEXT DEFAULT '' NOT NULL,
    created_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS collection_items (
    collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
    video_id VARCHAR(32) NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (collection_id, video_id)
);

CREATE TABLE IF NOT EXISTS edit_presets (
    id INTEGER NOT NULL PRIMARY KEY,
    name VARCHAR(128) NOT NULL UNIQUE,
    edit JSON NOT NULL,
    created_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS runtime_settings (
    "key" VARCHAR(64) NOT NULL PRIMARY KEY,
    value JSON NOT NULL
);

CREATE TABLE IF NOT EXISTS media_assets (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    kind VARCHAR(16) NOT NULL,
    name VARCHAR(255) NOT NULL,
    file_path VARCHAR(512) NOT NULL,
    sha256 VARCHAR(64) NOT NULL,
    size INTEGER NOT NULL,
    duration FLOAT NOT NULL,
    stream_index INTEGER NOT NULL,
    created_at DATETIME NOT NULL,
    meta JSON DEFAULT '{}' NOT NULL
);

CREATE TABLE IF NOT EXISTS playback (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    video_id VARCHAR(32) NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    position FLOAT DEFAULT '0' NOT NULL,
    play_count INTEGER DEFAULT '0' NOT NULL,
    last_played_at DATETIME NOT NULL,
    PRIMARY KEY (user_id, video_id)
);

CREATE TABLE IF NOT EXISTS import_sources (
    path TEXT NOT NULL PRIMARY KEY,
    imported_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS uploads (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    filename VARCHAR(255) NOT NULL,
    size INTEGER NOT NULL,
    received INTEGER NOT NULL,
    folder_id INTEGER,
    created_at DATETIME NOT NULL,
    relative_path VARCHAR(2048),
    tags JSON DEFAULT '[]' NOT NULL,
    storage_id VARCHAR(32) DEFAULT 'local' NOT NULL
);

CREATE TABLE IF NOT EXISTS jobs (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    kind VARCHAR(32) NOT NULL,
    status VARCHAR(16) NOT NULL,
    params JSON NOT NULL,
    video_ids JSON NOT NULL,
    result_video_id VARCHAR(32),
    result_file VARCHAR(512),
    progress FLOAT NOT NULL,
    message VARCHAR(255) NOT NULL,
    error TEXT,
    created_at DATETIME NOT NULL,
    started_at DATETIME,
    finished_at DATETIME,
    priority INTEGER DEFAULT '1' NOT NULL,
    eta_seconds FLOAT,
    retry_of VARCHAR(32),
    metrics_recorded BOOLEAN DEFAULT 0 NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_jobs_kind ON jobs (kind);
CREATE INDEX IF NOT EXISTS ix_jobs_status ON jobs (status);
CREATE INDEX IF NOT EXISTS ix_jobs_created_at ON jobs (created_at);

CREATE TABLE IF NOT EXISTS job_logs (
    id INTEGER NOT NULL PRIMARY KEY,
    job_id VARCHAR(32) NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    level VARCHAR(8) NOT NULL,
    message TEXT NOT NULL,
    created_at DATETIME NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_job_logs_job_id ON job_logs (job_id);

CREATE TABLE IF NOT EXISTS scene_analyses (
    video_id VARCHAR(32) NOT NULL PRIMARY KEY REFERENCES videos(id) ON DELETE CASCADE,
    asset_version INTEGER NOT NULL,
    signature JSON NOT NULL,
    threshold FLOAT NOT NULL,
    min_interval FLOAT NOT NULL,
    duration FLOAT NOT NULL,
    cuts JSON NOT NULL,
    detected_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS video_fingerprints (
    video_id VARCHAR(32) NOT NULL PRIMARY KEY REFERENCES videos(id) ON DELETE CASCADE,
    asset_version INTEGER NOT NULL,
    signature JSON NOT NULL,
    sha256 VARCHAR(64) NOT NULL,
    visual JSON,
    visual_error TEXT,
    algorithm INTEGER NOT NULL,
    detected_at DATETIME NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_video_fingerprints_sha256 ON video_fingerprints (sha256);

CREATE TABLE IF NOT EXISTS duplicate_matches (
    left_hash VARCHAR(64) NOT NULL,
    right_hash VARCHAR(64) NOT NULL,
    score FLOAT NOT NULL,
    algorithm INTEGER NOT NULL,
    PRIMARY KEY (left_hash, right_hash)
);

CREATE TABLE IF NOT EXISTS bookmarks (
    id VARCHAR(32) NOT NULL PRIMARY KEY,
    video_id VARCHAR(32) NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    position FLOAT NOT NULL,
    title VARCHAR(128) NOT NULL,
    note TEXT NOT NULL,
    kind VARCHAR(16) NOT NULL,
    signature JSON NOT NULL,
    created_at DATETIME NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_bookmarks_video_id ON bookmarks (video_id);
CREATE INDEX IF NOT EXISTS ix_bookmarks_user_id ON bookmarks (user_id);

CREATE TABLE IF NOT EXISTS hls_packages (
    video_id VARCHAR(32) NOT NULL PRIMARY KEY REFERENCES videos(id) ON DELETE CASCADE,
    generation VARCHAR(32) NOT NULL,
    signature JSON NOT NULL,
    renditions JSON NOT NULL,
    size BIGINT NOT NULL,
    created_at DATETIME NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS video_search USING fts5(
    video_id UNINDEXED, title, description, original_name, tags, title_pinyin, title_initials, tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS search_video_insert AFTER INSERT ON videos BEGIN
    INSERT INTO video_search (video_id, title, description, original_name, tags, title_pinyin, title_initials)
    VALUES (new.id, new.title, new.description, new.original_name, '', reelvault_pinyin(new.title), reelvault_initials(new.title));
END;

CREATE TRIGGER IF NOT EXISTS search_video_update
AFTER UPDATE OF title, description, original_name ON videos BEGIN
    UPDATE video_search SET
        title = new.title,
        description = new.description,
        original_name = new.original_name,
        title_pinyin = reelvault_pinyin(new.title),
        title_initials = reelvault_initials(new.title)
    WHERE video_id = new.id;
END;

CREATE TRIGGER IF NOT EXISTS search_video_delete AFTER DELETE ON videos BEGIN
    DELETE FROM video_search WHERE video_id = old.id;
END;

CREATE TRIGGER IF NOT EXISTS search_tag_insert AFTER INSERT ON video_tags BEGIN
    UPDATE video_search SET tags = coalesce(
        (SELECT group_concat(t.name, ' ') FROM tags t JOIN video_tags vt ON vt.tag_id = t.id WHERE vt.video_id = new.video_id),
        ''
    ) WHERE video_id = new.video_id;
END;

CREATE TRIGGER IF NOT EXISTS search_tag_delete AFTER DELETE ON video_tags BEGIN
    UPDATE video_search SET tags = coalesce(
        (SELECT group_concat(t.name, ' ') FROM tags t JOIN video_tags vt ON vt.tag_id = t.id WHERE vt.video_id = old.video_id),
        ''
    ) WHERE video_id = old.video_id;
END;

CREATE TRIGGER IF NOT EXISTS search_tag_rename AFTER UPDATE OF name ON tags BEGIN
    UPDATE video_search SET tags = coalesce(
        (SELECT group_concat(t.name, ' ') FROM tags t JOIN video_tags vt ON vt.tag_id = t.id WHERE vt.video_id = video_search.video_id),
        ''
    ) WHERE video_id IN (SELECT video_id FROM video_tags WHERE tag_id = new.id);
END;
"#;

pub fn initialize_or_verify(conn: &Connection) -> Result<(), String> {
    let has_alembic: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='alembic_version')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("failed checking schema: {e}"))?;

    if !has_alembic {
        conn.execute_batch(FRESH_SCHEMA_SQL)
            .map_err(|e| format!("failed initializing fresh schema: {e}"))?;
        conn.execute(
            "INSERT OR REPLACE INTO alembic_version (version_num) VALUES (?1)",
            [SCHEMA_VERSION],
        )
        .map_err(|e| format!("failed recording schema version: {e}"))?;
        return Ok(());
    }

    let version: Option<String> = conn
        .query_row("SELECT version_num FROM alembic_version LIMIT 1", [], |r| {
            r.get(0)
        })
        .ok();
    match version.as_deref() {
        Some(SCHEMA_VERSION) => Ok(()),
        Some(other) => Err(format!(
            "unsupported reelvault.db schema version '{other}' (expected '{SCHEMA_VERSION}'); please upgrade the database once with v0.3.2 first"
        )),
        None => {
            conn.execute(
                "INSERT INTO alembic_version (version_num) VALUES (?1)",
                [SCHEMA_VERSION],
            )
            .map_err(|e| format!("failed recording schema version: {e}"))?;
            Ok(())
        }
    }
}
