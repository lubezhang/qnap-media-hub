use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;

use crate::core::tmdb::{
    build_bilingual_query_variants, levenshtein_distance, TmdbEpisodeMetadata, TmdbMetadata,
    TmdbSearchCandidate, TmdbSeasonMetadata,
};
use crate::db::{AppSettings, ImagePaths, PersonEntry};

const DEFAULT_IMDB_SUGGEST_BASE: &str = "https://v3.sg.media-imdb.com";
const DEFAULT_WIKIDATA_BASE: &str = "https://www.wikidata.org";
const DEFAULT_ZHWIKI_BASE: &str = "https://zh.wikipedia.org";
const DEFAULT_ENWIKI_BASE: &str = "https://en.wikipedia.org";
const DEFAULT_TVMAZE_BASE: &str = "https://api.tvmaze.com";

/// 零配置、免 API Key 的公开多源聚合刮削器：
/// - 电影：IMDb Suggest（检索/年份/海报/主演） + Wikidata（中文片名/维基条目） + 中文/英文维基（简介）
/// - 剧集：TVMaze Public API（剧集/季/全集/首播日/剧照） + Wikidata/维基（中文名与简介补全）
#[derive(Clone)]
pub struct PublicMetadataClient {
    http: Client,
    language: String,
    imdb_suggest_base: String,
    wikidata_base: String,
    zhwiki_base: String,
    enwiki_base: String,
    tvmaze_base: String,
}

impl PublicMetadataClient {
    pub fn from_settings(s: &AppSettings) -> Self {
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("QnapInfuse/1.0 (https://github.com/qnap-infuse)");
        let proxy = s.http_proxy.trim();
        if !proxy.is_empty() {
            if let Ok(p) = reqwest::Proxy::all(proxy) {
                builder = builder.proxy(p);
            }
        }
        let http = builder.build().unwrap_or_else(|_| Client::new());
        let language = if s.language.trim().is_empty() {
            "zh-CN".to_string()
        } else {
            s.language.trim().to_string()
        };
        Self {
            http,
            language,
            imdb_suggest_base: DEFAULT_IMDB_SUGGEST_BASE.to_string(),
            wikidata_base: DEFAULT_WIKIDATA_BASE.to_string(),
            zhwiki_base: DEFAULT_ZHWIKI_BASE.to_string(),
            enwiki_base: DEFAULT_ENWIKI_BASE.to_string(),
            tvmaze_base: DEFAULT_TVMAZE_BASE.to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_bases(
        language: &str,
        imdb_suggest_base: &str,
        wikidata_base: &str,
        zhwiki_base: &str,
        enwiki_base: &str,
        tvmaze_base: &str,
    ) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent("QnapInfuse/1.0 (test)")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            language: language.to_string(),
            imdb_suggest_base: imdb_suggest_base.trim_end_matches('/').to_string(),
            wikidata_base: wikidata_base.trim_end_matches('/').to_string(),
            zhwiki_base: zhwiki_base.trim_end_matches('/').to_string(),
            enwiki_base: enwiki_base.trim_end_matches('/').to_string(),
            tvmaze_base: tvmaze_base.trim_end_matches('/').to_string(),
        }
    }

    fn wants_zh(&self) -> bool {
        self.language.to_ascii_lowercase().starts_with("zh")
    }

    // ---------- 电影检索与详情 ----------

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
        let mut best_by_id: HashMap<String, TmdbSearchCandidate> = HashMap::new();
        let mut last_err: Option<String> = None;

