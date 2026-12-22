use std::collections::HashMap;
use std::fs;
use std::path::Path;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{json_error, require_user, AppState, SERVER_VERSION};
use crate::auth::{self, acl};
use crate::core::public_meta::PublicMetadataClient;
use crate::core::scanner;
use crate::core::tmdb::TmdbClient;
use crate::db::{AppSettings, ChapterEntry, ItemQuery, MediaItemRecord, UserRecord};

fn user_summary(u: &UserRecord, lib_ids: Vec<String>) -> Value {
    json!({
        "id": u.id,
        "username": u.username,
        "is_admin": u.is_admin,
        "created_at": u.created_at,
        "library_ids": lib_ids
    })
}

fn enrich_item(state: &AppState, user_id: &str, item: &MediaItemRecord) -> Value {
    let ud = state
        .db
        .get_user_item_data(user_id, &item.id)
        .unwrap_or_default();
    let files = state
        .db
        .list_media_files_for_item(&item.id)
        .unwrap_or_default();
    let primary_file = files.first();
    let (height, video_range, video_codec, audio_codec, channels) = if let Some(f) = primary_file {
        let streams = state.db.list_streams_for_file(&f.id).unwrap_or_default();
        let vs = streams.iter().find(|s| s.stream_type == "Video");
        let aus = streams.iter().find(|s| s.stream_type == "Audio");
        (
            vs.and_then(|v| v.height).or(f.height),
            vs.and_then(|v| v.video_range.clone()),
            vs.and_then(|v| v.codec.clone()).or_else(|| f.video_codec.clone()),
            aus.and_then(|a| a.codec.clone()).or_else(|| f.audio_codec.clone()),
            aus.and_then(|a| a.channels),
        )
    } else {
        (None, None, None, None, None)
    };
    let pct = match (item.runtime_ticks, ud.position_ticks) {
        (Some(rt), pos) if rt > 0 && pos > 0 => ((pos as f64 / rt as f64) * 100.0).min(100.0),
        _ => 0.0,
    };
    let mut obj = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
    if let Value::Object(ref mut map) = obj {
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

#[derive(Deserialize)]
pub struct AdminLoginReq {
    pub username: String,
    pub password: String,
}

pub async fn login(State(state): State<AppState>, Json(req): Json<AdminLoginReq>) -> Response {
    let user = match state.db.get_user_by_username(req.username.trim()) {
        Ok(Some(u)) => u,
        _ => return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误"),
    };
    if !auth::verify_password(&req.password, &user.password_hash) {
        return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    }
    let token = match state.db.create_token_with_protocol(
        &user.id,
        Some("admin-web"),
        Some("Browser"),
        Some("QnapInfuse-Web"),
        "web",
    ) {
        Ok(t) => t,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    Json(json!({
        "token": token,
        "user": { "id": user.id, "username": user.username, "is_admin": user.is_admin }
    }))
    .into_response()
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let stats = state
        .db
        .get_counts_for_libs(allowed.as_deref())
        .unwrap_or_default();
    let recent_jobs = if user.is_admin {
        state.db.list_recent_scan_jobs(8).unwrap_or_default()
    } else {
        Vec::new()
    };
    let collections_count = state
        .db
        .list_collections(None, allowed.as_deref())
        .map(|v| v.len())
        .unwrap_or(0);
    let playlists_count = state
        .db
        .list_playlists_for_user(&user.id, user.is_admin)
        .map(|v| v.len())
        .unwrap_or(0);
    Json(json!({
        "version": SERVER_VERSION,
        "server_name": state.config.server_name,
        "server_id": state.config.server_id,
        "port": state.config.port,
        "direct_play_only": true,
        "ffprobe_available": state.probe.has_ffprobe(),
        "user": { "id": user.id, "username": user.username, "is_admin": user.is_admin },
        "stats": stats,
        "collections_count": collections_count,
        "playlists_count": playlists_count,
        "active_sessions": if user.is_admin { state.sessions.list_active().len() } else { 0 },
        "recent_jobs": recent_jobs
    }))
    .into_response()
}

/// 海报墙首页聚合接口（按用户 ACL 过滤）。
pub async fn home(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let libraries = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let (resume_items, _) = state
        .db
        .get_resume_items_for_libs(&user.id, allowed.as_deref(), 16)
        .unwrap_or_default();
    let next_up_items = state
        .db
        .get_next_up_items_for_libs(&user.id, None, allowed.as_deref(), 16)
        .unwrap_or_default();
    let latest_items = state
        .db
        .get_latest_items_for_libs(None, allowed.as_deref(), 24)
        .unwrap_or_default();
    let collections = state
        .db
        .list_collections(None, allowed.as_deref())
        .unwrap_or_default();
    let playlists = state
        .db
        .list_playlists_for_user(&user.id, user.is_admin)
        .unwrap_or_default();

    Json(json!({
        "libraries": libraries,
        "continue_watching": resume_items.iter().map(|i| enrich_item(&state, &user.id, i)).collect::<Vec<_>>(),
        "next_up": next_up_items.iter().map(|i| enrich_item(&state, &user.id, i)).collect::<Vec<_>>(),
        "latest": latest_items.iter().map(|i| enrich_item(&state, &user.id, i)).collect::<Vec<_>>(),
        "collections": collections,
        "playlists": playlists
    }))
    .into_response()
}

// ---------- Libraries ----------

pub async fn list_libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    match acl::visible_libraries(&state.db, &user) {
        Ok(libs) => Json(libs).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct CreateLibraryReq {
    pub name: String,
    pub collection_type: String,
    pub paths: Vec<String>,
    #[serde(default = "default_true")]
    pub prefer_nfo: bool,
    #[serde(default)]
    pub enable_watch: bool,
}

#[derive(Deserialize)]
pub struct UpdateLibraryReq {
    pub name: String,
    pub paths: Vec<String>,
    #[serde(default = "default_true")]
    pub prefer_nfo: bool,
    #[serde(default)]
    pub enable_watch: bool,
}

fn default_true() -> bool {
    true
}

pub async fn create_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CreateLibraryReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let clean_paths: Vec<String> = req
        .paths
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if req.name.trim().is_empty() || clean_paths.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "媒体库名称和路径不能为空");
    }
    let lib = match state
        .db
        .create_library(req.name.trim(), &req.collection_type, &clean_paths, req.prefer_nfo)
    {
        Ok(l) => l,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let final_lib = if req.enable_watch {
        state
            .db
            .update_library(&lib.id, &lib.name, &lib.paths, lib.prefer_nfo, true)
            .ok()
            .flatten()
            .unwrap_or(lib)
    } else {
        lib
    };
    let _ = state.watcher.reload(&state.db);
    (StatusCode::CREATED, Json(final_lib)).into_response()
}

pub async fn update_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdateLibraryReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let clean_paths: Vec<String> = req
        .paths
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if req.name.trim().is_empty() || clean_paths.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "媒体库名称和路径不能为空");
    }
    match state
        .db
        .update_library(&id, req.name.trim(), &clean_paths, req.prefer_nfo, req.enable_watch)
    {
        Ok(Some(lib)) => {
            let _ = state.watcher.reload(&state.db);
            Json(lib).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "媒体库不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_library(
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
    match state.db.delete_library(&id) {
        Ok(()) => {
            let _ = state.watcher.reload(&state.db);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn scan_all(
    State(state): State<AppState>,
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
    match scanner::scan_all_libraries_with_probe(
        &state.db,
        &state.paths,
        Some(&state.probe),
        Some(&state.events),
    )
    .await
    {
        Ok(job) => Json(job).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn scan_one(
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
    match scanner::scan_library_with_probe(
        &state.db,
        &state.paths,
        &id,
        Some(&state.probe),
        Some(&state.events),
    )
    .await
    {
        Ok(job) => Json(job).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- Media ----------

pub async fn list_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let types = query
        .get("types")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["Movie".to_string(), "Series".to_string()]);
    let q = ItemQuery {
        library_id: query.get("library_id").filter(|s| !s.trim().is_empty()).cloned(),
        allowed_library_ids: acl::visible_library_ids(&state.db, &user).unwrap_or(None),
        item_types: types,
        search_term: query.get("q").filter(|s| !s.trim().is_empty()).cloned(),
        sort_by: query.get("sort_by").cloned(),
        sort_desc: query
            .get("sort_order")
            .map(|s| s.eq_ignore_ascii_case("desc"))
            .unwrap_or(false),
        limit: query
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(200),
        ..Default::default()
    };
    match state.db.query_items(&user.id, &q) {
        Ok((items, total)) => {
            let enriched: Vec<Value> = items
                .iter()
                .map(|i| enrich_item(&state, &user.id, i))
                .collect();
            Json(json!({ "items": enriched, "total": total })).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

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
    let files_raw = state
        .db
        .list_media_files_for_item(&item.id)
        .unwrap_or_default();
    let mut files_out = Vec::new();
    for f in files_raw {
        let streams = state.db.list_streams_for_file(&f.id).unwrap_or_default();
        let subs = state.db.list_subtitles_for_file(&f.id).unwrap_or_default();
        let chapters: Vec<ChapterEntry> =
            serde_json::from_str(&f.chapters_json).unwrap_or_default();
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
    if item.item_type == "Series" {
        let sq = ItemQuery {
            series_id: Some(item.id.clone()),
            item_types: vec!["Season".to_string()],
            sort_by: Some("IndexNumber".to_string()),
            limit: 100,
            ..Default::default()
        };
        let (seasons, _) = state.db.query_items(&user.id, &sq).unwrap_or_default();
        for s in seasons {
            let eq = ItemQuery {
                series_id: Some(item.id.clone()),
                parent_id: Some(s.id.clone()),
                item_types: vec!["Episode".to_string()],
                sort_by: Some("IndexNumber".to_string()),
                limit: 500,
                ..Default::default()
            };
            let (eps, _) = state.db.query_items(&user.id, &eq).unwrap_or_default();
            seasons_out.push(json!({
                "season": s,
                "episodes": eps.iter().map(|e| enrich_item(&state, &user.id, e)).collect::<Vec<_>>()
            }));
        }
    }

    Json(json!({
        "item": enrich_item(&state, &user.id, &item),
        "user_data": ud,
        "files": files_out,
        "collections": collections,
        "seasons": seasons_out
    }))
    .into_response()
}

pub async fn probe_media(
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
    match scanner::probe_item(&state.db, &state.probe, &id).await {
        Ok(n) => Json(json!({ "probed_files": n })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
pub struct RematchReq {
    pub tmdb_id: String,
}

pub async fn rematch_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<RematchReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match scanner::rematch_item_by_tmdb(&state.db, &state.paths, &id, req.tmdb_id.trim()).await {
        Ok(item) => Json(item).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

/// TMDB 候选搜索接口（供 Web「Fix Match」按片名+年份手动点选匹配，按 Plex Levenshtein 规则打分排序）。
pub async fn search_tmdb(
    State(state): State<AppState>,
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
    let Some(term) = query.get("q").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "请输入搜索片名");
    };
    let year = query
        .get("year")
        .and_then(|s| s.trim().parse::<i32>().ok());
    let media_type = query
        .get("type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "movie".to_string());

    let settings = match state.db.get_settings() {
        Ok(s) => s,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let is_tv = media_type == "tv" || media_type == "series";
    let res = if let Some(client) = TmdbClient::from_settings(&settings) {
        if is_tv {
            client.search_tv_scored(term, year).await
        } else {
            client.search_movies_scored(term, year).await
        }
    } else {
        // 未配置 TMDB Key 或代理时，自动回退内置零 Key 公开聚合刮削器（开箱即用）
        let pub_client = PublicMetadataClient::from_settings(&settings);
        if is_tv {
            pub_client.search_tv_scored(term, year).await
        } else {
            pub_client.search_movies_scored(term, year).await
        }
    };
    match res {
        Ok(mut list) => {
            list.truncate(10);
            Json(list).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
    }
}

// ---------- Users & ACL ----------

pub async fn list_users(
    State(state): State<AppState>,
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
    let users = state.db.list_users().unwrap_or_default();
    let out: Vec<Value> = users
        .iter()
        .map(|u| {
            let perms = state
                .db
                .get_user_library_permissions(&u.id)
                .unwrap_or_default();
            user_summary(u, perms)
        })
        .collect();
    Json(out).into_response()
}

#[derive(Deserialize)]
pub struct CreateUserReq {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub library_ids: Vec<String>,
}

pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CreateUserReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    if req.username.trim().is_empty() || req.password.len() < 6 {
        return json_error(StatusCode::BAD_REQUEST, "用户名不能为空且密码至少 6 位");
    }
    let created = match state
        .db
        .create_user(req.username.trim(), &req.password, req.is_admin)
    {
        Ok(u) => u,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };
    if !req.is_admin {
        let _ = state
            .db
            .set_user_library_permissions(&created.id, &req.library_ids);
    }
    (
        StatusCode::CREATED,
        Json(user_summary(&created, req.library_ids)),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct UpdateUserReq {
    pub is_admin: Option<bool>,
    pub password: Option<String>,
}

pub async fn update_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdateUserReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    if let Some(is_admin) = req.is_admin {
        if let Err(e) = state.db.update_user_role(&id, is_admin) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    }
    if let Some(pw) = req.password.filter(|s| !s.is_empty()) {
        if pw.len() < 6 {
            return json_error(StatusCode::BAD_REQUEST, "密码至少 6 位");
        }
        if let Err(e) = state.db.update_user_password(&id, &pw) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    }
    match state.db.get_user_by_id(&id) {
        Ok(Some(u)) => {
            let perms = state
                .db
                .get_user_library_permissions(&u.id)
                .unwrap_or_default();
            Json(user_summary(&u, perms)).into_response()
        }
        _ => json_error(StatusCode::NOT_FOUND, "用户不存在"),
    }
}

pub async fn delete_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    if admin.id == id {
        return json_error(StatusCode::BAD_REQUEST, "不能删除当前登录管理员");
    }
    match state.db.delete_user(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct SetPermsReq {
    pub library_ids: Vec<String>,
}

pub async fn get_user_permissions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    match state.db.get_user_library_permissions(&id) {
        Ok(ids) => Json(json!({ "user_id": id, "library_ids": ids })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn set_user_permissions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<SetPermsReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    match state.db.set_user_library_permissions(&id, &req.library_ids) {
        Ok(()) => Json(json!({ "user_id": id, "library_ids": req.library_ids })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn create_user_plex_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !admin.is_admin && admin.id != id {
        return json_error(StatusCode::FORBIDDEN, "无权为他人生成 Token");
    }
    match state.db.create_token_with_protocol(
        &id,
        Some("plex-manual"),
        Some("Web Generated"),
        Some("Plex"),
        "plex",
    ) {
        Ok(token) => Json(json!({ "token": token })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Collections ----------

pub async fn list_collections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let lib_filter = query.get("library_id").filter(|s| !s.trim().is_empty()).map(|s| s.as_str());
    match state.db.list_collections(lib_filter, allowed.as_deref()) {
        Ok(cols) => Json(cols).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct CollectionReq {
    pub name: String,
    pub overview: Option<String>,
    pub library_id: Option<String>,
}

pub async fn create_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CollectionReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    if req.name.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "合集名称不能为空");
    }
    match state
        .db
        .create_collection(req.library_id.as_deref(), req.name.trim(), req.overview.as_deref())
    {
        Ok(col) => (StatusCode::CREATED, Json(col)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_collection_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(col) = state.db.get_collection(&id).ok().flatten() else {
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
        .list_collection_items(&id, allowed.as_deref())
        .unwrap_or_default();
    Json(json!({
        "collection": col,
        "items": items.iter().map(|i| enrich_item(&state, &user.id, i)).collect::<Vec<_>>()
    }))
    .into_response()
}

pub async fn update_collection(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CollectionReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state
        .db
        .update_collection(&id, req.name.trim(), req.overview.as_deref())
    {
        Ok(Some(col)) => Json(col).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "合集不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_collection(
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
    let _ = state.db.delete_collection(&id);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
pub struct ItemIdReq {
    pub item_id: String,
}

pub async fn add_collection_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ItemIdReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.add_item_to_collection(&id, &req.item_id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn remove_collection_item(
    State(state): State<AppState>,
    AxumPath((id, item_id)): AxumPath<(String, String)>,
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
    let _ = state.db.remove_item_from_collection(&id, &item_id);
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Playlists ----------

pub async fn list_playlists(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    match state.db.list_playlists_for_user(&user.id, user.is_admin) {
        Ok(pls) => Json(pls).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct PlaylistReq {
    pub name: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub is_public: bool,
}

pub async fn create_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<PlaylistReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if req.name.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "播放列表名称不能为空");
    }
    match state.db.create_playlist(
        &user.id,
        req.name.trim(),
        req.summary.as_deref(),
        "video",
        req.is_public,
    ) {
        Ok(pl) => (StatusCode::CREATED, Json(pl)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_playlist_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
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
    Json(json!({
        "playlist": pl,
        "items": entries.iter().map(|e| {
            json!({
                "position": e.position,
                "item": enrich_item(&state, &user.id, &e.item)
            })
        }).collect::<Vec<_>>()
    }))
    .into_response()
}

pub async fn update_playlist(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<PlaylistReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    match state
        .db
        .update_playlist(&id, req.name.trim(), req.summary.as_deref(), req.is_public)
    {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "播放列表不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_playlist(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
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

pub async fn add_playlist_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ItemIdReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    if !acl::can_access_item(&state.db, &user, &req.item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权添加该媒体条目");
    }
    match state.db.add_playlist_items(&id, &[req.item_id]) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn remove_playlist_item(
    State(state): State<AppState>,
    AxumPath((id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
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
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Stats & Tasks ----------

pub async fn get_stats(
    State(state): State<AppState>,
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
    let summary_7d = state.db.get_playback_stats(7).unwrap_or_default();
    let summary_30d = state.db.get_playback_stats(30).unwrap_or_default();
    let history = state.db.list_playback_history(30).unwrap_or_default();
    let active_sessions = state.sessions.list_active();
    Json(json!({
        "summary_7d": summary_7d,
        "summary_30d": summary_30d,
        "active_sessions": active_sessions,
        "history": history
    }))
    .into_response()
}

pub async fn list_tasks(
    State(state): State<AppState>,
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
    Json(state.scheduler.list_tasks()).into_response()
}

pub async fn run_task(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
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
    match state
        .scheduler
        .run_task(
            &name,
            &state.db,
            &state.paths,
            &state.probe,
            &state.events,
            &state.sessions,
        )
        .await
    {
        Ok(message) => Json(json!({ "name": name, "result": message })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- Settings & FS ----------

pub async fn get_settings(
    State(state): State<AppState>,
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
    match state.db.get_settings() {
        Ok(s) => Json(s).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(s): Json<AppSettings>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.save_settings(&s) {
        Ok(()) => Json(s).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct ChangePasswordReq {
    pub old_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ChangePasswordReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !auth::verify_password(&req.old_password, &user.password_hash) {
        return json_error(StatusCode::BAD_REQUEST, "当前密码不正确");
    }
    if req.new_password.len() < 6 {
        return json_error(StatusCode::BAD_REQUEST, "新密码至少 6 位");
    }
    match state.db.update_user_password(&user.id, &req.new_password) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn browse_fs(
    State(state): State<AppState>,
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
    let requested = query.get("path").map(|s| s.trim()).filter(|s| !s.is_empty());
    let default_root = if Path::new("/share").is_dir() {
        "/share"
    } else {
        "/"
    };
    let current_path = Path::new(requested.unwrap_or(default_root));
    if !current_path.is_dir() {
        return json_error(StatusCode::BAD_REQUEST, "目录不存在或无权限访问");
    }

    let mut dirs = Vec::new();
    if let Ok(entries) = fs::read_dir(current_path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with('.') {
                    dirs.push(json!({
                        "name": name,
                        "path": p.to_string_lossy().to_string()
                    }));
                }
            }
        }
    }
    dirs.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    let parent = current_path
        .parent()
        .map(|p| p.to_string_lossy().to_string());
    Json(json!({
        "current": current_path.to_string_lossy().to_string(),
        "parent": parent,
        "directories": dirs
    }))
    .into_response()
}
