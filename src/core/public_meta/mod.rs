use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use reqwest::Client;
use serde_json::Value;

use crate::core::tmdb::{
    build_bilingual_query_variants, levenshtein_distance, TmdbEpisodeMetadata, TmdbMetadata,
    TmdbSearchCandidate, TmdbSeasonMetadata,
};
use crate::db::{AppSettings, ImagePaths, PersonEntry};

mod models;
mod sources;
#[cfg(test)]
mod tests;
mod wiki_parser;

use models::*;
pub use wiki_parser::{parse_wikipedia_credits, WikiCreditsParsed, WikiPersonEntry};

const DEFAULT_IMDB_SUGGEST_BASE: &str = "https://v3.sg.media-imdb.com";
const DEFAULT_WIKIDATA_BASE: &str = "https://www.wikidata.org";
const DEFAULT_ZHWIKI_BASE: &str = "https://zh.wikipedia.org";
const DEFAULT_ENWIKI_BASE: &str = "https://en.wikipedia.org";
const DEFAULT_COMMONS_BASE: &str = "https://commons.wikimedia.org";
const DEFAULT_BANGUMI_BASE: &str = "https://api.bgm.tv";
const DEFAULT_TVMAZE_BASE: &str = "https://api.tvmaze.com";

/// 零配置、免 API Key 的公开多源聚合刮削器：
/// - 电影：IMDb Suggest（检索/年份/海报/国际演员头像） + Wikidata（中文片名/claims 演职员/类型/片长/头像） + 中文/英文维基（简介/演职员章节与 Infobox/人物头像） + Bangumi（动画/华语演职员高清头像补全）
/// - 剧集：TVMaze Public API（剧集/季/全集/首播日/剧照/演员头像/主创） + Wikidata/维基（中文名与简介补全） + Bangumi（头像补全）
#[derive(Clone)]
pub struct PublicMetadataClient {
    pub(super) http: Client,
    pub(super) image_http: Client,
    pub(super) has_proxy: bool,
    pub(super) language: String,
    pub(super) imdb_suggest_base: String,
    pub(super) wikidata_base: String,
    pub(super) zhwiki_base: String,
    pub(super) enwiki_base: String,
    pub(super) commons_base: String,
    pub(super) bangumi_base: String,
    pub(super) tvmaze_base: String,
}