        for qv in &variants {
            let items = match self.imdb_suggest(qv).await {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let q_lower = qv.to_lowercase();
            let movie_items: Vec<ImdbSuggestItem> = items
                .into_iter()
                .filter(|it| is_imdb_movie(it))
                .collect();

            for (rank, it) in movie_items.into_iter().enumerate() {
                let tt_id = it.id;
                if !tt_id.starts_with("tt") {
                    continue;
                }
                let title = it.l.trim().to_string();
                if title.is_empty() {
                    continue;
                }
                let title_l = title.to_lowercase();
                let dist = levenshtein_distance(&title_l, &q_lower)
                    .min(levenshtein_distance(&title_l, &orig_lower));
                // 中文查询直接命中英文片名（如「哪吒」-> "Ne Zha"）时避免因跨语种编辑距离过大被丢弃
                let cross_lang = q_lower.chars().any(is_cjk) != title_l.chars().any(is_cjk);
                let mut score = if cross_lang {
                    82i32 - (6 * rank as i32)
                } else {
                    90i32 - dist as i32 - (5 * rank as i32)
                };
                if let (Some(qy), Some(ry)) = (year, it.y) {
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
                let encoded_id = format!("imdb:{tt_id}");
                let cand = TmdbSearchCandidate {
                    tmdb_id: encoded_id.clone(),
                    media_type: "movie".to_string(),
                    title,
                    original_title: None,
                    year: it.y,
                    overview: it.s.filter(|s| !s.trim().is_empty()).map(|s| format!("主演：{s}")),
                    poster_url: it.i.and_then(|img| img.image_url).map(|u| imdb_thumb_url(&u)),
                    score,
                };
                match best_by_id.get(&encoded_id) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_id.insert(encoded_id, cand);
                    }
                }
            }
        }

        if best_by_id.is_empty() {
            if let Some(err) = last_err {
                return Err(err);
            }
        }

        let mut list: Vec<TmdbSearchCandidate> = best_by_id.into_values().collect();
        list.sort_by(|a, b| b.score.cmp(&a.score));

        // 中文模式下对 Top 3 候选通过 Wikidata 补全中文片名与描述
        if self.wants_zh() {
            for cand in list.iter_mut().take(3) {
                if let Some(tt_id) = cand.tmdb_id.strip_prefix("imdb:") {
                    if let Some(wk) = self.fetch_wikidata_by_imdb(tt_id).await {
                        if let Some(zh_title) = wk.zh_title {
                            if zh_title != cand.title {
                                cand.original_title = Some(cand.title.clone());
                                cand.title = zh_title;
                            }
                        }
                        if let Some(desc) = wk.zh_desc.or(wk.en_desc) {
                            cand.overview = Some(desc);
                        }
                    }
                }
            }
        }

