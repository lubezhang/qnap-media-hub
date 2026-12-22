use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::db::{AppSettings, MediaFileRecord, MediaItemRecord};

const MAX_SUBTITLE_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const CACHE_MAX_ENTRIES: usize = 500;
const BROWSER_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/120.0.0.0 Safari/537.36";
const OPENSUBTITLES_UA: &str = "QnapInfuse v1.0.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchRequest {
    pub query: String,
    pub language: String,
    pub hearing_impaired: Option<bool>,
    pub forced: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleProviderStatus {
    pub provider: String,
    pub label: String,
    pub status: String, // "ok" | "skipped" | "error"
    pub count: usize,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchResult {
    pub candidate_id: String,
    pub provider: String,
    pub provider_label: String,
    pub title: String,
    pub language: String,
    pub language_label: String,
    pub format: String,
    pub score: f32,
    pub downloads: Option<i64>,
    pub perfect_match: bool,
    pub hearing_impaired: bool,
    pub forced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchResponse {
    pub query: String,
    pub language: String,
    pub providers_status: Vec<SubtitleProviderStatus>,
    pub results: Vec<SubtitleSearchResult>,
}

#[derive(Debug, Clone)]
enum CandidateSource {
    DirectUrl { url: String, referer: Option<String> },
    OpenSubtitlesFile { file_id: i64 },
}

#[derive(Debug, Clone)]
struct CachedCandidate {
    source: CandidateSource,
    provider: String,
    title: String,
    language: String,
    format: String,
    is_forced: bool,
    created_at: Instant,
}

/// 服务端安全候选缓存：下载接口仅接受 candidate_id，禁止前端传入任意 URL（防 SSRF）。
#[derive(Clone, Default)]
pub struct SubtitleSearchCache {
    inner: Arc<Mutex<HashMap<String, CachedCandidate>>>,
}

impl SubtitleSearchCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, entry: CachedCandidate) -> String {
        let id = Uuid::new_v4().to_string();
        if let Ok(mut map) = self.inner.lock() {
            let now = Instant::now();
            map.retain(|_, v| now.duration_since(v.created_at) < CACHE_TTL);
            if map.len() >= CACHE_MAX_ENTRIES {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            map.insert(id.clone(), entry);
        }
        id
    }

    fn get(&self, candidate_id: &str) -> Option<CachedCandidate> {
        let mut map = self.inner.lock().ok()?;
        let entry = map.get(candidate_id)?.clone();
        if Instant::now().duration_since(entry.created_at) >= CACHE_TTL {
            map.remove(candidate_id);
            return None;
        }
        Some(entry)
    }
}

pub fn build_default_query(item: &MediaItemRecord, file: &MediaFileRecord) -> String {
    let base = item
        .original_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&item.title)
        .trim();
    if item.item_type == "Episode" {
        if let (Some(sn), Some(en)) = (item.season_number, item.episode_number) {
            return format!("{base} S{sn:02}E{en:02}");
        }
    }
    if let Some(y) = item.year {
        if !base.contains(&y.to_string()) {
            return format!("{base} {y}");
        }
    }
    if base.is_empty() {
        return Path::new(&file.path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("movie")
            .to_string();
    }
    base.to_string()
}

pub fn normalize_lang_code(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase().replace('_', "-");
    if s.is_empty() {
        return "zh-CN".to_string();
    }
    match s.as_str() {
        "zh" | "chs" | "sc" | "chi" | "zho" | "zh-cn" | "zh-hans" | "zh-sg" => "zh-CN".to_string(),
        "cht" | "tc" | "zh-tw" | "zh-hk" | "zh-hant" => "zh-TW".to_string(),
        "en" | "eng" | "en-us" | "en-gb" => "en".to_string(),
        "ja" | "jpn" => "ja".to_string(),
        "ko" | "kor" => "ko".to_string(),
        "fr" | "fra" | "fre" => "fr".to_string(),
        "de" | "deu" | "ger" => "de".to_string(),
        "es" | "spa" => "es".to_string(),
        "all" | "*" => "all".to_string(),
        _ => raw.trim().to_string(),
    }
}

pub fn lang_display_label(code: &str) -> &'static str {
    match normalize_lang_code(code).as_str() {
        "zh-CN" => "中文（简体）",
        "zh-TW" => "中文（繁体）",
        "en" => "英语",
        "ja" => "日语",
        "ko" => "韩语",
        "fr" => "法语",
        "de" => "德语",
        "es" => "西班牙语",
        "all" => "全部语言",
        _ => "其他语言",
    }
}

