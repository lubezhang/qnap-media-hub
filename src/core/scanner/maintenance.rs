use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

const SECTION_REFRESH_CONCURRENCY: usize = 4;
pub const BUTLER_MAX_MOVIES_PER_RUN: usize = 100;
pub const BUTLER_MAX_SHOWS_PER_RUN: usize = 100;
pub const BUTLER_STALE_DAYS: i64 = 30;
pub const BUTLER_RECENT_RELEASE_DAYS: i64 = 90;
pub const BUTLER_RECENT_STALE_DAYS: i64 = 7;

static SECTION_REFRESH_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn section_refresh_semaphore() -> &'static Arc<Semaphore> {
    SECTION_REFRESH_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(SECTION_REFRESH_CONCURRENCY)))
}

use crate::config::AppPaths;
use crate::core::events::{EventBus, ServerEvent};
use crate::core::plex_agent::{parse_plex_id, PlexAgentClient};
use crate::core::probe::ProbeManager;
use crate::core::public_meta::{is_public_id, PublicMetadataClient};
use crate::core::tmdb::{TmdbClient, TmdbSeasonMetadata};
use crate::core::{nfo, parser};
use crate::db::{
    now_iso, stable_id, Database, ExternalSubtitleRecord, ImagePaths, ItemQuery, MediaItemRecord,
};

use super::{TICKS_PER_MINUTE, TICKS_PER_MS};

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


/// 按 Plex 1.43.5 Butler (`sub_75b270`) 规则筛选本轮周期性刷新目标：
/// - 仅保留未锁定的 `Movie` / `Series` 且至少拥有 `plex_guid` / `tmdb_id` / `imdb_id`；
/// - 近 90 天内上映/首播的条目需距上次刷新满 7 天，其余需满 30 天；
/// - 按 `updated_at` 升序（最久未刷新优先），单轮最多取 `max_movies` 部电影 + `max_shows` 部剧集。
pub fn select_butler_refresh_targets(
    items: Vec<MediaItemRecord>,
    now_utc: chrono::DateTime<chrono::Utc>,
    max_movies: usize,
    max_shows: usize,
) -> Vec<MediaItemRecord> {
    let parse_ts = |raw: &str| -> Option<chrono::DateTime<chrono::Utc>> {
        let t = raw.trim();
        if t.is_empty() {
            return None;
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
            return Some(dt.with_timezone(&chrono::Utc));
        }
        if let Ok(d) = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d") {
            return d
                .and_hms_opt(0, 0, 0)
                .map(|ndt| chrono::DateTime::from_naive_utc_and_offset(ndt, chrono::Utc));
        }
        None
    };

    let mut eligible_movies: Vec<MediaItemRecord> = Vec::new();
    let mut eligible_shows: Vec<MediaItemRecord> = Vec::new();

    for item in items {
        if item.metadata_locked {
            continue;
        }
        if !matches!(item.item_type.as_str(), "Movie" | "Series") {
            continue;
        }
        if item.plex_guid.is_none() && item.tmdb_id.is_none() && item.imdb_id.is_none() {
            continue;
        }
        let is_recent_release = item
            .premiere_date
            .as_deref()
            .and_then(parse_ts)
            .map(|dt| now_utc.signed_duration_since(dt).num_days() <= BUTLER_RECENT_RELEASE_DAYS)
            .unwrap_or(false);
        let stale_days = if is_recent_release {
            BUTLER_RECENT_STALE_DAYS
        } else {
            BUTLER_STALE_DAYS
        };
        let is_stale = match parse_ts(&item.updated_at) {
            Some(dt) => now_utc.signed_duration_since(dt).num_days() >= stale_days,
            None => true,
        };
        if !is_stale {
            continue;
        }
        if item.item_type == "Movie" {
            eligible_movies.push(item);
        } else {
            eligible_shows.push(item);
        }
    }

    eligible_movies.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
    eligible_shows.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));

    let mut out = Vec::with_capacity(
        eligible_movies.len().min(max_movies) + eligible_shows.len().min(max_shows),
    );
    out.extend(eligible_movies.into_iter().take(max_movies));
    out.extend(eligible_shows.into_iter().take(max_shows));
    out
}

/// 刷新单个媒体库中所有未锁定条目的元数据（受 `PMS SecRefresh = 4` 并发闸门保护）。
pub async fn refresh_library_metadata(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    let _sec_permit = section_refresh_semaphore()
        .acquire()
        .await
        .map_err(|_| "媒体库刷新信号量已关闭".to_string())?;

    let items = db.list_items_in_library(library_id)?;
    let targets: Vec<_> = items
        .into_iter()
        .filter(|i| {
            matches!(i.item_type.as_str(), "Movie" | "Series")
                && !i.metadata_locked
                && (i.plex_guid.is_some()
                    || i.tmdb_id.is_some()
                    || i.imdb_id.is_some()
                    || nfo::looks_like_raw_filename_title(&i.title))
        })
        .collect();
    let total = targets.len() as i64;
    let mut refreshed = 0usize;
    let mut paused_reason: Option<String> = None;
    let settings = db.get_settings().unwrap_or_default();
    let lib_opt = db.get_library(library_id).ok().flatten();
    let machine_id = db.get_or_create_machine_id();
    let plex_opt = PlexAgentClient::from_settings(&settings, lib_opt.as_ref(), None, &machine_id);

    let job_id = format!("refresh-{library_id}");
    let ctrl_guard = match events {
        Some(ev) => match ev.try_register_job_control(&job_id) {
            Some(g) => Some(g),
            None => return Err("该媒体库正在刷新元数据，请稍后再试".to_string()),
        },
        None => None,
    };
    let mut stopped = false;

    for (idx, item) in targets.iter().enumerate() {
        if let Some(ref g) = ctrl_guard {
            if g.is_stopped() {
                stopped = true;
                break;
            }
            if g.is_paused() {
                if let Some(ev) = events {
                    ev.publish(ServerEvent::JobUpdate {
                        job_id: job_id.clone(),
                        job_type: "library.refresh".to_string(),
                        library_id: Some(library_id.to_string()),
                        status: "paused".to_string(),
                        processed: idx as i64,
                        total,
                        detail: Some(format!("已暂停刷新元数据：{}", item.title)),
                    });
                }
                if !g.wait_if_paused().await {
                    stopped = true;
                    break;
                }
            }
        }
        let ref_id_opt = item
            .plex_guid
            .as_deref()
            .or(item.tmdb_id.as_deref())
            .or(item.imdb_id.as_deref());
        let needs_plex_check = ref_id_opt
            .map(|r| parse_plex_id(r).is_some())
            .unwrap_or(true);
        if needs_plex_check {
            if let Some(ref pa) = plex_opt {
                if pa.is_in_cooldown() {
                    let st = pa.provider_status();
                    paused_reason = Some(format!(
                        "Plex 元数据服务处于 {:?} 冷却中（剩余 {}s），已暂停本轮刷新",
                        st.status, st.retry_after_secs
                    ));
                    break;
                }
            }
        }
        let ok = if let Some(ref_id) = ref_id_opt {
            rematch_item_by_tmdb(db, paths, &item.id, ref_id, false)
                .await
                .is_ok()
        } else {
            refresh_single_item(db, paths, &item.id).await.is_ok()
        };
        if ok {
            refreshed += 1;
        }
        if let Some(ev) = events {
            let is_paused = ctrl_guard.as_ref().map(|g| g.is_paused()).unwrap_or(false);
            if !is_paused {
                ev.publish(ServerEvent::JobUpdate {
                    job_id: job_id.clone(),
                    job_type: "library.refresh".to_string(),
                    library_id: Some(library_id.to_string()),
                    status: "running".to_string(),
                    processed: (idx + 1) as i64,
                    total,
                    detail: Some(format!("正在刷新元数据：{}", item.title)),
                });
            }
        }
    }
    if let Some(ev) = events {
        let final_status = if stopped { "stopped" } else { "completed" };
        let detail = if stopped {
            format!("已手动停止刷新：已更新 {refreshed} 个条目")
        } else {
            paused_reason.unwrap_or_else(|| format!("刷新完成：更新 {refreshed} 个条目"))
        };
        ev.publish(ServerEvent::JobUpdate {
            job_id,
            job_type: "library.refresh".to_string(),
            library_id: Some(library_id.to_string()),
            status: final_status.to_string(),
            processed: if stopped { refreshed as i64 } else { total },
            total,
            detail: Some(detail),
        });
    }
    Ok(refreshed)
}

