mod admin;
mod collections;
mod files;
mod libraries;
mod media;
pub mod migrations;
pub mod models;
mod playback;
pub mod schema;
mod users;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, Row, Transaction};
use uuid::Uuid;

pub use files::LibraryFileScanState;
pub use media::normalize_dedup_title;
pub use models::*;

const READ_POOL_SIZE: usize = 4;

struct ReadPool {
    conns: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

impl ReadPool {
    fn open(path: &Path, size: usize) -> Option<Self> {
        let mut conns = Vec::with_capacity(size);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        for _ in 0..size {
            let conn = Connection::open_with_flags(path, flags).ok()?;
            conn.execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA cache_size = -8000;
                 PRAGMA temp_store = MEMORY;",
            )
            .ok()?;
            conns.push(Mutex::new(conn));
        }
        Some(Self {
            conns,
            next: AtomicUsize::new(0),
        })
    }

    fn acquire(&self) -> Result<MutexGuard<'_, Connection>, String> {
        let len = self.conns.len();
        if len == 0 {
            return Err("只读连接池为空".to_string());
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            match self.conns[idx].try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::WouldBlock) => continue,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err("只读数据库锁异常".to_string());
                }
            }
        }
        self.conns[start]
            .lock()
            .map_err(|_| "只读数据库锁异常".to_string())
    }
}

#[derive(Clone)]
pub struct Database {
    write_conn: Arc<Mutex<Connection>>,
    read_pool: Option<Arc<ReadPool>>,
}

pub fn now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn stable_id(seed: &str) -> String {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, seed.as_bytes())
        .simple()
        .to_string()
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建数据库目录失败: {e}"))?;
            }
        }
        let conn = Connection::open(path).map_err(|e| format!("打开 SQLite 失败: {e}"))?;
        conn.execute_batch(
            "PRAGMA page_size = 4096;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             PRAGMA cache_size = -16000;
             PRAGMA temp_store = MEMORY;",
        )
        .map_err(|e| format!("设置 SQLite PRAGMA 失败: {e}"))?;
        conn.execute_batch(schema::INIT_SQL)
            .map_err(|e| format!("初始化数据库 schema 失败: {e}"))?;
        migrations::run_migrations(&conn)?;

        let read_pool = if path.to_str() == Some(":memory:") {
            None
        } else {
            ReadPool::open(path, READ_POOL_SIZE).map(Arc::new)
        };
        if read_pool.is_none() && path.to_str() != Some(":memory:") {
            tracing::warn!(path = %path.display(), "SQLite 只读连接池初始化失败，降级为单连接模式");
        }

        let db = Self {
            write_conn: Arc::new(Mutex::new(conn)),
            read_pool,
        };
        db.ensure_default_admin()?;
        Ok(db)
    }

    pub(crate) fn write_lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.write_conn
            .lock()
            .map_err(|_| "数据库写锁异常".to_string())
    }

    pub(crate) fn read_lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        if let Some(pool) = &self.read_pool {
            pool.acquire()
        } else {
            self.write_lock()
        }
    }

    /// 在单个写事务中执行闭包（用于批量导入或并发读写压测）。
    pub fn run_in_write_transaction<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, String>,
    {
        let mut conn = self.write_lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启写事务失败: {e}"))?;
        let out = f(&tx)?;
        tx.commit().map_err(|e| format!("提交写事务失败: {e}"))?;
        Ok(out)
    }

    pub fn schema_version(&self) -> i32 {
        self.read_lock()
            .map(|c| migrations::current_version(&c))
            .unwrap_or(0)
    }

    pub fn run_optimize(&self) -> Result<(), String> {
        let conn = self.write_lock()?;
        conn.execute_batch("PRAGMA optimize;")
            .map_err(|e| format!("执行 PRAGMA optimize 失败: {e}"))
    }

    pub fn checkpoint(&self) {
        if let Ok(conn) = self.write_lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    pub fn vacuum_into_backup(&self, dest_path: &Path) -> Result<u64, String> {
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建备份目录失败: {e}"))?;
        }
        if dest_path.exists() {
            let _ = std::fs::remove_file(dest_path);
        }
        let dest_str = dest_path
            .to_str()
            .ok_or_else(|| "备份路径包含非法 UTF-8 字符".to_string())?;
        let conn = self.write_lock()?;
        conn.execute("VACUUM INTO ?1", params![dest_str])
            .map_err(|e| format!("执行 SQLite 热备份失败: {e}"))?;
        drop(conn);
        let size = std::fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0);
        Ok(size)
    }

    fn ensure_default_admin(&self) -> Result<(), String> {
        let count: i64 = {
            let conn = self.read_lock()?;
            conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
                .map_err(|e| e.to_string())?
        };
        if count == 0 {
            self.create_user("admin", "admin123", true)?;
            tracing::info!("已初始化默认管理员账号: admin / admin123（请登录后及时修改）");
        }
        Ok(())
    }
}

pub(crate) const MEDIA_ITEM_COLS: &str = "id, library_id, parent_id, series_id, item_type, title, original_title, sort_title, year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number, tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json, image_paths_json, trashed_at, tagline, content_rating, locked_fields_json, labels_json, item_prefs_json, date_added, updated_at, plex_guid";
pub(crate) const MEDIA_ITEM_COLS_M: &str = "m.id, m.library_id, m.parent_id, m.series_id, m.item_type, m.title, m.original_title, m.sort_title, m.year, m.overview, m.premiere_date, m.runtime_ticks, m.rating, m.season_number, m.episode_number, m.tmdb_id, m.imdb_id, m.metadata_locked, m.genres_json, m.people_json, m.studios_json, m.image_paths_json, m.trashed_at, m.tagline, m.content_rating, m.locked_fields_json, m.labels_json, m.item_prefs_json, m.date_added, m.updated_at, m.plex_guid";
pub(crate) const MEDIA_FILE_COLS: &str = "id, item_id, path, size, mtime_ms, container, version_label, fingerprint, probe_status, duration_ms, bitrate, video_codec, audio_codec, width, height, chapters_json, probed_at, last_seen_at";

