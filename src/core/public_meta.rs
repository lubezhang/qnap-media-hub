use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;

use crate::core::tmdb::{
    build_bilingual_query_variants, levenshtein_distance, TmdbEpisodeMetadata, TmdbMetadata,
    TmdbSearchCandidate, TmdbSeasonMetadata,
};
use crate::db::{AppSettings, ImagePaths, PersonEntry};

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
    http: Client,
    language: String,
    imdb_suggest_base: String,
    wikidata_base: String,
    zhwiki_base: String,
    enwiki_base: String,
    commons_base: String,
    bangumi_base: String,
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
            .user_agent("QnapInfuse/1.0 (test)")
            .build()
            .unwrap_or_else(|_| Client::new());
        let wikidata_clean = wikidata_base.trim_end_matches('/').to_string();
        Self {
            http,
            language: language.to_string(),
            imdb_suggest_base: imdb_suggest_base.trim_end_matches('/').to_string(),
            commons_base: wikidata_clean.clone(),
            wikidata_base: wikidata_clean,
            zhwiki_base: zhwiki_base.trim_end_matches('/').to_string(),
            enwiki_base: enwiki_base.trim_end_matches('/').to_string(),
            bangumi_base: String::new(),
            tvmaze_base: tvmaze_base.trim_end_matches('/').to_string(),
        }
    }

    pub fn with_commons_base(mut self, commons_base: &str) -> Self {
        self.commons_base = commons_base.trim_end_matches('/').to_string();
        self
    }

    pub fn with_bangumi_base(mut self, bangumi_base: &str) -> Self {
        self.bangumi_base = bangumi_base.trim_end_matches('/').to_string();
        self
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

        // Bangumi 官方免 Key API 补全动画/华语演职员高清头像（严格精确片名+年份匹配）
        let need_bangumi = !self.bangumi_base.is_empty()
            && (people.iter().filter(|p| p.person_type == "Actor").count() < 3
                || people.iter().take(12).any(|p| p.thumb.is_none()));
        if need_bangumi {
            let bgm_people = self
                .fetch_bangumi_credits(&title, original_title.as_deref(), year)
                .await;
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
        let need_bangumi = !self.bangumi_base.is_empty()
            && (!people.iter().any(|p| p.person_type == "Actor")
                || people.iter().take(12).any(|p| p.thumb.is_none()));
        if need_bangumi {
            let bgm_people = self
                .fetch_bangumi_credits(&title, original_title.as_deref(), year)
                .await;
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
                let Ok(resp) = self.http.get(&url).send().await else {
                    return (idx, None);
                };
                if !resp.status().is_success() {
                    return (idx, None);
                }
                let Ok(bytes) = resp.bytes().await else {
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
                ("props", "labels|descriptions|sitelinks|claims"),
                ("languages", "zh-cn|zh-hans|zh|en"),
                ("sitefilter", "zhwiki|enwiki"),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        let ent_json: Value = ent_resp.json().await.ok()?;
        let ent = ent_json.get("entities")?.get(&qid)?;

        let pick_label_from = |obj: &Value, langs: &[&str]| -> Option<String> {
            let labels = obj.get("labels")?;
            langs.iter().find_map(|l| {
                labels
                    .get(*l)
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        let pick_desc_from = |obj: &Value, langs: &[&str]| -> Option<String> {
            let descs = obj.get("descriptions")?;
            langs.iter().find_map(|l| {
                descs
                    .get(*l)
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        let zhwiki_title = ent
            .pointer("/sitelinks/zhwiki/title")
            .and_then(Value::as_str)
            .map(str::to_string);
        let enwiki_title = ent
            .pointer("/sitelinks/enwiki/title")
            .and_then(Value::as_str)
            .map(str::to_string);

        // 提取 Wikidata claims 中的演职员、类型、制片商、片长、首映日
        let mut people_refs: Vec<(&'static str, String, Option<String>)> = Vec::new();
        let mut genre_qids: Vec<String> = Vec::new();
        let mut studio_qids: Vec<String> = Vec::new();
        let mut runtime_minutes: Option<i64> = None;
        let mut premiere_date: Option<String> = None;

        if let Some(claims) = ent.get("claims") {
            let collect_people = |prop: &str, ptype: &'static str, limit: usize, out: &mut Vec<(&'static str, String, Option<String>)>| {
                if let Some(arr) = claims.get(prop).and_then(Value::as_array) {
                    let mut count = 0usize;
                    for stmt in arr {
                        if count >= limit {
                            break;
                        }
                        let Some(pid) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) else {
                            continue;
                        };
                        let role_qid = stmt
                            .pointer("/qualifiers/P453/0/datavalue/value/id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        out.push((ptype, pid.to_string(), role_qid));
                        count += 1;
                    }
                }
            };

            collect_people("P57", "Director", 5, &mut people_refs);
            collect_people("P58", "Writer", 5, &mut people_refs);
            // 演员 P161 与配音 P725 合计上限 30
            let before_cast = people_refs.len();
            collect_people("P161", "Actor", 30, &mut people_refs);
            let remaining = 30usize.saturating_sub(people_refs.len() - before_cast);
            if remaining > 0 {
                collect_people("P725", "Actor", remaining, &mut people_refs);
            }
            collect_people("P162", "Producer", 3, &mut people_refs);

            if let Some(arr) = claims.get("P136").and_then(Value::as_array) {
                for stmt in arr.iter().take(6) {
                    if let Some(id) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) {
                        genre_qids.push(id.to_string());
                    }
                }
            }
            if let Some(arr) = claims.get("P272").and_then(Value::as_array) {
                for stmt in arr.iter().take(4) {
                    if let Some(id) = stmt.pointer("/mainsnak/datavalue/value/id").and_then(Value::as_str) {
                        studio_qids.push(id.to_string());
                    }
                }
            }
            if let Some(arr) = claims.get("P2047").and_then(Value::as_array) {
                for stmt in arr {
                    let Some(val) = stmt.pointer("/mainsnak/datavalue/value") else { continue };
                    let Some(amount_s) = val.get("amount").and_then(Value::as_str) else { continue };
                    let Ok(num) = amount_s.trim().trim_start_matches('+').parse::<f64>() else { continue };
                    if num <= 0.0 { continue; }
                    let unit = val.get("unit").and_then(Value::as_str).unwrap_or("");
                    if unit.ends_with("/Q7727") || unit == "Q7727" {
                        runtime_minutes = Some(num.round() as i64);
                        break;
                    } else if unit.ends_with("/Q11574") || unit == "Q11574" {
                        runtime_minutes = Some((num / 60.0).round() as i64);
                        break;
                    } else if num <= 600.0 {
                        runtime_minutes = Some(num.round() as i64);
                        break;
                    }
                }
            }
            if let Some(arr) = claims.get("P577").and_then(Value::as_array) {
                let mut dates: Vec<String> = Vec::new();
                for stmt in arr {
                    if let Some(t) = stmt.pointer("/mainsnak/datavalue/value/time").and_then(Value::as_str) {
                        // 形如 "+2019-07-26T00:00:00Z"
                        let cleaned = t.trim_start_matches('+');
                        if cleaned.len() >= 10 {
                            let d = &cleaned[..10];
                            if !d.ends_with("-00-00") && !d.ends_with("-00") {
                                dates.push(d.to_string());
                            }
                        }
                    }
                }
                dates.sort();
                premiere_date = dates.into_iter().next();
            }
        }

        // 汇总所有待解析 QID（人物、角色、类型、制片商），分批 <= 50 调 wbgetentities
        let mut all_qids: Vec<String> = Vec::new();
        let mut seen_qids: HashSet<String> = HashSet::new();
        let mut push_qid = |id: &str| {
            if seen_qids.insert(id.to_string()) {
                all_qids.push(id.to_string());
            }
        };
        for (_, pid, rq) in &people_refs {
            push_qid(pid);
            if let Some(ref r) = rq {
                push_qid(r);
            }
        }
        for g in &genre_qids {
            push_qid(g);
        }
        for s in &studio_qids {
            push_qid(s);
        }

        let resolved = self.fetch_wikidata_entities_map(&all_qids).await;
        let preferred_langs: &[&str] = if self.wants_zh() {
            &["zh-cn", "zh-hans", "zh", "en"]
        } else {
            &["en", "zh-cn", "zh-hans", "zh"]
        };

        let mut people: Vec<PersonEntry> = Vec::new();
        let mut seen_people: HashSet<(String, String)> = HashSet::new();
        for (ptype, pid, rq) in people_refs {
            let Some((name, img_file)) = resolved.get(&pid) else {
                continue;
            };
            if name.trim().is_empty() {
                continue;
            }
            if !seen_people.insert((ptype.to_string(), name.to_lowercase())) {
                continue;
            }
            let role = rq
                .as_deref()
                .and_then(|r| resolved.get(r))
                .map(|(rn, _)| rn.clone())
                .filter(|s| !s.trim().is_empty());
            let thumb = img_file.as_deref().map(|f| {
                format!(
                    "{}/wiki/Special:FilePath/{}?width=300",
                    self.commons_base,
                    urlencoding::encode(f)
                )
            });
            people.push(PersonEntry {
                name: name.clone(),
                role,
                person_type: ptype.to_string(),
                thumb,
            });
        }
        // 确保按首选语言解析（resolved 已按 preferred_langs 选好）
        let _ = preferred_langs;

        let genres: Vec<String> = genre_qids
            .into_iter()
            .filter_map(|g| resolved.get(&g).map(|(n, _)| n.clone()))
            .filter(|s| !s.trim().is_empty())
            .collect();
        let studios: Vec<String> = studio_qids
            .into_iter()
            .filter_map(|s| resolved.get(&s).map(|(n, _)| n.clone()))
            .filter(|s| !s.trim().is_empty())
            .collect();

        Some(WikidataInfo {
            zh_title: pick_label_from(ent, &["zh-cn", "zh-hans", "zh"]),
            en_title: pick_label_from(ent, &["en"]),
            zh_desc: pick_desc_from(ent, &["zh-cn", "zh-hans", "zh"]),
            en_desc: pick_desc_from(ent, &["en"]),
            zhwiki_title,
            enwiki_title,
            premiere_date,
            runtime_minutes,
            genres,
            studios,
            people,
        })
    }

    async fn fetch_wikidata_entities_map(
        &self,
        qids: &[String],
    ) -> HashMap<String, (String, Option<String>)> {
        let mut out: HashMap<String, (String, Option<String>)> = HashMap::new();
        if qids.is_empty() {
            return out;
        }
        let api = format!("{}/w/api.php", self.wikidata_base);
        let langs: &[&str] = if self.wants_zh() {
            &["zh-cn", "zh-hans", "zh", "en"]
        } else {
            &["en", "zh-cn", "zh-hans", "zh"]
        };

        for chunk in qids.chunks(50) {
            let joined = chunk.join("|");
            let Ok(resp) = self
                .http
                .get(&api)
                .query(&[
                    ("action", "wbgetentities"),
                    ("ids", joined.as_str()),
                    ("props", "labels|claims"),
                    ("languages", "zh-cn|zh-hans|zh|en"),
                    ("format", "json"),
                ])
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(json) = resp.json::<Value>().await else {
                continue;
            };
            let Some(entities) = json.get("entities").and_then(Value::as_object) else {
                continue;
            };
            for (id, obj) in entities {
                let name = obj.get("labels").and_then(|labels| {
                    langs.iter().find_map(|l| {
                        labels
                            .get(*l)
                            .and_then(|v| v.get("value"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                });
                let Some(name) = name else { continue };
                let p18_file = obj
                    .pointer("/claims/P18/0/mainsnak/datavalue/value")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.insert(id.clone(), (name, p18_file));
            }
        }
        out
    }

    async fn fetch_wiki_wikitext(&self, wiki_base: &str, page_title: &str) -> Option<String> {
        let api = format!("{wiki_base}/w/api.php");
        let resp = self
            .http
            .get(&api)
            .query(&[
                ("action", "query"),
                ("prop", "revisions"),
                ("rvprop", "content"),
                ("rvslots", "main"),
                ("redirects", "1"),
                ("titles", page_title),
                ("format", "json"),
            ])
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let json: Value = resp.json().await.ok()?;
        let pages = json.pointer("/query/pages")?.as_object()?;
        for page in pages.values() {
            if let Some(content) = page
                .pointer("/revisions/0/slots/main/*")
                .or_else(|| page.pointer("/revisions/0/slots/main/content"))
                .or_else(|| page.pointer("/revisions/0/*"))
                .and_then(Value::as_str)
            {
                if !content.trim().is_empty() {
                    return Some(content.to_string());
                }
            }
        }
        None
    }

    async fn fill_wiki_pageimages(&self, wiki_base: &str, entries: &mut [WikiPersonEntry]) {
        let mut title_to_indices: HashMap<String, Vec<usize>> = HashMap::new();
        let mut titles: Vec<String> = Vec::new();

        // 仅查询显式带有维基词条链接的人物，严禁用无链接裸姓名匹配无关同名页面
        for (idx, item) in entries.iter().enumerate().take(30) {
            if item.person.thumb.is_some() {
                continue;
            }
            let Some(raw_title) = item.wiki_title.as_deref() else {
                continue;
            };
            let title = raw_title.trim();
            if title.is_empty() {
                continue;
            }
            let e = title_to_indices.entry(title.to_string()).or_default();
            if e.is_empty() {
                titles.push(title.to_string());
            }
            e.push(idx);
        }
        if titles.is_empty() {
            return;
        }

        let api = format!("{wiki_base}/w/api.php");
        for chunk in titles.chunks(50) {
            let joined = chunk.join("|");
            let Ok(resp) = self
                .http
                .get(&api)
                .query(&[
                    ("action", "query"),
                    ("prop", "pageimages|description"),
                    ("pithumbsize", "300"),
                    ("redirects", "1"),
                    ("titles", joined.as_str()),
                    ("format", "json"),
                ])
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(json) = resp.json::<Value>().await else {
                continue;
            };

            // 构建 from -> to 规范化与重定向映射，支持多跳回溯
            let mut alias_map: HashMap<String, String> = HashMap::new();
            for arr_path in ["/query/normalized", "/query/redirects"] {
                if let Some(arr) = json.pointer(arr_path).and_then(Value::as_array) {
                    for pair in arr {
                        if let (Some(f), Some(t)) = (
                            pair.get("from").and_then(Value::as_str),
                            pair.get("to").and_then(Value::as_str),
                        ) {
                            alias_map.insert(f.to_string(), t.to_string());
                        }
                    }
                }
            }

            let mut page_thumbs: HashMap<String, String> = HashMap::new();
            if let Some(pages) = json.pointer("/query/pages").and_then(Value::as_object) {
                for page in pages.values() {
                    let Some(t) = page.get("title").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(desc) = page.get("description").and_then(Value::as_str) {
                        if is_unrelated_wiki_description(desc) {
                            continue;
                        }
                    }
                    if let Some(src) = page.pointer("/thumbnail/source").and_then(Value::as_str) {
                        if !src.trim().is_empty() {
                            page_thumbs.insert(t.to_string(), src.to_string());
                        }
                    }
                }
            }

            for orig_title in chunk {
                let mut cur = orig_title.clone();
                for _ in 0..4 {
                    if let Some(next) = alias_map.get(&cur) {
                        cur = next.clone();
                    } else {
                        break;
                    }
                }
                let thumb = page_thumbs
                    .get(&cur)
                    .or_else(|| page_thumbs.get(orig_title));
                if let Some(url) = thumb {
                    if let Some(idxs) = title_to_indices.get(orig_title) {
                        for &i in idxs {
                            if entries[i].person.thumb.is_none() {
                                entries[i].person.thumb = Some(url.clone());
                            }
                        }
                    }
                }
            }
        }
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

    // ---------- Bangumi 官方开放 API（免 Key，补全动画/华语演职员高清头像） ----------

    async fn fetch_bangumi_credits(
        &self,
        title: &str,
        original_title: Option<&str>,
        year: Option<i32>,
    ) -> Vec<PersonEntry> {
        let base = self.bangumi_base.trim();
        if base.is_empty() || title.trim().is_empty() {
            return Vec::new();
        }
        let search_url = format!("{base}/v0/search/subjects?limit=8");
        let payload = serde_json::json!({
            "keyword": title.trim(),
            "filter": { "type": [2, 6] }
        });
        let Ok(resp) = self
            .http
            .post(&search_url)
            .header("Accept", "application/json")
            .json(&payload)
            .send()
            .await
        else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(search_json) = resp.json::<Value>().await else {
            return Vec::new();
        };
        let Some(data) = search_json.get("data").and_then(Value::as_array) else {
            return Vec::new();
        };
        let Some(subject_id) = pick_exact_bangumi_subject_id(data, title, original_title, year)
        else {
            return Vec::new();
        };

        let mut out: Vec<PersonEntry> = Vec::new();
        let chars_url = format!("{base}/v0/subjects/{subject_id}/characters");
        let persons_url = format!("{base}/v0/subjects/{subject_id}/persons");
        let (chars_res, persons_res) = tokio::join!(
            self.http
                .get(&chars_url)
                .header("Accept", "application/json")
                .send(),
            self.http
                .get(&persons_url)
                .header("Accept", "application/json")
                .send()
        );

        if let Ok(r) = chars_res {
            if r.status().is_success() {
                if let Ok(arr) = r.json::<Vec<Value>>().await {
                    for ch in arr {
                        let role = ch
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let Some(actors) = ch.get("actors").and_then(Value::as_array) else {
                            continue;
                        };
                        for a in actors {
                            let Some(name) = a
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            let thumb = extract_bangumi_image(a.get("images"));
                            out.push(PersonEntry {
                                name: name.to_string(),
                                role: role.clone(),
                                person_type: "Actor".to_string(),
                                thumb,
                            });
                        }
                    }
                }
            }
        }

        if let Ok(r) = persons_res {
            if r.status().is_success() {
                if let Ok(arr) = r.json::<Vec<Value>>().await {
                    for p in arr {
                        let rel = p.get("relation").and_then(Value::as_str).unwrap_or("");
                        let ptype = match rel {
                            "导演" | "监督" | "監督" => "Director",
                            "脚本" | "编剧" | "編劇" => "Writer",
                            "监制" | "監製" | "制片人" | "製片人" => "Producer",
                            "主演" | "配角" => "Actor",
                            _ => continue,
                        };
                        let Some(name) = p
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let thumb = extract_bangumi_image(p.get("images"));
                        out.push(PersonEntry {
                            name: name.to_string(),
                            role: if ptype == "Actor" {
                                None
                            } else {
                                Some(ptype.to_string())
                            },
                            person_type: ptype.to_string(),
                            thumb,
                        });
                    }
                }
            }
        }

        out
    }

    // ---------- IMDb Suggest 国际演员精准头像兜底 ----------

    async fn fill_imdb_person_thumbs(&self, people: &mut [PersonEntry], movie_hints: &[&str]) {
        let targets: Vec<(usize, String)> = people
            .iter()
            .enumerate()
            .take(10)
            .filter_map(|(i, p)| {
                if p.thumb.is_some() {
                    return None;
                }
                let name = p.name.trim();
                // 仅针对含 ASCII 字母的国际姓名做兜底查询，避免纯中文姓名无谓请求
                if name.is_empty() || !name.chars().any(|c| c.is_ascii_alphabetic()) {
                    return None;
                }
                Some((i, name.to_string()))
            })
            .collect();

        if targets.is_empty() {
            return;
        }

        let hints_lower: Vec<String> = movie_hints
            .iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| h.len() >= 2)
            .collect();

        let results: Vec<(usize, Option<String>)> =
            stream::iter(targets.into_iter().map(|(idx, name)| {
                let hints_ref = &hints_lower;
                async move {
                    let Ok(items) = self.imdb_suggest(&name).await else {
                        return (idx, None);
                    };
                    let found = items.into_iter().find_map(|it| {
                        if !it.id.starts_with("nm") {
                            return None;
                        }
                        if !it.l.trim().eq_ignore_ascii_case(name.trim()) {
                            return None;
                        }
                        let summary_l = it.s.as_deref().unwrap_or("").to_ascii_lowercase();
                        let role_ok = ["actor", "actress", "director", "writer", "producer"]
                            .iter()
                            .any(|k| summary_l.contains(k));
                        let title_ok = hints_ref.iter().any(|h| summary_l.contains(h));
                        if !role_ok && !title_ok {
                            return None;
                        }
                        let url = it.i?.image_url?;
                        let trimmed = url.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(imdb_thumb_url(trimmed))
                        }
                    });
                    (idx, found)
                }
            }))
            .buffer_unordered(4)
            .collect()
            .await;

        for (idx, thumb) in results {
            if let Some(u) = thumb {
                if people[idx].thumb.is_none() {
                    people[idx].thumb = Some(u);
                }
            }
        }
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

#[derive(Debug, Clone)]
pub struct WikiPersonEntry {
    pub person: PersonEntry,
    pub wiki_title: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WikiCreditsParsed {
    pub people: Vec<WikiPersonEntry>,
    pub studios: Vec<String>,
    pub runtime_minutes: Option<i64>,
}

fn re_ref_paired() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<ref\b[^>]*>.*?</ref>").unwrap())
}
fn re_ref_self() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<ref\b[^>]*/\s*>").unwrap())
}
fn re_html_comment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}
fn re_small_tpl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)\{\{\s*small\s*\|([^{}]*)\}\}").unwrap())
}
fn re_wiki_link() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\[\]|]+)(?:\|([^\[\]]+))?\]\]").unwrap())
}
fn re_lang_paren() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[（(]\s*(?:普通话|普通話|国语|國語|粤语|粵語|台语|臺語|英语|英語|日语|日語|韩语|韓語|中文|配音|声优|聲優|原声|原聲|Mandarin|Cantonese|English|Japanese|Korean|voice)\s*[）)]")
            .unwrap()
    })
}
fn re_heading() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(={2,4})\s*([^=]+?)\s*={2,4}\s*$").unwrap())
}
fn re_br_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)<br\s*/?>").unwrap())
}
fn re_html_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap())
}
fn re_runtime_num() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\d{1,3})\s*(?:分钟|分鐘|min|minutes)").unwrap())
}

