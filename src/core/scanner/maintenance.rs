use std::path::Path;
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
use crate::core::tmdb::TmdbClient;
use crate::core::{nfo, parser};
use crate::db::{now_iso, stable_id, Database, ExternalSubtitleRecord, ItemQuery, MediaItemRecord};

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
    if lock_metadata {
        item.metadata_locked = true;
    }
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

    // 若重新绑定剧集，同步刷新已入库各季和分集元数据（支持 TMDB Episode Groups / 绝对集号）
    if is_series {
        let explicit_group_id = item
            .item_prefs
            .get("tmdbEpisodeGroupId")
            .or_else(|| item.item_prefs.get("tmdb_episode_group_id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let eff_ordering = {
            let from_item = item
                .item_prefs
                .get("showOrdering")
                .or_else(|| item.item_prefs.get("show_ordering"))
                .and_then(|v| v.as_str())
                .map(crate::core::dict::normalize_show_ordering)
                .unwrap_or_default();
            if !from_item.is_empty() {
                from_item
            } else if let Some(ref lib) = lib_opt {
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
        let tmdb_eg_detail = if let Some(ref client) = tmdb_opt {
            if plex_client_used.is_none() && public_client_used.is_none() {
                let desired_gt = match eff_ordering.as_str() {
                    "tmdbAbsolute" | "tvdbAbsolute" => Some(2),
                    "tmdbDvd" | "tvdbDvd" => Some(3),
                    _ => None,
                };
                let gid_opt = if let Some(gid) = explicit_group_id {
                    Some(gid)
                } else if let Some(gt) = desired_gt {
                    client
                        .fetch_tv_episode_groups(&tm.tmdb_id)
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
        };
        let eg_is_abs = tmdb_eg_detail
            .as_ref()
            .is_some_and(|d| d.group_type == 2)
            || matches!(eff_ordering.as_str(), "tmdbAbsolute" | "tvdbAbsolute");

        let sq = ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Season".to_string()],
            limit: 100,
            ..Default::default()
        };
        if let Ok((seasons, _)) = db.query_items("", &sq) {
            for mut s in seasons {
                let Some(sn) = s.season_number else { continue };
                let sm = if let Some(ref eg) = tmdb_eg_detail {
                    eg.seasons
                        .iter()
                        .find(|x| x.season_number == sn)
                        .cloned()
                        .unwrap_or(crate::core::tmdb::TmdbSeasonMetadata {
                            season_number: sn,
                            name: None,
                            overview: None,
                            poster_path: None,
                            episodes: vec![],
                        })
                } else if let Some(ref pa) = plex_client_used {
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
                let use_season_titles = lib_opt
                    .as_ref()
                    .and_then(|l| l.agent_prefs.use_season_titles)
                    .unwrap_or(false);
                let default_title = crate::db::format_season_title(sn);
                let scraped_name = sm
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string);
                if use_season_titles {
                    s.title = scraped_name.unwrap_or(default_title);
                } else {
                    s.title = default_title;
                    if let Some(name) = scraped_name {
                        if !crate::db::is_generic_season_title(&name) {
                            s.original_title = Some(name);
                        }
                    }
                }
                s.sort_title = crate::db::format_season_sort_title(sn);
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