impl PublicMetadataClient {
    pub fn from_settings(s: &AppSettings) -> Self {
        let proxy = s.http_proxy.trim();
        let ua = Some("QnapMediaHub/1.0 (https://github.com/qnap-media-hub)");
        let http = crate::core::net_guard::build_http_client(
            12,
            proxy,
            reqwest::redirect::Policy::limited(5),
            ua,
        )
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "公开元数据客户端代理无效，回退至直连（保留 12s 超时）");
            Client::builder()
                .timeout(Duration::from_secs(12))
                .user_agent("QnapMediaHub/1.0 (https://github.com/qnap-media-hub)")
                .build()
                .unwrap_or_else(|_| Client::new())
        });
        let image_http = crate::core::net_guard::build_safe_http_client(12, proxy, ua, &[])
            .unwrap_or_else(|_| {
                crate::core::net_guard::build_safe_http_client(12, "", ua, &[])
                    .unwrap_or_else(|_| Client::new())
            });
        let language = if s.language.trim().is_empty() {
            "zh-CN".to_string()
        } else {
            s.language.trim().to_string()
        };
        Self {
            http,
            image_http,
            has_proxy: !proxy.is_empty(),
            language,
            imdb_suggest_base: DEFAULT_IMDB_SUGGEST_BASE.to_string(),
            wikidata_base: DEFAULT_WIKIDATA_BASE.to_string(),
            zhwiki_base: DEFAULT_ZHWIKI_BASE.to_string(),
            enwiki_base: DEFAULT_ENWIKI_BASE.to_string(),
            commons_base: DEFAULT_COMMONS_BASE.to_string(),
            bangumi_base: DEFAULT_BANGUMI_BASE.to_string(),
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
            .user_agent("QnapMediaHub/1.0 (test)")
            .build()
            .unwrap_or_else(|_| Client::new());
        let wikidata_clean = wikidata_base.trim_end_matches('/').to_string();
        let imdb_clean = imdb_suggest_base.trim_end_matches('/').to_string();
        let zhwiki_clean = zhwiki_base.trim_end_matches('/').to_string();
        let enwiki_clean = enwiki_base.trim_end_matches('/').to_string();
        let tvmaze_clean = tvmaze_base.trim_end_matches('/').to_string();
        let image_http = crate::core::net_guard::build_safe_http_client(
            12,
            "",
            Some("QnapMediaHub/1.0 (test)"),
            &[
                &imdb_clean,
                &wikidata_clean,
                &zhwiki_clean,
                &enwiki_clean,
                &tvmaze_clean,
            ],
        )
        .unwrap_or_else(|_| Client::new());
        Self {
            http,
            image_http,
            has_proxy: false,
            language: language.to_string(),
            imdb_suggest_base: imdb_clean,
            commons_base: wikidata_clean.clone(),
            wikidata_base: wikidata_clean,
            zhwiki_base: zhwiki_clean,
            enwiki_base: enwiki_clean,
            bangumi_base: String::new(),
            tvmaze_base: tvmaze_clean,
        }
    }

    pub fn with_bangumi_base(mut self, bangumi_base: &str) -> Self {
        self.bangumi_base = bangumi_base.trim_end_matches('/').to_string();
        let allowed = self.allowed_bases();
        if let Ok(c) = crate::core::net_guard::build_safe_http_client(
            12,
            "",
            Some("QnapMediaHub/1.0 (test)"),
            &allowed,
        ) {
            self.image_http = c;
        }
        self
    }

    pub(super) fn wants_zh(&self) -> bool {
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
                .filter(is_imdb_movie)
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
                    source: Some("public".to_string()),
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
        list.sort_by_key(|a| std::cmp::Reverse(a.score));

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
        let fallback_people = matched
            .as_ref()
            .and_then(|it| it.s.as_deref())
            .map(parse_cast_summary)
            .unwrap_or_default();

        let mut overview: Option<String> = None;
        let mut premiere_date: Option<String> = None;
        let mut runtime_minutes: Option<i64> = None;
        let mut genres: Vec<String> = Vec::new();
        let mut studios: Vec<String> = Vec::new();
        let mut people: Vec<PersonEntry> = Vec::new();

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

            premiere_date = wk.premiere_date;
            runtime_minutes = wk.runtime_minutes;
            genres = wk.genres;
            studios = wk.studios;
            people = wk.people;

            // Wikidata 未录全演员或导演时，从维基百科 wikitext 演职员表与 Infobox 补全
            let actor_count = people.iter().filter(|p| p.person_type == "Actor").count();
            let has_director = people.iter().any(|p| p.person_type == "Director");
            if actor_count < 3 || !has_director {
                let mut wiki_order: Vec<(&str, &str)> = Vec::new();
                if self.wants_zh() {
                    if let Some(ref p) = wk.zhwiki_title {
                        wiki_order.push((self.zhwiki_base.as_str(), p.as_str()));
                    }
                    if let Some(ref p) = wk.enwiki_title {
                        wiki_order.push((self.enwiki_base.as_str(), p.as_str()));
                    }
                } else {
                    if let Some(ref p) = wk.enwiki_title {
                        wiki_order.push((self.enwiki_base.as_str(), p.as_str()));
                    }
                    if let Some(ref p) = wk.zhwiki_title {
                        wiki_order.push((self.zhwiki_base.as_str(), p.as_str()));
                    }
                }

                for (wiki_base, page_title) in wiki_order {
                    if let Some(wikitext) = self.fetch_wiki_wikitext(wiki_base, page_title).await {
                        let parsed = parse_wikipedia_credits(&wikitext);
                        if runtime_minutes.is_none() {
                            runtime_minutes = parsed.runtime_minutes;
                        }
                        if studios.is_empty() && !parsed.studios.is_empty() {
                            studios = parsed.studios;
                        }
                        let mut wiki_entries = parsed.people;
                        // 收集仍缺少头像的维基人物条目，批量请求一次 pageimages
                        if !wiki_entries.is_empty() {
                            self.fill_wiki_pageimages(wiki_base, &mut wiki_entries)
                                .await;
                            let converted: Vec<PersonEntry> = wiki_entries
                                .into_iter()
                                .map(|wp| wp.person)
                                .collect();
                            merge_people(&mut people, converted);
                        }
                        let now_actors = people.iter().filter(|p| p.person_type == "Actor").count();
                        let now_dir = people.iter().any(|p| p.person_type == "Director");
                        if now_actors >= 3 && now_dir {
                            break;
                        }
                    }
                }
            }
        }

        // Bangumi 官方免 Key API 补全动画/华语中文片名与演职员高清头像（严格精确片名+年份匹配）
        let title_needs_zh = self.wants_zh() && !title.chars().any(is_cjk);
        let need_bangumi = !self.bangumi_base.is_empty()
            && (title_needs_zh
                || people.iter().filter(|p| p.person_type == "Actor").count() < 3
                || people.iter().take(12).any(|p| p.thumb.is_none()));
        if need_bangumi {
            let (bgm_zh_title, bgm_people) = self
                .fetch_bangumi_enrichment(&title, original_title.as_deref(), year)
                .await;
            if title_needs_zh {
                if let Some(zh) = bgm_zh_title.filter(|z| z != &title) {
                    if original_title.is_none() {
                        original_title = Some(title.clone());
                    }
                    title = zh;
                }
            }
            merge_bangumi_credits(&mut people, bgm_people);
        }

        // 只有 Wikidata + Wikipedia + Bangumi 仍无任何 Actor 时，才回退到 IMDb Suggest 摘要字段
        if !people.iter().any(|p| p.person_type == "Actor") && !fallback_people.is_empty() {
            merge_people(&mut people, fallback_people);
        }

        // 对仍缺失头像的英文/国际演员尝试 IMDb Suggest 精确人物头像兜底
        let mut hints = vec![title.as_str()];
        if let Some(ref ot) = original_title {
            hints.push(ot.as_str());
        }
        self.fill_imdb_person_thumbs(&mut people, &hints).await;

        Ok(TmdbMetadata {
            tmdb_id: format!("imdb:{tt_id}"),
            imdb_id: Some(tt_id),
            plex_guid: None,
            title,
            original_title,
            tagline: None,
            content_rating: None,
            overview,
            premiere_date: premiere_date.or_else(|| year.map(|y| format!("{y}-01-01"))),
            year,
            rating: None,
            runtime_minutes,
            genres,
            studios,
            people,
            poster_path,
            backdrop_path: None,
            logo_path: None,
            artwork_posters: Vec::new(),
            artwork_backdrops: Vec::new(),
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
                    source: Some("public".to_string()),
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
                        source: Some("public".to_string()),
                    };
                    best_by_id.entry(tid).or_insert(cand);
                }
            }
        }

        let mut list: Vec<TmdbSearchCandidate> = best_by_id.into_values().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.score));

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
        let mut people: Vec<PersonEntry> = match self.http.get(&cast_url).send().await {
            Ok(r) if r.status().is_success() => r
                .json::<Vec<TvMazeCastRow>>()
                .await
                .unwrap_or_default()
                .into_iter()
                .take(30)
                .map(|c| PersonEntry {
                    name: c.person.name,
                    role: c.character.map(|ch| ch.name),
                    person_type: "Actor".to_string(),
                    thumb: c.person.image.and_then(|img| img.medium.or(img.original)),
                })
                .collect(),
            _ => Vec::new(),
        };

        let crew_url = format!("{}/shows/{show_id}/crew", self.tvmaze_base);
        if let Ok(r) = self.http.get(&crew_url).send().await {
            if r.status().is_success() {
                if let Ok(crew_rows) = r.json::<Vec<TvMazeCrewRow>>().await {
                    let mut crew_people: Vec<PersonEntry> = Vec::new();
                    let mut seen_crew: HashSet<(String, String)> = HashSet::new();
                    for c in crew_rows {
                        let mapped_type = match c.crew_type.as_str() {
                            "Creator" | "Director" => "Director",
                            "Writer" => "Writer",
                            "Executive Producer" | "Producer" => "Producer",
                            _ => continue,
                        };
                        let name = c.person.name.trim().to_string();
                        if name.is_empty() {
                            continue;
                        }
                        if !seen_crew.insert((mapped_type.to_string(), name.to_lowercase())) {
                            continue;
                        }
                        crew_people.push(PersonEntry {
                            name,
                            role: Some(c.crew_type),
                            person_type: mapped_type.to_string(),
                            thumb: c.person.image.and_then(|img| img.medium.or(img.original)),
                        });
                        if crew_people.len() >= 8 {
                            break;
                        }
                    }
                    merge_people(&mut people, crew_people);
                }
            }
        }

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
        let title_needs_zh = self.wants_zh() && !title.chars().any(is_cjk);
        let need_bangumi = !self.bangumi_base.is_empty()
            && (title_needs_zh
                || !people.iter().any(|p| p.person_type == "Actor")
                || people.iter().take(12).any(|p| p.thumb.is_none()));
        if need_bangumi {
            let (bgm_zh_title, bgm_people) = self
                .fetch_bangumi_enrichment(&title, original_title.as_deref(), year)
                .await;
            if title_needs_zh {
                if let Some(zh) = bgm_zh_title.filter(|z| z != &title) {
                    if original_title.is_none() {
                        original_title = Some(title.clone());
                    }
                    title = zh;
                }
            }
            merge_bangumi_credits(&mut people, bgm_people);
        }
        let studios = s
            .network
            .or(s.web_channel)
            .map(|n| vec![n.name])
            .unwrap_or_default();
        let poster_path = s.image.and_then(|img| img.original.or(img.medium));

        Ok(TmdbMetadata {
            tmdb_id: format!("tvmaze:{show_id}"),
            imdb_id,
            plex_guid: None,
            title,
            original_title,
            tagline: None,
            content_rating: None,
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
            logo_path: None,
            artwork_posters: Vec::new(),
            artwork_backdrops: Vec::new(),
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

        let season_name = sm
            .as_ref()
            .and_then(|s| s.name.clone())
            .filter(|s| !s.trim().is_empty());
        let season_overview = sm
            .as_ref()
            .and_then(|s| s.summary.as_deref())
            .map(strip_html_tags)
            .filter(|s| !s.is_empty());
        let poster_path = sm
            .and_then(|s| s.image)
            .and_then(|img| img.original.or(img.medium));
        let poster_candidates: Vec<String> = poster_path.clone().into_iter().collect();
        Ok(TmdbSeasonMetadata {
            season_number,
            name: season_name,
            overview: season_overview,
            poster_path,
            plex_guid: None,
            poster_candidates,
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
        self.cache_season_poster_with_overwrite(images_dir, season_id, poster_url, existing, false)
            .await;
    }

    pub async fn cache_season_poster_with_overwrite(
        &self,
        images_dir: &Path,
        season_id: &str,
        poster_url: &str,
        existing: &mut ImagePaths,
        force_overwrite: bool,
    ) {
        if force_overwrite || existing.primary.is_none() {
            let dst = images_dir.join(format!("{season_id}_primary.jpg"));
            if self.download_url_inner(poster_url, &dst, force_overwrite).await {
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

    fn allowed_bases(&self) -> [&str; 7] {
        [
            self.imdb_suggest_base.as_str(),
            self.wikidata_base.as_str(),
            self.zhwiki_base.as_str(),
            self.enwiki_base.as_str(),
            self.commons_base.as_str(),
            self.bangumi_base.as_str(),
            self.tvmaze_base.as_str(),
        ]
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
                if raw.starts_with("http://") || raw.starts_with("https://") {
                    Some((i, raw.to_string()))
                } else {
                    None
                }
            })
            .collect();

        if targets.is_empty() {
            return;
        }

        let results: Vec<(usize, Option<String>)> =
            stream::iter(targets.into_iter().map(|(idx, url)| async move {
                let key = crate::core::person_avatar_key(&url);
                if let Some((_p, cached_url)) =
                    crate::core::find_cached_person_avatar(images_dir, &key)
                {
                    return (idx, Some(cached_url));
                }
                let allowed = self.allowed_bases();
                let Ok(resp) = crate::core::net_guard::send_get_with_safe_redirects(
                    &self.image_http,
                    &url,
                    reqwest::header::HeaderMap::new(),
                    5,
                    &allowed,
                    self.has_proxy,
                )
                .await
                else {
                    return (idx, None);
                };
                if !resp.status().is_success() {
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
    }

    async fn download_url(&self, url: &str, dst: &Path) -> bool {
        self.download_url_inner(url, dst, false).await
    }

    async fn download_url_inner(&self, url: &str, dst: &Path, overwrite: bool) -> bool {
        if !overwrite && dst.exists() {
            return true;
        }
        let allowed = self.allowed_bases();
        let Ok(resp) = crate::core::net_guard::send_get_with_safe_redirects(
            &self.image_http,
            url,
            reqwest::header::HeaderMap::new(),
            5,
            &allowed,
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
        if bytes.is_empty() {
            return false;
        }
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(dst, &bytes).is_ok()
    }

    // ---------- 内部：IMDb Suggest / Wikidata / Wikipedia ----------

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

pub(super) fn is_cjk(c: char) -> bool {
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

pub(super) fn parse_cast_summary(s: &str) -> Vec<PersonEntry> {
    s.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|name| PersonEntry {
            name: name.to_string(),
            role: None,
            person_type: "Actor".to_string(),
            thumb: None,
        })
        .collect()
}

/// 合并演职员列表：按 `(person_type, name.to_lowercase())` 去重；
/// 同名同类型条目用非空 `role` / `thumb` 回填；演员上限 20 位，其他类型按顺序保留。
pub fn merge_people(base: &mut Vec<PersonEntry>, incoming: Vec<PersonEntry>) {
    let mut index_by_key: HashMap<(String, String), usize> = HashMap::new();
    let mut actor_count = 0usize;
    for (i, p) in base.iter().enumerate() {
        if p.person_type == "Actor" {
            actor_count += 1;
        }
        index_by_key.insert((p.person_type.clone(), p.name.to_lowercase()), i);
    }

    for inc in incoming {
        let name_clean = inc.name.trim().to_string();
        if name_clean.is_empty() {
            continue;
        }
        let key = (inc.person_type.clone(), name_clean.to_lowercase());
        if let Some(&idx) = index_by_key.get(&key) {
            if base[idx].role.is_none() && inc.role.is_some() {
                base[idx].role = inc.role;
            }
            if base[idx].thumb.is_none() && inc.thumb.is_some() {
                base[idx].thumb = inc.thumb;
            }
            continue;
        }
        if inc.person_type == "Actor" {
            if actor_count >= 30 {
                continue;
            }
            actor_count += 1;
        }
        let next_idx = base.len();
        base.push(PersonEntry {
            name: name_clean,
            role: inc.role,
            person_type: inc.person_type,
            thumb: inc.thumb,
        });
        index_by_key.insert(key, next_idx);
    }
}


/// 从 Bangumi 搜索结果中严格匹配片名（完全一致）与年份（容差 <= 1）的最佳条目 ID
pub fn pick_exact_bangumi_subject_id(
    data: &[Value],
    title: &str,
    original_title: Option<&str>,
    year: Option<i32>,
) -> Option<i64> {
    let mut targets: Vec<String> = vec![title.trim().to_lowercase()];
    if let Some(ot) = original_title.map(str::trim).filter(|s| !s.is_empty()) {
        targets.push(ot.to_lowercase());
    }

    let mut best: Option<(i32, i64)> = None;
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_lowercase();
        let name_cn = item
            .get("name_cn")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_lowercase();
        let title_match = targets.iter().any(|t| (!name.is_empty() && t == &name) || (!name_cn.is_empty() && t == &name_cn));
        if !title_match {
            continue;
        }
        let cand_year = item
            .get("date")
            .and_then(Value::as_str)
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<i32>().ok());
        let mut score = 10i32;
        if let (Some(qy), Some(cy)) = (year, cand_year) {
            let diff = (qy - cy).abs();
            if diff > 1 {
                continue;
            }
            if diff == 0 {
                score += 5;
            }
        }
        let stype = item.get("type").and_then(Value::as_i64).unwrap_or(0);
        if stype == 2 {
            score += 1;
        }
        if best.map(|(bs, _)| score > bs).unwrap_or(true) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

pub(super) fn extract_bangumi_image(images: Option<&Value>) -> Option<String> {
    let obj = images?;
    for key in ["medium", "large", "common", "grid"] {
        if let Some(u) = obj.get(key).and_then(Value::as_str) {
            let t = u.trim();
            if t.starts_with("http://") || t.starts_with("https://") {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// 将 Bangumi 演职员合并至现有列表：先按姓名回填缺失头像，再按需补足缺失演员/导演
pub fn merge_bangumi_credits(people: &mut Vec<PersonEntry>, bgm_people: Vec<PersonEntry>) {
    if bgm_people.is_empty() {
        return;
    }
    let mut thumb_by_type_name: HashMap<(String, String), String> = HashMap::new();
    let mut thumb_by_name: HashMap<String, String> = HashMap::new();
    for bp in &bgm_people {
        if let Some(ref u) = bp.thumb {
            let nl = bp.name.trim().to_lowercase();
            thumb_by_type_name
                .entry((bp.person_type.clone(), nl.clone()))
                .or_insert_with(|| u.clone());
            thumb_by_name.entry(nl).or_insert_with(|| u.clone());
        }
    }

    // 1) 为已有演职员回填缺失头像（优先同 person_type，其次同名任意职务）
    for p in people.iter_mut() {
        if p.thumb.is_some() {
            continue;
        }
        let nl = p.name.trim().to_lowercase();
        if let Some(u) = thumb_by_type_name
            .get(&(p.person_type.clone(), nl.clone()))
            .or_else(|| thumb_by_name.get(&nl))
        {
            p.thumb = Some(u.clone());
        }
    }

    // 2) 仅在 Actor < 3 时补充 Bangumi Actor；仅在缺少 Director 时补充 Bangumi Director
    let need_actors = people.iter().filter(|p| p.person_type == "Actor").count() < 3;
    let need_director = !people.iter().any(|p| p.person_type == "Director");
    let extras: Vec<PersonEntry> = bgm_people
        .into_iter()
        .filter(|bp| {
            (need_actors && bp.person_type == "Actor")
                || (need_director && bp.person_type == "Director")
        })
        .collect();
    if !extras.is_empty() {
        merge_people(people, extras);
    }
}

/// 过滤与影视演职员明显无关的维基词条描述，防止同名撞车误配头像
pub fn is_unrelated_wiki_description(desc: &str) -> bool {
    let raw = desc.trim();
    if raw.is_empty() {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    const ZH_BLOCK: &[&str] = &[
        "海洋", "水体", "自然", "地理", "河流", "城市", "省份", "国家",
        "院士", "科学家", "物理学家", "数学家", "校长", "政治家", "政治人物",
        "运动员", "足球", "篮球",
    ];
    if ZH_BLOCK.iter().any(|k| raw.contains(k)) {
        return true;
    }
    const EN_BLOCK: &[&str] = &[
        "sea", "ocean", "city", "river", "physicist", "mathematician",
        "politician", "footballer",
    ];
    EN_BLOCK.iter().any(|k| lower.contains(k))
}

