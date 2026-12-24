use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::core::tmdb::{
    build_bilingual_query_variants, levenshtein_distance, TmdbEpisodeMetadata, TmdbMetadata,
    TmdbSearchCandidate, TmdbSeasonMetadata,
};
use crate::core::{detect_image_ext, find_cached_person_avatar, person_avatar_key};
use crate::db::{AppSettings, ImagePaths, LibraryRecord, PersonEntry};

pub const DEFAULT_PLEX_METADATA_URL: &str = "https://metadata.provider.plex.tv";
pub const PLEX_PROVIDER_VERSION: &str = "5.1";
const FEATURE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_ARTWORK_CANDIDATES: usize = 12;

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

        let use_season_titles = lp.and_then(|p| p.use_season_titles).unwrap_or(true);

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

/// 解析 Plex 源 ID，返回 `(media_kind, rating_key)`，其中 `media_kind` 为 `"movie"` 或 `"show"`。
pub fn parse_plex_id(raw: &str) -> Option<(&'static str, String)> {
    let trimmed = raw.trim();
    for (prefix, kind) in [
        ("plex:movie:", "movie"),
        ("plex://movie/", "movie"),
        ("plex:show:", "show"),
        ("plex://show/", "show"),
        ("plex:tv:", "show"),
        ("plex://tv/", "show"),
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

fn is_safe_image_url(url: &str, allowed_base_host: Option<&str>) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return false,
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    // 放行与配置的 base_url 同 host（支持自建兼容代理或本地 Mock E2E 测试）
    if let Some(allowed) = allowed_base_host {
        if host_lower == allowed {
            return true;
        }
    }
    if host_lower == "localhost"
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host_lower.trim_matches(['[', ']']).parse::<IpAddr>() {
        return !is_non_public_ip(ip);
    }
    true
}

fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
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
    base_host: Option<String>,
    token: Option<String>,
    client_id: String,
    pub prefs: EffectivePlexPrefs,
    features: Arc<RwLock<Option<DiscoveredFeatures>>>,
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

        let mut builder = Client::builder().timeout(Duration::from_secs(15));
        let proxy = settings.http_proxy.trim();
        if !proxy.is_empty() {
            if let Ok(p) = reqwest::Proxy::all(proxy) {
                builder = builder.proxy(p);
            }
        }
        let http = builder.build().ok()?;
        let base_host = extract_host(&base_url);
        let prefs = EffectivePlexPrefs::resolve(settings, lib, item_prefs);
        let cid = if client_id.trim().is_empty() {
            "qnap-media-hub".to_string()
        } else {
            client_id.trim().to_string()
        };

        Some(Self {
            http,
            base_url,
            base_host,
            token,
            client_id: cid,
            prefs,
            features: Arc::new(RwLock::new(None)),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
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

    /// 请求 `GET <base_url>?includePreferences=1`，解析 `MediaProvider.Feature[]`
    pub async fn discover(&self) -> Result<DiscoveredFeatures, String> {
        {
            let guard = self.features.read().await;
            if let Some(ref f) = *guard {
                if f.fetched_at
                    .map(|t| t.elapsed() < FEATURE_CACHE_TTL)
                    .unwrap_or(false)
                {
                    return Ok(f.clone());
                }
            }
        }

        let url = format!("{}/?includePreferences=1", self.base_url);
        let resp = self
            .http
            .get(&url)
            .headers(self.build_headers(false))
            .send()
            .await
            .map_err(|e| format!("Plex 元数据提供端发现失败: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(format!("Plex 元数据提供端发现返回 HTTP {}", status.as_u16()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Plex 元数据提供端响应解析失败: {e}"))?;

        let mut features = parse_media_provider_features(&body);
        features.fetched_at = Some(Instant::now());

        let mut guard = self.features.write().await;
        *guard = Some(features.clone());
        Ok(features)
    }

    async fn ensure_features(&self) -> DiscoveredFeatures {
        match self.discover().await {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!(error = %e, "Plex 提供端自描述发现失败，回退默认 Feature 路径");
                DiscoveredFeatures::default()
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
        let features = self.ensure_features().await;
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
            if vi > 0 && !best_by_key.is_empty() {
                break;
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
            let resp = match self
                .http
                .post(&url)
                .headers(self.build_headers(true))
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(format!("Plex 电影匹配请求失败: {e}"));
                    continue;
                }
            };
            if !resp.status().is_success() {
                last_err = Some(format!("Plex 电影匹配返回 HTTP {}", resp.status().as_u16()));
                continue;
            }
            let json_val: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(format!("Plex 电影匹配 JSON 解析失败: {e}"));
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

        if best_by_key.is_empty() {
            if let Some(e) = last_err {
                return Err(e);
            }
        }
        let mut out: Vec<TmdbSearchCandidate> = best_by_key.into_values().collect();
        out.sort_by(|a, b| b.score.cmp(&a.score));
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
        let features = self.ensure_features().await;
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
            if vi > 0 && !best_by_key.is_empty() {
                break;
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
            let resp = match self
                .http
                .post(&url)
                .headers(self.build_headers(true))
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(format!("Plex 剧集匹配请求失败: {e}"));
                    continue;
                }
            };
            if !resp.status().is_success() {
                last_err = Some(format!("Plex 剧集匹配返回 HTTP {}", resp.status().as_u16()));
                continue;
            }
            let json_val: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(format!("Plex 剧集匹配 JSON 解析失败: {e}"));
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

        if best_by_key.is_empty() {
            if let Some(e) = last_err {
                return Err(e);
            }
        }
        let mut out: Vec<TmdbSearchCandidate> = best_by_key.into_values().collect();
        out.sort_by(|a, b| b.score.cmp(&a.score));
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
        let clean_key = rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex ratingKey".to_string());
        }
        let features = self.ensure_features().await;
        let url = join_provider_url(
            &self.base_url,
            &format!("{}/{}", features.metadata_path.trim_end_matches('/'), clean_key),
        );
        let mut params = vec![("updating", "1"), ("includeReviews", "1")];
        if !auto_collections {
            params.push(("excludeElements", "Collection"));
        }
        let resp = self
            .http
            .get(&url)
            .headers(self.build_headers(false))
            .query(&params)
            .send()
            .await
            .map_err(|e| format!("Plex 获取电影详情失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Plex 获取电影详情返回 HTTP {}", resp.status().as_u16()));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("Plex 电影详情 JSON 解析失败: {e}"))?;
        let meta = extract_metadata_array(&val)
            .into_iter()
            .next()
            .ok_or_else(|| "Plex 电影详情响应缺少 Metadata".to_string())?;
        Ok(parse_full_metadata(&meta, "movie", clean_key, &self.prefs))
    }

    /// 剧集详情（对齐 `sub_9b6358`）
    pub async fn fetch_tv_by_key(&self, rating_key: &str) -> Result<TmdbMetadata, String> {
        let clean_key = rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex ratingKey".to_string());
        }
        let features = self.ensure_features().await;
        let url = join_provider_url(
            &self.base_url,
            &format!("{}/{}", features.metadata_path.trim_end_matches('/'), clean_key),
        );
        let params = [
            ("updating", "1"),
            ("includeChildren", "1"),
            ("episodeOrder", self.prefs.show_ordering.as_str()),
        ];
        let resp = self
            .http
            .get(&url)
            .headers(self.build_headers(false))
            .query(&params)
            .send()
            .await
            .map_err(|e| format!("Plex 获取剧集详情失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Plex 获取剧集详情返回 HTTP {}", resp.status().as_u16()));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("Plex 剧集详情 JSON 解析失败: {e}"))?;
        let meta = extract_metadata_array(&val)
            .into_iter()
            .next()
            .ok_or_else(|| "Plex 剧集详情响应缺少 Metadata".to_string())?;
        Ok(parse_full_metadata(&meta, "show", clean_key, &self.prefs))
    }

    /// 获取剧集指定季及其全部分集（透传 `episodeOrder`）
    pub async fn fetch_tv_season(
        &self,
        show_rating_key: &str,
        season_number: i32,
    ) -> Result<TmdbSeasonMetadata, String> {
        let clean_key = show_rating_key.trim();
        if !is_safe_rating_key(clean_key) {
            return Err("非法的 Plex 剧集 ratingKey".to_string());
        }
        let features = self.ensure_features().await;
        let meta_base = features.metadata_path.trim_end_matches('/');

        let seasons_url = join_provider_url(&self.base_url, &format!("{meta_base}/{clean_key}/children"));
        let seasons_resp = self
            .http
            .get(&seasons_url)
            .headers(self.build_headers(false))
            .query(&[("episodeOrder", self.prefs.show_ordering.as_str())])
            .send()
            .await
            .map_err(|e| format!("Plex 获取季列表失败: {e}"))?;
        if !seasons_resp.status().is_success() {
            return Err(format!(
                "Plex 获取季列表返回 HTTP {}",
                seasons_resp.status().as_u16()
            ));
        }
        let seasons_val: Value = seasons_resp
            .json()
            .await
            .map_err(|e| format!("Plex 季列表 JSON 解析失败: {e}"))?;

        let season_node = extract_metadata_array(&seasons_val)
            .into_iter()
            .find(|s| s.get("index").and_then(|v| v.as_i64()) == Some(season_number as i64))
            .ok_or_else(|| format!("未找到第 {season_number} 季"))?;

        let season_key = season_node
            .get("ratingKey")
            .and_then(val_as_string)
            .filter(|s| is_safe_rating_key(s))
            .ok_or_else(|| "季节点缺少 ratingKey".to_string())?;

        let season_name = if self.prefs.use_season_titles {
            season_node
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        let season_overview = season_node
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let season_poster = season_node
            .get("thumb")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let eps_url =
            join_provider_url(&self.base_url, &format!("{meta_base}/{season_key}/children"));
        let eps_resp = self
            .http
            .get(&eps_url)
            .headers(self.build_headers(false))
            .query(&[("episodeOrder", self.prefs.show_ordering.as_str())])
            .send()
            .await
            .map_err(|e| format!("Plex 获取分集列表失败: {e}"))?;
        if !eps_resp.status().is_success() {
            return Err(format!(
                "Plex 获取分集列表返回 HTTP {}",
                eps_resp.status().as_u16()
            ));
        }
        let eps_val: Value = eps_resp
            .json()
            .await
            .map_err(|e| format!("Plex 分集列表 JSON 解析失败: {e}"))?;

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
            episodes,
        })
    }

    /// 返回 Plex 提供端给出的海报与背景图候选 URL 列表
    pub async fn fetch_artwork_candidates(
        &self,
        plex_guid_or_key: &str,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let (kind, key) = if let Some((k, rk)) = parse_plex_id(plex_guid_or_key) {
            (k, rk)
        } else if is_safe_rating_key(plex_guid_or_key.trim()) {
            ("movie", plex_guid_or_key.trim().to_string())
        } else {
            return Err("无效的 Plex GUID".to_string());
        };
        let meta = if kind == "show" {
            self.fetch_tv_by_key(&key).await?
        } else {
            self.fetch_movie_by_key(&key, false).await?
        };
        Ok((meta.artwork_posters, meta.artwork_backdrops))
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
                if !is_safe_image_url(raw, self.base_host.as_deref()) {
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
                let headers = self.build_headers(false);
                let dir = images_dir.to_path_buf();
                async move {
                    if let Some((_, api_url)) = find_cached_person_avatar(&dir, &stem) {
                        return (idx, Some(api_url));
                    }
                    let Ok(resp) = http.get(&url).headers(headers).send().await else {
                        return (idx, None);
                    };
                    if !resp.status().is_success() {
                        return (idx, None);
                    }
                    let Ok(bytes) = resp.bytes().await else {
                        return (idx, None);
                    };
                    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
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
            .buffer_unordered(8)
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
        if trimmed.is_empty() || !is_safe_image_url(trimmed, self.base_host.as_deref()) {
            return None;
        }
        let resp = self
            .http
            .get(trimmed)
            .headers(self.build_headers(false))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.is_empty() || bytes.len() > 16 * 1024 * 1024 {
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
    } else if let Some(n) = v.as_u64() {
        Some(n.to_string())
    } else {
        None
    }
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

fn extract_artwork(meta: &Value, localized_artwork: bool, lang: &str) -> (Option<String>, Option<String>, Option<String>, Vec<String>, Vec<String>) {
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
                    let priority = if localized_artwork && !ilang.is_empty() && ilang.starts_with(&lang_short) {
                        0
                    } else if !localized_artwork && ilang.is_empty() {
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
                "clearLogo" => {
                    if logo.is_none() {
                        logo = Some(url.to_string());
                    }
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
        assert!(is_safe_image_url("https://metadata-static.plex.tv/a.jpg", Some("metadata.provider.plex.tv")));
        assert!(is_safe_image_url("http://127.0.0.1:9999/img/a.jpg", Some("127.0.0.1")));
        assert!(!is_safe_image_url("http://127.0.0.1:9999/img/a.jpg", Some("metadata.provider.plex.tv")));
        assert!(!is_safe_image_url("http://169.254.169.254/latest/meta-data", Some("metadata.provider.plex.tv")));
        assert!(!is_safe_image_url("file:///etc/passwd", None));
    }

    #[test]
    fn requires_token_for_official_host_only() {
        let mut s = AppSettings::default();
        s.plex_metadata_enabled = true;
        s.plex_metadata_url = DEFAULT_PLEX_METADATA_URL.to_string();
        s.plex_metadata_token = String::new();
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_none());

        s.plex_metadata_token = "user-own-token".to_string();
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_some());

        s.plex_metadata_url = "http://127.0.0.1:18080".to_string();
        s.plex_metadata_token = String::new();
        assert!(PlexAgentClient::from_settings(&s, None, None, "cid").is_some());
    }
}