        Ok(list)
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
        self.fetch_movie_by_imdb(&best.tmdb_id).await.map(Some)
    }

    pub async fn fetch_movie_by_imdb(&self, raw_id: &str) -> Result<TmdbMetadata, String> {
        let tt_id = normalize_imdb_id(raw_id)?;
        let suggest_items = self.imdb_suggest(&tt_id).await.unwrap_or_default();
        let matched = suggest_items.into_iter().find(|it| it.id == tt_id);

        let mut title = matched
            .as_ref()
            .map(|it| it.l.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tt_id.clone());
        let mut original_title: Option<String> = None;
        let year = matched.as_ref().and_then(|it| it.y);
        let poster_path = matched
            .as_ref()
            .and_then(|it| it.i.as_ref())
            .and_then(|i| i.image_url.as_deref())
            .map(imdb_thumb_url);
        let people = matched
            .as_ref()
            .and_then(|it| it.s.as_deref())
            .map(parse_cast_summary)
            .unwrap_or_default();

        let mut overview: Option<String> = None;
        if let Some(wk) = self.fetch_wikidata_by_imdb(&tt_id).await {
            if self.wants_zh() {
                if let Some(zh) = wk.zh_title {
                    original_title = Some(wk.en_title.unwrap_or_else(|| title.clone()));
                    title = zh;
                } else if let Some(en) = wk.en_title {
                    title = en;
                }
            } else if let Some(en) = wk.en_title {
                title = en;
            }
            if let Some(zh_page) = wk.zhwiki_title.as_deref().filter(|_| self.wants_zh()) {
                overview = self.fetch_wiki_summary(&self.zhwiki_base, zh_page).await;
            }
            if overview.is_none() {
                if let Some(en_page) = wk.enwiki_title.as_deref() {
                    overview = self.fetch_wiki_summary(&self.enwiki_base, en_page).await;
                }
            }
            if overview.is_none() {
                overview = if self.wants_zh() {
                    wk.zh_desc.or(wk.en_desc)
                } else {
                    wk.en_desc.or(wk.zh_desc)
                };
            }
        }

        Ok(TmdbMetadata {
            tmdb_id: format!("imdb:{tt_id}"),
            imdb_id: Some(tt_id),
            title,
            original_title,
            overview,
            premiere_date: year.map(|y| format!("{y}-01-01")),
            year,
            rating: None,
            runtime_minutes: None,
            genres: Vec::new(),
            studios: Vec::new(),
            people,
            poster_path,
            backdrop_path: None,
            collection_id: None,
            collection_name: None,
            collection_poster_path: None,
        })
    }

    // ---------- 剧集检索与详情（TVMaze + Wikidata/维基） ----------

    pub async fn search_tv_scored(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchCandidate>, String> {
        let variants = build_bilingual_query_variants(query);
        if variants.is_empty() {
            return Ok(Vec::new());
        }
        let orig_lower = variants[0].to_lowercase();
        let mut best_by_id: HashMap<String, TmdbSearchCandidate> = HashMap::new();

        for qv in &variants {
            let url = format!("{}/search/shows", self.tvmaze_base);
            let Ok(resp) = self.http.get(&url).query(&[("q", qv.as_str())]).send().await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(rows) = resp.json::<Vec<TvMazeSearchRow>>().await else {
                continue;
            };
            let q_lower = qv.to_lowercase();
            for row in rows {
                let s = row.show;
                let title = s.name.trim().to_string();
                if title.is_empty() {
                    continue;
                }
                let title_l = title.to_lowercase();
                let dist = levenshtein_distance(&title_l, &q_lower)
                    .min(levenshtein_distance(&title_l, &orig_lower));
                let mut score = 90i32 - dist as i32;
                let rel_year = s
                    .premiered
                    .as_deref()
                    .and_then(|d| d.get(..4))
                    .and_then(|y| y.parse::<i32>().ok());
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
                let tid = format!("tvmaze:{}", s.id);
                let poster_url = s.image.and_then(|img| img.medium.or(img.original));
                let overview = s
                    .summary
                    .as_deref()
                    .map(strip_html_tags)
                    .filter(|t| !t.is_empty());
                let cand = TmdbSearchCandidate {
                    tmdb_id: tid.clone(),
                    media_type: "tv".to_string(),
                    title,
                    original_title: None,
                    year: rel_year,
                    overview,
                    poster_url,
                    score,
                };
                match best_by_id.get(&tid) {
                    Some(prev) if prev.score >= cand.score => {}
                    _ => {
                        best_by_id.insert(tid, cand);
                    }
                }
            }
        }

        // 若 TVMaze 无命中（例如纯中文剧名），回退 IMDb Suggest 过滤剧集
        if best_by_id.is_empty() {
            for qv in &variants {
                let Ok(items) = self.imdb_suggest(qv).await else {
                    continue;
                };
                for (rank, it) in items.into_iter().filter(is_imdb_tv).enumerate() {
                    if !it.id.starts_with("tt") {
                        continue;
                    }
                    let mut score = 80i32 - (6 * rank as i32);
                    if let (Some(qy), Some(ry)) = (year, it.y) {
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
                    let tid = format!("imdb:{}", it.id);
                    let cand = TmdbSearchCandidate {
                        tmdb_id: tid.clone(),
                        media_type: "tv".to_string(),
                        title: it.l,
                        original_title: None,
                        year: it.y,
                        overview: it.s.filter(|s| !s.trim().is_empty()).map(|s| format!("主演：{s}")),
                        poster_url: it.i.and_then(|img| img.image_url).map(|u| imdb_thumb_url(&u)),
                        score,
                    };
                    best_by_id.entry(tid).or_insert(cand);
                }
            }
        }

        let mut list: Vec<TmdbSearchCandidate> = best_by_id.into_values().collect();
        list.sort_by(|a, b| b.score.cmp(&a.score));

        if self.wants_zh() {
            for cand in list.iter_mut().take(3) {
                if let Some(tt_id) = cand.tmdb_id.strip_prefix("imdb:") {
                    if let Some(wk) = self.fetch_wikidata_by_imdb(tt_id).await {
                        if let Some(zh) = wk.zh_title {
                            cand.original_title = Some(cand.title.clone());
                            cand.title = zh;
                        }
                        if let Some(desc) = wk.zh_desc.or(wk.en_desc) {
                            cand.overview = Some(desc);
                        }
                    }
                }
            }
        }
        Ok(list)
    }

    pub async fn find_tv_by_external_id(
        &self,
        ext_id: &str,
        source: &str,
    ) -> Result<Option<String>, String> {
        let key = match source {
            "imdb_id" => "imdb",
            "tvdb_id" => "thetvdb",
            _ => return Ok(None),
        };
        let url = format!("{}/lookup/shows", self.tvmaze_base);
        let resp = self
            .http
            .get(&url)
            .query(&[(key, ext_id.trim())])
            .send()
            .await
            .map_err(|e| format!("TVMaze 反查失败: {e}"))?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Ok(None);
        }
        let show: TvMazeShow = resp
            .json()
            .await
            .map_err(|e| format!("TVMaze JSON 解析失败: {e}"))?;
        Ok(Some(format!("tvmaze:{}", show.id)))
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

    pub async fn fetch_tv_by_id(&self, raw_id: &str) -> Result<TmdbMetadata, String> {
        let trimmed = raw_id.trim();
        let tvmaze_id = if let Some(rest) = trimmed.strip_prefix("tvmaze:") {
            Some(rest.to_string())
        } else if let Some(rest) = trimmed.strip_prefix("imdb:") {
            self.find_tv_by_external_id(rest, "imdb_id")
                .await
                .ok()
                .flatten()
                .and_then(|s| s.strip_prefix("tvmaze:").map(str::to_string))
        } else if trimmed.starts_with("tt") {
            self.find_tv_by_external_id(trimmed, "imdb_id")
                .await
                .ok()
                .flatten()
                .and_then(|s| s.strip_prefix("tvmaze:").map(str::to_string))
        } else if trimmed.bytes().all(|b| b.is_ascii_digit()) {
            Some(trimmed.to_string())
        } else {
            None
        };

        let Some(show_id) = tvmaze_id else {
            // 未在 TVMaze 命中，回退 IMDb Suggest + Wikidata
            return self.fetch_movie_by_imdb(trimmed).await;
        };

        let show_url = format!("{}/shows/{show_id}", self.tvmaze_base);
        let s: TvMazeShow = self
            .http
            .get(&show_url)
            .send()
            .await
            .map_err(|e| format!("TVMaze 获取剧集失败: {e}"))?
            .error_for_status()
            .map_err(|e| format!("TVMaze HTTP 错误: {e}"))?
            .json()
            .await
            .map_err(|e| format!("TVMaze JSON 解析失败: {e}"))?;

        let cast_url = format!("{}/shows/{show_id}/cast", self.tvmaze_base);
        let people: Vec<PersonEntry> = match self.http.get(&cast_url).send().await {
            Ok(r) if r.status().is_success() => r
                .json::<Vec<TvMazeCastRow>>()
                .await
                .unwrap_or_default()
                .into_iter()
                .take(15)
                .map(|c| PersonEntry {
                    name: c.person.name,
                    role: c.character.map(|ch| ch.name),
                    person_type: "Actor".to_string(),
                })
                .collect(),
            _ => Vec::new(),
        };

        let imdb_id = s.externals.and_then(|e| e.imdb).filter(|x| !x.is_empty());
        let mut title = s.name;
        let mut original_title = None;
        let mut overview = s
            .summary
            .as_deref()
            .map(strip_html_tags)
            .filter(|t| !t.is_empty());

        if self.wants_zh() {
            if let Some(ref tt) = imdb_id {
                if let Some(wk) = self.fetch_wikidata_by_imdb(tt).await {
                    if let Some(zh) = wk.zh_title {
                        if zh != title {
                            original_title = Some(title.clone());
                            title = zh;
                        }
                    }
                    if let Some(zh_page) = wk.zhwiki_title.as_deref() {
                        if let Some(sum) = self.fetch_wiki_summary(&self.zhwiki_base, zh_page).await {
                            overview = Some(sum);
                        }
                    }
                }
            }
        }

        let year = s
            .premiered
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<i32>().ok());
        let studios = s
            .network
            .or(s.web_channel)
            .map(|n| vec![n.name])
            .unwrap_or_default();
        let poster_path = s.image.and_then(|img| img.original.or(img.medium));

        Ok(TmdbMetadata {
            tmdb_id: format!("tvmaze:{show_id}"),
            imdb_id,
            title,
            original_title,
            overview,
            premiere_date: s.premiered,
            year,
            rating: s.rating.and_then(|r| r.average),
            runtime_minutes: s.average_runtime.or(s.runtime),
            genres: s.genres,
            studios,
            people,
            poster_path,
            backdrop_path: None,
            collection_id: None,
            collection_name: None,
            collection_poster_path: None,
        })
    }

    pub async fn fetch_tv_season(
        &self,
        raw_id: &str,
        season_number: i32,
    ) -> Result<TmdbSeasonMetadata, String> {
        let Some(show_id) = raw_id.trim().strip_prefix("tvmaze:") else {
            return Err("非 TVMaze 剧集 ID".to_string());
        };

        let seasons_url = format!("{}/shows/{show_id}/seasons", self.tvmaze_base);
        let seasons: Vec<TvMazeSeason> = match self.http.get(&seasons_url).send().await {
            Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
            _ => Vec::new(),
        };
        let sm = seasons.into_iter().find(|s| s.number == season_number);

        let eps_url = format!("{}/shows/{show_id}/episodes", self.tvmaze_base);
        let all_eps: Vec<TvMazeEpisode> = self
            .http
            .get(&eps_url)
            .send()
            .await
            .map_err(|e| format!("TVMaze 获取分集失败: {e}"))?
            .error_for_status()
            .map_err(|e| format!("TVMaze HTTP 错误: {e}"))?
            .json()
            .await
            .map_err(|e| format!("TVMaze 分集 JSON 解析失败: {e}"))?;

        let episodes = all_eps
            .into_iter()
            .filter(|e| e.season == season_number)
            .map(|e| TmdbEpisodeMetadata {
                episode_number: e.number.unwrap_or(0),
                name: e.name.filter(|s| !s.trim().is_empty()),
                overview: e
                    .summary
                    .as_deref()
                    .map(strip_html_tags)
                    .filter(|s| !s.is_empty()),
                air_date: e.airdate.filter(|s| !s.trim().is_empty()),
                rating: e.rating.and_then(|r| r.average),
                runtime_minutes: e.runtime,
                still_path: e.image.and_then(|img| img.original.or(img.medium)),
            })
            .collect();

        Ok(TmdbSeasonMetadata {
            season_number,
            name: sm
                .as_ref()
                .and_then(|s| s.name.clone())
                .filter(|s| !s.trim().is_empty()),
            overview: sm
                .as_ref()
                .and_then(|s| s.summary.as_deref())
                .map(strip_html_tags)
                .filter(|s| !s.is_empty()),
            poster_path: sm
                .and_then(|s| s.image)
                .and_then(|img| img.original.or(img.medium)),
            episodes,
        })
    }

    // ---------- 公共图片缓存 ----------

    pub async fn cache_images(
        &self,
        images_dir: &Path,
        item_id: &str,
        poster_url: Option<&str>,
        backdrop_url: Option<&str>,
        existing: &mut ImagePaths,
    ) {
        if existing.primary.is_none() {
            if let Some(u) = poster_url {
                let dst = images_dir.join(format!("{item_id}_primary.jpg"));
                if self.download_url(u, &dst).await {
                    existing.primary = Some(dst.to_string_lossy().to_string());
                }
            }
        }
        if existing.backdrop.is_none() {
            if let Some(u) = backdrop_url {
                let dst = images_dir.join(format!("{item_id}_backdrop.jpg"));
                if self.download_url(u, &dst).await {
                    existing.backdrop = Some(dst.to_string_lossy().to_string());
                }
            }
        }
    }

    pub async fn cache_season_poster(
        &self,
        images_dir: &Path,
        season_id: &str,
        poster_url: &str,
        existing: &mut ImagePaths,
    ) {
        if existing.primary.is_none() {
            let dst = images_dir.join(format!("{season_id}_primary.jpg"));
            if self.download_url(poster_url, &dst).await {
                existing.primary = Some(dst.to_string_lossy().to_string());
            }
        }
    }

    pub async fn cache_still_image(
        &self,
        images_dir: &Path,
        episode_id: &str,
        still_url: &str,
        existing: &mut ImagePaths,
    ) {
        if existing.primary.is_none() {
            let dst = images_dir.join(format!("{episode_id}_primary.jpg"));
            if self.download_url(still_url, &dst).await {
                existing.primary = Some(dst.to_string_lossy().to_string());
            }
        }
    }

    async fn download_url(&self, url: &str, dst: &Path) -> bool {
        if dst.exists() {
            return true;
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return false;
        }
        let Ok(resp) = self.http.get(url).send().await else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(bytes) = resp.bytes().await else {
            return false;
        };
        if bytes.is_empty() {
            return false;
        }
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(dst, &bytes).is_ok()
    }

    // ---------- 内部：IMDb Suggest / Wikidata / Wikipedia ----------

    async fn imdb_suggest(&self, term: &str) -> Result<Vec<ImdbSuggestItem>, String> {
        let encoded = urlencoding::encode(term.trim());
        let url = format!("{}/suggestion/x/{encoded}.json", self.imdb_suggest_base);
        let resp: ImdbSuggestResponse = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("公开片源搜索失败: {e}"))?
            .error_for_status()
            .map_err(|e| format!("公开片源 HTTP 错误: {e}"))?
            .json()
            .await
            .map_err(|e| format!("公开片源 JSON 解析失败: {e}"))?;
        Ok(resp.d)
    }

    async fn fetch_wikidata_by_imdb(&self, imdb_id: &str) -> Option<WikidataInfo> {
        let api = format!("{}/w/api.php", self.wikidata_base);
        let sr = format!("haswbstatement:P345={imdb_id}");
        let search_resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "query"),
                ("list", "search"),
                ("srsearch", sr.as_str()),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        let search_json: WikidataSearchResp = search_resp.json().await.ok()?;
        let qid = search_json.query?.search.first()?.title.clone();

        let ent_resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "wbgetentities"),
                ("ids", qid.as_str()),
                ("props", "labels|descriptions|sitelinks"),
                ("languages", "zh-cn|zh-hans|zh|en"),
                ("sitefilter", "zhwiki|enwiki"),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        let ent_json: WikidataEntitiesResp = ent_resp.json().await.ok()?;
        let ent = ent_json.entities.get(&qid)?;

        let pick_label = |langs: &[&str]| -> Option<String> {
            langs.iter().find_map(|l| {
                ent.labels
                    .as_ref()
                    .and_then(|m| m.get(*l))
                    .map(|v| v.value.clone())
                    .filter(|s| !s.trim().is_empty())
            })
        };
        let pick_desc = |langs: &[&str]| -> Option<String> {
            langs.iter().find_map(|l| {
                ent.descriptions
                    .as_ref()
                    .and_then(|m| m.get(*l))
                    .map(|v| v.value.clone())
                    .filter(|s| !s.trim().is_empty())
            })
        };
        let zhwiki_title = ent
            .sitelinks
            .as_ref()
            .and_then(|m| m.get("zhwiki"))
            .map(|s| s.title.clone());
        let enwiki_title = ent
            .sitelinks
            .as_ref()
            .and_then(|m| m.get("enwiki"))
            .map(|s| s.title.clone());

        Some(WikidataInfo {
            zh_title: pick_label(&["zh-cn", "zh-hans", "zh"]),
            en_title: pick_label(&["en"]),
            zh_desc: pick_desc(&["zh-cn", "zh-hans", "zh"]),
            en_desc: pick_desc(&["en"]),
            zhwiki_title,
            enwiki_title,
        })
    }

    async fn fetch_wiki_summary(&self, wiki_base: &str, page_title: &str) -> Option<String> {
        let normalized = page_title.replace(' ', "_");
        let encoded = urlencoding::encode(&normalized);
        let url = format!("{wiki_base}/api/rest_v1/page/summary/{encoded}");
        let resp = self.http.get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let s: WikiSummaryResp = resp.json().await.ok()?;
        s.extract.filter(|t| !t.trim().is_empty())
    }
}