fn strip_wiki_noise(raw: &str) -> String {
    let s = re_html_comment().replace_all(raw, "");
    let s = re_ref_paired().replace_all(&s, "");
    let s = re_ref_self().replace_all(&s, "");
    let s = re_small_tpl().replace_all(&s, "$1");
    s.into_owned()
}

fn strip_simple_templates(input: &str) -> String {
    // 迭代去掉最内层不含关键文字的 cite/efn 模板，保留 plainlist/普通列表内容
    let mut s = input.to_string();
    let re_inner = Regex::new(r"\{\{([^{}]*)\}\}").unwrap();
    for _ in 0..5 {
        let next = re_inner.replace_all(&s, |caps: &regex::Captures| {
            let body = caps[1].trim();
            let lower = body.to_ascii_lowercase();
            if lower.starts_with("cite ")
                || lower.starts_with("efn")
                || lower.starts_with("note")
                || lower.starts_with("short description")
            {
                return String::new();
            }
            if let Some(rest) = body
                .strip_prefix("普通列表|")
                .or_else(|| body.strip_prefix("Plainlist|"))
                .or_else(|| body.strip_prefix("plainlist|"))
                .or_else(|| body.strip_prefix("Plain list|"))
                .or_else(|| body.strip_prefix("plain list|"))
                .or_else(|| body.strip_prefix("Unbulleted list|"))
                .or_else(|| body.strip_prefix("unbulleted list|"))
                .or_else(|| body.strip_prefix("ubl|"))
            {
                return rest.replace('|', "\n* ");
            }
            if let Some(pos) = body.find('|') {
                let first = body[..pos].trim().to_ascii_lowercase();
                if first == "lang" || first == "small" || first == "link" {
                    return body[pos + 1..]
                        .split('|')
                        .last()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                }
            }
            String::new()
        });
        if next == s {
            break;
        }
        s = next.into_owned();
    }
    s
}

