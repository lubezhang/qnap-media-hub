use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::db::{AppSettings, ImagePaths, PersonEntry};

fn tmdb_api_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(4)))
}

fn dead_avatar_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const DEAD_AVATAR_TTL: Duration = Duration::from_secs(6 * 3600);

fn is_avatar_dead(url: &str) -> bool {
    let Ok(mut map) = dead_avatar_cache().lock() else {
        return false;
    };
    if let Some(&t) = map.get(url) {
        if t.elapsed() < DEAD_AVATAR_TTL {
            return true;
        }
        map.remove(url);
    }
    false
}

fn mark_avatar_dead(url: String) {
    if let Ok(mut map) = dead_avatar_cache().lock() {
        if map.len() >= 512 {
            map.retain(|_, t| t.elapsed() < DEAD_AVATAR_TTL);
        }
        if map.len() >= 512 {
            map.clear();
        }
        map.insert(url, Instant::now());
    }
}

const POSTER_SCORE_RATIO: f64 = 0.3;
const BACKDROP_SCORE_RATIO: f64 = 0.3;

#[derive(Debug, Clone)]
pub struct TmdbMetadata {
    pub tmdb_id: String,
    pub imdb_id: Option<String>,
    pub plex_guid: Option<String>,
    pub title: String,
    pub original_title: Option<String>,
    pub tagline: Option<String>,
    pub content_rating: Option<String>,
    pub overview: Option<String>,
    pub premiere_date: Option<String>,
    pub year: Option<i32>,
    pub rating: Option<f64>,
    pub runtime_minutes: Option<i64>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub people: Vec<PersonEntry>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub logo_path: Option<String>,
    pub artwork_posters: Vec<String>,
    pub artwork_backdrops: Vec<String>,
    pub collection_id: Option<String>,
    pub collection_name: Option<String>,
    pub collection_poster_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TmdbSearchCandidate {
    pub tmdb_id: String,
    pub media_type: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub score: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TmdbEpisodeMetadata {
    pub episode_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub rating: Option<f64>,
    pub runtime_minutes: Option<i64>,
    pub still_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TmdbSeasonMetadata {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub plex_guid: Option<String>,
    pub poster_candidates: Vec<String>,
    pub episodes: Vec<TmdbEpisodeMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TmdbEpisodeGroupSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub group_type: i32,
    pub group_type_label: String,
    pub episode_count: i64,
    pub group_count: i64,
}

#[derive(Debug, Clone)]
pub struct TmdbEpisodeGroupDetail {
    pub id: String,
    pub name: String,
    pub group_type: i32,
    pub seasons: Vec<TmdbSeasonMetadata>,
    pub flat_episodes: Vec<TmdbEpisodeMetadata>,
}

fn episode_group_type_label(t: i32) -> &'static str {
    match t {
        1 => "原始播出顺序",
        2 => "绝对集号",
        3 => "DVD 顺序",
        4 => "数字版",
        5 => "故事线",
        6 => "制作顺序",
        7 => "电视版",
        _ => "自定义分组",
    }
}

pub struct TmdbClient {
    http: Client,
    image_http: Client,
    has_proxy: bool,
    api_base: String,
    api_key: String,
    image_base: String,
    language: String,
}

/// 纯 Rust Unicode Levenshtein 编辑距离（对齐 Plex `TheMovieDB.bundle` 匹配评分）
pub fn levenshtein_distance(a: &str, b: &str) -> usize {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.is_empty() {
        return bc.len();
    }
    if bc.is_empty() {
        return ac.len();
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0usize; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bc.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bc.len()]
}

fn lang_short_code(lang: &str) -> String {
    lang.split('-').next().unwrap_or(lang).to_ascii_lowercase()
}

fn scrub_region_suffix(title: &str) -> String {
    let trimmed = title.trim();
    for suffix in [" (US)", " (UK)", " (us)", " (uk)"] {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            return rest.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30ff}' // Hiragana / Katakana
            | '\u{3400}'..='\u{4dbf}' // CJK Extension A
            | '\u{4e00}'..='\u{9fff}' // CJK Unified Ideographs
            | '\u{ac00}'..='\u{d7af}' // Hangul
            | '\u{f900}'..='\u{faff}' // CJK Compatibility
    )
}

fn push_unique_ci(out: &mut Vec<String>, candidate: String) {
    let clean = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return;
    }
    let lower = clean.to_lowercase();
    if !out.iter().any(|x| x.to_lowercase() == lower) {
        out.push(clean);
    }
}

/// 针对中英混排片名（如 `哪吒Nezha Birth of the Demon Child`）生成检索变体。
pub fn build_bilingual_query_variants(query: &str) -> Vec<String> {
    let original = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if original.is_empty() {
        return Vec::new();
    }
    let mut out = vec![original.clone()];

    let has_cjk = original.chars().any(is_cjk_char);
    let has_latin = original.chars().any(|c| c.is_ascii_alphabetic());
    if !(has_cjk && has_latin) {
        return out;
    }

    // 提取 CJK 段（保留紧贴 CJK 字符的数字，如「流浪地球2」）
    let chars: Vec<char> = original.chars().collect();
    let mut cjk_buf = String::new();
    let mut prev_was_cjk = false;
    for (i, &c) in chars.iter().enumerate() {
        if is_cjk_char(c) {
            cjk_buf.push(c);
            prev_was_cjk = true;
        } else if c.is_ascii_digit()
            && (prev_was_cjk || chars.get(i + 1).is_some_and(|n| is_cjk_char(*n)))
        {
            cjk_buf.push(c);
        } else if c.is_whitespace() && prev_was_cjk {
            cjk_buf.push(' ');
            prev_was_cjk = false;
        } else {
            if !cjk_buf.ends_with(' ') && !cjk_buf.is_empty() {
                cjk_buf.push(' ');
            }
            prev_was_cjk = false;
        }
    }
    let cjk_clean = cjk_buf
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | ':' | '·' | ',' | '.' | '：')
        })
        .to_string();
    if cjk_clean.chars().filter(|c| is_cjk_char(*c)).count() >= 2 {
        push_unique_ci(&mut out, cjk_clean);
    }

    // 提取 Latin 段（排除已经紧贴 CJK 的尾随/前导数字）
    let mut latin_buf = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let touches_cjk = (i > 0 && is_cjk_char(chars[i - 1]))
            || chars.get(i + 1).is_some_and(|n| is_cjk_char(*n));
        if c.is_ascii_alphabetic()
            || matches!(c, '\'' | '-' | '&' | ' ')
            || (c.is_ascii_digit() && !touches_cjk)
        {
            latin_buf.push(c);
        } else if is_cjk_char(c) && !latin_buf.ends_with(' ') && !latin_buf.is_empty() {
            latin_buf.push(' ');
        }
    }
    let latin_clean = latin_buf
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | ':' | ',' | '.'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if latin_clean.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2
        && latin_clean.len() >= 3
    {
        push_unique_ci(&mut out, latin_clean);
    }

    out
}

