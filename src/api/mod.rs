pub mod admin;
pub mod admin_ext;
pub mod admin_media;
pub mod jellyfin;
pub mod plex;
pub mod stream;

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::auth;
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
