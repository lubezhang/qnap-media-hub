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

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, Row, Transaction};
use uuid::Uuid;

pub use files::LibraryFileScanState;
pub use media::normalize_dedup_title;
pub use models::*;

const READ_POOL_SIZE: usize = 4;

struct ReadPool {
    idle: Mutex<VecDeque<Connection>>,
    cvar: Condvar,
}

pub(crate) struct ReadConnGuard<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl Deref for ReadConnGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        // Drop 前 conn 始终为 Some
        self.conn.as_ref().expect("ReadConnGuard connection missing")
    }
}

impl Drop for ReadConnGuard<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if let Ok(mut q) = self.pool.idle.lock() {
                q.push_back(conn);
                self.pool.cvar.notify_one();
            }
        }
    }
}

pub(crate) enum DbReadGuard<'a> {
    Pooled(ReadConnGuard<'a>),
    Direct(MutexGuard<'a, Connection>),
}

impl Deref for DbReadGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        match self {
            DbReadGuard::Pooled(g) => g.deref(),
            DbReadGuard::Direct(g) => g.deref(),
        }
    }
}

impl ReadPool {
    fn open(path: &Path, size: usize) -> Option<Self> {
        let mut conns = VecDeque::with_capacity(size);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        for _ in 0..size {
            let conn = Connection::open_with_flags(path, flags).ok()?;
            conn.execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA cache_size = -16000;
                 PRAGMA mmap_size = 134217728;
                 PRAGMA temp_store = MEMORY;",
            )
            .ok()?;
            conns.push_back(conn);
        }
        Some(Self {
            idle: Mutex::new(conns),
            cvar: Condvar::new(),
        })
    }

    fn acquire(&self) -> Result<ReadConnGuard<'_>, String> {
        let mut q = self
            .idle
            .lock()
            .map_err(|_| "只读数据库锁异常".to_string())?;
        loop {
            if let Some(conn) = q.pop_front() {
                return Ok(ReadConnGuard {
                    pool: self,
                    conn: Some(conn),
                });
            }
            q = self
                .cvar
                .wait(q)
                .map_err(|_| "只读数据库条件变量异常".to_string())?;
        }
    }

    fn close_all(&self) {
        if let Ok(mut q) = self.idle.lock() {
            q.clear();
        }
    }
}

