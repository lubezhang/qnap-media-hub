use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::plex::xml::PlexNode;
use crate::api::stream;
use crate::api::{json_error, require_user, AppState};
use crate::auth::acl;
use crate::core::scanner;
use crate::db::{ChapterEntry, ExternalSubtitleRecord, MediaItemRecord};

const MAX_SUBTITLE_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const MAX_ARTWORK_UPLOAD_BYTES: usize = 15 * 1024 * 1024;

pub(crate) fn enrich_item_full_with_ctx(
    item: &MediaItemRecord,
    ctx: &crate::db::MediaBatchContext,
) -> Value {
    let ud = ctx.user_data.get(&item.id).cloned().unwrap_or_default();
    let files = ctx
        .files_by_item
        .get(&item.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let file_count = files.len();
    let primary_file = files.first();
    let (height, video_range, video_codec, audio_codec, channels) = if let Some(f) = primary_file {
        let streams = ctx
            .streams_by_file
            .get(&f.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let vs = streams.iter().find(|s| s.stream_type == "Video");
        let aus = streams.iter().find(|s| s.stream_type == "Audio");
        (
            vs.and_then(|v| v.height).or(f.height),
            vs.and_then(|v| v.video_range.clone()),
            vs.and_then(|v| v.codec.clone())
                .or_else(|| f.video_codec.clone()),
            aus.and_then(|a| a.codec.clone())
                .or_else(|| f.audio_codec.clone()),
            aus.and_then(|a| a.channels),
        )
    } else {
        (None, None, None, None, None)
    };
    let (episode_count, unwatched_count) =
        if item.item_type == "Series" || item.item_type == "Season" {
            ctx.unwatched_by_tree.get(&item.id).copied().unwrap_or((0, 0))
        } else {
            (0, 0)
        };
    let pct = match (item.runtime_ticks, ud.position_ticks) {
        (Some(rt), pos) if rt > 0 && pos > 0 => ((pos as f64 / rt as f64) * 100.0).min(100.0),
        _ => 0.0,
    };
    let mut obj = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
    if let Value::Object(ref mut map) = obj {
        map.insert("file_count".to_string(), json!(file_count));
        if item.item_type == "Series" || item.item_type == "Season" {
            map.insert("episode_count".to_string(), json!(episode_count));
            map.insert("unwatched_count".to_string(), json!(unwatched_count));
        }
        map.insert(
            "user_data".to_string(),
            json!({
                "position_ticks": ud.position_ticks,
                "played": ud.played,
                "play_count": ud.play_count,
                "is_favorite": ud.is_favorite,
                "played_percentage": pct,
                "last_played_at": ud.last_played_at
            }),
        );
        map.insert(
            "badges".to_string(),
            json!({
                "height": height,
                "video_range": video_range,
                "video_codec": video_codec,
                "audio_codec": audio_codec,
                "channels": channels
            }),
        );
    }
    obj
}

pub(crate) fn enrich_items_full_batch(
    state: &AppState,
    user_id: &str,
    items: &[MediaItemRecord],
) -> Vec<Value> {
    if items.is_empty() {
        return Vec::new();
    }
    let ctx = state
        .db
        .load_media_batch_context(
            user_id,
            items,
            crate::db::BatchLoadOpts {
                files_and_streams: true,
                unwatched_tree_counts: true,
                ..Default::default()
            },
        )
        .unwrap_or_default();
    items
        .iter()
        .map(|it| enrich_item_full_with_ctx(it, &ctx))
        .collect()
}

pub(crate) fn enrich_item_full(state: &AppState, user_id: &str, item: &MediaItemRecord) -> Value {
    let items = std::slice::from_ref(item);
    let ctx = state
        .db
        .load_media_batch_context(
            user_id,
            items,
            crate::db::BatchLoadOpts {
                files_and_streams: true,
                unwatched_tree_counts: true,
                ..Default::default()
            },
        )
        .unwrap_or_default();
    enrich_item_full_with_ctx(item, &ctx)
}

fn canonical_roots_for_library(state: &AppState, library_id: &str) -> Vec<PathBuf> {
    state
        .db
        .get_library(library_id)
        .ok()
        .flatten()
        .map(|l| {
            l.paths
                .iter()
                .filter_map(|p| fs::canonicalize(p).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn is_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let Ok(canon) = fs::canonicalize(path) else {
        return false;
    };
    roots.iter().any(|r| canon.starts_with(r))
}

fn sanitize_filename_segment(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitle.srt");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "subtitle.srt".to_string()
    } else {
        trimmed.to_string()
    }
}

fn file_mtime_ms(path: &Path) -> (i64, i64) {
    match fs::metadata(path) {
        Ok(m) => {
            let sz = m.len() as i64;
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (sz, mt)
        }
        Err(_) => (0, 0),
    }
}

// ---------- Upgraded Single-Media Detail ----------

pub async fn get_media_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let ud = state
        .db
        .get_user_item_data(&user.id, &item.id)
        .unwrap_or_default();
    let library = state
        .db
        .get_library(&item.library_id)
        .ok()
        .flatten()
        .map(|l| json!({ "id": l.id, "name": l.name, "collection_type": l.collection_type }));
    let parent = item
        .parent_id
        .as_deref()
        .filter(|pid| *pid != item.library_id)
        .and_then(|pid| state.db.get_media_item(pid).ok().flatten())
        .map(|p| json!({ "id": p.id, "title": p.title, "item_type": p.item_type, "season_number": p.season_number }));
    let series = item
        .series_id
        .as_deref()
        .and_then(|sid| state.db.get_media_item(sid).ok().flatten())
        .map(|s| json!({ "id": s.id, "title": s.title, "item_type": s.item_type }));

    let files_raw = state
        .db
        .list_media_files_for_item(&item.id)
        .unwrap_or_default();
    let file_ids: Vec<&str> = files_raw.iter().map(|f| f.id.as_str()).collect();
    let streams_map = state.db.batch_list_streams(&file_ids).unwrap_or_default();
    let subs_map = state.db.batch_list_subtitles(&file_ids).unwrap_or_default();
    let prefs_map = state
        .db
        .batch_get_stream_prefs(&user.id, &file_ids)
        .unwrap_or_default();
    let mut files_out = Vec::with_capacity(files_raw.len());
    for f in files_raw {
        let streams = streams_map.get(&f.id).cloned().unwrap_or_default();
        let subs = subs_map.get(&f.id).cloned().unwrap_or_default();
        let chapters: Vec<ChapterEntry> =
            serde_json::from_str(&f.chapters_json).unwrap_or_default();
        let pref = prefs_map.get(&f.id);
        let file_exists = Path::new(&f.path).is_file();
        files_out.push(json!({
            "id": f.id,
            "path": f.path,
            "size": f.size,
            "container": f.container,
            "version_label": f.version_label,
            "probe_status": f.probe_status,
            "duration_ms": f.duration_ms,
            "bitrate": f.bitrate,
            "video_codec": f.video_codec,
            "audio_codec": f.audio_codec,
            "width": f.width,
            "height": f.height,
            "probed_at": f.probed_at,
            "file_exists": file_exists,
            "selected_audio_stream_index": pref.and_then(|p| p.audio_stream_index),
            "selected_subtitle_stream_key": pref.and_then(|p| p.subtitle_stream_key.clone()),
            "streams": streams,
            "subtitles": subs,
            "chapters": chapters
        }));
    }

    let collections = state
        .db
        .list_collections_for_item(&item.id)
        .unwrap_or_default();

    let mut seasons_out = Vec::new();
    let mut episodes_out = Vec::new();
    let mut next_up_episode: Option<Value> = None;
    let mut prev_episode: Option<Value> = None;
    let mut next_episode: Option<Value> = None;

    let ep_sort_desc = item
        .item_prefs
        .get("episode_sorting")
        .and_then(|v| v.as_str())
        .map(|s| s == "newest")
        .unwrap_or(false);

    if item.item_type == "Series" {
        let sq = crate::db::ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Season".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            limit: 100,
            ..Default::default()
        };
        let (seasons, _) = state.db.query_items(&user.id, &sq).unwrap_or_default();
        let season_values = enrich_items_full_batch(&state, &user.id, &seasons);
        // 一次性拉取全剧集并按 parent_id 分组，消除每季循环查库 N+1
        let eq_all = crate::db::ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Episode".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            sort_desc: ep_sort_desc,
            limit: 500,
            ..Default::default()
        };
        let (all_eps, _) = state.db.query_items(&user.id, &eq_all).unwrap_or_default();
        let all_ep_values = enrich_items_full_batch(&state, &user.id, &all_eps);
        let mut eps_by_parent: std::collections::HashMap<String, Vec<Value>> =
            std::collections::HashMap::new();
        for (ep, ev) in all_eps.into_iter().zip(all_ep_values) {
            if let Some(pid) = ep.parent_id {
                eps_by_parent.entry(pid).or_default().push(ev);
            }
        }
        for (s, sv) in seasons.into_iter().zip(season_values) {
            let ep_values = eps_by_parent.remove(&s.id).unwrap_or_default();
            let mut unwatched = 0i64;
            for ev in &ep_values {
                let played = ev
                    .pointer("/user_data/played")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !played {
                    unwatched += 1;
                    if next_up_episode.is_none() {
                        next_up_episode = Some(ev.clone());
                    }
                }
            }
            if next_up_episode.is_none() && !ep_values.is_empty() {
                next_up_episode = Some(ep_values[0].clone());
            }
            seasons_out.push(json!({
                "season": sv,
                "episode_count": ep_values.len(),
                "unwatched_count": unwatched,
                "episodes": ep_values
            }));
        }
    } else if item.item_type == "Season" {
        let eq = crate::db::ItemQuery {
            parent_id: Some(item.id.clone()),
            item_types: vec!["Episode".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            sort_desc: ep_sort_desc,
            limit: 500,
            ..Default::default()
        };
        let (eps, _) = state.db.query_items(&user.id, &eq).unwrap_or_default();
        let ep_values = enrich_items_full_batch(&state, &user.id, &eps);
        for ev in &ep_values {
            let played = ev
                .pointer("/user_data/played")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !played && next_up_episode.is_none() {
                next_up_episode = Some(ev.clone());
            }
        }
        episodes_out = ep_values;
        if next_up_episode.is_none() && !episodes_out.is_empty() {
            next_up_episode = Some(episodes_out[0].clone());
        }
    } else if item.item_type == "Episode" {
        if let Some(ref sid) = item.series_id {
            if let Ok((p, n)) = state.db.get_adjacent_episodes(sid, &item.id) {
                prev_episode = p.map(|e| json!({ "id": e.id, "title": e.title, "season_number": e.season_number, "episode_number": e.episode_number }));
                next_episode = n.map(|e| json!({ "id": e.id, "title": e.title, "season_number": e.season_number, "episode_number": e.episode_number }));
            }
        }
        if let Some(ref pid) = item.parent_id {
            let eq = crate::db::ItemQuery {
                parent_id: Some(pid.clone()),
                item_types: vec!["Episode".to_string()],
                sort_by: Some("IndexNumber".to_string()),
                limit: 200,
                ..Default::default()
            };
            let (eps, _) = state.db.query_items(&user.id, &eq).unwrap_or_default();
            episodes_out = enrich_items_full_batch(&state, &user.id, &eps);
        }
    }

    let related_items = state.db.list_related_items(&item, 12).unwrap_or_default();
    let related: Vec<Value> = enrich_items_full_batch(&state, &user.id, &related_items);
    let history_filter = if user.is_admin {
        None
    } else {
        Some(user.id.as_str())
    };
    let play_history = state
        .db
        .list_item_playback_history(&item.id, history_filter, 20)
        .unwrap_or_default();

    Json(json!({
        "item": enrich_item_full(&state, &user.id, &item),
        "library": library,
        "parent": parent,
        "series": series,
        "prev_episode": prev_episode,
        "next_episode": next_episode,
        "next_up_episode": next_up_episode,
        "user_data": ud,
        "files": files_out,
        "collections": collections,
        "seasons": seasons_out,
        "episodes": episodes_out,
        "related": related,
        "play_history": play_history
    }))
    .into_response()
}

// ---------- Stream Selection (Audio / Subtitle Prefs) ----------

#[derive(Deserialize)]
pub struct SetStreamsReq {
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_key: Option<String>,
    #[serde(default)]
    pub apply_to_series: bool,
}

pub async fn set_stream_prefs(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<SetStreamsReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let pref = match state.db.set_stream_pref(
        &user.id,
        &file_id,
        req.audio_stream_index,
        req.subtitle_stream_key.as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    let mut applied_count = 1usize;
    if req.apply_to_series {
        if let Ok(Some(item)) = state.db.get_media_item(&id) {
            if let Some(ref sid) = item.series_id {
                let src_streams = state.db.list_streams_for_file(&file_id).unwrap_or_default();
                let src_subs = state.db.list_subtitles_for_file(&file_id).unwrap_or_default();
                let target_audio_lang = req.audio_stream_index.and_then(|idx| {
                    src_streams
                        .iter()
                        .find(|s| s.stream_index == idx && s.stream_type == "Audio")
                        .and_then(|s| s.language.clone())
                });
                let target_sub_lang = req.subtitle_stream_key.as_deref().and_then(|k| {
                    if k == "none" {
                        Some("__NONE__".to_string())
                    } else if let Some(rest) = k.strip_prefix("ext:") {
                        rest.parse::<i32>().ok().and_then(|idx| {
                            src_subs
                                .iter()
                                .find(|s| s.sub_index == idx)
                                .and_then(|s| s.language.clone())
                        })
                    } else if let Some(rest) = k.strip_prefix("int:") {
                        rest.parse::<i32>().ok().and_then(|idx| {
                            src_streams
                                .iter()
                                .find(|s| s.stream_index == idx && s.stream_type == "Subtitle")
                                .and_then(|s| s.language.clone())
                        })
                    } else {
                        None
                    }
                });
                if let Ok(ep_files) = state.db.list_series_episode_files(sid) {
                    for (ep, files) in ep_files {
                        if ep.id == id {
                            continue;
                        }
                        let Some(ef) = files.first() else { continue };
                        let e_streams = state.db.list_streams_for_file(&ef.id).unwrap_or_default();
                        let e_subs = state.db.list_subtitles_for_file(&ef.id).unwrap_or_default();
                        let a_idx = target_audio_lang.as_deref().and_then(|lang| {
                            e_streams
                                .iter()
                                .find(|s| {
                                    s.stream_type == "Audio"
                                        && s.language
                                            .as_deref()
                                            .map(|l| l.eq_ignore_ascii_case(lang))
                                            .unwrap_or(false)
                                })
                                .map(|s| s.stream_index)
                        });
                        let s_key = target_sub_lang.as_deref().and_then(|lang| {
                            if lang == "__NONE__" {
                                return Some("none".to_string());
                            }
                            if let Some(sub) = e_subs.iter().find(|s| {
                                s.language
                                    .as_deref()
                                    .map(|l| l.eq_ignore_ascii_case(lang))
                                    .unwrap_or(false)
                            }) {
                                return Some(format!("ext:{}", sub.sub_index));
                            }
                            e_streams
                                .iter()
                                .find(|s| {
                                    s.stream_type == "Subtitle"
                                        && s.language
                                            .as_deref()
                                            .map(|l| l.eq_ignore_ascii_case(lang))
                                            .unwrap_or(false)
                                })
                                .map(|s| format!("int:{}", s.stream_index))
                        });
                        if a_idx.is_some() || s_key.is_some() {
                            let _ = state.db.set_stream_pref(
                                &user.id,
                                &ef.id,
                                a_idx,
                                s_key.as_deref(),
                            );
                            applied_count += 1;
                        }
                    }
                }
            }
        }
    }

    Json(json!({ "pref": pref, "applied_count": applied_count })).into_response()
}

// ---------- External Subtitles Management ----------

pub async fn list_file_subtitles(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体");
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let streams = state
        .db
        .list_streams_for_file(&file_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.stream_type == "Subtitle")
        .collect::<Vec<_>>();
    let subs = state
        .db
        .list_subtitles_for_file(&file_id)
        .unwrap_or_default();
    Json(json!({ "embedded": streams, "external": subs })).into_response()
}

pub async fn upload_subtitle(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    if body.is_empty() || body.len() > MAX_SUBTITLE_UPLOAD_BYTES {
        return json_error(StatusCode::BAD_REQUEST, "字幕文件为空或超过 10MB 上限");
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let video_path = Path::new(&file.path);
    let Some(video_dir) = video_path.parent() else {
        return json_error(StatusCode::BAD_REQUEST, "无法定位视频所在目录");
    };
    let roots = canonical_roots_for_library(&state, &item.library_id);
    if roots.is_empty() || !is_within_roots(video_dir, &roots) {
        return json_error(StatusCode::FORBIDDEN, "视频目录不在媒体库允许范围内");
    }

    let raw_name = query
        .get("filename")
        .map(String::as_str)
        .unwrap_or("uploaded.srt");
    let safe_name = sanitize_filename_segment(raw_name);
    let ext = Path::new(&safe_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "仅支持上传 .srt / .ass / .ssa / .vtt / .sub 字幕文件",
        );
    }

    let lang = query
        .get("language")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref l) = lang {
        let valid_lang = l.len() <= 16
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !valid_lang {
            return json_error(
                StatusCode::BAD_REQUEST,
                "language 参数仅允许字母、数字、连字符和下划线（最长 16 字符）",
            );
        }
    }
    let title = query
        .get("title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let is_forced = query
        .get("forced")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let is_default = query
        .get("default")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    // 与视频同名命名，便于 Infuse / Plex 自动识别
    let video_stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let lang_part = lang
        .as_deref()
        .map(|l| format!(".{l}"))
        .unwrap_or_default();
    let forced_part = if is_forced { ".forced" } else { "" };
    let build_dest = |suffix: Option<&str>| -> Result<PathBuf, &'static str> {
        let fname = match suffix {
            Some(s) => format!("{video_stem}{lang_part}{forced_part}.{s}.{ext}"),
            None => format!("{video_stem}{lang_part}{forced_part}.{ext}"),
        };
        let mut comps = Path::new(&fname).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(_)), None) => Ok(video_dir.join(fname)),
            _ => Err("非法字幕文件名"),
        }
    };
    let mut dest = match build_dest(None) {
        Ok(p) => p,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    if dest.exists() || fs::symlink_metadata(&dest).is_ok() {
        let uniq = &uuid::Uuid::new_v4().simple().to_string()[..8];
        dest = match build_dest(Some(uniq)) {
            Ok(p) => p,
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
        };
    }
    if dest
        .parent()
        .map(|p| !is_within_roots(p, &roots))
        .unwrap_or(true)
    {
        return json_error(StatusCode::FORBIDDEN, "目标路径不在媒体库允许范围内");
    }
    if let Ok(meta) = fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return json_error(StatusCode::FORBIDDEN, "拒绝覆盖符号链接目标路径");
        }
    }
    let write_bytes = if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
        match crate::core::subtitle_pack::normalize_subtitle_bytes_with_hint(
            &body,
            &ext,
            lang.as_deref(),
        ) {
            Ok(utf8) => utf8,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
        }
    } else {
        body.to_vec()
    };
    if let Err(e) = tokio::fs::write(&dest, &write_bytes).await {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("写入字幕文件失败: {e}"),
        );
    }
    let (size, mtime_ms) = file_mtime_ms(&dest);
    let rec = ExternalSubtitleRecord {
        sub_index: 0,
        path: dest.to_string_lossy().to_string(),
        format: ext,
        language: lang,
        title: title.or(Some(safe_name)),
        is_forced,
        is_default,
        size,
        mtime_ms,
    };
    let created = match state.db.insert_external_subtitle(&file_id, &rec) {
        Ok(c) => c,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    if is_default {
        let key = format!("ext:{}", created.sub_index);
        let _ = state.db.set_stream_pref(&user.id, &file_id, None, Some(&key));
    }
    state.events.publish(crate::core::events::ServerEvent::MediaChanged {
        library_id: None,
        item_id: Some(id),
        reason: "subtitle_uploaded".to_string(),
    });
    Json(created).into_response()
}

