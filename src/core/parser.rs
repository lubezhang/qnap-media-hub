use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use regex::Regex;

use crate::db::{ExternalSubtitleRecord, MediaStreamRecord};

/// 对齐 Plex `VideoFiles.py` 的视频扩展名列表（剔除纯元数据 `.bup`）
const VIDEO_EXTS: &[&str] = &[
    "3g2", "3gp", "asf", "asx", "avc", "avi", "avs", "bivx", "divx", "dv", "dvr-ms", "evo", "fli",
    "flv", "m2t", "m2ts", "m2v", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "nsv", "nuv",
    "ogm", "ogv", "tp", "pva", "qt", "rm", "rmvb", "sdp", "svq3", "strm", "ts", "ty", "vdr", "viv",
    "vob", "vp3", "wmv", "wtv", "xsp", "xvid", "webm", "iso",
];

const SUBTITLE_EXTS: &[&str] = &[
    "utf", "utf8", "utf-8", "srt", "smi", "rt", "ssa", "aqt", "jss", "ass", "idx", "sub", "txt",
    "psb", "vtt",
];

/// 系统噪音目录 + Plex 默认忽略的花絮/未完成目录
const IGNORED_DIRS: &[&str] = &[
    ".@__thumb",
    "@recycle",
    "#recycle",
    "@recently-snapshot",
    "@eadir",
    ".trash",
    ".trashes",
    ".appledouble",
    "lost+found",
    "$recycle.bin",
    "system volume information",
    "temporary items",
    "network trash folder",
    "extras",
    "extra",
    "bonus",
    "samples",
    "sample",
    "trailers",
    "trailer",
    "behindthescenes",
    "behind the scenes",
    "deleted scenes",
    "deleted",
    "featurettes",
    "featurette",
    "interviews",
    "interview",
    "scenes",
    "scene",
    "shorts",
    "short",
    "other",
];

const GARBAGE_FORMAT_AND_SOURCE: &[&str] = &[
    "bdrc", "bdrip", "bluray", "bd", "brrip", "hdrip", "hddvd", "hddvdrip", "cam", "ddc", "dvdrip",
    "dvd", "r1", "r3", "r5", "retail", "dsr", "dsrip", "hdtv", "pdtv", "ppv", "stv", "tvrip",
    "bdscr", "dvdscr", "dvdscreener", "scr", "screener", "svcd", "vcd", "tc", "telecine", "ts",
    "telesync", "webrip", "web-dl", "webdl", "bdremux", "wp", "workprint", "ac3", "eac3", "ddp",
    "dd5", "dd2", "divx", "fragment", "limited", "ogg", "ogm", "ntsc", "pal", "ps3avchd", "720i",
    "720p", "1080i", "1080p", "2160p", "remux", "x264", "x265", "xvid", "vorbis", "aac", "dts",
    "dtshd", "dts-hd", "fs", "ws", "1920x1080", "1280x720", "3840x2160", "h264", "h265", "hevc",
    "av1", "prores", "uhd", "4k", "hdr", "hdr10", "hdr10+", "dovi", "dv", "truehd", "atmos", "flac",
    "10bit", "hi10p", "ma10p", "30fps", "60fps", "24fps", "amzn", "kktv", "baha", "bilibili",
    "b-global",
];

const GARBAGE_MISC: &[&str] = &[
    "multi", "multisubs", "cd1", "cd2", "1cd", "2cd", "custom", "internal", "repack", "read.nfo",
    "readnfo", "nfofix", "proper", "rerip", "dubbed", "subbed", "extended", "unrated", "xxx",
    "nfo", "dvxa", "web", "se", "dl", "avc", "h", "264", "265", "chs", "cht", "jpsc", "jptc", "gb",
    "big5", "engsub", "chisub", "qhstudio", "hhweb", "adweb", "frogweb", "ntb", "simu",
];

fn garbage_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut s = HashSet::new();
        for t in GARBAGE_FORMAT_AND_SOURCE {
            s.insert(*t);
        }
        for t in GARBAGE_MISC {
            s.insert(*t);
        }
        for t in VIDEO_EXTS {
            s.insert(*t);
        }
        s
    })
}

fn reversed_token_set() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut s = HashSet::new();
        for t in GARBAGE_FORMAT_AND_SOURCE {
            if t.len() > 3 {
                s.insert(t.chars().rev().collect::<String>());
            }
        }
        s
    })
}

pub fn is_ignored_dir_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with("._")
        || lower.contains("_unpack_")
        || lower.contains("_failed_")
        || lower.ends_with(".itlp")
        || lower.ends_with(".photoslibrary")
        || lower.contains("bonus disc")
        || IGNORED_DIRS.iter().any(|d| lower == *d)
}

fn re_extra_file_suffix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:-trailer|-deleted|-behindthescenes|-interview|-scene|-featurette|-short|-other)\.[^.]+$|^movie-trailer|^trailer\.[^.]+$",
        )
        .unwrap()
    })
}

fn re_sample_file() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:[-\._]sample|sample[-\._])").unwrap())
}

pub fn is_video_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if file_name.starts_with('.') {
        return false;
    }
    let has_valid_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false);
    if !has_valid_ext {
        return false;
    }
    // 过滤 8 类 Plex 本地花絮/预告片后缀
    if re_extra_file_suffix().is_match(file_name) {
        return false;
    }
    // 合并为单次 stat 系统调用：过滤 0 字节坏文件及 < 300MB 的 Sample 样片（对齐 Plex VideoFiles.py）
    if let Ok(meta) = fs::metadata(path) {
        let len = meta.len();
        if len == 0 {
            return false;
        }
        if re_sample_file().is_match(file_name) && len < 300 * 1024 * 1024 {
            return false;
        }
    }
    true
}

/// 仅基于文件名与扩展名判断是否为视频文件（不访问磁盘，适用于目录监听的删除/重命名事件）。
pub fn has_video_extension(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if file_name.starts_with('.') {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct DiscoveredExtra {
    pub extra_type: String,
    pub title: String,
    pub path: std::path::PathBuf,
    pub size: i64,
    pub mtime_ms: i64,
    pub container: String,
}

fn classify_extra_dir(dir_name: &str) -> Option<&'static str> {
    let lower = dir_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "trailers" | "trailer" => Some("Trailer"),
        "behind the scenes" | "behindthescenes" => Some("BehindTheScenes"),
        "deleted scenes" | "deletedscenes" => Some("DeletedScene"),
        "featurettes" | "featurette" => Some("Featurette"),
        "interviews" | "interview" => Some("Interview"),
        "scenes" | "scene" => Some("Scene"),
        "shorts" | "short" => Some("Short"),
        "extras" | "extra" | "bonus" | "other" => Some("Extra"),
        _ => None,
    }
}

fn classify_extra_suffix(stem: &str) -> Option<(&'static str, String)> {
    let lower = stem.to_ascii_lowercase();
    if lower == "trailer" || lower == "movie-trailer" {
        return Some(("Trailer", "预告片".to_string()));
    }
    let rules: &[(&str, &str)] = &[
        ("-trailer", "Trailer"),
        ("-behindthescenes", "BehindTheScenes"),
        ("-deleted", "DeletedScene"),
        ("-featurette", "Featurette"),
        ("-interview", "Interview"),
        ("-scene", "Scene"),
        ("-short", "Short"),
        ("-other", "Extra"),
    ];
    for (suffix, etype) in rules {
        if lower.ends_with(suffix) {
            let cut = stem.len().saturating_sub(suffix.len());
            let base = stem.get(..cut).unwrap_or(stem).trim().trim_end_matches(['-', '_', '.', ' ']);
            let title = if base.is_empty() {
                (*etype).to_string()
            } else {
                base.replace(['.', '_'], " ")
            };
            return Some((etype, title));
        }
    }
    None
}

fn build_discovered_extra(path: &Path, extra_type: &str, title: String) -> Option<DiscoveredExtra> {
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    if !VIDEO_EXTS.contains(&ext.as_str()) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some(DiscoveredExtra {
        extra_type: extra_type.to_string(),
        title,
        path: path.to_path_buf(),
        size: meta.len() as i64,
        mtime_ms,
        container: ext,
    })
}

/// 发现本地预告片与花絮文件（兼容 Plex 同目录尾缀与 Extras/Trailers/Featurettes 等子目录）。
/// 当 `video_stem` 提供且该目录存在多部正片时，仅匹配前缀匹配的尾缀花絮以防串片。
pub fn discover_local_extras(
    media_dir: &Path,
    video_stem: Option<&str>,
    exclusive_dir: bool,
) -> Vec<DiscoveredExtra> {
    let mut out = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    let Ok(entries) = fs::read_dir(media_dir) else {
        return out;
    };
    let stem_lower = video_stem.map(|s| s.to_ascii_lowercase());
    for ent in entries.flatten() {
        let p = ent.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        if p.is_file() {
            let Some(fstem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some((etype, title)) = classify_extra_suffix(fstem) else {
                continue;
            };
            if !exclusive_dir {
                if let Some(ref base) = stem_lower {
                    let fl = fstem.to_ascii_lowercase();
                    if !fl.starts_with(base.as_str()) {
                        continue;
                    }
                }
            }
            let key = p.to_string_lossy().to_string();
            if seen_paths.insert(key) {
                if let Some(ex) = build_discovered_extra(&p, etype, title) {
                    out.push(ex);
                }
            }
        } else if p.is_dir() && exclusive_dir {
            let Some(etype) = classify_extra_dir(fname) else {
                continue;
            };
            if let Ok(sub_entries) = fs::read_dir(&p) {
                for se in sub_entries.flatten() {
                    let sp = se.path();
                    if !sp.is_file() {
                        continue;
                    }
                    let Some(sfname) = sp.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if sfname.starts_with('.') {
                        continue;
                    }
                    let key = sp.to_string_lossy().to_string();
                    if !seen_paths.insert(key) {
                        continue;
                    }
                    let stitle = sp
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.replace(['.', '_'], " "))
                        .unwrap_or_else(|| etype.to_string());
                    if let Some(ex) = build_discovered_extra(&sp, etype, stitle) {
                        out.push(ex);
                    }
                }
            }
        }
    }
    out
}

pub fn container_from_path(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| "mkv".to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InlineHints {
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub edition: Option<String>,
}

fn re_inline_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\{\[]([^\{\}\[\]]+)[\}\]]").unwrap())
}

fn re_inline_id() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:(?P<imdb>(?:imdb)?-?(tt[0-9]{7,10}))|tmdb-?(?P<tmdb>[0-9]+)|tvdb-?(?P<tvdb>[0-9]+)|edition-(?P<edition>.+))$",
        )
        .unwrap()
    })
}