fn lang_matches(target: &str, candidate: &str) -> bool {
    if target == "all" {
        return true;
    }
    let t = normalize_lang_code(target);
    let c = normalize_lang_code(candidate);
    if t == c {
        return true;
    }
    if t == "zh-CN" && (c == "zh-TW" || c.starts_with("zh")) {
        return false; // 优先区分简繁
    }
    t.split('-').next() == c.split('-').next()
}

fn infer_lang_from_filename(name: &str, fallback: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.contains("cht") || lower.contains("big5") || lower.contains("zh-tw") || lower.contains("hant") || name.contains("繁") {
        "zh-TW".to_string()
    } else if lower.contains("chs") || lower.contains("gb") || lower.contains("zh-cn") || lower.contains("hans") || name.contains("简") || name.contains("中") {
        "zh-CN".to_string()
    } else if lower.contains(".eng.") || lower.contains(".en.") || lower.ends_with(".en") || lower.contains("english") {
        "en".to_string()
    } else if lower.contains(".jpn.") || lower.contains(".ja.") || lower.contains("japanese") {
        "ja".to_string()
    } else if lower.contains(".kor.") || lower.contains(".ko.") || lower.contains("korean") {
        "ko".to_string()
    } else {
        normalize_lang_code(fallback)
    }
}

fn infer_ext_from_str(raw: &str) -> Option<String> {
    let clean = raw.split('?').next().unwrap_or(raw).split('#').next().unwrap_or(raw);
    let ext = Path::new(clean)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
        Some(ext)
    } else {
        None
    }
}

fn build_http_client(settings: &AppSettings, timeout_secs: u64) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(BROWSER_UA);
    if !settings.http_proxy.trim().is_empty() {
        if let Ok(p) = reqwest::Proxy::all(settings.http_proxy.trim()) {
            builder = builder.proxy(p);
        }
    }
    builder.build().map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

// ---------- Multi-Provider Concurrent Search ----------

