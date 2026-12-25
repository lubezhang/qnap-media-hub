use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::db::{
    now_iso, row_to_collection, row_to_media_item, row_to_media_item_offset, row_to_playlist,
    stable_id, CollectionRecord, Database, MediaItemRecord, PlaylistItemEntry, PlaylistRecord,
    MEDIA_ITEM_COLS_M,
};

impl Database {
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM collections WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_collection(&self, id: &str) -> Result<Option<CollectionRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(lib_id) = library_id {
            clauses.push("c.library_id = ?".to_string());
            args.push(lib_id.to_string().into());
        }
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut args: Vec<rusqlite::types::Value> = vec![collection_id.to_string().into()];
        let lib_clause = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM playlists WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_playlist(&self, id: &str) -> Result<Option<PlaylistRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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

    pub fn count_collections(&self, allowed_libs: Option<&[String]>) -> Result<i64, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(0);
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let count: i64 = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT COUNT(*) FROM collections WHERE library_id IS NULL OR library_id IN ({ph})"
            );
            let args: Vec<rusqlite::types::Value> =
                libs.iter().map(|id| id.clone().into()).collect();
            conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))
                .map_err(|e| e.to_string())?
        } else {
            conn.query_row("SELECT COUNT(*) FROM collections", [], |r| r.get(0))
                .map_err(|e| e.to_string())?
        };
        Ok(count)
    }

    pub fn count_playlists_for_user(
        &self,
        user_id: &str,
        is_admin: bool,
    ) -> Result<i64, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let count: i64 = if is_admin {
            conn.query_row("SELECT COUNT(*) FROM playlists", [], |r| r.get(0))
                .map_err(|e| e.to_string())?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM playlists WHERE owner_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?
        };
        Ok(count)
    }

    pub fn add_playlist_items(&self, playlist_id: &str, item_ids: &[String]) -> Result<(), String> {
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        let base_pos: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id = ?1",
                params![playlist_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        for (next_pos, item_id) in (base_pos..).zip(item_ids.iter()) {
            conn.execute(
                "INSERT INTO playlist_items (playlist_id, item_id, position) VALUES (?1, ?2, ?3)",
                params![playlist_id, item_id, next_pos],
            )
            .map_err(|e| e.to_string())?;
        }
        conn.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_iso(), playlist_id],
        )
        .map_err(|e| e.to_string())?;
        conn.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn remove_playlist_item(&self, playlist_id: &str, item_id: &str) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut args: Vec<rusqlite::types::Value> = vec![playlist_id.to_string().into()];
        let lib_clause = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
}