/// 提取文件名/目录名中的 Plex 原生内联标签：`{imdb-tt...}`、`{tmdb-123}`、`{tvdb-456}`、`{edition-Director's Cut}`，
/// 同时返回剥离这些标签后的文本。
pub fn extract_inline_hints(text: &str) -> (String, InlineHints) {
    let mut hints = InlineHints::default();
    let cleaned = re_inline_block()
        .replace_all(text, |caps: &regex::Captures| {
            let inner = caps[1].trim();
            if let Some(m) = re_inline_id().captures(inner) {
                if let Some(im) = m.name("imdb") {
                    let s = im.as_str().to_ascii_lowercase();
                    let tt = s.split("tt").nth(1).map(|d| format!("tt{d}"));
                    if hints.imdb_id.is_none() {
                        hints.imdb_id = tt;
                    }
                    return String::new();
                }
                if let Some(tm) = m.name("tmdb") {
                    if hints.tmdb_id.is_none() {
                        hints.tmdb_id = Some(tm.as_str().to_string());
                    }
                    return String::new();
                }
                if let Some(tv) = m.name("tvdb") {
                    if hints.tvdb_id.is_none() {
                        hints.tvdb_id = Some(tv.as_str().to_string());
                    }
                    return String::new();
                }
                if let Some(ed) = m.name("edition") {
                    let val = ed.as_str().trim();
                    if !val.is_empty() && hints.edition.is_none() {
                        hints.edition = Some(val.to_string());
                    }
                    return String::new();
                }
            }
            caps[0].to_string()
        })
        .into_owned();
    (cleaned, hints)
}

#[derive(Debug, Clone)]
pub struct ParsedMovie {
    pub title: String,
    pub year: Option<i32>,
    pub version_label: Option<String>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub edition: Option<String>,
    pub stack_base: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub video_codec: Option<String>,
    pub video_range: Option<String>,
    pub bit_depth: Option<i32>,
    pub audio_codec: Option<String>,
    pub channels: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct ParsedEpisode {
    pub series_title: String,
    pub series_year: Option<i32>,
    pub season_number: i32,
    pub episode_number: i32,
    pub end_episode: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub video_codec: Option<String>,
    pub video_range: Option<String>,
    pub bit_depth: Option<i32>,
    pub audio_codec: Option<String>,
    pub channels: Option<i32>,
}

fn re_movie_year_paren() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+?)\s*[\(\[（](19\d{2}|20\d{2})[\)\]）]").unwrap())
}

fn re_year_break() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\(\[\.\-\s_](19\d{2}|20\d{2})(?:[\.\-\)\]_,+\s]|$)").unwrap())
}

fn re_brackets() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]+\]").unwrap())
}

fn re_audio_spec() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:[^0-9])(?:5\.1|7\.1)(?:\s*ch)?(?:[^0-9]|$)").unwrap())
}

fn re_stack_suffix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?P<base>.+?)[.\s_-]*(?:cd|dvd|part|pt|disk|disc|scene)[.\s_-]*0?(?:[1-9]|[a-n])$")
            .unwrap()
    })
}

fn re_vol_guard() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:vol|volume)[.\s_-]*\d+$").unwrap())
}

fn re_sxe() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?P<show>.*?)[s](?P<season>[0-9]{1,2})(?:[-._ ]+|[-._ \(\[（]+(?:19|20)[0-9]{2}[-._ \)\]）]*|)[e]p?(?P<ep>[0-9]{1,4})(?:[- ._]*[s]?[0-9]{0,2}[- ]?[e+]p?(?P<secondEp>[0-9]{1,4}))?",
        )
        .unwrap()
    })
}

fn re_s_dash_e() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^a-z0-9])(?P<tok>s(?P<season>[0-9]{2})[-._ ]+(?P<ep>[0-9]{1,4}))")
            .unwrap()
    })
}

fn re_ep_version_suffix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^v[0-9]+").unwrap())
}

fn capture_s_dash_e(text: &str) -> Option<(i32, i32, usize, usize)> {
    // 存在显式 Exx / EPxx / 第N集 时优先交由后续显式集号分支处理，避免误吃 Sxx 后的年份或数字
    if re_ep_prefix().is_match(text) || re_cn_ep().is_match(text) {
        return None;
    }
    for cap in re_s_dash_e().captures_iter(text) {
        let season = cap["season"].parse::<i32>().ok()?;
        if !(0..=99).contains(&season) {
            continue;
        }
        let ep_match = cap.name("ep")?;
        let ep = ep_match.as_str().parse::<i32>().ok()?;
        if is_excluded_ep_number(ep) {
            continue;
        }
        let after = &text[ep_match.end()..];
        let ver_len = re_ep_version_suffix()
            .find(after)
            .map(|m| m.end())
            .unwrap_or(0);
        let tail = &after[ver_len..];
        if tail.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let tok = cap.name("tok")?;
        return Some((season, ep, tok.start(), ep_match.end() + ver_len));
    }
    None
}

fn re_season_hint() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:s(?P<s>0?[0-9]{1,2})|season[\s._-]*(?P<sn>[0-9]{1,2}))(?:$|[^a-z0-9])",
        )
        .unwrap()
    })
}

fn extract_season_hint_from_text(text: &str) -> Option<i32> {
    if let Some(cap) = re_cn_season_marker().captures(text) {
        if let Some(n) = parse_cn_numeral(&cap[1]) {
            return Some(n);
        }
    }
    if let Some(cap) = re_season_hint().captures(text) {
        if let Some(m) = cap.name("s").or_else(|| cap.name("sn")) {
            if let Ok(n) = m.as_str().parse::<i32>() {
                if (0..=99).contains(&n) {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn re_x_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?P<show>.*?)(?:[^0-9]|^)(?P<season>19[3-9][0-9]|20[0-5][0-9]|[0-9]{1,2})x(?P<ep>[0-9]{1,4})(?:-(?:[0-9]+x)?(?P<secondEp>[0-9]{1,4}))?",
        )
        .unwrap()
    })
}

fn re_sp_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[-._ \[\(【])sp(?P<ep>[0-9]{1,3})(?:[-._ \]\)】]|v[0-9]+|$)").unwrap()
    })
}

fn re_ova_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[-._ \[\(【])(?:ova|oad)[-._ ]*(?P<ep>[0-9]{1,3})(?:[-._ \]\)】]|v[0-9]+|$)",
        )
        .unwrap()
    })
}

fn re_cn_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"第\s*(\d{1,4})\s*[集话話]").unwrap())
}

fn re_date_ymd() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?P<year>(?:19|20)[0-9]{2})[^0-9a-zA-Z()\[\]]+(?P<month>0?[1-9]|1[0-2])[^0-9a-zA-Z()\[\]]+(?P<day>0?[1-9]|[12][0-9]|3[01])(?:[^0-9]|$)")
            .unwrap()
    })
}

fn re_date_mdy() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?P<month>0?[1-9]|1[0-2])[^0-9a-zA-Z()\[\]]+(?P<day>0?[1-9]|[12][0-9]|3[01])[^0-9a-zA-Z()\[\]]+(?P<year>(?:19|20)[0-9]{2})(?:[^0-9a-zA-Z]|$)")
            .unwrap()
    })
}

fn re_anime_oped() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b|_|\.|「|『|\[)(?P<title>(?:NC|(?:Creditless|Clean)[ ._])(?:OP|ED|Opening|Ending|Closing|OPED)(?:[ ._]?Animation)?(?:[ ._]?(?P<index>\d{1,2})[A-Za-z]?)?|(?:OP|ED|Opening|Ending|OPED)(?:[ ._]?Animation)?(?:[ ._]?(?P<index2>\d{1,2})[A-Za-z]?)?)(?:v\d)?(?:\b|_|\.|」|』|\])",
        )
        .unwrap()
    })
}

fn re_anime_special_extra() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:映像特典|特典映像|特典|番外|小剧场|小劇場|总集篇|總集篇|(?:\b|_|\.|\[)(?:PV|CM|Menu|Preview)(?:\d{0,2})(?:\b|_|\.|\]))",
        )
        .unwrap()
    })
}

fn re_ep_of() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?P<ep>[0-9]{1,4})[.\s_-]*of[.\s_-]*[0-9]{1,4}").unwrap())
}

fn re_ep_prefix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\s._\-\[\(【])(?P<tok>e[p]?[.\s_-]*(?P<ep>[0-9]{1,4}))(?:[^0-9]|$)")
            .unwrap()
    })
}

fn re_pure_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?P<ep>[0-9]{1,4})(?:v[0-9]+)?$").unwrap())
}

fn re_bracket_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\[|【)\s*(?:ep?\s*)?(?P<ep>[0-9]{1,4})(?:v[0-9]+)?\s*(?:\]|】)").unwrap()
    })
}

fn re_dash_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?P<prefix>.+?)\s+-\s+(?P<ep>[0-9]{1,4})(?:v[0-9]+)?(?:\s|$|\[|【|\()")
            .unwrap()
    })
}

fn re_leading_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?P<ep>[0-9]{1,4})[\s._-]+").unwrap())
}

fn re_season_dir() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:season|s|第)\s*(\d{1,2})\s*(?:季)?").unwrap())
}

fn re_cn_season_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"第\s*([一二三四五六七八九十百0-9]+)\s*[季部]").unwrap())
}

fn re_en_season_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[\s._\-\[\(（])(?:S(?P<s>0?[0-9]{1,2})(?:\s*[-~]\s*S?0?[0-9]{1,2})?|Season\s*(?P<sn>[0-9]{1,2})|Part\s*[0-9]{1,2}|The\s+Final\s+Season)(?:$|[\s._\-\]\)）])",
        )
        .unwrap()
    })
}

fn re_crc32_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9A-Fa-f]{8}$").unwrap())
}

fn re_resolution_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\d{3,4}[xX×]\d{3,4}$|^(?:480|720|1080|2160)[pi]$").unwrap())
}

fn re_japanese_quote_title() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[「『]([^」』]+)[」』]").unwrap())
}

pub(crate) fn is_excluded_ep_number(n: i32) -> bool {
    (1900..=2099).contains(&n) || matches!(n, 480 | 720 | 1080 | 2160)
}

fn parse_cn_numeral(s: &str) -> Option<i32> {
    let trimmed = s.trim();
    if let Ok(n) = trimmed.parse::<i32>() {
        return (n > 0 && n <= 99).then_some(n);
    }
    let mut total = 0i32;
    let mut curr = 0i32;
    for ch in trimmed.chars() {
        match ch {
            '一' | '壹' => curr = 1,
            '二' | '两' | '貳' => curr = 2,
            '三' | '叁' => curr = 3,
            '四' => curr = 4,
            '五' => curr = 5,
            '六' => curr = 6,
            '七' => curr = 7,
            '八' => curr = 8,
            '九' => curr = 9,
            '十' | '拾' => {
                total += if curr == 0 { 1 } else { curr } * 10;
                curr = 0;
            }
            '百' => {
                total += if curr == 0 { 1 } else { curr } * 100;
                curr = 0;
            }
            _ => return None,
        }
    }
    let res = total + curr;
    (res > 0 && res <= 99).then_some(res)
}