pub async fn search_subtitles(
    settings: &AppSettings,
    cache: &SubtitleSearchCache,
    item: &MediaItemRecord,
    file: &MediaFileRecord,
    req: &SubtitleSearchRequest,
) -> Result<SubtitleSearchResponse, String> {
    let client = build_http_client(settings, 10)?;
    let target_lang = normalize_lang_code(&req.language);
    let query = if req.query.trim().is_empty() {
        build_default_query(item, file)
    } else {
        req.query.trim().to_string()
    };
    let file_path = Path::new(&file.path);

    let (xunlei_res, shooter_res, subcat_res, os_res, assrt_res) = tokio::join!(
        search_xunlei(&client, file_path),
        search_shooter(&client, file_path),
        search_subtitlecat(&client, &query, &target_lang),
        search_opensubtitles(&client, settings, item, file_path, &query, &target_lang, req),
        search_assrt(&client, settings, &query, &target_lang),
    );

    let mut statuses = Vec::with_capacity(5);
    let mut raw_entries: Vec<(SubtitleSearchResult, CandidateSource, bool)> = Vec::new();
    let mut push_batch = |status: SubtitleProviderStatus,
                          items: Vec<(SubtitleSearchResult, CandidateSource)>| {
        statuses.push(status);
        for (res, src) in items {
            let lmatch = lang_matches(&target_lang, &res.language);
            raw_entries.push((res, src, lmatch));
        }
    };

    push_batch(xunlei_res.0, xunlei_res.1);
    push_batch(shooter_res.0, shooter_res.1);
    push_batch(subcat_res.0, subcat_res.1);
    push_batch(os_res.0, os_res.1);
    push_batch(assrt_res.0, assrt_res.1);

    // 过滤 forced / hearing_impaired（若前端显式勾选）
    raw_entries.retain(|(r, _, _)| {
        if let Some(true) = req.forced {
            if !r.forced {
                return false;
            }
        }
        if let Some(true) = req.hearing_impaired {
            if !r.hearing_impaired {
                return false;
            }
        }
        true
    });

    // 去重 + 排序（精确 Hash 匹配优先，其次目标语言匹配，再按分数与下载量）
    let mut seen = HashSet::new();
    raw_entries.retain(|(r, src, _)| {
        let key = match src {
            CandidateSource::DirectUrl { url, .. } => format!("u:{url}"),
            CandidateSource::OpenSubtitlesFile { file_id } => format!("os:{file_id}"),
        };
        if seen.contains(&key) {
            return false;
        }
        seen.insert(key);
        let _ = r;
        true
    });

    raw_entries.sort_by(|a, b| {
        b.0.perfect_match
            .cmp(&a.0.perfect_match)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| {
                b.0.score
                    .partial_cmp(&a.0.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.0.downloads.unwrap_or(0).cmp(&a.0.downloads.unwrap_or(0)))
    });

    let results: Vec<SubtitleSearchResult> = raw_entries
        .into_iter()
        .take(40)
        .map(|(mut r, src, _)| {
            let cid = cache.insert(CachedCandidate {
                source: src,
                provider: r.provider.clone(),
                title: r.title.clone(),
                language: r.language.clone(),
                format: r.format.clone(),
                is_forced: r.forced,
                created_at: Instant::now(),
            });
            r.candidate_id = cid;
            r
        })
        .collect();

    Ok(SubtitleSearchResponse {
        query,
        language: target_lang,
        providers_status: statuses,
        results,
    })
}

pub async fn download_cached_subtitle(
    settings: &AppSettings,
    cache: &SubtitleSearchCache,
    candidate_id: &str,
) -> Result<(Vec<u8>, String, String, String, bool), String> {
    let entry = cache
        .get(candidate_id)
        .ok_or_else(|| "字幕候选项已过期或不存在，请重新搜索".to_string())?;
    let client = build_http_client(settings, 20)?;

    let (url, referer) = match &entry.source {
        CandidateSource::DirectUrl { url, referer } => (url.clone(), referer.clone()),
        CandidateSource::OpenSubtitlesFile { file_id } => {
            let api_key = settings.opensubtitles_api_key.trim();
            if api_key.is_empty() {
                return Err("未配置 OpenSubtitles API Key".to_string());
            }
            let resp = client
                .post("https://api.opensubtitles.com/api/v1/download")
                .header("Api-Key", api_key)
                .header("User-Agent", OPENSUBTITLES_UA)
                .header("Content-Type", "application/json")
                .json(&serde_json::json!({ "file_id": file_id }))
                .send()
                .await
                .map_err(|e| format!("请求 OpenSubtitles 下载链接失败: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "OpenSubtitles 下载接口返回 HTTP {}",
                    resp.status().as_u16()
                ));
            }
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("解析 OpenSubtitles 下载响应失败: {e}"))?;
            let link = v
                .get("link")
                .and_then(|x| x.as_str())
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                .ok_or_else(|| "OpenSubtitles 未返回有效下载链接".to_string())?
                .to_string();
            (link, None)
        }
    };

    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("无效的字幕下载协议".to_string());
    }

    let mut req = client.get(&url);
    if let Some(ref r) = referer {
        req = req.header("Referer", r);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("下载字幕失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载字幕失败: HTTP {}", resp.status().as_u16()));
    }
    let disp_ext = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(infer_ext_from_str);
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取字幕内容失败: {e}"))?;
    if bytes.is_empty() || bytes.len() > MAX_SUBTITLE_DOWNLOAD_BYTES {
        return Err("下载的字幕文件为空或超过 10MB 上限".to_string());
    }
    let ext = disp_ext
        .or_else(|| infer_ext_from_str(&url))
        .or_else(|| infer_ext_from_str(&entry.format))
        .or_else(|| {
            if matches!(entry.format.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
                Some(entry.format.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "srt".to_string());

    let _ = entry.provider;
    Ok((
        bytes.to_vec(),
        ext,
        entry.language,
        entry.title,
        entry.is_forced,
    ))
}

// ---------- Provider 1: Xunlei CID (Zero-Key) ----------

async fn search_xunlei(
    client: &Client,
    file_path: &Path,
) -> (SubtitleProviderStatus, Vec<(SubtitleSearchResult, CandidateSource)>) {
    let cid = match compute_xunlei_cid(file_path) {
        Ok(c) => c,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "xunlei".into(),
                    label: "迅雷字幕库".into(),
                    status: "skipped".into(),
                    count: 0,
                    message: Some(e),
                },
                vec![],
            )
        }
    };
    let url = format!("http://sub.xmp.sandai.net:8000/subxl/{cid}.json");
    let resp = match client.get(&url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                SubtitleProviderStatus {
                    provider: "xunlei".into(),
                    label: "迅雷字幕库".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(format!("HTTP {}", r.status().as_u16())),
                },
                vec![],
            )
        }
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "xunlei".into(),
                    label: "迅雷字幕库".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let text = match resp.text().await {
        Ok(t) => t,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "xunlei".into(),
                    label: "迅雷字幕库".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let parsed: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => {
            return (
                SubtitleProviderStatus {
                    provider: "xunlei".into(),
                    label: "迅雷字幕库".into(),
                    status: "ok".into(),
                    count: 0,
                    message: Some("无匹配结果".into()),
                },
                vec![],
            )
        }
    };
    let mut out = Vec::new();
    if let Some(arr) = parsed.get("sublist").and_then(|v| v.as_array()) {
        for (idx, sub) in arr.iter().take(12).enumerate() {
            let Some(surl) = sub
                .get("surl")
                .and_then(|v| v.as_str())
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            else {
                continue;
            };
            let raw_name = sub.get("sname").and_then(|v| v.as_str()).unwrap_or("").trim();
            let decoded_name = if raw_name.contains('%') {
                urlencoding::decode(raw_name)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| raw_name.to_string())
            } else {
                raw_name.to_string()
            };
            // 仅保留 basename（去除 Windows 盘符路径）
            let base_name = decoded_name
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&decoded_name)
                .trim();
            let Some(ext) = infer_ext_from_str(base_name).or_else(|| infer_ext_from_str(surl)) else {
                continue;
            };
            let has_mojibake = base_name.contains('\u{FFFD}');
            let sname = if base_name.is_empty() || has_mojibake {
                // 保留 ASCII 可读部分或回退为清晰标签
                let ascii_hint: String = base_name
                    .chars()
                    .filter(|c| c.is_ascii_graphic() || *c == ' ')
                    .collect::<String>()
                    .trim()
                    .to_string();
                if ascii_hint.len() >= 12 {
                    ascii_hint
                } else {
                    format!("迅雷精确匹配字幕 #{}", idx + 1)
                }
            } else {
                base_name.to_string()
            };
            let raw_lang = sub.get("language").and_then(|v| v.as_str()).unwrap_or("");
            let lang = infer_lang_from_filename(&format!("{raw_name} {raw_lang}"), "zh-CN");
            let rate = sub
                .get("rate")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(4.0);
            let forced = sname.to_ascii_lowercase().contains("forced");
            out.push((
                SubtitleSearchResult {
                    candidate_id: String::new(),
                    provider: "xunlei".into(),
                    provider_label: "迅雷".into(),
                    title: sname,
                    language: lang.clone(),
                    language_label: lang_display_label(&lang).into(),
                    format: ext,
                    score: 90.0 + rate.min(5.0) * 1.5,
                    downloads: None,
                    perfect_match: true,
                    hearing_impaired: false,
                    forced,
                },
                CandidateSource::DirectUrl {
                    url: surl.to_string(),
                    referer: None,
                },
            ));
        }
    }
    let count = out.len();
    (
        SubtitleProviderStatus {
            provider: "xunlei".into(),
            label: "迅雷字幕库".into(),
            status: "ok".into(),
            count,
            message: (count == 0).then(|| "未命中精确 CID".into()),
        },
        out,
    )
}

