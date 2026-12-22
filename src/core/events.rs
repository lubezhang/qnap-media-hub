use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::db::{now_iso, Database};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerEvent {
    ScanProgress {
        library_id: Option<String>,
        status: String,
        processed: i64,
        total: i64,
    },
    LibraryUpdated {
        library_id: Option<String>,
    },
    PlaybackState {
        session_key: String,
        user_id: String,
        username: String,
        item_id: String,
        item_title: String,
        state: String,
        position_ms: i64,
        duration_ms: i64,
        protocol: String,
        client_name: Option<String>,
    },
    Alert {
        level: String,
        category: String,
        title: String,
        detail: Option<String>,
        timestamp: String,
    },
    JobUpdate {
        job_id: String,
        job_type: String,
        library_id: Option<String>,
        status: String,
        processed: i64,
        total: i64,
        detail: Option<String>,
    },
    SessionTerminated {
        session_key: String,
    },
}

impl ServerEvent {
    /// 转换为 Plex NotificationContainer JSON 格式。
    pub fn to_plex_notification(&self) -> Value {
        match self {
            ServerEvent::ScanProgress {
                library_id,
                status,
                processed,
                total,
            } => {
                let pct = if *total > 0 {
                    ((*processed as f64 / *total as f64) * 100.0).min(100.0)
                } else if status == "completed" {
                    100.0
                } else {
                    0.0
                };
                json!({
                    "NotificationContainer": {
                        "type": "activity",
                        "size": 1,
                        "ActivityNotification": [{
                            "event": if status == "completed" { "ended" } else { "updated" },
                            "uuid": format!("scan-{}", library_id.as_deref().unwrap_or("all")),
                            "Activity": {
                                "type": "library.update.section",
                                "progress": pct as i64,
                                "title": "正在扫描媒体库"
                            }
                        }]
                    }
                })
            }
            ServerEvent::LibraryUpdated { library_id } => json!({
                "NotificationContainer": {
                    "type": "timeline",
                    "size": 1,
                    "TimelineEntry": [{
                        "sectionID": library_id.as_deref().unwrap_or("0"),
                        "type": 1,
                        "state": 5
                    }]
                }
            }),
            ServerEvent::PlaybackState {
                session_key,
                user_id,
                item_id,
                state,
                position_ms,
                protocol,
                client_name,
                ..
            } => json!({
                "NotificationContainer": {
                    "type": "playing",
                    "size": 1,
                    "PlaySessionStateNotification": [{
                        "sessionKey": session_key,
                        "clientIdentifier": client_name.as_deref().unwrap_or(protocol),
                        "guid": format!("local://{item_id}"),
                        "ratingKey": item_id,
                        "key": format!("/library/metadata/{item_id}"),
                        "viewOffset": position_ms,
                        "state": state,
                        "userID": user_id
                    }]
                }
            }),
            ServerEvent::Alert {
                level,
                category,
                title,
                detail,
                timestamp,
            } => json!({
                "NotificationContainer": {
                    "type": "alert",
                    "size": 1,
                    "Alert": [{
                        "level": level,
                        "category": category,
                        "title": title,
                        "detail": detail,
                        "timestamp": timestamp
                    }]
                }
            }),
            ServerEvent::JobUpdate {
                job_id,
                job_type,
                library_id,
                status,
                processed,
                total,
                detail,
            } => {
                let pct = if *total > 0 {
                    ((*processed as f64 / *total as f64) * 100.0).min(100.0)
                } else if status == "completed" {
                    100.0
                } else {
                    0.0
                };
                json!({
                    "NotificationContainer": {
                        "type": "activity",
                        "size": 1,
                        "ActivityNotification": [{
                            "event": if status == "completed" { "ended" } else { "updated" },
                            "uuid": job_id,
                            "Activity": {
                                "type": job_type,
                                "libraryId": library_id,
                                "progress": pct as i64,
                                "title": detail.as_deref().unwrap_or(job_type)
                            }
                        }]
                    }
                })
            }
            ServerEvent::SessionTerminated { session_key } => json!({
                "NotificationContainer": {
                    "type": "playing",
                    "size": 1,
                    "PlaySessionStateNotification": [{
                        "sessionKey": session_key,
                        "state": "stopped"
                    }]
                }
            }),
        }
    }
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ServerEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(32));
        Self { tx }
    }

    pub fn publish(&self, event: ServerEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }

    pub fn emit_alert(
        &self,
        db: &Database,
        level: &str,
        category: &str,
        title: &str,
        detail: Option<&str>,
    ) {
        let rec = db.insert_alert(level, category, title, detail).ok();
        let ts = rec
            .as_ref()
            .map(|r| r.created_at.clone())
            .unwrap_or_else(now_iso);
        self.publish(ServerEvent::Alert {
            level: level.to_string(),
            category: category.to_string(),
            title: title.to_string(),
            detail: detail.map(str::to_string),
            timestamp: ts,
        });
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(128)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveSession {
    pub session_key: String,
    pub history_id: Option<i64>,
    pub user_id: String,
    pub username: String,
    pub item_id: String,
    pub item_title: String,
    pub item_type: String,
    pub client_name: Option<String>,
    pub device_name: Option<String>,
    pub protocol: String,
    pub play_method: String,
    pub state: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub bytes_sent: i64,
    pub started_at: String,
    pub updated_at: String,
    #[serde(skip)]
    pub started_instant: Instant,
    #[serde(skip)]
    pub last_touch: Instant,
}

#[derive(Clone, Default)]
pub struct SessionTracker {
    sessions: Arc<Mutex<HashMap<String, ActiveSession>>>,
}

impl SessionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn report_playback(
        &self,
        db: &Database,
        events: &EventBus,
        user_id: &str,
        username: &str,
        item_id: &str,
        item_title: &str,
        item_type: &str,
        client_name: Option<&str>,
        device_name: Option<&str>,
        protocol: &str,
        state: &str,
        position_ms: i64,
        duration_ms: i64,
    ) {
        let session_key = format!("{user_id}:{item_id}:{protocol}");
        let now = now_iso();
        let now_inst = Instant::now();
        let is_stopped = state.eq_ignore_ascii_case("stopped");

        let mut map = match self.sessions.lock() {
            Ok(m) => m,
            Err(_) => return,
        };

        if is_stopped {
            if let Some(s) = map.remove(&session_key) {
                let watched = s.started_instant.elapsed().as_secs() as i64;
                if let Some(hid) = s.history_id {
                    let _ = db.update_playback_history(hid, s.bytes_sent, watched, Some(&now));
                }
            }
            drop(map);
            events.publish(ServerEvent::PlaybackState {
                session_key,
                user_id: user_id.to_string(),
                username: username.to_string(),
                item_id: item_id.to_string(),
                item_title: item_title.to_string(),
                state: "stopped".to_string(),
                position_ms,
                duration_ms,
                protocol: protocol.to_string(),
                client_name: client_name.map(|s| s.to_string()),
            });
            return;
        }

        if let Some(s) = map.get_mut(&session_key) {
            s.state = state.to_string();
            s.position_ms = position_ms.max(0);
            if duration_ms > 0 {
                s.duration_ms = duration_ms;
            }
            s.updated_at = now.clone();
            s.last_touch = now_inst;
            if let Some(c) = client_name {
                s.client_name = Some(c.to_string());
            }
            if let Some(d) = device_name {
                s.device_name = Some(d.to_string());
            }
            let watched = s.started_instant.elapsed().as_secs() as i64;
            if let Some(hid) = s.history_id {
                let _ = db.update_playback_history(hid, s.bytes_sent, watched, None);
            }
        } else {
            let history_id = db
                .record_playback_start(
                    user_id,
                    item_id,
                    client_name,
                    device_name,
                    protocol,
                    "DirectPlay",
                )
                .ok();
            map.insert(
                session_key.clone(),
                ActiveSession {
                    session_key: session_key.clone(),
                    history_id,
                    user_id: user_id.to_string(),
                    username: username.to_string(),
                    item_id: item_id.to_string(),
                    item_title: item_title.to_string(),
                    item_type: item_type.to_string(),
                    client_name: client_name.map(|s| s.to_string()),
                    device_name: device_name.map(|s| s.to_string()),
                    protocol: protocol.to_string(),
                    play_method: "DirectPlay".to_string(),
                    state: state.to_string(),
                    position_ms: position_ms.max(0),
                    duration_ms: duration_ms.max(0),
                    bytes_sent: 0,
                    started_at: now.clone(),
                    updated_at: now,
                    started_instant: now_inst,
                    last_touch: now_inst,
                },
            );
        }
        drop(map);

        events.publish(ServerEvent::PlaybackState {
            session_key,
            user_id: user_id.to_string(),
            username: username.to_string(),
            item_id: item_id.to_string(),
            item_title: item_title.to_string(),
            state: state.to_string(),
            position_ms,
            duration_ms,
            protocol: protocol.to_string(),
            client_name: client_name.map(|s| s.to_string()),
        });
    }

    pub fn add_bytes_sent(&self, db: &Database, user_id: &str, item_id: &str, bytes: i64) {
        if bytes <= 0 {
            return;
        }
        let mut updated_hist: Option<(i64, i64, i64)> = None;
        if let Ok(mut map) = self.sessions.lock() {
            for s in map.values_mut() {
                if s.user_id == user_id && s.item_id == item_id {
                    s.bytes_sent += bytes;
                    s.last_touch = Instant::now();
                    if let Some(hid) = s.history_id {
                        updated_hist = Some((
                            hid,
                            s.bytes_sent,
                            s.started_instant.elapsed().as_secs() as i64,
                        ));
                    }
                    break;
                }
            }
        }
        if let Some((hid, total_bytes, watched)) = updated_hist {
            let _ = db.update_playback_history(hid, total_bytes, watched, None);
        }
    }

    pub fn list_active(&self) -> Vec<ActiveSession> {
        self.sessions
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn terminate_session(
        &self,
        db: &Database,
        events: &EventBus,
        session_key: &str,
    ) -> bool {
        let now = now_iso();
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_key));
        if let Some(s) = removed {
            if let Some(hid) = s.history_id {
                let watched = s.started_instant.elapsed().as_secs() as i64;
                let _ = db.update_playback_history(hid, s.bytes_sent, watched, Some(&now));
            }
            events.publish(ServerEvent::SessionTerminated {
                session_key: session_key.to_string(),
            });
            events.emit_alert(
                db,
                "info",
                "playback",
                &format!("管理员已断开会话：{}", s.item_title),
                Some(&format!("用户：{} / 协议：{}", s.username, s.protocol)),
            );
            true
        } else {
            false
        }
    }

    /// 清理超过 `idle_secs` 无心跳的僵尸会话并落库结束时间。
    pub fn cleanup_stale(&self, db: &Database, idle_secs: u64) -> usize {
        let cutoff = Duration::from_secs(idle_secs);
        let now = now_iso();
        let mut removed = Vec::new();
        if let Ok(mut map) = self.sessions.lock() {
            map.retain(|_, s| {
                if s.last_touch.elapsed() > cutoff {
                    removed.push(s.clone());
                    false
                } else {
                    true
                }
            });
        }
        let count = removed.len();
        for s in removed {
            if let Some(hid) = s.history_id {
                let watched = s.started_instant.elapsed().as_secs() as i64;
                let _ = db.update_playback_history(hid, s.bytes_sent, watched, Some(&now));
            }
        }
        count
    }
}