pub async fn rescan_subtitles(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    match scanner::rescan_subtitles_for_file(&state.db, &file_id) {
        Ok(subs) => Json(json!({ "count": subs.len(), "subtitles": subs })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
pub struct UpdateSubReq {
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_forced: Option<bool>,
    pub is_default: Option<bool>,
}

pub async fn update_subtitle(
    State(state): State<AppState>,
    AxumPath((id, file_id, sub_index)): AxumPath<(String, String, i32)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdateSubReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    match state.db.update_external_subtitle(
        &file_id,
        sub_index,
        req.language.as_deref(),
        req.title.as_deref(),
        req.is_forced,
        req.is_default,
    ) {
        Ok(Some(sub)) => Json(sub).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "外挂字幕不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_subtitle(
    State(state): State<AppState>,
    AxumPath((id, file_id, sub_index)): AxumPath<(String, String, i32)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let delete_file = query
        .get("delete_file")
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false);
    let Some(sub) = state
        .db
        .delete_external_subtitle(&file_id, sub_index)
        .ok()
        .flatten()
    else {
        return json_error(StatusCode::NOT_FOUND, "外挂字幕不存在");
    };
    let mut file_removed = false;
    if delete_file {
        let roots = canonical_roots_for_library(&state, &item.library_id);
        let p = Path::new(&sub.path);
        if !roots.is_empty() && is_within_roots(p, &roots) && fs::remove_file(p).is_ok() {
            file_removed = true;
        }
    }
    Json(json!({ "ok": true, "file_removed": file_removed })).into_response()
}

pub async fn download_subtitle(
    State(state): State<AppState>,
    AxumPath((id, file_id, sub_index)): AxumPath<(String, String, i32)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权下载该字幕");
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let Some(sub) = state.db.get_subtitle(&file_id, sub_index).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "外挂字幕不存在");
    };
    let path = Path::new(&sub.path);
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitle.srt");
    stream::serve_file_download(path, filename, &method, &headers).await
}

pub async fn search_online_subtitles(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体");
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let settings = state.db.get_settings().unwrap_or_default();
    let default_lang = state
        .db
        .get_user_preferences(&user.id)
        .ok()
        .map(|p| p.preferred_subtitle_language)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "zh-CN".to_string());
    let req = crate::core::subtitles::SubtitleSearchRequest {
        query: query.get("q").cloned().unwrap_or_default(),
        language: query
            .get("language")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or(default_lang),
        hearing_impaired: query
            .get("hearing_impaired")
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true")),
        forced: query
            .get("forced")
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true")),
        prefer_ass: query
            .get("prefer_ass")
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true")),
    };
    let ctx = crate::core::subtitles::build_search_context(&state.db, &item);
    match crate::core::subtitles::search_subtitles_with_ctx(
        &settings,
        &state.subtitle_cache,
        &item,
        &file,
        &ctx,
        &req,
        &std::collections::HashSet::new(),
    )
    .await
    {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
    }
}

