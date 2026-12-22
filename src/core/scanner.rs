use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use crate::config::AppPaths;
use crate::core::events::{EventBus, ServerEvent};
use crate::core::plex_agent::{normalized_library_agent, parse_plex_id, PlexAgentClient};
use crate::core::plexignore::PlexIgnoreRules;
use crate::core::plexmatch::PlexMatchHints;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::{is_public_id, PublicMetadataClient};
use crate::core::subtitles::compute_opensubtitles_hash;
use crate::core::tmdb::{TmdbClient, TmdbSeasonMetadata};
use crate::core::{nfo, parser};
use crate::db::{
    now_iso, stable_id, Database, ExternalSubtitleRecord, ItemQuery, LibraryRecord,
    MediaFileRecord, MediaItemRecord, ScanJobRecord,
};

const TICKS_PER_MINUTE: i64 = 60 * 10_000_000;
const TICKS_PER_MS: i64 = 10_000;

pub async fn scan_all_libraries(db: &Database, paths: &AppPaths) -> Result<ScanJobRecord, String> {
    scan_all_libraries_with_probe(db, paths, None, None).await
}

pub async fn scan_all_libraries_with_probe(
    db: &Database,
    paths: &AppPaths,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    let libs = db.list_libraries()?;
    let job_id = db.create_scan_job(None)?;
    let mut total = 0i64;
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;

    if let Some(ev) = events {
        ev.publish(ServerEvent::ScanProgress {
            library_id: None,
            status: "running".to_string(),
            processed: 0,
            total: 0,
        });
    }

    for lib in libs {
        match scan_single_library_inner(db, paths, &lib, probe).await {
            Ok((t, p, m, f)) => {
                total += t;
                processed += p;
                matched += m;
                failed += f;
            }
            Err(e) => {
                tracing::warn!(library = %lib.name, error = %e, "扫描媒体库失败");
                failed += 1;
            }
        }
    }
    db.finish_scan_job(job_id, "completed", total, processed, matched, failed, None)?;
    if let Some(ev) = events {
        ev.publish(ServerEvent::ScanProgress {
            library_id: None,
            status: "completed".to_string(),
            processed,
            total,
        });
        ev.publish(ServerEvent::LibraryUpdated { library_id: None });
    }
    Ok(db
        .list_recent_scan_jobs(1)?
        .into_iter()
        .next()
        .unwrap_or(ScanJobRecord {
            id: job_id,
            library_id: None,
            status: "completed".to_string(),
            total_files: total,
            processed_files: processed,
            matched_count: matched,
            failed_count: failed,
            started_at: now_iso(),
            finished_at: Some(now_iso()),
            error_message: None,
        }))
}

pub async fn scan_library(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
) -> Result<ScanJobRecord, String> {
    scan_library_with_probe(db, paths, library_id, None, None).await
}

pub async fn scan_library_with_probe(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    let lib = db
        .get_library(library_id)?
        .ok_or_else(|| "媒体库不存在".to_string())?;
    let job_id = db.create_scan_job(Some(library_id))?;
    if let Some(ev) = events {
        ev.publish(ServerEvent::ScanProgress {
            library_id: Some(library_id.to_string()),
            status: "running".to_string(),
            processed: 0,
            total: 0,
        });
    }
    match scan_single_library_inner(db, paths, &lib, probe).await {
        Ok((t, p, m, f)) => {
            db.finish_scan_job(job_id, "completed", t, p, m, f, None)?;
            if let Some(ev) = events {
                ev.publish(ServerEvent::ScanProgress {
                    library_id: Some(library_id.to_string()),
                    status: "completed".to_string(),
                    processed: p,
                    total: t,
                });
                ev.publish(ServerEvent::LibraryUpdated {
                    library_id: Some(library_id.to_string()),
                });
            }
        }
        Err(e) => {
            db.finish_scan_job(job_id, "failed", 0, 0, 0, 1, Some(&e))?;
            return Err(e);
        }
    }
    Ok(db.list_recent_scan_jobs(1)?.into_iter().next().unwrap())
}

async fn scan_single_library_inner(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    probe: Option<&ProbeManager>,
) -> Result<(i64, i64, i64, i64), String> {
    let started_at = now_iso();
    let settings = db.get_settings()?;
    let agent_mode = normalized_library_agent(lib).to_ascii_lowercase();
    let machine_id = db.get_or_create_machine_id();

    let (plex_agent, tmdb, public_meta) = match agent_mode.as_str() {
        "tv.plex.agents.none" | "tv.plex.agents.localmedia" => (None, None, None),
        "tv.plex.agents.movie" | "tv.plex.agents.series" => (
            PlexAgentClient::from_settings(&settings, Some(lib), None, &machine_id),
            None,
            None,
        ),
        "tmdb" => (None, TmdbClient::from_settings(&settings), None),
        "public" => (None, None, Some(PublicMetadataClient::from_settings(&settings))),
        _ => {
            let pa = PlexAgentClient::from_settings(&settings, Some(lib), None, &machine_id);
            let tc = TmdbClient::from_settings(&settings);
            let pm = if pa.is_none() && tc.is_none() && settings.enable_public_fallback {
                Some(PublicMetadataClient::from_settings(&settings))
            } else {
                None
            };
            (pa, tc, pm)
        }
    };
    let disable_nfo = agent_mode == "tv.plex.agents.none";
    let allow_local_assets = !disable_nfo && lib.prefer_nfo && settings.prefer_local_assets;
    let col_threshold = lib
        .agent_prefs
        .auto_collection_threshold
        .unwrap_or(settings.min_collection_size);
    let allow_auto_collections =
        settings.auto_collections_enabled && lib.auto_collections && col_threshold > 0;
    let active_probe = if settings.enable_ffprobe {
        probe.filter(|p| p.has_ffprobe())
    } else {
        None
    };

    let mut total = 0i64;
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;
    // (tmdb_id, plex_guid)
    let mut seen_series: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut season_cache: HashMap<(String, i32), Option<TmdbSeasonMetadata>> = HashMap::new();
    let mut ignore_cache: HashMap<PathBuf, PlexIgnoreRules> = HashMap::new();

    let custom_ignores: Vec<String> = settings
        .custom_ignore_patterns
        .lines()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();
    let matches_custom_ignore = |p: &Path| -> bool {
        if custom_ignores.is_empty() {
            return false;
        }
        let s = p.to_string_lossy().to_ascii_lowercase();
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        custom_ignores.iter().any(|pat| {
            let pat_clean = pat.trim_matches('*');
            if pat_clean.is_empty() {
                return false;
            }
            name.contains(pat_clean) || s.contains(pat_clean)
        })
    };

    for root_str in &lib.paths {
        let root = Path::new(root_str);
        if !root.is_dir() {
            tracing::warn!(path = %root_str, "媒体库目录不存在或不可读");
            continue;
        }
        let root_ignore = PlexIgnoreRules::load_for_dir(root, root);

        let files: Vec<PathBuf> = WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|e| {
                if e.file_type().is_dir() {
                    if e.depth() == 0 {
                        return true;
                    }
                    let name = e.file_name().to_string_lossy();
                    if parser::is_ignored_dir_name(&name) {
                        return false;
                    }
                    if root_ignore.is_dir_ignored(e.path()) {
                        return false;
                    }
                    if matches_custom_ignore(e.path()) {
                        return false;
                    }
                }
                true
            })
            .filter_map(|e| e.ok())
            .filter(|e| {
                if !e.file_type().is_file() || !parser::is_video_file(e.path()) {
                    return false;
                }
                if matches_custom_ignore(e.path()) {
                    return false;
                }
                let dir = e.path().parent().unwrap_or(root);
                let rules = ignore_cache
                    .entry(dir.to_path_buf())
                    .or_insert_with(|| PlexIgnoreRules::load_for_dir(root, dir));
                !rules.is_file_ignored(e.path())
            })
            .map(|e| e.into_path())
            .collect();

        // 预先统计电影目录下文件数量（用于跳过误放的剧集文件与单电影目录名覆盖）
        let mut dir_counts: HashMap<PathBuf, usize> = HashMap::new();
        for fp in &files {
            if let Some(d) = fp.parent() {
                *dir_counts.entry(d.to_path_buf()).or_insert(0) += 1;
            }
        }

        total += files.len() as i64;
        for file_path in files {
            let res = if lib.collection_type == "tvshows" {
                process_episode(
                    db,
                    paths,
                    lib,
                    root,
                    &file_path,
                    allow_local_assets,
                    plex_agent.as_ref(),
                    tmdb.as_ref(),
                    public_meta.as_ref(),
                    active_probe,
                    &mut seen_series,
                    &mut season_cache,
                )
                .await
            } else if lib.collection_type == "other" {
                process_other_video(db, lib, &file_path, active_probe).await
            } else {
                // 对齐 Plex Movie Scanner：跳过明显是剧集的文件名
                let fname = file_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if parser::looks_like_episode_filename(fname) {
                    tracing::debug!(file = %file_path.display(), "电影库跳过疑似剧集文件");
                    continue;
                }
                let dir_file_count = file_path
                    .parent()
                    .and_then(|d| dir_counts.get(d))
                    .copied()
                    .unwrap_or(1);
                process_movie(
                    db,
                    paths,
                    lib,
                    &file_path,
                    dir_file_count,
                    allow_local_assets,
                    allow_auto_collections,
                    plex_agent.as_ref(),
                    tmdb.as_ref(),
                    public_meta.as_ref(),
                    active_probe,
                )
                .await
            };
            processed += 1;
            match res {
                Ok(is_matched) => {
                    if is_matched {
                        matched += 1;
                    }
                }
                Err(e) => {
                    failed += 1;
                    tracing::warn!(file = %file_path.display(), error = %e, "处理媒体文件失败");
                }
            }
        }
    }

    if settings.auto_empty_trash {
        let pruned = db.prune_stale_files(&lib.id, &started_at)?;
        if pruned > 0 {
            tracing::info!(library = %lib.name, pruned, "已清理失效媒体文件记录");
        }
    } else {
        let trashed = db.mark_stale_files_trashed(&lib.id, &started_at)?;
        if trashed > 0 {
            tracing::info!(library = %lib.name, trashed, "已将缺失媒体标记至回收站");
        }
    }
    Ok((total, processed, matched, failed))
}