pub fn normalize_imdb_id(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let stripped = s.strip_prefix("imdb:").unwrap_or(s);
    if stripped.starts_with("tt") && stripped.len() >= 7 {
        Ok(stripped.to_string())
    } else {
        Err(format!("无效的公开片源 ID: {raw}"))
    }
}

pub fn is_public_id(raw: &str) -> bool {
    let s = raw.trim();
    s.starts_with("imdb:") || s.starts_with("tvmaze:") || s.starts_with("tt")
}

pub fn imdb_thumb_url(raw: &str) -> String {
    if let Some(prefix) = raw.strip_suffix("._V1_.jpg") {
        format!("{prefix}._V1_UX500_.jpg")
    } else {
        raw.to_string()
    }
}

pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for c in input.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7af}'
    )
}

fn is_imdb_movie(it: &ImdbSuggestItem) -> bool {
    if let Some(qid) = it.qid.as_deref() {
        return matches!(qid, "movie" | "tvMovie" | "short" | "video");
    }
    it.q.as_deref()
        .map(|q| {
            let ql = q.to_ascii_lowercase();
            ql.contains("feature") || ql.contains("film") || ql.contains("movie")
        })
        .unwrap_or(false)
}

fn is_imdb_tv(it: &ImdbSuggestItem) -> bool {
    if let Some(qid) = it.qid.as_deref() {
        return matches!(qid, "tvSeries" | "tvMiniSeries" | "tvSpecial");
    }
    it.q.as_deref()
        .map(|q| q.to_ascii_lowercase().contains("tv series"))
        .unwrap_or(false)
}