#[derive(Deserialize)]
pub struct DownloadOnlineSubReq {
    pub candidate_id: String,
    #[serde(default = "default_true_sub")]
    pub set_default: bool,
}

fn default_true_sub() -> bool {
    true
}

pub async fn download_online_subtitle(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<DownloadOnlineSubReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let video_path = Path::new(&file.path);
    let Some(video_dir) = video_path.parent() else {
        return json_error(StatusCode::BAD_REQUEST, "无法定位视频所在目录");
    };
    let roots = canonical_roots_for_library(&state, &item.library_id);
    if roots.is_empty() || !is_within_roots(video_dir, &roots) {
        return json_error(StatusCode::FORBIDDEN, "视频目录不在媒体库允许范围内");
    }
    let settings = state.db.get_settings().unwrap_or_default();
    let (bytes, ext, lang, title, is_forced) = match crate::core::subtitles::download_cached_subtitle(
        &settings,
        &state.subtitle_cache,
        req.candidate_id.trim(),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_GATEWAY, &e),
    };
    let video_stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let forced_part = if is_forced { ".forced" } else { "" };
    let mut dest = video_dir.join(format!("{video_stem}.{lang}{forced_part}.{ext}"));
    if dest.exists() {
        let ts = chrono::Utc::now().timestamp();
        dest = video_dir.join(format!("{video_stem}.{lang}{forced_part}.{ts}.{ext}"));
    }
    if let Err(e) = fs::write(&dest, &bytes) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("保存字幕文件失败: {e}"),
        );
    }
    let (size, mtime_ms) = file_mtime_ms(&dest);
    let rec = ExternalSubtitleRecord {
        sub_index: 0,
        path: dest.to_string_lossy().to_string(),
        format: ext,
        language: Some(lang),
        title: Some(title),
        is_forced,
        is_default: req.set_default,
        size,
        mtime_ms,
    };
    let created = match state.db.insert_external_subtitle(&file_id, &rec) {
        Ok(c) => c,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let mut sel_key = None;
    if req.set_default {
        let k = format!("ext:{}", created.sub_index);
        let _ = state.db.set_stream_pref(&user.id, &file_id, None, Some(&k));
        sel_key = Some(k);
    }
    Json(json!({
        "ok": true,
        "subtitle": created,
        "selected_subtitle_stream_key": sel_key
    }))
    .into_response()
}

// ---------- Batch Chinese Subtitle Download & ZIP Pack Matching ----------

pub async fn subtitle_coverage_summary(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let (item, targets) = match crate::core::subtitle_batch::collect_targets_for_item(&state.db, &id)
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::NOT_FOUND, &e),
    };
    let total = targets.len();
    let has_embedded_zh = targets.iter().filter(|t| t.has_embedded_zh).count();
    let has_external_zh = targets.iter().filter(|t| t.has_external_zh).count();
    let has_any_zh = targets
        .iter()
        .filter(|t| t.has_embedded_zh || t.has_external_zh)
        .count();
    let missing_zh = total.saturating_sub(has_any_zh);
    let ctx = crate::core::subtitles::build_search_context(&state.db, &item);
    let settings = state.db.get_settings().unwrap_or_default();
    let running_job = state.subtitle_batch.find_running_for_item(&id);

    Json(json!({
        "item_id": item.id,
        "title": item.title,
        "item_type": item.item_type,
        "is_anime_hint": ctx.is_anime_hint,
        "total": total,
        "has_embedded_zh": has_embedded_zh,
        "has_external_zh": has_external_zh,
        "has_any_zh": has_any_zh,
        "missing_zh": missing_zh,
        "providers": {
            "xunlei": true,
            "shooter": true,
            "subtitlecat": true,
            "assrt_configured": !settings.assrt_token.trim().is_empty(),
            "opensubtitles_configured": !settings.opensubtitles_api_key.trim().is_empty(),
        },
        "running_job": running_job,
        "targets": targets,
    }))
    .into_response()
}

pub async fn start_batch_subtitle_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<crate::core::subtitle_batch::BatchSubtitleOptions>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let roots = canonical_roots_for_library(&state, &item.library_id);
    let mut opts = body.map(|Json(b)| b).unwrap_or_default();
    if opts.trigger_source.trim().is_empty() {
        opts.trigger_source = "manual".to_string();
    }
    match state.subtitle_batch.start_batch_job(
        state.db.clone(),
        state.events.clone(),
        state.subtitle_cache.clone(),
        roots,
        user.id,
        id,
        opts,
    ) {
        Ok(job) => (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "job_id": job.job_id, "job": job })),
        )
            .into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn get_subtitle_batch_job(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.subtitle_batch.get_job(&job_id) {
        Some(job) => Json(job).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "字幕批量任务不存在或已清理"),
    }
}

pub async fn cancel_subtitle_batch_job(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.subtitle_batch.cancel_job(&job_id) {
        Some(job) => Json(json!({ "ok": true, "job": job })).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "字幕批量任务不存在"),
    }
}

pub async fn preview_subtitle_pack(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    if body.is_empty() || body.len() > crate::core::subtitle_pack::MAX_PACK_UPLOAD_BYTES {
        return json_error(StatusCode::BAD_REQUEST, "字幕压缩包为空或超过 50MB 上限");
    }
    let filename = query
        .get("filename")
        .map(String::as_str)
        .unwrap_or("subtitles.zip");
    if !filename.to_ascii_lowercase().ends_with(".zip") {
        return json_error(StatusCode::BAD_REQUEST, "仅支持上传标准 .zip 字幕压缩包");
    }
    let (item, targets) = match crate::core::subtitle_batch::collect_targets_for_item(&state.db, &id)
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::NOT_FOUND, &e),
    };
    if targets.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "该条目下暂无可关联的视频文件");
    }
    let ctx = crate::core::subtitles::build_search_context(&state.db, &item);
    let target_lang = query
        .get("language")
        .filter(|s| !s.trim().is_empty())
        .map(|s| crate::core::dict::normalize_subtitle_lang(s))
        .unwrap_or_else(|| "zh-CN".to_string());
    let prefer_ass = query
        .get("prefer_ass")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(ctx.is_anime_hint);

    let (pack_id, entries) = match state
        .subtitle_pack_cache
        .store(&state.paths.tmp_dir, &id, &body)
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };
    let is_movie = item.item_type == "Movie";
    let suggestions = crate::core::subtitle_pack::match_pack_entries_to_targets(
        &entries,
        &targets,
        &target_lang,
        prefer_ass,
        is_movie,
    );
    let matched_count = suggestions
        .iter()
        .filter(|s| s.matched_entry_index.is_some())
        .count();

    Json(json!({
        "ok": true,
        "pack_id": pack_id,
        "filename": sanitize_filename_segment(filename),
        "item_id": item.id,
        "title": item.title,
        "item_type": item.item_type,
        "language": target_lang,
        "prefer_ass": prefer_ass,
        "entry_count": entries.len(),
        "target_count": targets.len(),
        "matched_count": matched_count,
        "entries": entries,
        "suggestions": suggestions,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct PackMappingInput {
    pub file_id: String,
    pub entry_index: usize,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Deserialize)]
pub struct ApplySubtitlePackReq {
    pub pack_id: String,
    #[serde(default = "default_zh_lang")]
    pub language: String,
    #[serde(default = "default_true_sub")]
    pub set_default: bool,
    #[serde(default = "default_true_sub")]
    pub skip_existing_zh: bool,
    #[serde(default)]
    pub overwrite_existing: bool,
    pub mappings: Vec<PackMappingInput>,
}

fn default_zh_lang() -> String {
    "zh-CN".to_string()
}

pub async fn apply_subtitle_pack(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ApplySubtitlePackReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let (item, targets) = match crate::core::subtitle_batch::collect_targets_for_item(&state.db, &id)
    {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::NOT_FOUND, &e),
    };
    let (zip_path, _entries) = match state.subtitle_pack_cache.get(req.pack_id.trim(), &id) {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };
    let target_map: HashMap<String, crate::core::subtitle_batch::SubtitleTargetFile> = targets
        .into_iter()
        .map(|t| (t.file_id.clone(), t))
        .collect();
    let roots = canonical_roots_for_library(&state, &item.library_id);
    let fallback_lang = crate::core::dict::normalize_subtitle_lang(&req.language);

    let mut applied = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut details = Vec::new();

    for m in &req.mappings {
        let Some(target) = target_map.get(&m.file_id) else {
            failed += 1;
            details.push(json!({
                "file_id": m.file_id,
                "status": "failed",
                "message": "目标视频不属于当前条目",
            }));
            continue;
        };
        if req.skip_existing_zh && (target.has_embedded_zh || target.has_external_zh) {
            skipped += 1;
            details.push(json!({
                "file_id": m.file_id,
                "title": target.title,
                "status": "skipped",
                "message": "已存在中文字幕，已跳过",
            }));
            continue;
        }
        let Ok(Some(file_rec)) = state.db.get_media_file_by_id(&m.file_id) else {
            failed += 1;
            details.push(json!({
                "file_id": m.file_id,
                "title": target.title,
                "status": "failed",
                "message": "视频文件记录不存在",
            }));
            continue;
        };
        let (raw_bytes, meta) =
            match crate::core::subtitle_pack::extract_pack_entry_bytes(&zip_path, m.entry_index) {
                Ok(v) => v,
                Err(e) => {
                    failed += 1;
                    details.push(json!({
                        "file_id": m.file_id,
                        "title": target.title,
                        "status": "failed",
                        "message": e,
                    }));
                    continue;
                }
            };
        let chosen_lang = m
            .language
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(crate::core::dict::normalize_subtitle_lang)
            .unwrap_or_else(|| {
                if meta.language == "und" {
                    fallback_lang.clone()
                } else {
                    meta.language.clone()
                }
            });
        match crate::core::subtitle_pack::save_and_attach_subtitle(
            &state.db,
            &roots,
            Some(&user.id),
            &file_rec,
            &raw_bytes,
            &meta.format,
            &chosen_lang,
            &meta.filename,
            meta.is_forced,
            req.set_default,
            req.overwrite_existing,
        ) {
            Ok(created) => {
                applied += 1;
                details.push(json!({
                    "file_id": m.file_id,
                    "title": target.title,
                    "status": "applied",
                    "subtitle": created,
                    "source_filename": meta.filename,
                }));
            }
            Err(e) => {
                failed += 1;
                details.push(json!({
                    "file_id": m.file_id,
                    "title": target.title,
                    "status": "failed",
                    "message": e,
                }));
            }
        }
    }

    state.subtitle_pack_cache.remove(req.pack_id.trim());

    if applied > 0 {
        state
            .events
            .publish(crate::core::events::ServerEvent::MediaChanged {
                library_id: Some(item.library_id.clone()),
                item_id: Some(item.id.clone()),
                reason: "subtitle_updated".to_string(),
            });
    }

    Json(json!({
        "ok": true,
        "applied": applied,
        "skipped": skipped,
        "failed": failed,
        "details": details,
    }))
    .into_response()
}

// ---------- Artwork Upload / Delete / Select / Candidates ----------

pub(crate) fn normalize_artwork_kind(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "backdrop" | "art" | "fanart" => "backdrop",
        "thumb" => "thumb",
        "logo" | "clearlogo" => "logo",
        _ => "primary",
    }
}