fn file_stat(path: &Path) -> Result<(i64, i64, String), String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取文件元数据失败: {e}"))?;
    let size = meta.len() as i64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let fp = format!("{size}:{mtime_ms}");
    Ok((size, mtime_ms, fp))
}

#[allow(clippy::too_many_arguments)]
async fn process_movie(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    video_path: &Path,
    dir_file_count: usize,
    allow_local_assets: bool,
    allow_auto_collections: bool,
    plex_agent: Option<&PlexAgentClient>,
    tmdb: Option<&TmdbClient>,
    public_meta: Option<&PublicMetadataClient>,
    probe: Option<&ProbeManager>,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    if let Some(existing) = db.get_media_file_by_path(&path_str)? {
        if existing.fingerprint == fingerprint {
            db.touch_media_file_seen(&path_str, &seen_at)?;
            return Ok(true);
        }
    }

    let parsed = parser::parse_movie_path(video_path);
    let movie_dir = video_path.parent();
    let pm_hints = movie_dir
        .map(|d| PlexMatchHints::load_merged(&[d]))
        .unwrap_or_default();

    let nfo_meta = if allow_local_assets {
        nfo::find_movie_nfo(video_path).and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };

    let mut image_paths = nfo::discover_movie_images(video_path);

    // 优先级：.plexmatch > NFO > 内联标签 > 文件/目录解析
    let mut title = pm_hints
        .title
        .clone()
        .or_else(|| nfo_meta.as_ref().and_then(|n| n.title.clone()))
        .unwrap_or_else(|| parsed.title.clone());
    let mut original_title = nfo_meta.as_ref().and_then(|n| n.original_title.clone());
    let mut year = pm_hints
        .year
        .or_else(|| nfo_meta.as_ref().and_then(|n| n.year))
        .or(parsed.year);
    let mut overview = nfo_meta.as_ref().and_then(|n| n.overview.clone());
    let mut premiere_date = nfo_meta.as_ref().and_then(|n| n.premiere_date.clone());
    let mut runtime_ticks = nfo_meta
        .as_ref()
        .and_then(|n| n.runtime_minutes)
        .map(|m| m * TICKS_PER_MINUTE);
    let mut rating = nfo_meta.as_ref().and_then(|n| n.rating);
    let mut tmdb_id = pm_hints
        .tmdb_id
        .clone()
        .or_else(|| nfo_meta.as_ref().and_then(|n| n.tmdb_id.clone()))
        .or_else(|| parsed.tmdb_id.clone());
    let mut imdb_id = pm_hints
        .imdb_id
        .clone()
        .or_else(|| nfo_meta.as_ref().and_then(|n| n.imdb_id.clone()))
        .or_else(|| parsed.imdb_id.clone());
    let mut plex_guid: Option<String> = None;
    let mut tagline: Option<String> = nfo_meta.as_ref().and_then(|n| n.tagline.clone());
    let mut content_rating: Option<String> = nfo_meta.as_ref().and_then(|n| n.mpaa.clone());
    let mut genres = nfo_meta
        .as_ref()
        .map(|n| n.genres.clone())
        .unwrap_or_default();
    let mut studios = nfo_meta
        .as_ref()
        .map(|n| n.studios.clone())
        .unwrap_or_default();
    let mut people = nfo_meta
        .as_ref()
        .map(|n| n.people.clone())
        .unwrap_or_default();

    let mut search_title = title.clone();
    // 对齐 Plex Movie Scanner：单电影且非 Plex Versions 目录时，用规范目录名辅助搜索
    if dir_file_count == 1
        && pm_hints.title.is_none()
        && nfo_meta.as_ref().and_then(|n| n.title.as_ref()).is_none()
    {
        if let Some(dir_name) = movie_dir.and_then(|d| d.file_name()).and_then(|s| s.to_str()) {
            let parent_str = movie_dir.map(|d| d.to_string_lossy()).unwrap_or_default();
            if !parent_str.contains("Plex Versions") {
                let (d_title, d_year) = parser::clean_video_name(dir_name);
                if d_title.len() > 1 && d_year.is_some() {
                    search_title = d_title.clone();
                    if year.is_none() {
                        year = d_year;
                    }
                    title = d_title;
                }
            }
        }
    }

    let dir_str = movie_dir
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let item_key = if let Some(tid) = tmdb_id.as_deref() {
        format!("movie:{}:tmdb:{}", lib.id, tid)
    } else if let Some(iid) = imdb_id.as_deref() {
        format!("movie:{}:imdb:{}", lib.id, iid)
    } else if let Some(sb) = parsed.stack_base.as_deref() {
        format!("movie:{}:{}:stack:{}", lib.id, dir_str, sb.to_ascii_lowercase())
    } else {
        format!(
            "movie:{}:{}:{}",
            lib.id,
            dir_str,
            parsed.title.to_ascii_lowercase()
        )
    };
    let item_id = stable_id(&item_key);

    let mut col_name = nfo_meta.as_ref().and_then(|n| n.collection_name.clone());
    let col_overview = nfo_meta.as_ref().and_then(|n| n.collection_overview.clone());
    let mut col_tmdb_id: Option<String> = nfo_meta
        .as_ref()
        .and_then(|n| n.tmdb_collection_id.clone());
    let mut col_poster_remote: Option<String> = None;
    let mut col_poster_from_plex = false;

    let mut online_filled = false;
    if let Some(pa) = plex_agent {
        let need_online = overview.is_none()
            || image_paths.primary.is_none()
            || plex_guid.is_none()
            || people.is_empty();
        if need_online {
            let guid_hint = imdb_id
                .as_deref()
                .map(|i| format!("imdb://{i}"))
                .or_else(|| {
                    tmdb_id
                        .as_deref()
                        .filter(|t| t.bytes().all(|b| b.is_ascii_digit()))
                        .map(|t| format!("tmdb://{t}"))
                });
            let fname = video_path.file_name().and_then(|s| s.to_str());
            let oshash = compute_opensubtitles_hash(video_path).ok();
            if let Ok(Some(tm)) = pa
                .search_and_fetch_movie(
                    &search_title,
                    year,
                    guid_hint.as_deref(),
                    fname,
                    oshash.as_deref(),
                    allow_auto_collections,
                )
                .await
            {
                online_filled = true;
                plex_guid = tm.plex_guid;
                if tmdb_id.is_none() {
                    tmdb_id = Some(tm.tmdb_id);
                }
                if imdb_id.is_none() {
                    imdb_id = tm.imdb_id;
                }
                if pm_hints.title.is_none()
                    && nfo_meta.as_ref().and_then(|n| n.title.as_ref()).is_none()
                {
                    title = tm.title;
                }
                if original_title.is_none() || pa.prefs.use_original_title {
                    original_title = tm.original_title;
                }
                if year.is_none() {
                    year = tm.year;
                }
                if overview.is_none() {
                    overview = tm.overview;
                }
                if premiere_date.is_none() {
                    premiere_date = tm.premiere_date;
                }
                if runtime_ticks.is_none() {
                    runtime_ticks = tm.runtime_minutes.map(|m| m * TICKS_PER_MINUTE);
                }
                if rating.is_none() {
                    rating = tm.rating;
                }
                if tagline.is_none() {
                    tagline = tm.tagline;
                }
                if content_rating.is_none() {
                    content_rating = tm.content_rating;
                }
                if genres.is_empty() {
                    genres = tm.genres;
                }
                if studios.is_empty() {
                    studios = tm.studios;
                }
                if people.is_empty() {
                    people = tm.people;
                }
                pa.cache_people_avatars(&paths.images_dir, &mut people).await;
                if col_name.is_none() {
                    col_name = tm.collection_name;
                    col_tmdb_id = col_tmdb_id.or(tm.collection_id);
                    col_poster_remote = tm.collection_poster_path;
                    col_poster_from_plex = true;
                } else if col_tmdb_id.is_none() {
                    col_tmdb_id = tm.collection_id;
                    col_poster_remote = tm.collection_poster_path;
                    col_poster_from_plex = true;
                }
                pa.cache_images(
                    &paths.images_dir,
                    &item_id,
                    tm.poster_path.as_deref(),
                    tm.backdrop_path.as_deref(),
                    tm.logo_path.as_deref(),
                    &mut image_paths,
                )
                .await;
            }
        }
    }

    if !online_filled {
    if let Some(client) = tmdb {
        let need_online = overview.is_none()
            || image_paths.primary.is_none()
            || tmdb_id.is_none()
            || people.is_empty();
        if need_online {
            // 级联：1) tmdb_id 直拉 2) imdb_id /find 反查 3) Levenshtein 打分搜索
            let resolved_tmdb_id = if tmdb_id.is_some() {
                tmdb_id.clone()
            } else if let Some(iid) = imdb_id.as_deref() {
                client.find_movie_by_imdb(iid).await.ok().flatten()
            } else {
                None
            };

            let fetched = if let Some(tid) = resolved_tmdb_id.as_deref() {
                client.fetch_movie_by_id(tid).await.ok()
            } else {
                client
                    .search_and_fetch_movie(&search_title, year)
                    .await
                    .ok()
                    .flatten()
            };

            if let Some(tm) = fetched {
                if tmdb_id.is_none() {
                    tmdb_id = Some(tm.tmdb_id);
                }
                if imdb_id.is_none() {
                    imdb_id = tm.imdb_id;
                }
                if pm_hints.title.is_none()
                    && nfo_meta.as_ref().and_then(|n| n.title.as_ref()).is_none()
                {
                    title = tm.title;
                }
                if original_title.is_none() {
                    original_title = tm.original_title;
                }
                if year.is_none() {
                    year = tm.year;
                }
                if overview.is_none() {
                    overview = tm.overview;
                }
                if premiere_date.is_none() {
                    premiere_date = tm.premiere_date;
                }
                if runtime_ticks.is_none() {
                    runtime_ticks = tm.runtime_minutes.map(|m| m * TICKS_PER_MINUTE);
                }
                if rating.is_none() {
                    rating = tm.rating;
                }
                if tagline.is_none() {
                    tagline = tm.tagline;
                }
                if genres.is_empty() {
                    genres = tm.genres;
                }
                if studios.is_empty() {
                    studios = tm.studios;
                }
                if people.is_empty() {
                    people = tm.people;
                }
                client
                    .cache_people_avatars(&paths.images_dir, &mut people)
                    .await;
                if col_name.is_none() {
                    col_name = tm.collection_name;
                    col_tmdb_id = col_tmdb_id.or(tm.collection_id);
                    col_poster_remote = tm.collection_poster_path;
                } else if col_tmdb_id.is_none() {
                    col_tmdb_id = tm.collection_id;
                    col_poster_remote = tm.collection_poster_path;
                }
                client
                    .cache_images(
                        &paths.images_dir,
                        &item_id,
                        tm.poster_path.as_deref(),
                        tm.backdrop_path.as_deref(),
                        &mut image_paths,
                    )
                    .await;
            }
        }
    } else if let Some(pub_client) = public_meta {
        let need_online =
            overview.is_none() || image_paths.primary.is_none() || people.is_empty();
        if need_online {
            let fetched = if let Some(iid) = imdb_id.as_deref() {
                pub_client.fetch_movie_by_imdb(iid).await.ok()
            } else {
                pub_client
                    .search_and_fetch_movie(&search_title, year)
                    .await
                    .ok()
                    .flatten()
            };
            if let Some(tm) = fetched {
                if imdb_id.is_none() {
                    imdb_id = tm.imdb_id;
                }
                if pm_hints.title.is_none()
                    && nfo_meta.as_ref().and_then(|n| n.title.as_ref()).is_none()
                {
                    title = tm.title;
                }
                if original_title.is_none() {
                    original_title = tm.original_title;
                }
                if year.is_none() {
                    year = tm.year;
                }
                if overview.is_none() {
                    overview = tm.overview;
                }
                if premiere_date.is_none() {
                    premiere_date = tm.premiere_date;
                }
                if runtime_ticks.is_none() {
                    runtime_ticks = tm.runtime_minutes.map(|m| m * TICKS_PER_MINUTE);
                }
                if genres.is_empty() {
                    genres = tm.genres;
                }
                if studios.is_empty() {
                    studios = tm.studios;
                }
                if people.is_empty() {
                    people = tm.people;
                }
                pub_client
                    .cache_people_avatars(&paths.images_dir, &mut people)
                    .await;
                pub_client
                    .cache_images(
                        &paths.images_dir,
                        &item_id,
                        tm.poster_path.as_deref(),
                        tm.backdrop_path.as_deref(),
                        &mut image_paths,
                    )
                    .await;
            }
        }
    }
    }

    let is_matched =
        nfo_meta.is_some() || plex_guid.is_some() || tmdb_id.is_some() || imdb_id.is_some();
    let now = now_iso();
    db.upsert_media_item(&MediaItemRecord {
        id: item_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".to_string(),
        sort_title: title.to_ascii_lowercase(),
        title,
        original_title,
        year,
        overview,
        premiere_date,
        runtime_ticks,
        rating,
        season_number: None,
        episode_number: None,
        tmdb_id,
        imdb_id,
        plex_guid,
        metadata_locked: false,
        genres,
        people,
        studios,
        image_paths,
        trashed_at: None,
        tagline,
        content_rating,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now,
    })?;

    let container = parser::container_from_path(video_path);
    let file_id = stable_id(&format!("file:{path_str}"));

    let (
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        streams,
    ) = build_streams_with_optional_probe(
        video_path,
        &container,
        parsed.width,
        parsed.height,
        parsed.video_codec.as_deref(),
        parsed.video_range.as_deref(),
        parsed.bit_depth,
        parsed.audio_codec.as_deref(),
        parsed.channels,
        probe,
    )
    .await;

    if let Some(dms) = duration_ms {
        if dms > 0 {
            let _ = db.update_item_runtime_ticks(&item_id, dms * TICKS_PER_MS);
        }
    }

    db.upsert_media_file(&MediaFileRecord {
        id: file_id.clone(),
        item_id: item_id.clone(),
        path: path_str,
        size,
        mtime_ms,
        container,
        version_label: parsed.version_label,
        fingerprint,
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        last_seen_at: seen_at,
    })?;

    let sub_start = streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
    let subs = parser::discover_external_subtitles(video_path, sub_start);
    db.replace_streams_and_subs(&file_id, &streams, &subs)?;

    if allow_auto_collections {
        if let Some(cname) = col_name
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let mut poster_local: Option<String> = None;
            if let Some(remote) = col_poster_remote.as_deref() {
                let cid_key = col_tmdb_id.as_deref().unwrap_or(cname);
                if col_poster_from_plex {
                    if let Some(pa) = plex_agent {
                        poster_local = pa
                            .cache_collection_poster(&paths.images_dir, &stable_id(cid_key), remote)
                            .await;
                    }
                } else if let Some(client) = tmdb {
                    poster_local = client
                        .cache_collection_poster(&paths.images_dir, &stable_id(cid_key), remote)
                        .await;
                }
            }
            let _ = db.upsert_auto_collection(
                &lib.id,
                cname,
                col_overview.as_deref(),
                col_tmdb_id.as_deref(),
                poster_local.as_deref(),
                &item_id,
            );
        }
    }

    Ok(is_matched)
}