// ---------- Provider 2: Shooter.cn Hash (Zero-Key) ----------

async fn search_shooter(
    client: &Client,
    file_path: &Path,
) -> (SubtitleProviderStatus, Vec<(SubtitleSearchResult, CandidateSource)>) {
    let hash = match compute_shooter_hash(file_path) {
        Ok(h) => h,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "shooter".into(),
                    label: "射手网".into(),
                    status: "skipped".into(),
                    count: 0,
                    message: Some(e),
                },
                vec![],
            )
        }
    };
    let pathinfo = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("video.mp4");
    let resp = match client
        .post("https://www.shooter.cn/api/subapi.php")
        .form(&[
            ("filehash", hash.as_str()),
            ("pathinfo", pathinfo),
            ("format", "json"),
            ("lang", "Chn"),
        ])
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                SubtitleProviderStatus {
                    provider: "shooter".into(),
                    label: "射手网".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(format!("HTTP {}", r.status().as_u16())),
                },
                vec![],
            )
        }
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "shooter".into(),
                    label: "射手网".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "shooter".into(),
                    label: "射手网".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    if body.len() <= 2 {
        return (
            SubtitleProviderStatus {
                provider: "shooter".into(),
                label: "射手网".into(),
                status: "ok".into(),
                count: 0,
                message: Some("未命中精确 Hash".into()),
            },
            vec![],
        );
    }
    let arr: Vec<Value> = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return (
                SubtitleProviderStatus {
                    provider: "shooter".into(),
                    label: "射手网".into(),
                    status: "ok".into(),
                    count: 0,
                    message: Some("未命中精确 Hash".into()),
                },
                vec![],
            )
        }
    };
    let mut out = Vec::new();
    for (gi, group) in arr.iter().take(6).enumerate() {
        let desc = group
            .get("Desc")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("射手精确匹配字幕 #{}", gi + 1));
        if let Some(files) = group.get("Files").and_then(|v| v.as_array()) {
            for f in files.iter().take(3) {
                let ext = f
                    .get("Ext")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
                    continue;
                }
                let Some(link) = f
                    .get("Link")
                    .and_then(|v| v.as_str())
                    .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                else {
                    continue;
                };
                out.push((
                    SubtitleSearchResult {
                        candidate_id: String::new(),
                        provider: "shooter".into(),
                        provider_label: "射手".into(),
                        title: desc.clone(),
                        language: "zh-CN".into(),
                        language_label: lang_display_label("zh-CN").into(),
                        format: ext,
                        score: 100.0 - (gi as f32),
                        downloads: None,
                        perfect_match: true,
                        hearing_impaired: false,
                        forced: false,
                    },
                    CandidateSource::DirectUrl {
                        url: link.to_string(),
                        referer: None,
                    },
                ));
            }
        }
    }
    let count = out.len();
    (
        SubtitleProviderStatus {
            provider: "shooter".into(),
            label: "射手网".into(),
            status: "ok".into(),
            count,
            message: (count == 0).then(|| "未命中精确 Hash".into()),
        },
        out,
    )
}