/// 定时维护任务（对齐 Plex Butler `sub_75b270`）：
/// 全局单轮最多刷新 `100` 部过期电影 + `100` 部过期剧集，并在 Plex 提供端进入冷却时提前暂停。
pub async fn refresh_all_libraries_periodic(
    db: &Database,
    paths: &AppPaths,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    let _sec_permit = section_refresh_semaphore()
        .acquire()
        .await
        .map_err(|_| "媒体库刷新信号量已关闭".to_string())?;

    let libs = db.list_libraries()?;
    let mut all_items = Vec::new();
    for lib in &libs {
        if let Ok(items) = db.list_items_in_library(&lib.id) {
            all_items.extend(items);
        }
    }
    let targets = select_butler_refresh_targets(
        all_items,
        chrono::Utc::now(),
        BUTLER_MAX_MOVIES_PER_RUN,
        BUTLER_MAX_SHOWS_PER_RUN,
    );
    let total = targets.len() as i64;
    let mut refreshed = 0usize;
    let mut paused_reason: Option<String> = None;
    let settings = db.get_settings().unwrap_or_default();
    let machine_id = db.get_or_create_machine_id();
    let plex_opt = PlexAgentClient::from_settings(&settings, None, None, &machine_id);

    let job_id = "butler-refresh-metadata".to_string();
    let ctrl_guard = events.map(|ev| ev.register_job_control(&job_id));
    let mut stopped = false;

    for (idx, item) in targets.iter().enumerate() {
        if let Some(ref g) = ctrl_guard {
            if g.is_stopped() {
                stopped = true;
                break;
            }
            if g.is_paused() {
                if let Some(ev) = events {
                    ev.publish(ServerEvent::JobUpdate {
                        job_id: job_id.clone(),
                        job_type: "library.refresh".to_string(),
                        library_id: Some(item.library_id.clone()),
                        status: "paused".to_string(),
                        processed: idx as i64,
                        total,
                        detail: Some(format!("已暂停 Butler 刷新：{}", item.title)),
                    });
                }
                if !g.wait_if_paused().await {
                    stopped = true;
                    break;
                }
            }
        }
        let Some(ref_id) = item
            .plex_guid
            .as_deref()
            .or(item.tmdb_id.as_deref())
            .or(item.imdb_id.as_deref())
        else {
            continue;
        };
        if parse_plex_id(ref_id).is_some() {
            if let Some(ref pa) = plex_opt {
                if pa.is_in_cooldown() {
                    let st = pa.provider_status();
                    paused_reason = Some(format!(
                        "Plex 元数据服务处于 {:?} 冷却中（剩余 {}s），已暂停本轮定期刷新",
                        st.status, st.retry_after_secs
                    ));
                    break;
                }
            }
        }
        if rematch_item_by_tmdb(db, paths, &item.id, ref_id, false).await.is_ok() {
            refreshed += 1;
        }
        if let Some(ev) = events {
            let is_paused = ctrl_guard.as_ref().map(|g| g.is_paused()).unwrap_or(false);
            if !is_paused {
                ev.publish(ServerEvent::JobUpdate {
                    job_id: job_id.clone(),
                    job_type: "library.refresh".to_string(),
                    library_id: Some(item.library_id.clone()),
                    status: "running".to_string(),
                    processed: (idx + 1) as i64,
                    total,
                    detail: Some(format!("Butler 定期刷新：{}", item.title)),
                });
            }
        }
    }
    if let Some(ev) = events {
        let final_status = if stopped { "stopped" } else { "completed" };
        let detail = if stopped {
            format!("已手动停止 Butler 刷新：更新 {refreshed} / {total} 个条目")
        } else {
            paused_reason
                .unwrap_or_else(|| format!("Butler 定期刷新完成：更新 {refreshed} / {total} 个条目"))
        };
        ev.publish(ServerEvent::JobUpdate {
            job_id,
            job_type: "library.refresh".to_string(),
            library_id: None,
            status: final_status.to_string(),
            processed: if stopped { refreshed as i64 } else { total },
            total,
            detail: Some(detail),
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
    let job_id = format!("analyze-{library_id}");
    let ctrl_guard = match events {
        Some(ev) => match ev.try_register_job_control(&job_id) {
            Some(g) => Some(g),
            None => return Err("该媒体库正在重新分析媒体轨道，请稍后再试".to_string()),
        },
        None => None,
    };
    let mut stopped = false;
    for (idx, item) in targets.iter().enumerate() {
        if let Some(ref g) = ctrl_guard {
            if g.is_stopped() {
                stopped = true;
                break;
            }
            if g.is_paused() {
                if let Some(ev) = events {
                    ev.publish(ServerEvent::JobUpdate {
                        job_id: job_id.clone(),
                        job_type: "library.analyze".to_string(),
                        library_id: Some(library_id.to_string()),
                        status: "paused".to_string(),
                        processed: idx as i64,
                        total,
                        detail: Some(format!("已暂停轨道分析：{}", item.title)),
                    });
                }
                if !g.wait_if_paused().await {
                    stopped = true;
                    break;
                }
            }
        }
        if let Ok(n) = probe_item(db, probe, &item.id).await {
            probed += n;
        }
        if let Some(ev) = events {
            let is_paused = ctrl_guard.as_ref().map(|g| g.is_paused()).unwrap_or(false);
            if !is_paused {
                ev.publish(ServerEvent::JobUpdate {
                    job_id: job_id.clone(),
                    job_type: "library.analyze".to_string(),
                    library_id: Some(library_id.to_string()),
                    status: "running".to_string(),
                    processed: (idx + 1) as i64,
                    total,
                    detail: Some(format!("正在分析轨道：{}", item.title)),
                });
            }
        }
    }
    if let Some(ev) = events {
        let final_status = if stopped { "stopped" } else { "completed" };
        let detail = if stopped {
            format!("已手动停止轨道分析：已探测 {probed} 个文件")
        } else {
            format!("轨道分析完成：共探测 {probed} 个文件")
        };
        ev.publish(ServerEvent::JobUpdate {
            job_id,
            job_type: "library.analyze".to_string(),
            library_id: Some(library_id.to_string()),
            status: final_status.to_string(),
            processed: if stopped { probed as i64 } else { total },
            total,
            detail: Some(detail),
        });
    }
    Ok(probed)
}

#[derive(Debug, Clone)]
pub(super) enum ChosenSeasonPoster {
    Plex(String),
    Tmdb(String),
    Public(String),
}

/// 为指定季挑选与其他季及剧集海报不重复的特色封面（优先季专属候选，其次 TMDB 季候选与剧集候选池，最后兜底）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn pick_distinct_season_poster(
    season_num: i32,
    sm: Option<&TmdbSeasonMetadata>,
    season_from_plex: bool,
    season_from_public: bool,
    series_poster_url: Option<&str>,
    used_urls: &mut HashSet<String>,
    plex_agent: Option<&PlexAgentClient>,
    series_plex_guid: Option<&str>,
    tmdb: Option<&TmdbClient>,
    series_tmdb_id: Option<&str>,
    public_meta: Option<&PublicMetadataClient>,
) -> Option<ChosenSeasonPoster> {
    let is_taken = |u: &str, used: &HashSet<String>| -> bool {
        let t = u.trim();
        if t.is_empty() {
            return true;
        }
        if series_poster_url.is_some_and(|sp| sp.trim() == t) {
            return true;
        }
        used.contains(t)
    };

    // 1) 从本季元数据候选列表中选取第一张未被占用的封面
    if let Some(meta) = sm {
        for cand in meta
            .poster_candidates
            .iter()
            .chain(meta.poster_path.iter())
        {
            let trimmed = cand.trim();
            if !is_taken(trimmed, used_urls) {
                used_urls.insert(trimmed.to_string());
                return Some(if season_from_plex {
                    ChosenSeasonPoster::Plex(trimmed.to_string())
                } else if season_from_public {
                    ChosenSeasonPoster::Public(trimmed.to_string())
                } else {
                    ChosenSeasonPoster::Tmdb(trimmed.to_string())
                });
            }
        }
    }

    // 2) 若当前来源没有唯一季海报且 TMDB 可用，尝试 TMDB 季详情及季 `/images` 候选池
    if let (Some(client), Some(tid)) = (
        tmdb,
        series_tmdb_id.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())),
    ) {
        if let Ok(t_season) = client.fetch_tv_season(tid, season_num).await {
            for cand in t_season
                .poster_candidates
                .iter()
                .chain(t_season.poster_path.iter())
            {
                let trimmed = cand.trim();
                if !is_taken(trimmed, used_urls) {
                    used_urls.insert(trimmed.to_string());
                    return Some(ChosenSeasonPoster::Tmdb(trimmed.to_string()));
                }
            }
        }
        for fp in client
            .fetch_tv_season_poster_candidates(tid, season_num)
            .await
        {
            let trimmed = fp.trim();
            if !is_taken(trimmed, used_urls) {
                used_urls.insert(trimmed.to_string());
                return Some(ChosenSeasonPoster::Tmdb(trimmed.to_string()));
            }
        }
    }

    // 3) 若仍无唯一封面且 Plex 可用，尝试从剧集海报候选池中按序分配未占用海报
    if let (Some(pa), Some(pguid)) = (plex_agent, series_plex_guid) {
        if let Ok((posters, _)) = pa.fetch_artwork_candidates(pguid).await {
            for c in posters {
                let trimmed = c.url.trim();
                if !is_taken(trimmed, used_urls) {
                    used_urls.insert(trimmed.to_string());
                    return Some(ChosenSeasonPoster::Plex(trimmed.to_string()));
                }
            }
        }
    }

    // 4) 若仍无唯一封面且公开源（TVMaze）可用，尝试公开源季海报（若不同）
    if let (Some(pub_client), Some(tid)) = (public_meta, series_tmdb_id) {
        if tid.starts_with("tvmaze:") && !season_from_public {
            if let Ok(ps) = pub_client.fetch_tv_season(tid, season_num).await {
                if let Some(pp) = ps.poster_path.as_deref() {
                    let trimmed = pp.trim();
                    if !is_taken(trimmed, used_urls) {
                        used_urls.insert(trimmed.to_string());
                        return Some(ChosenSeasonPoster::Public(trimmed.to_string()));
                    }
                }
            }
        }
    }

    // 5) 最终保底：确实只有同一张海报时使用本季元数据 poster_path
    sm.and_then(|m| m.poster_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if season_from_plex {
                ChosenSeasonPoster::Plex(s.to_string())
            } else if season_from_public {
                ChosenSeasonPoster::Public(s.to_string())
            } else {
                ChosenSeasonPoster::Tmdb(s.to_string())
            }
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_chosen_season_poster(
    chosen: &ChosenSeasonPoster,
    paths: &AppPaths,
    season_id: &str,
    out: &mut ImagePaths,
    force_overwrite: bool,
    plex_agent: Option<&PlexAgentClient>,
    tmdb: Option<&TmdbClient>,
    public_meta: Option<&PublicMetadataClient>,
) {
    match chosen {
        ChosenSeasonPoster::Plex(url) => {
            if let Some(pa) = plex_agent {
                pa.cache_season_poster(&paths.images_dir, season_id, url, out, force_overwrite)
                    .await;
            }
        }
        ChosenSeasonPoster::Tmdb(path) => {
            if let Some(client) = tmdb {
                client
                    .cache_season_poster_with_overwrite(
                        &paths.images_dir,
                        season_id,
                        path,
                        out,
                        force_overwrite,
                    )
                    .await;
            }
        }
        ChosenSeasonPoster::Public(url) => {
            if let Some(pub_client) = public_meta {
                pub_client
                    .cache_season_poster_with_overwrite(
                        &paths.images_dir,
                        season_id,
                        url,
                        out,
                        force_overwrite,
                    )
                    .await;
            }
        }
    }
}

/// 根据季下子集文件推导本地侧载季目录与剧集根目录
fn infer_season_dirs(db: &Database, season_id: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let eq = ItemQuery {
        parent_id: Some(season_id.to_string()),
        item_types: vec!["Episode".to_string()],
        limit: 5,
        ..Default::default()
    };
    let Ok((eps, _)) = db.query_items("", &eq) else {
        return (None, None);
    };
    for ep in eps {
        if let Ok(files) = db.list_media_files_for_item(&ep.id) {
            if let Some(first) = files.first() {
                let vp = Path::new(&first.path);
                let season_dir = vp.parent().map(Path::to_path_buf);
                let series_dir = season_dir.as_deref().and_then(|sd| {
                    let name = sd.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    let lower = name.to_ascii_lowercase();
                    let looks_like_season = lower.starts_with("season")
                        || lower.starts_with("specials")
                        || lower.starts_with("sp")
                        || (lower.starts_with('s')
                            && lower.len() <= 4
                            && lower[1..].bytes().all(|b| b.is_ascii_digit()))
                        || (name.starts_with('第') && name.ends_with('季'));
                    if looks_like_season {
                        sd.parent().map(Path::to_path_buf)
                    } else {
                        Some(sd.to_path_buf())
                    }
                });
                return (series_dir, season_dir);
            }
        }
    }
    (None, None)
}

#[allow(clippy::too_many_arguments)]
async fn sync_series_seasons_metadata(
    db: &Database,
    paths: &AppPaths,
    series: &MediaItemRecord,
    lib_opt: Option<&crate::db::LibraryRecord>,
    settings: &crate::db::AppSettings,
    series_poster_url: Option<&str>,
    plex_client_used: Option<&PlexAgentClient>,
    public_client_used: Option<&PublicMetadataClient>,
    tmdb_opt: Option<&TmdbClient>,
    plex_fallback: Option<&PlexAgentClient>,
    force_overwrite_season_posters: bool,
    only_season_id: Option<&str>,
) {
    let explicit_group_id = series
        .item_prefs
        .get("tmdbEpisodeGroupId")
        .or_else(|| series.item_prefs.get("tmdb_episode_group_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let eff_ordering = {
        let from_item = series
            .item_prefs
            .get("showOrdering")
            .or_else(|| series.item_prefs.get("show_ordering"))
            .and_then(|v| v.as_str())
            .map(crate::core::dict::normalize_show_ordering)
            .unwrap_or_default();
        if !from_item.is_empty() {
            from_item
        } else if let Some(lib) = lib_opt {
            let fl = crate::core::dict::normalize_show_ordering(&lib.agent_prefs.show_ordering);
            if !fl.is_empty() {
                fl
            } else {
                crate::core::dict::normalize_show_ordering(&settings.plex_show_ordering)
            }
        } else {
            crate::core::dict::normalize_show_ordering(&settings.plex_show_ordering)
        }
    };
    let tmdb_eg_detail = if let Some(client) = tmdb_opt {
        if plex_client_used.is_none() && public_client_used.is_none() {
            if let Some(tid) = series
                .tmdb_id
                .as_deref()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            {
                let desired_gt = match eff_ordering.as_str() {
                    "tmdbAbsolute" | "tvdbAbsolute" => Some(2),
                    "tmdbDvd" | "tvdbDvd" => Some(3),
                    _ => None,
                };
                let gid_opt = if let Some(gid) = explicit_group_id {
                    Some(gid)
                } else if let Some(gt) = desired_gt {
                    client
                        .fetch_tv_episode_groups(tid)
                        .await
                        .ok()
                        .and_then(|list| list.into_iter().find(|g| g.group_type == gt))
                        .map(|g| g.id)
                } else {
                    None
                };
                if let Some(gid) = gid_opt {
                    client.fetch_tv_episode_group_detail(&gid).await.ok()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let eg_is_abs = tmdb_eg_detail
        .as_ref()
        .is_some_and(|d| d.group_type == 2)
        || matches!(eff_ordering.as_str(), "tmdbAbsolute" | "tvdbAbsolute");

    let use_season_titles = lib_opt
        .and_then(|l| l.agent_prefs.use_season_titles)
        .unwrap_or(false);
    let allow_local = lib_opt.map(|l| l.prefer_nfo).unwrap_or(true);
    let mut used_urls: HashSet<String> = HashSet::new();
    if let Some(sp) = series_poster_url.map(str::trim).filter(|s| !s.is_empty()) {
        used_urls.insert(sp.to_string());
    }

    let sq = ItemQuery {
        series_id: Some(series.id.clone()),
        item_types: vec!["Season".to_string()],
        sort_by: Some("IndexNumber".to_string()),
        limit: 100,
        ..Default::default()
    };
    let Ok((seasons, _)) = db.query_items("", &sq) else {
        return;
    };

    for mut s in seasons {
        let Some(sn) = s.season_number else { continue };
        let is_target = only_season_id.is_none_or(|tid| tid == s.id);

        // 兼容解除旧版 rematch_item_by_tmdb 误置的整条 metadata_locked（仅当无字段锁）
        if is_target && s.metadata_locked && s.locked_fields.is_empty() {
            s.metadata_locked = false;
        }
        let is_locked = |field: &str, rec: &MediaItemRecord| -> bool {
            rec.locked_fields
                .iter()
                .any(|f| f.eq_ignore_ascii_case(field))
        };

        let mut season_from_plex = false;
        let mut season_from_public = false;
        let sm_opt = if let Some(ref eg) = tmdb_eg_detail {
            eg.seasons
                .iter()
                .find(|x| x.season_number == sn)
                .cloned()
        } else if let Some(pa) = plex_client_used {
            if let Some((_, skey)) = series.plex_guid.as_deref().and_then(parse_plex_id) {
                match pa.fetch_tv_season(&skey, sn).await {
                    Ok(v) => {
                        season_from_plex = true;
                        Some(v)
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        } else if let Some(pub_client) = public_client_used {
            if let Some(tid) = series.tmdb_id.as_deref().filter(|t| t.starts_with("tvmaze:")) {
                match pub_client.fetch_tv_season(tid, sn).await {
                    Ok(v) => {
                        season_from_public = true;
                        Some(v)
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        } else if let Some(client) = tmdb_opt {
            if let Some(tid) = series
                .tmdb_id
                .as_deref()
                .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
            {
                client.fetch_tv_season(tid, sn).await.ok()
            } else {
                None
            }
        } else {
            None
        };

        let eff_plex = plex_client_used.or(plex_fallback);
        // 即使仅刷新指定单季，也为前置兄弟季预占其唯一封面 URL，避免单季刷新后与兄弟季撞图
        if !is_target {
            if let Some(ref sm) = sm_opt {
                for cand in sm.poster_candidates.iter().chain(sm.poster_path.iter()) {
                    let t = cand.trim();
                    if !t.is_empty()
                        && series_poster_url.is_none_or(|sp| sp.trim() != t)
                        && !used_urls.contains(t)
                    {
                        used_urls.insert(t.to_string());
                        break;
                    }
                }
            }
            continue;
        }

        if !s.metadata_locked && !is_locked("title", &s) {
            let default_title = crate::db::format_season_title(sn);
            let scraped_name = sm_opt
                .as_ref()
                .and_then(|sm| sm.name.as_deref())
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            if use_season_titles {
                s.title = scraped_name.unwrap_or(default_title);
            } else {
                let prev_title = s.title.clone();
                s.title = default_title;
                if let Some(name) = scraped_name {
                    if !crate::db::is_generic_season_title(&name) {
                        s.original_title = Some(name);
                    }
                } else if s
                    .original_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .is_none()
                    && !crate::db::is_generic_season_title(&prev_title)
                {
                    s.original_title = Some(prev_title);
                }
            }
            s.sort_title = crate::db::format_season_sort_title(sn);
        }

        if let Some(ref sm) = sm_opt {
            if !s.metadata_locked && !is_locked("overview", &s) && sm.overview.is_some() {
                s.overview = sm.overview.clone();
            }
            if sm.plex_guid.is_some() {
                s.plex_guid = sm.plex_guid.clone();
            }
        }

        if !s.metadata_locked && !is_locked("poster", &s) {
            let local_primary = if allow_local {
                let (series_dir_opt, season_dir_opt) = infer_season_dirs(db, &s.id);
                series_dir_opt.and_then(|sd_root| {
                    let s_dir_ref = season_dir_opt
                        .as_deref()
                        .filter(|p| *p != sd_root.as_path());
                    nfo::discover_season_images_with_dir(&sd_root, s_dir_ref, sn).primary
                })
            } else {
                None
            };
            if let Some(lp) = local_primary {
                s.image_paths.primary = Some(lp);
            } else if let Some(chosen) = pick_distinct_season_poster(
                sn,
                sm_opt.as_ref(),
                season_from_plex,
                season_from_public,
                series_poster_url,
                &mut used_urls,
                eff_plex,
                series.plex_guid.as_deref(),
                tmdb_opt,
                series.tmdb_id.as_deref(),
                public_client_used,
            )
            .await
            {
                apply_chosen_season_poster(
                    &chosen,
                    paths,
                    &s.id,
                    &mut s.image_paths,
                    force_overwrite_season_posters,
                    eff_plex,
                    tmdb_opt,
                    public_client_used,
                )
                .await;
            }
        }
        let _ = db.update_item_metadata_preserve_lock(&s);

        let Some(ref sm) = sm_opt else { continue };
        let eq = ItemQuery {
            series_id: Some(series.id.clone()),
            parent_id: Some(s.id.clone()),
            item_types: vec!["Episode".to_string()],
            limit: 500,
            ..Default::default()
        };
        if let Ok((eps, _)) = db.query_items("", &eq) {
            for mut ep in eps {
                let Some(en) = ep.episode_number else { continue };
                let found_tep = if eg_is_abs && en > 0 {
                    tmdb_eg_detail
                        .as_ref()
                        .and_then(|d| d.flat_episodes.get((en - 1) as usize))
                        .or_else(|| sm.episodes.iter().find(|e| e.episode_number == en))
                } else {
                    sm.episodes.iter().find(|e| e.episode_number == en).or_else(|| {
                        if en > 0 {
                            tmdb_eg_detail
                                .as_ref()
                                .and_then(|d| d.flat_episodes.get((en - 1) as usize))
                        } else {
                            None
                        }
                    })
                };
                let Some(tep) = found_tep else {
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
                    if let Some(pa) = plex_client_used {
                        pa.cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                            .await;
                    } else if let Some(pub_client) = public_client_used {
                        pub_client
                            .cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                            .await;
                    } else if let Some(client) = tmdb_opt {
                        client
                            .cache_still_image(&paths.images_dir, &ep.id, sp, &mut ep.image_paths)
                            .await;
                    }
                }
                let _ = db.update_item_metadata_preserve_lock(&ep);
            }
        }
    }
}

pub async fn rematch_item_by_tmdb(
    db: &Database,
    paths: &AppPaths,
    item_id: &str,
    tmdb_id: &str,
    lock_metadata: bool,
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

    let is_locked = |field: &str, rec: &MediaItemRecord| -> bool {
        rec.locked_fields
            .iter()
            .any(|f| f.eq_ignore_ascii_case(field))
    };
    let prev_imgs = item.image_paths.clone();
    let mut imgs = prev_imgs.clone();
    if lock_metadata || !is_locked("poster", &item) {
        imgs.primary = None;
    }
    if lock_metadata || !is_locked("backdrop", &item) {
        imgs.backdrop = None;
    }
    if lock_metadata || !is_locked("logo", &item) {
        imgs.logo = None;
    }

    let (mut tm, public_client_used, plex_client_used) = if let Some((_kind, pkey)) = plex_parsed.clone() {
        let pa = plex_client_opt.as_ref().ok_or_else(|| {
            "请先在「元数据代理」设置中填写 Plex 访问令牌 (X-Plex-Token) 或自定义提供端地址".to_string()
        })?;
        let auto_col = lib_opt
            .as_ref()
            .map(|l| l.auto_collections)
            .unwrap_or(settings.auto_collections_enabled);
        let mut fetched = if is_series {
            pa.fetch_tv_by_key_fresh(&pkey).await?
        } else {
            pa.fetch_movie_by_key_fresh(&pkey, auto_col).await?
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
            .ok_or_else(|| "请先在系统设置中配置 TMDB API Key".to_string())?;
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

    // 定期/整库刷新（lock_metadata == false）严格遵守用户字段级锁；手动修正匹配（lock_metadata == true）强制覆写并锁定
    let locked_fields_snapshot = item.locked_fields.clone();
    let should_apply = |field: &str| {
        lock_metadata
            || !locked_fields_snapshot
                .iter()
                .any(|f| f.eq_ignore_ascii_case(field))
    };

    if should_apply("title") && !tm.title.is_empty() {
        item.title = tm.title;
        item.sort_title = item.title.to_ascii_lowercase();
    }
    if should_apply("original_title") && (lock_metadata || tm.original_title.is_some()) {
        item.original_title = tm.original_title;
    }
    if should_apply("year") && (lock_metadata || tm.year.is_some()) {
        item.year = tm.year;
    }
    if should_apply("overview") && (lock_metadata || tm.overview.is_some()) {
        item.overview = tm.overview;
    }
    if should_apply("premiere_date") && (lock_metadata || tm.premiere_date.is_some()) {
        item.premiere_date = tm.premiere_date;
    }
    if should_apply("rating") && (lock_metadata || tm.rating.is_some()) {
        item.rating = tm.rating;
    }
    if should_apply("tagline") && (lock_metadata || tm.tagline.is_some()) {
        item.tagline = tm.tagline;
    }
    if should_apply("content_rating") && (lock_metadata || tm.content_rating.is_some()) {
        item.content_rating = tm.content_rating;
    }
    if lock_metadata || item.runtime_ticks.is_none() {
        if let Some(m) = tm.runtime_minutes {
            item.runtime_ticks = Some(m * TICKS_PER_MINUTE);
        }
    }
    if tm.plex_guid.is_some() {
        item.plex_guid = tm.plex_guid.clone();
    }
    if !tm.tmdb_id.starts_with("imdb:") {
        item.tmdb_id = Some(tm.tmdb_id.clone());
    }
    if lock_metadata || tm.imdb_id.is_some() {
        item.imdb_id = tm.imdb_id;
    }
    if should_apply("genres") && (lock_metadata || !tm.genres.is_empty()) {
        item.genres = tm.genres;
    }
    if should_apply("studios") && (lock_metadata || !tm.studios.is_empty()) {
        item.studios = tm.studios;
    }
    if should_apply("people") && (lock_metadata || !tm.people.is_empty()) {
        item.people = tm.people;
    }
    if !should_apply("poster") || imgs.primary.is_none() {
        imgs.primary = prev_imgs.primary;
    }
    if !should_apply("backdrop") || imgs.backdrop.is_none() {
        imgs.backdrop = prev_imgs.backdrop;
    }
    if !should_apply("logo") || imgs.logo.is_none() {
        imgs.logo = prev_imgs.logo;
    }
    item.image_paths = imgs;
    if lock_metadata {
        item.metadata_locked = true;
        db.force_update_metadata(&item)?;
    } else {
        db.update_item_metadata_preserve_lock(&item)?;
    }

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

    // 若重新绑定剧集，同步刷新已入库各季和分集元数据（规范化季名 + 跨季去重特色封面 + 不误锁季/集）
    if is_series {
        sync_series_seasons_metadata(
            db,
            paths,
            &item,
            lib_opt.as_ref(),
            &settings,
            tm.poster_path.as_deref(),
            plex_client_used.as_ref(),
            public_client_used.as_ref(),
            tmdb_opt.as_ref(),
            None,
            true,
            None,
        )
        .await;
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
    let settings_pre = db.get_settings().unwrap_or_default();
    let agent_mode_pre = lib
        .as_ref()
        .map(crate::core::plex_agent::normalized_library_agent)
        .unwrap_or("")
        .to_ascii_lowercase();
    let allow_local = agent_mode_pre != crate::core::dict::AGENT_NONE
        && lib.as_ref().map(|l| l.prefer_nfo).unwrap_or(true)
        && settings_pre.prefer_local_assets;

    // 1) 从本地 NFO 与本地图片补充/刷新未锁定字段（兼容 Series 通过子分集推导剧集根目录读取 tvshow.nfo）
    if allow_local {
        if item.item_type == "Series" && files.is_empty() {
            let child_eps = db
                .query_items(
                    "",
                    &ItemQuery {
                        series_id: Some(item.id.clone()),
                        item_types: vec!["Episode".to_string()],
                        limit: 1,
                        ..Default::default()
                    },
                )
                .map(|(v, _)| v)
                .unwrap_or_default();
            if let Some(ep) = child_eps.first() {
                if let Ok(ep_files) = db.list_media_files_for_item(&ep.id) {
                    if let Some(ep_file) = ep_files.first() {
                        let vp = Path::new(&ep_file.path);
                        let series_dir_opt = lib.as_ref().and_then(|l| {
                            l.paths
                                .iter()
                                .find_map(|r| parser::infer_series_dir(Path::new(r), vp))
                        });
                        if let Some(series_dir) = series_dir_opt {
                            if let Some(n) = nfo::find_tvshow_nfo(&series_dir)
                                .and_then(|p| nfo::parse_nfo_file(&p))
                            {
                                let dir_name = series_dir
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("");
                                if !is_locked("title", &item) {
                                    if let Some(v) = n.title {
                                        if !nfo::is_filename_like_title(&v, dir_name) {
                                            item.title = v;
                                            item.sort_title = item.title.to_ascii_lowercase();
                                        }
                                    }
                                }
                                if !is_locked("original_title", &item) && n.original_title.is_some()
                                {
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
                                if item.tmdb_id.is_none() {
                                    item.tmdb_id = n.tmdb_id;
                                }
                                if item.imdb_id.is_none() {
                                    item.imdb_id = n.imdb_id;
                                }
                            }
                            let local_imgs = nfo::discover_series_images(&series_dir);
                            if !is_locked("poster", &item) && local_imgs.primary.is_some() {
                                item.image_paths.primary = local_imgs.primary;
                            }
                            if !is_locked("backdrop", &item) && local_imgs.backdrop.is_some() {
                                item.image_paths.backdrop = local_imgs.backdrop;
                            }
                            if !is_locked("logo", &item) && local_imgs.logo.is_some() {
                                item.image_paths.logo = local_imgs.logo;
                            }
                        }
                    }
                }
            }
        } else if let Some(first_file) = files.first() {
            let vp = Path::new(&first_file.path);
            let nfo_opt = if item.item_type == "Episode" {
                nfo::find_episode_nfo(vp).and_then(|p| nfo::parse_nfo_file(&p))
            } else {
                nfo::find_movie_nfo(vp).and_then(|p| nfo::parse_nfo_file(&p))
            };
            if let Some(n) = nfo_opt {
                let raw_stem = vp.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if !is_locked("title", &item) {
                    if let Some(v) = n.title {
                        if !nfo::is_filename_like_title(&v, raw_stem) {
                            item.title = v;
                        }
                    }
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

    // 单季显式刷新：委托父剧集上下文同步更新本季（规范季名 + 跨季去重特色封面 + 保留字段锁）
    if item.item_type == "Season" {
        let series_opt = item
            .series_id
            .as_deref()
            .or(item.parent_id.as_deref())
            .and_then(|sid| db.get_media_item(sid).ok().flatten());
        if let Some(series) = series_opt {
            let settings = db.get_settings().unwrap_or_default();
            let machine_id = db.get_or_create_machine_id();
            let plex_opt = PlexAgentClient::from_settings(
                &settings,
                lib.as_ref(),
                Some(&series.item_prefs),
                &machine_id,
            );
            let tmdb_opt = TmdbClient::from_settings(&settings);
            let pub_opt = if settings.enable_public_fallback {
                Some(PublicMetadataClient::from_settings(&settings))
            } else {
                None
            };
            let plex_used = plex_opt
                .as_ref()
                .filter(|_| series.plex_guid.as_deref().and_then(parse_plex_id).is_some());
            let pub_used = pub_opt
                .as_ref()
                .filter(|_| {
                    plex_used.is_none()
                        && series
                            .tmdb_id
                            .as_deref()
                            .is_some_and(|t| t.starts_with("tvmaze:"))
                });
            sync_series_seasons_metadata(
                db,
                paths,
                &series,
                lib.as_ref(),
                &settings,
                None,
                plex_used,
                pub_used,
                tmdb_opt.as_ref(),
                plex_opt.as_ref(),
                true,
                Some(&item.id),
            )
            .await;
            return db
                .get_media_item(&item.id)?
                .ok_or_else(|| "刷新后季条目丢失".to_string());
        }
    }

    let mut refreshed_series_poster_url: Option<String> = None;
    let mut refreshed_used_plex = false;
    let mut refreshed_used_public = false;

    // 2) 若已有 Plex GUID / TMDB / 公开源 ID、IMDb ID 或标题仍是文件名样式，尝试在线拉取最新元数据与演职员头像（只覆盖未锁字段）
    if (item.plex_guid.is_some()
        || item.tmdb_id.is_some()
        || item.imdb_id.is_some()
        || nfo::looks_like_raw_filename_title(&item.title))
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

        let mut meta_res = if let (Some(ref pa), Some(ref pg)) = (&plex_opt, &raw_pguid) {
            if let Some((_, pkey)) = parse_plex_id(pg) {
                used_plex = true;
                let auto_col = lib
                    .as_ref()
                    .map(|l| l.auto_collections)
                    .unwrap_or(settings.auto_collections_enabled);
                if is_series {
                    pa.fetch_tv_by_key_fresh(&pkey).await.ok()
                } else {
                    pa.fetch_movie_by_key_fresh(&pkey, auto_col).await.ok()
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

        // 若未命中外部 ID（或老条目尚未绑定 ID），按清洗后的片名+年份兜底在线检索
        if meta_res.is_none() {
            let (clean_q, parsed_year) = parser::clean_video_name(&item.title);
            let search_title = if clean_q.trim().is_empty() {
                item.title.clone()
            } else {
                clean_q
            };
            let search_year = item.year.or(parsed_year);
            if let Some(ref pa) = plex_opt {
                if !pa.is_in_cooldown() {
                    let auto_col = lib
                        .as_ref()
                        .map(|l| l.auto_collections)
                        .unwrap_or(settings.auto_collections_enabled);
                    let guid_hint = raw_imdb.as_deref().map(|i| format!("imdb://{i}"));
                    let fname = files
                        .first()
                        .and_then(|f| Path::new(&f.path).file_name())
                        .and_then(|s| s.to_str());
                    let found = if is_series {
                        pa.search_and_fetch_tv(&search_title, search_year, guid_hint.as_deref(), fname)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        pa.search_and_fetch_movie(
                            &search_title,
                            search_year,
                            guid_hint.as_deref(),
                            fname,
                            None,
                            auto_col,
                        )
                        .await
                        .ok()
                        .flatten()
                    };
                    if found.is_some() {
                        used_plex = true;
                        meta_res = found;
                    }
                }
            }
            if meta_res.is_none() {
                if let Some(ref c) = tmdb_opt {
                    meta_res = if is_series {
                        c.search_and_fetch_tv(&search_title, search_year)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        c.search_and_fetch_movie(&search_title, search_year)
                            .await
                            .ok()
                            .flatten()
                    };
                }
            }
            if meta_res.is_none() {
                if let Some(ref pc) = pub_client_opt {
                    let found = if is_series {
                        pc.search_and_fetch_tv(&search_title, search_year)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        pc.search_and_fetch_movie(&search_title, search_year)
                            .await
                            .ok()
                            .flatten()
                    };
                    if found.is_some() {
                        used_public = true;
                        meta_res = found;
                    }
                }
            }
        }

        if let Some(mut m) = meta_res {
            refreshed_series_poster_url = m.poster_path.clone();
            refreshed_used_plex = used_plex;
            refreshed_used_public = used_public;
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
            if item.runtime_ticks.is_none() {
                if let Some(rm) = m.runtime_minutes {
                    item.runtime_ticks = Some(rm * TICKS_PER_MINUTE);
                }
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
            // 清空未锁定槽位以允许强制重下更新坏图/旧图，下载失败时仍保留原图
            let mut fetched_imgs = item.image_paths.clone();
            if !is_locked("poster", &item) {
                fetched_imgs.primary = None;
            }
            if !is_locked("backdrop", &item) {
                fetched_imgs.backdrop = None;
            }
            if !is_locked("logo", &item) {
                fetched_imgs.logo = None;
            }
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
            if !is_locked("logo", &item) && fetched_imgs.logo.is_some() {
                item.image_paths.logo = fetched_imgs.logo;
            }
        }
    }

    // 3) 若条目是单文件影片/单集，同时刷新外挂字幕
    for f in &files {
        let _ = rescan_subtitles_for_file(db, &f.id);
    }

    // 写回 DB（单次写库，保留原有 metadata_locked/locked_fields）
    item.sort_title = item.title.to_ascii_lowercase();
    db.update_item_metadata_preserve_lock(&item)?;
    let updated_item = db
        .get_media_item(&item.id)?
        .ok_or_else(|| "刷新后条目丢失".to_string())?;

    // 剧集刷新完成后，级联同步各季规范化命名与跨季去重特色封面（尊重季级字段锁）
    if updated_item.item_type == "Series" {
        let settings = db.get_settings().unwrap_or_default();
        let machine_id = db.get_or_create_machine_id();
        let plex_opt = PlexAgentClient::from_settings(
            &settings,
            lib.as_ref(),
            Some(&updated_item.item_prefs),
            &machine_id,
        );
        let tmdb_opt = TmdbClient::from_settings(&settings);
        let pub_opt = if settings.enable_public_fallback {
            Some(PublicMetadataClient::from_settings(&settings))
        } else {
            None
        };
        let plex_used = plex_opt.as_ref().filter(|_| {
            refreshed_used_plex
                || updated_item
                    .plex_guid
                    .as_deref()
                    .and_then(parse_plex_id)
                    .is_some()
        });
        let pub_used = pub_opt.as_ref().filter(|_| {
            refreshed_used_public
                || (plex_used.is_none()
                    && updated_item
                        .tmdb_id
                        .as_deref()
                        .is_some_and(|t| t.starts_with("tvmaze:")))
        });
        sync_series_seasons_metadata(
            db,
            paths,
            &updated_item,
            lib.as_ref(),
            &settings,
            refreshed_series_poster_url.as_deref(),
            plex_used,
            pub_used,
            tmdb_opt.as_ref(),
            plex_opt.as_ref(),
            true,
            None,
        )
        .await;
    }

    Ok(updated_item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ImagePaths;

    fn make_item(id: &str, item_type: &str, updated_at: &str, premiere_date: Option<&str>) -> MediaItemRecord {
        MediaItemRecord {
            id: id.to_string(),
            library_id: "lib1".to_string(),
            parent_id: None,
            series_id: None,
            item_type: item_type.to_string(),
            title: id.to_string(),
            original_title: None,
            sort_title: id.to_string(),
            year: Some(2024),
            overview: None,
            premiere_date: premiere_date.map(str::to_string),
            runtime_ticks: None,
            rating: None,
            season_number: None,
            episode_number: None,
            tmdb_id: Some("123".to_string()),
            imdb_id: None,
            plex_guid: None,
            metadata_locked: false,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: updated_at.to_string(),
            updated_at: updated_at.to_string(),
        }
    }

    #[test]
    fn butler_periodic_refresh_respects_staleness_order_and_100_cap() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-24T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut items = Vec::new();
        // 130 stale movies (oldest first by index)
        for i in 0..130 {
            let days_ago = 200 - i;
            let ts = (now - chrono::Duration::days(days_ago)).to_rfc3339();
            items.push(make_item(&format!("m_{i:03}"), "Movie", &ts, Some("2020-01-01")));
        }
        // 10 fresh movies (updated 5 days ago, old release)
        for i in 0..10 {
            let ts = (now - chrono::Duration::days(5)).to_rfc3339();
            items.push(make_item(&format!("mf_{i}"), "Movie", &ts, Some("2020-01-01")));
        }
        // 1 recently released movie stale by 10 days (should be included & older than 30d? wait: newest of oldest 100)
        // Make it 250 days stale? No, test it directly with a smaller slice and verify inclusion!
        let mut recent_slice = vec![
            make_item(
                "recent_stale",
                "Movie",
                &(now - chrono::Duration::days(10)).to_rfc3339(),
                Some("2026-11-20"),
            ),
            make_item(
                "recent_fresh",
                "Movie",
                &(now - chrono::Duration::days(3)).to_rfc3339(),
                Some("2026-11-20"),
            ),
        ];
        let picked_recent = select_butler_refresh_targets(std::mem::take(&mut recent_slice), now, 100, 100);
        assert_eq!(picked_recent.len(), 1);
        assert_eq!(picked_recent[0].id, "recent_stale");

        // 120 stale shows
        for i in 0..120 {
            let days_ago = 180 - i;
            let ts = (now - chrono::Duration::days(days_ago)).to_rfc3339();
            items.push(make_item(&format!("s_{i:03}"), "Series", &ts, Some("2020-01-01")));
        }

        let picked = select_butler_refresh_targets(items, now, 100, 100);
        let picked_movies: Vec<_> = picked.iter().filter(|i| i.item_type == "Movie").collect();
        let picked_shows: Vec<_> = picked.iter().filter(|i| i.item_type == "Series").collect();
        assert_eq!(picked_movies.len(), 100);
        assert_eq!(picked_shows.len(), 100);
        assert_eq!(picked_movies[0].id, "m_000");
        assert_eq!(picked_movies[99].id, "m_099");
        assert_eq!(picked_shows[0].id, "s_000");
        assert_eq!(picked_shows[99].id, "s_099");
        assert!(picked_movies.iter().all(|i| !i.id.starts_with("mf_")));
    }
}
