pub mod admin;
pub mod admin_ext;
pub mod admin_media;
pub mod jellyfin;
pub mod plex;
pub mod stream;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::auth;
use crate::auth::pairing::PairingManager;
use crate::config::{AppConfig, AppPaths};
use crate::core::events::{EventBus, SessionTracker};
use crate::core::log_capture::LogBuffer;
use crate::core::probe::ProbeManager;
use crate::core::scheduler::SchedulerHandle;
use crate::core::subtitle_batch::SubtitleBatchManager;
use crate::core::subtitle_pack::SubtitlePackCache;
use crate::core::subtitles::SubtitleSearchCache;
use crate::core::updater::UpdaterManager;
use crate::core::watcher::LibraryWatcher;
use crate::db::{Database, UserRecord};

/// 轻量内存登录失败滑动窗口限流器（10 分钟窗口连续失败 >= 15 次暂拒）。
#[derive(Clone, Default)]
pub struct LoginRateLimiter {
    inner: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
}

impl LoginRateLimiter {
    const WINDOW: Duration = Duration::from_secs(600);
    const MAX_FAILURES: u32 = 15;
    const MAX_ENTRIES: usize = 4096;

    pub fn is_blocked(&self, key: &str) -> bool {
        let Ok(mut map) = self.inner.lock() else {
            return false;
        };
        let now = Instant::now();
        let key_norm = key.to_ascii_lowercase();
        if let Some((cnt, first_at)) = map.get(&key_norm).copied() {
            if now.duration_since(first_at) >= Self::WINDOW {
                map.remove(&key_norm);
                return false;
            }
            return cnt >= Self::MAX_FAILURES;
        }
        false
    }

    pub fn record_failure(&self, key: &str) {
        let Ok(mut map) = self.inner.lock() else {
            return;
        };
        let now = Instant::now();
        if map.len() > 2048 {
            map.retain(|_, (_, first_at)| now.duration_since(*first_at) < Self::WINDOW);
        }
        let key_norm = key.to_ascii_lowercase();
        if map.len() >= Self::MAX_ENTRIES && !map.contains_key(&key_norm) {
            let mut entries: Vec<(String, Instant)> = map
                .iter()
                .map(|(k, (_, t))| (k.clone(), *t))
                .collect();
            entries.sort_by_key(|(_, t)| *t);
            for (k, _) in entries.into_iter().take(Self::MAX_ENTRIES / 2) {
                map.remove(&k);
            }
        }
        let entry = map.entry(key_norm).or_insert((0, now));
        if now.duration_since(entry.1) >= Self::WINDOW {
            *entry = (1, now);
        } else {
            entry.0 = entry.0.saturating_add(1);
        }
    }

    pub fn reset(&self, key: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&key.to_ascii_lowercase());
        }
    }
}

struct DownloadTicket {
    scope: String,
    expires_at: Instant,
    remaining_uses: u8,
}

/// 短期作用域限定下载票据池：用于浏览器原生流式下载大视频与更新包，
/// 避免前端 `res.blob()` 造成 OOM，同时避免在 URL 中暴露长期会话 Token。
#[derive(Clone, Default)]
pub struct DownloadTicketStore {
    inner: Arc<Mutex<HashMap<String, DownloadTicket>>>,
}

impl DownloadTicketStore {
    const TTL: Duration = Duration::from_secs(60);
    const MAX_USES: u8 = 4;

    pub fn issue(&self, scope: String) -> String {
        let token = auth::generate_token();
        let now = Instant::now();
        if let Ok(mut map) = self.inner.lock() {
            if map.len() >= 256 {
                map.retain(|_, v| v.expires_at > now && v.remaining_uses > 0);
            }
            map.insert(
                token.clone(),
                DownloadTicket {
                    scope,
                    expires_at: now + Self::TTL,
                    remaining_uses: Self::MAX_USES,
                },
            );
        }
        token
    }

