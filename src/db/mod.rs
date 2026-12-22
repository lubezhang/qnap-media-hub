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
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO access_tokens (token, user_id, device_id, device_name, client_name, protocol, last_used_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![token, user_id, device_id, device_name, client_name, protocol, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub fn list_user_tokens(&self, user_id: &str) -> Result<Vec<TokenRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT token, user_id, device_id, device_name, client_name, COALESCE(protocol, 'jellyfin'), last_used_at, created_at
                 FROM access_tokens WHERE user_id = ?1 ORDER BY last_used_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                let tok: String = r.get(0)?;
                let preview = if tok.len() > 8 {
                    format!("{}...{}", &tok[..4], &tok[tok.len() - 4..])
                } else {
                    "****".to_string()
                };
                Ok(TokenRecord {
                    token_preview: preview,
                    user_id: r.get(1)?,
                    device_id: r.get(2)?,
                    device_name: r.get(3)?,
                    client_name: r.get(4)?,
                    protocol: r.get(5)?,
                    last_used_at: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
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
        let ctype = if collection_type.eq_ignore_ascii_case("tvshows")
            || collection_type.eq_ignore_ascii_case("series")
        {
            "tvshows".to_string()
        } else {
            "movies".to_string()
        };
        let id = Uuid::new_v4().simple().to_string();
        let created_at = now_iso();
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO libraries (id, name, collection_type, paths_json, prefer_nfo, enable_watch, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![id, name, ctype, paths_json, prefer_nfo as i32, created_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(LibraryRecord {
            id,
            name: name.to_string(),
            collection_type: ctype,
            paths: paths.to_vec(),
            prefer_nfo,
            enable_watch: false,
            created_at,
        })
    }

    pub fn list_libraries(&self) -> Result<Vec<LibraryRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch, created_at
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
            "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch, created_at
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
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE libraries SET name = ?1, paths_json = ?2, prefer_nfo = ?3, enable_watch = ?4 WHERE id = ?5",
                params![name, paths_json, prefer_nfo as i32, enable_watch as i32, id],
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

        conn.execute(
            "INSERT INTO media_items (
                id, library_id, parent_id, series_id, item_type, title, original_title, sort_title,
                year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number,
                tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json,
                image_paths_json, date_added, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20, ?21,
                ?22, ?23, ?24
             )
             ON CONFLICT(id) DO UPDATE SET
                parent_id = excluded.parent_id,
                series_id = excluded.series_id,
                title = CASE WHEN media_items.metadata_locked = 1 THEN media_items.title ELSE excluded.title END,
                original_title = CASE WHEN media_items.metadata_locked = 1 THEN media_items.original_title ELSE excluded.original_title END,
                sort_title = CASE WHEN media_items.metadata_locked = 1 THEN media_items.sort_title ELSE excluded.sort_title END,
                year = CASE WHEN media_items.metadata_locked = 1 THEN media_items.year ELSE excluded.year END,
                overview = CASE WHEN media_items.metadata_locked = 1 THEN media_items.overview ELSE COALESCE(excluded.overview, media_items.overview) END,
                premiere_date = CASE WHEN media_items.metadata_locked = 1 THEN media_items.premiere_date ELSE COALESCE(excluded.premiere_date, media_items.premiere_date) END,
                runtime_ticks = COALESCE(excluded.runtime_ticks, media_items.runtime_ticks),
                rating = CASE WHEN media_items.metadata_locked = 1 THEN media_items.rating ELSE COALESCE(excluded.rating, media_items.rating) END,
                season_number = COALESCE(excluded.season_number, media_items.season_number),
                episode_number = COALESCE(excluded.episode_number, media_items.episode_number),
                tmdb_id = CASE WHEN media_items.metadata_locked = 1 THEN media_items.tmdb_id ELSE COALESCE(excluded.tmdb_id, media_items.tmdb_id) END,
                imdb_id = CASE WHEN media_items.metadata_locked = 1 THEN media_items.imdb_id ELSE COALESCE(excluded.imdb_id, media_items.imdb_id) END,
                genres_json = CASE WHEN media_items.metadata_locked = 1 THEN media_items.genres_json ELSE excluded.genres_json END,
                people_json = CASE WHEN media_items.metadata_locked = 1 THEN media_items.people_json ELSE excluded.people_json END,
                studios_json = CASE WHEN media_items.metadata_locked = 1 THEN media_items.studios_json ELSE excluded.studios_json END,
                image_paths_json = CASE WHEN media_items.metadata_locked = 1 THEN media_items.image_paths_json ELSE excluded.image_paths_json END,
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
                item.metadata_locked as i32,
                genres_json,
                people_json,
                studios_json,
                image_paths_json,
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
                tmdb_id = ?9, imdb_id = ?10, metadata_locked = 1,
                genres_json = ?11, people_json = ?12, studios_json = ?13,
                image_paths_json = ?14, updated_at = ?15
             WHERE id = ?16",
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
        let mut where_clauses: Vec<String> = Vec::new();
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
        let mut clauses = vec!["item_type IN ('Movie', 'Series')".to_string()];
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
                format!("SELECT genres_json FROM media_items WHERE item_type IN ('Movie', 'Series') AND library_id IN ({ph})"),
                libs.iter().map(|id| id.clone().into()).collect(),
            )
        } else {
            (
                "SELECT genres_json FROM media_items WHERE item_type IN ('Movie', 'Series')".to_string(),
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
                    "SELECT COUNT(*) FROM media_items WHERE item_type = ? AND library_id IN ({ph})"
                );
                let mut args: Vec<rusqlite::types::Value> = vec![item_type.to_string().into()];
                for id in libs {
                    args.push(id.clone().into());
                }
                conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))
                    .unwrap_or(0)
            } else {
                conn.query_row(
                    "SELECT COUNT(*) FROM media_items WHERE item_type = ?1",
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
        Ok(deleted)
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
        Ok(AppSettings {
            tmdb_api_key: map.remove("tmdb_api_key").unwrap_or(d.tmdb_api_key),
            metadata_proxy_url: map
                .remove("metadata_proxy_url")
                .unwrap_or(d.metadata_proxy_url),
            metadata_proxy_token: map
                .remove("metadata_proxy_token")
                .unwrap_or(d.metadata_proxy_token),
            tmdb_api_base: map
                .remove("tmdb_api_base")
                .filter(|s| !s.is_empty())
                .unwrap_or(d.tmdb_api_base),
            tmdb_image_base: map
                .remove("tmdb_image_base")
                .filter(|s| !s.is_empty())
                .unwrap_or(d.tmdb_image_base),
            http_proxy: map.remove("http_proxy").unwrap_or(d.http_proxy),
            language: map
                .remove("language")
                .filter(|s| !s.is_empty())
                .unwrap_or(d.language),
            scan_interval_minutes: map
                .remove("scan_interval_minutes")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(d.scan_interval_minutes),
            gdm_enabled: map
                .remove("gdm_enabled")
                .map(|s| s == "true" || s == "1")
                .unwrap_or(d.gdm_enabled),
            enable_ffprobe: map
                .remove("enable_ffprobe")
                .map(|s| s == "true" || s == "1")
                .unwrap_or(d.enable_ffprobe),
        })
    }

    pub fn save_settings(&self, s: &AppSettings) -> Result<(), String> {
        let now = now_iso();
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let scan_iv = s.scan_interval_minutes.to_string();
        let gdm_s = if s.gdm_enabled { "true" } else { "false" };
        let ffprobe_s = if s.enable_ffprobe { "true" } else { "false" };
        for (k, v) in [
            ("tmdb_api_key", s.tmdb_api_key.as_str()),
            ("metadata_proxy_url", s.metadata_proxy_url.as_str()),
            ("metadata_proxy_token", s.metadata_proxy_token.as_str()),
            ("tmdb_api_base", s.tmdb_api_base.as_str()),
            ("tmdb_image_base", s.tmdb_image_base.as_str()),
            ("http_proxy", s.http_proxy.as_str()),
            ("language", s.language.as_str()),
            ("scan_interval_minutes", scan_iv.as_str()),
            ("gdm_enabled", gdm_s),
            ("enable_ffprobe", ffprobe_s),
        ] {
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
}

const MEDIA_ITEM_COLS: &str = "id, library_id, parent_id, series_id, item_type, title, original_title, sort_title, year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number, tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json, image_paths_json, date_added, updated_at";
const MEDIA_ITEM_COLS_M: &str = "m.id, m.library_id, m.parent_id, m.series_id, m.item_type, m.title, m.original_title, m.sort_title, m.year, m.overview, m.premiere_date, m.runtime_ticks, m.rating, m.season_number, m.episode_number, m.tmdb_id, m.imdb_id, m.metadata_locked, m.genres_json, m.people_json, m.studios_json, m.image_paths_json, m.date_added, m.updated_at";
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
    Ok(LibraryRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        collection_type: r.get(2)?,
        paths,
        prefer_nfo: r.get::<_, i32>(4)? != 0,
        enable_watch: r.get::<_, i32>(5)? != 0,
        created_at: r.get(6)?,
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
        metadata_locked: r.get::<_, i32>(o + 17)? != 0,
        genres: serde_json::from_str(&genres_json).unwrap_or_default(),
        people: serde_json::from_str(&people_json).unwrap_or_default(),
        studios: serde_json::from_str(&studios_json).unwrap_or_default(),
        image_paths: serde_json::from_str(&image_paths_json).unwrap_or_default(),
        date_added: r.get(o + 22)?,
        updated_at: r.get(o + 23)?,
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
