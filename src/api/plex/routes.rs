use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use image::imageops::FilterType;
use image::ImageFormat;

use crate::api::plex::require_plex_user;
use crate::api::plex::xml::{media_container, respond, PlexNode};
use crate::api::stream::serve_file_with_range;
use crate::api::{json_error, AppState, SERVER_VERSION};
use crate::auth::{self, acl};
use crate::core::scanner;
use crate::db::{CollectionRecord, ItemQuery, LibraryRecord, MediaItemRecord, PlaylistRecord};

fn plex_type_and_tag(item_type: &str) -> (&'static str, &'static str) {
    match item_type {
        "Movie" => ("movie", "Video"),
        "Series" => ("show", "Directory"),
        "Season" => ("season", "Directory"),
        "Episode" => ("episode", "Video"),
        _ => ("movie", "Video"),
    }
}

fn plex_section_type(collection_type: &str) -> &'static str {
    if collection_type == "tvshows" {
        "show"
    } else {
        "movie"
    }
}

fn pagination(headers: &HeaderMap, query: &HashMap<String, String>) -> (usize, usize) {
    let start = headers
        .get("x-plex-container-start")
        .and_then(|v| v.to_str().ok())
        .or_else(|| query.get("X-Plex-Container-Start").map(|s| s.as_str()))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let size = headers
        .get("x-plex-container-size")
        .and_then(|v| v.to_str().ok())
        .or_else(|| query.get("X-Plex-Container-Size").map(|s| s.as_str()))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    (start, size)
}

fn section_node(lib: &LibraryRecord) -> PlexNode {
    PlexNode::new("Directory")
        .str("key", &lib.id)
        .str("type", plex_section_type(&lib.collection_type))
        .str("title", &lib.name)
        .str("agent", "tv.plex.agents.movie")
        .str("scanner", "QnapInfuse")
        .str("language", "zh-CN")
        .str("uuid", &lib.id)
        .bool("refreshing", false)
        .child(PlexNode::new("Location").str("id", &lib.id).str("path", lib.paths.first().cloned().unwrap_or_default()))
}

fn collection_node(col: &CollectionRecord) -> PlexNode {
    PlexNode::new("Directory")
        .str("ratingKey", &col.id)
        .str("key", format!("/library/collections/{}/children", col.id))
        .str("type", "collection")
        .str("title", &col.name)
        .opt_str("summary", col.overview.as_deref())
        .int("childCount", col.item_count)
        .opt_str(
            "thumb",
            col.poster_path
                .as_ref()
                .map(|_| format!("/library/metadata/{}/thumb", col.id)),
        )
}

fn playlist_node(pl: &PlaylistRecord) -> PlexNode {
    PlexNode::new("Playlist")
        .str("ratingKey", &pl.id)
        .str("key", format!("/playlists/{}/items", pl.id))
        .str("type", "playlist")
        .str("title", &pl.name)
        .opt_str("summary", pl.summary.as_deref())
        .str("playlistType", &pl.playlist_type)
        .int("leafCount", pl.item_count)
        .bool("smart", false)
}