pub(crate) fn artwork_lock_field(kind: &str) -> Option<&'static str> {
    match kind {
        "backdrop" => Some("backdrop"),
        "primary" => Some("poster"),
        _ => None,
    }
}

pub(crate) fn artwork_uploads_dir(
    paths: &crate::config::AppPaths,
    item_id: &str,
    kind: &str,
) -> PathBuf {
    paths.images_dir.join("uploads").join(item_id).join(kind)
}

fn is_safe_upload_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn image_mime_from_ext(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}

fn format_dims(dims: Option<(u32, u32)>) -> Option<String> {
    dims.map(|(w, h)| format!("{w}×{h}"))
}

fn canonical_eq(a: &str, b: &Path) -> bool {
    let pa = Path::new(a);
    match (fs::canonicalize(pa), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => pa == b,
    }
}

pub(crate) type StoredArtwork = (PathBuf, String, bool, Option<(u32, u32)>);

/// 将上传/下载的图片字节按 SHA-256 去重持久化保存至 `${DATA_DIR}/images/uploads/{item_id}/{kind}/`
pub(crate) fn save_uploaded_artwork_bytes(
    paths: &crate::config::AppPaths,
    item_id: &str,
    kind: &str,
    bytes: &[u8],
) -> Result<StoredArtwork, String> {
    if bytes.is_empty() || bytes.len() > MAX_ARTWORK_UPLOAD_BYTES {
        return Err("图片为空或超过 15MB 上限".to_string());
    }
    let ext = match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::WebP) => "webp",
        Ok(image::ImageFormat::Jpeg) => "jpg",
        Ok(image::ImageFormat::Gif) => "gif",
        _ => return Err("仅支持 JPEG / PNG / WebP / GIF 图片".to_string()),
    };
    let digest = Sha256::digest(bytes);
    let short_hash = hex::encode(&digest[..8]);
    let filename = format!("{short_hash}.{ext}");
    let dir = artwork_uploads_dir(paths, item_id, kind);
    fs::create_dir_all(&dir).map_err(|e| format!("创建图片目录失败: {e}"))?;
    let dest = dir.join(&filename);
    let deduplicated = dest.exists();
    if !deduplicated {
        fs::write(&dest, bytes).map_err(|e| format!("保存图片失败: {e}"))?;
    }
    let dims = image::image_dimensions(&dest).ok();
    let key = format!("upload://{kind}/{filename}");
    Ok((dest, key, deduplicated, dims))
}

fn list_uploaded_artwork_files(
    paths: &crate::config::AppPaths,
    item_id: &str,
    kind: &str,
) -> Vec<(String, PathBuf, u64)> {
    let dir = artwork_uploads_dir(paths, item_id, kind);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_safe_upload_filename(fname) {
            continue;
        }
        let ext_ok = matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .as_deref(),
            Some("jpg") | Some("jpeg") | Some("png") | Some("webp") | Some("gif")
        );
        if !ext_ok {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push((format!("upload://{kind}/{fname}"), path, mtime));
    }
    out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    out
}

/// 判断目录名是否像季子目录（`Season 01` / `S01` / `Specials` / `第一季` 等）
fn looks_like_season_dir_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("season")
        || lower.starts_with("specials")
        || lower.starts_with("sp")
        || (lower.starts_with('s')
            && lower.len() <= 4
            && lower[1..].bytes().all(|b| b.is_ascii_digit()))
        || (name.starts_with('第') && name.ends_with('季'))
}

/// 扫描条目关联文件目录中的本地侧载图片（支持 Movie/Episode 直接文件，以及 Season/Series 子集推导目录）
fn discover_local_sidecar_artwork(
    state: &AppState,
    item: &MediaItemRecord,
    kind: &str,
) -> Vec<(String, PathBuf)> {
    let mut files = state.db.list_media_files_for_item(&item.id).unwrap_or_default();
    let is_season = item.item_type == "Season";
    let is_series = item.item_type == "Series";
    if files.is_empty() && (is_season || is_series) {
        let eq = if is_season {
            crate::db::ItemQuery {
                parent_id: Some(item.id.clone()),
                item_types: vec!["Episode".to_string()],
                limit: 5,
                ..Default::default()
            }
        } else {
            crate::db::ItemQuery {
                series_id: Some(item.id.clone()),
                item_types: vec!["Episode".to_string()],
                limit: 5,
                ..Default::default()
            }
        };
        if let Ok((eps, _)) = state.db.query_items("", &eq) {
            for ep in eps {
                if let Ok(ef) = state.db.list_media_files_for_item(&ep.id) {
                    if let Some(first) = ef.into_iter().next() {
                        files.push(first);
                    }
                }
                if files.len() >= 5 {
                    break;
                }
            }
        }
    }

    let mut found: Vec<PathBuf> = Vec::new();
    let season_num = item.season_number.unwrap_or(1);

    if is_season {
        let mut season_dirs: Vec<PathBuf> = Vec::new();
        let mut series_dirs: Vec<PathBuf> = Vec::new();
        for f in files {
            let fp = PathBuf::from(&f.path);
            let Some(parent) = fp.parent().map(Path::to_path_buf) else {
                continue;
            };
            let dir_name = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if looks_like_season_dir_name(dir_name) {
                if !season_dirs.contains(&parent) && season_dirs.len() < 3 {
                    season_dirs.push(parent.clone());
                }
                if let Some(sp) = parent.parent().map(Path::to_path_buf) {
                    if !series_dirs.contains(&sp) && series_dirs.len() < 3 {
                        series_dirs.push(sp);
                    }
                }
            } else if !series_dirs.contains(&parent) && series_dirs.len() < 3 {
                series_dirs.push(parent);
            }
        }

        // 1) 季专属目录内的海报/背景图
        for dir in season_dirs {
            let Ok(canon_dir) = fs::canonicalize(&dir) else { continue };
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            let mut dir_matches: Vec<PathBuf> = Vec::new();
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() { continue; }
                let ext_ok = matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref(),
                    Some("jpg") | Some("jpeg") | Some("png") | Some("webp")
                );
                if !ext_ok { continue; }
                let Some(fstem) = path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()) else {
                    continue;
                };
                let matched = if kind == "backdrop" {
                    matches!(fstem.as_str(), "fanart" | "backdrop" | "art" | "background")
                } else {
                    matches!(fstem.as_str(), "poster" | "folder" | "cover")
                };
                if !matched { continue; }
                if let Ok(cp) = fs::canonicalize(&path) {
                    if cp.starts_with(&canon_dir) && !found.iter().any(|existing| existing == &cp) {
                        dir_matches.push(cp);
                    }
                }
            }
            dir_matches.sort();
            found.extend(dir_matches);
        }

        // 2) 剧集根目录中仅匹配本季号的 seasonXX-poster.*（严禁混入剧集根 poster.*）
        let allowed_stems: Vec<String> = if season_num == 0 {
            vec![
                "season-specials-poster".to_string(),
                "season-specials".to_string(),
                "season00-poster".to_string(),
                "season-00-poster".to_string(),
                "season00".to_string(),
            ]
        } else {
            vec![
                format!("season{season_num:02}-poster"),
                format!("season-{season_num:02}-poster"),
                format!("season{season_num}-poster"),
                format!("season-{season_num}-poster"),
                format!("season{season_num:02}"),
                format!("season-{season_num:02}"),
            ]
        };
        for dir in series_dirs {
            let Ok(canon_dir) = fs::canonicalize(&dir) else { continue };
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            let mut dir_matches: Vec<PathBuf> = Vec::new();
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() { continue; }
                let ext_ok = matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref(),
                    Some("jpg") | Some("jpeg") | Some("png") | Some("webp")
                );
                if !ext_ok { continue; }
                let Some(fstem) = path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()) else {
                    continue;
                };
                let matched = if kind == "backdrop" {
                    matches!(fstem.as_str(), "fanart" | "backdrop" | "art" | "background")
                } else {
                    allowed_stems.iter().any(|s| s == &fstem)
                };
                if !matched { continue; }
                if let Ok(cp) = fs::canonicalize(&path) {
                    if cp.starts_with(&canon_dir) && !found.iter().any(|existing| existing == &cp) {
                        dir_matches.push(cp);
                    }
                }
            }
            dir_matches.sort();
            found.extend(dir_matches);
        }

        return found
            .into_iter()
            .enumerate()
            .map(|(idx, p)| (format!("local://{kind}/{idx}"), p))
            .collect();
    }

    let mut dirs_with_stems: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for f in files {
        let fp = PathBuf::from(&f.path);
        let Some(raw_parent) = fp.parent().map(Path::to_path_buf) else {
            continue;
        };
        let parent = if is_series {
            let dir_name = raw_parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if looks_like_season_dir_name(dir_name) {
                raw_parent.parent().map(Path::to_path_buf).unwrap_or(raw_parent)
            } else {
                raw_parent
            }
        } else {
            raw_parent
        };
        let stem = if is_series {
            None
        } else {
            fp.file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
        };
        if let Some((_, stems)) = dirs_with_stems.iter_mut().find(|(d, _)| d == &parent) {
            if let Some(s) = stem {
                if !stems.contains(&s) {
                    stems.push(s);
                }
            }
        } else if dirs_with_stems.len() < 3 {
            dirs_with_stems.push((parent, stem.into_iter().collect()));
        }
    }

    for (dir, stems) in dirs_with_stems {
        let Ok(canon_dir) = fs::canonicalize(&dir) else {
            continue;
        };
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut dir_matches: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext_ok = matches!(
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref(),
                Some("jpg") | Some("jpeg") | Some("png") | Some("webp")
            );
            if !ext_ok {
                continue;
            }
            let Some(fstem) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
            else {
                continue;
            };
            let matched = if kind == "backdrop" {
                matches!(
                    fstem.as_str(),
                    "fanart" | "backdrop" | "art" | "background"
                ) || stems.iter().any(|st| {
                    fstem == format!("{st}-fanart")
                        || fstem == format!("{st}-backdrop")
                        || fstem == format!("{st}-art")
                        || fstem == format!("{st}-background")
                })
            } else {
                matches!(fstem.as_str(), "poster" | "folder" | "cover" | "show")
                    || (!is_series && fstem.starts_with("season"))
                    || stems.iter().any(|st| {
                        fstem == format!("{st}-poster")
                            || fstem == format!("{st}-cover")
                            || fstem == st.as_str()
                    })
            };
            if !matched {
                continue;
            }
            if let Ok(cp) = fs::canonicalize(&path) {
                if cp.starts_with(&canon_dir) && !found.iter().any(|existing| existing == &cp) {
                    dir_matches.push(cp);
                }
            }
        }
        dir_matches.sort();
        found.extend(dir_matches);
    }

    found
        .into_iter()
        .enumerate()
        .map(|(idx, p)| (format!("local://{kind}/{idx}"), p))
        .collect()
}

