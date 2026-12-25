use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};

use crate::db::{
    now_iso, row_to_media_file, Database, ExternalSubtitleRecord, MediaFileRecord,
    MediaStreamRecord, UserMediaStreamPref, MEDIA_FILE_COLS,
};

const FILE_BATCH_CHUNK: usize = 500;

pub struct LibraryFileScanState {
    pub fingerprint: String,
    pub item_id: String,
    pub item_type: String,
    pub item_title: String,
    pub series_title: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub item_file_count: i64,
    pub item_metadata_locked: bool,
    pub metadata_locked: bool,
    pub has_online_id: bool,
    pub split_apart: bool,
}

impl Database {
    pub fn get_media_file_by_path(&self, path: &str) -> Result<Option<MediaFileRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            &format!("SELECT {MEDIA_FILE_COLS} FROM media_files WHERE path = ?1"),
            params![path],
            row_to_media_file,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn upsert_media_file(&self, f: &MediaFileRecord) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_files SET last_seen_at = ?1 WHERE path = ?2",
            params![seen_at, path],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_media_files_for_item(&self, item_id: &str) -> Result<Vec<MediaFileRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            &format!("SELECT {MEDIA_FILE_COLS} FROM media_files WHERE id = ?1"),
            params![id],
            row_to_media_file,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn update_item_runtime_ticks(&self, item_id: &str, runtime_ticks: i64) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM media_streams WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM external_subtitles WHERE file_id = ?1", params![file_id])
            .map_err(|e| e.to_string())?;
        for s in streams {
            tx.execute(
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
            tx.execute(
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
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_streams_for_file(&self, file_id: &str) -> Result<Vec<MediaStreamRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let deleted = tx
            .execute(
                "DELETE FROM media_files
                 WHERE last_seen_at < ?1
                   AND item_id IN (SELECT id FROM media_items WHERE library_id = ?2)",
                params![scan_started_at, library_id],
            )
            .map_err(|e| e.to_string())?;
        // 清理已没有任何文件的 Movie / Episode
        tx.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type IN ('Movie', 'Episode')
               AND id NOT IN (SELECT DISTINCT item_id FROM media_files)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        // 清理空 Season / Series
        tx.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type = 'Season'
               AND id NOT IN (SELECT DISTINCT parent_id FROM media_items WHERE item_type = 'Episode' AND parent_id IS NOT NULL)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM media_items
             WHERE library_id = ?1 AND item_type = 'Series'
               AND id NOT IN (SELECT DISTINCT series_id FROM media_items WHERE item_type = 'Episode' AND series_id IS NOT NULL)",
            params![library_id],
        )
        .map_err(|e| e.to_string())?;
        // 清理空自动合集
        tx.execute(
            "DELETE FROM collections WHERE is_manual = 0
               AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        if deleted > 0 {
            self.invalidate_genres_cache();
        }
        Ok(deleted)
    }

    pub fn prune_stale_files_by_paths(
        &self,
        library_id: &str,
        stale_paths: &[String],
    ) -> Result<usize, String> {
        if stale_paths.is_empty() {
            return Ok(0);
        }
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut deleted = 0usize;
        for chunk in stale_paths.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "DELETE FROM media_files
                 WHERE path IN ({ph})
                   AND item_id IN (SELECT id FROM media_items WHERE library_id = ?)"
            );
            let mut args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|p| p.clone().into()).collect();
            args.push(library_id.to_string().into());
            deleted += tx
                .execute(&sql, rusqlite::params_from_iter(args))
                .map_err(|e| e.to_string())?;
        }
        if deleted > 0 {
            tx.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type IN ('Movie', 'Episode')
                   AND id NOT IN (SELECT DISTINCT item_id FROM media_files)",
                params![library_id],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Season'
                   AND id NOT IN (SELECT DISTINCT parent_id FROM media_items WHERE item_type = 'Episode' AND parent_id IS NOT NULL)",
                params![library_id],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Series'
                   AND id NOT IN (SELECT DISTINCT series_id FROM media_items WHERE item_type = 'Episode' AND series_id IS NOT NULL)",
                params![library_id],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM collections WHERE is_manual = 0
                   AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
                [],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        if deleted > 0 {
            self.invalidate_genres_cache();
        }
        Ok(deleted)
    }