fn item_node(state: &AppState, user_id: &str, item: &MediaItemRecord, include_media: bool) -> PlexNode {
    let (ptype, tag) = plex_type_and_tag(&item.item_type);
    let ud = state
        .db
        .get_user_item_data(user_id, &item.id)
        .unwrap_or_default();
    let duration_ms = item.runtime_ticks.map(|t| t / 10_000);
    let view_offset_ms = ud.position_ticks / 10_000;

    let mut node = PlexNode::new(tag)
        .str("ratingKey", &item.id)
        .str("key", format!("/library/metadata/{}", item.id))
        .str("guid", format!("local://{}", item.id))
        .str("type", ptype)
        .str("title", &item.title)
        .opt_str("originalTitle", item.original_title.as_deref())
        .opt_str("summary", item.overview.as_deref())
        .opt_int("year", item.year.map(|y| y as i64))
        .opt_float("rating", item.rating)
        .opt_int("duration", duration_ms)
        .opt_str("originallyAvailableAt", item.premiere_date.as_deref())
        .str("librarySectionID", &item.library_id)
        .int("viewCount", ud.play_count as i64)
        .opt_int("index", item.episode_number.or(item.season_number).map(|n| n as i64))
        .opt_int("parentIndex", if item.item_type == "Episode" { item.season_number.map(|n| n as i64) } else { None })
        .opt_str("parentRatingKey", item.parent_id.as_deref())
        .opt_str("grandparentRatingKey", item.series_id.as_deref());

    if view_offset_ms > 0 && !ud.played {
        node = node.int("viewOffset", view_offset_ms);
    }
    if item.image_paths.primary.is_some() || item.image_paths.thumb.is_some() || item.series_id.is_some() {
        node = node.str("thumb", format!("/library/metadata/{}/thumb", item.id));
    }
    if item.image_paths.backdrop.is_some() || item.series_id.is_some() {
        node = node.str("art", format!("/library/metadata/{}/art", item.id));
    }

    if item.item_type == "Episode" {
        if let Some(sid) = &item.series_id {
            if let Ok(Some(series)) = state.db.get_media_item(sid) {
                node = node.str("grandparentTitle", &series.title);
            }
        }
    }

    for g in &item.genres {
        node = node.child(PlexNode::new("Genre").str("tag", g));
    }

    if include_media && matches!(item.item_type.as_str(), "Movie" | "Episode") {
        if let Ok(files) = state.db.list_media_files_for_item(&item.id) {
            for f in files {
                let mut media = PlexNode::new("Media")
                    .str("id", &f.id)
                    .str("container", &f.container)
                    .opt_int("duration", f.duration_ms.or(duration_ms))
                    .opt_int("bitrate", f.bitrate.map(|b| b / 1000))
                    .opt_int("width", f.width.map(|w| w as i64))
                    .opt_int("height", f.height.map(|h| h as i64))
                    .opt_str("videoCodec", f.video_codec.as_deref())
                    .opt_str("audioCodec", f.audio_codec.as_deref())
                    .bool("selected", true);

                let part_key = format!(
                    "/library/parts/{}/{}/file.{}",
                    f.id, f.mtime_ms, f.container
                );
                let mut part = PlexNode::new("Part")
                    .str("id", &f.id)
                    .str("key", part_key)
                    .str("file", &f.path)
                    .str("container", &f.container)
                    .int("size", f.size)
                    .opt_int("duration", f.duration_ms.or(duration_ms));

                if let Ok(streams) = state.db.list_streams_for_file(&f.id) {
                    for s in streams {
                        let st_type = match s.stream_type.as_str() {
                            "Video" => 1,
                            "Audio" => 2,
                            "Subtitle" => 3,
                            _ => 0,
                        };
                        let snode = PlexNode::new("Stream")
                            .int("id", s.stream_index as i64)
                            .int("streamType", st_type)
                            .opt_str("codec", s.codec.as_deref())
                            .opt_str("language", s.language.as_deref())
                            .opt_str("title", s.title.as_deref())
                            .opt_int("width", s.width.map(|v| v as i64))
                            .opt_int("height", s.height.map(|v| v as i64))
                            .opt_int("bitDepth", s.bit_depth.map(|v| v as i64))
                            .opt_str("colorTrc", s.color_transfer.as_deref())
                            .opt_str("colorPrimaries", s.color_primaries.as_deref())
                            .opt_int("channels", s.channels.map(|v| v as i64))
                            .opt_str("audioChannelLayout", s.channel_layout.as_deref())
                            .opt_str("profile", s.profile.as_deref())
                            .bool("default", s.is_default)
                            .bool("forced", s.is_forced);
                        part = part.child(snode);
                    }
                }
                if let Ok(subs) = state.db.list_subtitles_for_file(&f.id) {
                    for sub in subs {
                        let snode = PlexNode::new("Stream")
                            .int("id", sub.sub_index as i64)
                            .int("streamType", 3)
                            .str("codec", &sub.format)
                            .opt_str("language", sub.language.as_deref())
                            .opt_str("title", sub.title.as_deref())
                            .bool("default", sub.is_default)
                            .bool("forced", sub.is_forced)
                            .str(
                                "key",
                                format!(
                                    "/api/stream/subtitles/{}/{}/{}.vtt",
                                    item.id, f.id, sub.sub_index
                                ),
                            );
                        part = part.child(snode);
                    }
                }
                media = media.child(part);
                node = node.child(media);
            }
        }
    }

    node
}