/// 展开维基链接并同时返回 `(纯文本, 首个有效条目标题)`
fn extract_wiki_text_and_title(raw: &str) -> (String, Option<String>) {
    let mut first_title: Option<String> = None;
    let replaced = re_wiki_link().replace_all(raw, |caps: &regex::Captures| {
        let target = caps[1].trim();
        let display = caps.get(2).map(|m| m.as_str().trim()).unwrap_or(target);
        if first_title.is_none()
            && !target.is_empty()
            && !target.starts_with('#')
            && !target.contains(':')
        {
            first_title = Some(target.to_string());
        }
        display.to_string()
    });
    let no_html = re_html_tag().replace_all(&replaced, "");
    let cleaned = no_html
        .replace("'''", "")
        .replace("''", "")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (cleaned, first_title)
}

fn is_valid_person_name(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() || t.chars().count() > 40 {
        return false;
    }
    if t.chars().all(|c| c.is_ascii_digit() || c.is_ascii_punctuation() || c.is_whitespace()) {
        return false;
    }
    true
}

fn clean_role_text(raw: &str) -> Option<String> {
    let (txt, _) = extract_wiki_text_and_title(raw);
    let trimmed = txt
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '：' | ':' | '-' | '—' | '–' | '，' | ',' | '；' | ';' | '。')
        })
        .to_string();
    if trimmed.is_empty() {
        return None;
    }
    // 英文长句角色说明截断到首个逗号/分号/句号之前
    let concise = if let Some(pos) = trimmed.find([',', ';', '。']) {
        let head = trimmed[..pos].trim();
        if head.is_empty() {
            trimmed.as_str()
        } else {
            head
        }
    } else {
        trimmed.as_str()
    };
    let final_s = concise.trim();
    if final_s.is_empty() || final_s.chars().count() > 50 {
        None
    } else {
        Some(final_s.to_string())
    }
}

