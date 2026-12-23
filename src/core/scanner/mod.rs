use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use crate::config::AppPaths;
use crate::core::events::{EventBus, ServerEvent};
use crate::core::plex_agent::{normalized_library_agent, PlexAgentClient};
use crate::core::plexignore::PlexIgnoreRules;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::PublicMetadataClient;
use crate::core::tmdb::{TmdbClient, TmdbSeasonMetadata};
use crate::core::parser;
use crate::db::{now_iso, Database, LibraryRecord, ScanJobRecord};

mod episode;
mod maintenance;
mod movie;
mod other;

pub use maintenance::*;

pub(super) const TICKS_PER_MINUTE: i64 = 60 * 10_000_000;
pub(super) const TICKS_PER_MS: i64 = 10_000;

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
    let existing_fps = db.list_library_file_fingerprints(&lib.id).unwrap_or_default();
    let mut unchanged_paths: Vec<String> = Vec::new();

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
            if lib.collection_type != "tvshows" && lib.collection_type != "other" {
                let fname = file_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if parser::looks_like_episode_filename(fname) {
                    tracing::debug!(file = %file_path.display(), "电影库跳过疑似剧集文件");
                    continue;
                }
            }
            if let Ok((_, _, fp)) = file_stat(&file_path) {
                let path_str = file_path.to_string_lossy().to_string();
                if existing_fps.get(&path_str).map(|s| s == &fp).unwrap_or(false) {
                    unchanged_paths.push(path_str);
                    processed += 1;
                    matched += 1;
                    if unchanged_paths.len() >= 500 {
                        db.batch_touch_media_files_seen(&unchanged_paths, &now_iso())?;
                        unchanged_paths.clear();
                    }
                    continue;
                }
            }
            let res = if lib.collection_type == "tvshows" {
                episode::process_episode(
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
                other::process_other_video(db, lib, &file_path, active_probe).await
            } else {
                let dir_file_count = file_path
                    .parent()
                    .and_then(|d| dir_counts.get(d))
                    .copied()
                    .unwrap_or(1);
                movie::process_movie(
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

    if !unchanged_paths.is_empty() {
        db.batch_touch_media_files_seen(&unchanged_paths, &now_iso())?;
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

pub(super) fn file_stat(path: &Path) -> Result<(i64, i64, String), String> {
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
pub(super) async fn build_streams_with_optional_probe(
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