pub(crate) fn row_to_user(r: &Row) -> rusqlite::Result<UserRecord> {
    Ok(UserRecord {
        id: r.get(0)?,
        username: r.get(1)?,
        password_hash: r.get(2)?,
        is_admin: r.get::<_, i32>(3)? != 0,
        created_at: r.get(4)?,
    })
}

pub(crate) fn row_to_library(r: &Row) -> rusqlite::Result<LibraryRecord> {
    let paths_json: String = r.get(3)?;
    let paths = serde_json::from_str(&paths_json).unwrap_or_default();
    let agent_prefs_json: String = r.get(10)?;
    let agent_prefs = serde_json::from_str(&agent_prefs_json).unwrap_or_default();
    Ok(LibraryRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        collection_type: r.get(2)?,
        paths,
        prefer_nfo: r.get::<_, i32>(4)? != 0,
        enable_watch: r.get::<_, i32>(5)? != 0,
        language: r.get(6)?,
        auto_collections: r.get::<_, i32>(7)? != 0,
        hidden_from_home: r.get::<_, i32>(8)? != 0,
        agent: r.get(9)?,
        agent_prefs,
        created_at: r.get(11)?,
    })
}

pub(crate) fn row_to_media_item(r: &Row) -> rusqlite::Result<MediaItemRecord> {
    row_to_media_item_offset(r, 0)
}

pub(crate) fn row_to_media_item_offset(r: &Row, o: usize) -> rusqlite::Result<MediaItemRecord> {
    let genres_json: String = r.get(o + 18)?;
    let people_json: String = r.get(o + 19)?;
    let studios_json: String = r.get(o + 20)?;
    let image_paths_json: String = r.get(o + 21)?;
    let locked_fields_json: String = r.get(o + 25)?;
    let labels_json: String = r.get(o + 26)?;
    let item_prefs_json: String = r.get(o + 27)?;
    Ok(MediaItemRecord {
        id: r.get(o)?,
        library_id: r.get(o + 1)?,
        parent_id: r.get(o + 2)?,
        series_id: r.get(o + 3)?,
        item_type: r.get(o + 4)?,
        title: r.get(o + 5)?,
        original_title: r.get(o + 6)?,
        sort_title: r.get(o + 7)?,
        year: r.get(o + 8)?,
        overview: r.get(o + 9)?,
        premiere_date: r.get(o + 10)?,
        runtime_ticks: r.get(o + 11)?,
        rating: r.get(o + 12)?,
        season_number: r.get(o + 13)?,
        episode_number: r.get(o + 14)?,
        tmdb_id: r.get(o + 15)?,
        imdb_id: r.get(o + 16)?,
        plex_guid: r.get(o + 30)?,
        metadata_locked: r.get::<_, i32>(o + 17)? != 0,
        genres: serde_json::from_str(&genres_json).unwrap_or_default(),
        people: serde_json::from_str(&people_json).unwrap_or_default(),
        studios: serde_json::from_str(&studios_json).unwrap_or_default(),
        image_paths: serde_json::from_str(&image_paths_json).unwrap_or_default(),
        trashed_at: r.get(o + 22)?,
        tagline: r.get(o + 23)?,
        content_rating: r.get(o + 24)?,
        locked_fields: serde_json::from_str(&locked_fields_json).unwrap_or_default(),
        labels: serde_json::from_str(&labels_json).unwrap_or_default(),
        item_prefs: serde_json::from_str(&item_prefs_json)
            .unwrap_or_else(|_| serde_json::json!({})),
        date_added: r.get(o + 28)?,
        updated_at: r.get(o + 29)?,
    })
}

pub(crate) fn row_to_media_file(r: &Row) -> rusqlite::Result<MediaFileRecord> {
    Ok(MediaFileRecord {
        id: r.get(0)?,
        item_id: r.get(1)?,
        path: r.get(2)?,
        size: r.get(3)?,
        mtime_ms: r.get(4)?,
        container: r.get(5)?,
        version_label: r.get(6)?,
        fingerprint: r.get(7)?,
        probe_status: r.get(8)?,
        duration_ms: r.get(9)?,
        bitrate: r.get(10)?,
        video_codec: r.get(11)?,
        audio_codec: r.get(12)?,
        width: r.get(13)?,
        height: r.get(14)?,
        chapters_json: r.get::<_, Option<String>>(15)?.unwrap_or_else(|| "[]".to_string()),
        probed_at: r.get(16)?,
        last_seen_at: r.get(17)?,
    })
}

pub(crate) fn row_to_collection(r: &Row) -> rusqlite::Result<CollectionRecord> {
    Ok(CollectionRecord {
        id: r.get(0)?,
        library_id: r.get(1)?,
        name: r.get(2)?,
        sort_name: r.get(3)?,
        overview: r.get(4)?,
        tmdb_collection_id: r.get(5)?,
        poster_path: r.get(6)?,
        is_manual: r.get::<_, i32>(7)? != 0,
        item_count: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

pub(crate) fn row_to_playlist(r: &Row) -> rusqlite::Result<PlaylistRecord> {
    Ok(PlaylistRecord {
        id: r.get(0)?,
        owner_user_id: r.get(1)?,
        name: r.get(2)?,
        summary: r.get(3)?,
        playlist_type: r.get(4)?,
        is_public: r.get::<_, i32>(5)? != 0,
        item_count: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}
