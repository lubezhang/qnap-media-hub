use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::config::AppPaths;
use crate::core::plex_agent::{parse_plex_id, PlexAgentClient};
use crate::core::plexmatch::PlexMatchHints;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::PublicMetadataClient;
use crate::core::tmdb::{TmdbClient, TmdbEpisodeMetadata, TmdbSeasonMetadata};
use crate::core::{nfo, parser};
use crate::db::{now_iso, stable_id, Database, LibraryRecord, MediaFileRecord, MediaItemRecord};

use super::{build_streams_with_optional_probe, file_stat, TICKS_PER_MINUTE, TICKS_PER_MS};

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_episode(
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
    seen_series: &mut HashMap<String, (String, Option<String>, Option<String>)>,
    season_cache: &mut HashMap<(String, i32), Option<TmdbSeasonMetadata>>,
    season_poster_used: &mut HashMap<String, HashSet<String>>,
    force_rescrape: bool,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    let existing_file = db.get_media_file_by_path(&path_str)?;
    if !force_rescrape {
        if let Some(ref existing) = existing_file {
            if existing.fingerprint == fingerprint {
                db.touch_media_file_seen(&path_str, &seen_at)?;
                return Ok(true);
            }
        }
    }
    let prev_item_id = existing_file.map(|e| e.item_id);

    let parsed = parser::parse_episode_path(library_root, video_path);
    let inferred_series_dir = parser::infer_series_dir(library_root, video_path);
    let has_dedicated_series_dir = inferred_series_dir.is_some();
    let series_dir = inferred_series_dir
        .unwrap_or_else(|| video_path.parent().unwrap_or(library_root).to_path_buf());
    let season_dir_opt = video_path
        .parent()
        .filter(|p| *p != series_dir.as_path());

    let pm_hints = if let Some(sd) = season_dir_opt {
        PlexMatchHints::load_merged(&[&series_dir, sd])
    } else {
        PlexMatchHints::load_merged(&[&series_dir])
    };

    let series_dir_key = series_dir.to_string_lossy().to_string();
    let now = now_iso();

    // 确保 Series 主条目存在并解析跨目录统一的规范 series_id（供分季/分集在线刮削与聚合使用）
    let (series_id, series_tmdb_id, series_plex_guid): (String, Option<String>, Option<String>) =
        if let Some(cached) = has_dedicated_series_dir
            .then(|| seen_series.get(&series_dir_key))
            .flatten()
        {
            cached.clone()
        } else {
        // 先按物理剧集目录锚定库内已有 Series（避免增量自愈只重扫部分季时误建第二条 Series）；
        // 平铺在根目录下的文件不按目录锚定，避免不同剧集被错误归并。
        let anchored_series: Option<MediaItemRecord> = if has_dedicated_series_dir {
            db.find_series_for_dir(&lib.id, &series_dir_key)?
        } else {
            None
        }
        .or_else(|| {
            let old_ep_id = prev_item_id.as_deref()?;
            let old_ep = db.get_media_item(old_ep_id).ok().flatten()?;
            let old_sid = old_ep.series_id.as_deref()?;
            db.get_media_item(old_sid).ok().flatten().filter(|s| {
                s.item_type == "Series"
                    && s.trashed_at.is_none()
                    && !s
                        .item_prefs
                        .get("split_apart")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
            })
        });

        let fast_reuse_anchor = anchored_series.as_ref().is_some_and(|ex| {
            let has_id = ex
                .plex_guid
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || ex.tmdb_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                || ex.imdb_id.as_deref().is_some_and(|s| !s.trim().is_empty());
            let has_core_meta = ex
                .overview
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                && ex.image_paths.primary.is_some()
                && !nfo::looks_like_raw_filename_title(&ex.title);
            ex.metadata_locked || (has_id && has_core_meta)
        });

        if fast_reuse_anchor {
            let ex = anchored_series.unwrap();
            seen_series.insert(
                series_dir_key,
                (ex.id.clone(), ex.tmdb_id.clone(), ex.plex_guid.clone()),
            );
            (ex.id, ex.tmdb_id, ex.plex_guid)
        } else {
        let show_nfo = if allow_local_assets {
            nfo::find_tvshow_nfo(&series_dir).and_then(|p| nfo::parse_nfo_file(&p))
        } else {
            None
        };
        let show_dir_name = series_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let clean_show_nfo_title = show_nfo
            .as_ref()
            .and_then(|n| n.title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty() && !nfo::is_filename_like_title(t, show_dir_name))
            .map(str::to_string);
        let show_nfo_is_stub = show_nfo
            .as_ref()
            .map(|n| n.overview.is_none() && n.people.is_empty() && n.genres.is_empty())
            .unwrap_or(false);
        let has_authoritative_show_nfo_title = clean_show_nfo_title
            .as_deref()
            .map(|t| !(show_nfo_is_stub && t.eq_ignore_ascii_case(parsed.series_title.trim())))
            .unwrap_or(false);
        let mut s_images = if allow_local_assets {
            nfo::discover_series_images(&series_dir)
        } else {
            crate::db::ImagePaths::default()
        };
        let mut s_title = pm_hints
            .title
            .clone()
            .or_else(|| clean_show_nfo_title.clone())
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
        if let Some(ref ex) = anchored_series {
            if s_tmdb.is_none() {
                s_tmdb = ex.tmdb_id.clone();
            }
            if s_imdb.is_none() {
                s_imdb = ex.imdb_id.clone();
            }
            if s_plex_guid.is_none() {
                s_plex_guid = ex.plex_guid.clone();
            }
            if s_year.is_none() {
                s_year = ex.year;
            }
            if s_overview.is_none() {
                s_overview = ex.overview.clone();
            }
            if s_images.primary.is_none() {
                s_images.primary = ex.image_paths.primary.clone();
            }
            if s_images.backdrop.is_none() {
                s_images.backdrop = ex.image_paths.backdrop.clone();
            }
            if s_images.logo.is_none() {
                s_images.logo = ex.image_paths.logo.clone();
            }
            if s_images.thumb.is_none() {
                s_images.thumb = ex.image_paths.thumb.clone();
            }
        }
        let mut s_online_filled = false;
        let mut pending_art_source: Option<&'static str> = None;
        let mut pending_poster: Option<String> = None;
        let mut pending_backdrop: Option<String> = None;
        let mut pending_logo: Option<String> = None;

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
                        && !has_authoritative_show_nfo_title
                        && !tm.title.trim().is_empty()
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
                    pending_art_source = Some("plex");
                    pending_poster = tm.poster_path;
                    pending_backdrop = tm.backdrop_path;
                    pending_logo = tm.logo_path;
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
                        && !has_authoritative_show_nfo_title
                        && !tm.title.trim().is_empty()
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
                    pending_art_source = Some("tmdb");
                    pending_poster = tm.poster_path;
                    pending_backdrop = tm.backdrop_path;
                    pending_logo = None;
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
                        && !has_authoritative_show_nfo_title
                        && !tm.title.trim().is_empty()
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
                    pending_art_source = Some("public");
                    pending_poster = tm.poster_path;
                    pending_backdrop = tm.backdrop_path;
                    pending_logo = None;
                }
            }
        }
        }

        // 若已通过目录/旧分集锚定到未锁定的 stub Series，强制沿用其 id，绝不分裂新 Series；
        // 否则按外部 ID 或规范片名匹配同库已有剧集。
        let series_id = if let Some(ref ex) = anchored_series {
            ex.id.clone()
        } else {
            let matched_series = db.find_matching_media_item(
                &lib.id,
                "Series",
                s_plex_guid.as_deref(),
                s_tmdb.as_deref(),
                s_imdb.as_deref(),
                &s_title,
                s_year,
            )?;
            if let Some(existing_id) = matched_series {
                existing_id
            } else {
                let norm_title = crate::db::normalize_dedup_title(&s_title);
                let s_key = if let Some(pg) = s_plex_guid.as_deref().filter(|s| !s.trim().is_empty()) {
                    format!("series:{}:plex:{}", lib.id, pg.trim().to_ascii_lowercase())
                } else if let Some(tid) = s_tmdb.as_deref().filter(|s| !s.trim().is_empty()) {
                    format!("series:{}:tmdb:{}", lib.id, tid.trim().to_ascii_lowercase())
                } else if let Some(iid) = s_imdb.as_deref().filter(|s| !s.trim().is_empty()) {
                    format!("series:{}:imdb:{}", lib.id, iid.trim().to_ascii_lowercase())
                } else if let Some(y) = s_year.filter(|_| !norm_title.is_empty()) {
                    format!("series:{}:title:{}:{}", lib.id, norm_title, y)
                } else {
                    format!("series:{}:{}", lib.id, series_dir_key)
                };
                stable_id(&s_key)
            }
        };

        let existing_series_opt = db.get_media_item(&series_id).ok().flatten();
        if let Some(ref ex) = existing_series_opt {
            if s_tmdb.is_none() || ex.metadata_locked {
                if let Some(ref tid) = ex.tmdb_id {
                    s_tmdb = Some(tid.clone());
                }
            }
            if s_plex_guid.is_none() || ex.metadata_locked {
                if let Some(ref pg) = ex.plex_guid {
                    s_plex_guid = Some(pg.clone());
                }
            }
        }
        let need_primary = s_images.primary.is_none()
            && existing_series_opt
                .as_ref()
                .and_then(|it| it.image_paths.primary.as_ref())
                .is_none();
        let need_backdrop = s_images.backdrop.is_none()
            && existing_series_opt
                .as_ref()
                .and_then(|it| it.image_paths.backdrop.as_ref())
                .is_none();
        let need_logo = s_images.logo.is_none()
            && existing_series_opt
                .as_ref()
                .and_then(|it| it.image_paths.logo.as_ref())
                .is_none();
        if need_primary || need_backdrop || need_logo {
            if need_primary {
                if let Some(ref pp) = pending_poster {
                    let t = pp.trim();
                    if !t.is_empty() {
                        season_poster_used
                            .entry(series_id.clone())
                            .or_default()
                            .insert(t.to_string());
                    }
                }
            }
            let p_arg = if need_primary {
                pending_poster.as_deref()
            } else {
                None
            };
            let b_arg = if need_backdrop {
                pending_backdrop.as_deref()
            } else {
                None
            };
            let l_arg = if need_logo {
                pending_logo.as_deref()
            } else {
                None
            };
            match pending_art_source {
                Some("plex") => {
                    if let Some(pa) = plex_agent {
                        pa.cache_images(
                            &paths.images_dir,
                            &series_id,
                            p_arg,
                            b_arg,
                            l_arg,
                            &mut s_images,
                        )
                        .await;
                    }
                }
                Some("tmdb") => {
                    if let Some(client) = tmdb {
                        client
                            .cache_images(
                                &paths.images_dir,
                                &series_id,
                                p_arg,
                                b_arg,
                                &mut s_images,
                            )
                            .await;
                    }
                }
                Some("public") => {
                    if let Some(pub_client) = public_meta {
                        pub_client
                            .cache_images(
                                &paths.images_dir,
                                &series_id,
                                p_arg,
                                b_arg,
                                &mut s_images,
                            )
                            .await;
                    }
                }
                _ => {}
            }
        }

        let existing_series_prefs = existing_series_opt
            .map(|it| it.item_prefs)
            .filter(|v| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}));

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
            item_prefs: existing_series_prefs,
            date_added: now.clone(),
            updated_at: now.clone(),
        })?;
        super::sync_item_local_extras(db, &lib.id, &series_id, &series_dir, None, true);

        seen_series.insert(
            series_dir_key,
            (series_id.clone(), s_tmdb.clone(), s_plex_guid.clone()),
        );
        (series_id, s_tmdb, s_plex_guid)
        }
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

    // 读取剧集级排序/分组偏好（tmdbEpisodeGroupId 与 showOrdering）
    let series_prefs = db
        .get_media_item(&series_id)
        .ok()
        .flatten()
        .map(|s| s.item_prefs)
        .unwrap_or_else(|| serde_json::json!({}));
    let explicit_group_id = series_prefs
        .get("tmdbEpisodeGroupId")
        .or_else(|| series_prefs.get("tmdb_episode_group_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_ordering = {
        let from_item = series_prefs
            .get("showOrdering")
            .or_else(|| series_prefs.get("show_ordering"))
            .and_then(|v| v.as_str())
            .map(crate::core::dict::normalize_show_ordering)
            .unwrap_or_default();
        if !from_item.is_empty() {
            from_item
        } else {
            let from_lib = crate::core::dict::normalize_show_ordering(&lib.agent_prefs.show_ordering);
            if !from_lib.is_empty() {
                from_lib
            } else {
                db.get_settings()
                    .map(|s| crate::core::dict::normalize_show_ordering(&s.plex_show_ordering))
                    .unwrap_or_default()
            }
        }
    };

    // 按需在线拉取整季数据（TMDB Episode Group → Plex 默认刮削服务 → TMDB 播出季 → TVMaze 零 Key 源）
    let mut tmdb_season_meta: Option<TmdbSeasonMetadata> = None;
    let mut season_from_plex = false;
    let mut group_matched_ep: Option<TmdbEpisodeMetadata> = None;

    if let (Some(client), Some(tid)) = (tmdb, series_tmdb_id.as_deref()) {
        let desired_group_type = match effective_ordering.as_str() {
            "tmdbAbsolute" | "tvdbAbsolute" => Some(2),
            "tmdbDvd" | "tvdbDvd" => Some(3),
            _ => None,
        };
        let resolved_gid: Option<String> = if let Some(gid) = explicit_group_id.clone() {
            Some(gid)
        } else if let Some(gt) = desired_group_type {
            let lookup_key = (format!("eglist:{tid}"), gt);
            if !season_cache.contains_key(&lookup_key) {
                let picked = client
                    .fetch_tv_episode_groups(tid)
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|g| g.group_type == gt))
                    .map(|g| g.id);
                let marker = picked.map(|gid| TmdbSeasonMetadata {
                    season_number: gt,
                    name: Some(gid),
                    overview: None,
                    poster_path: None,
                    plex_guid: None,
                    poster_candidates: vec![],
                    episodes: vec![],
                });
                season_cache.insert(lookup_key.clone(), marker);
            }
            season_cache
                .get(&lookup_key)
                .and_then(|o| o.as_ref())
                .and_then(|m| m.name.clone())
        } else {
            None
        };

        if let Some(gid) = resolved_gid {
            let flat_key = (format!("egflat:{gid}"), 0);
            if !season_cache.contains_key(&flat_key) {
                if let Ok(detail) = client.fetch_tv_episode_group_detail(&gid).await {
                    for sm in detail.seasons {
                        let snum = sm.season_number;
                        season_cache.insert((format!("eg:{gid}"), snum), Some(sm));
                    }
                    season_cache.insert(
                        flat_key.clone(),
                        Some(TmdbSeasonMetadata {
                            season_number: detail.group_type,
                            name: Some(detail.name),
                            overview: None,
                            poster_path: None,
                            plex_guid: None,
                            poster_candidates: vec![],
                            episodes: detail.flat_episodes,
                        }),
                    );
                } else {
                    season_cache.insert(flat_key.clone(), None);
                }
            }
            let group_key = (format!("eg:{gid}"), season_num);
            if let Some(Some(sm)) = season_cache.get(&group_key) {
                tmdb_season_meta = Some(sm.clone());
            }
            // 绝对集号分组（type=2）或 S01 超出季范围时按扁平序号 1-based 匹配
            if let Some(Some(flat)) = season_cache.get(&flat_key) {
                let is_abs = flat.season_number == 2 || desired_group_type == Some(2);
                if (is_abs || tmdb_season_meta.is_none()) && ep_num > 0 {
                    if let Some(ep) = flat.episodes.get((ep_num - 1) as usize) {
                        group_matched_ep = Some(ep.clone());
                    }
                }
            }
        }
    }

    if tmdb_season_meta.is_none() && group_matched_ep.is_none() {
    let is_dated_show = parsed.air_date.is_some() && season_num >= 1900;
    let air_date_target = parsed.air_date.as_deref();
    if let (Some(pa), Some(pguid)) = (plex_agent, series_plex_guid.as_deref()) {
        if let Some((_, skey)) = parse_plex_id(pguid) {
            if is_dated_show {
                // 日期剧跨季查找匹配 air_date 的季（不再硬编码只查 Season 1）
                let mut chosen_key: Option<(String, i32)> = None;
                let mut consecutive_misses = 0u8;
                for try_sn in 1..=20 {
                    let key = (format!("plex:{skey}"), try_sn);
                    if !season_cache.contains_key(&key) {
                        let fetched = pa.fetch_tv_season(&skey, try_sn).await.ok();
                        season_cache.insert(key.clone(), fetched);
                    }
                    if let Some(Some(sm)) = season_cache.get(&key) {
                        consecutive_misses = 0;
                        if chosen_key.is_none() {
                            chosen_key = Some(key.clone());
                        }
                        if sm
                            .episodes
                            .iter()
                            .any(|e| e.air_date.as_deref() == air_date_target)
                        {
                            chosen_key = Some(key);
                            break;
                        }
                    } else {
                        consecutive_misses += 1;
                        if consecutive_misses >= 2 {
                            break;
                        }
                    }
                }
                if let Some(ck) = chosen_key {
                    tmdb_season_meta = season_cache.get(&ck).and_then(|o| o.clone());
                    if tmdb_season_meta.is_some() {
                        season_from_plex = true;
                    }
                }
            } else {
                let key = (format!("plex:{skey}"), season_num);
                if !season_cache.contains_key(&key) {
                    let fetched = pa.fetch_tv_season(&skey, season_num).await.ok();
                    season_cache.insert(key.clone(), fetched);
                }
                tmdb_season_meta = season_cache.get(&key).and_then(|o| o.clone());
                if tmdb_season_meta.is_some() {
                    season_from_plex = true;
                }
            }
        }
    }
    if tmdb_season_meta.is_none() {
        if let (Some(client), Some(tid)) = (tmdb, series_tmdb_id.as_deref()) {
            if is_dated_show {
                let mut chosen_key: Option<(String, i32)> = None;
                let mut consecutive_misses = 0u8;
                for try_sn in 1..=20 {
                    let key = (tid.to_string(), try_sn);
                    if !season_cache.contains_key(&key) {
                        let fetched = client.fetch_tv_season(tid, try_sn).await.ok();
                        season_cache.insert(key.clone(), fetched);
                    }
                    if let Some(Some(sm)) = season_cache.get(&key) {
                        consecutive_misses = 0;
                        if chosen_key.is_none() {
                            chosen_key = Some(key.clone());
                        }
                        if sm
                            .episodes
                            .iter()
                            .any(|e| e.air_date.as_deref() == air_date_target)
                        {
                            chosen_key = Some(key);
                            break;
                        }
                    } else {
                        consecutive_misses += 1;
                        if consecutive_misses >= 2 {
                            break;
                        }
                    }
                }
                if let Some(ck) = chosen_key {
                    tmdb_season_meta = season_cache.get(&ck).and_then(|o| o.clone());
                }
            } else {
                let key = (tid.to_string(), season_num);
                if !season_cache.contains_key(&key) {
                    let fetched = client.fetch_tv_season(tid, season_num).await.ok();
                    season_cache.insert(key.clone(), fetched);
                }
                tmdb_season_meta = season_cache.get(&key).and_then(|o| o.clone());
            }
        } else if let (Some(pub_client), Some(tid)) = (public_meta, series_tmdb_id.as_deref()) {
            if tid.starts_with("tvmaze:") {
                if is_dated_show {
                    let mut chosen_key: Option<(String, i32)> = None;
                    let mut consecutive_misses = 0u8;
                    for try_sn in 1..=20 {
                        let key = (tid.to_string(), try_sn);
                        if !season_cache.contains_key(&key) {
                            let fetched = pub_client.fetch_tv_season(tid, try_sn).await.ok();
                            season_cache.insert(key.clone(), fetched);
                        }
                        if let Some(Some(sm)) = season_cache.get(&key) {
                            consecutive_misses = 0;
                            if chosen_key.is_none() {
                                chosen_key = Some(key.clone());
                            }
                            if sm
                                .episodes
                                .iter()
                                .any(|e| e.air_date.as_deref() == air_date_target)
                            {
                                chosen_key = Some(key);
                                break;
                            }
                        } else {
                            consecutive_misses += 1;
                            if consecutive_misses >= 2 {
                                break;
                            }
                        }
                    }
                    if let Some(ck) = chosen_key {
                        tmdb_season_meta = season_cache.get(&ck).and_then(|o| o.clone());
                    }
                } else {
                    let key = (tid.to_string(), season_num);
                    if !season_cache.contains_key(&key) {
                        let fetched = pub_client.fetch_tv_season(tid, season_num).await.ok();
                        season_cache.insert(key.clone(), fetched);
                    }
                    tmdb_season_meta = season_cache.get(&key).and_then(|o| o.clone());
                }
            }
        }
    }
    }

    let s1_max_ep = tmdb_season_meta
        .as_ref()
        .filter(|sm| !sm.episodes.is_empty())
        .and_then(|sm| sm.episodes.iter().map(|e| e.episode_number).max());
    let season_name_opt = tmdb_season_meta.as_ref().and_then(|sm| sm.name.clone());
    let season_overview_opt = tmdb_season_meta.as_ref().and_then(|sm| sm.overview.clone());
    let season_plex_guid_opt = tmdb_season_meta.as_ref().and_then(|sm| sm.plex_guid.clone());
    let season_poster_meta_opt = tmdb_season_meta.as_ref().map(|sm| TmdbSeasonMetadata {
        season_number: sm.season_number,
        name: None,
        overview: None,
        poster_path: sm.poster_path.clone(),
        plex_guid: sm.plex_guid.clone(),
        poster_candidates: sm.poster_candidates.clone(),
        episodes: vec![],
    });

    // 匹配单集元数据（日期剧按 air_date 匹配，常规剧按 episode_number 匹配；
    // 若为 S01 且绝对集号超过第 1 季最大集号，则顺延累加各季正片集数映射到真实季集的元数据）
    let mut matched_tmdb_ep: Option<TmdbEpisodeMetadata> = group_matched_ep.or_else(|| {
        tmdb_season_meta.as_ref().and_then(|sm| {
            if let Some(ref ad) = parsed.air_date {
                if let Some(ep) = sm
                    .episodes
                    .iter()
                    .find(|e| e.air_date.as_deref() == Some(ad.as_str()))
                {
                    season_num = sm.season_number;
                    ep_num = ep.episode_number;
                    return Some(ep.clone());
                }
            }
            sm.episodes
                .iter()
                .find(|e| e.episode_number == ep_num)
                .cloned()
        })
    });

    if matched_tmdb_ep.is_none() && season_num == 1 && ep_num > 0 {
        if let Some(max_ep) = s1_max_ep {
            if ep_num > max_ep {
                matched_tmdb_ep = resolve_absolute_episode_meta(
                    ep_num,
                    plex_agent,
                    series_plex_guid.as_deref(),
                    tmdb,
                    public_meta,
                    series_tmdb_id.as_deref(),
                    season_cache,
                )
                .await;
            }
        }
    }

    let season_id = if let Some(existing_sid) = db.find_season_by_number(&series_id, season_num)? {
        existing_sid
    } else {
        stable_id(&format!("season:{series_id}:{season_num}"))
    };
    let existing_season_opt = db.get_media_item(&season_id).ok().flatten();
    let season_poster_locked = existing_season_opt.as_ref().is_some_and(|it| {
        it.metadata_locked
            || it
                .locked_fields
                .iter()
                .any(|f| f.eq_ignore_ascii_case("poster"))
    });
    let season_already_has_primary = existing_season_opt
        .as_ref()
        .is_some_and(|it| it.image_paths.primary.is_some());
    let season_nfo = if allow_local_assets {
        nfo::find_season_nfo(&series_dir, season_dir_opt, season_num)
            .and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };
    let mut season_imgs = if allow_local_assets {
        nfo::discover_season_images_with_dir(&series_dir, season_dir_opt, season_num)
    } else {
        crate::db::ImagePaths::default()
    };
    let season_from_public = !season_from_plex
        && series_tmdb_id
            .as_deref()
            .is_some_and(|t| t.starts_with("tvmaze:"));
    if season_imgs.primary.is_none() && !season_poster_locked && (force_rescrape || !season_already_has_primary) {
        let poster_seen_key = format!("__season_done__:{season_id}");
        let used_set = season_poster_used.entry(series_id.clone()).or_default();
        if !used_set.contains(&poster_seen_key) {
            used_set.insert(poster_seen_key);
            if let Some(chosen) = super::maintenance::pick_distinct_season_poster(
                season_num,
                season_poster_meta_opt.as_ref(),
                season_from_plex,
                season_from_public,
                None,
                used_set,
                plex_agent,
                series_plex_guid.as_deref(),
                tmdb,
                series_tmdb_id.as_deref(),
                public_meta,
            )
            .await
            {
                super::maintenance::apply_chosen_season_poster(
                    &chosen,
                    paths,
                    &season_id,
                    &mut season_imgs,
                    force_rescrape,
                    plex_agent,
                    tmdb,
                    public_meta,
                )
                .await;
            }
        }
    }
    let use_season_titles = lib.agent_prefs.use_season_titles.unwrap_or(false);
    let default_season_title = crate::db::format_season_title(season_num);
    let nfo_season_title = season_nfo
        .as_ref()
        .and_then(|n| n.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let scraped_season_name = season_name_opt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let season_title = if use_season_titles {
        nfo_season_title
            .clone()
            .or_else(|| scraped_season_name.clone())
            .unwrap_or(default_season_title)
    } else {
        default_season_title
    };
    let season_original_title = if !use_season_titles {
        nfo_season_title
            .or(scraped_season_name)
            .filter(|n| n != &season_title && !crate::db::is_generic_season_title(n))
    } else {
        None
    };
    let season_overview = season_nfo
        .as_ref()
        .and_then(|n| n.overview.clone())
        .or(season_overview_opt);

    db.upsert_media_item(&MediaItemRecord {
        id: season_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(series_id.clone()),
        series_id: Some(series_id.clone()),
        item_type: "Season".to_string(),
        title: season_title,
        original_title: season_original_title,
        sort_title: crate::db::format_season_sort_title(season_num),
        year: None,
        overview: season_overview,
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: Some(season_num),
        episode_number: None,
        tmdb_id: None,
        imdb_id: None,
        plex_guid: season_plex_guid_opt,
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

    let existing_split_ep_id = db
        .get_media_file_by_path(&path_str)?
        .and_then(|mf| {
            db.get_media_item(&mf.item_id)
                .ok()
                .flatten()
                .filter(|it| {
                    it.item_type == "Episode"
                        && it
                            .item_prefs
                            .get("split_apart")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                })
                .map(|it| it.id)
        });
    let ep_id = if let Some(sid) = existing_split_ep_id {
        sid
    } else if ep_num > 0 {
        if let Some(existing_ep_id) = db.find_episode_by_number(&series_id, season_num, ep_num)? {
            existing_ep_id
        } else {
            stable_id(&format!("ep:{series_id}:{season_num}:{ep_num}"))
        }
    } else {
        stable_id(&format!("ep:{path_str}"))
    };
    let mut ep_images = if allow_local_assets {
        nfo::discover_episode_images(video_path)
    } else {
        crate::db::ImagePaths::default()
    };
    if season_from_plex {
        if let (Some(pa), Some(tep)) = (plex_agent, matched_tmdb_ep.as_ref()) {
            if let Some(ref sp) = tep.still_path {
                pa.cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                    .await;
            }
        }
    } else if let (Some(client), Some(tep)) = (tmdb, matched_tmdb_ep.as_ref()) {
        if let Some(ref sp) = tep.still_path {
            client
                .cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                .await;
        }
    } else if let (Some(pub_client), Some(tep)) = (public_meta, matched_tmdb_ep.as_ref()) {
        if let Some(ref sp) = tep.still_path {
            pub_client
                .cache_still_image(&paths.images_dir, &ep_id, sp, &mut ep_images)
                .await;
        }
    }

    let ep_title = ep_nfo
        .as_ref()
        .and_then(|n| n.title.clone())
        .or_else(|| matched_tmdb_ep.as_ref().and_then(|e| e.name.clone()))
        .or(parsed.episode_title)
        .unwrap_or_else(|| format!("第 {ep_num} 集"));
    let ep_overview = ep_nfo
        .as_ref()
        .and_then(|n| n.overview.clone())
        .or_else(|| matched_tmdb_ep.as_ref().and_then(|e| e.overview.clone()));
    let ep_premiere = ep_nfo
        .as_ref()
        .and_then(|n| n.premiere_date.clone())
        .or_else(|| matched_tmdb_ep.as_ref().and_then(|e| e.air_date.clone()))
        .or(parsed.air_date);
    let ep_rating = ep_nfo
        .as_ref()
        .and_then(|n| n.rating)
        .or_else(|| matched_tmdb_ep.as_ref().and_then(|e| e.rating));
    let ep_runtime = ep_nfo
        .as_ref()
        .and_then(|n| n.runtime_minutes)
        .or_else(|| matched_tmdb_ep.as_ref().and_then(|e| e.runtime_minutes))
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

    let moved_from_item_id = prev_item_id.filter(|old_id| old_id != &ep_id);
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
    if let Some(old_id) = moved_from_item_id {
        let _ = db.prune_empty_item_if_orphaned(&old_id);
    }

    let sub_start = streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
    let subs = parser::discover_external_subtitles(video_path, sub_start);
    db.replace_streams_and_subs(&file_id, &streams, &subs)?;
    Ok(true)
}

/// 当用户文件使用长篇绝对集号（如 `One.Piece.S01E0005` / `E005`）且超过第 1 季集数上限时，
/// 复用 `season_cache` 顺序累加各季正片集数（上限 30 季，遇空季立即终止），
/// 保留用户原本的 `(season_num, ep_num)` 仅借用对应在线单集的标题/简介/剧照/日期。
async fn resolve_absolute_episode_meta(
    abs_ep: i32,
    plex_agent: Option<&PlexAgentClient>,
    series_plex_guid: Option<&str>,
    tmdb: Option<&TmdbClient>,
    public_meta: Option<&PublicMetadataClient>,
    series_tmdb_id: Option<&str>,
    season_cache: &mut HashMap<(String, i32), Option<TmdbSeasonMetadata>>,
) -> Option<TmdbEpisodeMetadata> {
    let mut offset = 0i32;
    for s in 1..=50 {
        let mut fetched_season: Option<&TmdbSeasonMetadata> = None;

        if let (Some(pa), Some(pguid)) = (plex_agent, series_plex_guid) {
            if let Some((_, skey)) = parse_plex_id(pguid) {
                let key = (format!("plex:{skey}"), s);
                if !season_cache.contains_key(&key) {
                    let val = pa.fetch_tv_season(&skey, s).await.ok();
                    season_cache.insert(key.clone(), val);
                }
                fetched_season = season_cache.get(&key).and_then(|o| o.as_ref());
            }
        }
        if fetched_season.is_none() {
            if let (Some(client), Some(tid)) = (tmdb, series_tmdb_id) {
                let key = (tid.to_string(), s);
                if !season_cache.contains_key(&key) {
                    let val = client.fetch_tv_season(tid, s).await.ok();
                    season_cache.insert(key.clone(), val);
                }
                fetched_season = season_cache.get(&key).and_then(|o| o.as_ref());
            } else if let (Some(pub_client), Some(tid)) = (public_meta, series_tmdb_id) {
                if tid.starts_with("tvmaze:") {
                    let key = (tid.to_string(), s);
                    if !season_cache.contains_key(&key) {
                        let val = pub_client.fetch_tv_season(tid, s).await.ok();
                        season_cache.insert(key.clone(), val);
                    }
                    fetched_season = season_cache.get(&key).and_then(|o| o.as_ref());
                }
            }
        }

        let Some(sm) = fetched_season else {
            break;
        };
        if sm.episodes.is_empty() {
            break;
        }
        let count = sm.episodes.len() as i32;
        if abs_ep <= offset + count {
            let local_ep = abs_ep - offset;
            if let Some(ep) = sm
                .episodes
                .iter()
                .find(|e| e.episode_number == local_ep)
                .or_else(|| sm.episodes.get((local_ep - 1).max(0) as usize))
            {
                return Some(ep.clone());
            }
            return None;
        }
        offset += count;
    }
    None
}