#[allow(clippy::too_many_arguments)]
async fn process_episode(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    library_root: &Path,
    video_path: &Path,
    allow_local_assets: bool,
    plex_agent: Option<&PlexAgentClient>,
    tmdb: Option<&TmdbClient>,
    public_meta: Option<&PublicMetadataClient>,
    probe: Option<&ProbeManager>,
    seen_series: &mut HashMap<String, (Option<String>, Option<String>)>,
    season_cache: &mut HashMap<(String, i32), Option<TmdbSeasonMetadata>>,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    if let Some(existing) = db.get_media_file_by_path(&path_str)? {
        if existing.fingerprint == fingerprint {
            db.touch_media_file_seen(&path_str, &seen_at)?;
            return Ok(true);
        }
    }

    let parsed = parser::parse_episode_path(library_root, video_path);
    let rel = video_path.strip_prefix(library_root).unwrap_or(video_path);
    let series_dir = rel
        .components()
        .next()
        .map(|c| library_root.join(c.as_os_str()))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| video_path.parent().unwrap_or(library_root).to_path_buf());
    let season_dir_opt = video_path
        .parent()
        .filter(|p| *p != series_dir.as_path());

    let pm_hints = if let Some(sd) = season_dir_opt {
        PlexMatchHints::load_merged(&[&series_dir, sd])
    } else {
        PlexMatchHints::load_merged(&[&series_dir])
    };

    let series_id = stable_id(&format!("series:{}:{}", lib.id, series_dir.to_string_lossy()));
    let now = now_iso();

    // 确保 Series 主条目存在并记录其 TMDB ID / Plex GUID（供分季/分集在线刮削使用）
    let (series_tmdb_id, series_plex_guid): (Option<String>, Option<String>) =
        if let Some(cached) = seen_series.get(&series_id) {
            cached.clone()
        } else {
        let show_nfo = if allow_local_assets {
            nfo::find_tvshow_nfo(&series_dir).and_then(|p| nfo::parse_nfo_file(&p))
        } else {
            None
        };
        let mut s_images = nfo::discover_series_images(&series_dir);
        let mut s_title = pm_hints
            .title
            .clone()
            .or_else(|| show_nfo.as_ref().and_then(|n| n.title.clone()))
            .unwrap_or_else(|| parsed.series_title.clone());
        let mut s_orig = show_nfo.as_ref().and_then(|n| n.original_title.clone());
        let mut s_year = pm_hints
            .year
            .or_else(|| show_nfo.as_ref().and_then(|n| n.year))
            .or(parsed.series_year);
        let mut s_overview = show_nfo.as_ref().and_then(|n| n.overview.clone());
        let mut s_premiere = show_nfo.as_ref().and_then(|n| n.premiere_date.clone());
        let mut s_rating = show_nfo.as_ref().and_then(|n| n.rating);
        let mut s_tmdb = pm_hints
            .tmdb_id
            .clone()
            .or_else(|| show_nfo.as_ref().and_then(|n| n.tmdb_id.clone()))
            .or_else(|| parsed.tmdb_id.clone());
        let mut s_imdb = pm_hints
            .imdb_id
            .clone()
            .or_else(|| show_nfo.as_ref().and_then(|n| n.imdb_id.clone()))
            .or_else(|| parsed.imdb_id.clone());
        let s_tvdb = pm_hints
            .tvdb_id
            .clone()
            .or_else(|| show_nfo.as_ref().and_then(|n| n.tvdb_id.clone()))
            .or_else(|| parsed.tvdb_id.clone());
        let mut s_genres = show_nfo
            .as_ref()
            .map(|n| n.genres.clone())
            .unwrap_or_default();
        let mut s_studios = show_nfo
            .as_ref()
            .map(|n| n.studios.clone())
            .unwrap_or_default();
        let mut s_people = show_nfo
            .as_ref()
            .map(|n| n.people.clone())
            .unwrap_or_default();
        let mut s_plex_guid: Option<String> = None;
        let mut s_tagline: Option<String> = show_nfo.as_ref().and_then(|n| n.tagline.clone());
        let mut s_content_rating: Option<String> = show_nfo.as_ref().and_then(|n| n.mpaa.clone());
        let mut s_online_filled = false;

        if let Some(pa) = plex_agent {
            let need_online = s_overview.is_none()
                || s_images.primary.is_none()
                || s_plex_guid.is_none()
                || s_people.is_empty();
            if need_online {
                let guid_hint = s_imdb
                    .as_deref()
                    .map(|i| format!("imdb://{i}"))
                    .or_else(|| {
                        s_tvdb
                            .as_deref()
                            .map(|t| format!("tvdb://{t}"))
                    })
                    .or_else(|| {
                        s_tmdb
                            .as_deref()
                            .filter(|t| t.bytes().all(|b| b.is_ascii_digit()))
                            .map(|t| format!("tmdb://{t}"))
                    });
                let fname = video_path.file_name().and_then(|s| s.to_str());
                if let Ok(Some(tm)) = pa
                    .search_and_fetch_tv(&s_title, s_year, guid_hint.as_deref(), fname)
                    .await
                {
                    s_online_filled = true;
                    s_plex_guid = tm.plex_guid;
                    if s_tmdb.is_none() {
                        s_tmdb = Some(tm.tmdb_id);
                    }
                    if s_imdb.is_none() {
                        s_imdb = tm.imdb_id;
                    }
                    if pm_hints.title.is_none()
                        && show_nfo.as_ref().and_then(|n| n.title.as_ref()).is_none()
                    {
                        s_title = tm.title;
                    }
                    if s_orig.is_none() || pa.prefs.use_original_title {
                        s_orig = tm.original_title;
                    }
                    if s_year.is_none() {
                        s_year = tm.year;
                    }
                    if s_overview.is_none() {
                        s_overview = tm.overview;
                    }
                    if s_premiere.is_none() {
                        s_premiere = tm.premiere_date;
                    }
                    if s_rating.is_none() {
                        s_rating = tm.rating;
                    }
                    if s_tagline.is_none() {
                        s_tagline = tm.tagline;
                    }
                    if s_content_rating.is_none() {
                        s_content_rating = tm.content_rating;
                    }
                    if s_genres.is_empty() {
                        s_genres = tm.genres;
                    }
                    if s_studios.is_empty() {
                        s_studios = tm.studios;
                    }
                    if s_people.is_empty() {
                        s_people = tm.people;
                    }
                    pa.cache_people_avatars(&paths.images_dir, &mut s_people)
                        .await;
                    pa.cache_images(
                        &paths.images_dir,
                        &series_id,
                        tm.poster_path.as_deref(),
                        tm.backdrop_path.as_deref(),
                        tm.logo_path.as_deref(),
                        &mut s_images,
                    )
                    .await;
                }
            }
        }

        if !s_online_filled {
        if let Some(client) = tmdb {
            let need_online = s_overview.is_none()
                || s_images.primary.is_none()
                || s_tmdb.is_none()
                || s_people.is_empty();
            if need_online {
                // 级联：1) tmdb_id 2) tvdb_id /find 3) imdb_id /find 4) Levenshtein 搜索
                let resolved_tid = if s_tmdb.is_some() {
                    s_tmdb.clone()
                } else if let Some(tvdb) = s_tvdb.as_deref() {
                    client.find_tv_by_external_id(tvdb, "tvdb_id").await.ok().flatten()
                } else if let Some(imdb) = s_imdb.as_deref() {
                    client.find_tv_by_external_id(imdb, "imdb_id").await.ok().flatten()
                } else {
                    None
                };

                let fetched = if let Some(tid) = resolved_tid.as_deref() {
                    client.fetch_tv_by_id(tid).await.ok()
                } else {
                    client
                        .search_and_fetch_tv(&s_title, s_year)
                        .await
                        .ok()
                        .flatten()
                };

                if let Some(tm) = fetched {
                    if s_tmdb.is_none() {
                        s_tmdb = Some(tm.tmdb_id);
                    }
                    if s_imdb.is_none() {
                        s_imdb = tm.imdb_id;
                    }
                    if pm_hints.title.is_none()
                        && show_nfo.as_ref().and_then(|n| n.title.as_ref()).is_none()
                    {
                        s_title = tm.title;
                    }
                    if s_orig.is_none() {
                        s_orig = tm.original_title;
                    }
                    if s_year.is_none() {
                        s_year = tm.year;
                    }
                    if s_overview.is_none() {
                        s_overview = tm.overview;
                    }
                    if s_premiere.is_none() {
                        s_premiere = tm.premiere_date;
                    }
                    if s_rating.is_none() {
                        s_rating = tm.rating;
                    }
                    if s_genres.is_empty() {
                        s_genres = tm.genres;
                    }
                    if s_studios.is_empty() {
                        s_studios = tm.studios;
                    }
                    if s_people.is_empty() {
                        s_people = tm.people;
                    }
                    client
                        .cache_people_avatars(&paths.images_dir, &mut s_people)
                        .await;
                    client
                        .cache_images(
                            &paths.images_dir,
                            &series_id,
                            tm.poster_path.as_deref(),
                            tm.backdrop_path.as_deref(),
                            &mut s_images,
                        )
                        .await;
                }
            }
        } else if let Some(pub_client) = public_meta {
            let need_online = s_overview.is_none()
                || s_images.primary.is_none()
                || s_tmdb.is_none()
                || s_people.is_empty();
            if need_online {
                let resolved_id = if let Some(ref existing_tid) = s_tmdb {
                    if existing_tid.starts_with("tvmaze:") {
                        Some(existing_tid.clone())
                    } else {
                        None
                    }
                } else if let Some(tvdb) = s_tvdb.as_deref() {
                    pub_client
                        .find_tv_by_external_id(tvdb, "tvdb_id")
                        .await
                        .ok()
                        .flatten()
                } else if let Some(imdb) = s_imdb.as_deref() {
                    pub_client
                        .find_tv_by_external_id(imdb, "imdb_id")
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };

                let fetched = if let Some(pid) = resolved_id.as_deref() {
                    pub_client.fetch_tv_by_id(pid).await.ok()
                } else {
                    pub_client
                        .search_and_fetch_tv(&s_title, s_year)
                        .await
                        .ok()
                        .flatten()
                };

                if let Some(tm) = fetched {
                    if s_tmdb.is_none() && tm.tmdb_id.starts_with("tvmaze:") {
                        s_tmdb = Some(tm.tmdb_id);
                    }
                    if s_imdb.is_none() {
                        s_imdb = tm.imdb_id;
                    }
                    if pm_hints.title.is_none()
                        && show_nfo.as_ref().and_then(|n| n.title.as_ref()).is_none()
                    {
                        s_title = tm.title;
                    }
                    if s_orig.is_none() {
                        s_orig = tm.original_title;
                    }
                    if s_year.is_none() {
                        s_year = tm.year;
                    }
                    if s_overview.is_none() {
                        s_overview = tm.overview;
                    }
                    if s_premiere.is_none() {
                        s_premiere = tm.premiere_date;
                    }
                    if s_rating.is_none() {
                        s_rating = tm.rating;
                    }
                    if s_genres.is_empty() {
                        s_genres = tm.genres;
                    }
                    if s_studios.is_empty() {
                        s_studios = tm.studios;
                    }
                    if s_people.is_empty() {
                        s_people = tm.people;
                    }
                    pub_client
                        .cache_people_avatars(&paths.images_dir, &mut s_people)
                        .await;
                    pub_client
                        .cache_images(
                            &paths.images_dir,
                            &series_id,
                            tm.poster_path.as_deref(),
                            tm.backdrop_path.as_deref(),
                            &mut s_images,
                        )
                        .await;
                }
            }
        }
        }

        db.upsert_media_item(&MediaItemRecord {
            id: series_id.clone(),
            library_id: lib.id.clone(),
            parent_id: Some(lib.id.clone()),
            series_id: None,
            item_type: "Series".to_string(),
            sort_title: s_title.to_ascii_lowercase(),
            title: s_title,
            original_title: s_orig,
            year: s_year,
            overview: s_overview,
            premiere_date: s_premiere,
            runtime_ticks: None,
            rating: s_rating,
            season_number: None,
            episode_number: None,
            tmdb_id: s_tmdb.clone(),
            imdb_id: s_imdb,
            plex_guid: s_plex_guid.clone(),
            metadata_locked: false,
            genres: s_genres,
            people: s_people,
            studios: s_studios,
            image_paths: s_images,
            trashed_at: None,
            tagline: s_tagline,
            content_rating: s_content_rating,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        })?;

        seen_series.insert(series_id.clone(), (s_tmdb.clone(), s_plex_guid.clone()));
        (s_tmdb, s_plex_guid)
    };

    let ep_nfo = if allow_local_assets {
        nfo::find_episode_nfo(video_path).and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };

    // 季/集号优先级：.plexmatch 逐集映射 > 分集 NFO > .plexmatch 季号 > 文件名解析
    let pm_ep = pm_hints.lookup_episode(video_path);
    let mut season_num = pm_ep
        .and_then(|(s, _)| s)
        .or_else(|| ep_nfo.as_ref().and_then(|n| n.season))
        .or(pm_hints.season)
        .unwrap_or(parsed.season_number);
    let mut ep_num = pm_ep
        .map(|(_, e)| e)
        .or_else(|| ep_nfo.as_ref().and_then(|n| n.episode))
        .unwrap_or(parsed.episode_number);

    // 按需在线拉取整季数据（Plex 默认刮削服务 → TMDB → TVMaze 零 Key 源，带单次扫描缓存）
    let mut tmdb_season_meta: Option<&TmdbSeasonMetadata> = None;
    let mut season_from_plex = false;
    if let (Some(pa), Some(pguid)) = (plex_agent, series_plex_guid.as_deref()) {
        if let Some((_, skey)) = parse_plex_id(pguid) {
            let fetch_season_no = if parsed.air_date.is_some() && season_num >= 1900 {
                1
            } else {
                season_num
            };
            let key = (format!("plex:{skey}"), fetch_season_no);
            if !season_cache.contains_key(&key) {
                let fetched = pa.fetch_tv_season(&skey, fetch_season_no).await.ok();
                season_cache.insert(key.clone(), fetched);
            }
            tmdb_season_meta = season_cache.get(&key).and_then(|o| o.as_ref());
            if tmdb_season_meta.is_some() {
                season_from_plex = true;
            }
        }
    }
    if tmdb_season_meta.is_none() {
        if let (Some(client), Some(tid)) = (tmdb, series_tmdb_id.as_deref()) {
            let fetch_season_no = if parsed.air_date.is_some() && season_num >= 1900 {
                1
            } else {
                season_num
            };
            let key = (tid.to_string(), fetch_season_no);
            if !season_cache.contains_key(&key) {
                let fetched = client.fetch_tv_season(tid, fetch_season_no).await.ok();
                season_cache.insert(key.clone(), fetched);
            }
            tmdb_season_meta = season_cache.get(&key).and_then(|o| o.as_ref());
        } else if let (Some(pub_client), Some(tid)) = (public_meta, series_tmdb_id.as_deref()) {
            if tid.starts_with("tvmaze:") {
                let fetch_season_no = if parsed.air_date.is_some() && season_num >= 1900 {
                    1
                } else {
                    season_num
                };
                let key = (tid.to_string(), fetch_season_no);
                if !season_cache.contains_key(&key) {
                    let fetched = pub_client.fetch_tv_season(tid, fetch_season_no).await.ok();
                    season_cache.insert(key.clone(), fetched);
                }
                tmdb_season_meta = season_cache.get(&key).and_then(|o| o.as_ref());
            }
        }
    }

    // 匹配 TMDB 单集（日期剧按 air_date 匹配，常规剧按 episode_number 匹配）
    let matched_tmdb_ep = tmdb_season_meta.and_then(|sm| {
        if let Some(ref ad) = parsed.air_date {
            if let Some(ep) = sm.episodes.iter().find(|e| e.air_date.as_deref() == Some(ad.as_str())) {
                season_num = sm.season_number;
                ep_num = ep.episode_number;
                return Some(ep);
            }
        }
        sm.episodes.iter().find(|e| e.episode_number == ep_num)
    });

    let season_id = stable_id(&format!("season:{series_id}:{season_num}"));
    let season_nfo = if allow_local_assets {
        nfo::find_season_nfo(&series_dir, season_dir_opt, season_num)
            .and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };
    let mut season_imgs =
        nfo::discover_season_images_with_dir(&series_dir, season_dir_opt, season_num);
    if season_from_plex {
        if let (Some(pa), Some(sm)) = (plex_agent, tmdb_season_meta) {
            if let Some(ref pp) = sm.poster_path {
                pa.cache_still_image(&paths.images_dir, &season_id, pp, &mut season_imgs)
                    .await;
            }
        }
    } else if let (Some(client), Some(sm)) = (tmdb, tmdb_season_meta) {
        if let Some(ref pp) = sm.poster_path {
            client
                .cache_season_poster(&paths.images_dir, &season_id, pp, &mut season_imgs)
                .await;
        }
    } else if let (Some(pub_client), Some(sm)) = (public_meta, tmdb_season_meta) {
        if let Some(ref pp) = sm.poster_path {
            pub_client
                .cache_season_poster(&paths.images_dir, &season_id, pp, &mut season_imgs)
                .await;
        }
    }
    let season_title = season_nfo
        .as_ref()
        .and_then(|n| n.title.clone())
        .or_else(|| tmdb_season_meta.and_then(|s| s.name.clone()))
        .unwrap_or_else(|| {
            if season_num == 0 {
                "特别篇".to_string()
            } else {
                format!("第 {season_num} 季")
            }
        });
    let season_overview = season_nfo
        .as_ref()
        .and_then(|n| n.overview.clone())
        .or_else(|| tmdb_season_meta.and_then(|s| s.overview.clone()));

    db.upsert_media_item(&MediaItemRecord {
        id: season_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(series_id.clone()),
        series_id: Some(series_id.clone()),
        item_type: "Season".to_string(),
        title: season_title,
        original_title: None,
        sort_title: format!("{season_num:04}"),
        year: None,
        overview: season_overview,
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: Some(season_num),
        episode_number: None,
        tmdb_id: None,
        imdb_id: None,
        plex_guid: None,
        metadata_locked: false,
        genres: vec![],
        people: vec![],
        studios: vec![],
        image_paths: season_imgs,
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now.clone(),
    })?;

    let ep_id = stable_id(&format!("ep:{path_str}"));
    let mut ep_images = nfo::discover_episode_images(video_path);
    if season_from_plex {
        if let (Some(pa), Some(tep)) = (plex_agent, matched_tmdb_ep) {
            if let Some(ref sp) = tep.still_path {
                pa.cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                    .await;
            }
        }
    } else if let (Some(client), Some(tep)) = (tmdb, matched_tmdb_ep) {
        if let Some(ref sp) = tep.still_path {
            client
                .cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                .await;
        }
    } else if let (Some(pub_client), Some(tep)) = (public_meta, matched_tmdb_ep) {
        if let Some(ref sp) = tep.still_path {
            pub_client
                .cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                .await;
        }
    }

    let ep_title = ep_nfo
        .as_ref()
        .and_then(|n| n.title.clone())
        .or_else(|| matched_tmdb_ep.and_then(|e| e.name.clone()))
        .or(parsed.episode_title)
        .unwrap_or_else(|| format!("第 {ep_num} 集"));
    let ep_overview = ep_nfo
        .as_ref()
        .and_then(|n| n.overview.clone())
        .or_else(|| matched_tmdb_ep.and_then(|e| e.overview.clone()));
    let ep_premiere = ep_nfo
        .as_ref()
        .and_then(|n| n.premiere_date.clone())
        .or_else(|| matched_tmdb_ep.and_then(|e| e.air_date.clone()))
        .or(parsed.air_date);
    let ep_rating = ep_nfo
        .as_ref()
        .and_then(|n| n.rating)
        .or_else(|| matched_tmdb_ep.and_then(|e| e.rating));
    let ep_runtime = ep_nfo
        .as_ref()
        .and_then(|n| n.runtime_minutes)
        .or_else(|| matched_tmdb_ep.and_then(|e| e.runtime_minutes))
        .map(|m| m * TICKS_PER_MINUTE);

    db.upsert_media_item(&MediaItemRecord {
        id: ep_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(season_id),
        series_id: Some(series_id),
        item_type: "Episode".to_string(),
        title: ep_title,
        original_title: None,
        sort_title: format!("{season_num:04}-{ep_num:04}"),
        year: ep_nfo.as_ref().and_then(|n| n.year),
        overview: ep_overview,
        premiere_date: ep_premiere,
        runtime_ticks: ep_runtime,
        rating: ep_rating,
        season_number: Some(season_num),
        episode_number: Some(ep_num),
        tmdb_id: ep_nfo.as_ref().and_then(|n| n.tmdb_id.clone()),
        imdb_id: ep_nfo.as_ref().and_then(|n| n.imdb_id.clone()),
        plex_guid: None,
        metadata_locked: false,
        genres: vec![],
        people: ep_nfo.as_ref().map(|n| n.people.clone()).unwrap_or_default(),
        studios: vec![],
        image_paths: ep_images,
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now,
    })?;

    let container = parser::container_from_path(video_path);
    let file_id = stable_id(&format!("file:{path_str}"));
    let (
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        streams,
    ) = build_streams_with_optional_probe(
        video_path,
        &container,
        parsed.width,
        parsed.height,
        parsed.video_codec.as_deref(),
        parsed.video_range.as_deref(),
        parsed.bit_depth,
        parsed.audio_codec.as_deref(),
        parsed.channels,
        probe,
    )
    .await;

    if let Some(dms) = duration_ms {
        if dms > 0 {
            let _ = db.update_item_runtime_ticks(&ep_id, dms * TICKS_PER_MS);
        }
    }

    db.upsert_media_file(&MediaFileRecord {
        id: file_id.clone(),
        item_id: ep_id,
        path: path_str,
        size,
        mtime_ms,
        container,
        version_label: None,
        fingerprint,
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        last_seen_at: seen_at,
    })?;

    let sub_start = streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
    let subs = parser::discover_external_subtitles(video_path, sub_start);
    db.replace_streams_and_subs(&file_id, &streams, &subs)?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn build_streams_with_optional_probe(
    video_path: &Path,
    container: &str,
    hint_w: Option<i32>,
    hint_h: Option<i32>,
    hint_vc: Option<&str>,
    hint_vr: Option<&str>,
    hint_bd: Option<i32>,
    hint_ac: Option<&str>,
    hint_ch: Option<i32>,
    probe: Option<&ProbeManager>,
) -> (
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<i32>,
    String,
    Option<String>,
    Vec<crate::db::MediaStreamRecord>,
) {
    if let Some(pm) = probe {
        match pm.probe_file(video_path).await {
            Ok(res) if !res.streams.is_empty() => {
                let chapters_json =
                    serde_json::to_string(&res.chapters).unwrap_or_else(|_| "[]".to_string());
                return (
                    "probed".to_string(),
                    res.duration_ms,
                    res.bitrate,
                    res.video_codec,
                    res.audio_codec,
                    res.width,
                    res.height,
                    chapters_json,
                    Some(now_iso()),
                    res.streams,
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(file = %video_path.display(), error = %e, "ffprobe 探测失败，降级为轻量解析");
            }
        }
    }

    let streams = parser::build_light_streams(
        container, hint_w, hint_h, hint_vc, hint_vr, hint_bd, hint_ac, hint_ch,
    );
    (
        "light".to_string(),
        None,
        None,
        hint_vc.map(|s| s.to_string()),
        hint_ac.map(|s| s.to_string()),
        hint_w,
        hint_h,
        "[]".to_string(),
        None,
        streams,
    )
}

/// 管理员手动触发单个媒体条目的 `ffprobe` 重新探测。
pub async fn probe_item(
    db: &Database,
    probe: &ProbeManager,
    item_id: &str,
) -> Result<usize, String> {
    if !probe.has_ffprobe() {
        return Err("未检测到 ffprobe 二进制".to_string());
    }
    let files = db.list_media_files_for_item(item_id)?;
    let mut probed_count = 0usize;
    for mut f in files {
        let p = Path::new(&f.path);
        let res = probe.probe_file(p).await?;
        f.probe_status = "probed".to_string();
        f.duration_ms = res.duration_ms;
        f.bitrate = res.bitrate;
        f.video_codec = res.video_codec;
        f.audio_codec = res.audio_codec;
        f.width = res.width;
        f.height = res.height;
        f.chapters_json = serde_json::to_string(&res.chapters).unwrap_or_else(|_| "[]".to_string());
        f.probed_at = Some(now_iso());
        db.upsert_media_file(&f)?;
        if let Some(dms) = f.duration_ms {
            if dms > 0 {
                let _ = db.update_item_runtime_ticks(item_id, dms * TICKS_PER_MS);
            }
        }
        let sub_start = res.streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
        let subs = parser::discover_external_subtitles(p, sub_start);
        db.replace_streams_and_subs(&f.id, &res.streams, &subs)?;
        probed_count += 1;
    }
    Ok(probed_count)
}

/// 处理「其他视频 / 家庭视频」媒体库文件：跳过外部刮削，直接按文件名入库。
async fn process_other_video(
    db: &Database,
    lib: &LibraryRecord,
    video_path: &Path,
    probe: Option<&ProbeManager>,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    if let Some(existing) = db.get_media_file_by_path(&path_str)? {
        if existing.fingerprint == fingerprint {
            db.touch_media_file_seen(&path_str, &seen_at)?;
            return Ok(true);
        }
    }

    let raw_stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("未命名视频");
    let clean_title = raw_stem
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title = if clean_title.is_empty() {
        raw_stem.to_string()
    } else {
        clean_title
    };
    let item_id = stable_id(&format!("other:{path_str}"));
    let image_paths = nfo::discover_movie_images(video_path);
    let now = now_iso();

    db.upsert_media_item(&MediaItemRecord {
        id: item_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".to_string(),
        sort_title: title.to_ascii_lowercase(),
        title,
        original_title: None,
        year: None,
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
        genres: vec!["其他视频".to_string()],
        people: vec![],
        studios: vec![],
        image_paths,
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now,
    })?;

    let container = parser::container_from_path(video_path);
    let file_id = stable_id(&format!("file:{path_str}"));
    let (
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        streams,
    ) = build_streams_with_optional_probe(
        video_path,
        &container,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        probe,
    )
    .await;
    let runtime_ticks = duration_ms.map(|d| d * TICKS_PER_MS);
    if let Some(rt) = runtime_ticks {
        let _ = db.update_item_runtime_ticks(&item_id, rt);
    }
    db.upsert_media_file(&MediaFileRecord {
        id: file_id.clone(),
        item_id,
        path: path_str,
        size,
        mtime_ms,
        container,
        version_label: None,
        fingerprint,
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        last_seen_at: seen_at,
    })?;
    let sub_start = streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
    let subs = parser::discover_external_subtitles(video_path, sub_start);
    db.replace_streams_and_subs(&file_id, &streams, &subs)?;
    Ok(true)
}

/// 刷新单个媒体库中所有未锁定条目的元数据（若存在 TMDB/IMDb ID 则重新拉取）。
pub async fn refresh_library_metadata(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    let items = db.list_items_in_library(library_id)?;
    let targets: Vec<_> = items
        .into_iter()
        .filter(|i| {
            matches!(i.item_type.as_str(), "Movie" | "Series")
                && !i.metadata_locked
                && (i.tmdb_id.is_some() || i.imdb_id.is_some())
        })
        .collect();
    let total = targets.len() as i64;
    let mut refreshed = 0usize;
    for (idx, item) in targets.iter().enumerate() {
        let Some(ref_id) = item.tmdb_id.as_deref().or(item.imdb_id.as_deref()) else {
            continue;
        };
        if rematch_item_by_tmdb(db, paths, &item.id, ref_id).await.is_ok() {
            refreshed += 1;
        }
        if let Some(ev) = events {
            ev.publish(ServerEvent::JobUpdate {
                job_id: format!("refresh-{library_id}"),
                job_type: "library.refresh".to_string(),
                library_id: Some(library_id.to_string()),
                status: "running".to_string(),
                processed: (idx + 1) as i64,
                total,
                detail: Some(format!("正在刷新元数据：{}", item.title)),
            });
        }
    }
    if let Some(ev) = events {
        ev.publish(ServerEvent::JobUpdate {
            job_id: format!("refresh-{library_id}"),
            job_type: "library.refresh".to_string(),
            library_id: Some(library_id.to_string()),
            status: "completed".to_string(),
            processed: total,
            total,
            detail: Some(format!("刷新完成：更新 {refreshed} 个条目")),
        });
    }
    Ok(refreshed)
}

/// 批量调用可选 ffprobe 重新分析媒体库内全部视频轨道。
pub async fn analyze_library(
    db: &Database,
    probe: &ProbeManager,
    library_id: &str,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    if !probe.has_ffprobe() {
        return Err("未检测到 ffprobe 二进制，当前为轻量解析模式".to_string());
    }
    let items = db.list_items_in_library(library_id)?;
    let targets: Vec<_> = items
        .into_iter()
        .filter(|i| matches!(i.item_type.as_str(), "Movie" | "Episode"))
        .collect();
    let total = targets.len() as i64;
    let mut probed = 0usize;
    for (idx, item) in targets.iter().enumerate() {
        if let Ok(n) = probe_item(db, probe, &item.id).await {
            probed += n;
        }
        if let Some(ev) = events {
            ev.publish(ServerEvent::JobUpdate {
                job_id: format!("analyze-{library_id}"),
                job_type: "library.analyze".to_string(),
                library_id: Some(library_id.to_string()),
                status: "running".to_string(),
                processed: (idx + 1) as i64,
                total,
                detail: Some(format!("正在分析轨道：{}", item.title)),
            });
        }
    }
    if let Some(ev) = events {
        ev.publish(ServerEvent::JobUpdate {
            job_id: format!("analyze-{library_id}"),
            job_type: "library.analyze".to_string(),
            library_id: Some(library_id.to_string()),
            status: "completed".to_string(),
            processed: total,
            total,
            detail: Some(format!("轨道分析完成：共探测 {probed} 个文件")),
        });
    }
    Ok(probed)
}

pub async fn rematch_item_by_tmdb(
    db: &Database,
    paths: &AppPaths,
    item_id: &str,
    tmdb_id: &str,
) -> Result<MediaItemRecord, String> {
    let mut item = db
        .get_media_item(item_id)?
        .ok_or_else(|| "媒体条目不存在".to_string())?;
    let settings = db.get_settings()?;
    let lib_opt = db.get_library(&item.library_id)?;
    let machine_id = db.get_or_create_machine_id();
    let raw_id = tmdb_id.trim();
    let is_series = item.item_type == "Series";
    let plex_parsed = parse_plex_id(raw_id);
    let plex_client_opt = if plex_parsed.is_some() {
        PlexAgentClient::from_settings(
            &settings,
            lib_opt.as_ref(),
            Some(&item.item_prefs),
            &machine_id,
        )
    } else {
        None
    };
    let tmdb_opt = TmdbClient::from_settings(&settings);
    let use_public = plex_parsed.is_none() && (is_public_id(raw_id) || tmdb_opt.is_none());

    let mut imgs = item.image_paths.clone();
    imgs.primary = None;
    imgs.backdrop = None;

    let (mut tm, public_client_used, plex_client_used) = if let Some((_kind, pkey)) = plex_parsed.clone() {
        let pa = plex_client_opt.as_ref().ok_or_else(|| {
            "请先在「元数据代理」设置中填写 Plex 访问令牌 (X-Plex-Token) 或自定义提供端地址".to_string()
        })?;
        let auto_col = lib_opt
            .as_ref()
            .map(|l| l.auto_collections)
            .unwrap_or(settings.auto_collections_enabled);
        let mut fetched = if is_series {
            pa.fetch_tv_by_key(&pkey).await?
        } else {
            pa.fetch_movie_by_key(&pkey, auto_col).await?
        };
        tokio::join!(
            pa.cache_people_avatars(&paths.images_dir, &mut fetched.people),
            pa.cache_images(
                &paths.images_dir,
                &item.id,
                fetched.poster_path.as_deref(),
                fetched.backdrop_path.as_deref(),
                fetched.logo_path.as_deref(),
                &mut imgs,
            )
        );
        (fetched, None, Some(pa.clone()))
    } else if use_public {
        let pub_client = PublicMetadataClient::from_settings(&settings);
        let mut fetched = if is_series {
            pub_client.fetch_tv_by_id(raw_id).await?
        } else {
            pub_client.fetch_movie_by_imdb(raw_id).await?
        };
        pub_client
            .cache_people_avatars(&paths.images_dir, &mut fetched.people)
            .await;
        pub_client
            .cache_images(
                &paths.images_dir,
                &item.id,
                fetched.poster_path.as_deref(),
                fetched.backdrop_path.as_deref(),
                &mut imgs,
            )
            .await;
        (fetched, Some(pub_client), None)
    } else {
        let client = tmdb_opt
            .as_ref()
            .ok_or_else(|| "请先在系统设置中配置元数据代理地址（免 Key）或 TMDB API Key".to_string())?;
        let mut fetched = if is_series {
            client.fetch_tv_by_id(raw_id).await?
        } else {
            client.fetch_movie_by_id(raw_id).await?
        };
        client
            .cache_people_avatars(&paths.images_dir, &mut fetched.people)
            .await;
        client
            .cache_images(
                &paths.images_dir,
                &item.id,
                fetched.poster_path.as_deref(),
                fetched.backdrop_path.as_deref(),
                &mut imgs,
            )
            .await;
        (fetched, None, None)
    };
    let _ = &mut tm;

    item.title = tm.title;
    item.sort_title = item.title.to_ascii_lowercase();
    item.original_title = tm.original_title;
    item.year = tm.year;
    item.overview = tm.overview;
    item.premiere_date = tm.premiere_date;
    item.rating = tm.rating;
    item.tagline = tm.tagline;
    item.content_rating = tm.content_rating;
    item.runtime_ticks = tm.runtime_minutes.map(|m| m * TICKS_PER_MINUTE);
    if tm.plex_guid.is_some() {
        item.plex_guid = tm.plex_guid.clone();
    }
    if !tm.tmdb_id.starts_with("imdb:") {
        item.tmdb_id = Some(tm.tmdb_id.clone());
    }
    item.imdb_id = tm.imdb_id;
    item.genres = tm.genres;
    item.studios = tm.studios;
    item.people = tm.people;
    item.image_paths = imgs;
    item.metadata_locked = true;
    db.force_update_metadata(&item)?;

    // 若重新绑定电影且含合集，自动更新合集归属
    if !is_series {
        if let Some(cname) = tm.collection_name.as_deref() {
            if let Some(ref pa) = plex_client_used {
                let mut poster_local = None;
                if let Some(remote) = tm.collection_poster_path.as_deref() {
                    let cid_key = tm.collection_id.as_deref().unwrap_or(cname);
                    poster_local = pa
                        .cache_collection_poster(&paths.images_dir, &stable_id(cid_key), remote)
                        .await;
                }
                let _ = db.upsert_auto_collection(
                    &item.library_id,
                    cname,
                    None,
                    tm.collection_id.as_deref(),
                    poster_local.as_deref(),
                    &item.id,
                );
            } else if let Some(client) = tmdb_opt.as_ref() {
                if public_client_used.is_none() {
                    let mut poster_local = None;
                    if let Some(remote) = tm.collection_poster_path.as_deref() {
                        let cid_key = tm.collection_id.as_deref().unwrap_or(cname);
                        poster_local = client
                            .cache_collection_poster(&paths.images_dir, &stable_id(cid_key), remote)
                            .await;
                    }
                    let _ = db.upsert_auto_collection(
                        &item.library_id,
                        cname,
                        None,
                        tm.collection_id.as_deref(),
                        poster_local.as_deref(),
                        &item.id,
                    );
                }
            }
        }
    }

    // 若重新绑定剧集，同步刷新已入库各季和分集元数据
    if is_series {
        let sq = ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Season".to_string()],
            limit: 100,
            ..Default::default()
        };
        if let Ok((seasons, _)) = db.query_items("", &sq) {
            for mut s in seasons {
                let Some(sn) = s.season_number else { continue };
                let sm = if let Some(ref pa) = plex_client_used {
                    let Some((_, skey)) = item.plex_guid.as_deref().and_then(parse_plex_id) else {
                        continue;
                    };
                    match pa.fetch_tv_season(&skey, sn).await {
                        Ok(v) => v,
                        Err(_) => continue,
                    }
                } else if let Some(ref pub_client) = public_client_used {
                    if !tm.tmdb_id.starts_with("tvmaze:") {
                        continue;
                    }
                    match pub_client.fetch_tv_season(&tm.tmdb_id, sn).await {
                        Ok(v) => v,
                        Err(_) => continue,
                    }
                } else if let Some(ref client) = tmdb_opt {
                    match client.fetch_tv_season(&tm.tmdb_id, sn).await {
                        Ok(v) => v,
                        Err(_) => continue,
                    }
                } else {
                    continue;
                };
                if let Some(ref name) = sm.name {
                    s.title = name.clone();
                }
                if sm.overview.is_some() {
                    s.overview = sm.overview.clone();
                }
                if let Some(ref pp) = sm.poster_path {
                    if let Some(ref pa) = plex_client_used {
                        pa.cache_still_image(&paths.images_dir, &s.id, pp, &mut s.image_paths)
                            .await;
                    } else if let Some(ref pub_client) = public_client_used {
                        pub_client
                            .cache_season_poster(&paths.images_dir, &s.id, pp, &mut s.image_paths)
                            .await;
                    } else if let Some(ref client) = tmdb_opt {
                        client
                            .cache_season_poster(&paths.images_dir, &s.id, pp, &mut s.image_paths)
                            .await;
                    }
                }
                let _ = db.force_update_metadata(&s);

                let eq = ItemQuery {
                    series_id: Some(item.id.clone()),
                    parent_id: Some(s.id.clone()),
                    item_types: vec!["Episode".to_string()],
                    limit: 500,
                    ..Default::default()
                };
                if let Ok((eps, _)) = db.query_items("", &eq) {
                    for mut ep in eps {
                        let Some(en) = ep.episode_number else { continue };
                        let Some(tep) = sm.episodes.iter().find(|e| e.episode_number == en) else {
                            continue;
                        };
                        if let Some(ref n) = tep.name {
                            ep.title = n.clone();
                        }
                        if tep.overview.is_some() {
                            ep.overview = tep.overview.clone();
                        }
                        if tep.air_date.is_some() {
                            ep.premiere_date = tep.air_date.clone();
                        }
                        if tep.rating.is_some() {
                            ep.rating = tep.rating;
                        }
                        if let Some(rm) = tep.runtime_minutes {
                            ep.runtime_ticks = Some(rm * TICKS_PER_MINUTE);
                        }
                        if let Some(ref sp) = tep.still_path {
                            if let Some(ref pa) = plex_client_used {
                                pa.cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                                    .await;
                            } else if let Some(ref pub_client) = public_client_used {
                                pub_client
                                    .cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                                    .await;
                            } else if let Some(ref client) = tmdb_opt {
                                client
                                    .cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                                    .await;
                            }
                        }
                        let _ = db.force_update_metadata(&ep);
                    }
                }
            }
        }
    }

    Ok(item)
}

