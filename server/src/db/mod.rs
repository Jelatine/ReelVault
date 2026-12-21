//! SQLite access layer: WAL pragmas, deterministic UDFs, serialized writes, and library lock.

pub mod schema;
pub mod udfs;

use fs2::FileExt;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub struct LibraryLock {
    _file: File,
}

impl LibraryLock {
    pub fn acquire(data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("cannot create data dir: {e}"))?;
        let lock_path = data_dir.join(".library.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("cannot open library lock: {e}"))?;
        file.try_lock_exclusive()
            .map_err(|_| "视频库正在使用，请停止其他 ReelVault 实例".to_string())?;
        Ok(Self { _file: file })
    }
}

#[derive(Clone)]
pub struct Db {
    path: PathBuf,
    writer: Arc<Mutex<Connection>>,
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(30))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    udfs::register_all(conn)?;
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create db parent directory: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("cannot open sqlite db: {e}"))?;
        configure_connection(&conn).map_err(|e| format!("failed configuring sqlite: {e}"))?;
        schema::initialize_or_verify(&conn)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn write<F, R>(&self, f: F) -> rusqlite::Result<R>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<R>,
    {
        let mut guard = self.writer.lock().expect("db writer mutex poisoned");
        f(&mut guard)
    }

    pub fn read<F, R>(&self, f: F) -> rusqlite::Result<R>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R>,
    {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.busy_timeout(Duration::from_secs(30))?;
        udfs::register_all(&conn)?;
        f(&conn)
    }

    pub fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |row| row.get(0),
        )
    }
}
