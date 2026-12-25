use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use image::imageops::FilterType;
use image::ImageFormat;

use crate::api::plex::require_plex_user;
use crate::api::plex::xml::{media_container, respond, PlexNode};
use crate::api::stream::serve_file_with_range;
use crate::api::{json_error, AppState, SERVER_VERSION};
use crate::auth::acl;
use crate::core::scanner;
use crate::db::ItemQuery;
use super::nodes::{collection_node, item_node, item_nodes_batch, pagination, playlist_node, section_node};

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
        .str("friendlyName", state.effective_server_name())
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
        .children(item_nodes_batch(&state, &user.id, &items, true));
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
        .children(item_nodes_batch(&state, &user.id, &items, true));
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
        .children(item_nodes_batch(&state, &user.id, &children, true));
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
        .children(item_nodes_batch(&state, &user.id, &items, true));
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
        .children(item_nodes_batch(&state, &user.id, &items, true));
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
        .children(item_nodes_batch(&state, &user.id, &items, false));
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
        .children(item_nodes_batch(&state, &user.id, &entries.iter().map(|e| e.item.clone()).collect::<Vec<_>>(), true));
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
        if !acl::can_access_item(&state.db, &user, &iid).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权添加该媒体条目");
        }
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

fn snap_thumb_dim(raw: u32) -> u32 {
    const BUCKETS: &[u32] = &[120, 240, 320, 480, 640, 960, 1280, 1920];
    let clamped = raw.clamp(32, 1920);
    *BUCKETS
        .iter()
        .find(|&&b| b >= clamped)
        .unwrap_or(&1920)
}

fn photo_transcode_sem() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SEM.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
}

pub async fn photo_transcode(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(url) = query.get("url") else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 url 参数");
    };
    let width = snap_thumb_dim(
        query
            .get("width")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(400),
    );
    let height = snap_thumb_dim(
        query
            .get("height")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(600),
    );

    // 仅允许映射已知的 `/library/metadata/{id}/thumb|art` 路径，严防路径穿越、越权或 SSRF
    let trimmed = url.trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 4 || parts[0] != "library" || parts[1] != "metadata" {
        return json_error(StatusCode::BAD_REQUEST, "不支持的图片路径");
    }
    let item_id = parts[2];
    if !acl::can_access_item(&state.db, &user, item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该图片");
    }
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

    let Ok(_permit) = photo_transcode_sem().acquire().await else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "缩略图队列繁忙");
    };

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

pub(super) fn resolve_local_image_path(state: &AppState, id: &str, kind: &str) -> Option<String> {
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
        "QnapMediaHub 当前为纯 Direct Play 零转码模式，请直接播放原文件",
    )
}

