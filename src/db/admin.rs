use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};
use uuid::Uuid;

use crate::db::{
    now_iso, AlertRecord, AppSettings, Database, ScanJobRecord, UserPreferencesRecord,
    WebhookRecord,
};

impl Database {
    pub fn get_or_create_machine_id(&self) -> String {
        if let Ok(g) = self.machine_id_cache.read() {
            if let Some(ref cached) = *g {
                return cached.clone();
            }
        }
        if let Ok(conn) = self.read_lock() {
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
                    let s = trimmed.to_string();
                    if let Ok(mut g) = self.machine_id_cache.write() {
                        *g = Some(s.clone());
                    }
                    return s;
                }
            }
        }
        if let Ok(conn) = self.write_lock() {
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
                    let s = trimmed.to_string();
                    if let Ok(mut g) = self.machine_id_cache.write() {
                        *g = Some(s.clone());
                    }
                    return s;
                }
            }
            let new_id = Uuid::new_v4().to_string();
            let _ = conn.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES ('machine_id', ?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![new_id, now_iso()],
            );
            if let Ok(mut g) = self.machine_id_cache.write() {
                *g = Some(new_id.clone());
            }
            return new_id;
        }
        "qnap-media-hub".to_string()
    }

    pub fn get_settings(&self) -> Result<AppSettings, String> {
        if let Ok(g) = self.settings_cache.read() {
            if let Some(ref cached) = *g {
                return Ok(cached.clone());
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let get_u64 = |m: &mut HashMap<String, String>, k: &str, def: u64| {
            m.remove(k).and_then(|s| s.parse::<u64>().ok()).unwrap_or(def)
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
        let parsed = AppSettings {
            tmdb_api_key: get_str(&mut map, "tmdb_api_key", d.tmdb_api_key),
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
            thumb_cache_max_mb: get_u64(&mut map, "thumb_cache_max_mb", d.thumb_cache_max_mb).min(102_400),
            butler_cleanup_sessions: get_bool(&mut map, "butler_cleanup_sessions", d.butler_cleanup_sessions),
            butler_refresh_metadata: get_bool(&mut map, "butler_refresh_metadata", d.butler_refresh_metadata),
            butler_empty_trash: get_bool(&mut map, "butler_empty_trash", d.butler_empty_trash),
            auto_collections_enabled: get_bool(&mut map, "auto_collections_enabled", d.auto_collections_enabled),
            min_collection_size: get_u32(&mut map, "min_collection_size", d.min_collection_size).clamp(1, 20),
            detect_local_extras: get_bool(&mut map, "detect_local_extras", d.detect_local_extras),
            write_nfo_on_save: get_bool(&mut map, "write_nfo_on_save", d.write_nfo_on_save),
            write_artwork_on_export: get_bool(&mut map, "write_artwork_on_export", d.write_artwork_on_export),
            auto_update_enabled: get_bool(&mut map, "auto_update_enabled", d.auto_update_enabled),
            auto_update_install: get_bool(&mut map, "auto_update_install", d.auto_update_install),
            update_channel: match get_non_empty(&mut map, "update_channel", d.update_channel).as_str() {
                "prerelease" => "prerelease".to_string(),
                _ => "stable".to_string(),
            },
            update_github_repo: d.update_github_repo,
            update_github_proxy: get_str(&mut map, "update_github_proxy", d.update_github_proxy),
            update_check_interval_hours: get_u32(
                &mut map,
                "update_check_interval_hours",
                d.update_check_interval_hours,
            )
            .clamp(1, 168),
        };
        if let Ok(mut g) = self.settings_cache.write() {
            *g = Some(parsed.clone());
        }
        Ok(parsed)
    }

    pub fn save_settings(&self, s: &AppSettings) -> Result<(), String> {
        let mut normalized = s.clone();
        normalized.update_github_repo = crate::core::updater::DEFAULT_GITHUB_REPO.to_string();
        normalized.update_github_proxy = s.update_github_proxy.trim().to_string();
        let now = now_iso();
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启设置保存事务失败: {e}"))?;
        let b = |v: bool| if v { "true" } else { "false" };
        let entries: Vec<(&str, String)> = vec![
            ("tmdb_api_key", s.tmdb_api_key.clone()),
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
            ("thumb_cache_max_mb", s.thumb_cache_max_mb.min(102_400).to_string()),
            ("butler_cleanup_sessions", b(s.butler_cleanup_sessions).to_string()),
            ("butler_refresh_metadata", b(s.butler_refresh_metadata).to_string()),
            ("butler_empty_trash", b(s.butler_empty_trash).to_string()),
            ("auto_collections_enabled", b(s.auto_collections_enabled).to_string()),
            ("min_collection_size", s.min_collection_size.clamp(1, 20).to_string()),
            ("detect_local_extras", b(s.detect_local_extras).to_string()),
            ("write_nfo_on_save", b(s.write_nfo_on_save).to_string()),
            ("write_artwork_on_export", b(s.write_artwork_on_export).to_string()),
            ("auto_update_enabled", b(s.auto_update_enabled).to_string()),
            ("auto_update_install", b(s.auto_update_install).to_string()),
            (
                "update_channel",
                if s.update_channel == "prerelease" {
                    "prerelease".to_string()
                } else {
                    "stable".to_string()
                },
            ),
            ("update_github_repo", normalized.update_github_repo.clone()),
            ("update_github_proxy", normalized.update_github_proxy.clone()),
            (
                "update_check_interval_hours",
                s.update_check_interval_hours.clamp(1, 168).to_string(),
            ),
        ];
        for (k, v) in entries {
            tx.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![k, v, now],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        if let Ok(mut g) = self.settings_cache.write() {
            *g = Some(normalized);
        }
        Ok(())
    }

    // ---------- Scan Jobs ----------

    pub fn create_scan_job(&self, library_id: Option<&str>) -> Result<i64, String> {
        let now = now_iso();
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO scan_jobs (library_id, status, started_at) VALUES (?1, 'running', ?2)",
            params![library_id, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }

    pub fn update_scan_job_progress(
        &self,
        job_id: i64,
        total: i64,
        processed: i64,
        matched: i64,
        failed: i64,
    ) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE scan_jobs SET total_files = ?1, processed_files = ?2,
                matched_count = ?3, failed_count = ?4
             WHERE id = ?5",
            params![total, processed, matched, failed, job_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE scan_jobs SET status = ?1, total_files = ?2, processed_files = ?3,
                matched_count = ?4, failed_count = ?5, finished_at = ?6, error_message = ?7
             WHERE id = ?8",
            params![status, total, processed, matched, failed, now_iso(), error, job_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_scan_job_status(&self, job_id: i64, status: &str) -> Result<bool, String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let n = conn
            .execute(
                "UPDATE scan_jobs SET status = ?1 WHERE id = ?2 AND status IN ('running', 'paused')",
                params![status, job_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    pub fn get_scan_job(&self, job_id: i64) -> Result<Option<ScanJobRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, library_id, status, total_files, processed_files, matched_count, failed_count,
                    started_at, finished_at, error_message
             FROM scan_jobs WHERE id = ?1",
            params![job_id],
            |r| {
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
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_recent_scan_jobs(&self, limit: usize) -> Result<Vec<ScanJobRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, library_id, status, total_files, processed_files, matched_count, failed_count,
                        started_at, finished_at, error_message
                 FROM scan_jobs ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit.clamp(1, 500) as i64], |r| {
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

    pub fn list_webhooks(&self, owner_filter: Option<&str>) -> Result<Vec<WebhookRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM alerts_log", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------- User Preferences ----------

    pub fn get_user_preferences(&self, user_id: &str) -> Result<UserPreferencesRecord, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
}