fn is_noise_bracket_tag(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() {
        return true;
    }
    if re_crc32_tag().is_match(t) || re_resolution_tag().is_match(t) {
        return true;
    }
    static RE_EP_TAG: OnceLock<Regex> = OnceLock::new();
    let re_ep_tag = RE_EP_TAG.get_or_init(|| {
        Regex::new(r"(?i)^(?:ep?|ova|oad|sp)\s*\d{1,4}(?:v\d+)?$").unwrap()
    });
    if re_pure_ep().is_match(t) || re_ep_tag.is_match(t) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    let compact = lower.replace([' ', '_', '-', '.', '+'], "");
    const EXACT_NOISE: &[&str] = &[
        "本篇", "正片", "完结", "完結", "合集", "特典", "映像特典", "ova", "oad", "sp",
        "chs", "cht", "gb", "big5", "jpsc", "jptc", "sc", "tc", "jpn", "jap", "eng", "chi",
        "engsub", "chisub", "multisub", "multisubs", "sub", "raw", "raws", "bdrip", "bd",
        "bluray", "webrip", "web-dl", "webdl", "remux", "hevc", "avc", "x264", "x265",
        "h264", "h265", "aac", "ac3", "eac3", "flac", "dts", "10bit", "8bit", "hi10p", "ma10p",
        "complete", "simu",
    ];
    if EXACT_NOISE.contains(&lower.as_str()) || EXACT_NOISE.contains(&compact.as_str()) {
        return true;
    }
    if (t.starts_with('全') && (t.ends_with('集') || t.ends_with('话') || t.ends_with('話')))
        || t.contains("字幕")
        || t.contains("压制")
        || t.contains("壓制")
    {
        return true;
    }
    let parts: Vec<&str> = lower
        .split(['_', '-', ' ', '+', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    if !parts.is_empty()
        && parts.iter().all(|p| {
            let gset = garbage_set();
            gset.contains(p)
                || EXACT_NOISE.contains(p)
                || p.ends_with("jpn")
                || p.ends_with("eng")
                || p.ends_with("chi")
                || p.ends_with("bit")
                || p.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
    {
        return true;
    }
    if t.is_ascii()
        && (lower.contains("fansub")
            || lower.contains("raws")
            || lower.ends_with("sub")
            || lower.ends_with("subs")
            || lower.ends_with("studio")
            || lower.ends_with("web")
            || lower.contains("kissaten")
            || lower.contains("bean"))
    {
        return true;
    }
    false
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
    )
}

fn has_fansub_group_keyword(s: &str) -> bool {
    const GROUP_WORDS: &[&str] = &[
        "字幕", "压制", "壓制", "汉化", "漢化", "学园", "學園", "制作", "製作",
        "联盟", "聯盟", "社", "组", "組", "屋", "工作室",
    ];
    GROUP_WORDS.iter().any(|w| s.contains(w))
}

/// 剧集专用（增量补充）：仅在两种明确场景保留方括号内的片名，其余保持原有“默认剥离未知字幕组方括号”行为：
/// 1. 国内 PT `[中文片名].English.Title`（开头方括号含 CJK、不含字幕组特征词，且后接 `.` + 含英文字母的外侧片名）；
/// 2. 剥离所有 `[...]` 后外侧主体为空或仅剩噪音词（如 `[犬夜叉 Inuyasha][本篇]`）。
fn extract_bracket_title_hints(raw: &str) -> String {
    let mut kept_leading_pt_cjk = false;
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    let mut non_noise_brackets: Vec<String> = Vec::new();
    let mut outside_text = String::new();
    let mut at_leading_chain = true;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '[' || ch == '【' {
            let close = if ch == '[' { ']' } else { '】' };
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                let end = i + 1 + rel_end;
                let inner: String = chars[i + 1..end].iter().collect();
                let inner_trim = inner.trim();
                let is_noise = is_noise_bracket_tag(inner_trim);
                if !is_noise {
                    non_noise_brackets.push(inner_trim.to_string());
                }
                let next_char = chars.get(end + 1).copied();
                let is_pt_cjk_prefix = at_leading_chain
                    && !is_noise
                    && next_char == Some('.')
                    && inner_trim.chars().any(is_cjk_char)
                    && !has_fansub_group_keyword(inner_trim);
                if is_pt_cjk_prefix {
                    out.push(' ');
                    out.push_str(inner_trim);
                    out.push(' ');
                    kept_leading_pt_cjk = true;
                } else {
                    out.push(' ');
                }
                i = end + 1;
                if !matches!(
                    chars.get(i),
                    Some('[') | Some('【') | Some('.') | Some(' ') | Some('_') | Some('-')
                ) {
                    at_leading_chain = false;
                }
                continue;
            }
        }
        if !matches!(ch, '.' | ' ' | '_' | '-') {
            at_leading_chain = false;
        }
        outside_text.push(ch);
        out.push(ch);
        i += 1;
    }

    let (cleaned_outside, _) = clean_video_name(&outside_text);
    let outside_meaningful = cleaned_outside
        .split_whitespace()
        .any(|t| !garbage_set().contains(t.to_ascii_lowercase().as_str()));
    let outside_has_latin = cleaned_outside.chars().any(|c| c.is_ascii_alphabetic());

    // 模式 2：剥离方括号后外侧主体为空或纯噪音
    if (!outside_meaningful || cleaned_outside.trim().is_empty()) && !non_noise_brackets.is_empty()
    {
        return non_noise_brackets.join(" ");
    }

    // 模式 1：国内 PT `[中文片名].English.Title`
    if kept_leading_pt_cjk && outside_has_latin {
        return out.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    raw.to_string()
}

/// 剧集专用：剥离中英文季号/合集标记并提取隐含季号（绝不用于电影名清洗）。
fn strip_series_season_markers(raw: &str) -> (String, Option<i32>) {
    let mut season_hint: Option<i32> = None;
    let s1 = re_cn_season_marker()
        .replace_all(raw, |caps: &regex::Captures| {
            if season_hint.is_none() {
                season_hint = parse_cn_numeral(&caps[1]);
            }
            " "
        })
        .into_owned();
    let s2 = s1
        .replace("最终季", " ")
        .replace("最終季", " ")
        .replace("完结篇", " ")
        .replace("完結篇", " ");
    let s3 = re_en_season_marker()
        .replace_all(&s2, |caps: &regex::Captures| {
            if season_hint.is_none() {
                if let Some(m) = caps.name("s").or_else(|| caps.name("sn")) {
                    if let Ok(v) = m.as_str().parse::<i32>() {
                        if (0..=99).contains(&v) {
                            season_hint = Some(v);
                        }
                    }
                }
            }
            " "
        })
        .into_owned();
    let cleaned = s3
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c == '-' || c == ' ')
        .to_string();
    (cleaned, season_hint)
}

fn re_ep_title_tech_cutoff() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[\s._-])(?:2160p|1080p|720p|480p|1920x1080|1024x768|web[\s._-]?dl|webrip|bluray|bdrip|remux|h\.?26[45]|x26[45]|engsub)\b",
        )
        .unwrap()
    })
}

fn extract_episode_title_text(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['.', '-', '_', ' '])
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = if trimmed.starts_with('「') || trimmed.starts_with('『') {
        re_japanese_quote_title()
            .captures(trimmed)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_else(|| trimmed.to_string())
            .trim_matches(|c: char| matches!(c, '-' | '_' | '.' | ' '))
            .to_string()
    } else if let Some(cap) = re_japanese_quote_title().captures(trimmed) {
        cap[1]
            .trim()
            .trim_matches(|c: char| matches!(c, '-' | '_' | '.' | ' '))
            .to_string()
    } else {
        // 仅按半角 `[` / `(` 截断技术标签，保留中文全角括号内的副标题；
        // 对常规点号分隔分集标题还原为空格，并在遇到技术标记词时截断其后内容
        let before_bracket = trimmed.split(['[', '(']).next().unwrap_or("");
        let spaced = clean_title(before_bracket);
        if let Some(m) = re_ep_title_tech_cutoff().find(&spaced) {
            spaced[..m.start()]
                .trim_matches(|c: char| matches!(c, '-' | '_' | '.' | ' '))
                .to_string()
        } else {
            spaced
                .trim_matches(|c: char| matches!(c, '-' | '_' | '.' | ' '))
                .to_string()
        }
    };
    if clean.is_empty() || clean.chars().count() >= 120 {
        return None;
    }
    Some(clean)
}

fn re_preclean_tech() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:[hx]\.?26[45]|(?:480|720|1080|2160)[pi]|[0-9]{3,4}x[0-9]{3,4})").unwrap()
    })
}

fn clean_title(raw: &str) -> String {
    let s = raw
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    s.trim_matches(|c: char| c == '-' || c == ' ').to_string()
}

/// 复刻 Plex `VideoFiles.CleanName`：反转混淆检测 + 年份截断 + 倒序垃圾词位图清洗（保护片名内的词汇如 `Internal Affairs`）
pub fn clean_video_name(raw: &str) -> (String, Option<i32>) {
    let (stripped_inline, _) = extract_inline_hints(raw);

    // 1. 反转混淆检测（如 `p0801.yarulb.x264` 命中 > 2 个反转词则整串镜像）
    let rev_set = reversed_token_set();
    let rev_hits = stripped_inline
        .split([' ', '-', '_', '.', '(', ')', '+'])
        .filter(|t| !t.is_empty() && rev_set.contains(&t.to_ascii_lowercase()))
        .count();
    let mut name = if rev_hits > 2 {
        stripped_inline.chars().rev().collect::<String>()
    } else {
        stripped_inline
    };

    // 2. 剥离方括号、.dvdmedia 后缀与 5.1/7.1 声道标记
    name = re_brackets().replace_all(&name, " ").into_owned();
    if let Some(pos) = name.to_ascii_lowercase().rfind(".dvdmedia") {
        name.truncate(pos);
    }
    name = format!(" {name} ");
    name = re_audio_spec().replace_all(&name, " ").into_owned();

    // 3. 提取年份并插入截断标记
    let mut year: Option<i32> = None;
    if let Some(cap) = re_year_break().captures(&name) {
        if let Ok(y) = cap[1].parse::<i32>() {
            if (1901..=2099).contains(&y) {
                year = Some(y);
                let m = cap.get(0).unwrap();
                let before = &name[..m.start()];
                let after = &name[m.end()..];
                name = format!("{before} *yearBreak* {after}");
            }
        }
    }

    // 4. 分词（保护 `*yearBreak*`）
    let tokens: Vec<String> = name
        .split([' ', '-', '_', '.', '(', ')', '+'])
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();

    // 5. 倒序构建 GOOD/BAD 位图：每个垃圾词仅标最后一次出现为 BAD
    let gset = garbage_set();
    let mut seen: HashSet<String> = HashSet::new();
    let mut is_good: Vec<bool> = vec![true; tokens.len()];
    for (idx, tok) in tokens.iter().enumerate().rev() {
        let lower = tok.to_ascii_lowercase();
        if tok != "*yearBreak*" && gset.contains(lower.as_str()) && !seen.contains(&lower) {
            is_good[idx] = false;
            seen.insert(lower);
        }
    }

    // 6. 正序收集：词数 <= 2 不删；累计遇到 2 个 BAD 截断后续
    let mut final_tokens: Vec<String> = Vec::new();
    let mut bad_count = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let mut good = is_good[i];
        if tokens.len() <= 2 && tokens[i] != "*yearBreak*" {
            good = true;
        }
        if good && bad_count < 2 {
            if tokens[i] == "*yearBreak*" {
                if i == 0 {
                    i += 1;
                    continue;
                } else {
                    break;
                }
            }
            final_tokens.push(tokens[i].clone());
        } else if !good {
            if tokens[i].eq_ignore_ascii_case("web")
                && i + 1 < tokens.len()
                && tokens[i + 1].eq_ignore_ascii_case("dl")
            {
                i += 1;
            }
            bad_count += 1;
        } else {
            bad_count += 1;
        }
        i += 1;
    }

    if final_tokens.is_empty() {
        if let Some(first) = tokens.iter().find(|t| t.as_str() != "*yearBreak*") {
            final_tokens.push(first.clone());
        }
    }

    (final_tokens.join(" "), year)
}