// ---------- Provider 3: SubtitleCat Keyword (Zero-Key) ----------

pub fn parse_subtitlecat_search_rows(html: &str, max_pages: usize) -> Vec<(String, String, Option<i64>)> {
    let re_row = Regex::new(r"(?s)<tr[^>]*>(.*?)</tr>").unwrap();
    let re_link = Regex::new(r#"href="((?:/?subs/)[^"]+\.html)"[^>]*>([^<]+)<"#).unwrap();
    let re_dl = Regex::new(r"(\d+)\s*downloads").unwrap();
    let mut pages = Vec::new();
    for cap in re_row.captures_iter(html) {
        let row = &cap[1];
        if let Some(lc) = re_link.captures(row) {
            let rel = lc[1].trim_start_matches('/').to_string();
            let title = html_unescape(lc[2].trim());
            let dl = re_dl
                .captures(row)
                .and_then(|d| d[1].parse::<i64>().ok());
            pages.push((rel, title, dl));
            if pages.len() >= max_pages {
                break;
            }
        }
    }
    pages
}

pub fn parse_subtitlecat_detail_srts(html: &str, target_lang: &str) -> Vec<(String, String)> {
    let re_srt = Regex::new(r#"id="download_([^"]+)"[^>]*href="([^"]+\.srt)""#).unwrap();
    let mut matches = Vec::new();
    for cap in re_srt.captures_iter(html) {
        let lang_code = cap[1].trim();
        let href = cap[2].trim();
        let norm = normalize_lang_code(lang_code);
        let want = if target_lang == "all" {
            matches!(norm.as_str(), "zh-CN" | "zh-TW" | "en" | "ja" | "ko")
        } else if target_lang == "zh-CN" {
            norm == "zh-CN" || norm == "zh-TW"
        } else if target_lang == "zh-TW" {
            norm == "zh-TW" || norm == "zh-CN"
        } else {
            norm == target_lang
        };
        if want {
            let full_url = if href.starts_with("http") {
                href.to_string()
            } else {
                format!("https://www.subtitlecat.com/{}", href.trim_start_matches('/'))
            };
            matches.push((norm, full_url));
        }
    }
    matches
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
}

async fn search_subtitlecat(
    client: &Client,
    query: &str,
    target_lang: &str,
) -> (SubtitleProviderStatus, Vec<(SubtitleSearchResult, CandidateSource)>) {
    let encoded = urlencoding::encode(query);
    let search_url = format!("https://www.subtitlecat.com/index.php?search={encoded}");
    let resp = match client.get(&search_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                SubtitleProviderStatus {
                    provider: "subtitlecat".into(),
                    label: "SubtitleCat".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(format!("HTTP {}", r.status().as_u16())),
                },
                vec![],
            )
        }
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "subtitlecat".into(),
                    label: "SubtitleCat".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let html = match resp.text().await {
        Ok(t) => t,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "subtitlecat".into(),
                    label: "SubtitleCat".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let pages = parse_subtitlecat_search_rows(&html, 6);
    if pages.is_empty() {
        return (
            SubtitleProviderStatus {
                provider: "subtitlecat".into(),
                label: "SubtitleCat".into(),
                status: "ok".into(),
                count: 0,
                message: Some("未搜到相关字幕（可尝试英文片名）".into()),
            },
            vec![],
        );
    }

    let detail_futs = pages.into_iter().map(|(rel, title, dl)| {
        let client = client.clone();
        let target_lang = target_lang.to_string();
        async move {
            let detail_url = format!("https://www.subtitlecat.com/{rel}");
            let Ok(r) = client.get(&detail_url).send().await else {
                return vec![];
            };
            if !r.status().is_success() {
                return vec![];
            }
            let Ok(dhtml) = r.text().await else {
                return vec![];
            };
            let srts = parse_subtitlecat_detail_srts(&dhtml, &target_lang);
            srts.into_iter()
                .map(|(lang, full_url)| {
                    let boost = if lang == target_lang { 8.0 } else { 0.0 };
                    let dl_bonus = (dl.unwrap_or(0).min(100) as f32) * 0.1;
                    (
                        SubtitleSearchResult {
                            candidate_id: String::new(),
                            provider: "subtitlecat".into(),
                            provider_label: "SubtitleCat".into(),
                            title: title.clone(),
                            language: lang.clone(),
                            language_label: lang_display_label(&lang).into(),
                            format: "srt".into(),
                            score: 70.0 + boost + dl_bonus,
                            downloads: dl,
                            perfect_match: false,
                            hearing_impaired: title.to_ascii_lowercase().contains("sdh")
                                || title.to_ascii_lowercase().contains("hi."),
                            forced: title.to_ascii_lowercase().contains("forced"),
                        },
                        CandidateSource::DirectUrl {
                            url: full_url,
                            referer: Some(detail_url.clone()),
                        },
                    )
                })
                .collect::<Vec<_>>()
        }
    });

    let batches = futures_util::future::join_all(detail_futs).await;
    let out: Vec<_> = batches.into_iter().flatten().collect();
    let count = out.len();
    (
        SubtitleProviderStatus {
            provider: "subtitlecat".into(),
            label: "SubtitleCat".into(),
            status: "ok".into(),
            count,
            message: (count == 0).then(|| "未找到目标语言 SRT".into()),
        },
        out,
    )
}

// ---------- Provider 4: OpenSubtitles REST API v1 (Optional API Key) ----------

async fn search_opensubtitles(
    client: &Client,
    settings: &AppSettings,
    item: &MediaItemRecord,
    file_path: &Path,
    query: &str,
    target_lang: &str,
    req: &SubtitleSearchRequest,
) -> (SubtitleProviderStatus, Vec<(SubtitleSearchResult, CandidateSource)>) {
    let api_key = settings.opensubtitles_api_key.trim();
    if api_key.is_empty() {
        return (
            SubtitleProviderStatus {
                provider: "opensubtitles".into(),
                label: "OpenSubtitles".into(),
                status: "skipped".into(),
                count: 0,
                message: Some("未配置 API Key".into()),
            },
            vec![],
        );
    }
    let mut params: Vec<(&str, String)> = vec![("query", query.to_string())];
    if target_lang != "all" {
        let os_lang = match target_lang {
            "zh-CN" => "zh-cn",
            "zh-TW" => "zh-tw",
            other => other,
        };
        params.push(("languages", os_lang.to_string()));
    }
    if let Some(ref imdb) = item.imdb_id {
        let digits: String = imdb.chars().filter(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            params.push(("imdb_id", digits));
        }
    }
    if let Ok(mh) = compute_opensubtitles_hash(file_path) {
        params.push(("moviehash", mh));
    }
    if let Some(true) = req.hearing_impaired {
        params.push(("hearing_impaired", "only".into()));
    }
    if let Some(true) = req.forced {
        params.push(("foreign_parts_only", "only".into()));
    }
    let resp = match client
        .get("https://api.opensubtitles.com/api/v1/subtitles")
        .header("Api-Key", api_key)
        .header("User-Agent", OPENSUBTITLES_UA)
        .query(&params)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                SubtitleProviderStatus {
                    provider: "opensubtitles".into(),
                    label: "OpenSubtitles".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(format!("HTTP {}", r.status().as_u16())),
                },
                vec![],
            )
        }
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "opensubtitles".into(),
                    label: "OpenSubtitles".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let v: Value = match resp.json().await {
        Ok(x) => x,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "opensubtitles".into(),
                    label: "OpenSubtitles".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let mut out = Vec::new();
    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
        for row in arr.iter().take(15) {
            let Some(attrs) = row.get("attributes") else {
                continue;
            };
            let Some(file_obj) = attrs
                .get("files")
                .and_then(|x| x.as_array())
                .and_then(|a| a.first())
            else {
                continue;
            };
            let Some(file_id) = file_obj.get("file_id").and_then(|x| x.as_i64()) else {
                continue;
            };
            let fname = file_obj
                .get("file_name")
                .and_then(|x| x.as_str())
                .or_else(|| attrs.get("release").and_then(|x| x.as_str()))
                .unwrap_or("OpenSubtitles 字幕")
                .to_string();
            let raw_lang = attrs.get("language").and_then(|x| x.as_str()).unwrap_or("en");
            let lang = normalize_lang_code(raw_lang);
            let moviehash_match = attrs
                .get("moviehash_match")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let hi = attrs
                .get("hearing_impaired")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let forced = attrs
                .get("foreign_parts_only")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let dl = attrs.get("download_count").and_then(|x| x.as_i64());
            let ext = infer_ext_from_str(&fname).unwrap_or_else(|| "srt".into());
            out.push((
                SubtitleSearchResult {
                    candidate_id: String::new(),
                    provider: "opensubtitles".into(),
                    provider_label: "OpenSubtitles".into(),
                    title: fname,
                    language: lang.clone(),
                    language_label: lang_display_label(&lang).into(),
                    format: ext,
                    score: if moviehash_match { 98.0 } else { 82.0 },
                    downloads: dl,
                    perfect_match: moviehash_match,
                    hearing_impaired: hi,
                    forced,
                },
                CandidateSource::OpenSubtitlesFile { file_id },
            ));
        }
    }
    let count = out.len();
    (
        SubtitleProviderStatus {
            provider: "opensubtitles".into(),
            label: "OpenSubtitles".into(),
            status: "ok".into(),
            count,
            message: None,
        },
        out,
    )
}

