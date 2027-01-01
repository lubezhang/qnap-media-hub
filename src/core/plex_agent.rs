use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::DateTime;
use futures_util::stream::{self, StreamExt};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, RETRY_AFTER};
use reqwest::{Client, Method, StatusCode, Url};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use crate::core::tmdb::{
    build_bilingual_query_variants, levenshtein_distance, TmdbEpisodeMetadata, TmdbMetadata,
    TmdbSearchCandidate, TmdbSeasonMetadata,
};
use crate::core::{detect_image_ext, find_cached_person_avatar, person_avatar_key};
use crate::db::{AppSettings, ImagePaths, LibraryRecord, PersonEntry};

pub const DEFAULT_PLEX_METADATA_URL: &str = "https://metadata.provider.plex.tv";
pub const PLEX_PROVIDER_VERSION: &str = "5.1";
const FEATURE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_ARTWORK_CANDIDATES: usize = 24;
const MAX_PICKER_ARTWORK_CANDIDATES: usize = 100;

/// Plex 候选艺术图条目（包含原始 URL、可选缩略图、语言、来源与尺寸）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexArtworkCandidate {
    pub url: String,
    pub preview_url: Option<String>,
    pub language: Option<String>,
    pub source: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

// 对齐 Plex Media Server 1.43.5 静态分析实证参数
pub const PLEX_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const PLEX_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
pub const PLEX_MAX_REDIRECTS: usize = 8;
pub const PLEX_HTTP_POOL_IDLE_PER_HOST: usize = 5;
pub const PLEX_ARTWORK_CONCURRENCY: usize = 4;
pub const PLEX_AVATAR_CONCURRENCY: usize = 3;
pub const PLEX_BACKOFF_STEP_SECS: u64 = 30;
pub const PLEX_BACKOFF_MAX_SECS: u64 = 3600;
const PLEX_REMOTE_MIN_INTERVAL: Duration = Duration::from_millis(200);
const MATCH_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const METADATA_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const RESPONSE_CACHE_MAX_ENTRIES: usize = 512;

/// 严格对齐 Plex `sub_9a0f30` (`PMS MA PostProc`)：`hardware_concurrency >= 3 ? 3 : 1`
pub fn compute_metadata_concurrency_for_cores(cores: usize) -> usize {
    if cores >= 3 {
        3
    } else {
        1
    }
}

/// 获取当前宿主机对应的 Plex 元数据刮削并发上限（最高 3）
pub fn compute_metadata_concurrency() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    compute_metadata_concurrency_for_cores(cores)
}

/// 对齐 Plex `sub_9a6a8c` 提供端退避公式：`min(30s * consecutive_failures, 3600s)`
pub fn compute_plex_backoff_secs(consecutive_failures: u32) -> u64 {
    u64::from(consecutive_failures.max(1))
        .saturating_mul(PLEX_BACKOFF_STEP_SECS)
        .min(PLEX_BACKOFF_MAX_SECS)
}

/// 解析 HTTP `Retry-After` 响应头（支持秒数或 RFC 2822 HTTP-date），钳制到 `[1s, 3600s]`
pub fn parse_retry_after_header(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs.clamp(1, PLEX_BACKOFF_MAX_SECS)));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let now = chrono::Utc::now();
        let diff = dt.with_timezone(&chrono::Utc).signed_duration_since(now);
        let secs = diff.num_seconds().max(1) as u64;
        return Some(Duration::from_secs(secs.clamp(1, PLEX_BACKOFF_MAX_SECS)));
    }
    None
}

fn is_loopback_base_url(base_url: &str) -> bool {
    let Ok(parsed) = Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host_lower == "localhost" {
        return true;
    }
    host_lower
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// 对齐 Plex `sub_9824e0` 云端 `metadata` 服务健康状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealthStatus {
    Online,
    Throttled,
    Overloaded,
    Unauthorized,
    Offline,
}

