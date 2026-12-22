pub mod migrations;
pub mod models;
pub mod schema;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row};
use uuid::Uuid;

use crate::auth;
pub use models::*;

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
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
            std::fs::create_dir_all(parent).map_err(|e| format!("创建数据库目录失败: {e}"))?;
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

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.ensure_default_admin()?;
        Ok(db)
    }

    pub fn schema_version(&self) -> i32 {
        self.conn
            .lock()
            .map(|c| migrations::current_version(&c))
            .unwrap_or(0)
    }

    pub fn run_optimize(&self) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute_batch("PRAGMA optimize;")
            .map_err(|e| format!("执行 PRAGMA optimize 失败: {e}"))
    }

    pub fn checkpoint(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    fn ensure_default_admin(&self) -> Result<(), String> {
        let count: i64 = {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
                .map_err(|e| e.to_string())?
        };
        if count == 0 {
            self.create_user("admin", "admin123", true)?;
            tracing::info!("已初始化默认管理员账号: admin / admin123（请登录后及时修改）");
        }
        Ok(())
    }

    // ---------- Users & Tokens ----------

    pub fn create_user(
        &self,
        username: &str,
        password: &str,
        is_admin: bool,
    ) -> Result<UserRecord, String> {
        let id = stable_id(&format!("user:{username}"));
        let password_hash = auth::hash_password(password)?;
        let created_at = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO users (id, username, password_hash, is_admin, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, username, password_hash, is_admin as i32, created_at],
        )
        .map_err(|e| format!("创建用户失败: {e}"))?;
        Ok(UserRecord {
            id,
            username: username.to_string(),
            password_hash,
            is_admin,
            created_at,
        })
    }

    pub fn get_user_by_username(&self, username: &str) -> Result<Option<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, username, password_hash, is_admin, created_at FROM users WHERE username = ?1",
            params![username],
            row_to_user,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn get_user_by_id(&self, id: &str) -> Result<Option<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, username, password_hash, is_admin, created_at FROM users WHERE id = ?1",
            params![id],
            row_to_user,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, username, password_hash, is_admin, created_at FROM users ORDER BY created_at")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_user)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn update_user_password(&self, user_id: &str, new_password: &str) -> Result<(), String> {
        let password_hash = auth::hash_password(new_password)?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_user_role(&self, user_id: &str, is_admin: bool) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE users SET is_admin = ?1 WHERE id = ?2",
            params![is_admin as i32, user_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_user(&self, user_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM users WHERE id = ?1", params![user_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_user_library_permissions(&self, user_id: &str) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT library_id FROM user_library_permissions WHERE user_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![user_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn set_user_library_permissions(
        &self,
        user_id: &str,
        library_ids: &[String],
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("开启权限更新事务失败: {e}"))?;
        tx.execute(
            "DELETE FROM user_library_permissions WHERE user_id = ?1",
            params![user_id],
        )
        .map_err(|e| e.to_string())?;
        for lib_id in library_ids {
            tx.execute(
                "INSERT OR IGNORE INTO user_library_permissions (user_id, library_id) VALUES (?1, ?2)",
                params![user_id, lib_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn create_token(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
        client_name: Option<&str>,
    ) -> Result<String, String> {
        self.create_token_with_protocol(user_id, device_id, device_name, client_name, "jellyfin")
    }

    pub fn create_token_with_protocol(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
        client_name: Option<&str>,
        protocol: &str,
    ) -> Result<String, String> {
        let token = auth::generate_token();
        let token_id = Uuid::new_v4().simple().to_string()[..16].to_string();
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO access_tokens (token, token_id, user_id, device_id, device_name, client_name, protocol, last_used_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![token, token_id, user_id, device_id, device_name, client_name, protocol, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub fn list_user_tokens(&self, user_id: &str) -> Result<Vec<TokenRecord>, String> {
        self.list_all_tokens(Some(user_id))
    }

    pub fn list_all_tokens(&self, user_id_filter: Option<&str>) -> Result<Vec<TokenRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let map_row = |r: &Row| -> rusqlite::Result<TokenRecord> {
            let tok: String = r.get(1)?;
            let preview = if tok.len() > 8 {
                format!("{}...{}", &tok[..4], &tok[tok.len() - 4..])
            } else {
                "****".to_string()
            };
            Ok(TokenRecord {
                token_id: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                token_preview: preview,
                user_id: r.get(2)?,
                username: r.get(3)?,
                device_id: r.get(4)?,
                device_name: r.get(5)?,
                client_name: r.get(6)?,
                protocol: r.get(7)?,
                last_used_at: r.get(8)?,
                created_at: r.get(9)?,
            })
        };
        if let Some(uid) = user_id_filter {
            let mut stmt = conn
                .prepare(
                    "SELECT t.token_id, t.token, t.user_id, u.username, t.device_id, t.device_name,
                            t.client_name, COALESCE(t.protocol, 'jellyfin'), t.last_used_at, t.created_at
                     FROM access_tokens t
                     LEFT JOIN users u ON u.id = t.user_id
                     WHERE t.user_id = ?1
                     ORDER BY t.last_used_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![uid], map_row)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT t.token_id, t.token, t.user_id, u.username, t.device_id, t.device_name,
                            t.client_name, COALESCE(t.protocol, 'jellyfin'), t.last_used_at, t.created_at
                     FROM access_tokens t
                     LEFT JOIN users u ON u.id = t.user_id
                     ORDER BY t.last_used_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], map_row).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        }
    }

    pub fn revoke_token_by_id(
        &self,
        token_id: &str,
        owner_filter: Option<&str>,
    ) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = if let Some(uid) = owner_filter {
            conn.execute(
                "DELETE FROM access_tokens WHERE token_id = ?1 AND user_id = ?2",
                params![token_id, uid],
            )
            .map_err(|e| e.to_string())?
        } else {
            conn.execute(
                "DELETE FROM access_tokens WHERE token_id = ?1",
                params![token_id],
            )
            .map_err(|e| e.to_string())?
        };
        Ok(changed > 0)
    }

    pub fn revoke_token(&self, token: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM access_tokens WHERE token = ?1", params![token])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_user_by_token(&self, token: &str) -> Result<Option<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let user = conn
            .query_row(
                "SELECT u.id, u.username, u.password_hash, u.is_admin, u.created_at
                 FROM access_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token = ?1",
                params![token],
                row_to_user,
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if user.is_some() {
            let _ = conn.execute(
                "UPDATE access_tokens SET last_used_at = ?1 WHERE token = ?2",
                params![now_iso(), token],
            );
        }
        Ok(user)
    }

    // ---------- Libraries ----------

    pub fn create_library(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
    ) -> Result<LibraryRecord, String> {
        self.create_library_ext(name, collection_type, paths, prefer_nfo, false, None, true, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_library_ext(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
    ) -> Result<LibraryRecord, String> {
        let default_agent = if collection_type.eq_ignore_ascii_case("other")
            || collection_type.eq_ignore_ascii_case("homevideos")
        {
            "tv.plex.agents.none"
        } else {
            "auto"
        };
        self.create_library_full(
            name,
            collection_type,
            paths,
            prefer_nfo,
            enable_watch,
            language,
            auto_collections,
            hidden_from_home,
            default_agent,
            &LibraryAgentPrefs::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_library_full(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
        agent: &str,
        agent_prefs: &LibraryAgentPrefs,
    ) -> Result<LibraryRecord, String> {
        let ctype = if collection_type.eq_ignore_ascii_case("tvshows")
            || collection_type.eq_ignore_ascii_case("series")
            || collection_type.eq_ignore_ascii_case("show")
        {
            "tvshows".to_string()
        } else if collection_type.eq_ignore_ascii_case("other")
            || collection_type.eq_ignore_ascii_case("homevideos")
        {
            "other".to_string()
        } else {
            "movies".to_string()
        };
        let id = Uuid::new_v4().simple().to_string();
        let created_at = now_iso();
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let lang = language.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let clean_agent = {
            let trimmed = agent.trim();
            if trimmed.is_empty() {
                if ctype == "other" {
                    "tv.plex.agents.none".to_string()
                } else {
                    "auto".to_string()
                }
            } else {
                trimmed.to_string()
            }
        };
        let agent_prefs_json =
            serde_json::to_string(agent_prefs).unwrap_or_else(|_| "{}".to_string());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO libraries (id, name, collection_type, paths_json, prefer_nfo, enable_watch, language, auto_collections, hidden_from_home, agent, agent_prefs_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                name,
                ctype,
                paths_json,
                prefer_nfo as i32,
                enable_watch as i32,
                lang,
                auto_collections as i32,
                hidden_from_home as i32,
                clean_agent,
                agent_prefs_json,
                created_at
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(LibraryRecord {
            id,
            name: name.to_string(),
            collection_type: ctype,
            paths: paths.to_vec(),
            prefer_nfo,
            enable_watch,
            language: lang,
            auto_collections,
            hidden_from_home,
            agent: clean_agent,
            agent_prefs: agent_prefs.clone(),
            created_at,
        })
    }

    pub fn list_libraries(&self) -> Result<Vec<LibraryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch,
                        language, COALESCE(auto_collections, 1), COALESCE(hidden_from_home, 0),
                        COALESCE(agent, 'auto'), COALESCE(agent_prefs_json, '{}'), created_at
                 FROM libraries ORDER BY created_at",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_library)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_library(&self, id: &str) -> Result<Option<LibraryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch,
                    language, COALESCE(auto_collections, 1), COALESCE(hidden_from_home, 0),
                    COALESCE(agent, 'auto'), COALESCE(agent_prefs_json, '{}'), created_at
             FROM libraries WHERE id = ?1",
            params![id],
            row_to_library,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn update_library(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
    ) -> Result<Option<LibraryRecord>, String> {
        let existing = self.get_library(id)?;
        let Some(lib) = existing else {
            return Ok(None);
        };
        self.update_library_ext(
            id,
            name,
            paths,
            prefer_nfo,
            enable_watch,
            lib.language.as_deref(),
            lib.auto_collections,
            lib.hidden_from_home,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_library_ext(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
    ) -> Result<Option<LibraryRecord>, String> {
        let existing = self.get_library(id)?;
        let Some(lib) = existing else {
            return Ok(None);
        };
        self.update_library_full(
            id,
            name,
            paths,
            prefer_nfo,
            enable_watch,
            language,
            auto_collections,
            hidden_from_home,
            &lib.agent,
            &lib.agent_prefs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_library_full(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
        agent: &str,
        agent_prefs: &LibraryAgentPrefs,
    ) -> Result<Option<LibraryRecord>, String> {
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let lang = language.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let clean_agent = {
            let t = agent.trim();
            if t.is_empty() { "auto".to_string() } else { t.to_string() }
        };
        let agent_prefs_json =
            serde_json::to_string(agent_prefs).unwrap_or_else(|_| "{}".to_string());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE libraries SET name = ?1, paths_json = ?2, prefer_nfo = ?3, enable_watch = ?4,
                        language = ?5, auto_collections = ?6, hidden_from_home = ?7,
                        agent = ?8, agent_prefs_json = ?9
                 WHERE id = ?10",
                params![
                    name,
                    paths_json,
                    prefer_nfo as i32,
                    enable_watch as i32,
                    lang,
                    auto_collections as i32,
                    hidden_from_home as i32,
                    clean_agent,
                    agent_prefs_json,
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_library(id)
    }

    pub fn delete_library(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM libraries WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------- Media Items ----------

    pub fn upsert_media_item(&self, item: &MediaItemRecord) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let genres_json = serde_json::to_string(&item.genres).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&item.people).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&item.studios).unwrap_or_else(|_| "[]".into());
        let image_paths_json =
            serde_json::to_string(&item.image_paths).unwrap_or_else(|_| "{}".into());
        let locked_fields_json =
            serde_json::to_string(&item.locked_fields).unwrap_or_else(|_| "[]".into());
        let labels_json = serde_json::to_string(&item.labels).unwrap_or_else(|_| "[]".into());
        let item_prefs_json =
            serde_json::to_string(&item.item_prefs).unwrap_or_else(|_| "{}".into());

        conn.execute(
            "INSERT INTO media_items (
                id, library_id, parent_id, series_id, item_type, title, original_title, sort_title,
                year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number,
                tmdb_id, imdb_id, plex_guid, metadata_locked, genres_json, people_json, studios_json,
                image_paths_json, trashed_at, tagline, content_rating,
                locked_fields_json, labels_json, item_prefs_json, date_added, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20, ?21, ?22,
                ?23, ?24, ?25, ?26,
                ?27, ?28, ?29, ?30, ?31
             )
             ON CONFLICT(id) DO UPDATE SET
                parent_id = excluded.parent_id,
                series_id = excluded.series_id,
                title = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"title\"') > 0 THEN media_items.title ELSE excluded.title END,
                original_title = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"original_title\"') > 0 THEN media_items.original_title ELSE excluded.original_title END,
                sort_title = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"sort_title\"') > 0 THEN media_items.sort_title ELSE excluded.sort_title END,
                year = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"year\"') > 0 THEN media_items.year ELSE excluded.year END,
                overview = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"overview\"') > 0 THEN media_items.overview ELSE COALESCE(excluded.overview, media_items.overview) END,
                premiere_date = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"premiere_date\"') > 0 THEN media_items.premiere_date ELSE COALESCE(excluded.premiere_date, media_items.premiere_date) END,
                runtime_ticks = COALESCE(excluded.runtime_ticks, media_items.runtime_ticks),
                rating = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"rating\"') > 0 THEN media_items.rating ELSE COALESCE(excluded.rating, media_items.rating) END,
                season_number = COALESCE(excluded.season_number, media_items.season_number),
                episode_number = COALESCE(excluded.episode_number, media_items.episode_number),
                tmdb_id = CASE WHEN media_items.metadata_locked = 1 THEN media_items.tmdb_id ELSE COALESCE(excluded.tmdb_id, media_items.tmdb_id) END,
                imdb_id = CASE WHEN media_items.metadata_locked = 1 THEN media_items.imdb_id ELSE COALESCE(excluded.imdb_id, media_items.imdb_id) END,
                plex_guid = CASE WHEN media_items.metadata_locked = 1 THEN media_items.plex_guid ELSE COALESCE(excluded.plex_guid, media_items.plex_guid) END,
                genres_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"genres\"') > 0 THEN media_items.genres_json ELSE excluded.genres_json END,
                people_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"people\"') > 0 THEN media_items.people_json ELSE excluded.people_json END,
                studios_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"studios\"') > 0 THEN media_items.studios_json ELSE excluded.studios_json END,
                image_paths_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"poster\"') > 0 OR instr(media_items.locked_fields_json, '\"backdrop\"') > 0 THEN media_items.image_paths_json ELSE excluded.image_paths_json END,
                tagline = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"tagline\"') > 0 THEN media_items.tagline ELSE COALESCE(excluded.tagline, media_items.tagline) END,
                content_rating = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"content_rating\"') > 0 THEN media_items.content_rating ELSE COALESCE(excluded.content_rating, media_items.content_rating) END,
                trashed_at = NULL,
                updated_at = excluded.updated_at",
            params![
                item.id,
                item.library_id,
                item.parent_id,
                item.series_id,
                item.item_type,
                item.title,
                item.original_title,
                item.sort_title,
                item.year,
                item.overview,
                item.premiere_date,
                item.runtime_ticks,
                item.rating,
                item.season_number,
                item.episode_number,
                item.tmdb_id,
                item.imdb_id,
                item.plex_guid,
                item.metadata_locked as i32,
                genres_json,
                people_json,
                studios_json,
                image_paths_json,
                item.trashed_at,
                item.tagline,
                item.content_rating,
                locked_fields_json,
                labels_json,
                item_prefs_json,
                item.date_added,
                item.updated_at,
            ],
        )
        .map_err(|e| format!("写入 media_items 失败: {e}"))?;
        Ok(())
    }

    pub fn force_update_metadata(&self, item: &MediaItemRecord) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let genres_json = serde_json::to_string(&item.genres).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&item.people).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&item.studios).unwrap_or_else(|_| "[]".into());
        let image_paths_json =
            serde_json::to_string(&item.image_paths).unwrap_or_else(|_| "{}".into());

        conn.execute(
            "UPDATE media_items SET
                title = ?1, original_title = ?2, sort_title = ?3, year = ?4, overview = ?5,
                premiere_date = ?6, runtime_ticks = COALESCE(?7, runtime_ticks), rating = ?8,
                tmdb_id = ?9, imdb_id = ?10, plex_guid = ?11, tagline = ?12, content_rating = ?13,
                metadata_locked = 1,
                genres_json = ?14, people_json = ?15, studios_json = ?16,
                image_paths_json = ?17, updated_at = ?18
             WHERE id = ?19",
            params![
                item.title,
                item.original_title,
                item.sort_title,
                item.year,
                item.overview,
                item.premiere_date,
                item.runtime_ticks,
                item.rating,
                item.tmdb_id,
                item.imdb_id,
                item.plex_guid,
                item.tagline,
                item.content_rating,
                genres_json,
                people_json,
                studios_json,
                image_paths_json,
                now_iso(),
                item.id,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_media_item(&self, id: &str) -> Result<Option<MediaItemRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            &format!("SELECT {MEDIA_ITEM_COLS} FROM media_items WHERE id = ?1"),
            params![id],
            row_to_media_item,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn query_items(
        &self,
        user_id: &str,
        q: &ItemQuery,
    ) -> Result<(Vec<MediaItemRecord>, i64), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut where_clauses: Vec<String> = vec!["m.trashed_at IS NULL".to_string()];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(allowed) = &q.allowed_library_ids {
            if allowed.is_empty() {
                return Ok((Vec::new(), 0));
            }
            let ph = std::iter::repeat("?").take(allowed.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!("m.library_id IN ({ph})"));
            for id in allowed {
                args.push(id.clone().into());
            }
        }
        if let Some(lib_id) = &q.library_id {
            where_clauses.push("m.library_id = ?".to_string());
            args.push(lib_id.clone().into());
        }
        if let Some(parent_id) = &q.parent_id {
            if q.recursive {
                where_clauses.push("(m.parent_id = ? OR m.series_id = ? OR m.library_id = ?)".to_string());
                args.push(parent_id.clone().into());
                args.push(parent_id.clone().into());
                args.push(parent_id.clone().into());
            } else {
                where_clauses.push("(m.parent_id = ? OR (m.library_id = ? AND m.parent_id IS NULL))".to_string());
                args.push(parent_id.clone().into());
                args.push(parent_id.clone().into());
            }
        }
        if let Some(series_id) = &q.series_id {
            where_clauses.push("m.series_id = ?".to_string());
            args.push(series_id.clone().into());
        }
        if !q.item_types.is_empty() {
            let ph = std::iter::repeat("?").take(q.item_types.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!("m.item_type IN ({ph})"));
            for t in &q.item_types {
                args.push(t.clone().into());
            }
        }
        if !q.ids.is_empty() {
            let ph = std::iter::repeat("?").take(q.ids.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!("m.id IN ({ph})"));
            for id in &q.ids {
                args.push(id.clone().into());
            }
        }
        if let Some(term) = &q.search_term {
            let like = format!("%{}%", term.trim());
            where_clauses.push("(m.title LIKE ? OR COALESCE(m.original_title,'') LIKE ?)".to_string());
            args.push(like.clone().into());
            args.push(like.into());
        }
        let person_filter = q
            .person
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref person) = person_filter {
            where_clauses.push("m.people_json LIKE ?".to_string());
            args.push(format!("%{person}%").into());
        }
        if q.only_played {
            where_clauses.push("COALESCE(u.played, 0) = 1".to_string());
        }
        if q.only_unplayed {
            where_clauses.push("COALESCE(u.played, 0) = 0".to_string());
        }
        if q.only_favorite {
            where_clauses.push("COALESCE(u.is_favorite, 0) = 1".to_string());
        }

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };

        let mut count_args = vec![rusqlite::types::Value::from(user_id.to_string())];
        count_args.extend(args.clone());
        let count_sql = format!(
            "SELECT COUNT(*) FROM media_items m
             LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
             {where_sql}"
        );
        let total: i64 = conn
            .query_row(&count_sql, rusqlite::params_from_iter(count_args), |r| r.get(0))
            .map_err(|e| e.to_string())?;

        let order_col = match q.sort_by.as_deref() {
            Some("DateCreated") | Some("DateAdded") => "m.date_added",
            Some("PremiereDate") | Some("ProductionYear") => "COALESCE(m.premiere_date, CAST(m.year AS TEXT))",
            Some("CommunityRating") => "COALESCE(m.rating, 0)",
            Some("IndexNumber") => "COALESCE(m.season_number, 0), COALESCE(m.episode_number, 0)",
            _ => "m.sort_title",
        };
        let dir = if q.sort_desc { "DESC" } else { "ASC" };
        let limit = if q.limit == 0 { 100 } else { q.limit.min(500) };

        if let Some(ref target_person) = person_filter {
            // 有演职员精确筛选时，先通过 LIKE 预筛，再在内存按精确人名过滤并完成分页与 total 校正
            let mut list_args = vec![rusqlite::types::Value::from(user_id.to_string())];
            list_args.extend(args);
            let sql = format!(
                "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
                 LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                 {where_sql}
                 ORDER BY {order_col} {dir}, m.title ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(list_args), row_to_media_item)
                .map_err(|e| e.to_string())?;
            let target_lower = target_person.to_lowercase();
            let filtered: Vec<MediaItemRecord> = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|item| {
                    item.people
                        .iter()
                        .any(|pe| pe.name.trim().to_lowercase() == target_lower)
                })
                .collect();
            let exact_total = filtered.len() as i64;
            let paged = filtered
                .into_iter()
                .skip(q.start_index)
                .take(limit)
                .collect();
            return Ok((paged, exact_total));
        }

        let mut list_args = vec![rusqlite::types::Value::from(user_id.to_string())];
        list_args.extend(args);
        list_args.push((limit as i64).into());
        list_args.push((q.start_index as i64).into());

        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
             LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
             {where_sql}
             ORDER BY {order_col} {dir}, m.title ASC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(list_args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        let items = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        Ok((items, total))
    }

    pub fn get_latest_items(
        &self,
        parent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        self.get_latest_items_for_libs(parent_id, None, limit)
    }

    pub fn get_latest_items_for_libs(
        &self,
        parent_id: Option<&str>,
        allowed_libs: Option<&[String]>,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let limit = limit.clamp(1, 100) as i64;
        let mut clauses = vec![
            "item_type IN ('Movie', 'Series')".to_string(),
            "trashed_at IS NULL".to_string(),
        ];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(pid) = parent_id {
            clauses.push("library_id = ?".to_string());
            args.push(pid.to_string().into());
        }
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            clauses.push(format!("library_id IN ({ph})"));
            for id in libs {
                args.push(id.clone().into());
            }
        }
        args.push(limit.into());
        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS} FROM media_items
             WHERE {}
             ORDER BY date_added DESC LIMIT ?",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_resume_items(
        &self,
        user_id: &str,
        limit: usize,
    ) -> Result<(Vec<MediaItemRecord>, i64), String> {
        self.get_resume_items_for_libs(user_id, None, limit)
    }

    pub fn get_resume_items_for_libs(
        &self,
        user_id: &str,
        allowed_libs: Option<&[String]>,
        limit: usize,
    ) -> Result<(Vec<MediaItemRecord>, i64), String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok((Vec::new(), 0));
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let limit = limit.clamp(1, 100) as i64;
        let mut lib_clause = String::new();
        let mut args: Vec<rusqlite::types::Value> = vec![user_id.to_string().into()];
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            lib_clause = format!("AND m.library_id IN ({ph})");
            for id in libs {
                args.push(id.clone().into());
            }
        }
        args.push(limit.into());
        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
             JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
             WHERE m.item_type IN ('Movie', 'Episode')
               AND m.trashed_at IS NULL
               AND u.played = 0 AND u.position_ticks > 0
               {lib_clause}
             ORDER BY COALESCE(u.last_played_at, u.updated_at) DESC
             LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        let items = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        let total = items.len() as i64;
        Ok((items, total))
    }

    pub fn get_next_up_items(
        &self,
        user_id: &str,
        series_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        self.get_next_up_items_for_libs(user_id, series_id, None, limit)
    }

    pub fn get_next_up_items_for_libs(
        &self,
        user_id: &str,
        series_id: Option<&str>,
        allowed_libs: Option<&[String]>,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let limit = limit.clamp(1, 50);

        let target_series: Vec<String> = if let Some(sid) = series_id {
            vec![sid.to_string()]
        } else {
            let mut lib_clause = String::new();
            let mut args: Vec<rusqlite::types::Value> = vec![user_id.to_string().into()];
            if let Some(libs) = allowed_libs {
                let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
                lib_clause = format!("AND m.library_id IN ({ph})");
                for id in libs {
                    args.push(id.clone().into());
                }
            }
            let sql = format!(
                "SELECT m.series_id, MAX(COALESCE(u.last_played_at, u.updated_at)) AS last_t
                 FROM user_item_data u
                 JOIN media_items m ON m.id = u.item_id
                 WHERE u.user_id = ? AND m.item_type = 'Episode' AND m.series_id IS NOT NULL
                   AND (u.played = 1 OR u.position_ticks > 0)
                   {lib_clause}
                 GROUP BY m.series_id
                 ORDER BY last_t DESC
                 LIMIT 30"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };

        let mut results = Vec::new();
        for sid in target_series {
            if results.len() >= limit {
                break;
            }
            let next: Option<MediaItemRecord> = conn
                .query_row(
                    &format!(
                        "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
                         LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?1
                         WHERE m.series_id = ?2 AND m.item_type = 'Episode'
                           AND m.trashed_at IS NULL
                           AND COALESCE(u.played, 0) = 0
                         ORDER BY COALESCE(m.season_number, 0) ASC, COALESCE(m.episode_number, 0) ASC
                         LIMIT 1"
                    ),
                    params![user_id, sid],
                    row_to_media_item,
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some(ep) = next {
                if let Some(libs) = allowed_libs {
                    if !libs.iter().any(|l| l == &ep.library_id) {
                        continue;
                    }
                }
                results.push(ep);
            }
        }
        Ok(results)
    }

    pub fn list_genres(&self) -> Result<Vec<String>, String> {
        self.list_genres_for_libs(None)
    }

    pub fn list_genres_for_libs(&self, allowed_libs: Option<&[String]>) -> Result<Vec<String>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let (sql, args): (String, Vec<rusqlite::types::Value>) = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            (
                format!("SELECT genres_json FROM media_items WHERE item_type IN ('Movie', 'Series') AND trashed_at IS NULL AND library_id IN ({ph})"),
                libs.iter().map(|id| id.clone().into()).collect(),
            )
        } else {
            (
                "SELECT genres_json FROM media_items WHERE item_type IN ('Movie', 'Series') AND trashed_at IS NULL".to_string(),
                Vec::new(),
            )
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut set = std::collections::BTreeSet::new();
        for row in rows {
            if let Ok(json) = row {
                if let Ok(gs) = serde_json::from_str::<Vec<String>>(&json) {
                    for g in gs {
                        let t = g.trim();
                        if !t.is_empty() {
                            set.insert(t.to_string());
                        }
                    }
                }
            }
        }
        Ok(set.into_iter().collect())
    }

    pub fn get_counts(&self) -> Result<LibraryCounts, String> {
        self.get_counts_for_libs(None)
    }

    pub fn get_counts_for_libs(&self, allowed_libs: Option<&[String]>) -> Result<LibraryCounts, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(LibraryCounts::default());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let count_type = |item_type: &str| -> i64 {
            if let Some(libs) = allowed_libs {
                let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
                let sql = format!(
                    "SELECT COUNT(*) FROM media_items WHERE item_type = ? AND trashed_at IS NULL AND library_id IN ({ph})"
                );
                let mut args: Vec<rusqlite::types::Value> = vec![item_type.to_string().into()];
                for id in libs {
                    args.push(id.clone().into());
                }
                conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))
                    .unwrap_or(0)
            } else {
                conn.query_row(
                    "SELECT COUNT(*) FROM media_items WHERE item_type = ?1 AND trashed_at IS NULL",
                    params![item_type],
                    |r| r.get(0),
                )
                .unwrap_or(0)
            }
        };
        let libraries = if let Some(libs) = allowed_libs {
            libs.len() as i64
        } else {
            conn.query_row("SELECT COUNT(*) FROM libraries", [], |r| r.get(0))
                .unwrap_or(0)
        };
        Ok(LibraryCounts {
            movies: count_type("Movie"),
            series: count_type("Series"),
            episodes: count_type("Episode"),
            libraries,
        })
    }

    // ---------- Media Files / Streams / Subtitles ----------

    pub fn get_media_file_by_path(&self, path: &str) -> Result<Option<MediaFileRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            &format!("SELECT {MEDIA_FILE_COLS} FROM media_files WHERE path = ?1"),
            params![path],
            row_to_media_file,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn upsert_media_file(&self, f: &MediaFileRecord) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO media_files (
                id, item_id, path, size, mtime_ms, container, version_label, fingerprint,
                probe_status, duration_ms, bitrate, video_codec, audio_codec, width, height,
                chapters_json, probed_at, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(path) DO UPDATE SET
                item_id = excluded.item_id,
                size = excluded.size,
                mtime_ms = excluded.mtime_ms,
                container = excluded.container,
                version_label = excluded.version_label,
                fingerprint = excluded.fingerprint,
                probe_status = excluded.probe_status,
                duration_ms = COALESCE(excluded.duration_ms, media_files.duration_ms),
                bitrate = COALESCE(excluded.bitrate, media_files.bitrate),
                video_codec = COALESCE(excluded.video_codec, media_files.video_codec),
                audio_codec = COALESCE(excluded.audio_codec, media_files.audio_codec),
                width = COALESCE(excluded.width, media_files.width),
                height = COALESCE(excluded.height, media_files.height),
                chapters_json = excluded.chapters_json,
                probed_at = COALESCE(excluded.probed_at, media_files.probed_at),
                last_seen_at = excluded.last_seen_at",
            params![
                f.id,
                f.item_id,
                f.path,
                f.size,
                f.mtime_ms,
                f.container,
                f.version_label,
                f.fingerprint,
                f.probe_status,
                f.duration_ms,
                f.bitrate,
                f.video_codec,
                f.audio_codec,
                f.width,
                f.height,
                f.chapters_json,
                f.probed_at,
                f.last_seen_at
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn touch_media_file_seen(&self, path: &str, seen_at: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_files SET last_seen_at = ?1 WHERE path = ?2",
            params![seen_at, path],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_media_files_for_item(&self, item_id: &str) -> Result<Vec<MediaFileRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_FILE_COLS} FROM media_files WHERE item_id = ?1 ORDER BY size DESC"
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![item_id], row_to_media_file)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_media_file_by_id(&self, id: &str) -> Result<Option<MediaFileRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            &format!("SELECT {MEDIA_FILE_COLS} FROM media_files WHERE id = ?1"),
            params![id],
            row_to_media_file,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn update_item_runtime_ticks(&self, item_id: &str, runtime_ticks: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_items SET runtime_ticks = ?1, updated_at = ?2 WHERE id = ?3",
            params![runtime_ticks, now_iso(), item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn replace_streams_and_subs(
        &self,
        file_id: &str,
        streams: &[MediaStreamRecord],
        subs: &[ExternalSubtitleRecord],
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM media_streams WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM external_subtitles WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        for s in streams {
            conn.execute(
                "INSERT INTO media_streams (
                    file_id, stream_index, stream_type, codec, language, title,
                    width, height, bit_depth, video_range, channels,
                    is_default, is_forced, is_external,
                    profile, color_transfer, color_primaries, channel_layout, codec_long_name
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    file_id,
                    s.stream_index,
                    s.stream_type,
                    s.codec,
                    s.language,
                    s.title,
                    s.width,
                    s.height,
                    s.bit_depth,
                    s.video_range,
                    s.channels,
                    s.is_default as i32,
                    s.is_forced as i32,
                    s.is_external as i32,
                    s.profile,
                    s.color_transfer,
                    s.color_primaries,
                    s.channel_layout,
                    s.codec_long_name,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        for sub in subs {
            conn.execute(
                "INSERT INTO external_subtitles (
                    file_id, sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    file_id,
                    sub.sub_index,
                    sub.path,
                    sub.format,
                    sub.language,
                    sub.title,
                    sub.is_forced as i32,
                    sub.is_default as i32,
                    sub.size,
                    sub.mtime_ms,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn list_streams_for_file(&self, file_id: &str) -> Result<Vec<MediaStreamRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT stream_index, stream_type, codec, language, title, width, height, bit_depth,
                        video_range, channels, is_default, is_forced, is_external,
                        profile, color_transfer, color_primaries, channel_layout, codec_long_name
                 FROM media_streams WHERE file_id = ?1 ORDER BY stream_index",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![file_id], |r| {
                Ok(MediaStreamRecord {
                    stream_index: r.get(0)?,
                    stream_type: r.get(1)?,
                    codec: r.get(2)?,
                    language: r.get(3)?,
                    title: r.get(4)?,
                    width: r.get(5)?,
                    height: r.get(6)?,
                    bit_depth: r.get(7)?,
                    video_range: r.get(8)?,
                    channels: r.get(9)?,
                    is_default: r.get::<_, i32>(10)? != 0,
                    is_forced: r.get::<_, i32>(11)? != 0,
                    is_external: r.get::<_, i32>(12)? != 0,
                    profile: r.get(13)?,
                    color_transfer: r.get(14)?,
                    color_primaries: r.get(15)?,
                    channel_layout: r.get(16)?,
                    codec_long_name: r.get(17)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn list_subtitles_for_file(
        &self,
        file_id: &str,
    ) -> Result<Vec<ExternalSubtitleRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
                 FROM external_subtitles WHERE file_id = ?1 ORDER BY sub_index",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![file_id], |r| {
                Ok(ExternalSubtitleRecord {
                    sub_index: r.get(0)?,
                    path: r.get(1)?,
                    format: r.get(2)?,
                    language: r.get(3)?,
                    title: r.get(4)?,
                    is_forced: r.get::<_, i32>(5)? != 0,
                    is_default: r.get::<_, i32>(6)? != 0,
                    size: r.get(7)?,
                    mtime_ms: r.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_subtitle(
        &self,
        file_id: &str,
        sub_index: i32,
    ) -> Result<Option<ExternalSubtitleRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
             FROM external_subtitles WHERE file_id = ?1 AND sub_index = ?2",
            params![file_id, sub_index],
            |r| {
                Ok(ExternalSubtitleRecord {
                    sub_index: r.get(0)?,
                    path: r.get(1)?,
                    format: r.get(2)?,
                    language: r.get(3)?,
                    title: r.get(4)?,
                    is_forced: r.get::<_, i32>(5)? != 0,
                    is_default: r.get::<_, i32>(6)? != 0,
                    size: r.get(7)?,
                    mtime_ms: r.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn prune_stale_files(&self, library_id: &str, scan_started_at: &str) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let deleted = conn
            .execute(
                "DELETE FROM media_files
                 WHERE last_seen_at < ?1
                   AND item_id IN (SELECT id FROM media_items WHERE library_id = ?2)",
                params![scan_started_at, library_id],
            )
            .map_err(|e| e.to_string())?;
        // 清理已没有任何文件的 Movie / Episode
        conn.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type IN ('Movie', 'Episode')
               AND id NOT IN (SELECT DISTINCT item_id FROM media_files)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        // 清理空 Season / Series
        conn.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type = 'Season'
               AND id NOT IN (SELECT DISTINCT parent_id FROM media_items WHERE item_type = 'Episode' AND parent_id IS NOT NULL)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type = 'Series'
               AND id NOT IN (SELECT DISTINCT series_id FROM media_items WHERE item_type = 'Episode' AND series_id IS NOT NULL)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        // 清理空自动合集
        conn.execute(
            "DELETE FROM collections WHERE is_manual = 0
               AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
            [],
        )
        .map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    pub fn mark_stale_files_trashed(
        &self,
        library_id: &str,
        scan_started_at: &str,
    ) -> Result<usize, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        // 若某个条目所有文件都未在本次扫描出现，则标记 trashed_at；存在任意可见文件的则保持在线
        let marked = conn
            .execute(
                "UPDATE media_items SET trashed_at = ?1, updated_at = ?1
                 WHERE library_id = ?2 AND item_type IN ('Movie', 'Episode')
                   AND trashed_at IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM media_files f
                       WHERE f.item_id = media_items.id AND f.last_seen_at >= ?3
                   )",
                params![now, library_id, scan_started_at],
            )
            .map_err(|e| e.to_string())?;
        // 恢复已重新出现的条目
        conn.execute(
            "UPDATE media_items SET trashed_at = NULL, updated_at = ?1
             WHERE library_id = ?2 AND item_type IN ('Movie', 'Episode')
               AND trashed_at IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM media_files f
                   WHERE f.item_id = media_items.id AND f.last_seen_at >= ?3
               )",
            params![now, library_id, scan_started_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(marked)
    }

    pub fn count_trashed_items(&self, library_id: Option<&str>) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let count: i64 = if let Some(lid) = library_id {
            conn.query_row(
                "SELECT COUNT(*) FROM media_items WHERE library_id = ?1 AND trashed_at IS NOT NULL",
                params![lid],
                |r| r.get(0),
            )
            .unwrap_or(0)
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM media_items WHERE trashed_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
        };
        Ok(count)
    }

    pub fn empty_trash(&self, library_id: Option<&str>) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let removed = if let Some(lid) = library_id {
            let n = conn
                .execute(
                    "DELETE FROM media_items WHERE library_id = ?1 AND trashed_at IS NOT NULL",
                    params![lid],
                )
                .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type IN ('Movie', 'Episode')
                   AND id NOT IN (SELECT DISTINCT item_id FROM media_files)",
                params![lid],
            )
            .map_err(|e| e.to_string())?;
            n
        } else {
            let n = conn
                .execute(
                    "DELETE FROM media_items WHERE trashed_at IS NOT NULL",
                    [],
                )
                .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM media_items
                 WHERE item_type IN ('Movie', 'Episode')
                   AND id NOT IN (SELECT DISTINCT item_id FROM media_files)",
                [],
            )
            .map_err(|e| e.to_string())?;
            n
        };
        conn.execute(
            "DELETE FROM media_items
             WHERE item_type = 'Season'
               AND id NOT IN (SELECT DISTINCT parent_id FROM media_items WHERE item_type = 'Episode' AND parent_id IS NOT NULL)",
            [],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM media_items
             WHERE item_type = 'Series'
               AND id NOT IN (SELECT DISTINCT series_id FROM media_items WHERE item_type = 'Episode' AND series_id IS NOT NULL)",
            [],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM collections WHERE is_manual = 0
               AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
            [],
        )
        .map_err(|e| e.to_string())?;
        Ok(removed)
    }

    pub fn edit_media_item(
        &self,
        item_id: &str,
        patch: &MediaEditPatch,
    ) -> Result<Option<MediaItemRecord>, String> {
        let Some(mut item) = self.get_media_item(item_id)? else {
            return Ok(None);
        };
        if let Some(ref t) = patch.title {
            if !t.trim().is_empty() {
                item.title = t.trim().to_string();
            }
        }
        if patch.original_title.is_some() {
            item.original_title = patch.original_title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        }
        if let Some(ref st) = patch.sort_title {
            if !st.trim().is_empty() {
                item.sort_title = st.trim().to_string();
            }
        }
        if patch.year.is_some() {
            item.year = patch.year;
        }
        if patch.premiere_date.is_some() {
            item.premiere_date = patch.premiere_date.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        }
        if patch.tagline.is_some() {
            item.tagline = patch.tagline.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        }
        if patch.content_rating.is_some() {
            item.content_rating = patch.content_rating.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        }
        if patch.rating.is_some() {
            item.rating = patch.rating;
        }
        if patch.overview.is_some() {
            item.overview = patch.overview.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        }
        if let Some(ref gs) = patch.genres {
            item.genres = gs.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
        if let Some(ref ss) = patch.studios {
            item.studios = ss.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
        if let Some(ref ps) = patch.people {
            item.people = ps
                .iter()
                .filter(|p| !p.name.trim().is_empty())
                .map(|p| PersonEntry {
                    name: p.name.trim().to_string(),
                    role: p.role.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                    person_type: if p.person_type.trim().is_empty() {
                        "Actor".to_string()
                    } else {
                        p.person_type.trim().to_string()
                    },
                    thumb: p.thumb.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                })
                .collect();
        }
        if let Some(ref ls) = patch.labels {
            item.labels = ls.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
        if let Some(ref lf) = patch.locked_fields {
            let mut uniq: Vec<String> = Vec::new();
            for f in lf {
                let k = f.trim().to_string();
                if !k.is_empty() && !uniq.contains(&k) {
                    uniq.push(k);
                }
            }
            item.locked_fields = uniq;
        }
        if let Some(ref prefs) = patch.item_prefs {
            if prefs.is_object() {
                item.item_prefs = prefs.clone();
            }
        }
        if let Some(locked) = patch.metadata_locked {
            item.metadata_locked = locked;
        } else if patch.locked_fields.is_some() && !item.locked_fields.is_empty() {
            item.metadata_locked = true;
        }
        let genres_json = serde_json::to_string(&item.genres).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&item.studios).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&item.people).unwrap_or_else(|_| "[]".into());
        let labels_json = serde_json::to_string(&item.labels).unwrap_or_else(|_| "[]".into());
        let locked_fields_json =
            serde_json::to_string(&item.locked_fields).unwrap_or_else(|_| "[]".into());
        let item_prefs_json =
            serde_json::to_string(&item.item_prefs).unwrap_or_else(|_| "{}".into());
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_items SET
                title = ?1, original_title = ?2, sort_title = ?3, year = ?4, premiere_date = ?5,
                tagline = ?6, content_rating = ?7, rating = ?8, overview = ?9,
                genres_json = ?10, studios_json = ?11, people_json = ?12,
                labels_json = ?13, locked_fields_json = ?14, item_prefs_json = ?15,
                metadata_locked = ?16, updated_at = ?17
             WHERE id = ?18",
            params![
                item.title,
                item.original_title,
                item.sort_title,
                item.year,
                item.premiere_date,
                item.tagline,
                item.content_rating,
                item.rating,
                item.overview,
                genres_json,
                studios_json,
                people_json,
                labels_json,
                locked_fields_json,
                item_prefs_json,
                item.metadata_locked as i32,
                now,
                item.id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(ref cids) = patch.collection_ids {
            conn.execute(
                "DELETE FROM collection_items WHERE item_id = ?1",
                params![item.id],
            )
            .map_err(|e| e.to_string())?;
            for cid in cids {
                let c = cid.trim();
                if !c.is_empty() {
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO collection_items (collection_id, item_id, sort_order) VALUES (?1, ?2, 0)",
                        params![c, item.id],
                    );
                }
            }
        }
        item.updated_at = now;
        Ok(Some(item))
    }

    pub fn unmatch_media_item(&self, item_id: &str) -> Result<Option<MediaItemRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE media_items SET tmdb_id = NULL, imdb_id = NULL, plex_guid = NULL, metadata_locked = 0, locked_fields_json = '[]', updated_at = ?1
                 WHERE id = ?2",
                params![now_iso(), item_id],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_media_item(item_id)
    }

    pub fn update_item_image_paths(
        &self,
        item_id: &str,
        image_paths: &ImagePaths,
    ) -> Result<(), String> {
        let json = serde_json::to_string(image_paths).unwrap_or_else(|_| "{}".into());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_items SET image_paths_json = ?1, metadata_locked = 1, updated_at = ?2 WHERE id = ?3",
            params![json, now_iso(), item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_item_image_paths_keep_lock(
        &self,
        item_id: &str,
        image_paths: &ImagePaths,
    ) -> Result<(), String> {
        let json = serde_json::to_string(image_paths).unwrap_or_else(|_| "{}".into());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_items SET image_paths_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![json, now_iso(), item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_media_item(&self, item_id: &str) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        // 收集待删文件（含剧集下属分集）
        let mut stmt = conn
            .prepare(
                "SELECT path FROM media_files
                 WHERE item_id = ?1
                    OR item_id IN (SELECT id FROM media_items WHERE series_id = ?1 OR parent_id = ?1)",
            )
            .map_err(|e| e.to_string())?;
        let paths: Vec<String> = stmt
            .query_map(params![item_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        drop(stmt);
        conn.execute(
            "DELETE FROM media_items WHERE series_id = ?1 OR parent_id = ?1 OR id = ?1",
            params![item_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "DELETE FROM collections WHERE is_manual = 0
               AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
            [],
        )
        .map_err(|e| e.to_string())?;
        Ok(paths)
    }

    pub fn list_all_referenced_image_paths(&self) -> Result<std::collections::HashSet<String>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut set = std::collections::HashSet::new();
        let mut stmt = conn
            .prepare("SELECT image_paths_json FROM media_items")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            if let Ok(ip) = serde_json::from_str::<ImagePaths>(&r) {
                for p in [ip.primary, ip.backdrop, ip.logo, ip.thumb].into_iter().flatten() {
                    set.insert(p);
                }
            }
        }
        drop(stmt);
        if let Ok(mut stmt2) = conn.prepare("SELECT poster_path FROM collections WHERE poster_path IS NOT NULL") {
            if let Ok(rows2) = stmt2.query_map([], |r| r.get::<_, String>(0)) {
                for p in rows2.flatten() {
                    set.insert(p);
                }
            }
        }
        Ok(set)
    }

    // ---------- User Item Data ----------

    pub fn get_user_item_data(
        &self,
        user_id: &str,
        item_id: &str,
    ) -> Result<UserItemDataRecord, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let row = conn
            .query_row(
                "SELECT user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at
                 FROM user_item_data WHERE user_id = ?1 AND item_id = ?2",
                params![user_id, item_id],
                |r| {
                    Ok(UserItemDataRecord {
                        user_id: r.get(0)?,
                        item_id: r.get(1)?,
                        position_ticks: r.get(2)?,
                        played: r.get::<_, i32>(3)? != 0,
                        play_count: r.get(4)?,
                        is_favorite: r.get::<_, i32>(5)? != 0,
                        last_played_at: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row.unwrap_or_else(|| UserItemDataRecord {
            user_id: user_id.to_string(),
            item_id: item_id.to_string(),
            ..Default::default()
        }))
    }

    pub fn set_playback_progress(
        &self,
        user_id: &str,
        item_id: &str,
        position_ticks: i64,
        mark_played: bool,
    ) -> Result<UserItemDataRecord, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let pos = if mark_played { 0 } else { position_ticks.max(0) };
        conn.execute(
            "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                position_ticks = excluded.position_ticks,
                played = CASE WHEN excluded.played = 1 THEN 1 ELSE user_item_data.played END,
                play_count = CASE WHEN excluded.played = 1 THEN user_item_data.play_count + 1 ELSE user_item_data.play_count END,
                last_played_at = excluded.last_played_at,
                updated_at = excluded.updated_at",
            params![user_id, item_id, pos, mark_played as i32, mark_played as i32, now],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_user_item_data(user_id, item_id)
    }

    pub fn set_played(&self, user_id: &str, item_id: &str, played: bool) -> Result<UserItemDataRecord, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at, updated_at)
             VALUES (?1, ?2, 0, ?3, ?4, 0, ?5, ?5)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                position_ticks = 0,
                played = excluded.played,
                play_count = CASE WHEN excluded.played = 1 THEN MAX(user_item_data.play_count + 1, 1) ELSE user_item_data.play_count END,
                last_played_at = CASE WHEN excluded.played = 1 THEN excluded.last_played_at ELSE user_item_data.last_played_at END,
                updated_at = excluded.updated_at",
            params![user_id, item_id, played as i32, played as i32, now],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_user_item_data(user_id, item_id)
    }

    pub fn set_favorite(&self, user_id: &str, item_id: &str, fav: bool) -> Result<UserItemDataRecord, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, updated_at)
             VALUES (?1, ?2, 0, 0, 0, ?3, ?4)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                is_favorite = excluded.is_favorite,
                updated_at = excluded.updated_at",
            params![user_id, item_id, fav as i32, now],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_user_item_data(user_id, item_id)
    }

    // ---------- Settings ----------

    /// 读取或生成持久化的客户端/机器标识（存入 `settings.machine_id`）
    pub fn get_or_create_machine_id(&self) -> String {
        if let Ok(conn) = self.conn.lock() {
            if let Ok(Some(id)) = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = 'machine_id'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            {
                let trimmed = id.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
            let new_id = Uuid::new_v4().to_string();
            let _ = conn.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES ('machine_id', ?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![new_id, now_iso()],
            );
            return new_id;
        }
        "qnap-infuse".to_string()
    }

    pub fn get_settings(&self) -> Result<AppSettings, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings")
            .map_err(|e| e.to_string())?;
        let mut map = HashMap::new();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        for r in rows.flatten() {
            map.insert(r.0, r.1);
        }
        let d = AppSettings::default();
        let get_bool = |m: &mut HashMap<String, String>, k: &str, def: bool| {
            m.remove(k).map(|s| s == "true" || s == "1").unwrap_or(def)
        };
        let get_str = |m: &mut HashMap<String, String>, k: &str, def: String| {
            m.remove(k).unwrap_or(def)
        };
        let get_non_empty = |m: &mut HashMap<String, String>, k: &str, def: String| {
            m.remove(k).filter(|s| !s.is_empty()).unwrap_or(def)
        };
        let get_u32 = |m: &mut HashMap<String, String>, k: &str, def: u32| {
            m.remove(k).and_then(|s| s.parse::<u32>().ok()).unwrap_or(def)
        };
        let get_u16 = |m: &mut HashMap<String, String>, k: &str, def: u16| {
            m.remove(k).and_then(|s| s.parse::<u16>().ok()).unwrap_or(def)
        };
        let get_u8 = |m: &mut HashMap<String, String>, k: &str, def: u8| {
            m.remove(k).and_then(|s| s.parse::<u8>().ok()).unwrap_or(def)
        };
        Ok(AppSettings {
            tmdb_api_key: get_str(&mut map, "tmdb_api_key", d.tmdb_api_key),
            metadata_proxy_url: get_str(&mut map, "metadata_proxy_url", d.metadata_proxy_url),
            metadata_proxy_token: get_str(&mut map, "metadata_proxy_token", d.metadata_proxy_token),
            tmdb_api_base: get_non_empty(&mut map, "tmdb_api_base", d.tmdb_api_base),
            tmdb_image_base: get_non_empty(&mut map, "tmdb_image_base", d.tmdb_image_base),
            http_proxy: get_str(&mut map, "http_proxy", d.http_proxy),
            language: get_non_empty(&mut map, "language", d.language),
            scan_interval_minutes: get_u32(&mut map, "scan_interval_minutes", d.scan_interval_minutes),
            gdm_enabled: get_bool(&mut map, "gdm_enabled", d.gdm_enabled),
            enable_ffprobe: get_bool(&mut map, "enable_ffprobe", d.enable_ffprobe),
            friendly_name: get_str(&mut map, "friendly_name", d.friendly_name),
            log_debug: get_bool(&mut map, "log_debug", d.log_debug),
            log_verbose: get_bool(&mut map, "log_verbose", d.log_verbose),
            log_max_files: get_u32(&mut map, "log_max_files", d.log_max_files).clamp(1, 20),
            remote_access_enabled: get_bool(&mut map, "remote_access_enabled", d.remote_access_enabled),
            public_url: get_str(&mut map, "public_url", d.public_url),
            public_port: get_u16(&mut map, "public_port", d.public_port),
            auto_scan_on_change: get_bool(&mut map, "auto_scan_on_change", d.auto_scan_on_change),
            partial_scan_on_change: get_bool(&mut map, "partial_scan_on_change", d.partial_scan_on_change),
            auto_empty_trash: get_bool(&mut map, "auto_empty_trash", d.auto_empty_trash),
            allow_media_deletion: get_bool(&mut map, "allow_media_deletion", d.allow_media_deletion),
            watched_threshold_percent: get_u8(&mut map, "watched_threshold_percent", d.watched_threshold_percent).clamp(50, 99),
            custom_ignore_patterns: get_str(&mut map, "custom_ignore_patterns", d.custom_ignore_patterns),
            lan_networks: get_str(&mut map, "lan_networks", d.lan_networks),
            allowed_networks_no_auth: get_str(&mut map, "allowed_networks_no_auth", d.allowed_networks_no_auth),
            custom_connections: get_str(&mut map, "custom_connections", d.custom_connections),
            webhooks_enabled: get_bool(&mut map, "webhooks_enabled", d.webhooks_enabled),
            prefer_local_assets: get_bool(&mut map, "prefer_local_assets", d.prefer_local_assets),
            enable_public_fallback: get_bool(&mut map, "enable_public_fallback", d.enable_public_fallback),
            plex_metadata_enabled: get_bool(&mut map, "plex_metadata_enabled", d.plex_metadata_enabled),
            plex_metadata_url: get_non_empty(&mut map, "plex_metadata_url", d.plex_metadata_url),
            plex_metadata_token: get_str(&mut map, "plex_metadata_token", d.plex_metadata_token),
            plex_metadata_country: get_non_empty(&mut map, "plex_metadata_country", d.plex_metadata_country),
            plex_ratings_source: get_non_empty(&mut map, "plex_ratings_source", d.plex_ratings_source),
            plex_show_ordering: get_non_empty(&mut map, "plex_show_ordering", d.plex_show_ordering),
            plex_use_original_title: get_bool(&mut map, "plex_use_original_title", d.plex_use_original_title),
            plex_localized_artwork: get_bool(&mut map, "plex_localized_artwork", d.plex_localized_artwork),
            plex_include_adult: get_bool(&mut map, "plex_include_adult", d.plex_include_adult),
            opensubtitles_api_key: get_str(&mut map, "opensubtitles_api_key", d.opensubtitles_api_key),
            assrt_token: get_str(&mut map, "assrt_token", d.assrt_token),
            default_audio_language: get_non_empty(&mut map, "default_audio_language", d.default_audio_language),
            default_subtitle_language: get_non_empty(&mut map, "default_subtitle_language", d.default_subtitle_language),
            default_subtitle_mode: get_u8(&mut map, "default_subtitle_mode", d.default_subtitle_mode).min(2),
            auto_select_audio: get_bool(&mut map, "auto_select_audio", d.auto_select_audio),
            butler_start_hour: get_u8(&mut map, "butler_start_hour", d.butler_start_hour).min(23),
            butler_end_hour: get_u8(&mut map, "butler_end_hour", d.butler_end_hour).min(23),
            butler_backup_db: get_bool(&mut map, "butler_backup_db", d.butler_backup_db),
            butler_backup_keep: get_u32(&mut map, "butler_backup_keep", d.butler_backup_keep).clamp(1, 30),
            butler_optimize_db: get_bool(&mut map, "butler_optimize_db", d.butler_optimize_db),
            butler_cleanup_thumbs: get_bool(&mut map, "butler_cleanup_thumbs", d.butler_cleanup_thumbs),
            butler_cleanup_sessions: get_bool(&mut map, "butler_cleanup_sessions", d.butler_cleanup_sessions),
            butler_refresh_metadata: get_bool(&mut map, "butler_refresh_metadata", d.butler_refresh_metadata),
            butler_empty_trash: get_bool(&mut map, "butler_empty_trash", d.butler_empty_trash),
            auto_collections_enabled: get_bool(&mut map, "auto_collections_enabled", d.auto_collections_enabled),
            min_collection_size: get_u32(&mut map, "min_collection_size", d.min_collection_size).clamp(1, 20),
            detect_local_extras: get_bool(&mut map, "detect_local_extras", d.detect_local_extras),
        })
    }

    pub fn save_settings(&self, s: &AppSettings) -> Result<(), String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let b = |v: bool| if v { "true" } else { "false" };
        let entries: Vec<(&str, String)> = vec![
            ("tmdb_api_key", s.tmdb_api_key.clone()),
            ("metadata_proxy_url", s.metadata_proxy_url.clone()),
            ("metadata_proxy_token", s.metadata_proxy_token.clone()),
            ("tmdb_api_base", s.tmdb_api_base.clone()),
            ("tmdb_image_base", s.tmdb_image_base.clone()),
            ("http_proxy", s.http_proxy.clone()),
            ("language", s.language.clone()),
            ("scan_interval_minutes", s.scan_interval_minutes.to_string()),
            ("gdm_enabled", b(s.gdm_enabled).to_string()),
            ("enable_ffprobe", b(s.enable_ffprobe).to_string()),
            ("friendly_name", s.friendly_name.clone()),
            ("log_debug", b(s.log_debug).to_string()),
            ("log_verbose", b(s.log_verbose).to_string()),
            ("log_max_files", s.log_max_files.clamp(1, 20).to_string()),
            ("remote_access_enabled", b(s.remote_access_enabled).to_string()),
            ("public_url", s.public_url.clone()),
            ("public_port", s.public_port.to_string()),
            ("auto_scan_on_change", b(s.auto_scan_on_change).to_string()),
            ("partial_scan_on_change", b(s.partial_scan_on_change).to_string()),
            ("auto_empty_trash", b(s.auto_empty_trash).to_string()),
            ("allow_media_deletion", b(s.allow_media_deletion).to_string()),
            ("watched_threshold_percent", s.watched_threshold_percent.clamp(50, 99).to_string()),
            ("custom_ignore_patterns", s.custom_ignore_patterns.clone()),
            ("lan_networks", s.lan_networks.clone()),
            ("allowed_networks_no_auth", s.allowed_networks_no_auth.clone()),
            ("custom_connections", s.custom_connections.clone()),
            ("webhooks_enabled", b(s.webhooks_enabled).to_string()),
            ("prefer_local_assets", b(s.prefer_local_assets).to_string()),
            ("enable_public_fallback", b(s.enable_public_fallback).to_string()),
            ("plex_metadata_enabled", b(s.plex_metadata_enabled).to_string()),
            ("plex_metadata_url", s.plex_metadata_url.clone()),
            ("plex_metadata_token", s.plex_metadata_token.clone()),
            ("plex_metadata_country", s.plex_metadata_country.clone()),
            ("plex_ratings_source", s.plex_ratings_source.clone()),
            ("plex_show_ordering", s.plex_show_ordering.clone()),
            ("plex_use_original_title", b(s.plex_use_original_title).to_string()),
            ("plex_localized_artwork", b(s.plex_localized_artwork).to_string()),
            ("plex_include_adult", b(s.plex_include_adult).to_string()),
            ("opensubtitles_api_key", s.opensubtitles_api_key.clone()),
            ("assrt_token", s.assrt_token.clone()),
            ("default_audio_language", s.default_audio_language.clone()),
            ("default_subtitle_language", s.default_subtitle_language.clone()),
            ("default_subtitle_mode", s.default_subtitle_mode.min(2).to_string()),
            ("auto_select_audio", b(s.auto_select_audio).to_string()),
            ("butler_start_hour", s.butler_start_hour.min(23).to_string()),
            ("butler_end_hour", s.butler_end_hour.min(23).to_string()),
            ("butler_backup_db", b(s.butler_backup_db).to_string()),
            ("butler_backup_keep", s.butler_backup_keep.clamp(1, 30).to_string()),
            ("butler_optimize_db", b(s.butler_optimize_db).to_string()),
            ("butler_cleanup_thumbs", b(s.butler_cleanup_thumbs).to_string()),
            ("butler_cleanup_sessions", b(s.butler_cleanup_sessions).to_string()),
            ("butler_refresh_metadata", b(s.butler_refresh_metadata).to_string()),
            ("butler_empty_trash", b(s.butler_empty_trash).to_string()),
            ("auto_collections_enabled", b(s.auto_collections_enabled).to_string()),
            ("min_collection_size", s.min_collection_size.clamp(1, 20).to_string()),
            ("detect_local_extras", b(s.detect_local_extras).to_string()),
        ];
        for (k, v) in entries {
            conn.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![k, v, now],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    // ---------- Scan Jobs ----------

    pub fn create_scan_job(&self, library_id: Option<&str>) -> Result<i64, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO scan_jobs (library_id, status, started_at) VALUES (?1, 'running', ?2)",
            params![library_id, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn finish_scan_job(
        &self,
        job_id: i64,
        status: &str,
        total: i64,
        processed: i64,
        matched: i64,
        failed: i64,
        error: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE scan_jobs SET status = ?1, total_files = ?2, processed_files = ?3,
                matched_count = ?4, failed_count = ?5, finished_at = ?6, error_message = ?7
             WHERE id = ?8",
            params![status, total, processed, matched, failed, now_iso(), error, job_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_recent_scan_jobs(&self, limit: usize) -> Result<Vec<ScanJobRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, library_id, status, total_files, processed_files, matched_count, failed_count,
                        started_at, finished_at, error_message
                 FROM scan_jobs ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(ScanJobRecord {
                    id: r.get(0)?,
                    library_id: r.get(1)?,
                    status: r.get(2)?,
                    total_files: r.get(3)?,
                    processed_files: r.get(4)?,
                    matched_count: r.get(5)?,
                    failed_count: r.get(6)?,
                    started_at: r.get(7)?,
                    finished_at: r.get(8)?,
                    error_message: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    // ---------- Collections ----------

    pub fn upsert_auto_collection(
        &self,
        library_id: &str,
        name: &str,
        overview: Option<&str>,
        tmdb_collection_id: Option<&str>,
        poster_path: Option<&str>,
        item_id: &str,
    ) -> Result<String, String> {
        let key = if let Some(tid) = tmdb_collection_id {
            format!("col:{library_id}:tmdb:{tid}")
        } else {
            format!("col:{library_id}:name:{}", name.trim().to_ascii_lowercase())
        };
        let col_id = stable_id(&key);
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO collections (
                id, library_id, name, sort_name, overview, tmdb_collection_id, poster_path, is_manual, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)
             ON CONFLICT(id) DO UPDATE SET
                name = CASE WHEN collections.is_manual = 1 THEN collections.name ELSE excluded.name END,
                sort_name = CASE WHEN collections.is_manual = 1 THEN collections.sort_name ELSE excluded.sort_name END,
                overview = COALESCE(collections.overview, excluded.overview),
                tmdb_collection_id = COALESCE(collections.tmdb_collection_id, excluded.tmdb_collection_id),
                poster_path = COALESCE(excluded.poster_path, collections.poster_path),
                updated_at = excluded.updated_at",
            params![
                col_id,
                library_id,
                name.trim(),
                name.trim().to_ascii_lowercase(),
                overview,
                tmdb_collection_id,
                poster_path,
                now
            ],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO collection_items (collection_id, item_id, sort_order) VALUES (?1, ?2, 0)",
            params![col_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(col_id)
    }

    pub fn create_collection(
        &self,
        library_id: Option<&str>,
        name: &str,
        overview: Option<&str>,
    ) -> Result<CollectionRecord, String> {
        let id = Uuid::new_v4().simple().to_string();
        let now = now_iso();
        let trimmed = name.trim();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO collections (
                id, library_id, name, sort_name, overview, is_manual, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
            params![id, library_id, trimmed, trimmed.to_ascii_lowercase(), overview, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(CollectionRecord {
            id,
            library_id: library_id.map(|s| s.to_string()),
            name: trimmed.to_string(),
            sort_name: trimmed.to_ascii_lowercase(),
            overview: overview.map(|s| s.to_string()),
            tmdb_collection_id: None,
            poster_path: None,
            is_manual: true,
            item_count: 0,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn update_collection(
        &self,
        id: &str,
        name: &str,
        overview: Option<&str>,
    ) -> Result<Option<CollectionRecord>, String> {
        let trimmed = name.trim();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE collections SET name = ?1, sort_name = ?2, overview = ?3, is_manual = 1, updated_at = ?4 WHERE id = ?5",
                params![trimmed, trimmed.to_ascii_lowercase(), overview, now_iso(), id],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_collection(id)
    }

    pub fn delete_collection(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM collections WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_collection(&self, id: &str) -> Result<Option<CollectionRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT c.id, c.library_id, c.name, c.sort_name, c.overview, c.tmdb_collection_id,
                    c.poster_path, c.is_manual,
                    (SELECT COUNT(*) FROM collection_items ci WHERE ci.collection_id = c.id),
                    c.created_at, c.updated_at
             FROM collections c WHERE c.id = ?1",
            params![id],
            row_to_collection,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_collections(
        &self,
        library_id: Option<&str>,
        allowed_libs: Option<&[String]>,
    ) -> Result<Vec<CollectionRecord>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(lib_id) = library_id {
            clauses.push("c.library_id = ?".to_string());
            args.push(lib_id.to_string().into());
        }
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            clauses.push(format!("(c.library_id IS NULL OR c.library_id IN ({ph}))"));
            for id in libs {
                args.push(id.clone().into());
            }
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT c.id, c.library_id, c.name, c.sort_name, c.overview, c.tmdb_collection_id,
                    c.poster_path, c.is_manual,
                    (SELECT COUNT(*) FROM collection_items ci WHERE ci.collection_id = c.id),
                    c.created_at, c.updated_at
             FROM collections c {where_sql}
             ORDER BY c.sort_name ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_collection)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn add_item_to_collection(&self, collection_id: &str, item_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO collection_items (collection_id, item_id, sort_order) VALUES (?1, ?2, 0)",
            params![collection_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE collections SET updated_at = ?1 WHERE id = ?2",
            params![now_iso(), collection_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_item_from_collection(
        &self,
        collection_id: &str,
        item_id: &str,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2",
            params![collection_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_collection_items(
        &self,
        collection_id: &str,
        allowed_libs: Option<&[String]>,
    ) -> Result<Vec<MediaItemRecord>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut args: Vec<rusqlite::types::Value> = vec![collection_id.to_string().into()];
        let lib_clause = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            for id in libs {
                args.push(id.clone().into());
            }
            format!("AND m.library_id IN ({ph})")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS_M}
             FROM collection_items ci
             JOIN media_items m ON m.id = ci.item_id
             WHERE ci.collection_id = ? {lib_clause}
             ORDER BY ci.sort_order ASC, COALESCE(m.year, 0) ASC, m.sort_title ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn list_collections_for_item(&self, item_id: &str) -> Result<Vec<CollectionRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT c.id, c.library_id, c.name, c.sort_name, c.overview, c.tmdb_collection_id,
                        c.poster_path, c.is_manual,
                        (SELECT COUNT(*) FROM collection_items ci2 WHERE ci2.collection_id = c.id),
                        c.created_at, c.updated_at
                 FROM collections c
                 JOIN collection_items ci ON ci.collection_id = c.id
                 WHERE ci.item_id = ?1
                 ORDER BY c.sort_name ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![item_id], row_to_collection)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    // ---------- Playlists ----------

    pub fn create_playlist(
        &self,
        owner_user_id: &str,
        name: &str,
        summary: Option<&str>,
        playlist_type: &str,
        is_public: bool,
    ) -> Result<PlaylistRecord, String> {
        let id = Uuid::new_v4().simple().to_string();
        let now = now_iso();
        let trimmed = name.trim();
        let ptype = if playlist_type.trim().is_empty() {
            "video"
        } else {
            playlist_type.trim()
        };
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO playlists (id, owner_user_id, name, summary, playlist_type, is_public, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![id, owner_user_id, trimmed, summary, ptype, is_public as i32, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(PlaylistRecord {
            id,
            owner_user_id: owner_user_id.to_string(),
            name: trimmed.to_string(),
            summary: summary.map(|s| s.to_string()),
            playlist_type: ptype.to_string(),
            is_public,
            item_count: 0,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn update_playlist(
        &self,
        id: &str,
        name: &str,
        summary: Option<&str>,
        is_public: bool,
    ) -> Result<Option<PlaylistRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE playlists SET name = ?1, summary = ?2, is_public = ?3, updated_at = ?4 WHERE id = ?5",
                params![name.trim(), summary, is_public as i32, now_iso(), id],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_playlist(id)
    }

    pub fn delete_playlist(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM playlists WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_playlist(&self, id: &str) -> Result<Option<PlaylistRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT p.id, p.owner_user_id, p.name, p.summary, p.playlist_type, p.is_public,
                    (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id),
                    p.created_at, p.updated_at
             FROM playlists p WHERE p.id = ?1",
            params![id],
            row_to_playlist,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_playlists_for_user(
        &self,
        user_id: &str,
        is_admin: bool,
    ) -> Result<Vec<PlaylistRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let sql = if is_admin {
            "SELECT p.id, p.owner_user_id, p.name, p.summary, p.playlist_type, p.is_public,
                    (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id),
                    p.created_at, p.updated_at
             FROM playlists p ORDER BY p.updated_at DESC"
        } else {
            "SELECT p.id, p.owner_user_id, p.name, p.summary, p.playlist_type, p.is_public,
                    (SELECT COUNT(*) FROM playlist_items pi WHERE pi.playlist_id = p.id),
                    p.created_at, p.updated_at
             FROM playlists p
             WHERE p.owner_user_id = ?1 OR p.is_public = 1
             ORDER BY p.updated_at DESC"
        };
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = if is_admin {
            stmt.query_map([], row_to_playlist)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
        } else {
            stmt.query_map(params![user_id], row_to_playlist)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
        };
        rows.map_err(|e| e.to_string())
    }

    pub fn add_playlist_items(&self, playlist_id: &str, item_ids: &[String]) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut next_pos: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id = ?1",
                params![playlist_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        for item_id in item_ids {
            conn.execute(
                "INSERT INTO playlist_items (playlist_id, item_id, position) VALUES (?1, ?2, ?3)",
                params![playlist_id, item_id, next_pos],
            )
            .map_err(|e| e.to_string())?;
            next_pos += 1;
        }
        conn.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_iso(), playlist_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_playlist_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM playlist_items WHERE playlist_id = ?1 AND item_id = ?2",
            params![playlist_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_iso(), playlist_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_playlist_items(
        &self,
        playlist_id: &str,
        allowed_libs: Option<&[String]>,
    ) -> Result<Vec<PlaylistItemEntry>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut args: Vec<rusqlite::types::Value> = vec![playlist_id.to_string().into()];
        let lib_clause = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat("?").take(libs.len()).collect::<Vec<_>>().join(",");
            for id in libs {
                args.push(id.clone().into());
            }
            format!("AND m.library_id IN ({ph})")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT pi.position, {MEDIA_ITEM_COLS_M}
             FROM playlist_items pi
             JOIN media_items m ON m.id = pi.item_id
             WHERE pi.playlist_id = ? {lib_clause}
             ORDER BY pi.position ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| {
                let pos: i32 = r.get(0)?;
                let item = row_to_media_item_offset(r, 1)?;
                Ok(PlaylistItemEntry { position: pos, item })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    // ---------- Playback History & Stats ----------

    pub fn record_playback_start(
        &self,
        user_id: &str,
        item_id: &str,
        client_name: Option<&str>,
        device_name: Option<&str>,
        protocol: &str,
        play_method: &str,
    ) -> Result<i64, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO playback_history (user_id, item_id, client_name, device_name, protocol, play_method, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![user_id, item_id, client_name, device_name, protocol, play_method, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn update_playback_history(
        &self,
        id: i64,
        bytes_sent: i64,
        duration_watched_sec: i64,
        stopped_at: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE playback_history
             SET bytes_sent = MAX(bytes_sent, ?1),
                 duration_watched_sec = MAX(duration_watched_sec, ?2),
                 stopped_at = COALESCE(?3, stopped_at)
             WHERE id = ?4",
            params![bytes_sent, duration_watched_sec, stopped_at, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_playback_history(&self, limit: usize) -> Result<Vec<PlaybackHistoryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT h.id, h.user_id, u.username, h.item_id, m.title,
                        h.client_name, h.device_name, h.protocol, h.play_method,
                        h.bytes_sent, h.duration_watched_sec, h.started_at, h.stopped_at
                 FROM playback_history h
                 LEFT JOIN users u ON u.id = h.user_id
                 LEFT JOIN media_items m ON m.id = h.item_id
                 ORDER BY h.id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit.clamp(1, 200) as i64], |r| {
                Ok(PlaybackHistoryRecord {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    username: r.get(2)?,
                    item_id: r.get(3)?,
                    item_title: r.get(4)?,
                    client_name: r.get(5)?,
                    device_name: r.get(6)?,
                    protocol: r.get(7)?,
                    play_method: r.get(8)?,
                    bytes_sent: r.get(9)?,
                    duration_watched_sec: r.get(10)?,
                    started_at: r.get(11)?,
                    stopped_at: r.get(12)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_playback_stats(&self, days: u32) -> Result<PlaybackStatsSummary, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(days as i64))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(bytes_sent), 0),
                    COALESCE(SUM(duration_watched_sec), 0),
                    COUNT(DISTINCT user_id),
                    COUNT(DISTINCT item_id)
             FROM playback_history
             WHERE started_at >= ?1",
            params![cutoff],
            |r| {
                Ok(PlaybackStatsSummary {
                    days,
                    total_plays: r.get(0)?,
                    total_bytes_sent: r.get(1)?,
                    total_duration_sec: r.get(2)?,
                    unique_users: r.get(3)?,
                    unique_items: r.get(4)?,
                })
            },
        )
        .map_err(|e| e.to_string())
    }

    pub fn get_dashboard_analytics(&self, days: u32) -> Result<DashboardAnalytics, String> {
        let d = days.clamp(1, 90);
        let summary = self.get_playback_stats(d)?;
        let cutoff_date = chrono::Utc::now() - chrono::Duration::days(d as i64 - 1);
        let cutoff = cutoff_date.format("%Y-%m-%dT00:00:00.000Z").to_string();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;

        // 每日趋势（预填充缺失日期为 0）
        let mut day_map: std::collections::BTreeMap<String, DailyPlaybackPoint> =
            std::collections::BTreeMap::new();
        for i in 0..d {
            let dt = (cutoff_date + chrono::Duration::days(i as i64))
                .format("%Y-%m-%d")
                .to_string();
            day_map.insert(
                dt.clone(),
                DailyPlaybackPoint {
                    date: dt,
                    plays: 0,
                    bytes_sent: 0,
                    duration_sec: 0,
                },
            );
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT substr(started_at, 1, 10) AS day, COUNT(*), COALESCE(SUM(bytes_sent), 0), COALESCE(SUM(duration_watched_sec), 0)
                     FROM playback_history
                     WHERE started_at >= ?1
                     GROUP BY day ORDER BY day ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(DailyPlaybackPoint {
                        date: r.get(0)?,
                        plays: r.get(1)?,
                        bytes_sent: r.get(2)?,
                        duration_sec: r.get(3)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for p in rows.flatten() {
                day_map.insert(p.date.clone(), p);
            }
        }

        let protocols: Vec<ProtocolBreakdown> = {
            let mut stmt = conn
                .prepare(
                    "SELECT COALESCE(protocol, 'jellyfin'), COUNT(*), COALESCE(SUM(bytes_sent), 0)
                     FROM playback_history
                     WHERE started_at >= ?1
                     GROUP BY protocol ORDER BY COUNT(*) DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(ProtocolBreakdown {
                        protocol: r.get(0)?,
                        plays: r.get(1)?,
                        bytes_sent: r.get(2)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };

        let top_users: Vec<TopUserStat> = {
            let mut stmt = conn
                .prepare(
                    "SELECT h.user_id, COALESCE(u.username, h.user_id), COUNT(*),
                            COALESCE(SUM(h.duration_watched_sec), 0), COALESCE(SUM(h.bytes_sent), 0)
                     FROM playback_history h
                     LEFT JOIN users u ON u.id = h.user_id
                     WHERE h.started_at >= ?1
                     GROUP BY h.user_id
                     ORDER BY COUNT(*) DESC, SUM(h.duration_watched_sec) DESC
                     LIMIT 5",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(TopUserStat {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        plays: r.get(2)?,
                        duration_sec: r.get(3)?,
                        bytes_sent: r.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };

        let top_items: Vec<TopItemStat> = {
            let mut stmt = conn
                .prepare(
                    "SELECT h.item_id, COALESCE(m.title, h.item_id), COALESCE(m.item_type, 'Movie'),
                            COUNT(*), COALESCE(SUM(h.duration_watched_sec), 0)
                     FROM playback_history h
                     LEFT JOIN media_items m ON m.id = h.item_id
                     WHERE h.started_at >= ?1
                     GROUP BY h.item_id
                     ORDER BY COUNT(*) DESC, SUM(h.duration_watched_sec) DESC
                     LIMIT 10",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(TopItemStat {
                        item_id: r.get(0)?,
                        title: r.get(1)?,
                        item_type: r.get(2)?,
                        plays: r.get(3)?,
                        duration_sec: r.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };

        Ok(DashboardAnalytics {
            days: d,
            summary,
            daily: day_map.into_values().collect(),
            protocols,
            top_users,
            top_items,
        })
    }

    // ---------- Webhooks ----------

    pub fn list_webhooks(&self, owner_filter: Option<&str>) -> Result<Vec<WebhookRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let map_row = |r: &Row| -> rusqlite::Result<WebhookRecord> {
            let events_json: String = r.get(4)?;
            Ok(WebhookRecord {
                id: r.get(0)?,
                user_id: r.get(1)?,
                name: r.get(2)?,
                url: r.get(3)?,
                events: serde_json::from_str(&events_json).unwrap_or_default(),
                enabled: r.get::<_, i32>(5)? != 0,
                last_status: r.get(6)?,
                last_error: r.get(7)?,
                last_triggered_at: r.get(8)?,
                created_at: r.get(9)?,
            })
        };
        if let Some(uid) = owner_filter {
            let mut stmt = conn
                .prepare(
                    "SELECT id, user_id, name, url, events_json, enabled, last_status, last_error, last_triggered_at, created_at
                     FROM webhooks WHERE user_id = ?1 ORDER BY created_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map(params![uid], map_row).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id, user_id, name, url, events_json, enabled, last_status, last_error, last_triggered_at, created_at
                     FROM webhooks ORDER BY created_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], map_row).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        }
    }

    pub fn get_webhook(&self, id: &str) -> Result<Option<WebhookRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, user_id, name, url, events_json, enabled, last_status, last_error, last_triggered_at, created_at
             FROM webhooks WHERE id = ?1",
            params![id],
            |r| {
                let events_json: String = r.get(4)?;
                Ok(WebhookRecord {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    name: r.get(2)?,
                    url: r.get(3)?,
                    events: serde_json::from_str(&events_json).unwrap_or_default(),
                    enabled: r.get::<_, i32>(5)? != 0,
                    last_status: r.get(6)?,
                    last_error: r.get(7)?,
                    last_triggered_at: r.get(8)?,
                    created_at: r.get(9)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn create_webhook(
        &self,
        user_id: &str,
        name: &str,
        url: &str,
        events: &[String],
        enabled: bool,
    ) -> Result<WebhookRecord, String> {
        let id = Uuid::new_v4().simple().to_string();
        let now = now_iso();
        let evs: Vec<String> = if events.is_empty() {
            vec![
                "media.play".to_string(),
                "media.pause".to_string(),
                "media.stop".to_string(),
                "media.scrobble".to_string(),
                "library.new".to_string(),
            ]
        } else {
            events.to_vec()
        };
        let events_json = serde_json::to_string(&evs).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO webhooks (id, user_id, name, url, events_json, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, user_id, name.trim(), url.trim(), events_json, enabled as i32, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(WebhookRecord {
            id,
            user_id: user_id.to_string(),
            name: name.trim().to_string(),
            url: url.trim().to_string(),
            events: evs,
            enabled,
            last_status: None,
            last_error: None,
            last_triggered_at: None,
            created_at: now,
        })
    }

    pub fn update_webhook(
        &self,
        id: &str,
        name: &str,
        url: &str,
        events: &[String],
        enabled: bool,
    ) -> Result<Option<WebhookRecord>, String> {
        let events_json = serde_json::to_string(events).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE webhooks SET name = ?1, url = ?2, events_json = ?3, enabled = ?4 WHERE id = ?5",
                params![name.trim(), url.trim(), events_json, enabled as i32, id],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_webhook(id)
    }

    pub fn delete_webhook(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM webhooks WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn record_webhook_delivery(
        &self,
        id: &str,
        status: Option<i32>,
        error: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE webhooks SET last_status = ?1, last_error = ?2, last_triggered_at = ?3 WHERE id = ?4",
            params![status, error, now_iso(), id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------- Alerts ----------

    pub fn insert_alert(
        &self,
        level: &str,
        category: &str,
        title: &str,
        detail: Option<&str>,
    ) -> Result<AlertRecord, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO alerts_log (level, category, title, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![level, category, title, detail, now],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        // 仅保留最新 500 条警报，防止数据库膨胀
        let _ = conn.execute(
            "DELETE FROM alerts_log WHERE id NOT IN (SELECT id FROM alerts_log ORDER BY id DESC LIMIT 500)",
            [],
        );
        Ok(AlertRecord {
            id,
            level: level.to_string(),
            category: category.to_string(),
            title: title.to_string(),
            detail: detail.map(str::to_string),
            created_at: now,
        })
    }

    pub fn list_alerts(
        &self,
        level: Option<&str>,
        category: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AlertRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut clauses = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(lv) = level.filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("level = ?".to_string());
            args.push(lv.to_string().into());
        }
        if let Some(cat) = category.filter(|s| !s.is_empty() && *s != "all") {
            clauses.push("category = ?".to_string());
            args.push(cat.to_string().into());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        args.push((limit.clamp(1, 500) as i64).into());
        let sql = format!(
            "SELECT id, level, category, title, detail, created_at
             FROM alerts_log {where_sql}
             ORDER BY id DESC LIMIT ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| {
                Ok(AlertRecord {
                    id: r.get(0)?,
                    level: r.get(1)?,
                    category: r.get(2)?,
                    title: r.get(3)?,
                    detail: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn clear_alerts(&self) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM alerts_log", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------- User Preferences ----------

    pub fn get_user_preferences(&self, user_id: &str) -> Result<UserPreferencesRecord, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let row = conn
            .query_row(
                "SELECT user_id, preferred_audio_language, preferred_subtitle_language,
                        subtitle_mode, auto_select_audio, web_prefs_json, updated_at
                 FROM user_preferences WHERE user_id = ?1",
                params![user_id],
                |r| {
                    let wp_str: String = r.get(5)?;
                    Ok(UserPreferencesRecord {
                        user_id: r.get(0)?,
                        preferred_audio_language: r.get(1)?,
                        preferred_subtitle_language: r.get(2)?,
                        subtitle_mode: r.get::<_, i32>(3)?.clamp(0, 2) as u8,
                        auto_select_audio: r.get::<_, i32>(4)? != 0,
                        web_prefs: serde_json::from_str(&wp_str).unwrap_or_else(|_| serde_json::json!({})),
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row.unwrap_or_else(|| UserPreferencesRecord::default_for(user_id)))
    }

    pub fn save_user_preferences(&self, prefs: &UserPreferencesRecord) -> Result<UserPreferencesRecord, String> {
        let now = now_iso();
        let wp_str = serde_json::to_string(&prefs.web_prefs).unwrap_or_else(|_| "{}".into());
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO user_preferences (
                user_id, preferred_audio_language, preferred_subtitle_language,
                subtitle_mode, auto_select_audio, web_prefs_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(user_id) DO UPDATE SET
                preferred_audio_language = excluded.preferred_audio_language,
                preferred_subtitle_language = excluded.preferred_subtitle_language,
                subtitle_mode = excluded.subtitle_mode,
                auto_select_audio = excluded.auto_select_audio,
                web_prefs_json = excluded.web_prefs_json,
                updated_at = excluded.updated_at",
            params![
                prefs.user_id,
                prefs.preferred_audio_language,
                prefs.preferred_subtitle_language,
                prefs.subtitle_mode.min(2) as i32,
                prefs.auto_select_audio as i32,
                wp_str,
                now,
            ],
        )
        .map_err(|e| e.to_string())?;
        let mut out = prefs.clone();
        out.updated_at = now;
        Ok(out)
    }

    // ---------- Backup ----------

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
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("VACUUM INTO ?1", params![dest_str])
            .map_err(|e| format!("执行 SQLite 热备份失败: {e}"))?;
        drop(conn);
        let size = std::fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0);
        Ok(size)
    }

    pub fn list_items_in_library(&self, library_id: &str) -> Result<Vec<MediaItemRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS} FROM media_items
             WHERE library_id = ?1 AND trashed_at IS NULL
             ORDER BY sort_title ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![library_id], row_to_media_item)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    // ---------- Single-Media Management (Schema v5) ----------

    pub fn get_stream_pref(
        &self,
        user_id: &str,
        file_id: &str,
    ) -> Result<Option<UserMediaStreamPref>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT user_id, file_id, audio_stream_index, subtitle_stream_key, updated_at
             FROM user_media_stream_prefs WHERE user_id = ?1 AND file_id = ?2",
            params![user_id, file_id],
            |r| {
                Ok(UserMediaStreamPref {
                    user_id: r.get(0)?,
                    file_id: r.get(1)?,
                    audio_stream_index: r.get(2)?,
                    subtitle_stream_key: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn set_stream_pref(
        &self,
        user_id: &str,
        file_id: &str,
        audio_stream_index: Option<i32>,
        subtitle_stream_key: Option<&str>,
    ) -> Result<UserMediaStreamPref, String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let existing: Option<(Option<i32>, Option<String>)> = conn
            .query_row(
                "SELECT audio_stream_index, subtitle_stream_key
                 FROM user_media_stream_prefs WHERE user_id = ?1 AND file_id = ?2",
                params![user_id, file_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let final_audio = audio_stream_index.or_else(|| existing.as_ref().and_then(|e| e.0));
        let final_sub = subtitle_stream_key
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|e| e.1.clone()));
        conn.execute(
            "INSERT INTO user_media_stream_prefs (user_id, file_id, audio_stream_index, subtitle_stream_key, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id, file_id) DO UPDATE SET
                audio_stream_index = excluded.audio_stream_index,
                subtitle_stream_key = excluded.subtitle_stream_key,
                updated_at = excluded.updated_at",
            params![user_id, file_id, final_audio, final_sub, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(UserMediaStreamPref {
            user_id: user_id.to_string(),
            file_id: file_id.to_string(),
            audio_stream_index: final_audio,
            subtitle_stream_key: final_sub,
            updated_at: now,
        })
    }

    pub fn insert_external_subtitle(
        &self,
        file_id: &str,
        sub: &ExternalSubtitleRecord,
    ) -> Result<ExternalSubtitleRecord, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        if sub.is_default {
            conn.execute(
                "UPDATE external_subtitles SET is_default = 0 WHERE file_id = ?1",
                params![file_id],
            )
            .map_err(|e| e.to_string())?;
        }
        let next_idx: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(sub_index), 99) + 1 FROM external_subtitles WHERE file_id = ?1",
                params![file_id],
                |r| r.get(0),
            )
            .unwrap_or(100);
        let idx = if sub.sub_index > 0 { sub.sub_index } else { next_idx };
        conn.execute(
            "INSERT INTO external_subtitles (
                file_id, sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                file_id,
                idx,
                sub.path,
                sub.format,
                sub.language,
                sub.title,
                sub.is_forced as i32,
                sub.is_default as i32,
                sub.size,
                sub.mtime_ms,
            ],
        )
        .map_err(|e| e.to_string())?;
        let mut created = sub.clone();
        created.sub_index = idx;
        Ok(created)
    }

    pub fn update_external_subtitle(
        &self,
        file_id: &str,
        sub_index: i32,
        language: Option<&str>,
        title: Option<&str>,
        is_forced: Option<bool>,
        is_default: Option<bool>,
    ) -> Result<Option<ExternalSubtitleRecord>, String> {
        let Some(mut sub) = self.get_subtitle(file_id, sub_index)? else {
            return Ok(None);
        };
        if let Some(l) = language {
            let t = l.trim();
            sub.language = if t.is_empty() { None } else { Some(t.to_string()) };
        }
        if let Some(t) = title {
            let v = t.trim();
            sub.title = if v.is_empty() { None } else { Some(v.to_string()) };
        }
        if let Some(f) = is_forced {
            sub.is_forced = f;
        }
        if let Some(d) = is_default {
            sub.is_default = d;
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        if sub.is_default {
            conn.execute(
                "UPDATE external_subtitles SET is_default = 0 WHERE file_id = ?1",
                params![file_id],
            )
            .map_err(|e| e.to_string())?;
        }
        conn.execute(
            "UPDATE external_subtitles SET language = ?1, title = ?2, is_forced = ?3, is_default = ?4
             WHERE file_id = ?5 AND sub_index = ?6",
            params![
                sub.language,
                sub.title,
                sub.is_forced as i32,
                sub.is_default as i32,
                file_id,
                sub_index,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(sub))
    }

    pub fn replace_external_subtitles_only(
        &self,
        file_id: &str,
        subs: &[ExternalSubtitleRecord],
    ) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM external_subtitles WHERE file_id = ?1",
            params![file_id],
        )
        .map_err(|e| e.to_string())?;
        for sub in subs {
            conn.execute(
                "INSERT INTO external_subtitles (
                    file_id, sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    file_id,
                    sub.sub_index,
                    sub.path,
                    sub.format,
                    sub.language,
                    sub.title,
                    sub.is_forced as i32,
                    sub.is_default as i32,
                    sub.size,
                    sub.mtime_ms,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn delete_external_subtitle(
        &self,
        file_id: &str,
        sub_index: i32,
    ) -> Result<Option<ExternalSubtitleRecord>, String> {
        let Some(sub) = self.get_subtitle(file_id, sub_index)? else {
            return Ok(None);
        };
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM external_subtitles WHERE file_id = ?1 AND sub_index = ?2",
            params![file_id, sub_index],
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(sub))
    }

    pub fn split_media_item(&self, item_id: &str) -> Result<Vec<MediaItemRecord>, String> {
        let Some(orig) = self.get_media_item(item_id)? else {
            return Err("媒体条目不存在".to_string());
        };
        let files = self.list_media_files_for_item(item_id)?;
        if files.len() < 2 {
            return Err("当前条目只有一个版本文件，无法拆分".to_string());
        }
        let mut created = Vec::new();
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let genres_json = serde_json::to_string(&orig.genres).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&orig.people).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&orig.studios).unwrap_or_else(|_| "[]".into());
        let image_paths_json =
            serde_json::to_string(&orig.image_paths).unwrap_or_else(|_| "{}".into());
        let locked_fields_json =
            serde_json::to_string(&orig.locked_fields).unwrap_or_else(|_| "[]".into());
        let labels_json = serde_json::to_string(&orig.labels).unwrap_or_else(|_| "[]".into());
        let item_prefs_json =
            serde_json::to_string(&orig.item_prefs).unwrap_or_else(|_| "{}".into());
        for f in files.iter().skip(1) {
            let new_id = stable_id(&format!("split:{}:{}", f.id, uuid::Uuid::new_v4()));
            let suffix = f
                .version_label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            let new_title = format!("{}{}", orig.title, suffix);
            conn.execute(
                "INSERT INTO media_items (
                    id, library_id, parent_id, series_id, item_type, title, original_title, sort_title,
                    year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number,
                    tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json,
                    image_paths_json, trashed_at, tagline, content_rating,
                    locked_fields_json, labels_json, item_prefs_json, date_added, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19, ?20, ?21,
                    ?22, NULL, ?23, ?24,
                    ?25, ?26, ?27, ?28, ?29
                 )",
                params![
                    new_id,
                    orig.library_id,
                    orig.parent_id,
                    orig.series_id,
                    orig.item_type,
                    new_title,
                    orig.original_title,
                    new_title.to_ascii_lowercase(),
                    orig.year,
                    orig.overview,
                    orig.premiere_date,
                    orig.runtime_ticks,
                    orig.rating,
                    orig.season_number,
                    orig.episode_number,
                    orig.tmdb_id,
                    orig.imdb_id,
                    orig.metadata_locked as i32,
                    genres_json,
                    people_json,
                    studios_json,
                    image_paths_json,
                    orig.tagline,
                    orig.content_rating,
                    locked_fields_json,
                    labels_json,
                    item_prefs_json,
                    now,
                    now,
                ],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE media_files SET item_id = ?1 WHERE id = ?2",
                params![new_id, f.id],
            )
            .map_err(|e| e.to_string())?;
            let mut rec = orig.clone();
            rec.id = new_id;
            rec.title = new_title.clone();
            rec.sort_title = new_title.to_ascii_lowercase();
            rec.date_added = now.clone();
            rec.updated_at = now.clone();
            created.push(rec);
        }
        Ok(created)
    }

    pub fn merge_media_items(
        &self,
        primary_id: &str,
        source_ids: &[String],
    ) -> Result<MediaItemRecord, String> {
        let Some(primary) = self.get_media_item(primary_id)? else {
            return Err("主媒体条目不存在".to_string());
        };
        if primary.item_type != "Movie" && primary.item_type != "Episode" {
            return Err("仅支持合并电影或单集条目".to_string());
        }
        let targets: Vec<String> = source_ids
            .iter()
            .filter(|id| !id.is_empty() && id.as_str() != primary_id)
            .cloned()
            .collect();
        if targets.is_empty() {
            return Err("请至少选择另一个要合并的条目".to_string());
        }
        for sid in &targets {
            let Some(src) = self.get_media_item(sid)? else {
                return Err(format!("待合并条目不存在: {sid}"));
            };
            if src.library_id != primary.library_id || src.item_type != primary.item_type {
                return Err("只能合并同一媒体库且类型相同的条目".to_string());
            }
        }
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        for sid in &targets {
            conn.execute(
                "UPDATE media_files SET item_id = ?1 WHERE item_id = ?2",
                params![primary_id, sid],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT OR IGNORE INTO collection_items (collection_id, item_id, sort_order)
                 SELECT collection_id, ?1, sort_order FROM collection_items WHERE item_id = ?2",
                params![primary_id, sid],
            )
            .map_err(|e| e.to_string())?;
            conn.execute("DELETE FROM media_items WHERE id = ?1", params![sid])
                .map_err(|e| e.to_string())?;
        }
        drop(conn);
        self.get_media_item(primary_id)?
            .ok_or_else(|| "合并后主条目丢失".to_string())
    }

    pub fn delete_media_file(
        &self,
        item_id: &str,
        file_id: &str,
    ) -> Result<(Option<String>, bool), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let path: Option<String> = conn
            .query_row(
                "SELECT path FROM media_files WHERE id = ?1 AND item_id = ?2",
                params![file_id, item_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(p) = path else {
            return Ok((None, false));
        };
        conn.execute(
            "DELETE FROM media_files WHERE id = ?1 AND item_id = ?2",
            params![file_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM media_files WHERE item_id = ?1",
                params![item_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let mut item_deleted = false;
        if remaining == 0 {
            conn.execute("DELETE FROM media_items WHERE id = ?1", params![item_id])
                .map_err(|e| e.to_string())?;
            item_deleted = true;
        }
        Ok((Some(p), item_deleted))
    }

    pub fn mark_item_tree_played(
        &self,
        user_id: &str,
        item_id: &str,
        played: bool,
    ) -> Result<usize, String> {
        let Some(item) = self.get_media_item(item_id)? else {
            return Err("媒体条目不存在".to_string());
        };
        let mut target_ids = vec![item.id.clone()];
        if item.item_type == "Series" || item.item_type == "Season" {
            let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
            let sql = if item.item_type == "Series" {
                "SELECT id FROM media_items WHERE series_id = ?1 OR parent_id = ?1"
            } else {
                "SELECT id FROM media_items WHERE parent_id = ?1"
            };
            let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![item.id], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                target_ids.push(r);
            }
        }
        let count = target_ids.len();
        for tid in &target_ids {
            let _ = self.set_played(user_id, tid, played)?;
        }
        Ok(count)
    }

    pub fn reset_item_progress(&self, user_id: &str, item_id: &str) -> Result<(), String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE user_item_data SET position_ticks = 0, updated_at = ?1
             WHERE user_id = ?2 AND item_id = ?3",
            params![now, user_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_related_items(
        &self,
        item: &MediaItemRecord,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        let target_type = match item.item_type.as_str() {
            "Series" => "Series",
            "Season" | "Episode" => "Series",
            _ => "Movie",
        };
        let exclude_id = if item.item_type == "Season" || item.item_type == "Episode" {
            item.series_id.as_deref().unwrap_or(&item.id)
        } else {
            &item.id
        };
        let ref_item = if exclude_id != item.id {
            self.get_media_item(exclude_id)?.unwrap_or_else(|| item.clone())
        } else {
            item.clone()
        };
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE library_id = ?1 AND item_type = ?2 AND id != ?3 AND trashed_at IS NULL
                 LIMIT 200"
            ))
            .map_err(|e| e.to_string())?;
        let candidates = stmt
            .query_map(
                params![ref_item.library_id, target_type, exclude_id],
                row_to_media_item,
            )
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);
        drop(conn);

        let ref_genres: std::collections::HashSet<String> = ref_item
            .genres
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        let ref_studios: std::collections::HashSet<String> = ref_item
            .studios
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        let ref_people: std::collections::HashSet<String> = ref_item
            .people
            .iter()
            .take(12)
            .map(|p| p.name.to_lowercase())
            .collect();

        let mut scored: Vec<(i32, MediaItemRecord)> = candidates
            .into_iter()
            .map(|c| {
                let mut score = 0i32;
                for g in &c.genres {
                    if ref_genres.contains(&g.to_lowercase()) {
                        score += 4;
                    }
                }
                for st in &c.studios {
                    if ref_studios.contains(&st.to_lowercase()) {
                        score += 2;
                    }
                }
                for p in c.people.iter().take(12) {
                    if ref_people.contains(&p.name.to_lowercase()) {
                        score += 3;
                    }
                }
                if let (Some(y1), Some(y2)) = (ref_item.year, c.year) {
                    if (y1 - y2).abs() <= 3 {
                        score += 1;
                    }
                }
                (score, c)
            })
            .filter(|(score, _)| *score > 0)
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                b.1.rating
                    .unwrap_or(0.0)
                    .partial_cmp(&a.1.rating.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        Ok(scored.into_iter().take(limit).map(|(_, it)| it).collect())
    }

    pub fn list_item_playback_history(
        &self,
        item_id: &str,
        limit: usize,
    ) -> Result<Vec<PlaybackHistoryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT h.id, h.user_id, u.username, h.item_id, m.title,
                        h.client_name, h.device_name, h.protocol, h.play_method,
                        h.bytes_sent, h.duration_watched_sec, h.started_at, h.stopped_at
                 FROM playback_history h
                 LEFT JOIN users u ON u.id = h.user_id
                 LEFT JOIN media_items m ON m.id = h.item_id
                 WHERE h.item_id = ?1
                    OR h.item_id IN (SELECT id FROM media_items WHERE series_id = ?1 OR parent_id = ?1)
                 ORDER BY h.id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![item_id, limit.clamp(1, 100) as i64], |r| {
                Ok(PlaybackHistoryRecord {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    username: r.get(2)?,
                    item_id: r.get(3)?,
                    item_title: r.get(4)?,
                    client_name: r.get(5)?,
                    device_name: r.get(6)?,
                    protocol: r.get(7)?,
                    play_method: r.get(8)?,
                    bytes_sent: r.get(9)?,
                    duration_watched_sec: r.get(10)?,
                    started_at: r.get(11)?,
                    stopped_at: r.get(12)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_adjacent_episodes(
        &self,
        series_id: &str,
        current_id: &str,
    ) -> Result<(Option<MediaItemRecord>, Option<MediaItemRecord>), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                 ORDER BY COALESCE(season_number, 0) ASC, COALESCE(episode_number, 0) ASC, sort_title ASC"
            ))
            .map_err(|e| e.to_string())?;
        let eps = stmt
            .query_map(params![series_id], row_to_media_item)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let Some(pos) = eps.iter().position(|e| e.id == current_id) else {
            return Ok((None, None));
        };
        let prev = if pos > 0 { Some(eps[pos - 1].clone()) } else { None };
        let next = if pos + 1 < eps.len() {
            Some(eps[pos + 1].clone())
        } else {
            None
        };
        Ok((prev, next))
    }

    pub fn list_series_episode_files(
        &self,
        series_id: &str,
    ) -> Result<Vec<(MediaItemRecord, Vec<MediaFileRecord>)>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                 ORDER BY COALESCE(season_number, 0) ASC, COALESCE(episode_number, 0) ASC"
            ))
            .map_err(|e| e.to_string())?;
        let eps = stmt
            .query_map(params![series_id], row_to_media_item)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        drop(stmt);
        drop(conn);
        let mut out = Vec::with_capacity(eps.len());
        for ep in eps {
            let files = self.list_media_files_for_item(&ep.id)?;
            out.push((ep, files));
        }
        Ok(out)
    }

    pub fn count_unwatched_episodes_in_tree(
        &self,
        user_id: &str,
        item_id: &str,
        item_type: &str,
    ) -> Result<(i64, i64), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let cond = if item_type == "Series" {
            "m.series_id = ?1"
        } else {
            "m.parent_id = ?1"
        };
        let sql = format!(
            "SELECT COUNT(*),
                    SUM(CASE WHEN COALESCE(u.played, 0) = 0 THEN 1 ELSE 0 END)
             FROM media_items m
             LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?2
             WHERE {cond} AND m.item_type = 'Episode' AND m.trashed_at IS NULL"
        );
        conn.query_row(&sql, params![item_id, user_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0)))
        })
        .map_err(|e| e.to_string())
    }
}

const MEDIA_ITEM_COLS: &str = "id, library_id, parent_id, series_id, item_type, title, original_title, sort_title, year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number, tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json, image_paths_json, trashed_at, tagline, content_rating, locked_fields_json, labels_json, item_prefs_json, date_added, updated_at, plex_guid";
const MEDIA_ITEM_COLS_M: &str = "m.id, m.library_id, m.parent_id, m.series_id, m.item_type, m.title, m.original_title, m.sort_title, m.year, m.overview, m.premiere_date, m.runtime_ticks, m.rating, m.season_number, m.episode_number, m.tmdb_id, m.imdb_id, m.metadata_locked, m.genres_json, m.people_json, m.studios_json, m.image_paths_json, m.trashed_at, m.tagline, m.content_rating, m.locked_fields_json, m.labels_json, m.item_prefs_json, m.date_added, m.updated_at, m.plex_guid";
const MEDIA_FILE_COLS: &str = "id, item_id, path, size, mtime_ms, container, version_label, fingerprint, probe_status, duration_ms, bitrate, video_codec, audio_codec, width, height, chapters_json, probed_at, last_seen_at";

fn row_to_user(r: &Row) -> rusqlite::Result<UserRecord> {
    Ok(UserRecord {
        id: r.get(0)?,
        username: r.get(1)?,
        password_hash: r.get(2)?,
        is_admin: r.get::<_, i32>(3)? != 0,
        created_at: r.get(4)?,
    })
}

fn row_to_library(r: &Row) -> rusqlite::Result<LibraryRecord> {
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

fn row_to_media_item(r: &Row) -> rusqlite::Result<MediaItemRecord> {
    row_to_media_item_offset(r, 0)
}

fn row_to_media_item_offset(r: &Row, o: usize) -> rusqlite::Result<MediaItemRecord> {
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

fn row_to_media_file(r: &Row) -> rusqlite::Result<MediaFileRecord> {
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

fn row_to_collection(r: &Row) -> rusqlite::Result<CollectionRecord> {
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

fn row_to_playlist(r: &Row) -> rusqlite::Result<PlaylistRecord> {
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