    pub fn mark_stale_files_trashed_by_paths(
        &self,
        library_id: &str,
        stale_paths: &[String],
    ) -> Result<usize, String> {
        if stale_paths.is_empty() {
            return Ok(0);
        }
        let now = now_iso();
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        let mut candidate_item_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut stale_set: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for p in stale_paths {
            stale_set.insert(p.as_str());
        }
        for chunk in stale_paths.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT f.item_id FROM media_files f
                 JOIN media_items m ON m.id = f.item_id
                 WHERE m.library_id = ? AND f.path IN ({ph})"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(library_id.to_string().into());
            for p in chunk {
                args.push(p.clone().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                candidate_item_ids.insert(r);
            }
        }
        let mut marked = 0usize;
        if !candidate_item_ids.is_empty() {
            let cand_vec: Vec<String> = candidate_item_ids.into_iter().collect();
            let mut all_stale_items: Vec<String> = Vec::new();
            for chunk in cand_vec.chunks(FILE_BATCH_CHUNK) {
                let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let sql = format!("SELECT item_id, path FROM media_files WHERE item_id IN ({ph})");
                let args: Vec<rusqlite::types::Value> =
                    chunk.iter().map(|id| id.clone().into()).collect();
                let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(args), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(|e| e.to_string())?;
                let mut has_live: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                for r in rows.flatten() {
                    if !stale_set.contains(r.1.as_str()) {
                        has_live.insert(r.0);
                    }
                }
                for id in chunk {
                    if !has_live.contains(id) {
                        all_stale_items.push(id.clone());
                    }
                }
            }
            for chunk in all_stale_items.chunks(FILE_BATCH_CHUNK) {
                let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let sql = format!(
                    "UPDATE media_items SET trashed_at = ?, updated_at = ?
                     WHERE id IN ({ph}) AND trashed_at IS NULL"
                );
                let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
                args.push(now.clone().into());
                args.push(now.clone().into());
                for id in chunk {
                    args.push(id.clone().into());
                }
                marked += conn
                    .execute(&sql, rusqlite::params_from_iter(args))
                    .map_err(|e| e.to_string())?;
            }
            if marked > 0 {
                conn.execute(
                    "UPDATE media_items SET trashed_at = ?1, updated_at = ?1
                     WHERE library_id = ?2 AND item_type = 'Season' AND trashed_at IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM media_items e
                           WHERE e.parent_id = media_items.id AND e.item_type = 'Episode' AND e.trashed_at IS NULL
                       )",
                    params![now, library_id],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "UPDATE media_items SET trashed_at = ?1, updated_at = ?1
                     WHERE library_id = ?2 AND item_type = 'Series' AND trashed_at IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM media_items e
                           WHERE e.series_id = media_items.id AND e.item_type = 'Episode' AND e.trashed_at IS NULL
                       )",
                    params![now, library_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        conn.commit().map_err(|e| e.to_string())?;
        if marked > 0 {
            self.invalidate_genres_cache();
        }
        Ok(marked)
    }

    pub fn restore_trashed_items_in_library(
        &self,
        library_id: &str,
        seen_paths: &std::collections::HashSet<String>,
    ) -> Result<usize, String> {
        if seen_paths.is_empty() {
            return Ok(0);
        }
        let now = now_iso();
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        let trashed_files: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT f.item_id, f.path FROM media_files f
                     JOIN media_items m ON m.id = f.item_id
                     WHERE m.library_id = ?1 AND m.trashed_at IS NOT NULL",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![library_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };
        let restore_ids: Vec<String> = trashed_files
            .into_iter()
            .filter(|(_, p)| seen_paths.contains(p))
            .map(|(id, _)| id)
            .collect();
        let mut restored = 0usize;
        for chunk in restore_ids.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "UPDATE media_items SET trashed_at = NULL, updated_at = ?
                 WHERE id IN ({ph}) AND trashed_at IS NOT NULL"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(now.clone().into());
            for id in chunk {
                args.push(id.clone().into());
            }
            restored += conn
                .execute(&sql, rusqlite::params_from_iter(args))
                .map_err(|e| e.to_string())?;
        }
        if restored > 0 {
            conn.execute(
                "UPDATE media_items SET trashed_at = NULL, updated_at = ?1
                 WHERE library_id = ?2 AND item_type = 'Season' AND trashed_at IS NOT NULL
                   AND EXISTS (
                       SELECT 1 FROM media_items e
                       WHERE e.parent_id = media_items.id AND e.item_type = 'Episode' AND e.trashed_at IS NULL
                   )",
                params![now, library_id],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE media_items SET trashed_at = NULL, updated_at = ?1
                 WHERE library_id = ?2 AND item_type = 'Series' AND trashed_at IS NOT NULL
                   AND EXISTS (
                       SELECT 1 FROM media_items e
                       WHERE e.series_id = media_items.id AND e.item_type = 'Episode' AND e.trashed_at IS NULL
                   )",
                params![now, library_id],
            )
            .map_err(|e| e.to_string())?;
        }
        conn.commit().map_err(|e| e.to_string())?;
        if restored > 0 {
            self.invalidate_genres_cache();
        }
        Ok(restored)
    }

    pub fn mark_stale_files_trashed(
        &self,
        library_id: &str,
        scan_started_at: &str,
    ) -> Result<usize, String> {
        let now = now_iso();
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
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
        // 同步软删除/恢复空 Season 与空 Series，避免剧集文件全部删光后海报墙仍残留空剧集
        conn.execute(
            "UPDATE media_items SET trashed_at = ?1, updated_at = ?1
             WHERE library_id = ?2 AND item_type = 'Season'
               AND trashed_at IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM media_items e
                   WHERE e.parent_id = media_items.id
                     AND e.item_type = 'Episode'
                     AND e.trashed_at IS NULL
               )",
            params![now, library_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE media_items SET trashed_at = NULL, updated_at = ?1
             WHERE library_id = ?2 AND item_type = 'Season'
               AND trashed_at IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM media_items e
                   WHERE e.parent_id = media_items.id
                     AND e.item_type = 'Episode'
                     AND e.trashed_at IS NULL
               )",
            params![now, library_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE media_items SET trashed_at = ?1, updated_at = ?1
             WHERE library_id = ?2 AND item_type = 'Series'
               AND trashed_at IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM media_items e
                   WHERE e.series_id = media_items.id
                     AND e.item_type = 'Episode'
                     AND e.trashed_at IS NULL
               )",
            params![now, library_id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE media_items SET trashed_at = NULL, updated_at = ?1
             WHERE library_id = ?2 AND item_type = 'Series'
               AND trashed_at IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM media_items e
                   WHERE e.series_id = media_items.id
                     AND e.item_type = 'Episode'
                     AND e.trashed_at IS NULL
               )",
            params![now, library_id],
        )
        .map_err(|e| e.to_string())?;
        conn.commit().map_err(|e| e.to_string())?;
        self.invalidate_genres_cache();
        Ok(marked)
    }