fn resolve_candidate_file_path(
    state: &AppState,
    item: &MediaItemRecord,
    key: &str,
) -> Result<(PathBuf, &'static str), (StatusCode, &'static str)> {
    let trimmed = key.trim();
    if let Some(rest) = trimmed.strip_prefix("upload://") {
        let Some((raw_kind, fname)) = rest.split_once('/') else {
            return Err((StatusCode::BAD_REQUEST, "无效的上传图片 key"));
        };
        let kind: &'static str = match raw_kind {
            "primary" => "primary",
            "backdrop" => "backdrop",
            "thumb" => "thumb",
            "logo" => "logo",
            _ => return Err((StatusCode::BAD_REQUEST, "无效的艺术图类型")),
        };
        if !is_safe_upload_filename(fname) {
            return Err((StatusCode::BAD_REQUEST, "非法的上传文件名"));
        }
        let dir = artwork_uploads_dir(&state.paths, &item.id, kind);
        let target = dir.join(fname);
        if !target.is_file() {
            return Err((StatusCode::NOT_FOUND, "已上传图片不存在"));
        }
        let canon_dir = fs::canonicalize(&dir)
            .map_err(|_| (StatusCode::NOT_FOUND, "上传目录不存在"))?;
        let canon_file = fs::canonicalize(&target)
            .map_err(|_| (StatusCode::NOT_FOUND, "图片文件不存在"))?;
        if !canon_file.starts_with(&canon_dir) {
            return Err((StatusCode::BAD_REQUEST, "非法路径访问"));
        }
        return Ok((canon_file, kind));
    }

    if let Some(rest) = trimmed.strip_prefix("local://") {
        let Some((raw_kind, idx_str)) = rest.split_once('/') else {
            return Err((StatusCode::BAD_REQUEST, "无效的本地图片 key"));
        };
        let kind: &'static str = match raw_kind {
            "primary" => "primary",
            "backdrop" => "backdrop",
            _ => return Err((StatusCode::BAD_REQUEST, "无效的艺术图类型")),
        };
        let idx = idx_str
            .parse::<usize>()
            .map_err(|_| (StatusCode::BAD_REQUEST, "无效的本地图片索引"))?;
        let list = discover_local_sidecar_artwork(state, item, kind);
        let Some((_, path)) = list.into_iter().nth(idx) else {
            return Err((StatusCode::NOT_FOUND, "本地侧载图片不存在"));
        };
        return Ok((path, kind));
    }

    Err((StatusCode::BAD_REQUEST, "不支持的候选图片 key"))
}

pub async fn upload_artwork(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let kind = query
        .get("image_type")
        .map(|s| normalize_artwork_kind(s))
        .unwrap_or("primary");
    let (dest, key, deduplicated, dims) =
        match save_uploaded_artwork_bytes(&state.paths, &item.id, kind, &body) {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
        };

    let mut imgs = item.image_paths.clone();
    let p_str = dest.to_string_lossy().to_string();
    match kind {
        "backdrop" => imgs.backdrop = Some(p_str),
        "thumb" => imgs.thumb = Some(p_str),
        "logo" => imgs.logo = Some(p_str),
        _ => imgs.primary = Some(p_str),
    }
    let lock_field = artwork_lock_field(kind);
    let locked_fields = match state
        .db
        .update_item_artwork_and_lock(&id, &imgs, lock_field, None)
    {
        Ok(lf) => lf,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    state
        .events
        .publish(crate::core::events::ServerEvent::MediaChanged {
            library_id: Some(item.library_id.clone()),
            item_id: Some(item.id.clone()),
            reason: "updated".to_string(),
        });
    Json(json!({
        "ok": true,
        "image_paths": imgs,
        "key": key,
        "deduplicated": deduplicated,
        "dimensions": format_dims(dims),
        "locked_fields": locked_fields
    }))
    .into_response()
}

pub async fn serve_artwork_candidate_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(key) = query.get("key").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 key 参数");
    };
    let (path, _) = match resolve_candidate_file_path(&state, &item, key) {
        Ok(v) => v,
        Err((st, msg)) => return json_error(st, msg),
    };
    let bytes = match fs::read(&path) {
        Ok(b) if !b.is_empty() => b,
        _ => return json_error(StatusCode::NOT_FOUND, "读取图片失败"),
    };
    let mime = image_mime_from_ext(&path);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(mime))
        .header(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        )
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=3600"),
        )
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
pub struct SelectArtworkReq {
    pub image_type: String,
    pub key: String,
}

pub(crate) async fn apply_artwork_selection_core(
    state: &AppState,
    item: &MediaItemRecord,
    raw_kind: &str,
    raw_key: &str,
) -> Result<(crate::db::ImagePaths, Vec<String>), (StatusCode, String)> {
    let kind = normalize_artwork_kind(raw_kind);
    let key = raw_key.trim();
    if key.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "缺少图片 key 或 URL".to_string()));
    }

    let chosen_path = if key.starts_with("http://") || key.starts_with("https://") {
        let (dest, _, _, _) =
            crate::api::admin_ext::download_and_store_artwork_url(state, &item.id, kind, key)
                .await?;
        dest
    } else {
        let (path, resolved_kind) = resolve_candidate_file_path(state, item, key)
            .map_err(|(st, m)| (st, m.to_string()))?;
        if resolved_kind != kind {
            return Err((StatusCode::BAD_REQUEST, "图片类型不匹配".to_string()));
        }
        path
    };

    let mut imgs = item.image_paths.clone();
    let p_str = chosen_path.to_string_lossy().to_string();
    match kind {
        "backdrop" => imgs.backdrop = Some(p_str),
        "thumb" => imgs.thumb = Some(p_str),
        "logo" => imgs.logo = Some(p_str),
        _ => imgs.primary = Some(p_str),
    }
    let locked_fields = state
        .db
        .update_item_artwork_and_lock(&item.id, &imgs, artwork_lock_field(kind), None)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    state
        .events
        .publish(crate::core::events::ServerEvent::MediaChanged {
            library_id: Some(item.library_id.clone()),
            item_id: Some(item.id.clone()),
            reason: "updated".to_string(),
        });
    Ok((imgs, locked_fields))
}

pub async fn select_artwork_candidate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<SelectArtworkReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    match apply_artwork_selection_core(&state, &item, &req.image_type, &req.key).await {
        Ok((imgs, locked_fields)) => Json(json!({
            "ok": true,
            "image_paths": imgs,
            "locked_fields": locked_fields
        }))
        .into_response(),
        Err((st, msg)) => json_error(st, &msg),
    }
}

pub async fn delete_uploaded_artwork(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(key) = query.get("key").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 key 参数");
    };
    if !key.starts_with("upload://") {
        return json_error(StatusCode::BAD_REQUEST, "仅支持删除已上传的自定义图片");
    }
    let (target_path, kind) = match resolve_candidate_file_path(&state, &item, key) {
        Ok(v) => v,
        Err((st, msg)) => return json_error(st, msg),
    };

    let mut imgs = item.image_paths.clone();
    let cleared_active = match kind {
        "backdrop" => imgs
            .backdrop
            .as_deref()
            .is_some_and(|p| canonical_eq(p, &target_path)),
        "logo" => imgs
            .logo
            .as_deref()
            .is_some_and(|p| canonical_eq(p, &target_path)),
        "thumb" => imgs
            .thumb
            .as_deref()
            .is_some_and(|p| canonical_eq(p, &target_path)),
        _ => imgs
            .primary
            .as_deref()
            .is_some_and(|p| canonical_eq(p, &target_path)),
    };
    if let Err(e) = fs::remove_file(&target_path) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("删除图片失败: {e}"));
    }
    if cleared_active {
        match kind {
            "backdrop" => imgs.backdrop = None,
            "logo" => imgs.logo = None,
            "thumb" => imgs.thumb = None,
            _ => imgs.primary = None,
        }
        if let Err(e) = state.db.update_item_image_paths_keep_lock(&id, &imgs) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
        state
            .events
            .publish(crate::core::events::ServerEvent::MediaChanged {
                library_id: Some(item.library_id.clone()),
                item_id: Some(item.id.clone()),
                reason: "updated".to_string(),
            });
    }
    Json(json!({
        "ok": true,
        "cleared_active": cleared_active,
        "image_paths": imgs
    }))
    .into_response()
}