// ---------- Identity & Root ----------

pub async fn identity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mc = media_container(0)
        .str("apiVersion", "1.0")
        .bool("claimed", true)
        .str("machineIdentifier", &state.config.server_id)
        .str("version", SERVER_VERSION);
    respond(mc, &headers, &query)
}

pub async fn server_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mc = media_container(2)
        .str("friendlyName", &state.config.server_name)
        .str("machineIdentifier", &state.config.server_id)
        .str("version", SERVER_VERSION)
        .str("platform", "Linux")
        .bool("claimed", true)
        .bool("multiuser", true)
        .bool("transcoderVideo", false)
        .bool("transcoderAudio", false)
        .bool("transcoderSubtitles", false)
        .child(
            PlexNode::new("Directory")
                .int("count", 1)
                .str("key", "library")
                .str("title", "library"),
        )
        .child(
            PlexNode::new("Directory")
                .int("count", 1)
                .str("key", "playlists")
                .str("title", "playlists"),
        );
    respond(mc, &headers, &query)
}

// ---------- Library Sections ----------

pub async fn library_sections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let mc = media_container(libs.len() as i64)
        .str("title1", "Plex Library")
        .children(libs.iter().map(section_node));
    respond(mc, &headers, &query)
}

pub async fn section_all(
    State(state): State<AppState>,
    AxumPath(section_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(lib) = state.db.get_library(&section_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体库不存在");
    };
    if !acl::can_access_library(&state.db, &user, &lib.id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体库");
    }
    let (start, size) = pagination(&headers, &query);
    let types = if lib.collection_type == "tvshows" {
        vec!["Series".to_string()]
    } else {
        vec!["Movie".to_string()]
    };
    let q = ItemQuery {
        library_id: Some(lib.id.clone()),
        item_types: types,
        start_index: start,
        limit: size,
        ..Default::default()
    };
    let (items, total) = state.db.query_items(&user.id, &q).unwrap_or_default();
    let mc = media_container(items.len() as i64)
        .int("totalSize", total)
        .int("offset", start as i64)
        .str("librarySectionID", &lib.id)
        .str("librarySectionTitle", &lib.name)
        .children(items.iter().map(|i| item_node(&state, &user.id, i, true)));
    respond(mc, &headers, &query)
}

pub async fn section_refresh(
    State(state): State<AppState>,
    AxumPath(section_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let db = state.db.clone();
    let paths = state.paths.clone();
    let probe = state.probe.clone();
    let events = state.events.clone();
    tokio::spawn(async move {
        let _ = scanner::scan_library_with_probe(&db, &paths, &section_id, Some(&probe), Some(&events)).await;
    });
    StatusCode::OK.into_response()
}

pub async fn section_collections(
    State(state): State<AppState>,
    AxumPath(section_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_library(&state.db, &user, &section_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体库");
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let cols = state
        .db
        .list_collections(Some(&section_id), allowed.as_deref())
        .unwrap_or_default();
    let mc = media_container(cols.len() as i64).children(cols.iter().map(collection_node));
    respond(mc, &headers, &query)
}

pub async fn collection_children(
    State(state): State<AppState>,
    AxumPath(col_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(col) = state.db.get_collection(&col_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "合集不存在");
    };
    if let Some(lib_id) = col.library_id.as_deref() {
        if !acl::can_access_library(&state.db, &user, lib_id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该合集");
        }
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let items = state
        .db
        .list_collection_items(&col_id, allowed.as_deref())
        .unwrap_or_default();
    let mc = media_container(items.len() as i64)
        .str("title1", &col.name)
        .children(items.iter().map(|i| item_node(&state, &user.id, i, true)));
    respond(mc, &headers, &query)
}

// ---------- Metadata ----------

pub async fn metadata_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Ok(Some(col)) = state.db.get_collection(&id) {
        if let Some(lib_id) = col.library_id.as_deref() {
            if !acl::can_access_library(&state.db, &user, lib_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权访问该合集");
            }
        }
        return respond(media_container(1).child(collection_node(&col)), &headers, &query);
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "未找到该条目");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let mc = media_container(1).child(item_node(&state, &user.id, &item, true));
    respond(mc, &headers, &query)
}

pub async fn metadata_children(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "未找到该条目");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let q = if item.item_type == "Series" {
        ItemQuery {
            series_id: Some(item.id),
            item_types: vec!["Season".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            limit: 100,
            ..Default::default()
        }
    } else {
        ItemQuery {
            parent_id: Some(item.id),
            item_types: vec!["Episode".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            limit: 500,
            ..Default::default()
        }
    };
    let (children, _) = state.db.query_items(&user.id, &q).unwrap_or_default();
    let mc = media_container(children.len() as i64)
        .str("title1", &item.title)
        .children(children.iter().map(|i| item_node(&state, &user.id, i, true)));
    respond(mc, &headers, &query)
}

pub async fn metadata_thumb(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    crate::api::stream::get_item_image(
        State(state),
        AxumPath((id, "Primary".to_string())),
        method,
        headers,
    )
    .await
}

pub async fn metadata_art(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    crate::api::stream::get_item_image(
        State(state),
        AxumPath((id, "Backdrop".to_string())),
        method,
        headers,
    )
    .await
}

// ---------- Hubs & Home ----------

pub async fn recently_added(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let (_, size) = pagination(&headers, &query);
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let items = state
        .db
        .get_latest_items_for_libs(None, allowed.as_deref(), size)
        .unwrap_or_default();
    let mc = media_container(items.len() as i64)
        .children(items.iter().map(|i| item_node(&state, &user.id, i, true)));
    respond(mc, &headers, &query)
}

pub async fn continue_watching(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let (resume, _) = state
        .db
        .get_resume_items_for_libs(&user.id, allowed.as_deref(), 20)
        .unwrap_or_default();
    let next_up = state
        .db
        .get_next_up_items_for_libs(&user.id, None, allowed.as_deref(), 10)
        .unwrap_or_default();
    let mut items = resume;
    for ep in next_up {
        if !items.iter().any(|x| x.id == ep.id) {
            items.push(ep);
        }
    }
    let mc = media_container(items.len() as i64)
        .children(items.iter().map(|i| item_node(&state, &user.id, i, true)));
    respond(mc, &headers, &query)
}

pub async fn on_deck(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    continue_watching(State(state), headers, Query(query)).await
}

pub async fn hubs_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let term = query.get("query").map(|s| s.trim()).unwrap_or("");
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let q = ItemQuery {
        allowed_library_ids: allowed,
        item_types: vec!["Movie".to_string(), "Series".to_string(), "Episode".to_string()],
        search_term: if term.is_empty() { None } else { Some(term.to_string()) },
        limit: 50,
        ..Default::default()
    };
    let (items, _) = state.db.query_items(&user.id, &q).unwrap_or_default();
    let hub = PlexNode::new("Hub")
        .str("type", "mixed")
        .str("title", "搜索结果")
        .int("size", items.len() as i64)
        .children(items.iter().map(|i| item_node(&state, &user.id, i, false)));
    respond(media_container(1).child(hub), &headers, &query)
}

// ---------- Playlists ----------

pub async fn playlists_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let pls = state
        .db
        .list_playlists_for_user(&user.id, user.is_admin)
        .unwrap_or_default();
    let mc = media_container(pls.len() as i64).children(pls.iter().map(playlist_node));
    respond(mc, &headers, &query)
}

pub async fn playlists_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let title = query
        .get("title")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("新播放列表");
    let ptype = query
        .get("type")
        .map(|s| s.as_str())
        .unwrap_or("video");
    match state.db.create_playlist(&user.id, title, None, ptype, false) {
        Ok(pl) => respond(media_container(1).child(playlist_node(&pl)), &headers, &query),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn playlist_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_access_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该播放列表");
    }
    respond(media_container(1).child(playlist_node(&pl)), &headers, &query)
}

pub async fn playlist_delete(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权删除该播放列表");
    }
    let _ = state.db.delete_playlist(&id);
    StatusCode::NO_CONTENT.into_response()
}

pub async fn playlist_items(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_access_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该播放列表");
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let entries = state
        .db
        .list_playlist_items(&id, allowed.as_deref())
        .unwrap_or_default();
    let mc = media_container(entries.len() as i64)
        .str("title", &pl.name)
        .children(entries.iter().map(|e| item_node(&state, &user.id, &e.item, true)));
    respond(mc, &headers, &query)
}

pub async fn playlist_add_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    // 支持 uri=server://.../library/metadata/<id> 或 itemId=<id>
    let item_id = query
        .get("itemId")
        .cloned()
        .or_else(|| {
            query.get("uri").and_then(|u| {
                u.rsplit('/').next().map(|s| s.to_string())
            })
        });
    if let Some(iid) = item_id {
        let _ = state.db.add_playlist_items(&id, &[iid]);
    }
    respond(media_container(1).child(playlist_node(&state.db.get_playlist(&id).ok().flatten().unwrap_or(pl))), &headers, &query)
}

