use std::collections::{HashMap, HashSet};

use rusqlite::{params, OptionalExtension};

use crate::db::{
    canonical_person_id, canonical_studio_id, now_iso, row_to_media_item, stable_id,
    BatchLoadOpts, Database, ImagePaths, ItemQuery, LibraryCounts, MediaBatchContext,
    MediaEditPatch, MediaExtraRecord, MediaFileRecord, MediaItemRecord, PersonEntry,
    PersonSummary, StudioSummary, UserItemDataRecord, MEDIA_ITEM_COLS, MEDIA_ITEM_COLS_M,
};

const BATCH_CHUNK: usize = 500;

fn can_use_fts5_trigram(raw: &str) -> bool {
    raw.chars().filter(|c| !c.is_whitespace()).count() >= 3
}

fn fts5_escape_phrase(raw: &str) -> String {
    let escaped = raw.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn normalize_dedup_title(title: &str) -> String {
    title
        .trim()
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '·' | ':'
                        | '：'
                        | '-'
                        | '_'
                        | '.'
                        | ','
                        | '，'
                        | '、'
                        | '!'
                        | '！'
                        | '?'
                        | '？'
                        | '/'
                        | '\\'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '['
                        | ']'
                        | '【'
                        | '】'
                        | '\''
                        | '"'
                )
        })
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn clean_opt_id(v: Option<&str>) -> Option<String> {
    v.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn is_split_apart(item: &MediaItemRecord) -> bool {
    item.item_prefs
        .get("split_apart")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn tmdb_col_namespace(id: &str) -> &'static str {
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
        "tmdb"
    } else if id.starts_with("plex:") {
        "plex"
    } else if id.starts_with("tvmaze:") {
        "tvmaze"
    } else if id.starts_with("imdb:") || id.starts_with("tt") {
        "imdb"
    } else {
        "other"
    }
}

fn has_conflicting_ids(
    a_plex: Option<&str>,
    a_tmdb: Option<&str>,
    a_imdb: Option<&str>,
    b_plex: Option<&str>,
    b_tmdb: Option<&str>,
    b_imdb: Option<&str>,
) -> bool {
    if let (Some(ap), Some(bp)) = (clean_opt_id(a_plex), clean_opt_id(b_plex)) {
        if ap != bp {
            return true;
        }
    }
    if let (Some(at), Some(bt)) = (clean_opt_id(a_tmdb), clean_opt_id(b_tmdb)) {
        if tmdb_col_namespace(&at) == tmdb_col_namespace(&bt) && at != bt {
            return true;
        }
    }
    if let (Some(ai), Some(bi)) = (clean_opt_id(a_imdb), clean_opt_id(b_imdb)) {
        if ai != bi {
            return true;
        }
    }
    false
}

fn normalize_path_slashes(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

fn build_lib_roots_for_dedup(paths: &[String]) -> Vec<(usize, String)> {
    let mut roots: Vec<(usize, String)> = Vec::new();
    for (idx, raw) in paths.iter().enumerate() {
        let norm = normalize_path_slashes(raw);
        if !norm.is_empty() {
            roots.push((idx, norm.clone()));
        }
        if let Ok(canon) = std::fs::canonicalize(raw) {
            let cnorm = normalize_path_slashes(&canon.to_string_lossy());
            if !cnorm.is_empty() && cnorm != norm {
                roots.push((idx, cnorm));
            }
        }
    }
    // 长前缀优先，避免嵌套根目录误匹配
    roots.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    roots
}

fn extract_top_show_dir_key(lib_roots: &[(usize, String)], file_path: &str) -> Option<String> {
    let norm_file = file_path.trim().replace('\\', "/");
    for (root_idx, root_norm) in lib_roots {
        if let Some(rest) = norm_file.strip_prefix(root_norm.as_str()) {
            let Some(after_slash) = rest.strip_prefix('/') else {
                continue;
            };
            let mut segs: Vec<&str> = after_slash.split('/').filter(|s| !s.is_empty()).collect();
            // 至少包含 <show_dir>/<file> 两段，跳过直接平铺在媒体库根目录下的文件
            if segs.len() < 2 {
                return None;
            }
            // 移除视频文件名
            segs.pop();
            // 从父目录向上仅剥离 Season / Specials 季目录层，保留多级分类目录下的独立剧集路径
            while segs.len() >= 2
                && segs
                    .last()
                    .is_some_and(|name| crate::core::parser::is_season_dir_name(name))
            {
                segs.pop();
            }
            return Some(format!("{root_idx}:{}", segs.join("/")));
        }
    }
    None
}

fn collect_same_dir_series_groups(
    conn: &rusqlite::Connection,
    library_id: &str,
    valid_series_ids: &HashSet<&str>,
) -> Result<Vec<Vec<String>>, String> {
    if valid_series_ids.len() < 2 {
        return Ok(Vec::new());
    }
    let paths_json: Option<String> = conn
        .query_row(
            "SELECT paths_json FROM libraries WHERE id = ?1",
            params![library_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(pj) = paths_json else {
        return Ok(Vec::new());
    };
    let lib_paths: Vec<String> = serde_json::from_str(&pj).unwrap_or_default();
    if lib_paths.is_empty() {
        return Ok(Vec::new());
    }
    let lib_roots = build_lib_roots_for_dedup(&lib_paths);
    if lib_roots.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT ep.series_id, mf.path
             FROM media_items ep
             JOIN media_files mf ON mf.item_id = ep.id
             WHERE ep.library_id = ?1
               AND ep.item_type = 'Episode'
               AND ep.trashed_at IS NULL
               AND ep.series_id IS NOT NULL",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![library_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    let mut dir_to_series: HashMap<String, HashSet<String>> = HashMap::new();
    for row in rows.flatten() {
        let (sid, fpath) = row;
        if !valid_series_ids.contains(sid.as_str()) {
            continue;
        }
        if let Some(dir_key) = extract_top_show_dir_key(&lib_roots, &fpath) {
            dir_to_series.entry(dir_key).or_default().insert(sid);
        }
    }
    Ok(dir_to_series
        .into_values()
        .filter(|s| s.len() >= 2)
        .map(|s| s.into_iter().collect())
        .collect())
}

fn candidate_matches_work(
    item: &MediaItemRecord,
    plex_guid: Option<&str>,
    tmdb_id: Option<&str>,
    imdb_id: Option<&str>,
    title: &str,
    year: Option<i32>,
) -> bool {
    if is_split_apart(item) {
        return false;
    }
    if let (Some(a), Some(b)) = (clean_opt_id(item.plex_guid.as_deref()), clean_opt_id(plex_guid)) {
        if a == b {
            return true;
        }
    }
    if let (Some(a), Some(b)) = (clean_opt_id(item.tmdb_id.as_deref()), clean_opt_id(tmdb_id)) {
        if a == b {
            return true;
        }
    }
    if let (Some(a), Some(b)) = (clean_opt_id(item.imdb_id.as_deref()), clean_opt_id(imdb_id)) {
        if a == b {
            return true;
        }
    }
    if has_conflicting_ids(
        item.plex_guid.as_deref(),
        item.tmdb_id.as_deref(),
        item.imdb_id.as_deref(),
        plex_guid,
        tmdb_id,
        imdb_id,
    ) {
        return false;
    }
    if year.is_some() && item.year == year {
        let na = normalize_dedup_title(&item.title);
        let nb = normalize_dedup_title(title);
        if !na.is_empty() && na == nb {
            return true;
        }
    }
    false
}

fn items_represent_same_work(a: &MediaItemRecord, b: &MediaItemRecord) -> bool {
    if is_split_apart(a) || is_split_apart(b) {
        return false;
    }
    candidate_matches_work(
        a,
        b.plex_guid.as_deref(),
        b.tmdb_id.as_deref(),
        b.imdb_id.as_deref(),
        &b.title,
        b.year,
    )
}

fn item_quality_score(item: &MediaItemRecord) -> usize {
    let mut score = 0usize;
    if item.plex_guid.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 4;
    }
    if item.tmdb_id.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 3;
    }
    if item.imdb_id.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 3;
    }
    if item.image_paths.primary.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 4;
    }
    if item.image_paths.backdrop.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 2;
    }
    if item.overview.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        score += 2;
    }
    if !item.people.is_empty() {
        score += 2;
    }
    if !item.genres.is_empty() {
        score += 1;
    }
    if item.rating.is_some() {
        score += 1;
    }
    score
}