fn parse_cast_summary(s: &str) -> Vec<PersonEntry> {
    s.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|name| PersonEntry {
            name: name.to_string(),
            role: None,
            person_type: "Actor".to_string(),
        })
        .collect()
}

struct WikidataInfo {
    zh_title: Option<String>,
    en_title: Option<String>,
    zh_desc: Option<String>,
    en_desc: Option<String>,
    zhwiki_title: Option<String>,
    enwiki_title: Option<String>,
}

#[derive(Deserialize)]
struct ImdbSuggestResponse {
    #[serde(default)]
    d: Vec<ImdbSuggestItem>,
}

#[derive(Deserialize)]
struct ImdbSuggestItem {
    id: String,
    #[serde(default)]
    l: String,
    q: Option<String>,
    qid: Option<String>,
    y: Option<i32>,
    s: Option<String>,
    i: Option<ImdbSuggestImg>,
}

#[derive(Deserialize)]
struct ImdbSuggestImg {
    #[serde(rename = "imageUrl")]
    image_url: Option<String>,
}

#[derive(Deserialize)]
struct WikidataSearchResp {
    query: Option<WikidataSearchQuery>,
}

#[derive(Deserialize)]
struct WikidataSearchQuery {
    #[serde(default)]
    search: Vec<WikidataSearchHit>,
}