pub(crate) fn clear_artwork_core(
    state: &AppState,
    item: &MediaItemRecord,
    raw_kind: &str,
    unlock: bool,
) -> Result<(crate::db::ImagePaths, Vec<String>), String> {
    let kind = normalize_artwork_kind(raw_kind);
    let mut imgs = item.image_paths.clone();
    match kind {
        "backdrop" => imgs.backdrop = None,
        "logo" => imgs.logo = None,
        "thumb" => imgs.thumb = None,
        _ => imgs.primary = None,
    }
    let unlock_field = if unlock { artwork_lock_field(kind) } else { None };
    let locked_fields = state
        .db
        .update_item_artwork_and_lock(&item.id, &imgs, None, unlock_field)?;
    state
        .events
        .publish(crate::core::events::ServerEvent::MediaChanged {
            library_id: Some(item.library_id.clone()),
            item_id: Some(item.id.clone()),
            reason: "updated".to_string(),
        });
    Ok((imgs, locked_fields))
}

pub async fn delete_artwork(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let kind = query
        .get("image_type")
        .map(|s| s.as_str())
        .unwrap_or("primary");
    let unlock = query
        .get("unlock")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    match clear_artwork_core(&state, &item, kind, unlock) {
        Ok((imgs, locked_fields)) => Json(json!({
            "ok": true,
            "image_paths": imgs,
            "locked_fields": locked_fields
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub(crate) async fn collect_artwork_candidates(
    state: &AppState,
    item: &MediaItemRecord,
) -> (Vec<Value>, Vec<Value>) {
    collect_artwork_candidates_with_refresh(state, item, false).await
}

fn format_plex_candidate_label(
    c: &crate::core::plex_agent::PlexArtworkCandidate,
    suffix: Option<&str>,
) -> String {
    let source_name = c.source.as_deref().and_then(|raw| {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "" => None,
            "tmdb" | "themoviedb" => Some("TMDB".to_string()),
            "tvdb" | "thetvdb" => Some("TVDB".to_string()),
            "fanart" | "fanarttv" | "fanart.tv" => Some("Fanart".to_string()),
            "gracenote" => Some("Gracenote".to_string()),
            "plex" => Some("Plex".to_string()),
            _ => Some(raw.trim().to_string()),
        }
    });
    let mut parts: Vec<String> = Vec::new();
    if let Some(ref lang) = c.language {
        if !lang.trim().is_empty() {
            parts.push(lang.trim().to_string());
        }
    }
    if let Some(src) = source_name {
        if !parts.iter().any(|p| p.eq_ignore_ascii_case(&src)) {
            parts.push(src);
        }
    }
    if parts.is_empty() {
        parts.push(match suffix {
            Some("剧集") => "剧集海报".to_string(),
            _ => "Plex".to_string(),
        });
    } else if let Some(sfx) = suffix {
        parts.push(sfx.to_string());
    }
    parts.join(" · ")
}

fn sort_tmdb_images(arr: &[Value], target_lang: &str, is_backdrop: bool) -> Vec<Value> {
    let mut ranked: Vec<(i32, f64, Value)> = arr
        .iter()
        .filter(|it| {
            it.get("file_path")
                .and_then(|x| x.as_str())
                .is_some_and(|s| !s.trim().is_empty())
        })
        .map(|it| {
            let ilang = it
                .get("iso_639_1")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let prio = if is_backdrop {
                if ilang.is_empty() {
                    0
                } else if ilang == target_lang {
                    1
                } else if ilang == "en" {
                    2
                } else {
                    3
                }
            } else if !ilang.is_empty() && ilang == target_lang {
                0
            } else if ilang.is_empty() {
                1
            } else if ilang == "en" {
                2
            } else {
                3
            };
            let va = it.get("vote_average").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let vc = it.get("vote_count").and_then(|x| x.as_u64()).unwrap_or(0).max(1) as f64;
            let score = va * vc.ln_1p();
            (prio, -score, it.clone())
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    ranked.into_iter().map(|(_, _, v)| v).collect()
}

pub(crate) async fn collect_artwork_candidates_with_refresh(
    state: &AppState,
    item: &MediaItemRecord,
    bypass_cache: bool,
) -> (Vec<Value>, Vec<Value>) {
    let mut posters: Vec<Value> = Vec::new();
    let mut backdrops: Vec<Value> = Vec::new();

    let mut matched_current_poster = false;
    let mut matched_current_backdrop = false;
    let active_poster = item.image_paths.primary.as_deref();
    let active_backdrop = item.image_paths.backdrop.as_deref();

    // 1) 已上传持久化图片（按修改时间倒序，支持切换与删除）
    for (kind, out, active, matched_flag) in [
        ("primary", &mut posters, active_poster, &mut matched_current_poster),
        ("backdrop", &mut backdrops, active_backdrop, &mut matched_current_backdrop),
    ] {
        for (key, path, _) in list_uploaded_artwork_files(&state.paths, &item.id, kind) {
            let selected = active.is_some_and(|a| canonical_eq(a, &path));
            if selected {
                *matched_flag = true;
            }
            let dims = format_dims(image::image_dimensions(&path).ok());
            out.push(json!({
                "key": key,
                "source": "upload",
                "label": "已上传",
                "url": format!(
                    "/api/admin/media/{}/artwork/file?key={}",
                    urlencoding::encode(&item.id),
                    urlencoding::encode(&key)
                ),
                "apply_url": key,
                "selected": selected,
                "deletable": true,
                "dimensions": dims,
                "language": Value::Null
            }));
        }
    }

    // 2) 本地媒体目录侧载图片（只读扫描）
    for (kind, out, active, matched_flag) in [
        ("primary", &mut posters, active_poster, &mut matched_current_poster),
        ("backdrop", &mut backdrops, active_backdrop, &mut matched_current_backdrop),
    ] {
        for (key, path) in discover_local_sidecar_artwork(state, item, kind) {
            let selected = active.is_some_and(|a| canonical_eq(a, &path));
            if selected {
                *matched_flag = true;
            }
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("本地图片");
            let dims = format_dims(image::image_dimensions(&path).ok());
            out.push(json!({
                "key": key,
                "source": "local",
                "label": fname,
                "url": format!(
                    "/api/admin/media/{}/artwork/file?key={}",
                    urlencoding::encode(&item.id),
                    urlencoding::encode(&key)
                ),
                "apply_url": key,
                "selected": selected,
                "deletable": false,
                "dimensions": dims,
                "language": Value::Null
            }));
        }
    }

    // 3) 若当前生效图未被上传库或本地侧载图命中，前置插入“当前海报/当前背景图”避免重复
    if let Some(cur_p) = active_poster {
        if !matched_current_poster {
            let dims = format_dims(image::image_dimensions(cur_p).ok());
            posters.insert(
                0,
                json!({
                    "key": "current://primary",
                    "source": "current",
                    "label": "当前海报",
                    "url": format!("/Items/{}/Images/Primary?v={}", item.id, item.updated_at),
                    "apply_url": Value::Null,
                    "selected": true,
                    "deletable": false,
                    "dimensions": dims,
                    "language": Value::Null
                }),
            );
        }
    }
    if let Some(cur_b) = active_backdrop {
        if !matched_current_backdrop {
            let dims = format_dims(image::image_dimensions(cur_b).ok());
            backdrops.insert(
                0,
                json!({
                    "key": "current://backdrop",
                    "source": "current",
                    "label": "当前背景图",
                    "url": format!("/Items/{}/Images/Backdrop?v={}", item.id, item.updated_at),
                    "apply_url": Value::Null,
                    "selected": true,
                    "deletable": false,
                    "dimensions": dims,
                    "language": Value::Null
                }),
            );
        }
    }

    // 4) 优先拉取 Plex 默认刮削服务全量候选图（支持 Season：季专属 + 父剧集候选池）
    let settings = state.db.get_settings().unwrap_or_default();
    let parent_series = if item.item_type == "Season" {
        item.series_id
            .as_deref()
            .or(item.parent_id.as_deref())
            .and_then(|sid| state.db.get_media_item(sid).ok().flatten())
    } else {
        None
    };
    let lib_opt = state.db.get_library(&item.library_id).ok().flatten();
    let machine_id = state.db.get_or_create_machine_id();
    let effective_prefs = parent_series
        .as_ref()
        .map(|s| &s.item_prefs)
        .unwrap_or(&item.item_prefs);
    let plex_client_opt = crate::core::plex_agent::PlexAgentClient::from_settings(
        &settings,
        lib_opt.as_ref(),
        Some(effective_prefs),
        &machine_id,
    );
    let mut seen_poster_keys: std::collections::HashSet<String> = posters
        .iter()
        .filter_map(|v| v.get("key").and_then(|k| k.as_str()).map(str::to_string))
        .collect();
    let mut seen_backdrop_keys: std::collections::HashSet<String> = backdrops
        .iter()
        .filter_map(|v| v.get("key").and_then(|k| k.as_str()).map(str::to_string))
        .collect();
    let push_unique = |list: &mut Vec<Value>, seen: &mut std::collections::HashSet<String>, entry: Value| {
        let key_opt = entry.get("key").and_then(|k| k.as_str()).map(str::to_string);
        if let Some(k) = key_opt {
            if seen.insert(k) {
                list.push(entry);
            }
        } else {
            list.push(entry);
        }
    };

    let push_plex_candidate = |list: &mut Vec<Value>,
                               seen: &mut std::collections::HashSet<String>,
                               c: crate::core::plex_agent::PlexArtworkCandidate,
                               suffix: Option<&str>| {
        let lbl = format_plex_candidate_label(&c, suffix);
        let thumb = c.preview_url.clone().unwrap_or_else(|| c.url.clone());
        let dims = c.width.zip(c.height).map(|(w, h)| format!("{w}×{h}"));
        let entry = json!({
            "key": c.url,
            "source": "plex",
            "label": lbl,
            "url": thumb,
            "apply_url": c.url,
            "selected": false,
            "deletable": false,
            "dimensions": dims,
            "language": c.language
        });
        push_unique(list, seen, entry);
    };

    let item_plex_guid = item.plex_guid.as_deref().or_else(|| {
        item.tmdb_id
            .as_deref()
            .filter(|id| crate::core::plex_agent::is_plex_id(id))
    });
    let series_plex_guid = parent_series.as_ref().and_then(|s| {
        s.plex_guid.as_deref().or_else(|| {
            s.tmdb_id
                .as_deref()
                .filter(|id| crate::core::plex_agent::is_plex_id(id))
        })
    });

    if let Some(pc) = plex_client_opt {
        if item.item_type == "Season" {
            let mut season_guid_opt = item_plex_guid.map(str::to_string);
            if season_guid_opt.is_none() {
                if let Some(sn) = item.season_number {
                    if let Some((_, show_key)) = series_plex_guid
                        .and_then(crate::core::plex_agent::parse_plex_id)
                    {
                        if let Ok(skey) = pc.resolve_season_rating_key(&show_key, sn).await {
                            season_guid_opt = Some(format!("plex://season/{skey}"));
                        }
                    }
                }
            }
            if let Some(ref sguid) = season_guid_opt {
                if let Ok((p_list, b_list)) =
                    pc.fetch_artwork_candidates_with_refresh(sguid, bypass_cache).await
                {
                    for c in p_list {
                        push_plex_candidate(&mut posters, &mut seen_poster_keys, c, None);
                    }
                    for c in b_list {
                        push_plex_candidate(&mut backdrops, &mut seen_backdrop_keys, c, None);
                    }
                }
            }
            if let Some(series_guid) = series_plex_guid {
                if let Ok((p_list, b_list)) =
                    pc.fetch_artwork_candidates_with_refresh(series_guid, bypass_cache).await
                {
                    for c in p_list {
                        push_plex_candidate(&mut posters, &mut seen_poster_keys, c, Some("剧集"));
                    }
                    for c in b_list {
                        push_plex_candidate(&mut backdrops, &mut seen_backdrop_keys, c, None);
                    }
                }
            }
        } else if let Some(pguid) = item_plex_guid {
            if let Ok((p_list, b_list)) =
                pc.fetch_artwork_candidates_with_refresh(pguid, bypass_cache).await
            {
                for c in p_list {
                    push_plex_candidate(&mut posters, &mut seen_poster_keys, c, None);
                }
                for c in b_list {
                    push_plex_candidate(&mut backdrops, &mut seen_backdrop_keys, c, None);
                }
            }
        }
    }

    // 5) 若已配置 TMDB API Key 且条目（或父剧集）已匹配数字 TMDB ID，拉取候选图（Season 同时拉季专属与剧集候选）
    let tmdb_target_id = if item.item_type == "Season" {
        parent_series
            .as_ref()
            .and_then(|s| s.tmdb_id.as_deref())
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
    } else {
        item.tmdb_id
            .as_deref()
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
    };
    if let (Some(ref api_key), Some(tid)) = (
        (!settings.tmdb_api_key.trim().is_empty()).then_some(settings.tmdb_api_key.trim()),
        tmdb_target_id,
    ) {
        let base = settings.tmdb_api_base.trim().trim_end_matches('/');
        let img_base = settings.tmdb_image_base.trim().trim_end_matches('/');
        let img_prefix = if img_base.ends_with("/t/p") {
            img_base.to_string()
        } else {
            format!("{img_base}/t/p")
        };
        if let Ok(client) = crate::core::net_guard::build_http_client(
            10,
            &settings.http_proxy,
            reqwest::redirect::Policy::limited(3),
            None,
        ) {
            let target_lang = settings
                .language
                .split('-')
                .next()
                .unwrap_or("zh")
                .to_ascii_lowercase();
            // Season 专属海报候选
            if item.item_type == "Season" {
                if let Some(sn) = item.season_number {
                    let season_url = if base.ends_with("/3") {
                        format!("{base}/tv/{tid}/season/{sn}/images?api_key={api_key}")
                    } else {
                        format!("{base}/3/tv/{tid}/season/{sn}/images?api_key={api_key}")
                    };
                    if let Ok(resp) = client.get(&season_url).send().await {
                        if let Ok(v) = resp.json::<Value>().await {
                            if let Some(arr) = v.get("posters").and_then(|x| x.as_array()) {
                                for p in sort_tmdb_images(arr, &target_lang, false).into_iter().take(48) {
                                    if let Some(fp) = p.get("file_path").and_then(|x| x.as_str()) {
                                        let full = format!("{img_prefix}/original{fp}");
                                        let thumb = format!("{img_prefix}/w342{fp}");
                                        let lang = p.get("iso_639_1").and_then(|x| x.as_str());
                                        let w = p.get("width").and_then(|x| x.as_u64());
                                        let h = p.get("height").and_then(|x| x.as_u64());
                                        let dims = w.zip(h).map(|(ww, hh)| format!("{ww}×{hh}"));
                                        push_unique(
                                            &mut posters,
                                            &mut seen_poster_keys,
                                            json!({
                                                "key": full,
                                                "source": "tmdb",
                                                "label": lang.unwrap_or("无文字"),
                                                "url": thumb,
                                                "apply_url": full,
                                                "selected": false,
                                                "deletable": false,
                                                "dimensions": dims,
                                                "language": lang
                                            }),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let endpoint = if item.item_type == "Series" || item.item_type == "Season" {
                "tv"
            } else {
                "movie"
            };
            let api_url = if base.ends_with("/3") {
                format!("{base}/{endpoint}/{tid}/images?api_key={api_key}")
            } else {
                format!("{base}/3/{endpoint}/{tid}/images?api_key={api_key}")
            };
            if let Ok(resp) = client.get(&api_url).send().await {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(arr) = v.get("posters").and_then(|x| x.as_array()) {
                        for p in sort_tmdb_images(arr, &target_lang, false).into_iter().take(48) {
                            if let Some(fp) = p.get("file_path").and_then(|x| x.as_str()) {
                                let full = format!("{img_prefix}/original{fp}");
                                let thumb = format!("{img_prefix}/w342{fp}");
                                let lang = p.get("iso_639_1").and_then(|x| x.as_str());
                                let w = p.get("width").and_then(|x| x.as_u64());
                                let h = p.get("height").and_then(|x| x.as_u64());
                                let dims = w.zip(h).map(|(ww, hh)| format!("{ww}×{hh}"));
                                let lbl = if item.item_type == "Season" {
                                    match lang {
                                        Some(l) => format!("{l} · 剧集"),
                                        None => "无文字 · 剧集".to_string(),
                                    }
                                } else {
                                    lang.unwrap_or("无文字").to_string()
                                };
                                push_unique(
                                    &mut posters,
                                    &mut seen_poster_keys,
                                    json!({
                                        "key": full,
                                        "source": "tmdb",
                                        "label": lbl,
                                        "url": thumb,
                                        "apply_url": full,
                                        "selected": false,
                                        "deletable": false,
                                        "dimensions": dims,
                                        "language": lang
                                    }),
                                );
                            }
                        }
                    }
                    if let Some(arr) = v.get("backdrops").and_then(|x| x.as_array()) {
                        for b in sort_tmdb_images(arr, &target_lang, true).into_iter().take(48) {
                            if let Some(fp) = b.get("file_path").and_then(|x| x.as_str()) {
                                let full = format!("{img_prefix}/original{fp}");
                                let thumb = format!("{img_prefix}/w780{fp}");
                                let lang = b.get("iso_639_1").and_then(|x| x.as_str());
                                let w = b.get("width").and_then(|x| x.as_u64());
                                let h = b.get("height").and_then(|x| x.as_u64());
                                let dims = w.zip(h).map(|(ww, hh)| format!("{ww}×{hh}"));
                                push_unique(
                                    &mut backdrops,
                                    &mut seen_backdrop_keys,
                                    json!({
                                        "key": full,
                                        "source": "tmdb",
                                        "label": lang.unwrap_or("无文字"),
                                        "url": thumb,
                                        "apply_url": full,
                                        "selected": false,
                                        "deletable": false,
                                        "dimensions": dims,
                                        "language": lang
                                    }),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    (posters, backdrops)
}

pub async fn artwork_candidates(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let refresh = query
        .get("refresh")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let (posters, backdrops) = collect_artwork_candidates_with_refresh(&state, &item, refresh).await;
    Json(json!({ "posters": posters, "backdrops": backdrops })).into_response()
}

// ---------- Single-Media Actions ----------

pub async fn refresh_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match scanner::refresh_single_item(&state.db, &state.paths, &id).await {
        Ok(item) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(item.library_id.clone()),
                    item_id: Some(item.id.clone()),
                    reason: "refreshed".to_string(),
                });
            Json(item).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn analyze_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let lib_id = state
        .db
        .get_media_item(&id)
        .ok()
        .flatten()
        .map(|it| it.library_id);
    match scanner::analyze_single_item(&state.db, &state.probe, &id).await {
        Ok(n) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: lib_id,
                    item_id: Some(id),
                    reason: "analyzed".to_string(),
                });
            Json(json!({ "ok": true, "analyzed_files": n })).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn split_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let lib_id = state
        .db
        .get_media_item(&id)
        .ok()
        .flatten()
        .map(|it| it.library_id);
    match state.db.split_media_item(&id) {
        Ok(created) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: lib_id,
                    item_id: Some(id),
                    reason: "updated".to_string(),
                });
            Json(json!({ "ok": true, "created": created })).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
pub struct MergeReq {
    pub item_ids: Vec<String>,
}

pub async fn merge_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<MergeReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.merge_media_items(&id, &req.item_ids) {
        Ok(primary) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(primary.library_id.clone()),
                    item_id: Some(primary.id.clone()),
                    reason: "updated".to_string(),
                });
            Json(json!({ "ok": true, "item": primary })).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn delete_media_file(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let delete_disk = query
        .get("delete_file")
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false);
    let settings = state.db.get_settings().unwrap_or_default();
    if delete_disk && !settings.allow_media_deletion {
        return json_error(
            StatusCode::FORBIDDEN,
            "当前全局设置未开启「允许从磁盘删除媒体文件」",
        );
    }
    let roots = if delete_disk {
        canonical_roots_for_library(&state, &item.library_id)
    } else {
        Vec::new()
    };
    let (removed_path, item_deleted) = match state.db.delete_media_file(&id, &file_id) {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let Some(path_str) = removed_path else {
        return json_error(StatusCode::NOT_FOUND, "版本文件不存在");
    };
    let mut disk_removed = false;
    if delete_disk {
        let p = Path::new(&path_str);
        if is_within_roots(p, &roots) && fs::remove_file(p).is_ok() {
            disk_removed = true;
        }
    }
    state
        .events
        .publish(crate::core::events::ServerEvent::MediaChanged {
            library_id: Some(item.library_id.clone()),
            item_id: Some(item.id.clone()),
            reason: "deleted".to_string(),
        });
    Json(json!({
        "ok": true,
        "item_deleted": item_deleted,
        "file_removed": disk_removed
    }))
    .into_response()
}

pub async fn download_media_file(
    State(state): State<AppState>,
    AxumPath((id, file_id)): AxumPath<(String, String)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let ticket_ok = if let Some(ticket) = query.get("ticket").filter(|s| !s.trim().is_empty()) {
        let scope = format!("media_file:{id}:{file_id}");
        if !state.download_tickets.consume(ticket, &scope) {
            return json_error(StatusCode::UNAUTHORIZED, "下载票据无效或已过期，请重新点击下载");
        }
        true
    } else {
        false
    };
    if !ticket_ok {
        let user = match require_user(&state, &headers, &query) {
            Ok(u) => u,
            Err(r) => return r,
        };
        if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权下载该媒体文件");
        }
    }
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let path = Path::new(&file.path);
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("video.mp4");
    stream::serve_file_download(path, filename, &method, &headers).await
}

pub async fn mark_watched_tree(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.mark_item_tree_played(&user.id, &id, true) {
        Ok(n) => Json(json!({ "ok": true, "updated": n })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn unmark_watched_tree(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.mark_item_tree_played(&user.id, &id, false) {
        Ok(n) => Json(json!({ "ok": true, "updated": n })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn reset_progress(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.reset_item_progress(&user.id, &id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn item_history(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let history_filter = if user.is_admin {
        None
    } else {
        Some(user.id.as_str())
    };
    match state.db.list_item_playback_history(&id, history_filter, 50) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn item_xml(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let node = crate::api::plex::routes::build_item_xml_node(&state, &user.id, &item, true);
    let container = PlexNode::new("MediaContainer")
        .int("size", 1)
        .str("identifier", "com.plexapp.plugins.library")
        .child(node);
    let xml = container.to_xml_doc();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
        .body(axum::body::Body::from(xml))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
pub struct BatchMediaReq {
    pub action: String,
    pub item_ids: Vec<String>,
    pub target_id: Option<String>,
    #[serde(default)]
    pub delete_files: bool,
}

pub async fn batch_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<BatchMediaReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if req.item_ids.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "未选择任何条目");
    }
    let mut processed = 0usize;
    let action = req.action.as_str();
    match action {
        "mark_played" | "mark_unplayed" => {
            let played = action == "mark_played";
            for iid in &req.item_ids {
                if acl::can_access_item(&state.db, &user, iid).unwrap_or(false)
                    && state.db.mark_item_tree_played(&user.id, iid, played).is_ok()
                {
                    processed += 1;
                }
            }
        }
        "add_playlist" => {
            let Some(ref pid) = req.target_id else {
                return json_error(StatusCode::BAD_REQUEST, "缺少目标播放列表 ID");
            };
            let Some(pl) = state.db.get_playlist(pid).ok().flatten() else {
                return json_error(StatusCode::NOT_FOUND, "目标播放列表不存在");
            };
            if !acl::can_modify_playlist(&user, &pl) {
                return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
            }
            for iid in &req.item_ids {
                if acl::can_access_item(&state.db, &user, iid).unwrap_or(false)
                    && state.db.add_playlist_items(pid, std::slice::from_ref(iid)).is_ok()
                {
                    processed += 1;
                }
            }
        }
        "add_collection" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            let Some(ref cid) = req.target_id else {
                return json_error(StatusCode::BAD_REQUEST, "缺少目标合集 ID");
            };
            for iid in &req.item_ids {
                if state.db.add_item_to_collection(cid, iid).is_ok() {
                    processed += 1;
                }
            }
        }
        "refresh" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            if req.item_ids.len() > 5 {
                let ids = req.item_ids.clone();
                let total = ids.len() as i64;
                let job_id = format!("batch-refresh-{}", uuid::Uuid::new_v4().simple());
                let db_c = state.db.clone();
                let paths_c = state.paths.clone();
                let ev_c = state.events.clone();
                let jid_c = job_id.clone();
                tokio::spawn(async move {
                    let ctrl = ev_c.register_job_control(&jid_c);
                    let mut ok_cnt = 0i64;
                    let mut stopped = false;
                    for (idx, iid) in ids.iter().enumerate() {
                        if ctrl.is_stopped() || !ctrl.wait_if_paused().await {
                            stopped = true;
                            break;
                        }
                        if scanner::refresh_single_item(&db_c, &paths_c, iid)
                            .await
                            .is_ok()
                        {
                            ok_cnt += 1;
                        }
                        ev_c.publish(crate::core::events::ServerEvent::JobUpdate {
                            job_id: jid_c.clone(),
                            job_type: "library.refresh".to_string(),
                            library_id: None,
                            status: "running".to_string(),
                            processed: (idx + 1) as i64,
                            total,
                            detail: Some(format!("批量刷新元数据 ({}/{})", idx + 1, total)),
                        });
                    }
                    ev_c.publish(crate::core::events::ServerEvent::JobUpdate {
                        job_id: jid_c,
                        job_type: "library.refresh".to_string(),
                        library_id: None,
                        status: if stopped { "stopped" } else { "completed" }.to_string(),
                        processed: ok_cnt,
                        total,
                        detail: Some(format!("批量刷新完成：成功 {ok_cnt} / {total}")),
                    });
                    ev_c.publish(crate::core::events::ServerEvent::LibraryUpdated {
                        library_id: None,
                    });
                });
                return Json(json!({
                    "ok": true,
                    "action": action,
                    "queued": true,
                    "job_id": job_id,
                    "processed": 0,
                    "total": req.item_ids.len()
                }))
                .into_response();
            }
            for iid in &req.item_ids {
                if scanner::refresh_single_item(&state.db, &state.paths, iid)
                    .await
                    .is_ok()
                {
                    processed += 1;
                }
            }
        }
        "analyze" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            if req.item_ids.len() > 5 {
                let ids = req.item_ids.clone();
                let total = ids.len() as i64;
                let job_id = format!("batch-analyze-{}", uuid::Uuid::new_v4().simple());
                let db_c = state.db.clone();
                let probe_c = state.probe.clone();
                let ev_c = state.events.clone();
                let jid_c = job_id.clone();
                tokio::spawn(async move {
                    let ctrl = ev_c.register_job_control(&jid_c);
                    let mut ok_cnt = 0i64;
                    let mut stopped = false;
                    for (idx, iid) in ids.iter().enumerate() {
                        if ctrl.is_stopped() || !ctrl.wait_if_paused().await {
                            stopped = true;
                            break;
                        }
                        if scanner::analyze_single_item(&db_c, &probe_c, iid)
                            .await
                            .is_ok()
                        {
                            ok_cnt += 1;
                        }
                        ev_c.publish(crate::core::events::ServerEvent::JobUpdate {
                            job_id: jid_c.clone(),
                            job_type: "library.analyze".to_string(),
                            library_id: None,
                            status: "running".to_string(),
                            processed: (idx + 1) as i64,
                            total,
                            detail: Some(format!("批量分析媒体 ({}/{})", idx + 1, total)),
                        });
                    }
                    ev_c.publish(crate::core::events::ServerEvent::JobUpdate {
                        job_id: jid_c,
                        job_type: "library.analyze".to_string(),
                        library_id: None,
                        status: if stopped { "stopped" } else { "completed" }.to_string(),
                        processed: ok_cnt,
                        total,
                        detail: Some(format!("批量分析完成：成功 {ok_cnt} / {total}")),
                    });
                });
                return Json(json!({
                    "ok": true,
                    "action": action,
                    "queued": true,
                    "job_id": job_id,
                    "processed": 0,
                    "total": req.item_ids.len()
                }))
                .into_response();
            }
            for iid in &req.item_ids {
                if scanner::analyze_single_item(&state.db, &state.probe, iid)
                    .await
                    .is_ok()
                {
                    processed += 1;
                }
            }
        }
        "merge" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            if req.item_ids.len() < 2 {
                return json_error(StatusCode::BAD_REQUEST, "至少需要选择 2 个条目进行合并");
            }
            let primary = &req.item_ids[0];
            let sources = &req.item_ids[1..];
            match state.db.merge_media_items(primary, sources) {
                Ok(it) => {
                    state
                        .events
                        .publish(crate::core::events::ServerEvent::MediaChanged {
                            library_id: Some(it.library_id.clone()),
                            item_id: Some(it.id.clone()),
                            reason: "merge".to_string(),
                        });
                    return Json(json!({ "ok": true, "processed": req.item_ids.len(), "item": it }))
                        .into_response()
                }
                Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
            }
        }
        "delete" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            let settings = state.db.get_settings().unwrap_or_default();
            if req.delete_files && !settings.allow_media_deletion {
                return json_error(
                    StatusCode::FORBIDDEN,
                    "当前全局设置未开启「允许从磁盘删除媒体文件」",
                );
            }
            for iid in &req.item_ids {
                let roots = if req.delete_files {
                    state
                        .db
                        .get_media_item(iid)
                        .ok()
                        .flatten()
                        .map(|it| canonical_roots_for_library(&state, &it.library_id))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if let Ok(paths) = state.db.delete_media_item(iid) {
                    if req.delete_files {
                        for rp in paths {
                            let p = Path::new(&rp);
                            if is_within_roots(p, &roots) {
                                let _ = fs::remove_file(p);
                            }
                        }
                    }
                    processed += 1;
                }
            }
        }
        _ => return json_error(StatusCode::BAD_REQUEST, "不支持的批量操作"),
    }
    if processed > 0
        && matches!(
            action,
            "refresh" | "analyze" | "delete" | "add_collection" | "mark_played" | "mark_unplayed"
        )
    {
        state
            .events
            .publish(crate::core::events::ServerEvent::MediaChanged {
                library_id: None,
                item_id: None,
                reason: action.to_string(),
            });
    }
    Json(json!({ "ok": true, "processed": processed })).into_response()
}

pub async fn get_tmdb_episode_groups(
    State(state): State<AppState>,
    AxumPath(tmdb_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let clean_id = tmdb_id.trim();
    if clean_id.is_empty() || !clean_id.bytes().all(|b| b.is_ascii_digit()) {
        return json_error(StatusCode::BAD_REQUEST, "无效的 TMDB 剧集 ID");
    }
    let settings = state.db.get_settings().unwrap_or_default();
    let Some(client) = crate::core::tmdb::TmdbClient::from_settings(&settings) else {
        return json_error(StatusCode::BAD_REQUEST, "请先在系统设置中配置 TMDB API Key");
    };
    match client.fetch_tv_episode_groups(clean_id).await {
        Ok(groups) => Json(groups).into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
    }
}