/// 判断电影目录内文件名是否其实是剧集（对齐 Plex Movie Scanner 跳过规则）
pub fn looks_like_episode_filename(filename: &str) -> bool {
    let pre = re_preclean_tech().replace_all(filename, " ");
    re_sxe().is_match(&pre) || capture_s_dash_e(&pre).is_some() || re_x_ep().is_match(&pre)
}

struct MediaHints {
    width: Option<i32>,
    height: Option<i32>,
    video_codec: Option<String>,
    video_range: Option<String>,
    bit_depth: Option<i32>,
    audio_codec: Option<String>,
    channels: Option<i32>,
    version_label: Option<String>,
}

fn extract_media_hints(text: &str) -> MediaHints {
    let lower = text.to_ascii_lowercase();
    let (width, height, res_label) =
        if lower.contains("2160p") || lower.contains("4k") || lower.contains("uhd") {
            (Some(3840), Some(2160), Some("4K"))
        } else if lower.contains("1080p") || lower.contains("1080i") {
            (Some(1920), Some(1080), Some("1080p"))
        } else if lower.contains("720p") {
            (Some(1280), Some(720), Some("720p"))
        } else {
            (None, None, None)
        };

    let video_codec = if lower.contains("hevc")
        || lower.contains("x265")
        || lower.contains("h265")
        || lower.contains("h.265")
    {
        Some("hevc".to_string())
    } else if lower.contains("av1") {
        Some("av1".to_string())
    } else if lower.contains("h264")
        || lower.contains("h.264")
        || lower.contains("x264")
        || lower.contains("avc")
    {
        Some("h264".to_string())
    } else {
        None
    };

    let video_range = if lower.contains("dovi")
        || lower.contains("dolby vision")
        || lower.contains(".dv.")
        || lower.contains(" dv ")
    {
        Some("DOVI".to_string())
    } else if lower.contains("hdr10+") || lower.contains("hdr10plus") {
        Some("HDR10+".to_string())
    } else if lower.contains("hdr") {
        Some("HDR".to_string())
    } else {
        Some("SDR".to_string())
    };

    let bit_depth = if lower.contains("10bit")
        || lower.contains("10-bit")
        || lower.contains("hi10p")
        || lower.contains("ma10p")
        || video_range.as_deref() != Some("SDR")
    {
        Some(10)
    } else {
        Some(8)
    };

    let audio_codec = if lower.contains("truehd") || lower.contains("atmos") {
        Some("truehd".to_string())
    } else if lower.contains("dts-hd") || lower.contains("dtshd") {
        Some("dts".to_string())
    } else if lower.contains("eac3") || lower.contains("ddp") {
        Some("eac3".to_string())
    } else if lower.contains("ac3")
        || lower.contains("dd5")
        || lower.contains("dd2.0")
        || lower.contains("dd2")
    {
        Some("ac3".to_string())
    } else if lower.contains("flac") {
        Some("flac".to_string())
    } else if lower.contains("aac") {
        Some("aac".to_string())
    } else {
        None
    };

    let channels = if lower.contains("7.1") {
        Some(8)
    } else if lower.contains("5.1") {
        Some(6)
    } else if lower.contains("2.0") {
        Some(2)
    } else {
        None
    };

    let mut labels = Vec::new();
    if let Some(r) = res_label {
        labels.push(r.to_string());
    }
    if lower.contains("remux") {
        labels.push("REMUX".to_string());
    }
    if matches!(video_range.as_deref(), Some("DOVI")) {
        labels.push("DV".to_string());
    } else if matches!(video_range.as_deref(), Some("HDR") | Some("HDR10+")) {
        labels.push("HDR".to_string());
    }
    let version_label = if labels.is_empty() {
        None
    } else {
        Some(labels.join(" "))
    };

    MediaHints {
        width,
        height,
        video_codec,
        video_range,
        bit_depth,
        audio_codec,
        channels,
        version_label,
    }
}

fn detect_stack_base(stem: &str) -> Option<String> {
    if re_vol_guard().is_match(stem) {
        return None;
    }
    let cap = re_stack_suffix().captures(stem)?;
    let base = cap.name("base")?.as_str().trim();
    if re_vol_guard().is_match(base) || base.is_empty() {
        return None;
    }
    Some(clean_title(base))
}

pub fn parse_movie_path(path: &Path) -> ParsedMovie {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown");
    let parent_name = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");

    let (clean_stem_raw, file_hints) = extract_inline_hints(stem);
    let (clean_parent_raw, dir_hints) = extract_inline_hints(parent_name);

    let tmdb_id = file_hints.tmdb_id.or(dir_hints.tmdb_id);
    let imdb_id = file_hints.imdb_id.or(dir_hints.imdb_id);
    let edition = file_hints.edition.or(dir_hints.edition);

    let stack_base = detect_stack_base(&clean_stem_raw);
    let mut hints = extract_media_hints(&clean_stem_raw);
    if let Some(ref ed) = edition {
        hints.version_label = Some(match hints.version_label {
            Some(v) => format!("{ed} · {v}"),
            None => ed.clone(),
        });
    }

    let (title, year) = if let Some(cap) = re_movie_year_paren().captures(&clean_stem_raw) {
        (clean_title(&cap[1]), cap[2].parse::<i32>().ok())
    } else {
        let (c_title, c_year) = clean_video_name(stack_base.as_deref().unwrap_or(&clean_stem_raw));
        if c_year.is_some() {
            (c_title, c_year)
        } else if let Some(cap) = re_movie_year_paren().captures(&clean_parent_raw) {
            (clean_title(&cap[1]), cap[2].parse::<i32>().ok())
        } else {
            (c_title, None)
        }
    };

    ParsedMovie {
        title: if title.is_empty() {
            clean_stem_raw
        } else {
            title
        },
        year,
        version_label: hints.version_label,
        tmdb_id,
        imdb_id,
        edition,
        stack_base,
        width: hints.width,
        height: hints.height,
        video_codec: hints.video_codec,
        video_range: hints.video_range,
        bit_depth: hints.bit_depth,
        audio_codec: hints.audio_codec,
        channels: hints.channels,
    }
}