pub async fn playlist_remove_item(
    State(state): State<AppState>,
    AxumPath((id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    let _ = state.db.remove_playlist_item(&id, &item_id);
    StatusCode::OK.into_response()
}

// ---------- Direct Play File Stream ----------

pub async fn library_part_file(
    State(state): State<AppState>,
    AxumPath((part_id, _any, _filename)): AxumPath<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(file) = state.db.get_media_file_by_id(&part_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体分片文件不存在");
    };
    if !acl::can_access_item(&state.db, &user, &file.item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体文件");
    }
    let path = Path::new(&file.path);
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let etag = format!("\"{}-{}\"", file.size, file.mtime_ms);
    let (resp, bytes_sent) =
        serve_file_with_range(path, &method, &headers, mime.as_ref(), etag, None).await;
    if bytes_sent > 0 {
        state
            .sessions
            .add_bytes_sent(&state.db, &user.id, &file.item_id, bytes_sent as i64);
    }
    resp
}

// ---------- Photo Transcode (Local image resize with cache, pure Rust) ----------

pub async fn photo_transcode(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(url) = query.get("url") else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 url 参数");
    };
    let width = query
        .get("width")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(400)
        .clamp(32, 1920);
    let height = query
        .get("height")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(600)
        .clamp(32, 1920);

    // 仅允许映射已知的 `/library/metadata/{id}/thumb|art` 路径，严防路径穿越或 SSRF
    let trimmed = url.trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 4 || parts[0] != "library" || parts[1] != "metadata" {
        return json_error(StatusCode::BAD_REQUEST, "不支持的图片路径");
    }
    let item_id = parts[2];
    let img_kind = parts[3];
    let src_path = resolve_local_image_path(&state, item_id, img_kind);
    let Some(src_path) = src_path else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let cache_dir = state.paths.images_dir.join("thumbs");
    let cache_key = crate::db::stable_id(&format!("{src_path}:{width}x{height}"));
    let cache_file = cache_dir.join(format!("{cache_key}.jpg"));

    if cache_file.is_file() {
        return serve_file_with_range(
            &cache_file,
            &Method::GET,
            &headers,
            "image/jpeg",
            format!("\"{cache_key}\""),
            Some("public, max-age=604800"),
        )
        .await
        .0;
    }

    let raw_bytes = match tokio::fs::read(&src_path).await {
        Ok(b) => b,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    let resized = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let img = image::load_from_memory(&raw_bytes).map_err(|e| e.to_string())?;
        let thumb = img.resize(width, height, FilterType::Triangle);
        let mut buf = Cursor::new(Vec::new());
        thumb
            .write_to(&mut buf, ImageFormat::Jpeg)
            .map_err(|e| e.to_string())?;
        Ok(buf.into_inner())
    })
    .await;

    match resized {
        Ok(Ok(jpg_bytes)) => {
            let _ = tokio::fs::create_dir_all(&cache_dir).await;
            let _ = tokio::fs::write(&cache_file, &jpg_bytes).await;
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"))
                .header(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=604800"))
                .body(Body::from(jpg_bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        _ => {
            // 若图片解码失败（如测试用 mock jpeg），回退原文件直出
            serve_file_with_range(
                Path::new(&src_path),
                &Method::GET,
                &headers,
                mime_guess::from_path(&src_path).first_or_octet_stream().as_ref(),
                format!("\"{cache_key}-raw\""),
                Some("public, max-age=3600"),
            )
            .await
            .0
        }
    }
}

fn resolve_local_image_path(state: &AppState, id: &str, kind: &str) -> Option<String> {
    if let Ok(Some(col)) = state.db.get_collection(id) {
        return col.poster_path;
    }
    let item = state.db.get_media_item(id).ok().flatten()?;
    let p = match kind {
        "art" => item.image_paths.backdrop,
        _ => item.image_paths.primary.or(item.image_paths.thumb),
    };
    p.or_else(|| {
        let sid = item.series_id.as_ref()?;
        let series = state.db.get_media_item(sid).ok().flatten()?;
        match kind {
            "art" => series.image_paths.backdrop,
            _ => series.image_paths.primary,
        }
    })
}

/// 纯 Direct Play 模式：明确返回 501，不提供服务端视频转码。
pub async fn video_transcode_disabled() -> Response {
    json_error(
        StatusCode::NOT_IMPLEMENTED,
        "QnapInfuse 当前为纯 Direct Play 零转码模式，请直接播放原文件",
    )
}

// ---------- Timeline / Scrobble ----------

pub async fn timeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item_id) = query.get("ratingKey").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 ratingKey");
    };
    if !acl::can_access_item(&state.db, &user, item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let time_ms = query
        .get("time")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let duration_ms = query
        .get("duration")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let play_state = query.get("state").map(|s| s.as_str()).unwrap_or("playing");

    let mark_played = duration_ms > 0
        && play_state.eq_ignore_ascii_case("stopped")
        && (time_ms as f64 / duration_ms as f64) >= 0.90;

    let _ = state
        .db
        .set_playback_progress(&user.id, item_id, time_ms * 10_000, mark_played);

    let info = auth::extract_client_auth(&headers, &query);
    if let Ok(Some(item)) = state.db.get_media_item(item_id) {
        state.sessions.report_playback(
            &state.db,
            &state.events,
            &user.id,
            &user.username,
            &item.id,
            &item.title,
            &item.item_type,
            info.client.as_deref(),
            info.device.as_deref(),
            "plex",
            play_state,
            time_ms,
            duration_ms.max(item.runtime_ticks.unwrap_or(0) / 10_000),
        );
    }

    respond(media_container(0), &headers, &query)
}

pub async fn scrobble(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item_id) = query.get("key").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 key");
    };
    if !acl::can_access_item(&state.db, &user, item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let _ = state.db.set_played(&user.id, item_id, true);
    StatusCode::OK.into_response()
}

pub async fn unscrobble(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item_id) = query.get("key").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 key");
    };
    if !acl::can_access_item(&state.db, &user, item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该条目");
    }
    let _ = state.db.set_played(&user.id, item_id, false);
    StatusCode::OK.into_response()
}

