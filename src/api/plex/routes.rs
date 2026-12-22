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

pub(crate) fn build_item_xml_node(
    state: &AppState,
    user_id: &str,
    item: &MediaItemRecord,
    include_media: bool,
) -> PlexNode {
    item_node(state, user_id, item, include_media)
}

fn item_node(state: &AppState, user_id: &str, item: &MediaItemRecord, include_media: bool) -> PlexNode {
    let (ptype, tag) = plex_type_and_tag(&item.item_type);
    let ud = state
        .db
        .get_user_item_data(user_id, &item.id)
        .unwrap_or_default();
    let duration_ms = item.runtime_ticks.map(|t| t / 10_000);
    let view_offset_ms = ud.position_ticks / 10_000;

    let guid = item
        .plex_guid
        .clone()
        .unwrap_or_else(|| format!("local://{}", item.id));
    let mut node = PlexNode::new(tag)
        .str("ratingKey", &item.id)
        .str("key", format!("/library/metadata/{}", item.id))
        .str("guid", guid)
        .str("type", ptype)
        .str("title", &item.title)
        .opt_str("originalTitle", item.original_title.as_deref())
        .opt_str("tagline", item.tagline.as_deref())
        .opt_str("contentRating", item.content_rating.as_deref())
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

    if let Some(ref tid) = item.tmdb_id {
        if tid.bytes().all(|b| b.is_ascii_digit()) {
            node = node.child(PlexNode::new("Guid").str("id", format!("tmdb://{tid}")));
        }
    }
    if let Some(ref iid) = item.imdb_id {
        if iid.starts_with("tt") {
            node = node.child(PlexNode::new("Guid").str("id", format!("imdb://{iid}")));
        }
    }
    for g in &item.genres {
        node = node.child(PlexNode::new("Genre").str("tag", g));
    }
    for p in &item.people {
        let child = match p.person_type.as_str() {
            "Director" => PlexNode::new("Director")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            "Writer" => PlexNode::new("Writer")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            "Producer" => PlexNode::new("Producer")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            _ => PlexNode::new("Role")
                .str("tag", &p.name)
                .opt_str("role", p.role.as_deref())
                .opt_str("thumb", p.thumb.as_deref()),
        };
        node = node.child(child);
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

                let stream_pref = state.db.get_stream_pref(user_id, &f.id).ok().flatten();
                let pref_audio = stream_pref.as_ref().and_then(|p| p.audio_stream_index);
                let pref_sub = stream_pref
                    .as_ref()
                    .and_then(|p| p.subtitle_stream_key.as_deref());

                if let Ok(streams) = state.db.list_streams_for_file(&f.id) {
                    for s in streams {
                        let st_type = match s.stream_type.as_str() {
                            "Video" => 1,
                            "Audio" => 2,
                            "Subtitle" => 3,
                            _ => 0,
                        };
                        let is_selected = match st_type {
                            1 => true,
                            2 => pref_audio == Some(s.stream_index)
                                || (pref_audio.is_none() && s.is_default),
                            3 => pref_sub == Some(format!("int:{}", s.stream_index).as_str()),
                            _ => false,
                        };
                        let mut snode = PlexNode::new("Stream")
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
                        if is_selected {
                            snode = snode.bool("selected", true);
                        }
                        part = part.child(snode);
                    }
                }
                if let Ok(subs) = state.db.list_subtitles_for_file(&f.id) {
                    for sub in subs {
                        let key_str = format!("ext:{}", sub.sub_index);
                        let is_selected = pref_sub == Some(key_str.as_str())
                            || (pref_sub.is_none() && sub.is_default);
                        let mut snode = PlexNode::new("Stream")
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
                        if is_selected {
                            snode = snode.bool("selected", true);
                        }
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
        .str("friendlyName", &state.effective_server_name())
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
    let person = query
        .get("actor")
        .or_else(|| query.get("director"))
        .or_else(|| query.get("writer"))
        .or_else(|| query.get("producer"))
        .or_else(|| query.get("person"))
        .filter(|s| !s.trim().is_empty())
        .cloned();
    let q = ItemQuery {
        library_id: Some(lib.id.clone()),
        item_types: types,
        person,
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
    let wants_download = query
        .get("download")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if wants_download {
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("video.mp4");
        return crate::api::stream::serve_file_download(path, filename, &method, &headers).await;
    }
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

    let threshold = state
        .db
        .get_settings()
        .map(|s| s.watched_threshold_percent.clamp(50, 99) as f64 / 100.0)
        .unwrap_or(0.90);
    let mark_played = duration_ms > 0
        && play_state.eq_ignore_ascii_case("stopped")
        && (time_ms as f64 / duration_ms as f64) >= threshold;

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

// ---------- Native Plex Server Management Endpoints ----------

pub async fn get_prefs(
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
    let s = state.db.get_settings().unwrap_or_default();
    let effective_name = state.effective_server_name();
    let bool_node = |id: &str, label: &str, group: &str, val: bool| {
        PlexNode::new("Setting")
            .str("id", id)
            .str("label", label)
            .str("type", "bool")
            .str("group", group)
            .bool("value", val)
    };
    let int_node = |id: &str, label: &str, group: &str, val: i64| {
        PlexNode::new("Setting")
            .str("id", id)
            .str("label", label)
            .str("type", "int")
            .str("group", group)
            .int("value", val)
    };
    let text_node = |id: &str, label: &str, group: &str, val: &str| {
        PlexNode::new("Setting")
            .str("id", id)
            .str("label", label)
            .str("type", "text")
            .str("group", group)
            .str("value", val)
    };
    let nodes = vec![
        text_node("FriendlyName", "Friendly name", "general", &effective_name),
        bool_node("logDebug", "Enable Plex Media Server debug logging", "general", s.log_debug),
        bool_node("LogVerbose", "Enable Plex Media Server verbose logging", "general", s.log_verbose),
        bool_node("FSEventLibraryUpdatesEnabled", "Scan my library automatically", "library", s.auto_scan_on_change),
        bool_node("FSEventLibraryPartialScanEnabled", "Run a partial scan when changes are detected", "library", s.partial_scan_on_change),
        bool_node("ScheduledLibraryUpdatesEnabled", "Scan my library periodically", "library", s.scan_interval_minutes > 0),
        int_node("ScheduledLibraryUpdateInterval", "Library scan interval (minutes)", "library", s.scan_interval_minutes as i64),
        bool_node("autoEmptyTrash", "Empty trash automatically after every scan", "library", s.auto_empty_trash),
        bool_node("allowMediaDeletion", "Allow media deletion", "library", s.allow_media_deletion),
        bool_node("GdmEnabled", "Enable local network discovery (GDM)", "network", s.gdm_enabled),
        text_node("LanNetworksBandwidth", "LAN Networks", "network", &s.lan_networks),
        text_node("customConnections", "Custom server access URLs", "network", &s.custom_connections),
        bool_node("WebHooksEnabled", "Webhooks", "network", s.webhooks_enabled),
        int_node("ButlerStartHour", "Time at which tasks start to run", "butler", s.butler_start_hour as i64),
        int_node("ButlerEndHour", "Time at which tasks stop running", "butler", s.butler_end_hour as i64),
        bool_node("ButlerDatabaseBackupPathEnabled", "Backup database", "butler", s.butler_backup_db),
        bool_node("ButlerTaskOptimizeDatabase", "Optimize database", "butler", s.butler_optimize_db),
        bool_node("ButlerTaskRefreshLocalMedia", "Refresh local metadata", "butler", s.butler_refresh_metadata),
    ];
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

pub async fn set_prefs(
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
    let mut s = match state.db.get_settings() {
        Ok(v) => v,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let parse_b = |v: &str| v == "1" || v.eq_ignore_ascii_case("true");
    for (k, v) in &query {
        match k.as_str() {
            "FriendlyName" => s.friendly_name = v.clone(),
            "logDebug" => s.log_debug = parse_b(v),
            "LogVerbose" => s.log_verbose = parse_b(v),
            "FSEventLibraryUpdatesEnabled" => s.auto_scan_on_change = parse_b(v),
            "FSEventLibraryPartialScanEnabled" => s.partial_scan_on_change = parse_b(v),
            "ScheduledLibraryUpdateInterval" => {
                if let Ok(n) = v.parse::<u32>() {
                    s.scan_interval_minutes = n;
                }
            }
            "autoEmptyTrash" => s.auto_empty_trash = parse_b(v),
            "allowMediaDeletion" => s.allow_media_deletion = parse_b(v),
            "GdmEnabled" => s.gdm_enabled = parse_b(v),
            "LanNetworksBandwidth" => s.lan_networks = v.clone(),
            "customConnections" => s.custom_connections = v.clone(),
            "WebHooksEnabled" => s.webhooks_enabled = parse_b(v),
            "ButlerStartHour" => {
                if let Ok(n) = v.parse::<u8>() {
                    s.butler_start_hour = n.min(23);
                }
            }
            "ButlerEndHour" => {
                if let Ok(n) = v.parse::<u8>() {
                    s.butler_end_hour = n.min(23);
                }
            }
            "ButlerDatabaseBackupPathEnabled" => s.butler_backup_db = parse_b(v),
            "ButlerTaskOptimizeDatabase" => s.butler_optimize_db = parse_b(v),
            "ButlerTaskRefreshLocalMedia" => s.butler_refresh_metadata = parse_b(v),
            _ => {}
        }
    }
    if let Err(e) = state.db.save_settings(&s) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    StatusCode::OK.into_response()
}

pub async fn butler_tasks(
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
    let tasks = state.scheduler.list_tasks();
    let nodes: Vec<PlexNode> = tasks
        .iter()
        .map(|t| {
            PlexNode::new("ButlerTask")
                .str("name", &t.name)
                .str("title", &t.label)
                .str("description", &t.description)
                .bool("enabled", true)
        })
        .collect();
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

pub async fn butler_run_task(
    State(state): State<AppState>,
    AxumPath(task): AxumPath<String>,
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
    match state
        .scheduler
        .run_task(
            &task,
            &state.db,
            &state.paths,
            &state.probe,
            &state.events,
            &state.sessions,
        )
        .await
    {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn activities(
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
    let jobs = state.db.list_recent_scan_jobs(20).unwrap_or_default();
    let nodes: Vec<PlexNode> = jobs
        .iter()
        .filter(|j| j.status == "running")
        .map(|j| {
            let pct = if j.total_files > 0 {
                ((j.processed_files as f64 / j.total_files as f64) * 100.0) as i64
            } else {
                0
            };
            PlexNode::new("Activity")
                .int("uuid", j.id)
                .str("type", "library.update.section")
                .str("title", "正在扫描媒体库")
                .int("progress", pct)
        })
        .collect();
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

pub async fn library_optimize(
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
    match state.db.run_optimize() {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn library_clean_bundles(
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
    match crate::core::scheduler::clean_bundles(&state.db, &state.paths) {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn section_empty_trash(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    match state.db.empty_trash(Some(&id)) {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn statistics_bandwidth(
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
    let analytics = state.db.get_dashboard_analytics(30).unwrap_or_default();
    let nodes: Vec<PlexNode> = analytics
        .daily
        .iter()
        .map(|d| {
            PlexNode::new("StatisticsBandwidth")
                .str("at", &d.date)
                .int("bytes", d.bytes_sent)
                .bool("lan", true)
        })
        .collect();
    respond(media_container(nodes.len() as i64).children(nodes), &headers, &query)
}

pub async fn status_session_terminate(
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
    let Some(sid) = query.get("sessionId").filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 sessionId");
    };
    if state.sessions.terminate_session(&state.db, &state.events, sid) {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

// ---------- Native Plex Single-Media Management Routes ----------

pub async fn metadata_refresh(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    match crate::core::scanner::refresh_single_item(&state.db, &state.paths, &id).await {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn metadata_analyze(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    match crate::core::scanner::analyze_single_item(&state.db, &state.probe, &id).await {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn metadata_unmatch(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    match state.db.unmatch_media_item(&id) {
        Ok(Some(_)) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn metadata_split(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    match state.db.split_media_item(&id) {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn metadata_merge(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    let ids: Vec<String> = query
        .get("ids")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    match state.db.merge_media_items(&id, &ids) {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn metadata_delete(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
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
    let settings = state.db.get_settings().unwrap_or_default();
    if !settings.allow_media_deletion {
        return json_error(
            StatusCode::FORBIDDEN,
            "当前全局设置未开启「允许从磁盘删除媒体文件」",
        );
    }
    let mut del_q = query;
    del_q.insert("delete_files".to_string(), "true".to_string());
    crate::api::admin_ext::delete_media(State(state), AxumPath(id), headers, Query(del_q)).await
}

pub async fn metadata_delete_media(
    State(state): State<AppState>,
    AxumPath((id, media_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mut q = query;
    q.entry("delete_file".to_string())
        .or_insert_with(|| "true".to_string());
    crate::api::admin_media::delete_media_file(
        State(state),
        AxumPath((id, media_id)),
        headers,
        Query(q),
    )
    .await
}

pub async fn metadata_related(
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
        return json_error(StatusCode::NOT_FOUND, "条目不存在");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问");
    }
    let count = query
        .get("count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(12)
        .clamp(1, 50);
    let related = state.db.list_related_items(&item, count).unwrap_or_default();
    let mut container = PlexNode::new("MediaContainer").int("size", related.len() as i64);
    for it in &related {
        container = container.child(item_node(&state, &user.id, it, false));
    }
    respond(container, &headers, &query)
}

pub async fn metadata_set_poster(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    metadata_set_artwork_common(state, id, "primary", headers, query, body).await
}

pub async fn metadata_set_art(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    metadata_set_artwork_common(state, id, "backdrop", headers, query, body).await
}

async fn metadata_set_artwork_common(
    state: AppState,
    id: String,
    kind: &str,
    headers: HeaderMap,
    mut query: HashMap<String, String>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(url) = query.get("url").filter(|u| !u.trim().is_empty()).cloned() {
        let req = crate::api::admin_ext::SetArtworkReq {
            image_type: kind.to_string(),
            url,
        };
        return crate::api::admin_ext::set_media_artwork(
            State(state),
            AxumPath(id),
            headers,
            Query(query),
            axum::Json(req),
        )
        .await;
    }
    query.insert("image_type".to_string(), kind.to_string());
    crate::api::admin_media::upload_artwork(State(state), AxumPath(id), headers, Query(query), body)
        .await
}

pub async fn part_set_streams(
    State(state): State<AppState>,
    AxumPath(part_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(file) = state.db.get_media_file_by_id(&part_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "分片不存在");
    };
    if !acl::can_access_item(&state.db, &user, &file.item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问");
    }
    let audio_idx = query
        .get("audioStreamID")
        .and_then(|s| s.parse::<i32>().ok());
    let sub_key = query.get("subtitleStreamID").map(|s| {
        if s == "0" || s.is_empty() {
            "none".to_string()
        } else if let Ok(n) = s.parse::<i32>() {
            let ext_exists = state.db.get_subtitle(&part_id, n).ok().flatten().is_some();
            if ext_exists {
                format!("ext:{n}")
            } else {
                format!("int:{n}")
            }
        } else {
            s.clone()
        }
    });
    let apply_to_series = query
        .get("allParts")
        .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let req = crate::api::admin_media::SetStreamsReq {
        audio_stream_index: audio_idx,
        subtitle_stream_key: sub_key,
        apply_to_series,
    };
    crate::api::admin_media::set_stream_prefs(
        State(state),
        AxumPath((file.item_id, part_id)),
        headers,
        Query(query),
        axum::Json(req),
    )
    .await
}

pub async fn part_upload_subtitle(
    State(state): State<AppState>,
    AxumPath(part_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let Some(file) = state.db.get_media_file_by_id(&part_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "分片不存在");
    };
    crate::api::admin_media::upload_subtitle(
        State(state),
        AxumPath((file.item_id, part_id)),
        headers,
        Query(query),
        body,
    )
    .await
}

pub async fn metadata_search_subtitles(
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
        return json_error(StatusCode::NOT_FOUND, "条目不存在");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问");
    }
    let files = state.db.list_media_files_for_item(&id).unwrap_or_default();
    let Some(file) = files.first() else {
        return respond(PlexNode::new("MediaContainer").int("size", 0), &headers, &query);
    };
    let settings = state.db.get_settings().unwrap_or_default();
    let req = crate::core::subtitles::SubtitleSearchRequest {
        query: query.get("title").cloned().unwrap_or_default(),
        language: query
            .get("language")
            .cloned()
            .unwrap_or_else(|| "zh-CN".to_string()),
        hearing_impaired: query
            .get("hearingImpaired")
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true")),
        forced: query
            .get("forced")
            .map(|s| s == "1" || s.eq_ignore_ascii_case("true")),
    };
    let res = crate::core::subtitles::search_subtitles(
        &settings,
        &state.subtitle_cache,
        &item,
        file,
        &req,
    )
    .await;
    let Ok(sr) = res else {
        return respond(PlexNode::new("MediaContainer").int("size", 0), &headers, &query);
    };
    let mut mc = PlexNode::new("MediaContainer").int("size", sr.results.len() as i64);
    for (idx, r) in sr.results.iter().enumerate() {
        let node = PlexNode::new("Stream")
            .int("streamType", 3)
            .int("index", idx as i64)
            .str("codec", &r.format)
            .str("language", &r.language_label)
            .str("languageCode", &r.language)
            .str("title", &r.title)
            .str("displayTitle", format!("{} ({})", r.language_label, r.format.to_ascii_uppercase()))
            .str("providerTitle", &r.provider_label)
            .opt_float("score", Some(r.score as f64))
            .bool("perfectMatch", r.perfect_match)
            .bool("hearingImpaired", r.hearing_impaired)
            .bool("forced", r.forced)
            .str("key", &r.candidate_id);
        mc = mc.child(node);
    }
    respond(mc, &headers, &query)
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

/// GET /system/agents — 返回内置刮削代理注册清单（对齐 Plex 1.43.5 `sub_97da30`）
pub async fn system_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_plex_user(&state, &headers, &query) {
        return r;
    }
    let agents = [
        ("tv.plex.agents.movie", "Plex Movie", "movie"),
        ("tv.plex.agents.series", "Plex Series", "show"),
        ("tv.plex.agents.localmedia", "Plex Local Media", "movie,show"),
        ("tv.plex.agents.none", "Plex Personal Media", "movie,show"),
    ];
    let mut mc = media_container(agents.len() as i64);
    for (id, name, types) in agents {
        mc = mc.child(
            PlexNode::new("Agent")
                .str("identifier", id)
                .str("hasPrefs", "1")
                .str("hasAttribution", "0")
                .str("primary", "1")
                .str("shortIdentifier", id)
                .child(
                    PlexNode::new("LanguageCode")
                        .str("code", "zh-CN")
                        .str("code_en", "en-US"),
                )
                .str("title", name)
                .str("mediaType", types),
        );
    }
    respond(mc, &headers, &query)
}