// ---------- Provider 5: Assrt.net (Optional Token) ----------

async fn search_assrt(
    client: &Client,
    settings: &AppSettings,
    query: &str,
    target_lang: &str,
) -> (SubtitleProviderStatus, Vec<(SubtitleSearchResult, CandidateSource)>) {
    let token = settings.assrt_token.trim();
    if token.is_empty() {
        return (
            SubtitleProviderStatus {
                provider: "assrt".into(),
                label: "伪射手".into(),
                status: "skipped".into(),
                count: 0,
                message: Some("未配置 Token".into()),
            },
            vec![],
        );
    }
    let resp = match client
        .get("https://api.assrt.net/v1/sub/search")
        .query(&[("token", token), ("q", query), ("cnt", "8")])
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                SubtitleProviderStatus {
                    provider: "assrt".into(),
                    label: "伪射手".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(format!("HTTP {}", r.status().as_u16())),
                },
                vec![],
            )
        }
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "assrt".into(),
                    label: "伪射手".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let v: Value = match resp.json().await {
        Ok(x) => x,
        Err(e) => {
            return (
                SubtitleProviderStatus {
                    provider: "assrt".into(),
                    label: "伪射手".into(),
                    status: "error".into(),
                    count: 0,
                    message: Some(e.to_string()),
                },
                vec![],
            )
        }
    };
    let ids: Vec<(i64, String)> = v
        .pointer("/sub/subs")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .take(5)
                .filter_map(|s| {
                    let id = s.get("id").and_then(|x| x.as_i64())?;
                    let name = s
                        .get("native_name")
                        .or_else(|| s.get("videoname"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("伪射手字幕")
                        .to_string();
                    Some((id, name))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut out = Vec::new();
    for (id, title) in ids {
        let id_str = id.to_string();
        let Ok(dr) = client
            .get("https://api.assrt.net/v1/sub/detail")
            .query(&[("token", token), ("id", id_str.as_str())])
            .send()
            .await
        else {
            continue;
        };
        let Ok(dv) = dr.json::<Value>().await else {
            continue;
        };
        let Some(sub_obj) = dv
            .pointer("/sub/subs")
            .and_then(|x| x.as_array())
            .and_then(|a| a.first())
        else {
            continue;
        };
        let lang = infer_lang_from_filename(&title, target_lang);
        let dl = sub_obj.get("vote_score").and_then(|x| x.as_i64());
        if let Some(filelist) = sub_obj.get("filelist").and_then(|x| x.as_array()) {
            for f in filelist.iter().take(2) {
                let fname = f.get("f").and_then(|x| x.as_str()).unwrap_or(&title);
                let Some(ext) = infer_ext_from_str(fname) else {
                    continue;
                };
                let Some(url) = f
                    .get("url")
                    .and_then(|x| x.as_str())
                    .filter(|s| s.starts_with("http"))
                else {
                    continue;
                };
                out.push((
                    SubtitleSearchResult {
                        candidate_id: String::new(),
                        provider: "assrt".into(),
                        provider_label: "伪射手".into(),
                        title: fname.to_string(),
                        language: lang.clone(),
                        language_label: lang_display_label(&lang).into(),
                        format: ext,
                        score: 88.0,
                        downloads: dl,
                        perfect_match: false,
                        hearing_impaired: false,
                        forced: fname.to_ascii_lowercase().contains("forced"),
                    },
                    CandidateSource::DirectUrl {
                        url: url.to_string(),
                        referer: None,
                    },
                ));
            }
        }
    }
    let count = out.len();
    (
        SubtitleProviderStatus {
            provider: "assrt".into(),
            label: "伪射手".into(),
            status: "ok".into(),
            count,
            message: None,
        },
        out,
    )
}

// ---------- Pure-Rust Hashes (Shooter MD5, Xunlei SHA1 CID, OpenSubtitles 64-bit) ----------

pub fn compute_shooter_hash(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("打开视频文件失败: {e}"))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len < 8192 {
        return Err("文件过小，无法计算射手 Hash".to_string());
    }
    let offsets = [4096u64, len / 3 * 2, len / 3, len.saturating_sub(8192)];
    let mut buf = [0u8; 4096];
    let mut parts = Vec::with_capacity(4);
    for off in offsets {
        f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
        f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        parts.push(md5_hex(&buf));
    }
    Ok(parts.join(";"))
}

pub fn compute_xunlei_cid(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("打开视频文件失败: {e}"))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut sample = Vec::with_capacity(0xF000);
    if len < 0xF000 {
        f.read_to_end(&mut sample).map_err(|e| e.to_string())?;
    } else {
        let mut chunk = [0u8; 0x5000];
        f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        f.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        sample.extend_from_slice(&chunk);
        f.seek(SeekFrom::Start(len / 3)).map_err(|e| e.to_string())?;
        f.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        sample.extend_from_slice(&chunk);
        f.seek(SeekFrom::Start(len - 0x5000)).map_err(|e| e.to_string())?;
        f.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        sample.extend_from_slice(&chunk);
    }
    Ok(sha1_hex_upper(&sample))
}

pub fn compute_opensubtitles_hash(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("打开视频文件失败: {e}"))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len < 65536 {
        return Err("文件过小，无法计算 OpenSubtitles Hash".to_string());
    }
    let mut hash = len;
    let mut buf = [0u8; 65536];
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    f.read_exact(&mut buf).map_err(|e| e.to_string())?;
    for c in buf.chunks_exact(8) {
        hash = hash.wrapping_add(u64::from_le_bytes(c.try_into().unwrap()));
    }
    f.seek(SeekFrom::Start(len - 65536)).map_err(|e| e.to_string())?;
    f.read_exact(&mut buf).map_err(|e| e.to_string())?;
    for c in buf.chunks_exact(8) {
        hash = hash.wrapping_add(u64::from_le_bytes(c.try_into().unwrap()));
    }
    Ok(format!("{hash:016x}"))
}

