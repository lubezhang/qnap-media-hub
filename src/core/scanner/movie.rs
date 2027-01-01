use std::path::Path;

use crate::config::AppPaths;
use crate::core::plex_agent::PlexAgentClient;
use crate::core::plexmatch::PlexMatchHints;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::PublicMetadataClient;
use crate::core::subtitles::compute_opensubtitles_hash;
use crate::core::tmdb::TmdbClient;
use crate::core::{nfo, parser};
use crate::db::{now_iso, stable_id, Database, LibraryRecord, MediaFileRecord, MediaItemRecord};

use super::{build_streams_with_optional_probe, file_stat, TICKS_PER_MINUTE, TICKS_PER_MS};

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_movie(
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
    force_rescrape: bool,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    if !force_rescrape {
        if let Some(existing) = db.get_media_file_by_path(&path_str)? {
            if existing.fingerprint == fingerprint {
                db.touch_media_file_seen(&path_str, &seen_at)?;
                return Ok(true);
            }
        }
    }

    let parsed = parser::parse_movie_path(video_path);
    let raw_stem = video_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let movie_dir = video_path.parent();
    let pm_hints = movie_dir
        .map(|d| PlexMatchHints::load_merged(&[d]))
        .unwrap_or_default();

    let nfo_meta = if allow_local_assets {
        nfo::find_movie_nfo(video_path).and_then(|p| nfo::parse_nfo_file(&p))
    } else {
        None
    };

    let mut image_paths = if allow_local_assets {
        nfo::discover_movie_images(video_path)
    } else {
        crate::db::ImagePaths::default()
    };

    let raw_nfo_title = nfo_meta
        .as_ref()
        .and_then(|n| n.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let clean_nfo_title = raw_nfo_title
        .filter(|t| !nfo::is_filename_like_title(t, raw_stem))
        .map(str::to_string);
    let nfo_is_stub = nfo_meta
        .as_ref()
        .map(|n| n.overview.is_none() && n.people.is_empty() && n.genres.is_empty())
        .unwrap_or(false);
    // 仅当本地 NFO 提供的是明确人工整理的正式片名（非文件名样式、且非仅回声文件名的空壳 NFO）时，才阻止在线刮削覆盖 title
    let has_authoritative_nfo_title = clean_nfo_title
        .as_deref()
        .map(|t| !(nfo_is_stub && t.eq_ignore_ascii_case(parsed.title.trim())))
        .unwrap_or(false);

    // 优先级：.plexmatch > 有效 NFO 正式片名 > 内联标签 > 文件/目录解析
    let mut title = pm_hints
        .title
        .clone()
        .or_else(|| clean_nfo_title.clone())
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
        && clean_nfo_title.is_none()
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

    let mut col_name = nfo_meta.as_ref().and_then(|n| n.collection_name.clone());
    let col_overview = nfo_meta.as_ref().and_then(|n| n.collection_overview.clone());
    let mut col_tmdb_id: Option<String> = nfo_meta
        .as_ref()
        .and_then(|n| n.tmdb_collection_id.clone());
    let mut col_poster_remote: Option<String> = None;
    let mut col_poster_from_plex = false;

    let mut pending_art_source: Option<&'static str> = None;
    let mut pending_poster: Option<String> = None;
    let mut pending_backdrop: Option<String> = None;
    let mut pending_logo: Option<String> = None;

    let mut online_filled = false;
    if let Some(pa) = plex_agent {
        let need_online = force_rescrape
            || nfo::looks_like_raw_filename_title(&title)
            || overview.is_none()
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
                    && !has_authoritative_nfo_title
                    && !tm.title.trim().is_empty()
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
                pending_art_source = Some("plex");
                pending_poster = tm.poster_path;
                pending_backdrop = tm.backdrop_path;
                pending_logo = tm.logo_path;
            }
        }
    }

    if !online_filled {
    if let Some(client) = tmdb {
        let need_online = force_rescrape
            || nfo::looks_like_raw_filename_title(&title)
            || overview.is_none()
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
                    && !has_authoritative_nfo_title
                    && !tm.title.trim().is_empty()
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
                pending_art_source = Some("tmdb");
                pending_poster = tm.poster_path;
                pending_backdrop = tm.backdrop_path;
                pending_logo = None;
            }
        }
    } else if let Some(pub_client) = public_meta {
        let need_online = force_rescrape
            || nfo::looks_like_raw_filename_title(&title)
            || overview.is_none()
            || image_paths.primary.is_none()
            || people.is_empty();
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
                    && !has_authoritative_nfo_title
                    && !tm.title.trim().is_empty()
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
                pending_art_source = Some("public");
                pending_poster = tm.poster_path;
                pending_backdrop = tm.backdrop_path;
                pending_logo = None;
            }
        }
    }
    }

    // 在线刮削完成、规范 ID 与标题年份确定后再解析统一 item_id，跨目录自动归并为同一入口
    // 若该文件所属条目已被用户手动 Split Apart，则强制保留原 item_id，绝不自动重新合并
    let existing_split_id = db
        .get_media_file_by_path(&path_str)?
        .and_then(|mf| {
            db.get_media_item(&mf.item_id)
                .ok()
                .flatten()
                .filter(|it| {
                    it.item_prefs
                        .get("split_apart")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                })
                .map(|it| it.id)
        });
    let matched_existing = if existing_split_id.is_some() {
        existing_split_id
    } else {
        db.find_matching_media_item(
            &lib.id,
            "Movie",
            plex_guid.as_deref(),
            tmdb_id.as_deref(),
            imdb_id.as_deref(),
            &title,
            year,
        )?
    };
    let item_id = if let Some(eid) = matched_existing {
        eid
    } else {
        let norm_title = crate::db::normalize_dedup_title(&title);
        let item_key = if let Some(pg) = plex_guid.as_deref().filter(|s| !s.trim().is_empty()) {
            format!("movie:{}:plex:{}", lib.id, pg.trim().to_ascii_lowercase())
        } else if let Some(tid) = tmdb_id.as_deref().filter(|s| !s.trim().is_empty()) {
            format!("movie:{}:tmdb:{}", lib.id, tid.trim().to_ascii_lowercase())
        } else if let Some(iid) = imdb_id.as_deref().filter(|s| !s.trim().is_empty()) {
            format!("movie:{}:imdb:{}", lib.id, iid.trim().to_ascii_lowercase())
        } else if let Some(sb) = parsed.stack_base.as_deref() {
            format!("movie:{}:{}:stack:{}", lib.id, dir_str, sb.to_ascii_lowercase())
        } else if let Some(y) = year.filter(|_| !norm_title.is_empty()) {
            format!("movie:{}:title:{}:{}", lib.id, norm_title, y)
        } else {
            format!(
                "movie:{}:{}:{}",
                lib.id,
                dir_str,
                parsed.title.to_ascii_lowercase()
            )
        };
        stable_id(&item_key)
    };

    let existing_item_imgs = db
        .get_media_item(&item_id)
        .ok()
        .flatten()
        .map(|it| it.image_paths);
    let need_primary = image_paths.primary.is_none()
        && existing_item_imgs
            .as_ref()
            .and_then(|im| im.primary.as_ref())
            .is_none();
    let need_backdrop = image_paths.backdrop.is_none()
        && existing_item_imgs
            .as_ref()
            .and_then(|im| im.backdrop.as_ref())
            .is_none();
    let need_logo = image_paths.logo.is_none()
        && existing_item_imgs
            .as_ref()
            .and_then(|im| im.logo.as_ref())
            .is_none();
    if need_primary || need_backdrop || need_logo {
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
                        &item_id,
                        p_arg,
                        b_arg,
                        l_arg,
                        &mut image_paths,
                    )
                    .await;
                }
            }
            Some("tmdb") => {
                if let Some(client) = tmdb {
                    client
                        .cache_images(
                            &paths.images_dir,
                            &item_id,
                            p_arg,
                            b_arg,
                            &mut image_paths,
                        )
                        .await;
                }
            }
            Some("public") => {
                if let Some(pub_client) = public_meta {
                    pub_client
                        .cache_images(
                            &paths.images_dir,
                            &item_id,
                            p_arg,
                            b_arg,
                            &mut image_paths,
                        )
                        .await;
                }
            }
            _ => {}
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
    if let Some(parent_dir) = video_path.parent() {
        let vstem = video_path.file_stem().and_then(|s| s.to_str());
        super::sync_item_local_extras(
            db,
            &lib.id,
            &item_id,
            parent_dir,
            vstem,
            dir_file_count <= 1,
        );
    }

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