/// 仅重扫单个媒体文件同目录下的外挂字幕并更新 `external_subtitles`（保留内封轨道）。
pub fn rescan_subtitles_for_file(
    db: &Database,
    file_id: &str,
) -> Result<Vec<ExternalSubtitleRecord>, String> {
    let Some(file) = db.get_media_file_by_id(file_id)? else {
        return Err("媒体文件记录不存在".to_string());
    };
    let path = Path::new(&file.path);
    if !path.is_file() {
        return Err("视频文件在磁盘上不存在".to_string());
    }
    let streams = db.list_streams_for_file(file_id)?;
    let start_idx = streams.iter().map(|s| s.stream_index).max().unwrap_or(0) + 1;
    let subs = parser::discover_external_subtitles(path, start_idx.max(100));
    db.replace_external_subtitles_only(file_id, &subs)?;
    Ok(subs)
}

/// 对单个条目（电影 / 剧集 / 季 / 单集）执行 ffprobe 探测与外挂字幕重扫。
pub async fn analyze_single_item(
    db: &Database,
    probe: &ProbeManager,
    item_id: &str,
) -> Result<usize, String> {
    let Some(item) = db.get_media_item(item_id)? else {
        return Err("媒体条目不存在".to_string());
    };
    let mut target_item_ids = vec![item.id.clone()];
    if item.item_type == "Series" {
        let eq = ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Episode".to_string()],
            limit: 2000,
            ..Default::default()
        };
        if let Ok((eps, _)) = db.query_items("", &eq) {
            target_item_ids.extend(eps.into_iter().map(|e| e.id));
        }
    } else if item.item_type == "Season" {
        let eq = ItemQuery {
            parent_id: Some(item.id.clone()),
            item_types: vec!["Episode".to_string()],
            limit: 1000,
            ..Default::default()
        };
        if let Ok((eps, _)) = db.query_items("", &eq) {
            target_item_ids.extend(eps.into_iter().map(|e| e.id));
        }
    }
    let mut total_files = 0usize;
    for tid in target_item_ids {
        let files = db.list_media_files_for_item(&tid)?;
        if files.is_empty() {
            continue;
        }
        let n = probe_item(db, probe, &tid).await.unwrap_or(0);
        total_files += n;
        for f in files {
            let _ = rescan_subtitles_for_file(db, &f.id);
        }
    }
    Ok(total_files)
}

