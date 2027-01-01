use std::collections::HashMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};

use crate::db::{now_iso, Database};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum JobControlState {
    Running = 0,
    Paused = 1,
    Stopped = 2,
}

/// 无锁协作式任务控制句柄，支持暂停/继续与停止且避免丢唤醒。
#[derive(Debug)]
pub struct JobControl {
    state: AtomicU8,
    notify: Notify,
}

impl Default for JobControl {
    fn default() -> Self {
        Self::new()
    }
}

impl JobControl {
    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(JobControlState::Running as u8),
            notify: Notify::new(),
        }
    }

    pub fn state(&self) -> JobControlState {
        match self.state.load(Ordering::SeqCst) {
            1 => JobControlState::Paused,
            2 => JobControlState::Stopped,
            _ => JobControlState::Running,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.state() == JobControlState::Paused
    }

    pub fn is_stopped(&self) -> bool {
        self.state() == JobControlState::Stopped
    }

    /// 尝试暂停任务；若已处于停止态则返回 `false`。
    pub fn pause(&self) -> bool {
        let mut cur = self.state.load(Ordering::SeqCst);
        loop {
            if cur == JobControlState::Stopped as u8 {
                return false;
            }
            if cur == JobControlState::Paused as u8 {
                return true;
            }
            match self.state.compare_exchange(
                cur,
                JobControlState::Paused as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    self.notify.notify_waiters();
                    return true;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// 尝试恢复已暂停任务；若当前不是暂停态则返回 `false`。
    pub fn resume(&self) -> bool {
        let ok = self
            .state
            .compare_exchange(
                JobControlState::Paused as u8,
                JobControlState::Running as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok();
        if ok {
            self.notify.notify_waiters();
        }
        ok
    }

    /// 请求停止任务并立即唤醒处于暂停态的协程。
    pub fn stop(&self) {
        self.state
            .store(JobControlState::Stopped as u8, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// 若当前处于暂停状态则异步等待直到恢复或停止。返回 `true` 表示继续，`false` 表示已停止。
    pub async fn wait_if_paused(&self) -> bool {
        loop {
            match self.state() {
                JobControlState::Running => return true,
                JobControlState::Stopped => return false,
                JobControlState::Paused => {
                    let notified = self.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if self.state() != JobControlState::Paused {
                        continue;
                    }
                    notified.await;
                }
            }
        }
    }
}

/// RAII 任务控制守卫：退出作用域时自动注销控制句柄。
pub struct JobControlGuard {
    job_id: String,
    ctrl: Arc<JobControl>,
    controls: Arc<Mutex<HashMap<String, Arc<JobControl>>>>,
}

impl JobControlGuard {
    pub fn control(&self) -> Arc<JobControl> {
        self.ctrl.clone()
    }
}

impl Deref for JobControlGuard {
    type Target = JobControl;

    fn deref(&self) -> &Self::Target {
        &self.ctrl
    }
}

impl Drop for JobControlGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.controls.lock() {
            if map
                .get(&self.job_id)
                .map(|c| Arc::ptr_eq(c, &self.ctrl))
                .unwrap_or(false)
            {
                map.remove(&self.job_id);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveJobSnapshot {
    pub job_id: String,
    pub scan_job_id: Option<i64>,
    pub job_type: String,
    pub library_id: Option<String>,
    pub library_name: Option<String>,
    pub status: String,
    pub stage: String,
    pub processed: i64,
    pub total: i64,
    pub matched: i64,
    pub failed: i64,
    pub current_item: Option<String>,
    pub detail: Option<String>,
    pub started_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerEvent {
    ScanProgress {
        job_id: Option<i64>,
        library_id: Option<String>,
        library_name: Option<String>,
        status: String,
        stage: String,
        processed: i64,
        total: i64,
        matched: i64,
        failed: i64,
        current_item: Option<String>,
        detail: Option<String>,
    },
    LibraryUpdated {
        library_id: Option<String>,
    },
    MediaChanged {
        library_id: Option<String>,
        item_id: Option<String>,
        reason: String,
    },
    PlaybackState {
        session_key: String,
        user_id: String,
        username: String,
        item_id: String,
        item_title: String,
        state: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        transition: Option<String>,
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
                job_id,
                library_id,
                library_name,
                status,
                processed,
                total,
                detail,
                ..
            } => {
                let pct = if *total > 0 {
                    ((*processed as f64 / *total as f64) * 100.0).min(100.0)
                } else if status == "completed" {
                    100.0
                } else {
                    0.0
                };
                let uuid = job_id
                    .map(|id| format!("scan-{id}"))
                    .unwrap_or_else(|| format!("scan-{}", library_id.as_deref().unwrap_or("all")));
                json!({
                    "NotificationContainer": {
                        "type": "activity",
                        "size": 1,
                        "ActivityNotification": [{
                            "event": if status == "completed" || status == "failed" || status == "stopped" { "ended" } else { "updated" },
                            "uuid": uuid,
                            "Activity": {
                                "type": "library.update.section",
                                "libraryId": library_id,
                                "libraryName": library_name,
                                "progress": pct as i64,
                                "title": detail.as_deref().unwrap_or("正在扫描媒体库")
                            }
                        }]
                    }
                })
            }
            ServerEvent::LibraryUpdated { library_id }
            | ServerEvent::MediaChanged { library_id, .. } => json!({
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
                            "event": if matches!(status.as_str(), "completed" | "failed" | "stopped") { "ended" } else { "updated" },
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
    active_jobs: Arc<Mutex<HashMap<String, ActiveJobSnapshot>>>,
    job_controls: Arc<Mutex<HashMap<String, Arc<JobControl>>>>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(32));
        Self {
            tx,
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
            job_controls: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn register_job_control(&self, job_id: &str) -> JobControlGuard {
        let ctrl = Arc::new(JobControl::new());
        if let Ok(mut map) = self.job_controls.lock() {
            map.insert(job_id.to_string(), ctrl.clone());
        }
        JobControlGuard {
            job_id: job_id.to_string(),
            ctrl,
            controls: self.job_controls.clone(),
        }
    }

    /// 原子尝试注册任务控制句柄；若同 `job_id` 已在运行中则返回 `None`，防止覆盖旧任务句柄。
    pub fn try_register_job_control(&self, job_id: &str) -> Option<JobControlGuard> {
        let ctrl = Arc::new(JobControl::new());
        let mut map = self.job_controls.lock().ok()?;
        if map.contains_key(job_id) {
            return None;
        }
        map.insert(job_id.to_string(), ctrl.clone());
        drop(map);
        Some(JobControlGuard {
            job_id: job_id.to_string(),
            ctrl,
            controls: self.job_controls.clone(),
        })
    }

    fn parse_scan_job_id(job_id: &str) -> Option<i64> {
        job_id.strip_prefix("scan-").and_then(|s| s.parse::<i64>().ok())
    }

    pub fn pause_job(&self, job_id: &str, db: &Database) -> Result<ActiveJobSnapshot, String> {
        let ctrl = self
            .job_controls
            .lock()
            .map_err(|_| "任务控制锁异常".to_string())?
            .get(job_id)
            .cloned()
            .ok_or_else(|| "该任务未在运行中或不支持暂停".to_string())?;
        if !ctrl.pause() {
            return Err("该任务正在停止中，无法暂停".to_string());
        }
        let scan_id = Self::parse_scan_job_id(job_id);
        if let Some(sid) = scan_id {
            let _ = db.update_scan_job_status(sid, "paused");
        }
        let existing = self
            .active_jobs
            .lock()
            .ok()
            .and_then(|m| m.get(job_id).cloned());
        let now = now_iso();
        let detail = "任务已暂停，可点击继续或停止".to_string();
        let snap = if let Some(mut s) = existing {
            s.status = "paused".to_string();
            s.stage = "paused".to_string();
            s.detail = Some(detail.clone());
            s.updated_at = now;
            s
        } else {
            ActiveJobSnapshot {
                job_id: job_id.to_string(),
                scan_job_id: scan_id,
                job_type: if scan_id.is_some() {
                    "library.scan".to_string()
                } else {
                    "job".to_string()
                },
                library_id: None,
                library_name: None,
                status: "paused".to_string(),
                stage: "paused".to_string(),
                processed: 0,
                total: 0,
                matched: 0,
                failed: 0,
                current_item: None,
                detail: Some(detail.clone()),
                started_at: now.clone(),
                updated_at: now,
            }
        };
        if snap.scan_job_id.is_some() || snap.job_type == "library.scan" {
            self.publish(ServerEvent::ScanProgress {
                job_id: snap.scan_job_id,
                library_id: snap.library_id.clone(),
                library_name: snap.library_name.clone(),
                status: "paused".to_string(),
                stage: "paused".to_string(),
                processed: snap.processed,
                total: snap.total,
                matched: snap.matched,
                failed: snap.failed,
                current_item: snap.current_item.clone(),
                detail: snap.detail.clone(),
            });
        } else {
            self.publish(ServerEvent::JobUpdate {
                job_id: snap.job_id.clone(),
                job_type: snap.job_type.clone(),
                library_id: snap.library_id.clone(),
                status: "paused".to_string(),
                processed: snap.processed,
                total: snap.total,
                detail: snap.detail.clone(),
            });
        }
        Ok(snap)
    }

    pub fn resume_job(&self, job_id: &str, db: &Database) -> Result<ActiveJobSnapshot, String> {
        let ctrl = self
            .job_controls
            .lock()
            .map_err(|_| "任务控制锁异常".to_string())?
            .get(job_id)
            .cloned()
            .ok_or_else(|| "该任务未在运行中或不支持继续".to_string())?;
        if !ctrl.resume() {
            return Err("该任务当前未处于暂停状态".to_string());
        }
        let scan_id = Self::parse_scan_job_id(job_id);
        if let Some(sid) = scan_id {
            let _ = db.update_scan_job_status(sid, "running");
        }
        let existing = self
            .active_jobs
            .lock()
            .ok()
            .and_then(|m| m.get(job_id).cloned());
        let now = now_iso();
        let detail = "已恢复运行…".to_string();
        let snap = if let Some(mut s) = existing {
            s.status = "running".to_string();
            s.stage = if s.scan_job_id.is_some() {
                "scraping".to_string()
            } else {
                "running".to_string()
            };
            s.detail = Some(detail.clone());
            s.updated_at = now;
            s
        } else {
            ActiveJobSnapshot {
                job_id: job_id.to_string(),
                scan_job_id: scan_id,
                job_type: if scan_id.is_some() {
                    "library.scan".to_string()
                } else {
                    "job".to_string()
                },
                library_id: None,
                library_name: None,
                status: "running".to_string(),
                stage: if scan_id.is_some() {
                    "scraping".to_string()
                } else {
                    "running".to_string()
                },
                processed: 0,
                total: 0,
                matched: 0,
                failed: 0,
                current_item: None,
                detail: Some(detail.clone()),
                started_at: now.clone(),
                updated_at: now,
            }
        };
        if snap.scan_job_id.is_some() || snap.job_type == "library.scan" {
            self.publish(ServerEvent::ScanProgress {
                job_id: snap.scan_job_id,
                library_id: snap.library_id.clone(),
                library_name: snap.library_name.clone(),
                status: "running".to_string(),
                stage: snap.stage.clone(),
                processed: snap.processed,
                total: snap.total,
                matched: snap.matched,
                failed: snap.failed,
                current_item: snap.current_item.clone(),
                detail: snap.detail.clone(),
            });
        } else {
            self.publish(ServerEvent::JobUpdate {
                job_id: snap.job_id.clone(),
                job_type: snap.job_type.clone(),
                library_id: snap.library_id.clone(),
                status: "running".to_string(),
                processed: snap.processed,
                total: snap.total,
                detail: snap.detail.clone(),
            });
        }
        Ok(snap)
    }

    pub fn stop_job(&self, job_id: &str, db: &Database) -> Result<String, String> {
        let ctrl_opt = self
            .job_controls
            .lock()
            .map_err(|_| "任务控制锁异常".to_string())?
            .get(job_id)
            .cloned();
        if let Some(ctrl) = ctrl_opt {
            let was_paused = ctrl.is_paused();
            ctrl.stop();
            if let Ok(mut map) = self.active_jobs.lock() {
                if let Some(s) = map.get_mut(job_id) {
                    s.detail = Some("正在停止任务…".to_string());
                    s.updated_at = now_iso();
                }
            }
            return Ok(if was_paused {
                "stopped".to_string()
            } else {
                "stopping".to_string()
            });
        }
        if let Some(sid) = Self::parse_scan_job_id(job_id) {
            if let Some(job) = db.get_scan_job(sid)? {
                if job.status == "running" || job.status == "paused" {
                    let msg = "任务已手动停止（历史残留任务）";
                    db.finish_scan_job(
                        sid,
                        "stopped",
                        job.total_files,
                        job.processed_files,
                        job.matched_count,
                        job.failed_count,
                        Some(msg),
                    )?;
                    self.publish(ServerEvent::ScanProgress {
                        job_id: Some(sid),
                        library_id: job.library_id,
                        library_name: None,
                        status: "stopped".to_string(),
                        stage: "stopped".to_string(),
                        processed: job.processed_files,
                        total: job.total_files,
                        matched: job.matched_count,
                        failed: job.failed_count,
                        current_item: None,
                        detail: Some(msg.to_string()),
                    });
                    return Ok("stopped".to_string());
                }
            }
        }
        Err("未找到运行中或已暂停的目标任务".to_string())
    }

    pub fn list_active_jobs(&self) -> Vec<ActiveJobSnapshot> {
        let Ok(map) = self.active_jobs.lock() else {
            return Vec::new();
        };
        let mut jobs: Vec<ActiveJobSnapshot> = map.values().cloned().collect();
        jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        jobs
    }

    pub fn publish(&self, event: ServerEvent) {
        let now = now_iso();
        match &event {
            ServerEvent::ScanProgress {
                job_id,
                library_id,
                library_name,
                status,
                stage,
                processed,
                total,
                matched,
                failed,
                current_item,
                detail,
            } => {
                let key = job_id
                    .map(|id| format!("scan-{id}"))
                    .unwrap_or_else(|| format!("scan-{}", library_id.as_deref().unwrap_or("all")));
                if let Ok(mut map) = self.active_jobs.lock() {
                    if status == "running" || status == "paused" {
                        let started_at = map
                            .get(&key)
                            .map(|j| j.started_at.clone())
                            .unwrap_or_else(|| now.clone());
                        map.insert(
                            key.clone(),
                            ActiveJobSnapshot {
                                job_id: key,
                                scan_job_id: *job_id,
                                job_type: "library.scan".to_string(),
                                library_id: library_id.clone(),
                                library_name: library_name.clone(),
                                status: status.clone(),
                                stage: stage.clone(),
                                processed: *processed,
                                total: *total,
                                matched: *matched,
                                failed: *failed,
                                current_item: current_item.clone(),
                                detail: detail.clone(),
                                started_at,
                                updated_at: now,
                            },
                        );
                    } else {
                        map.remove(&key);
                    }
                }
            }
            ServerEvent::JobUpdate {
                job_id,
                job_type,
                library_id,
                status,
                processed,
                total,
                detail,
            } => {
                if let Ok(mut map) = self.active_jobs.lock() {
                    if status == "running" || status == "paused" {
                        let existing = map.get(job_id);
                        let started_at = existing
                            .map(|j| j.started_at.clone())
                            .unwrap_or_else(|| now.clone());
                        let library_name = existing.and_then(|j| j.library_name.clone());
                        map.insert(
                            job_id.clone(),
                            ActiveJobSnapshot {
                                job_id: job_id.clone(),
                                scan_job_id: None,
                                job_type: job_type.clone(),
                                library_id: library_id.clone(),
                                library_name,
                                status: status.clone(),
                                stage: if status == "paused" {
                                    "paused".to_string()
                                } else {
                                    "running".to_string()
                                },
                                processed: *processed,
                                total: *total,
                                matched: *processed,
                                failed: 0,
                                current_item: None,
                                detail: detail.clone(),
                                started_at,
                                updated_at: now,
                            },
                        );
                    } else {
                        map.remove(job_id);
                    }
                }
            }
            _ => {}
        }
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
    #[serde(skip)]
    pub last_history_flush: Instant,
}

type PendingBytesMap = HashMap<(String, String), (i64, Instant)>;

#[derive(Clone, Default)]
pub struct SessionTracker {
    sessions: Arc<Mutex<HashMap<String, ActiveSession>>>,
    /// 客户端在发送 `/Sessions/Playing` 之前先拉取视频流时产生的早期流量暂存缓冲（60s TTL）。
    pending_bytes: Arc<Mutex<PendingBytesMap>>,
}

impl SessionTracker {
    const MAX_ACTIVE_SESSIONS: usize = 512;
    const HISTORY_FLUSH_INTERVAL: Duration = Duration::from_secs(30);
    const BYTES_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
    const PENDING_BYTES_TTL: Duration = Duration::from_secs(60);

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

        // 绝不在持有 sessions 内存锁时访问 SQLite 写锁，避免级联阻塞
        let mut flush_update: Option<(i64, i64, i64, Option<String>)> = None;
        let mut need_insert_history = false;
        let transition: Option<String>;

        {
            let mut map = match self.sessions.lock() {
                Ok(m) => m,
                Err(_) => return,
            };

            if is_stopped {
                if let Some(s) = map.remove(&session_key) {
                    let watched = s.started_instant.elapsed().as_secs() as i64;
                    if let Some(hid) = s.history_id {
                        flush_update = Some((hid, s.bytes_sent, watched, Some(now.clone())));
                    }
                    transition = Some("stopped".to_string());
                } else {
                    transition = None;
                }
            } else if let Some(s) = map.get_mut(&session_key) {
                let prev_state = s.state.clone();
                let next_state = state.to_string();
                transition = if prev_state.eq_ignore_ascii_case("paused")
                    && next_state.eq_ignore_ascii_case("playing")
                {
                    Some("resumed".to_string())
                } else if !prev_state.eq_ignore_ascii_case(&next_state) {
                    Some(next_state.clone())
                } else {
                    None
                };
                s.state = next_state;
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
                if let Some(hid) = s.history_id {
                    if now_inst.duration_since(s.last_history_flush) >= Self::HISTORY_FLUSH_INTERVAL {
                        s.last_history_flush = now_inst;
                        let watched = s.started_instant.elapsed().as_secs() as i64;
                        flush_update = Some((hid, s.bytes_sent, watched, None));
                    }
                }
            } else {
                if map.len() >= Self::MAX_ACTIVE_SESSIONS {
                    if let Some(oldest_key) = map
                        .iter()
                        .min_by_key(|(_, v)| v.last_touch)
                        .map(|(k, _)| k.clone())
                    {
                        map.remove(&oldest_key);
                    }
                }
                let early_bytes = self
                    .pending_bytes
                    .lock()
                    .ok()
                    .and_then(|mut pb| {
                        pb.remove(&(user_id.to_string(), item_id.to_string()))
                            .filter(|(_, ts)| now_inst.duration_since(*ts) <= Self::PENDING_BYTES_TTL)
                            .map(|(b, _)| b)
                    })
                    .unwrap_or(0);
                need_insert_history = true;
                transition = Some(state.to_string());
                map.insert(
                    session_key.clone(),
                    ActiveSession {
                        session_key: session_key.clone(),
                        history_id: None,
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
                        bytes_sent: early_bytes,
                        started_at: now.clone(),
                        updated_at: now,
                        started_instant: now_inst,
                        last_touch: now_inst,
                        last_history_flush: now_inst,
                    },
                );
            }
        }

        if let Some((hid, bytes, watched, ended_at)) = flush_update {
            let _ = db.update_playback_history(hid, bytes, watched, ended_at.as_deref());
        } else if need_insert_history {
            if let Ok(hid) = db.record_playback_start(
                user_id,
                item_id,
                client_name,
                device_name,
                protocol,
                "DirectPlay",
            ) {
                let mut initial_bytes = 0i64;
                if let Ok(mut map) = self.sessions.lock() {
                    if let Some(s) = map.get_mut(&session_key) {
                        if s.history_id.is_none() {
                            s.history_id = Some(hid);
                            initial_bytes = s.bytes_sent;
                        }
                    }
                }
                if initial_bytes > 0 {
                    let _ = db.update_playback_history(hid, initial_bytes, 0, None);
                }
            }
        }

        events.publish(ServerEvent::PlaybackState {
            session_key,
            user_id: user_id.to_string(),
            username: username.to_string(),
            item_id: item_id.to_string(),
            item_title: item_title.to_string(),
            state: if is_stopped {
                "stopped".to_string()
            } else {
                state.to_string()
            },
            transition,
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
        let now_inst = Instant::now();
        let mut updated_hist: Option<(i64, i64, i64)> = None;
        let mut matched_session = false;
        if let Ok(mut map) = self.sessions.lock() {
            for s in map.values_mut() {
                if s.user_id == user_id && s.item_id == item_id {
                    matched_session = true;
                    s.bytes_sent = s.bytes_sent.saturating_add(bytes);
                    s.last_touch = now_inst;
                    if let Some(hid) = s.history_id {
                        if now_inst.duration_since(s.last_history_flush)
                            >= Self::BYTES_FLUSH_INTERVAL
                        {
                            s.last_history_flush = now_inst;
                            updated_hist = Some((
                                hid,
                                s.bytes_sent,
                                s.started_instant.elapsed().as_secs() as i64,
                            ));
                        }
                    }
                    break;
                }
            }
        }
        if !matched_session {
            if let Ok(mut pb) = self.pending_bytes.lock() {
                if pb.len() >= Self::MAX_ACTIVE_SESSIONS {
                    pb.retain(|_, (_, ts)| now_inst.duration_since(*ts) <= Self::PENDING_BYTES_TTL);
                }
                let entry = pb
                    .entry((user_id.to_string(), item_id.to_string()))
                    .or_insert((0, now_inst));
                entry.0 = entry.0.saturating_add(bytes);
                entry.1 = now_inst;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_bus_tracks_and_clears_active_scan_jobs() {
        let bus = EventBus::new(16);
        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(42),
            library_id: Some("lib-1".to_string()),
            library_name: Some("电影".to_string()),
            status: "running".to_string(),
            stage: "discovering".to_string(),
            processed: 0,
            total: 0,
            matched: 0,
            failed: 0,
            current_item: None,
            detail: Some("正在扫描目录…".to_string()),
        });
        let jobs = bus.list_active_jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_id, "scan-42");
        assert_eq!(jobs[0].stage, "discovering");
        assert_eq!(jobs[0].library_name.as_deref(), Some("电影"));

        let started_at = jobs[0].started_at.clone();
        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(42),
            library_id: Some("lib-1".to_string()),
            library_name: Some("电影".to_string()),
            status: "running".to_string(),
            stage: "scraping".to_string(),
            processed: 1,
            total: 3,
            matched: 1,
            failed: 0,
            current_item: Some("Inception.mkv".to_string()),
            detail: Some("正在刮削：Inception.mkv".to_string()),
        });
        let jobs = bus.list_active_jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].started_at, started_at);
        assert_eq!(jobs[0].stage, "scraping");
        assert_eq!(jobs[0].processed, 1);
        assert_eq!(jobs[0].total, 3);
        assert_eq!(jobs[0].current_item.as_deref(), Some("Inception.mkv"));

        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(42),
            library_id: Some("lib-1".to_string()),
            library_name: Some("电影".to_string()),
            status: "completed".to_string(),
            stage: "completed".to_string(),
            processed: 3,
            total: 3,
            matched: 3,
            failed: 0,
            current_item: None,
            detail: Some("完成".to_string()),
        });
        assert!(bus.list_active_jobs().is_empty());

        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(43),
            library_id: Some("lib-2".to_string()),
            library_name: Some("剧集".to_string()),
            status: "running".to_string(),
            stage: "scraping".to_string(),
            processed: 0,
            total: 2,
            matched: 0,
            failed: 0,
            current_item: None,
            detail: None,
        });
        assert_eq!(bus.list_active_jobs().len(), 1);
        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(43),
            library_id: Some("lib-2".to_string()),
            library_name: Some("剧集".to_string()),
            status: "failed".to_string(),
            stage: "failed".to_string(),
            processed: 0,
            total: 2,
            matched: 0,
            failed: 1,
            current_item: None,
            detail: Some("失败".to_string()),
        });
        assert!(bus.list_active_jobs().is_empty());
    }

    #[tokio::test]
    async fn job_control_pause_resume_and_stop_wake_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("ctrl.db")).unwrap();
        let job_id = db.create_scan_job(None).unwrap();
        let key = format!("scan-{job_id}");

        let bus = EventBus::new(16);
        let guard = bus.register_job_control(&key);
        let ctrl = guard.control();

        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(job_id),
            library_id: None,
            library_name: Some("动漫".to_string()),
            status: "running".to_string(),
            stage: "scraping".to_string(),
            processed: 10,
            total: 100,
            matched: 10,
            failed: 0,
            current_item: Some("ep10.mp4".to_string()),
            detail: None,
        });

        let paused = bus.pause_job(&key, &db).unwrap();
        assert_eq!(paused.status, "paused");
        assert!(ctrl.is_paused());
        assert_eq!(bus.list_active_jobs().len(), 1);
        assert_eq!(bus.list_active_jobs()[0].status, "paused");
        assert_eq!(db.get_scan_job(job_id).unwrap().unwrap().status, "paused");

        let c_resume = ctrl.clone();
        let waiter = tokio::spawn(async move { c_resume.wait_if_paused().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let resumed = bus.resume_job(&key, &db).unwrap();
        assert_eq!(resumed.status, "running");
        assert!(waiter.await.unwrap());
        assert_eq!(db.get_scan_job(job_id).unwrap().unwrap().status, "running");

        bus.pause_job(&key, &db).unwrap();
        let c_stop = ctrl.clone();
        let waiter_stop = tokio::spawn(async move { c_stop.wait_if_paused().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let stop_state = bus.stop_job(&key, &db).unwrap();
        assert_eq!(stop_state, "stopped");
        assert!(!waiter_stop.await.unwrap());
        bus.publish(ServerEvent::ScanProgress {
            job_id: Some(job_id),
            library_id: None,
            library_name: Some("动漫".to_string()),
            status: "stopped".to_string(),
            stage: "stopped".to_string(),
            processed: 10,
            total: 100,
            matched: 10,
            failed: 0,
            current_item: None,
            detail: Some("已停止".to_string()),
        });

        drop(guard);
        let stale_job_id = db.create_scan_job(None).unwrap();
        let stale_key = format!("scan-{stale_job_id}");
        assert_eq!(bus.stop_job(&stale_key, &db).unwrap(), "stopped");
        assert_eq!(db.get_scan_job(stale_job_id).unwrap().unwrap().status, "stopped");
        assert!(bus.list_active_jobs().is_empty());
    }
}
