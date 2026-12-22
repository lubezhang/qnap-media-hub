use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use crate::config::AppPaths;
use crate::core::events::{EventBus, ServerEvent};
use crate::core::plexignore::PlexIgnoreRules;
use crate::core::plexmatch::PlexMatchHints;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::{is_public_id, PublicMetadataClient};
use crate::core::tmdb::{TmdbClient, TmdbSeasonMetadata};
use crate::core::{nfo, parser};
use crate::db::{
    now_iso, stable_id, Database, ItemQuery, LibraryRecord, MediaFileRecord, MediaItemRecord,
    ScanJobRecord,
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
    let tmdb = TmdbClient::from_settings(&settings);
    let public_meta = if tmdb.is_none() {
        Some(PublicMetadataClient::from_settings(&settings))
    } else {
        None
    };
    let active_probe = if settings.enable_ffprobe {
        probe.filter(|p| p.has_ffprobe())
    } else {
        None
    };

    let mut total = 0i64;
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;
    let mut seen_series: HashMap<String, Option<String>> = HashMap::new();
    let mut season_cache: HashMap<(String, i32), Option<TmdbSeasonMetadata>> = HashMap::new();
    let mut ignore_cache: HashMap<PathBuf, PlexIgnoreRules> = HashMap::new();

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
                }
                true
            })
            .filter_map(|e| e.ok())
            .filter(|e| {
                if !e.file_type().is_file() || !parser::is_video_file(e.path()) {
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
                    tmdb.as_ref(),
                    public_meta.as_ref(),
                    active_probe,
                    &mut seen_series,
                    &mut season_cache,
                )
                .await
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

    let pruned = db.prune_stale_files(&lib.id, &started_at)?;
    if pruned > 0 {
        tracing::info!(library = %lib.name, pruned, "已清理失效媒体文件记录");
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

async fn process_movie(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    video_path: &Path,
    dir_file_count: usize,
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

    let nfo_meta = if lib.prefer_nfo {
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

    if let Some(client) = tmdb {
        let need_online =
            overview.is_none() || image_paths.primary.is_none() || tmdb_id.is_none();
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
                if genres.is_empty() {
                    genres = tm.genres;
                }
                if studios.is_empty() {
                    studios = tm.studios;
                }
                if people.is_empty() {
                    people = tm.people;
                }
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
        let need_online = overview.is_none() || image_paths.primary.is_none();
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
                if people.is_empty() {
                    people = tm.people;
                }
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

    let is_matched = nfo_meta.is_some() || tmdb_id.is_some() || imdb_id.is_some();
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
        metadata_locked: false,
        genres,
        people,
        studios,
        image_paths,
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

    if let Some(cname) = col_name
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let mut poster_local: Option<String> = None;
        if let (Some(client), Some(remote)) = (tmdb, col_poster_remote.as_deref()) {
            let cid_key = col_tmdb_id.as_deref().unwrap_or(cname);
            poster_local = client
                .cache_collection_poster(&paths.images_dir, &stable_id(cid_key), remote)
                .await;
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

    Ok(is_matched)
}

#[allow(clippy::too_many_arguments)]
async fn process_episode(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    library_root: &Path,
    video_path: &Path,
    tmdb: Option<&TmdbClient>,
    public_meta: Option<&PublicMetadataClient>,
    probe: Option<&ProbeManager>,
    seen_series: &mut HashMap<String, Option<String>>,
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

    // 确保 Series 主条目存在并记录其 TMDB ID（供分季/分集在线刮削使用）
    let series_tmdb_id: Option<String> = if let Some(cached_tid) = seen_series.get(&series_id) {
        cached_tid.clone()
    } else {
        let show_nfo = if lib.prefer_nfo {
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

        if let Some(client) = tmdb {
            let need_online =
                s_overview.is_none() || s_images.primary.is_none() || s_tmdb.is_none();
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
            let need_online =
                s_overview.is_none() || s_images.primary.is_none() || s_tmdb.is_none();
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
            metadata_locked: false,
            genres: s_genres,
            people: s_people,
            studios: s_studios,
            image_paths: s_images,
            date_added: now.clone(),
            updated_at: now.clone(),
        })?;

        seen_series.insert(series_id.clone(), s_tmdb.clone());
        s_tmdb
    };

    let ep_nfo = if lib.prefer_nfo {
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

    // 按需在线拉取整季数据（TMDB 或内置 TVMaze 零 Key 源，带单次扫描缓存）
    let mut tmdb_season_meta: Option<&TmdbSeasonMetadata> = None;
    if let (Some(client), Some(tid)) = (tmdb, series_tmdb_id.as_deref()) {
        // 对于日期型剧集（season_num >= 1900），先尝试拉取 season 1 用于按 air_date 匹配，或保持原样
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
    let season_nfo = if lib.prefer_nfo {
        nfo::find_season_nfo(&series_dir, season_dir_opt, season_num)
            .and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };
    let mut season_imgs =
        nfo::discover_season_images_with_dir(&series_dir, season_dir_opt, season_num);
    if let (Some(client), Some(sm)) = (tmdb, tmdb_season_meta) {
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
        metadata_locked: false,
        genres: vec![],
        people: vec![],
        studios: vec![],
        image_paths: season_imgs,
        date_added: now.clone(),
        updated_at: now.clone(),
    })?;

    let ep_id = stable_id(&format!("ep:{path_str}"));
    let mut ep_images = nfo::discover_episode_images(video_path);
    if let (Some(client), Some(tep)) = (tmdb, matched_tmdb_ep) {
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
        metadata_locked: false,
        genres: vec![],
        people: ep_nfo.as_ref().map(|n| n.people.clone()).unwrap_or_default(),
        studios: vec![],
        image_paths: ep_images,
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
    let raw_id = tmdb_id.trim();
    let is_series = item.item_type == "Series";
    let tmdb_opt = TmdbClient::from_settings(&settings);
    let use_public = is_public_id(raw_id) || tmdb_opt.is_none();

    let mut imgs = item.image_paths.clone();
    imgs.primary = None;
    imgs.backdrop = None;

    let (tm, public_client_used) = if use_public {
        let pub_client = PublicMetadataClient::from_settings(&settings);
        let fetched = if is_series {
            pub_client.fetch_tv_by_id(raw_id).await?
        } else {
            pub_client.fetch_movie_by_imdb(raw_id).await?
        };
        pub_client
            .cache_images(
                &paths.images_dir,
                &item.id,
                fetched.poster_path.as_deref(),
                fetched.backdrop_path.as_deref(),
                &mut imgs,
            )
            .await;
        (fetched, Some(pub_client))
    } else {
        let client = tmdb_opt
            .as_ref()
            .ok_or_else(|| "请先在系统设置中配置元数据代理地址（免 Key）或 TMDB API Key".to_string())?;
        let fetched = if is_series {
            client.fetch_tv_by_id(raw_id).await?
        } else {
            client.fetch_movie_by_id(raw_id).await?
        };
        client
            .cache_images(
                &paths.images_dir,
                &item.id,
                fetched.poster_path.as_deref(),
                fetched.backdrop_path.as_deref(),
                &mut imgs,
            )
            .await;
        (fetched, None)
    };

    item.title = tm.title;
    item.sort_title = item.title.to_ascii_lowercase();
    item.original_title = tm.original_title;
    item.year = tm.year;
    item.overview = tm.overview;
    item.premiere_date = tm.premiere_date;
    item.rating = tm.rating;
    item.runtime_ticks = tm.runtime_minutes.map(|m| m * TICKS_PER_MINUTE);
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
        if let (Some(client), Some(cname)) = (tmdb_opt.as_ref(), tm.collection_name.as_deref()) {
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
                let sm = if let Some(ref pub_client) = public_client_used {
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
                    if let Some(ref pub_client) = public_client_used {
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
                            if let Some(ref pub_client) = public_client_used {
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