impl TmdbClient {
    pub fn from_settings(s: &AppSettings) -> Option<Self> {
        let key = s.tmdb_api_key.trim();
        if key.is_empty() {
            return None;
        }
        let api_base = s.tmdb_api_base.trim().trim_end_matches('/').to_string();
        let image_base = s.tmdb_image_base.trim().trim_end_matches('/').to_string();

        let proxy = s.http_proxy.trim();
        let http = crate::core::net_guard::build_http_client(
            15,
            proxy,
            reqwest::redirect::Policy::limited(5),
            None,
        )
        .ok()?;
        let image_http = crate::core::net_guard::build_safe_http_client(
            15,
            proxy,
            None,
            &[image_base.as_str(), api_base.as_str()],
        )
        .ok()?;
        Some(Self {
            http,
            image_http,
            has_proxy: !proxy.is_empty(),
            api_base,
            api_key: key.to_string(),
            image_base,
            language: if s.language.trim().is_empty() {
                "zh-CN".to_string()
            } else {
                s.language.trim().to_string()
            },
        })
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
        err_prefix: &str,
    ) -> Result<T, String> {
        let url = format!("{}{path}", self.api_base);
        let mut q: Vec<(&str, &str)> = Vec::with_capacity(params.len() + 1);
        q.push(("api_key", self.api_key.as_str()));
        q.extend_from_slice(params);

        let _permit = tmdb_api_semaphore()
            .acquire()
            .await
            .map_err(|_| "TMDB 并发信号量已关闭".to_string())?;
        let mut resp = self
            .http
            .get(&url)
            .query(&q)
            .send()
            .await
            .map_err(|e| format!("{err_prefix}: {e}"))?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let wait_secs = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(2)
                .clamp(1, 10);
            tokio::time::sleep(Duration::from_secs(wait_secs)).await;
            resp = self
                .http
                .get(&url)
                .query(&q)
                .send()
                .await
                .map_err(|e| format!("{err_prefix}: {e}"))?;
        }
        resp.error_for_status()
            .map_err(|e| format!("TMDB HTTP 错误: {e}"))?
            .json::<T>()
            .await
            .map_err(|e| format!("TMDB JSON 解析失败: {e}"))
    }

    fn image_url(&self, size: &str, remote_path: &str) -> String {
        let path_part = if remote_path.starts_with('/') {
            remote_path.to_string()
        } else {
            format!("/{remote_path}")
        };
        format!("{}/{size}{path_part}", self.image_base)
    }

    // ---------- 外部 ID 反查 (/find) ----------

    pub async fn find_movie_by_imdb(&self, imdb_id: &str) -> Result<Option<String>, String> {
        let path = format!("/find/{}", imdb_id.trim());
        let resp: FindResponse = self
            .get_json(
                &path,
                &[
                    ("external_source", "imdb_id"),
                    ("language", self.language.as_str()),
                ],
                "TMDB find 电影失败",
            )
            .await?;
        Ok(resp.movie_results.first().map(|h| h.id.to_string()))
    }

    pub async fn find_tv_by_external_id(
        &self,
        external_id: &str,
        source: &str,
    ) -> Result<Option<String>, String> {
        let path = format!("/find/{}", external_id.trim());
        let resp: FindResponse = self
            .get_json(
                &path,
                &[
                    ("external_source", source),
                    ("language", self.language.as_str()),
                ],
                "TMDB find 剧集失败",
            )
            .await?;
        Ok(resp.tv_results.first().map(|h| h.id.to_string()))
    }

    // ---------- Plex 打分公式候选搜索（含中英混排自动拆分回退） ----------

    pub async fn search_movies_scored(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchCandidate>, String> {
        let variants = build_bilingual_query_variants(query);
        if variants.is_empty() {
            return Ok(Vec::new());
        }
        let orig_lower = variants[0].to_lowercase();
        let year_str = year.map(|y| y.to_string());
        let mut best_by_id: HashMap<String, TmdbSearchCandidate> = HashMap::new();
        let mut last_err: Option<String> = None;

        for (vi, qv) in variants.iter().enumerate() {
            if vi > 0 {
                let top_score = best_by_id.values().map(|c| c.score).max().unwrap_or(0);
                if top_score >= 75 {
                    break;
                }
            }
            let mut params = vec![
                ("query", qv.as_str()),
                ("language", self.language.as_str()),
            ];
            if let Some(ref ys) = year_str {
                params.push(("year", ys.as_str()));
            }
            let resp: SearchResponse = match self
                .get_json("/search/movie", &params, "TMDB 搜索失败")
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            let mut results = resp.results;
            results.sort_by(|a, b| {
                b.popularity
                    .unwrap_or(0.0)
                    .partial_cmp(&a.popularity.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            let q_lower = qv.to_lowercase();
            for (rank, m) in results.into_iter().enumerate() {
                let title = m.title.or(m.name.clone()).unwrap_or_default();
                let orig = m.original_title.or(m.original_name);
                let title_l = title.to_lowercase();
                let mut dist = levenshtein_distance(&title_l, &q_lower)
                    .min(levenshtein_distance(&title_l, &orig_lower));
                if let Some(ref ot) = orig {
                    let ot_l = ot.to_lowercase();
                    dist = dist
                        .min(levenshtein_distance(&ot_l, &q_lower))
                        .min(levenshtein_distance(&ot_l, &orig_lower));
                }
                let mut score = 90i32 - dist as i32 - (5 * rank as i32);

                let rel_year = m
                    .release_date
                    .as_deref()
                    .and_then(|s| s.get(..4))
                    .and_then(|s| s.parse::<i32>().ok());
                if let (Some(qy), Some(ry)) = (year, rel_year) {
                    let diff = (qy - ry).abs();
                    if diff <= 1 {
                        score += 10;
                    } else {
                        score -= 5 * diff;
                    }
                }
                if score <= 0 {
                    continue;
                }
                let tid = m.id.to_string();
                let poster_url = m
                    .poster_path
                    .as_deref()
                    .map(|p| self.image_url("w185", p));
                let cand = TmdbSearchCandidate {
                    tmdb_id: tid.clone(),
                    media_type: "movie".to_string(),
                    title,
                    original_title: orig,
                    year: rel_year,
                    overview: m.overview.filter(|s| !s.trim().is_empty()),
                    poster_url,
                    score,
                    source: Some("tmdb".to_string()),
                };
                match best_by_id.get(&tid) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_id.insert(tid, cand);
                    }
                }
            }
        }

        if best_by_id.is_empty() {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        let mut candidates: Vec<TmdbSearchCandidate> = best_by_id.into_values().collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.score));
        Ok(candidates)
    }

    pub async fn search_tv_scored(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchCandidate>, String> {
        let scrubbed = scrub_region_suffix(query);
        let variants: Vec<String> = build_bilingual_query_variants(&scrubbed)
            .into_iter()
            .map(|v| scrub_region_suffix(&v))
            .collect();
        if variants.is_empty() {
            return Ok(Vec::new());
        }
        let orig_lower = variants[0].to_lowercase();
        let year_str = year.map(|y| y.to_string());
        let mut best_by_id: HashMap<String, TmdbSearchCandidate> = HashMap::new();
        let mut last_err: Option<String> = None;

        for (vi, qv) in variants.iter().enumerate() {
            if vi > 0 {
                let top_score = best_by_id.values().map(|c| c.score).max().unwrap_or(0);
                if top_score >= 75 {
                    break;
                }
            }
            let mut params = vec![
                ("query", qv.as_str()),
                ("language", self.language.as_str()),
            ];
            if let Some(ref ys) = year_str {
                params.push(("first_air_date_year", ys.as_str()));
            }
            let resp: SearchResponse = match self
                .get_json("/search/tv", &params, "TMDB 剧集搜索失败")
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            let q_lower = qv.to_lowercase();
            for m in resp.results {
                let title = m.name.or(m.title).unwrap_or_default();
                let orig = m.original_name.or(m.original_title);
                let title_l = title.to_lowercase();
                let mut dist = levenshtein_distance(&title_l, &q_lower)
                    .min(levenshtein_distance(&title_l, &orig_lower));
                if let Some(ref ot) = orig {
                    let ot_l = ot.to_lowercase();
                    dist = dist
                        .min(levenshtein_distance(&ot_l, &q_lower))
                        .min(levenshtein_distance(&ot_l, &orig_lower));
                }
                let mut score = 90i32 - dist as i32;
                let rel_year = m
                    .first_air_date
                    .as_deref()
                    .and_then(|s| s.get(..4))
                    .and_then(|s| s.parse::<i32>().ok());
                if rel_year.is_some() {
                    score += 5;
                } else {
                    score -= 5;
                }
                if let (Some(qy), Some(ry)) = (year, rel_year) {
                    let diff = (qy - ry).abs();
                    if diff == 0 {
                        score += 10;
                    } else {
                        score -= 5 * diff;
                    }
                }
                if score <= 0 {
                    continue;
                }
                let tid = m.id.to_string();
                let poster_url = m
                    .poster_path
                    .as_deref()
                    .map(|p| self.image_url("w185", p));
                let cand = TmdbSearchCandidate {
                    tmdb_id: tid.clone(),
                    media_type: "tv".to_string(),
                    title,
                    original_title: orig,
                    year: rel_year,
                    overview: m.overview.filter(|s| !s.trim().is_empty()),
                    poster_url,
                    score,
                    source: Some("tmdb".to_string()),
                };
                match best_by_id.get(&tid) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_id.insert(tid, cand);
                    }
                }
            }
        }

        // 若传入年份（如季播年份）导致 TMDB 硬过滤返回空结果，去掉 first_air_date_year 重试一轮
        if best_by_id.is_empty() && year.is_some() {
            for (vi, qv) in variants.iter().enumerate() {
                if vi > 0 {
                    let top_score = best_by_id.values().map(|c| c.score).max().unwrap_or(0);
                    if top_score >= 75 {
                        break;
                    }
                }
                let params = vec![
                    ("query", qv.as_str()),
                    ("language", self.language.as_str()),
                ];
                let resp: SearchResponse = match self
                    .get_json("/search/tv", &params, "TMDB 剧集无年份兜底搜索失败")
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };

                let q_lower = qv.to_lowercase();
                for m in resp.results {
                    let title = m.name.or(m.title).unwrap_or_default();
                    let orig = m.original_name.or(m.original_title);
                    let title_l = title.to_lowercase();
                    let mut dist = levenshtein_distance(&title_l, &q_lower)
                        .min(levenshtein_distance(&title_l, &orig_lower));
                    if let Some(ref ot) = orig {
                        let ot_l = ot.to_lowercase();
                        dist = dist
                            .min(levenshtein_distance(&ot_l, &q_lower))
                            .min(levenshtein_distance(&ot_l, &orig_lower));
                    }
                    let mut score = 90i32 - dist as i32;
                    let rel_year = m
                        .first_air_date
                        .as_deref()
                        .and_then(|s| s.get(..4))
                        .and_then(|s| s.parse::<i32>().ok());
                    if rel_year.is_some() {
                        score += 5;
                    } else {
                        score -= 5;
                    }
                    if score <= 0 {
                        continue;
                    }
                    let tid = m.id.to_string();
                    let poster_url = m
                        .poster_path
                        .as_deref()
                        .map(|p| self.image_url("w185", p));
                    let cand = TmdbSearchCandidate {
                        tmdb_id: tid.clone(),
                        media_type: "tv".to_string(),
                        title,
                        original_title: orig,
                        year: rel_year,
                        overview: m.overview.filter(|s| !s.trim().is_empty()),
                        poster_url,
                        score,
                        source: Some("tmdb".to_string()),
                    };
                    match best_by_id.get(&tid) {
                        Some(prev) if prev.score >= cand.score => {}
                        _ => {
                            best_by_id.insert(tid, cand);
                        }
                    }
                }
            }
        }

        if best_by_id.is_empty() {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        let mut candidates: Vec<TmdbSearchCandidate> = best_by_id.into_values().collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.score));
        Ok(candidates)
    }

    pub async fn search_and_fetch_movie(
        &self,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<TmdbMetadata>, String> {
        let candidates = self.search_movies_scored(title, year).await?;
        let Some(best) = candidates.first() else {
            return Ok(None);
        };
        self.fetch_movie_by_id(&best.tmdb_id).await.map(Some)
    }

    pub async fn search_and_fetch_tv(
        &self,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<TmdbMetadata>, String> {
        let candidates = self.search_tv_scored(title, year).await?;
        let Some(best) = candidates.first() else {
            return Ok(None);
        };
        self.fetch_tv_by_id(&best.tmdb_id).await.map(Some)
    }

    // ---------- 详情拉取 ----------

    pub async fn fetch_movie_by_id(&self, tmdb_id: &str) -> Result<TmdbMetadata, String> {
        let path = format!("/movie/{tmdb_id}");
        let d: MovieDetail = self
            .get_json(
                &path,
                &[
                    ("language", self.language.as_str()),
                    ("append_to_response", "credits,external_ids"),
                ],
                "TMDB 获取电影详情失败",
            )
            .await?;

        let mut overview = d.overview.filter(|s| !s.trim().is_empty());
        if overview.is_none() && self.language != "en-US" {
            if let Ok(en_d) = self
                .get_json::<MovieDetail>(&path, &[("language", "en-US")], "TMDB 获取英文简介失败")
                .await
            {
                overview = en_d.overview.filter(|s| !s.trim().is_empty());
            }
        }

        let year = d
            .release_date
            .as_deref()
            .and_then(|s| s.get(..4))
            .and_then(|s| s.parse::<i32>().ok());
        let people = extract_people(d.credits);

        // 对齐 Plex：按 production_companies.id 升序排列使主出品方居首
        let mut companies = d.production_companies;
        companies.sort_by_key(|c| c.id.unwrap_or(i64::MAX));
        let studios = companies.into_iter().map(|c| c.name).collect();

        // 对齐 Plex：vote_count > 3 时才采纳评分（未提供 vote_count 字段时兼容保留）
        let rating = match d.vote_count {
            Some(vc) if vc <= 3 => None,
            _ => d.vote_average,
        };

        let (collection_id, collection_name, collection_poster_path) =
            if let Some(c) = d.belongs_to_collection {
                let clean_name = c
                    .name
                    .strip_suffix(" Collection")
                    .unwrap_or(&c.name)
                    .trim()
                    .to_string();
                (Some(c.id.to_string()), Some(clean_name), c.poster_path)
            } else {
                (None, None, None)
            };

        let (best_poster, best_backdrop) = self.fetch_best_images("movie", &d.id.to_string()).await;

        Ok(TmdbMetadata {
            tmdb_id: d.id.to_string(),
            imdb_id: d.imdb_id.or_else(|| d.external_ids.and_then(|x| x.imdb_id)),
            plex_guid: None,
            title: d.title,
            original_title: d.original_title,
            tagline: d.tagline.filter(|s| !s.trim().is_empty()),
            content_rating: None,
            overview,
            premiere_date: d.release_date,
            year,
            rating,
            runtime_minutes: d.runtime,
            genres: d.genres.into_iter().map(|g| g.name).collect(),
            studios,
            people,
            poster_path: best_poster.or(d.poster_path),
            backdrop_path: best_backdrop.or(d.backdrop_path),
            logo_path: None,
            artwork_posters: Vec::new(),
            artwork_backdrops: Vec::new(),
            collection_id,
            collection_name,
            collection_poster_path,
        })
    }

    pub async fn fetch_tv_by_id(&self, tmdb_id: &str) -> Result<TmdbMetadata, String> {
        let path = format!("/tv/{tmdb_id}");
        let d: TvDetail = self
            .get_json(
                &path,
                &[
                    ("language", self.language.as_str()),
                    ("append_to_response", "credits,external_ids"),
                ],
                "TMDB 获取剧集详情失败",
            )
            .await?;

        let mut overview = d.overview.filter(|s| !s.trim().is_empty());
        if overview.is_none() && self.language != "en-US" {
            if let Ok(en_d) = self
                .get_json::<TvDetail>(&path, &[("language", "en-US")], "TMDB 获取英文简介失败")
                .await
            {
                overview = en_d.overview.filter(|s| !s.trim().is_empty());
            }
        }

        let year = d
            .first_air_date
            .as_deref()
            .and_then(|s| s.get(..4))
            .and_then(|s| s.parse::<i32>().ok());
        let people = extract_people(d.credits);
        let rating = match d.vote_count {
            Some(vc) if vc <= 3 => None,
            _ => d.vote_average,
        };
        let (best_poster, best_backdrop) = self.fetch_best_images("tv", &d.id.to_string()).await;

        Ok(TmdbMetadata {
            tmdb_id: d.id.to_string(),
            imdb_id: d.external_ids.and_then(|x| x.imdb_id),
            plex_guid: None,
            title: d.name,
            original_title: d.original_name,
            tagline: None,
            content_rating: None,
            overview,
            premiere_date: d.first_air_date,
            year,
            rating,
            runtime_minutes: d.episode_run_time.first().copied(),
            genres: d.genres.into_iter().map(|g| g.name).collect(),
            studios: d.networks.into_iter().map(|n| n.name).collect(),
            people,
            poster_path: best_poster.or(d.poster_path),
            backdrop_path: best_backdrop.or(d.backdrop_path),
            logo_path: None,
            artwork_posters: Vec::new(),
            artwork_backdrops: Vec::new(),
            collection_id: None,
            collection_name: None,
            collection_poster_path: None,
        })
    }

    /// 整季 + 整季分集批量拉取（对齐 Plex `TheMovieDB.bundle`）
    pub async fn fetch_tv_season(
        &self,
        tmdb_id: &str,
        season_number: i32,
    ) -> Result<TmdbSeasonMetadata, String> {
        let path = format!("/tv/{tmdb_id}/season/{season_number}");
        let s: TvSeasonDetail = self
            .get_json(
                &path,
                &[("language", self.language.as_str())],
                "TMDB 获取季详情失败",
            )
            .await?;

        let mut overview = s.overview.filter(|x| !x.trim().is_empty());
        let mut episodes: Vec<TmdbEpisodeMetadata> = s
            .episodes
            .into_iter()
            .map(|ep| TmdbEpisodeMetadata {
                episode_number: ep.episode_number,
                name: ep.name.filter(|x| !x.trim().is_empty()),
                overview: ep.overview.filter(|x| !x.trim().is_empty()),
                air_date: ep.air_date.filter(|x| !x.trim().is_empty()),
                rating: match ep.vote_count {
                    Some(vc) if vc <= 3 => None,
                    _ => ep.vote_average,
                },
                runtime_minutes: ep.runtime,
                still_path: ep.still_path,
            })
            .collect();

        // 若中文缺失简介，补拉一次 en-US 回填缺失字段
        let missing_overview = overview.is_none() || episodes.iter().any(|e| e.overview.is_none());
        if missing_overview && self.language != "en-US" {
            if let Ok(en_s) = self
                .get_json::<TvSeasonDetail>(
                    &path,
                    &[("language", "en-US")],
                    "TMDB 获取英文季详情失败",
                )
                .await
            {
                if overview.is_none() {
                    overview = en_s.overview.filter(|x| !x.trim().is_empty());
                }
                for en_ep in en_s.episodes {
                    if let Some(target) = episodes
                        .iter_mut()
                        .find(|e| e.episode_number == en_ep.episode_number)
                    {
                        if target.name.is_none() {
                            target.name = en_ep.name.filter(|x| !x.trim().is_empty());
                        }
                        if target.overview.is_none() {
                            target.overview = en_ep.overview.filter(|x| !x.trim().is_empty());
                        }
                    }
                }
            }
        }

        let poster_candidates: Vec<String> = s.poster_path.clone().into_iter().collect();
        Ok(TmdbSeasonMetadata {
            season_number,
            name: s.name.filter(|x| !x.trim().is_empty()),
            overview,
            poster_path: s.poster_path,
            plex_guid: None,
            poster_candidates,
            episodes,
        })
    }

    /// 获取指定季的候选海报路径列表（按语言优先级排序去重，最多 12 张）
    pub async fn fetch_tv_season_poster_candidates(
        &self,
        tmdb_id: &str,
        season_number: i32,
    ) -> Vec<String> {
        let path = format!("/tv/{tmdb_id}/season/{season_number}/images");
        let Ok(imgs) = self
            .get_json::<ImagesResponse>(&path, &[], "TMDB 获取季海报候选失败")
            .await
        else {
            return Vec::new();
        };
        let target_lang = lang_short_code(&self.language);
        let mut ranked: Vec<(i32, f64, String)> = imgs
            .posters
            .into_iter()
            .filter(|it| !it.file_path.trim().is_empty())
            .map(|it| {
                let ilang = it
                    .iso_639_1
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let prio = if !ilang.is_empty() && ilang == target_lang {
                    0
                } else if ilang.is_empty() {
                    1
                } else if ilang == "en" {
                    2
                } else {
                    3
                };
                let score = it.vote_average.unwrap_or(0.0) * (it.vote_count.unwrap_or(0).max(1) as f64).ln_1p();
                (prio, -score, it.file_path)
            })
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut out: Vec<String> = Vec::new();
        for (_, _, fp) in ranked {
            if !out.contains(&fp) {
                out.push(fp);
            }
            if out.len() >= 12 {
                break;
            }
        }
        out
    }

    /// 获取剧集可用的 TMDB Episode Groups（支持 DVD / Absolute / 故事线 / 分季重写）。
    pub async fn fetch_tv_episode_groups(
        &self,
        tmdb_id: &str,
    ) -> Result<Vec<TmdbEpisodeGroupSummary>, String> {
        let path = format!("/tv/{tmdb_id}/episode_groups");
        let resp: EpisodeGroupsListResponse = self
            .get_json(&path, &[], "TMDB 获取剧集分组列表失败")
            .await?;
        Ok(resp
            .results
            .into_iter()
            .map(|g| TmdbEpisodeGroupSummary {
                id: g.id,
                name: g.name,
                description: g.description.unwrap_or_default(),
                group_type: g.group_type,
                group_type_label: episode_group_type_label(g.group_type).to_string(),
                episode_count: g.episode_count,
                group_count: g.group_count,
            })
            .collect())
    }

    /// 拉取单个 TMDB Episode Group 详情，展开为分季列表与绝对集数扁平表。
    pub async fn fetch_tv_episode_group_detail(
        &self,
        group_id: &str,
    ) -> Result<TmdbEpisodeGroupDetail, String> {
        let path = format!("/tv/episode_group/{group_id}");
        let resp: EpisodeGroupDetailResponse = self
            .get_json(
                &path,
                &[("language", self.language.as_str())],
                "TMDB 获取剧集分组详情失败",
            )
            .await?;
        let mut groups = resp.groups;
        groups.sort_by_key(|g| g.order);

        let mut seasons = Vec::new();
        let mut flat_episodes = Vec::new();
        for g in groups {
            let season_number = if g.order >= 0 { g.order } else { 1 };
            let mut eps = g.episodes;
            eps.sort_by_key(|e| e.order.unwrap_or(e.episode_number));
            let mut season_eps = Vec::with_capacity(eps.len());
            for (idx, ep) in eps.into_iter().enumerate() {
                let mapped_num = (idx as i32) + 1;
                let meta = TmdbEpisodeMetadata {
                    episode_number: mapped_num,
                    name: ep.name.filter(|x| !x.trim().is_empty()),
                    overview: ep.overview.filter(|x| !x.trim().is_empty()),
                    air_date: ep.air_date.filter(|x| !x.trim().is_empty()),
                    rating: match ep.vote_count {
                        Some(vc) if vc <= 3 => None,
                        _ => ep.vote_average,
                    },
                    runtime_minutes: ep.runtime,
                    still_path: ep.still_path,
                };
                flat_episodes.push(meta.clone());
                season_eps.push(meta);
            }
            seasons.push(TmdbSeasonMetadata {
                season_number,
                name: g.name.filter(|x| !x.trim().is_empty()),
                overview: None,
                poster_path: None,
                plex_guid: None,
                poster_candidates: vec![],
                episodes: season_eps,
            });
        }

        // 若当前语言缺失简介，补拉一次 en-US 回填
        let missing_any = flat_episodes.iter().any(|e| e.overview.is_none());
        if missing_any && self.language != "en-US" {
            if let Ok(en_resp) = self
                .get_json::<EpisodeGroupDetailResponse>(
                    &path,
                    &[("language", "en-US")],
                    "TMDB 获取英文剧集分组详情失败",
                )
                .await
            {
                let mut en_groups = en_resp.groups;
                en_groups.sort_by_key(|g| g.order);
                let mut en_flat: Vec<TvGroupEpisodeItem> = Vec::new();
                for eg in en_groups {
                    let mut e_eps = eg.episodes;
                    e_eps.sort_by_key(|e| e.order.unwrap_or(e.episode_number));
                    en_flat.extend(e_eps);
                }
                for (dst, en) in flat_episodes.iter_mut().zip(en_flat.iter()) {
                    if dst.name.is_none() {
                        dst.name = en.name.clone().filter(|x| !x.trim().is_empty());
                    }
                    if dst.overview.is_none() {
                        dst.overview = en.overview.clone().filter(|x| !x.trim().is_empty());
                    }
                }
                let mut cursor = 0usize;
                for s in &mut seasons {
                    for ep in &mut s.episodes {
                        if let Some(f) = flat_episodes.get(cursor) {
                            ep.name = f.name.clone();
                            ep.overview = f.overview.clone();
                        }
                        cursor += 1;
                    }
                }
            }
        }

        Ok(TmdbEpisodeGroupDetail {
            id: resp.id,
            name: resp.name,
            group_type: resp.group_type,
            seasons,
            flat_episodes,
        })
    }

    // ---------- 图片质量优选算法（复刻 Plex TheMovieDB.bundle） ----------

    async fn fetch_best_images(
        &self,
        media_type: &str,
        tmdb_id: &str,
    ) -> (Option<String>, Option<String>) {
        let path = format!("/{media_type}/{tmdb_id}/images");
        let Ok(imgs) = self
            .get_json::<ImagesResponse>(&path, &[], "TMDB 获取图片列表失败")
            .await
        else {
            return (None, None);
        };
        let target_lang = lang_short_code(&self.language);
        let best_poster = pick_best_image(&imgs.posters, &target_lang, POSTER_SCORE_RATIO, false);
        let best_backdrop =
            pick_best_image(&imgs.backdrops, &target_lang, BACKDROP_SCORE_RATIO, true);
        (best_poster, best_backdrop)
    }

    // ---------- 图片缓存 ----------

    pub async fn cache_images(
        &self,
        images_dir: &Path,
        item_id: &str,
        poster_path: Option<&str>,
        backdrop_path: Option<&str>,
        existing: &mut ImagePaths,
    ) {
        if existing.primary.is_none() {
            if let Some(pp) = poster_path {
                let dst = images_dir.join(format!("{item_id}_primary.jpg"));
                if self.download_image(pp, "w500", &dst).await {
                    existing.primary = Some(dst.to_string_lossy().to_string());
                }
            }
        }
        if existing.backdrop.is_none() {
            if let Some(bp) = backdrop_path {
                let dst = images_dir.join(format!("{item_id}_backdrop.jpg"));
                if self.download_image(bp, "w1280", &dst).await {
                    existing.backdrop = Some(dst.to_string_lossy().to_string());
                }
            }
        }
    }

    pub async fn cache_season_poster(
        &self,
        images_dir: &Path,
        season_id: &str,
        poster_path: &str,
        existing: &mut ImagePaths,
    ) {
        self.cache_season_poster_with_overwrite(images_dir, season_id, poster_path, existing, false)
            .await;
    }

    pub async fn cache_season_poster_with_overwrite(
        &self,
        images_dir: &Path,
        season_id: &str,
        poster_path: &str,
        existing: &mut ImagePaths,
        force_overwrite: bool,
    ) {
        if force_overwrite || existing.primary.is_none() {
            let dst = images_dir.join(format!("{season_id}_primary.jpg"));
            if self
                .download_image_inner(poster_path, "w500", &dst, force_overwrite)
                .await
            {
                existing.primary = Some(dst.to_string_lossy().to_string());
            }
        }
    }

    pub async fn cache_still_image(
        &self,
        images_dir: &Path,
        ep_id: &str,
        still_path: &str,
        existing: &mut ImagePaths,
    ) {
        if existing.thumb.is_none() {
            let dst = images_dir.join(format!("{ep_id}_thumb.jpg"));
            if self.download_image(still_path, "w780", &dst).await {
                let s = dst.to_string_lossy().to_string();
                existing.thumb = Some(s.clone());
                if existing.primary.is_none() {
                    existing.primary = Some(s);
                }
            }
        }
    }

    pub async fn cache_collection_poster(
        &self,
        images_dir: &Path,
        collection_id: &str,
        poster_path: &str,
    ) -> Option<String> {
        let dst = images_dir.join(format!("col_{collection_id}_primary.jpg"));
        if self.download_image(poster_path, "w500", &dst).await {
            Some(dst.to_string_lossy().to_string())
        } else {
            None
        }
    }

    async fn download_image(&self, remote_path: &str, size: &str, dst: &Path) -> bool {
        self.download_image_inner(remote_path, size, dst, false).await
    }

    async fn download_image_inner(
        &self,
        remote_path: &str,
        size: &str,
        dst: &Path,
        overwrite: bool,
    ) -> bool {
        if !overwrite && dst.exists() {
            return true;
        }
        let url = self.image_url(size, remote_path);
        let Ok(resp) = crate::core::net_guard::send_get_with_safe_redirects(
            &self.image_http,
            &url,
            reqwest::header::HeaderMap::new(),
            5,
            &[self.image_base.as_str()],
            self.has_proxy,
        )
        .await
        else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(bytes) = crate::core::net_guard::read_response_bytes_limited(resp, 16 * 1024 * 1024).await else {
            return false;
        };
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(dst, &bytes).is_ok()
    }

    pub async fn cache_people_avatars(&self, images_dir: &Path, people: &mut [PersonEntry]) {
        let targets: Vec<(usize, String)> = people
            .iter()
            .enumerate()
            .take(30)
            .filter_map(|(i, p)| {
                let raw = p.thumb.as_deref()?.trim();
                if raw.is_empty() || raw.starts_with("/Images/People/") {
                    return None;
                }
                if raw.starts_with('/') || raw.starts_with("http://") || raw.starts_with("https://") {
                    Some((i, raw.to_string()))
                } else {
                    None
                }
            })
            .collect();

        if targets.is_empty() {
            return;
        }

        let results: Vec<(usize, Option<String>)> = stream::iter(targets.into_iter().map(|(idx, raw)| async move {
            let key = crate::core::person_avatar_key(&raw);
            if let Some((_p, url)) = crate::core::find_cached_person_avatar(images_dir, &key) {
                return (idx, Some(url));
            }
            let dl_url = if raw.starts_with('/') {
                self.image_url("w185", &raw)
            } else {
                raw
            };
            if is_avatar_dead(&dl_url) {
                return (idx, None);
            }
            let Ok(resp) = crate::core::net_guard::send_get_with_safe_redirects(
                &self.image_http,
                &dl_url,
                reqwest::header::HeaderMap::new(),
                5,
                &[self.image_base.as_str()],
                self.has_proxy,
            )
            .await
            else {
                return (idx, None);
            };
            if !resp.status().is_success() {
                if resp.status() == reqwest::StatusCode::NOT_FOUND
                    || resp.status() == reqwest::StatusCode::GONE
                {
                    mark_avatar_dead(dl_url);
                }
                return (idx, None);
            }
            let Ok(bytes) = crate::core::net_guard::read_response_bytes_limited(resp, 8 * 1024 * 1024).await else {
                return (idx, None);
            };
            let cached = crate::core::save_person_avatar(images_dir, &key, &bytes);
            (idx, cached)
        }))
        .buffer_unordered(6)
        .collect()
        .await;

        for (idx, cached_url) in results {
            people[idx].thumb = cached_url;
        }
        // 确保未处理且仍为远程裸路径的条目不残留无效 thumb（超过 30 人的尾项若为 TMDB 相对路径则置空）
        for p in people.iter_mut().skip(30) {
            if let Some(ref t) = p.thumb {
                if !t.starts_with("/Images/People/") && !t.starts_with("http://") && !t.starts_with("https://") {
                    p.thumb = None;
                }
            }
        }
    }
}

fn pick_best_image(
    list: &[ImageItem],
    target_lang: &str,
    rating_ratio: f64,
    prefer_no_lang: bool,
) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let max_avg = list
        .iter()
        .map(|p| {
            let a = p.vote_average.unwrap_or(5.0);
            if a <= 0.0 { 5.0 } else { a }
        })
        .fold(1.0_f64, f64::max);
    let max_count = list
        .iter()
        .map(|p| p.vote_count.unwrap_or(0))
        .max()
        .unwrap_or(1)
        .max(1) as f64;

    list.iter()
        .max_by(|a, b| {
            let sa = score_image(a, max_avg, max_count, target_lang, rating_ratio, prefer_no_lang);
            let sb = score_image(b, max_avg, max_count, target_lang, rating_ratio, prefer_no_lang);
            sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|x| x.file_path.clone())
}

fn score_image(
    img: &ImageItem,
    max_avg: f64,
    max_count: f64,
    target_lang: &str,
    rating_ratio: f64,
    prefer_no_lang: bool,
) -> f64 {
    let avg = img.vote_average.unwrap_or(0.0);
    let cnt = img.vote_count.unwrap_or(0) as f64;
    let mut score = (avg / max_avg) * rating_ratio + (cnt / max_count) * (1.0 - rating_ratio);
    let iso = img
        .iso_639_1
        .as_deref()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let is_no_lang = iso.is_empty() || iso == "xx" || iso == "none";
    if prefer_no_lang && is_no_lang {
        score += 2.0;
    }
    if !is_no_lang && iso == target_lang {
        score += 1.0;
    } else if !is_no_lang && iso != "en" {
        score -= 1.0;
    }
    score
}

fn extract_people(credits: Option<Credits>) -> Vec<PersonEntry> {
    let Some(c) = credits else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut push_unique = |name: String, role: Option<String>, person_type: &str, thumb: Option<String>| {
        let name_clean = name.trim().to_string();
        if name_clean.is_empty() {
            return;
        }
        let key = (person_type.to_string(), name_clean.to_lowercase());
        if !seen.insert(key) {
            return;
        }
        let clean_thumb = thumb
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        out.push(PersonEntry {
            name: name_clean,
            role: role.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
            person_type: person_type.to_string(),
            thumb: clean_thumb,
        });
    };

    // 对齐 Plex TheMovieDB.bundle：严格按 TMDB credits.cast 的 order 字段升序排序
    let mut sorted_cast = c.cast;
    sorted_cast.sort_by_key(|m| m.order.unwrap_or(i32::MAX));
    for cast in sorted_cast.into_iter().take(30) {
        push_unique(cast.name, cast.character, "Actor", cast.profile_path);
    }
    for crew in c.crew.into_iter() {
        match crew.job.as_deref() {
            Some("Director") => push_unique(
                crew.name,
                Some("Director".to_string()),
                "Director",
                crew.profile_path,
            ),
            Some("Writer") | Some("Screenplay") | Some("Author") => {
                push_unique(crew.name, crew.job, "Writer", crew.profile_path)
            }
            Some("Producer") => push_unique(
                crew.name,
                Some("Producer".to_string()),
                "Producer",
                crew.profile_path,
            ),
            _ => {}
        }
    }
    out
}

#[derive(Deserialize)]
struct FindResponse {
    #[serde(default)]
    movie_results: Vec<SearchHit>,
    #[serde(default)]
    tv_results: Vec<SearchHit>,
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    results: Vec<SearchHit>,
}

#[derive(Deserialize)]
struct SearchHit {
    id: i64,
    title: Option<String>,
    name: Option<String>,
    original_title: Option<String>,
    original_name: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    poster_path: Option<String>,
    popularity: Option<f64>,
}

#[derive(Deserialize)]
struct ImagesResponse {
    #[serde(default)]
    posters: Vec<ImageItem>,
    #[serde(default)]
    backdrops: Vec<ImageItem>,
}

#[derive(Deserialize)]
struct ImageItem {
    file_path: String,
    iso_639_1: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
}

#[derive(Deserialize)]
struct NamedObj {
    id: Option<i64>,
    name: String,
}

#[derive(Deserialize)]
struct ExternalIds {
    imdb_id: Option<String>,
}

#[derive(Deserialize)]
struct Credits {
    #[serde(default)]
    cast: Vec<CastEntry>,
    #[serde(default)]
    crew: Vec<CrewEntry>,
}

#[derive(Deserialize)]
struct CastEntry {
    name: String,
    character: Option<String>,
    profile_path: Option<String>,
    #[serde(default)]
    order: Option<i32>,
}

#[derive(Deserialize)]
struct CrewEntry {
    name: String,
    job: Option<String>,
    profile_path: Option<String>,
}

#[derive(Deserialize)]
struct BelongsToCollection {
    id: i64,
    name: String,
    poster_path: Option<String>,
}

#[derive(Deserialize)]
struct MovieDetail {
    id: i64,
    title: String,
    original_title: Option<String>,
    tagline: Option<String>,
    overview: Option<String>,
    release_date: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    runtime: Option<i64>,
    imdb_id: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<NamedObj>,
    #[serde(default)]
    production_companies: Vec<NamedObj>,
    credits: Option<Credits>,
    external_ids: Option<ExternalIds>,
    belongs_to_collection: Option<BelongsToCollection>,
}

#[derive(Deserialize)]
struct TvDetail {
    id: i64,
    name: String,
    original_name: Option<String>,
    overview: Option<String>,
    first_air_date: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    #[serde(default)]
    episode_run_time: Vec<i64>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default)]
    genres: Vec<NamedObj>,
    #[serde(default)]
    networks: Vec<NamedObj>,
    credits: Option<Credits>,
    external_ids: Option<ExternalIds>,
}

