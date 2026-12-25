use rusqlite::{params, OptionalExtension};

use crate::db::{
    now_iso, DailyPlaybackPoint, DashboardAnalytics, Database, PlaybackHistoryRecord,
    PlaybackStatsSummary, ProtocolBreakdown, TopItemStat, TopUserStat, UserItemDataRecord,
};

impl Database {
    pub fn get_user_item_data(
        &self,
        user_id: &str,
        item_id: &str,
    ) -> Result<UserItemDataRecord, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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

    pub fn list_user_item_data_for_user(
        &self,
        user_id: &str,
    ) -> Result<Vec<UserItemDataRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at
                 FROM user_item_data WHERE user_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(UserItemDataRecord {
                    user_id: r.get(0)?,
                    item_id: r.get(1)?,
                    position_ticks: r.get(2)?,
                    played: r.get::<_, i32>(3)? != 0,
                    play_count: r.get(4)?,
                    is_favorite: r.get::<_, i32>(5)? != 0,
                    last_played_at: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn set_playback_progress(
        &self,
        user_id: &str,
        item_id: &str,
        position_ticks: i64,
        mark_played: bool,
    ) -> Result<UserItemDataRecord, String> {
        let now = now_iso();
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        // 防乱序心跳污染 & 防片尾 60 秒内重复 stopped 重复累加 play_count
        let now_dt = chrono::Utc::now();
        let existing: Option<(i64, i32, String)> = conn
            .query_row(
                "SELECT position_ticks, played, updated_at FROM user_item_data WHERE user_id = ?1 AND item_id = ?2",
                params![user_id, item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((cur_pos, cur_played, ref cur_upd)) = existing {
            if let Ok(prev_dt) = chrono::DateTime::parse_from_rfc3339(cur_upd) {
                let elapsed = now_dt.signed_duration_since(prev_dt.with_timezone(&chrono::Utc)).num_seconds();
                if !mark_played && cur_played == 1 && cur_pos == 0 && (0..=3).contains(&elapsed) {
                    drop(conn);
                    return self.get_user_item_data(user_id, item_id);
                }
                if mark_played && cur_played == 1 && (0..=60).contains(&elapsed) {
                    // 60s 内已标记已看，不重复自增 play_count
                    conn.execute(
                        "UPDATE user_item_data SET position_ticks = 0, last_played_at = ?1, updated_at = ?1 WHERE user_id = ?2 AND item_id = ?3",
                        params![now, user_id, item_id],
                    )
                    .map_err(|e| e.to_string())?;
                    drop(conn);
                    return self.get_user_item_data(user_id, item_id);
                }
            }
        }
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;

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

    pub fn reset_item_progress(&self, user_id: &str, item_id: &str) -> Result<(), String> {
        let now = now_iso();
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE user_item_data SET position_ticks = 0, updated_at = ?1
             WHERE user_id = ?2 AND item_id = ?3",
            params![now, user_id, item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_item_playback_history(
        &self,
        item_id: &str,
        user_id_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PlaybackHistoryRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT h.id, h.user_id, u.username, h.item_id, m.title,
                        h.client_name, h.device_name, h.protocol, h.play_method,
                        h.bytes_sent, h.duration_watched_sec, h.started_at, h.stopped_at
                 FROM playback_history h
                 LEFT JOIN users u ON u.id = h.user_id
                 LEFT JOIN media_items m ON m.id = h.item_id
                 WHERE (h.item_id = ?1
                    OR h.item_id IN (SELECT id FROM media_items WHERE series_id = ?1 OR parent_id = ?1))
                   AND (?2 IS NULL OR h.user_id = ?2)
                 ORDER BY h.id DESC LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![item_id, user_id_filter, limit.clamp(1, 100) as i64],
                |r| {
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
}