// ---------- Sessions & History ----------

pub async fn status_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let sessions = state.sessions.list_active();
    let nodes: Vec<PlexNode> = sessions
        .iter()
        .map(|s| {
            PlexNode::new("Video")
                .str("sessionKey", &s.session_key)
                .str("ratingKey", &s.item_id)
                .str("title", &s.item_title)
                .int("viewOffset", s.position_ms)
                .int("duration", s.duration_ms)
                .child(PlexNode::new("User").str("id", &s.user_id).str("title", &s.username))
                .child(
                    PlexNode::new("Player")
                        .opt_str("product", s.client_name.as_deref())
                        .opt_str("device", s.device_name.as_deref())
                        .str("state", &s.state),
                )
        })
        .collect();
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

pub async fn status_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let hist = state.db.list_playback_history(100).unwrap_or_default();
    let nodes: Vec<PlexNode> = hist
        .iter()
        .map(|h| {
            PlexNode::new("Video")
                .int("historyKey", h.id)
                .str("ratingKey", &h.item_id)
                .opt_str("title", h.item_title.as_deref())
                .str("accountID", &h.user_id)
                .str("protocol", &h.protocol)
                .int("viewedAt", 0)
        })
        .collect();
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

// ---------- WebSocket Notifications ----------

pub async fn ws_notifications(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_plex_user(&state, &headers, &query) {
        return r;
    }
    let rx = state.events.subscribe();
    ws.on_upgrade(move |socket| handle_ws(socket, rx))
}

async fn handle_ws(
    mut socket: WebSocket,
    mut rx: tokio::sync::broadcast::Receiver<crate::core::events::ServerEvent>,
) {
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        let payload = event.to_plex_notification().to_string();
                        if socket.send(Message::Text(payload.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Ping(d))) => {
                        if socket.send(Message::Pong(d)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