#[derive(Deserialize)]
struct TvSeasonDetail {
    name: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    #[serde(default)]
    episodes: Vec<TvEpisodeItem>,
}

#[derive(Deserialize)]
struct TvEpisodeItem {
    episode_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    runtime: Option<i64>,
    still_path: Option<String>,
}

#[derive(Deserialize)]
struct EpisodeGroupsListResponse {
    #[serde(default)]
    results: Vec<EpisodeGroupListItem>,
}

#[derive(Deserialize)]
struct EpisodeGroupListItem {
    id: String,
    name: String,
    description: Option<String>,
    #[serde(rename = "type")]
    group_type: i32,
    #[serde(default)]
    episode_count: i64,
    #[serde(default)]
    group_count: i64,
}

#[derive(Deserialize)]
struct EpisodeGroupDetailResponse {
    id: String,
    name: String,
    #[serde(rename = "type")]
    group_type: i32,
    #[serde(default)]
    groups: Vec<EpisodeGroupSeasonItem>,
}

#[derive(Deserialize)]
struct EpisodeGroupSeasonItem {
    name: Option<String>,
    #[serde(default)]
    order: i32,
    #[serde(default)]
    episodes: Vec<TvGroupEpisodeItem>,
}

#[derive(Deserialize)]
struct TvGroupEpisodeItem {
    episode_number: i32,
    order: Option<i32>,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    vote_average: Option<f64>,
    vote_count: Option<i64>,
    runtime: Option<i64>,
    still_path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_handles_cjk_and_ascii() {
        assert_eq!(levenshtein_distance("inception", "inception"), 0);
        assert_eq!(levenshtein_distance("inception", "inceptions"), 1);
        assert_eq!(levenshtein_distance("盗梦空间", "盗梦空间2"), 1);
    }

