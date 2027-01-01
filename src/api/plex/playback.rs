use std::collections::HashMap;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::api::plex::require_plex_user;
use crate::api::plex::xml::{media_container, respond, PlexNode};
use crate::api::{json_error, AppState};
use crate::auth::{self, acl};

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
            let viewed_at = chrono::DateTime::parse_from_rfc3339(&h.started_at)
                .map(|dt| dt.timestamp())
                .unwrap_or(0);
            PlexNode::new("Video")
                .int("historyKey", h.id)
                .str("ratingKey", &h.item_id)
                .opt_str("title", h.item_title.as_deref())
                .str("accountID", &h.user_id)
                .str("protocol", &h.protocol)
                .int("viewedAt", viewed_at)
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
    let user = match require_plex_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed_libs = crate::auth::acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let rx = state.events.subscribe();
    let uid = user.id.clone();
    let is_admin = user.is_admin;
    ws.on_upgrade(move |socket| handle_ws(socket, rx, uid, is_admin, allowed_libs))
}

fn event_visible_to_user(
    ev: &crate::core::events::ServerEvent,
    user_id: &str,
    is_admin: bool,
    allowed_libs: Option<&[String]>,
) -> bool {
    if is_admin {
        return true;
    }
    use crate::core::events::ServerEvent;
    match ev {
        ServerEvent::Alert { .. } => false,
        ServerEvent::PlaybackState { user_id: ev_uid, .. } => ev_uid == user_id,
        ServerEvent::SessionTerminated { session_key, .. } => {
            session_key.starts_with(&format!("{user_id}:"))
        }
        ServerEvent::ScanProgress { library_id, .. }
        | ServerEvent::LibraryUpdated { library_id, .. }
        | ServerEvent::MediaChanged { library_id, .. }
        | ServerEvent::JobUpdate { library_id, .. } => match (allowed_libs, library_id) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(libs), Some(lid)) => libs.iter().any(|l| l == lid),
        },
    }
}

async fn handle_ws(
    mut socket: WebSocket,
    mut rx: tokio::sync::broadcast::Receiver<crate::core::events::ServerEvent>,
    user_id: String,
    is_admin: bool,
    allowed_libs: Option<Vec<String>>,
) {
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if !event_visible_to_user(&event, &user_id, is_admin, allowed_libs.as_deref()) {
                            continue;
                        }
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