#[derive(Deserialize)]
struct WikidataSearchHit {
    title: String,
}

#[derive(Deserialize)]
struct WikidataEntitiesResp {
    #[serde(default)]
    entities: HashMap<String, WikidataEntity>,
}

#[derive(Deserialize)]
struct WikidataEntity {
    labels: Option<HashMap<String, WikidataLangVal>>,
    descriptions: Option<HashMap<String, WikidataLangVal>>,
    sitelinks: Option<HashMap<String, WikidataSitelink>>,
}

#[derive(Deserialize)]
struct WikidataLangVal {
    value: String,
}

#[derive(Deserialize)]
struct WikidataSitelink {
    title: String,
}

#[derive(Deserialize)]
struct WikiSummaryResp {
    extract: Option<String>,
}

#[derive(Deserialize)]
struct TvMazeSearchRow {
    show: TvMazeShow,
}

#[derive(Deserialize)]
struct TvMazeShow {
    id: i64,
    name: String,
    #[serde(default)]
    genres: Vec<String>,
    runtime: Option<i64>,
    #[serde(rename = "averageRuntime")]
    average_runtime: Option<i64>,
    premiered: Option<String>,
    rating: Option<TvMazeRating>,
    network: Option<TvMazeNetwork>,
    #[serde(rename = "webChannel")]
    web_channel: Option<TvMazeNetwork>,
    externals: Option<TvMazeExternals>,
    image: Option<TvMazeImage>,
    summary: Option<String>,
}