/// 刷新单个条目元数据（重新读本地 NFO/图片，若已匹配 TMDB 则重新拉取，严格尊重字段锁 `locked_fields`）。
pub async fn refresh_single_item(
    db: &Database,
    paths: &AppPaths,
    item_id: &str,
) -> Result<MediaItemRecord, String> {
    let Some(mut item) = db.get_media_item(item_id)? else {
        return Err("媒体条目不存在".to_string());
    };
    // 显式单条目刷新仅遵守字段级锁 `locked_fields`，避免 `manual_match` 设置的整体 `metadata_locked` 阻断刷新
    let is_locked = |field: &str, item: &MediaItemRecord| -> bool {
        item.locked_fields
            .iter()
            .any(|f| f.eq_ignore_ascii_case(field))
    };

    let files = db.list_media_files_for_item(&item.id)?;
    let lib = db.get_library(&item.library_id)?;
    let allow_local = lib.as_ref().map(|l| l.prefer_nfo).unwrap_or(true);

    // 1) 从本地 NFO 与本地图片补充/刷新未锁定字段
    if allow_local {
        if let Some(first_file) = files.first() {
            let vp = Path::new(&first_file.path);
            let nfo_opt = if item.item_type == "Episode" {
                nfo::find_episode_nfo(vp).and_then(|p| nfo::parse_nfo_file(&p))
            } else {
                nfo::find_movie_nfo(vp).and_then(|p| nfo::parse_nfo_file(&p))
            };
            if let Some(n) = nfo_opt {
                if !is_locked("title", &item) {
                    if let Some(v) = n.title { item.title = v; }
                }
                if !is_locked("original_title", &item) && n.original_title.is_some() {
                    item.original_title = n.original_title;
                }
                if !is_locked("year", &item) && n.year.is_some() {
                    item.year = n.year;
                }
                if !is_locked("overview", &item) && n.overview.is_some() {
                    item.overview = n.overview;
                }
                if !is_locked("premiere_date", &item) && n.premiere_date.is_some() {
                    item.premiere_date = n.premiere_date;
                }
                if !is_locked("rating", &item) && n.rating.is_some() {
                    item.rating = n.rating;
                }
                if !is_locked("genres", &item) && !n.genres.is_empty() {
                    item.genres = n.genres;
                }
                if !is_locked("studios", &item) && !n.studios.is_empty() {
                    item.studios = n.studios;
                }
                if !is_locked("people", &item) && !n.people.is_empty() {
                    item.people = n.people;
                }
                if item.tmdb_id.is_none() { item.tmdb_id = n.tmdb_id; }
                if item.imdb_id.is_none() { item.imdb_id = n.imdb_id; }
            }
            let local_imgs = if item.item_type == "Episode" {
                nfo::discover_episode_images(vp)
            } else {
                nfo::discover_movie_images(vp)
            };
            if !is_locked("poster", &item) && local_imgs.primary.is_some() {
                item.image_paths.primary = local_imgs.primary;
            }
            if !is_locked("backdrop", &item) && local_imgs.backdrop.is_some() {
                item.image_paths.backdrop = local_imgs.backdrop;
            }
            if !is_locked("poster", &item) && local_imgs.thumb.is_some() {
                item.image_paths.thumb = local_imgs.thumb;
            }
            if local_imgs.logo.is_some() && item.image_paths.logo.is_none() {
                item.image_paths.logo = local_imgs.logo;
            }
        }
    }

    // 2) 若已有 Plex GUID / TMDB / 公开源 ID 或 IMDb ID，尝试在线拉取最新元数据与演职员头像（只覆盖未锁字段）
    if (item.plex_guid.is_some() || item.tmdb_id.is_some() || item.imdb_id.is_some())
        && (item.item_type == "Movie" || item.item_type == "Series")
    {
        let settings = db.get_settings().unwrap_or_default();
        let machine_id = db.get_or_create_machine_id();
        let plex_opt = PlexAgentClient::from_settings(
            &settings,
            lib.as_ref(),
            Some(&item.item_prefs),
            &machine_id,
        );
        let tmdb_opt = TmdbClient::from_settings(&settings);
        let pub_client_opt = if settings.enable_public_fallback {
            Some(PublicMetadataClient::from_settings(&settings))
        } else {
            None
        };
        let mut used_public = false;
        let mut used_plex = false;
        let is_series = item.item_type == "Series";
        let raw_pguid = item.plex_guid.clone();
        let raw_tid = item.tmdb_id.clone();
        let raw_imdb = item.imdb_id.clone();

        let meta_res = if let (Some(ref pa), Some(ref pg)) = (&plex_opt, &raw_pguid) {
            if let Some((_, pkey)) = parse_plex_id(pg) {
                used_plex = true;
                let auto_col = lib
                    .as_ref()
                    .map(|l| l.auto_collections)
                    .unwrap_or(settings.auto_collections_enabled);
                if is_series {
                    pa.fetch_tv_by_key(&pkey).await.ok()
                } else {
                    pa.fetch_movie_by_key(&pkey, auto_col).await.ok()
                }
            } else {
                None
            }
        } else if let Some(ref c) = tmdb_opt {
            let numeric_tid = raw_tid
                .as_deref()
                .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()));
            let resolved_tid = if let Some(tid) = numeric_tid {
                Some(tid.to_string())
            } else if let Some(ref iid) = raw_imdb {
                let found = if is_series {
                    c.find_tv_by_external_id(iid, "imdb_id").await.ok().flatten()
                } else {
                    c.find_movie_by_imdb(iid).await.ok().flatten()
                };
                if let Some(ref new_tid) = found {
                    item.tmdb_id = Some(new_tid.clone());
                }
                found
            } else {
                None
            };
            if let Some(ref tid) = resolved_tid {
                if is_series {
                    c.fetch_tv_by_id(tid).await.ok()
                } else {
                    c.fetch_movie_by_id(tid).await.ok()
                }
            } else {
                None
            }
        } else if let Some(ref pc) = pub_client_opt {
            used_public = true;
            if is_series {
                let resolved_pid = if let Some(ref tid) = raw_tid {
                    if tid.starts_with("tvmaze:") {
                        Some(tid.clone())
                    } else {
                        None
                    }
                } else if let Some(ref iid) = raw_imdb {
                    pc.find_tv_by_external_id(iid, "imdb_id").await.ok().flatten()
                } else {
                    None
                };
                if let Some(ref pid) = resolved_pid {
                    pc.fetch_tv_by_id(pid).await.ok()
                } else {
                    None
                }
            } else if let Some(ref imdb) = raw_imdb {
                pc.fetch_movie_by_imdb(imdb).await.ok()
            } else if let Some(ref tid) = raw_tid {
                if tid.starts_with("imdb:") || tid.starts_with("tt") {
                    pc.fetch_movie_by_imdb(tid).await.ok()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(mut m) = meta_res {
            if !is_locked("title", &item) && !m.title.is_empty() {
                item.title = m.title;
                item.sort_title = item.title.to_ascii_lowercase();
            }
            if !is_locked("original_title", &item) && m.original_title.is_some() {
                item.original_title = m.original_title;
            }
            if !is_locked("year", &item) && m.year.is_some() {
                item.year = m.year;
            }
            if !is_locked("overview", &item) && m.overview.is_some() {
                item.overview = m.overview;
            }
            if !is_locked("premiere_date", &item) && m.premiere_date.is_some() {
                item.premiere_date = m.premiere_date;
            }
            if !is_locked("rating", &item) && m.rating.is_some() {
                item.rating = m.rating;
            }
            if !is_locked("tagline", &item) && m.tagline.is_some() {
                item.tagline = m.tagline;
            }
            if !is_locked("content_rating", &item) && m.content_rating.is_some() {
                item.content_rating = m.content_rating;
            }
            if let Some(rm) = m.runtime_minutes {
                item.runtime_ticks = Some(rm * TICKS_PER_MINUTE);
            }
            if !is_locked("genres", &item) && !m.genres.is_empty() {
                item.genres = m.genres;
            }
            if !is_locked("studios", &item) && !m.studios.is_empty() {
                item.studios = m.studios;
            }
            if !is_locked("people", &item) && !m.people.is_empty() {
                if used_plex {
                    if let Some(ref pa) = plex_opt {
                        pa.cache_people_avatars(&paths.images_dir, &mut m.people)
                            .await;
                    }
                } else if used_public {
                    if let Some(ref pc) = pub_client_opt {
                        pc.cache_people_avatars(&paths.images_dir, &mut m.people)
                            .await;
                    }
                } else if let Some(ref c) = tmdb_opt {
                    c.cache_people_avatars(&paths.images_dir, &mut m.people)
                        .await;
                }
                item.people = m.people;
            }
            if m.plex_guid.is_some() && item.plex_guid.is_none() {
                item.plex_guid = m.plex_guid;
            }
            if m.imdb_id.is_some() && item.imdb_id.is_none() {
                item.imdb_id = m.imdb_id;
            }
            if !m.tmdb_id.starts_with("imdb:") && item.tmdb_id.is_none() {
                item.tmdb_id = Some(m.tmdb_id.clone());
            }
            let mut fetched_imgs = item.image_paths.clone();
            if used_plex {
                if let Some(ref pa) = plex_opt {
                    pa.cache_images(
                        &paths.images_dir,
                        &item.id,
                        m.poster_path.as_deref(),
                        m.backdrop_path.as_deref(),
                        m.logo_path.as_deref(),
                        &mut fetched_imgs,
                    )
                    .await;
                }
            } else if used_public {
                if let Some(ref pc) = pub_client_opt {
                    pc.cache_images(
                        &paths.images_dir,
                        &item.id,
                        m.poster_path.as_deref(),
                        m.backdrop_path.as_deref(),
                        &mut fetched_imgs,
                    )
                    .await;
                }
            } else if let Some(ref c) = tmdb_opt {
                c.cache_images(
                    &paths.images_dir,
                    &item.id,
                    m.poster_path.as_deref(),
                    m.backdrop_path.as_deref(),
                    &mut fetched_imgs,
                )
                .await;
            }
            if !is_locked("poster", &item) && fetched_imgs.primary.is_some() {
                item.image_paths.primary = fetched_imgs.primary;
            }
            if !is_locked("backdrop", &item) && fetched_imgs.backdrop.is_some() {
                item.image_paths.backdrop = fetched_imgs.backdrop;
            }
            if fetched_imgs.logo.is_some() && item.image_paths.logo.is_none() {
                item.image_paths.logo = fetched_imgs.logo;
            }
        }
    }

    // 3) 若条目是单文件影片/单集，同时刷新外挂字幕
    for f in &files {
        let _ = rescan_subtitles_for_file(db, &f.id);
    }

    // 写回 DB（force_update_metadata 完整持久化 tmdb_id/imdb_id/runtime_ticks/people/locked 状态，保留原有 metadata_locked/locked_fields）
    db.force_update_metadata(&item)?;
    let patch = crate::db::models::MediaEditPatch {
        title: Some(item.title.clone()),
        original_title: item.original_title.clone(),
        year: item.year,
        premiere_date: item.premiere_date.clone(),
        rating: item.rating,
        overview: item.overview.clone(),
        genres: Some(item.genres.clone()),
        studios: Some(item.studios.clone()),
        people: Some(item.people.clone()),
        locked_fields: Some(item.locked_fields.clone()),
        metadata_locked: Some(item.metadata_locked),
        ..Default::default()
    };
    let _ = db.edit_media_item(&item.id, &patch)?;
    let _ = db.update_item_image_paths_keep_lock(&item.id, &item.image_paths);
    db.get_media_item(&item.id)?
        .ok_or_else(|| "刷新后条目丢失".to_string())
}