// RFC 1321 MD5（仅用于射手字幕 Hash，不用于密码学安全）
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

// FIPS 180-4 SHA-1（仅用于迅雷字幕 CID，不用于密码学安全）
fn sha1_hex_upper(data: &[u8]) -> String {
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (
        0x67452301u32,
        0xEFCDAB89u32,
        0x98BADCFEu32,
        0x10325476u32,
        0xC3D2E1F0u32,
    );
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    hex::encode_upper(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_and_sha1_match_standard_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            sha1_hex_upper(b"abc"),
            "A9993E364706816ABA3E25717850C26C9CD0D89D"
        );
    }

    #[test]
    fn parses_subtitlecat_html_correctly() {
        let search_html = r#"<table><tr><td><a href="subs/168/Ne.Zha.2019.html">Ne Zha 2019</a> Downloads 24 downloads</td></tr></table>"#;
        let rows = parse_subtitlecat_search_rows(search_html, 5);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "subs/168/Ne.Zha.2019.html");
        assert_eq!(rows[0].2, Some(24));

        let detail_html = r#"
          <a id="download_zh-CN" onclick="x" href="/subs/1833/NeZha-zh-CN.srt">Download</a>
          <a id="download_en" onclick="x" href="/subs/168/NeZha-en.srt">Download</a>
        "#;
        let zh = parse_subtitlecat_detail_srts(detail_html, "zh-CN");
        assert_eq!(zh.len(), 1);
        assert_eq!(zh[0].0, "zh-CN");
        assert!(zh[0].1.ends_with("/subs/1833/NeZha-zh-CN.srt"));
    }

    #[test]
    fn normalizes_languages() {
        assert_eq!(normalize_lang_code("chs"), "zh-CN");
        assert_eq!(normalize_lang_code("zh-Hant"), "zh-TW");
        assert_eq!(normalize_lang_code("eng"), "en");
    }
}