impl ProviderHealthStatus {
    fn as_label(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Throttled => "throttled",
            Self::Overloaded => "overloaded",
            Self::Unauthorized => "unauthorized",
            Self::Offline => "offline",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatusSnapshot {
    pub status: ProviderHealthStatus,
    pub consecutive_failures: u32,
    pub retry_after_secs: u64,
    pub metadata_concurrency_limit: usize,
    pub artwork_concurrency_limit: usize,
    pub last_error: Option<String>,
}

struct CachedJsonEntry {
    value: Value,
    fetched_at: Instant,
    ttl: Duration,
}

struct ProviderRuntimeState {
    status: ProviderHealthStatus,
    consecutive_failures: u32,
    retry_after: Option<Instant>,
    last_error: Option<String>,
    features: Option<DiscoveredFeatures>,
    response_cache: HashMap<String, CachedJsonEntry>,
}

impl Default for ProviderRuntimeState {
    fn default() -> Self {
        Self {
            status: ProviderHealthStatus::Online,
            consecutive_failures: 0,
            retry_after: None,
            last_error: None,
            features: None,
            response_cache: HashMap::new(),
        }
    }
}

struct PlexRuntimeController {
    metadata_limit: usize,
    artwork_limit: usize,
    metadata_sem: Arc<Semaphore>,
    artwork_sem: Arc<Semaphore>,
    http_clients: std::sync::Mutex<HashMap<String, Client>>,
    providers: std::sync::Mutex<HashMap<String, ProviderRuntimeState>>,
    host_pacing: std::sync::Mutex<HashMap<String, Arc<AsyncMutex<Option<Instant>>>>>,
}

impl PlexRuntimeController {
    fn new() -> Self {
        let metadata_limit = compute_metadata_concurrency();
        let artwork_limit = PLEX_ARTWORK_CONCURRENCY;
        Self {
            metadata_limit,
            artwork_limit,
            metadata_sem: Arc::new(Semaphore::new(metadata_limit)),
            artwork_sem: Arc::new(Semaphore::new(artwork_limit)),
            http_clients: std::sync::Mutex::new(HashMap::new()),
            providers: std::sync::Mutex::new(HashMap::new()),
            host_pacing: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn get_or_build_http_client(&self, proxy: &str, base_url: &str) -> Option<Client> {
        let proxy_trim = proxy.trim();
        let base_host = extract_host(base_url).unwrap_or_default();
        let key = format!("{proxy_trim}|{base_host}");
        if let Ok(map) = self.http_clients.lock() {
            if let Some(c) = map.get(&key) {
                return Some(c.clone());
            }
        }
        let ua = format!("QnapMediaHub/{}", env!("CARGO_PKG_VERSION"));
        let client = crate::core::net_guard::build_safe_http_client(
            PLEX_REQUEST_TIMEOUT.as_secs(),
            proxy_trim,
            Some(&ua),
            &[base_url],
        )
        .ok()?;
        if let Ok(mut map) = self.http_clients.lock() {
            if map.len() > 32 {
                map.clear();
            }
            let entry = map.entry(key).or_insert_with(|| client.clone());
            return Some(entry.clone());
        }
        Some(client)
    }

    fn check_cooldown(&self, base_url: &str) -> Result<(), String> {
        let Ok(mut map) = self.providers.lock() else {
            return Ok(());
        };
        let Some(st) = map.get_mut(base_url) else {
            return Ok(());
        };
        if let Some(until) = st.retry_after {
            let now = Instant::now();
            if until > now {
                let rem = until.duration_since(now).as_secs().max(1);
                return Err(format!(
                    "Plex 元数据服务处于 {} 冷却中，请 {} 秒后重试",
                    st.status.as_label(),
                    rem
                ));
            }
            st.retry_after = None;
        }
        Ok(())
    }

    fn is_in_cooldown(&self, base_url: &str) -> bool {
        self.check_cooldown(base_url).is_err()
    }

    fn record_success(&self, base_url: &str) {
        if let Ok(mut map) = self.providers.lock() {
            let st = map.entry(base_url.to_string()).or_default();
            st.status = ProviderHealthStatus::Online;
            st.consecutive_failures = 0;
            st.retry_after = None;
            st.last_error = None;
        }
    }

    fn record_http_failure(
        &self,
        base_url: &str,
        status_code: u16,
        retry_after_hdr: Option<Duration>,
        is_discovery: bool,
        err_msg: &str,
    ) -> bool {
        let Ok(mut map) = self.providers.lock() else {
            return false;
        };
        let st = map.entry(base_url.to_string()).or_default();
        let now = Instant::now();
        match status_code {
            429 | 423 => {
                st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                st.status = ProviderHealthStatus::Throttled;
                let cooldown = retry_after_hdr.unwrap_or_else(|| {
                    Duration::from_secs(compute_plex_backoff_secs(st.consecutive_failures))
                });
                st.retry_after = Some(now + cooldown);
                st.last_error = Some(err_msg.to_string());
                tracing::warn!(
                    base_url,
                    status = status_code,
                    retry_after_secs = cooldown.as_secs(),
                    failures = st.consecutive_failures,
                    "Plex 元数据服务限流，已进入冷却"
                );
                true
            }
            503 => {
                st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                st.status = ProviderHealthStatus::Overloaded;
                let cooldown = retry_after_hdr.unwrap_or_else(|| {
                    Duration::from_secs(compute_plex_backoff_secs(st.consecutive_failures))
                });
                st.retry_after = Some(now + cooldown);
                st.last_error = Some(err_msg.to_string());
                tracing::warn!(
                    base_url,
                    status = status_code,
                    retry_after_secs = cooldown.as_secs(),
                    failures = st.consecutive_failures,
                    "Plex 元数据服务过载，已进入冷却"
                );
                true
            }
            401 | 403 => {
                st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                st.status = ProviderHealthStatus::Unauthorized;
                let cooldown =
                    Duration::from_secs(compute_plex_backoff_secs(st.consecutive_failures));
                st.retry_after = Some(now + cooldown);
                st.last_error = Some(err_msg.to_string());
                tracing::warn!(
                    base_url,
                    status = status_code,
                    retry_after_secs = cooldown.as_secs(),
                    "Plex 元数据服务鉴权失败，已进入冷却"
                );
                true
            }
            500..=599 => {
                st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                st.last_error = Some(err_msg.to_string());
                if is_discovery || st.consecutive_failures >= 3 {
                    let cooldown =
                        Duration::from_secs(compute_plex_backoff_secs(st.consecutive_failures));
                    st.status = ProviderHealthStatus::Offline;
                    st.retry_after = Some(now + cooldown);
                    tracing::warn!(
                        base_url,
                        status = status_code,
                        retry_after_secs = cooldown.as_secs(),
                        failures = st.consecutive_failures,
                        "Plex 元数据服务连续 5xx 失败，已进入冷却"
                    );
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn record_transport_failure(&self, base_url: &str, is_discovery: bool, err_msg: &str) -> bool {
        let Ok(mut map) = self.providers.lock() else {
            return false;
        };
        let st = map.entry(base_url.to_string()).or_default();
        st.consecutive_failures = st.consecutive_failures.saturating_add(1);
        st.last_error = Some(err_msg.to_string());
        if is_discovery || st.consecutive_failures >= 3 {
            let cooldown = Duration::from_secs(compute_plex_backoff_secs(st.consecutive_failures));
            st.status = ProviderHealthStatus::Offline;
            st.retry_after = Some(Instant::now() + cooldown);
            tracing::warn!(
                base_url,
                retry_after_secs = cooldown.as_secs(),
                failures = st.consecutive_failures,
                "Plex 元数据服务连接失败，已进入冷却"
            );
            true
        } else {
            false
        }
    }

    fn reset_provider(&self, base_url: &str) {
        if let Ok(mut map) = self.providers.lock() {
            if let Some(st) = map.get_mut(base_url) {
                st.status = ProviderHealthStatus::Online;
                st.consecutive_failures = 0;
                st.retry_after = None;
                st.last_error = None;
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn clear_provider_all(&self, base_url: &str) {
        if let Ok(mut map) = self.providers.lock() {
            map.remove(base_url);
        }
        if let Ok(mut pacing) = self.host_pacing.lock() {
            pacing.remove(base_url);
        }
    }

    fn status_snapshot(&self, base_url: &str) -> ProviderStatusSnapshot {
        let Ok(mut map) = self.providers.lock() else {
            return ProviderStatusSnapshot {
                status: ProviderHealthStatus::Online,
                consecutive_failures: 0,
                retry_after_secs: 0,
                metadata_concurrency_limit: self.metadata_limit,
                artwork_concurrency_limit: self.artwork_limit,
                last_error: None,
            };
        };
        let Some(st) = map.get_mut(base_url) else {
            return ProviderStatusSnapshot {
                status: ProviderHealthStatus::Online,
                consecutive_failures: 0,
                retry_after_secs: 0,
                metadata_concurrency_limit: self.metadata_limit,
                artwork_concurrency_limit: self.artwork_limit,
                last_error: None,
            };
        };
        let now = Instant::now();
        let retry_after_secs = match st.retry_after {
            Some(until) if until > now => until.duration_since(now).as_secs().max(1),
            Some(_) => {
                st.retry_after = None;
                0
            }
            None => 0,
        };
        ProviderStatusSnapshot {
            status: st.status,
            consecutive_failures: st.consecutive_failures,
            retry_after_secs,
            metadata_concurrency_limit: self.metadata_limit,
            artwork_concurrency_limit: self.artwork_limit,
            last_error: st.last_error.clone(),
        }
    }

    fn get_cached_features(&self, base_url: &str) -> Option<DiscoveredFeatures> {
        let map = self.providers.lock().ok()?;
        let f = map.get(base_url)?.features.as_ref()?;
        if f.fetched_at
            .map(|t| t.elapsed() < FEATURE_CACHE_TTL)
            .unwrap_or(false)
        {
            Some(f.clone())
        } else {
            None
        }
    }

    fn set_cached_features(&self, base_url: &str, features: DiscoveredFeatures) {
        if let Ok(mut map) = self.providers.lock() {
            map.entry(base_url.to_string()).or_default().features = Some(features);
        }
    }

    fn get_cached_json(&self, base_url: &str, key: &str) -> Option<Value> {
        let mut map = self.providers.lock().ok()?;
        let st = map.get_mut(base_url)?;
        if let Some(entry) = st.response_cache.get(key) {
            if entry.fetched_at.elapsed() < entry.ttl {
                return Some(entry.value.clone());
            }
        }
        st.response_cache.remove(key);
        None
    }

    fn put_cached_json(&self, base_url: &str, key: String, value: Value, ttl: Duration) {
        let Ok(mut map) = self.providers.lock() else {
            return;
        };
        let st = map.entry(base_url.to_string()).or_default();
        if st.response_cache.len() >= RESPONSE_CACHE_MAX_ENTRIES {
            st.response_cache
                .retain(|_, v| v.fetched_at.elapsed() < v.ttl);
            if st.response_cache.len() >= RESPONSE_CACHE_MAX_ENTRIES {
                if let Some(oldest_key) = st
                    .response_cache
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    st.response_cache.remove(&oldest_key);
                }
            }
        }
        st.response_cache.insert(
            key,
            CachedJsonEntry {
                value,
                fetched_at: Instant::now(),
                ttl,
            },
        );
    }

    async fn pace_request(&self, base_url: &str) {
        if is_loopback_base_url(base_url) {
            return;
        }
        let pacing_lock = {
            let Ok(mut map) = self.host_pacing.lock() else {
                return;
            };
            map.entry(base_url.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
                .clone()
        };
        let mut last = pacing_lock.lock().await;
        if let Some(prev) = *last {
            let elapsed = prev.elapsed();
            if elapsed < PLEX_REMOTE_MIN_INTERVAL {
                tokio::time::sleep(PLEX_REMOTE_MIN_INTERVAL - elapsed).await;
            }
        }
        *last = Some(Instant::now());
    }
}

static PLEX_RUNTIME: OnceLock<PlexRuntimeController> = OnceLock::new();

fn plex_runtime() -> &'static PlexRuntimeController {
    PLEX_RUNTIME.get_or_init(PlexRuntimeController::new)
}

fn is_same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .map(|h| h.to_ascii_lowercase())
            .as_deref()
            == b.host_str()
                .map(|h| h.to_ascii_lowercase())
                .as_deref()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// 发送 HTTP 请求并手工处理最多 `PLEX_MAX_REDIRECTS` (8) 跳重定向。
/// 对齐 Plex `sub_11a6eec`：一旦发生跨域重定向，立即剥离所有 `X-Plex-*` 及 `Authorization` 请求头，防止令牌泄露。
async fn send_with_safe_redirects(
    http: &Client,
    initial_method: Method,
    initial_url: &str,
    mut headers: HeaderMap,
    json_body: Option<&Value>,
    proxy_configured: bool,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut method = initial_method;
    let mut current_url = initial_url.to_string();
    let mut send_body = json_body.is_some();

    for hop in 0..=PLEX_MAX_REDIRECTS {
        let mut req = http.request(method.clone(), &current_url).headers(headers.clone());
        if send_body && matches!(method, Method::POST | Method::PUT) {
            if let Some(body) = json_body {
                req = req.json(body);
            }
        }
        let resp = req.send().await?;
        let status = resp.status();
        let is_redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if !is_redirect || hop == PLEX_MAX_REDIRECTS {
            return Ok(resp);
        }
        let Some(loc_raw) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
            return Ok(resp);
        };
        let Ok(base_parsed) = Url::parse(&current_url) else {
            return Ok(resp);
        };
        let Ok(next_parsed) = base_parsed.join(loc_raw.trim()) else {
            return Ok(resp);
        };
        if !matches!(next_parsed.scheme(), "http" | "https") {
            return Ok(resp);
        }
        // 若初始 URL 为公网地址，绝不允许跨域重定向至私网/回环（防止 302 SSRF 绕过）；
        // 若用户显式配置了本地/私网镜像（如测试 mock），仍保留剥离鉴权头后的重定向兼容
        let initial_is_public =
            crate::core::net_guard::validate_outbound_url(initial_url, false).is_ok();
        if initial_is_public
            && !is_same_origin(&base_parsed, &next_parsed)
            && crate::core::net_guard::validate_outbound_url_checked(
                next_parsed.as_str(),
                false,
                proxy_configured,
            )
            .await
            .is_err()
        {
            tracing::warn!(
                target = %next_parsed,
                "已拦截跨源重定向至受限/内网地址"
            );
            return Ok(resp);
        }
        if !is_same_origin(&base_parsed, &next_parsed) {
            let to_remove: Vec<reqwest::header::HeaderName> = headers
                .keys()
                .filter(|k| {
                    let name = k.as_str().to_ascii_lowercase();
                    name.starts_with("x-plex-") || *k == AUTHORIZATION
                })
                .cloned()
                .collect();
            if !to_remove.is_empty() {
                tracing::debug!(
                    from_host = ?base_parsed.host_str(),
                    to_host = ?next_parsed.host_str(),
                    dropped_count = to_remove.len(),
                    "Dropping X-Plex-* headers due to cross-origin redirect"
                );
                for name in to_remove {
                    headers.remove(name);
                }
            }
        }
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
        ) && method == Method::POST
        {
            method = Method::GET;
            send_body = false;
            headers.remove(CONTENT_TYPE);
        }
        current_url = next_parsed.to_string();
    }
    unreachable!()
}

enum MetadataCallError {
    Abort(String),
    Retryable(String),
}

/// 合并全局设置、媒体库偏好与单条目覆盖后的有效 Plex 代理参数
#[derive(Debug, Clone)]
pub struct EffectivePlexPrefs {
    pub language: String,
    pub country: String,
    pub ratings_source: String,
    pub show_ordering: String,
    pub use_original_title: bool,
    pub localized_artwork: bool,
    pub use_season_titles: bool,
    pub include_adult: bool,
}

impl EffectivePlexPrefs {
    pub fn resolve(
        settings: &AppSettings,
        lib: Option<&LibraryRecord>,
        item_prefs: Option<&Value>,
    ) -> Self {
        let lp = lib.map(|l| &l.agent_prefs);

        let item_lang = item_prefs
            .and_then(|v| v.get("languageOverride").or_else(|| v.get("language_override")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let language = item_lang
            .or_else(|| {
                lib.and_then(|l| l.language.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                let s = settings.language.trim();
                (!s.is_empty()).then_some(s)
            })
            .unwrap_or(crate::core::dict::DEFAULT_SCRAPE_LANGUAGE)
            .to_string();

        let country = crate::core::dict::normalize_country_code(
            lp.map(|p| p.country.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let s = settings.plex_metadata_country.trim();
                    (!s.is_empty()).then_some(s)
                })
                .unwrap_or(crate::core::dict::DEFAULT_COUNTRY),
        );

        let ratings_source = crate::core::dict::normalize_ratings_source(
            lp.map(|p| p.ratings_source.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let s = settings.plex_ratings_source.trim();
                    (!s.is_empty()).then_some(s)
                })
                .unwrap_or(crate::core::dict::DEFAULT_RATINGS_SOURCE),
        );

        let item_ordering = item_prefs
            .and_then(|v| v.get("showOrdering").or_else(|| v.get("show_ordering")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let show_ordering = crate::core::dict::normalize_show_ordering(
            item_ordering
                .or_else(|| {
                    lp.map(|p| p.show_ordering.trim())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    let s = settings.plex_show_ordering.trim();
                    (!s.is_empty()).then_some(s)
                })
                .unwrap_or(crate::core::dict::DEFAULT_SHOW_ORDERING),
        );

        let item_orig_title = item_prefs
            .and_then(|v| v.get("useOriginalTitle").or_else(|| v.get("use_original_title")))
            .and_then(|v| v.as_bool());
        let use_original_title = item_orig_title
            .or_else(|| lp.and_then(|p| p.use_original_title))
            .unwrap_or(settings.plex_use_original_title);

        let localized_artwork = lp
            .and_then(|p| p.localized_artwork)
            .unwrap_or(settings.plex_localized_artwork);

        let use_season_titles = lp.and_then(|p| p.use_season_titles).unwrap_or(false);

        let include_adult = lp
            .and_then(|p| p.include_adult)
            .unwrap_or(settings.plex_include_adult);

        Self {
            language,
            country,
            ratings_source,
            show_ordering,
            use_original_title,
            localized_artwork,
            use_season_titles,
            include_adult,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredFeatures {
    pub title: String,
    pub identifier: String,
    pub match_path: String,
    pub metadata_path: String,
    pub feature_count: usize,
    #[serde(skip)]
    pub fetched_at: Option<Instant>,
}

impl Default for DiscoveredFeatures {
    fn default() -> Self {
        Self {
            title: "Plex Metadata Provider".to_string(),
            identifier: "tv.plex.provider.metadata".to_string(),
            match_path: "/library/metadata/matches".to_string(),
            metadata_path: "/library/metadata".to_string(),
            feature_count: 0,
            fetched_at: None,
        }
    }
}

/// 判断 ID 是否属于 Plex 原生刮削源（支持 `plex:movie:<key>`、`plex:show:<key>`、`plex://movie/<key>`、`plex://show/<key>`）
pub fn is_plex_id(raw: &str) -> bool {
    parse_plex_id(raw).is_some()
}

/// 解析 Plex 源 ID，返回 `(media_kind, rating_key)`，其中 `media_kind` 为 `"movie"`、`"show"` 或 `"season"`。
pub fn parse_plex_id(raw: &str) -> Option<(&'static str, String)> {
    let trimmed = raw.trim();
    for (prefix, kind) in [
        ("plex:movie:", "movie"),
        ("plex://movie/", "movie"),
        ("plex:show:", "show"),
        ("plex://show/", "show"),
        ("plex:tv:", "show"),
        ("plex://tv/", "show"),
        ("plex:season:", "season"),
        ("plex://season/", "season"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let key = rest.trim();
            if !key.contains('/') && !key.contains('\\') && is_safe_rating_key(key) {
                return Some((kind, key.to_string()));
            }
        }
    }
    None
}

fn is_safe_rating_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_official_plex_metadata_host(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    reqwest::Url::parse(&lower)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .map(|h| h == "metadata.provider.plex.tv" || h.ends_with(".metadata.provider.plex.tv"))
        .unwrap_or(false)
}

fn extract_host(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

fn clean_image_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(ACCEPT, HeaderValue::from_static("image/*, */*;q=0.8"));
    h
}

/// 同步校验图片 URL 的基础安全性（复用 `net_guard`，仅放行显式配置的同源 base_url）。
fn is_safe_image_url(url: &str, allowed_base_url: Option<&str>) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(base) = allowed_base_url {
        if crate::core::net_guard::url_matches_allowed_host(trimmed, base) {
            return crate::core::net_guard::validate_outbound_url(trimmed, true).is_ok();
        }
    }
    crate::core::net_guard::validate_outbound_url(trimmed, false).is_ok()
}

/// 解析媒体库 `agent` 对应的有效刮削策略标识
pub fn normalized_library_agent(lib: &LibraryRecord) -> &str {
    let a = lib.agent.trim();
    if a.is_empty() {
        crate::core::dict::default_agent_for_library_type(&lib.collection_type)
    } else {
        a
    }
}

#[derive(Clone)]
pub struct PlexAgentClient {
    http: Client,
    base_url: String,
    token: Option<String>,
    client_id: String,
    proxy_configured: bool,
    pub prefs: EffectivePlexPrefs,
}

impl PlexAgentClient {
    /// 依据全局设置、可选媒体库与可选条目偏好构建客户端。
    ///
    /// 合规边界：
    /// - 严禁调用 `https://meta.plex.tv/{metadata,tmdb}/key` 获取 Plex 私有密钥；
    /// - 当 `base_url` 为官方 `metadata.provider.plex.tv` 且未配置用户自有 `plex_metadata_token` 时返回 `None`；
    /// - 当用户配置了自定义兼容提供端地址（如自建代理或测试 Mock）时，允许无 token 或携带配置的 token。
    pub fn from_settings(
        settings: &AppSettings,
        lib: Option<&LibraryRecord>,
        item_prefs: Option<&Value>,
        client_id: &str,
    ) -> Option<Self> {
        if !settings.plex_metadata_enabled {
            return None;
        }
        let raw_base = settings.plex_metadata_url.trim().trim_end_matches('/');
        let base_url = if raw_base.is_empty() {
            DEFAULT_PLEX_METADATA_URL.to_string()
        } else {
            raw_base.to_string()
        };
        let token = Some(settings.plex_metadata_token.trim().to_string())
            .filter(|s| !s.is_empty());

        if is_official_plex_metadata_host(&base_url) && token.is_none() {
            return None;
        }

        let proxy = settings.http_proxy.trim();
        let http = plex_runtime().get_or_build_http_client(proxy, &base_url)?;
        let prefs = EffectivePlexPrefs::resolve(settings, lib, item_prefs);
        let cid = if client_id.trim().is_empty() {
            "qnap-media-hub".to_string()
        } else {
            client_id.trim().to_string()
        };

        Some(Self {
            http,
            base_url,
            token,
            client_id: cid,
            proxy_configured: !proxy.is_empty(),
            prefs,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn provider_status(&self) -> ProviderStatusSnapshot {
        plex_runtime().status_snapshot(&self.base_url)
    }

    pub fn is_in_cooldown(&self) -> bool {
        plex_runtime().is_in_cooldown(&self.base_url)
    }

    pub fn reset_provider_state(base_url: &str) {
        let normalized = base_url.trim().trim_end_matches('/');
        plex_runtime().clear_provider_all(normalized);
    }

    /// 构造对齐 Plex 1.43.5 `sub_104cd44` / `sub_e1905c` / `sub_9849bc` 的标准请求头
    fn build_headers(&self, with_json_content_type: bool) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(ACCEPT, HeaderValue::from_static("application/json"));
        if with_json_content_type {
            h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        if let Ok(v) = HeaderValue::from_str(PLEX_PROVIDER_VERSION) {
            h.insert("x-plex-provider-version", v);
        }
        if let Ok(v) = HeaderValue::from_str(&self.client_id) {
            h.insert("x-plex-client-identifier", v);
        }
        h.insert("x-plex-product", HeaderValue::from_static("QnapMediaHub"));
        if let Ok(v) = HeaderValue::from_str(env!("CARGO_PKG_VERSION")) {
            h.insert("x-plex-version", v);
        }
        h.insert("x-plex-platform", HeaderValue::from_static("Linux"));
        h.insert("x-plex-provides", HeaderValue::from_static("server"));
        if let Ok(v) = HeaderValue::from_str(&self.prefs.language) {
            h.insert("x-plex-language", v);
        }
        if let Ok(v) = HeaderValue::from_str(&self.prefs.country) {
            h.insert("x-plex-country", v);
        }
        h.insert("x-plex-text-format", HeaderValue::from_static("markdown"));
        if let Some(ref tok) = self.token {
            if let Ok(v) = HeaderValue::from_str(tok) {
                h.insert("x-plex-token", v);
            }
        }
        h
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_metadata_json(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, &str)],
        json_body: Option<&Value>,
        cache_key: Option<String>,
        cache_ttl: Duration,
        is_discovery: bool,
        bypass_cache: bool,
        op_label: &str,
    ) -> Result<Value, MetadataCallError> {
        let rt = plex_runtime();
        if !bypass_cache {
            if let Some(ref key) = cache_key {
                if let Some(cached) = rt.get_cached_json(&self.base_url, key) {
                    return Ok(cached);
                }
            }
        }

        if let Err(msg) = rt.check_cooldown(&self.base_url) {
            return Err(MetadataCallError::Abort(msg));
        }

        let _permit = rt
            .metadata_sem
            .acquire()
            .await
            .map_err(|_| MetadataCallError::Abort("Plex 元数据并发闸门已关闭".to_string()))?;

        // 获取信号量后二次检查冷却状态，避免排队请求继续撞向已被熔断的提供端
        if let Err(msg) = rt.check_cooldown(&self.base_url) {
            return Err(MetadataCallError::Abort(msg));
        }

        rt.pace_request(&self.base_url).await;

        let final_url = if query.is_empty() {
            url.to_string()
        } else if let Ok(mut parsed) = Url::parse(url) {
            {
                let mut pairs = parsed.query_pairs_mut();
                for (k, v) in query {
                    pairs.append_pair(k, v);
                }
            }
            parsed.to_string()
        } else {
            url.to_string()
        };

        let headers = self.build_headers(json_body.is_some());
        let resp = match send_with_safe_redirects(
            &self.http,
            method,
            &final_url,
            headers,
            json_body,
            self.proxy_configured,
        )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("{op_label}失败: {e}");
                let tripped = rt.record_transport_failure(&self.base_url, is_discovery, &msg);
                return if tripped {
                    Err(MetadataCallError::Abort(msg))
                } else {
                    Err(MetadataCallError::Retryable(msg))
                };
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let retry_after_hdr = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_retry_after_header);
            let msg = if let Some(ra) = retry_after_hdr {
                format!("{op_label}返回 HTTP {code} (Retry-After: {}s)", ra.as_secs())
            } else {
                format!("{op_label}返回 HTTP {code}")
            };
            let tripped = rt.record_http_failure(
                &self.base_url,
                code,
                retry_after_hdr,
                is_discovery,
                &msg,
            );
            return if tripped || matches!(code, 401 | 403 | 423 | 429 | 503) {
                Err(MetadataCallError::Abort(msg))
            } else {
                Err(MetadataCallError::Retryable(msg))
            };
        }

        let val: Value = resp
            .json()
            .await
            .map_err(|e| MetadataCallError::Retryable(format!("{op_label} JSON 解析失败: {e}")))?;

        rt.record_success(&self.base_url);
        if let Some(key) = cache_key {
            rt.put_cached_json(&self.base_url, key, val.clone(), cache_ttl);
        }
        Ok(val)
    }

    /// 请求 `GET <base_url>?includePreferences=1`，解析 `MediaProvider.Feature[]`
    pub async fn discover(&self) -> Result<DiscoveredFeatures, String> {
        if let Some(f) = plex_runtime().get_cached_features(&self.base_url) {
            return Ok(f);
        }
        self.discover_inner(false).await
    }

    /// 清除当前提供端冷却状态并强制发起实时连通性发现探测
    pub async fn discover_fresh(&self) -> Result<DiscoveredFeatures, String> {
        plex_runtime().reset_provider(&self.base_url);
        self.discover_inner(true).await
    }

    async fn discover_inner(&self, bypass_cache: bool) -> Result<DiscoveredFeatures, String> {
        let url = format!("{}/?includePreferences=1", self.base_url);
        let body = self
            .execute_metadata_json(
                Method::GET,
                &url,
                &[],
                None,
                None,
                FEATURE_CACHE_TTL,
                true,
                bypass_cache,
                "Plex 元数据提供端发现",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;

        let mut features = parse_media_provider_features(&body);
        features.fetched_at = Some(Instant::now());
        plex_runtime().set_cached_features(&self.base_url, features.clone());
        Ok(features)
    }

    async fn ensure_features(&self) -> Result<DiscoveredFeatures, String> {
        if let Some(f) = plex_runtime().get_cached_features(&self.base_url) {
            return Ok(f);
        }
        plex_runtime().check_cooldown(&self.base_url)?;
        match self.discover().await {
            Ok(f) => Ok(f),
            Err(e) => {
                if plex_runtime().is_in_cooldown(&self.base_url) {
                    Err(e)
                } else {
                    tracing::debug!(error = %e, "Plex 提供端自描述发现失败，回退并缓存默认 Feature 路径");
                    let fallback = DiscoveredFeatures {
                        fetched_at: Some(Instant::now()),
                        ..Default::default()
                    };
                    plex_runtime().set_cached_features(&self.base_url, fallback.clone());
                    Ok(fallback)
                }
            }
        }
    }

    /// 电影匹配（对齐 `sub_9849bc` JSON POST 协议）
    pub async fn search_movies(
        &self,
        title: &str,
        year: Option<i32>,
        guid: Option<&str>,
        filename: Option<&str>,
        file_hash: Option<&str>,
        manual: bool,
    ) -> Result<Vec<TmdbSearchCandidate>, String> {
        let features = self.ensure_features().await?;
        let url = join_provider_url(&self.base_url, &features.match_path);
        let variants = build_bilingual_query_variants(title);
        if variants.is_empty() && guid.is_none() {
            return Ok(Vec::new());
        }
        let query_list: Vec<String> = if variants.is_empty() {
            vec![String::new()]
        } else {
            variants
        };
        let mut best_by_key: HashMap<String, TmdbSearchCandidate> = HashMap::new();
        let mut last_err: Option<String> = None;

        for (vi, qv) in query_list.iter().enumerate() {
            if vi > 0 {
                let top_score = best_by_key.values().map(|c| c.score).max().unwrap_or(0);
                if top_score >= 75 {
                    break;
                }
            }
            let body = build_movie_match_body(
                qv,
                year,
                guid,
                if vi == 0 { filename } else { None },
                if vi == 0 { file_hash } else { None },
                manual,
                self.prefs.include_adult,
            );
            let cache_key = (!manual).then(|| {
                format!(
                    "match:movie:{}:{}:{}:{}:{}:{}",
                    qv.to_lowercase(),
                    year.unwrap_or(0),
                    guid.unwrap_or(""),
                    self.prefs.language,
                    self.prefs.country,
                    self.prefs.include_adult
                )
            });
            let json_val = match self
                .execute_metadata_json(
                    Method::POST,
                    &url,
                    &[],
                    Some(&body),
                    cache_key,
                    MATCH_CACHE_TTL,
                    false,
                    manual,
                    "Plex 电影匹配",
                )
                .await
            {
                Ok(v) => v,
                Err(MetadataCallError::Abort(e)) => {
                    // 限流/过载/鉴权失败/冷却态立即中止双语变体重试循环
                    return Err(e);
                }
                Err(MetadataCallError::Retryable(e)) => {
                    last_err = Some(e);
                    continue;
                }
            };

            let items = extract_metadata_array(&json_val);
            let q_lower = qv.to_lowercase();
            for (rank, m) in items.iter().enumerate() {
                let Some(cand) = parse_search_candidate(m, "movie", &q_lower, year, rank) else {
                    continue;
                };
                match best_by_key.get(&cand.tmdb_id) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_key.insert(cand.tmdb_id.clone(), cand);
                    }
                }
            }
        }

        // 若传入年份导致完全无候选，去掉年份对前 2 个变体兜底重试（与 search_tv 对齐）
        if best_by_key.is_empty() && year.is_some() && guid.is_none() {
            for (vi, qv) in query_list.iter().take(2).enumerate() {
                let body = build_movie_match_body(
                    qv,
                    None,
                    None,
                    if vi == 0 { filename } else { None },
                    if vi == 0 { file_hash } else { None },
                    manual,
                    self.prefs.include_adult,
                );
                let cache_key = (!manual).then(|| {
                    format!(
                        "match:movie:{}:0::{}:{}:{}",
                        qv.to_lowercase(),
                        self.prefs.language,
                        self.prefs.country,
                        self.prefs.include_adult
                    )
                });
                let json_val = match self
                    .execute_metadata_json(
                        Method::POST,
                        &url,
                        &[],
                        Some(&body),
                        cache_key,
                        MATCH_CACHE_TTL,
                        false,
                        manual,
                        "Plex 电影无年份兜底匹配",
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(MetadataCallError::Abort(e)) => return Err(e),
                    Err(MetadataCallError::Retryable(e)) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let items = extract_metadata_array(&json_val);
                let q_lower = qv.to_lowercase();
                for (rank, m) in items.iter().enumerate() {
                    let Some(cand) = parse_search_candidate(m, "movie", &q_lower, None, rank) else {
                        continue;
                    };
                    match best_by_key.get(&cand.tmdb_id) {
                        Some(prev) if prev.score >= cand.score => {}
                        _ => {
                            best_by_key.insert(cand.tmdb_id.clone(), cand);
                        }
                    }
                }
            }
        }

        if best_by_key.is_empty() {
            if let Some(e) = last_err {
                return Err(e);
            }
        }
        let mut out: Vec<TmdbSearchCandidate> = best_by_key.into_values().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.score));
        Ok(out)
    }

    /// 剧集匹配（对齐 `sub_9b544c` JSON POST 协议）
    pub async fn search_tv(
        &self,
        title: &str,
        year: Option<i32>,
        guid: Option<&str>,
        filename: Option<&str>,
        manual: bool,
    ) -> Result<Vec<TmdbSearchCandidate>, String> {
        let features = self.ensure_features().await?;
        let url = join_provider_url(&self.base_url, &features.match_path);
        let variants = build_bilingual_query_variants(title);
        if variants.is_empty() && guid.is_none() {
            return Ok(Vec::new());
        }
        let query_list: Vec<String> = if variants.is_empty() {
            vec![String::new()]
        } else {
            variants
        };
        let mut best_by_key: HashMap<String, TmdbSearchCandidate> = HashMap::new();
        let mut last_err: Option<String> = None;

        for (vi, qv) in query_list.iter().enumerate() {
            if vi > 0 {
                let top_score = best_by_key.values().map(|c| c.score).max().unwrap_or(0);
                if top_score >= 75 {
                    break;
                }
            }
            let body = build_tv_match_body(
                qv,
                year,
                guid,
                if vi == 0 { filename } else { None },
                manual,
                self.prefs.include_adult,
                &self.prefs.show_ordering,
            );
            let cache_key = (!manual).then(|| {
                format!(
                    "match:tv:{}:{}:{}:{}:{}:{}:{}",
                    qv.to_lowercase(),
                    year.unwrap_or(0),
                    guid.unwrap_or(""),
                    self.prefs.language,
                    self.prefs.country,
                    self.prefs.show_ordering,
                    self.prefs.include_adult
                )
            });
            let json_val = match self
                .execute_metadata_json(
                    Method::POST,
                    &url,
                    &[],
                    Some(&body),
                    cache_key,
                    MATCH_CACHE_TTL,
                    false,
                    manual,
                    "Plex 剧集匹配",
                )
                .await
            {
                Ok(v) => v,
                Err(MetadataCallError::Abort(e)) => {
                    return Err(e);
                }
                Err(MetadataCallError::Retryable(e)) => {
                    last_err = Some(e);
                    continue;
                }
            };

            let items = extract_metadata_array(&json_val);
            let q_lower = qv.to_lowercase();
            for (rank, m) in items.iter().enumerate() {
                let Some(cand) = parse_search_candidate(m, "show", &q_lower, year, rank) else {
                    continue;
                };
                match best_by_key.get(&cand.tmdb_id) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_key.insert(cand.tmdb_id.clone(), cand);
                    }
                }
            }
        }

        // 若传入年份（如季播年份）导致完全无候选，去掉年份对前 2 个变体兜底重试
        if best_by_key.is_empty() && year.is_some() {
            for (vi, qv) in query_list.iter().take(2).enumerate() {
                let body = build_tv_match_body(
                    qv,
                    None,
                    guid,
                    if vi == 0 { filename } else { None },
                    manual,
                    self.prefs.include_adult,
                    &self.prefs.show_ordering,
                );
                let cache_key = (!manual).then(|| {
                    format!(
                        "match:tv:{}:0:{}:{}:{}:{}:{}",
                        qv.to_lowercase(),
                        guid.unwrap_or(""),
                        self.prefs.language,
                        self.prefs.country,
                        self.prefs.show_ordering,
                        self.prefs.include_adult
                    )
                });
                let json_val = match self
                    .execute_metadata_json(
                        Method::POST,
                        &url,
                        &[],
                        Some(&body),
                        cache_key,
                        MATCH_CACHE_TTL,
                        false,
                        manual,
                        "Plex 剧集无年份兜底匹配",
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(MetadataCallError::Abort(e)) => {
                        return Err(e);
                    }
                    Err(MetadataCallError::Retryable(e)) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let items = extract_metadata_array(&json_val);
                let q_lower = qv.to_lowercase();
                for (rank, m) in items.iter().enumerate() {
                    let Some(cand) = parse_search_candidate(m, "show", &q_lower, None, rank) else {
                        continue;
                    };
                    match best_by_key.get(&cand.tmdb_id) {
                        Some(prev) if prev.score >= cand.score => {}
                        _ => {
                            best_by_key.insert(cand.tmdb_id.clone(), cand);
                        }
                    }
                }
                if best_by_key.values().map(|c| c.score).max().unwrap_or(0) >= 75 {
                    break;
                }
            }
        }

        if best_by_key.is_empty() {
            if let Some(e) = last_err {
                return Err(e);
            }
        }
        let mut out: Vec<TmdbSearchCandidate> = best_by_key.into_values().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.score));
        Ok(out)
    }

    pub async fn search_and_fetch_movie(
        &self,
        title: &str,
        year: Option<i32>,
        guid: Option<&str>,
        filename: Option<&str>,
        file_hash: Option<&str>,
        auto_collections: bool,
    ) -> Result<Option<TmdbMetadata>, String> {
        let cands = self
            .search_movies(title, year, guid, filename, file_hash, false)
            .await?;
        let Some(best) = cands.first() else {
            return Ok(None);
        };
        // 无明确外部 GUID 时要求最低匹配分门限，避免极低相关候选误绑定
        if guid.is_none() && best.score < 30 {
            return Ok(None);
        }
        let Some((_, key)) = parse_plex_id(&best.tmdb_id) else {
            return Ok(None);
        };
        self.fetch_movie_by_key(&key, auto_collections)
            .await
            .map(Some)
    }

    pub async fn search_and_fetch_tv(
        &self,
        title: &str,
        year: Option<i32>,
        guid: Option<&str>,
        filename: Option<&str>,
    ) -> Result<Option<TmdbMetadata>, String> {
        let cands = self.search_tv(title, year, guid, filename, false).await?;
        let Some(best) = cands.first() else {
            return Ok(None);
        };
        if guid.is_none() && best.score < 30 {
            return Ok(None);
        }
        let Some((_, key)) = parse_plex_id(&best.tmdb_id) else {
            return Ok(None);
        };
        self.fetch_tv_by_key(&key).await.map(Some)
    }

    /// 电影详情（对齐 `sub_9856f4`）
    pub async fn fetch_movie_by_key(
        &self,
        rating_key: &str,
        auto_collections: bool,
    ) -> Result<TmdbMetadata, String> {
        self.fetch_movie_by_key_inner(rating_key, auto_collections, false)
            .await
    }

    /// 电影详情（绕过本地短周期缓存，用于手动刷新/Fix Match，仍受并发闸门与熔断保护）
    pub async fn fetch_movie_by_key_fresh(
        &self,
        rating_key: &str,
        auto_collections: bool,
    ) -> Result<TmdbMetadata, String> {
        self.fetch_movie_by_key_inner(rating_key, auto_collections, true)
            .await
    }

    async fn fetch_movie_by_key_inner(
        &self,
        rating_key: &str,
        auto_collections: bool,
        bypass_cache: bool,
    ) -> Result<TmdbMetadata, String> {
        let clean_key = rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex ratingKey".to_string());
        }
        let features = self.ensure_features().await?;
        let url = join_provider_url(
            &self.base_url,
            &format!("{}/{}", features.metadata_path.trim_end_matches('/'), clean_key),
        );
        let mut params = vec![("updating", "1"), ("includeReviews", "1")];
        if !auto_collections {
            params.push(("excludeElements", "Collection"));
        }
        let cache_key = Some(format!(
            "meta:movie:{clean_key}:{}:{}:{auto_collections}",
            self.prefs.language, self.prefs.country
        ));
        let val = self
            .execute_metadata_json(
                Method::GET,
                &url,
                &params,
                None,
                cache_key,
                METADATA_CACHE_TTL,
                false,
                bypass_cache,
                "Plex 获取电影详情",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;
        let meta = extract_metadata_array(&val)
            .into_iter()
            .next()
            .ok_or_else(|| "Plex 电影详情响应缺少 Metadata".to_string())?;
        Ok(parse_full_metadata(&meta, "movie", clean_key, &self.prefs))
    }

    /// 剧集详情（对齐 `sub_9b6358`）
    pub async fn fetch_tv_by_key(&self, rating_key: &str) -> Result<TmdbMetadata, String> {
        self.fetch_tv_by_key_inner(rating_key, false).await
    }

    /// 剧集详情（绕过本地短周期缓存，用于手动刷新/Fix Match，仍受并发闸门与熔断保护）
    pub async fn fetch_tv_by_key_fresh(&self, rating_key: &str) -> Result<TmdbMetadata, String> {
        self.fetch_tv_by_key_inner(rating_key, true).await
    }

    async fn fetch_tv_by_key_inner(
        &self,
        rating_key: &str,
        bypass_cache: bool,
    ) -> Result<TmdbMetadata, String> {
        let clean_key = rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex ratingKey".to_string());
        }
        let features = self.ensure_features().await?;
        let url = join_provider_url(
            &self.base_url,
            &format!("{}/{}", features.metadata_path.trim_end_matches('/'), clean_key),
        );
        let params = [
            ("updating", "1"),
            ("includeChildren", "1"),
            ("episodeOrder", self.prefs.show_ordering.as_str()),
        ];
        let cache_key = Some(format!(
            "meta:show:{clean_key}:{}:{}:{}",
            self.prefs.language, self.prefs.country, self.prefs.show_ordering
        ));
        let val = self
            .execute_metadata_json(
                Method::GET,
                &url,
                &params,
                None,
                cache_key,
                METADATA_CACHE_TTL,
                false,
                bypass_cache,
                "Plex 获取剧集详情",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;
        let meta = extract_metadata_array(&val)
            .into_iter()
            .next()
            .ok_or_else(|| "Plex 剧集详情响应缺少 Metadata".to_string())?;
        Ok(parse_full_metadata(&meta, "show", clean_key, &self.prefs))
    }

    /// 根据剧集 ratingKey 与季号解析对应季节点的 ratingKey
    pub async fn resolve_season_rating_key(
        &self,
        show_rating_key: &str,
        season_number: i32,
    ) -> Result<String, String> {
        let clean_key = show_rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex 剧集 ratingKey".to_string());
        }
        let features = self.ensure_features().await?;
        let meta_base = features.metadata_path.trim_end_matches('/');
        let seasons_url =
            join_provider_url(&self.base_url, &format!("{meta_base}/{clean_key}/children"));
        let seasons_cache_key = Some(format!(
            "meta:seasons:{clean_key}:{}:{}:{}",
            self.prefs.language, self.prefs.country, self.prefs.show_ordering
        ));
        let seasons_val = self
            .execute_metadata_json(
                Method::GET,
                &seasons_url,
                &[("episodeOrder", self.prefs.show_ordering.as_str())],
                None,
                seasons_cache_key,
                METADATA_CACHE_TTL,
                false,
                false,
                "Plex 获取季列表",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;
        let season_node = extract_metadata_array(&seasons_val)
            .into_iter()
            .find(|s| s.get("index").and_then(|v| v.as_i64()) == Some(season_number as i64))
            .ok_or_else(|| format!("未找到第 {season_number} 季"))?;
        season_node
            .get("ratingKey")
            .and_then(val_as_string)
            .filter(|s| is_safe_rating_key(s))
            .ok_or_else(|| "季节点缺少 ratingKey".to_string())
    }

    /// 获取剧集指定季及其全部分集（透传 `episodeOrder`，检测跨季共享 thumb 并补拉季专属 `/images`）
    pub async fn fetch_tv_season(
        &self,
        show_rating_key: &str,
        season_number: i32,
    ) -> Result<TmdbSeasonMetadata, String> {
        let clean_key = show_rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex 剧集 ratingKey".to_string());
        }
        let features = self.ensure_features().await?;
        let meta_base = features.metadata_path.trim_end_matches('/');

        let seasons_url = join_provider_url(&self.base_url, &format!("{meta_base}/{clean_key}/children"));
        let seasons_cache_key = Some(format!(
            "meta:seasons:{clean_key}:{}:{}:{}",
            self.prefs.language, self.prefs.country, self.prefs.show_ordering
        ));
        let seasons_val = self
            .execute_metadata_json(
                Method::GET,
                &seasons_url,
                &[("episodeOrder", self.prefs.show_ordering.as_str())],
                None,
                seasons_cache_key,
                METADATA_CACHE_TTL,
                false,
                false,
                "Plex 获取季列表",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;

        let all_seasons = extract_metadata_array(&seasons_val);
        let mut thumb_counts: HashMap<String, usize> = HashMap::new();
        for s in &all_seasons {
            if let Some(t) = s
                .get("thumb")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|x| !x.is_empty())
            {
                *thumb_counts.entry(t.to_string()).or_insert(0) += 1;
            }
        }

        let season_node = all_seasons
            .into_iter()
            .find(|s| s.get("index").and_then(|v| v.as_i64()) == Some(season_number as i64))
            .ok_or_else(|| format!("未找到第 {season_number} 季"))?;

        let season_key = season_node
            .get("ratingKey")
            .and_then(val_as_string)
            .filter(|s| is_safe_rating_key(s))
            .ok_or_else(|| "季节点缺少 ratingKey".to_string())?;

        let season_name = season_node
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let season_overview = season_node
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let season_thumb = season_node
            .get("thumb")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parent_thumb = season_node
            .get("parentThumb")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (_, _, _, node_posters, _) =
            extract_artwork(&season_node, self.prefs.localized_artwork, &self.prefs.language);
        let mut raw_posters = node_posters;

        let thumb_is_shared_or_parent = match season_thumb {
            None => true,
            Some(t) => parent_thumb == Some(t) || thumb_counts.get(t).copied().unwrap_or(0) >= 2,
        };
        if thumb_is_shared_or_parent || raw_posters.len() < 2 {
            let images_url =
                join_provider_url(&self.base_url, &format!("{meta_base}/{season_key}/images"));
            let images_cache_key = Some(format!(
                "meta:images:{season_key}:{}:{}",
                self.prefs.language, self.prefs.country
            ));
            let images_query = [
                ("X-Plex-Language", self.prefs.language.as_str()),
                ("X-Plex-Country", self.prefs.country.as_str()),
                ("episodeOrder", self.prefs.show_ordering.as_str()),
            ];
            if let Ok(val) = self
                .execute_metadata_json(
                    Method::GET,
                    &images_url,
                    &images_query,
                    None,
                    images_cache_key,
                    METADATA_CACHE_TTL,
                    false,
                    false,
                    "Plex 获取季候选艺术图",
                )
                .await
            {
                let (img_posters, _) = parse_images_response_with_base(
                    &val,
                    self.prefs.localized_artwork,
                    &self.prefs.language,
                    Some(&self.base_url),
                );
                for c in img_posters {
                    if !raw_posters.iter().any(|x| x == &c.url) {
                        raw_posters.push(c.url);
                    }
                }
            }

            let detail_url =
                join_provider_url(&self.base_url, &format!("{meta_base}/{season_key}"));
            let detail_cache_key = Some(format!(
                "meta:art_detail:season:{season_key}:{}:{}",
                self.prefs.language, self.prefs.country
            ));
            let detail_query = [
                ("updating", "1"),
                ("X-Plex-Language", self.prefs.language.as_str()),
                ("X-Plex-Country", self.prefs.country.as_str()),
                ("X-Plex-Text-Format", "markdown"),
            ];
            if let Ok(val) = self
                .execute_metadata_json(
                    Method::GET,
                    &detail_url,
                    &detail_query,
                    None,
                    detail_cache_key,
                    METADATA_CACHE_TTL,
                    false,
                    false,
                    "Plex 获取季详情候选艺术图",
                )
                .await
            {
                let (detail_posters, _) = parse_images_response_with_base(
                    &val,
                    self.prefs.localized_artwork,
                    &self.prefs.language,
                    Some(&self.base_url),
                );
                for c in detail_posters {
                    if !raw_posters.iter().any(|x| x == &c.url) {
                        raw_posters.push(c.url);
                    }
                }
            }
        }

        let poster_candidates =
            rank_season_poster_candidates(&raw_posters, parent_thumb, &thumb_counts);
        let season_poster = poster_candidates.first().cloned();

        let eps_url =
            join_provider_url(&self.base_url, &format!("{meta_base}/{season_key}/children"));
        let eps_cache_key = Some(format!(
            "meta:episodes:{season_key}:{}:{}:{}",
            self.prefs.language, self.prefs.country, self.prefs.show_ordering
        ));
        let eps_val = self
            .execute_metadata_json(
                Method::GET,
                &eps_url,
                &[("episodeOrder", self.prefs.show_ordering.as_str())],
                None,
                eps_cache_key,
                METADATA_CACHE_TTL,
                false,
                false,
                "Plex 获取分集列表",
            )
            .await
            .map_err(|e| match e {
                MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
            })?;

        let mut episodes = Vec::new();
        for ep in extract_metadata_array(&eps_val) {
            let Some(ep_no) = ep.get("index").and_then(|v| v.as_i64()).map(|n| n as i32) else {
                continue;
            };
            let rating = select_rating(&ep, &self.prefs.ratings_source);
            let runtime_minutes = ep
                .get("duration")
                .and_then(|v| v.as_i64())
                .filter(|d| *d > 0)
                .map(|ms| ms / 60_000);
            episodes.push(TmdbEpisodeMetadata {
                episode_number: ep_no,
                name: ep
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                overview: ep
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                air_date: ep
                    .get("originallyAvailableAt")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                rating,
                runtime_minutes,
                still_path: ep
                    .get("thumb")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }

        Ok(TmdbSeasonMetadata {
            season_number,
            name: season_name,
            overview: season_overview,
            poster_path: season_poster,
            plex_guid: Some(format!("plex://season/{season_key}")),
            poster_candidates,
            episodes,
        })
    }

    /// 返回 Plex 提供端给出的全量海报与背景图候选列表（同时合并详情 `Thumb[]`/`Art[]`/`OriginalImage[]` 与 `/images` 端点）
    pub async fn fetch_artwork_candidates(
        &self,
        plex_guid_or_key: &str,
    ) -> Result<(Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>), String> {
        self.fetch_artwork_candidates_with_refresh(plex_guid_or_key, false)
            .await
    }

    /// 返回 Plex 提供端给出的全量海报与背景图候选列表；`bypass_cache=true` 时绕过本地缓存强制刷新上游。
    pub async fn fetch_artwork_candidates_with_refresh(
        &self,
        plex_guid_or_key: &str,
        bypass_cache: bool,
    ) -> Result<(Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>), String> {
        let (kind, key) = if let Some((k, rk)) = parse_plex_id(plex_guid_or_key) {
            (k, rk)
        } else if is_safe_rating_key(plex_guid_or_key.trim()) {
            ("movie", plex_guid_or_key.trim().to_string())
        } else {
            return Err("无效的 Plex GUID".to_string());
        };

        let mut posters: Vec<PlexArtworkCandidate> = Vec::new();
        let mut backdrops: Vec<PlexArtworkCandidate> = Vec::new();
        let mut last_err: Option<String> = None;

        let fetch_pair = async |client: &PlexAgentClient,
                                bypass: bool,
                                out_p: &mut Vec<PlexArtworkCandidate>,
                                out_b: &mut Vec<PlexArtworkCandidate>|
               -> Option<String> {
            let mut err_msg: Option<String> = None;
            let features = match client.ensure_features().await {
                Ok(f) => f,
                Err(e) => return Some(e),
            };
            let meta_base = features.metadata_path.trim_end_matches('/');

            // 1) 条目详情接口：承载全量 Thumb[] / Art[] / OriginalImage[]（对齐 PMS sub_9750a8 / sub_f0fd8c）
            let detail_url =
                join_provider_url(&client.base_url, &format!("{meta_base}/{key}"));
            let mut detail_query: Vec<(&str, &str)> = vec![
                ("updating", "1"),
                ("X-Plex-Language", client.prefs.language.as_str()),
                ("X-Plex-Country", client.prefs.country.as_str()),
                ("X-Plex-Text-Format", "markdown"),
            ];
            if kind == "show" {
                detail_query.push(("includeChildren", "1"));
                detail_query.push(("episodeOrder", client.prefs.show_ordering.as_str()));
            } else if kind == "movie" {
                detail_query.push(("includeReviews", "1"));
            }
            let detail_cache_key = Some(format!(
                "meta:art_detail:{kind}:{key}:{}:{}",
                client.prefs.language, client.prefs.country
            ));
            match client
                .execute_metadata_json(
                    Method::GET,
                    &detail_url,
                    &detail_query,
                    None,
                    detail_cache_key,
                    METADATA_CACHE_TTL,
                    false,
                    bypass,
                    "Plex 获取详情候选艺术图",
                )
                .await
            {
                Ok(val) => {
                    let (p, b) = parse_images_response_with_base(
                        &val,
                        client.prefs.localized_artwork,
                        &client.prefs.language,
                        Some(&client.base_url),
                    );
                    for c in p {
                        merge_artwork_candidate(out_p, c);
                    }
                    for c in b {
                        merge_artwork_candidate(out_b, c);
                    }
                }
                Err(e) => {
                    err_msg = Some(match e {
                        MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
                    });
                }
            }

            // 2) 专用 /images 接口（对齐 PMS sub_96ec1c）
            let images_url =
                join_provider_url(&client.base_url, &format!("{meta_base}/{key}/images"));
            let mut images_query: Vec<(&str, &str)> = vec![
                ("X-Plex-Language", client.prefs.language.as_str()),
                ("X-Plex-Country", client.prefs.country.as_str()),
            ];
            if kind == "show" || kind == "season" {
                images_query.push(("episodeOrder", client.prefs.show_ordering.as_str()));
            }
            let images_cache_key = Some(format!(
                "meta:images:{key}:{}:{}",
                client.prefs.language, client.prefs.country
            ));
            match client
                .execute_metadata_json(
                    Method::GET,
                    &images_url,
                    &images_query,
                    None,
                    images_cache_key,
                    METADATA_CACHE_TTL,
                    false,
                    bypass,
                    "Plex 获取全量候选艺术图",
                )
                .await
            {
                Ok(val) => {
                    let (p, b) = parse_images_response_with_base(
                        &val,
                        client.prefs.localized_artwork,
                        &client.prefs.language,
                        Some(&client.base_url),
                    );
                    for c in p {
                        merge_artwork_candidate(out_p, c);
                    }
                    for c in b {
                        merge_artwork_candidate(out_b, c);
                    }
                }
                Err(e) => {
                    if err_msg.is_none() {
                        err_msg = Some(match e {
                            MetadataCallError::Abort(m) | MetadataCallError::Retryable(m) => m,
                        });
                    }
                }
            }

            err_msg
        };

        if let Some(e) = fetch_pair(self, bypass_cache, &mut posters, &mut backdrops).await {
            last_err = Some(e);
        }

        // 3) 若当前语言非英文且候选偏少，追加补拉 en-US/US 国际及无文字候选池（不抢占本地化首选顺序）
        let lang_short = self
            .prefs
            .language
            .split('-')
            .next()
            .unwrap_or(&self.prefs.language);
        if !lang_short.eq_ignore_ascii_case("en") && (posters.len() < 8 || backdrops.len() < 6) {
            let mut en_client = self.clone();
            en_client.prefs.language = "en-US".to_string();
            en_client.prefs.country = "US".to_string();
            let mut en_posters: Vec<PlexArtworkCandidate> = Vec::new();
            let mut en_backdrops: Vec<PlexArtworkCandidate> = Vec::new();
            let _ = fetch_pair(&en_client, bypass_cache, &mut en_posters, &mut en_backdrops).await;
            for c in en_posters {
                merge_artwork_candidate(&mut posters, c);
            }
            for c in en_backdrops {
                merge_artwork_candidate(&mut backdrops, c);
            }
        }

        if posters.is_empty() && backdrops.is_empty() {
            if let Some(err) = last_err {
                return Err(err);
            }
        }

        posters.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
        backdrops.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
        Ok((posters, backdrops))
    }

    /// 下载并缓存海报、背景图、ClearLogo 至 `images_dir`（绝不写入 `/tmp`）
    pub async fn cache_images(
        &self,
        images_dir: &Path,
        item_id: &str,
        poster_url: Option<&str>,
        backdrop_url: Option<&str>,
        logo_url: Option<&str>,
        out: &mut ImagePaths,
    ) {
        let p_fut = async {
            if out.primary.is_none() {
                if let Some(u) = poster_url {
                    return self
                        .download_image_to(images_dir, &format!("{item_id}_poster"), u)
                        .await;
                }
            }
            None
        };
        let b_fut = async {
            if out.backdrop.is_none() {
                if let Some(u) = backdrop_url {
                    return self
                        .download_image_to(images_dir, &format!("{item_id}_backdrop"), u)
                        .await;
                }
            }
            None
        };
        let l_fut = async {
            if out.logo.is_none() {
                if let Some(u) = logo_url {
                    return self
                        .download_image_to(images_dir, &format!("{item_id}_logo"), u)
                        .await;
                }
            }
            None
        };
        let (p_res, b_res, l_res) = tokio::join!(p_fut, b_fut, l_fut);
        if out.primary.is_none() && p_res.is_some() {
            out.primary = p_res;
        }
        if out.backdrop.is_none() && b_res.is_some() {
            out.backdrop = b_res;
        }
        if out.logo.is_none() && l_res.is_some() {
            out.logo = l_res;
        }
    }

    pub async fn cache_season_poster(
        &self,
        images_dir: &Path,
        season_id: &str,
        poster_url: &str,
        out: &mut ImagePaths,
        force_overwrite: bool,
    ) {
        if !force_overwrite && out.primary.is_some() {
            return;
        }
        if let Some(saved) = self
            .download_image_to(images_dir, &format!("{season_id}_poster"), poster_url)
            .await
        {
            out.primary = Some(saved);
        }
    }

    pub async fn cache_still_image(
        &self,
        images_dir: &Path,
        ep_id: &str,
        still_url: &str,
        out: &mut ImagePaths,
    ) {
        if out.primary.is_some() {
            return;
        }
        if let Some(saved) = self
            .download_image_to(images_dir, &format!("{ep_id}_still"), still_url)
            .await
        {
            out.primary = Some(saved);
        }
    }

    pub async fn cache_collection_poster(
        &self,
        images_dir: &Path,
        key: &str,
        poster_url: &str,
    ) -> Option<String> {
        self.download_image_to(images_dir, &format!("col_{key}"), poster_url)
            .await
    }

    pub async fn cache_people_avatars(&self, images_dir: &Path, people: &mut [PersonEntry]) {
        let targets: Vec<(usize, String, String)> = people
            .iter()
            .take(24)
            .enumerate()
            .filter_map(|(idx, p)| {
                let raw = p.thumb.as_deref()?.trim();
                if raw.starts_with("/Images/People/") || raw.is_empty() {
                    return None;
                }
                if !is_safe_image_url(raw, Some(&self.base_url)) {
                    return None;
                }
                Some((idx, raw.to_string(), person_avatar_key(raw)))
            })
            .collect();

        if targets.is_empty() {
            return;
        }
        let people_dir = images_dir.join("people");
        let _ = fs::create_dir_all(&people_dir);

        let results: Vec<(usize, Option<String>)> = stream::iter(targets)
            .map(|(idx, url, stem)| {
                let http = self.http.clone();
                let plex_headers = self.build_headers(false);
                let dir = images_dir.to_path_buf();
                let base_url = self.base_url.clone();
                let proxy_configured = self.proxy_configured;
                async move {
                    if let Some((_, api_url)) = find_cached_person_avatar(&dir, &stem) {
                        return (idx, Some(api_url));
                    }
                    let same_host =
                        crate::core::net_guard::url_matches_allowed_host(&url, &base_url);
                    if !same_host
                        && crate::core::net_guard::validate_outbound_url_checked(
                            &url,
                            false,
                            proxy_configured,
                        )
                        .await
                        .is_err()
                    {
                        return (idx, None);
                    }
                    let rt = plex_runtime();
                    if same_host && rt.is_in_cooldown(&base_url) {
                        return (idx, None);
                    }
                    let Ok(_permit) = rt.artwork_sem.acquire().await else {
                        return (idx, None);
                    };
                    if same_host && rt.is_in_cooldown(&base_url) {
                        return (idx, None);
                    }
                    // 非同源第三方图床绝不发送 X-Plex-Token / X-Plex-* 请求头
                    let req_headers = if same_host {
                        plex_headers
                    } else {
                        clean_image_headers()
                    };
                    let Ok(resp) = send_with_safe_redirects(
                        &http,
                        Method::GET,
                        &url,
                        req_headers,
                        None,
                        proxy_configured,
                    )
                    .await
                    else {
                        return (idx, None);
                    };
                    if !resp.status().is_success() {
                        let code = resp.status().as_u16();
                        if same_host && matches!(code, 429 | 423 | 503) {
                            let ra = resp
                                .headers()
                                .get(RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(parse_retry_after_header);
                            rt.record_http_failure(
                                &base_url,
                                code,
                                ra,
                                false,
                                &format!("Plex 头像下载返回 HTTP {code}"),
                            );
                        }
                        return (idx, None);
                    }
                    let Ok(bytes) = crate::core::net_guard::read_response_bytes_limited(resp, 8 * 1024 * 1024).await else {
                        return (idx, None);
                    };
                    if bytes.is_empty() {
                        return (idx, None);
                    }
                    let ext = detect_image_ext(&bytes);
                    let fname = format!("{stem}.{ext}");
                    let dest = dir.join("people").join(&fname);
                    if fs::write(&dest, &bytes).is_ok() {
                        (idx, Some(format!("/Images/People/{fname}")))
                    } else {
                        (idx, None)
                    }
                }
            })
            .buffer_unordered(PLEX_AVATAR_CONCURRENCY)
            .collect()
            .await;

        for (idx, cached_url) in results {
            if let Some(u) = cached_url {
                people[idx].thumb = Some(u);
            } else {
                // 清理失败的远端 URL，避免前端触发无效外链请求
                if people[idx]
                    .thumb
                    .as_deref()
                    .map(|t| !t.starts_with("/Images/People/"))
                    .unwrap_or(false)
                {
                    people[idx].thumb = None;
                }
            }
        }
    }

    async fn download_image_to(&self, images_dir: &Path, stem: &str, url: &str) -> Option<String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let same_host = crate::core::net_guard::url_matches_allowed_host(trimmed, &self.base_url);
        if !same_host
            && crate::core::net_guard::validate_outbound_url_checked(
                trimmed,
                false,
                self.proxy_configured,
            )
            .await
            .is_err()
        {
            return None;
        }
        let rt = plex_runtime();
        if same_host && rt.is_in_cooldown(&self.base_url) {
            return None;
        }
        let _permit = rt.artwork_sem.acquire().await.ok()?;
        if same_host && rt.is_in_cooldown(&self.base_url) {
            return None;
        }
        // 非同源第三方图床绝不发送 X-Plex-Token / X-Plex-* 请求头
        let req_headers = if same_host {
            self.build_headers(false)
        } else {
            clean_image_headers()
        };
        let resp = send_with_safe_redirects(
            &self.http,
            Method::GET,
            trimmed,
            req_headers,
            None,
            self.proxy_configured,
        )
        .await
        .ok()?;
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            if same_host && matches!(code, 429 | 423 | 503) {
                let ra = resp
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_retry_after_header);
                rt.record_http_failure(
                    &self.base_url,
                    code,
                    ra,
                    false,
                    &format!("Plex 图片下载返回 HTTP {code}"),
                );
            }
            return None;
        }
        let bytes = crate::core::net_guard::read_response_bytes_limited(resp, 16 * 1024 * 1024)
            .await
            .ok()?;
        if bytes.is_empty() {
            return None;
        }
        let ext = detect_image_ext(&bytes);
        let _ = fs::create_dir_all(images_dir);
        let dest = images_dir.join(format!("{stem}.{ext}"));
        fs::write(&dest, &bytes).ok()?;
        Some(dest.to_string_lossy().to_string())
    }
}

// ---------- 纯解析与请求体构造工具（可直接单测） ----------

fn join_provider_url(base: &str, path: &str) -> String {
    let b = base.trim_end_matches('/');
    let p = path.trim();
    if p.starts_with("http://") || p.starts_with("https://") {
        p.to_string()
    } else if p.starts_with('/') {
        format!("{b}{p}")
    } else {
        format!("{b}/{p}")
    }
}

fn val_as_string(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    } else if let Some(n) = v.as_i64() {
        Some(n.to_string())
    } else { v.as_u64().map(|n| n.to_string()) }
}

pub fn parse_media_provider_features(root: &Value) -> DiscoveredFeatures {
    let mut out = DiscoveredFeatures::default();
    let provider = root
        .get("MediaProvider")
        .or_else(|| {
            root.get("MediaContainer")
                .and_then(|mc| mc.get("MediaProvider"))
                .and_then(|mp| if mp.is_array() { mp.get(0) } else { Some(mp) })
        })
        .unwrap_or(root);

    if let Some(t) = provider.get("title").and_then(|v| v.as_str()) {
        if !t.trim().is_empty() {
            out.title = t.trim().to_string();
        }
    }
    if let Some(id) = provider.get("identifier").and_then(|v| v.as_str()) {
        if !id.trim().is_empty() {
            out.identifier = id.trim().to_string();
        }
    }
    if let Some(arr) = provider.get("Feature").and_then(|v| v.as_array()) {
        out.feature_count = arr.len();
        for f in arr {
            let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let key = f
                .get("key")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(k) = key {
                match ftype {
                    "match" => out.match_path = k.to_string(),
                    "metadata" => out.metadata_path = k.to_string(),
                    _ => {}
                }
            }
        }
    }
    out
}

pub fn build_movie_match_body(
    title: &str,
    year: Option<i32>,
    guid: Option<&str>,
    filename: Option<&str>,
    file_hash: Option<&str>,
    manual: bool,
    include_adult: bool,
) -> Value {
    let mut obj = json!({
        "type": 1,
        "title": title,
        "excludeElements": "Media",
    });
    let map = obj.as_object_mut().unwrap();
    if let Some(y) = year.filter(|&v| v > 0) {
        map.insert("year".to_string(), json!(y));
    }
    if let Some(g) = guid.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("guid".to_string(), json!(g));
    }
    if let Some(fn_str) = filename.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("filename".to_string(), json!(fn_str));
    }
    if let Some(h) = file_hash.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("hash".to_string(), json!(h));
    }
    if manual {
        map.insert("manual".to_string(), json!(1));
    }
    if include_adult {
        map.insert("includeAdult".to_string(), json!(1));
    }
    obj
}

pub fn build_tv_match_body(
    title: &str,
    year: Option<i32>,
    guid: Option<&str>,
    filename: Option<&str>,
    manual: bool,
    include_adult: bool,
    episode_order: &str,
) -> Value {
    let mut obj = json!({
        "type": 2,
        "title": title,
        "includeChildren": 1,
        "includeElements": "Directory,Children,Video",
        "includeFields": "guid,parentGuid,title,parentTitle,thumb,parentThumb,index,originallyAvailableAt,year,type",
    });
    let map = obj.as_object_mut().unwrap();
    if let Some(y) = year.filter(|&v| v > 0) {
        map.insert("year".to_string(), json!(y));
    }
    if let Some(g) = guid.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("guid".to_string(), json!(g));
    }
    if let Some(fn_str) = filename.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("filename".to_string(), json!(fn_str));
    }
    if !episode_order.trim().is_empty() {
        map.insert("episodeOrder".to_string(), json!(episode_order.trim()));
    }
    if manual {
        map.insert("manual".to_string(), json!(1));
    }
    if include_adult {
        map.insert("includeAdult".to_string(), json!(1));
    }
    obj
}

fn extract_metadata_array(val: &Value) -> Vec<Value> {
    if let Some(arr) = val
        .get("MediaContainer")
        .and_then(|mc| mc.get("Metadata"))
        .and_then(|m| m.as_array())
    {
        return arr.clone();
    }
    if let Some(arr) = val.get("Metadata").and_then(|m| m.as_array()) {
        return arr.clone();
    }
    if let Some(obj) = val
        .get("MediaContainer")
        .and_then(|mc| mc.get("Metadata"))
        .and_then(|m| m.as_object())
    {
        return vec![Value::Object(obj.clone())];
    }
    Vec::new()
}

fn parse_search_candidate(
    m: &Value,
    kind: &str,
    q_lower: &str,
    query_year: Option<i32>,
    rank: usize,
) -> Option<TmdbSearchCandidate> {
    let rating_key = m
        .get("ratingKey")
        .and_then(val_as_string)
        .or_else(|| {
            m.get("guid")
                .and_then(|v| v.as_str())
                .and_then(|g| g.rsplit('/').next().map(str::to_string))
        })?;
    if !is_safe_rating_key(&rating_key) {
        return None;
    }
    let title = m
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let original_title = m
        .get("originalTitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != title)
        .map(str::to_string);
    let year = m
        .get("year")
        .and_then(|v| v.as_i64())
        .map(|y| y as i32)
        .or_else(|| {
            m.get("originallyAvailableAt")
                .and_then(|v| v.as_str())
                .and_then(|d| d.get(..4))
                .and_then(|y| y.parse::<i32>().ok())
        });
    let overview = m
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let poster_url = m
        .get("thumb")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut score = if q_lower.is_empty() {
        90 - (rank as i32 * 5)
    } else {
        let mut dist = levenshtein_distance(&title.to_lowercase(), q_lower);
        if let Some(ref ot) = original_title {
            dist = dist.min(levenshtein_distance(&ot.to_lowercase(), q_lower));
        }
        90 - dist as i32 - (rank as i32 * 4)
    };
    if let (Some(qy), Some(ry)) = (query_year, year) {
        let diff = (qy - ry).abs();
        if diff <= 1 {
            score += 10;
        } else {
            score -= diff * 5;
        }
    }
    if score < 1 {
        score = 1;
    }

    Some(TmdbSearchCandidate {
        tmdb_id: format!("plex:{kind}:{rating_key}"),
        media_type: if kind == "show" { "tv" } else { "movie" }.to_string(),
        title,
        original_title,
        year,
        overview,
        poster_url,
        score,
        source: Some("plex".to_string()),
    })
}

/// 依据 `ratingsSource` 偏好从 `Rating[]` 中挑选评分，缺失时回退 `audienceRating` / `rating`
pub fn select_rating(meta: &Value, ratings_source: &str) -> Option<f64> {
    let want = crate::core::dict::normalize_ratings_source(ratings_source);
    if let Some(arr) = meta.get("Rating").and_then(|v| v.as_array()) {
        let target_needle = match want.as_str() {
            "imdb" => Some("imdb://"),
            "tmdb" => Some("themoviedb://"),
            "rottentomatoes" => Some("rottentomatoes://"),
            _ => None,
        };
        if let Some(needle) = target_needle {
            // 优先匹配 audience，否则接受任意同源评分
            let mut fallback_val: Option<f64> = None;
            for r in arr {
                let img = r
                    .get("image")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !img.contains(needle) {
                    continue;
                }
                let Some(val) = r.get("value").and_then(|v| v.as_f64()) else {
                    continue;
                };
                if r.get("type").and_then(|v| v.as_str()) == Some("audience") {
                    return Some(val);
                }
                if fallback_val.is_none() {
                    fallback_val = Some(val);
                }
            }
            if fallback_val.is_some() {
                return fallback_val;
            }
        }
    }
    meta.get("audienceRating")
        .and_then(|v| v.as_f64())
        .or_else(|| meta.get("rating").and_then(|v| v.as_f64()))
}

fn parse_external_guids(meta: &Value) -> (Option<String>, Option<String>) {
    let mut imdb_id: Option<String> = None;
    let mut tmdb_id: Option<String> = None;
    if let Some(arr) = meta.get("Guid").and_then(|v| v.as_array()) {
        for g in arr {
            let Some(id_str) = g.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(rest) = id_str.strip_prefix("imdb://") {
                if imdb_id.is_none() && rest.starts_with("tt") {
                    imdb_id = Some(rest.trim().to_string());
                }
            } else if let Some(rest) = id_str.strip_prefix("tmdb://") {
                let digits = rest.trim();
                if tmdb_id.is_none()
                    && !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit())
                {
                    tmdb_id = Some(digits.to_string());
                }
            }
        }
    }
    (imdb_id, tmdb_id)
}

fn collect_tags(meta: &Value, field: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = meta.get(field).and_then(|v| v.as_array()) {
        for entry in arr {
            if let Some(t) = entry
                .get("tag")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !out.iter().any(|x| x == t) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn collect_people(meta: &Value, field: &str, person_type: &str, max_items: usize) -> Vec<PersonEntry> {
    let mut out = Vec::new();
    if let Some(arr) = meta.get(field).and_then(|v| v.as_array()) {
        for entry in arr.iter().take(max_items) {
            let Some(name) = entry
                .get("tag")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let role = entry
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let thumb = entry
                .get("thumb")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            out.push(PersonEntry {
                name: name.to_string(),
                role,
                person_type: person_type.to_string(),
                thumb,
            });
        }
    }
    out
}

/// 将季专属海报排在最前，将与剧集 `parentThumb` 相同或被多个季共享的 `thumb` 降权至末尾
fn rank_season_poster_candidates(
    raw: &[String],
    parent_thumb: Option<&str>,
    thumb_counts: &HashMap<String, usize>,
) -> Vec<String> {
    let mut preferred: Vec<String> = Vec::new();
    let mut shared: Vec<String> = Vec::new();
    for u in raw {
        let trimmed = u.trim();
        if trimmed.is_empty() {
            continue;
        }
        if preferred.iter().any(|x| x == trimmed) || shared.iter().any(|x| x == trimmed) {
            continue;
        }
        let is_shared = parent_thumb == Some(trimmed)
            || thumb_counts.get(trimmed).copied().unwrap_or(0) >= 2;
        if is_shared {
            shared.push(trimmed.to_string());
        } else {
            preferred.push(trimmed.to_string());
        }
    }
    preferred.extend(shared);
    preferred
}

fn resolve_artwork_url(raw: &str, base_url: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with('/') {
        return base_url.map(|b| join_provider_url(b, trimmed));
    }
    if base_url.is_none() {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn parse_dim_u32(val: Option<&Value>) -> Option<u32> {
    match val? {
        Value::Number(n) => n.as_u64().and_then(|v| (v > 0).then(|| u32::try_from(v).ok()).flatten()),
        Value::String(s) => s
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 0),
        _ => None,
    }
}

fn merge_artwork_candidate(list: &mut Vec<PlexArtworkCandidate>, cand: PlexArtworkCandidate) {
    if let Some(existing) = list.iter_mut().find(|x| x.url == cand.url) {
        if existing.preview_url.is_none() {
            existing.preview_url = cand.preview_url;
        }
        if existing.language.is_none() {
            existing.language = cand.language;
        }
        if existing.source.is_none() {
            existing.source = cand.source;
        }
        if existing.width.is_none() {
            existing.width = cand.width;
        }
        if existing.height.is_none() {
            existing.height = cand.height;
        }
    } else {
        list.push(cand);
    }
}

fn artwork_lang_priority(raw_lang: Option<&str>, localized_artwork: bool, lang_short: &str, is_bg: bool) -> i32 {
    let ilang = raw_lang.unwrap_or("").to_ascii_lowercase();
    if is_bg {
        if ilang.is_empty() {
            0
        } else if localized_artwork && ilang.starts_with(lang_short) {
            1
        } else if ilang.starts_with("en") {
            2
        } else {
            3
        }
    } else if (localized_artwork && !ilang.is_empty() && ilang.starts_with(lang_short))
        || (!localized_artwork && ilang.is_empty())
    {
        0
    } else if ilang.is_empty() {
        1
    } else if ilang.starts_with("en") {
        2
    } else {
        3
    }
}

fn parse_image_object(
    obj: &Value,
    default_kind: Option<&str>,
    base_url: Option<&str>,
) -> Option<(bool, PlexArtworkCandidate)> {
    let itype = obj
        .get("type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_bg = match itype.as_str() {
        "coverposter" | "poster" | "thumb" | "coverart" => false,
        "background" | "art" | "fanart" => true,
        "" => match default_kind {
            Some("poster") => false,
            Some("background") => true,
            _ => return None,
        },
        _ => return None,
    };

    let primary_raw = match default_kind {
        Some(_) => obj
            .get("key")
            .or_else(|| obj.get("url"))
            .or_else(|| obj.get("thumb"))
            .and_then(|v| v.as_str()),
        None => obj
            .get("url")
            .or_else(|| obj.get("key"))
            .and_then(|v| v.as_str()),
    }?;
    let url = resolve_artwork_url(primary_raw, base_url)?;
    let preview_url = obj
        .get("previewKey")
        .or_else(|| obj.get("preview_key"))
        .or_else(|| {
            if default_kind.is_some() && obj.get("key").is_some() {
                obj.get("thumb")
            } else {
                None
            }
        })
        .and_then(|v| v.as_str())
        .and_then(|r| resolve_artwork_url(r, base_url))
        .filter(|p| p != &url);

    let language = obj
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let source = obj
        .get("source")
        .or_else(|| obj.get("provider"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let width = parse_dim_u32(obj.get("width"));
    let height = parse_dim_u32(obj.get("height"));

    Some((
        is_bg,
        PlexArtworkCandidate {
            url,
            preview_url,
            language,
            source,
            width,
            height,
        },
    ))
}

struct ArtworkBuckets {
    primary_posters: Vec<(i32, PlexArtworkCandidate)>,
    primary_backdrops: Vec<(i32, PlexArtworkCandidate)>,
    extra_posters: Vec<(i32, PlexArtworkCandidate)>,
    extra_backdrops: Vec<(i32, PlexArtworkCandidate)>,
}

impl ArtworkBuckets {
    fn new() -> Self {
        Self {
            primary_posters: Vec::new(),
            primary_backdrops: Vec::new(),
            extra_posters: Vec::new(),
            extra_backdrops: Vec::new(),
        }
    }

    fn into_merged(mut self) -> (Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>) {
        self.primary_posters.sort_by_key(|(p, _)| *p);
        self.primary_backdrops.sort_by_key(|(p, _)| *p);
        self.extra_posters.sort_by_key(|(p, _)| *p);
        self.extra_backdrops.sort_by_key(|(p, _)| *p);

        let mut out_p: Vec<PlexArtworkCandidate> = Vec::new();
        let mut out_b: Vec<PlexArtworkCandidate> = Vec::new();
        for (_, c) in self.primary_posters.into_iter().chain(self.extra_posters) {
            merge_artwork_candidate(&mut out_p, c);
        }
        for (_, c) in self
            .primary_backdrops
            .into_iter()
            .chain(self.extra_backdrops)
        {
            merge_artwork_candidate(&mut out_b, c);
        }
        (out_p, out_b)
    }
}

fn collect_artwork_from_obj(
    obj: &Value,
    localized_artwork: bool,
    lang_short: &str,
    base_url: Option<&str>,
    buckets: &mut ArtworkBuckets,
) {
    if let Some(arr) = obj.get("Image").and_then(|v| v.as_array()) {
        for img in arr {
            if let Some((is_bg, cand)) = parse_image_object(img, None, base_url) {
                let prio = artwork_lang_priority(
                    cand.language.as_deref(),
                    localized_artwork,
                    lang_short,
                    is_bg,
                );
                if is_bg {
                    buckets.primary_backdrops.push((prio, cand));
                } else {
                    buckets.primary_posters.push((prio, cand));
                }
            }
        }
    }

    if let Some(arr) = obj.get("Thumb").and_then(|v| v.as_array()) {
        for img in arr {
            if let Some((is_bg, cand)) = parse_image_object(img, Some("poster"), base_url) {
                let prio = artwork_lang_priority(
                    cand.language.as_deref(),
                    localized_artwork,
                    lang_short,
                    is_bg,
                );
                if is_bg {
                    buckets.extra_backdrops.push((prio, cand));
                } else {
                    buckets.extra_posters.push((prio, cand));
                }
            }
        }
    }

    if let Some(arr) = obj.get("Art").and_then(|v| v.as_array()) {
        for img in arr {
            if let Some((is_bg, cand)) = parse_image_object(img, Some("background"), base_url) {
                let prio = artwork_lang_priority(
                    cand.language.as_deref(),
                    localized_artwork,
                    lang_short,
                    is_bg,
                );
                if is_bg {
                    buckets.extra_backdrops.push((prio, cand));
                } else {
                    buckets.extra_posters.push((prio, cand));
                }
            }
        }
    }

    if let Some(arr) = obj.get("OriginalImage").and_then(|v| v.as_array()) {
        for img in arr {
            if let Some((is_bg, cand)) = parse_image_object(img, None, base_url) {
                let prio = artwork_lang_priority(
                    cand.language.as_deref(),
                    localized_artwork,
                    lang_short,
                    is_bg,
                );
                if is_bg {
                    buckets.extra_backdrops.push((prio, cand));
                } else {
                    buckets.extra_posters.push((prio, cand));
                }
            }
        }
    }

    if let Some(arr) = obj.get("Photo").and_then(|v| v.as_array()) {
        for img in arr {
            if let Some((is_bg, cand)) = parse_image_object(img, Some("poster"), base_url) {
                let prio = artwork_lang_priority(
                    cand.language.as_deref(),
                    localized_artwork,
                    lang_short,
                    is_bg,
                );
                if is_bg {
                    buckets.extra_backdrops.push((prio, cand));
                } else {
                    buckets.extra_posters.push((prio, cand));
                }
            }
        }
    }
}

/// 从单个 Plex Metadata 节点提取海报与背景图候选（兼容 `Image[]`、`Thumb[]`、`Art[]`、`OriginalImage[]`、`Photo[]` 与标量 `thumb`/`art`）。
pub fn parse_artwork_from_metadata_node(
    meta: &Value,
    localized_artwork: bool,
    lang: &str,
    base_url: Option<&str>,
) -> (Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>) {
    let lang_short = lang.split('-').next().unwrap_or(lang).to_ascii_lowercase();
    let mut buckets = ArtworkBuckets::new();

    collect_artwork_from_obj(meta, localized_artwork, &lang_short, base_url, &mut buckets);

    if let Some((is_bg, cand)) = parse_image_object(meta, None, base_url) {
        let prio =
            artwork_lang_priority(cand.language.as_deref(), localized_artwork, &lang_short, is_bg);
        if is_bg {
            buckets.primary_backdrops.push((prio, cand));
        } else {
            buckets.primary_posters.push((prio, cand));
        }
    }

    let (mut out_p, mut out_b) = buckets.into_merged();

    if let Some(thumb) = meta
        .get("thumb")
        .and_then(|v| v.as_str())
        .and_then(|r| resolve_artwork_url(r, base_url))
    {
        if !out_p.iter().any(|x| x.url == thumb) {
            out_p.push(PlexArtworkCandidate {
                url: thumb,
                preview_url: None,
                language: None,
                source: None,
                width: None,
                height: None,
            });
        }
    }
    if let Some(art) = meta
        .get("art")
        .and_then(|v| v.as_str())
        .and_then(|r| resolve_artwork_url(r, base_url))
    {
        if !out_b.iter().any(|x| x.url == art) {
            out_b.push(PlexArtworkCandidate {
                url: art,
                preview_url: None,
                language: None,
                source: None,
                width: None,
                height: None,
            });
        }
    }

    out_p.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
    out_b.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
    (out_p, out_b)
}

/// 解析 Plex 提供端 `/library/metadata/{key}/images` 及详情响应（支持可选 `base_url` 拼接相对路径）。
pub fn parse_images_response_with_base(
    val: &Value,
    localized_artwork: bool,
    lang: &str,
    base_url: Option<&str>,
) -> (Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>) {
    let lang_short = lang.split('-').next().unwrap_or(lang).to_ascii_lowercase();
    let mut buckets = ArtworkBuckets::new();

    if let Some(mc) = val.get("MediaContainer") {
        collect_artwork_from_obj(mc, localized_artwork, &lang_short, base_url, &mut buckets);
        if let Some(meta_arr) = mc.get("Metadata").and_then(|v| v.as_array()) {
            for meta in meta_arr {
                let (mp, mb) =
                    parse_artwork_from_metadata_node(meta, localized_artwork, lang, base_url);
                for c in mp {
                    let prio = artwork_lang_priority(
                        c.language.as_deref(),
                        localized_artwork,
                        &lang_short,
                        false,
                    );
                    buckets.primary_posters.push((prio, c));
                }
                for c in mb {
                    let prio = artwork_lang_priority(
                        c.language.as_deref(),
                        localized_artwork,
                        &lang_short,
                        true,
                    );
                    buckets.primary_backdrops.push((prio, c));
                }
            }
        }
    } else {
        collect_artwork_from_obj(val, localized_artwork, &lang_short, base_url, &mut buckets);
    }

    let (mut out_p, mut out_b) = buckets.into_merged();
    out_p.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
    out_b.truncate(MAX_PICKER_ARTWORK_CANDIDATES);
    (out_p, out_b)
}

/// 解析 Plex 提供端 `/library/metadata/{key}/images` 响应，兼容 `MediaContainer.Image[]`、`OriginalImage[]`、`Thumb[]`、`Art[]`、`Photo[]` 与 `MediaContainer.Metadata[].*`
pub fn parse_images_response(
    val: &Value,
    localized_artwork: bool,
    lang: &str,
) -> (Vec<PlexArtworkCandidate>, Vec<PlexArtworkCandidate>) {
    parse_images_response_with_base(val, localized_artwork, lang, None)
}

type ExtractedArtwork = (Option<String>, Option<String>, Option<String>, Vec<String>, Vec<String>);

fn extract_artwork(meta: &Value, localized_artwork: bool, lang: &str) -> ExtractedArtwork {
    let lang_short = lang.split('-').next().unwrap_or(lang).to_ascii_lowercase();
    let mut posters: Vec<(i32, String)> = Vec::new();
    let mut backdrops: Vec<String> = Vec::new();
    let mut logo: Option<String> = None;

    if let Some(arr) = meta.get("Image").and_then(|v| v.as_array()) {
        for img in arr {
            let itype = img.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let Some(url) = img
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            match itype {
                "coverPoster" => {
                    let ilang = img
                        .get("language")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let priority = if (localized_artwork
                        && !ilang.is_empty()
                        && ilang.starts_with(&lang_short))
                        || (!localized_artwork && ilang.is_empty())
                    {
                        0
                    } else if ilang.is_empty() {
                        1
                    } else {
                        2
                    };
                    posters.push((priority, url.to_string()));
                }
                "background" => {
                    if !backdrops.iter().any(|x| x == url) {
                        backdrops.push(url.to_string());
                    }
                }
                "clearLogo" if logo.is_none() => {
                    logo = Some(url.to_string());
                }
                _ => {}
            }
        }
    }

    posters.sort_by_key(|(prio, _)| *prio);
    let mut poster_urls: Vec<String> = Vec::new();
    for (_, u) in posters {
        if !poster_urls.iter().any(|x| x == &u) {
            poster_urls.push(u);
        }
    }
    if let Some(thumb) = meta
        .get("thumb")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !poster_urls.iter().any(|x| x == thumb) {
            poster_urls.insert(0, thumb.to_string());
        }
    }
    if let Some(art) = meta
        .get("art")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !backdrops.iter().any(|x| x == art) {
            backdrops.insert(0, art.to_string());
        }
    }

    let (node_posters, node_backdrops) =
        parse_artwork_from_metadata_node(meta, localized_artwork, lang, None);
    for c in node_posters {
        if !poster_urls.iter().any(|x| x == &c.url) {
            poster_urls.push(c.url);
        }
    }
    for c in node_backdrops {
        if !backdrops.iter().any(|x| x == &c.url) {
            backdrops.push(c.url);
        }
    }

    poster_urls.truncate(MAX_ARTWORK_CANDIDATES);
    backdrops.truncate(MAX_ARTWORK_CANDIDATES);
    let best_poster = poster_urls.first().cloned();
    let best_backdrop = backdrops.first().cloned();
    (best_poster, best_backdrop, logo, poster_urls, backdrops)
}

pub fn parse_full_metadata(
    meta: &Value,
    kind: &str,
    rating_key: &str,
    prefs: &EffectivePlexPrefs,
) -> TmdbMetadata {
    let raw_guid = meta
        .get("guid")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("plex://{kind}/{rating_key}"));

    let (imdb_id, ext_tmdb_id) = parse_external_guids(meta);
    let tmdb_id = ext_tmdb_id.unwrap_or_else(|| format!("plex:{kind}:{rating_key}"));

    let base_title = meta
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or(rating_key)
        .to_string();
    let raw_orig = meta
        .get("originalTitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (title, original_title) = if prefs.use_original_title {
        if let Some(ref orig) = raw_orig {
            (orig.clone(), Some(base_title))
        } else {
            (base_title, None)
        }
    } else {
        (base_title, raw_orig)
    };

    let premiere_date = meta
        .get("originallyAvailableAt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let year = meta
        .get("year")
        .and_then(|v| v.as_i64())
        .map(|y| y as i32)
        .or_else(|| {
            premiere_date
                .as_deref()
                .and_then(|d| d.get(..4))
                .and_then(|y| y.parse::<i32>().ok())
        });
    let runtime_minutes = meta
        .get("duration")
        .and_then(|v| v.as_i64())
        .filter(|d| *d > 0)
        .map(|ms| ms / 60_000);
    let rating = select_rating(meta, &prefs.ratings_source);
    let tagline = meta
        .get("tagline")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let content_rating = meta
        .get("contentRating")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let overview = meta
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let genres = collect_tags(meta, "Genre");
    let mut studios = collect_tags(meta, "Studio");
    if studios.is_empty() {
        if let Some(s) = meta
            .get("studio")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|x| !x.is_empty())
        {
            studios.push(s.to_string());
        }
    }

    let mut people = collect_people(meta, "Director", "Director", 5);
    people.extend(collect_people(meta, "Writer", "Writer", 5));
    people.extend(collect_people(meta, "Producer", "Producer", 4));
    people.extend(collect_people(meta, "Role", "Actor", 25));

    let (collection_id, collection_name, collection_poster_path) = meta
        .get("Collection")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .map(|c| {
            let name = c
                .get("tag")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let id = c
                .get("id")
                .and_then(val_as_string)
                .or_else(|| c.get("guid").and_then(val_as_string));
            let thumb = c
                .get("thumb")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (id, name, thumb)
        })
        .unwrap_or((None, None, None));

    let (poster_path, backdrop_path, logo_path, artwork_posters, artwork_backdrops) =
        extract_artwork(meta, prefs.localized_artwork, &prefs.language);

    TmdbMetadata {
        tmdb_id,
        imdb_id,
        plex_guid: Some(raw_guid),
        title,
        original_title,
        tagline,
        content_rating,
        overview,
        premiere_date,
        year,
        rating,
        runtime_minutes,
        genres,
        studios,
        people,
        poster_path,
        backdrop_path,
        logo_path,
        artwork_posters,
        artwork_backdrops,
        collection_id,
        collection_name,
        collection_poster_path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plex_ids_and_rejects_invalid() {
        assert_eq!(
            parse_plex_id("plex:movie:5d776b3254f42c001f8c2a1b"),
            Some(("movie", "5d776b3254f42c001f8c2a1b".to_string()))
        );
        assert_eq!(
            parse_plex_id("plex://show/5d9c086c"),
            Some(("show", "5d9c086c".to_string()))
        );
        assert!(!is_plex_id("27205"));
        assert!(!is_plex_id("imdb:tt10627720"));
        assert!(!is_plex_id("plex:movie:../../etc"));
    }

    #[test]
    fn parses_media_provider_features() {
        let doc = json!({
            "MediaProvider": {
                "title": "Plex Metadata",
                "identifier": "tv.plex.provider.metadata",
                "Feature": [
                    { "type": "match", "key": "/custom/matches" },
                    { "type": "metadata", "key": "/custom/metadata" },
                    { "type": "search", "key": "/custom/search" }
                ]
            }
        });
        let f = parse_media_provider_features(&doc);
        assert_eq!(f.title, "Plex Metadata");
        assert_eq!(f.identifier, "tv.plex.provider.metadata");
        assert_eq!(f.match_path, "/custom/matches");
        assert_eq!(f.metadata_path, "/custom/metadata");
        assert_eq!(f.feature_count, 3);
    }

    #[test]
    fn builds_match_bodies_matching_pms_protocol() {
        let mv = build_movie_match_body(
            "哪吒",
            Some(2019),
            Some("imdb://tt10627720"),
            Some("nezha.mkv"),
            Some("0123456789abcdef"),
            true,
            false,
        );
        assert_eq!(mv["type"], 1);
        assert_eq!(mv["title"], "哪吒");
        assert_eq!(mv["excludeElements"], "Media");
        assert_eq!(mv["year"], 2019);
        assert_eq!(mv["guid"], "imdb://tt10627720");
        assert_eq!(mv["filename"], "nezha.mkv");
        assert_eq!(mv["hash"], "0123456789abcdef");
        assert_eq!(mv["manual"], 1);
        assert!(mv.get("includeAdult").is_none());

        let tv = build_tv_match_body("绝命毒师", Some(2008), None, None, false, true, "tvdbDvd");
        assert_eq!(tv["type"], 2);
        assert_eq!(tv["episodeOrder"], "tvdbDvd");
        assert_eq!(tv["includeChildren"], 1);
        assert_eq!(tv["includeAdult"], 1);
        assert_eq!(tv["includeElements"], "Directory,Children,Video");
    }

    #[test]
    fn parses_full_metadata_with_ratings_source_and_original_title() {
        let meta = json!({
            "ratingKey": "5d776b32",
            "guid": "plex://movie/5d776b32",
            "title": "沙丘",
            "originalTitle": "Dune",
            "year": 2021,
            "duration": 9300000,
            "tagline": "恐惧是思维杀手",
            "contentRating": "PG-13",
            "summary": "保罗·厄崔迪的命运之旅",
            "originallyAvailableAt": "2021-10-22",
            "audienceRating": 7.8,
            "Guid": [
                { "id": "imdb://tt1160419" },
                { "id": "tmdb://438631" }
            ],
            "Rating": [
                { "image": "rottentomatoes://image.rating.ripe", "type": "critic", "value": 8.3 },
                { "image": "imdb://image.rating", "type": "audience", "value": 8.0 },
                { "image": "themoviedb://image.rating", "type": "audience", "value": 7.8 }
            ],
            "Genre": [{ "tag": "科幻" }, { "tag": "冒险" }],
            "Studio": [{ "tag": "Legendary Pictures" }],
            "Director": [{ "tag": "Denis Villeneuve" }],
            "Role": [{ "tag": "Timothée Chalamet", "role": "Paul Atreides", "thumb": "https://img.example.com/p1.jpg" }],
            "Collection": [{ "id": 726871, "tag": "沙丘系列" }],
            "Image": [
                { "type": "coverPoster", "language": "en", "url": "https://img.example.com/en.jpg" },
                { "type": "coverPoster", "language": "zh", "url": "https://img.example.com/zh.jpg" },
                { "type": "background", "url": "https://img.example.com/bg.jpg" },
                { "type": "clearLogo", "url": "https://img.example.com/logo.png" }
            ]
        });

        let prefs = EffectivePlexPrefs {
            language: "zh-CN".into(),
            country: "CN".into(),
            ratings_source: "imdb".into(),
            show_ordering: "tmdbAiring".into(),
            use_original_title: true,
            localized_artwork: true,
            use_season_titles: true,
            include_adult: false,
        };
        let parsed = parse_full_metadata(&meta, "movie", "5d776b32", &prefs);
        assert_eq!(parsed.plex_guid.as_deref(), Some("plex://movie/5d776b32"));
        assert_eq!(parsed.tmdb_id, "438631");
        assert_eq!(parsed.imdb_id.as_deref(), Some("tt1160419"));
        assert_eq!(parsed.title, "Dune");
        assert_eq!(parsed.original_title.as_deref(), Some("沙丘"));
        assert_eq!(parsed.rating, Some(8.0));
        assert_eq!(parsed.runtime_minutes, Some(155));
        assert_eq!(parsed.tagline.as_deref(), Some("恐惧是思维杀手"));
        assert_eq!(parsed.content_rating.as_deref(), Some("PG-13"));
        assert_eq!(parsed.poster_path.as_deref(), Some("https://img.example.com/zh.jpg"));
        assert_eq!(parsed.backdrop_path.as_deref(), Some("https://img.example.com/bg.jpg"));
        assert_eq!(parsed.logo_path.as_deref(), Some("https://img.example.com/logo.png"));
        assert_eq!(parsed.collection_name.as_deref(), Some("沙丘系列"));
        assert_eq!(parsed.genres, vec!["科幻", "冒险"]);
    }

    #[test]
    fn enforces_ssrf_guard_for_image_urls() {
        assert!(is_safe_image_url(
            "https://metadata-static.plex.tv/a.jpg",
            Some("https://metadata.provider.plex.tv")
        ));
        assert!(is_safe_image_url(
            "http://127.0.0.1:9999/img/a.jpg",
            Some("http://127.0.0.1:9999")
        ));
        assert!(!is_safe_image_url(
            "http://127.0.0.1:9999/img/a.jpg",
            Some("https://metadata.provider.plex.tv")
        ));
        assert!(!is_safe_image_url(
            "http://169.254.169.254/latest/meta-data",
            Some("https://metadata.provider.plex.tv")
        ));
        assert!(!is_safe_image_url(
            "http://100.64.0.1/a.jpg",
            Some("https://metadata.provider.plex.tv")
        ));
        assert!(!is_safe_image_url(
            "http://[::ffff:127.0.0.1]/a.jpg",
            Some("https://metadata.provider.plex.tv")
        ));
        assert!(!is_safe_image_url("file:///etc/passwd", None));
    }

    #[test]
    fn requires_token_for_official_host_only() {
        let mut s = AppSettings {
            plex_metadata_enabled: true,
            plex_metadata_url: DEFAULT_PLEX_METADATA_URL.to_string(),
            plex_metadata_token: String::new(),
            ..Default::default()
        };
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_none());

        s.plex_metadata_token = "user-own-token".to_string();
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_some());

        s.plex_metadata_url = "http://127.0.0.1:18080".to_string();
        s.plex_metadata_token = String::new();
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_some());
    }

    #[test]
    fn computes_plex_concurrency_and_backoff_formulas() {
        assert_eq!(compute_metadata_concurrency_for_cores(1), 1);
        assert_eq!(compute_metadata_concurrency_for_cores(2), 1);
        assert_eq!(compute_metadata_concurrency_for_cores(3), 3);
        assert_eq!(compute_metadata_concurrency_for_cores(16), 3);

        assert_eq!(compute_plex_backoff_secs(0), 30);
        assert_eq!(compute_plex_backoff_secs(1), 30);
        assert_eq!(compute_plex_backoff_secs(2), 60);
        assert_eq!(compute_plex_backoff_secs(120), 3600);
        assert_eq!(compute_plex_backoff_secs(500), 3600);
    }

    #[test]
    fn parses_retry_after_seconds_and_clamps() {
        assert_eq!(parse_retry_after_header("0"), Some(Duration::from_secs(1)));
        assert_eq!(parse_retry_after_header("45"), Some(Duration::from_secs(45)));
        assert_eq!(parse_retry_after_header(" 99999 "), Some(Duration::from_secs(3600)));
        assert_eq!(parse_retry_after_header("invalid"), None);
        assert_eq!(parse_retry_after_header(""), None);
    }

    #[test]
    fn parses_plex_images_endpoint_candidates_with_language_priority() {
        let direct = json!({
            "MediaContainer": {
                "Image": [
                    { "type": "coverPoster", "url": "https://img.example.com/en.jpg", "language": "en" },
                    { "type": "coverPoster", "url": "https://img.example.com/nolang.jpg" },
                    { "type": "coverPoster", "url": "https://img.example.com/zh.jpg", "language": "zh-CN" },
                    { "type": "coverPoster", "url": "https://img.example.com/zh.jpg", "language": "zh-CN" },
                    { "type": "background", "url": "https://img.example.com/bg-en.jpg", "language": "en" },
                    { "type": "background", "url": "https://img.example.com/bg-clean.jpg" }
                ]
            }
        });
        let (p, b) = parse_images_response(&direct, true, "zh-CN");
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].url, "https://img.example.com/zh.jpg");
        assert_eq!(p[0].language.as_deref(), Some("zh-CN"));
        assert_eq!(p[1].url, "https://img.example.com/nolang.jpg");
        assert_eq!(p[2].url, "https://img.example.com/en.jpg");
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].url, "https://img.example.com/bg-clean.jpg");

        let nested = json!({
            "MediaContainer": {
                "Metadata": [{
                    "Image": [
                        { "type": "coverPoster", "url": "https://img.example.com/m1.jpg", "language": "zh" }
                    ]
                }]
            }
        });
        let (p2, b2) = parse_images_response(&nested, true, "zh-CN");
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].url, "https://img.example.com/m1.jpg");
        assert!(b2.is_empty());
    }

    #[test]
    fn parses_thumb_art_and_original_image_and_merges_metadata() {
        let doc = json!({
            "MediaContainer": {
                "Metadata": [{
                    "Image": [
                        { "type": "coverPoster", "url": "https://img.example.com/eva-1.jpg", "language": "zh" },
                        { "type": "background", "url": "https://img.example.com/bg-1.jpg" }
                    ],
                    "OriginalImage": [
                        { "type": "coverPoster", "url": "https://img.example.com/eva-orig.jpg", "language": "ja" },
                        { "type": "background", "url": "https://img.example.com/bg-orig.jpg", "language": "ja" }
                    ],
                    "Thumb": [
                        {
                            "key": "https://img.example.com/eva-1.jpg",
                            "previewKey": "https://img.example.com/eva-1-sm.jpg",
                            "source": "tmdb",
                            "width": 2000,
                            "height": 3000
                        },
                        {
                            "key": "/library/metadata/eva/thumb/2",
                            "previewKey": "/library/metadata/eva/thumb/2?w=342",
                            "source": "tvdb",
                            "width": 680,
                            "height": 1000
                        },
                        {
                            "key": "https://img.example.com/logo.png",
                            "type": "clearLogo",
                            "source": "fanart"
                        }
                    ],
                    "Art": [
                        {
                            "key": "https://img.example.com/bg-2.jpg",
                            "previewKey": "https://img.example.com/bg-2-sm.jpg",
                            "source": "fanart",
                            "width": 1920,
                            "height": 1080
                        }
                    ]
                }]
            }
        });
        let (p, b) =
            parse_images_response_with_base(&doc, true, "zh-CN", Some("https://plex.test"));
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].url, "https://img.example.com/eva-1.jpg");
        assert_eq!(
            p[0].preview_url.as_deref(),
            Some("https://img.example.com/eva-1-sm.jpg")
        );
        assert_eq!(p[0].source.as_deref(), Some("tmdb"));
        assert_eq!(p[0].width, Some(2000));
        assert_eq!(p[0].height, Some(3000));
        assert_eq!(p[0].language.as_deref(), Some("zh"));
        assert_eq!(p[1].url, "https://plex.test/library/metadata/eva/thumb/2");
        assert_eq!(
            p[1].preview_url.as_deref(),
            Some("https://plex.test/library/metadata/eva/thumb/2?w=342")
        );
        assert_eq!(p[1].source.as_deref(), Some("tvdb"));
        assert_eq!(p[2].url, "https://img.example.com/eva-orig.jpg");
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].url, "https://img.example.com/bg-1.jpg");
        assert!(b.iter().any(|x| x.url == "https://img.example.com/bg-2.jpg"
            && x.source.as_deref() == Some("fanart")
            && x.width == Some(1920)));
        assert!(b.iter().any(|x| x.url == "https://img.example.com/bg-orig.jpg"));
    }

    #[test]
    fn parses_season_plex_id_and_ranks_unique_season_posters() {
        assert_eq!(
            parse_plex_id("plex://season/s123"),
            Some(("season", "s123".to_string()))
        );
        assert_eq!(
            parse_plex_id("plex:season:s456"),
            Some(("season", "s456".to_string()))
        );

        let mut counts = HashMap::new();
        counts.insert("https://img.example.com/shared.jpg".to_string(), 3);
        let raw = vec![
            "https://img.example.com/shared.jpg".to_string(),
            "https://img.example.com/parent.jpg".to_string(),
            "https://img.example.com/season-unique.jpg".to_string(),
            "https://img.example.com/season-alt.jpg".to_string(),
        ];
        let ranked = rank_season_poster_candidates(
            &raw,
            Some("https://img.example.com/parent.jpg"),
            &counts,
        );
        assert_eq!(
            ranked,
            vec![
                "https://img.example.com/season-unique.jpg",
                "https://img.example.com/season-alt.jpg",
                "https://img.example.com/shared.jpg",
                "https://img.example.com/parent.jpg",
            ]
        );
    }
}
