use std::collections::HashMap;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::api::plex::require_plex_user;
use crate::api::plex::xml::{media_container, respond, PlexNode};
use crate::api::{json_error, AppState};
use crate::auth::acl;
use super::nodes::item_nodes_batch;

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
    let _ = state.watcher.reload(&state.db);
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
            &state.updater,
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
    container = container.children(item_nodes_batch(&state, &user.id, &related, false));
    respond(container, &headers, &query)
}

pub async fn metadata_list_posters(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_list_artwork_common(state, id, "primary", headers, query).await
}

pub async fn metadata_list_arts(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_list_artwork_common(state, id, "backdrop", headers, query).await
}

async fn metadata_list_artwork_common(
    state: AppState,
    id: String,
    kind: &str,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let (posters, backdrops) = crate::api::admin_media::collect_artwork_candidates(&state, &item).await;
    let list = if kind == "backdrop" { backdrops } else { posters };
    let children: Vec<PlexNode> = list
        .into_iter()
        .map(|c| {
            let key = c.get("apply_url").and_then(|v| v.as_str()).or_else(|| c.get("key").and_then(|v| v.as_str())).unwrap_or("");
            let thumb = c.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let provider = c.get("source").and_then(|v| v.as_str()).unwrap_or("local");
            let selected = c.get("selected").and_then(|v| v.as_bool()).unwrap_or(false);
            PlexNode::new("Photo")
                .str("key", key)
                .str("ratingKey", key)
                .str("thumb", thumb)
                .str("provider", provider)
                .int("selected", if selected { 1 } else { 0 })
        })
        .collect();
    let container = PlexNode::new("MediaContainer")
        .int("size", children.len() as i64)
        .children(children);
    respond(container, &headers, &query)
}

pub async fn metadata_select_poster(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_select_artwork_common(state, id, "primary", headers, query).await
}

pub async fn metadata_select_art(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_select_artwork_common(state, id, "backdrop", headers, query).await
}

async fn metadata_select_artwork_common(
    state: AppState,
    id: String,
    kind: &str,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    let Some(url) = query.get("url").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 url 参数");
    };
    match crate::api::admin_media::apply_artwork_selection_core(&state, &item, kind, url).await {
        Ok(_) => {
            let path = if kind == "backdrop" {
                format!("/library/metadata/{}/art", item.id)
            } else {
                format!("/library/metadata/{}/thumb", item.id)
            };
            (StatusCode::OK, path).into_response()
        }
        Err((st, msg)) => json_error(st, &msg),
    }
}

pub async fn metadata_delete_poster(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_delete_artwork_common(state, id, "primary", headers, query).await
}

pub async fn metadata_delete_art(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    metadata_delete_artwork_common(state, id, "backdrop", headers, query).await
}

async fn metadata_delete_artwork_common(
    state: AppState,
    id: String,
    kind: &str,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(item) = state.db.get_media_item(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体条目不存在");
    };
    match crate::api::admin_media::clear_artwork_core(&state, &item, kind, true) {
        Ok(_) => StatusCode::OK.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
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
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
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
        prefer_ass: None,
    };
    let ctx = crate::core::subtitles::build_search_context(&state.db, &item);
    let res = crate::core::subtitles::search_subtitles_with_ctx(
        &settings,
        &state.subtitle_cache,
        &item,
        file,
        &ctx,
        &req,
        &std::collections::HashSet::new(),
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


/// GET /system/agents — 返回内置刮削代理注册清单（对齐 Plex 1.43.5 `sub_97da30`）
pub async fn system_agents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_plex_user(&state, &headers, &query) {
        return r;
    }
    let agents = crate::core::dict::plex_system_agents();
    let mut mc = media_container(agents.len() as i64);
    for &(id, name, types) in agents {
        mc = mc.child(
            PlexNode::new("Agent")
                .str("identifier", id)
                .str("hasPrefs", "1")
                .str("hasAttribution", "0")
                .str("primary", "1")
                .str("shortIdentifier", id)
                .child(
                    PlexNode::new("LanguageCode")
                        .str("code", crate::core::dict::DEFAULT_SCRAPE_LANGUAGE)
                        .str("code_en", "en-US"),
                )
                .str("title", name)
                .str("mediaType", types),
        );
    }
    respond(mc, &headers, &query)
}