fn parse_actor_segment(actor_raw: &str) -> Option<(String, Option<String>)> {
    // 多语配音行（如「吕艳婷（普通话）；馮詠恩（粤语）」）取首段
    let first_seg = actor_raw
        .split(['；', ';'])
        .next()
        .unwrap_or(actor_raw)
        .trim();
    let without_lang = re_lang_paren().replace_all(first_seg, "");
    let (txt, title) = extract_wiki_text_and_title(&without_lang);
    let name = txt
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '•' | '·' | '：' | ':' | '、'))
        .to_string();
    if !is_valid_person_name(&name) {
        return None;
    }
    // 去除结尾仍残余的空括号
    let name_clean = name
        .trim_end_matches("（）")
        .trim_end_matches("()")
        .trim()
        .to_string();
    if !is_valid_person_name(&name_clean) {
        return None;
    }
    Some((name_clean, title))
}

fn is_cast_heading(heading: &str) -> bool {
    let h = heading.trim().to_ascii_lowercase();
    const ZH_KEYS: &[&str] = &[
        "演员", "演員", "主演", "配音", "声优", "聲優", "角色", "登场人物", "登場人物", "演职员", "演職員",
    ];
    if ZH_KEYS.iter().any(|k| heading.contains(k)) {
        return true;
    }
    matches!(
        h.as_str(),
        "cast" | "voice cast" | "main cast" | "starring" | "cast and characters"
    ) || h.contains("voice cast")
        || h.contains("cast list")
}