fn migrate_item_references(
    conn: &rusqlite::Connection,
    primary_id: &str,
    dup_id: &str,
) -> Result<(), String> {
    if primary_id == dup_id {
        return Ok(());
    }
    conn.execute(
        "UPDATE media_files SET item_id = ?1 WHERE item_id = ?2",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at, updated_at)
         SELECT user_id, ?1, position_ticks, played, play_count, is_favorite, last_played_at, updated_at
         FROM user_item_data WHERE item_id = ?2
         ON CONFLICT(user_id, item_id) DO UPDATE SET
            position_ticks = MAX(user_item_data.position_ticks, excluded.position_ticks),
            played = MAX(user_item_data.played, excluded.played),
            play_count = MAX(user_item_data.play_count, excluded.play_count),
            is_favorite = MAX(user_item_data.is_favorite, excluded.is_favorite),
            last_played_at = CASE
                WHEN excluded.last_played_at IS NULL THEN user_item_data.last_played_at
                WHEN user_item_data.last_played_at IS NULL THEN excluded.last_played_at
                WHEN excluded.last_played_at > user_item_data.last_played_at THEN excluded.last_played_at
                ELSE user_item_data.last_played_at
            END,
            updated_at = MAX(user_item_data.updated_at, excluded.updated_at)",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM user_item_data WHERE item_id = ?1",
        params![dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR IGNORE INTO collection_items (collection_id, item_id, sort_order)
         SELECT collection_id, ?1, sort_order FROM collection_items WHERE item_id = ?2",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM collection_items WHERE item_id = ?1",
        params![dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM playlist_items WHERE item_id = ?2 AND playlist_id IN (SELECT playlist_id FROM playlist_items WHERE item_id = ?1)",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE playlist_items SET item_id = ?1 WHERE item_id = ?2",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE playback_history SET item_id = ?1 WHERE item_id = ?2",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE media_extras SET item_id = ?1 WHERE item_id = ?2",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn backfill_primary_metadata(
    conn: &rusqlite::Connection,
    primary: &mut MediaItemRecord,
    dup: &MediaItemRecord,
) -> Result<(), String> {
    if primary.metadata_locked {
        return Ok(());
    }
    let mut changed = false;
    if primary.original_title.is_none() && dup.original_title.is_some() {
        primary.original_title = dup.original_title.clone();
        changed = true;
    }
    if primary.year.is_none() && dup.year.is_some() {
        primary.year = dup.year;
        changed = true;
    }
    if primary.overview.as_deref().unwrap_or("").trim().is_empty()
        && dup.overview.as_deref().is_some_and(|s| !s.trim().is_empty())
    {
        primary.overview = dup.overview.clone();
        changed = true;
    }
    if primary.premiere_date.is_none() && dup.premiere_date.is_some() {
        primary.premiere_date = dup.premiere_date.clone();
        changed = true;
    }
    if primary.runtime_ticks.is_none() && dup.runtime_ticks.is_some() {
        primary.runtime_ticks = dup.runtime_ticks;
        changed = true;
    }
    if primary.rating.is_none() && dup.rating.is_some() {
        primary.rating = dup.rating;
        changed = true;
    }
    let dup_tmdb_is_numeric = dup
        .tmdb_id
        .as_deref()
        .and_then(|s| clean_opt_id(Some(s)))
        .is_some_and(|s| tmdb_col_namespace(&s) == "tmdb");
    let primary_tmdb_is_numeric = primary
        .tmdb_id
        .as_deref()
        .and_then(|s| clean_opt_id(Some(s)))
        .is_some_and(|s| tmdb_col_namespace(&s) == "tmdb");
    if (dup_tmdb_is_numeric && !primary_tmdb_is_numeric)
        || (primary.tmdb_id.is_none() && dup.tmdb_id.is_some())
    {
        primary.tmdb_id = dup.tmdb_id.clone();
        changed = true;
    }
    if primary.imdb_id.is_none() && dup.imdb_id.is_some() {
        primary.imdb_id = dup.imdb_id.clone();
        changed = true;
    }
    if primary.plex_guid.is_none() && dup.plex_guid.is_some() {
        primary.plex_guid = dup.plex_guid.clone();
        changed = true;
    }
    if primary.tagline.is_none() && dup.tagline.is_some() {
        primary.tagline = dup.tagline.clone();
        changed = true;
    }
    if primary.content_rating.is_none() && dup.content_rating.is_some() {
        primary.content_rating = dup.content_rating.clone();
        changed = true;
    }
    if primary.genres.is_empty() && !dup.genres.is_empty() {
        primary.genres = dup.genres.clone();
        changed = true;
    }
    if primary.people.is_empty() && !dup.people.is_empty() {
        primary.people = dup.people.clone();
        changed = true;
    }
    if primary.studios.is_empty() && !dup.studios.is_empty() {
        primary.studios = dup.studios.clone();
        changed = true;
    }
    if primary.image_paths.primary.is_none() && dup.image_paths.primary.is_some() {
        primary.image_paths.primary = dup.image_paths.primary.clone();
        changed = true;
    }
    if primary.image_paths.backdrop.is_none() && dup.image_paths.backdrop.is_some() {
        primary.image_paths.backdrop = dup.image_paths.backdrop.clone();
        changed = true;
    }
    if primary.image_paths.logo.is_none() && dup.image_paths.logo.is_some() {
        primary.image_paths.logo = dup.image_paths.logo.clone();
        changed = true;
    }
    if primary.image_paths.thumb.is_none() && dup.image_paths.thumb.is_some() {
        primary.image_paths.thumb = dup.image_paths.thumb.clone();
        changed = true;
    }
    if changed {
        let genres_json = serde_json::to_string(&primary.genres).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&primary.people).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&primary.studios).unwrap_or_else(|_| "[]".into());
        let image_paths_json =
            serde_json::to_string(&primary.image_paths).unwrap_or_else(|_| "{}".into());
        conn.execute(
            "UPDATE media_items SET
                original_title = ?1, year = ?2, overview = ?3, premiere_date = ?4,
                runtime_ticks = ?5, rating = ?6, tmdb_id = ?7, imdb_id = ?8, plex_guid = ?9,
                tagline = ?10, content_rating = ?11, genres_json = ?12, people_json = ?13,
                studios_json = ?14, image_paths_json = ?15, updated_at = ?16
             WHERE id = ?17",
            params![
                primary.original_title,
                primary.year,
                primary.overview,
                primary.premiere_date,
                primary.runtime_ticks,
                primary.rating,
                primary.tmdb_id,
                primary.imdb_id,
                primary.plex_guid,
                primary.tagline,
                primary.content_rating,
                genres_json,
                people_json,
                studios_json,
                image_paths_json,
                now_iso(),
                primary.id,
            ],
        )
        .map_err(|e| e.to_string())?;
        sync_media_people_on_conn(conn, &primary.id, &primary.people);
    }
    Ok(())
}

fn merge_series_into_conn(
    conn: &rusqlite::Connection,
    primary_id: &str,
    dup_id: &str,
) -> Result<(), String> {
    if primary_id == dup_id {
        return Ok(());
    }
    let mut primary_seasons: HashMap<i32, String> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, COALESCE(season_number, 1) FROM media_items
                 WHERE parent_id = ?1 AND item_type = 'Season'
                 ORDER BY (trashed_at IS NOT NULL) ASC, metadata_locked DESC, date_added ASC, id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![primary_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            primary_seasons.entry(row.1).or_insert(row.0);
        }
    }
    let dup_seasons: Vec<(String, i32, bool)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, COALESCE(season_number, 1), (trashed_at IS NULL) FROM media_items
                 WHERE parent_id = ?1 AND item_type = 'Season'",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![dup_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    for (dup_season_id, season_num, dup_is_active) in dup_seasons {
        if let Some(pri_season_id) = primary_seasons.get(&season_num).cloned() {
            if dup_is_active {
                conn.execute(
                    "UPDATE media_items SET trashed_at = NULL WHERE id = ?1 AND trashed_at IS NOT NULL",
                    params![pri_season_id],
                )
                .map_err(|e| e.to_string())?;
            }
            conn.execute(
                "UPDATE media_items SET parent_id = ?1, series_id = ?2
                 WHERE parent_id = ?3 AND item_type = 'Episode'",
                params![pri_season_id, primary_id, dup_season_id],
            )
            .map_err(|e| e.to_string())?;
            migrate_item_references(conn, &pri_season_id, &dup_season_id)?;
            conn.execute("DELETE FROM media_items WHERE id = ?1", params![dup_season_id])
                .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "UPDATE media_items SET parent_id = ?1, series_id = ?1 WHERE id = ?2",
                params![primary_id, dup_season_id],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "UPDATE media_items SET series_id = ?1 WHERE parent_id = ?2 AND item_type = 'Episode'",
                params![primary_id, dup_season_id],
            )
            .map_err(|e| e.to_string())?;
            primary_seasons.insert(season_num, dup_season_id);
        }
    }
    conn.execute(
        "UPDATE media_items SET series_id = ?1 WHERE series_id = ?2 AND item_type = 'Episode'",
        params![primary_id, dup_id],
    )
    .map_err(|e| e.to_string())?;
    migrate_item_references(conn, primary_id, dup_id)?;
    conn.execute("DELETE FROM media_items WHERE id = ?1", params![dup_id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn deduplicate_seasons_and_episodes_conn(
    conn: &rusqlite::Connection,
    library_id: &str,
    only_series_id: Option<&str>,
) -> Result<usize, String> {
    let mut merged = 0usize;
    let series_ids: Vec<String> = if let Some(sid) = only_series_id {
        vec![sid.to_string()]
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT id FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Series' AND trashed_at IS NULL",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![library_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };

    for sid in series_ids {
        // 1. 合并同一剧集下重复 Season
        let seasons: Vec<MediaItemRecord> = {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE parent_id = ?1 AND item_type = 'Season' AND trashed_at IS NULL
                     ORDER BY metadata_locked DESC, date_added ASC, id ASC"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![sid], row_to_media_item)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let mut seasons_by_num: HashMap<i32, Vec<MediaItemRecord>> = HashMap::new();
        for s in seasons {
            seasons_by_num
                .entry(s.season_number.unwrap_or(1))
                .or_default()
                .push(s);
        }
        for (_, mut group) in seasons_by_num {
            if group.len() < 2 {
                continue;
            }
            group.sort_by(|a, b| {
                b.metadata_locked
                    .cmp(&a.metadata_locked)
                    .then_with(|| item_quality_score(b).cmp(&item_quality_score(a)))
                    .then_with(|| a.date_added.cmp(&b.date_added))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let mut primary = group.remove(0);
            for dup in group {
                let _ = backfill_primary_metadata(conn, &mut primary, &dup);
                conn.execute(
                    "UPDATE media_items SET parent_id = ?1, series_id = ?2
                     WHERE parent_id = ?3 AND item_type = 'Episode'",
                    params![primary.id, sid, dup.id],
                )
                .map_err(|e| e.to_string())?;
                migrate_item_references(conn, &primary.id, &dup.id)?;
                conn.execute("DELETE FROM media_items WHERE id = ?1", params![dup.id])
                    .map_err(|e| e.to_string())?;
                merged += 1;
            }
        }

        // 2. 合并同一剧集下 (season_number, episode_number) 相同的重复单集
        let eps: Vec<MediaItemRecord> = {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                     ORDER BY metadata_locked DESC, date_added ASC, id ASC"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![sid], row_to_media_item)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let mut eps_by_num: HashMap<(i32, i32), Vec<MediaItemRecord>> = HashMap::new();
        for ep in eps {
            if is_split_apart(&ep) {
                continue;
            }
            let sn = ep.season_number.unwrap_or(1);
            let en = ep.episode_number.unwrap_or(0);
            if en > 0 {
                eps_by_num.entry((sn, en)).or_default().push(ep);
            }
        }
        for (_, mut group) in eps_by_num {
            if group.len() < 2 {
                continue;
            }
            group.sort_by(|a, b| {
                b.metadata_locked
                    .cmp(&a.metadata_locked)
                    .then_with(|| item_quality_score(b).cmp(&item_quality_score(a)))
                    .then_with(|| a.date_added.cmp(&b.date_added))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let mut primary = group.remove(0);
            for dup in group {
                let _ = backfill_primary_metadata(conn, &mut primary, &dup);
                migrate_item_references(conn, &primary.id, &dup.id)?;
                conn.execute("DELETE FROM media_items WHERE id = ?1", params![dup.id])
                    .map_err(|e| e.to_string())?;
                merged += 1;
            }
        }
    }
    Ok(merged)
}

fn cluster_same_work(items: &[MediaItemRecord]) -> Vec<Vec<usize>> {
    let n = items.len();
    if n < 2 {
        return Vec::new();
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    // 使用 HashMap 按外部 ID 和 (year, normalized_title) 分桶，避免大库全量 O(N^4) 两两比较
    let mut buckets: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        if is_split_apart(it) {
            continue;
        }
        if let Some(pg) = clean_opt_id(it.plex_guid.as_deref()) {
            buckets.entry(format!("p:{pg}")).or_default().push(i);
        }
        if let Some(tid) = clean_opt_id(it.tmdb_id.as_deref()) {
            buckets.entry(format!("t:{tid}")).or_default().push(i);
        }
        if let Some(iid) = clean_opt_id(it.imdb_id.as_deref()) {
            buckets.entry(format!("i:{iid}")).or_default().push(i);
        }
        if let Some(y) = it.year {
            let norm = normalize_dedup_title(&it.title);
            if !norm.is_empty() {
                buckets.entry(format!("y:{y}:{norm}")).or_default().push(i);
            }
        }
    }
    // 对每个桶内元素做并查集连接（并检查两簇间是否存在外部 ID 冲突）
    let mut members: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    for idxs in buckets.into_values() {
        if idxs.len() < 2 {
            continue;
        }
        let first = idxs[0];
        for &j in &idxs[1..] {
            if !items_represent_same_work(&items[first], &items[j]) {
                continue;
            }
            let ri = find(&mut parent, first);
            let rj = find(&mut parent, j);
            if ri == rj {
                continue;
            }
            let conflict = members[ri].iter().any(|&a| {
                members[rj].iter().any(|&b| {
                    has_conflicting_ids(
                        items[a].plex_guid.as_deref(),
                        items[a].tmdb_id.as_deref(),
                        items[a].imdb_id.as_deref(),
                        items[b].plex_guid.as_deref(),
                        items[b].tmdb_id.as_deref(),
                        items[b].imdb_id.as_deref(),
                    )
                })
            });
            if !conflict {
                let moved = std::mem::take(&mut members[rj]);
                parent[rj] = ri;
                members[ri].extend(moved);
            }
        }
    }
    members.into_iter().filter(|g| g.len() > 1).collect()
}

impl Database {
    pub fn upsert_media_item(&self, item: &MediaItemRecord) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
                genres_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"genres\"') > 0 THEN media_items.genres_json WHEN excluded.genres_json = '[]' THEN media_items.genres_json ELSE excluded.genres_json END,
                people_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"people\"') > 0 THEN media_items.people_json WHEN excluded.people_json = '[]' THEN media_items.people_json ELSE excluded.people_json END,
                studios_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"studios\"') > 0 THEN media_items.studios_json WHEN excluded.studios_json = '[]' THEN media_items.studios_json ELSE excluded.studios_json END,
                image_paths_json = CASE WHEN media_items.metadata_locked = 1 OR instr(media_items.locked_fields_json, '\"poster\"') > 0 OR instr(media_items.locked_fields_json, '\"backdrop\"') > 0 THEN media_items.image_paths_json WHEN excluded.image_paths_json = '{}' THEN media_items.image_paths_json ELSE excluded.image_paths_json END,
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
        if let Ok(effective_json) = conn.query_row(
            "SELECT people_json FROM media_items WHERE id = ?1",
            params![item.id],
            |r| r.get::<_, String>(0),
        ) {
            let effective_people: Vec<PersonEntry> =
                serde_json::from_str(&effective_json).unwrap_or_default();
            sync_media_people_on_conn(&conn, &item.id, &effective_people);
        }
        if !item.genres.is_empty() {
            self.invalidate_genres_cache();
        }
        Ok(())
    }

    pub fn force_update_metadata(&self, item: &MediaItemRecord) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        sync_media_people_on_conn(&conn, &item.id, &item.people);
        self.invalidate_genres_cache();
        Ok(())
    }

    /// 更新条目元数据并保留 `item.metadata_locked` 原值（不强制置为 1，避免误锁季/集）。
    pub fn update_item_metadata_preserve_lock(&self, item: &MediaItemRecord) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
                metadata_locked = ?14,
                genres_json = ?15, people_json = ?16, studios_json = ?17,
                image_paths_json = ?18, updated_at = ?19
             WHERE id = ?20",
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
                item.metadata_locked as i32,
                genres_json,
                people_json,
                studios_json,
                image_paths_json,
                now_iso(),
                item.id,
            ],
        )
        .map_err(|e| e.to_string())?;
        sync_media_people_on_conn(&conn, &item.id, &item.people);
        self.invalidate_genres_cache();
        Ok(())
    }

    pub fn get_media_item(&self, id: &str) -> Result<Option<MediaItemRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut where_clauses: Vec<String> = vec!["m.trashed_at IS NULL".to_string()];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(allowed) = &q.allowed_library_ids {
            if allowed.is_empty() {
                return Ok((Vec::new(), 0));
            }
            let ph = std::iter::repeat_n("?", allowed.len()).collect::<Vec<_>>().join(",");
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
            let ph = std::iter::repeat_n("?", q.item_types.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!("m.item_type IN ({ph})"));
            for t in &q.item_types {
                args.push(t.clone().into());
            }
        }
        if !q.ids.is_empty() {
            let capped = if q.ids.len() > BATCH_CHUNK {
                &q.ids[..BATCH_CHUNK]
            } else {
                &q.ids[..]
            };
            let ph = std::iter::repeat_n("?", capped.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!("m.id IN ({ph})"));
            for id in capped {
                args.push(id.clone().into());
            }
        }
        if let Some(term) = &q.search_term {
            let trimmed = term.trim();
            if !trimmed.is_empty() {
                if can_use_fts5_trigram(trimmed) {
                    where_clauses.push(
                        "m.id IN (SELECT item_id FROM media_items_fts WHERE media_items_fts MATCH ?)"
                            .to_string(),
                    );
                    args.push(
                        format!("{{title original_title}} : {}", fts5_escape_phrase(trimmed))
                            .into(),
                    );
                } else {
                    let like = format!("%{}%", escape_like(trimmed));
                    where_clauses.push(
                        "(m.title LIKE ? ESCAPE '\\' OR COALESCE(m.original_title,'') LIKE ? ESCAPE '\\')"
                            .to_string(),
                    );
                    args.push(like.clone().into());
                    args.push(like.into());
                }
            }
        }
        let person_filter = q
            .person
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !q.person_ids.is_empty() {
            let capped = if q.person_ids.len() > BATCH_CHUNK {
                &q.person_ids[..BATCH_CHUNK]
            } else {
                &q.person_ids[..]
            };
            let ph = std::iter::repeat_n("?", capped.len()).collect::<Vec<_>>().join(",");
            where_clauses.push(format!(
                "EXISTS (SELECT 1 FROM media_people mp WHERE mp.item_id = m.id AND mp.person_id IN ({ph}))"
            ));
            for pid in capped {
                args.push(pid.clone().into());
            }
        }
        if let Some(ref person) = person_filter {
            where_clauses.push(
                "EXISTS (SELECT 1 FROM media_people mp WHERE mp.item_id = m.id AND lower(mp.person_name) = lower(?))"
                    .to_string(),
            );
            args.push(person.clone().into());
        }
        if let Some(ref genre) = q.genre {
            let g = genre.trim();
            if !g.is_empty() {
                where_clauses.push(
                    "EXISTS (SELECT 1 FROM json_each(m.genres_json) WHERE lower(trim(value)) = lower(?))"
                        .to_string(),
                );
                args.push(g.to_string().into());
            }
        }
        if let Some(ref studio) = q.studio {
            let st = studio.trim();
            if !st.is_empty() {
                where_clauses.push(
                    "EXISTS (SELECT 1 FROM json_each(m.studios_json) WHERE lower(trim(value)) = lower(?))"
                        .to_string(),
                );
                args.push(st.to_string().into());
            }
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

        let need_user_join = q.only_played || q.only_unplayed || q.only_favorite;
        let user_join_sql = if need_user_join {
            "LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?"
        } else {
            ""
        };

        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };

        let mut count_args: Vec<rusqlite::types::Value> = Vec::with_capacity(args.len() + 1);
        if need_user_join {
            count_args.push(user_id.to_string().into());
        }
        count_args.extend(args.clone());
        let dir = if q.sort_desc { "DESC" } else { "ASC" };
        let order_expr = match q.sort_by.as_deref() {
            Some("DateCreated") | Some("DateAdded") => format!("m.date_added {dir}"),
            Some("PremiereDate") | Some("ProductionYear") => {
                format!("COALESCE(m.premiere_date, CAST(m.year AS TEXT)) {dir}, m.title ASC")
            }
            Some("CommunityRating") => format!("COALESCE(m.rating, 0) {dir}, m.title ASC"),
            Some("IndexNumber") => {
                if q.item_types.len() == 1 && q.item_types[0] == "Season" {
                    format!(
                        "CASE WHEN COALESCE(m.season_number, 0) <= 0 THEN 1 ELSE 0 END ASC, COALESCE(m.season_number, 0) {dir}"
                    )
                } else {
                    format!(
                        "COALESCE(m.season_number, 0) {dir}, COALESCE(m.episode_number, 0) {dir}"
                    )
                }
            }
            _ => format!("m.sort_title {dir}"),
        };
        let limit = if q.limit == 0 { 100 } else { q.limit.min(500) };
        let start_index = q.start_index.min(1_000_000);
        let _ = person_filter;

        let count_sql = format!(
            "SELECT COUNT(*) FROM media_items m
             {user_join_sql}
             {where_sql}"
        );
        let total: i64 = conn
            .query_row(&count_sql, rusqlite::params_from_iter(count_args), |r| r.get(0))
            .map_err(|e| e.to_string())?;

        let mut list_args: Vec<rusqlite::types::Value> = Vec::with_capacity(args.len() + 3);
        if need_user_join {
            list_args.push(user_id.to_string().into());
        }
        list_args.extend(args);
        list_args.push((limit as i64).into());
        list_args.push((start_index as i64).into());

        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
             {user_join_sql}
             {where_sql}
             ORDER BY {order_expr}
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(list_args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        let items = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        Ok((items, total))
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let limit = limit.clamp(1, 100) as i64;
        let mut lib_clause = String::new();
        let mut args: Vec<rusqlite::types::Value> = vec![user_id.to_string().into()];
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
               AND u.position_ticks > 0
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let limit = limit.clamp(1, 50);

        let target_series: Vec<String> = if let Some(sid) = series_id {
            vec![sid.to_string()]
        } else {
            let mut lib_clause = String::new();
            let mut args: Vec<rusqlite::types::Value> = vec![user_id.to_string().into()];
            if let Some(libs) = allowed_libs {
                let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
        if target_series.is_empty() {
            return Ok(Vec::new());
        }

        // 单条窗口函数查询消除最多 30 次 N+1 往返
        let ph = std::iter::repeat_n("?", target_series.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(target_series.len() + 2);
        args.push(user_id.to_string().into());
        for sid in &target_series {
            args.push(sid.clone().into());
        }
        let mut lib_clause = String::new();
        if let Some(libs) = allowed_libs {
            let lph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            lib_clause = format!("AND m.library_id IN ({lph})");
            for id in libs {
                args.push(id.clone().into());
            }
        }
        let sql = format!(
            "WITH ranked AS (
                SELECT {MEDIA_ITEM_COLS_M},
                       ROW_NUMBER() OVER (
                           PARTITION BY m.series_id
                           ORDER BY COALESCE(m.season_number, 0) ASC, COALESCE(m.episode_number, 0) ASC
                       ) AS rn
                FROM media_items m
                LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                WHERE m.series_id IN ({ph}) AND m.item_type = 'Episode'
                  AND m.trashed_at IS NULL
                  AND COALESCE(u.played, 0) = 0
                  {lib_clause}
            )
            SELECT {MEDIA_ITEM_COLS} FROM ranked WHERE rn = 1"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        let mut by_series: HashMap<String, MediaItemRecord> = HashMap::new();
        for r in rows {
            let ep = r.map_err(|e| e.to_string())?;
            if let Some(ref sid) = ep.series_id {
                by_series.insert(sid.clone(), ep);
            }
        }
        let mut results = Vec::new();
        for sid in target_series {
            if results.len() >= limit {
                break;
            }
            if let Some(ep) = by_series.remove(&sid) {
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
        let cache_key = match allowed_libs {
            None => "*".to_string(),
            Some(libs) => {
                let mut sorted: Vec<&str> = libs.iter().map(String::as_str).collect();
                sorted.sort_unstable();
                sorted.join(",")
            }
        };
        if let Ok(g) = self.genres_cache.read() {
            if let Some(cached) = g.get(&cache_key) {
                return Ok(cached.clone());
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let (sql, args): (String, Vec<rusqlite::types::Value>) = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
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
        for json in rows.flatten() {
            if let Ok(gs) = serde_json::from_str::<Vec<String>>(&json) {
                for g in gs {
                    let t = g.trim();
                    if !t.is_empty() {
                        set.insert(t.to_string());
                    }
                }
            }
        }
        let out: Vec<String> = set.into_iter().collect();
        if let Ok(mut g) = self.genres_cache.write() {
            if g.len() > 64 {
                g.clear();
            }
            g.insert(cache_key, out.clone());
        }
        Ok(out)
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut movies = 0i64;
        let mut series = 0i64;
        let mut episodes = 0i64;
        let (sql, args): (String, Vec<rusqlite::types::Value>) = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            (
                format!(
                    "SELECT item_type, COUNT(*) FROM media_items
                     WHERE trashed_at IS NULL AND item_type IN ('Movie', 'Series', 'Episode')
                       AND library_id IN ({ph})
                     GROUP BY item_type"
                ),
                libs.iter().map(|id| id.clone().into()).collect(),
            )
        } else {
            (
                "SELECT item_type, COUNT(*) FROM media_items
                 WHERE trashed_at IS NULL AND item_type IN ('Movie', 'Series', 'Episode')
                 GROUP BY item_type"
                    .to_string(),
                Vec::new(),
            )
        };
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            }) {
                for r in rows.flatten() {
                    match r.0.as_str() {
                        "Movie" => movies = r.1,
                        "Series" => series = r.1,
                        "Episode" => episodes = r.1,
                        _ => {}
                    }
                }
            }
        }
        let libraries = if let Some(libs) = allowed_libs {
            libs.len() as i64
        } else {
            conn.query_row("SELECT COUNT(*) FROM libraries", [], |r| r.get(0))
                .unwrap_or(0)
        };
        Ok(LibraryCounts {
            movies,
            series,
            episodes,
            libraries,
        })
    }


    pub fn count_trashed_items(&self, library_id: Option<&str>) -> Result<i64, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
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
        if let Some(lid) = library_id {
            conn.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Season'
                   AND id NOT IN (SELECT DISTINCT parent_id FROM media_items WHERE item_type = 'Episode' AND parent_id IS NOT NULL)",
                params![lid],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Series'
                   AND id NOT IN (SELECT DISTINCT series_id FROM media_items WHERE item_type = 'Episode' AND series_id IS NOT NULL)",
                params![lid],
            )
            .map_err(|e| e.to_string())?;
        } else {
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
        }
        conn.execute(
            "DELETE FROM collections WHERE is_manual = 0
               AND id NOT IN (SELECT DISTINCT collection_id FROM collection_items)",
            [],
        )
        .map_err(|e| e.to_string())?;
        conn.commit().map_err(|e| e.to_string())?;
        if removed > 0 {
            self.invalidate_genres_cache();
        }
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        if patch.people.is_some() {
            sync_media_people_on_conn(&conn, &item.id, &item.people);
        }
        if patch.genres.is_some() {
            self.invalidate_genres_cache();
        }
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE media_items SET image_paths_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![json, now_iso(), item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 仅更新艺术图路径与字段级锁（`poster` / `backdrop`），不再强行置 `metadata_locked = 1`
    pub fn update_item_artwork_and_lock(
        &self,
        item_id: &str,
        image_paths: &ImagePaths,
        lock_field: Option<&str>,
        unlock_field: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let json = serde_json::to_string(image_paths).unwrap_or_else(|_| "{}".into());
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let current_locked_json: String = conn
            .query_row(
                "SELECT locked_fields_json FROM media_items WHERE id = ?1",
                params![item_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let mut locked: Vec<String> =
            serde_json::from_str(&current_locked_json).unwrap_or_default();
        if let Some(uf) = unlock_field {
            locked.retain(|f| f != uf);
        }
        if let Some(lf) = lock_field {
            if !locked.iter().any(|f| f == lf) {
                locked.push(lf.to_string());
            }
        }
        let locked_json = serde_json::to_string(&locked).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "UPDATE media_items SET image_paths_json = ?1, locked_fields_json = ?2, updated_at = ?3 WHERE id = ?4",
            params![json, locked_json, now_iso(), item_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(locked)
    }

    pub fn delete_media_item(&self, item_id: &str) -> Result<Vec<String>, String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        self.invalidate_genres_cache();
        Ok(paths)
    }

    pub fn list_all_referenced_image_paths(&self) -> Result<std::collections::HashSet<String>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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


    pub fn list_items_in_library(&self, library_id: &str) -> Result<Vec<MediaItemRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        let genres_json = serde_json::to_string(&orig.genres).unwrap_or_else(|_| "[]".into());
        let people_json = serde_json::to_string(&orig.people).unwrap_or_else(|_| "[]".into());
        let studios_json = serde_json::to_string(&orig.studios).unwrap_or_else(|_| "[]".into());
        let image_paths_json =
            serde_json::to_string(&orig.image_paths).unwrap_or_else(|_| "{}".into());
        let locked_fields_json =
            serde_json::to_string(&orig.locked_fields).unwrap_or_else(|_| "[]".into());
        let labels_json = serde_json::to_string(&orig.labels).unwrap_or_else(|_| "[]".into());
        let mut split_prefs = orig.item_prefs.clone();
        if let Some(obj) = split_prefs.as_object_mut() {
            obj.insert("split_apart".to_string(), serde_json::json!(true));
        } else {
            split_prefs = serde_json::json!({ "split_apart": true });
        }
        let item_prefs_json =
            serde_json::to_string(&split_prefs).unwrap_or_else(|_| "{\"split_apart\":true}".into());
        // 原条目同样标记 split_apart，防止重扫或自动去重时被重新合并
        conn.execute(
            "UPDATE media_items SET item_prefs_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![item_prefs_json, now, orig.id],
        )
        .map_err(|e| e.to_string())?;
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
                    tmdb_id, imdb_id, plex_guid, metadata_locked, genres_json, people_json, studios_json,
                    image_paths_json, trashed_at, tagline, content_rating,
                    locked_fields_json, labels_json, item_prefs_json, date_added, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19, ?20, ?21, ?22,
                    ?23, NULL, ?24, ?25,
                    ?26, ?27, ?28, ?29, ?30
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
                    orig.plex_guid,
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
            sync_media_people_on_conn(&conn, &new_id, &orig.people);
            let mut rec = orig.clone();
            rec.id = new_id;
            rec.title = new_title.clone();
            rec.sort_title = new_title.to_ascii_lowercase();
            rec.item_prefs = split_prefs.clone();
            rec.date_added = now.clone();
            rec.updated_at = now.clone();
            created.push(rec);
        }
        conn.commit().map_err(|e| e.to_string())?;
        if !created.is_empty() {
            self.invalidate_genres_cache();
        }
        Ok(created)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn find_matching_media_item(
        &self,
        library_id: &str,
        item_type: &str,
        plex_guid: Option<&str>,
        tmdb_id: Option<&str>,
        imdb_id: Option<&str>,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<String>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut matches: Vec<MediaItemRecord> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 优先走 v7/v8 部分索引精确命中外部 ID，避免大库全表反序列化
        let mut query_by = |sql: &str, val: &str| -> Result<(), String> {
            let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![library_id, item_type, val], row_to_media_item)
                .map_err(|e| e.to_string())?;
            for item in rows.flatten() {
                if seen_ids.insert(item.id.clone())
                    && candidate_matches_work(&item, plex_guid, tmdb_id, imdb_id, title, year)
                {
                    matches.push(item);
                }
            }
            Ok(())
        };
        if let Some(pg) = plex_guid.map(str::trim).filter(|s| !s.is_empty()) {
            query_by(
                &format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE library_id = ?1 AND item_type = ?2 AND plex_guid = ?3 AND trashed_at IS NULL"
                ),
                pg,
            )?;
        }
        if let Some(tid) = tmdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            query_by(
                &format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE library_id = ?1 AND item_type = ?2 AND tmdb_id = ?3 AND trashed_at IS NULL"
                ),
                tid,
            )?;
        }
        if let Some(iid) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            query_by(
                &format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE library_id = ?1 AND item_type = ?2 AND imdb_id = ?3 AND trashed_at IS NULL"
                ),
                iid,
            )?;
        }
        if matches.is_empty() {
            if let Some(y) = year {
                let mut stmt = conn
                    .prepare(&format!(
                        "SELECT {MEDIA_ITEM_COLS} FROM media_items
                         WHERE library_id = ?1 AND item_type = ?2 AND year = ?3 AND trashed_at IS NULL"
                    ))
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![library_id, item_type, y], row_to_media_item)
                    .map_err(|e| e.to_string())?;
                for item in rows.flatten() {
                    if seen_ids.insert(item.id.clone())
                        && candidate_matches_work(&item, plex_guid, tmdb_id, imdb_id, title, year)
                    {
                        matches.push(item);
                    }
                }
            }
        }
        if matches.is_empty() && item_type == "Series" {
            let norm_title = normalize_dedup_title(title);
            if !norm_title.is_empty() {
                let mut stmt = conn
                    .prepare(&format!(
                        "SELECT {MEDIA_ITEM_COLS} FROM media_items
                         WHERE library_id = ?1 AND item_type = 'Series' AND trashed_at IS NULL"
                    ))
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![library_id], row_to_media_item)
                    .map_err(|e| e.to_string())?;
                for item in rows.flatten() {
                    if !seen_ids.contains(&item.id)
                        && !is_split_apart(&item)
                        && normalize_dedup_title(&item.title) == norm_title
                        && !has_conflicting_ids(
                            item.plex_guid.as_deref(),
                            item.tmdb_id.as_deref(),
                            item.imdb_id.as_deref(),
                            plex_guid,
                            tmdb_id,
                            imdb_id,
                        )
                        && (year.is_none() || item.year.is_none() || item.year == year)
                    {
                        seen_ids.insert(item.id.clone());
                        matches.push(item);
                    }
                }
            }
        }
        matches.sort_by(|a, b| {
            b.metadata_locked
                .cmp(&a.metadata_locked)
                .then_with(|| item_quality_score(b).cmp(&item_quality_score(a)))
                .then_with(|| a.date_added.cmp(&b.date_added))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(matches.into_iter().next().map(|it| it.id))
    }

    pub fn find_series_for_dir(
        &self,
        library_id: &str,
        series_dir: &str,
    ) -> Result<Option<MediaItemRecord>, String> {
        let base = series_dir.trim().trim_end_matches(['/', '\\']);
        if base.is_empty() {
            return Ok(None);
        }
        let mut variants: Vec<String> = vec![base.to_string()];
        if let Ok(canon) = std::fs::canonicalize(base) {
            let cs = canon.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
            if !cs.is_empty() && !variants.contains(&cs) {
                variants.push(cs);
            }
        }
        let mut like_clauses: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = vec![library_id.to_string().into()];
        for v in &variants {
            let esc = escape_like(v);
            like_clauses.push("mf.path LIKE ? ESCAPE '\\'".to_string());
            args.push(format!("{esc}/%").into());
            like_clauses.push("mf.path LIKE ? ESCAPE '\\'".to_string());
            args.push(format!("{esc}\\%").into());
        }
        let cols_s = MEDIA_ITEM_COLS_M.replace("m.", "s.");
        let sql = format!(
            "SELECT {cols_s}
             FROM media_items s
             JOIN media_items ep
               ON ep.series_id = s.id AND ep.item_type = 'Episode' AND ep.trashed_at IS NULL
             JOIN media_files mf ON mf.item_id = ep.id
             WHERE s.library_id = ?
               AND s.item_type = 'Series'
               AND s.trashed_at IS NULL
               AND ({})
             GROUP BY s.id
             ORDER BY s.metadata_locked DESC, COUNT(DISTINCT ep.id) DESC, s.date_added ASC, s.id ASC",
            like_clauses.join(" OR ")
        );
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        for s in rows.flatten() {
            if !is_split_apart(&s) {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    pub fn find_season_by_number(
        &self,
        series_id: &str,
        season_number: i32,
    ) -> Result<Option<String>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id FROM media_items
             WHERE series_id = ?1 AND item_type = 'Season'
               AND season_number = ?2 AND trashed_at IS NULL
             ORDER BY metadata_locked DESC, date_added ASC, id ASC
             LIMIT 1",
            params![series_id, season_number],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn has_same_dir_series_duplicates(&self, library_id: &str) -> Result<bool, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE library_id = ?1 AND item_type = 'Series' AND trashed_at IS NULL"
            ))
            .map_err(|e| e.to_string())?;
        let series_list: Vec<MediaItemRecord> = stmt
            .query_map(params![library_id], row_to_media_item)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let valid_ids: HashSet<&str> = series_list
            .iter()
            .filter(|s| !is_split_apart(s))
            .map(|s| s.id.as_str())
            .collect();
        let groups = collect_same_dir_series_groups(&conn, library_id, &valid_ids)?;
        Ok(!groups.is_empty())
    }

    pub fn find_episode_by_number(
        &self,
        series_id: &str,
        season_number: i32,
        episode_number: i32,
    ) -> Result<Option<String>, String> {
        if episode_number <= 0 {
            return Ok(None);
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE series_id = ?1 AND item_type = 'Episode'
                   AND season_number = ?2 AND episode_number = ?3
                   AND trashed_at IS NULL
                 ORDER BY metadata_locked DESC, date_added ASC, id ASC"
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![series_id, season_number, episode_number],
                row_to_media_item,
            )
            .map_err(|e| e.to_string())?;
        for ep in rows.flatten() {
            if !is_split_apart(&ep) {
                return Ok(Some(ep.id));
            }
        }
        Ok(None)
    }

    pub fn deduplicate_library_items(&self, library_id: &str) -> Result<usize, String> {
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        let mut merged = 0usize;

        // 1. 合并同一媒体库内的重复 Series
        let series_list: Vec<MediaItemRecord> = {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE library_id = ?1 AND item_type = 'Series' AND trashed_at IS NULL"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![library_id], row_to_media_item)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        if series_list.len() > 1 {
            let mut ep_counts: HashMap<String, i64> = HashMap::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT series_id, COUNT(*) FROM media_items
                         WHERE library_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL AND series_id IS NOT NULL
                         GROUP BY series_id",
                    )
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![library_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows.flatten() {
                    ep_counts.insert(row.0, row.1);
                }
            }
            let id_to_idx: HashMap<&str, usize> = series_list
                .iter()
                .enumerate()
                .map(|(i, s)| (s.id.as_str(), i))
                .collect();
            let valid_ids: HashSet<&str> = series_list
                .iter()
                .filter(|s| !is_split_apart(s))
                .map(|s| s.id.as_str())
                .collect();
            let same_dir_groups = collect_same_dir_series_groups(&conn, library_id, &valid_ids)?;

            let n = series_list.len();
            let mut uf_parent: Vec<usize> = (0..n).collect();
            fn uf_find(p: &mut [usize], mut x: usize) -> usize {
                while p[x] != x {
                    p[x] = p[p[x]];
                    x = p[x];
                }
                x
            }
            let uf_union = |p: &mut [usize], a: usize, b: usize| {
                let ra = uf_find(p, a);
                let rb = uf_find(p, b);
                if ra != rb {
                    p[rb] = ra;
                }
            };
            // 1a. 同一作品（外部 ID / 年份+片名）聚类
            for group in cluster_same_work(&series_list) {
                let first = group[0];
                for &idx in &group[1..] {
                    uf_union(&mut uf_parent, first, idx);
                }
            }
            // 1b. 同物理剧集目录归并（多级分类目录已由 extract_top_show_dir_key 拆分为独立剧集键，
            //     同一真实剧集目录下若曾被误刮为冲突 ID 仍须自动合并，忽略 split_apart）
            for dir_group in same_dir_groups {
                let mut indices: Vec<usize> = dir_group
                    .iter()
                    .filter_map(|sid| id_to_idx.get(sid.as_str()).copied())
                    .collect();
                if indices.len() >= 2 {
                    let first = indices.remove(0);
                    for idx in indices {
                        uf_union(&mut uf_parent, first, idx);
                    }
                }
            }
            let mut merged_clusters: HashMap<usize, Vec<usize>> = HashMap::new();
            for i in 0..n {
                let root = uf_find(&mut uf_parent, i);
                merged_clusters.entry(root).or_default().push(i);
            }
            for (_, mut idxs) in merged_clusters {
                if idxs.len() < 2 {
                    continue;
                }
                idxs.sort_by(|&a, &b| {
                    let ia = &series_list[a];
                    let ib = &series_list[b];
                    ib.metadata_locked
                        .cmp(&ia.metadata_locked)
                        .then_with(|| item_quality_score(ib).cmp(&item_quality_score(ia)))
                        .then_with(|| {
                            ep_counts
                                .get(&ib.id)
                                .copied()
                                .unwrap_or(0)
                                .cmp(&ep_counts.get(&ia.id).copied().unwrap_or(0))
                        })
                        .then_with(|| ia.date_added.cmp(&ib.date_added))
                        .then_with(|| ia.id.cmp(&ib.id))
                });
                let mut primary = series_list[idxs[0]].clone();
                for &dup_idx in &idxs[1..] {
                    let dup = &series_list[dup_idx];
                    let _ = backfill_primary_metadata(&conn, &mut primary, dup);
                    merge_series_into_conn(&conn, &primary.id, &dup.id)?;
                    merged += 1;
                }
            }
        }

        // 2. 合并同一剧集下重复 Season 与重复 Episode
        merged += deduplicate_seasons_and_episodes_conn(&conn, library_id, None)?;

        // 3. 合并同一媒体库内的重复 Movie
        let movies_list: Vec<MediaItemRecord> = {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE library_id = ?1 AND item_type = 'Movie' AND trashed_at IS NULL"
                ))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![library_id], row_to_media_item)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        if movies_list.len() > 1 {
            for mut idxs in cluster_same_work(&movies_list) {
                idxs.sort_by(|&a, &b| {
                    let ia = &movies_list[a];
                    let ib = &movies_list[b];
                    ib.metadata_locked
                        .cmp(&ia.metadata_locked)
                        .then_with(|| item_quality_score(ib).cmp(&item_quality_score(ia)))
                        .then_with(|| ia.date_added.cmp(&ib.date_added))
                        .then_with(|| ia.id.cmp(&ib.id))
                });
                let mut primary = movies_list[idxs[0]].clone();
                for &dup_idx in &idxs[1..] {
                    let dup = &movies_list[dup_idx];
                    let _ = backfill_primary_metadata(&conn, &mut primary, dup);
                    migrate_item_references(&conn, &primary.id, &dup.id)?;
                    conn.execute("DELETE FROM media_items WHERE id = ?1", params![dup.id])
                        .map_err(|e| e.to_string())?;
                    merged += 1;
                }
            }
        }

        conn.commit().map_err(|e| e.to_string())?;
        if merged > 0 {
            self.invalidate_genres_cache();
        }
        Ok(merged)
    }

    pub fn deduplicate_all_libraries(&self) -> Result<usize, String> {
        let libs = self.list_libraries()?;
        let mut total = 0usize;
        for lib in libs {
            total += self.deduplicate_library_items(&lib.id)?;
        }
        Ok(total)
    }

    pub fn merge_media_items(
        &self,
        primary_id: &str,
        source_ids: &[String],
    ) -> Result<MediaItemRecord, String> {
        let Some(mut primary) = self.get_media_item(primary_id)? else {
            return Err("主媒体条目不存在".to_string());
        };
        if !matches!(primary.item_type.as_str(), "Movie" | "Episode" | "Series") {
            return Err("仅支持合并电影、剧集或单集条目".to_string());
        }
        let targets: Vec<String> = source_ids
            .iter()
            .filter(|id| !id.is_empty() && id.as_str() != primary_id)
            .cloned()
            .collect();
        if targets.is_empty() {
            return Err("请至少选择另一个要合并的条目".to_string());
        }
        let mut srcs = Vec::new();
        for sid in &targets {
            let Some(src) = self.get_media_item(sid)? else {
                return Err(format!("待合并条目不存在: {sid}"));
            };
            if src.library_id != primary.library_id || src.item_type != primary.item_type {
                return Err("只能合并同一媒体库且类型相同的条目".to_string());
            }
            srcs.push(src);
        }
        let mut conn_guard = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let conn = conn_guard.transaction().map_err(|e| e.to_string())?;
        for src in &srcs {
            let _ = backfill_primary_metadata(&conn, &mut primary, src);
            if primary.item_type == "Series" {
                merge_series_into_conn(&conn, primary_id, &src.id)?;
            } else {
                migrate_item_references(&conn, primary_id, &src.id)?;
                conn.execute("DELETE FROM media_items WHERE id = ?1", params![src.id])
                    .map_err(|e| e.to_string())?;
            }
        }
        if primary.item_type == "Series" {
            let _ = deduplicate_seasons_and_episodes_conn(
                &conn,
                &primary.library_id,
                Some(primary_id),
            )?;
        }
        conn.commit().map_err(|e| e.to_string())?;
        drop(conn_guard);
        self.invalidate_genres_cache();
        self.get_media_item(primary_id)?
            .ok_or_else(|| "合并后主条目丢失".to_string())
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
            let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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
        let now = now_iso();
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at, updated_at)
                     VALUES (?1, ?2, 0, ?3, ?4, 0, ?5, ?5)
                     ON CONFLICT(user_id, item_id) DO UPDATE SET
                        position_ticks = 0,
                        played = excluded.played,
                        play_count = CASE WHEN excluded.played = 1 THEN MAX(user_item_data.play_count, 1) ELSE user_item_data.play_count END,
                        last_played_at = excluded.last_played_at,
                        updated_at = excluded.updated_at",
                )
                .map_err(|e| e.to_string())?;
            for tid in &target_ids {
                stmt.execute(params![user_id, tid, played as i32, played as i32, now])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count)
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
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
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

    pub fn get_adjacent_episodes(
        &self,
        series_id: &str,
        current_id: &str,
    ) -> Result<(Option<MediaItemRecord>, Option<MediaItemRecord>), String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let cur: Option<(i32, i32, String)> = conn
            .query_row(
                "SELECT COALESCE(season_number, 0), COALESCE(episode_number, 0), sort_title
                 FROM media_items
                 WHERE id = ?1 AND series_id = ?2 AND item_type = 'Episode' AND trashed_at IS NULL",
                params![current_id, series_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((cs, ce, csort)) = cur else {
            return Ok((None, None));
        };
        let prev = conn
            .query_row(
                &format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                       AND id != ?2
                       AND (COALESCE(season_number, 0) < ?3
                            OR (COALESCE(season_number, 0) = ?3 AND COALESCE(episode_number, 0) < ?4)
                            OR (COALESCE(season_number, 0) = ?3 AND COALESCE(episode_number, 0) = ?4 AND sort_title < ?5))
                     ORDER BY COALESCE(season_number, 0) DESC, COALESCE(episode_number, 0) DESC, sort_title DESC
                     LIMIT 1"
                ),
                params![series_id, current_id, cs, ce, csort],
                row_to_media_item,
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let next = conn
            .query_row(
                &format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                       AND id != ?2
                       AND (COALESCE(season_number, 0) > ?3
                            OR (COALESCE(season_number, 0) = ?3 AND COALESCE(episode_number, 0) > ?4)
                            OR (COALESCE(season_number, 0) = ?3 AND COALESCE(episode_number, 0) = ?4 AND sort_title > ?5))
                     ORDER BY COALESCE(season_number, 0) ASC, COALESCE(episode_number, 0) ASC, sort_title ASC
                     LIMIT 1"
                ),
                params![series_id, current_id, cs, ce, csort],
                row_to_media_item,
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok((prev, next))
    }

    pub fn list_series_episode_files(
        &self,
        series_id: &str,
    ) -> Result<Vec<(MediaItemRecord, Vec<MediaFileRecord>)>, String> {
        let eps = {
            let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {MEDIA_ITEM_COLS} FROM media_items
                     WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                     ORDER BY COALESCE(season_number, 0) ASC, COALESCE(episode_number, 0) ASC"
                ))
                .map_err(|e| e.to_string())?;
            let collected = stmt
                .query_map(params![series_id], row_to_media_item)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            collected
        };
        let ep_ids: Vec<&str> = eps.iter().map(|e| e.id.as_str()).collect();
        let mut file_map = self.batch_list_media_files(&ep_ids)?;
        let out = eps
            .into_iter()
            .map(|ep| {
                let files = file_map.remove(&ep.id).unwrap_or_default();
                (ep, files)
            })
            .collect();
        Ok(out)
    }

    // ---------- Batch Loaders (Eliminate N+1 Queries) ----------

    pub fn batch_get_user_item_data(
        &self,
        user_id: &str,
        item_ids: &[&str],
    ) -> Result<HashMap<String, UserItemDataRecord>, String> {
        let mut out = HashMap::new();
        if item_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_lock()?;
        for chunk in item_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at
                 FROM user_item_data WHERE user_id = ? AND item_id IN ({ph})"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(user_id.to_string().into());
            for id in chunk {
                args.push((*id).to_string().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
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
            for r in rows {
                let rec = r.map_err(|e| e.to_string())?;
                out.insert(rec.item_id.clone(), rec);
            }
        }
        Ok(out)
    }

    pub fn batch_count_unwatched_episodes(
        &self,
        user_id: &str,
        series_ids: &[&str],
        season_ids: &[&str],
    ) -> Result<HashMap<String, (i64, i64)>, String> {
        let mut out = HashMap::new();
        if series_ids.is_empty() && season_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_lock()?;
        for chunk in series_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT m.series_id, COUNT(*),
                        SUM(CASE WHEN COALESCE(u.played, 0) = 0 THEN 1 ELSE 0 END)
                 FROM media_items m
                 LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                 WHERE m.series_id IN ({ph}) AND m.item_type = 'Episode' AND m.trashed_at IS NULL
                 GROUP BY m.series_id"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(user_id.to_string().into());
            for id in chunk {
                args.push((*id).to_string().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (sid, total, unwatched) = r.map_err(|e| e.to_string())?;
                out.insert(sid, (total, unwatched));
            }
        }
        for chunk in season_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT m.parent_id, COUNT(*),
                        SUM(CASE WHEN COALESCE(u.played, 0) = 0 THEN 1 ELSE 0 END)
                 FROM media_items m
                 LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                 WHERE m.parent_id IN ({ph}) AND m.item_type = 'Episode' AND m.trashed_at IS NULL
                 GROUP BY m.parent_id"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(user_id.to_string().into());
            for id in chunk {
                args.push((*id).to_string().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (pid, total, unwatched) = r.map_err(|e| e.to_string())?;
                out.insert(pid, (total, unwatched));
            }
        }
        Ok(out)
    }

    pub fn batch_get_item_titles(
        &self,
        item_ids: &[&str],
    ) -> Result<HashMap<String, String>, String> {
        let mut out = HashMap::new();
        if item_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_lock()?;
        for chunk in item_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!("SELECT id, title FROM media_items WHERE id IN ({ph})");
            let args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|id| (*id).to_string().into()).collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (id, title) = r.map_err(|e| e.to_string())?;
                out.insert(id, title);
            }
        }
        Ok(out)
    }

    pub fn batch_get_series_brief(
        &self,
        series_ids: &[&str],
    ) -> Result<HashMap<String, (String, bool)>, String> {
        let mut out = HashMap::new();
        if series_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_lock()?;
        for chunk in series_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT id, title, image_paths_json FROM media_items WHERE id IN ({ph})"
            );
            let args: Vec<rusqlite::types::Value> =
                chunk.iter().map(|id| (*id).to_string().into()).collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows {
                let (id, title, img_json) = r.map_err(|e| e.to_string())?;
                let has_primary = serde_json::from_str::<ImagePaths>(&img_json)
                    .map(|p| p.primary.is_some())
                    .unwrap_or(false);
                out.insert(id, (title, has_primary));
            }
        }
        Ok(out)
    }

    pub fn load_media_batch_context(
        &self,
        user_id: &str,
        items: &[MediaItemRecord],
        opts: BatchLoadOpts,
    ) -> Result<MediaBatchContext, String> {
        let mut ctx = MediaBatchContext::default();
        if items.is_empty() {
            return Ok(ctx);
        }
        let conn = self.read_lock()?;
        let item_ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for chunk in item_ids.chunks(BATCH_CHUNK) {
            let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT user_id, item_id, position_ticks, played, play_count, is_favorite, last_played_at
                 FROM user_item_data WHERE user_id = ? AND item_id IN ({ph})"
            );
            let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
            args.push(user_id.to_string().into());
            for id in chunk {
                args.push((*id).to_string().into());
            }
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(args), |r| {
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
            for r in rows {
                let rec = r.map_err(|e| e.to_string())?;
                ctx.user_data.insert(rec.item_id.clone(), rec);
            }
        }

        if opts.files_and_streams || opts.subtitles || opts.stream_prefs {
            let media_ids: Vec<&str> = items
                .iter()
                .filter(|i| matches!(i.item_type.as_str(), "Movie" | "Episode"))
                .map(|i| i.id.as_str())
                .collect();
            if !media_ids.is_empty() {
                ctx.files_by_item = Self::batch_list_media_files_conn(&conn, &media_ids)?;
                let mut file_ids: Vec<&str> = Vec::new();
                for files in ctx.files_by_item.values() {
                    for f in files {
                        file_ids.push(f.id.as_str());
                    }
                }
                if !file_ids.is_empty() {
                    if opts.files_and_streams {
                        ctx.streams_by_file = Self::batch_list_streams_conn(&conn, &file_ids)?;
                    }
                    if opts.subtitles {
                        ctx.subtitles_by_file = Self::batch_list_subtitles_conn(&conn, &file_ids)?;
                    }
                    if opts.stream_prefs {
                        ctx.stream_prefs_by_file =
                            Self::batch_get_stream_prefs_conn(&conn, user_id, &file_ids)?;
                    }
                }
            }
        }

        if opts.unwatched_tree_counts {
            let series_ids: Vec<&str> = items
                .iter()
                .filter(|i| i.item_type == "Series")
                .map(|i| i.id.as_str())
                .collect();
            let season_ids: Vec<&str> = items
                .iter()
                .filter(|i| i.item_type == "Season")
                .map(|i| i.id.as_str())
                .collect();
            for chunk in series_ids.chunks(BATCH_CHUNK) {
                let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let sql = format!(
                    "SELECT m.series_id, COUNT(*),
                            SUM(CASE WHEN COALESCE(u.played, 0) = 0 THEN 1 ELSE 0 END)
                     FROM media_items m
                     LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                     WHERE m.series_id IN ({ph}) AND m.item_type = 'Episode' AND m.trashed_at IS NULL
                     GROUP BY m.series_id"
                );
                let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
                args.push(user_id.to_string().into());
                for id in chunk {
                    args.push((*id).to_string().into());
                }
                let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(args), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for r in rows {
                    let (sid, total, unwatched) = r.map_err(|e| e.to_string())?;
                    ctx.unwatched_by_tree.insert(sid, (total, unwatched));
                }
            }
            for chunk in season_ids.chunks(BATCH_CHUNK) {
                let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                let sql = format!(
                    "SELECT m.parent_id, COUNT(*),
                            SUM(CASE WHEN COALESCE(u.played, 0) = 0 THEN 1 ELSE 0 END)
                     FROM media_items m
                     LEFT JOIN user_item_data u ON u.item_id = m.id AND u.user_id = ?
                     WHERE m.parent_id IN ({ph}) AND m.item_type = 'Episode' AND m.trashed_at IS NULL
                     GROUP BY m.parent_id"
                );
                let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
                args.push(user_id.to_string().into());
                for id in chunk {
                    args.push((*id).to_string().into());
                }
                let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(args), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                        ))
                    })
                    .map_err(|e| e.to_string())?;
                for r in rows {
                    let (pid, total, unwatched) = r.map_err(|e| e.to_string())?;
                    ctx.unwatched_by_tree.insert(pid, (total, unwatched));
                }
            }
        }

        if opts.parent_series_titles {
            let mut uniq: HashSet<&str> = HashSet::new();
            for it in items {
                if it.item_type == "Episode" {
                    if let Some(ref sid) = it.series_id {
                        uniq.insert(sid.as_str());
                    }
                }
            }
            if !uniq.is_empty() {
                let sids: Vec<&str> = uniq.into_iter().collect();
                for chunk in sids.chunks(BATCH_CHUNK) {
                    let ph = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
                    let sql = format!("SELECT id, title FROM media_items WHERE id IN ({ph})");
                    let args: Vec<rusqlite::types::Value> =
                        chunk.iter().map(|id| (*id).to_string().into()).collect();
                    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
                    let rows = stmt
                        .query_map(rusqlite::params_from_iter(args), |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                        })
                        .map_err(|e| e.to_string())?;
                    for r in rows {
                        let (id, title) = r.map_err(|e| e.to_string())?;
                        ctx.titles_by_id.insert(id, title);
                    }
                }
            }
        }

        Ok(ctx)
    }

    // ---------- media_people / studios / similar / media_extras ----------

    pub fn get_person_thumb_by_id(&self, person_id: &str) -> Option<String> {
        let conn = self.read_lock().ok()?;
        conn.query_row(
            "SELECT thumb FROM media_people WHERE person_id = ?1 AND thumb IS NOT NULL AND thumb != '' LIMIT 1",
            params![person_id],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }

    pub fn get_person_by_id_or_name(
        &self,
        id_or_name: &str,
        allowed_libs: Option<&[String]>,
    ) -> Result<Option<PersonSummary>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(None);
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let key = id_or_name.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let mut args: Vec<rusqlite::types::Value> = vec![key.to_string().into(), key.to_string().into()];
        let lib_filter = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            for id in libs {
                args.push(id.clone().into());
            }
            format!("AND m.library_id IN ({ph})")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT mp.person_id, mp.person_name, mp.person_type,
                    MAX(COALESCE(mp.thumb, '')) AS thumb,
                    COUNT(DISTINCT mp.item_id) AS cnt
             FROM media_people mp
             INNER JOIN media_items m ON m.id = mp.item_id AND m.trashed_at IS NULL
             WHERE (mp.person_id = ? OR lower(mp.person_name) = lower(?))
               {lib_filter}
             GROUP BY mp.person_id
             LIMIT 1"
        );
        conn.query_row(&sql, rusqlite::params_from_iter(args), |r| {
            let th: String = r.get(3)?;
            Ok(PersonSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                person_type: r.get(2)?,
                thumb: if th.is_empty() { None } else { Some(th) },
                item_count: r.get(4)?,
            })
        })
        .optional()
        .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_people_for_libs(
        &self,
        allowed_libs: Option<&[String]>,
        library_id: Option<&str>,
        search_term: Option<&str>,
        person_types: &[String],
        start_index: usize,
        limit: usize,
    ) -> Result<(Vec<PersonSummary>, i64), String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok((Vec::new(), 0));
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut where_parts: Vec<String> = vec!["m.trashed_at IS NULL".to_string()];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            where_parts.push(format!("m.library_id IN ({ph})"));
            for id in libs {
                args.push(id.clone().into());
            }
        }
        if let Some(lid) = library_id.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("m.library_id = ?".to_string());
            args.push(lid.to_string().into());
        }
        if let Some(q) = search_term.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("mp.person_name LIKE ? ESCAPE '\\'".to_string());
            args.push(format!("%{}%", escape_like(q)).into());
        }
        if !person_types.is_empty() {
            let ph = std::iter::repeat_n("?", person_types.len()).collect::<Vec<_>>().join(",");
            where_parts.push(format!("lower(mp.person_type) IN ({ph})"));
            for t in person_types {
                args.push(t.trim().to_ascii_lowercase().into());
            }
        }
        let where_sql = where_parts.join(" AND ");
        let count_sql = format!(
            "SELECT COUNT(DISTINCT mp.person_id)
             FROM media_people mp
             INNER JOIN media_items m ON m.id = mp.item_id
             WHERE {where_sql}"
        );
        let total: i64 = conn
            .query_row(&count_sql, rusqlite::params_from_iter(args.clone()), |r| r.get(0))
            .unwrap_or(0);
        let lim = if limit == 0 { 100 } else { limit.min(500) } as i64;
        let off = start_index.min(1_000_000) as i64;
        args.push(lim.into());
        args.push(off.into());
        let list_sql = format!(
            "SELECT mp.person_id, mp.person_name, mp.person_type,
                    MAX(COALESCE(mp.thumb, '')) AS thumb,
                    COUNT(DISTINCT mp.item_id) AS cnt
             FROM media_people mp
             INNER JOIN media_items m ON m.id = mp.item_id
             WHERE {where_sql}
             GROUP BY mp.person_id
             ORDER BY cnt DESC, mp.person_name COLLATE NOCASE ASC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&list_sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| {
                let th: String = r.get(3)?;
                Ok(PersonSummary {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    person_type: r.get(2)?,
                    thumb: if th.is_empty() { None } else { Some(th) },
                    item_count: r.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let items = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        Ok((items, total))
    }

    pub fn list_studios_for_libs(
        &self,
        allowed_libs: Option<&[String]>,
        library_id: Option<&str>,
        search_term: Option<&str>,
        start_index: usize,
        limit: usize,
    ) -> Result<(Vec<StudioSummary>, i64), String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok((Vec::new(), 0));
            }
        }
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut where_parts: Vec<String> = vec![
            "m.trashed_at IS NULL".to_string(),
            "m.item_type IN ('Movie', 'Series')".to_string(),
            "m.studios_json != '[]'".to_string(),
        ];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            where_parts.push(format!("m.library_id IN ({ph})"));
            for id in libs {
                args.push(id.clone().into());
            }
        }
        if let Some(lid) = library_id.map(str::trim).filter(|s| !s.is_empty()) {
            where_parts.push("m.library_id = ?".to_string());
            args.push(lid.to_string().into());
        }
        let where_sql = where_parts.join(" AND ");
        let sql = format!("SELECT m.studios_json FROM media_items m WHERE {where_sql}");
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut counts: HashMap<String, (String, i64)> = HashMap::new();
        let search_l = search_term
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase());
        for raw in rows.flatten() {
            if let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) {
                let mut seen_in_item = HashSet::new();
                for s in list {
                    let name = s.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let key = name.to_ascii_lowercase();
                    if !seen_in_item.insert(key.clone()) {
                        continue;
                    }
                    if let Some(ref ql) = search_l {
                        if !name.to_lowercase().contains(ql) {
                            continue;
                        }
                    }
                    let entry = counts.entry(key).or_insert_with(|| (name.to_string(), 0));
                    entry.1 += 1;
                }
            }
        }
        let mut all: Vec<StudioSummary> = counts
            .into_values()
            .map(|(name, cnt)| StudioSummary {
                id: canonical_studio_id(&name),
                name,
                item_count: cnt,
            })
            .collect();
        all.sort_by(|a, b| b.item_count.cmp(&a.item_count).then_with(|| a.name.cmp(&b.name)));
        let total = all.len() as i64;
        let lim = if limit == 0 { 100 } else { limit.min(500) };
        let paged = all.into_iter().skip(start_index).take(lim).collect();
        Ok((paged, total))
    }

    pub fn find_similar_items(
        &self,
        item_id: &str,
        allowed_libs: Option<&[String]>,
        limit: usize,
    ) -> Result<Vec<MediaItemRecord>, String> {
        if let Some(libs) = allowed_libs {
            if libs.is_empty() {
                return Ok(Vec::new());
            }
        }
        let Some(target) = self.get_media_item(item_id)? else {
            return Ok(Vec::new());
        };
        let target_genres: HashSet<String> = target
            .genres
            .iter()
            .map(|g| g.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let target_people: HashSet<String> = target
            .people
            .iter()
            .take(15)
            .map(|p| canonical_person_id(&p.name))
            .collect();

        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut same_collection_ids: HashSet<String> = HashSet::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT DISTINCT ci2.item_id
             FROM collection_items ci1
             INNER JOIN collection_items ci2 ON ci1.collection_id = ci2.collection_id
             WHERE ci1.item_id = ?1 AND ci2.item_id != ?1",
        ) {
            if let Ok(rows) = stmt.query_map(params![item_id], |r| r.get::<_, String>(0)) {
                for id in rows.flatten() {
                    same_collection_ids.insert(id);
                }
            }
        }
        let mut shared_people_counts: HashMap<String, i64> = HashMap::new();
        if !target_people.is_empty() {
            let pids: Vec<String> = target_people.into_iter().collect();
            let ph = std::iter::repeat_n("?", pids.len()).collect::<Vec<_>>().join(",");
            let mut args: Vec<rusqlite::types::Value> = pids.into_iter().map(Into::into).collect();
            args.push(item_id.to_string().into());
            let sql = format!(
                "SELECT item_id, COUNT(DISTINCT person_id) AS cnt
                 FROM media_people
                 WHERE person_id IN ({ph}) AND item_id != ?
                 GROUP BY item_id"
            );
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                }) {
                    for (iid, cnt) in rows.flatten() {
                        shared_people_counts.insert(iid, cnt);
                    }
                }
            }
        }

        let target_type = match target.item_type.as_str() {
            "Series" | "Season" | "Episode" => "Series",
            _ => "Movie",
        };
        let mut args: Vec<rusqlite::types::Value> = vec![target_type.to_string().into(), item_id.to_string().into()];
        let lib_filter = if let Some(libs) = allowed_libs {
            let ph = std::iter::repeat_n("?", libs.len()).collect::<Vec<_>>().join(",");
            for id in libs {
                args.push(id.clone().into());
            }
            format!("AND m.library_id IN ({ph})")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {MEDIA_ITEM_COLS_M} FROM media_items m
             WHERE m.trashed_at IS NULL AND m.item_type = ? AND m.id != ?
               {lib_filter}
             LIMIT 1000"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args), row_to_media_item)
            .map_err(|e| e.to_string())?;
        let mut scored: Vec<(i64, f64, MediaItemRecord)> = Vec::new();
        for item in rows.flatten() {
            let mut score = 0i64;
            if same_collection_ids.contains(&item.id) {
                score += 8;
            }
            let genre_hits = item
                .genres
                .iter()
                .filter(|g| target_genres.contains(&g.trim().to_ascii_lowercase()))
                .count() as i64;
            score += genre_hits * 4;
            if let Some(p_hits) = shared_people_counts.get(&item.id) {
                score += (*p_hits).min(4) * 3;
            }
            if let (Some(ty), Some(iy)) = (target.year, item.year) {
                if (ty - iy).abs() <= 5 {
                    score += 2;
                }
            }
            if score > 0 {
                scored.push((score, item.rating.unwrap_or(0.0), item));
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
        });
        let cap = if limit == 0 { 12 } else { limit.min(50) };
        Ok(scored.into_iter().take(cap).map(|(_, _, it)| it).collect())
    }

    pub fn replace_media_extras_for_item(
        &self,
        item_id: &str,
        library_id: &str,
        extras: &[MediaExtraRecord],
    ) -> Result<(), String> {
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM media_extras WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(|e| e.to_string())?;
        for ex in extras {
            tx.execute(
                "INSERT OR REPLACE INTO media_extras
                 (id, item_id, library_id, extra_type, title, path, size, mtime_ms, container, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    ex.id,
                    item_id,
                    library_id,
                    ex.extra_type,
                    ex.title,
                    ex.path,
                    ex.size,
                    ex.mtime_ms,
                    ex.container,
                    ex.updated_at,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_media_extras_for_item(
        &self,
        item_id: &str,
        only_trailers: Option<bool>,
    ) -> Result<Vec<MediaExtraRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let filter_sql = match only_trailers {
            Some(true) => "AND extra_type = 'Trailer'",
            Some(false) => "AND extra_type != 'Trailer'",
            None => "",
        };
        let sql = format!(
            "SELECT id, item_id, library_id, extra_type, title, path, size, mtime_ms, container, updated_at
             FROM media_extras
             WHERE item_id = ?1 {filter_sql}
             ORDER BY extra_type ASC, title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![item_id], row_to_media_extra)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_media_extra(&self, extra_id: &str) -> Result<Option<MediaExtraRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, item_id, library_id, extra_type, title, path, size, mtime_ms, container, updated_at
             FROM media_extras WHERE id = ?1",
            params![extra_id],
            row_to_media_extra,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_episodes_for_series(&self, series_id: &str) -> Result<Vec<MediaItemRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MEDIA_ITEM_COLS} FROM media_items
                 WHERE series_id = ?1 AND item_type = 'Episode' AND trashed_at IS NULL
                 ORDER BY COALESCE(season_number, 0) ASC, COALESCE(episode_number, 0) ASC"
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![series_id], row_to_media_item)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn list_collection_ids_for_item(&self, item_id: &str) -> Result<Vec<String>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT collection_id FROM collection_items WHERE item_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![item_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }
}

fn sync_media_people_on_conn(conn: &rusqlite::Connection, item_id: &str, people: &[PersonEntry]) {
    let _ = conn.execute("DELETE FROM media_people WHERE item_id = ?1", params![item_id]);
    if people.is_empty() {
        return;
    }
    let Ok(mut ins) = conn.prepare(
        "INSERT OR REPLACE INTO media_people (item_id, person_id, person_name, person_type, role, thumb, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    ) else {
        return;
    };
    for (idx, p) in people.iter().enumerate() {
        let name = p.name.trim();
        if name.is_empty() {
            continue;
        }
        let pid = canonical_person_id(name);
        let ptype = if p.person_type.trim().is_empty() {
            "Actor"
        } else {
            p.person_type.trim()
        };
        let _ = ins.execute(params![
            item_id,
            pid,
            name,
            ptype,
            p.role,
            p.thumb,
            idx as i32,
        ]);
    }
}

fn row_to_media_extra(r: &rusqlite::Row) -> rusqlite::Result<MediaExtraRecord> {
    Ok(MediaExtraRecord {
        id: r.get(0)?,
        item_id: r.get(1)?,
        library_id: r.get(2)?,
        extra_type: r.get(3)?,
        title: r.get(4)?,
        path: r.get(5)?,
        size: r.get(6)?,
        mtime_ms: r.get(7)?,
        container: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmdb_namespace_aware_conflict_detection() {
        assert!(!has_conflicting_ids(
            None,
            Some("66858"),
            None,
            Some("plex://show/abc"),
            Some("plex:show:abc"),
            None,
        ));
        assert!(!has_conflicting_ids(
            None,
            Some("66858"),
            None,
            None,
            Some("tvmaze:123"),
            None,
        ));
        assert!(has_conflicting_ids(
            None,
            Some("66858"),
            None,
            None,
            Some("99999"),
            None,
        ));
        assert!(has_conflicting_ids(
            None,
            Some("plex:show:a"),
            None,
            None,
            Some("plex:show:b"),
            None,
        ));
        assert!(has_conflicting_ids(
            Some("plex://show/a"),
            None,
            None,
            Some("plex://show/b"),
            None,
            None,
        ));
    }
}