#[derive(Clone)]
pub struct Database {
    write_conn: Arc<Mutex<Connection>>,
    read_pool: Option<Arc<ReadPool>>,
    pub(crate) token_touch_cache: Arc<Mutex<HashMap<String, Instant>>>,
    pub(crate) settings_cache: Arc<RwLock<Option<AppSettings>>>,
    pub(crate) machine_id_cache: Arc<RwLock<Option<String>>>,
    pub(crate) genres_cache: Arc<RwLock<HashMap<String, Vec<String>>>>,
    pub(crate) library_id_cache: Arc<RwLock<Option<HashSet<String>>>>,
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
             PRAGMA cache_size = -32000;
             PRAGMA mmap_size = 134217728;
             PRAGMA temp_store = MEMORY;
             PRAGMA journal_size_limit = 67108864;
             PRAGMA wal_autocheckpoint = 1000;",
        )
        .map_err(|e| format!("设置 SQLite PRAGMA 失败: {e}"))?;
        conn.execute_batch(schema::INIT_SQL)
            .map_err(|e| format!("初始化数据库 schema 失败: {e}"))?;
        let mut conn = conn;
        let prev_ver = migrations::current_version(&conn);
        migrations::run_migrations(&mut conn)?;
        // 存量季规范化已收敛至 v8 迁移；仅在此次刚升级至 v8 时执行一次
        if prev_ver < 8 {
            normalize_existing_season_items(&conn)?;
        }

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
            token_touch_cache: Arc::new(Mutex::new(HashMap::new())),
            settings_cache: Arc::new(RwLock::new(None)),
            machine_id_cache: Arc::new(RwLock::new(None)),
            genres_cache: Arc::new(RwLock::new(HashMap::new())),
            library_id_cache: Arc::new(RwLock::new(None)),
        };
        db.ensure_default_admin()?;
        Ok(db)
    }

    pub(crate) fn write_lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.write_conn
            .lock()
            .map_err(|_| "数据库写锁异常".to_string())
    }

    pub(crate) fn read_lock(&self) -> Result<DbReadGuard<'_>, String> {
        if let Some(pool) = &self.read_pool {
            pool.acquire().map(DbReadGuard::Pooled)
        } else {
            self.write_lock().map(DbReadGuard::Direct)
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

    pub(crate) fn invalidate_genres_cache(&self) {
        if let Ok(mut g) = self.genres_cache.write() {
            g.clear();
        }
    }

    pub(crate) fn invalidate_library_id_cache(&self) {
        if let Ok(mut g) = self.library_id_cache.write() {
            *g = None;
        }
    }

    pub fn is_library_id(&self, id: &str) -> bool {
        if let Ok(g) = self.library_id_cache.read() {
            if let Some(ref set) = *g {
                return set.contains(id);
            }
        }
        let Ok(libs) = self.list_libraries() else {
            return false;
        };
        let set: HashSet<String> = libs.into_iter().map(|l| l.id).collect();
        let hit = set.contains(id);
        if let Ok(mut g) = self.library_id_cache.write() {
            *g = Some(set);
        }
        hit
    }

    pub fn close_read_pool(&self) {
        if let Some(ref pool) = self.read_pool {
            pool.close_all();
        }
    }

    pub fn checkpoint(&self) {
        let Ok(conn) = self.write_lock() else {
            return;
        };
        for attempt in 1..=3 {
            match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            }) {
                Ok((busy, log_frames, checkpointed)) => {
                    if busy == 0 {
                        tracing::info!(
                            attempt,
                            log_frames,
                            checkpointed,
                            "SQLite WAL checkpoint(TRUNCATE) 完成"
                        );
                        return;
                    }
                    tracing::warn!(
                        attempt,
                        busy,
                        log_frames,
                        checkpointed,
                        "SQLite WAL checkpoint 仍有活跃读快照，稍后重试"
                    );
                }
                Err(e) => {
                    tracing::warn!(attempt, error = %e, "SQLite WAL checkpoint 执行失败");
                }
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    pub fn checkpoint_passive(&self) {
        if let Ok(conn) = self.write_lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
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
            tracing::info!("已初始化默认管理员账号 admin，请登录后尽快修改默认密码");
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

/// 幂等规范化存量未锁定季条目的显示名与排序键（尊重显式开启 `use_season_titles: true` 的媒体库）。
fn normalize_existing_season_items(conn: &Connection) -> Result<(), String> {
    let mut updates: Vec<(String, Option<String>, String, String)> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT m.id, m.title, m.original_title, m.sort_title, m.season_number, l.agent_prefs_json
                 FROM media_items m
                 LEFT JOIN libraries l ON l.id = m.library_id
                 WHERE m.item_type = 'Season'
                   AND m.metadata_locked = 0
                   AND instr(m.locked_fields_json, '\"title\"') = 0",
            )
            .map_err(|e| format!("查询存量季条目失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<i32>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(|e| format!("读取存量季条目失败: {e}"))?;
        for row in rows.flatten() {
            let (id, title, original_title, sort_title, season_number, prefs_json) = row;
            let Some(sn) = season_number else { continue };
            let use_season_titles = prefs_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<LibraryAgentPrefs>(s).ok())
                .and_then(|p| p.use_season_titles)
                .unwrap_or(false);
            if use_season_titles {
                continue;
            }
            let target_title = format_season_title(sn);
            let target_sort = format_season_sort_title(sn);
            if title == target_title && sort_title == target_sort {
                continue;
            }
            let next_orig = if original_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
                && !is_generic_season_title(&title)
            {
                Some(title)
            } else {
                original_title
            };
            updates.push((target_title, next_orig, target_sort, id));
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    let now = now_iso();
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启季条目规范化事务失败: {e}"))?;
    {
        let mut up = tx
            .prepare(
                "UPDATE media_items SET title = ?1, original_title = ?2, sort_title = ?3, updated_at = ?4 WHERE id = ?5",
            )
            .map_err(|e| format!("准备季条目更新语句失败: {e}"))?;
        for (title, orig, sort, id) in updates {
            up.execute(params![title, orig, sort, now, id])
                .map_err(|e| format!("规范化季条目失败: {e}"))?;
        }
    }
    tx.commit()
        .map_err(|e| format!("提交季条目规范化事务失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod season_normalize_tests {
    use super::*;

    #[test]
    fn normalizes_existing_seasons_and_orders_specials_last() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("season_norm.db");
        let db = Database::open(&db_path).unwrap();
        let lib_default = db
            .create_library("动漫", "tvshows", &["/anime".to_string()], false)
            .unwrap();
        let lib_custom = db
            .create_library("自定义季名", "tvshows", &["/custom".to_string()], false)
            .unwrap();
        db.update_library_full(
            &lib_custom.id,
            &lib_custom.name,
            &lib_custom.paths,
            false,
            false,
            None,
            true,
            false,
            "auto",
            &LibraryAgentPrefs {
                use_season_titles: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

        let now = now_iso();
        let make_season = |id: &str, lib_id: &str, parent_id: &str, sn: i32, title: &str, locked: bool| MediaItemRecord {
            id: id.to_string(),
            library_id: lib_id.to_string(),
            parent_id: Some(parent_id.to_string()),
            series_id: Some(parent_id.to_string()),
            item_type: "Season".to_string(),
            title: title.to_string(),
            original_title: None,
            sort_title: format!("{sn:04}"),
            year: None,
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: Some(sn),
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
            plex_guid: None,
            metadata_locked: locked,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        };
        let make_series = |id: &str, lib_id: &str, title: &str| MediaItemRecord {
            id: id.to_string(),
            library_id: lib_id.to_string(),
            parent_id: None,
            series_id: None,
            item_type: "Series".to_string(),
            title: title.to_string(),
            original_title: None,
            sort_title: title.to_string(),
            year: Some(2019),
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: None,
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
            plex_guid: None,
            metadata_locked: false,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        };

        db.upsert_media_item(&make_series("ser1", &lib_default.id, "鬼灭之刃")).unwrap();
        db.upsert_media_item(&make_season("s0", &lib_default.id, "ser1", 0, "Specials", false)).unwrap();
        db.upsert_media_item(&make_season("s1", &lib_default.id, "ser1", 1, "立志篇", false)).unwrap();
        db.upsert_media_item(&make_season("s2", &lib_default.id, "ser1", 2, "无限列车篇", false)).unwrap();
        db.upsert_media_item(&make_season("s10", &lib_default.id, "ser1", 10, "终章篇", false)).unwrap();
        db.upsert_media_item(&make_season("s3_locked", &lib_default.id, "ser1", 3, "手动锁定季名", true)).unwrap();

        db.upsert_media_item(&make_series("ser2", &lib_custom.id, "自定义")).unwrap();
        db.upsert_media_item(&make_season("sc1", &lib_custom.id, "ser2", 1, "黎明前", false)).unwrap();
        // 模拟从旧版 (< v8) 数据库升级以触发一次性存量季规范化
        {
            let conn = db.write_lock().unwrap();
            conn.execute("DELETE FROM schema_migrations WHERE version >= 8", [])
                .unwrap();
        }
        drop(db);

        let reopened = Database::open(&db_path).unwrap();
        let (seasons, _) = reopened
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some("ser1".to_string()),
                    item_types: vec!["Season".to_string()],
                    sort_by: Some("IndexNumber".to_string()),
                    limit: 50,
                    ..Default::default()
                },
            )
            .unwrap();
        let titles: Vec<&str> = seasons.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, vec!["第一季", "第二季", "手动锁定季名", "第十季", "特别篇"]);
        assert_eq!(seasons[0].original_title.as_deref(), Some("立志篇"));
        assert_eq!(seasons[1].original_title.as_deref(), Some("无限列车篇"));
        assert_eq!(seasons[3].original_title.as_deref(), Some("终章篇"));
        assert_eq!(seasons[4].original_title, None);
        assert_eq!(seasons[4].sort_title, "9999");

        let custom_s1 = reopened.get_media_item("sc1").unwrap().unwrap();
        assert_eq!(custom_s1.title, "黎明前");
    }
}