fn parse_cast_bullet_line(line: &str) -> Option<WikiPersonEntry> {
    let body = line.trim().trim_start_matches('*').trim();
    if body.is_empty() || body.starts_with('{') || body.starts_with('|') {
        return None;
    }
    let clean_body = strip_simple_templates(body);

    // 中文常见配音/饰演分隔词
    const ZH_SEPS: &[&str] = &["声演", "聲演", "配音", "饰演", "飾演", "扮演", "饰", "飾"];
    for sep in ZH_SEPS {
        if let Some(pos) = clean_body.find(sep) {
            let left = clean_body[..pos].trim();
            let right = clean_body[pos + sep.len()..].trim();
            // 排除诸如「配音：xxx」的反序标签或整句描述
            if left.is_empty() || left.contains("。") {
                continue;
            }
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    // 英文 "Actor as Role"
    if let Some(pos) = clean_body.find(" as ") {
        let left = clean_body[..pos].trim();
        let right = clean_body[pos + 4..].trim();
        if !left.is_empty() && left.chars().count() <= 60 {
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    // 中文冒号 / 破折号格式：「[[演员]]：角色」或「[[演员]] - 角色」
    for sep in ["：", " - ", " — ", " – "] {
        if let Some(pos) = clean_body.find(sep) {
            let left = clean_body[..pos].trim();
            let right = clean_body[pos + sep.len()..].trim();
            if left.is_empty() || left.contains("。") || right.is_empty() {
                continue;
            }
            if let Some((name, wiki_title)) = parse_actor_segment(left) {
                let role = clean_role_text(right);
                return Some(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
    }

    None
}

fn parse_cast_wikitable(lines: &[&str]) -> Vec<WikiPersonEntry> {
    let mut out = Vec::new();
    let mut actor_col: Option<usize> = None;
    let mut role_col: Option<usize> = None;
    let mut in_table = false;
    let mut cur_cells: Vec<String> = Vec::new();

    let flush_row = |cells: &mut Vec<String>,
                     actor_col: Option<usize>,
                     role_col: Option<usize>,
                     out: &mut Vec<WikiPersonEntry>| {
        if cells.is_empty() {
            return;
        }
        let Some(ac) = actor_col else {
            cells.clear();
            return;
        };
        if let Some(actor_raw) = cells.get(ac) {
            let actor_clean = re_br_tag().replace_all(actor_raw, "；");
            if let Some((name, wiki_title)) = parse_actor_segment(&actor_clean) {
                let role = role_col
                    .and_then(|rc| cells.get(rc))
                    .and_then(|r| clean_role_text(r));
                out.push(WikiPersonEntry {
                    person: PersonEntry {
                        name,
                        role,
                        person_type: "Actor".to_string(),
                        thumb: None,
                    },
                    wiki_title,
                });
            }
        }
        cells.clear();
    };

    for raw in lines {
        let line = raw.trim();
        if line.starts_with("{|") {
            in_table = true;
            actor_col = None;
            role_col = None;
            cur_cells.clear();
            continue;
        }
        if !in_table {
            continue;
        }
        if line.starts_with("|}") {
            flush_row(&mut cur_cells, actor_col, role_col, &mut out);
            in_table = false;
            continue;
        }
        if line.starts_with("|-") {
            flush_row(&mut cur_cells, actor_col, role_col, &mut out);
            continue;
        }
        if line.starts_with('!') && actor_col.is_none() {
            let header_line = line.trim_start_matches('!');
            let headers: Vec<&str> = header_line.split("!!").collect();
            for (idx, h) in headers.iter().enumerate() {
                let ht = h.trim().to_ascii_lowercase();
                if ht.contains("演员")
                    || ht.contains("演員")
                    || ht.contains("配音")
                    || ht.contains("声优")
                    || ht.contains("actor")
                    || ht.contains("cast")
                {
                    if actor_col.is_none() {
                        actor_col = Some(idx);
                    }
                } else if ht.contains("角色")
                    || ht.contains("人物")
                    || ht.contains("character")
                    || ht.contains("role")
                {
                    if role_col.is_none() {
                        role_col = Some(idx);
                    }
                }
            }
            continue;
        }
        if line.starts_with('|') && !line.starts_with("|+") {
            let content = line.trim_start_matches('|');
            for cell in content.split("||") {
                // 去除单元格样式前缀如 `rowspan="2" | 文本`
                let val = if let Some(pipe_pos) = cell.find('|') {
                    let prefix = &cell[..pipe_pos];
                    if prefix.contains('=') || prefix.contains("style") || prefix.contains("align")
                    {
                        cell[pipe_pos + 1..].trim()
                    } else {
                        cell.trim()
                    }
                } else {
                    cell.trim()
                };
                cur_cells.push(val.to_string());
            }
        }
    }
    flush_row(&mut cur_cells, actor_col, role_col, &mut out);
    out
}

fn extract_infobox_fields(wikitext: &str) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    let lower = wikitext.to_ascii_lowercase();
    let start_pos = wikitext
        .find("{{电影信息框")
        .or_else(|| wikitext.find("{{電影資訊框"))
        .or_else(|| lower.find("{{infobox film"))
        .or_else(|| lower.find("{{infobox movie"));
    let Some(start) = start_pos else {
        return fields;
    };
    let rest = &wikitext[start..];
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut end = rest.len();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                end = i - 2;
                break;
            }
        } else {
            i += 1;
        }
    }
    let inner = &rest[..end];
    let mut cur_key: Option<String> = None;
    let mut cur_val = String::new();
    let mut tpl_depth = 0i32;

    let flush = |k: &mut Option<String>, v: &mut String, map: &mut HashMap<String, String>| {
        if let Some(key) = k.take() {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                map.entry(key).or_insert(trimmed);
            }
        }
        v.clear();
    };

    for line in inner.lines().skip(1) {
        let trimmed = line.trim();
        if tpl_depth == 0 && trimmed.starts_with('|') {
            if let Some(eq_pos) = trimmed.find('=') {
                flush(&mut cur_key, &mut cur_val, &mut fields);
                let k = trimmed[1..eq_pos].trim().to_ascii_lowercase();
                let v = trimmed[eq_pos + 1..].trim();
                cur_key = Some(k);
                cur_val.push_str(v);
                cur_val.push('\n');
                tpl_depth += v.matches("{{").count() as i32;
                tpl_depth -= v.matches("}}").count() as i32;
                if tpl_depth < 0 {
                    tpl_depth = 0;
                }
                continue;
            }
        }
        if cur_key.is_some() {
            cur_val.push_str(line);
            cur_val.push('\n');
            tpl_depth += line.matches("{{").count() as i32;
            tpl_depth -= line.matches("}}").count() as i32;
            if tpl_depth < 0 {
                tpl_depth = 0;
            }
        }
    }
    flush(&mut cur_key, &mut cur_val, &mut fields);
    fields
}

fn split_infobox_list(raw: &str) -> Vec<(String, Option<String>)> {
    let cleaned = strip_simple_templates(raw);
    let with_nl = re_br_tag().replace_all(&cleaned, "\n");
    let mut out = Vec::new();
    for part in with_nl.split(['\n', '、', '；', ';']) {
        let item = part.trim().trim_start_matches('*').trim();
        if item.is_empty() {
            continue;
        }
        let (txt, title) = extract_wiki_text_and_title(item);
        let name = txt.trim().to_string();
        if !is_valid_person_name(&name) {
            continue;
        }
        out.push((name, title));
    }
    out
}

/// 纯 Rust 解析中文/英文维基百科电影 wikitext 中的演职员表、主创、制片商和片长
pub fn parse_wikipedia_credits(wikitext: &str) -> WikiCreditsParsed {
    let cleaned = strip_wiki_noise(wikitext);
    let mut parsed = WikiCreditsParsed::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let push_entry = |name: String,
                      role: Option<String>,
                      person_type: &str,
                      wiki_title: Option<String>,
                      out: &mut Vec<WikiPersonEntry>,
                      seen: &mut HashSet<(String, String)>| {
        let key = (person_type.to_string(), name.to_lowercase());
        if !seen.insert(key) {
            return;
        }
        out.push(WikiPersonEntry {
            person: PersonEntry {
                name,
                role,
                person_type: person_type.to_string(),
                thumb: None,
            },
            wiki_title,
        });
    };

    // 1) 解析演职员/配音员章节
    let lines: Vec<&str> = cleaned.lines().collect();
    let mut i = 0usize;
    let mut section_actors: Vec<WikiPersonEntry> = Vec::new();
    while i < lines.len() {
        if let Some(cap) = re_heading().captures(lines[i].trim()) {
            let level = cap[1].len();
            let title = cap[2].trim();
            if is_cast_heading(title) {
                let start = i + 1;
                let mut end = lines.len();
                let mut j = start;
                while j < lines.len() {
                    if let Some(sub_cap) = re_heading().captures(lines[j].trim()) {
                        let sub_level = sub_cap[1].len();
                        if sub_level <= level {
                            end = j;
                            break;
                        }
                    }
                    j += 1;
                }
                let slice = &lines[start..end];
                // 优先无序列表
                for &ln in slice {
                    let lt = ln.trim();
                    if lt.starts_with('*') {
                        if let Some(entry) = parse_cast_bullet_line(lt) {
                            section_actors.push(entry);
                        }
                    }
                }
                // 列表为空时尝试 Wikitable
                if section_actors.is_empty() {
                    section_actors.extend(parse_cast_wikitable(slice));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    for entry in section_actors {
        push_entry(
            entry.person.name,
            entry.person.role,
            "Actor",
            entry.wiki_title,
            &mut parsed.people,
            &mut seen,
        );
        if parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Actor")
            .count()
            >= 30
        {
            break;
        }
    }

    // 2) 解析 Infobox 补充主创、制片商、片长及无演职员章节时的主演
    let infobox = extract_infobox_fields(&cleaned);
    let get_any = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| infobox.get(*k).map(String::as_str))
    };

    if let Some(dir_raw) = get_any(&["导演", "導演", "director"]) {
        for (name, title) in split_infobox_list(dir_raw).into_iter().take(5) {
            push_entry(
                name,
                Some("Director".to_string()),
                "Director",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    if let Some(wri_raw) = get_any(&["编剧", "編劇", "writer", "screenplay", "剧本"]) {
        for (name, title) in split_infobox_list(wri_raw).into_iter().take(5) {
            push_entry(
                name,
                Some("Writer".to_string()),
                "Writer",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    if let Some(pro_raw) = get_any(&["制片", "製片", "监制", "監製", "producer"]) {
        for (name, title) in split_infobox_list(pro_raw).into_iter().take(3) {
            push_entry(
                name,
                Some("Producer".to_string()),
                "Producer",
                title,
                &mut parsed.people,
                &mut seen,
            );
        }
    }
    let has_actor = parsed
        .people
        .iter()
        .any(|p| p.person.person_type == "Actor");
    if !has_actor {
        if let Some(star_raw) = get_any(&["主演", "starring"]) {
            for (name, title) in split_infobox_list(star_raw).into_iter().take(15) {
                push_entry(name, None, "Actor", title, &mut parsed.people, &mut seen);
            }
        }
    }
    if let Some(studio_raw) = get_any(&["制片商", "製片商", "studio", "production companies"]) {
        for (name, _) in split_infobox_list(studio_raw).into_iter().take(4) {
            if !parsed.studios.contains(&name) {
                parsed.studios.push(name);
            }
        }
    }
    if let Some(rt_raw) = get_any(&["片长", "片長", "runtime"]) {
        if let Some(cap) = re_runtime_num().captures(rt_raw) {
            parsed.runtime_minutes = cap[1].parse::<i64>().ok();
        }
    }

    parsed
}

struct WikidataInfo {
    zh_title: Option<String>,
    en_title: Option<String>,
    zh_desc: Option<String>,
    en_desc: Option<String>,
    zhwiki_title: Option<String>,
    enwiki_title: Option<String>,
    premiere_date: Option<String>,
    runtime_minutes: Option<i64>,
    genres: Vec<String>,
    studios: Vec<String>,
    people: Vec<PersonEntry>,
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
struct TvMazeCrewRow {
    #[serde(rename = "type")]
    crew_type: String,
    person: TvMazeNamed,
}

#[derive(Deserialize)]
struct TvMazeNamed {
    name: String,
    #[serde(default)]
    image: Option<TvMazeImage>,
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

fn extract_bangumi_image(images: Option<&Value>) -> Option<String> {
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

    #[test]
    fn parses_zh_wikipedia_nezha_voice_cast_and_infobox() {
        let wikitext = r#"
{{电影信息框
| 片名 = 哪吒之魔童降世
| 导演 = [[饺子 (导演)|饺子]]
| 编剧 = {{普通列表|
* 饺子
* 易巧
* 魏芸芸
}}
| 片长 = 110分钟
| 制片商 = {{普通列表|
* [[光线影业|北京光线影业有限公司]]
* 可可豆動畫
}}
}}
== 配音员 ==
*[[吕艳婷]]（普通话）；[[馮詠恩]]（粤语） 声演 儿童[[哪吒]]
**[[囧森瑟夫]]（普通话）；[[何偉誠]]（粤语） 声演 少年哪吒
*[[瀚墨]]（普通话）；[[簡懷甄]]（粤语）声演 [[敖丙]]
*[[陈浩 (配音员)|陈浩]]（普通话）；[[袁德基]]（粤语） 声演 [[李靖 (神话人物)|李靖]]
*绿绮（普通话）；[[錢惠玲]]（粤语） 声演 [[殷氏 (封神演義)|殷夫人]]
*[[张珈铭]]（普通话） 声演 [[太乙救苦天尊|太乙真人]]
== 制作 ==
"#;
        let parsed = parse_wikipedia_credits(wikitext);
        assert_eq!(parsed.runtime_minutes, Some(110));
        assert!(parsed.studios.iter().any(|s| s.contains("北京光线影业")));
        let actors: Vec<&WikiPersonEntry> = parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Actor")
            .collect();
        assert_eq!(actors.len(), 6);
        assert_eq!(actors[0].person.name, "吕艳婷");
        assert_eq!(actors[0].wiki_title.as_deref(), Some("吕艳婷"));
        assert_eq!(actors[0].person.role.as_deref(), Some("儿童哪吒"));
        assert_eq!(actors[2].person.name, "瀚墨");
        assert_eq!(actors[2].person.role.as_deref(), Some("敖丙"));
        assert_eq!(actors[3].person.name, "陈浩");
        assert_eq!(actors[3].wiki_title.as_deref(), Some("陈浩 (配音员)"));
        assert_eq!(actors[3].person.role.as_deref(), Some("李靖"));
        assert_eq!(actors[5].person.name, "张珈铭");
        assert_eq!(actors[5].person.role.as_deref(), Some("太乙真人"));

        let directors: Vec<&WikiPersonEntry> = parsed
            .people
            .iter()
            .filter(|p| p.person.person_type == "Director")
            .collect();
        assert_eq!(directors.len(), 1);
        assert_eq!(directors[0].person.name, "饺子");
        assert_eq!(directors[0].wiki_title.as_deref(), Some("饺子 (导演)"));
    }

    #[test]
    fn parses_en_wikipedia_voice_cast_and_wikitable() {
        let en_wiki = r#"
== Voice cast ==
=== Mandarin Chinese ===
* Lü Yanting as child [[Nezha|Ne Zha]], son of Li Jing
* Han Mo as [[Ao Bing]], the Dragon King's third son
== Reception ==
"#;
        let parsed = parse_wikipedia_credits(en_wiki);
        assert_eq!(parsed.people.len(), 2);
        assert_eq!(parsed.people[0].person.name, "Lü Yanting");
        assert_eq!(parsed.people[0].person.role.as_deref(), Some("child Ne Zha"));
        assert_eq!(parsed.people[1].person.name, "Han Mo");
        assert_eq!(parsed.people[1].person.role.as_deref(), Some("Ao Bing"));

        let table_wiki = r#"
== 演员表 ==
{| class="wikitable"
! 演员 !! 角色
|-
| [[张三]] || 男主角
|-
| [[李四]] || 女主角
|}
"#;
        let parsed_tbl = parse_wikipedia_credits(table_wiki);
        assert_eq!(parsed_tbl.people.len(), 2);
        assert_eq!(parsed_tbl.people[0].person.name, "张三");
        assert_eq!(parsed_tbl.people[0].person.role.as_deref(), Some("男主角"));
        assert_eq!(parsed_tbl.people[1].person.name, "李四");
    }

    #[test]
    fn filters_unrelated_wiki_descriptions() {
        assert!(is_unrelated_wiki_description("中国工程院院士、力学专家"));
        assert!(is_unrelated_wiki_description("大型咸水海洋水体"));
        assert!(is_unrelated_wiki_description("Chinese physicist and educator"));
        assert!(!is_unrelated_wiki_description("中国大陆配音员"));
        assert!(!is_unrelated_wiki_description("2019年动画电影导演"));
    }

    #[test]
    fn picks_exact_bangumi_subject_and_rejects_sequel() {
        let data = vec![
            serde_json::json!({
                "id": 383308,
                "type": 2,
                "name": "哪吒之魔童闹海",
                "name_cn": "哪吒之魔童闹海",
                "date": "2025-01-29"
            }),
            serde_json::json!({
                "id": 231261,
                "type": 2,
                "name": "哪吒之魔童降世",
                "name_cn": "哪吒之魔童降世",
                "date": "2019-07-26"
            }),
            serde_json::json!({
                "id": 999999,
                "type": 2,
                "name": "哪吒之魔童降世",
                "name_cn": "哪吒之魔童降世",
                "date": "2025-01-01"
            }),
        ];
        assert_eq!(
            pick_exact_bangumi_subject_id(&data, "哪吒之魔童降世", Some("Ne Zha"), Some(2019)),
            Some(231261)
        );
        assert_eq!(
            pick_exact_bangumi_subject_id(&data, "不存在的电影", None, Some(2019)),
            None
        );
    }
}
