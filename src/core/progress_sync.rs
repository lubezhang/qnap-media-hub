use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::{normalize_dedup_title, now_iso, Database, MediaItemRecord, UserItemDataRecord};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEntry {
    pub item_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub tmdb_id: Option<String>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub plex_guid: Option<String>,
    #[serde(default)]
    pub series_title: Option<String>,
    #[serde(default)]
    pub series_tmdb_id: Option<String>,
    #[serde(default)]
    pub series_imdb_id: Option<String>,
    #[serde(default)]
    pub season_number: Option<i32>,
    #[serde(default)]
    pub episode_number: Option<i32>,
    #[serde(default)]
    pub played: bool,
    #[serde(default)]
    pub play_count: i32,
    #[serde(default)]
    pub position_ticks: i64,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub last_played_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressExportBundle {
    pub format: String,
    pub version: u32,
    pub user_id: String,
    pub exported_at: String,
    pub items: Vec<ProgressEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressImportSummary {
    pub format_detected: String,
    pub dry_run: bool,
    pub total_records: usize,
    pub matched: usize,
    pub updated: usize,
    pub skipped: usize,
    pub unmatched: usize,
    pub unmatched_samples: Vec<String>,
}

pub fn export_user_progress(db: &Database, user_id: &str) -> Result<ProgressExportBundle, String> {
    let all_data = db.list_user_item_data_for_user(user_id)?;
    let mut series_cache: HashMap<String, Option<MediaItemRecord>> = HashMap::new();
    let mut entries = Vec::new();
    for ud in all_data {
        if !ud.played && !ud.is_favorite && ud.position_ticks <= 0 && ud.play_count <= 0 {
            continue;
        }
        let Ok(Some(item)) = db.get_media_item(&ud.item_id) else {
            continue;
        };
        if !matches!(item.item_type.as_str(), "Movie" | "Episode") {
            continue;
        }
        let series_opt = if let Some(ref sid) = item.series_id {
            series_cache
                .entry(sid.clone())
                .or_insert_with(|| db.get_media_item(sid).ok().flatten())
                .clone()
        } else {
            None
        };
        entries.push(ProgressEntry {
            item_type: item.item_type,
            title: item.title,
            year: item.year,
            tmdb_id: item.tmdb_id,
            imdb_id: item.imdb_id,
            plex_guid: item.plex_guid,
            series_title: series_opt.as_ref().map(|s| s.title.clone()),
            series_tmdb_id: series_opt.as_ref().and_then(|s| s.tmdb_id.clone()),
            series_imdb_id: series_opt.as_ref().and_then(|s| s.imdb_id.clone()),
            season_number: item.season_number,
            episode_number: item.episode_number,
            played: ud.played,
            play_count: ud.play_count,
            position_ticks: ud.position_ticks,
            is_favorite: ud.is_favorite,
            last_played_at: ud.last_played_at,
        });
    }
    Ok(ProgressExportBundle {
        format: "qnap-media-hub-progress".to_string(),
        version: 1,
        user_id: user_id.to_string(),
        exported_at: now_iso(),
        items: entries,
    })
}

fn opt_str_or_num(v: Option<&Value>) -> Option<String> {
    let val = v?;
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn unix_to_iso(v: Option<&Value>) -> Option<String> {
    let ts = v?.as_i64()?;
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|dt: DateTime<Utc>| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn detect_format(requested: &str, payload: &Value) -> &'static str {
    match requested.trim().to_ascii_lowercase().as_str() {
        "qnap_hub" | "native" => return "qnap_hub",
        "trakt" => return "trakt",
        "jellyfin" | "emby" => return "jellyfin",
        "plex" => return "plex",
        _ => {}
    }
    if payload.get("format").and_then(|v| v.as_str()) == Some("qnap-media-hub-progress") {
        return "qnap_hub";
    }
    if payload.get("MediaContainer").is_some() {
        return "plex";
    }
    if let Some(items) = payload.get("Items").and_then(|v| v.as_array()) {
        if items
            .first()
            .is_some_and(|x| x.get("UserData").is_some() || x.get("ProviderIds").is_some())
        {
            return "jellyfin";
        }
    }
    if let Some(arr) = payload.as_array() {
        if arr
            .first()
            .is_some_and(|x| x.get("movie").is_some() || x.get("show").is_some() || x.get("seasons").is_some())
        {
            return "trakt";
        }
        if arr
            .first()
            .is_some_and(|x| x.get("UserData").is_some() || x.get("ProviderIds").is_some())
        {
            return "jellyfin";
        }
        if arr
            .first()
            .is_some_and(|x| x.get("ratingKey").is_some() || x.get("viewCount").is_some())
        {
            return "plex";
        }
    }
    "qnap_hub"
}

pub fn parse_progress_payload(
    requested_format: &str,
    payload: &Value,
) -> Result<(String, Vec<ProgressEntry>), String> {
    let fmt = detect_format(requested_format, payload);
    let mut out = Vec::new();
    match fmt {
        "qnap_hub" => {
            let arr = payload
                .get("items")
                .or_else(|| payload.as_array().map(|_| payload))
                .and_then(|v| v.as_array())
                .ok_or_else(|| "无法解析原生进度导出 JSON（缺少 items 数组）".to_string())?;
            for item in arr {
                if let Ok(entry) = serde_json::from_value::<ProgressEntry>(item.clone()) {
                    out.push(entry);
                }
            }
        }
        "trakt" => {
            let arr = payload
                .as_array()
                .ok_or_else(|| "Trakt 进度 JSON 应为数组".to_string())?;
            for row in arr {
                if let Some(m) = row.get("movie") {
                    let ids = m.get("ids");
                    out.push(ProgressEntry {
                        item_type: "Movie".to_string(),
                        title: m.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        year: m.get("year").and_then(|v| v.as_i64()).map(|n| n as i32),
                        tmdb_id: opt_str_or_num(ids.and_then(|i| i.get("tmdb"))),
                        imdb_id: opt_str_or_num(ids.and_then(|i| i.get("imdb"))),
                        plex_guid: None,
                        series_title: None,
                        series_tmdb_id: None,
                        series_imdb_id: None,
                        season_number: None,
                        episode_number: None,
                        played: true,
                        play_count: row.get("plays").and_then(|v| v.as_i64()).unwrap_or(1) as i32,
                        position_ticks: 0,
                        is_favorite: false,
                        last_played_at: opt_str_or_num(
                            row.get("last_watched_at").or_else(|| row.get("watched_at")),
                        ),
                    });
                } else if let Some(s) = row.get("show") {
                    let s_ids = s.get("ids");
                    let s_title = s.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let s_tmdb = opt_str_or_num(s_ids.and_then(|i| i.get("tmdb")));
                    let s_imdb = opt_str_or_num(s_ids.and_then(|i| i.get("imdb")));
                    if let Some(ep) = row.get("episode") {
                        out.push(ProgressEntry {
                            item_type: "Episode".to_string(),
                            title: ep.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            year: s.get("year").and_then(|v| v.as_i64()).map(|n| n as i32),
                            tmdb_id: opt_str_or_num(ep.get("ids").and_then(|i| i.get("tmdb"))),
                            imdb_id: opt_str_or_num(ep.get("ids").and_then(|i| i.get("imdb"))),
                            plex_guid: None,
                            series_title: Some(s_title.clone()),
                            series_tmdb_id: s_tmdb.clone(),
                            series_imdb_id: s_imdb.clone(),
                            season_number: ep.get("season").and_then(|v| v.as_i64()).map(|n| n as i32),
                            episode_number: ep.get("number").and_then(|v| v.as_i64()).map(|n| n as i32),
                            played: true,
                            play_count: 1,
                            position_ticks: 0,
                            is_favorite: false,
                            last_played_at: opt_str_or_num(row.get("watched_at")),
                        });
                    } else if let Some(seasons) = row.get("seasons").and_then(|v| v.as_array()) {
                        for season in seasons {
                            let snum = season.get("number").and_then(|v| v.as_i64()).map(|n| n as i32);
                            if let Some(eps) = season.get("episodes").and_then(|v| v.as_array()) {
                                for ep in eps {
                                    out.push(ProgressEntry {
                                        item_type: "Episode".to_string(),
                                        title: String::new(),
                                        year: s.get("year").and_then(|v| v.as_i64()).map(|n| n as i32),
                                        tmdb_id: None,
                                        imdb_id: None,
                                        plex_guid: None,
                                        series_title: Some(s_title.clone()),
                                        series_tmdb_id: s_tmdb.clone(),
                                        series_imdb_id: s_imdb.clone(),
                                        season_number: snum,
                                        episode_number: ep.get("number").and_then(|v| v.as_i64()).map(|n| n as i32),
                                        played: true,
                                        play_count: ep.get("plays").and_then(|v| v.as_i64()).unwrap_or(1) as i32,
                                        position_ticks: 0,
                                        is_favorite: false,
                                        last_played_at: opt_str_or_num(ep.get("last_watched_at")),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        "jellyfin" => {
            let arr = payload
                .get("Items")
                .and_then(|v| v.as_array())
                .or_else(|| payload.as_array())
                .ok_or_else(|| "Jellyfin 进度 JSON 缺少 Items 数组".to_string())?;
            for row in arr {
                let itype = row.get("Type").and_then(|v| v.as_str()).unwrap_or("Movie");
                if !matches!(itype, "Movie" | "Episode") {
                    continue;
                }
                let pids = row.get("ProviderIds");
                let ud = row.get("UserData").unwrap_or(&Value::Null);
                let played = ud.get("Played").and_then(|v| v.as_bool()).unwrap_or(false);
                let pos = ud
                    .get("PlaybackPositionTicks")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let fav = ud.get("IsFavorite").and_then(|v| v.as_bool()).unwrap_or(false);
                let pcount = ud.get("PlayCount").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                if !played && !fav && pos <= 0 && pcount <= 0 {
                    continue;
                }
                out.push(ProgressEntry {
                    item_type: itype.to_string(),
                    title: row.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    year: row.get("ProductionYear").and_then(|v| v.as_i64()).map(|n| n as i32),
                    tmdb_id: opt_str_or_num(pids.and_then(|p| p.get("Tmdb"))),
                    imdb_id: opt_str_or_num(pids.and_then(|p| p.get("Imdb"))),
                    plex_guid: None,
                    series_title: opt_str_or_num(row.get("SeriesName")),
                    series_tmdb_id: None,
                    series_imdb_id: None,
                    season_number: row.get("ParentIndexNumber").and_then(|v| v.as_i64()).map(|n| n as i32),
                    episode_number: row.get("IndexNumber").and_then(|v| v.as_i64()).map(|n| n as i32),
                    played,
                    play_count: pcount,
                    position_ticks: pos,
                    is_favorite: fav,
                    last_played_at: opt_str_or_num(ud.get("LastPlayedDate")),
                });
            }
        }
        "plex" => {
            let arr = payload
                .get("MediaContainer")
                .and_then(|mc| mc.get("Metadata"))
                .and_then(|v| v.as_array())
                .or_else(|| payload.as_array())
                .ok_or_else(|| "Plex 进度 JSON 缺少 MediaContainer.Metadata 数组".to_string())?;
            for row in arr {
                let raw_type = row.get("type").and_then(|v| v.as_str()).unwrap_or("movie");
                let itype = match raw_type {
                    "episode" => "Episode",
                    "movie" => "Movie",
                    _ => continue,
                };
                let mut tmdb_id = None;
                let mut imdb_id = None;
                let plex_guid = opt_str_or_num(row.get("guid"));
                if let Some(guids) = row.get("Guid").and_then(|v| v.as_array()) {
                    for g in guids {
                        if let Some(id_str) = g.get("id").and_then(|v| v.as_str()) {
                            if let Some(v) = id_str.strip_prefix("tmdb://") {
                                tmdb_id = Some(v.to_string());
                            } else if let Some(v) = id_str.strip_prefix("imdb://") {
                                imdb_id = Some(v.to_string());
                            }
                        }
                    }
                }
                let view_count = row.get("viewCount").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let view_offset_ms = row.get("viewOffset").and_then(|v| v.as_i64()).unwrap_or(0);
                let played = view_count > 0;
                if !played && view_offset_ms <= 0 {
                    continue;
                }
                out.push(ProgressEntry {
                    item_type: itype.to_string(),
                    title: row.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    year: row.get("year").and_then(|v| v.as_i64()).map(|n| n as i32),
                    tmdb_id,
                    imdb_id,
                    plex_guid,
                    series_title: opt_str_or_num(row.get("grandparentTitle")),
                    series_tmdb_id: None,
                    series_imdb_id: None,
                    season_number: row.get("parentIndex").and_then(|v| v.as_i64()).map(|n| n as i32),
                    episode_number: row.get("index").and_then(|v| v.as_i64()).map(|n| n as i32),
                    played,
                    play_count: view_count,
                    position_ticks: view_offset_ms * 10_000,
                    is_favorite: false,
                    last_played_at: unix_to_iso(row.get("lastViewedAt")),
                });
            }
        }
        _ => return Err("不支持的进度导入格式".to_string()),
    }
    Ok((fmt.to_string(), out))
}

pub fn import_user_progress(
    db: &Database,
    target_user_id: &str,
    allowed_libs: Option<&[String]>,
    format_detected: &str,
    entries: &[ProgressEntry],
    merge_mode: &str,
    dry_run: bool,
) -> Result<ProgressImportSummary, String> {
    let overwrite = merge_mode.eq_ignore_ascii_case("overwrite");
    let libs = db.list_libraries()?;
    let allowed_set: Option<HashSet<String>> =
        allowed_libs.map(|v| v.iter().cloned().collect());

    let mut movies_by_tmdb: HashMap<String, String> = HashMap::new();
    let mut movies_by_imdb: HashMap<String, String> = HashMap::new();
    let mut movies_by_guid: HashMap<String, String> = HashMap::new();
    let mut movies_by_title_year: HashMap<(String, Option<i32>), String> = HashMap::new();
    let mut movies_by_title: HashMap<String, String> = HashMap::new();

    let mut series_by_tmdb: HashMap<String, String> = HashMap::new();
    let mut series_by_imdb: HashMap<String, String> = HashMap::new();
    let mut series_by_title: HashMap<String, String> = HashMap::new();
    let mut ep_by_tmdb: HashMap<String, String> = HashMap::new();
    let mut ep_by_key: HashMap<(String, i32, i32), String> = HashMap::new();

    for lib in libs {
        if let Some(ref set) = allowed_set {
            if !set.contains(&lib.id) {
                continue;
            }
        }
        for it in db.list_items_in_library(&lib.id)? {
            if it.trashed_at.is_some() {
                continue;
            }
            match it.item_type.as_str() {
                "Movie" => {
                    if let Some(ref t) = it.tmdb_id {
                        movies_by_tmdb.entry(t.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    if let Some(ref i) = it.imdb_id {
                        movies_by_imdb.entry(i.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    if let Some(ref g) = it.plex_guid {
                        movies_by_guid.entry(g.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    let nt = normalize_dedup_title(&it.title);
                    if !nt.is_empty() {
                        movies_by_title_year.entry((nt.clone(), it.year)).or_insert_with(|| it.id.clone());
                        movies_by_title.entry(nt).or_insert_with(|| it.id.clone());
                    }
                }
                "Series" => {
                    if let Some(ref t) = it.tmdb_id {
                        series_by_tmdb.entry(t.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    if let Some(ref i) = it.imdb_id {
                        series_by_imdb.entry(i.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    let nt = normalize_dedup_title(&it.title);
                    if !nt.is_empty() {
                        series_by_title.entry(nt).or_insert_with(|| it.id.clone());
                    }
                }
                "Episode" => {
                    if let Some(ref t) = it.tmdb_id {
                        ep_by_tmdb.entry(t.trim().to_ascii_lowercase()).or_insert_with(|| it.id.clone());
                    }
                    if let (Some(sid), Some(sn), Some(en)) =
                        (it.series_id, it.season_number, it.episode_number)
                    {
                        ep_by_key.entry((sid, sn, en)).or_insert(it.id);
                    }
                }
                _ => {}
            }
        }
    }

    let mut matched = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut unmatched = 0usize;
    let mut unmatched_samples = Vec::new();
    let mut pending_writes: Vec<UserItemDataRecord> = Vec::new();

    for e in entries {
        let hit = if e.item_type.eq_ignore_ascii_case("Episode") {
            e.tmdb_id
                .as_deref()
                .and_then(|t| ep_by_tmdb.get(&t.trim().to_ascii_lowercase()))
                .cloned()
                .or_else(|| {
                    let sid = e
                        .series_tmdb_id
                        .as_deref()
                        .and_then(|t| series_by_tmdb.get(&t.trim().to_ascii_lowercase()))
                        .or_else(|| {
                            e.series_imdb_id
                                .as_deref()
                                .and_then(|i| series_by_imdb.get(&i.trim().to_ascii_lowercase()))
                        })
                        .or_else(|| {
                            e.series_title
                                .as_deref()
                                .and_then(|t| series_by_title.get(&normalize_dedup_title(t)))
                        })?;
                    let sn = e.season_number?;
                    let en = e.episode_number?;
                    ep_by_key.get(&(sid.clone(), sn, en)).cloned()
                })
        } else {
            e.tmdb_id
                .as_deref()
                .and_then(|t| movies_by_tmdb.get(&t.trim().to_ascii_lowercase()))
                .or_else(|| {
                    e.imdb_id
                        .as_deref()
                        .and_then(|i| movies_by_imdb.get(&i.trim().to_ascii_lowercase()))
                })
                .or_else(|| {
                    e.plex_guid
                        .as_deref()
                        .and_then(|g| movies_by_guid.get(&g.trim().to_ascii_lowercase()))
                })
                .or_else(|| {
                    let nt = normalize_dedup_title(&e.title);
                    if nt.is_empty() {
                        None
                    } else {
                        movies_by_title_year
                            .get(&(nt.clone(), e.year))
                            .or_else(|| movies_by_title.get(&nt))
                    }
                })
                .cloned()
        };

        let Some(item_id) = hit else {
            unmatched += 1;
            if unmatched_samples.len() < 20 {
                let label = if e.item_type.eq_ignore_ascii_case("Episode") {
                    format!(
                        "{} S{:02}E{:02}",
                        e.series_title.as_deref().unwrap_or(&e.title),
                        e.season_number.unwrap_or(0),
                        e.episode_number.unwrap_or(0)
                    )
                } else {
                    match e.year {
                        Some(y) => format!("{} ({y})", e.title),
                        None => e.title.clone(),
                    }
                };
                unmatched_samples.push(label);
            }
            continue;
        };

        matched += 1;
        if dry_run {
            updated += 1;
            continue;
        }
        let existing = db
            .get_user_item_data(target_user_id, &item_id)
            .unwrap_or_default();
        let next = if overwrite {
            UserItemDataRecord {
                user_id: target_user_id.to_string(),
                item_id,
                position_ticks: e.position_ticks.max(0),
                played: e.played,
                play_count: e.play_count.max(if e.played { 1 } else { 0 }),
                is_favorite: e.is_favorite,
                last_played_at: e.last_played_at.clone().or(existing.last_played_at),
            }
        } else {
            let next_played = existing.played || e.played;
            let next_pos = existing.position_ticks.max(e.position_ticks.max(0));
            let next_count = existing.play_count.max(e.play_count);
            let next_fav = existing.is_favorite || e.is_favorite;
            if next_played == existing.played
                && next_pos == existing.position_ticks
                && next_count == existing.play_count
                && next_fav == existing.is_favorite
            {
                skipped += 1;
                continue;
            }
            UserItemDataRecord {
                user_id: target_user_id.to_string(),
                item_id,
                position_ticks: next_pos,
                played: next_played,
                play_count: next_count,
                is_favorite: next_fav,
                last_played_at: match (existing.last_played_at, e.last_played_at.clone()) {
                    (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
                    (a, b) => a.or(b),
                },
            }
        };
        pending_writes.push(next);
    }

    if !dry_run && !pending_writes.is_empty() {
        let now = now_iso();
        db.run_in_write_transaction(|tx| {
            for rec in &pending_writes {
                tx.execute(
                    "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(user_id, item_id) DO UPDATE SET
                        position_ticks = excluded.position_ticks,
                        played = excluded.played,
                        play_count = excluded.play_count,
                        is_favorite = excluded.is_favorite,
                        last_played_at = excluded.last_played_at,
                        updated_at = excluded.updated_at",
                    rusqlite::params![
                        rec.user_id,
                        rec.item_id,
                        rec.position_ticks,
                        rec.played as i32,
                        rec.play_count,
                        rec.is_favorite as i32,
                        rec.last_played_at,
                        now,
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(())
        })?;
        updated = pending_writes.len();
    }

    let _ = json!({});
    Ok(ProgressImportSummary {
        format_detected: format_detected.to_string(),
        dry_run,
        total_records: entries.len(),
        matched,
        updated,
        skipped,
        unmatched,
        unmatched_samples,
    })
}