    #[test]
    fn image_picker_prefers_no_lang_backdrop_and_localized_poster() {
        let backdrops = vec![
            ImageItem { file_path: "/en.jpg".into(), iso_639_1: Some("en".into()), vote_average: Some(9.0), vote_count: Some(100) },
            ImageItem { file_path: "/clean.jpg".into(), iso_639_1: None, vote_average: Some(6.0), vote_count: Some(20) },
        ];
        assert_eq!(pick_best_image(&backdrops, "zh", 0.3, true).as_deref(), Some("/clean.jpg"));

        let posters = vec![
            ImageItem { file_path: "/en.jpg".into(), iso_639_1: Some("en".into()), vote_average: Some(8.0), vote_count: Some(100) },
            ImageItem { file_path: "/zh.jpg".into(), iso_639_1: Some("zh".into()), vote_average: Some(7.0), vote_count: Some(50) },
        ];
        assert_eq!(pick_best_image(&posters, "zh", 0.3, false).as_deref(), Some("/zh.jpg"));
    }

    #[test]
    fn bilingual_query_variants_split_mixed_titles() {
        assert_eq!(
            build_bilingual_query_variants("哪吒Nezha Birth of the Demon Child"),
            vec![
                "哪吒Nezha Birth of the Demon Child",
                "哪吒",
                "Nezha Birth of the Demon Child",
            ]
        );
        assert_eq!(
            build_bilingual_query_variants("流浪地球2 The Wandering Earth II"),
            vec![
                "流浪地球2 The Wandering Earth II",
                "流浪地球2",
                "The Wandering Earth II",
            ]
        );
        assert_eq!(
            build_bilingual_query_variants("Interstellar"),
            vec!["Interstellar"]
        );
        assert_eq!(
            build_bilingual_query_variants("肖申克的救赎"),
            vec!["肖申克的救赎"]
        );
    }