pub fn parse_episode_path(library_root: &Path, path: &Path) -> ParsedEpisode {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let (clean_stem_raw, file_hints) = extract_inline_hints(stem);
    let hints = extract_media_hints(&clean_stem_raw);

    let rel = path.strip_prefix(library_root).unwrap_or(path);
    let components: Vec<String> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(|s| s.to_string()))
        .collect();

    let (raw_series_name, dir_season) = if components.len() >= 3 {
        let s_name = components[0].clone();
        let maybe_season = parse_season_dir(&components[1]);
        (s_name, maybe_season)
    } else if components.len() == 2 {
        (components[0].clone(), None)
    } else {
        (clean_stem_raw.clone(), None)
    };

    let (clean_series_raw, series_hints) = extract_inline_hints(&raw_series_name);
    let tmdb_id = series_hints.tmdb_id.or(file_hints.tmdb_id);
    let imdb_id = series_hints.imdb_id.or(file_hints.imdb_id);
    let tvdb_id = series_hints.tvdb_id.or(file_hints.tvdb_id);

    // 预清洗分辨率/编码数字，防止 1080p / H.264 被误匹配为集号
    let pre = re_preclean_tech().replace_all(&clean_stem_raw, " ").into_owned();
    let fallback_season = dir_season.or_else(|| extract_season_hint_from_text(&pre));

    let mut air_date: Option<String> = None;
    let mut end_episode: Option<i32> = None;

    let (season_number, episode_number, title_prefix, title_after, explicit_season) =
        if let Some(cap) = re_sxe().captures(&pre) {
            let m = cap.get(0).unwrap();
            let ep = cap["ep"].parse::<i32>().unwrap_or(1);
            let sec = cap
                .name("secondEp")
                .and_then(|x| x.as_str().parse::<i32>().ok())
                .filter(|&e2| e2 > ep && e2 - ep <= 20);
            end_episode = sec;
            (
                cap["season"].parse::<i32>().unwrap_or(1),
                ep,
                clean_title(&pre[..m.start()]),
                pre[m.end()..].to_string(),
                true,
            )
        } else if let Some((s, ep, start, end)) = capture_s_dash_e(&pre) {
            (
                s,
                ep,
                clean_title(&pre[..start]),
                pre[end..].to_string(),
                true,
            )
        } else if let Some(cap) = re_x_ep().captures(&pre) {
            let m = cap.get(0).unwrap();
            let ep = cap["ep"].parse::<i32>().unwrap_or(1);
            let sec = cap
                .name("secondEp")
                .and_then(|x| x.as_str().parse::<i32>().ok())
                .filter(|&e2| e2 > ep && e2 - ep <= 20);
            end_episode = sec;
            (
                cap["season"].parse::<i32>().unwrap_or(1),
                ep,
                clean_title(&pre[..m.start()]),
                pre[m.end()..].to_string(),
                true,
            )
        } else if let Some(cap) = re_date_ymd().captures(&clean_stem_raw) {
            let y = cap["year"].parse::<i32>().unwrap_or(1);
            let mo = cap["month"].parse::<u32>().unwrap_or(1);
            let d = cap["day"].parse::<u32>().unwrap_or(1);
            air_date = Some(format!("{y:04}-{mo:02}-{d:02}"));
            let m = cap.get(0).unwrap();
            (
                y,
                (mo * 100 + d) as i32,
                clean_title(&clean_stem_raw[..m.start()]),
                clean_stem_raw[m.end()..].to_string(),
                true,
            )
        } else if let Some(cap) = re_date_mdy().captures(&clean_stem_raw) {
            let y = cap["year"].parse::<i32>().unwrap_or(1);
            let mo = cap["month"].parse::<u32>().unwrap_or(1);
            let d = cap["day"].parse::<u32>().unwrap_or(1);
            air_date = Some(format!("{y:04}-{mo:02}-{d:02}"));
            let m = cap.get(0).unwrap();
            (
                y,
                (mo * 100 + d) as i32,
                clean_title(&clean_stem_raw[..m.start()]),
                clean_stem_raw[m.end()..].to_string(),
                true,
            )
        } else if let Some(cap) = re_sp_ep().captures(&pre) {
            (
                0,
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
                true,
            )
        } else if let Some(cap) = re_ova_ep().captures(&pre) {
            (
                0,
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
                true,
            )
        } else if let Some(cap) = re_cn_ep().captures(&pre) {
            let m = cap.get(0).unwrap();
            (
                fallback_season.unwrap_or(1),
                cap[1].parse::<i32>().unwrap_or(1),
                clean_title(&pre[..m.start()]),
                pre[m.end()..].to_string(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_anime_oped().captures(&pre) {
            // 若 OP/ED 没有显式编号则 ep = 0，避免 Clean Opening 与 Clean Closing 互相覆盖成同一个 S00E01
            let idx = cap
                .name("index")
                .or_else(|| cap.name("index2"))
                .and_then(|x| x.as_str().parse::<i32>().ok())
                .unwrap_or(0);
            (0, idx, String::new(), cap["title"].to_string(), true)
        } else if let Some(cap) = re_ep_of().captures(&pre) {
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_ep_prefix().captures(&pre) {
            let tok = cap.name("tok").unwrap();
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                clean_title(&pre[..tok.start()]),
                pre[tok.end()..].to_string(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_pure_ep()
            .captures(pre.trim())
            .filter(|c| {
                c["ep"]
                    .parse::<i32>()
                    .map(|n| n > 0 && !(1900..=2099).contains(&n))
                    .unwrap_or(false)
            })
        {
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_bracket_ep()
            .captures_iter(&pre)
            .find(|c| {
                c["ep"]
                    .parse::<i32>()
                    .map(|n| n > 0 && !is_excluded_ep_number(n))
                    .unwrap_or(false)
            })
        {
            let m = cap.get(0).unwrap();
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                clean_title(&pre[..m.start()]),
                pre[m.end()..].to_string(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_dash_ep().captures(&pre).filter(|c| {
            c["ep"]
                .parse::<i32>()
                .map(|n| n > 0 && !is_excluded_ep_number(n))
                .unwrap_or(false)
        }) {
            let m = cap.get(0).unwrap();
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                clean_title(&cap["prefix"]),
                pre[m.end()..].to_string(),
                fallback_season.is_some(),
            )
        } else if let Some(cap) = re_leading_ep().captures(&pre) {
            (
                fallback_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
                fallback_season.is_some(),
            )
        } else if re_anime_special_extra().is_match(&pre) {
            // 仅在未命中任何正片集号规则时，才作为无编号特典/花絮兜底归入 S00E00
            let m = re_anime_special_extra().find(&pre).unwrap();
            let quoted = re_japanese_quote_title()
                .captures(&pre)
                .map(|c| c[1].trim().to_string())
                .unwrap_or_else(|| pre[m.end()..].to_string());
            (
                0,
                0,
                clean_title(&pre[..m.start()]),
                quoted,
                true,
            )
        } else {
            (
                fallback_season.unwrap_or(1),
                1,
                String::new(),
                String::new(),
                fallback_season.is_some(),
            )
        };

    let series_source_raw = if components.len() >= 2 {
        clean_series_raw
    } else if !title_prefix.is_empty() {
        title_prefix
    } else {
        clean_stem_raw
    };

    // 剧集专用：保留方括号内的真实片名（剔除噪音标签）+ 剥离季号标记
    let series_source = extract_bracket_title_hints(&series_source_raw);
    let (series_no_season, season_hint) = strip_series_season_markers(&series_source);
    let (series_title_raw, mut series_year) = if let Some(cap) =
        re_movie_year_paren().captures(&series_no_season)
    {
        (clean_title(&cap[1]), cap[2].parse::<i32>().ok())
    } else {
        clean_video_name(&series_no_season)
    };
    let (series_title, season_hint_after) = strip_series_season_markers(&series_title_raw);
    let final_season_hint = season_hint.or(season_hint_after);

    let season_number = if !explicit_season && season_number == 1 {
        final_season_hint.unwrap_or(season_number)
    } else {
        season_number
    };

    // 防止季播年份（如 S03 2018、S04 2020、S05 2022）被误当成剧集首播年份导致在线搜索失败
    if final_season_hint.is_some_and(|s| s > 1) || (components.len() == 1 && season_number > 1) {
        series_year = None;
    }

    let episode_title = extract_episode_title_text(&title_after);

    ParsedEpisode {
        series_title: if series_title.is_empty() {
            series_source
        } else {
            series_title
        },
        series_year,
        season_number,
        episode_number,
        end_episode,
        episode_title,
        air_date,
        tmdb_id,
        imdb_id,
        tvdb_id,
        width: hints.width,
        height: hints.height,
        video_codec: hints.video_codec,
        video_range: hints.video_range,
        bit_depth: hints.bit_depth,
        audio_codec: hints.audio_codec,
        channels: hints.channels,
    }
}

pub fn is_season_dir_name(name: &str) -> bool {
    parse_season_dir(name).is_some()
}

/// 从视频文件路径推导其所属的物理剧集根目录：
/// 从视频父目录向上仅跳过 Season / Specials 季目录层，避免 `/TV/Anime/<ShowA>` 与 `/TV/Anime/<ShowB>`
/// 在多级分类目录下被强行截断到 `/TV/Anime` 造成不同剧集误合并；
/// 若视频直接平铺在媒体库根目录下（无剧集子目录），返回 `None`。
pub fn infer_series_dir(library_root: &Path, video_path: &Path) -> Option<std::path::PathBuf> {
    let mut cur = video_path.parent()?;
    if cur == library_root || !cur.starts_with(library_root) {
        return None;
    }
    while let Some(parent) = cur.parent() {
        if parent == library_root {
            break;
        }
        let name = cur.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if is_season_dir_name(name) {
            cur = parent;
        } else {
            break;
        }
    }
    if cur == library_root {
        None
    } else {
        Some(cur.to_path_buf())
    }
}

fn parse_season_dir(name: &str) -> Option<i32> {
    let lower = name.to_ascii_lowercase();
    if lower == "specials" || lower.contains("ova") || lower.contains("特典") {
        return Some(0);
    }
    if let Some(cap) = re_cn_season_marker().captures(name) {
        if let Some(n) = parse_cn_numeral(&cap[1]) {
            return Some(n);
        }
    }
    re_season_dir()
        .captures(name)
        .and_then(|c| c[1].parse::<i32>().ok())
}

#[allow(clippy::too_many_arguments)]
pub fn build_light_streams(
    container: &str,
    width: Option<i32>,
    height: Option<i32>,
    video_codec: Option<&str>,
    video_range: Option<&str>,
    bit_depth: Option<i32>,
    audio_codec: Option<&str>,
    channels: Option<i32>,
) -> Vec<MediaStreamRecord> {
    let mut streams = Vec::new();
    streams.push(MediaStreamRecord {
        stream_index: 0,
        stream_type: "Video".to_string(),
        codec: video_codec
            .map(|s| s.to_string())
            .or_else(|| Some(container.to_string())),
        language: None,
        title: None,
        width,
        height,
        bit_depth,
        video_range: video_range.map(|s| s.to_string()),
        channels: None,
        is_default: true,
        is_forced: false,
        is_external: false,
        profile: None,
        color_transfer: None,
        color_primaries: None,
        channel_layout: None,
        codec_long_name: None,
    });
    if audio_codec.is_some() || channels.is_some() {
        streams.push(MediaStreamRecord {
            stream_index: 1,
            stream_type: "Audio".to_string(),
            codec: audio_codec.map(|s| s.to_string()),
            language: None,
            title: None,
            width: None,
            height: None,
            bit_depth: None,
            video_range: None,
            channels,
            is_default: true,
            is_forced: false,
            is_external: false,
            profile: None,
            color_transfer: None,
            color_primaries: None,
            channel_layout: None,
            codec_long_name: None,
        });
    }
    streams
}

/// 扫描与视频文件同目录及下一层字幕子目录的外挂字幕文件
pub fn discover_external_subtitles(video_path: &Path, start_index: i32) -> Vec<ExternalSubtitleRecord> {
    let Some(dir) = video_path.parent() else {
        return Vec::new();
    };
    let Some(stem) = video_path.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_ascii_lowercase();

    let mut search_dirs: Vec<(std::path::PathBuf, Option<String>)> = vec![(dir.to_path_buf(), None)];
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_ignored_dir_name(name) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.contains("sub") || name.contains("字幕") {
                let name_owned = name.to_string();
                search_dirs.push((p, Some(name_owned)));
            }
        }
    }

    let mut matched = Vec::new();
    for (scan_dir, dir_hint) in search_dirs {
        let Ok(entries) = fs::read_dir(&scan_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(ext) = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
            else {
                continue;
            };
            if !SUBTITLE_EXTS.contains(&ext.as_str()) {
                continue;
            }
            let Some(sub_stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let sub_lower = sub_stem.to_ascii_lowercase();
            let suffix = if sub_lower == stem_lower {
                ""
            } else if sub_lower.starts_with(&stem_lower) {
                let rest = &sub_stem[stem.len()..];
                if rest.starts_with(['.', '-', '_', ' ']) {
                    rest.trim_start_matches(['.', '-', '_', ' '])
                } else {
                    continue;
                }
            } else {
                continue;
            };

            let meta = match fs::metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);

            let (mut language, mut title, is_forced, mut is_default) =
                parse_subtitle_tags(suffix, &ext);
            if language.is_none() {
                if let Some(ref hint) = dir_hint {
                    let (h_lang, h_title, _, h_default) = parse_subtitle_tags(hint, &ext);
                    if h_lang.is_some() {
                        language = h_lang;
                        is_default = is_default || h_default;
                        if suffix.is_empty() {
                            title = h_title;
                        }
                    }
                }
            }
            matched.push((
                p,
                ext,
                language,
                title,
                is_forced,
                is_default,
                meta.len() as i64,
                mtime_ms,
            ));
        }
    }

    matched.sort_by(|a, b| a.0.cmp(&b.0));
    matched
        .into_iter()
        .enumerate()
        .map(
            |(i, (p, format, language, title, is_forced, is_default, size, mtime_ms))| {
                ExternalSubtitleRecord {
                    sub_index: start_index + i as i32,
                    path: p.to_string_lossy().to_string(),
                    format,
                    language,
                    title,
                    is_forced,
                    is_default,
                    size,
                    mtime_ms,
                }
            },
        )
        .collect()
}

fn parse_subtitle_tags(
    suffix: &str,
    format: &str,
) -> (Option<String>, Option<String>, bool, bool) {
    let lower = suffix.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(['.', '-', '_', ' ', '(', ')', '[', ']'])
        .filter(|t| !t.is_empty())
        .collect();
    let is_forced = tokens.contains(&"forced");
    let is_sdh = tokens.contains(&"sdh") || tokens.contains(&"hi");
    let has_cjk = suffix.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    let is_default = tokens.contains(&"default")
        || lower.contains("zh")
        || lower.contains("chs")
        || lower.contains("cht")
        || has_cjk;

    let (mut lang, mut label) = crate::core::dict::detect_subtitle_lang_iso639_2(&lower, &tokens);
    if lang.is_none() && has_cjk {
        lang = Some("zho".to_string());
        if label.is_empty() {
            label = if lower.contains("cht") || suffix.contains("繁") || suffix.contains("體") {
                "繁体中文"
            } else {
                "中文"
            };
        }
    }

    let mut tags = Vec::new();
    if is_forced {
        tags.push("强制");
    }
    if is_sdh {
        tags.push("SDH");
    }
    tags.push(match format {
        "srt" => "SRT",
        "ass" => "ASS",
        "ssa" => "SSA",
        "vtt" => "VTT",
        _ => "SUB",
    });
    let tag_str = tags.join(" · ");

    let title = if !label.is_empty() {
        Some(format!("{label} ({tag_str})"))
    } else if !suffix.is_empty() {
        Some(format!("{suffix} ({tag_str})"))
    } else {
        Some(format!("外挂字幕 ({tag_str})"))
    };

    (lang, title, is_forced, is_default)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleEpisodeKey {
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub is_special: bool,
    pub language: String,
    pub format: String,
    pub is_forced: bool,
    pub is_bilingual: bool,
}

fn detect_sub_entry_lang_and_bilingual(raw_text: &str) -> (String, bool) {
    let lower = raw_text.to_ascii_lowercase();
    let is_bilingual = raw_text.contains("双语")
        || raw_text.contains("雙語")
        || raw_text.contains("简日")
        || raw_text.contains("简英")
        || raw_text.contains("繁日")
        || raw_text.contains("繁英")
        || raw_text.contains("中日")
        || raw_text.contains("中英")
        || lower.contains("bilingual")
        || lower.contains("chs&eng")
        || lower.contains("chs&jpn")
        || lower.contains("cht&eng")
        || lower.contains("cht&jpn")
        || lower.contains("sc&jp")
        || lower.contains("tc&jp")
        || lower.contains("jpsc")
        || lower.contains("jptc")
        || lower.contains("chs_jpn")
        || lower.contains("cht_jpn");

    let tokens: Vec<&str> = lower
        .split(['.', '-', '_', ' ', '(', ')', '[', ']', '【', '】', '&', '+', '/'])
        .filter(|t| !t.is_empty())
        .collect();

    let is_cht = raw_text.contains('繁')
        || raw_text.contains('體')
        || raw_text.contains("正体")
        || raw_text.contains("繁日")
        || raw_text.contains("繁英")
        || lower.contains("zh-tw")
        || lower.contains("zh-hk")
        || lower.contains("zh-hant")
        || lower.contains("big5")
        || lower.contains("jptc")
        || tokens.contains(&"cht")
        || tokens.contains(&"tc")
        || tokens.contains(&"hant");

    let is_chs = raw_text.contains('简')
        || raw_text.contains('簡')
        || raw_text.contains("简日")
        || raw_text.contains("简英")
        || raw_text.contains("双语")
        || raw_text.contains("雙語")
        || raw_text.contains("中字")
        || raw_text.contains("中文")
        || raw_text.contains("中日")
        || raw_text.contains("中英")
        || lower.contains("zh-cn")
        || lower.contains("zh-hans")
        || lower.contains("jpsc")
        || tokens.contains(&"chs")
        || tokens.contains(&"sc")
        || tokens.contains(&"gb")
        || tokens.contains(&"hans")
        || tokens.contains(&"chi")
        || tokens.contains(&"zho")
        || tokens.contains(&"zh");

    let lang = if is_cht && !is_chs {
        "zh-TW"
    } else if is_chs {
        "zh-CN"
    } else if tokens.contains(&"eng") || tokens.contains(&"en") || lower.contains("english") {
        "en"
    } else if tokens.contains(&"jpn") || tokens.contains(&"ja") || tokens.contains(&"jp") || lower.contains("japanese") {
        "ja"
    } else if tokens.contains(&"kor") || tokens.contains(&"ko") || lower.contains("korean") {
        "ko"
    } else {
        "und"
    };
    (lang.to_string(), is_bilingual)
}

fn extract_season_from_dir_name(dir_path: &str) -> Option<i32> {
    for seg in dir_path.split('/').rev() {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_ascii_lowercase();
        if lower == "specials" || lower == "ova" || lower == "oad" || s == "特典" {
            return Some(0);
        }
        if let Some(cap) = re_cn_season_marker().captures(s) {
            if let Some(n) = parse_cn_numeral(&cap[1]) {
                return Some(n);
            }
        }
        if let Some(cap) = re_season_dir().captures(s) {
            if let Ok(n) = cap[1].parse::<i32>() {
                if (0..=99).contains(&n) {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// 从字幕相对路径（例如 `Season 2/01.chs.ass`、`[进击的巨人][05v2][简日双语].ass`）提取季集号、语言与格式特征。
pub fn extract_subtitle_episode_key(rel_path: &str) -> SubtitleEpisodeKey {
    let norm_path = rel_path.replace('\\', "/");
    let (dir_part, file_name) = match norm_path.rsplit_once('/') {
        Some((d, f)) => (d, f),
        None => ("", norm_path.as_str()),
    };
    let path_obj = Path::new(file_name);
    let format = path_obj
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);

    let (lang_from_file, bi_from_file) = detect_sub_entry_lang_and_bilingual(stem);
    let (lang_from_dir, bi_from_dir) = if lang_from_file == "und" && !dir_part.is_empty() {
        detect_sub_entry_lang_and_bilingual(dir_part)
    } else {
        ("und".to_string(), false)
    };
    let language = if lang_from_file != "und" {
        lang_from_file
    } else {
        lang_from_dir
    };
    let is_bilingual = bi_from_file || bi_from_dir;
    let is_forced = stem.to_ascii_lowercase().contains("forced");

    let mut season: Option<i32> = None;
    let mut episode: Option<i32> = None;
    let mut is_special = false;

    // 1. SxxExx / Sxx-Exx / SxxEPxxxx
    if let Some(cap) = re_sxe().captures(stem) {
        season = cap.name("season").and_then(|m| m.as_str().parse::<i32>().ok());
        episode = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok());
        if season == Some(0) {
            is_special = true;
        }
    }
    // 2. S01-05
    if episode.is_none() {
        if let Some((sv, ev, _, _)) = capture_s_dash_e(stem) {
            season = Some(sv);
            episode = Some(ev);
            if sv == 0 {
                is_special = true;
            }
        }
    }
    // 3. 1x05 / 2x12
    if episode.is_none() {
        if let Some(cap) = re_x_ep().captures(stem) {
            let s_val = cap.name("season").and_then(|m| m.as_str().parse::<i32>().ok());
            let e_val = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok());
            if let (Some(sv), Some(ev)) = (s_val, e_val) {
                if (0..=99).contains(&sv) && (0..=9999).contains(&ev) {
                    season = Some(sv);
                    episode = Some(ev);
                    if sv == 0 {
                        is_special = true;
                    }
                }
            }
        }
    }
    // 4. OVA / OAD / SP
    if episode.is_none() {
        if let Some(cap) = re_ova_ep().captures(stem) {
            season = Some(0);
            episode = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok());
            is_special = true;
        } else if let Some(cap) = re_sp_ep().captures(stem) {
            season = Some(0);
            episode = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok());
            is_special = true;
        }
    }
    // 5. 第N集 / 第N话
    if episode.is_none() {
        if let Some(cap) = re_cn_ep().captures(stem) {
            episode = cap[1].parse::<i32>().ok();
        }
    }
    // 6. EPxx / Exx
    if episode.is_none() {
        if let Some(cap) = re_ep_prefix().captures(stem) {
            episode = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok());
        }
    }
    // 7. [05] / [05v2] / 【05】
    if episode.is_none() {
        for cap in re_bracket_ep().captures_iter(stem) {
            if let Some(n) = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok()) {
                if !(1900..=2099).contains(&n) && n != 480 && n != 720 && n != 1080 && n != 2160 && n != 264 && n != 265 {
                    episode = Some(n);
                    break;
                }
            }
        }
    }
    // 8. Title - 05
    if episode.is_none() {
        if let Some(cap) = re_dash_ep().captures(stem) {
            if let Some(n) = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok()) {
                if !(1900..=2099).contains(&n) {
                    episode = Some(n);
                }
            }
        }
    }
    // 9. 纯数字 04 / 04v2
    if episode.is_none() {
        if let Some(cap) = re_pure_ep().captures(stem.trim()) {
            if let Some(n) = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok()) {
                if !(1900..=2099).contains(&n) {
                    episode = Some(n);
                }
            }
        }
    }
    // 10. 开头数字前缀 01.chs / 04 慾望之壺
    if episode.is_none() {
        if let Some(cap) = re_leading_ep().captures(stem.trim()) {
            if let Some(n) = cap.name("ep").and_then(|m| m.as_str().parse::<i32>().ok()) {
                if !(1900..=2099).contains(&n) && n != 720 && n != 1080 && n != 2160 {
                    episode = Some(n);
                }
            }
        }
    }
    // 11. 兜底：尾部点号/空格/下划线分隔的 1~3 位数字（例如 `Show.Name.2024.04.chs`）
    if episode.is_none() {
        let trimmed_stem = stem.trim();
        for tok in trimmed_stem
            .split(['.', '_', ' ', '-', '[', ']', '(', ')'])
            .rev()
        {
            let t = tok.trim_end_matches(['v', 'V']);
            let digits_only = t.strip_suffix("v2").or_else(|| t.strip_suffix("v3")).unwrap_or(t);
            if digits_only.is_empty()
                || digits_only.len() > 3
                || !digits_only.chars().all(|c| c.is_ascii_digit())
            {
                continue;
            }
            if let Ok(n) = digits_only.parse::<i32>() {
                if (1..=999).contains(&n) && n != 264 && n != 265 && n != 480 && n != 720 {
                    episode = Some(n);
                    break;
                }
            }
        }
    }

    if season.is_none() {
        season = extract_season_hint_from_text(stem);
        if season == Some(0) {
            is_special = true;
        }
    }
    if season.is_none() && !dir_part.is_empty() {
        season = extract_season_from_dir_name(dir_part);
        if season == Some(0) {
            is_special = true;
        }
    }

    SubtitleEpisodeKey {
        season,
        episode,
        is_special,
        language,
        format,
        is_forced,
        is_bilingual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_movie_names() {
        let p = Path::new("/share/Movies/Inception (2010)/Inception.2010.2160p.REMUX.DV.TrueHD.7.1.mkv");
        let m = parse_movie_path(p);
        assert_eq!(m.title, "Inception");
        assert_eq!(m.year, Some(2010));
        assert_eq!(m.height, Some(2160));
        assert_eq!(m.video_range.as_deref(), Some("DOVI"));
        assert_eq!(m.audio_codec.as_deref(), Some("truehd"));
        assert_eq!(m.channels, Some(8));
    }

    #[test]
    fn parses_inline_ids_and_edition() {
        let p = Path::new("/share/Movies/Blade Runner (1982) {tmdb-78} {edition-Final Cut}/Blade.Runner.1982.{imdb-tt0083658}.1080p.mkv");
        let m = parse_movie_path(p);
        assert_eq!(m.tmdb_id.as_deref(), Some("78"));
        assert_eq!(m.imdb_id.as_deref(), Some("tt0083658"));
        assert_eq!(m.edition.as_deref(), Some("Final Cut"));
        assert!(m.version_label.as_deref().unwrap().contains("Final Cut"));
    }

    #[test]
    fn protects_title_words_in_reverse_bitmap_cleaning() {
        let (title, year) = clean_video_name("Internal.Affairs.1990.1080p.BluRay.x264-INTERNAL");
        assert_eq!(title, "Internal Affairs");
        assert_eq!(year, Some(1990));
    }

    #[test]
    fn reverses_obfuscated_filenames() {
        let (title, _) = clean_video_name("462x.yarulb.p0801.xirtaM");
        assert_eq!(title.to_ascii_lowercase(), "matrix");
    }

    #[test]
    fn stacks_cd_parts_but_not_volumes() {
        assert_eq!(detect_stack_base("Movie.2020.CD1"), Some("Movie 2020".to_string()));
        assert_eq!(detect_stack_base("Kill Bill Vol 1"), None);
        assert_eq!(detect_stack_base("Kill Bill Volume 2"), None);
    }

    #[test]
    fn parses_episode_names() {
        let root = Path::new("/share/TV");
        let p = Path::new("/share/TV/Breaking Bad (2008)/Season 01/Breaking.Bad.S01E02.Cat's.in.the.Bag.1080p.mkv");
        let e = parse_episode_path(root, p);
        assert_eq!(e.series_title, "Breaking Bad");
        assert_eq!(e.series_year, Some(2008));
        assert_eq!(e.season_number, 1);
        assert_eq!(e.episode_number, 2);
    }

    #[test]
    fn parses_special_multi_ep_and_date_based_shows() {
        let root = Path::new("/share/TV");
        let sp = parse_episode_path(root, Path::new("/share/TV/Anime/SP01.1080p.mkv"));
        assert_eq!(sp.season_number, 0);
        assert_eq!(sp.episode_number, 1);

        let multi = parse_episode_path(root, Path::new("/share/TV/Show/Season 01/Show.S01E03-E04.1080p.mkv"));
        assert_eq!(multi.episode_number, 3);
        assert_eq!(multi.end_episode, Some(4));

        let daily = parse_episode_path(root, Path::new("/share/TV/Daily Show/Daily.Show.2024.05.12.720p.mkv"));
        assert_eq!(daily.season_number, 2024);
        assert_eq!(daily.air_date.as_deref(), Some("2024-05-12"));
    }

    #[test]
    fn ignores_qnap_thumb_dir_and_extras() {
        assert!(is_ignored_dir_name(".@__thumb"));
        assert!(is_ignored_dir_name("@Recycle"));
        assert!(is_ignored_dir_name("._hidden"));
        assert!(is_ignored_dir_name("Behind The Scenes"));
        assert!(is_ignored_dir_name("Featurettes"));
        assert!(!is_ignored_dir_name("Season 01"));
        assert!(!is_video_file(Path::new("/movies/foo-trailer.mkv")));
        assert!(!is_video_file(Path::new("/movies/bar-deleted.mp4")));
        assert!(is_video_file(Path::new("/movies/Inception.2010.mkv")));
    }

    #[test]
    fn parses_sdh_subtitle_tag() {
        let (lang, title, forced, _) = parse_subtitle_tags("en.sdh.forced", "srt");
        assert_eq!(lang.as_deref(), Some("eng"));
        assert!(forced);
        assert!(title.unwrap().contains("SDH"));
    }

    #[test]
    fn parses_all_nine_real_anime_naming_samples() {
        let root = Path::new("/share/Anime");

        // 1. [甲铁城的卡巴内瑞].Kabaneri.of.the.Iron.Fortress.2016.S01E01...
        let p1 = Path::new("/share/Anime/[甲铁城的卡巴内瑞].Kabaneri.of.the.Iron.Fortress.2016.S01E01.1080p.AMZN.WEB-DL.AVC.DDP-QHstudio.mp4");
        let e1 = parse_episode_path(root, p1);
        assert_eq!(e1.series_title, "甲铁城的卡巴内瑞 Kabaneri of the Iron Fortress");
        assert_eq!(e1.series_year, Some(2016));
        assert_eq!(e1.season_number, 1);
        assert_eq!(e1.episode_number, 1);
        assert_eq!(e1.height, Some(1080));

        // 2. [进击的巨人 第三季].Attack.on.Titan.2018.S03E00 / S03E07
        let p2_0 = Path::new("/share/Anime/[进击的巨人 第三季].Attack.on.Titan.2018.S03E00.1080p.30fps.KKTV.WEB-DL.AVC.AAC-QHstudio.mp4");
        let e2_0 = parse_episode_path(root, p2_0);
        assert_eq!(e2_0.series_title, "进击的巨人 Attack on Titan");
        assert_eq!(e2_0.series_year, None);
        assert_eq!(e2_0.season_number, 3);
        assert_eq!(e2_0.episode_number, 0);

        let p2_7 = Path::new("/share/Anime/[进击的巨人 第三季].Attack.on.Titan.2018.S03E07.1080p.30fps.KKTV.WEB-DL.AVC.AAC-QHstudio.mp4");
        let e2_7 = parse_episode_path(root, p2_7);
        assert_eq!(e2_7.season_number, 3);
        assert_eq!(e2_7.episode_number, 7);
        assert_eq!(e2_7.series_year, None);

        // 3. Attack.on.Titan.S04E06.2020...（目录含 S04 与季播年 2020）
        let p3 = Path::new("/share/Anime/Attack.on.Titan.S04.2020.1080p.CR.WEB-DL/Attack.on.Titan.S04E06.2020.1080p.CR.WEB-DL.H.264.AAC-FROGWeb.mkv");
        let e3 = parse_episode_path(root, p3);
        assert_eq!(e3.series_title, "Attack on Titan");
        assert_eq!(e3.series_year, None);
        assert_eq!(e3.season_number, 4);
        assert_eq!(e3.episode_number, 6);

        // 4. 海贼王 4 位集号 One.Piece.S01E0001 / S01E1122
        let p4_1 = Path::new("/share/Anime/海贼王.One.Piece/One.Piece.S01E0001.1999.2160p.WEB-DL.H265.AAC-HHWEB.mp4");
        let e4_1 = parse_episode_path(root, p4_1);
        assert_eq!(e4_1.season_number, 1);
        assert_eq!(e4_1.episode_number, 1);
        assert_eq!(e4_1.height, Some(2160));

        let p4_2 = Path::new("/share/Anime/海贼王.One.Piece/One.Piece.S01E1122.1999.2160p.WEB-DL.H265.AAC-HHWEB.mp4");
        let e4_2 = parse_episode_path(root, p4_2);
        assert_eq!(e4_2.season_number, 1);
        assert_eq!(e4_2.episode_number, 1122);

        // 5. [犬夜叉 Inuyasha][本篇].E004.逆髪の妖魔 結羅 （逆发的妖魔 结罗） [1024x768][AVC_AC3][Simu]_moe.mkv
        let p5 = Path::new("/share/Anime/[犬夜叉 Inuyasha][本篇]/[犬夜叉 Inuyasha][本篇].E004.逆髪の妖魔 結羅 （逆发的妖魔 结罗） [1024x768][AVC_AC3][Simu]_moe.mkv");
        let e5 = parse_episode_path(root, p5);
        assert_eq!(e5.series_title, "犬夜叉 Inuyasha");
        assert_eq!(e5.season_number, 1);
        assert_eq!(e5.episode_number, 4);
        assert!(e5.episode_title.as_deref().unwrap_or("").contains("逆髪の妖魔"));

        // 6. 鬼神童子/04.mkv
        let p6 = Path::new("/share/Anime/鬼神童子/04.mkv");
        let e6 = parse_episode_path(root, p6);
        assert_eq!(e6.series_title, "鬼神童子");
        assert_eq!(e6.season_number, 1);
        assert_eq!(e6.episode_number, 4);

        // 7. 强殖装甲凯普：映像特典 OP/ED 与正片书名号标题
        let p7_op = Path::new("/share/Anime/强殖装甲凯普/強殖装甲ガイバー (Bio Booster Armor Guyver) 映像特典「Clean Opening Animation」(BD 1920x1080 x264 AAC EngSub).mp4");
        let e7_op = parse_episode_path(root, p7_op);
        assert_eq!(e7_op.season_number, 0);
        assert_eq!(e7_op.episode_number, 0);
        assert_eq!(e7_op.episode_title.as_deref(), Some("Clean Opening Animation"));

        let p7_ed = Path::new("/share/Anime/强殖装甲凯普/強殖装甲ガイバー (Bio Booster Armor Guyver) 映像特典「Clean Closing Animation」(BD 1920x1080 x264 AAC EngSub).mp4");
        let e7_ed = parse_episode_path(root, p7_ed);
        assert_eq!(e7_ed.season_number, 0);
        assert_eq!(e7_ed.episode_number, 0);
        assert_eq!(e7_ed.episode_title.as_deref(), Some("Clean Closing Animation"));

        let p7_ep2 = Path::new("/share/Anime/强殖装甲凯普/強殖装甲ガイバー (The Bioboosted Armor Guyver) S01E02「秘密結社クロノス (The Secret Society of Chronos)」(BD 1920x1080 x264 AAC[2.0jpn+5.1eng] EngSub).mp4");
        let e7_ep2 = parse_episode_path(root, p7_ep2);
        assert_eq!(e7_ep2.season_number, 1);
        assert_eq!(e7_ep2.episode_number, 2);
        assert!(e7_ep2.episode_title.as_deref().unwrap_or("").contains("秘密結社クロノス"));

        // 8. Shingeki.no.Kyojin.S01.720p.BluRay.DD2.0.Hi10p.x264-NTb
        let p8 = Path::new("/share/Anime/Shingeki.no.Kyojin.S01.720p.BluRay.DD2.0.Hi10p.x264-NTb/Shingeki.no.Kyojin.S01E02.720p.BluRay.DD2.0.Hi10p.x264-NTb.mkv");
        let e8 = parse_episode_path(root, p8);
        assert_eq!(e8.series_title, "Shingeki no Kyojin");
        assert_eq!(e8.season_number, 1);
        assert_eq!(e8.episode_number, 2);
        assert_eq!(e8.bit_depth, Some(10));
        assert_eq!(e8.audio_codec.as_deref(), Some("ac3"));
        assert_eq!(e8.channels, Some(2));

        // 9. 一人之下第五季.The.Outcast.2022.S05
        let p9 = Path::new("/share/Anime/一人之下第五季.The.Outcast.2022.S05/一人之下第五季.The.Outcast.S05E03.2022.2160p.WEB-DL.H265.AAC-ADWeb.mp4");
        let e9 = parse_episode_path(root, p9);
        assert_eq!(e9.series_title, "一人之下 The Outcast");
        assert_eq!(e9.series_year, None);
        assert_eq!(e9.season_number, 5);
        assert_eq!(e9.episode_number, 3);
    }

    #[test]
    fn parses_fansub_brackets_ova_dash_and_protects_movie_years() {
        let root = Path::new("/share/Anime");

        let sub = parse_episode_path(
            root,
            Path::new("/share/Anime/[Nekomoe kissaten][Frieren][01v2][1080p][JPSC].mkv"),
        );
        assert_eq!(sub.season_number, 1);
        assert_eq!(sub.episode_number, 1);

        let ova = parse_episode_path(root, Path::new("/share/Anime/TestShow/OVA02.1080p.mkv"));
        assert_eq!(ova.season_number, 0);
        assert_eq!(ova.episode_number, 2);

        let dash = parse_episode_path(
            root,
            Path::new("/share/Anime/Frieren/Frieren - 05 [1080p][ABCD1234].mkv"),
        );
        assert_eq!(dash.series_title, "Frieren");
        assert_eq!(dash.season_number, 1);
        assert_eq!(dash.episode_number, 5);

        let yr = parse_episode_path(root, Path::new("/share/Anime/Show/1917.mkv"));
        assert_eq!(yr.episode_number, 1);

        assert!(!looks_like_episode_filename("1917.mkv"));
        assert!(!looks_like_episode_filename("2012.mkv"));
        assert!(looks_like_episode_filename("One.Piece.S01E1122.mp4"));
    }

    #[test]
    fn preserves_legacy_rules_and_avoids_anime_false_positives() {
        let root = Path::new("/share/TV");

        // 常规美剧点号分隔分集标题仍应还原为空格并截断技术后缀
        let bb = parse_episode_path(
            root,
            Path::new("/share/TV/Breaking Bad (2008)/Season 01/Breaking.Bad.S01E02.Cat's.in.the.Bag.1080p.mkv"),
        );
        assert_eq!(bb.series_title, "Breaking Bad");
        assert_eq!(bb.series_year, Some(2008));
        assert_eq!(bb.season_number, 1);
        assert_eq!(bb.episode_number, 2);
        assert_eq!(bb.episode_title.as_deref(), Some("Cat's in the Bag"));

        // 标准字幕组方括号（含中文字幕组）默认剥离，不污染片名
        let loli = parse_episode_path(root, Path::new("/share/TV/[LoliHouse] Frieren - 01 [1080p].mkv"));
        assert_eq!(loli.series_title, "Frieren");
        assert_eq!(loli.episode_number, 1);

        let subs = parse_episode_path(
            root,
            Path::new("/share/TV/[SubsPlease] Solo Leveling - 05 (1080p).mkv"),
        );
        assert_eq!(subs.series_title, "Solo Leveling");
        assert_eq!(subs.episode_number, 5);

        let cn_group = parse_episode_path(root, Path::new("/share/TV/[澄空学园] 某番剧 - 03.mkv"));
        assert_eq!(cn_group.series_title, "某番剧");
        assert_eq!(cn_group.episode_number, 3);

        // 含 Closing / Menu 的正片集不得误判为 Season 0 特典
        let closing = parse_episode_path(root, Path::new("/share/TV/MyShow/01 - Closing Time.mkv"));
        assert_eq!(closing.season_number, 1);
        assert_eq!(closing.episode_number, 1);

        let menu = parse_episode_path(root, Path::new("/share/TV/MyShow/Show.EP02.The.Menu.1080p.mkv"));
        assert_eq!(menu.season_number, 1);
        assert_eq!(menu.episode_number, 2);

        // 电影片名不得被短词噪音误伤
        let m1 = parse_movie_path(Path::new("/share/Movies/The.Sub.2024.1080p.mkv"));
        assert_eq!(m1.title, "The Sub");
        assert_eq!(m1.year, Some(2024));

        let m2 = parse_movie_path(Path::new("/share/Movies/Complete.Unknown.2024.1080p.mkv"));
        assert_eq!(m2.title, "Complete Unknown");
        assert_eq!(m2.year, Some(2024));
    }

    #[test]
    fn discovers_space_prefixed_and_subdir_anime_subtitles() {
        let tmp = tempfile::TempDir::new().unwrap();
        let show_dir = tmp.path().join("鬼神童子");
        let sub_dir = show_dir.join("鬼神童子-中文字幕 (cht)");
        fs::create_dir_all(&sub_dir).unwrap();

        let video = show_dir.join("04.mkv");
        fs::write(&video, b"video").unwrap();
        fs::write(show_dir.join("04 慾望之壺 式神町黃金計劃.srt"), b"srt").unwrap();
        fs::write(sub_dir.join("04.ass"), b"ass").unwrap();
        fs::write(show_dir.join("05 其他集.srt"), b"other").unwrap();

        let subs = discover_external_subtitles(&video, 2);
        assert_eq!(subs.len(), 2);
        assert!(subs.iter().any(|s| s.path.contains("慾望之壺") && s.language.as_deref() == Some("zho")));
        assert!(subs.iter().any(|s| s.path.ends_with("04.ass") && s.language.as_deref() == Some("zho")));
    }

    #[test]
    fn extracts_subtitle_episode_keys_accurately() {
        let k1 = extract_subtitle_episode_key("Season 2/01.chs.ass");
        assert_eq!(k1.season, Some(2));
        assert_eq!(k1.episode, Some(1));
        assert_eq!(k1.language, "zh-CN");
        assert_eq!(k1.format, "ass");
        assert!(!k1.is_special);

        let k2 = extract_subtitle_episode_key("[进击的巨人][05v2][简日双语].ass");
        assert_eq!(k2.season, None);
        assert_eq!(k2.episode, Some(5));
        assert_eq!(k2.language, "zh-CN");
        assert!(k2.is_bilingual);
        assert_eq!(k2.format, "ass");

        let k3 = extract_subtitle_episode_key("One.Piece.S01E0005.cht.srt");
        assert_eq!(k3.season, Some(1));
        assert_eq!(k3.episode, Some(5));
        assert_eq!(k3.language, "zh-TW");
        assert_eq!(k3.format, "srt");

        let k4 = extract_subtitle_episode_key("OVA01.big5.ass");
        assert_eq!(k4.season, Some(0));
        assert_eq!(k4.episode, Some(1));
        assert!(k4.is_special);
        assert_eq!(k4.language, "zh-TW");

        let k5 = extract_subtitle_episode_key("Show.Name.2024.04.srt");
        assert_eq!(k5.episode, Some(4));

        let k6 = extract_subtitle_episode_key("2024.srt");
        assert_eq!(k6.episode, None);

        let k7 = extract_subtitle_episode_key("Show.2x12.eng.forced.srt");
        assert_eq!(k7.season, Some(2));
        assert_eq!(k7.episode, Some(12));
        assert_eq!(k7.language, "en");
        assert!(k7.is_forced);

        let k8 = extract_subtitle_episode_key("The.Outcast.S03.2020.E01.chs.srt");
        assert_eq!(k8.season, Some(3));
        assert_eq!(k8.episode, Some(1));

        let k9 = extract_subtitle_episode_key("The.Outcast.S03.2020.1080p.E05.chs.srt");
        assert_eq!(k9.season, Some(3));
        assert_eq!(k9.episode, Some(5));
    }

    #[test]
    fn parses_season_year_separated_from_episode_and_hardens_s_dash_e() {
        let root = Path::new("/share/Media/动漫");
        for ep in 1..=8 {
            let p_str = format!(
                "/share/Media/动漫/一人之下/一人之下S03/The.Outcast.S03.2020.E{ep:02}.WEB-DL.1080p.H264.AAC-PuTao.mp4"
            );
            let e = parse_episode_path(root, Path::new(&p_str));
            assert_eq!(e.series_title, "一人之下", "file={p_str}");
            assert_eq!(e.season_number, 3, "file={p_str}");
            assert_eq!(e.episode_number, ep, "file={p_str}");
            assert_eq!(e.episode_title, None, "file={p_str}");
        }

        let v1 = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/一人之下S03/The.Outcast.S03.(2020).EP05.1080p.mp4"));
        assert_eq!(v1.season_number, 3);
        assert_eq!(v1.episode_number, 5);

        let v2 = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/一人之下S03/The.Outcast.S03.2020.E01-E02.1080p.mp4"));
        assert_eq!(v2.season_number, 3);
        assert_eq!(v2.episode_number, 1);
        assert_eq!(v2.end_episode, Some(2));

        let v3 = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/一人之下S03/The.Outcast.S03-E04.1080p.mp4"));
        assert_eq!(v3.season_number, 3);
        assert_eq!(v3.episode_number, 4);

        let v4_sub = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/一人之下S03/The.Outcast.S03.2020.1080p.WEB-DL.E05.mp4"));
        assert_eq!(v4_sub.season_number, 3);
        assert_eq!(v4_sub.episode_number, 5);

        let v4_flat = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/The.Outcast.S03.2020.1080p.WEB-DL.E05.mp4"));
        assert_eq!(v4_flat.season_number, 3);
        assert_eq!(v4_flat.episode_number, 5);

        let v5 = parse_episode_path(root, Path::new("/share/Media/动漫/Show/Show.S03.10bit.E02.mkv"));
        assert_eq!(v5.season_number, 3);
        assert_eq!(v5.episode_number, 2);

        let v6 = parse_episode_path(root, Path::new("/share/Media/动漫/Show/Show.S01-05.1080p.mkv"));
        assert_eq!(v6.season_number, 1);
        assert_eq!(v6.episode_number, 5);

        let v7 = parse_episode_path(root, Path::new("/share/Media/动漫/Show/Show.S01-05v2.mkv"));
        assert_eq!(v7.season_number, 1);
        assert_eq!(v7.episode_number, 5);

        let v8 = parse_episode_path(root, Path::new("/share/Media/动漫/一人之下/一人之下第三季/02.mp4"));
        assert_eq!(v8.series_title, "一人之下");
        assert_eq!(v8.season_number, 3);
        assert_eq!(v8.episode_number, 2);

        assert!(!looks_like_episode_filename("Show.S03.2020.1080p.WEB-DL.mkv"));
        assert!(looks_like_episode_filename("The.Outcast.S03.2020.E01.WEB-DL.1080p.mp4"));
    }
}