    pub fn consume(&self, ticket: &str, expected_scope: &str) -> bool {
        let trimmed = ticket.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = Instant::now();
        let Ok(mut map) = self.inner.lock() else {
            return false;
        };
        let Some(entry) = map.get_mut(trimmed) else {
            return false;
        };
        if entry.expires_at <= now || entry.remaining_uses == 0 || entry.scope != expected_scope {
            if entry.expires_at <= now || entry.remaining_uses == 0 {
                map.remove(trimmed);
            }
            return false;
        }
        entry.remaining_uses = entry.remaining_uses.saturating_sub(1);
        if entry.remaining_uses == 0 {
            map.remove(trimmed);
        }
        true
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub paths: Arc<AppPaths>,
    pub db: Database,
    pub probe: ProbeManager,
    pub events: EventBus,
    pub sessions: SessionTracker,
    pub watcher: LibraryWatcher,
    pub scheduler: SchedulerHandle,
    pub logs: LogBuffer,
    pub subtitle_cache: SubtitleSearchCache,
    pub subtitle_batch: SubtitleBatchManager,
    pub subtitle_pack_cache: SubtitlePackCache,
    pub updater: UpdaterManager,
    pub login_limiter: LoginRateLimiter,
    pub download_tickets: DownloadTicketStore,
    pub pairing: PairingManager,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

impl AppState {
    pub fn new(config: Arc<AppConfig>, paths: Arc<AppPaths>, db: Database) -> Self {
        Self::with_probe(config, paths, db, ProbeManager::discover())
    }

    pub fn with_probe(
        config: Arc<AppConfig>,
        paths: Arc<AppPaths>,
        db: Database,
        probe: ProbeManager,
    ) -> Self {
        let log_file = paths.logs_dir.join("qnap-media-hub.log");
        Self::with_components(config, paths, db, probe, LogBuffer::new(Some(log_file), 5))
    }

    pub fn with_components(
        config: Arc<AppConfig>,
        paths: Arc<AppPaths>,
        db: Database,
        probe: ProbeManager,
        logs: LogBuffer,
    ) -> Self {
        let pairing = PairingManager::init(&db, &paths);
        Self {
            config,
            paths,
            db,
            probe,
            events: EventBus::new(128),
            sessions: SessionTracker::new(),
            watcher: LibraryWatcher::default_watcher(),
            scheduler: SchedulerHandle::new(),
            logs,
            subtitle_cache: SubtitleSearchCache::new(),
            subtitle_batch: SubtitleBatchManager::new(),
            subtitle_pack_cache: SubtitlePackCache::new(),
            updater: UpdaterManager::new(),
            login_limiter: LoginRateLimiter::default(),
            download_tickets: DownloadTicketStore::default(),
            pairing,
            started_at: chrono::Utc::now(),
        }
    }

    pub fn effective_server_name(&self) -> String {
        self.db
            .get_settings()
            .ok()
            .map(|s| s.friendly_name)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.config.server_name.clone())
    }
}

pub const JELLYFIN_COMPAT_VERSION: &str = "10.9.11";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn json_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

pub fn require_user(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<UserRecord, Response> {
    let info = auth::extract_client_auth(headers, query);
    let Some(token) = info.token else {
        return Err(json_error(StatusCode::UNAUTHORIZED, "缺少有效访问令牌"));
    };
    match state.db.get_user_by_token(&token) {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(json_error(StatusCode::UNAUTHORIZED, "访问令牌无效或已过期")),
        Err(e) => Err(json_error(StatusCode::INTERNAL_SERVER_ERROR, &e)),
    }
}

pub async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "name": state.config.server_name,
        "version": SERVER_VERSION,
        "build_version": crate::core::updater::current_version(),
        "git_sha": crate::core::updater::BUILD_GIT_SHA,
        "started_at": state.started_at.to_rfc3339(),
        "jellyfin_compat": JELLYFIN_COMPAT_VERSION,
        "direct_play_only": true,
        "ffprobe_available": state.probe.has_ffprobe()
    }))
}