#[derive(Deserialize)]
struct TvMazeRating {
    average: Option<f64>,
}

#[derive(Deserialize)]
struct TvMazeNetwork {
    name: String,
}

#[derive(Deserialize)]
struct TvMazeExternals {
    imdb: Option<String>,
}

#[derive(Deserialize)]
struct TvMazeImage {
    medium: Option<String>,
    original: Option<String>,
}

#[derive(Deserialize)]
struct TvMazeCastRow {
    person: TvMazeNamed,
    character: Option<TvMazeNamed>,
}

#[derive(Deserialize)]
struct TvMazeNamed {
    name: String,
}

#[derive(Deserialize)]
struct TvMazeSeason {
    number: i32,
    name: Option<String>,
    summary: Option<String>,
    image: Option<TvMazeImage>,
}

#[derive(Deserialize)]
struct TvMazeEpisode {
    season: i32,
    number: Option<i32>,
    name: Option<String>,
    airdate: Option<String>,
    runtime: Option<i64>,
    rating: Option<TvMazeRating>,
    summary: Option<String>,
    image: Option<TvMazeImage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html_and_entities() {
        assert_eq!(
            strip_html_tags("<p><b>Walter</b> &amp; Jesse&#39;s story.</p>"),
            "Walter & Jesse's story."
        );
    }

    #[test]
    fn rewrites_imdb_poster_thumb() {
        assert_eq!(
            imdb_thumb_url("https://m.media-amazon.com/images/M/abc._V1_.jpg"),
            "https://m.media-amazon.com/images/M/abc._V1_UX500_.jpg"
        );
    }

    #[test]
    fn identifies_public_ids() {
        assert!(is_public_id("imdb:tt10627720"));
        assert!(is_public_id("tvmaze:169"));
        assert!(is_public_id("tt0133093"));
        assert!(!is_public_id("27205"));
        assert_eq!(normalize_imdb_id("imdb:tt10627720").unwrap(), "tt10627720");
    }
}