    #[test]
    fn extract_people_keeps_profile_path_and_deduplicates() {
        let credits = Credits {
            cast: vec![
                CastEntry {
                    name: "Carrie-Anne Moss".into(),
                    character: Some("Trinity".into()),
                    profile_path: Some("/carrie.jpg".into()),
                    order: Some(2),
                },
                CastEntry {
                    name: "Keanu Reeves".into(),
                    character: Some("Neo".into()),
                    profile_path: Some("/keanu.jpg".into()),
                    order: Some(0),
                },
                CastEntry {
                    name: "keanu reeves".into(),
                    character: Some("Duplicate".into()),
                    profile_path: None,
                    order: Some(1),
                },
            ],
            crew: vec![
                CrewEntry {
                    name: "Lana Wachowski".into(),
                    job: Some("Director".into()),
                    profile_path: Some("/lana.jpg".into()),
                },
                CrewEntry {
                    name: "Lana Wachowski".into(),
                    job: Some("Writer".into()),
                    profile_path: Some("/lana.jpg".into()),
                },
            ],
        };
        let people = extract_people(Some(credits));
        assert_eq!(people.len(), 4);
        assert_eq!(people[0].name, "Keanu Reeves");
        assert_eq!(people[0].thumb.as_deref(), Some("/keanu.jpg"));
        assert_eq!(people[1].name, "Carrie-Anne Moss");
        assert_eq!(people[2].person_type, "Director");
        assert_eq!(people[2].thumb.as_deref(), Some("/lana.jpg"));
        assert_eq!(people[3].person_type, "Writer");
    }

    #[tokio::test]
    async fn search_tv_scored_retries_without_year_when_season_year_filters_out() {
        use axum::extract::Query as AxumQuery;
        use axum::routing::get;
        use axum::{Json, Router};
        use tokio::net::TcpListener;

        let router = Router::new().route(
            "/search/tv",
            get(|AxumQuery(q): AxumQuery<HashMap<String, String>>| async move {
                if q.contains_key("first_air_date_year") {
                    return Json(serde_json::json!({ "results": [] }));
                }
                Json(serde_json::json!({
                    "results": [{
                        "id": 1429,
                        "name": "进击的巨人",
                        "original_name": "進撃の巨人",
                        "first_air_date": "2013-04-07",
                        "overview": "巨人世界"
                    }]
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = TmdbClient {
            http: Client::new(),
            image_http: Client::new(),
            has_proxy: false,
            api_base: format!("http://{addr}"),
            api_key: "test-key".to_string(),
            image_base: format!("http://{addr}/img"),
            language: "zh-CN".to_string(),
        };
        let cands = client.search_tv_scored("进击的巨人", Some(2018)).await.unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].tmdb_id, "1429");
        assert_eq!(cands[0].title, "进击的巨人");
        assert_eq!(cands[0].year, Some(2013));
    }
}
