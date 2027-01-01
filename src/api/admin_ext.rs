use std::collections::HashMap;
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::time::Instant;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{json_error, require_user, AppState, JELLYFIN_COMPAT_VERSION, SERVER_VERSION};
use crate::auth::acl;
use crate::core::{scanner, scheduler, webhook};
use crate::db::{now_iso, MediaEditPatch, UserPreferencesRecord};

// ---------- WebSocket 实时管理事件总线 ----------

pub async fn admin_ws(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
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
    let event_rx = state.events.subscribe();
    let log_rx = state.logs.subscribe();
    ws.on_upgrade(move |socket| handle_admin_ws(socket, event_rx, log_rx))
}

async fn handle_admin_ws(
    mut socket: WebSocket,
    mut event_rx: tokio::sync::broadcast::Receiver<crate::core::events::ServerEvent>,
    mut log_rx: tokio::sync::broadcast::Receiver<crate::core::log_capture::LogEntry>,
) {
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(35));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                // 发送轻量应用层心跳帧以刷新前端 120s 看门狗，避免空闲页面周期性断连重连
                if socket.send(Message::Text(r#"{"channel":"ping"}"#.into())).await.is_err() {
                    break;
                }
            }
            ev = event_rx.recv() => {
                match ev {
                    Ok(event) => {
                        let payload = json!({ "channel": "event", "data": event }).to_string();
                        if socket.send(Message::Text(payload.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            lg = log_rx.recv() => {
                match lg {
                    Ok(entry) => {
                        let payload = json!({ "channel": "log", "data": entry }).to_string();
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

// ---------- Dictionaries ----------

pub async fn get_dictionaries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    Json(crate::core::dict::catalog()).into_response()
}

// ---------- Account & Preferences ----------

pub async fn get_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let prefs = state
        .db
        .get_user_preferences(&user.id)
        .unwrap_or_else(|_| UserPreferencesRecord::default_for(&user.id));
    let visible_libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    Json(json!({
        "user": {
            "id": user.id,
            "username": user.username,
            "is_admin": user.is_admin,
            "created_at": user.created_at,
        },
        "preferences": prefs,
        "libraries": visible_libs,
        "server_name": state.effective_server_name(),
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct UpdatePrefsReq {
    pub preferred_audio_language: Option<String>,
    pub preferred_subtitle_language: Option<String>,
    pub subtitle_mode: Option<u8>,
    pub auto_select_audio: Option<bool>,
    pub web_prefs: Option<Value>,
}

pub async fn update_account_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdatePrefsReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let mut prefs = state
        .db
        .get_user_preferences(&user.id)
        .unwrap_or_else(|_| UserPreferencesRecord::default_for(&user.id));
    if let Some(a) = req.preferred_audio_language {
        let norm = crate::core::dict::normalize_media_language(&a);
        prefs.preferred_audio_language = if norm.is_empty() {
            crate::core::dict::DEFAULT_MEDIA_LANGUAGE.to_string()
        } else {
            norm
        };
    }
    if let Some(s) = req.preferred_subtitle_language {
        let norm = crate::core::dict::normalize_media_language(&s);
        prefs.preferred_subtitle_language = if norm.is_empty() {
            crate::core::dict::DEFAULT_MEDIA_LANGUAGE.to_string()
        } else {
            norm
        };
    }
    if let Some(m) = req.subtitle_mode {
        prefs.subtitle_mode = m.min(2);
    }
    if let Some(auto) = req.auto_select_audio {
        prefs.auto_select_audio = auto;
    }
    if let Some(wp) = req.web_prefs {
        prefs.web_prefs = wp;
    }
    match state.db.save_user_preferences(&prefs) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Authorized Devices ----------

pub async fn list_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let filter = if user.is_admin
        && (!query.contains_key("scope") || query.get("scope").map(|s| s.as_str()) == Some("all"))
    {
        None
    } else {
        Some(user.id.as_str())
    };
    match state.db.list_all_tokens(filter) {
        Ok(tokens) => Json(tokens).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn revoke_device(
    State(state): State<AppState>,
    AxumPath(token_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let owner_filter = if user.is_admin {
        None
    } else {
        Some(user.id.as_str())
    };
    match state.db.revoke_token_by_id(&token_id, owner_filter) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => json_error(StatusCode::NOT_FOUND, "设备授权记录不存在或无权撤销"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Webhooks ----------

#[derive(Deserialize)]
pub struct WebhookReq {
    pub name: Option<String>,
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

pub async fn list_webhooks(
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
    match state.db.list_webhooks(None) {
        Ok(list) => Json(list).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn create_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<WebhookReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let url = req.url.trim();
    if let Err(e) = crate::core::net_guard::validate_outbound_url(url, false) {
        return json_error(StatusCode::BAD_REQUEST, &e);
    }
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未命名 Webhook");
    match state
        .db
        .create_webhook(&user.id, name, url, &req.events, req.enabled)
    {
        Ok(hook) => (StatusCode::CREATED, Json(hook)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn update_webhook(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<WebhookReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(existing) = state.db.get_webhook(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "Webhook 不存在");
    };
    let url = req.url.trim();
    if let Err(e) = crate::core::net_guard::validate_outbound_url(url, false) {
        return json_error(StatusCode::BAD_REQUEST, &e);
    }
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.name);
    let events = if req.events.is_empty() {
        existing.events
    } else {
        req.events
    };
    match state.db.update_webhook(&id, name, url, &events, req.enabled) {
        Ok(Some(hook)) => Json(hook).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Webhook 不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_webhook(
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
    if state.db.get_webhook(&id).ok().flatten().is_none() {
        return json_error(StatusCode::NOT_FOUND, "Webhook 不存在");
    }
    match state.db.delete_webhook(&id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn test_webhook(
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
    let Some(hook) = state.db.get_webhook(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "Webhook 不存在");
    };
    match webhook::send_test_webhook(&state.db, &hook, &state.effective_server_name()).await {
        Ok(code) => Json(json!({ "ok": true, "status": code })).into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

// ---------- Dashboard / Alerts / Jobs / Logs ----------

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    if !path.is_dir() {
        return 0;
    }
    if let Ok(entries) = fs::read_dir(path) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            } else if p.is_dir() {
                total += dir_size_bytes(&p);
            }
        }
    }
    total
}

fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.connect("192.0.2.1:80");
    let addr = sock.local_addr().ok()?;
    if addr.ip().is_loopback() || addr.ip().is_unspecified() {
        None
    } else {
        Some(addr.ip().to_string())
    }
}

pub async fn get_dashboard(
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
    let days = query
        .get("days")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(7)
        .clamp(1, 90);
    let counts = state.db.get_counts().unwrap_or_default();
    let collections_count = state.db.count_collections(None).unwrap_or(0);
    let playlists_count = state
        .db
        .count_playlists_for_user(&user.id, true)
        .unwrap_or(0);
    let trashed_count = state.db.count_trashed_items(None).unwrap_or(0);
    let analytics = state.db.get_dashboard_analytics(days).unwrap_or_default();
    let active_sessions = state.sessions.list_active();
    let recent_history = state.db.list_playback_history(20).unwrap_or_default();
    let recent_jobs = state.db.list_recent_scan_jobs(15).unwrap_or_default();
    let alerts_recent = state.db.list_alerts(None, None, 10).unwrap_or_default();
    let settings = state.db.get_settings().unwrap_or_default();
    let uptime_sec = (chrono::Utc::now() - state.started_at).num_seconds().max(0);

    let db_p = state.paths.db_path.clone();
    let img_p = state.paths.images_dir.clone();
    let logs_p = state.paths.logs_dir.clone();
    let tmp_p = state.paths.tmp_dir.clone();
    let backups_p = state
        .paths
        .db_path
        .parent()
        .unwrap_or(&state.paths.data_dir)
        .join("backups");
    let (db_size, cache_size, logs_size, tmp_size, backups_size) = tokio::task::spawn_blocking(move || {
        (
            dir_size_bytes(&db_p),
            dir_size_bytes(&img_p),
            dir_size_bytes(&logs_p),
            dir_size_bytes(&tmp_p),
            dir_size_bytes(&backups_p),
        )
    })
    .await
    .unwrap_or((0, 0, 0, 0, 0));

    Json(json!({
        "server_name": state.effective_server_name(),
        "server_id": state.config.server_id,
        "version": SERVER_VERSION,
        "jellyfin_compat": JELLYFIN_COMPAT_VERSION,
        "schema_version": state.db.schema_version(),
        "direct_play_only": true,
        "ffprobe_available": state.probe.has_ffprobe(),
        "uptime_sec": uptime_sec,
        "lan_ip": detect_lan_ip(),
        "port": state.config.port,
        "device_model": std::env::var("QNAP_MEDIA_HUB_DEVICE_MODEL").ok(),
        "platform_version": std::env::var("QNAP_MEDIA_HUB_PLATFORM_VERSION").ok(),
        "gdm_enabled": settings.gdm_enabled,
        "remote_access_enabled": settings.remote_access_enabled,
        "stats": counts,
        "collections_count": collections_count,
        "playlists_count": playlists_count,
        "trashed_count": trashed_count,
        "storage": {
            "db_bytes": db_size,
            "cache_bytes": cache_size,
            "logs_bytes": logs_size,
            "tmp_bytes": tmp_size,
            "backups_bytes": backups_size,
        },
        "analytics": analytics,
        "active_sessions": active_sessions,
        "history": recent_history,
        "recent_jobs": recent_jobs,
        "recent_alerts": alerts_recent,
    }))
    .into_response()
}

pub async fn get_activity(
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
    let active_sessions = state.sessions.list_active();
    let lib_names: HashMap<String, String> = state
        .db
        .list_libraries()
        .unwrap_or_default()
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let resolve_lib_name = |lid: Option<&str>| -> String {
        lid.and_then(|id| lib_names.get(id).cloned())
            .unwrap_or_else(|| {
                if lid.is_some() {
                    "未知媒体库".to_string()
                } else {
                    "全部媒体库".to_string()
                }
            })
    };

    let active_live = state.events.list_active_jobs();
    let mut live_by_scan_id: HashMap<i64, &crate::core::events::ActiveJobSnapshot> = HashMap::new();
    for live in &active_live {
        if let Some(sid) = live.scan_job_id {
            live_by_scan_id.insert(sid, live);
        }
    }

    let raw_recent_jobs = state.db.list_recent_scan_jobs(6).unwrap_or_default();
    let recent_jobs: Vec<serde_json::Value> = raw_recent_jobs
        .iter()
        .map(|j| {
            let mut v = serde_json::to_value(j).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "library_name".to_string(),
                    json!(resolve_lib_name(j.library_id.as_deref())),
                );
            }
            v
        })
        .collect();

    let raw_running_db: Vec<_> = state
        .db
        .list_recent_scan_jobs(20)
        .unwrap_or_default()
        .into_iter()
        .filter(|j| j.status == "running" || j.status == "paused")
        .collect();
    let mut seen_scan_ids = std::collections::HashSet::new();
    let mut running_jobs: Vec<serde_json::Value> = Vec::new();
    for j in &raw_running_db {
        seen_scan_ids.insert(j.id);
        let live = live_by_scan_id.get(&j.id).copied();
        let total = live.map(|l| l.total.max(j.total_files)).unwrap_or(j.total_files);
        let processed = live
            .map(|l| l.processed.max(j.processed_files))
            .unwrap_or(j.processed_files);
        let matched = live
            .map(|l| l.matched.max(j.matched_count))
            .unwrap_or(j.matched_count);
        let failed = live
            .map(|l| l.failed.max(j.failed_count))
            .unwrap_or(j.failed_count);
        let lib_name = live
            .and_then(|l| l.library_name.clone())
            .unwrap_or_else(|| resolve_lib_name(j.library_id.as_deref()));
        running_jobs.push(json!({
            "id": j.id,
            "job_id": format!("scan-{}", j.id),
            "job_type": "library.scan",
            "library_id": j.library_id,
            "library_name": lib_name,
            "status": live.map(|l| l.status.as_str()).unwrap_or(&j.status),
            "stage": live.map(|l| l.stage.as_str()).unwrap_or(if j.status == "paused" { "paused" } else { "scraping" }),
            "total_files": total,
            "processed_files": processed,
            "matched_count": matched,
            "failed_count": failed,
            "current_item": live.and_then(|l| l.current_item.clone()),
            "detail": live.and_then(|l| l.detail.clone()),
            "started_at": j.started_at,
            "updated_at": live.map(|l| l.updated_at.clone()).unwrap_or_else(|| j.started_at.clone()),
            "finished_at": j.finished_at,
            "error_message": j.error_message,
        }));
    }
    for live in &active_live {
        if live
            .scan_job_id
            .map(|sid| seen_scan_ids.contains(&sid))
            .unwrap_or(false)
        {
            continue;
        }
        let lib_name = live
            .library_name
            .clone()
            .unwrap_or_else(|| resolve_lib_name(live.library_id.as_deref()));
        running_jobs.push(json!({
            "id": live.scan_job_id,
            "job_id": live.job_id,
            "job_type": live.job_type,
            "library_id": live.library_id,
            "library_name": lib_name,
            "status": live.status,
            "stage": live.stage,
            "total_files": live.total,
            "processed_files": live.processed,
            "matched_count": live.matched,
            "failed_count": live.failed,
            "current_item": live.current_item,
            "detail": live.detail,
            "started_at": live.started_at,
            "updated_at": live.updated_at,
            "finished_at": serde_json::Value::Null,
            "error_message": serde_json::Value::Null,
        }));
    }
    let recent_alerts = state.db.list_alerts(None, None, 8).unwrap_or_default();
    let error_alerts_count = recent_alerts
        .iter()
        .filter(|a| a.level == "error")
        .count();
    let warn_alerts_count = recent_alerts
        .iter()
        .filter(|a| a.level == "warn")
        .count();

    Json(json!({
        "server_name": state.effective_server_name(),
        "active_sessions": active_sessions,
        "running_jobs": running_jobs,
        "recent_jobs": recent_jobs,
        "recent_alerts": recent_alerts,
        "error_alerts_count": error_alerts_count,
        "warn_alerts_count": warn_alerts_count,
    }))
    .into_response()
}

pub async fn terminate_session(
    State(state): State<AppState>,
    AxumPath(session_key): AxumPath<String>,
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
    if state
        .sessions
        .terminate_session(&state.db, &state.events, &session_key)
    {
        Json(json!({ "ok": true })).into_response()
    } else {
        json_error(StatusCode::NOT_FOUND, "活跃会话不存在或已结束")
    }
}

pub async fn list_alerts(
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
    let level = query.get("level").map(|s| s.as_str());
    let category = query.get("category").map(|s| s.as_str());
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100);
    match state.db.list_alerts(level, category, limit) {
        Ok(alerts) => Json(alerts).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn clear_alerts(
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
    match state.db.clear_alerts() {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn list_jobs(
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
    let raw_jobs = state.db.list_recent_scan_jobs(50).unwrap_or_default();
    let lib_names: HashMap<String, String> = state
        .db
        .list_libraries()
        .unwrap_or_default()
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let active_live = state.events.list_active_jobs();
    let mut live_by_scan_id: HashMap<i64, &crate::core::events::ActiveJobSnapshot> = HashMap::new();
    for live in &active_live {
        if let Some(sid) = live.scan_job_id {
            live_by_scan_id.insert(sid, live);
        }
    }
    let jobs: Vec<serde_json::Value> = raw_jobs
        .into_iter()
        .map(|j| {
            let live = if j.status == "running" || j.status == "paused" {
                live_by_scan_id.get(&j.id).copied()
            } else {
                None
            };
            let lib_name = j
                .library_id
                .as_deref()
                .and_then(|id| lib_names.get(id).cloned())
                .unwrap_or_else(|| {
                    if j.library_id.is_some() {
                        "未知媒体库".to_string()
                    } else {
                        "全部媒体库".to_string()
                    }
                });
            let mut v = serde_json::to_value(&j).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert("job_id".to_string(), json!(format!("scan-{}", j.id)));
                obj.insert("library_name".to_string(), json!(lib_name));
                if let Some(l) = live {
                    obj.insert("status".to_string(), json!(l.status));
                    obj.insert("total_files".to_string(), json!(l.total.max(j.total_files)));
                    obj.insert(
                        "processed_files".to_string(),
                        json!(l.processed.max(j.processed_files)),
                    );
                    obj.insert("matched_count".to_string(), json!(l.matched.max(j.matched_count)));
                    obj.insert("failed_count".to_string(), json!(l.failed.max(j.failed_count)));
                    obj.insert("stage".to_string(), json!(l.stage));
                    obj.insert("current_item".to_string(), json!(l.current_item));
                    obj.insert("detail".to_string(), json!(l.detail));
                }
            }
            v
        })
        .collect();
    let tasks = state.scheduler.list_tasks();
    Json(json!({
        "scan_jobs": jobs,
        "active_jobs": active_live,
        "scheduled_tasks": tasks,
        "active_sessions": state.sessions.list_active().len(),
    }))
    .into_response()
}

pub async fn pause_job(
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
    match state.events.pause_job(job_id.trim(), &state.db) {
        Ok(snap) => Json(json!({ "ok": true, "job": snap })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn resume_job(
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
    match state.events.resume_job(job_id.trim(), &state.db) {
        Ok(snap) => Json(json!({ "ok": true, "job": snap })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn stop_job(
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
    match state.events.stop_job(job_id.trim(), &state.db) {
        Ok(status) => Json(json!({ "ok": true, "status": status })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn list_logs(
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
    let level = query.get("level").map(|s| s.as_str());
    let q = query.get("q").map(|s| s.as_str());
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200);
    Json(state.logs.recent(level, q, limit)).into_response()
}

// ---------- Library Advanced Operations ----------

pub async fn refresh_library_metadata(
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
    match scanner::refresh_library_metadata(&state.db, &state.paths, &id, Some(&state.events)).await
    {
        Ok(count) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(id),
                    item_id: None,
                    reason: "refreshed".to_string(),
                });
            Json(json!({ "ok": true, "refreshed": count })).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn analyze_library(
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
    match scanner::analyze_library(&state.db, &state.probe, &id, Some(&state.events)).await {
        Ok(count) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(id),
                    item_id: None,
                    reason: "analyzed".to_string(),
                });
            Json(json!({ "ok": true, "probed": count })).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn empty_library_trash(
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
    match state.db.empty_trash(Some(&id)) {
        Ok(removed) => {
            if removed > 0 {
                state
                    .events
                    .publish(crate::core::events::ServerEvent::MediaChanged {
                        library_id: Some(id),
                        item_id: None,
                        reason: "deleted".to_string(),
                    });
            }
            Json(json!({ "ok": true, "removed": removed })).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Media Edit / Unmatch / Artwork / Delete ----------

pub async fn edit_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(patch): Json<MediaEditPatch>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.edit_media_item(&id, &patch) {
        Ok(Some(item)) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(item.library_id.clone()),
                    item_id: Some(item.id.clone()),
                    reason: "updated".to_string(),
                });
            if let Ok(settings) = state.db.get_settings() {
                if settings.write_nfo_on_save {
                    let db_c = state.db.clone();
                    let paths_c = state.paths.clone();
                    let item_id_c = item.id.clone();
                    let inc_art = settings.write_artwork_on_export;
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = crate::core::nfo_writer::export_item_nfo(
                            &db_c, &paths_c, &item_id_c, inc_art, true, true,
                        ) {
                            tracing::warn!(item_id = %item_id_c, error = %e, "保存元数据后自动回写 NFO 失败");
                        }
                    });
                }
            }
            Json(item).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "媒体条目不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn unmatch_media(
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
    match state.db.unmatch_media_item(&id) {
        Ok(Some(item)) => {
            state
                .events
                .publish(crate::core::events::ServerEvent::MediaChanged {
                    library_id: Some(item.library_id.clone()),
                    item_id: Some(item.id.clone()),
                    reason: "updated".to_string(),
                });
            Json(item).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "媒体条目不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct SetArtworkReq {
    pub image_type: String,
    pub url: String,
}

pub(crate) async fn download_and_store_artwork_url(
    state: &AppState,
    item_id: &str,
    kind: &str,
    raw_url: &str,
) -> Result<crate::api::admin_media::StoredArtwork, (StatusCode, String)> {
    let settings = state.db.get_settings().unwrap_or_default();
    let client = crate::core::net_guard::build_http_client(
        20,
        &settings.http_proxy,
        reqwest::redirect::Policy::none(),
        Some("Mozilla/5.0 QnapMediaHub/1.0"),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut current_url = raw_url.trim().to_string();
    let mut final_resp = None;
    for hop in 0..=5 {
        let allow_private = is_configured_metadata_origin(&current_url, &settings);
        crate::core::net_guard::validate_outbound_url_async(&current_url, allow_private)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

        let mut req = client.get(&current_url).header(
            reqwest::header::ACCEPT,
            "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
        );
        let matches_plex_origin = !settings.plex_metadata_url.trim().is_empty()
            && crate::core::net_guard::url_matches_allowed_host(
                &current_url,
                &settings.plex_metadata_url,
            );
        if matches_plex_origin && !settings.plex_metadata_token.trim().is_empty() {
            req = req.header("X-Plex-Token", settings.plex_metadata_token.trim());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("下载图片失败: {e}")))?;
        let status = resp.status();
        let is_redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if is_redirect {
            if hop == 5 {
                return Err((StatusCode::BAD_GATEWAY, "下载图片重定向次数过多".to_string()));
            }
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err((StatusCode::BAD_GATEWAY, "下载图片重定向缺少 Location".to_string()));
            };
            let base = reqwest::Url::parse(&current_url)
                .map_err(|_| (StatusCode::BAD_REQUEST, "无效的图片 URL".to_string()))?;
            let next = base
                .join(loc)
                .map_err(|_| (StatusCode::BAD_REQUEST, "无效的重定向地址".to_string()))?;
            current_url = next.to_string();
            continue;
        }
        final_resp = Some(resp);
        break;
    }

    let Some(resp) = final_resp else {
        return Err((StatusCode::BAD_GATEWAY, "下载图片失败".to_string()));
    };
    if !resp.status().is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("下载图片失败: HTTP {}", resp.status().as_u16()),
        ));
    }
    let bytes = crate::core::net_guard::read_response_bytes_limited(resp, 15 * 1024 * 1024)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    crate::api::admin_media::save_uploaded_artwork_bytes(&state.paths, item_id, kind, &bytes)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}

pub async fn set_media_artwork(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<SetArtworkReq>,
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
    let kind = crate::api::admin_media::normalize_artwork_kind(&req.image_type);
    let (dest, key, deduplicated, dims) =
        match download_and_store_artwork_url(&state, &item.id, kind, &req.url).await {
            Ok(v) => v,
            Err((st, msg)) => return json_error(st, &msg),
        };
    let mut imgs = item.image_paths.clone();
    let p_str = dest.to_string_lossy().to_string();
    match kind {
        "backdrop" => imgs.backdrop = Some(p_str),
        "thumb" => imgs.thumb = Some(p_str),
        "logo" => imgs.logo = Some(p_str),
        _ => imgs.primary = Some(p_str),
    }
    let locked_fields = match state.db.update_item_artwork_and_lock(
        &id,
        &imgs,
        crate::api::admin_media::artwork_lock_field(kind),
        None,
    ) {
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
        "dimensions": dims.map(|(w, h)| format!("{w}×{h}")),
        "locked_fields": locked_fields
    }))
    .into_response()
}

fn is_configured_metadata_origin(target: &str, settings: &crate::db::AppSettings) -> bool {
    let candidates = [
        settings.plex_metadata_url.as_str(),
        settings.tmdb_image_base.as_str(),
        settings.tmdb_api_base.as_str(),
    ];
    candidates.iter().any(|base| {
        !base.trim().is_empty() && crate::core::net_guard::url_matches_allowed_host(target, base)
    })
}

/// 同源元数据图片预览代理（供 Fix Match 候选列表与编辑海报/背景画廊绕开严格 CSP `img-src 'self'` 并复用服务端 `http_proxy`）。
pub async fn proxy_metadata_image(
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
    let Some(raw_url) = query.get("url").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "缺少 url 参数");
    };
    if raw_url.len() > 2048 {
        return json_error(StatusCode::BAD_REQUEST, "图片 URL 过长");
    }

    let settings = state.db.get_settings().unwrap_or_default();
    let client = match crate::core::net_guard::build_http_client(
        12,
        &settings.http_proxy,
        reqwest::redirect::Policy::none(),
        Some("Mozilla/5.0 QnapMediaHub/1.0"),
    ) {
        Ok(c) => c,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    let mut current_url = raw_url.to_string();
    let mut final_resp = None;
    for hop in 0..=5 {
        let allow_private = is_configured_metadata_origin(&current_url, &settings);
        if let Err(e) =
            crate::core::net_guard::validate_outbound_url_async(&current_url, allow_private).await
        {
            return json_error(StatusCode::BAD_REQUEST, &e);
        }

        let mut req = client.get(&current_url).header(
            reqwest::header::ACCEPT,
            "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
        );
        let matches_plex_origin = !settings.plex_metadata_url.trim().is_empty()
            && crate::core::net_guard::url_matches_allowed_host(
                &current_url,
                &settings.plex_metadata_url,
            );
        if matches_plex_origin && !settings.plex_metadata_token.trim().is_empty() {
            req = req.header("X-Plex-Token", settings.plex_metadata_token.trim());
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::BAD_GATEWAY, &format!("拉取预览图失败: {e}")),
        };

        let status = resp.status();
        let is_redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if is_redirect {
            if hop == 5 {
                return json_error(StatusCode::BAD_GATEWAY, "预览图重定向次数过多");
            }
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json_error(StatusCode::BAD_GATEWAY, "预览图重定向缺少 Location");
            };
            let Ok(base) = reqwest::Url::parse(&current_url) else {
                return json_error(StatusCode::BAD_REQUEST, "无效的预览图 URL");
            };
            let Ok(next) = base.join(loc) else {
                return json_error(StatusCode::BAD_REQUEST, "无效的重定向地址");
            };
            current_url = next.to_string();
            continue;
        }

        final_resp = Some(resp);
        break;
    }

    let Some(resp) = final_resp else {
        return json_error(StatusCode::BAD_GATEWAY, "预览图请求失败");
    };
    if !resp.status().is_success() {
        return json_error(
            StatusCode::BAD_GATEWAY,
            &format!("预览图返回 HTTP {}", resp.status().as_u16()),
        );
    }

    let bytes = match crate::core::net_guard::read_response_bytes_limited(resp, 8 * 1024 * 1024).await
    {
        Ok(b) if !b.is_empty() => b,
        _ => return json_error(StatusCode::BAD_REQUEST, "预览图为空或超过 8MB 上限"),
    };

    let content_type = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Jpeg) => "image/jpeg",
        Ok(image::ImageFormat::Png) => "image/png",
        Ok(image::ImageFormat::WebP) => "image/webp",
        Ok(image::ImageFormat::Gif) => "image/gif",
        _ => return json_error(StatusCode::BAD_REQUEST, "目标地址未返回受支持的图片格式"),
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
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

pub async fn delete_media(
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
    let delete_files = query
        .get("delete_files")
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false);
    let settings = state.db.get_settings().unwrap_or_default();
    if delete_files && !settings.allow_media_deletion {
        return json_error(
            StatusCode::FORBIDDEN,
            "当前全局设置未开启「允许从磁盘删除媒体文件」",
        );
    }
    let lib_roots: Vec<PathBuf> = if delete_files {
        state
            .db
            .get_library(&item.library_id)
            .ok()
            .flatten()
            .map(|l| {
                l.paths
                    .iter()
                    .filter_map(|p| fs::canonicalize(p).ok())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let paths = match state.db.delete_media_item(&id) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let mut files_removed = 0usize;
    if delete_files {
        for raw in paths {
            let p = Path::new(&raw);
            if let Ok(canon) = fs::canonicalize(p) {
                if lib_roots.iter().any(|r| canon.starts_with(r)) && fs::remove_file(&canon).is_ok()
                {
                    files_removed += 1;
                }
            }
        }
    }
    state
        .events
        .publish(crate::core::events::ServerEvent::MediaChanged {
            library_id: Some(item.library_id.clone()),
            item_id: Some(item.id.clone()),
            reason: "deleted".to_string(),
        });
    Json(json!({ "ok": true, "files_removed": files_removed })).into_response()
}

// ---------- Maintenance & Diagnostics ----------

pub async fn maintenance_optimize_db(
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
    let db_c = state.db.clone();
    let res = tokio::task::spawn_blocking(move || db_c.run_optimize())
        .await
        .unwrap_or_else(|e| Err(format!("维护任务异常: {e}")));
    match res {
        Ok(()) => {
            state.events.emit_alert(
                &state.db,
                "info",
                "maintenance",
                "数据库优化完成",
                Some("已执行 SQLite PRAGMA optimize"),
            );
            Json(json!({ "ok": true, "message": "SQLite PRAGMA optimize 完成" })).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn maintenance_clean_bundles(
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
    let db_c = state.db.clone();
    let paths_c = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || scheduler::clean_bundles(&db_c, &paths_c))
        .await
        .unwrap_or_else(|e| Err(format!("清理任务异常: {e}")));
    match res {
        Ok((removed_imgs, removed_tmp, freed)) => Json(json!({
            "ok": true,
            "removed_images": removed_imgs,
            "removed_tmp": removed_tmp,
            "freed_bytes": freed,
            "message": format!("已清理 {removed_imgs} 个孤立图片、{removed_tmp} 个临时文件（释放 {freed} B）")
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn maintenance_empty_trash(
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
    let db_c = state.db.clone();
    let res = tokio::task::spawn_blocking(move || db_c.empty_trash(None))
        .await
        .unwrap_or_else(|e| Err(format!("清空回收站异常: {e}")));
    match res {
        Ok(removed) => {
            if removed > 0 {
                state
                    .events
                    .publish(crate::core::events::ServerEvent::MediaChanged {
                        library_id: None,
                        item_id: None,
                        reason: "deleted".to_string(),
                    });
            }
            Json(json!({
                "ok": true,
                "removed": removed,
                "message": format!("已清空全局回收站，移除 {removed} 条失效记录")
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn maintenance_backup_db(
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
    let keep = state
        .db
        .get_settings()
        .map(|s| s.butler_backup_keep)
        .unwrap_or(4);
    let db_c = state.db.clone();
    let paths_c = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || {
        scheduler::create_database_backup(&db_c, &paths_c, keep)
    })
    .await
    .unwrap_or_else(|e| Err(format!("备份任务异常: {e}")));
    match res {
        Ok((name, size, pruned)) => {
            state.events.emit_alert(
                &state.db,
                "info",
                "maintenance",
                "手动数据库备份完成",
                Some(&format!("{name} ({size} B)")),
            );
            Json(json!({
                "ok": true,
                "name": name,
                "size": size,
                "pruned": pruned,
                "message": format!("已备份 {name}（{size} B）")
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn maintenance_list_backups(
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
    Json(scheduler::list_database_backups(&state.paths)).into_response()
}

pub async fn download_logs(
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
    let log_file = state.paths.logs_dir.join("qnap-media-hub.log");
    let mut body = String::new();
    body.push_str(&format!(
        "=== QnapMediaHub 诊断日志 ({}) ===\n版本: {}\nSchema: v{}\nffprobe: {}\n导出时间: {}\n\n",
        state.effective_server_name(),
        SERVER_VERSION,
        state.db.schema_version(),
        if state.probe.has_ffprobe() { "可用" } else { "未安装" },
        now_iso()
    ));
    let mem = state.logs.export_text();
    if !mem.is_empty() {
        body.push_str("--- 内存环形缓冲区 ---\n");
        body.push_str(&mem);
    } else if let Ok(mut file) = fs::File::open(&log_file) {
        use std::io::{Read, Seek, SeekFrom};
        const MAX_TAIL: u64 = 256 * 1024;
        if let Ok(meta) = file.metadata() {
            let start = meta.len().saturating_sub(MAX_TAIL);
            let _ = file.seek(SeekFrom::Start(start));
            let mut buf = Vec::new();
            let _ = file.take(MAX_TAIL).read_to_end(&mut buf);
            body.push_str("--- 磁盘日志尾部 ---\n");
            body.push_str(&String::from_utf8_lossy(&buf));
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"qnap-media-hub-logs.txt\""),
        )
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn download_database(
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
    let _ = fs::create_dir_all(&state.paths.tmp_dir);
    let tmp_backup = state.paths.tmp_dir.join(format!(
        "db-export-{}.db",
        uuid::Uuid::new_v4().simple()
    ));
    let db_c = state.db.clone();
    let backup_path_c = tmp_backup.clone();
    if let Err(e) = tokio::task::spawn_blocking(move || db_c.vacuum_into_backup(&backup_path_c))
        .await
        .unwrap_or_else(|e| Err(format!("导出任务异常: {e}")))
    {
        let _ = fs::remove_file(&tmp_backup);
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let file = match tokio::fs::File::open(&tmp_backup).await {
        Ok(f) => f,
        Err(_) => {
            let _ = fs::remove_file(&tmp_backup);
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "打开数据库快照失败");
        }
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        let _ = fs::remove_file(&tmp_backup);
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "导出数据库快照为空");
    }
    // 使用 Drop guard + 流式读取，确保客户端中途断连取消时也立即清理临时快照文件
    struct TempFileGuard(Option<std::path::PathBuf>);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = fs::remove_file(p);
            }
        }
    }
    let guard = TempFileGuard(Some(tmp_backup));
    let stream = tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024);
    let body = axum::body::Body::from_stream(futures_util::stream::unfold(
        (stream, guard),
        |(mut st, guard)| async move {
            use futures_util::StreamExt;
            st.next().await.map(|item| (item, (st, guard)))
        },
    ));
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"qnap-media-hub-backup.db\""),
        )
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ---------- Network & Agent Tests ----------

pub async fn test_agent(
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
    let settings = state.db.get_settings().unwrap_or_default();
    let target = query
        .get("target")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    // 若指定测试 Plex 默认刮削服务，或默认模式下已配置 Plex Token / 自定义提供端地址
    let machine_id = state.db.get_or_create_machine_id();
    let plex_client =
        crate::core::plex_agent::PlexAgentClient::from_settings(&settings, None, None, &machine_id);
    let should_test_plex = target == "plex" || (target.is_empty() && plex_client.is_some());
    if should_test_plex {
        let Some(pc) = plex_client else {
            return Json(json!({
                "ok": false,
                "provider": "plex_metadata",
                "message": "请先启用 Plex 默认刮削服务，并填写自有 X-Plex-Token 或自定义兼容提供端地址"
            }))
            .into_response();
        };
        let started = Instant::now();
        return match pc.discover_fresh().await {
            Ok(f) => {
                let ms = started.elapsed().as_millis();
                let provider_status = pc.provider_status();
                Json(json!({
                    "ok": true,
                    "provider": "plex_metadata",
                    "status": 200,
                    "latency_ms": ms,
                    "title": f.title,
                    "identifier": f.identifier,
                    "feature_count": f.feature_count,
                    "provider_status": provider_status,
                    "message": format!(
                        "Plex 默认刮削服务（{}）连通正常（{} 个 Feature，{} ms）",
                        f.title, f.feature_count, ms
                    )
                }))
                .into_response()
            }
            Err(e) => {
                let provider_status = pc.provider_status();
                Json(json!({
                    "ok": false,
                    "provider": "plex_metadata",
                    "error": e,
                    "provider_status": provider_status,
                    "message": format!("Plex 默认刮削服务连接失败：{e}")
                }))
                .into_response()
            }
        };
    }

    let (provider, test_url, allowed_bases): (&str, String, Vec<&str>) = if target == "tmdb"
        || (target.is_empty() && !settings.tmdb_api_key.trim().is_empty())
    {
        if settings.tmdb_api_key.trim().is_empty() {
            return Json(json!({
                "ok": false,
                "provider": "tmdb",
                "message": "未配置 TMDB API Key"
            }))
            .into_response();
        }
        let base = settings.tmdb_api_base.trim().trim_end_matches('/');
        (
            "tmdb",
            format!(
                "{base}/configuration?api_key={}",
                urlencoding::encode(settings.tmdb_api_key.trim())
            ),
            vec![base],
        )
    } else {
        (
            "public_meta",
            "https://api.tvmaze.com/search/shows?q=dune".to_string(),
            vec![],
        )
    };

    let has_proxy = !settings.http_proxy.trim().is_empty();
    let client = match crate::core::net_guard::build_safe_http_client(
        8,
        settings.http_proxy.trim(),
        None,
        &allowed_bases,
    ) {
        Ok(c) => c,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };

    let started = Instant::now();
    match crate::core::net_guard::send_get_with_safe_redirects(
        &client,
        &test_url,
        HeaderMap::new(),
        3,
        &allowed_bases,
        has_proxy,
    )
    .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let ms = started.elapsed().as_millis();
            Json(json!({
                "ok": status < 400,
                "provider": provider,
                "status": status,
                "latency_ms": ms,
                "message": if status < 400 {
                    format!("{provider} 连通正常（HTTP {status}，{ms} ms）")
                } else {
                    format!("{provider} 返回异常状态码 HTTP {status}")
                }
            }))
            .into_response()
        }
        Err(e) => {
            let safe_err = crate::core::log_capture::redact_secrets(&e);
            Json(json!({
                "ok": false,
                "provider": provider,
                "error": safe_err,
                "message": format!("{provider} 连接失败：{safe_err}")
            }))
        }
        .into_response(),
    }
}

pub async fn test_remote(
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
    let settings = state.db.get_settings().unwrap_or_default();
    let lan_ip = detect_lan_ip();
    let local_url = lan_ip
        .as_deref()
        .map(|ip| format!("http://{ip}:{}", state.config.port))
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", state.config.port));

    let public_check = if !settings.public_url.trim().is_empty() {
        let target = format!("{}/healthz", settings.public_url.trim().trim_end_matches('/'));
        match crate::core::net_guard::build_safe_http_client(6, "", None, &[]) {
            Ok(c) => {
                let started = Instant::now();
                match crate::core::net_guard::send_get_with_safe_redirects(
                    &c,
                    &target,
                    HeaderMap::new(),
                    3,
                    &[],
                    false,
                )
                .await
                {
                    Ok(r) => json!({
                        "reachable": r.status().is_success(),
                        "status": r.status().as_u16(),
                        "latency_ms": started.elapsed().as_millis(),
                        "url": target
                    }),
                    Err(e) => json!({
                        "reachable": false,
                        "error": crate::core::log_capture::redact_secrets(&e),
                        "url": target
                    }),
                }
            }
            Err(e) => json!({ "reachable": false, "error": e }),
        }
    } else {
        json!({ "configured": false })
    };

    Json(json!({
        "lan_ip": lan_ip,
        "local_port": state.config.port,
        "local_url": local_url,
        "remote_access_enabled": settings.remote_access_enabled,
        "public_url": settings.public_url,
        "public_port": settings.public_port,
        "public_check": public_check,
    }))
    .into_response()
}

// ---------- GitHub Auto-Updater ----------

pub async fn updater_status(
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
    Json(state.updater.get_status(&state.db, &state.paths)).into_response()
}

pub async fn updater_check(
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
    match state
        .updater
        .check_for_updates(&state.db, &state.paths, Some(&state.events))
        .await
    {
        Ok(snap) => Json(snap).into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
    }
}

#[derive(Deserialize, Default)]
pub struct UpdaterInstallReq {
    #[serde(default)]
    pub download_only: bool,
    #[serde(default)]
    pub sync: bool,
}

pub async fn updater_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<UpdaterInstallReq>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    if req.sync {
        return match state
            .updater
            .execute_update_now(
                state.db.clone(),
                state.paths.clone(),
                state.events.clone(),
                req.download_only,
            )
            .await
        {
            Ok(snap) => Json(snap).into_response(),
            Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
        };
    }
    match state
        .updater
        .start_update(
            state.db.clone(),
            state.paths.clone(),
            state.events.clone(),
            req.download_only,
        )
        .await
    {
        Ok(snap) => (StatusCode::ACCEPTED, Json(snap)).into_response(),
        Err(e) if e.contains("无需升级") => json_error(StatusCode::BAD_REQUEST, &e),
        Err(e) => json_error(StatusCode::CONFLICT, &e),
    }
}

#[derive(Deserialize)]
pub struct DownloadTicketRequest {
    pub kind: String,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub file_id: Option<String>,
}

/// 签发短期（60s）、单资源作用域限定的流式下载票据，避免前端大文件 `fetch().blob()` OOM 或暴露会话 Token。
pub async fn issue_download_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<DownloadTicketRequest>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let scope = match req.kind.trim() {
        "media_file" => {
            let item_id = req.item_id.as_deref().unwrap_or("").trim();
            let file_id = req.file_id.as_deref().unwrap_or("").trim();
            if item_id.is_empty() || file_id.is_empty() {
                return json_error(StatusCode::BAD_REQUEST, "缺少 item_id 或 file_id");
            }
            if !acl::can_access_item(&state.db, &user, item_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权下载该媒体文件");
            }
            let Some(file) = state.db.get_media_file_by_id(file_id).ok().flatten() else {
                return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
            };
            if file.item_id != item_id {
                return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
            }
            format!("media_file:{item_id}:{file_id}")
        }
        "updater_package" => {
            if let Err(r) = acl::require_admin(&user) {
                return r;
            }
            if state.updater.get_downloaded_package_path(&state.paths).is_none() {
                return json_error(StatusCode::NOT_FOUND, "暂无已校验完成的可下载更新包");
            }
            "updater_package".to_string()
        }
        _ => return json_error(StatusCode::BAD_REQUEST, "不支持的下载票据类型"),
    };
    let ticket = state.download_tickets.issue(scope);
    Json(json!({
        "ticket": ticket,
        "expires_in": 60
    }))
    .into_response()
}

pub async fn updater_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let ticket_ok = if let Some(ticket) = query.get("ticket").filter(|s| !s.trim().is_empty()) {
        if !state.download_tickets.consume(ticket, "updater_package") {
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
        if let Err(r) = acl::require_admin(&user) {
            return r;
        }
    }
    let Some((full_path, filename)) = state.updater.get_downloaded_package_path(&state.paths) else {
        return json_error(StatusCode::NOT_FOUND, "暂无已校验完成的可下载更新包");
    };
    let file = match tokio::fs::File::open(&full_path).await {
        Ok(f) => f,
        Err(_) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "打开更新包失败"),
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let safe_name = filename.replace('"', "_").replace(['\r', '\n'], "");
    let disp = format!("attachment; filename=\"{safe_name}\"");
    let stream = tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024);
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::CONTENT_DISPOSITION, disp)
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "响应构造失败"))
}

pub async fn updater_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Body,
) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }

    let filename = query
        .get("filename")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if filename.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "缺少更新包文件名参数 filename");
    }
    if !crate::core::updater::is_safe_update_filename(filename) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "更新包文件名非法：仅支持安全命名的 .qpkg 文件",
        );
    }

    let parse_flag = |key: &str| {
        query
            .get(key)
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    };
    let allow_downgrade = parse_flag("allow_downgrade");
    let download_only = parse_flag("download_only");

    let part_path = match state.updater.try_begin_manual_upload(&state.paths, filename) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::CONFLICT, &e),
    };

    // Cancel-safety 守卫：客户端中途断连导致 Future 被 Drop 时自动清理 .part 并释放 updater.busy 锁
    struct ManualUploadGuard {
        updater: crate::core::updater::UpdaterManager,
        paths: std::sync::Arc<crate::config::AppPaths>,
        part_path: std::path::PathBuf,
        armed: bool,
    }
    impl ManualUploadGuard {
        fn disarm(&mut self) {
            self.armed = false;
        }
        fn abort_with(&mut self, msg: &str) {
            if self.armed {
                self.armed = false;
                self.updater
                    .abort_manual_upload(&self.paths, &self.part_path, msg);
            }
        }
    }
    impl Drop for ManualUploadGuard {
        fn drop(&mut self) {
            if self.armed {
                self.updater.abort_manual_upload(
                    &self.paths,
                    &self.part_path,
                    "客户端连接中断，已自动取消上传并释放更新锁",
                );
            }
        }
    }
    let mut upload_guard = ManualUploadGuard {
        updater: state.updater.clone(),
        paths: state.paths.clone(),
        part_path: part_path.clone(),
        armed: true,
    };

    let mut out_file = match tokio::fs::File::create(&part_path).await {
        Ok(f) => f,
        Err(e) => {
            let msg = format!("创建临时更新文件失败: {e}");
            upload_guard.abort_with(&msg);
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &msg);
        }
    };

    let mut stream = body.into_data_stream();
    let mut total_written: u64 = 0;
    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(out_file);
                let msg = format!("接收上传更新包流失败: {e}");
                upload_guard.abort_with(&msg);
                return json_error(StatusCode::BAD_REQUEST, &msg);
            }
        };
        total_written = total_written.saturating_add(chunk.len() as u64);
        if total_written > crate::core::updater::MAX_UPLOAD_QPKG_BYTES {
            drop(out_file);
            let msg = format!(
                "更新包体积超过上限（最大 {} MB）",
                crate::core::updater::MAX_UPLOAD_QPKG_BYTES / (1024 * 1024)
            );
            upload_guard.abort_with(&msg);
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, &msg);
        }
        if let Err(e) = out_file.write_all(&chunk).await {
            drop(out_file);
            let msg = format!("写入临时更新包失败: {e}");
            upload_guard.abort_with(&msg);
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &msg);
        }
    }
    if let Err(e) = out_file.flush().await {
        drop(out_file);
        let msg = format!("刷新临时更新包失败: {e}");
        upload_guard.abort_with(&msg);
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &msg);
    }
    drop(out_file);

    if total_written == 0 {
        let msg = "上传的更新包为空文件".to_string();
        upload_guard.abort_with(&msg);
        return json_error(StatusCode::BAD_REQUEST, &msg);
    }

    // finalize_manual_upload 接管 busy 锁生命周期（自带 BusyReset Drop 守卫）
    upload_guard.disarm();
    match state.updater.finalize_manual_upload(
        &state.db,
        &state.paths,
        &state.events,
        filename,
        &part_path,
        allow_downgrade,
        download_only,
    ) {
        Ok((snap, uploaded_version, version_relation)) => {
            let status = if snap.phase == "installing" {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            let mut val = serde_json::to_value(&snap).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("uploaded_version".to_string(), json!(uploaded_version));
                obj.insert("version_relation".to_string(), json!(version_relation));
            }
            (status, Json(val)).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn updater_log(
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
    let max_lines = query
        .get("lines")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(10, 1000);
    let log = state.updater.read_updater_log(&state.paths, max_lines);
    Json(json!({ "log": log })).into_response()
}

// ---------- NFO 回写导出 ----------

#[derive(Deserialize, Default)]
pub struct ExportNfoRequest {
    #[serde(default)]
    pub include_artwork: Option<bool>,
    #[serde(default)]
    pub include_episodes: Option<bool>,
    #[serde(default)]
    pub overwrite: Option<bool>,
}

pub async fn export_media_nfo(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let req: ExportNfoRequest = if body.is_empty() {
        ExportNfoRequest::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let settings = state.db.get_settings().unwrap_or_default();
    let include_artwork = req.include_artwork.unwrap_or(settings.write_artwork_on_export);
    let include_episodes = req.include_episodes.unwrap_or(true);
    let overwrite = req.overwrite.unwrap_or(true);
    let db_c = state.db.clone();
    let paths_c = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || {
        crate::core::nfo_writer::export_item_nfo(
            &db_c,
            &paths_c,
            &id,
            include_artwork,
            include_episodes,
            overwrite,
        )
    })
    .await
    .unwrap_or_else(|e| Err(format!("导出任务异常: {e}")));
    match res {
        Ok(out) => Json(out).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn export_library_nfo(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let req: ExportNfoRequest = if body.is_empty() {
        ExportNfoRequest::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let settings = state.db.get_settings().unwrap_or_default();
    let include_artwork = req.include_artwork.unwrap_or(settings.write_artwork_on_export);
    let overwrite = req.overwrite.unwrap_or(false);
    let db_c = state.db.clone();
    let paths_c = state.paths.clone();
    let res = tokio::task::spawn_blocking(move || {
        crate::core::nfo_writer::export_library_nfo(
            &db_c,
            &paths_c,
            &id,
            include_artwork,
            overwrite,
        )
    })
    .await
    .unwrap_or_else(|e| Err(format!("批量导出任务异常: {e}")));
    match res {
        Ok(out) => Json(out).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- 媒体库体检 / 治理中心 ----------

pub async fn audit_library(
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
    let library_id = query
        .get("library_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tab = query
        .get("tab")
        .cloned()
        .unwrap_or_else(|| "unmatched".to_string());
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50);
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let db_c = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db_c.audit_query(library_id.as_deref(), &tab, limit, offset)
    })
    .await
    .unwrap_or_else(|e| Err(format!("体检查询异常: {e}")));
    match res {
        Ok(r) => Json(r).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- 数据库安全还原 ----------

#[derive(Deserialize)]
pub struct RestoreBackupRequest {
    pub name: String,
}

pub async fn maintenance_restore_db(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<RestoreBackupRequest>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let name = req.name.trim();
    if name.is_empty()
        || !name.ends_with(".db")
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return json_error(StatusCode::BAD_REQUEST, "无效的备份文件名");
    }
    let _scan_guard = match crate::core::scanner::try_reserve_all_scan(&state.paths) {
        Ok(g) => g,
        Err(_) => {
            return json_error(
                StatusCode::CONFLICT,
                "当前有媒体库正在扫描，请先等待或停止扫描后再执行数据库还原",
            )
        }
    };
    let backup_dir = state
        .paths
        .db_path
        .parent()
        .unwrap_or(&state.paths.data_dir)
        .join("backups");
    let candidate = backup_dir.join(name);
    let db_c = state.db.clone();
    let backup_dir_c = backup_dir.clone();
    let name_owned = name.to_string();
    let res = tokio::task::spawn_blocking(move || {
        db_c.restore_from_file(&candidate, &backup_dir_c)
    })
    .await
    .unwrap_or_else(|e| Err(format!("数据库还原任务异常: {e}")));
    match res {
        Ok(pre_name) => {
            let _ = state.watcher.reload(&state.db);
            state.events.emit_alert(
                &state.db,
                "warning",
                "maintenance",
                "数据库已从历史备份还原",
                Some(&format!("来源: {name_owned}，前置快照: {pre_name}")),
            );
            state
                .events
                .publish(crate::core::events::ServerEvent::LibraryUpdated { library_id: None });
            Json(json!({
                "ok": true,
                "restored_from": name_owned,
                "pre_restore_backup": pre_name,
                "message": format!("数据库已还原，已自动保留前置快照 {pre_name}")
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn maintenance_restore_db_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Body,
) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    const MAX_UPLOAD_BYTES: u64 = 256 * 1024 * 1024;
    if let Err(e) = fs::create_dir_all(&state.paths.tmp_dir) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("创建临时目录失败: {e}"));
    }
    let tmp_path = state
        .paths
        .tmp_dir
        .join(format!("restore-upload-{}.db", uuid::Uuid::new_v4().simple()));
    struct Guard(std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _guard = Guard(tmp_path.clone());

    let mut file = match tokio::fs::File::create(&tmp_path).await {
        Ok(f) => f,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("写入临时文件失败: {e}")),
    };
    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let Ok(bytes) = chunk else {
            return json_error(StatusCode::BAD_REQUEST, "上传流读取中断");
        };
        written = written.saturating_add(bytes.len() as u64);
        if written > MAX_UPLOAD_BYTES {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "上传备份文件超过 256MB 限制");
        }
        if file.write_all(&bytes).await.is_err() {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "写入上传备份失败");
        }
    }
    if file.flush().await.is_err() {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "刷新上传备份失败");
    }
    drop(file);

    let _scan_guard = match crate::core::scanner::try_reserve_all_scan(&state.paths) {
        Ok(g) => g,
        Err(_) => {
            return json_error(
                StatusCode::CONFLICT,
                "当前有媒体库正在扫描，请先等待或停止扫描后再执行数据库还原",
            )
        }
    };
    let backup_dir = state
        .paths
        .db_path
        .parent()
        .unwrap_or(&state.paths.data_dir)
        .join("backups");
    let db_c = state.db.clone();
    let cand_c = tmp_path.clone();
    let backup_dir_c = backup_dir.clone();
    let res = tokio::task::spawn_blocking(move || db_c.restore_from_file(&cand_c, &backup_dir_c))
        .await
        .unwrap_or_else(|e| Err(format!("数据库还原任务异常: {e}")));
    match res {
        Ok(pre_name) => {
            let _ = state.watcher.reload(&state.db);
            state.events.emit_alert(
                &state.db,
                "warning",
                "maintenance",
                "数据库已从上传文件还原",
                Some(&format!("前置快照: {pre_name}")),
            );
            state
                .events
                .publish(crate::core::events::ServerEvent::LibraryUpdated { library_id: None });
            Json(json!({
                "ok": true,
                "pre_restore_backup": pre_name,
                "message": format!("数据库已从上传文件还原，前置快照：{pre_name}")
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- 老用户观影进度迁移（导出 / 导入） ----------

pub async fn export_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let target_uid = query
        .get("user_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| user.id.clone());
    if target_uid != user.id && !user.is_admin {
        return json_error(StatusCode::FORBIDDEN, "仅管理员可导出其他用户的观影进度");
    }
    let db_c = state.db.clone();
    let uid_c = target_uid.clone();
    let res = tokio::task::spawn_blocking(move || {
        crate::core::progress_sync::export_user_progress(&db_c, &uid_c)
    })
    .await
    .unwrap_or_else(|e| Err(format!("导出进度异常: {e}")));
    match res {
        Ok(bundle) => {
            let body = serde_json::to_string_pretty(&bundle).unwrap_or_else(|_| "{}".to_string());
            Response::builder()
                .status(StatusCode::OK)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json; charset=utf-8"),
                )
                .header(
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_static(
                        "attachment; filename=\"qnap-media-hub-progress.json\"",
                    ),
                )
                .body(axum::body::Body::from(body))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct ImportProgressRequest {
    #[serde(default = "default_auto_fmt")]
    pub format: String,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default = "default_merge_mode")]
    pub merge_mode: String,
    #[serde(default)]
    pub dry_run: bool,
    pub data: Value,
}

fn default_auto_fmt() -> String {
    "auto".to_string()
}

fn default_merge_mode() -> String {
    "merge".to_string()
}

pub async fn import_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ImportProgressRequest>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let target_uid = req
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&user.id)
        .to_string();
    let Some(target_user) = state.db.get_user_by_id(&target_uid).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "目标用户不存在");
    };
    let (fmt_detected, entries) =
        match crate::core::progress_sync::parse_progress_payload(&req.format, &req.data) {
            Ok(v) => v,
            Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
        };
    let allowed = acl::visible_library_ids(&state.db, &target_user).unwrap_or(None);
    let db_c = state.db.clone();
    let merge_c = req.merge_mode.clone();
    let dry_run = req.dry_run;
    let res = tokio::task::spawn_blocking(move || {
        crate::core::progress_sync::import_user_progress(
            &db_c,
            &target_uid,
            allowed.as_deref(),
            &fmt_detected,
            &entries,
            &merge_c,
            dry_run,
        )
    })
    .await
    .unwrap_or_else(|e| Err(format!("导入进度异常: {e}")));
    match res {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}