    pub fn get_stream_pref(
        &self,
        user_id: &str,
        file_id: &str,
    ) -> Result<Option<UserMediaStreamPref>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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

    fn touch_media_item_for_file(conn: &rusqlite::Connection, file_id: &str) {
        let now = crate::db::now_iso();
        let _ = conn.execute(
            "UPDATE media_items SET updated_at = ?1 WHERE id = (SELECT item_id FROM media_files WHERE id = ?2)",
            params![now, file_id],
        );
    }

    pub fn insert_external_subtitle(
        &self,
        file_id: &str,
        sub: &ExternalSubtitleRecord,
    ) -> Result<ExternalSubtitleRecord, String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        Self::touch_media_item_for_file(&conn, file_id);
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        Self::touch_media_item_for_file(&conn, file_id);
        Ok(Some(sub))
    }

    pub fn replace_external_subtitles_only(
        &self,
        file_id: &str,
        subs: &[ExternalSubtitleRecord],
    ) -> Result<(), String> {
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM external_subtitles WHERE file_id = ?1",
            params![file_id],
        )
        .map_err(|e| e.to_string())?;
        for sub in subs {
            tx.execute(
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
        Self::touch_media_item_for_file(&tx, file_id);
        tx.commit().map_err(|e| e.to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM external_subtitles WHERE file_id = ?1 AND sub_index = ?2",
            params![file_id, sub_index],
        )
        .map_err(|e| e.to_string())?;
        Self::touch_media_item_for_file(&conn, file_id);
        Ok(Some(sub))
    }

    pub fn delete_media_file(
        &self,
        item_id: &str,
        file_id: &str,
    ) -> Result<(Option<String>, bool), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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

    // ---------- Batch Loaders & Fast Incremental Scan Helpers ----------

    pub(crate) fn batch_list_media_files_conn(
        conn: &rusqlite::Connection,
        item_ids: &[&str],
    ) -> Result<HashMap<String, Vec<MediaFileRecord>>, String> {
        let mut out: HashMap<String, Vec<MediaFileRecord>> = HashMap::new();
        for chunk in item_ids.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT {MEDIA_FILE_COLS} FROM media_files
                 WHERE item_id IN ({ph}) ORDER BY item_id ASC, size DESC"
            );
            let args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|id| (*id).to_string().into()).collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), row_to_media_file)
                .map_err(|e| e.to_string())?;
            for r in rows {
                let rec = r.map_err(|e| e.to_string())?;
                out.entry(rec.item_id.clone()).or_default().push(rec);
            }
        }
        Ok(out)
    }

    pub fn batch_list_media_files(
        &self,
        item_ids: &[&str],
    ) -> Result<HashMap<String, Vec<MediaFileRecord>>, String> {
        if item_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.read_lock()?;
        Self::batch_list_media_files_conn(&conn, item_ids)
    }

    pub(crate) fn batch_list_streams_conn(
        conn: &rusqlite::Connection,
        file_ids: &[&str],
    ) -> Result<HashMap<String, Vec<MediaStreamRecord>>, String> {
        let mut out: HashMap<String, Vec<MediaStreamRecord>> = HashMap::new();
        for chunk in file_ids.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT file_id, stream_index, stream_type, codec, language, title, width, height,
                        bit_depth, video_range, channels, is_default, is_forced, is_external,
                        profile, color_transfer, color_primaries, channel_layout, codec_long_name
                 FROM media_streams WHERE file_id IN ({ph}) ORDER BY file_id ASC, stream_index ASC"
            );
            let args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|id| (*id).to_string().into()).collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        MediaStreamRecord {
                            stream_index: r.get(1)?,
                            stream_type: r.get(2)?,
                            codec: r.get(3)?,
                            language: r.get(4)?,
                            title: r.get(5)?,
                            width: r.get(6)?,
                            height: r.get(7)?,
                            bit_depth: r.get(8)?,
                            video_range: r.get(9)?,
                            channels: r.get(10)?,
                            is_default: r.get::<_, i32>(11)? != 0,
                            is_forced: r.get::<_, i32>(12)? != 0,
                            is_external: r.get::<_, i32>(13)? != 0,
                            profile: r.get(14)?,
                            color_transfer: r.get(15)?,
                            color_primaries: r.get(16)?,
                            channel_layout: r.get(17)?,
                            codec_long_name: r.get(18)?,
                        },
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (fid, rec) = r.map_err(|e| e.to_string())?;
                out.entry(fid).or_default().push(rec);
            }
        }
        Ok(out)
    }

    pub fn batch_list_streams(
        &self,
        file_ids: &[&str],
    ) -> Result<HashMap<String, Vec<MediaStreamRecord>>, String> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.read_lock()?;
        Self::batch_list_streams_conn(&conn, file_ids)
    }

    pub(crate) fn batch_list_subtitles_conn(
        conn: &rusqlite::Connection,
        file_ids: &[&str],
    ) -> Result<HashMap<String, Vec<ExternalSubtitleRecord>>, String> {
        let mut out: HashMap<String, Vec<ExternalSubtitleRecord>> = HashMap::new();
        for chunk in file_ids.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT file_id, sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
                 FROM external_subtitles WHERE file_id IN ({ph}) ORDER BY file_id ASC, sub_index ASC"
            );
            let args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|id| (*id).to_string().into()).collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        ExternalSubtitleRecord {
                            sub_index: r.get(1)?,
                            path: r.get(2)?,
                            format: r.get(3)?,
                            language: r.get(4)?,
                            title: r.get(5)?,
                            is_forced: r.get::<_, i32>(6)? != 0,
                            is_default: r.get::<_, i32>(7)? != 0,
                            size: r.get(8)?,
                            mtime_ms: r.get(9)?,
                        },
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (fid, rec) = r.map_err(|e| e.to_string())?;
                out.entry(fid).or_default().push(rec);
            }
        }
        Ok(out)
    }

    pub fn batch_list_subtitles(
        &self,
        file_ids: &[&str],
    ) -> Result<HashMap<String, Vec<ExternalSubtitleRecord>>, String> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.read_lock()?;
        Self::batch_list_subtitles_conn(&conn, file_ids)
    }

    pub(crate) fn batch_get_stream_prefs_conn(
        conn: &rusqlite::Connection,
        user_id: &str,
        file_ids: &[&str],
    ) -> Result<HashMap<String, UserMediaStreamPref>, String> {
        let mut out = HashMap::new();
        for chunk in file_ids.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT user_id, file_id, audio_stream_index, subtitle_stream_key, updated_at
                 FROM user_media_stream_prefs WHERE user_id = ? AND file_id IN ({ph})"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(user_id.to_string().into());
            for id in chunk {
                args.push((*id).to_string().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok(UserMediaStreamPref {
                        user_id: r.get(0)?,
                        file_id: r.get(1)?,
                        audio_stream_index: r.get(2)?,
                        subtitle_stream_key: r.get(3)?,
                        updated_at: r.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let rec = r.map_err(|e| e.to_string())?;
                out.insert(rec.file_id.clone(), rec);
            }
        }
        Ok(out)
    }

    pub fn batch_get_stream_prefs(
        &self,
        user_id: &str,
        file_ids: &[&str],
    ) -> Result<HashMap<String, UserMediaStreamPref>, String> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.read_lock()?;
        Self::batch_get_stream_prefs_conn(&conn, user_id, file_ids)
    }

    pub fn list_library_file_scan_states(
        &self,
        library_id: &str,
    ) -> Result<HashMap<String, LibraryFileScanState>, String> {
        let conn = self.read_lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT mf.path, mf.fingerprint, mi.title, ms.title,
                        (CASE WHEN mi.metadata_locked != 0 OR COALESCE(ms.metadata_locked, 0) != 0 THEN 1 ELSE 0 END),
                        (CASE WHEN COALESCE(mi.plex_guid, '') != ''
                                OR COALESCE(mi.tmdb_id, '') != ''
                                OR COALESCE(mi.imdb_id, '') != ''
                                OR COALESCE(ms.plex_guid, '') != ''
                                OR COALESCE(ms.tmdb_id, '') != ''
                                OR COALESCE(ms.imdb_id, '') != '' THEN 1 ELSE 0 END),
                        COALESCE(mi.item_prefs_json, '{}'),
                        mi.id, mi.item_type, mi.season_number, mi.episode_number, mi.metadata_locked
                 FROM media_files mf
                 JOIN media_items mi ON mi.id = mf.item_id
                 LEFT JOIN media_items ms ON ms.id = mi.series_id
                 WHERE mi.library_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![library_id], |r| {
                let prefs_json: String = r.get(6)?;
                let split_apart = serde_json::from_str::<serde_json::Value>(&prefs_json)
                    .ok()
                    .and_then(|v| v.get("split_apart").and_then(|b| b.as_bool()))
                    .unwrap_or(false);
                Ok((
                    r.get::<_, String>(0)?,
                    LibraryFileScanState {
                        fingerprint: r.get(1)?,
                        item_id: r.get(7)?,
                        item_type: r.get(8)?,
                        item_title: r.get(2)?,
                        series_title: r.get(3)?,
                        season_number: r.get(9)?,
                        episode_number: r.get(10)?,
                        item_file_count: 1,
                        item_metadata_locked: r.get::<_, i32>(11)? != 0,
                        metadata_locked: r.get::<_, i32>(4)? != 0,
                        has_online_id: r.get::<_, i32>(5)? != 0,
                        split_apart,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        let mut counts: HashMap<String, i64> = HashMap::new();
        for r in rows {
            let (p, st) = r.map_err(|e| e.to_string())?;
            *counts.entry(st.item_id.clone()).or_insert(0) += 1;
            out.insert(p, st);
        }
        for st in out.values_mut() {
            if let Some(&cnt) = counts.get(&st.item_id) {
                st.item_file_count = cnt;
            }
        }
        Ok(out)
    }

    pub fn prune_empty_item_if_orphaned(&self, item_id: &str) -> Result<bool, String> {
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let file_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM media_files WHERE item_id = ?1",
                params![item_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if file_count > 0 {
            return Ok(false);
        }
        let item_info: Option<(String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT item_type, parent_id, series_id FROM media_items WHERE id = ?1",
                params![item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((item_type, parent_id, series_id)) = item_info else {
            return Ok(false);
        };
        if !matches!(item_type.as_str(), "Episode" | "Movie") {
            return Ok(false);
        }
        tx.execute("DELETE FROM media_items WHERE id = ?1", params![item_id])
            .map_err(|e| e.to_string())?;
        if let Some(pid) = parent_id {
            tx.execute(
                "DELETE FROM media_items
                 WHERE id = ?1 AND item_type = 'Season'
                   AND NOT EXISTS (
                       SELECT 1 FROM media_items e
                       WHERE e.parent_id = ?1 AND e.item_type = 'Episode'
                   )",
                params![pid],
            )
            .map_err(|e| e.to_string())?;
        }
        if let Some(sid) = series_id {
            tx.execute(
                "DELETE FROM media_items
                 WHERE id = ?1 AND item_type = 'Series'
                   AND NOT EXISTS (
                       SELECT 1 FROM media_items e
                       WHERE e.series_id = ?1 AND e.item_type = 'Episode'
                   )",
                params![sid],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        self.invalidate_genres_cache();
        Ok(true)
    }

    pub fn list_library_file_fingerprints(
        &self,
        library_id: &str,
    ) -> Result<HashMap<String, String>, String> {
        let conn = self.read_lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT mf.path, mf.fingerprint
                 FROM media_files mf
                 JOIN media_items mi ON mi.id = mf.item_id
                 WHERE mi.library_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![library_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        for r in rows {
            let (p, fp) = r.map_err(|e| e.to_string())?;
            out.insert(p, fp);
        }
        Ok(out)
    }

    pub fn batch_touch_media_files_seen(
        &self,
        paths: &[String],
        seen_at: &str,
    ) -> Result<usize, String> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut conn = self.write_lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启批量刷新事务失败: {e}"))?;
        let mut updated = 0usize;
        for chunk in paths.chunks(FILE_BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!("UPDATE media_files SET last_seen_at = ? WHERE path IN ({ph})");
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(seen_at.to_string().into());
            for p in chunk {
                args.push(p.clone().into());
            }
            updated += tx
                .execute(&sql, rusqlite::params_from_iter(args))
                .map_err(|e| e.to_string())?;
        }
        tx.commit()
            .map_err(|e| format!("提交批量刷新事务失败: {e}"))?;
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{LibraryAgentPrefs, MediaItemRecord};

    #[test]
    fn episode_scan_state_inherits_series_online_id_title_and_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = Database::open(&tmp.path().join("test.db")).unwrap();
        let lib = db
            .create_library_full(
                "动漫",
                "tvshows",
                &[tmp.path().to_string_lossy().to_string()],
                true,
                false,
                None,
                true,
                false,
                "tv.plex.agents.series",
                &LibraryAgentPrefs::default(),
            )
            .unwrap();
        let now = now_iso();
        db.upsert_media_item(&MediaItemRecord {
            id: "series-1".to_string(),
            library_id: lib.id.clone(),
            parent_id: None,
            series_id: None,
            item_type: "Series".to_string(),
            title: "鬼灭之刃".to_string(),
            original_title: None,
            sort_title: "鬼灭之刃".to_string(),
            year: Some(2019),
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: None,
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
            plex_guid: Some("plex://show/123".to_string()),
            metadata_locked: true,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: crate::db::ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        })
        .unwrap();
        db.upsert_media_item(&MediaItemRecord {
            id: "ep-1".to_string(),
            library_id: lib.id.clone(),
            parent_id: Some("series-1".to_string()),
            series_id: Some("series-1".to_string()),
            item_type: "Episode".to_string(),
            title: "残酷".to_string(),
            original_title: None,
            sort_title: "0001-0001".to_string(),
            year: Some(2019),
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: Some(1),
            episode_number: Some(1),
            tmdb_id: None,
            imdb_id: None,
            plex_guid: None,
            metadata_locked: false,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: crate::db::ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        })
        .unwrap();
        let ep_path = "/media/anime/DemonSlayer/S01E01.mkv";
        db.upsert_media_file(&MediaFileRecord {
            id: "file-1".to_string(),
            item_id: "ep-1".to_string(),
            path: ep_path.to_string(),
            size: 1024,
            mtime_ms: 123456,
            fingerprint: "1024:123456".to_string(),
            container: "mkv".to_string(),
            duration_ms: None,
            bitrate: None,
            video_codec: None,
            audio_codec: None,
            width: None,
            height: None,
            probe_status: "light".to_string(),
            chapters_json: "[]".to_string(),
            probed_at: None,
            last_seen_at: now,
            version_label: None,
        })
        .unwrap();

        let states = db.list_library_file_scan_states(&lib.id).unwrap();
        let st = states.get(ep_path).expect("episode scan state should exist");
        assert!(st.has_online_id, "should inherit series plex_guid");
        assert_eq!(st.series_title.as_deref(), Some("鬼灭之刃"));
        assert!(st.metadata_locked, "should inherit series metadata_locked");
    }
}
