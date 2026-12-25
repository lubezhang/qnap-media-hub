use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::core::nfo::looks_like_raw_filename_title;
use crate::db::{normalize_dedup_title, Database};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AuditSummary {
    pub unmatched_count: i64,
    pub incomplete_count: i64,
    pub missing_episodes_count: i64,
    pub duplicate_groups_count: i64,
    pub duplicate_reclaimable_bytes: i64,
    pub missing_subtitles_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditUnmatchedItem {
    pub id: String,
    pub library_id: String,
    pub library_name: String,
    pub item_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub has_poster: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditIncompleteItem {
    pub id: String,
    pub library_id: String,
    pub library_name: String,
    pub item_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub missing_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditMissingEpisodeGroup {
    pub series_id: String,
    pub series_title: String,
    pub library_id: String,
    pub library_name: String,
    pub season_number: i32,
    pub existing_count: usize,
    pub max_episode: i32,
    pub missing_episodes: Vec<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDuplicateFile {
    pub item_id: String,
    pub file_id: String,
    pub title: String,
    pub path: String,
    pub size: i64,
    pub height: Option<i32>,
    pub video_codec: Option<String>,
    pub version_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDuplicateGroup {
    pub group_key: String,
    pub title: String,
    pub year: Option<i32>,
    pub library_id: String,
    pub library_name: String,
    pub file_count: usize,
    pub reclaimable_bytes: i64,
    pub files: Vec<AuditDuplicateFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditMissingSubtitleItem {
    pub id: String,
    pub library_id: String,
    pub library_name: String,
    pub item_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub missing_ep_count: i64,
    pub total_ep_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditResponse {
    pub tab: String,
    pub library_id: Option<String>,
    pub summary: AuditSummary,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub items: serde_json::Value,
}

fn is_zh_lang(raw: Option<&str>) -> bool {
    let Some(s) = raw else {
        return false;
    };
    let l = s.trim().to_ascii_lowercase();
    matches!(
        l.as_str(),
        "zh" | "zho" | "chi" | "chs" | "cht" | "cmn" | "yue" | "zh-cn" | "zh-tw" | "zh-hk" | "zh-hans" | "zh-hant"
    ) || l.starts_with("zh-")
}

fn path_looks_like_zh_sub(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    [".chs.", ".cht.", ".zh.", ".zho.", ".chi.", ".sc.", ".tc.", ".hans.", ".hant.", "_chs.", "_cht.", "_zh.", "简中", "繁中", "双语", "中字", "简体", "繁体"]
        .iter()
        .any(|k| l.contains(k))
}

struct FullAuditData {
    unmatched: Vec<AuditUnmatchedItem>,
    incomplete: Vec<AuditIncompleteItem>,
    missing_episodes: Vec<AuditMissingEpisodeGroup>,
    duplicates: Vec<AuditDuplicateGroup>,
    missing_subtitles: Vec<AuditMissingSubtitleItem>,
    summary: AuditSummary,
}

impl Database {
    fn compute_full_audit(&self, library_id: Option<&str>) -> Result<FullAuditData, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut lib_names: HashMap<String, String> = HashMap::new();
        let mut lib_types: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = conn
                .prepare("SELECT id, name, collection_type FROM libraries")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (id, name, ctype) in rows.flatten() {
                lib_names.insert(id.clone(), name);
                lib_types.insert(id, ctype);
            }
        }

        let target_lib = library_id.map(str::trim).filter(|s| !s.is_empty());
        let (lib_sql, lib_args): (&str, Vec<rusqlite::types::Value>) = if let Some(lid) = target_lib {
            ("AND m.library_id = ?", vec![lid.to_string().into()])
        } else {
            ("", Vec::new())
        };

        // 1 & 2) 未匹配 / 刮削残缺（排除 other 库）
        let mut unmatched = Vec::new();
        let mut incomplete = Vec::new();
        {
            let sql = format!(
                "SELECT m.id, m.library_id, m.item_type, m.title, m.year,
                        m.tmdb_id, m.imdb_id, m.plex_guid, m.overview, m.image_paths_json
                 FROM media_items m
                 WHERE m.trashed_at IS NULL AND m.item_type IN ('Movie', 'Series') {lib_sql}
                 ORDER BY m.library_id, m.title COLLATE NOCASE ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<i32>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, String>(9)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows.flatten() {
                let (id, lid, itype, title, year, tmdb, imdb, pguid, overview, imgs_json) = row;
                if lib_types.get(&lid).map(String::as_str) == Some("other") {
                    continue;
                }
                let lname = lib_names.get(&lid).cloned().unwrap_or_default();
                let imgs: crate::db::ImagePaths =
                    serde_json::from_str(&imgs_json).unwrap_or_default();
                let has_poster = imgs.primary.as_deref().is_some_and(|s| !s.trim().is_empty());
                let is_unmatched = tmdb.as_deref().is_none_or(|s| s.trim().is_empty())
                    && imdb.as_deref().is_none_or(|s| s.trim().is_empty())
                    && pguid.as_deref().is_none_or(|s| s.trim().is_empty());
                if is_unmatched {
                    unmatched.push(AuditUnmatchedItem {
                        id: id.clone(),
                        library_id: lid.clone(),
                        library_name: lname.clone(),
                        item_type: itype.clone(),
                        title: title.clone(),
                        year,
                        has_poster,
                    });
                }
                let mut missing = Vec::new();
                if !has_poster {
                    missing.push("poster".to_string());
                }
                if overview.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    missing.push("overview".to_string());
                }
                if looks_like_raw_filename_title(&title) {
                    missing.push("title".to_string());
                }
                if !missing.is_empty() {
                    incomplete.push(AuditIncompleteItem {
                        id,
                        library_id: lid,
                        library_name: lname,
                        item_type: itype,
                        title,
                        year,
                        missing_fields: missing,
                    });
                }
            }
        }

        // 3) 剧集断集检测（正片季 season_number > 0）
        let mut missing_episodes = Vec::new();
        {
            let mut series_meta: HashMap<String, (String, String)> = HashMap::new();
            let s_sql = format!(
                "SELECT m.id, m.title, m.library_id FROM media_items m
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Series' {lib_sql}"
            );
            let mut s_stmt = conn.prepare(&s_sql).map_err(|e| e.to_string())?;
            let s_rows = s_stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (sid, stitle, slid) in s_rows.flatten() {
                series_meta.insert(sid, (stitle, slid));
            }

            let e_sql = format!(
                "SELECT m.series_id, m.season_number, m.episode_number
                 FROM media_items m
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Episode'
                   AND m.series_id IS NOT NULL AND m.season_number > 0 AND m.episode_number > 0
                   {lib_sql}"
            );
            let mut e_stmt = conn.prepare(&e_sql).map_err(|e| e.to_string())?;
            let e_rows = e_stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i32>(1)?,
                        r.get::<_, i32>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            let mut grouped: HashMap<(String, i32), BTreeSet<i32>> = HashMap::new();
            for (sid, sn, en) in e_rows.flatten() {
                grouped.entry((sid, sn)).or_default().insert(en);
            }
            for ((sid, sn), eps) in grouped {
                let Some(&max_ep) = eps.iter().next_back() else {
                    continue;
                };
                if max_ep <= 1 || max_ep > 2000 {
                    continue;
                }
                let gaps: Vec<i32> = (1..=max_ep).filter(|n| !eps.contains(n)).collect();
                if !gaps.is_empty() {
                    let (stitle, slid) = series_meta
                        .get(&sid)
                        .cloned()
                        .unwrap_or_else(|| (sid.clone(), String::new()));
                    let lname = lib_names.get(&slid).cloned().unwrap_or_default();
                    missing_episodes.push(AuditMissingEpisodeGroup {
                        series_id: sid,
                        series_title: stitle,
                        library_id: slid,
                        library_name: lname,
                        season_number: sn,
                        existing_count: eps.len(),
                        max_episode: max_ep,
                        missing_episodes: gaps,
                    });
                }
            }
            missing_episodes.sort_by(|a, b| {
                a.series_title
                    .cmp(&b.series_title)
                    .then_with(|| a.season_number.cmp(&b.season_number))
            });
        }

        // 4) 重复影片与多版本占用空间检测
        let mut duplicates = Vec::new();
        {
            let sql = format!(
                "SELECT m.id, m.library_id, m.title, m.year, m.tmdb_id, m.imdb_id,
                        f.id, f.path, f.size, f.height, f.video_codec, f.version_label
                 FROM media_items m
                 INNER JOIN media_files f ON f.item_id = m.id
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Movie' {lib_sql}
                 ORDER BY f.size DESC"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i32>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, Option<i32>>(9)?,
                        r.get::<_, Option<String>>(10)?,
                        r.get::<_, Option<String>>(11)?,
                    ))
                })
                .map_err(|e| e.to_string())?;

            let mut groups: HashMap<String, AuditDuplicateGroup> = HashMap::new();
            for row in rows.flatten() {
                let (iid, lid, title, year, tmdb, imdb, fid, path, size, height, vcodec, vlabel) = row;
                if lib_types.get(&lid).map(String::as_str) == Some("other") {
                    continue;
                }
                let key = if let Some(tid) = tmdb.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{lid}:tmdb:{tid}")
                } else if let Some(imid) = imdb.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{lid}:imdb:{imid}")
                } else if let Some(y) = year {
                    let nt = normalize_dedup_title(&title);
                    if nt.is_empty() {
                        format!("{lid}:item:{iid}")
                    } else {
                        format!("{lid}:title:{nt}:{y}")
                    }
                } else {
                    format!("{lid}:item:{iid}")
                };
                let lname = lib_names.get(&lid).cloned().unwrap_or_default();
                let entry = groups.entry(key.clone()).or_insert_with(|| AuditDuplicateGroup {
                    group_key: key,
                    title: title.clone(),
                    year,
                    library_id: lid,
                    library_name: lname,
                    file_count: 0,
                    reclaimable_bytes: 0,
                    files: Vec::new(),
                });
                entry.files.push(AuditDuplicateFile {
                    item_id: iid,
                    file_id: fid,
                    title,
                    path,
                    size,
                    height,
                    video_codec: vcodec,
                    version_label: vlabel,
                });
            }
            for mut g in groups.into_values() {
                if g.files.len() >= 2 {
                    g.files.sort_by(|a, b| b.size.cmp(&a.size));
                    g.file_count = g.files.len();
                    g.reclaimable_bytes = g.files.iter().skip(1).map(|f| f.size.max(0)).sum();
                    duplicates.push(g);
                }
            }
            duplicates.sort_by(|a, b| b.reclaimable_bytes.cmp(&a.reclaimable_bytes));
        }

        // 5) 缺中文字幕检测（电影 & 剧集聚合）
        let mut missing_subtitles = Vec::new();
        {
            let mut zh_file_ids: HashSet<String> = HashSet::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT file_id, language, title FROM media_streams WHERE stream_type = 'Subtitle'",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                }) {
                    for (fid, lang, title) in rows.flatten() {
                        if is_zh_lang(lang.as_deref())
                            || title.as_deref().is_some_and(path_looks_like_zh_sub)
                            || title.as_deref().is_some_and(|t| {
                                let l = t.to_ascii_lowercase();
                                l.contains("chinese") || t.contains("中文")
                            })
                        {
                            zh_file_ids.insert(fid);
                        }
                    }
                }
            }
            if let Ok(mut stmt) =
                conn.prepare("SELECT file_id, language, path FROM external_subtitles")
            {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                }) {
                    for (fid, lang, path) in rows.flatten() {
                        if is_zh_lang(lang.as_deref()) || path_looks_like_zh_sub(&path) {
                            zh_file_ids.insert(fid);
                        }
                    }
                }
            }

            // 电影
            let m_sql = format!(
                "SELECT m.id, m.library_id, m.title, m.year, f.id
                 FROM media_items m
                 INNER JOIN media_files f ON f.item_id = m.id
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Movie' {lib_sql}"
            );
            let mut movie_state: HashMap<String, (String, String, Option<i32>, bool)> = HashMap::new();
            let mut m_stmt = conn.prepare(&m_sql).map_err(|e| e.to_string())?;
            let m_rows = m_stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i32>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (iid, lid, title, year, fid) in m_rows.flatten() {
                if lib_types.get(&lid).map(String::as_str) == Some("other") {
                    continue;
                }
                let has_zh = zh_file_ids.contains(&fid);
                let ent = movie_state
                    .entry(iid)
                    .or_insert_with(|| (lid, title, year, false));
                if has_zh {
                    ent.3 = true;
                }
            }
            for (iid, (lid, title, year, has_zh)) in movie_state {
                if !has_zh {
                    missing_subtitles.push(AuditMissingSubtitleItem {
                        id: iid,
                        library_id: lid.clone(),
                        library_name: lib_names.get(&lid).cloned().unwrap_or_default(),
                        item_type: "Movie".to_string(),
                        title,
                        year,
                        missing_ep_count: 1,
                        total_ep_count: 1,
                    });
                }
            }

            // 剧集按 series 聚合
            let ep_sql = format!(
                "SELECT m.series_id, m.id, f.id
                 FROM media_items m
                 INNER JOIN media_files f ON f.item_id = m.id
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Episode' AND m.series_id IS NOT NULL {lib_sql}"
            );
            let mut ep_zh: HashMap<(String, String), bool> = HashMap::new();
            let mut ep_stmt = conn.prepare(&ep_sql).map_err(|e| e.to_string())?;
            let ep_rows = ep_stmt
                .query_map(rusqlite::params_from_iter(lib_args.clone()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (sid, eid, fid) in ep_rows.flatten() {
                let ent = ep_zh.entry((sid, eid)).or_insert(false);
                if zh_file_ids.contains(&fid) {
                    *ent = true;
                }
            }
            let mut series_agg: HashMap<String, (i64, i64)> = HashMap::new();
            for ((sid, _eid), has_zh) in ep_zh {
                let ent = series_agg.entry(sid).or_insert((0, 0));
                ent.1 += 1;
                if !has_zh {
                    ent.0 += 1;
                }
            }
            let s_sql = format!(
                "SELECT m.id, m.library_id, m.title, m.year FROM media_items m
                 WHERE m.trashed_at IS NULL AND m.item_type = 'Series' {lib_sql}"
            );
            let mut s_stmt = conn.prepare(&s_sql).map_err(|e| e.to_string())?;
            let s_rows = s_stmt
                .query_map(rusqlite::params_from_iter(lib_args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i32>>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (sid, lid, title, year) in s_rows.flatten() {
                if let Some(&(miss, total)) = series_agg.get(&sid) {
                    if miss > 0 {
                        missing_subtitles.push(AuditMissingSubtitleItem {
                            id: sid,
                            library_id: lid.clone(),
                            library_name: lib_names.get(&lid).cloned().unwrap_or_default(),
                            item_type: "Series".to_string(),
                            title,
                            year,
                            missing_ep_count: miss,
                            total_ep_count: total,
                        });
                    }
                }
            }
            missing_subtitles.sort_by(|a, b| {
                b.missing_ep_count
                    .cmp(&a.missing_ep_count)
                    .then_with(|| a.title.cmp(&b.title))
            });
        }

        let dup_reclaim: i64 = duplicates.iter().map(|g| g.reclaimable_bytes).sum();
        let summary = AuditSummary {
            unmatched_count: unmatched.len() as i64,
            incomplete_count: incomplete.len() as i64,
            missing_episodes_count: missing_episodes.len() as i64,
            duplicate_groups_count: duplicates.len() as i64,
            duplicate_reclaimable_bytes: dup_reclaim,
            missing_subtitles_count: missing_subtitles.len() as i64,
        };
        Ok(FullAuditData {
            unmatched,
            incomplete,
            missing_episodes,
            duplicates,
            missing_subtitles,
            summary,
        })
    }

    pub fn audit_query(
        &self,
        library_id: Option<&str>,
        tab: &str,
        limit: usize,
        offset: usize,
    ) -> Result<AuditResponse, String> {
        let data = self.compute_full_audit(library_id)?;
        let cap = if limit == 0 { 50 } else { limit.min(200) };
        let clean_lib = library_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (norm_tab, total, items) = match tab.trim().to_ascii_lowercase().as_str() {
            "incomplete" => {
                let total = data.incomplete.len();
                let page: Vec<_> = data.incomplete.into_iter().skip(offset).take(cap).collect();
                ("incomplete", total, serde_json::to_value(page).unwrap_or_default())
            }
            "missing_episodes" => {
                let total = data.missing_episodes.len();
                let page: Vec<_> = data
                    .missing_episodes
                    .into_iter()
                    .skip(offset)
                    .take(cap)
                    .collect();
                (
                    "missing_episodes",
                    total,
                    serde_json::to_value(page).unwrap_or_default(),
                )
            }
            "duplicates" => {
                let total = data.duplicates.len();
                let page: Vec<_> = data.duplicates.into_iter().skip(offset).take(cap).collect();
                ("duplicates", total, serde_json::to_value(page).unwrap_or_default())
            }
            "missing_subtitles" => {
                let total = data.missing_subtitles.len();
                let page: Vec<_> = data
                    .missing_subtitles
                    .into_iter()
                    .skip(offset)
                    .take(cap)
                    .collect();
                (
                    "missing_subtitles",
                    total,
                    serde_json::to_value(page).unwrap_or_default(),
                )
            }
            _ => {
                let total = data.unmatched.len();
                let page: Vec<_> = data.unmatched.into_iter().skip(offset).take(cap).collect();
                ("unmatched", total, serde_json::to_value(page).unwrap_or_default())
            }
        };
        Ok(AuditResponse {
            tab: norm_tab.to_string(),
            library_id: clean_lib,
            summary: data.summary,
            total,
            offset,
            limit: cap,
            items,
        })
    }
}
